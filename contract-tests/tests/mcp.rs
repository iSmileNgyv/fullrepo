mod common;

use common::*;
use serde_json::{json, Value};

fn mcp_jwt(user: &User) -> Auth {
    Auth::Bearer(mint_with(&user.uid, &user.email, |claims| {
        claims["aud"] = json!([mcp_audience()]);
        claims["scope"] = json!(format!("openid {} email", mcp_scope()));
    }))
}

fn mcp_audience() -> String {
    std::env::var("FULLREPO_MCP_AUDIENCE").unwrap_or_else(|_| format!("{}/mcp", base_url()))
}

fn mcp_scope() -> String {
    std::env::var("FULLREPO_MCP_REQUIRED_SCOPE").unwrap_or_else(|_| "mcp:tools".into())
}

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
    assert_eq!(serde_json::from_str::<Value>(text(&result)).unwrap(), value);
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
    for auth in [&basic(&user, &pat), &mcp_jwt(&user)] {
        assert_eq!(rpc(auth, "ping", json!({}))["result"], json!({}));
    }

    let list = rpc(&token, "tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap();
    let mut names: Vec<_> = tools.iter().map(|tool| tool["name"].as_str().unwrap()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "check_freshness",
            "claim_automation_run",
            "commit_files",
            "compare",
            "complete_automation_run",
            "confirm_finding",
            "create_branch",
            "create_pull",
            "find_references",
            "finish_task",
            "get_changes_since",
            "get_code_context",
            "get_commit",
            "get_dependencies",
            "get_file_outline",
            "get_finding",
            "get_impact",
            "get_project_context",
            "get_pull",
            "get_pull_checks",
            "get_repo_map",
            "get_repo_stats",
            "get_rules",
            "get_task",
            "get_task_scope",
            "get_tree",
            "list_automation_runs",
            "list_branches",
            "list_commits",
            "list_docs",
            "list_findings",
            "list_pulls",
            "list_repositories",
            "mark_doc_outdated",
            "read_doc",
            "read_file",
            "read_files",
            "report_finding",
            "search",
            "update_finding_status",
            "write_doc",
            "write_report",
        ]
    );
    for tool in tools {
        assert!(tool["description"].is_string());
        let name = tool["name"].as_str().unwrap();
        let writes =
            ["report_finding", "confirm_finding", "update_finding_status", "write_doc", "mark_doc_outdated", "finish_task", "write_report", "claim_automation_run", "complete_automation_run", "create_branch", "commit_files", "create_pull"]
                .contains(&name);
        match name {
            "write_doc" | "mark_doc_outdated" | "write_report" | "commit_files" => assert_eq!(tool["_meta"]["fullrepo/requiredPermission"], "canPush"),
            "list_automation_runs" | "claim_automation_run" | "complete_automation_run" | "get_project_context" | "list_docs" | "read_doc" | "get_repo_stats" | "get_file_outline" | "search" | "get_repo_map" | "get_dependencies" | "find_references" | "get_impact" | "get_code_context" | "get_changes_since" | "check_freshness" | "read_files" => {
                assert_eq!(tool["_meta"]["fullrepo/requiredPermission"], "canRead")
            }
            _ => {}
        }
        let expected = if writes {
            json!({"readOnlyHint":false,"destructiveHint":false,"openWorldHint":false})
        } else {
            json!({"readOnlyHint":true,"openWorldHint":false})
        };
        assert_eq!(tool["annotations"], expected);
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
        json!({"name":"read_file","arguments":{"path":"README.md"}}),
        json!({"name":"list_commits","arguments":{"repo":"example","limit":101}}),
        json!({"name":"get_pull","arguments":{"repo":"example","id":"1"}}),
        json!({"name":"get_commit","arguments":{"repo":"example"}}),
        json!({"name":"get_commit","arguments":{"repo":"example","ref":"main","id":"main"}}),
        json!({"name":"list_pulls","arguments":{"repo":"example","status":"OPEN"}}),
    ] {
        assert_eq!(rpc(&token, "tools/call", params)["error"]["code"], -32602);
    }

    for (body, code) in [
        ("[", -32700),
        ("[]", -32600),
        (r#"{"jsonrpc":"1.0","id":1,"method":"ping"}"#, -32600),
        (r#"{"jsonrpc":"2.0","id":{},"method":"ping"}"#, -32600),
        (r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#, -32600),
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
        assert_challenge(&response, !matches!(auth, Auth::None));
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
            "path":path, "ref":"feature/mcp", "commit":head.id, "size":22, "truncated":false,
            "binary":false, "content":"private MCP file body\n",
            "hash":sha256_hex(b"private MCP file body\n")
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
    assert_eq!(history["nextCursor"], base.id);
    let commit = data(call(&auth, "get_commit", json!({"repo":repo.key,"ref":"feature/mcp","patch":true})));
    assert_eq!(commit["id"], head.id);
    assert_eq!(commit["diff"]["headCommitId"], head.id);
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
    tool_error(call(&mcp_jwt(&other), "list_branches", json!({"repo":repo.key})), "permission_denied");

    let log = repo.get("/audit").send().ok();
    let rows = log["events"].as_array().unwrap();
    assert!(rows.iter().all(|event| event["action"] != "repo.read"));
    let calls: Vec<_> = rows.iter().filter(|event| event["action"] == "mcp.call").collect();
    assert_eq!(calls.len(), 11);
    assert_eq!(calls[0]["target"], "list_branches");
    assert_eq!(calls[0]["actorKind"], "ai");
    assert_eq!(calls[0]["agent"], "oauth");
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
    assert_eq!(calls[7]["details"], json!({"tool":"get_commit","ref":"feature/mcp"}));
    assert_eq!(calls[9]["details"], json!({"tool":"read_file","ref":"feature/mcp","path":path}));
    assert!(!log.to_string().contains("private MCP file body"));
}

#[test]
fn oauth_mcp_calls_are_audited_as_ai_and_rest_actions_as_human() {
    let repo = new_repo();
    let user = &repo.owner;
    let client = "fullrepo-mcp-chatgpt";
    let token = |audience: &str| {
        Auth::Bearer(mint_with(&user.uid, &user.email, |claims| {
            claims["aud"] = json!([audience]);
            claims["scope"] = json!(mcp_scope());
            claims["azp"] = json!(client);
        }))
    };
    data(call(&token(&mcp_audience()), "list_branches", json!({"repo":repo.key})));
    repo.post("/branches", &json!({"branchName":"rest-oauth"})).auth(&token(AUDIENCE)).send().expect(201);

    for (action, kind, agent) in [("mcp.call", "ai", json!(client)), ("branch.create", "human", Value::Null)] {
        let audit = repo.get("/audit").query("action", action).send().ok();
        let events = audit["events"].as_array().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["action"], action);
        assert_eq!(events[0]["actorKind"], kind);
        assert_eq!(events[0]["agent"], agent);
        assert_eq!(events[0]["userEmail"], user.email);
    }
}

#[test]
fn get_commit_resolves_tag_and_commit_id_refs() {
    let repo = new_repo();
    let base = push1(&repo, "main", None, "base", &[("file.txt", b"before\n")]);
    let tip = push1(&repo, "main", Some(&base.id), "tip", &[("file.txt", b"after\n")]);
    repo.post("/tags/releases/v1", &json!({"commitId":base.id})).send().expect(201);
    for (reference, expected) in [("releases/v1", &base.id), (tip.id.as_str(), &tip.id)] {
        let commit = data(call(&repo.auth(), "get_commit", json!({"repo":repo.key,"ref":reference,"patch":true})));
        assert_eq!(commit["id"], *expected);
        assert_eq!(commit["diff"]["headCommitId"], *expected);
    }
    let rest = repo.get("/commits/main").send().ok();
    assert_eq!(rest["id"], tip.id);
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
            "path":"large.txt", "ref":"main", "commit":head.id, "size":large.len(), "truncated":true,
            "binary":false, "content":&large[..limit - 1], "partial":&large[..limit - 1],
            "message":format!("Result exceeded {limit} bytes; narrow the request (e.g. path, limit, patch=false)"),
            "hash":sha256_hex(large.as_bytes())
        })
    );
    for (path, size) in [("null.bin", 11), ("invalid.bin", 1)] {
        let result = call(&repo.auth(), "read_file", json!({"repo":repo.key,"path":path}));
        assert_eq!(result["isError"], false);
        assert_eq!(text(&result), format!("Binary file, {size} bytes"));
        assert_eq!(result["structuredContent"]["size"], size);
        assert_eq!(result["structuredContent"]["truncated"], false);
        assert_eq!(result["structuredContent"]["binary"], true);
        assert_eq!(result["structuredContent"]["content"], Value::Null);
    }
    let patch = call(&repo.auth(), "compare", json!({"repo":repo.key,"base":base.id,"head":head.id}));
    assert_eq!(patch["isError"], false);
    assert!(text(&patch).len() <= limit);
    assert!(text(&patch).ends_with("\n[Output truncated]"));
    assert_eq!(
        patch["structuredContent"],
        json!({
            "truncated":true,"partial":text(&patch),
            "message":format!("Result exceeded {limit} bytes; narrow the request (e.g. path, limit, patch=false)")
        })
    );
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

