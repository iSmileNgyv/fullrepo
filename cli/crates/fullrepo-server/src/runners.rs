//! Execution runners (experimental, off by default): enrollment, the gateway runners connect to, and
//! the supervisor that ends lost executions and expired workspaces. `workspaces` has the operations
//! callers see.
//!
//! The server never connects to a runner and never runs a command. It signs assignments; a runner
//! verifies and executes them. Whatever a runner reports is only as trustworthy as its owner.

mod workspaces;

use crate::{
    api_date, audit,
    auth::{now, random_token, ActorKind, User, Via},
    config,
    error::{ApiError, Input, Result},
    repositories::{authorized, Access},
    AppState,
};
use axum::{
    extract::{
        ws::{close_code, CloseFrame, Message as Frame, WebSocket, WebSocketUpgrade},
        Extension, Path, State,
    },
    http::StatusCode,
    response::Response,
    routing::{delete, get, post},
    Json, Router,
};
use chrono::{Duration, NaiveDateTime, SecondsFormat, Utc};
use ed25519_dalek::SigningKey;
use fullrepo_runner::protocol::{
    self, tool, Assignment, JobError, JobRef, Message, SeqRef, Status,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, MutexGuard,
    },
    time::Duration as Wait,
};
use tokio::sync::{mpsc, oneshot};

const ENROLLMENT_MINUTES: i64 = 15;
const LEASE_SECONDS: i64 = 60;
/// The runner applies its own limit; this one holds even if it does not.
const MAX_LOG_BYTES: i64 = 1024 * 1024;

pub fn routes(config: &config::Runners) -> Router<AppState> {
    if !config.enabled {
        return Router::new();
    }
    Router::new()
        .route("/api/runners", get(list_own))
        .route("/api/runners/enrollments", post(create_enrollment))
        .route("/api/runners/{id}", delete(revoke))
        .route("/api/repositories/{key}/runners", get(list_for_repository))
        .merge(workspaces::routes())
}

/// Runners prove who they are with a one-time token, then with their key.
pub fn public_routes(config: &config::Runners) -> Router<AppState> {
    if !config.enabled {
        return Router::new();
    }
    Router::new()
        .route("/runner/v1", get(connect))
        .route("/runner/v1/enroll", post(enroll))
}

/// Creates the experimental tables.
pub async fn prepare(pool: &PgPool) -> sqlx::Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(12100313)")
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("runners/schema.sql"))
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}

/// Connections of this process. Like the job results waited for, they are not shared between server
/// instances.
pub struct Hub {
    key: Option<SigningKey>,
    epoch: AtomicU64,
    connections: Mutex<HashMap<String, Connection>>,
    pending: Mutex<HashMap<String, (String, oneshot::Sender<Answer>)>>,
}

type Answer = std::result::Result<Value, JobError>;

#[derive(Clone)]
struct Connection {
    epoch: u64,
    sender: mpsc::Sender<Outgoing>,
    /// Leftovers of earlier connections are cleaned up; jobs may be assigned.
    ready: Arc<AtomicBool>,
}

enum Outgoing {
    Message(Box<Message>),
    Close(u16),
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

fn offline() -> JobError {
    JobError::new("runner_offline", "The runner is not connected")
}

/// `<prefix>_<26 characters>`: 128 random bits in Crockford Base32.
fn new_id(prefix: &str) -> String {
    let mut bits = uuid::Uuid::new_v4().as_u128() ^ uuid::Uuid::new_v4().as_u128().rotate_left(64);
    let mut text = [0; 26];
    for digit in text.iter_mut().rev() {
        *digit = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ"[(bits & 31) as usize];
        bits >>= 5;
    }
    format!("{prefix}_{}", String::from_utf8_lossy(&text))
}

impl Hub {
    pub(crate) fn new(config: &config::Runners) -> anyhow::Result<Self> {
        let key = config
            .enabled
            .then(|| protocol::signing_key(&config.signing_key))
            .transpose()
            .map_err(|error| {
                anyhow::anyhow!(
                    "fullrepo.runners.signing-key must be 32 random bytes in Base64: {error}"
                )
            })?;
        Ok(Self {
            key,
            epoch: AtomicU64::new(0),
            connections: Mutex::default(),
            pending: Mutex::default(),
        })
    }

