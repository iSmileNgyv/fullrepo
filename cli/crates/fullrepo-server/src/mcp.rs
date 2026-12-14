mod tools;

use crate::{audit, auth::User, config::Mcp, error::ApiError, AppState};
use axum::{
    body::Bytes,
    extract::{rejection::BytesRejection, DefaultBodyLimit, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use serde_json::{json, Value};
use tools::{capped_text, registry, workspace};

pub(crate) struct ProtocolVersion {
    name: &'static str,
    repository_objects: bool,
}

const VERSIONS: &[ProtocolVersion] = &[
    ProtocolVersion {
        name: "2025-06-18",
        repository_objects: true,
    },
    ProtocolVersion {
        name: "2025-03-26",
        repository_objects: false,
    },
    ProtocolVersion {
        name: "2025-11-25",
        repository_objects: true,
    },
];
const PRIMARY_VERSION: &ProtocolVersion = &VERSIONS[0];
const HEADER_FALLBACK: &ProtocolVersion = &VERSIONS[1];
/// What each tool is for, sent once at initialize. Options, not a required order.
const INSTRUCTIONS: &str = concat!(
    "FullRepo tools work on the repositories you have access to. repo is a key from list_repositories; ref defaults to the default branch. ",
    "Most tools are read-only; write tools use REST permissions. Answers over the response limit come back truncated: narrow the request.\n",
    "Which tool for what (options, not a required order; use the tools that fit the task):\n",
    "- overview and team knowledge: get_project_context, get_repo_map, list_docs, read_doc\n",
    "- find: search (code, paths, symbols, docs, commits, findings, pulls, tasks, releases), get_tree, get_file_outline\n",
    "- read code: read_file; read_files for several files, ranges or whole symbols by name\n",
    "- relations: get_dependencies (one file), find_references (one symbol), get_impact (what a change can break). ",
    "Links marked candidate are guesses; dynamic or not analyzed files may have dependencies the graph cannot see\n",
    "- history: list_commits, get_commit, compare, list_branches\n",
    "- since you last looked: keep the hashes and commit you got; check_freshness, get_changes_since and read_file knownHash ",
    "return only what changed; get_code_context gives facts for a set of files within a size budget\n",
    "- rules and reviews: get_rules (before changing code), list_pulls, get_pull, get_pull_checks. ",
    "AI actors cannot approve pull requests; a human must\n",
    "- change code: create_branch, commit_files (edits or whole files as plain text, one atomic commit), then create_pull; ",
    "read get_rules first, and keep the tip you read as expectedParentCommit\n",
    "- findings: list_findings, get_finding, report_finding, confirm_finding, update_finding_status\n",
    "- docs: write_doc, mark_doc_outdated. Reports: get_repo_stats, then write_report using only those numbers\n",
    "- task tokens: get_task_scope (your branch and writable paths), finish_task (end the task with a summary); get_task shows any task\n",
    "- hand over or continue work across AI clients: save_checkpoint after every meaningful milestone (files written, tests run, ",
    "a command started), not only at the end: a client can stop without warning; get_checkpoint (with freshness) to continue; ",
    "list_checkpoints for history. The user picks the client; trust freshness, not the old summary\n",
    "- automations: list_automation_runs, claim_automation_run, complete_automation_run",
);
const METADATA: &str = "/.well-known/oauth-protected-resource";

#[derive(Clone)]
pub(crate) struct InternalUser(User);

impl InternalUser {
    pub(crate) fn user(&self) -> &User {
        &self.0
    }
}

pub fn routes(config: &Mcp) -> Router<AppState> {
    Router::new().route(
        "/mcp",
        post(handle).layer(DefaultBodyLimit::max(config.max_request_bytes)),
    )
}

pub fn public_routes() -> Router<AppState> {
    Router::new()
        .route(METADATA, get(metadata))
        .route("/.well-known/oauth-protected-resource/mcp", get(metadata))
}

fn public_base(state: &AppState) -> &str {
    state
        .config
        .fullrepo
        .auth
        .public_base_url
        .trim_end_matches('/')
}

async fn metadata(State(state): State<AppState>) -> Json<Value> {
    let config = &state.config.fullrepo;
    Json(json!({"resource":format!("{}/mcp", public_base(&state)),
        "authorization_servers":[config.auth.issuer.trim_end_matches('/')],
        "bearer_methods_supported":["header"],"scopes_supported":config.mcp.scopes_supported,
        "resource_name":"FullRepo"}))
}

pub(crate) enum Challenge {
    MissingToken,
    InvalidToken,
    InsufficientScope,
}

pub(crate) fn challenge(state: &AppState, challenge: Challenge) -> HeaderValue {
    let base = public_base(state).replace('"', "%22").replace('\\', "%5C");
    let metadata = format!("resource_metadata=\"{base}{METADATA}/mcp\"");
    let value = match challenge {
        Challenge::MissingToken => format!("Bearer {metadata}"),
        Challenge::InvalidToken => format!("Bearer {metadata}, error=\"invalid_token\""),
        Challenge::InsufficientScope => format!(
            "Bearer error=\"insufficient_scope\", scope=\"{}\", {metadata}",
            state.config.fullrepo.mcp.required_scope
        ),
    };
    HeaderValue::from_str(&value).unwrap_or_else(|_| HeaderValue::from_static("Bearer"))
}

fn accepts_json(headers: &HeaderMap) -> bool {
    if !headers.contains_key(header::ACCEPT) {
        return true;
    }
    let mut best: Option<(u8, f32)> = None;
    for item in headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|header| header.to_str().ok())
        .flat_map(|header| header.split(','))
    {
        let mut parts = item.split(';');
        let media = parts.next().unwrap_or_default().trim();
        let specificity = if media.eq_ignore_ascii_case("application/json") {
            2
        } else if media.eq_ignore_ascii_case("application/*") {
            1
        } else if media == "*/*" {
            0
        } else {
            continue;
        };
        let quality = parts
            .find_map(|param| {
                let (name, value) = param.split_once('=')?;
                name.trim().eq_ignore_ascii_case("q").then(|| {
                    value
                        .trim()
                        .parse::<f32>()
                        .ok()
                        .filter(|q| (0.0..=1.0).contains(q))
                        .unwrap_or(0.0)
                })
            })
            .unwrap_or(1.0);
        if best.is_none_or(|(current, q)| {
            specificity > current || (specificity == current && quality > q)
        }) {
            best = Some((specificity, quality));
        }
    }
    best.is_some_and(|(_, quality)| quality > 0.0)
}

fn rpc_error(id: &Value, status: StatusCode, code: i32, message: &str) -> Response {
    (
        status,
        Json(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})),
    )
        .into_response()
}

