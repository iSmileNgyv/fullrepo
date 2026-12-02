//! compare / commit diff / file history / blame / content in all their URL forms.
mod common;
use common::*;
use serde_json::json;

fn history_shape() -> T {
    obj(vec![
        ("filePath", T::Str),
        ("repoKey", T::Str),
        ("totalCommits", T::Int),
        (
            "commits",
            arr(obj(vec![
                ("commitId", T::Str),
                ("message", T::OptStr),
                ("authorUid", T::OptStr),
                ("authorName", T::OptStr),
                ("authorEmail", T::OptStr),
                ("timestamp", T::OptStr),
                ("branch", T::OptStr),
                ("changeType", T::Str),
                ("oldPath", T::OptStr),
                ("newPath", T::OptStr),
                ("blobHash", T::OptStr),
                ("linesAdded", T::OptInt),
                ("linesDeleted", T::OptInt),
                ("createdAt", T::OptDt),
            ])),
        ),
        ("exists", T::Bool),
        ("currentBlobHash", T::OptStr),
    ])
}

fn blame_shape() -> T {
    obj(vec![
        ("filePath", T::Str),
        ("repoKey", T::Str),
        ("commitId", T::Str),
        ("branch", T::OptStr),
        ("totalLines", T::Int),
        (
            "lines",
            arr(obj(vec![
                ("lineNumber", T::Int),
                ("commitId", T::Str),
                ("commitMessage", T::OptStr),
                ("authorUid", T::OptStr),
                ("authorName", T::OptStr),
                ("authorEmail", T::OptStr),
                ("timestamp", T::OptStr),
                ("content", T::Str),
            ])),
        ),
        ("binary", T::Bool),
        ("uniqueCommits", T::Int),
        ("uniqueAuthors", T::Int),
    ])
}

struct Fixture {
    repo: Repo,
    c1: Cm,
    c2: Cm,
    c3: Cm,
}

/// c1: a.txt(3 lines), gone.txt, bin.dat      c2: a.txt edited, gone.txt removed, new.txt, src/deep/x.rs added
/// c3: a.txt edited again, bin.dat changed.   feature/x branches off c2.
fn fixture() -> Fixture {
    let repo = new_repo();
    let c1 = push1(&repo, "main", None, "c1", &[("a.txt", b"one\ntwo\nthree\n"), ("gone.txt", b"bye\n"), ("bin.dat", &[0u8, 1, 2])]);
    let c2 = push1(
        &repo,
        "main",
        Some(&c1.id),
        "c2",
        &[("a.txt", b"one\nTWO\nthree\n"), ("bin.dat", &[0u8, 1, 2]), ("new.txt", b"fresh\n"), ("src/deep/x.rs", b"fn x() {}\n")],
    );
    repo.post("/branches", &json!({"branchName": "feature/x", "from": c2.id})).send().expect(201);
    let c3 = push1(
        &repo,
        "main",
        Some(&c2.id),
        "c3",
        &[("a.txt", b"one\nTWO\nthree\nfour\n"), ("bin.dat", &[0u8, 9, 9]), ("new.txt", b"fresh\n"), ("src/deep/x.rs", b"fn x() {}\n")],
    );
    Fixture { repo, c1, c2, c3 }
}

fn file<'a>(diff: &'a serde_json::Value, path: &str) -> &'a serde_json::Value {
    diff["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["newPath"] == json!(path) || f["oldPath"] == json!(path))
        .unwrap_or_else(|| panic!("{path} not in {diff}"))
}

// ------------------------------------------------------------------ compare