    fn connection(&self, runner: &str) -> Option<Connection> {
        lock(&self.connections).get(runner).cloned()
    }

    fn online(&self, runner: &str) -> bool {
        self.connection(runner)
            .is_some_and(|connection| connection.ready.load(Ordering::Acquire))
    }

    fn close(&self, runner: &str, code: u16) {
        if let Some(connection) = lock(&self.connections).remove(runner) {
            let _ = connection.sender.try_send(Outgoing::Close(code));
        }
    }

    fn send(&self, runner: &str, message: Message) -> std::result::Result<(), JobError> {
        let connection = self.connection(runner).ok_or_else(offline)?;
        connection
            .sender
            .try_send(Outgoing::Message(Box::new(message)))
            .map_err(|_| offline())
    }

    /// Signs and sends a job. The signed input names the runner, so the assignment is worthless
    /// to any other.
    fn assign(
        &self,
        runner: &str,
        workspace: &str,
        job_id: &str,
        tool: &str,
        mut input: Value,
        seconds: i64,
    ) -> std::result::Result<(), JobError> {
        let key = self.key.as_ref().ok_or_else(offline)?;
        input["runner_id"] = json!(runner);
        let mut assignment = Assignment {
            job: JobRef {
                job_id: job_id.into(),
                attempt: 1,
            },
            task_id: workspace.into(),
            tool: tool.into(),
            input,
            deadline: (Utc::now() + Duration::seconds(seconds))
                .to_rfc3339_opts(SecondsFormat::Secs, true),
            sig: String::new(),
        };
        let payload = protocol::assignment_payload(&assignment)
            .map_err(|error| JobError::new("runner_error", error.to_string()))?;
        assignment.sig = protocol::sign(key, &payload);
        self.send(runner, Message::JobAssign(Box::new(assignment)))
    }

    /// A short job whose result the caller waits for.
    async fn call(
        &self,
        runner: &str,
        workspace: &str,
        tool: &str,
        input: Value,
        seconds: i64,
    ) -> Answer {
        let job_id = new_id("job");
        let (sender, receiver) = oneshot::channel();
        lock(&self.pending).insert(job_id.clone(), (runner.into(), sender));
        let result = match self.assign(runner, workspace, &job_id, tool, input, seconds) {
            Ok(()) => tokio::time::timeout(Wait::from_secs(seconds as u64), receiver)
                .await
                .ok()
                .and_then(std::result::Result::ok)
                .unwrap_or_else(|| {
                    Err(JobError::new(
                        "runner_timeout",
                        "The runner did not answer in time",
                    ))
                }),
            Err(error) => Err(error),
        };
        lock(&self.pending).remove(&job_id);
        result
    }

