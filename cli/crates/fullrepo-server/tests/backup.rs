//! Backup and restore: a `pg_dump` of the database plus a copy of the blob directory, both taken while the
//! server runs, restore a server that answers exactly as before and keeps accepting pushes.
mod common;

use common::*;
use fullrepo_server::{graph::build_default_tips, search::index_pending};
use serde_json::Value;
use std::{path::Path, process::Command};

fn copy_dir(from: &Path, to: &Path) {
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn psql(args: &[&str], input: Option<Vec<u8>>) -> Vec<u8> {
    use std::io::Write;
    let mut child = Command::new("docker")
        .args(["exec", "-i", "fullrepo-test-pg"])
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("docker with the fullrepo-test-pg container");
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(&input.unwrap_or_default()).unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{args:?}");
    out.stdout
}

/// What a client sees of the repository.
fn observe(http: &Http, repo: &Repo, blob: &str) -> Vec<Value> {
    let get = |tail: &str, query: &[(&str, &str)]| {
        let mut request = http.req("GET", &repo.api(tail)).auth(&repo.auth());
        for (key, value) in query {
            request = request.query(key, value);
        }
        request.send().ok()
    };
    let raw = http
        .req("GET", &repo.api(&format!("/blobs/{blob}")))
        .auth(&repo.auth())
        .send()
        .expect(200)
        .text();
    vec![
        get("/commits", &[("branch", "main")]),
        get("/tree", &[("ref", "main")]),
        get("/search", &[("q", "needle")]),
        get("/graph/map", &[]),
        Value::String(raw),
    ]
}

#[tokio::test]
async fn a_dump_and_a_blob_copy_restore_the_same_repository() {
    let server = Server::start().await;
    let http = Http::new(&server);
    let (repo, head) = tokio::task::spawn_blocking({
        let http = http.clone();
        move || {
            let repo = http.new_repo();
            let base = push1(
                &repo,
                "main",
                None,
                "base",
                &[
                    ("src/lib.ts", b"export function needle() { return 1; }\n"),
                    (
                        "src/main.ts",
                        b"import { needle } from './lib';\nneedle();\n",
                    ),
                ],
            );
            let head = push1(
                &repo,
                "main",
                Some(&base.id),
                "second",
                &[
                    ("src/lib.ts", b"export function needle() { return 2; }\n"),
                    (
                        "src/main.ts",
                        b"import { needle } from './lib';\nneedle();\n",
                    ),
                    ("data.bin", &[0, 159, 146, 150]),
                ],
            );
            (repo, head)
        }
    })
    .await
    .unwrap();
    while index_pending(&server.state).await.unwrap() > 0 {}
    build_default_tips(&server.state).await.unwrap();
    let blob = head.blobs.keys().next().unwrap().clone();
    let before = tokio::task::spawn_blocking({
        let (http, repo, blob) = (http.clone(), repo.clone(), blob.clone());
        move || observe(&http, &repo, &blob)
    })
    .await
    .unwrap();
    // Search and graph have content to compare.
    assert!(
        before[2].to_string().contains("src/lib.ts"),
        "{}",
        before[2]
    );
    assert!(
        before[3].to_string().contains("src/main.ts"),
        "{}",
        before[3]
    );

    // Backup while the server runs, then lose everything.
    let schema = server.schema().to_owned();
    let dump = psql(
        &[
            "pg_dump",
            "-U",
            "fullrepo_user",
            "-n",
            &schema,
            "fullrepo_rs_test",
        ],
        None,
    );
    let blobs = tempfile::tempdir().unwrap();
    copy_dir(server.blob_path(), blobs.path());
    server.close().await;

    // Restore into an empty database schema and a fresh blob directory.
    psql(
        &[
            "psql",
            "-q",
            "-v",
            "ON_ERROR_STOP=1",
            "-U",
            "fullrepo_user",
            "fullrepo_rs_test",
        ],
        Some(dump),
    );
    let restored = Server::start_restored(schema, blobs).await;
    let http = Http::new(&restored);
    let repo = Repo {
        http: http.clone(),
        ..repo
    };
    tokio::task::spawn_blocking(move || {
        assert_eq!(observe(&http, &repo, &blob), before);
        // The restored server keeps working on top of the restored history.
        push1(
            &repo,
            "main",
            Some(&head.id),
            "after restore",
            &[("src/lib.ts", b"export function needle() { return 3; }\n")],
        );
    })
    .await
    .unwrap();
    restored.close().await;
}