fn version(name: &str) -> Option<&'static ProtocolVersion> {
    VERSIONS.iter().find(|version| version.name == name)
}

pub(crate) fn protocol(headers: &HeaderMap) -> Option<&'static ProtocolVersion> {
    let mut versions = headers.get_all("mcp-protocol-version").iter();
    match versions.next() {
        None => Some(HEADER_FALLBACK),
        Some(value) => value
            .to_str()
            .ok()
            .filter(|_| versions.next().is_none())
            .and_then(version),
    }
}

pub(crate) fn unsupported_version() -> Response {
    rpc_error(
        &Value::Null,
        StatusCode::BAD_REQUEST,
        -32600,
        "Unsupported MCP-Protocol-Version",
    )
}

async fn handle(
    State(state): State<AppState>,
    Extension(router): Extension<Router>,
    Extension(user): Extension<User>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let Some(protocol) = protocol(&headers) else {
        return unsupported_version();
    };
    if !accepts_json(&headers) {
        return ApiError::new(406, "not_acceptable", "Accept must allow application/json")
            .into_response();
    }
    let body = match body {
        Ok(body) => body,
        Err(error) => {
            let status = error.status();
            let code = if status == StatusCode::PAYLOAD_TOO_LARGE {
                "payload_too_large"
            } else {
                "invalid_request"
            };
            return ApiError::new(status.as_u16(), code, error.body_text()).into_response();
        }
    };
    let error = |id, code, message| rpc_error(id, StatusCode::OK, code, message);
    let Ok(request) = serde_json::from_slice::<Value>(&body) else {
        return error(&Value::Null, -32700, "Parse error");
    };
    let method = request["method"].as_str();
    let id = request.get("id");
    if request["jsonrpc"] != "2.0"
        || method.is_none()
        || id.is_some_and(|id| !(id.is_string() || id.is_number()))
    {
        return error(&Value::Null, -32600, "Invalid request");
    }
    let method = method.unwrap();
    let params = &request["params"];
    if method != "tools/call"
        && request
            .get("params")
            .is_some_and(|params| !(params.is_object() || params.is_array()))
    {
        return error(&Value::Null, -32600, "Invalid request");
    }
    if id.is_none() && method != "tools/call" {
        return StatusCode::ACCEPTED.into_response();
    }
    let structured_objects = protocol.repository_objects;
    let result = match method {
        "initialize" => {
            let version = params["protocolVersion"]
                .as_str()
                .and_then(version)
                .unwrap_or(PRIMARY_VERSION);
            let mut instructions = INSTRUCTIONS.to_owned();
            if state.config.fullrepo.runners.enabled {
                instructions.push_str(workspace::INSTRUCTIONS);
            }
            json!({"protocolVersion":version.name,"capabilities":{"tools":{"listChanged":false}},
                "serverInfo":{"name":"fullrepo","version":env!("CARGO_PKG_VERSION")},
                "instructions":instructions})
        }
        "ping" => json!({}),
        "tools/list" => {
            if request
                .get("params")
                .is_some_and(|params| !params.is_object())
                || params.get("cursor").is_some()
            {
                return error(
                    id.unwrap(),
                    -32602,
                    "Invalid tools/list cursor or parameters",
                );
            }
            let tools: Vec<_> = registry(&state)
                .map(|tool| tool.wire(structured_objects))
                .collect();
            json!({"tools":tools})
        }
        "tools/call" => {
            let result = call(&state, &router, &user, params, structured_objects).await;
            if matches!(&result, Err(failure) if failure.code == "rate_limited") {
                return rpc_error(
                    id.unwrap_or(&Value::Null),
                    StatusCode::TOO_MANY_REQUESTS,
                    -32000,
                    "rate_limited",
                );
            }
            let Some(id) = id else {
                return StatusCode::ACCEPTED.into_response();
            };
            match result {
                Ok(value) => value,
                Err(failure) if failure.code == "invalid_params" => {
                    return error(id, -32602, &failure.message);
                }
                Err(failure) => {
                    let limit = state.config.fullrepo.mcp.max_response_bytes;
                    let message = format!("{}: {}", failure.code, failure.message);
                    let text = capped_text(&message, limit);
                    let mut result = json!({"content":[{"type":"text","text":text}],
                        "structuredContent":{"error":failure.code,"truncated":message.len()>limit},"isError":true});
                    if let Some(head) = failure.current_head {
                        result["structuredContent"]["currentHead"] = json!(head);
                    }
                    if let Some(version) = failure.current_version {
                        result["structuredContent"]["currentVersion"] = json!(version);
                    }
                    result
                }
            }
        }
        _ => return error(id.unwrap(), -32601, "Method not found"),
    };
    Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response()
}

