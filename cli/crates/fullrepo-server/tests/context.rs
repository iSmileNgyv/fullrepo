//! N — incremental AI context: knownHash reads, changes since a commit, freshness checks, the
//! budgeted file package, MCP tools and repository isolation.
mod common;

use common::*;
use fullrepo_server::{graph::build_default_tips, search::index_pending, AppState};
use serde_json::{json, Value};
use std::sync::Arc;

async fn step<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(work).await.unwrap()
}

async fn settle(state: &AppState) {
    while index_pending(state).await.unwrap() > 0 {}
    build_default_tips(state).await.unwrap();
}

const UTIL_V1: &[u8] = b"export function greet(name: string) {\n  return \"hi \" + name;\n}\n\nexport function bye() {\n  return \"bye\";\n}\n";
const UTIL_V2: &[u8] = b"// greeting helpers\n\nexport function greet(name: string) {\n  return \"hello \" + name;\n}\n\nexport function bye() {\n  return \"bye\";\n}\n\nexport function wave() {\n  return 1;\n}\n";

fn v1() -> Vec<(&'static str, &'static [u8])> {
    vec![
        ("README.md", b"# demo\n"),
        (
            "src/main.ts",
            b"import { greet } from \"./util\";\nexport function run() {\n  return greet(\"x\");\n}\n",
        ),
        ("src/util.ts", UTIL_V1),
        ("src/old.ts", b"export const old = 1;\n"),
        ("notes/a.txt", b"same text\n"),
    ]
}

/// v1 with util.ts edited, old.ts deleted, notes/a.txt renamed, a new file added.
fn v2() -> Vec<(&'static str, &'static [u8])> {
    vec![
        ("README.md", b"# demo\n"),
        (
            "src/main.ts",
            b"import { greet } from \"./util\";\nexport function run() {\n  return greet(\"x\");\n}\n",
        ),
        ("src/util.ts", UTIL_V2),
        ("notes/b.txt", b"same text\n"),
        ("src/new.ts", b"export function fresh() {}\n"),
    ]
}

fn tool(repo: &Repo, auth: &Auth, name: &str, arguments: Value) -> Value {
    repo.http
        .req("POST", "/mcp")
        .auth(auth)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":name,"arguments":arguments}}))
        .send()
        .ok()
}

fn structured(response: &Value) -> &Value {
    assert_eq!(response["result"]["isError"], false, "{response}");
    &response["result"]["structuredContent"]
}

fn find<'a>(list: &'a Value, path: &str) -> &'a Value {
    list.as_array()
        .unwrap()
        .iter()
        .find(|item| item["path"] == path)
        .unwrap_or_else(|| panic!("{path} not in {list}"))
}

fn symbol<'a>(file: &'a Value, name: &str) -> &'a Value {
    file["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == name)
        .unwrap_or_else(|| panic!("{name} not in {file}"))
}

fn names(list: &Value) -> Vec<&str> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|item| item["name"].as_str().unwrap())
        .collect()
}

fn context(repo: &Repo, query: &[(&str, &str)]) -> Value {
    let mut request = repo.get("/context/files");
    for (key, value) in query {
        request = request.query(key, value);
    }
    request.send().ok()
}

// ---------------------------------------------------------------- read_file knownHash

#[tokio::test]
async fn known_hash_answers_not_modified_without_content() {
    run(|http| {
        let repo = http.new_repo();
        let first = push1(&repo, "main", None, "one", &v1());
        let read = repo.get("/content/src/util.ts").send().expect(200);
        let hash = read.header("x-fullrepo-blob").unwrap().to_owned();
        assert_eq!(read.header("etag"), Some(format!("\"{hash}\"").as_str()));

        let same = repo
            .get("/content/src/util.ts")
            .query("knownHash", &hash)
            .send()
            .expect(304);
        assert!(same.text().is_empty());
        assert_eq!(same.header("x-fullrepo-blob"), Some(hash.as_str()));
        assert_eq!(same.header("x-fullrepo-commit"), Some(first.id.as_str()));
        repo.get("/content/src/util.ts")
            .header("if-none-match", &format!("\"{hash}\""))
            .send()
            .expect(304);
        let other = repo
            .get("/content/src/util.ts")
            .query("knownHash", "0000")
            .send()
            .expect(200);
        assert_eq!(other.text().as_bytes(), UTIL_V1);

        // MCP: the hash comes back with the content, and a known hash returns no content.
        let auth = repo.auth();
        let args = json!({"repo":repo.key,"path":"src/util.ts"});
        let full = tool(&repo, &auth, "read_file", args.clone());
        assert_eq!(structured(&full)["hash"], json!(hash));
        let mut known = args.clone();
        known["knownHash"] = json!(hash);
        let unchanged = tool(&repo, &auth, "read_file", known.clone());
        let value = structured(&unchanged);
        assert_eq!(value["unchanged"], true);
        assert_eq!(value["hash"], json!(hash));
        assert!(value.get("content").is_none(), "{value}");

        push1(&repo, "main", Some(&first.id), "two", &v2());
        let changed = tool(&repo, &auth, "read_file", known);
        let value = structured(&changed);
        assert!(value.get("unchanged").is_none(), "{value}");
        assert_eq!(value["content"].as_str().unwrap().as_bytes(), UTIL_V2);
        assert_ne!(value["hash"], json!(hash));
    })
    .await;
}