#[test]
fn compare_path_form_without_patch() {
    let f = fixture();
    let v = f.repo.get(&format!("/compare?base={}&head={}", f.c1.id, f.c2.id)).send().ok();
    assert_shape(&v, &diff_shape());
    assert_eq!(v["baseCommitId"], json!(f.c1.id));
    assert_eq!(v["headCommitId"], json!(f.c2.id));
    assert_eq!(v["baseCommitMessage"], json!("c1"));
    assert_eq!(v["headCommitMessage"], json!("c2"));
    assert_eq!(v["identical"], json!(false));
    let paths: Vec<&str> =
        v["files"].as_array().unwrap().iter().map(|x| x["newPath"].as_str().or(x["oldPath"].as_str()).unwrap()).collect();
    assert_eq!(paths, vec!["a.txt", "gone.txt", "new.txt", "src/deep/x.rs"], "sorted by path");
    assert_eq!(v["stats"]["filesChanged"], json!(4));
    assert_eq!(v["stats"]["filesAdded"], json!(2));
    assert_eq!(v["stats"]["filesModified"], json!(1));
    assert_eq!(v["stats"]["filesDeleted"], json!(1));

    let a = file(&v, "a.txt");
    assert_eq!(a["changeType"], json!("MODIFIED"));
    assert_eq!((&a["oldPath"], &a["newPath"]), (&json!("a.txt"), &json!("a.txt")));
    assert_eq!(a["oldBlobHash"], json!(sha256_hex(b"one\ntwo\nthree\n")));
    assert_eq!(a["newBlobHash"], json!(sha256_hex(b"one\nTWO\nthree\n")));
    assert!(a["patch"].is_null(), "no patch unless requested");
    let g = file(&v, "gone.txt");
    assert_eq!(g["changeType"], json!("DELETED"));
    assert!(g["newPath"].is_null() && g["newBlobHash"].is_null());
    assert!(g["linesDeleted"].as_i64().unwrap() >= 1, "exact count: see regressions.rs");
    let n = file(&v, "new.txt");
    assert_eq!(n["changeType"], json!("ADDED"));
    assert!(n["oldPath"].is_null() && n["oldBlobHash"].is_null());
    assert!(n["linesAdded"].as_i64().unwrap() >= 1);
    assert_eq!(n["binary"], json!(false));
}

#[test]
fn compare_with_patch_reports_line_counts_and_patch_text() {
    let f = fixture();
    let v = f.repo.get(&format!("/compare?base={}&head={}", f.c2.id, f.c3.id)).query("patch", "true").send().ok();
    assert_shape(&v, &diff_shape());
    let a = file(&v, "a.txt");
    assert_eq!(a["changeType"], json!("MODIFIED"));
    assert_eq!(a["linesAdded"], json!(1));
    assert_eq!(a["linesDeleted"], json!(0));
    assert_eq!(a["totalChanges"], json!(1));
    let patch = a["patch"].as_str().unwrap();
    assert!(patch.contains("+four"), "{patch:?}");
    assert_eq!(a["binary"], json!(false));
    // binary content: no patch, binary flag set
    let b = file(&v, "bin.dat");
    assert_eq!(b["binary"], json!(true), "{b}");
    assert!(b["patch"].is_null());
    assert_eq!(v["stats"]["filesChanged"], json!(2));
    assert_eq!(v["stats"]["totalLinesAdded"], json!(1));
}

#[test]
fn compare_ignore_whitespace_flag() {
    let repo = new_repo();
    let c1 = push1(&repo, "main", None, "c1", &[("w.txt", b"a b\nc\n")]);
    let c2 = push1(&repo, "main", Some(&c1.id), "c2", &[("w.txt", b"a   b\nc\n")]);
    let plain = repo.get(&format!("/compare?base={}&head={}", c1.id, c2.id)).query("patch", "true").send().ok();
    assert_eq!(file(&plain, "w.txt")["linesAdded"], json!(1));
    let ws = repo.get(&format!("/compare?base={}&head={}", c1.id, c2.id)).query("patch", "true").query("ignoreWhitespace", "true").send().ok();
    assert_shape(&ws, &diff_shape());
    assert_eq!(file(&ws, "w.txt")["linesAdded"], json!(0));
    assert_eq!(file(&ws, "w.txt")["linesDeleted"], json!(0));
}

#[test]
fn compare_forms_are_equivalent() {
    let f = fixture();
    let by_commits = f.repo.get(&format!("/compare?base={}&head={}", f.c1.id, f.c3.id)).send().ok();
    let by_query = f.repo.get("/compare").query("base", &f.c1.id).query("head", &f.c3.id).send().ok();
    assert_eq!(by_commits, by_query);
    // branches on either side, nested branch names included
    let by_branch = f.repo.get("/compare?base=main&head=feature/x").send().ok();
    assert_eq!(by_branch["baseCommitId"], json!(f.c3.id));
    assert_eq!(by_branch["headCommitId"], json!(f.c2.id));
    let nested_base = f.repo.get("/compare?base=feature/x&head=main").send().ok();
    assert_eq!(nested_base["baseCommitId"], json!(f.c2.id));
    assert_eq!(nested_base["headCommitId"], json!(f.c3.id));
    let both = f.repo.get("/compare?base=feature/x&head=feature/x").send().ok();
    assert_eq!(both["identical"], json!(true));
    assert_eq!(both["files"], json!([]));
    assert_eq!(both["stats"]["filesChanged"], json!(0));
    // commit id on one side, branch on the other
    let mixed = f.repo.get(&format!("/compare?base={}&head=main", f.c1.id)).send().ok();
    assert_eq!(mixed["headCommitId"], json!(f.c3.id));
    let q = f.repo.get("/compare").query("base", "feature/x").query("head", "main").send().ok();
    assert_eq!(q, nested_base);
}