async fn admit(state: &AppState, user_id: i64, token_id: Option<i64>) -> sqlx::Result<bool> {
    let accepted: Option<i64> = sqlx::query_scalar(
        "INSERT INTO fullrepo_mcp_call_windows (window_start,is_token,caller_id,calls)
         VALUES (date_trunc('minute', statement_timestamp()), $1, $2, 1)
         ON CONFLICT (window_start,is_token,caller_id) DO UPDATE
         SET calls=fullrepo_mcp_call_windows.calls+1
         WHERE fullrepo_mcp_call_windows.calls < $3
         RETURNING calls",
    )
    .bind(token_id.is_some())
    .bind(token_id.unwrap_or(user_id))
    .bind(i64::from(state.config.fullrepo.mcp.calls_per_minute))
    .fetch_optional(&state.pool)
    .await?;
    Ok(accepted.is_some())
}

async fn call(
    state: &AppState,
    router: &Router,
    user: &User,
    params: &Value,
    structured_objects: bool,
) -> Result<Value, Failure> {
    let name = params["name"].as_str().unwrap_or_default();
    let empty = json!({});
    let args = params.get("arguments").unwrap_or(&empty);
    let tool = registry(state).find(|tool| tool.name == name && tool.accepts(args));
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(state.mcp_timeout, async {
        if !admit(state, user.user_id, user.token_id)
            .await
            .map_err(Failure::internal)?
        {
            return Err(Failure::new(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                "Too many tool calls",
            ));
        }
        let Some(tool) = tool else {
            return Err(Failure::new(
                StatusCode::BAD_REQUEST,
                "invalid_params",
                "Unknown tool or invalid arguments",
            ));
        };
        if !tool.read_only && !tool.write_enabled {
            return Err(Failure::new(
                StatusCode::FORBIDDEN,
                "read_only",
                "Only read-only or write-enabled tools may be called",
            ));
        }
        tool.run(state, router, user, args, structured_objects)
            .await
    })
    .await
    .unwrap_or_else(|_| {
        Err(Failure::new(
            StatusCode::GATEWAY_TIMEOUT,
            "timeout",
            "Tool call timed out",
        ))
    });

    let (status, reason) = result
        .as_ref()
        .err()
        .map_or((StatusCode::OK, None), |error| {
            (error.status, Some(error.code))
        });
    let clean = |text: &str| text.replace('\0', "\u{fffd}");
    let repo = args["repo"].as_str().filter(|key| !key.contains('\0'));
    let target = clean(name);
    // O1: how long the call took on the server, for measuring real AI sessions.
    let mut details = json!({"tool":target,"durationMs":started.elapsed().as_millis() as u64});
    if tool.is_some() {
        for key in ["ref", "path", "id", "workspaceId", "executionId", "batchId"] {
            if let Some(value) = args.get(key) {
                details[key] = value
                    .as_str()
                    .map_or_else(|| value.clone(), |text| json!(clean(text)));
            }
        }
    }
    if tool.is_some_and(|tool| !tool.read_only) {
        for key in [
            "branch",
            "branchName",
            "from",
            "sourceBranch",
            "targetBranch",
        ] {
            if let Some(text) = args[key].as_str() {
                details[key] = json!(clean(text));
            }
        }
        // Which files a commit touched or tried to touch; never their content.
        if let Some(changes) = args["changes"].as_array() {
            let paths = changes.iter().filter_map(|change| change["path"].as_str());
            details["paths"] = paths.take(20).map(clean).collect();
            details["changes"] = json!(changes.len());
        }
        // How many commands a batch asked for; never the commands.
        if let Some(steps) = args["steps"].as_array() {
            details["steps"] = json!(steps.len());
        }
        // O2/O3: how many file operations; the paths are in the workspace.files.apply event.
        if let Some(operations) = args["operations"].as_array() {
            details["operations"] = json!(operations.len());
        }
    }
    audit::mcp_call(&state.pool, user, repo, &target, status, reason, details).await;
    result
}

