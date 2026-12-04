use crate::{
    api_date,
    auth::{now, User},
    error::{ApiError, Input, Result},
    webhooks::Resolver,
    AppState,
};
use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    routing::get,
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::NaiveDateTime;
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{PgConnection, PgExecutor};
use std::io::Read;
use std::time::Duration;
use url::Url;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/task-integrations", get(list).post(create))
        .route(
            "/api/task-integrations/{id}",
            get(get_integration).put(update).delete(delete),
        )
        .route(
            "/api/task-integrations/{id}/fetch-tasks",
            axum::routing::post(fetch),
        )
}

pub struct MasterKey(Aes256Gcm);

impl MasterKey {
    pub fn new(master: &str) -> anyhow::Result<Self> {
        let bytes = if master.trim().is_empty() {
            let mut bytes = vec![0; 32];
            OsRng
                .try_fill_bytes(&mut bytes)
                .map_err(|_| anyhow::anyhow!("could not initialize task encryption"))?;
            bytes
        } else {
            STANDARD.decode(master)?
        };
        let cipher = Aes256Gcm::new_from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("master key must decode to 32 bytes"))?;
        Ok(Self(cipher))
    }

    pub(crate) fn encrypt(&self, value: &str) -> Result<String> {
        let mut iv = [0; 12];
        OsRng.try_fill_bytes(&mut iv).map_err(ApiError::internal)?;
        let ciphertext = self
            .0
            .encrypt(Nonce::from_slice(&iv), value.as_bytes())
            .map_err(|_| ApiError::internal("task credential encryption failed"))?;
        Ok(STANDARD.encode([iv.as_slice(), &ciphertext].concat()))
    }

    pub(crate) fn decrypt(&self, value: &str) -> Result<String> {
        let raw = STANDARD.decode(value).map_err(ApiError::internal)?;
        let (iv, cipher) = raw
            .split_at_checked(12)
            .ok_or_else(|| ApiError::internal("invalid encrypted task credential"))?;
        let clear = self
            .0
            .decrypt(Nonce::from_slice(iv), cipher)
            .map_err(|_| ApiError::internal("task credential decryption failed"))?;
        String::from_utf8(clear).map_err(ApiError::internal)
    }
}

fn runtime(message: impl std::fmt::Display) -> ApiError {
    ApiError::new(502, "integration_error", message.to_string())
}