#[test]
fn compare_errors() {
    let f = fixture();
    expect_error(f.repo.get("/compare?base=main&head=nope").send(), 404, "ref_not_found");
    expect_error(f.repo.get("/compare?base=nope&head=main").send(), 404, "ref_not_found");
    expect_error(f.repo.get("/compare").query("base", "a..b").query("head", "main").send(), 400, "invalid_request");
    expect_error(f.repo.get("/compare").query("base", "main").query("head", "nope").send(), 404, "ref_not_found");
    // a branch that exists but has no commits is a conflict, not a 404
    f.repo.post("/branches", &json!({"branchName": "empty"})).send().expect(201);
    // (created from the default branch head, so give it a repo with none)
    let fresh = new_repo();
    fresh.post("/branches", &json!({"branchName": "empty"})).send().expect(201);
    expect_error(fresh.get("/compare?base=empty&head=empty").send(), 409, "branch_operation_failed");
    let stranger = new_user();
    expect_error(req("GET", &f.repo.api("/compare?base=main&head=feature/x")).auth(&stranger.jwt()).send(), 403, "permission_denied");
}

// ------------------------------------------------------------------ commit diff

#[test]
fn commit_diff_against_parent_and_root() {
    let f = fixture();
    let v = f.repo.get(&format!("/commits/{}/diff", f.c3.id)).send().ok();
    assert_shape(&v, &diff_shape());
    assert_eq!(v["baseCommitId"], json!(f.c2.id));
    assert_eq!(v["headCommitId"], json!(f.c3.id));
    assert_eq!(v, f.repo.get(&format!("/compare?base={}&head={}", f.c2.id, f.c3.id)).send().ok());

    let root = f.repo.get(&format!("/commits/{}/diff", f.c1.id)).send().ok();
    assert_shape(&root, &diff_shape());
    assert!(root["baseCommitId"].is_null());
    assert_eq!(root["baseCommitMessage"], json!("(empty)"));
    assert_eq!(root["identical"], json!(false));
    assert_eq!(root["stats"]["filesAdded"], json!(3));
    assert!(root["files"].as_array().unwrap().iter().all(|x| x["changeType"] == json!("ADDED")));
    let with_patch = f.repo.get(&format!("/commits/{}/diff", f.c1.id)).query("patch", "true").send().ok();
    assert!(file(&with_patch, "a.txt")["patch"].is_string());
}

#[test]
fn commit_diff_errors() {
    let f = fixture();
    expect_error(f.repo.get(&format!("/commits/{}/diff", "a".repeat(64))).send(), 404, "commit_not_found");
    expect_error(f.repo.get("/commits/bad.id/diff").send(), 400, "invalid_request");
}

// ------------------------------------------------------------------ history

#[test]
fn history_url_forms_agree() {
    let f = fixture();
    let by_path = f.repo.get("/history/src/deep/x.rs").send().ok();
    assert_shape(&by_path, &history_shape());
    assert_eq!(by_path["filePath"], json!("src/deep/x.rs"));
    assert_eq!(by_path["repoKey"], json!(f.repo.key));
    assert_eq!(by_path["exists"], json!(true));
    assert_eq!(by_path["currentBlobHash"], json!(sha256_hex(b"fn x() {}\n")));
    // which commits are listed for an unchanged file is pinned down in regressions.rs
    let entries = by_path["commits"].as_array().unwrap();
    assert!(!entries.is_empty());
    assert_eq!(by_path["totalCommits"].as_u64().unwrap() as usize, entries.len());

    let by_query = f.repo.get(&format!("/history/{}", "src/deep/x.rs")).send().ok();
    assert_eq!(by_query, by_path);
    let old_route = f.repo.get("/history/new.txt").send().ok();
    assert_eq!(old_route["filePath"], json!("new.txt"));
    assert_eq!(old_route, f.repo.get("/history/new.txt").send().ok());
}

