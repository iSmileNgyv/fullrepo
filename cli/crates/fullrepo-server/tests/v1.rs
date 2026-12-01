mod common;

use common::*;
use serde_json::{json, Value};

#[tokio::test]
async fn unknown_blob_is_404() {
    run(|http| {
        let repo = http.new_repo();
        let r = repo.get(&format!("/blobs/{}", "b".repeat(64))).send();
        expect_v1_error(r, 404, "NOT_FOUND");
    })
    .await;
}

#[tokio::test]
async fn push_first_and_second_commit() {
    run(|http| {
        let repo = http.new_repo();
        let c1 = make_commit(
            None,
            None,
            "first",
            "main",
            &[("a.txt", b"hello\n"), ("dir/b.txt", b"b\n")],
        );
        let v = v1_push(&repo, "main", None, &c1).ok();
        assert_shape(
            &v,
            &obj(vec![
                ("branch", T::Str),
                ("newHeadCommitId", T::Str),
                ("fastForward", T::Bool),
            ]),
        );
        assert_eq!(
            v,
            json!({"branch": "main", "newHeadCommitId": c1.id, "fastForward": true})
        );

        let c2 = make_commit(
            Some(&c1.id),
            None,
            "second",
            "main",
            &[("a.txt", b"hello\nworld\n")],
        );
        let v = v1_push(&repo, "main", Some(&c1.id), &c2).ok();
        assert_eq!(v["newHeadCommitId"], json!(c2.id));
        assert_eq!(
            repo.get("/refs").send().ok()["branches"]["main"],
            json!(c2.id)
        );
    })
    .await;
}

#[tokio::test]
async fn push_without_base_to_existing_branch_is_non_fast_forward() {
    run(|http| {
        let repo = http.new_repo();
        push1(&repo, "main", None, "first", &[("a.txt", b"a")]);
        let other = make_commit(None, None, "other root", "main", &[("a.txt", b"different")]);
        let v = expect_v1_error(
            v1_push(&repo, "main", None, &other),
            409,
            "NON_FAST_FORWARD",
        );
        assert!(v["message"].as_str().unwrap().contains("main"), "{v}");
        // the head did not move
        let head = repo.get("/refs").send().ok()["branches"]["main"].clone();
        assert_ne!(head, json!(other.id));
    })
    .await;
}

#[tokio::test]
async fn push_with_stale_base_is_non_fast_forward() {
    run(|http| {
        let repo = http.new_repo();
        let c1 = push1(&repo, "main", None, "c1", &[("a.txt", b"1")]);
        let c2 = push1(&repo, "main", Some(&c1.id), "c2", &[("a.txt", b"2")]);
        let c3 = make_commit(Some(&c1.id), None, "c3", "main", &[("a.txt", b"3")]);
        expect_v1_error(
            v1_push(&repo, "main", Some(&c1.id), &c3),
            409,
            "NON_FAST_FORWARD",
        );
        assert_eq!(
            repo.get("/refs").send().ok()["branches"]["main"],
            json!(c2.id)
        );
    })
    .await;
}

#[tokio::test]
async fn push_stores_merge_parent_under_both_names() {
    run(|http| {
    let repo = http.new_repo();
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
    http.req("POST", &repo.api("/push"))
        .auth(&repo.auth())
        .json(&json!({"branch": "alias-branch", "baseCommitId": null, "newCommit": commit, "blobs": blobs}))
        .send()
        .expect(200);
    let got = repo.get(&format!("/commits/{}", alias.id)).send().ok();
    assert_eq!(got["mergeParent"], json!(side.id));
    }).await;
}

#[tokio::test]
async fn push_rejects_unsafe_paths_with_400() {
    run(|http| {
        let repo = http.new_repo();
        for (i, bad) in [
            "../evil",
            "a/../../evil",
            "/abs",
            ".fullrepo/HEAD",
            "x/.git/config",
            "a\\b",
            "a//b",
            "a/",
            "./a",
            "C:/x",
            "",
        ]
        .iter()
        .enumerate()
        {
            let cm = make_commit(None, None, "evil", "bad-paths", &[(bad, b"payload")]);
            let r = v1_push(&repo, &format!("bad-paths-{i}"), None, &cm);
            let v = expect_v1_error(r, 400, "INVALID_ARGUMENT");
            assert!(
                v["message"].as_str().unwrap().contains("Invalid path"),
                "{bad:?}: {v}"
            );
        }
        // nothing was stored
        assert_eq!(repo.get("/refs").send().ok()["branches"], json!({}));
    })
    .await;
}

