//! Regression tests for fixed server bugs (framework errors answered with 500, missing release authorisation,
//! broken file history, ...).
mod common;
use common::*;
use serde_json::json;

#[test]
fn unknown_blob_is_404() {
    let repo = new_repo();
    let r = repo.get(&format!("/blobs/{}", "b".repeat(64))).send();
    assert_eq!(r.status, 404, "{}", r.text());
}

#[test]
fn missing_required_query_parameter_is_400() {
    let repo = new_repo();
    push1(&repo, "main", None, "c", &[("a.txt", b"a")]);
    assert_eq!(repo.get("/branches/merge/analyze").send().status, 400);
    assert_eq!(repo.get("/compare").send().status, 400);
    assert_eq!(repo.get("/history").send().status, 400);
    assert_eq!(repo.get("/blame").send().status, 400);
}

#[test]
fn malformed_json_is_400_in_v1() {
    let repo = new_repo();
    let r = req("POST", "/api/auth/register").fresh_ip().raw(b"{nope".to_vec(), "application/json").send();
    assert_eq!(r.status, 400, "{}", r.text());
    let r = req("POST", &repo.api("/push")).auth(&repo.auth()).raw(b"{nope".to_vec(), "application/json").send();
    assert_eq!(r.status, 400);
    let r = req("POST", &repo.api("/push")).auth(&repo.auth()).send();
    assert_eq!(r.status, 400);
    let r = req("POST", "/api/auth/refresh").fresh_ip().json(&json!({})).send();
    assert_eq!(r.status, 400, "refresh without a token");
    let r = repo.post("/objects/batch", &json!({})).send();
    assert_eq!(r.status, 400, "batch without hashes");
}

#[test]
fn framework_level_errors_have_their_own_status() {
    let repo = new_repo();
    assert_eq!(req("PATCH", &repo.api("/info")).auth(&repo.owner.jwt()).send().status, 405);
    assert_eq!(req("POST", "/api/repositories").auth(&repo.owner.jwt()).raw(b"x".to_vec(), "text/plain").send().status, 415);
    assert_eq!(req("GET", "/api/definitely/not/a/route").auth(&repo.owner.jwt()).send().status, 404);
}

#[test]
fn duplicate_repository_name_is_409() {
    let u = new_user();
    let name = format!("dup{}", uniq());
    create_repo_resp(&u, &json!({"name": name, "versioningMode": "project"})).expect(201);
    let r = create_repo_resp(&u, &json!({"name": name, "versioningMode": "project"}));
    assert_eq!(r.status, 409, "{}", r.text());
    let r = create_repo_resp(&new_user(), &json!({"name": name.to_uppercase(), "versioningMode": "project"}));
    assert_eq!(r.status, 409, "the slug is case-folded, so this is the same repository: {}", r.text());
}

#[test]
fn duplicate_release_version_is_409() {
    let repo = new_repo();
    push1(&repo, "main", None, "c", &[("a.txt", b"a")]);
    repo.put("/settings", &json!({"releaseEnabled": true})).send().expect(200);
    let r = req("POST", &repo.api("/releases")).auth(&repo.owner.jwt()).json(&json!({"version": "1.0.0"})).send();
    r.expect(200);
    let r = req("POST", &repo.api("/releases")).auth(&repo.owner.jwt()).json(&json!({"version": "1.0.0"})).send();
    assert_eq!(r.status, 409, "{}", r.text());
}

#[test]
fn release_endpoints_enforce_repository_permissions() {
    let repo = new_repo();
    push1(&repo, "main", None, "c", &[("a.txt", b"a")]);
    repo.put("/settings", &json!({"releaseEnabled": true})).send().expect(200);
    let stranger = new_user();
    assert_eq!(req("GET", &repo.api("/releases")).auth(&stranger.jwt()).send().status, 403);
    assert_eq!(req("GET", &repo.api("/releases/latest")).auth(&stranger.jwt()).send().status, 403);
    assert_eq!(req("POST", &repo.api("/releases")).auth(&stranger.jwt()).json(&json!({})).send().status, 403);
    let reader = granted_user(&repo, perms_with(false, &[("canRead", true)]));
    assert_eq!(req("POST", &repo.api("/releases")).auth(&reader.jwt()).json(&json!({})).send().status, 403, "creating needs write rights");
}

#[test]
fn release_endpoints_on_unknown_repository_are_404() {
    let u = new_user();
    let key = format!("nope-{}", uniq());
    for tail in ["", "/latest", "/1.0.0", "/recommend"] {
        let r = req("GET", &format!("/api/repositories/{key}/releases{tail}")).auth(&u.jwt()).send();
        assert_eq!(r.status, 404, "{tail}: {}", r.text());
    }
}

#[test]
fn file_history_lists_exactly_the_commits_that_touched_the_file() {
    let repo = new_repo();
    let c1 = push1(&repo, "main", None, "c1", &[("a.txt", b"1\n"), ("b.txt", b"b\n")]);
    let c2 = push1(&repo, "main", Some(&c1.id), "c2", &[("a.txt", b"2\n"), ("b.txt", b"b\n")]);
    let c3 = push1(&repo, "main", Some(&c2.id), "c3", &[("a.txt", b"2\n"), ("b.txt", b"b\n"), ("c.txt", b"c\n")]);
    let v = repo.get("/history/b.txt").send().ok();
    let ids: Vec<&str> = v["commits"].as_array().unwrap().iter().map(|c| c["commitId"].as_str().unwrap()).collect();
    assert_eq!(ids, vec![c1.id.as_str()], "b.txt is only touched by c1");
    assert_eq!(v["commits"][0]["changeType"], json!("ADDED"));
    let v = repo.get("/history/a.txt").send().ok();
    let types: Vec<(&str, &str)> =
        v["commits"].as_array().unwrap().iter().map(|c| (c["commitId"].as_str().unwrap(), c["changeType"].as_str().unwrap())).collect();
    assert_eq!(types, vec![(c2.id.as_str(), "MODIFIED"), (c1.id.as_str(), "ADDED")]);
    let v = repo.get("/history/c.txt").send().ok();
    assert_eq!(v["commits"][0]["commitId"], json!(c3.id));
    assert_eq!(v["commits"][0]["changeType"], json!("ADDED"));
}

#[test]
fn added_file_line_count_is_the_number_of_lines() {
    let repo = new_repo();
    let c1 = push1(&repo, "main", None, "c1", &[("two.txt", b"a\nb\n")]);
    let v = repo.get(&format!("/commits/{}/diff", c1.id)).send().ok();
    assert_eq!(v["files"][0]["linesAdded"], json!(2));
    assert_eq!(v["stats"]["totalLinesAdded"], json!(2));
    let b = repo.get("/blame/two.txt").send().ok();
    assert_eq!(b["totalLines"], json!(2), "blame of a two-line file");
}

#[test]
fn malicious_query_is_403_security_violation() {
    let repo = new_repo();
    push1(&repo, "main", None, "c", &[("a.txt", b"a")]);
    let r = repo.get("/history").query("path", "a' or 1=1 --").send();
    assert_eq!(r.status, 403, "{}", r.text());
    assert_eq!(r.json()["errorCode"], json!("SECURITY_VIOLATION"));
}

#[test]
fn basic_auth_failure_reports_the_request_path() {
    let u = new_user();
    let r = req("GET", "/api/auth/self").basic(&u.email, "fr_wrong").send();
    assert_eq!(r.status, 401);
    assert_eq!(r.json()["path"], json!("/api/auth/self"));
}