    /// Completes a waiting call; only the runner it was sent to can.
    fn answer(&self, runner: &str, job_id: &str, answer: Answer) -> bool {
        let mut pending = lock(&self.pending);
        if pending.get(job_id).is_none_or(|(owner, _)| owner != runner) {
            return false;
        }
        if let Some((_, sender)) = pending.remove(job_id) {
            let _ = sender.send(answer);
        }
        true
    }
}

// ------------------------------------------------------------------ enrollment and management

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NewEnrollment {
    name: String,
    repositories: Vec<String>,
}

/// A runner is a credential that executes code on its owner's machine: like personal tokens, only a
/// person signed in through SSO adds one. An AI cannot.
async fn create_enrollment(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Input(input): Input<NewEnrollment>,
) -> Result<(StatusCode, Json<Value>)> {
    if user.auth_method == Via::Pat || user.actor_kind == ActorKind::Ai {
        return Err(ApiError::new(
            403,
            "sso_required",
            "Runners can only be added by a user signed in through SSO",
        ));
    }
    let name = input.name.trim().to_owned();
    if !(1..=100).contains(&name.chars().count()) || name.chars().any(char::is_control) {
        return Err(ApiError::validation("name", "Use 1-100 characters"));
    }
    if !(1..=50).contains(&input.repositories.len()) {
        return Err(ApiError::validation(
            "repositories",
            "Name between 1 and 50 repositories whose code may run on this runner",
        ));
    }
    let mut ids = Vec::new();
    for key in &input.repositories {
        ids.push(authorized(&state.pool, &user, key, Access::Push).await?.id);
    }
    let token = format!("fre_{}", random_token()?);
    let expires = now() + Duration::minutes(ENROLLMENT_MINUTES);
    sqlx::query(
        "INSERT INTO fullrepo_runner_enrollments (token_hash,user_id,name,repository_ids,expires_at)
         VALUES ($1,$2,$3,$4,$5)",
    )
    .bind(Sha256::digest(token.as_bytes()).to_vec())
    .bind(user.user_id)
    .bind(&name)
    .bind(&ids)
    .bind(expires)
    .execute(&state.pool)
    .await?;
    audit::allowed(
        &state.pool,
        &user,
        None,
        "runner.enrollment",
        &name,
        json!({"repositories":input.repositories}),
    )
    .await;
    Ok((
        StatusCode::CREATED,
        Json(json!({"enrollToken":token,"name":name,"expiresAt":api_date::format(expires)})),
    ))
}

async fn enroll(
    State(state): State<AppState>,
    Input(input): Input<protocol::EnrollRequest>,
) -> Result<Json<protocol::Enrollment>> {
    let refused = || {
        ApiError::new(
            401,
            "invalid_enrollment",
            "The enrollment token is unknown, expired or already used",
        )
    };
    protocol::public_key(&input.public_key)
        .map_err(|_| ApiError::validation("public_key", "Use a Base64 Ed25519 key"))?;
    let capabilities = json!(input.capabilities);
    let host = json!({"os":input.host["os"].as_str(),"arch":input.host["arch"].as_str()});
    if input.kind.len() > 32
        || input.version.len() > 50
        || capabilities.to_string().len() > 8192
        || host.to_string().len() > 500
    {
        return Err(ApiError::bad("Enrollment fields are too long"));
    }
    let mut tx = state.pool.begin().await?;
    let (user_id, name, repositories): (i64, String, Vec<i64>) = sqlx::query_as(
        "UPDATE fullrepo_runner_enrollments e SET used_at=$2 FROM fullrepo_users u
         WHERE e.token_hash=$1 AND e.used_at IS NULL AND e.expires_at>$2 AND u.id=e.user_id AND u.is_active
         RETURNING e.user_id,e.name,e.repository_ids",
    )
    .bind(Sha256::digest(input.enroll_token.as_bytes()).to_vec())
    .bind(now())
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(refused)?;
    let id = new_id("rnr");
    sqlx::query(
        "INSERT INTO fullrepo_runners (id,user_id,name,public_key,kind,version,capabilities,host,created_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
    )
    .bind(&id)
    .bind(user_id)
    .bind(&name)
    .bind(&input.public_key)
    .bind(&input.kind)
    .bind(&input.version)
    .bind(capabilities)
    .bind(host)
    .bind(now())
    .execute(&mut *tx)
    .await
    .map_err(|error| match error.as_database_error() {
        Some(cause) if cause.is_unique_violation() => ApiError::validation("public_key", "This key is already enrolled"),
        _ => error.into(),
    })?;
    sqlx::query(
        "INSERT INTO fullrepo_runner_repositories (runner_id,repository_id)
         SELECT $1,id FROM fullrepo_repositories WHERE id=ANY($2)",
    )
    .bind(&id)
    .bind(repositories)
    .execute(&mut *tx)
    .await?;
    let uid: String = sqlx::query_scalar("SELECT user_uid FROM fullrepo_users WHERE id=$1")
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    tracing::info!(runner = id, "runner enrolled");
    let key = state.runners.key.as_ref().ok_or_else(refused)?;
    Ok(Json(protocol::Enrollment {
        runner_id: id,
        tenant_id: uid,
        hub_signing_key: protocol::encode_public(key),
        // Runners are not updated by the server; the field belongs to the protocol.
        release_signing_key: protocol::encode_public(key),
    }))
}

#[derive(sqlx::FromRow)]
struct RunnerRow {
    id: String,
    name: String,
    version: String,
    capabilities: Value,
    host: Value,
    created_at: NaiveDateTime,
    last_seen_at: Option<NaiveDateTime>,
    repositories: Vec<String>,
}

/// Why a connected runner can or cannot take work.
fn status(state: &AppState, row: &RunnerRow) -> &'static str {
    if !supported(&row.capabilities) {
        "unsupported"
    } else if state.runners.online(&row.id) {
        "online"
    } else {
        "offline"
    }
}

