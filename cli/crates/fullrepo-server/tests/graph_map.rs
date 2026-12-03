//! Repository map and dependency graph: builds, endpoints, MCP tools and repository isolation.
mod common;

use common::*;
use fullrepo_server::{graph::build_default_tips, search::index_pending, AppState};
use serde_json::{json, Value};
use std::sync::Arc;

const CACHE_ENDPOINT: &str = "/api/admin/graph/cache";

async fn step<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(work).await.unwrap()
}

/// What the background workers do: index every blob, then build the default-branch tips.
async fn settle(state: &AppState) {
    while index_pending(state).await.unwrap() > 0 {}
    build_default_tips(state).await.unwrap();
}

fn admin(http: &Http) -> Auth {
    http.user_from(Spec::new("sub-cache-admin", "root@contract.test"))
        .jwt()
}

fn graph(repo: &Repo, endpoint: &str, query: &[(&str, &str)]) -> Value {
    let mut request = repo.get(&format!("/graph/{endpoint}"));
    for (key, value) in query {
        request = request.query(key, value);
    }
    request.send().ok()
}

fn failure(repo: &Repo, endpoint: &str, query: &[(&str, &str)], status: u16, code: &str) {
    let mut request = repo.get(&format!("/graph/{endpoint}"));
    for (key, value) in query {
        request = request.query(key, value);
    }
    expect_error(request.send(), status, code);
}

async fn rows(state: &AppState, sql: &str, repo: &str) -> i64 {
    sqlx::query_scalar(sql)
        .bind(repo)
        .fetch_one(&state.pool)
        .await
        .unwrap()
}

const GRAPH_ROWS: &str = "SELECT count(*) FROM fullrepo_graph_snapshots s
    JOIN fullrepo_repositories r ON r.id=s.repository_id WHERE r.repo_key=$1";
const FACT_ROWS: &str = "SELECT count(*) FROM fullrepo_graph_facts f
    JOIN fullrepo_blobs b ON b.id=f.blob_id JOIN fullrepo_repositories r ON r.id=b.repository_id
    WHERE r.repo_key=$1";

fn project() -> Vec<(&'static str, &'static [u8])> {
    vec![
        ("README.md", b"# demo\n"),
        (
            "src/main.ts",
            b"import { greet } from \"./util\";\nexport function run() {\n  return greet(\"x\");\n}\n",
        ),
        (
            "src/util.ts",
            b"export function greet(name: string) {\n  return \"hi \" + name;\n}\n",
        ),
        ("src/lib/store.rs", b"pub struct Store;\n"),
        ("web/page.php", b"<?php\nfunction show() {}\n"),
    ]
}

// ---------------------------------------------------------------- endpoints and builds

#[tokio::test]
async fn cache_metrics_require_a_platform_admin() {
    let server = Server::start().await;
    let http = Http::new(&server);
    step(move || {
        let repo = http.new_repo();
        http.req("GET", CACHE_ENDPOINT)
            .auth(&repo.owner.jwt())
            .send()
            .expect(403);
        let metrics = http
            .req("GET", CACHE_ENDPOINT)
            .auth(&admin(&http))
            .send()
            .ok();
        assert_eq!(metrics["entries"], 0);
        assert_eq!(metrics["max_entries"], 8);
        assert_eq!(metrics["max_bytes"], 64 * 1024 * 1024);
        for key in [
            "hits",
            "misses",
            "evictions",
            "oversize_rejections",
            "cached_bytes",
            "live_bytes",
        ] {
            assert!(metrics[key].is_u64(), "{key}: {metrics}");
        }
    })
    .await;
    server.close().await;
}

#[tokio::test]
async fn status_moves_from_pending_index_to_ready_and_the_graph_is_built_on_push_data() {
    let server = Server::start().await;
    let http = Http::new(&server);
    let repo = Arc::new(step(move || http.new_repo()).await);
    let pushed = Arc::clone(&repo);
    let commit = step(move || push1(&pushed, "main", None, "initial", &project()).id).await;

    let before = {
        let repo = Arc::clone(&repo);
        step(move || graph(&repo, "status", &[])).await
    };
    assert_eq!(before["status"], "pending_index");
    assert_eq!(before["commit"], commit);
    assert_eq!(before["coverage"], Value::Null);

    settle(&server.state).await;
    let after = {
        let repo = Arc::clone(&repo);
        step(move || graph(&repo, "status", &[])).await
    };
    assert_eq!(after["status"], "ready");
    assert_eq!(after["builtFrom"], Value::Null);
    let coverage = &after["coverage"];
    // Three supported files (ts, ts, rs, php) in the snapshot plus a README without an analyzer.
    assert_eq!(coverage["files"], 4);
    assert_eq!(coverage["analyzed"], 4);
    assert_eq!(coverage["pending"], 0);
    assert_eq!(coverage["unsupported"], 1);
    assert_eq!(coverage["graph"], "ready");
    assert_eq!(after["stats"]["files"], 4);
    assert!(after["stats"]["bytes"].as_u64().unwrap() > 0);
    // One facts row per distinct (blob, language).
    assert_eq!(rows(&server.state, FACT_ROWS, &repo.key).await, 4);
    // Nothing is rebuilt when the tip already has a graph.
    assert_eq!(build_default_tips(&server.state).await.unwrap(), 0);
    server.close().await;
}

#[tokio::test]
async fn blobs_that_are_not_indexed_yet_make_the_graph_partial_until_they_are() {
    let server = Server::start().await;
    let http = Http::new(&server);
    let repo = Arc::new(step(move || http.new_repo()).await);
    let pushed = Arc::clone(&repo);
    step(move || push1(&pushed, "main", None, "initial", &project())).await;
    fullrepo_server::search::index_pending_batch(&server.state, 1)
        .await
        .unwrap();
    assert_eq!(build_default_tips(&server.state).await.unwrap(), 1);

    let partial = {
        let repo = Arc::clone(&repo);
        step(move || graph(&repo, "map", &[])).await
    };
    assert_eq!(partial["status"], "partial");
    assert_eq!(partial["coverage"]["graph"], "partial");
    let pending = partial["coverage"]["pending"].as_u64().unwrap();
    assert!(pending > 0 && pending < 4, "{partial}");
    // A file that is not analyzed yet is never reported as having no dependencies.
    let missing: Vec<String> = {
        let repo = Arc::clone(&repo);
        step(move || {
            [
                "src/main.ts",
                "src/util.ts",
                "src/lib/store.rs",
                "web/page.php",
            ]
            .iter()
            .filter_map(|path| {
                let file = graph(&repo, "file", &[("path", path)]);
                (file["analyzed"] == false).then(|| {
                    assert_eq!(file["reason"], "pending", "{file}");
                    (*path).to_owned()
                })
            })
            .collect()
        })
        .await
    };
    assert_eq!(missing.len() as u64, pending);

    // The worker finishes the graph once the rest is indexed, from the partial graph itself.
    while index_pending(&server.state).await.unwrap() > 0 {}
    assert_eq!(build_default_tips(&server.state).await.unwrap(), 1);
    let complete = {
        let repo = Arc::clone(&repo);
        step(move || graph(&repo, "status", &[])).await
    };
    assert_eq!(complete["status"], "ready");
    assert_eq!(complete["coverage"]["pending"], 0);
    assert_eq!(complete["coverage"]["analyzed"], 4);
    assert_eq!(build_default_tips(&server.state).await.unwrap(), 0);
    server.close().await;
}

