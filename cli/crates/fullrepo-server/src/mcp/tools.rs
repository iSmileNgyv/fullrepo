use super::{Failure, InternalUser};
use crate::{
    auth::User, error::ErrorMetadata, files::ContentRef, pulls::PullPage, repositories::Access,
    AppState,
};
use axum::{
    body::{to_bytes, Body, Bytes},
    extract::Request,
    http::{Method, StatusCode},
    Router,
};
use serde_json::{json, Value};
use std::{fmt::Write, sync::LazyLock};
use tower::ServiceExt;
use url::form_urlencoded;

const REPOSITORIES: &str = "/api/repositories";
const TREE_LIMIT: usize = 1000;

#[derive(Clone, Copy)]
enum Shape {
    Json,
    Repositories,
    Tree,
    File,
    History,
    Commit,
    Pulls,
}

struct Rest {
    method: Method,
    path: &'static str,
    path_arg: Option<&'static str>,
    query: &'static [&'static str],
    shape: Shape,
}

pub(super) struct Tool {
    pub name: &'static str,
    description: &'static str,
    input_schema: Value,
    output_schema: Value,
    // REST handlers enforce this permission on each dispatch.
    permission: Option<Access>,
    pub read_only: bool,
    destructive: bool,
    rest: Rest,
}

pub(super) static TOOLS: LazyLock<[Tool; 9]> = LazyLock::new(|| {
    let string = json!({"type":"string"});
    let segment = json!({"type":"string","minLength":1});
    let array = json!({"type":"array","items":{"type":"object"}});
    let nullable_string = json!({"anyOf":[{"type":"string"},{"type":"null"}]});
    let integer = json!({"type":"integer"});
    let page_size = json!({"type":"integer","minimum":1,"maximum":100,"default":30});
    let mut get_commit = read(
        "get_commit",
        "Inspect the commit at a branch, tag, or commit ID and optionally include its diff.",
        ("/commits/", Some("ref"), &[], Shape::Commit),
        (
            &["repo"],
            json!({"repo":segment,
                "ref":{"type":"string","minLength":1,"description":"Branch name, tag name, or commit ID."},
                "id":{"type":"string","minLength":1,"description":"Legacy alias for ref."},
                "patch":{"type":"boolean","default":false}}),
        ),
        (&["id"], json!({"id":string,"diff":{"type":"object"}})),
    );
    get_commit.input_schema["oneOf"] = json!([{"required":["ref"]},{"required":["id"]}]);
    [
        read(
            "list_repositories",
            "List repositories visible to the caller.",
            ("/api/repositories", None, &[], Shape::Repositories),
            (&[], json!({})),
            (&["repositories"], json!({"repositories":array})),
        ),
        read(
            "get_tree",
            "Browse entries at a ref and repository path.",
            ("/tree", None, &["ref", "path"], Shape::Tree),
            (
                &["repo"],
                json!({"repo":segment,"ref":string,"path":string}),
            ),
            (
                &["entries"],
                json!({"entries":array,"truncated":{"type":"boolean"}}),
            ),
        ),
        read(
            "read_file",
            "Read a repository file at a ref.",
            ("/content/", Some("path"), &["ref"], Shape::File),
            (
                &["repo", "path"],
                json!({"repo":segment,"path":segment,"ref":string}),
            ),
            (
                &[
                    "path",
                    "ref",
                    "commit",
                    "size",
                    "truncated",
                    "binary",
                    "content",
                ],
                json!({
                    "path":string,"ref":nullable_string,"commit":nullable_string,"size":integer,
                    "truncated":{"type":"boolean"},"binary":{"type":"boolean"},"content":nullable_string
                }),
            ),
        ),
        read(
            "list_commits",
            "Walk commit history from a branch tip or commit.",
            (
                "/commits",
                None,
                &["branch", "limit", "fromCommit"],
                Shape::History,
            ),
            (
                &["repo"],
                json!({"repo":segment,"branch":string,"fromCommit":string,"limit":page_size}),
            ),
            (
                &["commits", "hasMore", "nextCursor"],
                json!({
                    "commits":array,"hasMore":{"type":"boolean"},"nextCursor":nullable_string
                }),
            ),
        ),
        get_commit,
        read(
            "compare",
            "Compare two refs and inspect their changes.",
            ("/compare", None, &["base", "head", "patch"], Shape::Json),
            (
                &["repo", "base", "head"],
                json!({"repo":segment,"base":string,"head":string,"patch":{"type":"boolean","default":true}}),
            ),
            (
                &["headCommitId", "files", "stats"],
                json!({"headCommitId":string,"files":array,"stats":{"type":"object"}}),
            ),
        ),
        read(
            "list_branches",
            "List repository branches and their tips.",
            ("/branches", None, &[], Shape::Json),
            (&["repo"], json!({"repo":segment})),
            (&["branches"], json!({"branches":array})),
        ),
        read(
            "list_pulls",
            "List pull requests, optionally filtered by status.",
            ("/pull-requests", None, &["status"], Shape::Pulls),
            (
                &["repo"],
                json!({"repo":segment,"status":{"type":"string","enum":["open","closed","merged"]},
                "limit":page_size,"offset":{"type":"integer","minimum":0,"maximum":i32::MAX,"default":0}}),
            ),
            (
                &["pullRequests", "totalCount", "nextOffset"],
                json!({
                    "pullRequests":array,"totalCount":integer,"nextOffset":{"anyOf":[{"type":"integer"},{"type":"null"}]}
                }),
            ),
        ),
        read(
            "get_pull",
            "Look up a pull request by its numeric ID.",
            ("/pull-requests/", Some("id"), &[], Shape::Json),
            (&["repo", "id"], json!({"repo":segment,"id":integer})),
            (&["id", "status"], json!({"id":integer,"status":string})),
        ),
    ]
});

