//! Pull requests.
mod common;
use common::*;
use serde_json::{json, Value};

fn pr_shape() -> T {
    obj(vec![
        ("id", T::Int),
        ("title", T::Str),
        ("description", T::OptStr),
        ("status", T::Str),
        ("sourceBranch", T::Str),
        ("targetBranch", T::Str),
        ("sourceHeadCommitId", T::OptStr),
        ("targetHeadCommitId", T::OptStr),
        ("mergeCommitId", T::OptStr),
        ("createdBy", T::OptStr),
        ("mergedBy", T::OptStr),
        ("createdAt", T::LocalDt),
        ("updatedAt", T::LocalDt),
        ("closedAt", T::OptLocalDt),
        ("mergedAt", T::OptLocalDt),
    ])
}

/// main (base) plus feature/one that adds a file.
fn repo_with_feature() -> (Repo, Cm, Cm) {
    let repo = new_repo();
    let base = push1(&repo, "main", None, "base", &[("a.txt", b"1\n2\n3\n")]);
    repo.post("/branches", &json!({"branchName": "feature/one", "fromBranch": "main"})).send().expect(201);
    let f = push1(&repo, "feature/one", Some(&base.id), "f1", &[("a.txt", b"1\n2\n3\n"), ("f.txt", b"f\n")]);
    (repo, base, f)
}

fn create_pr(repo: &Repo, body: Value) -> Value {
    repo.post("/pull-requests", &body).send().expect(201).json()
}

#[test]
fn create_pull_request_shape_and_defaults() {
    let (repo, base, f) = repo_with_feature();
    let v = create_pr(&repo, json!({"title": "  Add f  ", "sourceBranch": "feature/one"}));
    assert_shape(&v, &pr_shape());
    assert_eq!(v["title"], json!("Add f"), "title is trimmed");
    assert!(v["description"].is_null());
    assert_eq!(v["status"], json!("OPEN"));
    assert_eq!(v["targetBranch"], json!("main"), "target defaults to the default branch");
    assert_eq!(v["sourceHeadCommitId"], json!(f.id));
    assert_eq!(v["targetHeadCommitId"], json!(base.id));
    assert_eq!(v["createdBy"], json!(repo.owner.email));
    assert!(v["mergeCommitId"].is_null() && v["mergedBy"].is_null() && v["closedAt"].is_null() && v["mergedAt"].is_null());
    assert!(v["id"].as_i64().unwrap() > 0);

    let v2 = repo.get(&format!("/pull-requests/{}", v["id"])).send().ok();
    assert_eq!(v2, v);
}

#[test]
fn create_pull_request_errors() {
    let (repo, _, _) = repo_with_feature();
    create_pr(&repo, json!({"title": "first", "description": "d", "sourceBranch": "feature/one", "targetBranch": "main"}));
    // duplicate open PR for the same branches
    expect_v1_error(repo.post("/pull-requests", &json!({"title": "again", "sourceBranch": "feature/one"})).send(), 400, "INVALID_ARGUMENT");
    // same branch
    expect_v1_error(repo.post("/pull-requests", &json!({"title": "t", "sourceBranch": "main"})).send(), 400, "INVALID_ARGUMENT");
    // unknown branches
    expect_v1_error(repo.post("/pull-requests", &json!({"title": "t", "sourceBranch": "nope"})).send(), 400, "INVALID_ARGUMENT");
    expect_v1_error(
        repo.post("/pull-requests", &json!({"title": "t", "sourceBranch": "feature/one", "targetBranch": "nope"})).send(),
        400,
        "INVALID_ARGUMENT",
    );
    expect_v1_error(repo.post("/pull-requests", &json!({"title": "t", "sourceBranch": "a..b"})).send(), 400, "INVALID_ARGUMENT");
    // validation
    expect_v1_error(repo.post("/pull-requests", &json!({"sourceBranch": "feature/one"})).send(), 400, "VALIDATION_ERROR");
    expect_v1_error(repo.post("/pull-requests", &json!({"title": "", "sourceBranch": "feature/one"})).send(), 400, "VALIDATION_ERROR");
    expect_v1_error(repo.post("/pull-requests", &json!({"title": "t"})).send(), 400, "VALIDATION_ERROR");
    expect_v1_error(
        repo.post("/pull-requests", &json!({"title": "x".repeat(201), "sourceBranch": "feature/one"})).send(),
        400,
        "VALIDATION_ERROR",
    );
}