#[tokio::test]
async fn endpoints_have_the_documented_shapes_and_errors() {
    let server = Server::start().await;
    let http = Http::new(&server);
    let repo = Arc::new(step(move || http.new_repo()).await);
    let pushed = Arc::clone(&repo);
    let commit = step(move || push1(&pushed, "main", None, "initial", &project()).id).await;
    settle(&server.state).await;
    let repo2 = Arc::clone(&repo);
    step(move || {
        let repo = repo2;
        let map = graph(&repo, "map", &[("depth", "1")]);
        assert_eq!(map["commit"], commit);
        assert_eq!(map["ref"], "main");
        assert_eq!(map["status"], "ready");
        assert_eq!(map["coverage"]["languages"], json!(["js", "php", "rust"]));
        let dirs = map["dirs"].as_array().unwrap();
        let root = dirs.iter().find(|dir| dir["path"] == "").unwrap();
        assert_eq!(root["files"], 4);
        let src = dirs.iter().find(|dir| dir["path"] == "src").unwrap();
        assert_eq!(src["files"], 3);
        assert_eq!(src["languages"], json!({"js":2,"rust":1}));
        for key in ["symbols", "exported", "entryPoints", "unanalyzed"] {
            assert!(src.get(key).is_some(), "{key}");
        }
        assert!(map["dirDeps"].is_array());
        let sub = graph(&repo, "map", &[("path", "src"), ("depth", "2")]);
        assert!(sub["dirs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|dir| dir["path"].as_str().unwrap().starts_with("src")));

        let file = graph(&repo, "file", &[("path", "src/main.ts")]);
        assert_eq!(file["path"], "src/main.ts");
        assert_eq!(file["lang"], "js");
        assert_eq!(file["analyzed"], true);
        for key in [
            "symbols",
            "imports",
            "uses",
            "usedBy",
            "ambiguous",
            "dynamic",
            "coverage",
            "commit",
        ] {
            assert!(file.get(key).is_some(), "{key}: {file}");
        }
        let readme = graph(&repo, "file", &[("path", "README.md")]);
        assert_eq!(
            (readme["analyzed"].clone(), readme["reason"].clone()),
            (json!(false), json!("unsupported"))
        );

        let impact = graph(
            &repo,
            "impact",
            &[("paths", "src/util.ts,README.md"), ("depth", "3")],
        );
        assert_eq!(impact["changed"].as_array().unwrap().len(), 2);
        assert_eq!(impact["changed"][0]["path"], "src/util.ts");
        assert!(impact["impacted"].is_array() && impact["dynamic"].is_array());
        assert_eq!(impact["notAnalyzed"], json!(["README.md"]));
        assert!(graph(
            &repo,
            "impact",
            &[("paths", "src/util.ts"), ("include", "candidates")]
        )["candidates"]
            .is_array());

        failure(
            &repo,
            "file",
            &[("path", "src/missing.ts")],
            404,
            "file_not_found",
        );
        failure(
            &repo,
            "file",
            &[("path", "src/main.ts"), ("ref", "nope")],
            404,
            "commit_not_found",
        );
        failure(&repo, "file", &[], 400, "invalid_request");
        failure(
            &repo,
            "file",
            &[("path", "src/main.ts"), ("include", "everything")],
            400,
            "invalid_request",
        );
        failure(&repo, "map", &[("depth", "9")], 400, "invalid_request");
        failure(&repo, "map", &[("depth", "0")], 400, "invalid_request");
        failure(&repo, "impact", &[], 400, "invalid_request");
        failure(
            &repo,
            "impact",
            &[("paths", "src/util.ts"), ("depth", "6")],
            400,
            "invalid_request",
        );
        failure(
            &repo,
            "impact",
            &[("paths", "src/util.ts"), ("symbol", "src/util.ts#greet")],
            400,
            "invalid_request",
        );
        failure(&repo, "impact", &[("base", "main")], 400, "invalid_request");
        failure(
            &repo,
            "impact",
            &[("paths", "nope.ts")],
            404,
            "file_not_found",
        );
        failure(
            &repo,
            "symbol",
            &[("path", "src/main.ts")],
            400,
            "invalid_request",
        );
        failure(
            &repo,
            "symbol",
            &[("path", "src/main.ts"), ("name", "nothing")],
            404,
            "symbol_not_found",
        );
    })
    .await;
    server.close().await;
}

#[tokio::test]
async fn compare_impact_reports_changed_files_and_the_next_build_is_incremental() {
    let server = Server::start().await;
    let http = Http::new(&server);
    let repo = Arc::new(step(move || http.new_repo()).await);
    let pushed = Arc::clone(&repo);
    let first = step(move || push1(&pushed, "main", None, "initial", &project()).id).await;
    settle(&server.state).await;
    let mut files = project();
    files.retain(|(path, _)| *path != "web/page.php");
    files.push((
        "src/util.ts",
        b"export function greet(name: string) {\n  return \"hello \" + name;\n}\n",
    ));
    files.push(("src/new.ts", b"export const added = 1;\n"));
    let pushed = Arc::clone(&repo);
    let base = first.clone();
    let second = step(move || push1(&pushed, "main", Some(&base), "second", &files).id).await;
    settle(&server.state).await;

    let repo2 = Arc::clone(&repo);
    let (base_id, head_id) = (first.clone(), second.clone());
    let (status, impact) = step(move || {
        (
            graph(&repo2, "status", &[]),
            graph(&repo2, "impact", &[("base", &base_id), ("head", &head_id)]),
        )
    })
    .await;
    // Built from the previous tip, relinking only what changed.
    assert_eq!(status["builtFrom"], first);
    assert!(
        status["stats"]["relinked"].as_u64().unwrap() <= 3,
        "{status}"
    );
    assert_eq!(impact["commit"], second);
    let changed: Vec<(String, String)> = impact["changed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            (
                item["path"].as_str().unwrap().into(),
                item["status"].as_str().unwrap().into(),
            )
        })
        .collect();
    assert!(
        changed.contains(&("src/util.ts".into(), "modified".into())),
        "{changed:?}"
    );
    assert!(changed.contains(&("src/new.ts".into(), "added".into())));
    assert!(changed.contains(&("web/page.php".into(), "deleted".into())));
    server.close().await;
}

