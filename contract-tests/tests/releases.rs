//! Releases (used by the CLI for `--release`) and release mode.
mod common;
use common::*;
use serde_json::{json, Value};

fn release_shape() -> T {
    obj(vec![
        ("id", T::Int),
        ("version", T::Str),
        ("versionType", T::OptStr),
        ("message", T::OptStr),
        ("snapshotCommitId", T::Str),
        ("createdBy", T::OptStr),
        ("channel", T::Str),
        ("compatibility", T::Any),
        ("sourceCommit", T::OptStr),
        ("publishedAt", T::OptDt),
        ("assets", arr(T::Any)),
        ("createdAt", T::Dt),
        ("tasks", arr(obj(vec![("jiraIssueKey", T::Str), ("jiraIssueType", T::Str), ("versionType", T::Str)]))),
    ])
}

/// Repo with one commit on main and release mode switched on.
fn release_repo() -> (Repo, Cm) {
    let repo = new_repo();
    let c = push1(&repo, "main", None, "c1", &[("a.txt", b"1")]);
    repo.put("/settings", &json!({"releaseEnabled": true})).send().expect(200);
    (repo, c)
}

fn rel(repo: &Repo, method: &str, tail: &str) -> Req {
    req(method, &repo.api(&format!("/releases{tail}"))).auth(&repo.owner.jwt())
}

fn create_release(repo: &Repo, body: Value) -> Value {
    rel(repo, "POST", "").json(&body).send().expect(201).json()
}