#[test]
fn history_lists_commits_touching_the_file_newest_first() {
    let f = fixture();
    let v = f.repo.get("/history/a.txt").send().ok();
    assert_shape(&v, &history_shape());
    let ids: Vec<&str> = v["commits"].as_array().unwrap().iter().map(|c| c["commitId"].as_str().unwrap()).collect();
    assert_eq!(ids, vec![f.c3.id.as_str(), f.c2.id.as_str(), f.c1.id.as_str()]);
    assert_eq!(v["totalCommits"], json!(3));
    let types: Vec<&str> = v["commits"].as_array().unwrap().iter().map(|c| c["changeType"].as_str().unwrap()).collect();
    assert!(types.iter().all(|t| ["ADDED", "MODIFIED", "DELETED", "RENAMED", "COPIED"].contains(t)), "{types:?}");
    assert!(v["commits"][0]["createdAt"].as_str().is_some_and(is_api_dt));
    // limit
    let v = f.repo.get("/history/a.txt").query("limit", "2").send().ok();
    assert_eq!(v["totalCommits"], json!(2));
    let v = f.repo.get(&format!("/history/{}", "a.txt")).query("limit", "1").send().ok();
    assert_eq!(v["totalCommits"], json!(1));
    // a branch (nested name) selects the starting point
    let v = f.repo.get("/history/a.txt").query("ref", "feature/x").send().ok();
    assert_eq!(v["commits"][0]["commitId"], json!(f.c2.id));
    assert_eq!(v["currentBlobHash"], json!(sha256_hex(b"one\nTWO\nthree\n")));
}

#[test]
fn history_of_a_deleted_file() {
    let repo = new_repo();
    let c1 = push1(&repo, "main", None, "c1", &[("keep.txt", b"k"), ("tmp.txt", b"t")]);
    push1(&repo, "main", Some(&c1.id), "c2", &[("keep.txt", b"k")]);
    let v = repo.get("/history/tmp.txt").send().ok();
    assert_shape(&v, &history_shape());
    assert_eq!(v["exists"], json!(false));
    assert!(v["currentBlobHash"].is_null());
    assert!(v["totalCommits"].as_i64().unwrap() >= 1);
}

#[test]
fn history_errors() {
    let f = fixture();
    expect_error(f.repo.get("/history/never-existed.txt").send(), 404, "file_not_found");
    expect_error(f.repo.get("/history/a.txt").query("ref", "nope").send(), 404, "ref_not_found");
    expect_error(f.repo.get("/history/a.txt").query("ref", "a..b").send(), 400, "invalid_request");
    for bad in [".fullrepo/x", "src//x", "a/.git/b"] {
        expect_error(f.repo.get(&format!("/history/{}", bad)).send(), 400, "invalid_request");
    }
    let stranger = new_user();
    expect_error(req("GET", &f.repo.api("/history/a.txt")).auth(&stranger.jwt()).send(), 403, "permission_denied");
}

// ------------------------------------------------------------------ blame

#[test]
fn blame_forms_and_shape() {
    let f = fixture();
    let v = f.repo.get("/blame/a.txt").send().ok();
    assert_shape(&v, &blame_shape());
    assert_eq!(v["filePath"], json!("a.txt"));
    assert_eq!(v["repoKey"], json!(f.repo.key));
    assert_eq!(v["commitId"], json!(f.c3.id), "default branch head");
    assert_eq!(v["branch"], json!("main"));
    assert_eq!(v["binary"], json!(false));
    let lines = v["lines"].as_array().unwrap();
    let texts: Vec<&str> = lines.iter().map(|l| l["content"].as_str().unwrap()).collect();
    assert_eq!(&texts[..4], &["one", "TWO", "three", "four"]);
    assert_eq!(lines[0]["lineNumber"], json!(1));
    assert_eq!(lines[3]["lineNumber"], json!(4));
    assert_eq!(v["totalLines"].as_u64().unwrap() as usize, lines.len());
    // every line belongs to the commit that last changed it
    let owners: Vec<&str> = lines.iter().map(|l| l["commitId"].as_str().unwrap()).collect();
    assert_eq!(owners, [f.c1.id.as_str(), f.c2.id.as_str(), f.c1.id.as_str(), f.c3.id.as_str()]);
    assert_eq!(lines[0]["commitMessage"], json!("c1"));
    assert_eq!(lines[3]["commitMessage"], json!("c3"));
    assert_eq!(v["uniqueCommits"], json!(3));

    assert_eq!(f.repo.get(&format!("/blame/{}", "a.txt")).send().ok(), v);
    assert_eq!(f.repo.get("/blame/a.txt").send().ok(), v);
    // at a commit id and at a nested branch name
    let at = f.repo.get("/blame/a.txt").query("ref", &f.c1.id).send().ok();
    assert_eq!(at["commitId"], json!(f.c1.id));
    assert_eq!(at["lines"][1]["content"], json!("two"));
    let at = f.repo.get("/blame/a.txt").query("ref", "feature/x").send().ok();
    assert_eq!(at["commitId"], json!(f.c2.id));
    assert_eq!(at["lines"][1]["content"], json!("TWO"));
    // nested path
    let nested = f.repo.get("/blame/src/deep/x.rs").send().ok();
    assert_eq!(nested["filePath"], json!("src/deep/x.rs"));
}