#[tokio::test]
async fn blob_download() {
    run(|http| {
        let repo = http.new_repo();
        let content: Vec<u8> = (0..=255u8).collect();
        push1(&repo, "main", None, "c1", &[("bin.dat", &content)]);
        let r = repo
            .get(&format!("/blobs/{}", sha256_hex(&content)))
            .send()
            .expect(200);
        assert_eq!(r.body, content);
        assert_eq!(r.header("content-type"), Some("application/octet-stream"));
        assert_eq!(r.header("content-length"), Some("256"));
    })
    .await;
}

#[tokio::test]
async fn push_rejects_blob_whose_content_does_not_match_its_hash() {
    run(|http| {
        let repo = http.new_repo();
        let mut commit = make_commit(None, None, "mismatch", "main", &[("a.txt", b"expected")]);
        let hash = sha256_hex(b"expected");
        commit.blobs.insert(hash.clone(), b"actual".to_vec());
        v1_push(&repo, "main", None, &commit).expect(400);
        assert_eq!(repo.get("/refs").send().ok()["branches"], json!({}));
        expect_v1_error(repo.get(&format!("/blobs/{hash}")).send(), 404, "NOT_FOUND");
    })
    .await;
}

#[tokio::test]
async fn concurrent_save_of_the_same_blob_is_safe() {
    run(|http| {
        let repo = http.new_repo();
        let work = std::thread::scope(|scope| {
            let jobs: Vec<_> = ["main", "topic"]
                .into_iter()
                .map(|branch| {
                    let repo = &repo;
                    scope.spawn(move || push1(repo, branch, None, branch, &[("a.txt", b"shared")]))
                })
                .collect();
            jobs.into_iter()
                .map(|job| job.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert_eq!(
            repo.get("/refs").send().ok()["branches"],
            json!({"main":work[0].id,"topic":work[1].id})
        );
        let hash = sha256_hex(b"shared");
        assert_eq!(
            repo.get(&format!("/blobs/{hash}")).send().expect(200).body,
            b"shared"
        );
    })
    .await;
}

#[tokio::test]
async fn unknown_release_is_404() {
    run(|http| {
        let repo = http.new_repo();
        expect_v1_error(repo.get("/releases/9.9.9").send(), 404, "RELEASE_NOT_FOUND");
    })
    .await;
}

#[tokio::test]
async fn head_is_read_under_lock_on_every_push() {
    use std::time::Duration;
    let server = Server::start().await;
    let repo = v1_client::Client::setup(&server, "locked-head").await;
    let snapshot = |id, parent: Option<&str>| {
        json!({
            "branch":"main","baseCommitId":parent,"newCommit":{"id":id,"parent":parent,"files":{}}
        })
    };
    assert_eq!(
        repo.send(false, "POST", "/push", Some(snapshot("initial", None)))
            .await
            .0,
        200
    );
    for (parent, moved) in [
        ("initial", "concurrent-1"),
        ("concurrent-1", "concurrent-2"),
    ] {
        let mut tx = server.state.pool.begin().await.unwrap();
        sqlx::query("UPDATE fullrepo_branch_heads SET head_commit_id=$2 WHERE repository_id=$1 AND branch='main'")
            .bind(repo.id).bind(moved).execute(&mut *tx).await.unwrap();
        let client = repo.clone();
        let input = snapshot("pending", Some(parent));
        let mut pushing =
            tokio::spawn(async move { client.send(false, "POST", "/push", Some(input)).await });
        let blocked = tokio::time::timeout(Duration::from_millis(200), &mut pushing)
            .await
            .is_err();
        tx.commit().await.unwrap();
        assert!(blocked, "push must wait for the locked head");
        let (status, body) = pushing.await.unwrap();
        assert_eq!(status, 409, "{body}");
        assert_eq!(body["errorCode"], "NON_FAST_FORWARD");
        assert_eq!(
            repo.send(false, "GET", "/refs", None).await.1["branches"]["main"],
            moved
        );
    }
    server.close().await;
}
