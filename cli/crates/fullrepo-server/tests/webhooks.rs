mod common;

use common::*;
use fullrepo_server::webhooks::{deliver_due, sign};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU16, Ordering},
        Arc, Mutex,
    },
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

struct Hit {
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl Hit {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

/// Local HTTP receiver that records every request and answers with a configurable status.
struct Receiver {
    url: String,
    hits: Arc<Mutex<Vec<Hit>>>,
    status: Arc<AtomicU16>,
}

impl Receiver {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/hook", listener.local_addr().unwrap());
        let hits = Arc::new(Mutex::new(Vec::new()));
        let status = Arc::new(AtomicU16::new(200));
        let (store, code) = (hits.clone(), status.clone());
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let (store, code) = (store.clone(), code.clone());
                tokio::spawn(async move {
                    let mut data = Vec::new();
                    let mut buffer = [0; 4096];
                    let (head_end, length) = loop {
                        let read = stream.read(&mut buffer).await.unwrap_or(0);
                        if read == 0 {
                            return;
                        }
                        data.extend_from_slice(&buffer[..read]);
                        if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&data[..end]).to_lowercase();
                            let length = head
                                .lines()
                                .find_map(|line| line.strip_prefix("content-length:"))
                                .map_or(0, |value| value.trim().parse().unwrap());
                            break (end + 4, length);
                        }
                    };
                    while data.len() < head_end + length {
                        let read = stream.read(&mut buffer).await.unwrap_or(0);
                        if read == 0 {
                            return;
                        }
                        data.extend_from_slice(&buffer[..read]);
                    }
                    let head = String::from_utf8_lossy(&data[..head_end]).into_owned();
                    let headers = head
                        .lines()
                        .skip(1)
                        .filter_map(|line| line.split_once(':'))
                        .map(|(k, v)| (k.trim().to_lowercase(), v.trim().to_owned()))
                        .collect();
                    store.lock().unwrap().push(Hit {
                        headers,
                        body: data[head_end..head_end + length].to_vec(),
                    });
                    let status = code.load(Ordering::Relaxed);
                    let reply = format!(
                        "HTTP/1.1 {status} X\r\nContent-Length: 8\r\nConnection: close\r\n\r\nreceived"
                    );
                    let _ = stream.write_all(reply.as_bytes()).await;
                });
            }
        });
        Self { url, hits, status }
    }

    fn count(&self) -> usize {
        self.hits.lock().unwrap().len()
    }

    fn hit(&self, index: usize) -> Hit {
        let hits = self.hits.lock().unwrap();
        Hit {
            headers: hits[index].headers.clone(),
            body: hits[index].body.clone(),
        }
    }
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(work).await.unwrap()
}

async fn setup() -> (Server, Http, Arc<Repo>) {
    let server = Server::start_config(|config| config.fullrepo.webhooks.allow_private = true).await;
    let http = Http::new(&server);
    let repo = {
        let http = http.clone();
        blocking(move || http.new_repo()).await
    };
    (server, http, Arc::new(repo))
}

fn create_hook(repo: &Repo, url: &str, extra: Value) -> Value {
    let mut body = json!({"url": url, "events": ["push"]});
    for (key, value) in extra.as_object().unwrap() {
        body[key] = value.clone();
    }
    repo.post("/webhooks", &body).send().expect(201).json()
}

fn deliveries(repo: &Repo, hook: &Value) -> Vec<Value> {
    let path = format!("/webhooks/{}/deliveries", hook["id"]);
    repo.get(&path).send().ok()["deliveries"]
        .as_array()
        .unwrap()
        .clone()
}

