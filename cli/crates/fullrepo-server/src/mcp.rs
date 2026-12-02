use crate::{
    audit,
    auth::User,
    error::{ApiError, ErrorMetadata},
    files::ContentRef,
    AppState,
};
use axum::{
    body::{to_bytes, Body, Bytes},
    extract::{Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
    Extension, Json, Router,
};
use serde_json::{json, Map, Value};
use std::{fmt::Write, sync::LazyLock};
use tower::ServiceExt;
use url::form_urlencoded;

const REPOSITORIES: &str = "/api/repositories";
const TEXT_LIMIT: usize = 256 * 1024;

#[derive(Clone)]
pub(crate) struct InternalUser(User);

impl InternalUser {
    pub(crate) fn user(&self) -> &User {
        &self.0
    }
}

pub fn routes() -> Router<AppState> {
    Router::new().route("/mcp", post(handle))
}

static TOOLS: LazyLock<[Value; 9]> = LazyLock::new(|| {
    let string = json!({"type":"string"});
    let segment = json!({"type":"string","minLength":1});
    [
        tool(
            "list_repositories",
            "List repositories visible to the caller.",
            &[],
            json!({}),
        ),
        tool(
            "get_tree",
            "Browse entries at a ref and repository path.",
            &["repo"],
            json!({"repo":segment,"ref":string,"path":string}),
        ),
        tool(
            "read_file",
            "Read a repository file at a ref.",
            &["repo", "path"],
            json!({"repo":segment,"path":segment,"ref":string}),
        ),
        tool(
            "list_commits",
            "Walk commit history from a branch tip or commit.",
            &["repo"],
            json!({"repo":segment,"branch":string,"fromCommit":string,
                "limit":{"type":"integer","minimum":1,"maximum":100,"default":30}}),
        ),
        tool(
            "get_commit",
            "Inspect a commit or tag, optionally including its diff.",
            &["repo", "id"],
            json!({"repo":segment,"id":segment,"patch":{"type":"boolean","default":false}}),
        ),
        tool(
            "compare",
            "Compare two refs and inspect their changes.",
            &["repo", "base", "head"],
            json!({"repo":segment,"base":string,"head":string,"patch":{"type":"boolean","default":true}}),
        ),
        tool(
            "list_branches",
            "List repository branches and their tips.",
            &["repo"],
            json!({"repo":segment}),
        ),
        tool(
            "list_pulls",
            "List pull requests, optionally filtered by status.",
            &["repo"],
            json!({"repo":segment,"status":{"type":"string","enum":["open","closed","merged"]}}),
        ),
        tool(
            "get_pull",
            "Look up a pull request by its numeric ID.",
            &["repo", "id"],
            json!({"repo":segment,"id":{"type":"integer"}}),
        ),
    ]
});

fn tool(name: &str, description: &str, required: &[&str], properties: Value) -> Value {
    json!({"name":name,"description":description,
        "inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false},
        "annotations":{"readOnlyHint":true,"openWorldHint":false}})
}

fn rpc_error(id: &Value, code: i32, message: &str) -> Response {
    Json(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})).into_response()
}