#[test]
fn blame_of_a_binary_file_has_no_lines() {
    let f = fixture();
    let v = f.repo.get("/blame/bin.dat").send().ok();
    assert_shape(&v, &blame_shape());
    assert_eq!(v["binary"], json!(true));
    assert_eq!(v["lines"], json!([]));
    assert_eq!(v["totalLines"], json!(0));
    assert_eq!(v["uniqueCommits"], json!(0));
    assert_eq!(v["uniqueAuthors"], json!(0));
}

#[test]
fn blame_errors() {
    let f = fixture();
    expect_error(f.repo.get("/blame/nothing.txt").send(), 404, "file_not_found");
    expect_error(f.repo.get("/blame/gone.txt").send(), 404, "file_not_found");
    expect_error(f.repo.get("/blame/a.txt").query("ref", "nope").send(), 404, "ref_not_found");
    expect_error(f.repo.get("/blame/a.txt").query("ref", "a..b").send(), 400, "invalid_request");
    expect_error(f.repo.get(&format!("/blame/{}", ".fullrepo/x")).send(), 400, "invalid_request");
}

// ------------------------------------------------------------------ content

#[test]
fn content_returns_raw_bytes_with_identifying_headers() {
    let f = fixture();
    let r = f.repo.get("/content/a.txt").send().expect(200);
    assert_eq!(r.body, b"one\nTWO\nthree\nfour\n");
    assert_eq!(r.header("content-type"), Some("application/octet-stream"));
    assert_eq!(r.header("x-fullrepo-commit"), Some(f.c3.id.as_str()));
    assert_eq!(r.header("x-fullrepo-blob"), Some(sha256_hex(b"one\nTWO\nthree\nfour\n").as_str()));

    let r = f.repo.get("/content/a.txt").query("ref", &f.c1.id).send().expect(200);
    assert_eq!(r.body, b"one\ntwo\nthree\n");
    assert_eq!(r.header("x-fullrepo-commit"), Some(f.c1.id.as_str()));
    let r = f.repo.get("/content/a.txt").query("ref", "feature/x").send().expect(200);
    assert_eq!(r.body, b"one\nTWO\nthree\n");
    let r = f.repo.get("/content/src/deep/x.rs").send().expect(200);
    assert_eq!(r.body, b"fn x() {}\n");
    let r = f.repo.get("/content/bin.dat").send().expect(200);
    assert_eq!(r.body, vec![0u8, 9, 9]);
}

#[test]
fn content_errors() {
    let f = fixture();
    expect_error(f.repo.get("/content/missing.txt").send(), 404, "file_not_found");
    expect_error(f.repo.get("/content/gone.txt").send(), 404, "file_not_found");
    expect_error(f.repo.get("/content/a.txt").query("ref", "nope").send(), 404, "ref_not_found");
    expect_error(f.repo.get("/content/a.txt").query("ref", "a..b").send(), 400, "invalid_request");
    expect_error(f.repo.get("/content/.fullrepo/config").send(), 400, "invalid_request");
    // file exists at c2 but not at c1
    expect_error(f.repo.get("/content/new.txt").query("ref", &f.c1.id).send(), 404, "file_not_found");
    let stranger = new_user();
    expect_error(req("GET", &f.repo.api("/content/a.txt")).auth(&stranger.jwt()).send(), 403, "permission_denied");
    // the default branch has no commits in a fresh repo
    let fresh = new_repo();
    expect_error(fresh.get("/content/a.txt").send(), 404, "ref_not_found");
}
