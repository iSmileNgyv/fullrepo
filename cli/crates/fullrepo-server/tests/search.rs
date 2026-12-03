mod common;

use common::*;
use fullrepo_core::path_access::{EffectiveAccess, PathAccess};
use fullrepo_server::{
    search::{index_pending, index_pending_batch},
    AppState,
};
use rand::{rngs::StdRng, seq::SliceRandom, Rng, SeedableRng};
use serde_json::{json, Value};
use sqlx::{Connection, PgConnection, PgPool};
use std::{
    collections::BTreeMap,
    future::Future,
    sync::{Arc, Barrier},
    time::{Duration, Instant},
};
use tokio::sync::{watch, Notify};

const SNAPSHOT_CACHE_ENDPOINT: &str = "/api/admin/search/snapshot-cache";

fn snapshot_cache_admin(http: &Http) -> Auth {
    http.user_from(Spec::new("sub-cache-admin", "root@contract.test"))
        .jwt()
}

fn snapshot_cache_metrics(http: &Http, auth: &Auth) -> Value {
    http.req("GET", SNAPSHOT_CACHE_ENDPOINT)
        .auth(auth)
        .send()
        .ok()
}

fn metric(metrics: &Value, key: &str) -> u64 {
    metrics[key]
        .as_u64()
        .unwrap_or_else(|| panic!("missing numeric metric {key}: {metrics}"))
}

#[tokio::test]
async fn snapshot_cache_metrics_require_platform_admin() {
    run(|http| {
        let repo = http.new_repo();
        http.req("GET", SNAPSHOT_CACHE_ENDPOINT)
            .auth(&repo.owner.jwt())
            .send()
            .expect(403);
        let mut metrics = snapshot_cache_metrics(&http, &snapshot_cache_admin(&http));
        // Other test servers in this process can hold live snapshots.
        assert!(metrics
            .as_object_mut()
            .unwrap()
            .remove("live_bytes")
            .unwrap()
            .is_u64());
        assert_eq!(
            metrics,
            json!({
                "hits": 0, "misses": 0, "evictions": 0, "oversize_rejections": 0,
                "builds_waiting": 0, "entries": 0, "cached_bytes": 0,
                "max_entries": 16, "max_bytes": 134217728, "max_concurrent_builds": 4,
            })
        );
    })
    .await;
}

fn coverage(pending: usize, binary: usize, too_large: usize, error: usize, paths: Value) -> Value {
    json!({"pending":pending,"skipped":{"binary":binary,"tooLarge":too_large,"error":error,"generated":0},
        "skippedPaths":paths,"maxFileBytes":512})
}

#[tokio::test]
async fn searches_only_the_snapshot_and_reports_index_progress() {
    let server = Server::start_config(|config| config.fullrepo.search.max_file_bytes = 512).await;
    let http = Http::new(&server);
    let (repo, head) = tokio::task::spawn_blocking(move || {
        let repo = http.new_repo();
        let code = b"// header\nfn charge() {}\nfn charge_more() {}\n// CHARGE\n";
        let large = "charge".repeat(100);
        let main = push1(
            &repo,
            "main",
            None,
            "charge on main",
            &[
                ("src/charge.rs", code),
                ("alias/charge.rs", code),
                ("src/copied.txt", code),
                ("src/types.rs", b"struct Charge {}\n"),
                ("src/binary.rs", b"charge\0binary"),
                ("src/invalid.rs", b"charge\xff"),
                ("src/large.rs", large.as_bytes()),
                ("src/error.rs", b"charge unreadable"),
                ("excluded/binary.bin", b"charge\0binary"),
            ],
        );
        repo.post("/branches", &json!({"branchName":"topic"}))
            .send()
            .expect(201);
        push1(
            &repo,
            "topic",
            Some(&main.id),
            "charge on topic",
            &[("different/charge.rs", b"fn branch_charge() {}\n")],
        );
        let before = repo
            .get("/search")
            .query("q", "charge")
            .query("type", "code")
            .send()
            .ok();
        assert_eq!(before["index"], coverage(6, 0, 0, 0, json!([])));
        assert_eq!(before["code"]["total"], 0);
        let outline = repo
            .get("/outline")
            .query("path", "src/charge.rs")
            .send()
            .ok();
        assert_eq!(outline["status"], "pending");
        assert_eq!(outline["indexed"], coverage(1, 0, 0, 0, json!([])));
        (repo, main.id)
    })
    .await
    .unwrap();

    let unreadable = fullrepo_core::ObjectId::hash_bytes(b"charge unreadable").to_string();
    sqlx::query("UPDATE fullrepo_blobs SET storage_path='fixture/missing' WHERE hash=$1")
        .bind(unreadable)
        .execute(&server.state.pool)
        .await
        .unwrap();
    assert_eq!(index_pending(&server.state).await.unwrap(), 7);
    assert_eq!(index_pending(&server.state).await.unwrap(), 0);
    let classified: Vec<(String, i64)> = sqlx::query_as(
        "SELECT status,count(*) FROM fullrepo_search_blobs GROUP BY status ORDER BY status",
    )
    .fetch_all(&server.state.pool)
    .await
    .unwrap();
    assert_eq!(
        classified,
        [
            ("binary".into(), 2),
            ("error".into(), 1),
            ("text".into(), 3),
            ("too_large".into(), 1)
        ]
    );
    let checks = tokio::task::spawn_blocking(move || {
        let search = |q: &str, kind: &str| repo.get("/search").query("q", q).query("type", kind);
        let code = search(" charge ", "code").query("path", "src/").query("ext", "rs").send().ok();
        assert_eq!(code["commit"], head);
        let skipped = json!([
            {"path":"src/binary.rs","reason":"binary"},
            {"path":"src/error.rs","reason":"error"},
            {"path":"src/invalid.rs","reason":"binary"},
            {"path":"src/large.rs","reason":"too_large"}
        ]);
        assert_eq!(code["index"], coverage(0, 2, 1, 1, skipped));
        for kind in ["path", "symbol"] {
            let filtered = search("charge", kind).query("path", "src/").query("ext", "rs").send().ok();
            assert_eq!(filtered["index"], code["index"]);
        }
        let outside = search("charge", "code").query("ext", "bin").send().ok();
        assert_eq!(outside["index"], coverage(0, 1, 0, 0,
            json!([{"path":"excluded/binary.bin","reason":"binary"}])));
        assert_eq!(outside["code"]["items"], json!([]));
        let whole_index = search("charge", "all").send().ok();
        assert_eq!(whole_index["index"]["skipped"], code["index"]["skipped"]);
        assert_eq!(whole_index["index"]["skippedPaths"].as_array().unwrap().len(), 5);
        let listed = search("src/", "path").send().ok();
        for (path, reason, counts) in [
            ("src/binary.rs", "binary", (1, 0, 0)),
            ("src/error.rs", "error", (0, 0, 1)),
            ("src/large.rs", "too_large", (0, 1, 0)),
        ] {
            assert!(listed["path"]["items"].as_array().unwrap().iter().any(|item| item["path"] == path));
            assert!(!code["code"]["items"].as_array().unwrap().iter().any(|item| item["path"] == path));
            let outline = repo.get("/outline").query("path", path).send().ok();
            assert_eq!(outline["status"], reason);
            assert_eq!(outline["symbols"], json!([]));
            assert_eq!(outline["indexed"], coverage(0, counts.0, counts.1, counts.2,
                json!([{"path":path,"reason":reason}])));
        }
        assert_eq!(code["query"], "charge");
        assert_eq!(code["code"]["total"], 2);
        assert_eq!(code["code"]["items"][0]["path"], "src/charge.rs");
        assert_eq!(code["code"]["items"][0]["commit"], head);
        assert_eq!(code["code"]["items"][0]["matchCount"], 3);
        assert_eq!(code["code"]["items"][0]["matches"][0], json!({
            "line":2,"text":"fn charge() {}","before":["// header"],
            "after":["fn charge_more() {}","// CHARGE"]
        }));
        let exact = search("CHARGE", "code").query("case", "true").query("path","src/")
            .query("ext","rs").send().ok();
        assert_eq!(exact["code"]["items"][0]["matchCount"], 1);
        assert_eq!(exact["code"]["items"][0]["matches"][0]["line"], 4);
        let whole = search("charge", "code").query("exact", "true").query("path","src/")
            .query("ext","rs").send().ok();
        assert_eq!(whole["code"]["items"][0]["matchCount"], 2);
        let regex = search("^fn charge(_more)?", "code").query("mode", "regex")
            .query("context","0").query("path","src/").query("ext","rs").send().ok();
        assert_eq!(regex["code"]["items"][0]["matchCount"], 2);
        assert_eq!(regex["code"]["items"][0]["matches"][0]["before"], json!([]));
        expect_error(search("[", "code").query("mode","regex").send(), 400, "invalid_regex");
        let branch = search("charge", "code").query("ref", "topic").send().ok();
        assert_eq!(branch["code"]["total"], 1);
        assert_eq!(branch["code"]["items"][0]["path"], "different/charge.rs");
        let paths = search("CHARGE.rs","path").query("limit","1").query("offset","1").send().ok();
        assert_eq!(paths["path"],json!({"total":2,"offset":1,"limit":1,"hasMore":false,
            "items":[{"path":"alias/charge.rs","commit":head}]}));
        assert_eq!(search("charge","path").query("exact","true").send().ok()["path"]["total"], 0);
        assert_eq!(search("charge.rs","path").query("exact","true").send().ok()["path"]["total"], 2);

        let symbols = search("charge","symbol").query("kind","function").send().ok();
        assert_eq!(symbols["symbol"]["total"], 4);
        let items = symbols["symbol"]["items"].as_array().unwrap();
        assert!(items.iter().all(|item| item["commit"] == head));
        assert_eq!(items.iter().map(|item| item["name"].as_str().unwrap()).collect::<Vec<_>>(),
            ["charge","charge","charge_more","charge_more"]);
        assert_eq!(search("charge","symbol").query("kind","struct").send().ok()["symbol"]["total"], 1);
        assert_eq!(search("charge","symbol").query("exact","true").query("case","true")
            .send().ok()["symbol"]["total"], 2);
        let entry = json!({"path":"src/charge.rs","ref":"main","commit":head,"indexed":coverage(0, 0, 0, 0, json!([])),"status":"text",
            "symbols":[{"name":"charge","kind":"function","line":2},{"name":"charge_more","kind":"function","line":3}]});
        assert_eq!(repo.get("/outline").query("path","src/charge.rs").send().ok(), entry);
        assert_eq!(repo.get("/outline").query("path","src/copied.txt").send().ok()["symbols"], json!([]));
        expect_error(repo.get("/outline").query("path","missing").send(), 404, "file_not_found");

        let lines = repo.get("/content/src/charge.rs").query("startLine","2").query("endLine","3")
            .send().expect(200);
        assert_eq!(lines.text(), "fn charge() {}\nfn charge_more() {}\n");
        assert_eq!(lines.header("x-fullrepo-start-line"), Some("2"));
        assert_eq!(lines.header("x-fullrepo-end-line"), Some("3"));
        assert_eq!(lines.header("x-fullrepo-total-lines"), Some("4"));
        let blob = fullrepo_core::ObjectId::hash_bytes(b"// header\nfn charge() {}\nfn charge_more() {}\n// CHARGE\n");
        let raw = repo.get(&format!("/blobs/{blob}")).query("startLine","2").query("endLine","3").send().expect(200);
        assert!(raw.text().starts_with("// header"));
        assert!(raw.header("x-fullrepo-start-line").is_none());

        for (field,value) in [("offset","0"),("case","yes"),("exact","yes"),("limit","0"),("context","bogus"),
            ("ext",",rs"),("section","other"),("branch","../topic")] {
            let error = expect_error(search("needle","all").query(field,value).send(),400,"invalid_request");
            assert_eq!(error["field"],field);
        }
        let outsider = repo.http.new_user();
        let denied = repo.get("/info").auth(&outsider.jwt()).send();
        assert_eq!(search("charge","code").auth(&outsider.jwt()).send().status, denied.status);
        assert_eq!(repo.get("/outline").query("path","src/charge.rs").auth(&outsider.jwt()).send().status, denied.status);
    }).await;
    server.close().await;
    checks.unwrap();
}

