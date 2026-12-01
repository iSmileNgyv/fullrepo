mod common;

use common::*;
use serde_json::{json, Value};

fn repo_with_feature(http: Http) -> (Repo, Cm, Cm) {
    let repo = http.new_repo();
    let base = push1(&repo, "main", None, "base", &[("a.txt", b"1\n2\n3\n")]);
    repo.post(
        "/branches",
        &json!({"branchName": "feature/one", "fromBranch": "main"}),
    )
    .send()
    .expect(201);
    let f = push1(
        &repo,
        "feature/one",
        Some(&base.id),
        "f1",
        &[("a.txt", b"1\n2\n3\n"), ("f.txt", b"f\n")],
    );
    (repo, base, f)
}

fn create_pr(repo: &Repo, body: Value) -> Value {
    repo.post("/pull-requests", &body).send().expect(201).json()
}

#[tokio::test]
async fn merge_pull_request_with_conflicts_is_409_and_stays_open() {
    run(|http| {
        let repo = http.new_repo();
        let base = push1(&repo, "main", None, "base", &[("a.txt", b"base\n")]);
        repo.post(
            "/branches",
            &json!({"branchName": "side", "fromBranch": "main"}),
        )
        .send()
        .expect(201);
        push1(
            &repo,
            "side",
            Some(&base.id),
            "side",
            &[("a.txt", b"side\n")],
        );
        push1(
            &repo,
            "main",
            Some(&base.id),
            "main",
            &[("a.txt", b"main\n")],
        );
        let pr = create_pr(&repo, json!({"title": "t", "sourceBranch": "side"}));
        let id = pr["id"].as_i64().unwrap();
        let r = repo
            .post(&format!("/pull-requests/{id}/merge"), &json!({}))
            .send();
        assert_eq!(r.status, 409, "{}", r.text());
        assert_eq!(r.json()["errorCode"], json!("MERGE_CONFLICT"));
        assert_eq!(
            repo.get(&format!("/pull-requests/{id}")).send().ok()["status"],
            json!("OPEN")
        );
        let a = repo
            .get(&format!("/pull-requests/{id}/analysis"))
            .send()
            .ok();
        assert_eq!(a["canAutoMerge"], json!(false));
        assert_eq!(a["conflicts"].as_array().unwrap().len(), 1);
        // auto-resolve merges it
        let v = repo
            .post(
                &format!("/pull-requests/{id}/merge"),
                &json!({"autoResolve": true}),
            )
            .send()
            .ok();
        assert_eq!(v["status"], json!("MERGED"));
    })
    .await;
}

#[tokio::test]
async fn merge_pull_request() {
    run(|http| {
        let (repo, base, f) = repo_with_feature(http);
        // make main diverge so a real merge commit is created
        push1(
            &repo,
            "main",
            Some(&base.id),
            "main2",
            &[("a.txt", b"1\n2\n3\n"), ("m.txt", b"m\n")],
        );
        let pr = create_pr(&repo, json!({"title": "t", "sourceBranch": "feature/one"}));
        let id = pr["id"].as_i64().unwrap();

        let a = repo
            .get(&format!("/pull-requests/{id}/analysis"))
            .send()
            .ok();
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

        let v = repo
            .post(
                &format!("/pull-requests/{id}/merge"),
                &json!({"message": "merge pr", "strategy": "no-ff"}),
            )
            .send()
            .ok();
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
        assert_eq!(
            repo.v2get("/refs").send().ok()["branches"]["main"],
            json!(merge_id)
        );

        // terminal state
        expect_v1_error(
            repo.post(&format!("/pull-requests/{id}/merge"), &json!({}))
                .send(),
            400,
            "INVALID_ARGUMENT",
        );
        expect_v1_error(
            repo.post(&format!("/pull-requests/{id}/close"), &json!({}))
                .send(),
            400,
            "INVALID_ARGUMENT",
        );
        expect_v1_error(
            repo.post(&format!("/pull-requests/{id}/reopen"), &json!({}))
                .send(),
            400,
            "INVALID_ARGUMENT",
        );
        let got = repo.get(&format!("/pull-requests/{id}")).send().ok();
        assert_eq!(got["status"], json!("MERGED"));
    })
    .await;
}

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
