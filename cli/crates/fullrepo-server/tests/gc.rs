#[path = "common/mod.rs"]
mod common;

use common::{v1_client::Client, Server};
use fullrepo_core::ObjectId;
use serde_json::json;

async fn age(server: &Server, repo: &Client) -> chrono::NaiveDateTime {
    let cutoff = chrono::Local::now().naive_local() - chrono::Duration::days(1);
    let aged = cutoff - chrono::Duration::days(7);
    sqlx::query(
        "UPDATE fullrepo_blobs SET created_at=$2,last_uploaded_at=NULL WHERE repository_id=$1",
    )
    .bind(repo.id)
    .bind(aged)
    .execute(&server.state.pool)
    .await
    .unwrap();
    cutoff
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gc_keeps_recent_reuploads_and_unreachable_snapshots() {
    let server = Server::start().await;
    let repo = Client::setup(&server, "gc-first").await;
    let other = Client::setup(&server, "gc-other").await;
    let live = b"reachable".to_vec();
    let unreachable = b"unreachable".to_vec();
    let reuploaded = b"recent again".to_vec();
    let orphan = b"old orphan".to_vec();
    let young = b"young orphan".to_vec();
    let boundary = b"at cutoff".to_vec();
    assert!(!server.state.config.fullrepo.gc.enabled);
    assert_eq!(
        repo.upload(&[
            live.clone(),
            unreachable.clone(),
            reuploaded.clone(),
            orphan.clone(),
            young.clone(),
            boundary.clone()
        ])
        .await
        .1["stored"],
        6
    );
    assert_eq!(other.upload(std::slice::from_ref(&orphan)).await.0, 200);
    let cutoff = age(&server, &repo).await;
    for (data, created) in [
        (&young, cutoff + chrono::Duration::seconds(1)),
        (&boundary, cutoff),
    ] {
        sqlx::query("UPDATE fullrepo_blobs SET created_at=$3 WHERE repository_id=$1 AND hash=$2")
            .bind(repo.id)
            .bind(ObjectId::hash_bytes(data).to_hex())
            .bind(created)
            .execute(&server.state.pool)
            .await
            .unwrap();
    }
    let f =
        |name, data: &[u8]| json!({"id":name,"files":{"f":ObjectId::hash_bytes(data).to_hex()}});
    assert_eq!(
        repo.push(
            "main",
            None,
            "head",
            vec![f("old", &unreachable), f("head", &live)]
        )
        .await
        .0,
        200
    );
    assert_eq!(
        repo.upload(std::slice::from_ref(&reuploaded)).await.1["alreadyPresent"],
        1
    );
    assert_eq!(
        fullrepo_server::gc::mark_orphans(&server.state, repo.id, cutoff)
            .await
            .unwrap(),
        1
    );
    let path = repo.path_on_disk(&server, &orphan);
    assert!(path.is_file(), "mark must commit before files are removed");
    fullrepo_server::gc::purge_files(&server.state, repo.id)
        .await
        .unwrap();
    assert!(!path.exists());
    for data in [live, unreachable, reuploaded, young, boundary] {
        assert_eq!(
            std::fs::read(repo.path_on_disk(&server, &data)).unwrap(),
            data
        );
    }
    assert!(other.path_on_disk(&server, &orphan).is_file());
    assert_eq!(
        fullrepo_server::gc::mark_orphans(&server.state, repo.id, cutoff)
            .await
            .unwrap(),
        0
    );
    server.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn push_after_gc_rejects_missing_blob_and_cleanup_preserves_reuploaded_file() {
    let server = Server::start().await;
    let repo = Client::setup(&server, "gc-lock").await;
    let data = b"obj to collect".to_vec();
    let hash = ObjectId::hash_bytes(&data).to_hex();
    assert_eq!(repo.upload(std::slice::from_ref(&data)).await.0, 200);
    let cutoff = age(&server, &repo).await;
    assert_eq!(
        fullrepo_server::gc::mark_orphans(&server.state, repo.id, cutoff)
            .await
            .unwrap(),
        1
    );

    let snapshot = json!({"id":"p","files":{"f":hash}});
    let (status, error) = repo.push("main", None, "p", vec![snapshot.clone()]).await;
    assert_eq!(status, 422);
    assert_eq!(error["error"], "missing_objects");
    assert_eq!(
        repo.upload(std::slice::from_ref(&data)).await.1["stored"],
        1
    );
    fullrepo_server::gc::purge_files(&server.state, repo.id)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(repo.path_on_disk(&server, &data)).unwrap(),
        data
    );
    assert_eq!(repo.push("main", None, "p", vec![snapshot]).await.0, 200);
    server.close().await;
}

#[tokio::test]
async fn collector_waits_for_push_then_sees_its_committed_snapshot() {
    let server = Server::start().await;
    let repo = Client::setup(&server, "gc-committed-push").await;
    let data = b"concurrent commit".to_vec();
    let hash = ObjectId::hash_bytes(&data).to_hex();
    assert_eq!(repo.upload(std::slice::from_ref(&data)).await.0, 200);
    let cutoff = age(&server, &repo).await;

    // Stage the same snapshot and head writes as a push while holding its repository lock.
    let mut tx = server.state.pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM fullrepo_repositories WHERE id=$1 FOR UPDATE")
        .bind(repo.id)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO fullrepo_commits (repository_id,commit_id,branch,created_at,files_json)
        VALUES ($1,'new-head','main',now(),lo_from_bytea(0,$2))",
    )
    .bind(repo.id)
    .bind(serde_json::to_vec(&json!({"file":hash})).unwrap())
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("INSERT INTO fullrepo_branch_heads (repository_id,branch,head_commit_id,updated_at)
        VALUES ($1,'main','new-head',now()) ON CONFLICT (repository_id,branch) DO UPDATE SET head_commit_id='new-head'")
        .bind(repo.id).execute(&mut *tx).await.unwrap();

    let state = server.state.clone();
    let repo_id = repo.id;
    let mut marking = tokio::spawn(async move {
        fullrepo_server::gc::mark_orphans(&state, repo_id, cutoff)
            .await
            .unwrap()
    });
    let blocked = tokio::time::timeout(std::time::Duration::from_millis(200), &mut marking)
        .await
        .is_err();
    tx.commit().await.unwrap();
    assert!(
        blocked,
        "GC must wait for the in-flight repository transaction"
    );
    assert_eq!(marking.await.unwrap(), 0);
    fullrepo_server::gc::purge_files(&server.state, repo.id)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(repo.path_on_disk(&server, &data)).unwrap(),
        data
    );
    server.close().await;
}