#[tokio::test]
async fn old_graphs_are_dropped_but_the_default_tip_is_kept() {
    let server = Server::start_config(|config| config.fullrepo.graph.max_stored_per_repo = 2).await;
    let http = Http::new(&server);
    let repo = Arc::new(step(move || http.new_repo()).await);
    let pushed = Arc::clone(&repo);
    let commits = step(move || {
        let mut ids: Vec<String> = Vec::new();
        for n in 0..4 {
            let body = format!("export const n = {n};\n");
            let files = [("src/n.ts", body.as_bytes())];
            let id = push1(
                &pushed,
                "main",
                ids.last().map(String::as_str),
                &format!("c{n}"),
                &files,
            )
            .id;
            ids.push(id);
        }
        ids
    })
    .await;
    settle(&server.state).await;
    let (key, history) = (repo.key.clone(), commits.clone());
    let repo2 = Arc::clone(&repo);
    step(move || {
        // Requests for older commits build on first use.
        for id in &history[..3] {
            assert_eq!(graph(&repo2, "map", &[("ref", id)])["status"], "ready");
        }
    })
    .await;
    assert_eq!(rows(&server.state, GRAPH_ROWS, &key).await, 2);
    let tip: Option<String> = sqlx::query_scalar(
        "SELECT commit_id FROM fullrepo_graph_snapshots s JOIN fullrepo_repositories r ON r.id=s.repository_id
         WHERE r.repo_key=$1 AND commit_id=$2",
    )
    .bind(&key)
    .bind(commits.last().unwrap())
    .fetch_optional(&server.state.pool)
    .await
    .unwrap();
    assert!(tip.is_some(), "the default-branch tip graph was dropped");
    server.close().await;
}

#[tokio::test]
async fn cache_metrics_count_hits_and_entries() {
    let server = Server::start().await;
    let http = Http::new(&server);
    let repo = Arc::new(step(move || http.new_repo()).await);
    let pushed = Arc::clone(&repo);
    step(move || push1(&pushed, "main", None, "initial", &project())).await;
    settle(&server.state).await;
    let http = repo.http.clone();
    let repo2 = Arc::clone(&repo);
    let metrics = step(move || {
        for _ in 0..3 {
            graph(&repo2, "map", &[]);
        }
        http.req("GET", CACHE_ENDPOINT)
            .auth(&admin(&http))
            .send()
            .ok()
    })
    .await;
    assert_eq!(metrics["entries"], 1);
    assert!(metrics["hits"].as_u64().unwrap() >= 3, "{metrics}");
    assert!(metrics["cached_bytes"].as_u64().unwrap() > 0);
    server.close().await;
}

// ---------------------------------------------------------------- MCP

fn tool(repo: &Repo, auth: &Auth, name: &str, arguments: Value) -> Value {
    repo.http
        .req("POST", "/mcp")
        .auth(auth)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":name,"arguments":arguments}}))
        .send()
        .ok()
}

