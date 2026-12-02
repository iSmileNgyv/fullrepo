mod common;

use common::*;
use serde_json::{json, Value};

fn rpc(auth: &Auth, method: &str, params: Value) -> Value {
    let response =
        req("POST", "/mcp").auth(auth).json(&json!({"jsonrpc":"2.0","id":"mcp-test","method":method,"params":params})).send().expect(200);
    assert_eq!(response.header("content-type"), Some("application/json"));
    assert!(response.header("mcp-session-id").is_none());
    let body = response.json();
    assert_eq!(body["jsonrpc"], "2.0");
    assert_eq!(body["id"], "mcp-test");
    body
}

fn call(auth: &Auth, name: &str, arguments: Value) -> Value {
    let response = rpc(auth, "tools/call", json!({"name":name,"arguments":arguments}));
    assert!(response.get("error").is_none(), "{response}");
    response["result"].clone()
}

fn text(result: &Value) -> &str {
    assert_eq!(result["content"][0]["type"], "text");
    result["content"][0]["text"].as_str().unwrap()
}

fn data(result: Value) -> Value {
    assert_eq!(result["isError"], false, "{result}");
    let value = result["structuredContent"].clone();
    assert_eq!(text(&result), value.to_string());
    value
}

fn tool_error(result: Value, code: &str) {
    assert_eq!(result["isError"], true);
    assert!(text(&result).starts_with(&format!("{code}: ")), "{result}");
}