async fn handle(
    State(state): State<AppState>,
    Extension(router): Extension<Router>,
    Extension(user): Extension<User>,
    body: Bytes,
) -> Response {
    let Ok(request) = serde_json::from_slice::<Value>(&body) else {
        return rpc_error(&Value::Null, -32700, "Parse error");
    };
    let method = request["method"].as_str();
    let id = request.get("id");
    if request["jsonrpc"] != "2.0"
        || method.is_none()
        || id.is_some_and(|id| !(id.is_string() || id.is_number() || id.is_null()))
    {
        return rpc_error(&Value::Null, -32600, "Invalid request");
    }
    let method = method.unwrap();
    let params = &request["params"];
    if method != "tools/call"
        && request
            .get("params")
            .is_some_and(|params| !(params.is_object() || params.is_array()))
    {
        return rpc_error(&Value::Null, -32600, "Invalid request");
    }
    if id.is_none() && method != "tools/call" {
        return StatusCode::ACCEPTED.into_response();
    }
    let result = match method {
        "initialize" => {
            let version = params["protocolVersion"]
                .as_str()
                .filter(|version| matches!(*version, "2025-11-25" | "2025-06-18" | "2025-03-26"))
                .unwrap_or("2025-06-18");
            json!({"protocolVersion":version,"capabilities":{"tools":{"listChanged":false}},
                "serverInfo":{"name":"fullrepo","version":env!("CARGO_PKG_VERSION")},
                "instructions":"FullRepo tools are read-only and scoped to the caller's repository access."})
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools":*TOOLS}),
        "tools/call" => {
            let result = call(&state, &router, &user, params).await;
            let Some(id) = id else {
                return StatusCode::ACCEPTED.into_response();
            };
            match result {
                Some(result) => result,
                None => return rpc_error(id, -32602, "Unknown tool or invalid arguments"),
            }
        }
        _ => return rpc_error(id.unwrap(), -32601, "Method not found"),
    };
    Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response()
}

fn matches_schema(name: &str, args: &Value) -> bool {
    let Some(schema) = TOOLS.iter().find(|tool| tool["name"] == name) else {
        return false;
    };
    let Some(args) = args.as_object() else {
        return false;
    };
    let schema = &schema["inputSchema"];
    schema["required"]
        .as_array()
        .unwrap()
        .iter()
        .all(|key| args.contains_key(key.as_str().unwrap()))
        && args.iter().all(|(key, value)| {
            let field = &schema["properties"][key];
            match field["type"].as_str() {
                Some("string") => value.as_str().is_some_and(|text| {
                    (!text.is_empty() || field["minLength"].is_null())
                        && field["enum"]
                            .as_array()
                            .is_none_or(|allowed| allowed.contains(value))
                }),
                Some("integer") => value.as_i64().is_some_and(|n| {
                    n >= field["minimum"].as_i64().unwrap_or(i64::MIN)
                        && n <= field["maximum"].as_i64().unwrap_or(i64::MAX)
                }),
                Some("boolean") => value.is_boolean(),
                _ => false,
            }
        })
}

async fn call(state: &AppState, router: &Router, user: &User, params: &Value) -> Option<Value> {
    let name = params["name"].as_str().unwrap_or_default();
    let empty = json!({});
    let args = params.get("arguments").unwrap_or(&empty);
    let valid = matches_schema(name, args);
    let result = if valid {
        run(state, router, user, name, args).await
    } else {
        Err(Failure {
            status: StatusCode::BAD_REQUEST,
            code: "invalid_params",
            message: "Unknown tool or invalid arguments".into(),
        })
    };
    let clean = |text: &str| text.replace('\0', "\u{fffd}");
    let repo = args["repo"].as_str().filter(|key| !key.contains('\0'));
    let mut details = json!({"tool":clean(name)});
    if valid {
        for key in ["ref", "path", "id"] {
            if let Some(value) = args.get(key) {
                details[key] = value
                    .as_str()
                    .map_or_else(|| value.clone(), |text| json!(clean(text)));
            }
        }
    }
    let (status, reason) = match &result {
        Ok(_) => (StatusCode::OK, None),
        Err(error) => (error.status, Some(error.code)),
    };
    audit::mcp_call(
        &state.pool,
        user,
        repo,
        &clean(name),
        status,
        reason,
        details,
    )
    .await;
    valid.then(|| match result {
        Ok(result) => result,
        Err(error) => {
            let text = capped_text(&format!("{}: {}", error.code, error.message));
            json!({"content":[{"type":"text","text":text}],"isError":true})
        }
    })
}

fn segment(text: &str) -> String {
    let mut encoded = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

async fn run(
    state: &AppState,
    router: &Router,
    user: &User,
    name: &str,
    args: &Value,
) -> Result<Value, Failure> {
    let get = |path| dispatch(router, user, path);
    if name == "list_repositories" {
        let value = if let Some(id) = user.task_repository_id {
            let key: Option<String> =
                sqlx::query_scalar("SELECT repo_key FROM fullrepo_repositories WHERE id=$1")
                    .bind(id)
                    .fetch_optional(&state.pool)
                    .await
                    .map_err(Failure::internal)?;
            let key = key.ok_or_else(|| Failure {
                status: StatusCode::NOT_FOUND,
                code: "repository_not_found",
                message: "Task repository not found".into(),
            })?;
            let value = get(format!("{REPOSITORIES}/{}/info", segment(&key)))
                .await?
                .json()?;
            json!([value])
        } else {
            get(REPOSITORIES.to_owned()).await?.json()?
        };
        return Ok(json_result(value));
    }

    let string = |key: &str| args[key].as_str().unwrap_or_default();
    let repo = format!("{REPOSITORIES}/{}", segment(string("repo")));
    let mut pairs = Map::new();
    let (path, fields): (String, &[&str]) = match name {
        "get_tree" => (format!("{repo}/tree"), &["ref", "path"]),
        "read_file" => (
            format!("{repo}/content/{}", segment(string("path"))),
            &["ref"],
        ),
        "list_commits" => {
            pairs.insert("limit".into(), json!(30));
            (
                format!("{repo}/commits"),
                &["branch", "limit", "fromCommit"],
            )
        }
        "get_commit" => (format!("{repo}/commits/{}", segment(string("id"))), &[]),
        "compare" => {
            pairs.insert("patch".into(), json!(true));
            (format!("{repo}/compare"), &["base", "head", "patch"])
        }
        "list_branches" => (format!("{repo}/branches"), &[]),
        "list_pulls" => (format!("{repo}/pull-requests"), &["status"]),
        "get_pull" => (format!("{repo}/pull-requests/{}", args["id"]), &[]),
        _ => unreachable!("validated tool"),
    };
    for &field in fields {
        if let Some(value) = args.get(field) {
            pairs.insert(field.into(), value.clone());
        }
    }
    let query = form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs.iter().map(|(key, value)| {
            (
                key,
                value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_owned),
            )
        }))
        .finish();
    let uri = if query.is_empty() {
        path
    } else {
        format!("{path}?{query}")
    };
    let response = get(uri).await?;
    if name == "read_file" {
        return Ok(file_result(response, string("path")));
    }
    let mut value = response.json()?;
    if name == "get_commit" {
        let commit = value
            .as_object_mut()
            .ok_or_else(|| Failure::internal("commit response is not an object"))?;
        commit.remove("fileEntries");
        if args["patch"] == true {
            let id = commit
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| Failure::internal("commit response has no ID"))?;
            let path = format!("{repo}/commits/{}/diff?patch=true", segment(id));
            commit.insert("diff".into(), get(path).await?.json()?);
        }
    }
    Ok(json_result(value))
}