struct Failure {
    status: StatusCode,
    code: &'static str,
    message: String,
    current_version: Option<i64>,
    current_head: Option<String>,
}

impl Failure {
    fn new(status: StatusCode, code: &'static str, message: &str) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            current_version: None,
            current_head: None,
        }
    }

    fn internal(error: impl std::fmt::Display) -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            ApiError::internal(error).code(),
            "Internal server error",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{to_bytes, Body},
        extract::Request,
    };
    use tower::ServiceExt;

    #[tokio::test]
    async fn app_router_enforces_mcp_transport_and_authentication() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused@127.0.0.1/unused")
            .unwrap();
        let mut config = crate::config::Config::default();
        config.fullrepo.mcp.max_request_bytes = 128;
        config.fullrepo.mcp.scopes_supported = vec!["custom-mcp".into()];
        let router = AppState::new(pool, config).unwrap().router().unwrap();
        let unauthenticated = router
            .clone()
            .oneshot(Request::post("/mcp").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            unauthenticated.headers()["www-authenticate"],
            format!(
                "Bearer resource_metadata=\"{}{METADATA}/mcp\"",
                crate::config::Config::default()
                    .fullrepo
                    .auth
                    .public_base_url
                    .trim_end_matches('/')
            )
        );
        let response = router
            .clone()
            .oneshot(Request::get(METADATA).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let meta: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 1024).await.unwrap()).unwrap();
        assert_eq!(meta["scopes_supported"], json!(["custom-mcp"]));
        for method in ["GET", "DELETE"] {
            let response = router
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri("/mcp")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        }
        let user = User {
            user_id: 1,
            user_uid: "unit-test".into(),
            email: "unit@example.test".into(),
            display_name: None,
            is_admin: false,
            token_id: Some(2),
            credential_fingerprint: None,
            token_name: None,
            token_prefix: None,
            actor_kind: crate::auth::ActorKind::Ai,
            agent: None,
            task_branch: None,
            task_repository_id: Some(3),
            auth_method: crate::auth::Via::Pat,
            auth_expires_at: None,
            session_id: None,
        };
        for (name, value, body, status) in [
            (
                "mcp-protocol-version",
                "2099-01-01",
                "",
                StatusCode::BAD_REQUEST,
            ),
            (
                "accept",
                "text/event-stream",
                "",
                StatusCode::NOT_ACCEPTABLE,
            ),
            (
                "accept",
                "application/json",
                &" ".repeat(129),
                StatusCode::PAYLOAD_TOO_LARGE,
            ),
        ] {
            let mut request = Request::post("/mcp")
                .header(name, value)
                .body(Body::from(body.to_owned()))
                .unwrap();
            request.extensions_mut().insert(InternalUser(user.clone()));
            assert_eq!(
                router.clone().oneshot(request).await.unwrap().status(),
                status
            );
        }
        let mut request = Request::post("/mcp")
            .body(Body::from(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#))
            .unwrap();
        request.extensions_mut().insert(InternalUser(user));
        let response = router.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({"jsonrpc":"2.0","id":1,"result":{}})
        );
    }
}
