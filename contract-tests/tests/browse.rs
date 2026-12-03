//! Browse endpoints: commits, commit by id, blobs, tree.
mod common;
use common::*;
use serde_json::json;

fn commit_snapshot_shape(with_entries: bool) -> T {
    obj(vec![
        ("id", T::Str),
        ("parent", T::OptStr),
        ("mergeParent", T::OptStr),
        ("authorUid", T::OptStr),
        ("authorName", T::OptStr),
        ("authorEmail", T::OptStr),
        ("branch", T::OptStr),
        ("message", T::OptStr),
        ("timestamp", T::OptStr),
        ("files", map_of(T::Str)),
        ("fileEntries", if with_entries { arr(obj(vec![("path", T::Str), ("blobHash", T::Str), ("url", T::Str)])) } else { T::Any }),
    ])
}

fn tree_shape() -> T {
    obj(vec![
        ("repoKey", T::Str),
        ("ref", T::Str),
        ("commitId", T::OptStr),
        ("path", T::Str),
        ("entries", arr(obj(vec![("name", T::Str), ("path", T::Str), ("type", T::Str), ("blobHash", T::OptStr), ("url", T::OptStr)]))),
    ])
}

// ------------------------------------------------------------------ commit by id / history

#[test]
fn commit_by_id_shape() {
    let repo = new_repo();
    let c1 = push1(&repo, "main", None, "first", &[("a.txt", b"hello\n"), ("dir/b.txt", b"b\n")]);
    let c2 = push1(&repo, "main", Some(&c1.id), "second", &[("a.txt", b"hello!\n")]);
    let v = repo.get(&format!("/commits/{}", c2.id)).send().ok();
    assert_shape(&v, &commit_snapshot_shape(true));
    assert_eq!(v["id"], json!(c2.id));
    assert_eq!(v["parent"], json!(c1.id));
    assert!(v["mergeParent"].is_null());
    assert_eq!(v["branch"], json!("main"));
    assert_eq!(v["message"], json!("second"));
    assert_eq!(v["timestamp"], c2.json["timestamp"]);
    assert_eq!(v["files"], json!({"a.txt": sha256_hex(b"hello!\n")}));
    let e = &v["fileEntries"][0];
    assert_eq!(e["path"], json!("a.txt"));
    assert_eq!(e["blobHash"], json!(sha256_hex(b"hello!\n")));
    assert_eq!(e["url"], json!(format!("/api/repositories/{}/blobs/{}", repo.key, sha256_hex(b"hello!\n"))));

    // entries are sorted by path
    let first = repo.get(&format!("/commits/{}", c1.id)).send().ok();
    let paths: Vec<&str> = first["fileEntries"].as_array().unwrap().iter().map(|e| e["path"].as_str().unwrap()).collect();
    assert_eq!(paths, vec!["a.txt", "dir/b.txt"]);
}

#[test]
fn commit_by_id_errors() {
    let repo = new_repo();
    expect_error(repo.get(&format!("/commits/{}", "a".repeat(64))).send(), 404, "commit_not_found");
    expect_error(repo.get("/commits/bad.id").send(), 400, "invalid_request");
    expect_error(repo.get(&format!("/commits/{}", "a".repeat(129))).send(), 400, "invalid_request");
}