#[test]
fn pull_request_access_control() {
    let (repo, _, _) = repo_with_feature();
    let pr = create_pr(&repo, json!({"title": "t", "sourceBranch": "feature/one"}));
    let id = pr["id"].as_i64().unwrap();
    let stranger = new_user();
    for (m, tail) in
        [("GET", String::new()), ("GET", format!("/{id}")), ("POST", format!("/{id}/close")), ("GET", format!("/{id}/analysis"))]
    {
        expect_v1_error(req(m, &repo.api(&format!("/pull-requests{tail}"))).auth(&stranger.jwt()).send(), 403, "PERMISSION_DENIED");
    }
    assert_unauthorized(req("GET", &repo.api("/pull-requests")).send());
    // another repository's PR id is not found here
    let other = new_repo();
    expect_v1_error(other.get(&format!("/pull-requests/{id}")).send(), 404, "PULL_REQUEST_NOT_FOUND");
}

#[test]
fn list_pull_requests_with_status_filter() {
    let (repo, _, _) = repo_with_feature();
    repo.post("/branches", &json!({"branchName": "other"})).send().expect(201);
    let a = create_pr(&repo, json!({"title": "A", "sourceBranch": "feature/one"}));
    let b = create_pr(&repo, json!({"title": "B", "sourceBranch": "other"}));
    repo.post(&format!("/pull-requests/{}/close", b["id"]), &json!({})).send().expect(200);

    let v = repo.get("/pull-requests").send().ok();
    assert_shape(&v, &obj(vec![("pullRequests", arr(pr_shape())), ("totalCount", T::Int)]));
    assert_eq!(v["totalCount"], json!(2));
    let ids: Vec<&Value> = v["pullRequests"].as_array().unwrap().iter().map(|p| &p["id"]).collect();
    assert_eq!(ids, vec![&b["id"], &a["id"]], "newest first");

    let v = repo.get("/pull-requests").query("status", "open").send().ok();
    assert_eq!(v["totalCount"], json!(1));
    assert_eq!(v["pullRequests"][0]["id"], a["id"]);
    let v = repo.get("/pull-requests").query("status", "CLOSED").send().ok();
    assert_eq!(v["pullRequests"][0]["id"], b["id"]);
    assert_eq!(repo.get("/pull-requests").query("status", "merged").send().ok(), json!({"pullRequests": [], "totalCount": 0}));
    // blank status means no filter
    assert_eq!(repo.get("/pull-requests").query("status", "").send().ok()["totalCount"], json!(2));
    expect_v1_error(repo.get("/pull-requests").query("status", "bogus").send(), 400, "INVALID_ARGUMENT");
}

#[test]
fn get_unknown_pull_request_is_404() {
    let (repo, _, _) = repo_with_feature();
    let v = expect_v1_error(repo.get("/pull-requests/999999").send(), 404, "PULL_REQUEST_NOT_FOUND");
    assert!(v["message"].as_str().unwrap().contains("999999"));
}

#[test]
fn update_pull_request() {
    let (repo, _, _) = repo_with_feature();
    repo.post("/branches", &json!({"branchName": "release/2"})).send().expect(201);
    let pr = create_pr(&repo, json!({"title": "old", "description": "old d", "sourceBranch": "feature/one"}));
    let id = pr["id"].as_i64().unwrap();
    let v = repo.put(&format!("/pull-requests/{id}"), &json!({"title": "  new ", "description": "new d"})).send().ok();
    assert_shape(&v, &pr_shape());
    assert_eq!(v["title"], json!("new"));
    assert_eq!(v["description"], json!("new d"));
    assert_eq!(v["targetBranch"], json!("main"));
    let v = repo.put(&format!("/pull-requests/{id}"), &json!({"targetBranch": "release/2"})).send().ok();
    assert_eq!(v["targetBranch"], json!("release/2"));
    // an empty body changes nothing
    let same = repo.put(&format!("/pull-requests/{id}"), &json!({})).send().ok();
    assert_eq!(same["title"], json!("new"));
    // errors
    expect_v1_error(repo.put(&format!("/pull-requests/{id}"), &json!({"targetBranch": "feature/one"})).send(), 400, "INVALID_ARGUMENT");
    expect_v1_error(repo.put(&format!("/pull-requests/{id}"), &json!({"targetBranch": "nope"})).send(), 400, "INVALID_ARGUMENT");
    expect_v1_error(repo.put(&format!("/pull-requests/{id}"), &json!({"title": "x".repeat(201)})).send(), 400, "VALIDATION_ERROR");
    expect_v1_error(repo.put("/pull-requests/999999", &json!({"title": "x"})).send(), 404, "PULL_REQUEST_NOT_FOUND");
}

