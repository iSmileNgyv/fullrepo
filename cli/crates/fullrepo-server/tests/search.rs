mod common;

use common::*;
use fullrepo_server::search::index_pending;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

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
        assert_eq!(before["index"]["pending"], 5);
        assert_eq!(before["code"]["total"], 0);
        assert_eq!(
            repo.get("/outline")
                .query("path", "src/charge.rs")
                .send()
                .ok()["indexed"],
            false
        );
        (repo, main.id)
    })
    .await
    .unwrap();

    assert_eq!(index_pending(&server.state).await.unwrap(), 6);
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
            ("text".into(), 3),
            ("too_large".into(), 1)
        ]
    );
    let checks = tokio::task::spawn_blocking(move || {
        let search = |q: &str, kind: &str| repo.get("/search").query("q", q).query("type", kind);
        let code = search(" charge ", "code").query("path", "src/").query("ext", "rs").send().ok();
        assert_eq!(code["commit"], head);
        assert_eq!(code["index"], json!({"pending":0}));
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
        assert_eq!(search("charge.rs","path").query("exact","true").send().ok()["path"]["total"], 3);

        let symbols = search("charge","symbol").query("kind","function").send().ok();
        assert_eq!(symbols["symbol"]["total"], 4);
        let items = symbols["symbol"]["items"].as_array().unwrap();
        assert!(items.iter().all(|item| item["commit"] == head));
        assert_eq!(items.iter().map(|item| item["name"].as_str().unwrap()).collect::<Vec<_>>(),
            ["charge","charge","charge_more","charge_more"]);
        assert_eq!(search("charge","symbol").query("kind","struct").send().ok()["symbol"]["total"], 1);
        assert_eq!(search("charge","symbol").query("exact","true").query("case","true")
            .send().ok()["symbol"]["total"], 2);
        let entry = json!({"path":"src/charge.rs","ref":"main","commit":head,"indexed":true,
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
                ("index", obj(vec![("pending", T::Int)])),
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

#[tokio::test]
#[ignore = "requires a local PostgreSQL benchmark database"]
async fn search_uses_trigram_indexes_with_three_thousand_files() {
    let server = Server::start().await;
    let http = Http::new(&server);
    let repo = tokio::task::spawn_blocking(move || {
        let repo = http.new_repo();
        let filler = "repository benchmark filler ".repeat(24);
        let mut files: Vec<_> = (0..3000)
            .map(|i| {
                (
                    format!("src/file_{i}.rs"),
                    format!("fn ordinary_{i}() {{}}\n// {filler}\n"),
                )
            })
            .collect();
        files[1234].1.push_str("fn benchmark_needle() {}\n");
        push_text_files(&repo, &files);
        repo
    })
    .await
    .unwrap();
    let mut count = 0;
    loop {
        let batch = index_pending(&server.state).await.unwrap();
        if batch == 0 {
            break;
        }
        count += batch;
    }
    assert_eq!(count, 3000);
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
        // A 3,000-element snapshot filter makes some plan lines long. Retain the index and timing.
        println!("{label} plan:");
        for line in plan
            .lines()
            .filter(|line| line.len() < 240 || line.contains(index))
        {
            println!("{line}");
        }
        assert!(
            plan.contains(index),
            "expected {index} in {label} plan: {plan}"
        );
    }

    let checks = tokio::task::spawn_blocking(move || {
        for (label, kind, mode, q) in [
            ("code text", "code", "text", "benchmark_needle"),
            ("code regex", "code", "regex", "^fn benchmark_needle"),
            ("symbol", "symbol", "text", "benchmark_needle"),
        ] {
            let started = Instant::now();
            let result = repo
                .get("/search")
                .query("q", q)
                .query("type", kind)
                .query("mode", mode)
                .send()
                .ok();
            let elapsed = started.elapsed();
            println!("{label}: {:.2} ms", elapsed.as_secs_f64() * 1000.0);
            assert_eq!(result["index"]["pending"], 0);
            assert_eq!(result[kind]["total"], 1);
            assert_eq!(result[kind]["items"][0]["path"], "src/file_1234.rs");
            assert!(
                elapsed < Duration::from_millis(500),
                "{label} took {elapsed:?}"
            );
        }
    })
    .await;
    server.close().await;
    checks.unwrap();
}