fn supported(capabilities: &Value) -> bool {
    tool::ALL.iter().all(|tool| {
        capabilities
            .as_array()
            .is_some_and(|list| list.iter().any(|item| item == tool))
    })
}

async fn runners(state: &AppState, user: &User, repository: Option<i64>) -> Result<Json<Value>> {
    let rows: Vec<RunnerRow> = sqlx::query_as(
        "SELECT r.id,r.name,r.version,r.capabilities,r.host,r.created_at,r.last_seen_at,
                ARRAY(SELECT p.repo_key::text FROM fullrepo_runner_repositories a
                      JOIN fullrepo_repositories p ON p.id=a.repository_id
                      WHERE a.runner_id=r.id ORDER BY 1) AS repositories
         FROM fullrepo_runners r WHERE r.user_id=$1 AND r.revoked_at IS NULL
           AND ($2::bigint IS NULL OR EXISTS (SELECT FROM fullrepo_runner_repositories a
                WHERE a.runner_id=r.id AND a.repository_id=$2))
         ORDER BY r.created_at",
    )
    .bind(user.user_id)
    .bind(repository)
    .fetch_all(&state.pool)
    .await?;
    let runners: Vec<Value> = rows
        .iter()
        .map(|row| {
            let mut value = json!({"id":row.id,"name":row.name,"status":status(state,row),"host":row.host,
                "version":row.version,"createdAt":api_date::format(row.created_at),
                "lastSeenAt":row.last_seen_at.map(api_date::format)});
            if repository.is_none() {
                value["repositories"] = json!(row.repositories);
            }
            value
        })
        .collect();
    Ok(Json(json!({"runners":runners})))
}

async fn list_own(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
) -> Result<Json<Value>> {
    runners(&state, &user, None).await
}

async fn list_for_repository(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    runners(&state, &user, Some(repo.id)).await
}

