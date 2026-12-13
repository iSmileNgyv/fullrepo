//! The runner process: one outbound connection, verified assignments, results kept until the server
//! acknowledges them.

#[cfg(unix)]
use crate::native::Native;
use crate::{
    identity::{self, endpoint, Config},
    protocol::*,
    sandbox::{ExecRequest, Limits, Sandbox},
};
use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use ed25519_dalek::{SigningKey, VerifyingKey};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio::{
    sync::{Notify, RwLock},
    time::{interval, timeout, Instant},
};
use tokio_tungstenite::tungstenite::{protocol::WebSocketConfig, Message as Frame};
use tokio_util::sync::CancellationToken;

const IO_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_JOBS: usize = 32;

#[derive(Debug, PartialEq, Eq)]
pub enum Exit {
    Stopped,
    /// The server no longer knows this identity; its sandboxes were removed.
    Revoked,
    /// Another process connected with this identity.
    Replaced,
    /// Left without stopping anything (`fr agent restart`): commands keep running under their
    /// supervisors and the next agent process takes them over, as after a crash.
    Detached,
}

struct Job {
    cancel: CancellationToken,
    exec: bool,
}

#[derive(Default)]
struct Outbox {
    next: u64,
    items: VecDeque<(u64, SeqRef, Message)>,
}

/// Per workspace: one execution at a time, and no file operation while its processes are killed.
#[derive(Default)]
struct Gate {
    exec: tokio::sync::Mutex<()>,
    files: RwLock<()>,
}

struct Agent {
    config: Config,
    /// Replaced after a confirmed key rotation.
    key: Mutex<SigningKey>,
    /// Replaced when the server hands over to a new, endorsed hub key.
    hub: Mutex<VerifyingKey>,
    /// Reported with the tools when connecting: engine mode, runtime, network policy.
    isolation: Vec<String>,
    sandbox: Sandbox,
    /// A native runner (S3.1): sessions on directories of this machine instead of sandboxes.
    #[cfg(unix)]
    native: Option<Native>,
    /// Reconnect, to report changed capabilities (shared projects).
    refresh: Notify,
    jobs: Mutex<HashMap<JobRef, Job>>,
    /// Accepted assignments until their deadline, so that a repeated one does not run twice.
    seen: Mutex<HashMap<JobRef, DateTime<Utc>>>,
    gates: Mutex<HashMap<String, Arc<Gate>>>,
    outbox: Mutex<Outbox>,
    outgoing: Notify,
    /// Creation checks and takes a slot; serialize it.
    creating: tokio::sync::Mutex<()>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

/// Accepted assignments outlive a restart: one that is delivered again is not run again.
const SEEN_FILE: &str = "seen-jobs.json";

fn load_seen(config: &Config) -> HashMap<JobRef, DateTime<Utc>> {
    let now = Utc::now();
    config
        .state_dir
        .as_ref()
        .and_then(|dir| std::fs::read(dir.join(SEEN_FILE)).ok())
        .and_then(|bytes| serde_json::from_slice::<Vec<(JobRef, DateTime<Utc>)>>(&bytes).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, deadline)| *deadline > now)
        .collect()
}

pub async fn run(config: Config, key: SigningKey, stop: CancellationToken) -> Result<Exit> {
    run_with(config, key, stop, CancellationToken::new()).await
}