fn files_of(payload: &Value) -> Vec<(String, String, Option<String>)> {
    let mut files: Vec<_> = payload["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| {
            (
                file["change"].as_str().unwrap().to_owned(),
                file["path"].as_str().unwrap().to_owned(),
                file["oldPath"].as_str().map(str::to_owned),
            )
        })
        .collect();
    files.sort();
    files
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn push_payload_signature_and_move_detection() {
    let (server, _http, repo) = setup().await;
    let receiver = Receiver::start().await;
    let hook = {
        let (repo, url) = (repo.clone(), receiver.url.clone());
        blocking(move || create_hook(&repo, &url, json!({"secret": "s3cret"}))).await
    };
    assert_eq!(hook["hasSecret"], true);
    assert!(hook.get("secret").is_none());

    let first = {
        let repo = repo.clone();
        blocking(move || {
            push1(
                &repo,
                "main",
                None,
                "first",
                &[
                    ("a.txt", b"alpha"),
                    ("b.txt", b"bravo"),
                    ("c.txt", b"charlie"),
                    ("d.txt", b"delta"),
                ],
            )
        })
        .await
    };
    assert_eq!(deliver_due(&server.state).await.unwrap(), 1);
    assert_eq!(receiver.count(), 1);
    let initial = receiver.hit(0).json();
    assert_eq!(initial["before"], Value::Null);
    assert_eq!(initial["after"], json!(first.id));
    assert_eq!(files_of(&initial).len(), 4);
    assert!(files_of(&initial).iter().all(|f| f.0 == "added"));

    let second = {
        let (repo, base) = (repo.clone(), first.id.clone());
        blocking(move || {
            push1(
                &repo,
                "main",
                Some(&base),
                "second",
                &[
                    ("docs/a.txt", b"alpha"),
                    ("b.txt", b"bravo v2"),
                    ("d.txt", b"delta"),
                    ("e.txt", b"echo"),
                ],
            )
        })
        .await
    };
    assert_eq!(deliver_due(&server.state).await.unwrap(), 1);
    let hit = receiver.hit(1);
    assert_eq!(hit.headers["x-fullrepo-event"], "push");
    let payload = hit.json();
    assert_eq!(hit.headers["x-fullrepo-delivery"], payload["deliveryId"]);
    assert_eq!(
        hit.headers["x-fullrepo-signature"],
        sign("s3cret", &hit.body)
    );
    assert_eq!(payload["event"], "push");
    assert_eq!(payload["repository"]["key"], json!(repo.key));
    assert_eq!(payload["branch"], "main");
    assert_eq!(payload["before"], json!(first.id));
    assert_eq!(payload["after"], json!(second.id));
    assert_eq!(payload["pusher"]["email"], json!(repo.owner.email));
    assert_eq!(payload["pusher"]["uid"], json!(repo.owner.uid));
    let commits = payload["commits"].as_array().unwrap();
    assert_eq!(commits.len(), 1);
    assert_eq!(commits[0]["id"], json!(second.id));
    assert_eq!(commits[0]["message"], "second");
    assert_eq!(commits[0]["authorUid"], json!(repo.owner.uid));
    assert_eq!(commits[0]["authorEmail"], json!(repo.owner.email));
    assert!(commits[0]["authorName"].is_string());
    assert_eq!(
        files_of(&payload),
        vec![
            ("added".to_owned(), "e.txt".to_owned(), None),
            ("deleted".to_owned(), "c.txt".to_owned(), None),
            ("modified".to_owned(), "b.txt".to_owned(), None),
            (
                "moved".to_owned(),
                "docs/a.txt".to_owned(),
                Some("a.txt".to_owned())
            ),
        ]
    );
    let by_path: HashMap<_, _> = payload["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| (file["path"].as_str().unwrap(), file))
        .collect();
    let moved = by_path["docs/a.txt"];
    assert_eq!(moved["blobHash"], json!(sha256_hex(b"alpha")));
    assert_eq!(moved["oldBlobHash"], json!(sha256_hex(b"alpha")));
    assert_eq!(moved["size"], 5);
    let modified = by_path["b.txt"];
    assert_eq!(modified["blobHash"], json!(sha256_hex(b"bravo v2")));
    assert_eq!(modified["oldBlobHash"], json!(sha256_hex(b"bravo")));
    let deleted = by_path["c.txt"];
    assert_eq!(deleted["oldBlobHash"], json!(sha256_hex(b"charlie")));
    assert!(deleted.get("blobHash").is_none());

    // A rejected push queues nothing.
    let stale = {
        let repo = repo.clone();
        blocking(move || {
            let cm = make_commit(Some(&first.id), None, "stale", "main", &[("z.txt", b"z")]);
            upload_blobs(&repo, &cm.blobs);
            push_resp(&repo, "main", Some(&first.id), &cm.id, &[&cm]).status
        })
        .await
    };
    assert_eq!(stale, 409);
    assert_eq!(deliver_due(&server.state).await.unwrap(), 0);

    let rows = {
        let (repo, hook) = (repo.clone(), hook.clone());
        blocking(move || deliveries(&repo, &hook)).await
    };
    assert_eq!(rows.len(), 2);
    assert!(rows
        .iter()
        .all(|row| row["status"] == "ok" && row["responseCode"] == 200));
    assert_eq!(rows[0]["responseBody"], "received");
    assert_eq!(rows[0]["payload"]["after"], json!(second.id));
    server.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn filters_and_file_event_subscriptions() {
    let (server, _http, repo) = setup().await;
    let receiver = Receiver::start().await;
    let (docs_moves, deletes_only, release_only, docs_push) = {
        let (repo, url) = (repo.clone(), receiver.url.clone());
        blocking(move || {
            (
                create_hook(
                    &repo,
                    &url,
                    json!({"events":["file.moved"],"pathFilter":"docs/"}),
                ),
                create_hook(
                    &repo,
                    &url,
                    json!({"events":["file.deleted"],"pathFilter":"src/"}),
                ),
                create_hook(
                    &repo,
                    &url,
                    json!({"events":["push"],"branchFilter":"release/*"}),
                ),
                create_hook(&repo, &url, json!({"events":["push"],"pathFilter":"docs/"})),
            )
        })
        .await
    };
    let first = {
        let repo = repo.clone();
        blocking(move || {
            push1(
                &repo,
                "main",
                None,
                "one",
                &[("a.txt", b"a"), ("docs/x.txt", b"x"), ("src/y.txt", b"y")],
            )
        })
        .await
    };
    deliver_due(&server.state).await.unwrap();
    // The first push only adds files: the file.moved / file.deleted hooks and the release/*
    // hook stay silent; the docs/ push hook sees docs/x.txt.
    let rows = {
        let (repo, ids) = (
            repo.clone(),
            [
                docs_moves.clone(),
                deletes_only.clone(),
                release_only.clone(),
                docs_push.clone(),
            ],
        );
        blocking(move || {
            ids.iter()
                .map(|hook| deliveries(&repo, hook).len())
                .collect::<Vec<_>>()
        })
        .await
    };
    assert_eq!(rows, vec![0, 0, 0, 1]);
    let delivered = receiver.hit(0).json();
    assert_eq!(
        files_of(&delivered),
        vec![("added".to_owned(), "docs/x.txt".to_owned(), None)]
    );

    {
        let (repo, base) = (repo.clone(), first.id.clone());
        blocking(move || {
            push1(
                &repo,
                "main",
                Some(&base),
                "two",
                &[("a.txt", b"a"), ("docs/z.txt", b"x"), ("src/y.txt", b"y")],
            )
        })
        .await;
    }
    deliver_due(&server.state).await.unwrap();
    let moves = {
        let (repo, hook) = (repo.clone(), docs_moves.clone());
        blocking(move || deliveries(&repo, &hook)).await
    };
    assert_eq!(moves.len(), 1);
    assert_eq!(moves[0]["event"], "file.moved");
    assert_eq!(
        files_of(&moves[0]["payload"]),
        vec![(
            "moved".to_owned(),
            "docs/z.txt".to_owned(),
            Some("docs/x.txt".to_owned())
        )]
    );
    let count = {
        let (repo, hook) = (repo.clone(), deletes_only.clone());
        blocking(move || deliveries(&repo, &hook).len()).await
    };
    assert_eq!(count, 0);

    // Deleting under src/ fires the file.deleted hook; a release/* branch fires its hook.
    {
        let repo = repo.clone();
        blocking(move || {
            let head = repo.get("/branches/main").send().ok()["headCommitId"]
                .as_str()
                .unwrap()
                .to_owned();
            push1(
                &repo,
                "main",
                Some(&head),
                "three",
                &[("a.txt", b"a"), ("docs/z.txt", b"x")],
            );
            repo.post("/branches", &json!({"branchName":"release/1","from":head}))
                .send()
                .expect(201);
            let cm = push1(
                &repo,
                "release/1",
                Some(&head),
                "rel",
                &[("a.txt", b"a2"), ("src/y.txt", b"y"), ("docs/z.txt", b"x")],
            );
            cm.id
        })
        .await;
    }
    deliver_due(&server.state).await.unwrap();
    let (deleted, released) = {
        let repo = repo.clone();
        blocking(move || {
            (
                deliveries(&repo, &deletes_only),
                deliveries(&repo, &release_only),
            )
        })
        .await
    };
    assert_eq!(deleted.len(), 1);
    assert_eq!(deleted[0]["event"], "file.deleted");
    assert_eq!(
        files_of(&deleted[0]["payload"]),
        vec![("deleted".to_owned(), "src/y.txt".to_owned(), None)]
    );
    assert_eq!(released.len(), 1);
    assert_eq!(released[0]["payload"]["branch"], "release/1");
    server.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_deliveries_are_retried_on_schedule_then_fail() {
    let (server, _http, repo) = setup().await;
    let receiver = Receiver::start().await;
    receiver.status.store(500, Ordering::Relaxed);
    let hook = {
        let (repo, url) = (repo.clone(), receiver.url.clone());
        blocking(move || create_hook(&repo, &url, json!({}))).await
    };
    {
        let repo = repo.clone();
        blocking(move || push1(&repo, "main", None, "c", &[("a.txt", b"a")])).await;
    }
    let delays = [60, 300, 1800, 7200, 43200];
    for (index, delay) in delays.iter().enumerate() {
        assert_eq!(
            deliver_due(&server.state).await.unwrap(),
            1,
            "attempt {}",
            index + 1
        );
        let row = {
            let (repo, hook) = (repo.clone(), hook.clone());
            blocking(move || deliveries(&repo, &hook).remove(0)).await
        };
        assert_eq!(row["status"], "pending");
        assert_eq!(row["attempts"], index as i64 + 1);
        assert_eq!(row["responseCode"], 500);
        // Not due again until its delay has passed.
        assert_eq!(deliver_due(&server.state).await.unwrap(), 0);
        let wait: i64 = sqlx::query_scalar(
            "SELECT extract(epoch FROM next_attempt_at - (now() at time zone 'utc'))::bigint
             FROM fullrepo_webhook_deliveries",
        )
        .fetch_one(&server.state.pool)
        .await
        .unwrap();
        assert!(
            (delay - 5..=*delay).contains(&wait),
            "delay {wait} for attempt {}",
            index + 1
        );
        sqlx::query("UPDATE fullrepo_webhook_deliveries SET next_attempt_at=now() at time zone 'utc' - interval '1 second'")
            .execute(&server.state.pool)
            .await
            .unwrap();
    }
    assert_eq!(deliver_due(&server.state).await.unwrap(), 1);
    let row = {
        let (repo, hook) = (repo.clone(), hook.clone());
        blocking(move || deliveries(&repo, &hook).remove(0)).await
    };
    assert_eq!(row["status"], "failed");
    assert_eq!(row["attempts"], 6);
    assert_eq!(row["nextAttemptAt"], Value::Null);
    assert_eq!(receiver.count(), 6);

    // Redeliver after the receiver recovers.
    receiver.status.store(200, Ordering::Relaxed);
    let again = {
        let repo = repo.clone();
        let path = format!(
            "/webhooks/{}/deliveries/{}/redeliver",
            hook["id"], row["id"]
        );
        blocking(move || repo.post(&path, &json!({})).send().ok()).await
    };
    assert_eq!(again["status"], "ok");
    assert_ne!(again["deliveryId"], row["deliveryId"]);
    assert_eq!(again["payload"]["after"], row["payload"]["after"]);
    assert_eq!(receiver.count(), 7);
    server.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repository_events_are_delivered() {
    let (server, _http, repo) = setup().await;
    let receiver = Receiver::start().await;
    let events = [
        "branch.created",
        "branch.deleted",
        "tag.created",
        "release.created",
        "pull_request.opened",
        "pull_request.merged",
        "pull_request.closed",
    ];
    {
        let (repo, url) = (repo.clone(), receiver.url.clone());
        blocking(move || {
            create_hook(&repo, &url, json!({"events": events}));
            let main = push1(&repo, "main", None, "base", &[("a.txt", b"a")]);
            repo.put("/settings", &json!({"releaseEnabled": true}))
                .send()
                .expect(200);
            repo.post("/branches", &json!({"branchName":"feature","from":main.id}))
                .send()
                .expect(201);
            repo.post("/branches", &json!({"branchName":"other","from":main.id}))
                .send()
                .expect(201);
            push1(
                &repo,
                "feature",
                Some(&main.id),
                "feat",
                &[("a.txt", b"a"), ("f.txt", b"f")],
            );
            push1(
                &repo,
                "other",
                Some(&main.id),
                "oth",
                &[("a.txt", b"a"), ("o.txt", b"o")],
            );
            repo.post("/tags/v1", &json!({"commitId": main.id}))
                .send()
                .expect(201);
            repo.post("/releases", &json!({"version":"1.0.0"}))
                .send()
                .expect(201);
            let pull = repo
                .post(
                    "/pull-requests",
                    &json!({"title":"t","sourceBranch":"feature"}),
                )
                .send()
                .expect(201)
                .json();
            let id = pull["id"].as_i64().unwrap();
            repo.post(&format!("/pull-requests/{id}/merge"), &json!({}))
                .send()
                .expect(200);
            let closed = repo
                .post(
                    "/pull-requests",
                    &json!({"title":"u","sourceBranch":"other"}),
                )
                .send()
                .expect(201)
                .json();
            repo.post(
                &format!("/pull-requests/{}/close", closed["id"]),
                &json!({}),
            )
            .send()
            .expect(200);
            repo.delete("/branches/other").send().expect(200);
        })
        .await;
    }
    deliver_due(&server.state).await.unwrap();
    let mut seen: Vec<String> = (0..receiver.count())
        .map(|i| receiver.hit(i).headers["x-fullrepo-event"].clone())
        .collect();
    seen.sort();
    assert_eq!(
        seen,
        vec![
            "branch.created",
            "branch.created",
            "branch.deleted",
            "pull_request.closed",
            "pull_request.merged",
            "pull_request.opened",
            "pull_request.opened",
            "release.created",
            "tag.created",
        ]
    );
    let find = |name: &str| {
        (0..receiver.count())
            .map(|i| receiver.hit(i).json())
            .find(|payload| payload["event"] == name)
            .unwrap()
    };
    assert_eq!(find("tag.created")["tag"], "v1");
    assert_eq!(find("release.created")["release"]["version"], "1.0.0");
    assert_eq!(
        find("pull_request.merged")["pullRequest"]["status"],
        "MERGED"
    );
    assert_eq!(find("branch.deleted")["branch"], "other");
    assert_eq!(
        find("tag.created")["sender"]["email"],
        json!(repo.owner.email)
    );
    server.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_ping_and_management_permissions() {
    let (server, http, repo) = setup().await;
    let receiver = Receiver::start().await;
    let (hook, reader, writer, stranger) = {
        let (repo, http, url) = (repo.clone(), http.clone(), receiver.url.clone());
        blocking(move || {
            (
                create_hook(&repo, &url, json!({"secret":"k"})),
                granted_user(&repo, perms_with(false, &[("canRead", true)])),
                granted_user(
                    &repo,
                    perms_with(false, &[("canPush", true), ("canRead", true)]),
                ),
                http.new_user(),
            )
        })
        .await
    };
    let ping = {
        let (repo, id) = (repo.clone(), hook["id"].clone());
        blocking(move || {
            repo.post(&format!("/webhooks/{id}/test"), &json!({}))
                .send()
                .ok()
        })
        .await
    };
    assert_eq!(ping["status"], "ok");
    assert_eq!(ping["event"], "ping");
    assert_eq!(receiver.hit(0).headers["x-fullrepo-event"], "ping");
    assert_eq!(
        receiver.hit(0).headers["x-fullrepo-signature"],
        sign("k", &receiver.hit(0).body)
    );

    blocking({
        let repo = repo.clone();
        let id = hook["id"].clone();
        move || {
            let paths = [
                ("GET", "/webhooks".to_owned()),
                ("POST", "/webhooks".to_owned()),
                ("GET", format!("/webhooks/{id}")),
                ("PUT", format!("/webhooks/{id}")),
                ("DELETE", format!("/webhooks/{id}")),
                ("POST", format!("/webhooks/{id}/test")),
                ("GET", format!("/webhooks/{id}/deliveries")),
            ];
            for user in [&reader, &writer, &stranger] {
                for (method, path) in &paths {
                    let response = http
                        .req(method, &repo.api(path))
                        .auth(&user.jwt())
                        .json(&json!({"url":"https://example.com/h","events":["push"]}))
                        .send();
                    expect_error(response, 403, "permission_denied");
                }
            }
            // Unauthenticated.
            http.req("GET", &repo.api("/webhooks")).send().expect(401);
        }
    })
    .await;

    // Update: secret is write-only; empty string clears it; filters can be cleared.
    let (updated, cleared, listed) = {
        let (repo, id) = (repo.clone(), hook["id"].clone());
        blocking(move || {
            let updated = repo
                .put(
                    &format!("/webhooks/{id}"),
                    &json!({"events":["push","tag.created"],"pathFilter":"docs/","enabled":false}),
                )
                .send()
                .ok();
            let cleared = repo
                .put(
                    &format!("/webhooks/{id}"),
                    &json!({"secret":"","pathFilter":""}),
                )
                .send()
                .ok();
            let listed = repo.get("/webhooks").send().ok();
            (updated, cleared, listed)
        })
        .await
    };
    assert_eq!(updated["hasSecret"], true);
    assert_eq!(updated["pathFilter"], "docs/");
    assert_eq!(updated["enabled"], false);
    assert_eq!(cleared["hasSecret"], false);
    assert_eq!(cleared["pathFilter"], Value::Null);
    assert_eq!(listed["webhooks"][0]["lastDelivery"]["status"], "ok");
    assert!(!listed.to_string().contains("secret\":\"k"));

    blocking({
        let repo = repo.clone();
        let id = hook["id"].clone();
        move || {
            let bad = |body: Value| {
                expect_error(repo.post("/webhooks", &body).send(), 400, "invalid_request");
            };
            bad(json!({"url":"https://example.com/h","events":[]}));
            bad(json!({"url":"https://example.com/h","events":["nope"]}));
            bad(json!({"url":"ftp://example.com/h","events":["push"]}));
            bad(json!({"events":["push"]}));
            repo.delete(&format!("/webhooks/{id}")).send().expect(204);
            expect_error(
                repo.get(&format!("/webhooks/{id}")).send(),
                404,
                "webhook_not_found",
            );
        }
    })
    .await;
    server.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn private_targets_are_rejected_by_default() {
    let server = Server::start().await;
    let http = Http::new(&server);
    let receiver = Receiver::start().await;
    let (repo, listed) = {
        let (http, url) = (http.clone(), receiver.url.clone());
        blocking(move || {
            let repo = http.new_repo();
            for target in [
                url.as_str(),
                "http://localhost:9/h",
                "http://127.0.0.1/h",
                "http://10.0.0.5/h",
                "http://192.168.1.1/h",
                "http://172.20.0.1/h",
                "http://169.254.169.254/latest/meta-data",
                "http://[::1]/h",
                "http://[fd00::1]/h",
                "http://0.0.0.0/h",
            ] {
                expect_error(
                    repo.post("/webhooks", &json!({"url": target, "events": ["push"]}))
                        .send(),
                    400,
                    "webhook_target_forbidden",
                );
            }
            repo.post(
                "/webhooks",
                &json!({"url":"https://example.com/h","events":["push"]}),
            )
            .send()
            .expect(201);
            let listed = repo.get("/webhooks").send().ok();
            (repo, listed)
        })
        .await
    };
    assert_eq!(listed["webhooks"].as_array().unwrap().len(), 1);

    // Updates are checked as well, and a target that slipped into the database is still refused
    // when the connection is made.
    let id = listed["webhooks"][0]["id"].as_i64().unwrap();
    let repo = Arc::new(repo);
    let ping = {
        let repo = repo.clone();
        let url = receiver.url.clone();
        let internal = repo.key.clone();
        let _ = internal;
        blocking(move || {
            expect_error(
                repo.put(
                    &format!("/webhooks/{id}"),
                    &json!({"url": "http://127.0.0.1:1/h"}),
                )
                .send(),
                400,
                "webhook_target_forbidden",
            );
            url
        })
        .await
    };
    sqlx::query("UPDATE fullrepo_webhooks SET url=$2 WHERE id=$1")
        .bind(id)
        .bind(&ping)
        .execute(&server.state.pool)
        .await
        .unwrap();
    let result = {
        let repo = repo.clone();
        blocking(move || {
            repo.post(&format!("/webhooks/{id}/test"), &json!({}))
                .send()
                .ok()
        })
        .await
    };
    assert_eq!(result["status"], "failed");
    assert_eq!(result["responseCode"], Value::Null);
    assert!(result["responseBody"].as_str().unwrap().contains("private"));
    assert_eq!(receiver.count(), 0);
    server.close().await;
}