fn read(
    name: &'static str,
    description: &'static str,
    (path, path_arg, query, shape): (
        &'static str,
        Option<&'static str>,
        &'static [&'static str],
        Shape,
    ),
    (required, properties): (&[&str], Value),
    (output_required, output_properties): (&[&str], Value),
) -> Tool {
    Tool {
        name,
        description,
        input_schema: json!({"type":"object","properties":properties,"required":required,"additionalProperties":false}),
        output_schema: json!({"type":"object","properties":output_properties,"anyOf":[
            {"required":output_required},
            {"required":["truncated","message","partial"],"properties":{
                "truncated":{"const":true},"message":{"type":"string"},"partial":{"type":"string"}
            }},
            {"required":["error"],"properties":{"error":{"type":"string"}}}
        ]}),
        permission: if matches!(shape, Shape::Repositories) {
            None
        } else {
            Some(Access::Read)
        },
        read_only: true,
        destructive: false,
        rest: Rest {
            method: Method::GET,
            path,
            path_arg,
            query,
            shape,
        },
    }
}

impl Tool {
    pub(super) fn wire(&self, structured_objects: bool) -> Value {
        let mut value = json!({"name":self.name,"description":self.description,"inputSchema":self.input_schema,
            "annotations":{"readOnlyHint":self.read_only,"openWorldHint":false},
            "_meta":{"fullrepo/requiredPermission":self.permission.map(Access::flag)}});
        if !self.read_only {
            value["annotations"]["destructiveHint"] = json!(self.destructive);
        }
        if structured_objects || !matches!(self.rest.shape, Shape::Repositories) {
            value["outputSchema"] = self.output_schema.clone();
        }
        value
    }