struct Failure {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl Failure {
    fn internal(error: impl std::fmt::Display) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            code: ApiError::internal(error).code(),
            message: "Internal server error".into(),
        }
    }
}

struct ReadResponse {
    body: Bytes,
    reference: Option<String>,
    commit: Option<String>,
}

impl ReadResponse {
    fn json(self) -> Result<Value, Failure> {
        serde_json::from_slice(&self.body).map_err(Failure::internal)
    }
}

async fn dispatch(router: &Router, user: &User, path: String) -> Result<ReadResponse, Failure> {
    let mut request = Request::builder()
        .uri(path)
        .body(Body::empty())
        .map_err(Failure::internal)?;
    request.extensions_mut().insert(InternalUser(user.clone()));
    let response = router.clone().oneshot(request).await.unwrap();
    let (parts, body) = response.into_parts();
    let body = to_bytes(body, usize::MAX)
        .await
        .map_err(Failure::internal)?;
    if !parts.status.is_success() {
        let error = serde_json::from_slice::<Value>(&body).unwrap_or_default();
        return Err(Failure {
            status: parts.status,
            code: parts
                .extensions
                .get::<ErrorMetadata>()
                .map_or("http_error", |error| error.code),
            message: error["message"]
                .as_str()
                .unwrap_or_else(|| parts.status.canonical_reason().unwrap_or("Request failed"))
                .to_owned(),
        });
    }
    Ok(ReadResponse {
        body,
        reference: parts
            .extensions
            .get::<ContentRef>()
            .map(|reference| reference.0.clone()),
        commit: parts
            .headers
            .get("x-fullrepo-commit")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned),
    })
}