#[test]
fn commit_history_newest_first_with_paging() {
    let repo = new_repo();
    let cs = seed_linear(&repo, 5);
    let v = repo.get("/commits").send().ok();
    assert_shape(&v, &obj(vec![("commits", arr(commit_snapshot_shape(false))), ("hasMore", T::Bool)]));
    let ids: Vec<&str> = v["commits"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
    let want: Vec<&str> = cs.iter().rev().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, want);
    assert_eq!(v["hasMore"], json!(false));
    assert!(v["commits"][0]["fileEntries"].is_null(), "history entries carry no fileEntries");

    let v = repo.get("/commits").query("limit", "2").send().ok();
    assert_eq!(v["commits"].as_array().unwrap().len(), 2);
    assert_eq!(v["hasMore"], json!(true));

    // continue from a commit id (inclusive)
    let v = repo.get("/commits").query("fromCommit", &cs[2].id).send().ok();
    let ids: Vec<&str> = v["commits"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
    assert_eq!(ids, vec![cs[2].id.as_str(), cs[1].id.as_str(), cs[0].id.as_str()]);
    assert_eq!(v["hasMore"], json!(false));

    // another branch
    let b = push1(&repo, "topic/one", None, "t1", &[("t.txt", b"t")]);
    let v = repo.get("/commits").query("branch", "topic/one").send().ok();
    assert_eq!(v["commits"][0]["id"], json!(b.id));

    // without a branch the history follows the repository's default branch, not "main"
    repo.put("", &json!({"defaultBranch": "topic/one"})).send().expect(200);
    let v = repo.get("/commits").send().ok();
    assert_eq!(v["commits"][0]["id"], json!(b.id));
}

#[test]
fn commit_history_errors() {
    let repo = new_repo();
    // default branch "main" has no head yet
    expect_error(repo.get("/commits").send(), 400, "invalid_request");
    push1(&repo, "main", None, "c1", &[("a.txt", b"a")]);
    expect_error(repo.get("/commits").query("branch", "nope").send(), 400, "invalid_request");
    expect_error(repo.get("/commits").query("branch", "a..b").send(), 400, "invalid_request");
    expect_error(repo.get("/commits").query("fromCommit", "bad.id").send(), 400, "invalid_request");
}

// ------------------------------------------------------------------ blobs

#[test]
fn blob_download() {
    let repo = new_repo();
    let content: Vec<u8> = (0..=255u8).collect();
    push1(&repo, "main", None, "c1", &[("bin.dat", &content)]);
    let r = repo.get(&format!("/blobs/{}", sha256_hex(&content))).send().expect(200);
    assert_eq!(r.body, content);
    assert_eq!(r.header("content-type"), Some("application/octet-stream"));
    assert_eq!(r.header("content-length"), Some("256"));
}

#[test]
fn blob_errors() {
    let repo = new_repo();
    expect_error(repo.get("/blobs/xyz").send(), 400, "invalid_request");
    expect_error(repo.get(&format!("/blobs/{}", "A".repeat(64))).send(), 400, "invalid_request");
    // blobs are scoped to their repository (the unknown-blob 404 is in regressions.rs)
    let other = new_repo();
    push1(&other, "main", None, "c1", &[("a.txt", b"secret")]);
    let h = sha256_hex(b"secret");
    let stranger = new_user();
    expect_error(req("GET", &other.api(&format!("/blobs/{h}"))).auth(&stranger.jwt()).send(), 403, "permission_denied");
}

// ------------------------------------------------------------------ tree

#[test]
fn tree_lists_dirs_first_then_files() {
    let repo = new_repo();
    let c = push1(
        &repo,
        "main",
        None,
        "c1",
        &[("b.txt", b"b"), ("A.txt", b"a"), ("src/main.rs", b"m"), ("src/lib/x.rs", b"x"), ("docs/readme.md", b"r")],
    );
    let v = repo.get("/tree").send().ok();
    assert_shape(&v, &tree_shape());
    assert_eq!(v["repoKey"], json!(repo.key));
    assert_eq!(v["ref"], json!("main"));
    assert_eq!(v["commitId"], json!(c.id));
    assert_eq!(v["path"], json!(""));
    let entries = v["entries"].as_array().unwrap();
    let names: Vec<(&str, &str)> = entries.iter().map(|e| (e["type"].as_str().unwrap(), e["name"].as_str().unwrap())).collect();
    assert_eq!(names, vec![("DIR", "docs"), ("DIR", "src"), ("FILE", "A.txt"), ("FILE", "b.txt")], "dirs first, case-insensitive names");
    assert!(entries[0]["blobHash"].is_null() && entries[0]["url"].is_null());
    let file = &entries[2];
    assert_eq!(file["blobHash"], json!(sha256_hex(b"a")));
    assert_eq!(file["url"], json!(format!("/api/repositories/{}/blobs/{}", repo.key, sha256_hex(b"a"))));

    let v = repo.get("/tree").query("path", "src").send().ok();
    assert_eq!(v["path"], json!("src"));
    let names: Vec<&str> = v["entries"].as_array().unwrap().iter().map(|e| e["path"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["src/lib", "src/main.rs"]);
    // leading/trailing slashes are normalised
    let v = repo.get("/tree").query("path", "/src/").send().ok();
    assert_eq!(v["path"], json!("src"));
    // a path to a file yields that single file
    let v = repo.get("/tree").query("path", "src/main.rs").send().ok();
    assert_eq!(v["entries"].as_array().unwrap().len(), 1);
    assert_eq!(v["entries"][0]["type"], json!("FILE"));
    // a path that does not exist is an empty listing
    let v = repo.get("/tree").query("path", "nothing/here").send().ok();
    assert_eq!(v["entries"], json!([]));
}

#[test]
fn tree_by_ref() {
    let repo = new_repo();
    let c1 = push1(&repo, "main", None, "c1", &[("a.txt", b"1")]);
    let c2 = push1(&repo, "feature/x", None, "c2", &[("b.txt", b"2")]);
    let v = repo.get("/tree").query("ref", "feature/x").send().ok();
    assert_eq!(v["ref"], json!("feature/x"));
    assert_eq!(v["commitId"], json!(c2.id));
    let v = repo.get("/tree").query("ref", &c1.id).send().ok();
    assert_eq!(v["ref"], json!(c1.id));
    assert_eq!(v["commitId"], json!(c1.id));
    assert_eq!(v["entries"][0]["name"], json!("a.txt"));
}

#[test]
fn tree_errors() {
    let repo = new_repo();
    // empty repo: the default branch does not exist yet
    expect_error(repo.get("/tree").send(), 404, "ref_not_found");
    push1(&repo, "main", None, "c1", &[("a.txt", b"1")]);
    expect_error(repo.get("/tree").query("ref", "nope").send(), 404, "ref_not_found");
    expect_error(repo.get("/tree").query("ref", "a..b").send(), 400, "invalid_request");
    expect_error(repo.get("/tree").query("path", "src//a").send(), 400, "invalid_request");
    expect_error(repo.get("/tree").query("path", ".fullrepo").send(), 400, "invalid_request");
}

#[test]
fn tree_of_a_branch_without_commits_is_empty() {
    let repo = new_repo();
    repo.post("/branches", &json!({"branchName": "empty"})).send().expect(201);
    let v = repo.get("/tree").query("ref", "empty").send().ok();
    assert_shape(&v, &tree_shape());
    assert!(v["commitId"].is_null());
    assert_eq!(v["entries"], json!([]));
}
