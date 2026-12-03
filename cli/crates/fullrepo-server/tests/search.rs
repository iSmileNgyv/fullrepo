mod common;

use common::*;
use fullrepo_core::path_access::{EffectiveAccess, PathAccess};
use fullrepo_server::{
    search::{index_pending, index_pending_batch},
    AppState,
};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

fn coverage(pending: usize, binary: usize, too_large: usize, error: usize, paths: Value) -> Value {
    json!({"pending":pending,"skipped":{"binary":binary,"tooLarge":too_large,"error":error},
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

fn bench_setting(name: &str, default: usize) -> usize {
    match std::env::var(name) {
        Ok(value) => value
            .parse::<usize>()
            .ok()
            .filter(|&n| n > 0)
            .unwrap_or_else(|| panic!("{name} must be a positive integer")),
        Err(std::env::VarError::NotPresent) => default,
        Err(error) => panic!("{name}: {error}"),
    }
}

const BENCH_PATH: &str = "src/benchmark_needle.rs";

async fn seed_benchmark(server: &Server, file_count: usize) -> Repo {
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
            let relative = format!("benchmark/{}/{}", &hash[..2], &hash[2..]);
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
    println!(
        "seeded {file_count} files, mean size {:.0} bytes",
        sizes.iter().sum::<i64>() as f64 / file_count as f64
    );
    tokio::task::spawn_blocking(move || {
        push_ok(&repo, "main", None, &[&commit]);
        repo
    })
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "requires a local PostgreSQL benchmark database"]
async fn search_benchmark() {
    const ROUNDS: usize = 10;
    let file_count = bench_setting("FULLREPO_SEARCH_BENCH_FILES", 3000);
    let users = bench_setting("FULLREPO_SEARCH_BENCH_USERS", 1);
    let server = Server::start().await;
    let started = Instant::now();
    let repo = seed_benchmark(&server, file_count).await;
    let mut count = 0;
    loop {
        let batch = index_pending(&server.state).await.unwrap();
        if batch == 0 {
            break;
        }
        count += batch;
    }
    assert_eq!(count, file_count);
    println!("seed and index: {:.2} s", started.elapsed().as_secs_f64());
    let pool = &server.state.pool;
    for table in ["fullrepo_search_blobs", "fullrepo_search_symbols"] {
        // Let PostgreSQL plan against the steady-state GIN index after backfill.
        sqlx::query(&format!("VACUUM (ANALYZE) {table}"))
            .execute(pool)
            .await
            .unwrap();
    }
    let (repo_id, hashes): (i64, Vec<String>) = sqlx::query_as(
        "SELECT repository_id,array_agg(hash) FROM fullrepo_search_blobs
         WHERE status='text' GROUP BY repository_id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(hashes.len(), count);

    for (label, op, term, index) in [
        (
            "code text",
            "ILIKE",
            r"%benchmark\_needle%",
            "search_blobs_content_trgm",
        ),
        (
            "code regex",
            "~*",
            "(?n)^fn benchmark_needle",
            "search_blobs_content_trgm",
        ),
        (
            "symbol",
            "LIKE",
            r"%benchmark\_needle%",
            "search_symbols_name_trgm",
        ),
    ] {
        let sql = if label == "symbol" {
            format!(
                "EXPLAIN (ANALYZE, BUFFERS) SELECT b.hash,b.content FROM fullrepo_search_blobs b
             WHERE b.repository_id=$1 AND b.hash=ANY($2) AND b.status='text'
               AND EXISTS (SELECT 1 FROM fullrepo_search_symbols s
                          WHERE s.blob_id=b.blob_id AND lower(s.name) {op} $3
                            AND ($4::text IS NULL OR s.kind=$4))"
            )
        } else {
            format!(
                "EXPLAIN (ANALYZE, BUFFERS) SELECT hash,content FROM fullrepo_search_blobs
             WHERE repository_id=$1 AND hash=ANY($2) AND status='text' AND content {op} $3
             ORDER BY hash LIMIT $4"
            )
        };
        let query = sqlx::query_scalar::<_, String>(&sql)
            .bind(repo_id)
            .bind(&hashes)
            .bind(term);
        let query = if label == "symbol" {
            query.bind(None::<&str>)
        } else {
            query.bind(1001_i64)
        };
        let plan = query.fetch_all(pool).await.unwrap().join("\n");
        // Large snapshot filters make some plan lines long. Retain the index and timing.
        println!("{label} plan:");
        for line in plan
            .lines()
            .filter(|line| line.len() < 240 || line.contains(index))
        {
            println!("{line}");
        }
        if file_count == 3000 {
            assert!(plan.contains(index), "expected {index} in {label} plan");
        }
    }

    let searches = [
        ("code text", "code", "text", "benchmark_needle"),
        ("code regex", "code", "regex", "^fn benchmark_needle"),
        ("symbol", "symbol", "text", "benchmark_needle"),
        ("path", "path", "text", "benchmark_needle"),
    ];
    let auth = repo.owner.jwt();
    let endpoint = repo.api("/search");
    let clients: Vec<_> = (0..users).map(|_| Http::new(&server)).collect();
    let started = Instant::now();
    let jobs: Vec<_> = clients
        .into_iter()
        .map(|http| {
            let auth = auth.clone();
            let endpoint = endpoint.clone();
            tokio::task::spawn_blocking(move || {
                let mut times = searches.map(|_| Vec::with_capacity(ROUNDS));
                for _ in 0..ROUNDS {
                    for (samples, (_, kind, mode, q)) in times.iter_mut().zip(searches) {
                        let started = Instant::now();
                        let result = http
                            .req("GET", &endpoint)
                            .auth(&auth)
                            .query("q", q)
                            .query("type", kind)
                            .query("mode", mode)
                            .send()
                            .ok();
                        samples.push(started.elapsed());
                        assert_eq!(result["index"]["pending"], 0);
                        assert_eq!(result[kind]["total"], 1);
                        assert_eq!(result[kind]["items"][0]["path"], BENCH_PATH);
                    }
                }
                times
            })
        })
        .collect();
    let results = futures_util::future::join_all(jobs).await;
    let elapsed = started.elapsed();
    server.close().await;

    let mut timings = searches.map(|_| Vec::with_capacity(users * ROUNDS));
    for result in results {
        for (combined, client_samples) in timings.iter_mut().zip(result.unwrap()) {
            combined.extend(client_samples);
        }
    }
    for ((label, _, _, _), samples) in searches.into_iter().zip(&mut timings) {
        samples.sort_unstable();
        let p50 = samples[(samples.len() * 50).div_ceil(100) - 1];
        let p95 = samples[(samples.len() * 95).div_ceil(100) - 1];
        let max = *samples.last().unwrap();
        println!("{label}: p50 {p50:.2?}, p95 {p95:.2?}, max {max:.2?}");
        if file_count == 3000 && users == 1 {
            assert!(p95 < Duration::from_millis(500), "{label} p95: {p95:?}");
        }
    }
    let requests = users * ROUNDS * searches.len();
    println!(
        "{users} clients, {requests} requests in {:.2} s, {:.2} requests/s",
        elapsed.as_secs_f64(),
        requests as f64 / elapsed.as_secs_f64()
    );
}