fn success(text: &str, value: Value) -> Value {
    json!({"content":[{"type":"text","text":text}],"structuredContent":value,"isError":false})
}

fn capped_text(text: &str) -> String {
    const NOTE: &str = "\n[Output truncated]";
    if text.len() <= TEXT_LIMIT {
        return text.to_owned();
    }
    let end = text.floor_char_boundary(TEXT_LIMIT - NOTE.len());
    format!("{}{NOTE}", &text[..end])
}

fn json_result(value: Value) -> Value {
    let text = value.to_string();
    if text.len() > TEXT_LIMIT {
        return success(&capped_text(&text), json!({"truncated":true}));
    }
    success(&text, value)
}

fn file_result(response: ReadResponse, path: &str) -> Value {
    let size = response.body.len();
    let text = std::str::from_utf8(&response.body)
        .ok()
        .filter(|text| !text.contains('\0'));
    let meta = json!({"path":path,"ref":response.reference,"commit":response.commit,"size":size,
        "truncated":text.is_some() && size > TEXT_LIMIT});
    match text {
        Some(text) => success(
            &text[..text.floor_char_boundary(TEXT_LIMIT.min(size))],
            meta,
        ),
        None => success(&format!("Binary file, {size} bytes"), meta),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn app_router_enforces_mcp_transport_and_authentication() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused@127.0.0.1/unused")
            .unwrap();
        let router = AppState::new(pool, crate::config::Config::default())
            .unwrap()
            .router()
            .unwrap();
        let unauthenticated = router
            .clone()
            .oneshot(Request::post("/mcp").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(unauthenticated.headers()["www-authenticate"], "Bearer");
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
            token_name: None,
            token_prefix: None,
            actor_kind: crate::auth::ActorKind::Ai,
            agent: None,
            task_repository_id: Some(3),
            auth_method: crate::auth::Via::Pat,
        };
        let mut request = Request::post("/mcp")
            .body(Body::from(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#))
            .unwrap();
        request.extensions_mut().insert(InternalUser(user));
        let response = router.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), TEXT_LIMIT).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({"jsonrpc":"2.0","id":1,"result":{}})
        );
    }

    #[test]
    fn caps_text_at_a_utf8_boundary_with_a_truncation_line() {
        let text = "é".repeat(TEXT_LIMIT);
        let capped = capped_text(&text);
        assert!(capped.len() <= TEXT_LIMIT);
        assert!(capped.ends_with("\n[Output truncated]"));
        assert!(text.starts_with(capped.lines().next().unwrap()));
    }

    #[tokio::test]
    async fn path_arguments_stay_inside_their_router_parameters() {
        use axum::{extract::Path, routing::get};

        let router =
            Router::new().route(
                "/api/repositories/{repo}/content/{*path}",
                get(|Path((repo, path)): Path<(String, String)>| async move {
                    Json(json!([repo, path]))
                }),
            );
        let repo = "x/a";
        let path = "dir/../a +%?#.txt";
        let uri = format!("{REPOSITORIES}/{}/content/{}", segment(repo), segment(path));
        let response = router
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let body = to_bytes(response.into_body(), TEXT_LIMIT).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!([repo, path])
        );
    }
}