#[test]
fn create_release_with_explicit_version_and_tasks() {
    let (repo, c) = release_repo();
    let v = create_release(&repo, json!({"version": "1.0.0", "message": "first", "jiraIssueKeys": ["PROJ-1", "PROJ-2"]}));
    assert_shape(&v, &release_shape());
    assert_eq!(v["version"], json!("1.0.0"));
    assert_eq!(v["message"], json!("first"));
    assert_eq!(v["snapshotCommitId"], json!(c.id), "the release snapshots the default branch head");
    assert_eq!(v["createdBy"], json!(repo.owner.email));
    assert!(v["versionType"].is_null());
    let tasks = v["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 2);
    assert_eq!(tasks[0], json!({"jiraIssueKey": "PROJ-1", "jiraIssueType": "Story", "versionType": "MINOR"}));
}

#[test]
fn versions_auto_increment() {
    let (repo, _) = release_repo();
    assert_eq!(create_release(&repo, json!({}))["version"], json!("0.1.0"), "default: minor bump from 0.0.0");
    assert_eq!(create_release(&repo, json!({"versionType": "MAJOR"}))["version"], json!("1.0.0"));
    assert_eq!(create_release(&repo, json!({"versionType": "PATCH"}))["version"], json!("1.0.1"));
    let v = create_release(&repo, json!({"versionType": "MINOR", "message": "m"}));
    assert_eq!(v["version"], json!("1.1.0"));
    assert_eq!(v["versionType"], json!("MINOR"));
    assert_eq!(create_release(&repo, json!({"version": "  9.9.9  "}))["version"], json!("9.9.9"), "explicit versions are trimmed");
}

#[test]
fn list_get_and_latest() {
    let (repo, _) = release_repo();
    assert_eq!(rel(&repo, "GET", "").send().ok(), json!([]));
    expect_error(rel(&repo, "GET", "/latest").send(), 404, "release_not_found");
    let a = create_release(&repo, json!({"version": "1.0.0"}));
    let b = create_release(&repo, json!({"version": "1.1.0"}));
    let list = rel(&repo, "GET", "").send().ok();
    assert_shape(&list, &arr(release_shape()));
    let versions: Vec<&Value> = list.as_array().unwrap().iter().map(|r| &r["version"]).collect();
    assert_eq!(versions, vec![&b["version"], &a["version"]], "newest first");
    assert_eq!(rel(&repo, "GET", "/latest").send().ok(), b);
    assert_eq!(rel(&repo, "GET", "/1.0.0").send().ok(), a);
    let v = expect_error(rel(&repo, "GET", "/9.9.9").send(), 404, "release_not_found");
    assert!(v["message"].as_str().unwrap().contains("9.9.9"));
}

#[test]
fn recommend_version() {
    let (repo, _) = release_repo();
    let shape = obj(vec![
        ("currentVersion", T::Str),
        ("recommendedVersion", T::Str),
        ("versionType", T::Str),
        ("reason", T::Str),
        ("breakdown", map_of(T::Int)),
    ]);
    let v = rel(&repo, "GET", "/recommend").send().ok();
    assert_shape(&v, &shape);
    assert_eq!(v["currentVersion"], json!("0.0.0"));
    assert_eq!(v["recommendedVersion"], json!("0.0.1"));
    assert_eq!(v["versionType"], json!("PATCH"));
    assert_eq!(v["breakdown"], json!({"MAJOR": 0, "MINOR": 0, "PATCH": 0}));
    let v = rel(&repo, "GET", "/recommend").query("jiraIssues", "A-1,B-2").send().ok();
    assert_eq!(v["recommendedVersion"], json!("0.1.0"));
    assert_eq!(v["versionType"], json!("MINOR"));
    assert_eq!(v["breakdown"]["MINOR"], json!(2));
    assert_eq!(v["reason"], json!("2 new feature(s) added"));
    create_release(&repo, json!({"version": "2.3.4"}));
    let v = rel(&repo, "GET", "/recommend").query("jiraIssues", "A-1").send().ok();
    assert_eq!(v["currentVersion"], json!("2.3.4"));
    assert_eq!(v["recommendedVersion"], json!("2.4.0"));
}

#[test]
fn create_release_requires_release_mode_and_a_commit() {
    let repo = new_repo();
    let v = expect_error(rel(&repo, "POST", "").json(&json!({})).send(), 400, "invalid_request");
    assert!(v["message"].as_str().unwrap().contains("disabled"), "{v}");
    repo.put("/settings", &json!({"releaseEnabled": true})).send().expect(200);
    let v = expect_error(rel(&repo, "POST", "").json(&json!({})).send(), 400, "invalid_request");
    assert!(v["message"].as_str().unwrap().contains("no commits"), "{v}");
}

#[test]
fn disabling_release_mode_deletes_releases_only_when_confirmed() {
    let (repo, _) = release_repo();
    create_release(&repo, json!({"version": "1.0.0"}));
    assert_eq!(rel(&repo, "GET", "").send().ok().as_array().unwrap().len(), 1);
    expect_error(repo.put("/settings", &json!({"releaseEnabled": false})).send(), 409, "releases_exist");
    assert_eq!(rel(&repo, "GET", "").send().ok().as_array().unwrap().len(), 1, "nothing deleted");
    repo.put("/settings", &json!({"releaseEnabled": false, "deleteReleases": true})).send().expect(200);
    assert_eq!(rel(&repo, "GET", "").send().ok(), json!([]));
    // re-enabling starts from scratch
    repo.put("/settings", &json!({"releaseEnabled": true})).send().expect(200);
    assert_eq!(create_release(&repo, json!({}))["version"], json!("0.1.0"));
}

#[test]
fn release_mode_protects_the_default_branch_for_pushes() {
    let (repo, c) = release_repo();
    let n = make_commit(Some(&c.id), None, "n", "main", &[("a.txt", b"2")]);
    upload_blobs(&repo, &n.blobs);
    expect_error(push_resp(&repo, "main", Some(&c.id), &n.id, &[&n]), 403, "permission_denied");
    // other branches are fine, and merges into the default branch are the way to change it
    let d = make_commit(Some(&c.id), None, "d", "dev", &[("a.txt", b"dev")]);
    upload_blobs(&repo, &d.blobs);
    push_resp(&repo, "dev", None, &d.id, &[&d]).expect(200);
    let v = repo.post("/branches/merge", &json!({"sourceBranch": "dev", "strategy": "fast-forward"})).send().ok();
    assert_eq!(v["branch"]["headCommitId"], json!(d.id));
}

#[test]
fn release_snapshot_is_fetchable() {
    let (repo, c) = release_repo();
    let r = create_release(&repo, json!({"version": "1.0.0"}));
    let snap = r["snapshotCommitId"].as_str().unwrap();
    assert_eq!(snap, c.id);
    let f = repo.sync_post("/commits/fetch", &json!({"wants": [snap]})).send().ok();
    assert_eq!(f["commits"].as_array().unwrap().last().unwrap()["id"], json!(snap));
}