#[derive(Clone, sqlx::FromRow)]
struct Integration {
    id: i64,
    #[sqlx(rename = "type")]
    kind: String,
    name: String,
    enabled: bool,
    created_at: Option<NaiveDateTime>,
    updated_at: Option<NaiveDateTime>,
    jira_url: Option<String>,
    jira_auth_type: Option<String>,
    jira_username: Option<String>,
    jira_api_token_encrypted: Option<String>,
    api_url: Option<String>,
    http_method: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Edit {
    #[serde(rename = "type")]
    kind: Option<String>,
    name: Option<String>,
    enabled: Option<bool>,
    jira_url: Option<String>,
    jira_auth_type: Option<String>,
    jira_username: Option<String>,
    jira_api_token: Option<String>,
    api_url: Option<String>,
    http_method: Option<String>,
    headers: Option<Vec<Header>>,
    request: Option<Request>,
    response: Option<Response>,
    version_mappings: Option<Vec<Mapping>>,
}

#[derive(Clone, Deserialize, Serialize, sqlx::FromRow)]
struct Header {
    #[sqlx(rename = "header_name")]
    key: String,
    #[sqlx(rename = "header_value")]
    value: String,
}

#[derive(Clone, Deserialize, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
struct Request {
    body_template: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
struct Response {
    task_id_path: Option<String>,
    task_type_path: Option<String>,
    task_title_path: Option<String>,
    task_description_path: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
struct Mapping {
    field_name: String,
    field_value: String,
    version_type: String,
}

async fn row<'a>(pool: impl PgExecutor<'a>, id: i64) -> Result<Integration> {
    sqlx::query_as("SELECT * FROM fullrepo_task_integration WHERE id=$1")
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| runtime(format!("Task integration not found: {id}")))
}

struct Details {
    headers: Option<Vec<Header>>,
    request: Option<Request>,
    response: Option<Response>,
    mappings: Vec<Mapping>,
}

async fn details(conn: &mut PgConnection, row: &Integration) -> Result<Details> {
    let (headers, request, response) = if row.kind == "GENERIC" {
        let headers = sqlx::query_as("SELECT header_name,header_value FROM fullrepo_task_integration_headers WHERE task_integration_id=$1 ORDER BY id")
            .bind(row.id).fetch_all(&mut *conn).await?;
        let request = sqlx::query_as("SELECT body_template FROM fullrepo_task_integration_request WHERE task_integration_id=$1")
            .bind(row.id).fetch_optional(&mut *conn).await?;
        let response = sqlx::query_as(
            "SELECT * FROM fullrepo_task_integration_response WHERE task_integration_id=$1",
        )
        .bind(row.id)
        .fetch_optional(&mut *conn)
        .await?;
        (Some(headers), request, response)
    } else {
        (None, None, None)
    };
    let mappings = sqlx::query_as("SELECT field_name,field_value,version_type FROM fullrepo_version_mapping WHERE task_integration_id=$1 ORDER BY id")
        .bind(row.id).fetch_all(conn).await?;
    Ok(Details {
        headers,
        request,
        response,
        mappings,
    })
}

/// Integrations are shared by the whole server and hold credentials (Jira token, request headers),
/// and fetching makes the server send requests: only a platform admin configures, reads or runs them.
fn require_admin(user: &User) -> Result<()> {
    if user.is_admin {
        Ok(())
    } else {
        Err(ApiError::forbidden(
            "Only a platform admin may manage task integrations",
        ))
    }
}

fn wire(row: &Integration, details: &Details) -> Value {
    json!({"id":row.id,"type":row.kind,"name":row.name,"enabled":row.enabled,"createdAt":row.created_at.map(api_date::format),
        "jiraUrl":row.jira_url,"jiraAuthType":row.jira_auth_type,"jiraUsername":row.jira_username,
        "apiUrl":row.api_url,"httpMethod":row.http_method,"headers":details.headers,"request":details.request,
        "response":details.response,"versionMappings":details.mappings})
}

async fn get_integration(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(id): Path<i64>,
) -> Result<Json<Value>> {
    require_admin(&user)?;
    let mut conn = state.pool.acquire().await?;
    let row = row(&mut *conn, id).await?;
    Ok(Json(wire(&row, &details(&mut conn, &row).await?)))
}

async fn list(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
) -> Result<Json<Vec<Value>>> {
    let mut conn = state.pool.acquire().await?;
    let integrations: Vec<Integration> =
        sqlx::query_as("SELECT * FROM fullrepo_task_integration ORDER BY id")
            .fetch_all(&mut *conn)
            .await?;
    let mut result = Vec::with_capacity(integrations.len());
    for integration in integrations {
        let mut item = wire(&integration, &details(&mut conn, &integration).await?);
        // Header values usually carry credentials (`Authorization`); others see only the names.
        if !user.is_admin {
            for header in item["headers"].as_array_mut().into_iter().flatten() {
                header["value"] = json!("");
            }
        }
        result.push(item);
    }
    Ok(Json(result))
}

fn valid_url(input: &str) -> bool {
    let candidate = if input.contains("://") {
        input.to_owned()
    } else {
        format!("http://{input}")
    };
    Url::parse(&candidate).is_ok_and(|url| {
        matches!(url.scheme(), "https" | "http")
            && url.host_str().is_some_and(|host| {
                host.bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
            })
            && url.username().is_empty()
            && url.password().is_none()
    })
}

fn validate(input: &Edit) -> Result<()> {
    let kind = input
        .kind
        .as_deref()
        .ok_or_else(|| ApiError::validation("type", "Integration type is required"))?;
    if !matches!(kind, "JIRA" | "GENERIC") {
        return Err(ApiError::new(
            500,
            "internal_error",
            "Invalid task integration type",
        ));
    }
    let name = input
        .name
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        .ok_or_else(|| ApiError::validation("name", "Integration name is required"))?;
    if !(3..=100).contains(&name.encode_utf16().count()) {
        return Err(ApiError::validation(
            "name",
            "Name must be between 3 and 100 characters",
        ));
    }
    if !name
        .bytes()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'-'))
    {
        return Err(ApiError::validation(
            "name",
            "Name can only contain letters, numbers, underscores and hyphens",
        ));
    }
    for (value, field, limit, label) in [
        (&input.jira_url, "jiraUrl", 255, "JIRA URL"),
        (&input.api_url, "apiUrl", 500, "API URL"),
    ] {
        if let Some(url) = value {
            if url.encode_utf16().count() > limit {
                return Err(ApiError::validation(
                    field,
                    &format!("{label} must not exceed {limit} characters"),
                ));
            }
            if !valid_url(url) {
                return Err(ApiError::validation(
                    field,
                    &format!("{label} must be a valid URL"),
                ));
            }
        }
    }
    if input
        .jira_auth_type
        .as_deref()
        .is_some_and(|auth| !matches!(auth, "BASIC" | "BEARER"))
    {
        return Err(ApiError::validation(
            "jiraAuthType",
            "Auth type must be BASIC or BEARER",
        ));
    }
    if input
        .http_method
        .as_deref()
        .is_some_and(|method| !matches!(method, "GET" | "POST" | "PUT" | "DELETE" | "PATCH"))
    {
        return Err(ApiError::validation(
            "httpMethod",
            "HTTP method must be GET, POST, PUT, DELETE, or PATCH",
        ));
    }
    for (value, field, limit, label) in [
        (&input.jira_username, "jiraUsername", 100, "Username"),
        (&input.jira_api_token, "jiraApiToken", 1000, "API token"),
    ] {
        if value
            .as_ref()
            .is_some_and(|value| value.encode_utf16().count() > limit)
        {
            return Err(ApiError::validation(
                field,
                &format!("{label} must not exceed {limit} characters"),
            ));
        }
    }
    Ok(())
}

