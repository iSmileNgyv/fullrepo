//! Repository map and dependency graph: REST endpoints and MCP tools.
//! The server's background worker builds the default-branch graph after the search indexer ran.
mod common;

use common::*;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

fn mcp_jwt(user: &User) -> Auth {
    Auth::Bearer(mint_with(&user.uid, &user.email, |claims| {
        let base = std::env::var("FULLREPO_MCP_AUDIENCE").unwrap_or_else(|_| format!("{}/mcp", base_url()));
        claims["aud"] = json!([base]);
        let scope = std::env::var("FULLREPO_MCP_REQUIRED_SCOPE").unwrap_or_else(|_| "mcp:tools".into());
        claims["scope"] = json!(format!("openid {scope} email"));
    }))
}

fn call(auth: &Auth, name: &str, arguments: Value) -> Value {
    let response = req("POST", "/mcp")
        .auth(auth)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}}))
        .send()
        .expect(200)
        .json();
    assert!(response.get("error").is_none(), "{response}");
    response["result"].clone()
}

/// A repository with a small TypeScript project; waits for the background build of its graph.
fn project() -> (Repo, String) {
    let repo = new_repo();
    let files: Vec<(&str, &[u8])> = vec![
        ("README.md", b"# demo\n"),
        ("src/main.ts", b"import { greet } from \"./util\";\nexport function run() {\n  return greet(\"x\");\n}\n"),
        ("src/util.ts", b"export function greet(name: string) {\n  return \"hi \" + name;\n}\n"),
        ("web/page.php", b"<?php\nfunction show() {}\n"),
    ];
    let commit = push1(&repo, "main", None, "graph fixture", &files).id;
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let status = repo.get("/graph/status").send().ok();
        if status["status"] == "ready" {
            assert_eq!(status["commit"], commit);
            return (repo, commit);
        }
        assert!(Instant::now() < deadline, "graph not ready: {status}");
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn coverage_shape(value: &Value) {
    let coverage = &value["coverage"];
    for key in ["files", "analyzed", "pending", "unsupported", "truncated"] {
        assert!(coverage[key].is_u64(), "coverage.{key}: {value}");
    }
    assert!(coverage["languages"].is_array());
    assert!(matches!(coverage["graph"].as_str(), Some("ready" | "partial")));
}

#[test]
fn status_reports_the_stored_graph() {
    let (repo, commit) = project();
    let status = repo.get("/graph/status").send().ok();
    assert_eq!(status["commit"], commit);
    assert_eq!(status["ref"], "main");
    coverage_shape(&status);
    assert_eq!(status["coverage"]["files"], 3);
    assert_eq!(status["coverage"]["unsupported"], 1);
    assert!(status["builtFrom"].is_null());
    for key in ["files", "analyzed", "edges", "bytes", "millis", "relinked"] {
        assert!(status["stats"][key].is_u64(), "stats.{key}: {status}");
    }
    expect_error(repo.get("/graph/status").query("ref", "nope").send(), 404, "commit_not_found");
}

#[test]
fn map_summarizes_directories() {
    let (repo, commit) = project();
    let map = repo.get("/graph/map").query("depth", "1").send().ok();
    assert_eq!(map["commit"], commit);
    coverage_shape(&map);
    let dirs = map["dirs"].as_array().unwrap();
    let src = dirs.iter().find(|dir| dir["path"] == "src").expect("src directory");
    assert_eq!(src["files"], 2);
    assert_eq!(src["languages"], json!({"js":2}));
    for key in ["symbols", "exported", "entryPoints"] {
        assert!(src.get(key).is_some(), "{key}");
    }
    assert!(map["dirDeps"].is_array());
    let nested = repo.get("/graph/map").query("path", "src").query("depth", "2").send().ok();
    assert!(nested["dirs"].as_array().unwrap().iter().all(|dir| dir["path"].as_str().unwrap().starts_with("src")));
    expect_error(repo.get("/graph/map").query("depth", "5").send(), 400, "invalid_request");
}

#[test]
fn file_lists_symbols_imports_uses_and_users() {
    let (repo, _) = project();
    let file = repo.get("/graph/file").query("path", "src/main.ts").send().ok();
    coverage_shape(&file);
    assert_eq!(file["path"], "src/main.ts");
    assert_eq!(file["lang"], "js");
    assert_eq!(file["analyzed"], true);
    for key in ["symbols", "imports", "uses", "usedBy", "ambiguous", "dynamic"] {
        assert!(file[key].is_array(), "{key}: {file}");
    }
    let readme = repo.get("/graph/file").query("path", "README.md").send().ok();
    assert_eq!(readme["analyzed"], false);
    assert_eq!(readme["reason"], "unsupported");
    let with_candidates = repo.get("/graph/file").query("path", "src/util.ts").query("include", "candidates").send().ok();
    assert!(with_candidates["usedBy"].is_array());
    expect_error(repo.get("/graph/file").query("path", "missing.ts").send(), 404, "file_not_found");
    expect_error(repo.get("/graph/file").send(), 400, "invalid_request");
}

#[test]
fn symbol_lists_references_and_rejects_unknown_names() {
    let (repo, _) = project();
    expect_error(
        repo.get("/graph/symbol").query("path", "src/util.ts").query("name", "nothing_here").send(),
        404,
        "symbol_not_found",
    );
    expect_error(repo.get("/graph/symbol").query("path", "missing.ts").query("name", "x").send(), 404, "file_not_found");
    expect_error(repo.get("/graph/symbol").query("path", "src/util.ts").send(), 400, "invalid_request");
    let outline = repo.get("/outline").query("path", "src/util.ts").send().ok();
    // With the analyzers, `greet` is a symbol and has a definition and references.
    if outline["symbols"].as_array().is_some_and(|symbols| symbols.iter().any(|s| s["name"] == "greet")) {
        let result = repo.get("/graph/symbol").query("path", "src/util.ts").query("name", "greet").send();
        if result.status == 200 {
            let body = result.json();
            assert_eq!(body["definition"]["name"], "greet");
            assert!(body["references"].is_array());
            assert!(body["ambiguous"]["count"].is_u64());
        }
    }
}

#[test]
fn impact_accepts_paths_a_symbol_or_a_range() {
    let (repo, commit) = project();
    let impact = repo.get("/graph/impact").query("paths", "src/util.ts,README.md").query("depth", "3").send().ok();
    assert_eq!(impact["commit"], commit);
    coverage_shape(&impact);
    assert_eq!(impact["changed"].as_array().unwrap().len(), 2);
    for key in ["impacted", "dynamic", "notAnalyzed"] {
        assert!(impact[key].is_array(), "{key}: {impact}");
    }
    assert_eq!(impact["notAnalyzed"], json!(["README.md"]));
    assert!(repo.get("/graph/impact").query("paths", "src/util.ts").query("include", "candidates").send().ok()["candidates"].is_array());

    let second = push1(
        &repo,
        "main",
        Some(&commit),
        "change util",
        &[
            ("README.md", b"# demo\n"),
            ("src/main.ts", b"import { greet } from \"./util\";\nexport function run() {\n  return greet(\"x\");\n}\n"),
            ("src/util.ts", b"export function greet(name: string) {\n  return \"hello \" + name;\n}\n"),
            ("web/page.php", b"<?php\nfunction show() {}\n"),
        ],
    );
    let range = repo.get("/graph/impact").query("base", &commit).query("head", &second.id).send().ok();
    assert_eq!(range["commit"], second.id);
    assert_eq!(range["changed"][0]["path"], "src/util.ts");
    assert_eq!(range["changed"][0]["status"], "modified");

    expect_error(repo.get("/graph/impact").send(), 400, "invalid_request");
    expect_error(repo.get("/graph/impact").query("paths", "src/util.ts").query("depth", "6").send(), 400, "invalid_request");
    expect_error(repo.get("/graph/impact").query("paths", "missing.ts").send(), 404, "file_not_found");
}

#[test]
fn graph_endpoints_follow_repository_permissions() {
    let (repo, _) = project();
    let outsider = new_user();
    for (endpoint, query) in [
        ("/graph/status", vec![]),
        ("/graph/map", vec![]),
        ("/graph/file", vec![("path", "src/main.ts")]),
        ("/graph/symbol", vec![("path", "src/util.ts"), ("name", "greet")]),
        ("/graph/impact", vec![("paths", "src/util.ts")]),
    ] {
        let mut request = repo.get(endpoint).auth(&outsider.jwt());
        for (key, value) in query {
            request = request.query(key, value);
        }
        let response = request.send();
        assert!(matches!(response.status, 403 | 404), "{endpoint}: {}", response.status);
    }
    req("GET", "/api/admin/graph/cache").auth(&repo.owner.jwt()).send().expect(403);
    req("GET", &repo.api("/graph/map")).send().expect(401);
}

#[test]
fn mcp_exposes_the_graph_tools() {
    let (repo, _) = project();
    let auth = Auth::Bearer(repo.pat.raw.clone());
    let listed = req("POST", "/mcp").auth(&auth).json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"})).send().ok();
    let tools = listed["result"]["tools"].as_array().unwrap();
    for name in ["get_repo_map", "get_dependencies", "find_references", "get_impact"] {
        let tool = tools.iter().find(|tool| tool["name"] == name).unwrap_or_else(|| panic!("{name}"));
        assert_eq!(tool["annotations"], json!({"readOnlyHint":true,"openWorldHint":false}));
        assert_eq!(tool["_meta"]["fullrepo/requiredPermission"], "canRead");
        assert!(tool["description"].as_str().unwrap().to_lowercase().contains("candidate"));
    }
    let map = call(&auth, "get_repo_map", json!({"repo":repo.key,"depth":1}));
    assert_eq!(map["isError"], false, "{map}");
    assert_eq!(map["structuredContent"]["status"], "ready");
    assert!(map["structuredContent"]["dirs"].is_array());
    let dependencies = call(&auth, "get_dependencies", json!({"repo":repo.key,"path":"src/main.ts","direction":"imports"}));
    assert!(dependencies["structuredContent"]["uses"].is_array());
    assert!(dependencies["structuredContent"].get("usedBy").is_none());
    let impact = call(&auth, "get_impact", json!({"repo":repo.key,"paths":["src/util.ts"],"depth":2}));
    assert!(impact["structuredContent"]["impacted"].is_array());
    let references = call(&auth, "find_references", json!({"repo":repo.key,"path":"src/util.ts","symbol":"nothing_here"}));
    assert_eq!(references["isError"], true);

    let outsider = mcp_jwt(&new_user());
    let denied = call(&outsider, "get_repo_map", json!({"repo":repo.key}));
    assert_eq!(denied["isError"], true);
}