#[tokio::test]
async fn mcp_lists_the_graph_tools_and_returns_structured_results() {
    let server = Server::start().await;
    let http = Http::new(&server);
    let repo = Arc::new(step(move || http.new_repo()).await);
    let pushed = Arc::clone(&repo);
    step(move || push1(&pushed, "main", None, "initial", &project())).await;
    settle(&server.state).await;
    step(move || {
        let auth = repo.auth();
        let listed = repo
            .http
            .req("POST", "/mcp")
            .auth(&auth)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))
            .send()
            .ok();
        let tools = listed["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        for name in [
            "get_repo_map",
            "get_dependencies",
            "find_references",
            "get_impact",
        ] {
            assert!(names.contains(&name), "{name}");
            let tool = tools.iter().find(|tool| tool["name"] == name).unwrap();
            assert_eq!(tool["annotations"]["readOnlyHint"], true);
            assert!(tool["description"]
                .as_str()
                .unwrap()
                .to_lowercase()
                .contains("candidate"));
        }
        let map = tool(
            &repo,
            &auth,
            "get_repo_map",
            json!({"repo":repo.key,"depth":1}),
        );
        assert_eq!(map["result"]["isError"], false, "{map}");
        assert_eq!(map["result"]["structuredContent"]["status"], "ready");
        let dependencies = tool(
            &repo,
            &auth,
            "get_dependencies",
            json!({"repo":repo.key,"path":"src/main.ts","direction":"imports"}),
        );
        let value = &dependencies["result"]["structuredContent"];
        assert!(
            value.get("uses").is_some() && value.get("imports").is_some(),
            "{value}"
        );
        assert!(
            value.get("usedBy").is_none(),
            "the unused half is dropped: {value}"
        );
        let dependents = tool(
            &repo,
            &auth,
            "get_dependencies",
            json!({"repo":repo.key,"path":"src/util.ts","direction":"dependents"}),
        );
        assert!(dependents["result"]["structuredContent"]
            .get("uses")
            .is_none());
        let impact = tool(
            &repo,
            &auth,
            "get_impact",
            json!({"repo":repo.key,"paths":["src/util.ts","src/main.ts"]}),
        );
        assert_eq!(impact["result"]["isError"], false, "{impact}");
        assert_eq!(
            impact["result"]["structuredContent"]["changed"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let none = tool(&repo, &auth, "get_impact", json!({"repo":repo.key}));
        assert_eq!(
            none["error"]["code"], -32602,
            "one of paths, symbol, base+head is required"
        );
        let missing = tool(
            &repo,
            &auth,
            "find_references",
            json!({"repo":repo.key,"path":"src/util.ts","symbol":"greet"}),
        );
        assert!(
            missing["result"]["isError"] == true
                || missing.get("error").is_some()
                || missing["result"]["structuredContent"]["definition"].is_object()
        );
        let instructions = repo
            .http
            .req("POST", "/mcp")
            .auth(&auth)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize"}))
            .send()
            .ok();
        assert!(instructions["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("get_repo_map"));
    })
    .await;
    server.close().await;
}

// ---------------------------------------------------------------- isolation

struct Pair {
    a: Arc<Repo>,
    b: Arc<Repo>,
}

/// Two repositories with identical content and identical commit structure, owned by different users;
/// B also has a file that exists only there.
async fn twin_repositories(server: &Server) -> Pair {
    let http = Http::new(server);
    let (a, b) = step(move || {
        let (a, b) = (http.new_repo(), http.new_repo());
        let mut first = project();
        let first_a = push1(&a, "main", None, "one", &first);
        let first_b = push1(&b, "main", None, "one", &first);
        first.push(("src/second.ts", b"export const second = 2;\n"));
        push1(&a, "main", Some(&first_a.id), "two", &first);
        first.push(("secret/only_b.ts", b"export const secret = 1;\n"));
        push1(&b, "main", Some(&first_b.id), "two", &first);
        (a, b)
    })
    .await;
    Pair {
        a: Arc::new(a),
        b: Arc::new(b),
    }
}

#[tokio::test]
async fn identical_repositories_keep_separate_graphs_facts_and_cache_entries() {
    let server = Server::start().await;
    let Pair { a, b } = twin_repositories(&server).await;
    settle(&server.state).await;
    let (repo_a, repo_b) = (Arc::clone(&a), Arc::clone(&b));
    let (before_a, before_b) =
        step(move || (graph(&repo_a, "map", &[]), graph(&repo_b, "map", &[]))).await;
    assert_ne!(before_a["commit"], before_b["commit"]);

    // Own graph rows and own facts rows, on disjoint blobs.
    assert_eq!(rows(&server.state, GRAPH_ROWS, &a.key).await, 1);
    assert_eq!(rows(&server.state, GRAPH_ROWS, &b.key).await, 1);
    let (facts_a, facts_b) = (
        rows(&server.state, FACT_ROWS, &a.key).await,
        rows(&server.state, FACT_ROWS, &b.key).await,
    );
    assert!(facts_a > 0 && facts_b > 0);
    let shared: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM fullrepo_graph_facts f
         JOIN fullrepo_blobs x ON x.id=f.blob_id JOIN fullrepo_blobs y ON y.id=f.blob_id
         WHERE x.repository_id<>y.repository_id",
    )
    .fetch_one(&server.state.pool)
    .await
    .unwrap();
    assert_eq!(shared, 0);
    // One cache entry per repository.
    let http = a.http.clone();
    let metrics = step(move || {
        http.req("GET", CACHE_ENDPOINT)
            .auth(&admin(&http))
            .send()
            .ok()
    })
    .await;
    assert_eq!(metrics["entries"], 2);

    // Deleting A's graph and facts leaves B untouched, and A rebuilds without touching B.
    let built_b: String = sqlx::query_scalar(
        "SELECT built_at::text FROM fullrepo_graph_snapshots s JOIN fullrepo_repositories r ON r.id=s.repository_id WHERE r.repo_key=$1",
    )
    .bind(&b.key)
    .fetch_one(&server.state.pool)
    .await
    .unwrap();
    sqlx::query("DELETE FROM fullrepo_graph_snapshots WHERE repository_id=(SELECT id FROM fullrepo_repositories WHERE repo_key=$1)")
        .bind(&a.key)
        .execute(&server.state.pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM fullrepo_graph_facts WHERE blob_id IN (SELECT b.id FROM fullrepo_blobs b JOIN fullrepo_repositories r ON r.id=b.repository_id WHERE r.repo_key=$1)")
        .bind(&a.key)
        .execute(&server.state.pool)
        .await
        .unwrap();
    assert_eq!(rows(&server.state, GRAPH_ROWS, &b.key).await, 1);
    assert_eq!(rows(&server.state, FACT_ROWS, &b.key).await, facts_b);
    assert_eq!(rows(&server.state, FACT_ROWS, &a.key).await, 0);
    // A new commit in A is built from scratch (nothing to build on) and leaves B alone.
    let (repo_a, repo_b) = (Arc::clone(&a), Arc::clone(&b));
    let tip_a = before_a["commit"].as_str().unwrap().to_owned();
    let (status_a, after_b) = {
        let step_a = step(move || {
            let mut files = project();
            files.push(("src/second.ts", b"export const second = 2;\n"));
            files.push(("src/fourth.ts", b"export const fourth = 4;\n"));
            push1(&repo_a, "main", Some(&tip_a), "three", &files);
        });
        step_a.await;
        settle(&server.state).await;
        let repo_a = Arc::clone(&a);
        step(move || (graph(&repo_a, "status", &[]), graph(&repo_b, "map", &[]))).await
    };
    assert_eq!(status_a["status"], "ready");
    assert_eq!(status_a["builtFrom"], Value::Null);
    assert_eq!(status_a["coverage"]["analyzed"], 6);
    assert_eq!(rows(&server.state, FACT_ROWS, &a.key).await, 6);
    assert_eq!(after_b, before_b);
    assert_eq!(rows(&server.state, FACT_ROWS, &b.key).await, facts_b);
    let rebuilt_b: String = sqlx::query_scalar(
        "SELECT built_at::text FROM fullrepo_graph_snapshots s JOIN fullrepo_repositories r ON r.id=s.repository_id WHERE r.repo_key=$1",
    )
    .bind(&b.key)
    .fetch_one(&server.state.pool)
    .await
    .unwrap();
    assert_eq!(rebuilt_b, built_b);

    // A new commit in B changes nothing in A.
    let (repo_a, repo_b) = (Arc::clone(&a), Arc::clone(&b));
    let tip_b = before_b["commit"].as_str().unwrap().to_owned();
    let snapshot_a = step(move || {
        let before = graph(&repo_a, "map", &[]);
        let mut files = project();
        files.push(("src/third.ts", b"export const third = 3;\n"));
        push1(&repo_b, "main", Some(&tip_b), "three", &files);
        (before, graph(&repo_a, "map", &[]))
    })
    .await;
    assert_eq!(snapshot_a.0, snapshot_a.1);
    server.close().await;
}

#[tokio::test]
async fn responses_for_one_repository_never_mention_paths_of_another() {
    let server = Server::start().await;
    let Pair { a, b } = twin_repositories(&server).await;
    settle(&server.state).await;
    step(move || {
        let mut seen = vec![
            graph(&a, "map", &[]),
            graph(&a, "status", &[]),
            graph(&a, "file", &[("path", "src/main.ts")]),
            graph(
                &a,
                "impact",
                &[
                    ("paths", "src/util.ts,src/second.ts"),
                    ("include", "candidates"),
                ],
            ),
        ]
        .into_iter()
        .map(|value| value.to_string())
        .collect::<Vec<_>>();
        seen.push(
            tool(
                &a,
                &a.auth(),
                "get_repo_map",
                json!({"repo":a.key,"depth":4}),
            )
            .to_string(),
        );
        for text in &seen {
            assert!(
                !text.contains("only_b") && !text.contains("secret/"),
                "{text}"
            );
        }
        // B's own paths are not reachable through A, and A's own are through B only if they exist there.
        failure(
            &a,
            "file",
            &[("path", "secret/only_b.ts")],
            404,
            "file_not_found",
        );
        failure(
            &a,
            "impact",
            &[("paths", "secret/only_b.ts")],
            404,
            "file_not_found",
        );
        assert!(graph(&b, "map", &[]).to_string().contains("secret"));
    })
    .await;
    server.close().await;
}

#[tokio::test]
async fn without_access_to_a_repository_every_graph_endpoint_and_tool_is_refused() {
    let server = Server::start().await;
    let Pair { a, b } = twin_repositories(&server).await;
    settle(&server.state).await;
    // Cached and stored: B's graph is warm before the outsider asks.
    let warm = Arc::clone(&b);
    step(move || graph(&warm, "map", &[])).await;
    step(move || {
        let outsider = a.owner.clone();
        let outsider_pat = a.auth();
        let denied = |endpoint: &str, query: &[(&str, &str)]| {
            let mut request = b.get(&format!("/graph/{endpoint}")).auth(&outsider.jwt());
            for (key, value) in query {
                request = request.query(key, value);
            }
            let response = request.send();
            assert!(
                matches!(response.status, 403 | 404),
                "{endpoint}: {} {}",
                response.status,
                response.text()
            );
            assert!(!response.text().contains("src/main.ts"));
        };
        denied("status", &[]);
        denied("map", &[]);
        denied("file", &[("path", "src/main.ts")]);
        denied("symbol", &[("path", "src/util.ts"), ("name", "greet")]);
        denied("impact", &[("paths", "src/util.ts")]);
        for (name, arguments) in [
            ("get_repo_map", json!({"repo":b.key})),
            (
                "get_dependencies",
                json!({"repo":b.key,"path":"src/main.ts"}),
            ),
            (
                "find_references",
                json!({"repo":b.key,"path":"src/util.ts","symbol":"greet"}),
            ),
            ("get_impact", json!({"repo":b.key,"paths":["src/util.ts"]})),
        ] {
            let response = tool_raw(&b, &outsider_pat, name, arguments);
            let failed = response["result"]["isError"] == true || response.get("error").is_some();
            assert!(failed, "{name}: {response}");
            assert!(
                !response.to_string().contains("src/main.ts"),
                "{name}: {response}"
            );
        }

        // A task token scoped to repository A cannot read B's graph, over REST or MCP.
        let task = b
            .http
            .req("POST", &a.api("/task-tokens"))
            .auth(&a.owner.jwt())
            .json(&json!({"name":"task","writablePaths":["src/"]}))
            .send()
            .expect(201)
            .json();
        let credential = Auth::Basic(
            task["email"].as_str().unwrap().into(),
            task["token"].as_str().unwrap().into(),
        );
        let own = a.get("/graph/map").auth(&credential).send();
        assert_eq!(own.status, 200, "{}", own.text());
        let response = b.get("/graph/map").auth(&credential).send();
        assert!(matches!(response.status, 403 | 404), "{}", response.status);
        let response = tool_raw(&b, &credential, "get_repo_map", json!({"repo":b.key}));
        assert!(
            response["result"]["isError"] == true || response.get("error").is_some(),
            "{response}"
        );
        let response = tool_raw(&a, &credential, "get_repo_map", json!({"repo":a.key}));
        assert_eq!(response["result"]["isError"], false, "{response}");
    })
    .await;
    server.close().await;
}

fn tool_raw(repo: &Repo, auth: &Auth, name: &str, arguments: Value) -> Value {
    repo.http
        .req("POST", "/mcp")
        .auth(auth)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":name,"arguments":arguments}}))
        .send()
        .json()
}

// ---------------------------------------------------------------- real analysis (needs Part A)

type World = std::collections::BTreeMap<String, Vec<u8>>;
type Edit = Box<dyn Fn(&mut World)>;

fn world(files: &[(&str, &str)]) -> World {
    files
        .iter()
        .map(|(path, content)| ((*path).to_owned(), content.as_bytes().to_vec()))
        .collect()
}

fn push_world(repo: &Repo, base: Option<&str>, message: &str, world: &World) -> String {
    let files: Vec<(&str, &[u8])> = world
        .iter()
        .map(|(path, content)| (path.as_str(), content.as_slice()))
        .collect();
    push1(repo, "main", base, message, &files).id
}

const TSCONFIG: &str = r#"{"compilerOptions":{"baseUrl":".","paths":{"@lib/*":["src/lib/*"]}}}"#;
const MAIN_TS: &str = "import { greet } from \"./util\";\nimport { Store } from \"@lib/store\";\n\nexport function run() {\n  const store = new Store();\n  return greet(store.name());\n}\n";
const UTIL_TS: &str = "export function greet(name: string) {\n  return \"hi \" + name;\n}\n";
const STORE_TS: &str = "export class Store {\n  name() {\n    return \"store\";\n  }\n}\n";
const DYN_TS: &str =
    "export async function load(name: string) {\n  return import(\"./plugins/\" + name);\n}\n";
const RENDER_A: &str = "export function render() {\n  return 1;\n}\n";
const RENDER_B: &str = "export function render() {\n  return 2;\n}\n";
const RENDER_USE: &str = "export function go() {\n  return render();\n}\n";
const COMPOSER: &str = r#"{"autoload":{"psr-4":{"App\\":"app/"}}}"#;
const MAILER_PHP: &str = "<?php\nnamespace App\\Service;\n\nclass Mailer\n{\n    public function send(string $to): bool\n    {\n        return true;\n    }\n}\n";
const NOTIFY_PHP: &str = "<?php\nnamespace App\\Controller;\n\nuse App\\Service\\Mailer;\n\nclass Notify\n{\n    public function run(): bool\n    {\n        $mailer = new Mailer();\n        return $mailer->send(\"a@b\");\n    }\n}\n";
const CARGO: &str = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n";
const LIB_RS: &str = "pub mod run;\npub mod util;\n";
const UTIL_RS: &str = "pub fn double(x: u32) -> u32 {\n    x * 2\n}\n";
const RUN_RS: &str = "use crate::util::double;\n\npub fn go() -> u32 {\n    double(4)\n}\n";

fn fixtures() -> World {
    world(&[
        ("tsconfig.json", TSCONFIG),
        ("src/main.ts", MAIN_TS),
        ("src/util.ts", UTIL_TS),
        ("src/lib/store.ts", STORE_TS),
        ("src/dyn.ts", DYN_TS),
        ("src/amb/a.ts", RENDER_A),
        ("src/amb/b.ts", RENDER_B),
        ("src/amb/use.ts", RENDER_USE),
        ("composer.json", COMPOSER),
        ("app/Service/Mailer.php", MAILER_PHP),
        ("app/Controller/Notify.php", NOTIFY_PHP),
        ("Cargo.toml", CARGO),
        ("src/lib.rs", LIB_RS),
        ("src/util.rs", UTIL_RS),
        ("src/run.rs", RUN_RS),
    ])
}

fn listed(value: &Value, key: &str) -> Vec<Value> {
    value[key]
        .as_array()
        .unwrap_or_else(|| panic!("{key}: {value}"))
        .clone()
}

fn has(items: &[Value], expected: Value) -> bool {
    items.iter().any(|item| {
        expected
            .as_object()
            .unwrap()
            .iter()
            .all(|(key, value)| item.get(key) == Some(value))
    })
}

#[tokio::test]
async fn real_analysis_links_imports_references_and_impact() {
    let server = Server::start().await;
    let http = Http::new(&server);
    let repo = Arc::new(step(move || http.new_repo()).await);
    let pushed = Arc::clone(&repo);
    step(move || push_world(&pushed, None, "fixtures", &fixtures())).await;
    settle(&server.state).await;
    step(move || {
        // TypeScript: relative import, tsconfig path alias, bound names.
        let main = graph(&repo, "file", &[("path", "src/main.ts")]);
        let imports = listed(&main, "imports");
        assert!(has(&imports, json!({"spec":"./util","status":"exact","paths":["src/util.ts"]})), "{main}");
        assert!(has(&imports, json!({"spec":"@lib/store","status":"exact","paths":["src/lib/store.ts"]})), "{main}");
        let uses = listed(&main, "uses");
        assert!(has(&uses, json!({"path":"src/util.ts","kind":"import","confidence":"exact"})));
        assert!(has(&uses, json!({"path":"src/util.ts","symbol":"greet","confidence":"resolved"})));
        assert!(has(&uses, json!({"path":"src/lib/store.ts","symbol":"Store","confidence":"resolved"})));
        let util = graph(&repo, "file", &[("path", "src/util.ts")]);
        assert!(has(&listed(&util, "usedBy"), json!({"path":"src/main.ts","symbol":"run","toSymbol":"greet","confidence":"resolved"})), "{util}");

        let references = graph(&repo, "symbol", &[("path", "src/util.ts"), ("name", "greet")]);
        assert_eq!(references["definition"]["kind"], "function");
        assert!(has(&listed(&references, "references"), json!({"path":"src/main.ts","symbol":"run","confidence":"resolved"})));
        let by_symbol = graph(&repo, "impact", &[("symbol", "src/util.ts#greet"), ("depth", "2")]);
        assert!(has(&listed(&by_symbol, "impacted"), json!({"path":"src/main.ts","symbol":"run","distance":1})), "{by_symbol}");
        let by_file = graph(&repo, "impact", &[("paths", "src/util.ts")]);
        assert!(has(&listed(&by_file, "impacted"), json!({"path":"src/main.ts","distance":1})));
        // Methods are addressed as Class.method.
        let method = graph(&repo, "symbol", &[("path", "src/lib/store.ts"), ("name", "Store.name")]);
        assert_eq!(method["definition"]["kind"], "method");

        // The same name in two files is ambiguous: no edge, but counted.
        let ambiguous = graph(&repo, "file", &[("path", "src/amb/use.ts")]);
        assert!(has(&listed(&ambiguous, "ambiguous"), json!({"name":"render","definitions":2})), "{ambiguous}");
        assert!(listed(&ambiguous, "uses").iter().all(|edge| edge["symbol"] != "render"));
        let render = graph(&repo, "symbol", &[("path", "src/amb/a.ts"), ("name", "render")]);
        assert_eq!(render["references"], json!([]));
        assert_eq!(render["ambiguous"]["count"], 1);

        // A computed import is reported, not guessed.
        let dynamic = graph(&repo, "file", &[("path", "src/dyn.ts")]);
        assert_eq!(listed(&dynamic, "dynamic").len(), 1, "{dynamic}");

        // PHP: PSR-4 resolution; a method call on a variable is never guessed.
        let notify = graph(&repo, "file", &[("path", "app/Controller/Notify.php")]);
        assert!(has(&listed(&notify, "imports"), json!({"status":"exact","paths":["app/Service/Mailer.php"]})), "{notify}");
        assert!(has(&listed(&notify, "uses"), json!({"path":"app/Service/Mailer.php","symbol":"Mailer","confidence":"resolved"})));
        let mailer = graph(&repo, "file", &[("path", "app/Service/Mailer.php")]);
        assert!(!has(&listed(&mailer, "usedBy"), json!({"toSymbol":"Mailer.send"})));
        let guessed = graph(&repo, "file", &[("path", "app/Service/Mailer.php"), ("include", "candidates")]);
        // A method call on a variable of unknown type is not guessed at all, not even as a candidate.
        assert!(!has(&listed(&guessed, "usedBy"), json!({"path":"app/Controller/Notify.php","toSymbol":"Mailer.send"})), "{guessed}");
        let impact = graph(&repo, "impact", &[("symbol", "app/Service/Mailer.php#Mailer.send"), ("include", "candidates")]);
        assert!(listed(&impact, "impacted").iter().all(|hit| hit["confidence"] != "candidate"));
        assert!(!has(&listed(&impact, "candidates"), json!({"path":"app/Controller/Notify.php"})), "{impact}");

        // Rust: module tree and `use crate::…`.
        let lib = graph(&repo, "file", &[("path", "src/lib.rs")]);
        assert!(has(&listed(&lib, "uses"), json!({"path":"src/util.rs","kind":"import","confidence":"exact"})));
        let run = graph(&repo, "file", &[("path", "src/run.rs")]);
        assert!(has(&listed(&run, "uses"), json!({"path":"src/util.rs","symbol":"double","confidence":"resolved"})), "{run}");
        assert_eq!(graph(&repo, "status", &[])["coverage"]["analyzed"], 12);
    })
    .await;
    server.close().await;
}

#[tokio::test]
async fn real_analysis_incremental_graph_equals_a_full_build() {
    let server = Server::start().await;
    let http = Http::new(&server);
    let (incremental, fresh) = step(move || (http.new_repo(), http.new_repo())).await;
    let (incremental, fresh) = (Arc::new(incremental), Arc::new(fresh));

    let mut files = fixtures();
    let mut tip: Option<String> = None;
    let edits: Vec<Edit> = vec![
        Box::new(|_| {}),
        // a body change
        Box::new(|w| {
            w.insert(
                "src/util.ts".into(),
                UTIL_TS.replace("hi ", "hello ").into_bytes(),
            );
        }),
        // an added file that defines a name used elsewhere and a new importer
        Box::new(|w| {
            w.insert(
                "src/more.ts".into(),
                b"import { greet } from \"./util\";\nexport const m = greet(\"m\");\n".to_vec(),
            );
            w.insert("src/amb/c.ts".into(), RENDER_A.as_bytes().to_vec());
        }),
        // a deletion
        Box::new(|w| {
            w.remove("src/lib/store.ts");
        }),
        // a rename
        Box::new(|w| {
            let util = w.remove("src/util.ts").unwrap();
            w.insert("src/helpers.ts".into(), util);
            w.insert(
                "src/main.ts".into(),
                MAIN_TS.replace("./util", "./helpers").into_bytes(),
            );
        }),
        // a config change
        Box::new(|w| {
            w.insert(
                "tsconfig.json".into(),
                br#"{"compilerOptions":{"baseUrl":".","paths":{"@lib/*":["src/amb/*"]}}}"#.to_vec(),
            );
        }),
    ];
    for (index, edit) in edits.iter().enumerate() {
        edit(&mut files);
        let (repo, base, snapshot) = (Arc::clone(&incremental), tip.clone(), files.clone());
        tip = Some(
            step(move || push_world(&repo, base.as_deref(), &format!("step {index}"), &snapshot))
                .await,
        );
        settle(&server.state).await;
    }
    let (repo, snapshot) = (Arc::clone(&fresh), files.clone());
    step(move || push_world(&repo, None, "final", &snapshot)).await;
    settle(&server.state).await;

    step(move || {
        let status = graph(&incremental, "status", &[]);
        assert!(
            status["builtFrom"].is_string(),
            "the last build was not incremental: {status}"
        );
        assert_eq!(graph(&fresh, "status", &[])["builtFrom"], Value::Null);
        let strip = |mut value: Value| {
            for key in ["commit", "ref", "status"] {
                value.as_object_mut().unwrap().remove(key);
            }
            value
        };
        assert_eq!(
            strip(graph(&incremental, "map", &[("depth", "4")])),
            strip(graph(&fresh, "map", &[("depth", "4")]))
        );
        for path in files.keys() {
            let (left, right) = (
                strip(graph(
                    &incremental,
                    "file",
                    &[("path", path), ("include", "candidates")],
                )),
                strip(graph(
                    &fresh,
                    "file",
                    &[("path", path), ("include", "candidates")],
                )),
            );
            assert_eq!(left, right, "{path}");
        }
    })
    .await;
    server.close().await;
}

#[tokio::test]
async fn real_analysis_compare_impact_uses_symbol_ranges_removed_symbols_and_deletions() {
    let server = Server::start().await;
    let http = Http::new(&server);
    let repo = Arc::new(step(move || http.new_repo()).await);
    let base_world = fixtures();
    let mut body = base_world.clone();
    body.insert(
        "src/util.ts".into(),
        UTIL_TS.replace("hi ", "hello ").into_bytes(),
    );
    let mut renamed = base_world.clone();
    renamed.insert(
        "src/util.ts".into(),
        UTIL_TS.replace("greet", "welcome").into_bytes(),
    );
    let mut deleted = base_world.clone();
    deleted.remove("src/util.ts");
    let pushed = Arc::clone(&repo);
    let ids = step(move || {
        let base = push_world(&pushed, None, "base", &base_world);
        let ids: Vec<String> = [("body", &body), ("rename", &renamed), ("delete", &deleted)]
            .iter()
            .map(|(name, world)| {
                // Each variant is its own branch tip on top of the base commit.
                let files: Vec<(&str, &[u8])> = world
                    .iter()
                    .map(|(p, c)| (p.as_str(), c.as_slice()))
                    .collect();
                let commit = make_commit(Some(&base), None, name, name, &files);
                push_ok(&pushed, name, None, &[&commit]);
                commit.id
            })
            .collect();
        [vec![base], ids].concat()
    })
    .await;
    settle(&server.state).await;
    for id in &ids {
        // Other refs build on first request.
        let (repo, id) = (Arc::clone(&repo), id.clone());
        step(move || graph(&repo, "status", &[("ref", &id)])).await;
    }
    step(move || {
        let compare = |head: &str| graph(&repo, "impact", &[("base", &ids[0]), ("head", head)]);
        let body = compare(&ids[1]);
        assert_eq!(body["changed"][0]["status"], "modified");
        assert_eq!(body["changed"][0]["symbols"][0]["name"], "greet", "{body}");
        assert!(
            has(
                &listed(&body, "impacted"),
                json!({"path":"src/main.ts","symbol":"run"})
            ),
            "{body}"
        );
        let renamed = compare(&ids[2]);
        assert_eq!(
            renamed["changed"][0]["removedSymbols"],
            json!(["greet"]),
            "{renamed}"
        );
        assert!(
            has(&listed(&renamed, "impacted"), json!({"path":"src/main.ts"})),
            "{renamed}"
        );
        let deleted = compare(&ids[3]);
        assert_eq!(deleted["changed"][0]["status"], "deleted");
        assert!(
            has(&listed(&deleted, "impacted"), json!({"path":"src/main.ts"})),
            "{deleted}"
        );
    })
    .await;
    server.close().await;
}

#[tokio::test]
async fn real_analysis_never_links_across_repositories() {
    let server = Server::start().await;
    let http = Http::new(&server);
    let (a, b) = step(move || (http.new_repo(), http.new_repo())).await;
    let (a, b) = (Arc::new(a), Arc::new(b));
    let (repo_a, repo_b) = (Arc::clone(&a), Arc::clone(&b));
    step(move || {
        push_world(&repo_a, None, "a", &fixtures());
        // B has the same code plus a caller that, in B, would guess util.ts#greet by name.
        let mut files = fixtures();
        files.insert(
            "src/only_b.ts".into(),
            b"export function stray() {\n  return greet(\"b\");\n}\n".to_vec(),
        );
        push_world(&repo_b, None, "b", &files);
    })
    .await;
    settle(&server.state).await;
    step(move || {
        let in_b = graph(
            &b,
            "file",
            &[("path", "src/util.ts"), ("include", "candidates")],
        );
        assert!(
            has(
                &listed(&in_b, "usedBy"),
                json!({"path":"src/only_b.ts","confidence":"candidate"})
            ),
            "{in_b}"
        );
        let in_a = graph(
            &a,
            "file",
            &[("path", "src/util.ts"), ("include", "candidates")],
        );
        assert!(!in_a.to_string().contains("only_b"), "{in_a}");
        let impact = graph(
            &a,
            "impact",
            &[
                ("paths", "src/util.ts"),
                ("include", "candidates"),
                ("depth", "5"),
            ],
        );
        assert!(!impact.to_string().contains("only_b"), "{impact}");
        let references = graph(
            &a,
            "symbol",
            &[
                ("path", "src/util.ts"),
                ("name", "greet"),
                ("include", "candidates"),
            ],
        );
        assert!(!references.to_string().contains("only_b"), "{references}");
        let mcp = tool(
            &a,
            &a.auth(),
            "get_impact",
            json!({"repo":a.key,"paths":["src/util.ts"],"includeCandidates":true}),
        );
        assert!(!mcp.to_string().contains("only_b"), "{mcp}");
    })
    .await;
    server.close().await;
}

#[tokio::test]
async fn real_analysis_mcp_tools_answer_with_the_same_facts_as_rest() {
    let server = Server::start().await;
    let http = Http::new(&server);
    let repo = Arc::new(step(move || http.new_repo()).await);
    let pushed = Arc::clone(&repo);
    step(move || push_world(&pushed, None, "fixtures", &fixtures())).await;
    settle(&server.state).await;
    step(move || {
        let auth = repo.auth();
        let references = tool(
            &repo,
            &auth,
            "find_references",
            json!({"repo":repo.key,"path":"src/util.ts","symbol":"greet"}),
        );
        let value = &references["result"]["structuredContent"];
        assert!(
            has(
                &listed(value, "references"),
                json!({"path":"src/main.ts","symbol":"run"})
            ),
            "{value}"
        );
        let dependencies = tool(
            &repo,
            &auth,
            "get_dependencies",
            json!({"repo":repo.key,"path":"src/main.ts","direction":"imports"}),
        );
        assert!(has(
            &listed(&dependencies["result"]["structuredContent"], "uses"),
            json!({"path":"src/util.ts","confidence":"exact"})
        ));
        let impact = tool(
            &repo,
            &auth,
            "get_impact",
            json!({"repo":repo.key,"symbol":"src/util.ts#greet"}),
        );
        assert!(has(
            &listed(&impact["result"]["structuredContent"], "impacted"),
            json!({"path":"src/main.ts"})
        ));
        let map = tool(
            &repo,
            &auth,
            "get_repo_map",
            json!({"repo":repo.key,"depth":2}),
        );
        assert_eq!(
            map["result"]["structuredContent"]["coverage"]["analyzed"],
            12
        );
    })
    .await;
    server.close().await;
}

#[tokio::test]
async fn generated_files_stay_out_of_the_graph_and_of_code_search() {
    let server = Server::start().await;
    let http = Http::new(&server);
    let repo = Arc::new(step(move || http.new_repo()).await);
    let pushed = Arc::clone(&repo);
    let files = world(&[
        (
            ".gitattributes",
            "gen/** linguist-generated\ngen/keep.ts -linguist-generated\n",
        ),
        (
            "src/main.ts",
            "import { render } from '../gen/client';\nexport function run() { render(); }\n",
        ),
        ("gen/client.ts", "export function render() {}\n"),
        ("gen/keep.ts", "export function render() {}\n"),
    ]);
    step(move || push_world(&pushed, None, "generated", &files)).await;
    settle(&server.state).await;
    step(move || {
        let status = graph(&repo, "status", &[]);
        assert_eq!(status["coverage"]["generated"], 1, "{status}");
        assert_eq!(status["coverage"]["analyzed"], 2, "{status}");
        let client = graph(&repo, "file", &[("path", "gen/client.ts")]);
        assert_eq!(
            (client["analyzed"].clone(), client["reason"].clone()),
            (json!(false), json!("generated"))
        );
        // The import still names the file; no symbol of it is linked.
        let main = graph(&repo, "file", &[("path", "src/main.ts")]);
        assert!(
            listed(&main, "uses")
                .iter()
                .all(|edge| edge["symbol"] != "render"),
            "{main}"
        );

        let found = repo
            .get("/search")
            .query("q", "render")
            .query("type", "code")
            .send()
            .ok();
        let paths: Vec<&str> = found["code"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["path"].as_str().unwrap())
            .collect();
        assert!(
            paths.contains(&"gen/keep.ts") && !paths.contains(&"gen/client.ts"),
            "{found}"
        );
        assert_eq!(found["index"]["skipped"]["generated"], 1, "{found}");
        assert!(
            has(
                &listed(&found["index"], "skippedPaths"),
                json!({"path":"gen/client.ts","reason":"generated"})
            ),
            "{found}"
        );
        // Path search and reading still work.
        let by_path = repo
            .get("/search")
            .query("q", "client")
            .query("type", "path")
            .send()
            .ok();
        assert!(
            by_path["path"]["items"]
                .to_string()
                .contains("gen/client.ts"),
            "{by_path}"
        );
    })
    .await;
    server.close().await;
}
