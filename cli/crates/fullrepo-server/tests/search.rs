mod common;

use common::*;
use fullrepo_server::search::index_pending;
use serde_json::{json, Value};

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
        assert_eq!(code["code"]["items"][0]["matchCount"], 3);
        assert_eq!(code["code"]["items"][0]["matches"][0], json!({
            "line":2,"text":"fn charge() {}","before":["// header"],
            "after":["fn charge_more() {}","// CHARGE"]
        }));
        let exact = search("CHARGE", "code").query("case", "true").query("path","src/")
            .query("ext","rs").send().ok();
        assert_eq!(exact["code"]["items"][0]["matchCount"], 1);
        assert_eq!(exact["code"]["items"][0]["matches"][0]["line"], 4);
        let regex = search("^fn charge(_more)?", "code").query("mode", "regex")
            .query("context","0").query("path","src/").query("ext","rs").send().ok();
        assert_eq!(regex["code"]["items"][0]["matchCount"], 2);
        assert_eq!(regex["code"]["items"][0]["matches"][0]["before"], json!([]));
        expect_error(search("[", "code").query("mode","regex").send(), 400, "invalid_regex");
        let branch = search("charge", "code").query("ref", "topic").send().ok();
        assert_eq!(branch["code"]["total"], 1);
        assert_eq!(branch["code"]["items"][0]["path"], "different/charge.rs");
        let paths = search("CHARGE.rs","path").query("limit","1").query("offset","1").send().ok();
        assert_eq!(paths["path"],json!({"total":2,"items":[{"path":"alias/charge.rs"}]}));

        let symbols = search("charge","symbol").query("kind","function").send().ok();
        assert_eq!(symbols["symbol"]["total"], 4);
        let items = symbols["symbol"]["items"].as_array().unwrap();
        assert_eq!(items.iter().map(|item| item["name"].as_str().unwrap()).collect::<Vec<_>>(),
            ["charge","charge","charge_more","charge_more"]);
        assert_eq!(search("charge","symbol").query("kind","struct").send().ok()["symbol"]["total"], 1);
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

        for (field,value) in [("offset","0"),("case","yes"),("limit","0"),("context","bogus"),("ext",",rs")] {
            let error = expect_error(search("needle","all").query(field,value).send(),400,"invalid_request");
            assert_eq!(error["field"],field);
        }
        let outsider = repo.http.new_user();
        assert!(matches!(search("charge","code").auth(&outsider.jwt()).send().status, 403 | 404));
        assert!(matches!(repo.get("/outline").query("path","src/charge.rs").auth(&outsider.jwt()).send().status, 403 | 404));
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
        push1(&repo, "topic", Some(&head), "second needle commit", &[]);
        repo.post(
            "/docs",
            &json!({"title":"Payment guide","content":"Payment\nA needle here\nAnother needle"}),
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
        repo
    })
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO fullrepo_findings (repository_id,branch,commit_id,path,line_start,line_end,category,
             severity,title,description,fingerprint,status,created_at,created_by,actor_kind)
         SELECT id,'main','head','src/main.rs',3,3,'bug','high','Example','needle in description',
                'fixture','fixed',now(),owner_id,'human' FROM fullrepo_repositories",
    ).execute(&server.state.pool).await.unwrap();

    let checks = tokio::task::spawn_blocking(move || {
        let all = repo.get("/search").query("q", "needle").send().ok();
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
                    obj(vec![
                        ("total", T::Int),
                        ("truncated", T::Bool),
                        ("items", arr(T::Any)),
                    ]),
                ),
                ("path", obj(vec![("total", T::Int), ("items", arr(T::Any))])),
                (
                    "symbol",
                    obj(vec![("total", T::Int), ("items", arr(T::Any))]),
                ),
                ("docs", obj(vec![("total", T::Int), ("items", arr(T::Any))])),
                (
                    "commits",
                    obj(vec![("total", T::Int), ("items", arr(T::Any))]),
                ),
                (
                    "findings",
                    obj(vec![("total", T::Int), ("items", arr(T::Any))]),
                ),
            ]),
        );
        assert_eq!(all["docs"]["total"], 1);
        assert_eq!(all["docs"]["items"][0]["snippet"], "A needle here");
        assert_eq!(all["docs"]["items"][0]["content"], Value::Null);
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
        assert_eq!(all["findings"]["items"][0]["status"], "fixed");
        assert_eq!(all["findings"]["items"][0]["lineStart"], 3);
        let findings = repo
            .get("/search")
            .query("q", "needle")
            .query("type", "findings")
            .query("path", "other/")
            .send()
            .ok();
        assert_eq!(findings["findings"]["total"], 0);
        assert!(findings.get("code").is_none());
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
    assert_eq!(
        audit,
        [
            ("/search".into(), json!({"type":"all","ref":"main"})),
            ("/search".into(), json!({"type":"findings","ref":"main"}))
        ]
    );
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
