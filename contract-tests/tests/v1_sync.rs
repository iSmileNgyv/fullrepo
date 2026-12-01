//! v1 sync endpoints: push, refs, commits, commit by id, objects/batch, blobs, tree, clone flow.
mod common;
use common::*;
use serde_json::{json, Value};

fn commit_snapshot_shape(with_entries: bool) -> T {
    obj(vec![
        ("id", T::Str),
        ("parent", T::OptStr),
        ("mergeParent", T::OptStr),
        ("authorUid", T::OptStr),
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

// ------------------------------------------------------------------ refs

#[test]
fn refs_of_an_empty_repository() {
    let repo = new_repo();
    let v = repo.get("/refs").send().ok();
    assert_shape(&v, &obj(vec![("defaultBranch", T::Str), ("branches", map_of(T::Str))]));
    assert_eq!(v, json!({"defaultBranch": "main", "branches": {}}));
}

#[test]
fn refs_list_branch_heads() {
    let repo = new_repo();
    let c1 = push1(&repo, "main", None, "c1", &[("a.txt", b"a")]);
    let c2 = push1(&repo, "feature/x", None, "c2", &[("b.txt", b"b")]);
    let v = repo.get("/refs").send().ok();
    assert_eq!(v["defaultBranch"], json!("main"));
    assert_eq!(v["branches"], json!({"main": c1.id, "feature/x": c2.id}));
}

// ------------------------------------------------------------------ push

#[test]
fn push_first_and_second_commit() {
    let repo = new_repo();
    let c1 = make_commit(None, None, "first", "main", &[("a.txt", b"hello\n"), ("dir/b.txt", b"b\n")]);
    let v = v1_push(&repo, "main", None, &c1).ok();
    assert_shape(&v, &obj(vec![("branch", T::Str), ("newHeadCommitId", T::Str), ("fastForward", T::Bool)]));
    assert_eq!(v, json!({"branch": "main", "newHeadCommitId": c1.id, "fastForward": true}));

    let c2 = make_commit(Some(&c1.id), None, "second", "main", &[("a.txt", b"hello\nworld\n")]);
    let v = v1_push(&repo, "main", Some(&c1.id), &c2).ok();
    assert_eq!(v["newHeadCommitId"], json!(c2.id));
    assert_eq!(repo.get("/refs").send().ok()["branches"]["main"], json!(c2.id));
}

#[test]
fn push_without_base_to_existing_branch_is_non_fast_forward() {
    let repo = new_repo();
    push1(&repo, "main", None, "first", &[("a.txt", b"a")]);
    let other = make_commit(None, None, "other root", "main", &[("a.txt", b"different")]);
    let v = expect_v1_error(v1_push(&repo, "main", None, &other), 409, "NON_FAST_FORWARD");
    assert!(v["message"].as_str().unwrap().contains("main"), "{v}");
    // the head did not move
    let head = repo.get("/refs").send().ok()["branches"]["main"].clone();
    assert_ne!(head, json!(other.id));
}

#[test]
fn push_with_stale_base_is_non_fast_forward() {
    let repo = new_repo();
    let c1 = push1(&repo, "main", None, "c1", &[("a.txt", b"1")]);
    let c2 = push1(&repo, "main", Some(&c1.id), "c2", &[("a.txt", b"2")]);
    let c3 = make_commit(Some(&c1.id), None, "c3", "main", &[("a.txt", b"3")]);
    expect_v1_error(v1_push(&repo, "main", Some(&c1.id), &c3), 409, "NON_FAST_FORWARD");
    assert_eq!(repo.get("/refs").send().ok()["branches"]["main"], json!(c2.id));
}

#[test]
fn push_stores_merge_parent_under_both_names() {
    let repo = new_repo();
    let c1 = push1(&repo, "main", None, "c1", &[("a.txt", b"1")]);
    let side = push1(&repo, "side", None, "side", &[("s.txt", b"s")]);
    let merge = make_commit(Some(&c1.id), Some(&side.id), "merge", "main", &[("a.txt", b"1"), ("s.txt", b"s")]);
    v1_push(&repo, "main", Some(&c1.id), &merge).ok();
    let got = repo.get(&format!("/commits/{}", merge.id)).send().ok();
    assert_eq!(got["parent"], json!(c1.id));
    assert_eq!(got["mergeParent"], json!(side.id));

    // the v1 API also accepts the field names parentCommitId / mergeParentCommitId
    let alias = make_commit(None, None, "alias", "alias-branch", &[("x.txt", b"x")]);
    let mut commit = alias.json.clone();
    commit.as_object_mut().unwrap().remove("parent");
    commit.as_object_mut().unwrap().remove("mergeParent");
    commit["parentCommitId"] = json!(null);
    commit["mergeParentCommitId"] = json!(side.id);
    let blobs: serde_json::Map<String, Value> = alias.blobs.iter().map(|(k, v)| (k.clone(), json!(b64(v)))).collect();
    req("POST", &repo.api("/push"))
        .auth(&repo.auth())
        .json(&json!({"branch": "alias-branch", "baseCommitId": null, "newCommit": commit, "blobs": blobs}))
        .send()
        .expect(200);
    let got = repo.get(&format!("/commits/{}", alias.id)).send().ok();
    assert_eq!(got["mergeParent"], json!(side.id));
}

#[test]
fn push_rejects_unsafe_paths_with_400() {
    let repo = new_repo();
    for (i, bad) in
        ["../evil", "a/../../evil", "/abs", ".fullrepo/HEAD", "x/.git/config", "a\\b", "a//b", "a/", "./a", "C:/x", ""].iter().enumerate()
    {
        let cm = make_commit(None, None, "evil", "bad-paths", &[(bad, b"payload")]);
        let r = v1_push(&repo, &format!("bad-paths-{i}"), None, &cm);
        let v = expect_v1_error(r, 400, "INVALID_ARGUMENT");
        assert!(v["message"].as_str().unwrap().contains("Invalid path"), "{bad:?}: {v}");
    }
    // nothing was stored
    assert_eq!(repo.get("/refs").send().ok()["branches"], json!({}));
}

#[test]
fn push_validates_branch_blobs_and_body() {
    let repo = new_repo();
    let cm = make_commit(None, None, "c", "b", &[("a.txt", b"a")]);
    for bad in ["a..b", "a b", "-x", "/x", "x/", "x.lock", "a//b"] {
        expect_v1_error(v1_push(&repo, bad, None, &cm), 400, "INVALID_ARGUMENT");
    }
    // missing branch / newCommit / commit id
    let auth = repo.auth();
    let post = |body: Value| req("POST", &repo.api("/push")).auth(&auth).json(&body).send();
    expect_v1_error(post(json!({"newCommit": {"id": "abc"}})), 400, "INVALID_ARGUMENT");
    expect_v1_error(post(json!({"branch": "x"})), 400, "INVALID_ARGUMENT");
    expect_v1_error(post(json!({"branch": "x", "newCommit": {"files": {}}})), 400, "INVALID_ARGUMENT");
    // blob keys must be 64 lowercase hex and match their content
    let id = sha256_hex(b"q");
    expect_v1_error(
        post(json!({"branch": "x", "newCommit": {"id": "abc", "files": {"a": "zz"}}, "blobs": {"zz": b64(b"hello")}})),
        400,
        "INVALID_ARGUMENT",
    );
    expect_v1_error(
        post(json!({"branch": "x", "newCommit": {"id": "abc", "files": {"a": id}}, "blobs": {id.clone(): b64(b"hello")}})),
        400,
        "INVALID_ARGUMENT",
    );
    expect_v1_error(
        post(json!({"branch": "x", "newCommit": {"id": "abc"}, "blobs": {id.to_uppercase(): b64(b"q")}})),
        400,
        "INVALID_ARGUMENT",
    );
}

#[test]
fn push_requires_push_permission() {
    let repo = new_repo();
    let reader = granted_user(&repo, perms_with(false, &[("canRead", true), ("canPull", true)]));
    let cm = make_commit(None, None, "c", "main", &[("a.txt", b"a")]);
    let blobs: serde_json::Map<String, Value> = cm.blobs.iter().map(|(k, v)| (k.clone(), json!(b64(v)))).collect();
    let r = req("POST", &repo.api("/push"))
        .auth(&reader.jwt())
        .json(&json!({"branch": "main", "baseCommitId": null, "newCommit": cm.json, "blobs": blobs}))
        .send();
    expect_v1_error(r, 403, "PERMISSION_DENIED");
    assert_unauthorized(req("POST", &repo.api("/push")).json(&json!({})).send());
}

#[test]
fn push_to_default_branch_is_protected_in_release_mode() {
    let repo = new_repo();
    let c1 = push1(&repo, "main", None, "c1", &[("a.txt", b"a")]);
    repo.put("/settings", &json!({"releaseEnabled": true})).send().expect(200);
    let c2 = make_commit(Some(&c1.id), None, "c2", "main", &[("a.txt", b"b")]);
    let v = expect_v1_error(v1_push(&repo, "main", Some(&c1.id), &c2), 403, "PERMISSION_DENIED");
    assert!(v["message"].as_str().unwrap().contains("protected"), "{v}");
    // other branches are fine
    let c3 = make_commit(None, None, "c3", "dev", &[("a.txt", b"c")]);
    v1_push(&repo, "dev", None, &c3).expect(200);
}

#[test]
fn push_without_timestamp_gets_one_from_the_server() {
    let repo = new_repo();
    let cm = make_commit(None, None, "c", "main", &[("a.txt", b"a")]);
    let mut commit = cm.json.clone();
    commit.as_object_mut().unwrap().remove("timestamp");
    let blobs: serde_json::Map<String, Value> = cm.blobs.iter().map(|(k, v)| (k.clone(), json!(b64(v)))).collect();
    req("POST", &repo.api("/push"))
        .auth(&repo.auth())
        .json(&json!({"branch": "main", "baseCommitId": null, "newCommit": commit, "blobs": blobs}))
        .send()
        .expect(200);
    let got = repo.get(&format!("/commits/{}", cm.id)).send().ok();
    assert!(got["timestamp"].as_str().is_some_and(|t| t.ends_with('Z') && t.len() >= 20), "{got}");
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
    let v1 = repo.get(&format!("/commits/{}", c1.id)).send().ok();
    let paths: Vec<&str> = v1["fileEntries"].as_array().unwrap().iter().map(|e| e["path"].as_str().unwrap()).collect();
    assert_eq!(paths, vec!["a.txt", "dir/b.txt"]);
}

#[test]
fn commit_by_id_errors() {
    let repo = new_repo();
    expect_v1_error(repo.get(&format!("/commits/{}", "a".repeat(64))).send(), 404, "COMMIT_NOT_FOUND");
    expect_v1_error(repo.get("/commits/bad.id").send(), 400, "INVALID_ARGUMENT");
    expect_v1_error(repo.get(&format!("/commits/{}", "a".repeat(129))).send(), 400, "INVALID_ARGUMENT");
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
}

#[test]
fn commit_history_errors() {
    let repo = new_repo();
    // default branch "main" has no head yet
    expect_v1_error(repo.get("/commits").send(), 400, "INVALID_ARGUMENT");
    push1(&repo, "main", None, "c1", &[("a.txt", b"a")]);
    expect_v1_error(repo.get("/commits").query("branch", "nope").send(), 400, "INVALID_ARGUMENT");
    expect_v1_error(repo.get("/commits").query("branch", "a..b").send(), 400, "INVALID_ARGUMENT");
    expect_v1_error(repo.get("/commits").query("fromCommit", "bad.id").send(), 400, "INVALID_ARGUMENT");
}

// ------------------------------------------------------------------ objects / blobs

#[test]
fn objects_batch_returns_base64_for_known_hashes_only() {
    let repo = new_repo();
    push1(&repo, "main", None, "c1", &[("a.txt", b"alpha\n"), ("bin.dat", &[0u8, 1, 2, 255])]);
    let known = sha256_hex(b"alpha\n");
    let bin = sha256_hex(&[0u8, 1, 2, 255]);
    let unknown = sha256_hex(b"never uploaded");
    let v = repo.post("/objects/batch", &json!({"hashes": [known, bin, unknown, "not-a-hash"]})).send().ok();
    assert_shape(&v, &obj(vec![("objects", map_of(T::Str))]));
    let objects = v["objects"].as_object().unwrap();
    assert_eq!(objects.len(), 2, "unknown hashes are silently omitted: {v}");
    assert_eq!(unb64(objects[&known].as_str().unwrap()), b"alpha\n");
    assert_eq!(unb64(objects[&bin].as_str().unwrap()), vec![0u8, 1, 2, 255]);
    let v = repo.post("/objects/batch", &json!({"hashes": []})).send().ok();
    assert_eq!(v, json!({"objects": {}}));
}

#[test]
fn objects_batch_is_scoped_to_the_repository() {
    let a = new_repo();
    let b = new_repo();
    push1(&a, "main", None, "c1", &[("a.txt", b"only in a")]);
    let h = sha256_hex(b"only in a");
    assert_eq!(b.post("/objects/batch", &json!({"hashes": [h.clone()]})).send().ok()["objects"], json!({}));
    assert_eq!(a.post("/objects/batch", &json!({"hashes": [h]})).send().ok()["objects"].as_object().unwrap().len(), 1);
}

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
    expect_v1_error(repo.get("/blobs/xyz").send(), 400, "INVALID_ARGUMENT");
    expect_v1_error(repo.get(&format!("/blobs/{}", "A".repeat(64))).send(), 400, "INVALID_ARGUMENT");
    // blobs are scoped to their repository (the unknown-blob 404 is in regressions.rs)
    let other = new_repo();
    push1(&other, "main", None, "c1", &[("a.txt", b"secret")]);
    let h = sha256_hex(b"secret");
    let stranger = new_user();
    expect_v1_error(req("GET", &other.api(&format!("/blobs/{h}"))).auth(&stranger.jwt()).send(), 403, "PERMISSION_DENIED");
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
    expect_v1_error(repo.get("/tree").send(), 404, "REF_NOT_FOUND");
    push1(&repo, "main", None, "c1", &[("a.txt", b"1")]);
    expect_v1_error(repo.get("/tree").query("ref", "nope").send(), 404, "REF_NOT_FOUND");
    expect_v1_error(repo.get("/tree").query("ref", "a..b").send(), 400, "INVALID_ARGUMENT");
    expect_v1_error(repo.get("/tree").query("path", "src//a").send(), 400, "INVALID_ARGUMENT");
    expect_v1_error(repo.get("/tree").query("path", ".fullrepo").send(), 400, "INVALID_ARGUMENT");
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

// ------------------------------------------------------------------ clone flow

#[test]
fn clone_flow_with_v1_endpoints_reproduces_the_snapshot() {
    let repo = new_repo();
    let files: Vec<(String, Vec<u8>)> = vec![
        ("README.md".into(), b"# readme\n".to_vec()),
        ("src/main.rs".into(), b"fn main() {}\n".to_vec()),
        ("data/blob.bin".into(), vec![0, 159, 146, 150, 255]),
        ("empty.txt".into(), vec![]),
    ];
    let refs: Vec<(&str, &[u8])> = files.iter().map(|(p, c)| (p.as_str(), c.as_slice())).collect();
    let c1 = push1(&repo, "main", None, "initial", &refs[..2]);
    let c2 = push1(&repo, "main", Some(&c1.id), "more", &refs);

    // 1. refs
    let r = repo.get("/refs").send().ok();
    let head = r["branches"][r["defaultBranch"].as_str().unwrap()].as_str().unwrap().to_string();
    assert_eq!(head, c2.id);
    // 2. history
    let hist = repo.get("/commits").query("branch", "main").send().ok();
    assert_eq!(hist["commits"].as_array().unwrap().len(), 2);
    // 3. tip commit with file entries, then batch-download blobs
    let tip = repo.get(&format!("/commits/{head}")).send().ok();
    let hashes: Vec<Value> = tip["files"].as_object().unwrap().values().cloned().collect();
    let batch = repo.post("/objects/batch", &json!({"hashes": hashes})).send().ok();
    for (path, content) in &files {
        let h = tip["files"][path.as_str()].as_str().unwrap();
        assert_eq!(h, sha256_hex(content), "{path}");
        let got = unb64(batch["objects"][h].as_str().unwrap_or_else(|| panic!("blob of {path} missing")));
        assert_eq!(&got, content, "{path}");
    }
}