#[test]
fn close_and_reopen_lifecycle() {
    let (repo, _, _) = repo_with_feature();
    let pr = create_pr(&repo, json!({"title": "t", "sourceBranch": "feature/one"}));
    let id = pr["id"].as_i64().unwrap();
    // cannot reopen an open PR
    expect_v1_error(repo.post(&format!("/pull-requests/{id}/reopen"), &json!({})).send(), 400, "INVALID_ARGUMENT");

    let v = repo.post(&format!("/pull-requests/{id}/close"), &json!({})).send().ok();
    assert_shape(&v, &pr_shape());
    assert_eq!(v["status"], json!("CLOSED"));
    assert!(v["closedAt"].is_string());
    // closing again is idempotent and keeps closedAt
    let again = repo.post(&format!("/pull-requests/{id}/close"), &json!({})).send().ok();
    assert_eq!(again["status"], json!("CLOSED"));
    assert_eq!(again["closedAt"], v["closedAt"]);
    // a closed PR can be neither updated nor merged
    expect_v1_error(repo.put(&format!("/pull-requests/{id}"), &json!({"title": "x"})).send(), 400, "INVALID_ARGUMENT");
    expect_v1_error(repo.post(&format!("/pull-requests/{id}/merge"), &json!({})).send(), 400, "INVALID_ARGUMENT");

    let v = repo.post(&format!("/pull-requests/{id}/reopen"), &json!({})).send().ok();
    assert_eq!(v["status"], json!("OPEN"));
    assert!(v["closedAt"].is_null());
    // with an open PR in place a duplicate is rejected again
    expect_v1_error(repo.post("/pull-requests", &json!({"title": "dup", "sourceBranch": "feature/one"})).send(), 400, "INVALID_ARGUMENT");
}

#[test]
fn merge_pull_request() {
    let (repo, base, f) = repo_with_feature();
    // make main diverge so a real merge commit is created
    push1(&repo, "main", Some(&base.id), "main2", &[("a.txt", b"1\n2\n3\n"), ("m.txt", b"m\n")]);
    let pr = create_pr(&repo, json!({"title": "t", "sourceBranch": "feature/one"}));
    let id = pr["id"].as_i64().unwrap();

    let a = repo.get(&format!("/pull-requests/{id}/analysis")).send().ok();
    assert_shape(
        &a,
        &obj(vec![
            ("canAutoMerge", T::Bool),
            ("canFastForward", T::Bool),
            ("mergeBase", T::OptStr),
            ("commitsAhead", T::Int),
            ("commitsBehind", T::Int),
            ("conflicts", arr(T::Any)),
            ("filesChangedInSource", T::Int),
            ("filesChangedInTarget", T::Int),
            ("summary", T::Str),
        ]),
    );
    assert_eq!(a["canAutoMerge"], json!(true));
    assert_eq!(a["mergeBase"], json!(base.id));

    let v = repo.post(&format!("/pull-requests/{id}/merge"), &json!({"message": "merge pr", "strategy": "no-ff"})).send().ok();
    assert_shape(&v, &pr_shape());
    assert_eq!(v["status"], json!("MERGED"));
    assert_eq!(v["mergedBy"], json!(repo.owner.email));
    assert!(v["mergedAt"].is_string());
    let merge_id = v["mergeCommitId"].as_str().unwrap().to_string();
    assert_eq!(v["targetHeadCommitId"], json!(merge_id));
    assert_eq!(v["sourceHeadCommitId"], json!(f.id));
    let c = repo.get(&format!("/commits/{merge_id}")).send().ok();
    assert_eq!(c["message"], json!("merge pr"));
    assert_eq!(c["mergeParent"], json!(f.id));
    assert_eq!(repo.v2get("/refs").send().ok()["branches"]["main"], json!(merge_id));

    // terminal state
    expect_v1_error(repo.post(&format!("/pull-requests/{id}/merge"), &json!({})).send(), 400, "INVALID_ARGUMENT");
    expect_v1_error(repo.post(&format!("/pull-requests/{id}/close"), &json!({})).send(), 400, "INVALID_ARGUMENT");
    expect_v1_error(repo.post(&format!("/pull-requests/{id}/reopen"), &json!({})).send(), 400, "INVALID_ARGUMENT");
    let got = repo.get(&format!("/pull-requests/{id}")).send().ok();
    assert_eq!(got["status"], json!("MERGED"));
}