/// [`run`], and `detach` ends the agent with [`Exit::Detached`].
pub async fn run_with(
    config: Config,
    key: SigningKey,
    stop: CancellationToken,
    detach: CancellationToken,
) -> Result<Exit> {
    let sandbox = Sandbox::new(config.runner_id.clone(), config.policy.clone());
    let native_kind = config.kind == identity::NATIVE;
    #[cfg(not(unix))]
    if native_kind {
        bail!("Native runners are not supported on this platform yet");
    }
    let mut isolation = Vec::new();
    if !native_kind {
        sandbox.check_engine().await?;
        let found = sandbox.isolation().await?;
        isolation = ["engine", "runtime", "network"]
            .iter()
            .filter_map(|name| Some(format!("{name}:{}", found[name].as_str()?)))
            .collect();
        // The execution profiles this runner has images for.
        isolation.extend(
            config
                .policy
                .images
                .keys()
                .map(|profile| format!("profile:{profile}")),
        );
    }
    #[cfg(unix)]
    let native = native_kind.then(|| Native::new(&config)).transpose()?;
    let agent = Arc::new(Agent {
        #[cfg(unix)]
        native,
        refresh: Notify::new(),
        hub: Mutex::new(public_key(&config.hub_signing_key)?),
        isolation,
        sandbox,
        seen: Mutex::new(load_seen(&config)),
        config,
        key: Mutex::new(key),
        jobs: Mutex::default(),
        gates: Mutex::default(),
        outbox: Mutex::default(),
        outgoing: Notify::new(),
        creating: tokio::sync::Mutex::default(),
    });
    if agent.is_native() {
        // Commands of an earlier process: followed again, or reported as interrupted or lost.
        #[cfg(unix)]
        agent.clone().recover();
    } else {
        // Commands of an earlier process are out of control: stop them. The files stay.
        for workspace in agent.sandbox.list().await? {
            if workspace.running {
                let _ = agent.sandbox.kill_all(&workspace.id).await;
            }
        }
    }
    let reaper = tokio::spawn({
        let agent = agent.clone();
        async move {
            let mut tick = interval(Duration::from_secs(10));
            loop {
                tick.tick().await;
                agent.reap().await;
            }
        }
    });
    let mut failures = 0u32;
    let exit = loop {
        let connected = Instant::now();
        let end = tokio::select! {
            () = stop.cancelled() => break Exit::Stopped,
            () = detach.cancelled() => break Exit::Detached,
            end = agent.clone().connection() => end,
        };
        match end {
            Ok(exit) => break exit,
            Err(error) => tracing::warn!("connection lost: {error:#}"),
        }
        failures = if connected.elapsed() > Duration::from_secs(60) {
            0
        } else {
            failures + 1
        };
        // 1, 2, 4 ... 60 s with some jitter.
        let base = 1000u64 << failures.min(6);
        let wait =
            base.min(60_000) * (80 + u64::from(Utc::now().timestamp_subsec_nanos() % 41)) / 100;
        tokio::select! {
            () = stop.cancelled() => break Exit::Stopped,
            () = detach.cancelled() => break Exit::Detached,
            () = tokio::time::sleep(Duration::from_millis(wait / 2)) => {}
        }
    };
    reaper.abort();
    if exit == Exit::Detached {
        return Ok(exit);
    }
    #[cfg(unix)]
    if let Some(native) = &agent.native {
        // Marked interrupted before anything else sees them end.
        native.stop_all();
        if exit == Exit::Revoked {
            for id in native.session_ids() {
                native.end_session(&id);
            }
        }
        return Ok(exit);
    }
    for job in lock(&agent.jobs).values() {
        job.cancel.cancel();
    }
    for workspace in agent.sandbox.list().await.unwrap_or_default() {
        if exit == Exit::Revoked {
            let _ = agent.sandbox.destroy(&workspace.id).await;
        } else if exit == Exit::Stopped && workspace.running {
            let _ = agent.sandbox.kill_all(&workspace.id).await;
        }
    }
    Ok(exit)
}

impl Agent {
    fn is_native(&self) -> bool {
        #[cfg(unix)]
        return self.native.is_some();
        #[cfg(not(unix))]
        false
    }

    /// The tools and properties reported when connecting.
    fn capabilities(&self) -> Vec<String> {
        let mut capabilities = tool::ALL.map(String::from).to_vec();
        capabilities.extend(self.isolation.iter().cloned());
        #[cfg(unix)]
        if let Some(native) = &self.native {
            capabilities.extend(native.capabilities());
        }
        capabilities
    }