async fn revoke(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    if user.actor_kind == ActorKind::Ai {
        return Err(ApiError::forbidden("AI actors cannot revoke runners"));
    }
    let mut tx = state.pool.begin().await?;
    let name: String = sqlx::query_scalar(
        "UPDATE fullrepo_runners SET revoked_at=$3 WHERE id=$1 AND user_id=$2 AND revoked_at IS NULL RETURNING name",
    )
    .bind(&id)
    .bind(user.user_id)
    .bind(now())
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| ApiError::new(404, "runner_not_found", "Runner not found"))?;
    sqlx::query(
        "UPDATE fullrepo_executions SET status='lost',error='The runner was revoked',finished_at=$2
         WHERE runner_id=$1 AND status='running'",
    )
    .bind(&id)
    .bind(now())
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE fullrepo_workspaces SET status='failed',error='The runner was revoked',finished_at=$2
         WHERE runner_id=$1 AND status IN ('creating','ready','destroying')",
    )
    .bind(&id)
    .bind(now())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    state.runners.close(&id, protocol::CLOSE_REVOKED);
    audit::allowed(
        &state.pool,
        &user,
        None,
        "runner.revoke",
        &name,
        json!({"runnerId":id}),
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

// ------------------------------------------------------------------ gateway

async fn connect(State(state): State<AppState>, upgrade: WebSocketUpgrade) -> Response {
    upgrade
        .max_message_size(protocol::MAX_MESSAGE_BYTES)
        .max_frame_size(protocol::MAX_MESSAGE_BYTES)
        .on_upgrade(move |socket| async move {
            session(state, socket).await;
        })
}

async fn transmit(socket: &mut WebSocket, message: &Message) -> std::result::Result<(), ()> {
    let text = serde_json::to_string(message).map_err(|_| ())?;
    tokio::time::timeout(Wait::from_secs(10), socket.send(Frame::Text(text.into())))
        .await
        .map_err(|_| ())?
        .map_err(|_| ())
}

async fn close(socket: &mut WebSocket, code: u16) {
    let frame = Frame::Close(Some(CloseFrame {
        code,
        reason: "".into(),
    }));
    let _ = tokio::time::timeout(Wait::from_secs(5), socket.send(frame)).await;
}

/// The runner that proves possession of an enrolled, unrevoked key, or the close code.
async fn authenticate(
    state: &AppState,
    socket: &mut WebSocket,
) -> std::result::Result<(String, bool), u16> {
    let nonce = random_token().map_err(|_| close_code::ERROR)?;
    let challenge = Message::Challenge {
        nonce: nonce.clone(),
        protocol: protocol::PROTOCOL,
    };
    transmit(socket, &challenge)
        .await
        .map_err(|()| close_code::ERROR)?;
    let frame = tokio::time::timeout(Wait::from_secs(10), socket.recv()).await;
    let Ok(Some(Ok(Frame::Text(text)))) = frame else {
        return Err(protocol::CLOSE_PROTOCOL);
    };
    let Ok(Message::Auth {
        runner_id,
        signature,
        version,
        capabilities,
    }) = serde_json::from_str(&text)
    else {
        return Err(protocol::CLOSE_PROTOCOL);
    };
    let key: Option<String> = sqlx::query_scalar(
        "SELECT r.public_key FROM fullrepo_runners r JOIN fullrepo_users u ON u.id=r.user_id
         WHERE r.id=$1 AND r.revoked_at IS NULL AND u.is_active",
    )
    .bind(&runner_id)
    .fetch_optional(&state.pool)
    .await
    // Not "revoked": the runner would remove its workspaces.
    .map_err(|_| close_code::ERROR)?;
    let valid = key.is_some_and(|key| {
        protocol::public_key(&key).is_ok_and(|key| {
            protocol::verify(
                &key,
                &protocol::auth_payload(&nonce, &runner_id),
                &signature,
            )
            .is_ok()
        })
    });
    if !valid {
        tracing::warn!("runner authentication refused");
        return Err(protocol::CLOSE_REVOKED);
    }
    let capabilities = json!(capabilities);
    if version.len() > 50 || capabilities.to_string().len() > 8192 {
        return Err(protocol::CLOSE_PROTOCOL);
    }
    let supported = supported(&capabilities);
    sqlx::query(
        "UPDATE fullrepo_runners SET last_seen_at=$2,version=$3,capabilities=$4 WHERE id=$1",
    )
    .bind(&runner_id)
    .bind(now())
    .bind(version)
    .bind(capabilities)
    .execute(&state.pool)
    .await
    .map_err(|_| close_code::ERROR)?;
    Ok((runner_id, supported))
}

async fn session(state: AppState, mut socket: WebSocket) {
    let (runner, supported) = match authenticate(&state, &mut socket).await {
        Ok(runner) => runner,
        Err(code) => return close(&mut socket, code).await,
    };
    let (sender, mut outgoing) = mpsc::channel(256);
    let connection = Connection {
        epoch: state.runners.epoch.fetch_add(1, Ordering::Relaxed),
        sender,
        ready: Arc::default(),
    };
    // The newer connection wins: a half-open old one must not lock the runner out.
    let old = lock(&state.runners.connections).insert(runner.clone(), connection.clone());
    if let Some(old) = old {
        let _ = old
            .sender
            .try_send(Outgoing::Close(protocol::CLOSE_REPLACED));
    }
    let code = serve(
        &state,
        &runner,
        supported,
        &connection,
        &mut socket,
        &mut outgoing,
    )
    .await;
    {
        let mut connections = lock(&state.runners.connections);
        if connections
            .get(&runner)
            .is_some_and(|current| current.epoch == connection.epoch)
        {
            connections.remove(&runner);
        }
    }
    close(&mut socket, code).await;
    tracing::info!(runner, code, "runner disconnected");
}

async fn serve(
    state: &AppState,
    runner: &str,
    supported: bool,
    connection: &Connection,
    socket: &mut WebSocket,
    outgoing: &mut mpsc::Receiver<Outgoing>,
) -> u16 {
    let running: std::result::Result<Vec<(String, i64)>, _> = sqlx::query_as(
        "SELECT id,last_seq FROM fullrepo_executions WHERE runner_id=$1 AND status='running'",
    )
    .bind(runner)
    .fetch_all(&state.pool)
    .await;
    let Ok(running) = running else {
        return close_code::ERROR;
    };
    let job = |id: &String| JobRef {
        job_id: id.clone(),
        attempt: 1,
    };
    let ready = Message::Ready {
        leases: running.iter().map(|(id, _)| job(id)).collect(),
        acked: running
            .iter()
            .filter(|(_, seq)| *seq > 0)
            .map(|(id, seq)| SeqRef {
                job: job(id),
                seq: *seq as u64,
            })
            .collect(),
    };
    if transmit(socket, &ready).await.is_err() {
        return close_code::ERROR;
    }
    tracing::info!(runner, "runner connected");
    if supported {
        tokio::spawn(reconcile(
            state.clone(),
            runner.to_owned(),
            connection.clone(),
        ));
    }
    let dead = Wait::from_secs(protocol::DEAD_SECONDS);
    loop {
        tokio::select! {
            message = outgoing.recv() => match message {
                Some(Outgoing::Message(message)) => {
                    if transmit(socket, &message).await.is_err() {
                        return close_code::ERROR;
                    }
                }
                Some(Outgoing::Close(code)) => return code,
                None => return close_code::ERROR,
            },
            frame = tokio::time::timeout(dead, socket.recv()) => {
                let text = match frame {
                    Ok(Some(Ok(Frame::Text(text)))) => text,
                    Ok(Some(Ok(Frame::Ping(_) | Frame::Pong(_)))) => continue,
                    Ok(Some(Ok(Frame::Binary(_)))) => return protocol::CLOSE_PROTOCOL,
                    _ => return close_code::NORMAL,
                };
                let Ok(message) = serde_json::from_str(&text) else {
                    return protocol::CLOSE_PROTOCOL;
                };
                match receive(state, runner, message).await {
                    Ok(Some(reply)) => if transmit(socket, &reply).await.is_err() {
                        return close_code::ERROR;
                    },
                    Ok(None) => {}
                    Err(code) => return code,
                }
            }
        }
    }
}

/// Removes sandboxes the server no longer knows, and notices workspaces the runner no longer has.
async fn reconcile(state: AppState, runner: String, connection: Connection) {
    let known = sqlx::query_scalar::<_, String>(
        "SELECT id FROM fullrepo_workspaces WHERE runner_id=$1 AND status IN ('creating','ready')",
    )
    .bind(&runner)
    .fetch_all(&state.pool)
    .await;
    let Ok(known) = known else { return };
    let result = state
        .runners
        .call(
            &runner,
            &new_id("wsp"),
            tool::RECONCILE,
            json!({"keep":known}),
            60,
        )
        .await;
    let present: Vec<String> = match result {
        Ok(value) => serde_json::from_value(value["present"].clone()).unwrap_or_default(),
        Err(error) => {
            tracing::warn!(runner, %error, "runner could not be reconciled");
            return;
        }
    };
    let cleaned = sqlx::query(
        "UPDATE fullrepo_workspaces SET finished_at=$3,
                status=CASE status WHEN 'destroying' THEN 'destroyed' ELSE 'failed' END,
                error=CASE status WHEN 'destroying' THEN NULL ELSE 'The runner no longer has this workspace' END
         WHERE runner_id=$1 AND status IN ('creating','ready','destroying') AND NOT id=ANY($2)",
    )
    .bind(&runner)
    .bind(&present)
    .bind(now())
    .execute(&state.pool)
    .await;
    if cleaned.is_ok() {
        connection.ready.store(true, Ordering::Release);
    }
}

async fn receive(
    state: &AppState,
    runner: &str,
    message: Message,
) -> std::result::Result<Option<Message>, u16> {
    let failed = |error: sqlx::Error| {
        tracing::warn!(runner, %error, "runner message not stored");
        close_code::ERROR
    };
    let lease = now() + Duration::seconds(LEASE_SECONDS);
    match message {
        Message::Ping { jobs } => {
            // Also notices a revocation or a disabled owner that another server instance handled.
            let alive = sqlx::query(
                "UPDATE fullrepo_runners r SET last_seen_at=$2 FROM fullrepo_users u
                 WHERE r.id=$1 AND r.revoked_at IS NULL AND u.id=r.user_id AND u.is_active",
            )
            .bind(runner)
            .bind(now())
            .execute(&state.pool)
            .await
            .map_err(failed)?;
            if alive.rows_affected() == 0 {
                return Err(protocol::CLOSE_REVOKED);
            }
            let jobs: Vec<String> = jobs.into_iter().flatten().map(|job| job.job_id).collect();
            sqlx::query(
                "UPDATE fullrepo_executions SET lease_expires_at=$3
                 WHERE runner_id=$1 AND id=ANY($2) AND status='running'",
            )
            .bind(runner)
            .bind(jobs)
            .bind(lease)
            .execute(&state.pool)
            .await
            .map_err(failed)?;
            Ok(Some(Message::Pong))
        }
        Message::JobReject {
            job,
            reason,
            message,
        } => {
            let error = JobError::new(&reason, message.unwrap_or_default());
            if !state
                .runners
                .answer(runner, &job.job_id, Err(error.clone()))
            {
                finish(
                    state,
                    runner,
                    &job.job_id,
                    None,
                    Status::Failed,
                    None,
                    Some(error),
                )
                .await
                .map_err(failed)?;
            }
            Ok(None)
        }
        Message::JobEvent {
            reference,
            stream,
            text,
            ..
        } => {
            let stream = match stream.as_deref() {
                Some("stderr") => "stderr",
                _ => "stdout",
            };
            let text = text.unwrap_or_default().replace('\0', "\u{fffd}");
            let known = log(state, runner, &reference, stream, &text, lease)
                .await
                .map_err(failed)?;
            Ok(Some(if known {
                Message::Ack(reference)
            } else {
                Message::JobRevoked(reference.job)
            }))
        }
        Message::JobResult {
            reference,
            status,
            output,
            error,
        } => {
            let answer = match (&status, &error) {
                (Status::Succeeded, _) => Ok(output.clone().unwrap_or_default()),
                (_, Some(error)) => Err(error.clone()),
                _ => Err(JobError::new("runner_error", "The job failed")),
            };
            let job = &reference.job.job_id;
            let known = state.runners.answer(runner, job, answer)
                || finish(
                    state,
                    runner,
                    job,
                    Some(reference.seq),
                    status,
                    output,
                    error,
                )
                .await
                .map_err(failed)?;
            Ok(Some(if known {
                Message::Ack(reference)
            } else {
                Message::JobRevoked(reference.job)
            }))
        }
        _ => Ok(None),
    }
}

/// Stores one log chunk of a running execution of this runner, once.
async fn log(
    state: &AppState,
    runner: &str,
    reference: &SeqRef,
    stream: &str,
    text: &str,
    lease: NaiveDateTime,
) -> sqlx::Result<bool> {
    let mut tx = state.pool.begin().await?;
    let row: Option<(i64, i64)> = sqlx::query_as(
        "SELECT last_seq,log_bytes FROM fullrepo_executions
         WHERE id=$1 AND runner_id=$2 AND status='running' FOR UPDATE",
    )
    .bind(&reference.job.job_id)
    .bind(runner)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((last, bytes)) = row else {
        return Ok(false);
    };
    let Ok(seq) = i64::try_from(reference.seq) else {
        return Ok(false);
    };
    if seq <= last {
        return Ok(true); // A repeated message.
    }
    let fits = bytes + text.len() as i64 <= MAX_LOG_BYTES;
    if fits {
        sqlx::query("INSERT INTO fullrepo_execution_logs (execution_id,seq,stream,text) VALUES ($1,$2,$3,$4)")
            .bind(&reference.job.job_id)
            .bind(seq)
            .bind(stream)
            .bind(text)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query(
        "UPDATE fullrepo_executions SET last_seq=$2,log_bytes=log_bytes+$3,
                log_truncated=log_truncated OR $4,lease_expires_at=$5 WHERE id=$1",
    )
    .bind(&reference.job.job_id)
    .bind(seq)
    .bind(if fits { text.len() as i64 } else { 0 })
    .bind(!fits)
    .bind(lease)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

fn clipped(text: &str, limit: usize) -> String {
    text.replace('\0', "\u{fffd}").chars().take(limit).collect()
}

/// Ends a running execution of this runner. A second result changes nothing.
async fn finish(
    state: &AppState,
    runner: &str,
    execution: &str,
    seq: Option<u64>,
    status: Status,
    output: Option<Value>,
    error: Option<JobError>,
) -> sqlx::Result<bool> {
    let output = output.unwrap_or_default();
    let exit_code = output["exit_code"]
        .as_i64()
        .and_then(|code| i32::try_from(code).ok());
    let code = error.as_ref().map(|error| error.code.as_str());
    let status = match status {
        Status::Succeeded if exit_code.is_some() => "completed",
        Status::Cancelled => "cancelled",
        _ if code == Some("timeout") => "timed_out",
        _ => "failed",
    };
    let updated = sqlx::query(
        "UPDATE fullrepo_executions SET status=$3,exit_code=$4,error=$5,duration_ms=$6,
                log_truncated=log_truncated OR $7,last_seq=coalesce($8,last_seq),finished_at=$9
         WHERE id=$1 AND runner_id=$2 AND status='running'",
    )
    .bind(execution)
    .bind(runner)
    .bind(status)
    .bind(exit_code)
    .bind(error.map(|error| clipped(&error.to_string(), 600)))
    .bind(output["duration_ms"].as_i64())
    .bind(output["log_truncated"] == true)
    .bind(seq.and_then(|seq| i64::try_from(seq).ok()))
    .bind(now())
    .execute(&state.pool)
    .await?;
    Ok(updated.rows_affected() > 0)
}

// ------------------------------------------------------------------ supervisor

pub async fn run(state: AppState, stop: tokio_util::sync::CancellationToken) -> anyhow::Result<()> {
    if !state.config.fullrepo.runners.enabled {
        return Ok(());
    }
    let mut interval = tokio::time::interval(Wait::from_secs(5));
    loop {
        tokio::select! {
            () = stop.cancelled() => return Ok(()),
            _ = interval.tick() => if let Err(error) = tick(&state).await {
                tracing::warn!(%error, "runner supervisor failed");
            }
        }
    }
}

/// Commands may have side effects, so a lost execution is reported, never repeated.
pub async fn tick(state: &AppState) -> sqlx::Result<()> {
    let lost: Vec<(String, String)> = sqlx::query_as(
        "UPDATE fullrepo_executions SET status='lost',finished_at=$1,
                error='The runner stopped reporting; the command may have run partly'
         WHERE status='running' AND (lease_expires_at<$1
               OR created_at + (timeout_seconds+120)*interval '1 second' < $1)
         RETURNING id,runner_id",
    )
    .bind(now())
    .fetch_all(&state.pool)
    .await?;
    for (id, runner) in lost {
        let _ = state.runners.send(
            &runner,
            Message::JobRevoked(JobRef {
                job_id: id,
                attempt: 1,
            }),
        );
    }
    sqlx::query(
        "UPDATE fullrepo_workspaces SET status='failed',error='The runner did not create the workspace',finished_at=$1
         WHERE status='creating' AND created_at < $1 - interval '2 minutes'",
    )
    .bind(now())
    .execute(&state.pool)
    .await?;
    // The runner removes expired sandboxes by its own clock as well.
    let expired: Vec<(String, String)> = sqlx::query_as(
        "UPDATE fullrepo_workspaces SET status='expired',finished_at=$1
         WHERE status='ready' AND expires_at<$1 RETURNING id,runner_id",
    )
    .bind(now())
    .fetch_all(&state.pool)
    .await?;
    for (id, runner) in expired {
        workspaces::remove(state, &runner, &id);
    }
    Ok(())
}