fn assert_challenge(response: &Resp, invalid_token: bool) {
    let suffix = if invalid_token { ", error=\"invalid_token\"" } else { "" };
    let expected = format!("Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\"{suffix}", base_url());
    assert_eq!(response.header("www-authenticate"), Some(expected.as_str()));
}

#[test]
fn oauth_discovery_and_audience_are_scoped_to_mcp() {
    let scopes: Vec<String> = std::env::var("FULLREPO_MCP_SCOPES_SUPPORTED")
        .map(|value| value.split(',').map(str::trim).filter(|scope| !scope.is_empty()).map(str::to_owned).collect())
        .unwrap_or_else(|_| vec!["mcp:tools".into()]);
    let metadata = json!({
        "resource":format!("{}/mcp", base_url()),"authorization_servers":[issuer()],"bearer_methods_supported":["header"],
        "scopes_supported":scopes,"resource_name":"FullRepo"
    });
    for path in ["/.well-known/oauth-protected-resource", "/.well-known/oauth-protected-resource/mcp"] {
        assert_eq!(req("GET", path).send().ok(), metadata);
    }
    let user = new_user();
    let audience = mcp_audience();
    let scope = mcp_scope();
    let post = |token: &str| req("POST", "/mcp").bearer(token).json(&json!({"jsonrpc":"2.0","id":1,"method":"ping"})).send();
    let mcp_token = mint_with(&user.uid, &user.email, |claims| {
        claims["aud"] = json!(audience);
        claims["scope"] = json!(scope);
    });
    let repo = new_repo_for(&user, json!({}));
    let list = data(call(&Auth::Bearer(mcp_token.clone()), "list_branches", json!({"repo":repo.key})));
    assert_eq!(list["totalCount"], 0);
    expect_error(req("GET", "/api/auth/self").bearer(&mcp_token).send(), 401, "unauthorized");
    expect_error(repo.get("/info").bearer(&mcp_token).send(), 401, "unauthorized");

    let api_with_scope = mint_with(&user.uid, &user.email, |claims| claims["scope"] = json!(scope));
    let original = repo.get("/info").send().ok();
    assert_eq!(original["key"], repo.key);
    assert_eq!(repo.get("/info").bearer(&api_with_scope).send().ok(), original);
    for no_scope in [Value::Null, json!(format!("openid {scope}:extra"))] {
        let token = mint_with(&user.uid, &user.email, |claims| {
            claims["aud"] = json!(audience);
            if !no_scope.is_null() {
                claims["scope"] = no_scope;
            }
        });
        let response = post(&token);
        let challenge = format!(
            "Bearer error=\"insufficient_scope\", scope=\"{scope}\", resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\"",
            base_url()
        );
        assert_eq!(response.header("www-authenticate"), Some(challenge.as_str()));
        expect_error(response, 403, "insufficient_scope");
    }

    for token in [
        user.access,
        api_with_scope,
        "not-a-token".to_owned(),
        mint_with(&user.uid, &user.email, |claims| claims["aud"] = json!(["other-service"])),
        mint_with(&user.uid, &user.email, |claims| {
            claims["aud"] = json!([audience]);
            claims["scope"] = json!(scope);
            claims["exp"] = json!(now_secs() - 3600);
        }),
        mint_with(&user.uid, &user.email, |claims| {
            claims["aud"] = json!([audience]);
            claims["scope"] = json!(scope);
            claims["typ"] = json!("ID");
        }),
    ] {
        let response = post(&token);
        assert_challenge(&response, true);
        expect_error(response, 401, "unauthorized");
    }
}