    /// Follows the commands an earlier agent process started, with sequence numbers above any
    /// it may have used, so the server stores their output.
    #[cfg(unix)]
    fn recover(self: Arc<Self>) {
        let Some(native) = &self.native else { return };
        let base = (Utc::now().timestamp_millis().max(0) as u64) << 10;
        for info in native.recoverable() {
            let job = JobRef {
                job_id: info.job_id.clone(),
                attempt: 1,
            };
            let cancel = CancellationToken::new();
            lock(&self.jobs).insert(
                job.clone(),
                Job {
                    cancel: cancel.clone(),
                    exec: true,
                },
            );
            tracing::info!(
                job = info.job_id,
                "following a command of the previous agent process"
            );
            let agent = self.clone();
            tokio::spawn(async move {
                let seq = std::sync::atomic::AtomicU64::new(base);
                let log = |stream: &'static str, text: String| {
                    agent.log_event(&job, &seq, stream, text);
                };
                let result = match &agent.native {
                    Some(native) => native.resume(&info, &cancel, log).await,
                    None => Err(JobError::new("runner_error", "Not a native runner")),
                };
                agent.report(&job, &seq, result);
            });
        }
    }

    fn next_ref(job: &JobRef, seq: &std::sync::atomic::AtomicU64) -> SeqRef {
        SeqRef {
            job: job.clone(),
            seq: 1 + seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        }
    }

    fn log_event(
        &self,
        job: &JobRef,
        seq: &std::sync::atomic::AtomicU64,
        stream: &'static str,
        text: String,
    ) {
        let reference = Self::next_ref(job, seq);
        self.push(
            reference.clone(),
            Message::JobEvent {
                reference,
                at: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
                kind: "log".into(),
                stream: Some(stream.into()),
                text: Some(text),
            },
        );
    }

    fn report(
        &self,
        job: &JobRef,
        seq: &std::sync::atomic::AtomicU64,
        result: Result<Value, JobError>,
    ) {
        let reference = Self::next_ref(job, seq);
        let (status, output, error) = match result {
            Ok(output) => (Status::Succeeded, Some(output), None),
            Err(error) if error.code == "cancelled" => (Status::Cancelled, None, Some(error)),
            Err(error) => (Status::Failed, None, Some(error)),
        };
        self.push(
            reference.clone(),
            Message::JobResult {
                reference,
                status,
                output,
                error,
            },
        );
        lock(&self.jobs).remove(job);
        #[cfg(unix)]
        if let Some(native) = &self.native {
            native.reported(&job.job_id);
        }
    }

    /// Writes the accepted assignments that may still arrive again.
    fn save_seen(&self) -> Result<()> {
        let Some(dir) = &self.config.state_dir else {
            return Ok(());
        };
        let now = Utc::now();
        let seen: Vec<(JobRef, DateTime<Utc>)> = lock(&self.seen)
            .iter()
            .filter(|(_, deadline)| **deadline > now)
            .map(|(job, deadline)| (job.clone(), *deadline))
            .collect();
        identity::write_private(&dir.join(SEEN_FILE), &serde_json::to_vec(&seen)?, true)
    }

    /// The hub key in `Ready`, if the key this runner trusts endorsed it.
    fn adopt_hub_key(&self, offered: &HubKey) -> Result<()> {
        let current = *lock(&self.hub);
        let new = public_key(&offered.key)?;
        if new == current {
            return Ok(());
        }
        verify(
            &current,
            &hub_key_payload(&offered.key),
            &offered.endorsement,
        )
        .context("The new hub key is not endorsed by the key this runner trusts")?;
        // The file may have changed since (shared projects): only the hub key is replaced.
        let mut config = self.config.clone();
        if let Some(dir) = &self.config.state_dir {
            if let Ok(current) = std::fs::read(dir.join("config.json")) {
                config = serde_json::from_slice(&current).context("Invalid config.json")?;
                config.state_dir = Some(dir.clone());
            }
        }
        config.hub_signing_key = offered.key.clone();
        identity::save(&config)?;
        *lock(&self.hub) = new;
        tracing::info!("hub signing key replaced");
        Ok(())
    }

    /// The key rotation message, if one is due.
    fn rotation(&self) -> Option<(SigningKey, Message)> {
        let dir = self.config.state_dir.as_ref()?;
        if !identity::rotation_due(dir, &self.config.policy) {
            return None;
        }
        let next = match identity::next_key(dir) {
            Ok(next) => next,
            Err(error) => {
                tracing::warn!("no new key: {error:#}");
                return None;
            }
        };
        let public = encode_public(&next);
        let proof = sign(&next, &rotation_payload(&self.config.runner_id, &public));
        Some((
            next,
            Message::KeyRotate {
                public_key: public,
                proof,
            },
        ))
    }

    async fn reap(&self) {
        let now = Utc::now();
        lock(&self.seen).retain(|_, deadline| *deadline > now);
        let _ = self.save_seen();
        #[cfg(unix)]
        if let Some(native) = &self.native {
            let ended = native.reap();
            if native.reload() || ended {
                self.refresh.notify_one();
            }
            return;
        }
        for workspace in self.sandbox.list().await.unwrap_or_default() {
            if workspace.expires <= now.timestamp() {
                match self.sandbox.destroy(&workspace.id).await {
                    Ok(()) => tracing::info!(workspace = workspace.id, "expired workspace removed"),
                    Err(error) => {
                        tracing::warn!(workspace = workspace.id, %error, "could not remove")
                    }
                }
                lock(&self.gates).remove(&workspace.id);
            }
        }
    }

    async fn connection(self: Arc<Self>) -> Result<Exit> {
        let url = endpoint(&self.config.hub_url, "/runner/v1", true)?;
        let limits = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE_BYTES))
            .max_frame_size(Some(MAX_MESSAGE_BYTES));
        let (socket, _) = timeout(
            IO_TIMEOUT,
            tokio_tungstenite::connect_async_with_config(url.as_str(), Some(limits), false),
        )
        .await
        .context("Connecting timed out")??;
        let (mut sink, mut stream) = socket.split();
        let mut sent = 0u64;
        let mut ready = false;
        let mut offered: Option<SigningKey> = None;
        let mut heard = Instant::now();
        let mut heartbeat = interval(Duration::from_secs(HEARTBEAT_SECONDS));
        macro_rules! send {
            ($message:expr) => {
                timeout(
                    IO_TIMEOUT,
                    sink.send(Frame::text(serde_json::to_string(&$message)?)),
                )
                .await
                .context("Sending timed out")??
            };
        }
        loop {
            tokio::select! {
                frame = stream.next() => {
                    let frame = frame.ok_or_else(|| anyhow!("The server closed the connection"))??;
                    heard = Instant::now();
                    let text = match frame {
                        Frame::Text(text) => text,
                        Frame::Close(close) => match close.as_ref().map(|close| u16::from(close.code)) {
                            Some(CLOSE_REVOKED) => return Ok(Exit::Revoked),
                            Some(CLOSE_REPLACED) => return Ok(Exit::Replaced),
                            _ => bail!("The server closed the connection: {close:?}"),
                        },
                        _ => continue,
                    };
                    match serde_json::from_str::<Message>(&text).context("Invalid message")? {
                        Message::Challenge { nonce, protocol } => {
                            if protocol != PROTOCOL {
                                bail!("Unsupported protocol {protocol}");
                            }
                            let id = &self.config.runner_id;
                            let signature = sign(&lock(&self.key), &auth_payload(&nonce, id));
                            let capabilities = self.capabilities();
                            send!(Message::Auth {
                                runner_id: id.clone(),
                                signature,
                                version: crate::protocol::VERSION.into(),
                                capabilities,
                            });
                        }
                        Message::Ready { leases, acked, hub_key } => {
                            tracing::info!(runner = self.config.runner_id, "connected");
                            if let Some(hub_key) = hub_key {
                                // Without the new key, every later assignment would be refused.
                                self.adopt_hub_key(&hub_key)?;
                            }
                            if let Some((next, message)) = self.rotation() {
                                send!(message);
                                offered = Some(next);
                            }
                            // Executions the server gave up on must stop. A native runner's
                            // command may outlive a disconnection: the server takes it back when
                            // it can, and revokes it otherwise.
                            for (job, state) in lock(&self.jobs).iter() {
                                if state.exec && !leases.contains(job) && !self.is_native() {
                                    state.cancel.cancel();
                                }
                            }
                            if self.is_native() {
                                let jobs = lock(&self.jobs).keys().cloned().collect();
                                send!(Message::Ping { jobs: Some(jobs) });
                            }
                            for last in acked {
                                self.acknowledge(&last, true);
                            }
                            ready = true;
                            sent = 0;
                            self.outgoing.notify_one();
                        }
                        Message::JobAssign(assignment) => {
                            let job = assignment.job.clone();
                            match self.clone().assign(*assignment) {
                                Ok(()) => send!(Message::JobAccept { job }),
                                Err((reason, message)) => {
                                    tracing::warn!(job = job.job_id, reason, message, "assignment refused");
                                    send!(Message::JobReject { job, reason: reason.into(), message: Some(message) });
                                }
                            }
                        }
                        Message::JobCancel { job, .. } => self.cancel(&job),
                        Message::JobRevoked(job) => {
                            self.cancel(&job);
                            lock(&self.outbox).items.retain(|(_, item, _)| item.job != job);
                        }
                        Message::Ack(last) => self.acknowledge(&last, false),
                        Message::KeyRotated { public_key } => {
                            if let (Some(next), Some(dir)) = (offered.take(), &self.config.state_dir) {
                                if encode_public(&next) == public_key {
                                    identity::commit_rotation(dir, &next)?;
                                    *lock(&self.key) = next;
                                    tracing::info!("runner key replaced");
                                }
                            }
                        }
                        _ => {}
                    }
                }
                () = self.outgoing.notified(), if ready => {
                    loop {
                        let next = lock(&self.outbox).items.iter()
                            .find(|(index, ..)| *index >= sent)
                            .map(|(index, _, message)| (*index, message.clone()));
                        let Some((index, message)) = next else { break };
                        send!(message);
                        sent = index + 1;
                    }
                }
                () = self.refresh.notified() => {
                    bail!("Reconnecting to report a changed configuration");
                }
                _ = heartbeat.tick(), if ready => {
                    if heard.elapsed() > Duration::from_secs(DEAD_SECONDS) {
                        bail!("The server stopped answering");
                    }
                    let jobs = lock(&self.jobs).keys().cloned().collect();
                    send!(Message::Ping { jobs: Some(jobs) });
                    if offered.is_none() {
                        if let Some((next, message)) = self.rotation() {
                            send!(message);
                            offered = Some(next);
                        }
                    }
                }
            }
        }
    }

    fn cancel(&self, job: &JobRef) {
        if let Some(state) = lock(&self.jobs).get(job) {
            state.cancel.cancel();
        }
    }

    /// `cumulative`: everything up to this sequence number, otherwise this message only.
    fn acknowledge(&self, last: &SeqRef, cumulative: bool) {
        lock(&self.outbox).items.retain(|(_, item, _)| {
            item.job != last.job
                || if cumulative {
                    item.seq > last.seq
                } else {
                    item.seq != last.seq
                }
        });
    }

    fn push(&self, reference: SeqRef, message: Message) {
        let mut outbox = lock(&self.outbox);
        let index = outbox.next;
        outbox.next += 1;
        outbox.items.push_back((index, reference, message));
        drop(outbox);
        self.outgoing.notify_one();
    }

    fn assign(self: Arc<Self>, assignment: Assignment) -> Result<(), (&'static str, String)> {
        let payload = assignment_payload(&assignment)
            .map_err(|error| ("invalid_input", error.to_string()))?;
        let hub = *lock(&self.hub);
        verify(&hub, &payload, &assignment.sig)
            .map_err(|_| ("bad_signature", "The signature is not valid".to_owned()))?;
        if assignment.input["runner_id"] != self.config.runner_id.as_str() {
            return Err(("bad_signature", "Signed for another runner".into()));
        }
        // A runner works for its owner only, whatever else the server may ask.
        if !self.config.tenant_id.is_empty()
            && assignment.input["owner"] != self.config.tenant_id.as_str()
        {
            return Err(("wrong_owner", "Signed for another owner".into()));
        }
        let deadline = DateTime::parse_from_rfc3339(&assignment.deadline)
            .map_err(|error| ("invalid_input", error.to_string()))?
            .to_utc();
        if deadline <= Utc::now() {
            return Err(("expired", "The deadline has passed".into()));
        }
        let native_tool = self.is_native() && tool::NATIVE.contains(&assignment.tool.as_str());
        if !tool::ALL.contains(&assignment.tool.as_str()) && !native_tool {
            return Err(("unsupported_tool", assignment.tool));
        }
        let job = assignment.job.clone();
        let cancel = CancellationToken::new();
        {
            let mut jobs = lock(&self.jobs);
            if lock(&self.seen).contains_key(&job) {
                return Ok(()); // Already accepted: do not run it again.
            }
            if jobs.len() >= MAX_JOBS {
                return Err(("overloaded", "Too many jobs".into()));
            }
            lock(&self.seen).insert(job.clone(), deadline);
            // Recorded before it runs: after a crash it is refused, never repeated.
            if let Err(error) = self.save_seen() {
                lock(&self.seen).remove(&job);
                return Err((
                    "runner_error",
                    format!("Could not record the job: {error:#}"),
                ));
            }
            let exec = assignment.tool == tool::EXEC;
            jobs.insert(
                job.clone(),
                Job {
                    cancel: cancel.clone(),
                    exec,
                },
            );
        }
        tokio::spawn(async move {
            let seq = std::sync::atomic::AtomicU64::new(0);
            let log = |stream: &'static str, text: String| {
                self.log_event(&job, &seq, stream, text);
            };
            let result = self.perform(&assignment, &cancel, log).await;
            self.report(&job, &seq, result);
        });
        Ok(())
    }

    fn gate(&self, workspace: &str) -> Arc<Gate> {
        lock(&self.gates)
            .entry(workspace.to_owned())
            .or_default()
            .clone()
    }

    async fn perform(
        &self,
        assignment: &Assignment,
        cancel: &CancellationToken,
        log: impl Fn(&'static str, String),
    ) -> Result<Value, JobError> {
        let input = &assignment.input;
        let text = |key: &str| {
            input[key]
                .as_str()
                .ok_or_else(|| JobError::new("invalid_input", format!("{key} is required")))
        };
        #[cfg(unix)]
        if let Some(native) = &self.native {
            return self.perform_native(native, assignment, cancel, log).await;
        }
        match assignment.tool.as_str() {
            tool::CREATE => {
                let _slot = self.creating.lock().await;
                let limits: Limits = serde_json::from_value(input["limits"].clone())
                    .map_err(|error| JobError::new("invalid_input", error.to_string()))?;
                let ttl = input["ttl_s"].as_u64().unwrap_or(0);
                let network = input["network"].as_str().unwrap_or("none");
                self.sandbox
                    .create(
                        text("workspace_id")?,
                        text("profile")?,
                        ttl,
                        &limits,
                        network,
                    )
                    .await
            }
            tool::DESTROY => {
                let id = text("workspace_id")?;
                self.sandbox.destroy(id).await?;
                lock(&self.gates).remove(id);
                Ok(json!({}))
            }
            tool::RECONCILE => {
                let keep: Vec<String> = serde_json::from_value(input["keep"].clone())
                    .map_err(|error| JobError::new("invalid_input", error.to_string()))?;
                let mut removed = Vec::new();
                let present = self
                    .sandbox
                    .list()
                    .await
                    .map_err(|error| JobError::new("runner_error", error.to_string()))?;
                for workspace in &present {
                    if !keep.contains(&workspace.id) {
                        self.sandbox.destroy(&workspace.id).await?;
                        removed.push(workspace.id.clone());
                    }
                }
                let present: Vec<_> = present
                    .into_iter()
                    .filter(|workspace| workspace.running && !removed.contains(&workspace.id))
                    .map(|workspace| workspace.id)
                    .collect();
                Ok(json!({"removed":removed,"present":present}))
            }
            tool::READ
            | tool::WRITE
            | tool::DELETE
            | tool::LIST
            | tool::SEARCH
            | tool::MANIFEST
            | tool::HASH
            | tool::READ_MANY
            | tool::UNPACK => {
                let id = text("worktree_id")?;
                let request = helper_request(&assignment.tool, input)?;
                let gate = self.gate(id);
                let _files = gate.files.read().await;
                self.sandbox.helper(id, &request).await
            }
            tool::EXEC => {
                let id = text("worktree_id")?;
                let gate = self.gate(id);
                let _exec = gate
                    .exec
                    .try_lock()
                    .map_err(|_| JobError::new("workspace_busy", "An execution is running"))?;
                let request = ExecRequest {
                    command: text("command")?,
                    timeout_s: input["timeout_s"].as_u64().unwrap_or(0),
                    cwd: input["cwd"].as_str().unwrap_or_default(),
                    env: input["env"].as_object().cloned().unwrap_or_default(),
                    network: input["network"] == "registries",
                    log_bytes: input["log_bytes"]
                        .as_u64()
                        .map_or(usize::MAX, |bytes| bytes as usize),
                };
                let result = self.sandbox.exec(id, request, cancel, log).await;
                // Also after success: nothing may keep running unobserved.
                let _files = gate.files.write().await;
                let killed = self.sandbox.kill_all(id).await;
                let output = result?;
                killed?;
                Ok(output)
            }
            other => Err(JobError::new("unsupported_tool", other)),
        }
    }
}