async fn create(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Input(input): Input<Edit>,
) -> Result<Json<Value>> {
    require_admin(&user)?;
    validate(&input)?;
    let kind = input.kind.as_deref().unwrap_or_default();
    let jira = kind == "JIRA";
    let name = input.name.as_deref().unwrap_or_default();
    let secret = if jira { encrypt(&state, &input)? } else { None };
    let mut tx = state.pool.begin().await?;
    let created = now();
    let id: i64 = sqlx::query_scalar("INSERT INTO fullrepo_task_integration
        (type,name,enabled,jira_url,jira_auth_type,jira_username,jira_api_token_encrypted,api_url,http_method,created_at,updated_at)
        VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$10) ON CONFLICT(name) DO NOTHING RETURNING id")
        .bind(kind).bind(name).bind(input.enabled.unwrap_or(false))
        .bind(input.jira_url.as_deref().filter(|_| jira)).bind(input.jira_auth_type.as_deref().filter(|_| jira))
        .bind(input.jira_username.as_deref().filter(|_| jira)).bind(secret)
        .bind(input.api_url.as_deref().filter(|_| !jira)).bind(input.http_method.as_deref().filter(|_| !jira)).bind(created)
        .fetch_optional(&mut *tx).await?.ok_or_else(|| runtime(format!("Task integration with name already exists: {name}")))?;
    if !jira {
        if let Some(headers) = input.headers {
            set_headers(&mut tx, id, headers).await?;
        }
        if let Some(request) = input.request {
            sqlx::query("INSERT INTO fullrepo_task_integration_request (task_integration_id,body_template,created_at) VALUES ($1,$2,$3)")
                .bind(id).bind(request.body_template).bind(created).execute(&mut *tx).await?;
        }
        if let Some(response) = input.response {
            sqlx::query("INSERT INTO fullrepo_task_integration_response
                (task_integration_id,task_id_path,task_type_path,task_title_path,task_description_path,created_at) VALUES ($1,$2,$3,$4,$5,$6)")
                .bind(id).bind(response.task_id_path).bind(response.task_type_path).bind(response.task_title_path)
                .bind(response.task_description_path).bind(created).execute(&mut *tx).await?;
        }
    }
    for mapping in input.version_mappings.unwrap_or_default() {
        sqlx::query("INSERT INTO fullrepo_version_mapping (task_integration_id,field_name,field_value,version_type,created_at)
            VALUES ($1,$2,$3,$4,$5)").bind(id).bind(mapping.field_name).bind(mapping.field_value).bind(mapping.version_type).bind(created)
            .execute(&mut *tx).await?;
    }
    let integration = row(&mut *tx, id).await?;
    let value = wire(&integration, &details(&mut tx, &integration).await?);
    tx.commit().await?;
    Ok(Json(value))
}

fn encrypt(state: &AppState, input: &Edit) -> Result<Option<String>> {
    input
        .jira_api_token
        .as_deref()
        .filter(|token| !token.is_empty())
        .map(|token| state.master_key.encrypt(token))
        .transpose()
}

async fn set_headers(conn: &mut PgConnection, id: i64, headers: Vec<Header>) -> Result<()> {
    sqlx::query("DELETE FROM fullrepo_task_integration_headers WHERE task_integration_id=$1")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    for header in headers {
        sqlx::query("INSERT INTO fullrepo_task_integration_headers (task_integration_id,header_name,header_value,created_at)
            VALUES ($1,$2,$3,$4)").bind(id).bind(header.key).bind(header.value).bind(now()).execute(&mut *conn).await?;
    }
    Ok(())
}

async fn update(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(id): Path<i64>,
    Input(input): Input<Edit>,
) -> Result<Json<Value>> {
    require_admin(&user)?;
    let mut tx = state.pool.begin().await?;
    let jira = row(&mut *tx, id).await?.kind == "JIRA";
    let secret = if jira { encrypt(&state, &input)? } else { None };
    sqlx::query("UPDATE fullrepo_task_integration SET name=coalesce($2,name),enabled=coalesce($3,enabled),
        jira_url=coalesce($4,jira_url),jira_auth_type=coalesce($5,jira_auth_type),jira_username=coalesce($6,jira_username),
        jira_api_token_encrypted=coalesce($7,jira_api_token_encrypted),api_url=coalesce($8,api_url),
        http_method=coalesce($9,http_method),updated_at=$10 WHERE id=$1")
        .bind(id).bind(&input.name).bind(input.enabled)
        .bind(input.jira_url.as_deref().filter(|_| jira)).bind(input.jira_auth_type.as_deref().filter(|_| jira))
        .bind(input.jira_username.as_deref().filter(|_| jira)).bind(secret)
        .bind(input.api_url.as_deref().filter(|_| !jira)).bind(input.http_method.as_deref().filter(|_| !jira))
        .bind(now()).execute(&mut *tx).await?;
    if !jira {
        if let Some(headers) = input.headers {
            set_headers(&mut tx, id, headers).await?;
        }
        if let Some(request) = input.request {
            sqlx::query("UPDATE fullrepo_task_integration_request SET body_template=$2 WHERE task_integration_id=$1")
                .bind(id).bind(request.body_template).execute(&mut *tx).await?;
        }
        if let Some(response) = input.response {
            sqlx::query("UPDATE fullrepo_task_integration_response SET task_id_path=coalesce($2,task_id_path),
                task_type_path=coalesce($3,task_type_path),task_title_path=coalesce($4,task_title_path),
                task_description_path=coalesce($5,task_description_path) WHERE task_integration_id=$1")
                .bind(id).bind(response.task_id_path).bind(response.task_type_path).bind(response.task_title_path)
                .bind(response.task_description_path).execute(&mut *tx).await?;
        }
    }
    let integration = row(&mut *tx, id).await?;
    let value = wire(&integration, &details(&mut tx, &integration).await?);
    tx.commit().await?;
    Ok(Json(value))
}

async fn delete(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(id): Path<i64>,
) -> Result<StatusCode> {
    require_admin(&user)?;
    let mut tx = state.pool.begin().await?;
    row(&mut *tx, id).await?;
    for table in [
        "version_mapping",
        "task_integration_headers",
        "task_integration_request",
        "task_integration_response",
    ] {
        sqlx::query(&format!(
            "DELETE FROM fullrepo_{table} WHERE task_integration_id=$1"
        ))
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query("DELETE FROM fullrepo_task_integration WHERE id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Fetch {
    task_ids: Option<Vec<String>>,
}

struct TaskData {
    external_id: Option<String>,
    external_type: Option<String>,
    title: Option<String>,
    description: Option<String>,
}

async fn fetch(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(id): Path<i64>,
    Input(input): Input<Fetch>,
) -> Result<Json<Vec<Value>>> {
    require_admin(&user)?;
    let ids = input
        .task_ids
        .filter(|ids| !ids.is_empty())
        .ok_or_else(|| ApiError::validation("taskIds", "Task IDs list cannot be empty"))?;
    if ids.len() > 100 {
        return Err(ApiError::validation(
            "taskIds",
            "Cannot fetch more than 100 tasks at once",
        ));
    }
    let mut conn = state.pool.acquire().await?;
    let integration = row(&mut *conn, id).await?;
    if !integration.enabled {
        return Err(runtime(format!(
            "Task integration is disabled: {}",
            integration.name
        )));
    }
    let details = details(&mut conn, &integration).await?;
    drop(conn);
    let master = state.master_key.clone();
    let copy = integration.clone();
    // The same outbound rule as webhooks: no private, loopback or link-local targets.
    let allow_private = state.config.fullrepo.webhooks.allow_private;
    let fetched = tokio::task::spawn_blocking(move || {
        let agent = ureq::AgentBuilder::new()
            .redirects(0)
            .timeout(Duration::from_secs(15))
            .resolver(Resolver { allow_private })
            .build();
        let data = if copy.kind == "JIRA" {
            fetch_jira(&agent, &master, &copy, ids)
        } else {
            fetch_generic(&agent, &copy, &details, ids)?
        };
        Ok::<_, ApiError>((data, details))
    })
    .await
    .map_err(ApiError::internal)??;
    let (items, details) = fetched;
    let mut tx = state.pool.begin().await?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let version = item
            .external_type
            .as_ref()
            .and_then(|kind| {
                details
                    .mappings
                    .iter()
                    .find(|mapping| mapping.field_value.eq_ignore_ascii_case(kind))
            })
            .map_or("MINOR", |mapping| &mapping.version_type);
        let (task, created_at, updated_at): (i64,Option<NaiveDateTime>,Option<NaiveDateTime>) =
            sqlx::query_as("INSERT INTO fullrepo_tasks (task_integration_id,external_id,external_type,title,description,version_type,created_at,updated_at)
                VALUES ($1,$2,$3,$4,$5,$6,$7,$7) ON CONFLICT (external_id,task_integration_id) DO UPDATE SET
                external_type=excluded.external_type,title=excluded.title,description=excluded.description,
                version_type=excluded.version_type,updated_at=excluded.updated_at RETURNING id,created_at,updated_at")
            .bind(id).bind(&item.external_id).bind(&item.external_type).bind(&item.title).bind(&item.description).bind(version).bind(now())
            .fetch_one(&mut *tx).await?;
        out.push(json!({"id":task,"externalId":item.external_id,"externalType":item.external_type,"title":item.title,
            "description":item.description,"versionType":version,"taskIntegration":task_integration(&integration,&details),
            "createdAt":created_at.map(api_date::format),"updatedAt":updated_at.map(api_date::format)}));
    }
    tx.commit().await?;
    Ok(Json(out))
}

fn task_integration(row: &Integration, details: &Details) -> Value {
    let mut output = wire(row, details);
    output["updatedAt"] = json!(row.updated_at.map(api_date::format));
    output
}

fn endpoint(raw: Option<&str>) -> Result<Url> {
    let url = Url::parse(raw.unwrap_or_default())
        .map_err(|_| runtime("Failed to fetch tasks: invalid endpoint URL"))?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(runtime("Failed to fetch tasks: invalid endpoint URL"));
    }
    Ok(url)
}

fn request_json(agent: ureq::Request, payload: Option<&str>) -> Result<Value> {
    let result = match payload {
        Some(payload) => agent.send_string(payload),
        None => agent.call(),
    }
    .map_err(|error| {
        let status = match error {
            ureq::Error::Status(status, _) => format!("HTTP {status}"),
            _ => "transport error".to_owned(),
        };
        runtime(format!("Failed to fetch tasks: {status}"))
    })?;
    if !(200..300).contains(&result.status()) {
        return Err(runtime(format!(
            "Failed to fetch tasks: HTTP {}",
            result.status()
        )));
    }
    const LIMIT: u64 = 8 * 1024 * 1024;
    let mut content = Vec::new();
    result
        .into_reader()
        .take(LIMIT + 1)
        .read_to_end(&mut content)
        .map_err(|_| runtime("Failed to read task response"))?;
    if content.len() as u64 > LIMIT {
        return Err(runtime("Task response exceeds 8 MiB"));
    }
    serde_json::from_slice(&content).map_err(|_| runtime("Failed to parse API response"))
}

fn fetch_jira(
    agent: &ureq::Agent,
    master: &MasterKey,
    row: &Integration,
    ids: Vec<String>,
) -> Vec<TaskData> {
    ids.into_iter()
        .filter_map(|id| {
            let result = (|| {
                let mut url = endpoint(row.jira_url.as_deref())?;
                url.path_segments_mut()
                    .map_err(|_| runtime("Invalid Jira URL"))?
                    .pop_if_empty()
                    .extend(["rest", "api", "3", "issue", &id]);
                let mut request = agent
                    .get(url.as_str())
                    .set("Content-Type", "application/json");
                if let Some(auth) = row
                    .jira_auth_type
                    .as_deref()
                    .filter(|auth| matches!(*auth, "BASIC" | "BEARER"))
                {
                    let token = row
                        .jira_api_token_encrypted
                        .as_deref()
                        .map(|secret| master.decrypt(secret))
                        .transpose()?
                        .unwrap_or_else(|| "null".into());
                    let value = if auth == "BASIC" {
                        let name = row.jira_username.as_deref().unwrap_or("null");
                        format!("Basic {}", STANDARD.encode(format!("{name}:{token}")))
                    } else {
                        format!("Bearer {token}")
                    };
                    if value.contains(['\r', '\n', '\0']) {
                        return Err(runtime("Invalid Jira credentials"));
                    }
                    request = request.set("Authorization", &value);
                }
                let issue = request_json(request, None)?;
                Ok::<_, ApiError>(TaskData {
                    external_id: Some(as_text(&issue["key"]).unwrap_or_default()),
                    external_type: Some(
                        as_text(&issue["fields"]["issuetype"]["name"]).unwrap_or_default(),
                    ),
                    title: Some(as_text(&issue["fields"]["summary"]).unwrap_or_default()),
                    description: as_text(&issue["fields"]["description"]),
                })
            })();
            match result {
                Ok(task) => Some(task),
                Err(error) => {
                    tracing::warn!(?error, "Jira issue fetch failed");
                    None
                }
            }
        })
        .collect()
}

fn select<'a>(mut item: &'a Value, path: &str) -> Option<&'a Value> {
    let path = path.trim_start_matches('$').trim_start_matches('.');
    for part in path.split('.').filter(|value| !value.is_empty()) {
        let mut segments = part.split('[');
        if let Some(key) = segments.next().filter(|key| !key.is_empty()) {
            item = item.get(key)?;
        }
        for index in segments {
            let key = index.strip_suffix(']')?;
            item = if let Ok(index) = key.parse::<usize>() {
                item.get(index)?
            } else {
                item.get(key.trim_matches(['\'', '"']))?
            };
        }
    }
    Some(item)
}

fn as_text(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(value) => Some(value.clone()),
        Value::Number(_) | Value::Bool(_) => Some(value.to_string()),
        _ => Some(String::new()),
    }
}

fn fetch_generic(
    agent: &ureq::Agent,
    row: &Integration,
    details: &Details,
    ids: Vec<String>,
) -> Result<Vec<TaskData>> {
    let url = endpoint(row.api_url.as_deref())?;
    let method = row
        .http_method
        .as_deref()
        .ok_or_else(|| runtime("Failed to fetch tasks: missing HTTP method"))?;
    if !matches!(method, "GET" | "POST" | "PUT" | "DELETE" | "PATCH") {
        return Err(runtime("Failed to fetch tasks: invalid HTTP method"));
    }
    let mut request = agent
        .request(method, url.as_str())
        .set("Content-Type", "application/json");
    for header in details.headers.iter().flatten() {
        let name: axum::http::HeaderName = header
            .key
            .parse()
            .map_err(|_| runtime("Invalid integration header name"))?;
        header
            .value
            .parse::<axum::http::HeaderValue>()
            .map_err(|_| runtime("Invalid integration header value"))?;
        request = request.set(name.as_str(), &header.value);
    }
    let body = details
        .request
        .as_ref()
        .and_then(|request| request.body_template.as_ref())
        .map(|template| {
            let ids: Vec<_> = ids
                .iter()
                .map(serde_json::to_string)
                .collect::<std::result::Result<_, _>>()
                .map_err(ApiError::internal)?;
            Ok::<_, ApiError>(template.replace("{taskIds}", &ids.join(",")))
        })
        .transpose()?;
    let document = request_json(request, body.as_deref())?;
    let Some(config) = &details.response else {
        return Ok(Vec::new());
    };
    let id_path = config
        .task_id_path
        .as_deref()
        .ok_or_else(|| runtime("Failed to parse API response: missing task ID path"))?;
    let (items, prefix) = if let Some((path, _)) = id_path.split_once("[*]") {
        let values = select(&document, path)
            .and_then(Value::as_array)
            .ok_or_else(|| runtime("Failed to parse API response"))?;
        (values.as_slice(), Some(format!("{path}[*]")))
    } else {
        (std::slice::from_ref(&document), None)
    };
    let get = |item: &Value, path: Option<&str>| {
        let path = path?;
        let relative = prefix
            .as_ref()
            .and_then(|prefix| path.strip_prefix(prefix))
            .unwrap_or(path);
        select(item, relative).and_then(as_text)
    };
    Ok(items
        .iter()
        .map(|item| TaskData {
            external_id: get(item, Some(id_path)),
            external_type: get(item, config.task_type_path.as_deref()),
            title: get(item, config.task_title_path.as_deref()),
            description: get(item, config.task_description_path.as_deref()),
        })
        .collect())
}