#[test]
fn merge_pull_request_without_body_and_fast_forward() {
    let (repo, _, f) = repo_with_feature();
    let pr = create_pr(&repo, json!({"title": "t", "sourceBranch": "feature/one"}));
    let id = pr["id"].as_i64().unwrap();
    // no request body at all is allowed; default strategy no-ff on a fast-forwardable branch still merges
    let v = req("POST", &repo.api(&format!("/pull-requests/{id}/merge"))).auth(&repo.owner.jwt()).send().ok();
    assert_eq!(v["status"], json!("MERGED"));
    assert!(v["mergeCommitId"].is_string());
    assert_eq!(f.json["branch"], json!("feature/one"));
}

#[test]
fn merge_pull_request_with_conflicts_is_409_and_stays_open() {
    let repo = new_repo();
    let base = push1(&repo, "main", None, "base", &[("a.txt", b"base\n")]);
    repo.post("/branches", &json!({"branchName": "side", "fromBranch": "main"})).send().expect(201);
    push1(&repo, "side", Some(&base.id), "side", &[("a.txt", b"side\n")]);
    push1(&repo, "main", Some(&base.id), "main", &[("a.txt", b"main\n")]);
    let pr = create_pr(&repo, json!({"title": "t", "sourceBranch": "side"}));
    let id = pr["id"].as_i64().unwrap();
    let r = repo.post(&format!("/pull-requests/{id}/merge"), &json!({})).send();
    assert_eq!(r.status, 409, "{}", r.text());
    assert_eq!(r.json()["errorCode"], json!("MERGE_CONFLICT"));
    assert_eq!(repo.get(&format!("/pull-requests/{id}")).send().ok()["status"], json!("OPEN"));
    let a = repo.get(&format!("/pull-requests/{id}/analysis")).send().ok();
    assert_eq!(a["canAutoMerge"], json!(false));
    assert_eq!(a["conflicts"].as_array().unwrap().len(), 1);
    // auto-resolve merges it
    let v = repo.post(&format!("/pull-requests/{id}/merge"), &json!({"autoResolve": true})).send().ok();
    assert_eq!(v["status"], json!("MERGED"));
}

#[test]
fn merge_pull_request_validation_and_permission() {
    let (repo, _, _) = repo_with_feature();
    let pr = create_pr(&repo, json!({"title": "t", "sourceBranch": "feature/one"}));
    let id = pr["id"].as_i64().unwrap();
    expect_v1_error(repo.post(&format!("/pull-requests/{id}/merge"), &json!({"strategy": "bogus"})).send(), 400, "VALIDATION_ERROR");
    let reader = granted_user(&repo, perms_with(true, &[("canMerge", false)]));
    expect_v1_error(
        req("POST", &repo.api(&format!("/pull-requests/{id}/merge"))).auth(&reader.jwt()).json(&json!({})).send(),
        403,
        "PERMISSION_DENIED",
    );
    // reading and creating only need read permission
    req("GET", &repo.api(&format!("/pull-requests/{id}"))).auth(&reader.jwt()).send().expect(200);
}
