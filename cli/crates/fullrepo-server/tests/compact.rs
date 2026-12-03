//! O — compact MCP answers, pagination, compare paths and batch reads (`read_files`).
mod common;

use common::*;
use fullrepo_server::{graph::build_default_tips, search::index_pending};
use serde_json::{json, Value};
use std::sync::Arc;

const SHAPES: &[u8] = b"export class Shape {\n  area() {\n    return 0;\n  }\n}\n\nexport class Square {\n  area() {\n    return 1;\n  }\n}\n\nexport function make() {\n  return new Square();\n}\n";

fn files() -> Vec<(&'static str, &'static [u8])> {
    vec![
        (
            "src/a.ts",
            b"import { make } from \"./shapes\";\nexport const a = make();\n",
        ),
        ("src/shapes.ts", SHAPES),
        ("src/b.txt", b"one\ntwo\nthree\nfour\n"),
        ("docs/x.md", b"# x\n"),
        ("bin.dat", b"\x00\x01\x02"),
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

fn ok(response: Value) -> Value {
    assert_eq!(response["result"]["isError"], false, "{response}");
    response["result"]["structuredContent"].clone()
}

#[tokio::test]
async fn read_files_reads_ranges_and_symbols_in_one_call() {
    run(|http| {
        let repo = http.new_repo();
        push1(&repo, "main", None, "one", &files());
        let auth = repo.auth();
        let known = sha256_hex(b"# x\n");
        let read = ok(tool(
            &repo,
            &auth,
            "read_files",
            json!({"repo":repo.key,"files":[
                {"path":"src/b.txt","startLine":2,"endLine":3},
                {"path":"src/shapes.ts","symbol":"Square.area"},
                {"path":"src/shapes.ts","symbol":"make"},
                {"path":"docs/x.md","knownHash":known},
                {"path":"src/shapes.ts","symbol":"area"},
                {"path":"src/shapes.ts","symbol":"nope"},
                {"path":"missing.ts"},
                {"path":"bin.dat"}
            ]}),
        ));
        let items = read["files"].as_array().unwrap();
        assert_eq!(items[0]["content"], "two\nthree\n");
        assert_eq!(
            (items[0]["startLine"].as_u64(), items[0]["endLine"].as_u64()),
            (Some(2), Some(3))
        );
        assert_eq!(items[0]["totalLines"], 4);
        assert_eq!(
            items[0]["hash"],
            json!(sha256_hex(b"one\ntwo\nthree\nfour\n"))
        );
        assert_eq!(items[1]["content"], "  area() {\n    return 1;\n  }\n");
        assert_eq!(items[1]["startLine"], 8);
        assert_eq!(
            items[2]["content"],
            "export function make() {\n  return new Square();\n}\n"
        );
        assert_eq!(items[3]["unchanged"], true);
        assert!(items[3].get("content").is_none());
        assert_eq!(items[4]["error"], "ambiguous_symbol");
        assert_eq!(items[4]["matches"].as_array().unwrap().len(), 2);
        assert_eq!(items[5]["error"], "symbol_not_found");
        assert_eq!(items[6]["error"], "file_not_found");
        assert_eq!(items[7]["error"], "binary");
        assert_eq!(read["truncated"], false);
        // The text an agent reads is the plain content under one header line per item.
        let text = tool(
            &repo,
            &auth,
            "read_files",
            json!({"repo":repo.key,"files":[{"path":"src/b.txt","startLine":2,"endLine":3},{"path":"missing.ts"}]}),
        )["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_owned();
        let hash = sha256_hex(b"one\ntwo\nthree\nfour\n");
        assert!(text.ends_with(&format!(
            "--- src/b.txt lines 2-3 of 4 hash {hash}\ntwo\nthree\n--- missing.ts error file_not_found\n"
        )), "{text}");

        // maxBytes cuts at whole lines and lists what did not fit.
        let big: String = (1..=400)
            .map(|n| format!("line {n:04} of a long file\n"))
            .collect();
        let tip = repo.get("/branches/main").send().ok()["headCommitId"]
            .as_str()
            .unwrap()
            .to_owned();
        let mut more = files();
        more.push(("big.txt", big.as_bytes()));
        push1(&repo, "main", Some(&tip), "two", &more);
        let cut = repo
            .post(
                "/context/read",
                &json!({"files":[{"path":"big.txt"},{"path":"src/b.txt"}],"maxBytes":1000}),
            )
            .send()
            .ok();
        let first = &cut["files"][0];
        assert_eq!(first["truncated"], true);
        let content = first["content"].as_str().unwrap();
        assert!(content.len() <= 1000 && content.ends_with('\n'));
        assert_eq!(
            first["endLine"].as_u64().unwrap() as usize,
            content.lines().count()
        );
        assert_eq!(cut["truncated"], true);
        assert_eq!(cut["files"].as_array().unwrap().len(), 1, "{cut}");
        assert_eq!(cut["omitted"], json!(["src/b.txt"]));

        // Validation.
        let many: Vec<Value> = (0..21).map(|_| json!({"path":"src/b.txt"})).collect();
        expect_error(
            repo.post("/context/read", &json!({"files":many})).send(),
            400,
            "invalid_request",
        );
        expect_error(
            repo.post(
                "/context/read",
                &json!({"files":[{"path":"src/b.txt","symbol":"x","startLine":1}]}),
            )
            .send(),
            400,
            "invalid_request",
        );
        expect_error(
            repo.post(
                "/context/read",
                &json!({"files":[{"path":"src/b.txt"}],"maxBytes":10}),
            )
            .send(),
            400,
            "invalid_request",
        );
        let rejected = tool(
            &repo,
            &auth,
            "read_files",
            json!({"repo":repo.key,"files":[{"path":"a","extra":1}]}),
        );
        assert!(
            rejected["error"].is_object() || rejected["result"]["isError"] == true,
            "{rejected}"
        );
    })
    .await;
}

#[tokio::test]
async fn read_files_stays_inside_the_repository() {
    run(|http| {
        let (a, b) = (http.new_repo(), http.new_repo());
        let in_a = push1(&a, "main", None, "a", &files());
        push1(&b, "main", None, "b", &[("other.txt", b"b\n")]);
        // B cannot read A's files, even with A's commit as ref.
        let read = b
            .post("/context/read", &json!({"files":[{"path":"src/b.txt"}]}))
            .send()
            .ok();
        assert_eq!(read["files"][0]["error"], "file_not_found");
        expect_error(
            b.post(
                "/context/read",
                &json!({"ref":in_a.id,"files":[{"path":"src/b.txt"}]}),
            )
            .send(),
            404,
            "commit_not_found",
        );
        let stranger = http.new_user();
        let pat = http.new_pat(&stranger, "outsider");
        let status = http
            .req("POST", &a.api("/context/read"))
            .auth(&basic(&stranger, &pat))
            .json(&json!({"files":[{"path":"src/b.txt"}]}))
            .send()
            .status;
        assert!(status == 403 || status == 404, "{status}");
    })
    .await;
}

#[tokio::test]
async fn mcp_answers_leave_out_repeated_and_derived_fields() {
    let server = Server::start().await;
    let http = Http::new(&server);
    let repo = Arc::new(
        tokio::task::spawn_blocking(move || http.new_repo())
            .await
            .unwrap(),
    );
    let pushed = Arc::clone(&repo);
    let (first, second) = tokio::task::spawn_blocking(move || {
        let first = push1(&pushed, "main", None, "one", &files());
        let mut next = files();
        next[3] = ("docs/x.md", b"# y\n");
        let second = push1(&pushed, "main", Some(&first.id), "two", &next);
        (first, second)
    })
    .await
    .unwrap();
    while index_pending(&server.state).await.unwrap() > 0 {}
    build_default_tips(&server.state).await.unwrap();
    tokio::task::spawn_blocking(move || {
        let auth = repo.auth();
        let call = |name: &str, args: Value| {
            let mut full = json!({"repo":repo.key});
            full.as_object_mut()
                .unwrap()
                .extend(args.as_object().unwrap().clone());
            ok(tool(&repo, &auth, name, full))
        };

        // Commits: no tree map unless asked for, no null fields.
        let history = call("list_commits", json!({}));
        let commits = history["commits"].as_array().unwrap();
        assert_eq!(commits.len(), 2);
        assert!(commits
            .iter()
            .all(|c| c.get("files").is_none() && c.get("mergeParent").is_none()));
        assert!(commits[1].get("parent").is_none());
        assert_eq!(commits[0]["parent"], json!(first.id));
        let with_files = call("list_commits", json!({"includeFiles":true}));
        assert_eq!(
            with_files["commits"][0]["files"]["src/b.txt"],
            json!(sha256_hex(b"one\ntwo\nthree\nfour\n"))
        );
        assert!(call("get_commit", json!({"ref":"main"}))["files"].is_object());
        assert!(
            call("get_commit", json!({"ref":"main","includeFiles":false}))
                .get("files")
                .is_none()
        );

        // Tree: no derived URL, no repository key, no null hash; offset pages.
        let tree = call("get_tree", json!({"path":"src"}));
        assert!(tree.get("repoKey").is_none());
        let entries = tree["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 3);
        assert!(entries
            .iter()
            .all(|e| e.get("url").is_none() && e["blobHash"].is_string()));
        assert_eq!(tree["nextOffset"], Value::Null);
        let root = call("get_tree", json!({}));
        assert!(root["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["type"] == "DIR" && e.get("blobHash").is_none()));
        let paged = call("get_tree", json!({"path":"src","offset":2}));
        assert_eq!(paged["entries"].as_array().unwrap().len(), 1);
        assert_eq!(paged["entries"][0]["path"], entries[2]["path"]);

        // Search: the commit is given once.
        let found = call("search", json!({"q":"area","type":"code"}));
        assert!(found["commit"].is_string());
        let items = found["code"]["items"].as_array().unwrap();
        assert!(
            !items.is_empty() && items.iter().all(|item| item.get("commit").is_none()),
            "{found}"
        );

        // Graph: symbols do not repeat their file's path.
        let deps = call("get_dependencies", json!({"path":"src/shapes.ts"}));
        let symbols = deps["symbols"].as_array().unwrap();
        assert!(
            !symbols.is_empty() && symbols.iter().all(|s| s.get("path").is_none()),
            "{deps}"
        );

        // Compare: paths keeps the patch to the files asked for.
        let all = call("compare", json!({"base":first.id,"head":second.id}));
        assert_eq!(all["files"].as_array().unwrap().len(), 1);
        let none = call(
            "compare",
            json!({"base":first.id,"head":second.id,"paths":["src"]}),
        );
        assert_eq!(none["files"], json!([]));
        let docs = call(
            "compare",
            json!({"base":first.id,"head":second.id,"paths":["docs/x.md"]}),
        );
        assert_eq!(docs["files"].as_array().unwrap().len(), 1);
        // REST keeps its full shape.
        let rest = repo.get("/tree").query("path", "src").send().ok();
        assert!(rest["entries"][0]["url"].is_string() && rest["repoKey"].is_string());
        let rest_history = repo.get("/commits").send().ok();
        assert!(rest_history["commits"][0]["files"].is_object());
    })
    .await
    .unwrap();
    server.close().await;
}

#[tokio::test]
async fn read_files_handles_same_named_symbols_and_the_byte_limit_in_order() {
    run(|http| {
        let repo = http.new_repo();
        let long_line = format!("{}\n", "x".repeat(1500));
        let small: String = (1..=30).map(|n| format!("row {n:02}\n")).collect();
        push1(
            &repo,
            "main",
            None,
            "one",
            &[
                (
                    "a.cs",
                    b"class A {\n  int F(int x) {\n    return x;\n  }\n  int F(string s) {\n    return 1;\n  }\n}\n",
                ),
                (
                    "a.rs",
                    b"struct A;\nstruct B;\nimpl A {\n    fn new() -> Self { A }\n}\nimpl B {\n    fn new() -> Self { B }\n}\n",
                ),
                ("long.txt", long_line.as_bytes()),
                ("small.txt", small.as_bytes()),
                ("tiny.txt", b"t\n"),
            ],
        );
        let read = |body: Value| repo.post("/context/read", &body).send().ok();

        // Overloads share Class.method: refused with each range, which can then be read by lines.
        let overloads = read(json!({"files":[{"path":"a.cs","symbol":"A.F"}]}));
        assert_eq!(overloads["files"][0]["error"], "ambiguous_symbol");
        assert_eq!(
            overloads["files"][0]["matches"],
            json!([{"name":"A.F","line":2,"endLine":4},{"name":"A.F","line":5,"endLine":7}])
        );
        // Rust methods answer to Type.method as well as to their graph name.
        let rust = read(json!({"files":[
            {"path":"a.rs","symbol":"B.new"},{"path":"a.rs","symbol":"impl A.new"},{"path":"a.rs","symbol":"new"}]}));
        assert_eq!(rust["files"][0]["content"], "    fn new() -> Self { B }\n");
        assert_eq!(rust["files"][1]["content"], "    fn new() -> Self { A }\n");
        assert_eq!(rust["files"][2]["error"], "ambiguous_symbol");

        // A cut item ends the content: later items are omitted even if they would fit.
        let cut = read(json!({"files":[{"path":"small.txt"},{"path":"tiny.txt"},{"path":"a.cs","symbol":"A"}],"maxBytes":1000}));
        assert_eq!(cut["files"][0]["content"], small, "fits whole");
        let cut = read(json!({"files":[{"path":"small.txt"},{"path":"long.txt"},{"path":"tiny.txt"}],"maxBytes":1000}));
        assert_eq!(cut["files"].as_array().unwrap().len(), 1, "{cut}");
        assert_eq!(cut["omitted"], json!(["long.txt", "tiny.txt"]));
        // A first line longer than the budget is omitted, never returned empty.
        let long = read(json!({"files":[{"path":"long.txt"},{"path":"tiny.txt"}],"maxBytes":1000}));
        assert_eq!(long["files"], json!([]));
        assert_eq!(long["omitted"], json!(["long.txt", "tiny.txt"]));
        assert_eq!(long["truncated"], true);
        let partial = read(json!({"files":[{"path":"small.txt"},{"path":"tiny.txt"}],"maxBytes":1000}));
        assert_eq!(partial["omitted"], json!([]));
        // Errors and unchanged files cost no content and are still answered after the limit.
        let after = read(json!({"files":[{"path":"long.txt"},{"path":"missing.txt"},
            {"path":"tiny.txt","knownHash":sha256_hex(b"t\n")}],"maxBytes":1000}));
        assert_eq!(after["omitted"], json!(["long.txt"]));
        assert_eq!(after["files"][0]["error"], "file_not_found");
        assert_eq!(after["files"][1]["unchanged"], true);

        // The ceiling leaves room for the MCP text headers.
        expect_error(
            repo.post("/context/read", &json!({"files":[{"path":"tiny.txt"}],"maxBytes":262144})).send(),
            400,
            "invalid_request",
        );
    })
    .await;
}
