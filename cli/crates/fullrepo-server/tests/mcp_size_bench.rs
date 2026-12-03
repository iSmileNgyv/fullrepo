//! O measurement (manual, not part of the suite): response size of each read-only MCP tool on real
//! code — this repository's server source at three commits — with typical arguments.
//! Bytes are the text an agent sees (content[0].text).
//!
//!   cargo test -p fullrepo-server --test mcp_size_bench -- --ignored --nocapture
mod common;

use common::*;
use fullrepo_server::{graph::build_default_tips, search::index_pending};
use serde_json::{json, Value};
use std::process::Command;

const SCOPE: &str = "cli/crates/fullrepo-server/src";
const COMMITS: [&str; 3] = ["82c2d1a", "105e517", "main"];

fn git(args: &[&str]) -> Vec<u8> {
    let out = Command::new("git")
        .args(args)
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."))
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}");
    out.stdout
}

fn tree(commit: &str) -> Vec<(String, Vec<u8>)> {
    String::from_utf8(git(&["ls-tree", "-r", "--name-only", commit, SCOPE]))
        .unwrap()
        .lines()
        .map(|path| {
            let short = path
                .strip_prefix("cli/crates/fullrepo-server/")
                .unwrap()
                .to_owned();
            (short, git(&["show", &format!("{commit}:{path}")]))
        })
        .collect()
}

fn refs(files: &[(String, Vec<u8>)]) -> Vec<(&str, &[u8])> {
    files
        .iter()
        .map(|(path, body)| (path.as_str(), body.as_slice()))
        .collect()
}

fn text(repo: &Repo, name: &str, arguments: &Value) -> String {
    let response = repo
        .http
        .req("POST", "/mcp")
        .auth(&repo.auth())
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":name,"arguments":arguments}}))
        .send()
        .ok();
    assert!(response["result"]["isError"] != true, "{name}: {response}");
    response["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
#[ignore]
async fn measure_mcp_response_sizes() {
    let server =
        Server::start_config(|config| config.fullrepo.mcp.calls_per_minute = 100_000).await;
    let http = Http::new(&server);
    let (repo, ids) = tokio::task::spawn_blocking(move || {
        let repo = http.new_repo();
        let mut parent: Option<String> = None;
        let mut ids = Vec::new();
        for commit in COMMITS {
            let files = tree(commit);
            let pushed = push1(&repo, "main", parent.as_deref(), commit, &refs(&files));
            parent = Some(pushed.id.clone());
            ids.push(pushed.id);
        }
        (repo, ids)
    })
    .await
    .unwrap();
    while index_pending(&server.state).await.unwrap() > 0 {}
    build_default_tips(&server.state).await.unwrap();
    let cases: Vec<(&str, Value)> = {
        let key = repo.key.clone();
        let r = |extra: Value| {
            let mut args = json!({"repo":key});
            args.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            args
        };
        vec![
            ("list_repositories", json!({})),
            ("get_tree", r(json!({"path":"src"}))),
            ("get_tree", r(json!({}))),
            (
                "read_file",
                r(json!({"path":"src/context.rs","startLine":1,"endLine":40})),
            ),
            ("get_file_outline", r(json!({"path":"src/context.rs"}))),
            ("search", r(json!({"q":"visible","type":"code"}))),
            ("search", r(json!({"q":"visible"}))),
            ("search", r(json!({"q":"impact","type":"symbol"}))),
            ("list_commits", r(json!({}))),
            ("get_commit", r(json!({"ref":"main"}))),
            (
                "compare",
                r(json!({"base":ids[1],"head":ids[2],"patch":false})),
            ),
            ("compare", r(json!({"base":ids[1],"head":ids[2]}))),
            ("list_branches", r(json!({}))),
            ("get_repo_map", r(json!({}))),
            ("get_dependencies", r(json!({"path":"src/context.rs"}))),
            (
                "find_references",
                r(json!({"path":"src/search.rs","symbol":"visible"})),
            ),
            ("get_impact", r(json!({"paths":["src/search.rs"]}))),
            (
                "get_code_context",
                r(json!({"paths":["src/context.rs","src/search.rs"]})),
            ),
            ("get_changes_since", r(json!({"since":ids[1]}))),
            ("get_project_context", r(json!({}))),
            ("get_rules", r(json!({}))),
            // Added in O; not available before.
            ("get_commit", r(json!({"ref":"main","includeFiles":false}))),
            (
                "compare",
                r(json!({"base":ids[1],"head":ids[2],"paths":["src/context.rs"]})),
            ),
            (
                "read_file",
                r(json!({"path":"src/search.rs","startLine":260,"endLine":262})),
            ),
            (
                "read_file",
                r(json!({"path":"src/files.rs","startLine":70,"endLine":76})),
            ),
            (
                "read_file",
                r(json!({"path":"src/context.rs","startLine":80,"endLine":100})),
            ),
            (
                "read_files",
                r(json!({"files":[
                {"path":"src/search.rs","startLine":260,"endLine":262},
                {"path":"src/files.rs","startLine":70,"endLine":76},
                {"path":"src/context.rs","startLine":80,"endLine":100}]})),
            ),
            (
                "read_files",
                r(json!({"files":[
                {"path":"src/search.rs","symbol":"visible"},
                {"path":"src/files.rs","symbol":"missing_file"},
                {"path":"src/context.rs","symbol":"range_hash"}]})),
            ),
        ]
    };
    let dump = std::env::var("DUMP").ok();
    tokio::task::spawn_blocking(move || {
        println!("| tool | args | bytes |");
        println!("|---|---|---|");
        for (name, args) in &cases {
            let body = text(&repo, name, args);
            let mut shown = args.clone();
            shown.as_object_mut().unwrap().remove("repo");
            println!("| {name} | {shown} | {} |", body.len());
            if dump.as_deref() == Some(*name) {
                println!("{}", &body[..body.len().min(3000)]);
            }
        }
    })
    .await
    .unwrap();
    server.close().await;
}