#[test]
fn protocol_header_accept_and_request_size_are_enforced() {
    let user = new_user();
    let tools = json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
    let auth = mcp_jwt(&user);
    let post = || req("POST", "/mcp").auth(&auth);
    for version in ["2025-03-26", "2025-06-18", "2025-11-25"] {
        let response =
            post().header("MCP-Protocol-Version", version).header("Accept", "application/json, text/event-stream").json(&tools).send().ok();
        let result = &response["result"];
        assert!(result.get("nextCursor").is_none());
        if version != "2025-03-26" {
            assert!(result["tools"].as_array().unwrap().iter().all(|tool| tool["outputSchema"]["type"] == "object"));
        }
    }
    let listing = post()
        .header("MCP-Protocol-Version", "2025-06-18")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"list_repositories"}}))
        .send()
        .ok();
    assert!(data(listing["result"].clone())["repositories"].is_array());
    let unknown = post().header("MCP-Protocol-Version", "2099-01-01").json(&tools).send().expect(400).json();
    assert_eq!(unknown["error"]["code"], -32600);
    expect_error(post().header("Accept", "application/json;q=0, */*;q=1").json(&tools).send(), 406, "not_acceptable");
    let cursor = rpc(&auth, "tools/list", json!({"cursor":"unknown"}));
    assert_eq!(cursor["error"]["code"], -32602);
    let max = std::env::var("FULLREPO_MCP_MAX_REQUEST_BYTES").ok().map(|value| value.parse::<usize>().unwrap()).unwrap_or(1024 * 1024);
    expect_error(post().raw(vec![b' '; max + 1], "application/json").send(), 413, "payload_too_large");
}