impl Agent {
    #[cfg(unix)]
    async fn perform_native(
        &self,
        native: &Native,
        assignment: &Assignment,
        cancel: &CancellationToken,
        log: impl Fn(&'static str, String),
    ) -> Result<Value, JobError> {
        let input = &assignment.input;
        let workspace = input["worktree_id"]
            .as_str()
            .or(input["workspace_id"].as_str())
            .unwrap_or_default()
            .to_owned();
        match assignment.tool.as_str() {
            tool::CREATE => native.create(input),
            tool::DESTROY => {
                native.end_session(&workspace);
                lock(&self.gates).remove(&workspace);
                Ok(json!({}))
            }
            tool::RECONCILE => {
                let keep: Vec<String> = serde_json::from_value(input["keep"].clone())
                    .map_err(|error| JobError::new("invalid_input", error.to_string()))?;
                Ok(native.reconcile(&keep))
            }
            tool::INPUT => native.input(input),
            tool::OUTPUT => native.output(input),
            tool::BROWSER => native.browser(input).await,
            tool::EXEC => {
                let gate = self.gate(&workspace);
                let _exec = gate
                    .exec
                    .try_lock()
                    .map_err(|_| JobError::new("workspace_busy", "An execution is running"))?;
                native
                    .exec(&assignment.job.job_id, input, cancel, log)
                    .await
            }
            other => {
                // Walking a large project takes time: not on a thread other tasks wait for.
                match tokio::runtime::Handle::current().runtime_flavor() {
                    tokio::runtime::RuntimeFlavor::MultiThread => {
                        tokio::task::block_in_place(|| native.files(other, input))
                    }
                    _ => native.files(other, input),
                }
            }
        }
    }
}

/// The helper request of a file tool: only the fields that tool uses, with the runner's limits.
fn helper_request(tool: &str, input: &Value) -> Result<Value, JobError> {
    let pick = |op: &str, keys: &[&str]| {
        let mut request = json!({"op":op});
        for key in keys {
            if let Some(value) = input.get(*key).filter(|value| !value.is_null()) {
                request[*key] = value.clone();
            }
        }
        request
    };
    let mut request = match tool {
        tool::READ => pick("read", &["path"]),
        tool::WRITE => {
            let content = input["content"].as_str().unwrap_or_default();
            if content.len() > MAX_FILE_BYTES {
                return Err(JobError::new("file_too_large", "The content is too large"));
            }
            pick("write", &["path", "content", "expected_sha256"])
        }
        tool::DELETE => pick("delete", &["path", "expected_sha256"]),
        tool::LIST => pick("list", &["path", "depth", "max_entries"]),
        tool::SEARCH => pick(
            "search",
            &[
                "query",
                "regex",
                "ignore_case",
                "path",
                "glob",
                "max_results",
            ],
        ),
        tool::MANIFEST => json!({"op":"manifest","max_bytes":MANIFEST_BYTES}),
        tool::HASH => pick("hash", &["paths"]),
        tool::READ_MANY => {
            let mut request = pick("read_many", &["paths"]);
            request["limit"] = json!(BATCH_BYTES);
            request["max_bytes"] = json!(BATCH_BYTES);
            request
        }
        tool::UNPACK => {
            let files = input["files"].as_array().map_or(0, Vec::len);
            if files == 0 || files > 10_000 {
                return Err(JobError::new("invalid_input", "files: 1 to 10000 entries"));
            }
            pick("unpack", &["files"])
        }
        other => return Err(JobError::new("unsupported_tool", other)),
    };
    if tool == tool::READ {
        request["limit"] = json!(MAX_FILE_BYTES);
    }
    Ok(request)
}