#[tokio::test]
async fn search_uses_current_paths_and_lines_at_each_ref() {
    let server = Server::start().await;
    let http = Http::new(&server);
    let (repo, old) = tokio::task::spawn_blocking(move || {
        let repo = http.new_repo();
        let old = push1(
            &repo,
            "main",
            None,
            "old snapshot",
            &[
                ("needle-delete.rs", b"fn needle_deleted() {}\n"),
                ("needle-rename.rs", b"fn needle_renamed() {}\n"),
                ("needle-modify.rs", b"fn needle_before() {}\n"),
            ],
        );
        (repo, old)
    })
    .await
    .unwrap();
    assert_eq!(index_pending(&server.state).await.unwrap(), 3);

    let (repo, old, current, other) = tokio::task::spawn_blocking(move || {
        let current = push1(
            &repo,
            "main",
            Some(&old.id),
            "delete, rename and modify",
            &[
                ("needle-moved.rs", b"fn needle_renamed() {}\n"),
                (
                    "needle-modify.rs",
                    b"// new header\n\nfn needle_after() {}\n",
                ),
            ],
        );
        repo.post("/branches", &json!({"branchName":"other","from":"main"}))
            .send()
            .expect(201);
        let other = push1(
            &repo,
            "other",
            Some(&current.id),
            "other branch",
            &[(
                "needle-other.rs",
                b"// other branch\nfn needle_other() {}\n",
            )],
        );
        (repo, old.id, current.id, other.id)
    })
    .await
    .unwrap();
    assert_eq!(index_pending(&server.state).await.unwrap(), 2);

    let checks = tokio::task::spawn_blocking(move || {
        for (reference, commit, expected) in [
            (
                "main",
                current.as_str(),
                &[
                    ("needle-moved.rs", 1, "needle_renamed"),
                    ("needle-modify.rs", 3, "needle_after"),
                ][..],
            ),
            (
                old.as_str(),
                old.as_str(),
                &[
                    ("needle-delete.rs", 1, "needle_deleted"),
                    ("needle-rename.rs", 1, "needle_renamed"),
                    ("needle-modify.rs", 1, "needle_before"),
                ],
            ),
            (
                "other",
                other.as_str(),
                &[("needle-other.rs", 2, "needle_other")],
            ),
        ] {
            for kind in ["code", "path", "symbol"] {
                let result = repo
                    .get("/search")
                    .query("q", "needle")
                    .query("type", kind)
                    .query("ref", reference)
                    .send()
                    .ok();
                assert_eq!(result["commit"], commit);
                assert_eq!(result["index"]["pending"], 0);
                let items = result[kind]["items"].as_array().unwrap();
                assert_eq!(result[kind]["total"], expected.len());
                assert_eq!(items.len(), expected.len());
                for &(path, line, name) in expected {
                    let item = items.iter().find(|item| item["path"] == path).unwrap();
                    assert_eq!(item["commit"], commit);
                    if kind == "code" {
                        assert_eq!(item["matchCount"], 1);
                        assert_eq!(item["matches"][0]["line"], line);
                        assert_eq!(item["matches"][0]["text"], format!("fn {name}() {{}}"));
                    }
                    if kind == "symbol" {
                        assert_eq!(item["line"], line);
                        assert_eq!(item["name"], name);
                    }
                }
            }
        }
    })
    .await;
    server.close().await;
    checks.unwrap();
}

#[tokio::test]
async fn indexer_rolls_back_failed_batch_and_resumes_after_restart() {
    let server = Server::start().await;
    let http = Http::new(&server);
    tokio::task::spawn_blocking(move || {
        let repo = http.new_repo();
        let files = (0..5)
            .map(|i| (format!("resume_{i}.rs"), format!("fn resume_{i}() {{}}\n")))
            .collect::<Vec<_>>();
        push_text_files(&repo, &files);
    })
    .await
    .unwrap();

    let pool = &server.state.pool;
    let second: i64 =
        sqlx::query_scalar("SELECT id FROM fullrepo_blobs ORDER BY id OFFSET 1 LIMIT 1")
            .fetch_one(pool)
            .await
            .unwrap();
    sqlx::query(&format!(
        "ALTER TABLE fullrepo_search_symbols ADD CONSTRAINT fail_second_blob CHECK (blob_id <> {second})"
    ))
    .execute(pool)
    .await
    .unwrap();
    let error = index_pending_batch(&server.state, 2).await.unwrap_err();
    let constraint = error
        .downcast_ref::<sqlx::Error>()
        .and_then(sqlx::Error::as_database_error)
        .and_then(|error| error.constraint());
    assert_eq!(constraint, Some("fail_second_blob"));
    let counts = || {
        sqlx::query_as::<_, (i64, i64)>(
            // Symbols are stored for every language candidate and filtered by extension at query time,
            // so count blobs that have symbols rather than symbol rows.
            "SELECT (SELECT count(*) FROM fullrepo_search_blobs),
                    (SELECT count(DISTINCT blob_id) FROM fullrepo_search_symbols)",
        )
        .fetch_one(pool)
    };
    assert_eq!(counts().await.unwrap(), (0, 0));
    sqlx::query("ALTER TABLE fullrepo_search_symbols DROP CONSTRAINT fail_second_blob")
        .execute(pool)
        .await
        .unwrap();

    assert_eq!(index_pending_batch(&server.state, 2).await.unwrap(), 2);
    assert_eq!(counts().await.unwrap(), (2, 2));
    let first_batch: Vec<(i64, String)> = sqlx::query_as(
        "SELECT blob_id,indexed_at::text FROM fullrepo_search_blobs ORDER BY blob_id",
    )
    .fetch_all(pool)
    .await
    .unwrap();

    let restarted_pool = sqlx::postgres::PgPoolOptions::new()
        .connect_with(pool.connect_options().as_ref().clone())
        .await
        .unwrap();
    let restarted = AppState::new(restarted_pool, server.state.config.as_ref().clone()).unwrap();
    for expected in [2, 1, 0] {
        assert_eq!(index_pending_batch(&restarted, 2).await.unwrap(), expected);
    }
    assert_eq!(counts().await.unwrap(), (5, 5));
    type IndexedRow = (
        i64,
        String,
        String,
        Option<String>,
        Option<String>,
        Option<i32>,
    );
    let rows: Vec<IndexedRow> = sqlx::query_as(
        "SELECT s.blob_id,s.indexed_at::text,s.status,s.content,y.name,y.line
             FROM fullrepo_search_blobs s
             LEFT JOIN (SELECT DISTINCT blob_id,name,line FROM fullrepo_search_symbols) y ON s.blob_id=y.blob_id
             ORDER BY s.blob_id",
    )
    .fetch_all(&restarted.pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 5);
    let mut names = std::collections::BTreeSet::new();
    for (i, (id, timestamp, status, content, name, line)) in rows.iter().enumerate() {
        if let Some(first) = first_batch.get(i) {
            assert_eq!((id, timestamp), (&first.0, &first.1));
        }
        assert_eq!(status, "text");
        let name = name.as_deref().unwrap();
        assert_eq!(content.as_deref().unwrap(), format!("fn {name}() {{}}\n"));
        assert_eq!(*line, Some(1));
        assert!(names.insert(name));
    }
    assert!(names
        .into_iter()
        .eq(["resume_0", "resume_1", "resume_2", "resume_3", "resume_4"]));
    restarted.pool.close().await;
    server.close().await;
}