#[test]
fn tokens_are_revoked_and_traversal_and_nonmember_pat_are_denied() {
    let repo = new_repo();
    push1(&repo, "main", None, "first", &[("README.md", b"hello")]);
    tool_error(call(&repo.auth(), "read_file", json!({"repo":repo.key,"path":"../README.md"})), "invalid_request");
    let nonmember = new_user();
    let pat = new_pat(&nonmember, "mcp nonmember");
    tool_error(call(&Auth::Bearer(pat.raw), "get_tree", json!({"repo":repo.key})), "permission_denied");
    let parent = new_pat(&repo.owner, "mcp parent");
    let parent_auth = Auth::Bearer(parent.raw.clone());
    let task_body = json!({"name":"mcp child","writablePaths":["src/"]});
    let task = repo.post("/task-tokens", &task_body).auth(&parent_auth).send().expect(201).json();
    let independent = repo.post("/task-tokens", &task_body).send().expect(201).json();
    repo.delete(&format!("/task-tokens/{}", independent["id"])).send().expect(204);
    req("DELETE", &format!("/api/auth/tokens/{}", parent.id)).auth(&repo.owner.jwt()).send().expect(204);
    for token in [&parent.raw, task["token"].as_str().unwrap(), independent["token"].as_str().unwrap()] {
        let response = req("POST", "/mcp").bearer(token).json(&json!({"jsonrpc":"2.0","id":1,"method":"ping"})).send();
        assert_challenge(&response, true);
        expect_error(response, 401, "unauthorized");
    }
}

#[test]
fn rate_limit_has_a_json_rpc_error_and_a_blocked_audit_row() {
    let repo = new_repo();
    let calls = std::env::var("FULLREPO_MCP_CALLS_PER_MINUTE").ok().map(|value| value.parse::<usize>().unwrap()).unwrap_or(120);
    let body = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"list_branches","arguments":{"repo":repo.key}}});
    let mut limited = None;
    let auth = mcp_jwt(&repo.owner);
    for _ in 0..(2 * calls + 1) {
        let response = req("POST", "/mcp").auth(&auth).json(&body).send();
        if response.status == 429 {
            limited = Some(response.json());
            break;
        }
        response.expect(200);
    }
    let limited = limited.expect("caller should exhaust its minute budget");
    assert_eq!(limited["id"], 1);
    assert_eq!(limited["error"], json!({"code":-32000,"message":"rate_limited"}));
    let audit = repo.get("/audit").query("action", "mcp.call").query("outcome", "blocked").send().ok();
    let events = audit["events"].as_array().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["reason"], "rate_limited");
    assert_eq!(events[0]["details"], json!({"tool":"list_branches"}));
    let token = Auth::Bearer(repo.pat.raw);
    data(call(&token, "list_branches", json!({"repo":repo.key})));
}

#[test]
fn pull_pagination_returns_next_offset_and_preserves_the_rest_list() {
    let repo = new_repo();
    push1(&repo, "main", None, "base", &[("README.md", b"hello")]);
    for branch in ["first", "second"] {
        repo.post("/branches", &json!({"branchName":branch})).send().expect(201);
        repo.post("/pull-requests", &json!({"title":branch,"sourceBranch":branch})).send().expect(201);
    }
    let page = data(call(&repo.auth(), "list_pulls", json!({"repo":repo.key,"limit":1})));
    assert_eq!(page["pullRequests"].as_array().unwrap().len(), 1);
    assert_eq!(page["nextOffset"], 1);
    let next = data(call(&repo.auth(), "list_pulls", json!({"repo":repo.key,"limit":1,"offset":page["nextOffset"]})));
    assert_eq!(next["pullRequests"].as_array().unwrap().len(), 1);
    assert!(next["nextOffset"].is_null());
    assert_ne!(page["pullRequests"][0]["id"], next["pullRequests"][0]["id"]);
    let rest = repo.get("/pull-requests").send().ok();
    assert_eq!(rest["totalCount"], 2);
    assert!(rest.get("nextOffset").is_none());
}