#[test]
fn transport_and_authentication() {
    let user = new_user();
    let pat = new_pat(&user, "mcp");
    let token = Auth::Bearer(pat.raw.clone());
    for (requested, expected) in
        [("2025-11-25", "2025-11-25"), ("2025-06-18", "2025-06-18"), ("2025-03-26", "2025-03-26"), ("2099-01-01", "2025-06-18")]
    {
        let result = &rpc(&token, "initialize", json!({"protocolVersion":requested}))["result"];
        assert_eq!(result["protocolVersion"], expected);
        assert_eq!(result["capabilities"], json!({"tools":{"listChanged":false}}));
        assert_eq!(result["serverInfo"]["name"], "fullrepo");
        assert!(!result["serverInfo"]["version"].as_str().unwrap().is_empty());
        assert!(result["instructions"].as_str().unwrap().contains("read-only"));
    }
    for auth in [&basic(&user, &pat), &user.jwt()] {
        assert_eq!(rpc(auth, "ping", json!({}))["result"], json!({}));
    }

    let list = rpc(&token, "tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap();
    let mut names: Vec<_> = tools.iter().map(|tool| tool["name"].as_str().unwrap()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        ["compare", "get_commit", "get_pull", "get_tree", "list_branches", "list_commits", "list_pulls", "list_repositories", "read_file",]
    );
    for tool in tools {
        assert!(tool["description"].is_string());
        assert_eq!(tool["annotations"], json!({"readOnlyHint":true,"openWorldHint":false}));
        assert_eq!(tool["inputSchema"]["type"], "object");
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
        assert!(tool["inputSchema"]["properties"].is_object());
        assert!(tool["inputSchema"]["required"].is_array());
    }

    assert_eq!(rpc(&token, "nope", json!({}))["error"]["code"], -32601);
    for params in [
        json!({"name":"nope"}),
        json!({"name":"list_repositories","arguments":{"extra":true}}),
        json!({"name":"list_repositories","arguments":null}),
        json!({"name":"read_file","arguments":{"repo":"example"}}),
        json!({"name":"list_commits","arguments":{"repo":"example","limit":101}}),
        json!({"name":"get_pull","arguments":{"repo":"example","id":"1"}}),
        json!({"name":"list_pulls","arguments":{"repo":"example","status":"OPEN"}}),
    ] {
        assert_eq!(rpc(&token, "tools/call", params)["error"]["code"], -32602);
    }

    for (body, code) in [
        ("[", -32700),
        ("[]", -32600),
        (r#"{"jsonrpc":"1.0","id":1,"method":"ping"}"#, -32600),
        (r#"{"jsonrpc":"2.0","id":{},"method":"ping"}"#, -32600),
    ] {
        let response = req("POST", "/mcp").auth(&token).raw(body.as_bytes().to_vec(), "application/json").send().ok();
        assert!(response["id"].is_null());
        assert_eq!(response["error"]["code"], code);
    }
    let notification =
        req("POST", "/mcp").auth(&token).json(&json!({"jsonrpc":"2.0","method":"notifications/initialized"})).send().expect(202);
    assert!(notification.body.is_empty());
    for method in ["GET", "DELETE"] {
        expect_error(req(method, "/mcp").auth(&token).send(), 405, "method_not_allowed");
    }
    let ping = json!({"jsonrpc":"2.0","id":1,"method":"ping"});
    let mut bad_hash = pat.raw;
    let replacement = if bad_hash.pop() == Some('A') { 'B' } else { 'A' };
    bad_hash.push(replacement);
    for auth in [Auth::None, Auth::Bearer(bad_hash)] {
        let response = req("POST", "/mcp").auth(&auth).json(&ping).send();
        assert_eq!(response.header("www-authenticate"), Some("Bearer"));
        expect_error(response, 401, "unauthorized");
    }
    let response = req("POST", "/mcp").auth(&token).header("Origin", "https://untrusted.example").json(&ping).send();
    expect_error(response, 403, "cors_rejected");
}

#[test]
fn tools_read_a_repository_and_audit_each_call() {
    let repo = new_repo();
    let path = "dir/a +%?#.txt";
    let base = push1(&repo, "main", None, "first", &[(path, b"before\n")]);
    repo.post("/branches", &json!({"branchName":"feature/mcp"})).send().expect(201);
    let head = push1(&repo, "feature/mcp", Some(&base.id), "second", &[(path, b"private MCP file body\n")]);
    let pull = repo.post("/pull-requests", &json!({"title":"MCP example","sourceBranch":"feature/mcp"})).send().expect(201).json();
    let token = req("POST", "/api/auth/tokens")
        .auth(&repo.owner.jwt())
        .json(&json!({"tokenName":"mcp reader","kind":"ai","agent":"MCP contract"}))
        .send()
        .ok();
    let auth = Auth::Bearer(token["rawToken"].as_str().unwrap().to_owned());
    let list = data(call(&auth, "list_repositories", json!({})));
    assert!(list.as_array().unwrap().iter().any(|value| value["key"] == repo.key));
    let tree = data(call(&auth, "get_tree", json!({"repo":repo.key,"ref":"feature/mcp","path":"dir"})));
    assert_eq!(tree["entries"][0]["path"], path);
    let file = call(&auth, "read_file", json!({"repo":repo.key,"path":path,"ref":"feature/mcp"}));
    assert_eq!(file["isError"], false);
    assert_eq!(text(&file), "private MCP file body\n");
    assert_eq!(
        file["structuredContent"],
        json!({
            "path":path, "ref":"feature/mcp", "commit":head.id, "size":22, "truncated":false
        })
    );

    let history = data(call(
        &auth,
        "list_commits",
        json!({
            "repo":repo.key, "branch":"feature/mcp", "limit":1, "fromCommit":head.id
        }),
    ));
    assert_eq!(history["commits"].as_array().unwrap().len(), 1);
    assert_eq!(history["commits"][0]["id"], head.id);
    assert_eq!(history["hasMore"], true);
    let commit = data(call(&auth, "get_commit", json!({"repo":repo.key,"id":head.id,"patch":true})));
    assert_eq!(commit["id"], head.id);
    assert!(commit.get("fileEntries").is_none());
    assert!(commit["diff"]["files"][0]["patch"].as_str().unwrap().contains("+private MCP file body"));
    let commit = data(call(&repo.auth(), "get_commit", json!({"repo":repo.key,"id":head.id})));
    assert!(commit.get("diff").is_none());

    let comparison = data(call(&auth, "compare", json!({"repo":repo.key,"base":"main","head":"feature/mcp"})));
    assert_eq!(comparison["baseCommitId"], base.id);
    assert_eq!(comparison["headCommitId"], head.id);
    assert!(comparison["files"][0]["patch"].is_string());
    let branches = data(call(&auth, "list_branches", json!({"repo":repo.key})));
    assert_eq!(branches["totalCount"], 2);
    let pulls = data(call(&auth, "list_pulls", json!({"repo":repo.key,"status":"open"})));
    assert_eq!(pulls["pullRequests"], json!([pull]));
    assert_eq!(data(call(&auth, "get_pull", json!({"repo":repo.key,"id":pull["id"]}))), pull);

    tool_error(call(&auth, "read_file", json!({"repo":repo.key,"path":"missing.txt"})), "file_not_found");
    let other = new_user();
    tool_error(call(&other.jwt(), "list_branches", json!({"repo":repo.key})), "permission_denied");

    let log = repo.get("/audit").send().ok();
    let rows = log["events"].as_array().unwrap();
    assert!(rows.iter().all(|event| event["action"] != "repo.read"));
    let calls: Vec<_> = rows.iter().filter(|event| event["action"] == "mcp.call").collect();
    assert_eq!(calls.len(), 11);
    assert_eq!(calls[0]["target"], "list_branches");
    assert_eq!(calls[0]["actorKind"], "human");
    assert_eq!(calls[0]["outcome"], "blocked");
    assert_eq!(calls[0]["reason"], "permission_denied");
    assert_eq!(calls[1]["outcome"], "failed");
    assert_eq!(calls[1]["reason"], "file_not_found");
    assert!(calls[2..].iter().all(|event| event["outcome"] == "allowed" && event["reason"].is_null()));
    assert_eq!(calls[2]["details"], json!({"tool":"get_pull","id":pull["id"]}));
    assert_eq!(calls[6]["actorKind"], "human");
    assert_eq!(calls[7]["actorKind"], "ai");
    assert_eq!(calls[7]["tokenId"], token["id"]);
    assert_eq!(calls[7]["agent"], "MCP contract");
    assert_eq!(calls[9]["details"], json!({"tool":"read_file","ref":"feature/mcp","path":path}));
    assert!(!log.to_string().contains("private MCP file body"));
}

#[test]
fn file_size_binary_detection_and_patch_cap() {
    let repo = new_repo();
    let limit = 256 * 1024;
    let large = format!("{}éTAIL\n", "x".repeat(limit - 1));
    let base = push1(&repo, "main", None, "first", &[("large.txt", b"before")]);
    let head = push1(
        &repo,
        "main",
        Some(&base.id),
        "second",
        &[("large.txt", large.as_bytes()), ("null.bin", b"hello\0world"), ("invalid.bin", b"\xff")],
    );
    let result = call(&repo.auth(), "read_file", json!({"repo":repo.key,"path":"large.txt"}));
    assert_eq!(result["isError"], false);
    assert_eq!(text(&result), &large[..limit - 1]);
    assert_eq!(
        result["structuredContent"],
        json!({
            "path":"large.txt", "ref":"main", "commit":head.id, "size":large.len(), "truncated":true
        })
    );
    for (path, size) in [("null.bin", 11), ("invalid.bin", 1)] {
        let result = call(&repo.auth(), "read_file", json!({"repo":repo.key,"path":path}));
        assert_eq!(result["isError"], false);
        assert_eq!(text(&result), format!("Binary file, {size} bytes"));
        assert_eq!(result["structuredContent"]["size"], size);
        assert_eq!(result["structuredContent"]["truncated"], false);
    }
    let patch = call(&repo.auth(), "compare", json!({"repo":repo.key,"base":base.id,"head":head.id}));
    assert_eq!(patch["isError"], false);
    assert!(text(&patch).len() <= limit);
    assert!(text(&patch).ends_with("\n[Output truncated]"));
    assert_eq!(patch["structuredContent"], json!({"truncated":true}));
}

#[test]
fn task_bearer_is_scoped_to_its_repository() {
    let repo = new_repo();
    push1(&repo, "main", None, "first", &[("README.md", b"hello")]);
    let other = new_repo_for(&repo.owner, json!({}));
    let task = repo.post("/task-tokens", &json!({"name":"mcp-task","writablePaths":["src/"]})).send().expect(201).json();
    let auth = Auth::Bearer(task["token"].as_str().unwrap().to_owned());
    let repositories = data(call(&auth, "list_repositories", json!({})));
    assert_eq!(repositories.as_array().unwrap().len(), 1);
    assert_eq!(repositories[0]["key"], repo.key);
    data(call(&auth, "get_tree", json!({"repo":repo.key})));
    tool_error(call(&auth, "get_tree", json!({"repo":other.key})), "permission_denied");
    let audit = other.get("/audit").send().ok();
    let events = audit["events"].as_array().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["action"], "mcp.call");
    assert_eq!(events[0]["outcome"], "blocked");
    assert_eq!(events[0]["reason"], "permission_denied");
    assert_eq!(events[0]["tokenId"], task["id"]);
}