#[tokio::test]
async fn search_matches_tree_and_file_reads_under_path_rules_and_task_scope() {
    let server = Server::start().await;
    let http = Http::new(&server);
    let (repo, member, task, outsider) = tokio::task::spawn_blocking(move || {
        let repo = http.new_repo();
        push1(
            &repo,
            "main",
            None,
            "read access fixture",
            &[
                ("protected/needle.rs", b"fn needle_protected() {}\n"),
                ("src/needle.rs", b"fn needle_writable() {}\n"),
            ],
        );
        repo.put(
            "/rules/protected_paths",
            &json!({"enabled":true,"config":{"patterns":["protected/**"],"branches":["main"]}}),
        )
        .send()
        .expect(200);
        let member = granted_user(
            &repo,
            perms_with(false, &[("canRead", true), ("canPush", true)]),
        );
        repo.post(
            "/path-rules",
            &json!({"path":"protected/","access":"read","userUid":member.uid}),
        )
        .send()
        .expect(201);
        let task = repo
            .post(
                "/task-tokens",
                &json!({"name":"scoped reader","writablePaths":["src/"]}),
            )
            .auth(&member.jwt())
            .send()
            .expect(201)
            .json();
        let outsider = http.new_user();
        (repo, member, task, outsider)
    })
    .await
    .unwrap();
    let task_id = task["id"].as_i64().unwrap();
    let task_scope: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM fullrepo_path_rules WHERE token_id=$1 AND task_scope AND path='src/')",
    )
    .bind(task_id)
    .fetch_one(&server.state.pool)
    .await
    .unwrap();
    assert!(task_scope);
    assert_eq!(index_pending(&server.state).await.unwrap(), 2);

    let checks = tokio::task::spawn_blocking(move || {
        let token = Auth::Bearer(task["token"].as_str().unwrap().to_owned());
        for auth in [member.jwt(), token.clone()] {
            let policy: EffectiveAccess =
                serde_json::from_value(repo.get("/path-rules/effective").auth(&auth).send().ok())
                    .unwrap();
            assert_eq!(policy.access("protected/needle.rs"), PathAccess::Read);
            assert_eq!(policy.access("src/needle.rs"), PathAccess::Write);
            let mut readable = std::collections::BTreeMap::new();
            for dir in ["protected", "src"] {
                let tree = repo.get("/tree").query("path", dir).auth(&auth).send().ok();
                let entries = tree["entries"].as_array().unwrap();
                assert_eq!(entries.len(), 1);
                let path = entries[0]["path"].as_str().unwrap();
                assert_eq!(path, format!("{dir}/needle.rs"));
                let content = repo
                    .get(&format!("/content/{path}"))
                    .auth(&auth)
                    .send()
                    .expect(200)
                    .text();
                assert!(content.contains("needle"));
                readable.insert(path.to_owned(), content);
            }
            for kind in ["code", "path", "symbol"] {
                let page = repo
                    .get("/search")
                    .query("q", "needle")
                    .query("type", kind)
                    .auth(&auth)
                    .send()
                    .ok();
                let items = page[kind]["items"].as_array().unwrap();
                assert_eq!(page[kind]["total"], readable.len());
                let paths = items
                    .iter()
                    .map(|item| item["path"].as_str().unwrap())
                    .collect::<std::collections::BTreeSet<_>>();
                assert!(paths.into_iter().eq(readable.keys().map(String::as_str)));
                for item in items {
                    let content = &readable[item["path"].as_str().unwrap()];
                    match kind {
                        "code" => assert_eq!(item["matches"][0]["text"], content.trim_end()),
                        "symbol" => assert!(content.contains(item["name"].as_str().unwrap())),
                        _ => {}
                    }
                }
            }
        }

        let response = repo.http.req("POST", "/mcp").auth(&token).json(&json!({
            "jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"read_file","arguments":{"repo":repo.key,"path":"protected/needle.rs"}}
        })).send().ok();
        assert_eq!(response["result"]["isError"], false);
        assert_eq!(
            response["result"]["structuredContent"]["content"],
            "fn needle_protected() {}\n"
        );

        let auth = outsider.jwt();
        let denied = repo.get("/content/protected/needle.rs").auth(&auth).send();
        let deny_code = denied.json()["error"].as_str().unwrap().to_owned();
        assert!(matches!(denied.status, 403 | 404));
        expect_error(
            repo.get("/tree").auth(&auth).send(),
            denied.status,
            &deny_code,
        );
        for kind in ["code", "path", "symbol", "all"] {
            let response = repo
                .get("/search")
                .query("q", "needle")
                .query("type", kind)
                .auth(&auth)
                .send();
            let denied = expect_error(response, denied.status, &deny_code);
            assert!(denied.get(kind).is_none());
            assert!(denied.get("index").is_none());
        }
    })
    .await;
    server.close().await;
    checks.unwrap();
}

#[tokio::test]
async fn searches_current_docs_all_commit_branches_and_closed_findings_without_auditing_query() {
    let server = Server::start().await;
    let http = Http::new(&server);
    let repo = tokio::task::spawn_blocking(move || {
        let repo = http.new_repo();
        push1(&repo, "main", None, "first needle commit", &[]);
        repo.post("/branches", &json!({"branchName":"topic"}))
            .send()
            .expect(201);
        let head = repo.get("/tree").send().ok()["commitId"]
            .as_str()
            .unwrap()
            .to_owned();
        push1(
            &repo,
            "topic",
            Some(&head),
            "second needle commit",
            &[("work.rs", b"fn work() {}")],
        );
        repo.post(
            "/docs",
            &json!({"title":"Payment guide","content":"needlework\nA needle here\nAnother needle"}),
        )
        .send()
        .expect(201);
        repo.post(
            "/docs",
            &json!({"section":"context","contextKind":"overview","content":"A needle in context"}),
        )
        .send()
        .expect(201);
        let token = repo
            .post(
                "/task-tokens",
                &json!({"name":"first","taskRef":"NEEDLE-12","writablePaths":["src/"]}),
            )
            .send()
            .expect(201)
            .json();
        repo.post(
            "/task-tokens",
            &json!({"name":"second","taskRef":"NEEDLE-12","writablePaths":["src/"]}),
        )
        .send()
        .expect(201);
        repo.post(
            &format!("/task-tokens/{}/finish", token["id"]),
            &json!({"status":"done","summary":"A needle in this report"}),
        )
        .send()
        .expect(200);
        let pull = repo
            .post(
                "/pull-requests",
                &json!({"title":"Payment PR","description":"needle",
            "sourceBranch":"topic","targetBranch":"main"}),
            )
            .send()
            .expect(201)
            .json();
        repo.put("/settings", &json!({"releaseEnabled":true}))
            .send()
            .expect(200);
        repo.post(
            "/releases",
            &json!({"version":"1.2.3","versionType":"MINOR","message":"First line\r\nneedle"}),
        )
        .send()
        .expect(201);
        let archived = repo
            .post("/docs", &json!({"title":"Needle archived","content":"old"}))
            .send()
            .expect(201)
            .json();
        repo.post(
            &format!("/docs/{}/archive", archived["id"]),
            &json!({"reason":"Retired"}),
        )
        .send()
        .expect(200);
        (repo, head, pull["id"].as_i64().unwrap())
    })
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO fullrepo_findings (repository_id,branch,commit_id,path,line_start,line_end,category,
             severity,title,description,fingerprint,status,created_at,created_by,actor_kind)
         SELECT id,'main','head','src/main.rs',3,3,'bug','high','Example','needle in description',
                'fixture','fixed',now(),owner_id,'human' FROM fullrepo_repositories",
    ).execute(&server.state.pool).await.unwrap();

    let (repo, head, pull_id) = repo;
    let checks = tokio::task::spawn_blocking(move || {
        let all = repo.get("/search").query("q", "needle").send().ok();
        let page_fields = || {
            vec![
                ("total", T::Int),
                ("offset", T::Int),
                ("limit", T::Int),
                ("hasMore", T::Bool),
                ("items", arr(T::Any)),
            ]
        };
        assert_shape(
            &all,
            &obj(vec![
                ("query", T::Str),
                ("type", T::Str),
                ("ref", T::Str),
                ("commit", T::Str),
                (
                    "index",
                    obj(vec![
                        ("pending", T::Int),
                        (
                            "skipped",
                            obj(vec![
                                ("binary", T::Int),
                                ("tooLarge", T::Int),
                                ("error", T::Int),
                                ("generated", T::Int),
                            ]),
                        ),
                        (
                            "skippedPaths",
                            arr(obj(vec![("path", T::Str), ("reason", T::Str)])),
                        ),
                        ("maxFileBytes", T::Int),
                    ]),
                ),
                (
                    "code",
                    obj(page_fields()
                        .into_iter()
                        .chain([("truncated", T::Bool)])
                        .collect()),
                ),
                ("path", obj(page_fields())),
                ("symbol", obj(page_fields())),
                ("docs", obj(page_fields())),
                ("commits", obj(page_fields())),
                ("findings", obj(page_fields())),
                ("pulls", obj(page_fields())),
                ("tasks", obj(page_fields())),
                ("releases", obj(page_fields())),
            ]),
        );
        assert_eq!(all["docs"]["total"], 3);
        assert_eq!(all["docs"]["limit"], 5);
        let search = |q: &str, kind: &str| repo.get("/search").query("q", q).query("type", kind);
        for section in ["docs", "context", "reports"] {
            let docs = search("needle", "docs")
                .query("section", section)
                .query("exact", "true")
                .send()
                .ok();
            assert_eq!(docs["docs"]["total"], 1);
            let item = &docs["docs"]["items"][0];
            assert_eq!(item["section"], section);
            assert!(item.get("content").is_none());
            if section == "docs" {
                assert_eq!(item["snippet"], "A needle here");
            }
        }
        assert_eq!(all["commits"]["total"], 2);
        assert_shape(
            &all["commits"]["items"][0],
            &obj(vec![
                ("id", T::Str),
                ("branch", T::Str),
                ("message", T::Str),
                ("createdAt", T::Dt),
            ]),
        );
        assert_eq!(all["commits"]["items"][0]["branch"], "topic");
        let commits = search("needle", "commits")
            .query("branch", "main")
            .send()
            .ok();
        assert_eq!(commits["commits"]["total"], 1);
        assert_eq!(commits["commits"]["items"][0]["id"], head);
        let first = search("needle", "commits").query("limit", "1").send().ok();
        assert_eq!(first["commits"]["hasMore"], true);
        let past = search("needle", "commits")
            .query("offset", "100")
            .send()
            .ok();
        assert_eq!(
            past["commits"],
            json!({"total":2,"offset":100,"limit":20,"hasMore":false,"items":[]})
        );
        assert_eq!(all["findings"]["items"][0]["status"], "fixed");
        assert_eq!(all["findings"]["items"][0]["lineStart"], 3);
        assert_eq!(all["findings"]["items"][0]["commitId"], "head");
        assert_eq!(
            search("needle", "findings")
                .query("branch", "topic")
                .send()
                .ok()["findings"]["total"],
            0
        );
        assert_eq!(
            search("needle", "findings")
                .query("branch", "main")
                .send()
                .ok()["findings"]["total"],
            1
        );
        let findings = repo
            .get("/search")
            .query("q", "needle")
            .query("type", "findings")
            .query("path", "other/")
            .send()
            .ok();
        assert_eq!(findings["findings"]["total"], 0);
        assert!(findings.get("code").is_none());
        assert_eq!(all["pulls"]["items"][0]["id"], pull_id);
        for (q, branch) in [
            (format!("#{pull_id}"), "main"),
            (pull_id.to_string(), "topic"),
        ] {
            let pulls = search(&q, "pulls").query("branch", branch).send().ok();
            assert_eq!(pulls["pulls"]["total"], 1);
            let item = &pulls["pulls"]["items"][0];
            assert_eq!(item["id"], pull_id);
            assert_eq!(item["sourceBranch"], "topic");
            assert_eq!(item["targetBranch"], "main");
            assert!(item.get("number").is_none());
        }
        assert_eq!(
            search("needle", "pulls")
                .query("branch", "elsewhere")
                .send()
                .ok()["pulls"]["total"],
            0
        );
        assert_eq!(all["tasks"]["total"], 1);
        assert_eq!(all["tasks"]["items"][0]["taskRef"], "NEEDLE-12");
        assert_eq!(all["tasks"]["items"][0]["tokens"], 2);
        assert_eq!(all["tasks"]["items"][0]["finished"], true);
        assert_eq!(all["tasks"]["items"][0]["finishStatus"], "done");
        assert_eq!(all["releases"]["total"], 1);
        let release = &all["releases"]["items"][0];
        assert_eq!(release["version"], "1.2.3");
        assert_eq!(release["versionType"], "MINOR");
        assert_eq!(release["commitId"], head);
        assert_eq!(release["message"], "First line");
        assert_eq!(
            search("1.2.3", "releases").send().ok()["releases"]["total"],
            1
        );
    })
    .await;
    let audit: Vec<(String, Value)> = sqlx::query_as(
        "SELECT target,details FROM fullrepo_audit_events WHERE action='search' ORDER BY id",
    )
    .fetch_all(&server.state.pool)
    .await
    .unwrap();
    server.close().await;
    checks.unwrap();
    assert_eq!(audit.len(), 14);
    assert_eq!(
        audit[0],
        ("/search".into(), json!({"type":"all","ref":"main"}))
    );
    for (target, details) in audit {
        assert_eq!(target, "/search");
        assert_eq!(details, json!({"type":details["type"],"ref":"main"}));
        assert!(!details.to_string().contains("needle"));
    }
}