#[test]
fn tree_entries_are_bounded() {
    let repo = new_repo();
    let paths: Vec<_> = (0..1001).map(|i| format!("dir{i:04}/file")).collect();
    let files: Vec<_> = paths.iter().map(|path| (path.as_str(), b"x".as_slice())).collect();
    push1(&repo, "main", None, "large tree", &files);
    let value = data(call(&repo.auth(), "get_tree", json!({"repo":repo.key})));
    let entries = value["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1000);
    assert_eq!(entries[0]["path"], "dir0000");
    assert_eq!(entries[999]["path"], "dir0999");
    assert_eq!(value["truncated"], true);
}

#[test]
fn report_tools_dispatch_through_rest_permissions() {
    let repo = new_repo();
    let owner = Auth::Bearer(repo.pat.raw.clone());
    let stats = data(call(&owner, "get_repo_stats", json!({"repo":repo.key,"to":"2026-12-02"})));
    assert_eq!(stats["period"], json!({"from":"2026-11-26","to":"2026-12-02"}));
    let input = json!({"repo":repo.key,"from":"2026-11-26","to":"2026-12-02","commentary":"No commits"});
    let page = data(call(&owner, "write_report", input.clone()));
    assert_eq!(page["stats"]["commits"], stats["commits"]);
    assert_eq!(page["stats"]["period"], stats["period"]);
    assert_eq!(repo.get(&format!("/docs/{}", page["id"])).send().ok(), page);

    let reader = new_user();
    grant(&repo, &reader, perms_with(false, &[("canRead", true)]));
    let reader = mcp_jwt(&reader);
    data(call(&reader, "get_repo_stats", json!({"repo":repo.key})));
    tool_error(call(&reader, "write_report", input), "permission_denied");
}

#[test]
fn search_tools_use_rest_permissions_and_read_a_line_range() {
    let repo = new_repo();
    let path = "src/search.rs";
    let head = push1(&repo, "main", None, "search fixture", &[(path, b"// start\nfn find_fixture() {}\n// end\n")]);
    let owner = Auth::Bearer(repo.pat.raw.clone());
    let find = json!({"repo":repo.key,"q":"search.rs","type":"path","limit":1});
    let result = data(call(&owner, "search", find.clone()));
    assert_eq!(result["path"], json!({"total":1,"offset":0,"limit":1,"hasMore":false,
        "items":[{"path":path}]}));
    // MCP gives the commit once at the top, not in every item (REST keeps it per item).
    assert_eq!(result["commit"], head.id);
    let outline = json!({"repo":repo.key,"path":path});
    let result = data(call(&owner, "get_file_outline", outline.clone()));
    assert_eq!(result["path"], path);
    assert_eq!(result["commit"], head.id);
    let status = result["status"].as_str().unwrap();
    assert!(matches!(status, "pending" | "text"));
    assert_eq!(result["indexed"]["pending"], usize::from(status == "pending"));
    assert_eq!(result["indexed"]["skipped"], json!({"binary":0,"tooLarge":0,"error":0,"generated":0}));
    assert_eq!(result["indexed"]["skippedPaths"], json!([]));
    assert!(result["indexed"]["maxFileBytes"].is_u64());
    let file = call(&owner, "read_file", json!({"repo":repo.key,"path":path,"startLine":2,"endLine":2}));
    assert_eq!(file["isError"], false);
    assert_eq!(text(&file), "fn find_fixture() {}\n");
    let file = file["structuredContent"].clone();
    assert_eq!(file["content"], "fn find_fixture() {}\n");
    assert_eq!(file["startLine"], 2);
    assert_eq!(file["endLine"], 2);
    assert_eq!(file["totalLines"], 3);
    assert!(repo.get("/audit").query("action", "search").send().ok()["events"].as_array().unwrap().is_empty());

    let outsider = mcp_jwt(&new_user());
    tool_error(call(&outsider, "search", find), "permission_denied");
    tool_error(call(&outsider, "get_file_outline", outline), "permission_denied");
}