    pub(super) fn accepts(&self, args: &Value) -> bool {
        let Some(args) = args.as_object() else {
            return false;
        };
        let schema = &self.input_schema;
        let has_required = |schema: &Value| {
            schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .all(|key| args.contains_key(key.as_str().unwrap()))
        };
        has_required(schema)
            && schema["oneOf"].as_array().is_none_or(|choices| {
                choices.iter().filter(|choice| has_required(choice)).count() == 1
            })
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

    pub(super) async fn run(
        &self,
        state: &AppState,
        router: &Router,
        user: &User,
        args: &Value,
        structured_objects: bool,
    ) -> Result<Value, Failure> {
        let limit = state.config.fullrepo.mcp.max_response_bytes;
        let request = |method, uri, page| dispatch(router, user, method, uri, page);
        if matches!(self.rest.shape, Shape::Repositories) {
            let list = if let Some(repo) = user.task_repository_id {
                let key = crate::repositories::key_for_id(&state.pool, repo)
                    .await
                    .map_err(Failure::internal)?
                    .ok_or_else(|| {
                        Failure::new(
                            StatusCode::NOT_FOUND,
                            "repository_not_found",
                            "Task repository not found",
                        )
                    })?;
                let info = request(
                    Method::GET,
                    format!("{REPOSITORIES}/{}/info", segment(&key)),
                    None,
                )
                .await?
                .json()?;
                json!([info])
            } else {
                request(self.rest.method.clone(), self.rest.path.to_owned(), None)
                    .await?
                    .json()?
            };
            let value = if structured_objects {
                json!({"repositories":list})
            } else {
                list
            };
            return Ok(json_result(value, limit));
        }

        let argument = |key: &str| {
            args.get(key)
                .unwrap_or(&self.input_schema["properties"][key]["default"])
        };
        let repo = format!(
            "{REPOSITORIES}/{}",
            segment(args["repo"].as_str().unwrap_or_default())
        );
        let mut uri = format!("{repo}{}", self.rest.path);
        if let Some(key) = self.rest.path_arg {
            let value = if matches!(self.rest.shape, Shape::Commit) {
                args.get(key).unwrap_or(&args["id"])
            } else {
                &args[key]
            };
            uri.push_str(&value.as_str().map_or_else(|| value.to_string(), segment));
        }
        let query = form_urlencoded::Serializer::new(String::new())
            .extend_pairs(self.rest.query.iter().filter_map(|&key| {
                let value = argument(key);
                (!value.is_null()).then(|| {
                    (
                        key,
                        value
                            .as_str()
                            .map_or_else(|| value.to_string(), str::to_owned),
                    )
                })
            }))
            .finish();
        if !query.is_empty() {
            uri.push('?');
            uri.push_str(&query);
        }
        let page = matches!(self.rest.shape, Shape::Pulls).then(|| PullPage {
            limit: argument("limit").as_i64().unwrap(),
            offset: argument("offset").as_i64().unwrap(),
        });
        let response = request(self.rest.method.clone(), uri, page).await?;
        if matches!(self.rest.shape, Shape::File) {
            return Ok(file_result(response, args["path"].as_str().unwrap(), limit));
        }

        let mut value = response.json()?;
        match self.rest.shape {
            Shape::Tree => {
                let entries = value["entries"]
                    .as_array_mut()
                    .ok_or_else(|| Failure::internal("tree response has no entries"))?;
                let truncated = entries.len() > TREE_LIMIT;
                entries.truncate(TREE_LIMIT);
                value["truncated"] = json!(truncated);
            }
            Shape::History => {
                value["nextCursor"] = if value["hasMore"] == true {
                    value["commits"]
                        .as_array()
                        .and_then(|commits| commits.last())
                        .map_or(Value::Null, |commit| commit["parent"].clone())
                } else {
                    Value::Null
                };
            }
            Shape::Commit => {
                let commit = value
                    .as_object_mut()
                    .ok_or_else(|| Failure::internal("commit response is not an object"))?;
                commit.remove("fileEntries");
                if argument("patch") == true {
                    let id = commit
                        .get("id")
                        .and_then(Value::as_str)
                        .ok_or_else(|| Failure::internal("commit response has no ID"))?;
                    let path = format!("{repo}/commits/{}/diff?patch=true", segment(id));
                    commit.insert(
                        "diff".into(),
                        request(Method::GET, path, None).await?.json()?,
                    );
                }
            }
            _ => {}
        }
        Ok(json_result(value, limit))
    }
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

async fn dispatch(
    router: &Router,
    user: &User,
    method: Method,
    path: String,
    page: Option<PullPage>,
) -> Result<ReadResponse, Failure> {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::empty())
        .map_err(Failure::internal)?;
    request.extensions_mut().insert(InternalUser(user.clone()));
    if let Some(page) = page {
        request.extensions_mut().insert(page);
    }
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

pub(super) fn capped_text(text: &str, limit: usize) -> String {
    const NOTE: &str = "\n[Output truncated]";
    if text.len() <= limit {
        return text.to_owned();
    }
    if let Some(prefix) = limit.checked_sub(NOTE.len()) {
        let end = text.floor_char_boundary(prefix);
        return format!("{}{NOTE}", &text[..end]);
    }
    String::new()
}

fn json_result(value: Value, limit: usize) -> Value {
    let text = value.to_string();
    if text.len() > limit {
        let partial = capped_text(&text, limit);
        let message = format!(
            "Result exceeded {limit} bytes; narrow the request (e.g. path, limit, patch=false)"
        );
        return success(
            &partial,
            json!({"truncated":true,"message":message,"partial":partial}),
        );
    }
    success(&text, value)
}

fn file_result(response: ReadResponse, path: &str, limit: usize) -> Value {
    let size = response.body.len();
    let text = std::str::from_utf8(&response.body)
        .ok()
        .filter(|text| !text.contains('\0'));
    let content = text.map(|text| &text[..text.floor_char_boundary(limit.min(size))]);
    let meta = json!({"path":path,"ref":response.reference,"commit":response.commit,"size":size,
        "truncated":content.is_some() && size > limit,"binary":content.is_none(),"content":content});
    match content {
        Some(text) => success(text, meta),
        None => success(
            &capped_text(&format!("Binary file, {size} bytes"), limit),
            meta,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_text_at_a_utf8_boundary_with_a_truncation_line() {
        let text = "é".repeat(100);
        let capped = capped_text(&text, 50);
        assert!(capped.len() <= 50);
        assert!(capped.ends_with("\n[Output truncated]"));
        assert!(text.starts_with(capped.lines().next().unwrap()));
    }

    #[test]
    fn structured_results_keep_the_bounded_payload() {
        let response = |body: &'static [u8]| ReadResponse {
            body: Bytes::from_static(body),
            reference: Some("main".into()),
            commit: Some("abc".into()),
        };
        let text = file_result(response("1é".as_bytes()), "file.txt", 2);
        assert_eq!(text["content"][0]["text"], "1");
        assert_eq!(
            text["structuredContent"],
            json!({
                "path":"file.txt","ref":"main","commit":"abc","size":3,
                "truncated":true,"binary":false,"content":"1"
            })
        );
        let binary = file_result(response(b"a\0"), "file.bin", 256);
        assert_eq!(binary["content"][0]["text"], "Binary file, 2 bytes");
        assert_eq!(
            binary["structuredContent"],
            json!({
                "path":"file.bin","ref":"main","commit":"abc","size":2,
                "truncated":false,"binary":true,"content":null
            })
        );

        let value = json!({"value":"42".repeat(100)});
        let result = json_result(value.clone(), 40);
        let partial = capped_text(&value.to_string(), 40);
        assert_eq!(result["content"][0]["text"], partial);
        assert_eq!(
            result["structuredContent"],
            json!({
                "truncated":true,"partial":partial,
                "message":"Result exceeded 40 bytes; narrow the request (e.g. path, limit, patch=false)"
            })
        );
    }

    #[tokio::test]
    async fn path_arguments_stay_inside_their_router_parameters() {
        use axum::{extract::Path, routing::get, Json};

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
        let body = to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!([repo, path])
        );
    }
}