#[tokio::test]
async fn slow_search_returns_a_search_timeout() {
    let server = Server::start_config(|config| config.fullrepo.search.timeout_ms = 100).await;
    let http = Http::new(&server);
    let repo = tokio::task::spawn_blocking(move || http.new_repo())
        .await
        .unwrap();
    let mut lock = server.state.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE fullrepo_search_blobs IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();
    let response =
        tokio::task::spawn_blocking(move || repo.get("/search").query("q", "example").send())
            .await
            .unwrap();
    lock.rollback().await.unwrap();
    server.close().await;
    expect_error(response, 400, "search_timeout");
}

#[tokio::test]
async fn search_escapes_literals_and_isolates_shared_hashes_and_task_tokens() {
    let server = Server::start().await;
    let http = Http::new(&server);
    let (repo, other, token) = tokio::task::spawn_blocking(move || {
        let repo = http.new_repo();
        let other = http.new_repo_for(&repo.owner, json!({}));
        let shared = b"fn SharedSymbol() {}\n// rate%_ ' OR true -- \\ (C++)";
        push1(
            &repo,
            "main",
            None,
            "local",
            &[
                ("local.rs", shared),
                ("decoys.rs", b"// rateXY OR charge OR false -- Cxx"),
            ],
        );
        push1(
            &other,
            "main",
            None,
            "remote",
            &[
                ("foreign.rs", shared),
                ("foreign-extra.rs", b"fn SharedSymbolElsewhere() {}"),
            ],
        );
        repo.post(
            "/docs",
            &json!({"title":"Literal guide","content":std::str::from_utf8(shared).unwrap()}),
        )
        .send()
        .expect(201);
        repo.post(
            "/docs",
            &json!({"title":"Decoy guide","content":"rateXY OR charge and Cxx"}),
        )
        .send()
        .expect(201);
        let token = repo
            .post(
                "/task-tokens",
                &json!({"name":"scoped","writablePaths":["src/"]}),
            )
            .send()
            .expect(201)
            .json();
        let auth = Auth::Bearer(token["token"].as_str().unwrap().to_owned());
        (repo, other, auth)
    })
    .await
    .unwrap();
    assert_eq!(index_pending(&server.state).await.unwrap(), 4);
    let checks = tokio::task::spawn_blocking(move || {
        let search = |q: &str, kind: &str| repo.get("/search").query("q", q).query("type", kind);
        for q in ["%", "_", "'", "\\", "rate%_", "' OR true --", "(C++)"] {
            for kind in ["code", "docs"] {
                let found = search(q, kind).send().ok();
                assert_eq!(found[kind]["total"], 1, "{kind}: {q}");
                assert_eq!(
                    found[kind]["items"][0][if kind == "code" { "path" } else { "title" }],
                    if kind == "code" {
                        "local.rs"
                    } else {
                        "Literal guide"
                    }
                );
            }
        }
        for kind in ["code", "docs"] {
            let found = search("(C++)", kind).query("exact", "true").send().ok();
            assert_eq!(found[kind]["total"], 1);
        }
        for kind in ["code", "symbol"] {
            let local = search("SharedSymbol", kind).auth(&token).send().ok();
            assert_eq!(local[kind]["total"], 1);
            assert_eq!(local[kind]["items"][0]["path"], "local.rs");
            let remote = other
                .get("/search")
                .query("q", "SharedSymbol")
                .query("type", kind)
                .send()
                .ok();
            assert_eq!(remote[kind]["total"], 2);
            assert!(remote[kind]["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item["path"] != "local.rs"));
        }
        let denied = other.get("/info").auth(&token).send().expect(403).json();
        let found = other
            .get("/search")
            .query("q", "SharedSymbol")
            .auth(&token)
            .send()
            .expect(403)
            .json();
        assert_eq!(found["error"], denied["error"]);
    })
    .await;
    server.close().await;
    checks.unwrap();
}

fn push_text_files(repo: &Repo, files: &[(String, String)]) {
    let files: Vec<_> = files
        .iter()
        .map(|(path, body)| (path.as_str(), body.as_bytes()))
        .collect();
    push1(repo, "main", None, "search fixture", &files);
}

#[tokio::test]
async fn expensive_nested_regex_is_bounded_by_statement_timeout() {
    let server = Server::start_config(|config| config.fullrepo.search.timeout_ms = 10).await;
    let http = Http::new(&server);
    let repo = tokio::task::spawn_blocking(move || {
        let repo = http.new_repo();
        let prefix = "a".repeat(256 * 1024);
        let files: Vec<_> = (0..96)
            .map(|i| (format!("{i}.txt"), format!("{prefix}d{i}")))
            .collect();
        push_text_files(&repo, &files);
        repo
    })
    .await
    .unwrap();
    assert_eq!(index_pending(&server.state).await.unwrap(), 96);

    let request = tokio::task::spawn_blocking(move || {
        // A near miss without a fixed trailing trigram, across 24 MiB of indexed text.
        repo.get("/search")
            .query("q", "^(a+)+[bc]")
            .query("type", "code")
            .query("mode", "regex")
            .send()
    });
    let response = tokio::time::timeout(Duration::from_secs(5), request).await;
    server.close().await;
    expect_error(
        response.expect("regex search hung").unwrap(),
        400,
        "search_timeout",
    );
}

fn integer_setting(name: &str, default: usize) -> usize {
    match std::env::var(name) {
        Ok(value) => value
            .parse::<usize>()
            .unwrap_or_else(|_| panic!("{name} must be an unsigned integer")),
        Err(std::env::VarError::NotPresent) => default,
        Err(error) => panic!("{name}: {error}"),
    }
}

fn bench_setting(name: &str, default: usize) -> usize {
    let value = integer_setting(name, default);
    assert!(value > 0, "{name} must be a positive integer");
    value
}

const BENCH_PATH: &str = "src/benchmark_needle.rs";

async fn seed_benchmark(server: &Server, file_count: usize) -> (Repo, Cm) {
    let http = Http::new(server);
    let base = server.state.config.fullrepo.storage.local.base_path.clone();
    let (repo, commit, hashes, storage_paths, sizes) = tokio::task::spawn_blocking(move || {
        let repo = http.new_repo();
        let files: Vec<_> = (0..file_count)
            .map(|i| {
                let path = if i == 0 {
                    BENCH_PATH.to_owned()
                } else {
                    format!("src/service_{i:05}.rs")
                };
                let function = if i == 0 {
                    "benchmark_needle".to_owned()
                } else {
                    format!("reconcile_batch_{i}")
                };
                let content = format!(
                    r#"use std::collections::BTreeMap;

struct LedgerEntry{i} {{
    account: String,
    amount: i64,
    settled: bool,
}}

// Reconcile settled entries for a batch without touching unsettled accounts.
fn {function}(entries: &[LedgerEntry{i}]) -> BTreeMap<&str, i64> {{
    let mut totals = BTreeMap::new();
    for entry in entries.iter().filter(|entry| entry.settled) {{
        *totals.entry(entry.account.as_str()).or_default() += entry.amount;
    }}
    totals
}}

fn calculate_balance_{i}(opening: i64, adjustment: i64) -> Option<i64> {{
    opening.checked_add(adjustment)
}}

const LEDGER_BATCH_{i}: usize = 128;
"#
                );
                (path, content)
            })
            .collect();
        let files: Vec<_> = files
            .iter()
            .map(|(path, body)| (path.as_str(), body.as_bytes()))
            .collect();
        let mut commit = make_commit(None, None, "benchmark snapshot", "main", &files);
        let mut hashes = Vec::with_capacity(file_count);
        let mut storage_paths = Vec::with_capacity(file_count);
        let mut sizes = Vec::with_capacity(file_count);
        let mut directories = std::collections::HashSet::new();
        // Populate the test store without the durability cost of uploading each fixture.
        for (hash, bytes) in std::mem::take(&mut commit.blobs) {
            let relative = format!("benchmark/{}/{}/{}", repo.key, &hash[..2], &hash[2..]);
            let path = base.join(&relative);
            let parent = path.parent().unwrap();
            if directories.insert(parent.to_owned()) {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(path, &bytes).unwrap();
            hashes.push(hash);
            storage_paths.push(relative);
            sizes.push(bytes.len() as i64);
        }
        (repo, commit, hashes, storage_paths, sizes)
    })
    .await
    .unwrap();
    let repo_id: i64 = sqlx::query_scalar("SELECT id FROM fullrepo_repositories WHERE repo_key=$1")
        .bind(&repo.key)
        .fetch_one(&server.state.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO fullrepo_blobs
         (repository_id,hash,storage_type,storage_path,content_type,content_size,created_at)
         SELECT $1,hash,'LOCAL',storage_path,'application/octet-stream',content_size,now()
         FROM unnest($2::text[],$3::text[],$4::bigint[]) AS seed(hash,storage_path,content_size)",
    )
    .bind(repo_id)
    .bind(hashes)
    .bind(storage_paths)
    .bind(&sizes)
    .execute(&server.state.pool)
    .await
    .unwrap();
    tokio::task::spawn_blocking(move || {
        push_ok(&repo, "main", None, &[&commit]);
        (repo, commit)
    })
    .await
    .unwrap()
}

type BenchSearch = (&'static str, &'static str, &'static str, &'static str);

const BENCH_SEARCHES: [BenchSearch; 5] = [
    ("code_text", "code", "text", "benchmark_needle"),
    ("code_regex", "code", "regex", "^fn benchmark_needle"),
    ("symbol", "symbol", "text", "benchmark_needle"),
    ("path", "path", "text", "benchmark_needle"),
    ("all", "all", "text", "benchmark_needle"),
];
const SNAPSHOT_SEARCHES: [BenchSearch; 3] =
    [BENCH_SEARCHES[0], BENCH_SEARCHES[3], BENCH_SEARCHES[2]];
const MIXED_PUSHES: usize = 20;
const MIXED_FILES: usize = 200;
const SAMPLE_MS: u64 = 250;

fn bench_enabled(name: &str) -> bool {
    match std::env::var(name) {
        Ok(value) if value == "0" => false,
        Ok(value) if value == "1" => true,
        Err(std::env::VarError::NotPresent) => true,
        _ => panic!("{name} must be 0 or 1"),
    }
}

fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

struct BenchSample {
    elapsed: Duration,
    outcome: String,
}

fn bench_http(request: ureq::Request, body: Option<&[u8]>) -> BenchSample {
    let started = Instant::now();
    let result = match body {
        Some(bytes) => request.send_bytes(bytes),
        None => request.call(),
    };
    let outcome = match result {
        Ok(response) | Err(ureq::Error::Status(_, response)) => {
            let status = response.status();
            let body = std::io::copy(&mut response.into_reader(), &mut std::io::sink());
            if !(200..300).contains(&status) {
                format!("http_{status}")
            } else if body.is_err() {
                "transport_error".into()
            } else {
                "ok".into()
            }
        }
        Err(ureq::Error::Transport(_)) => "transport_error".into(),
    };
    BenchSample {
        elapsed: started.elapsed(),
        outcome,
    }
}

fn bench_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(Duration::from_secs(30))
        .build()
}

fn bench_search(
    agent: &ureq::Agent,
    endpoint: &str,
    token: &str,
    reference: &str,
    search: BenchSearch,
) -> BenchSample {
    bench_http(
        search_request(agent, endpoint, token, reference, search),
        None,
    )
}

fn search_request(
    agent: &ureq::Agent,
    endpoint: &str,
    token: &str,
    reference: &str,
    (_, kind, mode, term): BenchSearch,
) -> ureq::Request {
    agent
        .get(endpoint)
        .set("Authorization", token)
        .query("type", kind)
        .query("mode", mode)
        .query("q", term)
        .query("ref", reference)
}

fn bench_latency(samples: &[BenchSample]) -> Value {
    let mut times = samples.iter().map(|s| s.elapsed).collect::<Vec<_>>();
    times.sort_unstable();
    let percentile = |pct: usize| {
        times
            .get((times.len() * pct).div_ceil(100).saturating_sub(1))
            .map(|&duration| millis(duration))
    };
    let mut errors = BTreeMap::new();
    for sample in samples.iter().filter(|s| s.outcome != "ok") {
        *errors.entry(&sample.outcome).or_insert(0) += 1;
    }
    let error_count: usize = errors.values().sum();
    json!({
        "requests": samples.len(),
        "p50_ms": percentile(50),
        "p95_ms": percentile(95),
        "p99_ms": percentile(99),
        "max_ms": times.last().map(|&duration| millis(duration)),
        "error_count": error_count,
        "error_rate": (!samples.is_empty()).then(|| error_count as f64 / samples.len() as f64),
        "errors": errors,
    })
}

fn bench_search_report(searches: &[BenchSearch], samples: &[Vec<BenchSample>]) -> Value {
    searches
        .iter()
        .zip(samples)
        .map(|((label, ..), samples)| (label.to_string(), bench_latency(samples)))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

async fn bench_clients(
    repo: &Repo,
    references: &[&str],
    searches: &'static [BenchSearch],
    users: usize,
    rounds: usize,
    writer: Option<(Arc<Notify>, watch::Receiver<bool>)>,
) -> Value {
    let endpoint = format!("{}{}", repo.http.base(), repo.api("/search"));
    let token = format!("Bearer {}", repo.owner.access);
    let started = Instant::now();
    let (ready, done) = writer.unzip();
    let references = references.iter().map(|&r| r.to_owned()).collect::<Vec<_>>();
    let samples = tokio::task::spawn_blocking(move || {
        // Keep blocking HTTP clients off Tokio's blocking pool, which the indexer uses.
        let start = Barrier::new(users);
        std::thread::scope(|scope| {
            let jobs = (0..users)
                .map(|client| {
                    let (endpoint, token, references, done) =
                        (&endpoint, &token, &references, &done);
                    let (ready, start) = (&ready, &start);
                    scope.spawn(move || {
                        let agent = bench_agent();
                        let mut rng = StdRng::seed_from_u64(client as u64);
                        start.wait();
                        if let Some(ready) = ready.as_ref().filter(|_| client == 0) {
                            ready.notify_one();
                        }
                        let mut timings = searches
                            .iter()
                            .map(|_| Vec::with_capacity(rounds))
                            .collect::<Vec<_>>();
                        let mut completed = 0;
                        while completed < rounds
                            || done.as_ref().is_some_and(|done| !*done.borrow())
                        {
                            for (sample, &search) in timings.iter_mut().zip(searches) {
                                let reference = references.choose(&mut rng).unwrap();
                                sample
                                    .push(bench_search(&agent, endpoint, token, reference, search));
                            }
                            completed += 1;
                        }
                        timings
                    })
                })
                .collect::<Vec<_>>();
            let mut samples = searches.iter().map(|_| Vec::new()).collect::<Vec<_>>();
            for job in jobs {
                for (combined, client) in samples.iter_mut().zip(job.join().unwrap()) {
                    combined.extend(client);
                }
            }
            samples
        })
    })
    .await
    .unwrap();
    let elapsed = started.elapsed().as_secs_f64();
    let requests: usize = samples.iter().map(Vec::len).sum();
    json!({
        "search": bench_search_report(searches, &samples),
        "requests": requests,
        "requests_per_second": requests as f64 / elapsed,
        "elapsed_seconds": elapsed,
    })
}

/// Push payloads describe complete snapshots. Retain unchanged paths and recompute the commit ID.
fn bench_commit(base: &Cm, branch: &str, message: &str, changes: &[(&str, &[u8])]) -> Cm {
    let mut commit = make_commit(Some(&base.id), None, message, branch, changes);
    let mut files: BTreeMap<String, String> =
        serde_json::from_value(base.json["files"].clone()).unwrap();
    let changed: BTreeMap<String, String> =
        serde_json::from_value(commit.json["files"].take()).unwrap();
    files.extend(changed);
    let timestamp = commit.json["timestamp"].as_str().unwrap();
    commit.id = commit_id(Some(&base.id), None, message, timestamp, &files);
    commit.json["id"] = json!(commit.id);
    commit.json["files"] = json!(files);
    commit
}

async fn bench_index_all(state: &AppState) -> anyhow::Result<usize> {
    let mut total = 0;
    loop {
        let count = index_pending(state).await?;
        if count == 0 {
            return Ok(total);
        }
        total += count;
    }
}

async fn push_snapshot_history(
    repo: Repo,
    mut head: Cm,
    commits: usize,
    files_per_commit: usize,
) -> (Repo, Cm, Vec<String>) {
    tokio::task::spawn_blocking(move || {
        let mut refs = Vec::with_capacity(commits);
        for version in 0..commits {
            let needle = format!("fn benchmark_needle_{version}() {{}}\n");
            let service = format!("fn benchmark_needle_service_{version}() {{}}\n");
            let changes = [
                (BENCH_PATH, needle.as_bytes()),
                ("src/service_00001.rs", service.as_bytes()),
            ];
            let next = bench_commit(
                &head,
                "main",
                &format!("snapshot cache fixture {version}"),
                &changes[..files_per_commit],
            );
            push_ok(&repo, "main", Some(&head.id), &[&next]);
            refs.push(next.id.clone());
            head = next;
        }
        (repo, head, refs)
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn snapshot_cache_concurrent_searches() {
    const CHILD: &str = "FULLREPO_SNAPSHOT_CACHE_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        // The live-bytes gauge is process-wide. Run alone without serializing the suite.
        let output = tokio::time::timeout(
            Duration::from_secs(90),
            tokio::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "snapshot_cache_concurrent_searches"])
                .env(CHILD, "1")
                .kill_on_drop(true)
                .output(),
        )
        .await
        .expect("concurrent snapshot cache test exceeded 90 seconds")
        .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        return;
    }

    const FILES: usize = 300;
    const COMMITS: usize = 8;
    const CLIENTS: usize = 16;
    const SEARCHES: usize = 10;
    const MAX_BYTES: usize = 200 * 1024;
    let server = Server::start_config(|config| {
        let limits = &mut config.fullrepo.search.snapshot_cache;
        limits.max_entries = 2;
        limits.max_bytes = MAX_BYTES;
        limits.max_concurrent_builds = 2;
    })
    .await;
    let (repo, initial) = seed_benchmark(&server, FILES).await;
    let (repo, _, refs) = push_snapshot_history(repo, initial, COMMITS, 2).await;
    assert_eq!(
        bench_index_all(&server.state).await.unwrap(),
        FILES + 2 * COMMITS
    );

    // Serve the same repository and credentials through a second router with its own cache.
    let mut config = (*server.state.config).clone();
    config.fullrepo.search.snapshot_cache.max_entries = 0;
    let uncached = AppState::new(server.state.pool.clone(), config)
        .unwrap()
        .router()
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let uncached_endpoint = format!(
        "http://{}{}",
        listener.local_addr().unwrap(),
        repo.api("/search")
    );
    let uncached_server = tokio::spawn(async move {
        axum::serve(
            listener,
            uncached.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let metrics = tokio::task::spawn_blocking(move || {
        let endpoint = format!("{}{}", repo.http.base(), repo.api("/search"));
        let token = format!("Bearer {}", repo.owner.access);
        let search =
            |agent: &ureq::Agent, endpoint: &str, reference: &str, query: BenchSearch| -> Value {
                search_request(agent, endpoint, &token, reference, query)
                    .call()
                    .unwrap_or_else(|error| panic!("{} search at {reference}: {error}", query.0))
                    .into_json()
                    .unwrap()
            };
        let agent = bench_agent();
        let expected: Vec<_> = refs
            .iter()
            .map(|reference| {
                SNAPSHOT_SEARCHES.map(|query| {
                    let response = search(&agent, &uncached_endpoint, reference, query);
                    assert_eq!(response["commit"], *reference);
                    assert_eq!(response["index"]["pending"], 0);
                    assert!(response[query.1]["total"].as_u64().unwrap() > 0);
                    response
                })
            })
            .collect();

        let start = Barrier::new(CLIENTS);
        std::thread::scope(|scope| {
            for client in 0..CLIENTS {
                let (start, endpoint, refs, expected, search) =
                    (&start, &endpoint, &refs, &expected, &search);
                scope.spawn(move || {
                    let mut rng = StdRng::seed_from_u64(client as u64);
                    let mut order: Vec<_> = (0..COMMITS).collect();
                    order.shuffle(&mut rng);
                    order.extend((COMMITS..SEARCHES).map(|_| rng.gen_range(0..COMMITS)));
                    let agent = bench_agent();
                    start.wait();
                    for commit in order {
                        let kind = rng.gen_range(0..SNAPSHOT_SEARCHES.len());
                        let query = SNAPSHOT_SEARCHES[kind];
                        assert_eq!(
                            search(&agent, endpoint, &refs[commit], query),
                            expected[commit][kind],
                            "client {client}, {} search at {}",
                            query.0,
                            refs[commit],
                        );
                    }
                });
            }
        });
        repo.http
            .req("GET", SNAPSHOT_CACHE_ENDPOINT)
            .auth(&repo.owner.jwt())
            .send()
            .expect(403);
        snapshot_cache_metrics(&repo.http, &snapshot_cache_admin(&repo.http))
    })
    .await;
    uncached_server.abort();
    let _ = uncached_server.await;
    server.close().await;
    let metrics = metrics.unwrap();
    assert_eq!(
        metric(&metrics, "live_bytes"),
        metric(&metrics, "cached_bytes"),
        "{metrics}"
    );
    assert!(metric(&metrics, "entries") <= 2, "{metrics}");
    assert!(
        metric(&metrics, "cached_bytes") <= MAX_BYTES as u64,
        "{metrics}"
    );
    for counter in ["evictions", "misses", "hits"] {
        assert!(metric(&metrics, counter) > 0, "{metrics}");
    }
}

async fn bench_cold_refs(repo: Repo, initial: Cm) -> (Repo, Cm, Vec<String>) {
    tokio::task::spawn_blocking(move || {
        let mut refs = vec![initial.id.clone()];
        let mut head = initial;
        // One equivalent but distinct commit per kind keeps the snapshot cache cold for each.
        for i in 1..BENCH_SEARCHES.len() {
            let next = bench_commit(&head, "main", &format!("benchmark cold snapshot {i}"), &[]);
            push_ok(&repo, "main", Some(&head.id), &[&next]);
            refs.push(next.id.clone());
            head = next;
        }
        (repo, head, refs)
    })
    .await
    .unwrap()
}

fn bench_mixed_writer(repo: &Repo, mut head: Cm) -> (Vec<BenchSample>, Option<Instant>) {
    let agent = bench_agent();
    let Auth::Basic(user, pat) = repo.auth() else {
        unreachable!("benchmark push uses the repository owner's PAT");
    };
    let auth = format!("Basic {}", b64(format!("{user}:{pat}").as_bytes()));
    let upload_url = format!("{}{}", repo.http.base(), repo.sync("/objects/upload"));
    let push_url = format!("{}{}", repo.http.base(), repo.sync("/push"));
    let mut pushes = Vec::with_capacity(MIXED_PUSHES);
    let mut last_success = None;
    for i in 0..MIXED_PUSHES {
        let changes = (0..MIXED_FILES)
            .map(|j| {
                (
                    format!("src/mixed_{j:03}.rs"),
                    format!("fn mixed_{i:02}_{j:03}() {{}}\n"),
                )
            })
            .collect::<Vec<_>>();
        let files = changes
            .iter()
            .map(|(path, body)| (path.as_str(), body.as_bytes()))
            .collect::<Vec<_>>();
        let commit = bench_commit(&head, "main", "benchmark mixed push", &files);
        let blobs = commit.blobs.values().map(Vec::as_slice).collect::<Vec<_>>();
        let pack = pack_zst(&blobs);
        let payload = serde_json::to_vec(&json!({
            "branch": "main", "expectedHead": head.id, "newHead": commit.id, "commits": [&commit.json],
        }))
        .unwrap();
        let started = Instant::now();
        let upload = bench_http(
            agent
                .post(&upload_url)
                .set("Authorization", &auth)
                .set("Content-Type", "application/x-fullrepo-pack"),
            Some(&pack),
        );
        let outcome = if upload.outcome == "ok" {
            let push = bench_http(
                agent
                    .post(&push_url)
                    .set("Authorization", &auth)
                    .set("Content-Type", "application/json"),
                Some(&payload),
            );
            if push.outcome == "ok" {
                last_success = Some(Instant::now());
                head = commit;
            }
            push.outcome
        } else {
            format!("upload_{}", upload.outcome)
        };
        pushes.push(BenchSample {
            elapsed: started.elapsed(),
            outcome,
        });
    }
    (pushes, last_success)
}

async fn bench_mixed(
    repo: Arc<Repo>,
    head: Cm,
    state: &AppState,
    users: usize,
    rounds: usize,
) -> Value {
    let (done, finished) = watch::channel(false);
    let ready = Arc::new(Notify::new());
    let writer = async {
        ready.notified().await;
        let result = tokio::task::spawn_blocking({
            let repo = repo.clone();
            move || bench_mixed_writer(&repo, head)
        })
        .await;
        done.send_replace(true);
        result.unwrap()
    };
    let mut indexed = 0;
    let mut index_errors = 0;
    let indexer = async {
        loop {
            // Only accept an empty batch started after the writer signaled completion.
            let writer_done = *finished.borrow();
            match index_pending(state).await {
                Ok(0) if writer_done => return Instant::now(),
                Ok(0) => {}
                Ok(count) => {
                    indexed += count;
                    continue;
                }
                Err(_) => index_errors += 1,
            }
            tokio::time::sleep(Duration::from_millis(
                state.config.fullrepo.search.interval_ms,
            ))
            .await;
        }
    };
    let drain = async {
        let mut finished = finished.clone();
        tokio::pin!(indexer);
        tokio::select! {
            result = &mut indexer => Some(result),
            _ = finished.wait_for(|done| *done) => {
                tokio::time::timeout(Duration::from_secs(120), &mut indexer).await.ok()
            }
        }
    };
    let (mut search, (pushes, last_success), drain) = tokio::join!(
        bench_clients(
            &repo,
            &["main"],
            &BENCH_SEARCHES,
            users,
            rounds,
            Some((ready.clone(), finished.clone()))
        ),
        writer,
        drain,
    );
    search["push"] = bench_latency(&pushes);
    search["index_drain_ms"] = json!(drain
        .zip(last_success)
        .map(|(empty, last)| millis(empty - last)));
    search["indexed_blobs"] = json!(indexed);
    search["index_errors"] = json!(index_errors);
    search["index_drain_timed_out"] = json!(drain.is_none());
    search
}

#[derive(Default)]
struct BenchGauge {
    samples: usize,
    sum: f64,
    peak: f64,
}

impl BenchGauge {
    fn record(&mut self, value: f64) {
        self.samples += 1;
        self.sum += value;
        self.peak = self.peak.max(value);
    }

    fn report(&self) -> Value {
        json!({
            "samples": self.samples,
            "peak": (self.samples > 0).then_some(self.peak),
            "average": (self.samples > 0).then(|| self.sum / self.samples as f64),
        })
    }
}

async fn bench_process() -> Option<(f64, f64)> {
    let output = tokio::process::Command::new("ps")
        .args(["-o", "rss=", "-o", "%cpu=", "-p"])
        .arg(std::process::id().to_string())
        .env("LC_ALL", "C")
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let output = std::str::from_utf8(&output.stdout).ok()?;
    let mut values = output.split_whitespace();
    let rss_kib: f64 = values.next()?.parse().ok()?;
    let cpu_pct: f64 = values.next()?.parse().ok()?;
    Some((rss_kib / 1024.0, cpu_pct))
}

async fn bench_cache_metrics(http: &Http, admin: &Auth) -> Value {
    let (http, admin) = (http.clone(), admin.clone());
    tokio::task::spawn_blocking(move || snapshot_cache_metrics(&http, &admin))
        .await
        .unwrap()
}

async fn bench_sample_cache(
    http: &Http,
    admin: &Auth,
    before: &Value,
    mut done: watch::Receiver<bool>,
) -> Value {
    const GAUGES: [&str; 4] = ["entries", "cached_bytes", "live_bytes", "builds_waiting"];
    let mut peaks = GAUGES.map(|key| metric(before, key));
    let mut rss = BenchGauge::default();
    let mut interval = tokio::time::interval(Duration::from_millis(SAMPLE_MS));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let after = loop {
        let finished = tokio::select! {
            biased;
            _ = done.wait_for(|done| *done) => true,
            _ = interval.tick() => false,
        };
        let (metrics, process) = tokio::join!(bench_cache_metrics(http, admin), bench_process());
        if let Some((rss_mib, _)) = process {
            rss.record(rss_mib);
        }
        for (key, peak) in GAUGES.into_iter().zip(&mut peaks) {
            *peak = (*peak).max(metric(&metrics, key));
        }
        if finished {
            break metrics;
        }
    };
    let deltas = ["hits", "misses", "evictions", "oversize_rejections"]
        .into_iter()
        .map(|key| (key, metric(&after, key) - metric(before, key)))
        .collect::<BTreeMap<_, _>>();
    let limits = ["max_entries", "max_bytes", "max_concurrent_builds"]
        .into_iter()
        .map(|key| (key, metric(before, key)))
        .collect::<BTreeMap<_, _>>();
    json!({
        "rss_mib": rss.report(),
        "cache_peaks": GAUGES.into_iter().zip(peaks).collect::<BTreeMap<_, _>>(),
        "cache_deltas": deltas,
        "cache_limits": limits,
    })
}

async fn bench_snapshot_history(
    server: &Server,
    repo: &Repo,
    refs: &[String],
    users: usize,
    rounds: usize,
) -> Value {
    let http = Http::new(server);
    let admin = tokio::task::spawn_blocking({
        let http = http.clone();
        move || snapshot_cache_admin(&http)
    })
    .await
    .unwrap();
    let before = bench_cache_metrics(&http, &admin).await;
    let (stop, done) = watch::channel(false);
    let references: Vec<_> = refs.iter().map(String::as_str).collect();
    let workload = async {
        let result =
            bench_clients(repo, &references, &SNAPSHOT_SEARCHES, users, rounds, None).await;
        stop.send_replace(true);
        result
    };
    let (mut result, resources) =
        tokio::join!(workload, bench_sample_cache(&http, &admin, &before, done));
    result["resources"] = resources;
    result
}

async fn bench_sampler(
    pool: &PgPool,
    observer: &mut PgConnection,
    mut done: watch::Receiver<bool>,
) -> Value {
    let mut rss = BenchGauge::default();
    let mut cpu = BenchGauge::default();
    let mut size = BenchGauge::default();
    let mut idle = BenchGauge::default();
    let mut activity = BenchGauge::default();
    let mut interval = tokio::time::interval(Duration::from_millis(SAMPLE_MS));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    interval.tick().await;
    loop {
        size.record(f64::from(pool.size()));
        idle.record(pool.num_idle() as f64);
        let connections: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity
             WHERE datname=current_database() AND pid<>pg_backend_pid() AND backend_type='client backend'",
        )
        .fetch_one(&mut *observer)
        .await
        .unwrap();
        activity.record(connections as f64);
        if let Some((rss_mib, cpu_pct)) = bench_process().await {
            rss.record(rss_mib);
            cpu.record(cpu_pct);
        }
        tokio::select! {
            biased;
            _ = done.wait_for(|done| *done) => break,
            _ = interval.tick() => {}
        }
    }
    json!({
        "rss_mib": rss.report(),
        "cpu_pct": cpu.report(),
        "pool_size": size.report(),
        "pool_idle": idle.report(),
        "pg_activity_connections": activity.report(),
    })
}

async fn bench_db_stats(observer: &mut PgConnection) -> (i64, i64, i64) {
    sqlx::query_as(
        "SELECT blks_read, blks_hit, temp_bytes FROM pg_stat_database WHERE datname=current_database()",
    )
    .fetch_one(observer)
    .await
    .unwrap()
}

async fn bench_flush_stats(pool: &PgPool, observer: &mut PgConnection) {
    let can_flush: bool = sqlx::query_scalar(
        "SELECT coalesce(has_function_privilege(
            to_regprocedure('pg_stat_force_next_flush()'), 'EXECUTE'), false)",
    )
    .fetch_one(observer)
    .await
    .unwrap();
    if can_flush {
        // Hold the acquired connections so every worker backend flushes once at the boundary.
        let mut connections = Vec::new();
        for _ in 0..pool.size() {
            let mut conn = pool.acquire().await.unwrap();
            sqlx::query("SELECT pg_stat_force_next_flush()")
                .execute(&mut *conn)
                .await
                .unwrap();
            connections.push(conn);
        }
    } else {
        // Older PostgreSQL versions publish cumulative stats asynchronously.
        tokio::time::sleep(Duration::from_millis(1100)).await;
    }
}

async fn bench_phase<T>(pool: &PgPool, work: impl Future<Output = T>) -> (T, Value) {
    // This connection does not occupy a server-pool slot during the workload.
    let mut observer = PgConnection::connect_with(&pool.connect_options())
        .await
        .unwrap();
    bench_flush_stats(pool, &mut observer).await;
    let before = bench_db_stats(&mut observer).await;
    let (stop, done) = watch::channel(false);
    let workload = async {
        let started = Instant::now();
        let result = work.await;
        stop.send_replace(true);
        (result, started.elapsed())
    };
    let (mut resources, (result, elapsed)) =
        tokio::join!(bench_sampler(pool, &mut observer, done), workload);
    bench_flush_stats(pool, &mut observer).await;
    let after = bench_db_stats(&mut observer).await;
    resources["elapsed_seconds"] = json!(elapsed.as_secs_f64());
    resources["pg_stat_database_delta"] = json!({
        "blks_read": after.0 - before.0,
        "blks_hit": after.1 - before.1,
        "temp_bytes": after.2 - before.2,
    });
    (result, resources)
}

async fn bench_explain(pool: &PgPool, repo_id: i64, hashes: &[String]) -> Value {
    // SQLx prepares statements per connection. Collect the real request SQL from every backend,
    // after warm traffic, so the same test explains both the old and new snapshot SQL.
    let mut statements = std::collections::BTreeSet::new();
    let mut connections = Vec::new();
    for _ in 0..pool.size() {
        let mut conn = pool.acquire().await.unwrap();
        let prepared = sqlx::query_scalar::<_, String>(
            "SELECT statement FROM pg_prepared_statements
             WHERE statement LIKE 'SELECT hash, content FROM fullrepo_search_blobs%'
                OR statement LIKE 'SELECT b.hash,b.content FROM fullrepo_search_blobs b%'",
        )
        .persistent(false)
        .fetch_all(&mut *conn)
        .await
        .unwrap();
        statements.extend(prepared);
        connections.push(conn);
    }
    drop(connections);

    let mut plans = json!({});
    for (label, predicate, term) in [
        ("code_text", "content ILIKE ", r"%benchmark\_needle%"),
        ("code_regex", "content ~* ", "(?n)^fn benchmark_needle"),
        ("symbol", "lower(s.name) LIKE ", r"%benchmark\_needle%"),
    ] {
        let Some(statement) = statements.iter().find(|sql| sql.contains(predicate)) else {
            plans[label] = json!({"error": "No matching prepared statement after warm requests"});
            continue;
        };
        let sql = format!("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {statement}");
        let query = sqlx::query_scalar::<_, Value>(&sql).bind(repo_id);
        let old_order = statement.contains("hash=ANY($2)");
        let query = if old_order {
            query.bind(hashes).bind(term)
        } else {
            query.bind(term)
        };
        let query = if label == "symbol" {
            query.bind(None::<&str>)
        } else {
            query
        };
        let query = if !old_order && statement.contains("hash=ANY(") {
            query.bind(hashes)
        } else {
            query
        };
        let query = if statement.contains("LIMIT $4") {
            query.bind(1001_i64)
        } else {
            query
        };
        plans[label] = match query.fetch_one(pool).await {
            Ok(explain) => {
                let root = &explain[0];
                let mut plan = root["Plan"].clone();
                bench_trim_plan(&mut plan);
                json!({
                    "sql": statement,
                    "planning_ms": root["Planning Time"],
                    "execution_ms": root["Execution Time"],
                    "planning_shared_hit_blocks": root["Planning"]["Shared Hit Blocks"],
                    "planning_shared_read_blocks": root["Planning"]["Shared Read Blocks"],
                    "shared_hit_blocks": plan["Shared Hit Blocks"],
                    "shared_read_blocks": plan["Shared Read Blocks"],
                    "plan": plan,
                })
            }
            Err(error) => json!({"error": error.to_string(), "sql": statement}),
        };
    }
    plans
}

fn bench_trim_plan(value: &mut Value) {
    match value {
        Value::Object(fields) => fields.values_mut().for_each(bench_trim_plan),
        Value::Array(items) => items.iter_mut().for_each(bench_trim_plan),
        Value::String(text)
            if text.contains("::text[])") || text.contains("::character varying[])") =>
        {
            if let Some(start) = text.find("ANY ('{") {
                if let Some(end) = text[start..].find("}'") {
                    text.replace_range(start + 6..start + end + 1, "<snapshot hashes>");
                }
            }
        }
        _ => {}
    }
}

async fn bench_blob_size(pool: &PgPool) -> (i64, i64, i64) {
    sqlx::query_as(
        "SELECT count(*), pg_total_relation_size('fullrepo_search_blobs'),
                coalesce(sum(b.content_size) FILTER (WHERE s.status='text'),0)::bigint
         FROM fullrepo_search_blobs s JOIN fullrepo_blobs b ON b.id=s.blob_id",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn bench_vacuum(pool: &PgPool) {
    for table in ["fullrepo_search_blobs", "fullrepo_search_symbols"] {
        // Flush pending GIN entries and refresh planner statistics after backfill.
        sqlx::query(&format!("VACUUM (ANALYZE) {table}"))
            .execute(pool)
            .await
            .unwrap();
    }
}

async fn bench_footprint(pool: &PgPool, repo_id: i64) -> Value {
    let (raw, storage): (i64, i64) = sqlx::query_as(
        "SELECT coalesce(sum(b.content_size) FILTER (WHERE s.status='text'),0)::bigint,
                coalesce(sum(b.content_size),0)::bigint
         FROM fullrepo_blobs b LEFT JOIN fullrepo_search_blobs s ON s.blob_id=b.id
         WHERE b.repository_id=$1",
    )
    .bind(repo_id)
    .fetch_one(pool)
    .await
    .unwrap();
    let relations = sqlx::query_scalar::<_, Value>(
        "SELECT jsonb_object_agg(relname, jsonb_build_object(
            'total_bytes', pg_total_relation_size(oid),
            'heap_bytes', pg_relation_size(oid),
            'toast_heap_bytes', coalesce(pg_relation_size(reltoastrelid), 0),
            'indexes_bytes', pg_indexes_size(oid)))
         FROM pg_class WHERE oid IN ('fullrepo_search_blobs'::regclass, 'fullrepo_search_symbols'::regclass)",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let indexes = sqlx::query_scalar::<_, Value>(
        "SELECT jsonb_object_agg(c.relname, pg_relation_size(c.oid))
         FROM pg_index i JOIN pg_class c ON c.oid=i.indexrelid
         WHERE i.indrelid IN ('fullrepo_search_blobs'::regclass, 'fullrepo_search_symbols'::regclass)
            OR c.oid IN ('docs_title_trgm'::regclass, 'docs_content_trgm'::regclass,
                         'commits_msg_trgm'::regclass)",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let indexes_total: i64 = indexes
        .as_object()
        .unwrap()
        .values()
        .filter_map(Value::as_i64)
        .sum();
    let relations_total: i64 = relations
        .as_object()
        .unwrap()
        .values()
        .map(|relation| relation["total_bytes"].as_i64().unwrap())
        .sum();
    let auxiliary = ["docs_title_trgm", "docs_content_trgm", "commits_msg_trgm"]
        .iter()
        .map(|index| indexes[index].as_i64().unwrap())
        .sum::<i64>();
    let total = relations_total + auxiliary;
    let ratio = |size, base| (base > 0).then(|| size as f64 / base as f64);
    json!({
        "raw_text_bytes": raw,
        "blob_storage_bytes": storage,
        "blob_storage_method": "sum of fullrepo_blobs.content_size for the seed repository",
        "relations": relations,
        "indexes_bytes": indexes,
        "index_total_bytes": total,
        "index_total_description": "search blobs and symbols total relations plus docs and commits trigram indexes",
        "index_total_over_raw_text": ratio(total, raw),
        "index_total_over_blob_storage": ratio(total, storage),
        "indexes_only_bytes": indexes_total,
        "indexes_only_over_raw_text": ratio(indexes_total, raw),
        "indexes_only_over_blob_storage": ratio(indexes_total, storage),
    })
}

fn bench_growth(before: (i64, i64, i64), after: (i64, i64, i64)) -> Value {
    json!({
        "search_blobs_rows_added": after.0 - before.0,
        "search_blobs_total_bytes_added": after.1 - before.1,
        "indexed_source_bytes_added": after.2 - before.2,
    })
}

async fn bench_duplicate(server: &Server, repo: Arc<Repo>, original: Cm, files: usize) -> Value {
    let pool = &server.state.pool;
    let changed = files.div_ceil(100);
    let before = bench_blob_size(pool).await;
    let (indexed, branch_resources) = bench_phase(pool, async {
        tokio::task::spawn_blocking(move || {
            let branch = "benchmark-branch";
            repo.post(
                "/branches",
                &json!({"branchName":branch,"from":original.id}),
            )
            .send()
            .expect(201);
            let changes = (1..=changed)
                .map(|i| {
                    let path = if i < files {
                        format!("src/service_{i:05}.rs")
                    } else {
                        BENCH_PATH.to_owned()
                    };
                    (path, format!("fn branch_version_{i}() {{}}\n"))
                })
                .collect::<Vec<_>>();
            let changes = changes
                .iter()
                .map(|(path, body)| (path.as_str(), body.as_bytes()))
                .collect::<Vec<_>>();
            let commit = bench_commit(&original, branch, "benchmark branch changes", &changes);
            push_ok(&repo, branch, Some(&original.id), &[&commit]);
        })
        .await
        .unwrap();
        bench_index_all(&server.state).await.unwrap()
    })
    .await;
    assert_eq!(indexed, changed);
    let after_branch = bench_blob_size(pool).await;
    let (indexed, duplicate_resources) = bench_phase(pool, async {
        seed_benchmark(server, files).await;
        bench_index_all(&server.state).await.unwrap()
    })
    .await;
    assert_eq!(indexed, files);
    let after_duplicate = bench_blob_size(pool).await;
    let mut branch = bench_growth(before, after_branch);
    branch["changed_files"] = json!(changed);
    branch["resources"] = branch_resources;
    let mut duplicate = bench_growth(after_branch, after_duplicate);
    duplicate["files"] = json!(files);
    duplicate["resources"] = duplicate_resources;
    json!({"branch": branch, "duplicate_repo": duplicate})
}

fn bench_print(report: &Value) {
    let settings = &report["settings"];
    println!("\n=== FullRepo search benchmark ===");
    println!(
        "{} files, {} users, {} rounds per user (minimum in mixed load)",
        settings["files"], settings["users"], settings["rounds"],
    );
    println!("{}", report["cold_definition"].as_str().unwrap());
    println!("{}", report["measurement_notes"].as_str().unwrap());
    for phase in ["seed", "commit_working_set", "cold", "warm", "mixed"] {
        let result = &report[phase];
        if result.is_null() {
            continue;
        }
        if phase == "commit_working_set" {
            println!("\nRandom searches across {} commits", settings["commits"]);
        } else {
            println!("\n{phase}");
        }
        if let Some(searches) = result["search"].as_object() {
            println!(
                "  {:<11} {:>8} {:>8} {:>8} {:>8} {:>14}",
                "kind (ms)", "p50", "p95", "p99", "max", "errors / total"
            );
            for (label, stats) in searches {
                println!(
                    "  {label:<11} {:8.2} {:8.2} {:8.2} {:8.2} {:>6} / {:<6} ({:.2}%)",
                    stats["p50_ms"].as_f64().unwrap(),
                    stats["p95_ms"].as_f64().unwrap(),
                    stats["p99_ms"].as_f64().unwrap(),
                    stats["max_ms"].as_f64().unwrap(),
                    stats["error_count"],
                    stats["requests"],
                    100.0 * stats["error_rate"].as_f64().unwrap(),
                );
            }
        }
        if phase == "mixed" {
            println!("  push (ms, upload + commit) {}", result["push"]);
            println!(
                "  index drain (ms) {}, indexed {}, errors {}, timed out {}",
                result["index_drain_ms"],
                result["indexed_blobs"],
                result["index_errors"],
                result["index_drain_timed_out"],
            );
        }
        println!("  resources {}", result["resources"]);
    }
    println!(
        "\nInitial repository footprint (bytes)\n{}",
        serde_json::to_string_pretty(&report["footprint"]).unwrap()
    );
    if !report["duplication"].is_null() {
        println!(
            "\nSearch blob growth (rows and physical bytes)\n{}",
            serde_json::to_string_pretty(&report["duplication"]).unwrap()
        );
    }
    for (label, plan) in report["explain"].as_object().unwrap() {
        println!(
            "\n{label} EXPLAIN (ANALYZE, BUFFERS)\n{}",
            serde_json::to_string_pretty(plan).unwrap()
        );
    }
    println!("\nSnapshot cache metrics {}", report["snapshot_cache"]);
    println!("=== End search benchmark ===");
    println!("BENCH_JSON {report}");
    println!(
        "Summary: seeded and indexed {} files in {:.2}s, warm search {:.1} req/s, search footprint {:.2} MiB ({:.2}× raw text).",
        settings["files"],
        report["seed"]["resources"]["elapsed_seconds"].as_f64().unwrap(),
        report["warm"]["requests_per_second"].as_f64().unwrap(),
        report["footprint"]["index_total_bytes"].as_f64().unwrap() / (1024.0 * 1024.0),
        report["footprint"]["index_total_over_raw_text"].as_f64().unwrap(),
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a local PostgreSQL benchmark database"]
async fn search_benchmark() {
    let files = bench_setting("FULLREPO_SEARCH_BENCH_FILES", 3000);
    let users = bench_setting("FULLREPO_SEARCH_BENCH_USERS", 1);
    let rounds = bench_setting("FULLREPO_SEARCH_BENCH_ROUNDS", 10);
    let commits = integer_setting("FULLREPO_SEARCH_BENCH_COMMITS", 0);
    let mixed = bench_enabled("FULLREPO_SEARCH_BENCH_MIXED");
    let duplicate = bench_enabled("FULLREPO_SEARCH_BENCH_DUP");
    // The test server uses Config::default instead of the production CLI config loader.
    let server = Server::start_config(|config| {
        let limits = &mut config.fullrepo.search.snapshot_cache;
        limits.max_entries = integer_setting(
            "FULLREPO_SEARCH_SNAPSHOT_CACHE_MAX_ENTRIES",
            limits.max_entries,
        );
        limits.max_bytes =
            integer_setting("FULLREPO_SEARCH_SNAPSHOT_CACHE_MAX_BYTES", limits.max_bytes);
        limits.max_concurrent_builds = bench_setting(
            "FULLREPO_SEARCH_SNAPSHOT_CACHE_MAX_CONCURRENT_BUILDS",
            limits.max_concurrent_builds,
        );
    })
    .await;
    let pool = &server.state.pool;
    let ((repo, original, indexed), seed_resources) = bench_phase(pool, async {
        let (repo, original) = seed_benchmark(&server, files).await;
        let indexed = bench_index_all(&server.state).await.unwrap();
        (repo, original, indexed)
    })
    .await;
    assert_eq!(indexed, files);
    bench_vacuum(pool).await;
    let (repo_id, hashes): (i64, Vec<String>) = sqlx::query_as(
        "SELECT repository_id,array_agg(hash) FROM fullrepo_search_blobs
         WHERE status='text' GROUP BY repository_id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(hashes.len(), files);

    let footprint = bench_footprint(pool, repo_id).await;
    let (repo, history_head, commit_working_set) = if commits > 0 {
        let (repo, head, refs) = push_snapshot_history(repo, original.clone(), commits, 1).await;
        assert_eq!(bench_index_all(&server.state).await.unwrap(), commits);
        let report = bench_snapshot_history(&server, &repo, &refs, users, rounds).await;
        (repo, head, report)
    } else {
        (repo, original.clone(), Value::Null)
    };
    let (repo, head, refs) = bench_cold_refs(repo, history_head).await;
    let (cold, cold_resources) = bench_phase(pool, async {
        let endpoint = format!("{}{}", repo.http.base(), repo.api("/search"));
        let token = format!("Bearer {}", repo.owner.access);
        tokio::task::spawn_blocking(move || {
            let agent = bench_agent();
            let mut refs = refs.iter();
            let samples = BENCH_SEARCHES.map(|search| {
                vec![bench_search(
                    &agent,
                    &endpoint,
                    &token,
                    refs.next().unwrap(),
                    search,
                )]
            });
            bench_search_report(&BENCH_SEARCHES, &samples)
        })
        .await
        .unwrap()
    })
    .await;
    let (mut warm, warm_resources) = bench_phase(
        pool,
        bench_clients(&repo, &[&head.id], &BENCH_SEARCHES, users, rounds, None),
    )
    .await;
    warm["resources"] = warm_resources;
    let explain = bench_explain(pool, repo_id, &hashes).await;
    let repo = Arc::new(repo);
    let mixed_report = if mixed {
        let (mut result, resources) = bench_phase(
            pool,
            bench_mixed(repo.clone(), head, &server.state, users, rounds),
        )
        .await;
        result["resources"] = resources;
        result
    } else {
        Value::Null
    };
    let duplication = if duplicate {
        // A mixed-phase timeout must still produce a report. Clear any remaining backlog
        // before taking the duplication baseline, so its growth is attributable to the fixtures.
        let pending_cleared = mixed_report["index_drain_timed_out"] != true
            || matches!(
                tokio::time::timeout(Duration::from_secs(120), bench_index_all(&server.state))
                    .await,
                Ok(Ok(_))
            );
        if pending_cleared {
            bench_duplicate(&server, repo, original, files).await
        } else {
            json!({"error": "Could not clear mixed-load index backlog before measuring duplication"})
        }
    } else {
        Value::Null
    };
    let http = Http::new(&server);
    let snapshot_cache = tokio::task::spawn_blocking(move || {
        snapshot_cache_metrics(&http, &snapshot_cache_admin(&http))
    })
    .await
    .unwrap();
    server.close().await;
    bench_print(&json!({
        "settings": {
            "files": files, "users": users, "rounds": rounds, "commits": commits,
            "sample_interval_ms": SAMPLE_MS,
            "runtime_worker_threads": tokio::runtime::Handle::current().metrics().num_workers(),
            "mixed_enabled": mixed, "mixed_pushes": MIXED_PUSHES, "mixed_files_per_push": MIXED_FILES,
            "duplicate_enabled": duplicate,
        },
        "cold_definition": "Cold is the first search for a distinct, freshly seeded commit per kind. PostgreSQL buffers and the OS cache can already be warm.",
        "measurement_notes": "HTTP timings include response bodies and failed attempts. ps CPU% is OS-reported. PostgreSQL counters cover the test database and can include other sessions and boundary queries. Size deltas use allocated relation bytes.",
        "seed": {"indexed_blobs": indexed, "resources": seed_resources},
        "commit_working_set": commit_working_set,
        "cold": {"search": cold, "resources": cold_resources},
        "warm": warm,
        "mixed": mixed_report,
        "footprint": footprint,
        "duplication": duplication,
        "explain": explain,
        "snapshot_cache": snapshot_cache,
    }));
}
