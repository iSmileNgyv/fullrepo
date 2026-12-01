//! API surface used by AI Hub: branch from any ref, server-side atomic commits with optimistic
//! concurrency, rebase/merge strategies and dry-run merges.
mod common;

use common::*;
use serde_json::{json, Value};

fn head(repo: &Repo, branch: &str) -> String {
    repo.get(&format!("/branches/{branch}")).send().ok()["headCommitId"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn commit(repo: &Repo, branch: &str, parent: Option<&str>, changes: Value) -> Resp {
    repo.post(
        "/commits",
        &json!({"branch": branch, "expectedParentCommit": parent, "message": "m",
            "author": "ai-hub", "changes": changes}),
    )
    .send()
}

/// Like `expect_v1_error` but tolerates the extra keys these endpoints add to the error body.
fn err(r: Resp, status: u16, code: &str) -> Value {
    assert_eq!(r.status, status, "status; body {}", r.text());
    let v = r.json();
    assert_eq!(v["success"], json!(false));
    assert_eq!(v["errorCode"], json!(code), "errorCode; body {v}");
    assert!(v["message"].is_string() && v["path"].is_string() && v["timestamp"].is_string());
    v
}

fn upsert(path: &str, content: &[u8]) -> Value {
    json!({"path": path, "action": "upsert", "content": b64(content)})
}

fn content(repo: &Repo, path: &str, reference: &str) -> Vec<u8> {
    repo.get(&format!("/content/{path}"))
        .query("ref", reference)
        .send()
        .expect(200)
        .body
}

fn files(repo: &Repo, reference: &str) -> Vec<String> {
    let c = repo.get(&format!("/commits/{reference}")).send().ok();
    c["files"].as_object().unwrap().keys().cloned().collect()
}

#[tokio::test]
async fn create_branch_from_any_ref() {
    run(|http| {
        let repo = http.new_repo();
        let base = push1(&repo, "main", None, "base", &[("a.txt", b"1\n")]);
        let v = repo
            .post("/branches", &json!({"name": "from-main", "from": "main"}))
            .send()
            .expect(201)
            .json();
        assert_eq!(v["branch"]["branchName"], json!("from-main"));
        assert_eq!(v["branch"]["headCommitId"], json!(base.id));
        let second = push1(&repo, "main", Some(&base.id), "two", &[("a.txt", b"2\n")]);
        // by commit id, pointing at an older commit
        let v = repo
            .post("/branches", &json!({"name": "old", "from": base.id}))
            .send()
            .expect(201)
            .json();
        assert_eq!(v["branch"]["headCommitId"], json!(base.id));
        assert_eq!(head(&repo, "main"), second.id);
        // the `fromBranch` request shape still works
        repo.post(
            "/branches",
            &json!({"branchName": "from-branch", "fromBranch": "main"}),
        )
        .send()
        .expect(201);
        err(
            repo.post("/branches", &json!({"name": "old", "from": "main"}))
                .send(),
            409,
            "BRANCH_ALREADY_EXISTS",
        );
        err(
            repo.post("/branches", &json!({"name": "x", "from": "nope"}))
                .send(),
            404,
            "REF_NOT_FOUND",
        );
    })
    .await;
}

#[tokio::test]
async fn atomic_commit_with_optimistic_concurrency() {
    run(|http| {
        let repo = http.new_repo();
        let base = push1(
            &repo,
            "main",
            None,
            "base",
            &[("a.txt", b"a\n"), ("b.txt", b"b\n")],
        );
        repo.post("/branches", &json!({"name": "task/1", "from": "main"}))
            .send()
            .expect(201);
        let r = commit(
            &repo,
            "task/1",
            Some(&base.id),
            json!([upsert("a.txt", b"A\n"), upsert("dir/new.bin", &[0, 255, 1]),
                {"path": "b.txt", "action": "delete"}]),
        )
        .expect(201)
        .json();
        let id = r["id"].as_str().unwrap().to_owned();
        assert_eq!(r["parent"], json!(base.id));
        assert_eq!(r["authorUid"], json!("ai-hub"));
        assert_eq!(r["fileCount"], json!(2));
        assert_eq!(head(&repo, "task/1"), id);
        assert_eq!(content(&repo, "a.txt", "task/1"), b"A\n");
        assert_eq!(content(&repo, "dir/new.bin", &id), vec![0, 255, 1]);
        assert_eq!(files(&repo, &id), vec!["a.txt", "dir/new.bin"]);
        // main is untouched
        assert_eq!(head(&repo, "main"), base.id);

        // stale parent: 409 with the current head, nothing written
        let e = err(
            commit(
                &repo,
                "task/1",
                Some(&base.id),
                json!([upsert("z.txt", b"z")]),
            ),
            409,
            "BRANCH_HEAD_MISMATCH",
        );
        assert_eq!(e["currentHead"], json!(id));
        assert_eq!(head(&repo, "task/1"), id);
        repo.get("/content/z.txt")
            .query("ref", "task/1")
            .send()
            .expect(404);

        // a failing change anywhere in the batch writes nothing
        err(
            commit(
                &repo,
                "task/1",
                Some(&id),
                json!([upsert("ok.txt", b"ok"), {"path": "ghost.txt", "action": "delete"}]),
            ),
            400,
            "INVALID_ARGUMENT",
        );
        assert_eq!(head(&repo, "task/1"), id);

        // validation
        for (changes, code) in [
            (json!([]), "VALIDATION_ERROR"),
            (
                json!([{"path": "a", "action": "rename"}]),
                "VALIDATION_ERROR",
            ),
            (
                json!([{"path": "a", "action": "upsert"}]),
                "VALIDATION_ERROR",
            ),
            (
                json!([{"path": "a", "action": "upsert", "content": "!!"}]),
                "VALIDATION_ERROR",
            ),
            (
                json!([{"path": "../x", "action": "delete"}]),
                "INVALID_ARGUMENT",
            ),
            (
                json!([upsert("d", b"1"), upsert("d", b"2")]),
                "INVALID_ARGUMENT",
            ),
            (json!([upsert("a.txt", b"A\n")]), "INVALID_ARGUMENT"), // no net change
        ] {
            err(commit(&repo, "task/1", Some(&id), changes), 400, code);
        }
        err(
            commit(&repo, "ghost", None, json!([upsert("a", b"1")])),
            404,
            "BRANCH_NOT_FOUND",
        );
        err(
            repo.post(
                "/commits",
                &json!({"branch": "task/1", "changes": [upsert("a", b"1")]}),
            )
            .send(),
            400,
            "VALIDATION_ERROR",
        );
        // snake_case aliases are accepted
        repo.post(
            "/commits",
            &json!({"branch": "task/1", "expected_parent_commit": id, "message": "snake",
                "changes": [upsert("s.txt", b"s")]}),
        )
        .send()
        .expect(201);
    })
    .await;
}

#[tokio::test]
async fn commit_requires_push_permission() {
    run(|http| {
        let repo = http.new_repo();
        let base = push1(&repo, "main", None, "base", &[("a.txt", b"a")]);
        let reader = granted_user(&repo, perms_with(false, &[("canRead", true)]));
        let r = repo
            .http
            .req("POST", &repo.api("/commits"))
            .auth(&reader.jwt())
            .json(
                &json!({"branch": "main", "expectedParentCommit": base.id, "message": "m",
                "changes": [upsert("x", b"x")]}),
            )
            .send();
        err(r, 403, "PERMISSION_DENIED");
        assert_eq!(head(&repo, "main"), base.id);
    })
    .await;
}

/// main and feature diverge on different files.
fn diverged(http: Http) -> (Repo, Cm) {
    let repo = http.new_repo();
    let base = push1(&repo, "main", None, "base", &[("a.txt", b"1\n2\n3\n")]);
    repo.post("/branches", &json!({"name": "feature", "from": "main"}))
        .send()
        .expect(201);
    let f1 = commit(
        &repo,
        "feature",
        Some(&base.id),
        json!([upsert("f1.txt", b"1")]),
    )
    .expect(201)
    .json();
    commit(
        &repo,
        "feature",
        f1["id"].as_str(),
        json!([upsert("f2.txt", b"2")]),
    )
    .expect(201);
    commit(
        &repo,
        "main",
        Some(&base.id),
        json!([upsert("m.txt", b"m")]),
    )
    .expect(201);
    (repo, base)
}

#[tokio::test]
async fn rebase_merge_replays_commits_linearly() {
    run(|http| {
        let (repo, base) = diverged(http);
        let feature = head(&repo, "feature");
        let main_before = head(&repo, "main");
        let v = repo
            .post(
                "/branches/merge",
                &json!({"sourceBranch": "feature", "targetBranch": "main", "strategy": "rebase"}),
            )
            .send()
            .ok();
        assert_eq!(v["message"], json!("Rebase merge completed successfully"));
        let new_head = v["branch"]["headCommitId"].as_str().unwrap().to_owned();
        assert_ne!(new_head, feature);
        assert_eq!(
            files(&repo, &new_head),
            vec!["a.txt", "f1.txt", "f2.txt", "m.txt"]
        );
        // linear: two new commits on top of the old main head, no merge parents
        let tip = repo.get(&format!("/commits/{new_head}")).send().ok();
        assert!(tip["mergeParent"].is_null());
        let mid = tip["parent"].as_str().unwrap();
        let mid = repo.get(&format!("/commits/{mid}")).send().ok();
        assert_eq!(mid["parent"], json!(main_before));
        assert_eq!(mid["message"], json!("m"));
        // the source branch is untouched
        assert_eq!(head(&repo, "feature"), feature);
        let _ = base;
        // second time: nothing left to replay
        let v = repo
            .post(
                "/branches/merge",
                &json!({"sourceBranch": "feature", "targetBranch": "main", "strategy": "rebase"}),
            )
            .send()
            .ok();
        assert_eq!(
            v["details"],
            json!(format!("Replayed 0 commit(s) onto {new_head}"))
        );
        assert_eq!(head(&repo, "main"), new_head, "replaying again is a no-op");
    })
    .await;
}

#[tokio::test]
async fn rebase_fast_forwards_when_possible() {
    run(|http| {
        let repo = http.new_repo();
        let base = push1(&repo, "main", None, "base", &[("a.txt", b"a")]);
        repo.post("/branches", &json!({"name": "f", "from": "main"}))
            .send()
            .expect(201);
        let c = commit(&repo, "f", Some(&base.id), json!([upsert("n", b"n")]))
            .expect(201)
            .json();
        let v = repo
            .post(
                "/branches/merge",
                &json!({"sourceBranch": "f", "targetBranch": "main", "strategy": "rebase"}),
            )
            .send()
            .ok();
        assert_eq!(v["branch"]["headCommitId"], c["id"]);
    })
    .await;
}

#[tokio::test]
async fn rebase_conflict_is_409_and_leaves_everything_untouched() {
    run(|http| {
        let repo = http.new_repo();
        let base = push1(
            &repo,
            "main",
            None,
            "base",
            &[("a.txt", b"base\n"), ("ok.txt", b"1")],
        );
        repo.post("/branches", &json!({"name": "side", "from": "main"}))
            .send()
            .expect(201);
        let s1 = commit(
            &repo,
            "side",
            Some(&base.id),
            json!([upsert("ok.txt", b"2")]),
        )
        .expect(201)
        .json();
        commit(
            &repo,
            "side",
            s1["id"].as_str(),
            json!([upsert("a.txt", b"side\n")]),
        )
        .expect(201);
        commit(
            &repo,
            "main",
            Some(&base.id),
            json!([upsert("a.txt", b"main\n")]),
        )
        .expect(201);
        let (main, side) = (head(&repo, "main"), head(&repo, "side"));
        let before = repo.get("/commits").send().ok().to_string();

        let r = repo
            .post(
                "/branches/merge",
                &json!({"sourceBranch": "side", "targetBranch": "main", "strategy": "rebase"}),
            )
            .send();
        let v = err(r, 409, "MERGE_CONFLICT");
        assert_eq!(v["conflicts"][0]["filePath"], json!("a.txt"));
        assert_eq!(
            v["conflicts"][0]["conflictType"],
            json!("MODIFIED_MODIFIED")
        );
        assert_eq!(head(&repo, "main"), main, "target did not advance");
        assert_eq!(head(&repo, "side"), side);
        assert_eq!(
            repo.get("/commits").send().ok().to_string(),
            before,
            "no commit was left behind"
        );
        assert_eq!(
            content(&repo, "ok.txt", "main"),
            b"1",
            "partial replay was rolled back"
        );
    })
    .await;
}

#[tokio::test]
async fn dry_run_reports_mergeability_without_writing() {
    run(|http| {
        let (repo, _) = diverged(http);
        let (main, feature) = (head(&repo, "main"), head(&repo, "feature"));
        for strategy in ["merge", "rebase", "no-ff"] {
            let v = repo
                .post(
                    "/branches/merge",
                    &json!({"sourceBranch": "feature", "targetBranch": "main",
                        "strategy": strategy, "dryRun": true}),
                )
                .send()
                .ok();
            assert_eq!(v["dryRun"], json!(true));
            assert_eq!(v["mergeable"], json!(true), "{strategy}");
            assert_eq!(head(&repo, "main"), main);
        }
        // conflicting pair
        repo.post("/branches", &json!({"name": "c1", "from": "main"})).send().expect(201);
        repo.post("/branches", &json!({"name": "c2", "from": "main"})).send().expect(201);
        commit(&repo, "c1", Some(&main), json!([upsert("m.txt", b"one")])).expect(201);
        commit(&repo, "c2", Some(&main), json!([upsert("m.txt", b"two")])).expect(201);
        let v = repo
            .post(
                "/branches/merge",
                &json!({"sourceBranch": "c1", "targetBranch": "c2", "strategy": "merge", "dryRun": true}),
            )
            .send()
            .ok();
        assert_eq!(v["mergeable"], json!(false));
        assert_eq!(v["conflicts"][0]["filePath"], json!("m.txt"));
        let _ = feature;
    })
    .await;
}

#[tokio::test]
async fn pull_request_merge_with_rebase_and_dry_run() {
    run(|http| {
        let (repo, _) = diverged(http);
        let pr = repo
            .post(
                "/pull-requests",
                &json!({"title": "t", "sourceBranch": "feature"}),
            )
            .send()
            .expect(201)
            .json();
        let id = pr["id"].as_i64().unwrap();
        err(
            repo.post(
                &format!("/pull-requests/{id}/merge"),
                &json!({"strategy": "bogus"}),
            )
            .send(),
            400,
            "VALIDATION_ERROR",
        );
        let dry = repo
            .post(
                &format!("/pull-requests/{id}/merge"),
                &json!({"strategy": "rebase", "dryRun": true}),
            )
            .send()
            .ok();
        assert_eq!(dry["mergeable"], json!(true));
        assert_eq!(
            repo.get(&format!("/pull-requests/{id}")).send().ok()["status"],
            json!("OPEN")
        );
        let main = head(&repo, "main");
        let v = repo
            .post(
                &format!("/pull-requests/{id}/merge"),
                &json!({"strategy": "rebase"}),
            )
            .send()
            .ok();
        assert_eq!(v["status"], json!("MERGED"));
        assert_ne!(head(&repo, "main"), main);
        assert_eq!(v["mergeCommitId"], json!(head(&repo, "main")));
    })
    .await;
}
