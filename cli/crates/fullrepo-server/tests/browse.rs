//! Read-only browsing routes: blobs, releases.

mod common;

use common::*;
use serde_json::json;

#[tokio::test]
async fn unknown_blob_is_404() {
    run(|http| {
        let repo = http.new_repo();
        let r = repo.get(&format!("/blobs/{}", "b".repeat(64))).send();
        expect_error(r, 404, "not_found");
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
            repo.sync_get("/refs").send().ok()["branches"],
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
        expect_error(repo.get("/releases/9.9.9").send(), 404, "release_not_found");
    })
    .await;
}
