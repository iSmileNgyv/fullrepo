//! N — incremental AI context: knownHash reads, changes since a commit, freshness, the file package.
//! Stateless: the client keeps hashes and commits; the server stores nothing about it.
mod common;

use common::*;
use serde_json::json;

const V1: &[u8] = b"export function greet(name: string) {\n  return \"hi \" + name;\n}\n\nexport function bye() {\n  return 1;\n}\n";
const V2: &[u8] = b"export function greet(name: string) {\n  return \"hello \" + name;\n}\n\nexport function bye() {\n  return 1;\n}\n";

#[test]
fn context_endpoints_report_only_what_changed() {
    let repo = new_repo();
    let first = push1(&repo, "main", None, "one", &[("src/util.ts", V1), ("a.txt", b"a\n")]);
    let hash = sha256_hex(V1);

    let read = repo.get("/content/src/util.ts").send().expect(200);
    assert_eq!(read.header("etag"), Some(format!("\"{hash}\"").as_str()));
    let same = repo.get("/content/src/util.ts").query("knownHash", &hash).send().expect(304);
    assert_eq!(same.header("x-fullrepo-blob"), Some(hash.as_str()));

    let package = repo.get("/context/files").query("paths", "src/util.ts").send().ok();
    let util = &package["files"][0];
    assert_eq!(util["hash"], json!(hash));
    assert_eq!(util["symbols"][1]["name"], "bye");
    let (greet, bye) = (util["symbols"][0]["hash"].clone(), util["symbols"][1]["hash"].clone());

    let second = push1(&repo, "main", Some(&first.id), "two", &[("src/util.ts", V2), ("a.txt", b"a\n")]);
    repo.get("/content/src/util.ts").query("knownHash", &hash).send().expect(200);

    let changes = repo.get("/context/changes").query("since", &first.id).send().ok();
    assert_eq!(changes["asOf"], json!(second.id));
    assert_eq!(changes["files"].as_array().unwrap().len(), 1);
    assert_eq!(changes["files"][0]["status"], "modified");
    assert_eq!(changes["files"][0]["symbols"]["changed"][0]["name"], "greet");
    assert_eq!(changes["files"][0]["symbols"]["changed"].as_array().unwrap().len(), 1);

    let fresh = repo
        .post(
            "/context/freshness",
            &json!({"files":[{"path":"a.txt","hash":sha256_hex(b"a\n")},{"path":"src/util.ts","hash":hash}],
                "symbols":[{"path":"src/util.ts","name":"greet","hash":greet},{"path":"src/util.ts","name":"bye","hash":bye}]}),
        )
        .send()
        .ok();
    assert_eq!(fresh["commit"], json!(second.id));
    let statuses: Vec<&str> = fresh["files"].as_array().unwrap().iter()
        .chain(fresh["symbols"].as_array().unwrap())
        .map(|item| item["status"].as_str().unwrap())
        .collect();
    assert_eq!(statuses, ["fresh", "changed", "changed", "fresh"]);

    // Another repository cannot be asked about this one's commits.
    let other = new_repo();
    push1(&other, "main", None, "x", &[("src/util.ts", V1)]);
    let missing = other.get("/context/changes").query("since", &first.id).send();
    assert_eq!(missing.status, 404);
}