// ---------------------------------------------------------------- changes since

#[tokio::test]
async fn changes_since_lists_files_symbols_renames_findings_and_docs() {
    let server = Server::start().await;
    let http = Http::new(&server);
    let repo = Arc::new(step(move || http.new_repo()).await);
    let setup = Arc::clone(&repo);
    let (first, second) = step(move || {
        let repo = setup;
        let first = push1(&repo, "main", None, "one", &v1());
        let finding = repo
            .post(
                "/findings",
                &json!({"ref":"main","path":"src/util.ts","lineStart":1,"lineEnd":3,
                    "category":"bug","severity":"medium","title":"greet is wrong"}),
            )
            .send()
            .expect(201)
            .json();
        let doc = repo
            .post("/docs", &json!({"title":"Util","content":"About util"}))
            .send()
            .expect(201)
            .json();
        repo.put(
            &format!("/docs/{}/paths", doc["id"]),
            &json!({"paths":["src/util.ts"]}),
        )
        .send()
        .expect(200);
        let second = push1(&repo, "main", Some(&first.id), "two", &v2());
        assert!(finding["finding"]["id"].is_i64() || finding["id"].is_i64());
        (first, second)
    })
    .await;
    settle(&server.state).await;
    step(move || {
        let changes = repo
            .get("/context/changes")
            .query("since", &first.id)
            .send()
            .ok();
        assert_eq!(changes["since"], json!(first.id));
        assert_eq!(changes["asOf"], json!(second.id));
        assert_eq!(changes["unchanged"], false);
        let files = &changes["files"];
        let statuses: Vec<(&str, &str)> = files
            .as_array()
            .unwrap()
            .iter()
            .map(|file| {
                (
                    file["path"].as_str().unwrap(),
                    file["status"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            statuses,
            [
                ("notes/b.txt", "renamed"),
                ("src/new.ts", "added"),
                ("src/old.ts", "deleted"),
                ("src/util.ts", "modified"),
            ]
        );
        assert_eq!(find(files, "notes/b.txt")["from"], "notes/a.txt");
        let util = find(files, "src/util.ts");
        assert_eq!(util["previousHash"], json!(sha256_hex(UTIL_V1)));
        assert_eq!(util["hash"], json!(sha256_hex(UTIL_V2)));
        // Only greet's body changed; bye only moved (same hash), wave is new.
        assert_eq!(names(&util["symbols"]["changed"]), ["greet"]);
        assert_eq!(names(&util["symbols"]["added"]), ["wave"]);
        // The new header comment is outside every symbol: reported so the client can read the diff.
        assert_eq!(
            util["outsideSymbols"][0],
            json!({"line":1,"endLine":2}),
            "{util}"
        );
        assert_eq!(util["symbols"]["removed"], json!([]));
        assert!(util["linesAdded"].as_u64().unwrap() > 0);
        let greet = &util["symbols"]["changed"][0];
        assert_eq!(
            (greet["line"].as_u64(), greet["endLine"].as_u64()),
            (Some(3), Some(5))
        );

        let findings = changes["findings"].as_array().unwrap();
        assert_eq!(findings.len(), 1, "{changes}");
        assert_eq!(findings[0]["path"], "src/util.ts");
        assert_eq!(changes["docs"][0]["title"], "Util");
        // The graph links main.ts to util.ts; the impact covers it when the graphs are ready.
        let impact = &changes["impact"];
        if impact["status"] == "ready" {
            assert!(
                impact["impacted"].to_string().contains("src/main.ts"),
                "{impact}"
            );
        } else {
            assert_eq!(impact["status"], "building", "{impact}");
        }

        // A paths filter and a limit narrow the answer.
        let narrowed = repo
            .get("/context/changes")
            .query("since", &first.id)
            .query("paths", "src/util.ts,notes")
            .query("limit", "1")
            .send()
            .ok();
        assert_eq!(narrowed["files"].as_array().unwrap().len(), 1);
        assert_eq!(narrowed["files"][0]["path"], "notes/b.txt");
        assert_eq!(narrowed["truncated"]["files"], json!({"total":2,"shown":1}));

        // Nothing changed since the tip; the cursor stays.
        let none = repo
            .get("/context/changes")
            .query("since", "main")
            .send()
            .ok();
        assert_eq!(none["unchanged"], true);
        assert_eq!(none["asOf"], json!(second.id));
        expect_error(repo.get("/context/changes").send(), 400, "invalid_request");
        expect_error(
            repo.get("/context/changes")
                .query("since", &"f".repeat(64))
                .send(),
            404,
            "commit_not_found",
        );

        let mcp = tool(
            &repo,
            &repo.auth(),
            "get_changes_since",
            json!({"repo":repo.key,"since":first.id,"paths":["src/util.ts"]}),
        );
        let value = structured(&mcp);
        assert_eq!(value["asOf"], json!(second.id));
        assert_eq!(value["files"][0]["path"], "src/util.ts");
        assert_eq!(names(&value["files"][0]["symbols"]["changed"]), ["greet"]);
    })
    .await;
    server.close().await;
}

// ---------------------------------------------------------------- freshness

#[tokio::test]
async fn freshness_tells_which_known_files_and_symbols_still_hold() {
    run(|http| {
        let repo = http.new_repo();
        let first = push1(&repo, "main", None, "one", &v1());
        let before = context(&repo, &[("paths", "src/util.ts,src/main.ts")]);
        let util = find(&before["files"], "src/util.ts");
        let (greet, bye) = (symbol(util, "greet"), symbol(util, "bye"));
        assert_eq!(util["hash"], json!(sha256_hex(UTIL_V1)));
        assert_eq!(
            (bye["line"].as_u64(), bye["endLine"].as_u64()),
            (Some(5), Some(7))
        );

        let body = json!({
        "files":[
            {"path":"src/util.ts","hash":util["hash"]},
            {"path":"src/main.ts","hash":find(&before["files"], "src/main.ts")["hash"]},
            {"path":"notes/a.txt","hash":sha256_hex(b"same text\n")},
            {"path":"src/old.ts","hash":sha256_hex(b"export const old = 1;\n")}
        ],
        "symbols":[
            {"path":"src/util.ts","name":"greet","hash":greet["hash"]},
            {"path":"src/util.ts","name":"bye","hash":bye["hash"]},
            {"path":"src/util.ts","name":"gone","hash":"abc"},
            {"path":"src/old.ts","name":"old","hash":"abc"},
            {"path":"README.md","name":"x","hash":"abc"}
        ]});
        let same = repo.post("/context/freshness", &body).send().ok();
        assert_eq!(same["commit"], json!(first.id));
        assert_eq!(same["stale"], 3, "{same}");

        push1(&repo, "main", Some(&first.id), "two", &v2());
        let after = repo.post("/context/freshness", &body).send().ok();
        let status = |list: &str, index: usize| after[list][index]["status"].clone();
        assert_eq!(status("files", 0), "changed");
        assert_eq!(after["files"][0]["hash"], json!(sha256_hex(UTIL_V2)));
        assert_eq!(status("files", 1), "fresh");
        assert_eq!(status("files", 2), "moved");
        assert_eq!(after["files"][2]["sameContentAt"], json!(["notes/b.txt"]));
        assert_eq!(status("files", 3), "deleted");
        assert_eq!(status("symbols", 0), "changed");
        assert_eq!(after["symbols"][0]["line"], 3);
        // bye only moved: still fresh, at its new lines.
        assert_eq!(status("symbols", 1), "fresh");
        assert_eq!(
            (
                after["symbols"][1]["line"].as_u64(),
                after["symbols"][1]["endLine"].as_u64()
            ),
            (Some(7), Some(9))
        );
        assert_eq!(status("symbols", 2), "missing");
        assert_eq!(status("symbols", 3), "deleted");
        assert_eq!(status("symbols", 4), "not_analyzed");
        assert_eq!(
            (after["fresh"].as_u64(), after["stale"].as_u64()),
            (Some(2), Some(7))
        );

        // At the old commit everything known is fresh again.
        let mut pinned = body.clone();
        pinned["ref"] = json!(first.id);
        let old = repo.post("/context/freshness", &pinned).send().ok();
        assert_eq!(old["files"][0]["status"], "fresh");
        assert_eq!(old["symbols"][0]["status"], "fresh");

        expect_error(
            repo.post("/context/freshness", &json!({})).send(),
            400,
            "invalid_request",
        );
        expect_error(
            repo.post(
                "/context/freshness",
                &json!({"files":[{"path":"../x","hash":"h"}]}),
            )
            .send(),
            400,
            "invalid_request",
        );

        let mcp = tool(
            &repo,
            &repo.auth(),
            "check_freshness",
            json!({"repo":repo.key,"files":[{"path":"src/main.ts","hash":body["files"][1]["hash"]}],
                "symbols":[{"path":"src/util.ts","name":"bye","hash":bye["hash"]}]}),
        );
        let value = structured(&mcp);
        assert_eq!(
            (value["fresh"].as_u64(), value["stale"].as_u64()),
            (Some(2), Some(0))
        );
    })
    .await;
}

// ---------------------------------------------------------------- budgeted package

#[tokio::test]
async fn code_context_packs_hashes_symbols_and_links_within_the_budget() {
    let server = Server::start().await;
    let http = Http::new(&server);
    let repo = Arc::new(step(move || http.new_repo()).await);
    let pushed = Arc::clone(&repo);
    step(move || push1(&pushed, "main", None, "one", &v1())).await;
    settle(&server.state).await;
    step(move || {
        let package = context(&repo, &[("paths", "src/util.ts,missing.ts")]);
        assert_eq!(package["graph"], "ready");
        assert_eq!(package["missing"], json!(["missing.ts"]));
        let util = find(&package["files"], "src/util.ts");
        assert_eq!(util["lang"], "js");
        assert_eq!(util["lines"], 7);
        assert_eq!(names(&util["symbols"]), ["greet", "bye"]);
        assert_eq!(util["usedBy"], json!(["src/main.ts"]));
        assert_eq!(
            package["neighbors"],
            json!([{"path":"src/main.ts","hash":sha256_hex(b"import { greet } from \"./util\";\nexport function run() {\n  return greet(\"x\");\n}\n"),"relation":"user"}])
        );
        assert_eq!(package["truncated"], false);

        // A small budget drops symbol lists before files, and says so.
        let paths: Vec<String> = (0..40).map(|i| format!("src/f{i}.ts")).collect();
        let mut files: Vec<(String, Vec<u8>)> = paths
            .iter()
            .map(|path| {
                let body: String = (0..30)
                    .map(|n| format!("export function fn{n}() {{\n  return {n};\n}}\n"))
                    .collect();
                (path.clone(), body.into_bytes())
            })
            .collect();
        files.push(("README.md".into(), b"# big\n".to_vec()));
        let refs: Vec<(&str, &[u8])> = files
            .iter()
            .map(|(path, body)| (path.as_str(), body.as_slice()))
            .collect();
        let tip = repo.get("/branches/main").send().ok()["headCommitId"]
            .as_str()
            .unwrap()
            .to_owned();
        push1(&repo, "main", Some(&tip), "big", &refs);
        let small = context(&repo, &[("paths", &paths.join(",")), ("budget", "3000")]);
        assert_eq!(small["truncated"], true);
        assert!(small.to_string().len() <= 3000, "{}", small.to_string().len());
        assert!(!small["omitted"]["files"].as_array().unwrap().is_empty());
        assert!(small["files"][0].get("symbolCount").is_some() || small["files"][0].get("symbols").is_some());

        expect_error(repo.get("/context/files").send(), 400, "invalid_request");
        expect_error(
            repo.get("/context/files")
                .query("paths", "a.ts")
                .query("budget", "10")
                .send(),
            400,
            "invalid_request",
        );
    })
    .await;
    server.close().await;
}

#[tokio::test]
async fn code_context_of_a_task_uses_the_files_its_branch_changed() {
    run(|http| {
        let repo = http.new_repo();
        let base = push1(&repo, "main", None, "one", &v1());
        let token = repo
            .http
            .req("POST", &repo.api("/task-tokens"))
            .auth(&repo.owner.jwt())
            .json(
                &json!({"name":"task","writablePaths":["src/"],"canMerge":false,"taskRef":"CTX-1"}),
            )
            .send()
            .expect(201)
            .json();
        let mut files = v1();
        files[2] = ("src/util.ts", UTIL_V2);
        let change = push1(&repo, "ai/CTX-1", Some(&base.id), "edit", &files);
        let task = Auth::Basic(
            token["email"].as_str().unwrap().into(),
            token["token"].as_str().unwrap().into(),
        );
        let package = repo
            .http
            .req("GET", &repo.api("/context/files"))
            .auth(&task)
            .query("taskRef", "CTX-1")
            .send()
            .ok();
        assert_eq!(package["ref"], "ai/CTX-1");
        assert_eq!(package["commit"], json!(change.id));
        let paths: Vec<&str> = package["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|file| file["path"].as_str().unwrap())
            .collect();
        assert_eq!(paths, ["src/util.ts"]);
        assert_eq!(
            names(&package["files"][0]["symbols"]),
            ["greet", "bye", "wave"]
        );
        expect_error(
            repo.get("/context/files").query("taskRef", "NOPE-1").send(),
            404,
            "task_not_found",
        );
    })
    .await;
}

// ---------------------------------------------------------------- isolation

#[tokio::test]
async fn context_never_crosses_repositories_or_permissions() {
    run(|http| {
        // Same content in two repositories: identical blob hashes, separate data.
        let (a, b) = (http.new_repo(), http.new_repo());
        let in_a = push1(&a, "main", None, "a", &v1());
        let in_b = push1(&b, "main", None, "b", &[("src/util.ts", UTIL_V1)]);
        assert_ne!(in_a.id, in_b.id);

        // B cannot be asked about A's commits.
        expect_error(
            b.get("/context/changes").query("since", &in_a.id).send(),
            404,
            "commit_not_found",
        );
        expect_error(
            b.post(
                "/context/freshness",
                &json!({"ref":in_a.id,"files":[{"path":"src/util.ts","hash":sha256_hex(UTIL_V1)}]}),
            )
            .send(),
            404,
            "commit_not_found",
        );
        // B's answers only know B's files.
        let in_b_freshness = b
            .post(
                "/context/freshness",
                &json!({"files":[{"path":"src/main.ts","hash":sha256_hex(b"x")}]}),
            )
            .send()
            .ok();
        assert_eq!(in_b_freshness["files"][0]["status"], "deleted");
        let package = context(&b, &[("paths", "src/util.ts,src/main.ts")]);
        assert_eq!(package["missing"], json!(["src/main.ts"]));

        // A user without access to A gets nothing, through REST or MCP.
        let stranger = http.new_user();
        let pat = http.new_pat(&stranger, "outsider");
        let outsider = basic(&stranger, &pat);
        for request in [
            http.req("GET", &a.api("/context/files"))
                .query("paths", "src/util.ts"),
            http.req("GET", &a.api("/context/changes"))
                .query("since", &in_a.id),
        ] {
            let status = request.auth(&outsider).send().status;
            assert!(status == 403 || status == 404, "{status}");
        }
        let status = http
            .req("POST", &a.api("/context/freshness"))
            .auth(&outsider)
            .json(&json!({"files":[{"path":"src/util.ts","hash":"h"}]}))
            .send()
            .status;
        assert!(status == 403 || status == 404, "{status}");
        let mcp = tool(
            &a,
            &outsider,
            "check_freshness",
            json!({"repo":a.key,"files":[{"path":"src/util.ts","hash":"h"}]}),
        );
        assert!(
            mcp["error"].is_object() || mcp["result"]["isError"] == true,
            "{mcp}"
        );
        assert!(!mcp.to_string().contains(&in_a.id));

        // A task token of B cannot read A's context.
        let token = b
            .http
            .req("POST", &b.api("/task-tokens"))
            .auth(&b.owner.jwt())
            .json(
                &json!({"name":"task","writablePaths":["src/"],"canMerge":false,"taskRef":"ISO-1"}),
            )
            .send()
            .expect(201)
            .json();
        let task = Auth::Basic(
            token["email"].as_str().unwrap().into(),
            token["token"].as_str().unwrap().into(),
        );
        let status = http
            .req("GET", &a.api("/context/files"))
            .query("paths", "src/util.ts")
            .auth(&task)
            .send()
            .status;
        assert!(status == 403 || status == 404, "{status}");
    })
    .await;
}
