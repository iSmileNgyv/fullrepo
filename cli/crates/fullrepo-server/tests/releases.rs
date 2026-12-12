mod common;

use common::*;
use serde_json::{json, Value};

#[tokio::test]
async fn duplicate_release_version_is_409() {
    run(|http| {
        let repo = http.new_repo();
        push1(&repo, "main", None, "c", &[("a.txt", b"a")]);
        repo.put("/settings", &json!({"releaseEnabled": true}))
            .send()
            .expect(200);
        let r = http
            .req("POST", &repo.api("/releases"))
            .auth(&repo.owner.jwt())
            .json(&json!({"version": "1.0.0"}))
            .send();
        r.expect(201);
        let r = http
            .req("POST", &repo.api("/releases"))
            .auth(&repo.owner.jwt())
            .json(&json!({"version": "1.0.0"}))
            .send();
        expect_error(r, 409, "release_already_exists");
    })
    .await;
}

#[tokio::test]
async fn release_endpoints_enforce_repository_permissions() {
    run(|http| {
        let repo = http.new_repo();
        push1(&repo, "main", None, "c", &[("a.txt", b"a")]);
        repo.put("/settings", &json!({"releaseEnabled": true}))
            .send()
            .expect(200);
        repo.post("/releases", &json!({"version": "1.0.0"}))
            .send()
            .expect(201);
        let stranger = http.new_user();
        let reader = granted_user(&repo, perms_with(false, &[("canRead", true)]));
        let writer = granted_user(&repo, perms_with(false, &[("canPush", true)]));
        for suffix in [
            "/releases",
            "/releases/latest",
            "/releases/1.0.0",
            "/releases/recommend",
        ] {
            expect_error(
                repo.get(suffix).auth(&stranger.jwt()).send(),
                403,
                "permission_denied",
            );
            expect_error(
                repo.get(suffix).auth(&writer.jwt()).send(),
                403,
                "permission_denied",
            );
            repo.get(suffix).auth(&reader.jwt()).send().expect(200);
        }
        for user in [&stranger, &reader] {
            expect_error(
                repo.post("/releases", &json!({})).auth(&user.jwt()).send(),
                403,
                "permission_denied",
            );
        }
        let pat = http.new_pat(&writer, "restricted");
        expect_error(
            repo.post("/releases", &json!({}))
                .auth(&basic(&writer, &pat))
                .send(),
            403,
            "permission_denied",
        );
        let created = repo
            .post("/releases", &json!({"version":"1.0.1"}))
            .auth(&writer.jwt())
            .send()
            .expect(201)
            .json();
        assert_eq!(created["createdBy"], writer.email);
    })
    .await;
}

#[tokio::test]
async fn release_endpoints_on_unknown_repository_are_404() {
    run(|http| {
        let u = http.new_user();
        let key = format!("nope-{}", uniq());
        for tail in ["", "/latest", "/1.0.0", "/recommend"] {
            let r = http
                .req("GET", &format!("/api/repositories/{key}/releases{tail}"))
                .auth(&u.jwt())
                .send();
            assert_eq!(r.status, 404, "{tail}: {}", r.text());
        }
    })
    .await;
}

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
        (
            "tasks",
            arr(obj(vec![
                ("jiraIssueKey", T::Str),
                ("jiraIssueType", T::Str),
                ("versionType", T::Str),
            ])),
        ),
    ])
}

fn release_repo(http: Http) -> (Repo, Cm) {
    let repo = http.new_repo();
    let c = push1(&repo, "main", None, "c1", &[("a.txt", b"1")]);
    repo.put("/settings", &json!({"releaseEnabled": true}))
        .send()
        .expect(200);
    (repo, c)
}

fn rel(repo: &Repo, method: &str, tail: &str) -> Req {
    repo.http
        .req(method, &repo.api(&format!("/releases{tail}")))
        .auth(&repo.owner.jwt())
}

fn create_release(repo: &Repo, body: Value) -> Value {
    rel(repo, "POST", "").json(&body).send().expect(201).json()
}

#[tokio::test]
async fn create_release_with_explicit_version_and_tasks() {
    run(|http| {
        let (repo, c) = release_repo(http);
        let v = create_release(
            &repo,
            json!({"version": "1.0.0", "message": "first", "jiraIssueKeys": ["PROJ-1", "PROJ-2"]}),
        );
        assert_shape(&v, &release_shape());
        assert_eq!(v["version"], json!("1.0.0"));
        assert_eq!(v["message"], json!("first"));
        assert_eq!(
            v["snapshotCommitId"],
            json!(c.id),
            "the release snapshots the default branch head"
        );
        assert_eq!(v["createdBy"], json!(repo.owner.email));
        assert!(v["versionType"].is_null());
        let tasks = v["tasks"].as_array().unwrap();
        assert_eq!(tasks.len(), 2);
        assert_eq!(
            tasks[0],
            json!({"jiraIssueKey": "PROJ-1", "jiraIssueType": "Story", "versionType": "MINOR"})
        );
    })
    .await;
}
