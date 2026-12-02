//! Findings (phase C): report/dedup, status rules, human approval for closing blocking findings,
//! re-check after pushes, stats and the MCP finding tools.
mod common;

use common::*;
use serde_json::{json, Value};

const PAY: &str = "import db\n\ndef pay(q):\n    sql = \"SELECT \" + q\n    return db.run(sql)\n";

fn upsert(path: &str, content: &str) -> Value {
    json!({"path": path, "action": "upsert", "content": b64(content.as_bytes())})
}

fn commit(repo: &Repo, parent: Option<&str>, changes: Vec<Value>) -> String {
    repo.post(
        "/commits",
        &json!({"branch":"main","expectedParentCommit":parent,"message":"m","changes":changes}),
    )
    .send()
    .expect(201)
    .json()["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// A repository whose main branch holds src/pay.py and docs/readme.md, plus an AI token of the owner.
fn setup(http: &Http) -> (Repo, Auth, String) {
    let repo = http.new_repo();
    let head = push1(
        &repo,
        "main",
        None,
        "base",
        &[
            ("src/pay.py", PAY.as_bytes()),
            ("docs/readme.md", b"# docs\nhello\n"),
        ],
    )
    .id;
    let token = http
        .req("POST", "/api/auth/tokens")
        .auth(&repo.owner.jwt())
        .json(&json!({"tokenName":"ai-agent","kind":"ai","agent":"Claude Opus 5.5"}))
        .send()
        .ok();
    let ai = Auth::Basic(
        repo.owner.email.clone(),
        token["rawToken"].as_str().unwrap().to_owned(),
    );
    (repo, ai, head)
}

fn body(path: &str, start: u32, end: u32, severity: &str) -> Value {
    json!({"ref":"main","path":path,"lineStart":start,"lineEnd":end,"category":"security","severity":severity,
        "rule":"sql-injection","title":"SQL built from input","description":"secret-description-text"})
}

fn report(repo: &Repo, auth: &Auth, body: &Value) -> Resp {
    repo.post("/findings", body).auth(auth).send()
}

fn detail(repo: &Repo, id: &Value) -> Value {
    repo.get(&format!("/findings/{id}")).send().ok()
}

fn set_status(repo: &Repo, auth: &Auth, id: &Value, status: &str, reason: &str) -> Resp {
    repo.post(
        &format!("/findings/{id}/status"),
        &json!({"status":status,"reason":reason}),
    )
    .auth(auth)
    .send()
}

#[tokio::test]
async fn report_dedups_by_fingerprint_and_counts_reporters() {
    run(|http| {
        let (repo, ai, _) = setup(&http);
        let first = report(&repo, &repo.owner.jwt(), &body("src/pay.py", 4, 4, "high"))
            .expect(201)
            .json();
        assert_eq!(first["created"], true);
        let finding = &first["finding"];
        assert_eq!(finding["fingerprint"].as_str().unwrap().len(), 64);
        assert_eq!(finding["status"], "open");
        assert_eq!(finding["blocking"], true);
        assert_eq!(finding["branch"], "main");
        assert_eq!(finding["reporterCount"], 1);
        assert_eq!(finding["createdBy"]["email"], repo.owner.email);
        assert_eq!(finding["createdBy"]["actorKind"], "human");
        assert!(finding["statusChangedAt"].is_null());

        // a different reporter (AI token) of the same issue is a dedup hit, not a new finding
        let again = report(&repo, &ai, &body("src/pay.py", 4, 4, "high"))
            .expect(200)
            .json();
        assert_eq!(again["created"], false);
        assert_eq!(again["finding"]["id"], finding["id"]);
        assert_eq!(again["finding"]["reporterCount"], 2);
        // the same reporter again does not count twice
        assert_eq!(
            report(&repo, &ai, &body("src/pay.py", 4, 4, "high"))
                .expect(200)
                .json()["finding"]["reporterCount"],
            2
        );
        let confirm = repo
            .post(&format!("/findings/{}/confirm", finding["id"]), &json!({}))
            .auth(&ai)
            .send()
            .ok();
        assert_eq!(confirm["finding"]["reporterCount"], 2);

        let full = detail(&repo, &finding["id"]);
        let reporters = full["reporters"].as_array().unwrap();
        assert_eq!(reporters.len(), 2);
        assert_eq!(reporters[0]["actorKind"], "human");
        assert_eq!(reporters[1]["actorKind"], "ai");
        assert_eq!(reporters[1]["agent"], "Claude Opus 5.5");
        assert_eq!(full["history"].as_array().unwrap().len(), 1);
        assert_eq!(full["history"][0]["fromStatus"], Value::Null);
        assert_eq!(full["history"][0]["toStatus"], "open");
        assert_eq!(full["history"][0]["reason"], "reported");
        assert_eq!(full["history"][0]["actor"]["email"], repo.owner.email);
        expect_error(
            repo.get("/findings/999999").send(),
            404,
            "finding_not_found",
        );
    })
    .await;
}

#[tokio::test]
async fn fingerprint_survives_moved_lines_and_differs_per_rule_and_file() {
    run(|http| {
    let (repo, _, head) = setup(&http);
    let first = report(&repo, &repo.owner.jwt(), &body("src/pay.py", 4, 4, "high")).expect(201).json();
    // three lines are inserted above: same code, new line numbers, new commit
    let moved = format!("# a\n# b\n# c\n{PAY}");
    let head = commit(&repo, Some(&head), vec![upsert("src/pay.py", &moved)]);
    let moved_report = report(&repo, &repo.owner.jwt(), &body("src/pay.py", 7, 7, "high")).expect(200).json();
    assert_eq!(moved_report["finding"]["fingerprint"], first["finding"]["fingerprint"]);
    assert_eq!(moved_report["created"], false);
    let mut other_rule = body("src/pay.py", 7, 7, "high");
    other_rule["rule"] = json!("other-rule");
    assert_eq!(report(&repo, &repo.owner.jwt(), &other_rule).expect(201).json()["created"], true);
    // a commit id works as ref and the branch falls back to the default branch
    let mut by_commit = body("src/pay.py", 7, 7, "high");
    by_commit["ref"] = json!(head);
    by_commit["rule"] = json!("by-commit");
    let created = report(&repo, &repo.owner.jwt(), &by_commit).expect(201).json();
    assert_eq!(created["finding"]["branch"], "main");
    assert_eq!(created["finding"]["commitId"], head);
    // whole-file finding (no lines) and a free-text title instead of a rule
    let whole = json!({"ref":"main","path":"docs/readme.md","category":"documentation","severity":"info","title":"  Needs Examples "});
    let whole = report(&repo, &repo.owner.jwt(), &whole).expect(201).json();
    assert!(whole["finding"]["lineStart"].is_null() && whole["finding"]["lineEnd"].is_null());
    let same_title = json!({"ref":"main","path":"docs/readme.md","category":"documentation","severity":"low","title":"needs examples"});
    assert_eq!(report(&repo, &repo.owner.jwt(), &same_title).expect(200).json()["finding"]["id"], whole["finding"]["id"]);})
    .await;
}

#[tokio::test]
async fn invalid_input_is_rejected_with_the_field_name() {
    run(|http| {
        let (repo, _, _) = setup(&http);
        let human = repo.owner.jwt();
        let with = |key: &str, value: Value| {
            let mut input = body("src/pay.py", 4, 4, "high");
            input[key] = value;
            input
        };
        for (input, field) in [
            (with("ref", json!("no-such-branch")), "ref"),
            (with("ref", json!("")), "ref"),
            (with("path", json!("src/missing.py")), "path"),
            (with("path", json!("../etc/passwd")), "path"),
            (with("lineStart", json!(0)), "lineStart"),
            (with("lineEnd", json!(3)), "lineStart"),
            (with("lineEnd", json!(99)), "lineEnd"),
            (with("category", json!("style")), "category"),
            (with("severity", json!("urgent")), "severity"),
            (with("title", json!("")), "title"),
            (with("title", json!("x".repeat(201))), "title"),
            (
                with("description", json!("x".repeat(10_001))),
                "description",
            ),
            (with("pullId", json!(424242)), "pullId"),
        ] {
            let error = expect_error(report(&repo, &human, &input), 400, "invalid_request");
            assert!(
                error["message"].as_str().unwrap().contains(field),
                "{field}: {error}"
            );
        }
        let mut no_end = body("src/pay.py", 4, 4, "high");
        no_end.as_object_mut().unwrap().remove("lineEnd");
        assert_eq!(
            report(&repo, &human, &no_end).expect(201).json()["finding"]["lineEnd"],
            4
        );
        expect_error(
            repo.post("/findings", &json!({})).send(),
            400,
            "invalid_request",
        );
    })
    .await;
}

#[tokio::test]
async fn permissions_read_for_reporting_push_for_status() {
    run(|http| {
        let (repo, _, _) = setup(&http);
        let created = report(&repo, &repo.owner.jwt(), &body("src/pay.py", 4, 4, "low"))
            .expect(201)
            .json();
        let id = &created["finding"]["id"];
        let outsider = http.new_user();
        for response in [
            repo.get("/findings").auth(&outsider.jwt()).send(),
            repo.get(&format!("/findings/{id}"))
                .auth(&outsider.jwt())
                .send(),
            repo.get("/findings/stats").auth(&outsider.jwt()).send(),
            report(&repo, &outsider.jwt(), &body("src/pay.py", 4, 4, "low")),
            repo.post(&format!("/findings/{id}/confirm"), &json!({}))
                .auth(&outsider.jwt())
                .send(),
        ] {
            expect_error(response, 403, "permission_denied");
        }
        let reader = http.new_user();
        grant(&repo, &reader, perms_with(false, &[("canRead", true)]));
        repo.get("/findings").auth(&reader.jwt()).send().expect(200);
        assert_eq!(
            report(&repo, &reader.jwt(), &body("src/pay.py", 4, 4, "low"))
                .expect(200)
                .json()["finding"]["reporterCount"],
            2
        );
        expect_error(
            set_status(&repo, &reader.jwt(), id, "confirmed", "ok"),
            403,
            "permission_denied",
        );
        let pusher = http.new_user();
        grant(
            &repo,
            &pusher,
            perms_with(false, &[("canRead", true), ("canPush", true)]),
        );
        set_status(&repo, &pusher.jwt(), id, "confirmed", "verified").expect(200);
        // other repositories do not see the finding
        let other = http.new_repo();
        expect_error(
            other.get(&format!("/findings/{id}")).send(),
            404,
            "finding_not_found",
        );
    })
    .await;
}

#[tokio::test]
async fn status_rules_human_approval_history_and_no_delete() {
    run(|http| {
        let (repo, ai, _) = setup(&http);
        let human = repo.owner.jwt();
        let id = report(&repo, &ai, &body("src/pay.py", 4, 4, "high"))
            .expect(201)
            .json()["finding"]["id"]
            .clone();
        for input in [
            json!({"status":"fixed"}),
            json!({"status":"fixed","reason":"   "}),
            json!({"status":"fixed","reason":"x".repeat(2001)}),
            json!({"status":"bogus","reason":"x"}),
        ] {
            expect_error(
                repo.post(&format!("/findings/{id}/status"), &input).send(),
                400,
                "invalid_request",
            );
        }
        expect_error(
            set_status(&repo, &human, &id, "open", "same"),
            400,
            "invalid_request",
        );
        // an AI actor may not close a blocking finding, but may confirm or flag it
        for status in ["dismissed", "false_positive", "fixed"] {
            expect_error(
                set_status(&repo, &ai, &id, status, "looks fine"),
                403,
                "human_approval_required",
            );
        }
        assert_eq!(detail(&repo, &id)["status"], "open");
        set_status(&repo, &ai, &id, "confirmed", "reproduced").expect(200);
        set_status(&repo, &ai, &id, "needs_recheck", "please look again").expect(200);
        let closed = set_status(&repo, &human, &id, "false_positive", "test data only").ok();
        assert_eq!(closed["finding"]["status"], "false_positive");
        assert_eq!(closed["finding"]["statusReason"], "test data only");
        assert_eq!(closed["finding"]["blocking"], false);
        assert!(closed["finding"]["statusChangedAt"].is_string());
        // closed findings stay closed when re-reported; a human can reopen
        assert_eq!(
            report(&repo, &ai, &body("src/pay.py", 4, 4, "high"))
                .expect(200)
                .json()["finding"]["status"],
            "false_positive"
        );
        set_status(&repo, &human, &id, "open", "reopened").expect(200);
        let history = detail(&repo, &id)["history"].clone();
        let steps: Vec<_> = history
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                (
                    e["fromStatus"].clone(),
                    e["toStatus"].as_str().unwrap().to_owned(),
                    e["reason"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        assert_eq!(
            steps,
            [
                (Value::Null, "open".into(), "reported".into()),
                (json!("open"), "confirmed".into(), "reproduced".into()),
                (
                    json!("confirmed"),
                    "needs_recheck".into(),
                    "please look again".into()
                ),
                (
                    json!("needs_recheck"),
                    "false_positive".into(),
                    "test data only".into()
                ),
                (json!("false_positive"), "open".into(), "reopened".into()),
            ]
        );
        assert_eq!(history[2]["actor"]["actorKind"], "ai");
        assert_eq!(history[3]["actor"]["actorKind"], "human");
        // a non-blocking finding can be closed by an AI actor
        let low = report(&repo, &ai, &body("src/pay.py", 5, 5, "low"))
            .expect(201)
            .json()["finding"]["id"]
            .clone();
        assert_eq!(detail(&repo, &low)["blocking"], false);
        set_status(&repo, &ai, &low, "dismissed", "not relevant").expect(200);
        // findings are never deleted
        for path in [
            format!("/findings/{id}"),
            "/findings".to_owned(),
            format!("/findings/{id}/status"),
        ] {
            expect_error(repo.delete(&path).send(), 405, "method_not_allowed");
        }
        assert_eq!(detail(&repo, &id)["status"], "open");
    })
    .await;
}

#[tokio::test]
async fn list_filters_pagination_and_stats() {
    run(|http| {
        let (repo, ai, _) = setup(&http);
        let human = repo.owner.jwt();
        let mut ids = vec![];
        for (auth, rule, path, start, severity, category) in [
            (&human, "r1", "src/pay.py", 1, "critical", "security"),
            (&ai, "r2", "src/pay.py", 2, "high", "bug"),
            (&ai, "r3", "src/pay.py", 3, "low", "quality"),
            (&ai, "r4", "docs/readme.md", 1, "medium", "documentation"),
            (&human, "r5", "docs/readme.md", 2, "info", "other"),
        ] {
            let mut input = body(path, start, start, severity);
            input["rule"] = json!(rule);
            input["category"] = json!(category);
            ids.push(report(&repo, auth, &input).expect(201).json()["finding"]["id"].clone());
        }
        let list = |query: &[(&str, &str)]| {
            let mut request = repo.get("/findings");
            for (key, value) in query {
                request = request.query(key, value);
            }
            request.send().ok()
        };
        let found = |value: &Value| {
            value["findings"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| f["id"].clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(found(&list(&[])), [4, 3, 2, 1, 0].map(|i| ids[i].clone()));
        assert_eq!(
            found(&list(&[("severity", "critical,high")])),
            [ids[1].clone(), ids[0].clone()]
        );
        assert_eq!(found(&list(&[("category", "bug")])), [ids[1].clone()]);
        assert_eq!(
            found(&list(&[("path", "docs/")])),
            [ids[4].clone(), ids[3].clone()]
        );
        assert_eq!(found(&list(&[("path", "src/pay.py")])).len(), 3);
        assert_eq!(
            found(&list(&[("agent", "Claude Opus 5.5")])),
            [ids[3].clone(), ids[2].clone(), ids[1].clone()]
        );
        assert_eq!(
            found(&list(&[("branch", "main"), ("blocking", "true")])),
            [ids[1].clone(), ids[0].clone()]
        );
        assert_eq!(found(&list(&[("blocking", "false")])).len(), 3);
        assert!(found(&list(&[("branch", "nope")])).is_empty());
        let page = list(&[("limit", "2")]);
        assert_eq!(found(&page), [ids[4].clone(), ids[3].clone()]);
        assert_eq!(page["nextBefore"], ids[3]);
        let page = list(&[("limit", "2"), ("before", &ids[3].to_string())]);
        assert_eq!(found(&page), [ids[2].clone(), ids[1].clone()]);
        let last = list(&[("limit", "2"), ("before", &ids[1].to_string())]);
        assert_eq!(found(&last), [ids[0].clone()]);
        assert!(last["nextBefore"].is_null());
        for (key, value) in [
            ("status", "bogus"),
            ("severity", "x"),
            ("limit", "0"),
            ("limit", "201"),
            ("blocking", "maybe"),
        ] {
            expect_error(
                repo.get("/findings").query(key, value).send(),
                400,
                "invalid_request",
            );
        }

        // stats: ai reported r2,r3,r4 -> fixed r3 (low), false_positive r4 (medium), confirmed r2; human r1 stays open
        set_status(&repo, &ai, &ids[2], "fixed", "patched").expect(200);
        set_status(&repo, &ai, &ids[3], "false_positive", "n/a").expect(200);
        set_status(&repo, &human, &ids[1], "confirmed", "yes").expect(200);
        set_status(&repo, &human, &ids[4], "dismissed", "meh").expect(200);
        let stats = repo.get("/findings/stats").send().ok();
        let agents = stats["agents"].as_array().unwrap();
        assert_eq!(agents.len(), 2);
        let ai_stats = agents.iter().find(|a| a["actorKind"] == "ai").unwrap();
        assert_eq!(ai_stats["agent"], "Claude Opus 5.5");
        assert_eq!(
            (
                ai_stats["reported"].as_i64(),
                ai_stats["confirmed"].as_i64(),
                ai_stats["falsePositive"].as_i64(),
                ai_stats["dismissed"].as_i64(),
                ai_stats["fixed"].as_i64(),
                ai_stats["open"].as_i64()
            ),
            (Some(3), Some(1), Some(1), Some(0), Some(1), Some(0))
        );
        assert!((ai_stats["precision"].as_f64().unwrap() - 2.0 / 3.0).abs() < 1e-9);
        let human_stats = agents.iter().find(|a| a["actorKind"] == "human").unwrap();
        assert!(human_stats["agent"].is_null());
        assert_eq!(
            (
                human_stats["reported"].as_i64(),
                human_stats["dismissed"].as_i64(),
                human_stats["open"].as_i64()
            ),
            (Some(2), Some(1), Some(1))
        );
        assert!(human_stats["precision"].is_null());
        repo.get("/findings/stats")
            .query("days", "1")
            .send()
            .expect(200);
        for days in ["0", "366"] {
            expect_error(
                repo.get("/findings/stats").query("days", days).send(),
                400,
                "invalid_request",
            );
        }
    })
    .await;
}

#[tokio::test]
async fn pushes_flag_findings_whose_lines_changed() {
    run(|http| {
    let (repo, _, head) = setup(&http);
    let human = repo.owner.jwt();
    let id = |response: Resp| response.expect(201).json()["finding"]["id"].clone();
    let sql = id(report(&repo, &human, &body("src/pay.py", 4, 4, "high")));
    let import_line = id(report(&repo, &human, &{
        let mut input = body("src/pay.py", 1, 1, "low");
        input["rule"] = json!("imports");
        input
    }));
    let whole = id(report(
        &repo,
        &human,
        &json!({"ref":"main","path":"docs/readme.md","category":"documentation","severity":"low","title":"stale"}),
    ));
    let status = |id: &Value| detail(&repo, id)["status"].as_str().unwrap().to_owned();

    // another file, a line outside the range and an appended line leave the findings alone
    let other = commit(&repo, Some(&head), vec![upsert("src/other.py", "x = 1\n")]);
    let edited = PAY.replace("def pay(q):", "def pay(q, extra=None):");
    let other = commit(&repo, Some(&other), vec![upsert("src/pay.py", &edited)]);
    let other = commit(&repo, Some(&other), vec![upsert("src/pay.py", &format!("{edited}# end\n"))]);
    assert_eq!(status(&sql), "open");
    assert_eq!(status(&import_line), "open");
    assert_eq!(status(&whole), "open");

    // changing the reported line flags only the findings on it
    let changed = format!("{}# end\n", edited.replace("\"SELECT \" + q", "\"SELECT ?\""));
    let changed = commit(&repo, Some(&other), vec![upsert("src/pay.py", &changed)]);
    assert_eq!(status(&sql), "needs_recheck");
    assert_eq!(status(&import_line), "open");
    let full = detail(&repo, &sql);
    let last = full["history"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["fromStatus"], "open");
    assert_eq!(last["toStatus"], "needs_recheck");
    assert_eq!(last["reason"], format!("code changed in {}", &changed[..8]));
    assert!(last["actor"]["email"].is_null() && last["actor"]["actorKind"].is_null());
    assert_eq!(full["statusReason"], last["reason"]);
    // whole-file findings flag on any change of the file; closed findings are left alone
    let confirmed = set_status(&repo, &human, &import_line, "confirmed", "yes").ok();
    assert_eq!(confirmed["finding"]["status"], "confirmed");
    set_status(&repo, &human, &whole, "dismissed", "ok").expect(200);
    let gone =
        commit(&repo, Some(&changed), vec![upsert("docs/readme.md", "# docs\nchanged\n"), json!({"path":"src/pay.py","action":"delete"})]);
    assert_eq!(status(&whole), "dismissed");
    assert_eq!(status(&import_line), "needs_recheck", "deleting the file flags a confirmed finding");
    assert!(!gone.is_empty());})
    .await;
}

#[tokio::test]
async fn sync_push_branch_merge_and_pull_merge_flag_findings() {
    run(|http| {
    let (repo, _, head) = setup(&http);
    let human = repo.owner.jwt();
    let finding = |line: u32, rule: &str| {
        let mut input = body("src/pay.py", line, line, "high");
        input["rule"] = json!(rule);
        report(&repo, &human, &input).expect(201).json()["finding"]["id"].clone()
    };
    let (imports, sql, ret) = (finding(1, "imports"), finding(4, "sql"), finding(5, "return"));
    let status = |id: &Value| detail(&repo, id)["status"].as_str().unwrap().to_owned();

    // sync push of a commit that edits line 5 only
    let pushed = push1(&repo, "main", Some(&head), "push", &[("src/pay.py", PAY.replace("db.run(sql)", "db.run(sql, ())").as_bytes()), ("docs/readme.md", b"# docs\nhello\n")]);
    assert_eq!(status(&ret), "needs_recheck");
    assert_eq!((status(&imports), status(&sql)), ("open".into(), "open".into()));

    // a branch merge that edits line 4
    repo.post("/branches", &json!({"branchName":"feature","from":"main"})).send().expect(201);
    let tip = repo.get("/branches/feature").send().ok()["headCommitId"].as_str().unwrap().to_owned();
    assert_eq!(tip, pushed.id);
    let pushed_content = PAY.replace("db.run(sql)", "db.run(sql, ())");
    let edited = pushed_content.replace("\"SELECT \" + q", "\"SELECT ?\"");
    repo.post(
        "/commits",
        &json!({"branch":"feature","expectedParentCommit":tip,"message":"m","changes":[upsert("src/pay.py", &edited)]}),
    )
    .send()
    .expect(201);
    assert_eq!(status(&sql), "open");
    repo.post("/branches/merge", &json!({"sourceBranch":"feature","targetBranch":"main"})).send().expect(200);
    assert_eq!(status(&sql), "needs_recheck");
    assert_eq!(status(&imports), "open");

    // a pull request merge that edits line 1
    repo.post("/branches", &json!({"branchName":"pr","from":"main"})).send().expect(201);
    let tip = repo.get("/branches/pr").send().ok()["headCommitId"].as_str().unwrap().to_owned();
    repo.post(
        "/commits",
        &json!({"branch":"pr","expectedParentCommit":tip,"message":"m","changes":[upsert("src/pay.py", &edited.replace("import db", "import db as database"))]}),
    )
    .send()
    .expect(201);
    let pull = repo.post("/pull-requests", &json!({"title":"imports","sourceBranch":"pr","targetBranch":"main"})).send().expect(201).json();
    assert_eq!(status(&imports), "open");
    repo.post(&format!("/pull-requests/{}/merge", pull["id"]), &json!({})).send().expect(200);
    assert_eq!(status(&imports), "needs_recheck");})
    .await;
}

#[tokio::test]
async fn audit_records_findings_without_description_text() {
    run(|http| {
        let (repo, ai, _) = setup(&http);
        let created = report(&repo, &repo.owner.jwt(), &body("src/pay.py", 4, 4, "high"))
            .expect(201)
            .json();
        let id = created["finding"]["id"].clone();
        report(&repo, &ai, &body("src/pay.py", 4, 4, "high")).expect(200);
        repo.post(&format!("/findings/{id}/confirm"), &json!({}))
            .auth(&ai)
            .send()
            .expect(200);
        set_status(&repo, &repo.owner.jwt(), &id, "confirmed", "yes").expect(200);
        let audit = repo.get("/audit").query("limit", "200").send().ok();
        let events = audit["events"].as_array().unwrap();
        let of = |action: &str| {
            events
                .iter()
                .filter(|e| e["action"] == action)
                .collect::<Vec<_>>()
        };
        let creates = of("finding.create");
        assert_eq!(creates.len(), 2);
        assert_eq!(creates[0]["target"], "src/pay.py");
        assert_eq!(
            creates[0]["details"],
            json!({"findingId":id,"severity":"high","category":"security","created":false})
        );
        assert_eq!(creates[1]["details"]["created"], true);
        assert_eq!(creates[0]["actorKind"], "ai");
        assert_eq!(of("finding.confirm").len(), 1);
        assert_eq!(
            of("finding.status")[0]["details"],
            json!({"findingId":id,"from":"open","to":"confirmed"})
        );
        assert!(!audit.to_string().contains("secret-description-text"));
    })
    .await;
}

// ------------------------------------------------------------------ MCP

fn rpc(http: &Http, auth: &Auth, name: &str, arguments: Value) -> Value {
    let response = http
        .req("POST", "/mcp")
        .auth(auth)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}}))
        .send()
        .expect(200)
        .json();
    assert!(response.get("error").is_none(), "{response}");
    response["result"].clone()
}

fn data(result: Value) -> Value {
    assert_eq!(result["isError"], false, "{result}");
    result["structuredContent"].clone()
}

#[tokio::test]
async fn mcp_finding_tools_report_list_confirm_and_update() {
    run(|http| {
    let (repo, ai, _) = setup(&http);
    let list = http.req("POST", "/mcp").auth(&ai).json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"})).send().ok();
    let tools = list["result"]["tools"].as_array().unwrap();
    let tool = |name: &str| tools.iter().find(|t| t["name"] == name).unwrap_or_else(|| panic!("{name}"));
    for (name, read_only, permission) in [
        ("report_finding", false, "canRead"),
        ("list_findings", true, "canRead"),
        ("get_finding", true, "canRead"),
        ("confirm_finding", false, "canRead"),
        ("update_finding_status", false, "canPush"),
    ] {
        let tool = tool(name);
        assert_eq!(tool["annotations"]["readOnlyHint"], read_only, "{name}");
        if !read_only {
            assert_eq!(tool["annotations"]["destructiveHint"], false, "{name}");
        }
        assert_eq!(tool["_meta"]["fullrepo/requiredPermission"], permission, "{name}");
        assert_eq!(tool["outputSchema"]["type"], "object");
    }
    assert!(tool("report_finding")["description"].as_str().unwrap().contains("cannot close"));

    let reported = data(rpc(
        &http,
        &ai,
        "report_finding",
        json!({"repo":repo.key,"ref":"main","path":"src/pay.py","lineStart":4,"lineEnd":4,"category":"security",
            "severity":"high","rule":"sql-injection","title":"SQL built from input","description":"secret-description-text"}),
    ));
    assert_eq!(reported["created"], true);
    let id = reported["finding"]["id"].clone();
    assert_eq!(reported["finding"]["createdBy"]["actorKind"], "ai");
    assert_eq!(reported["finding"]["createdBy"]["agent"], "Claude Opus 5.5");

    let again = data(rpc(
        &http,
        &ai,
        "report_finding",
        json!({"repo":repo.key,"ref":"main","path":"src/pay.py","lineStart":4,"lineEnd":4,"category":"security","severity":"high","rule":"sql-injection","title":"x"}),
    ));
    assert_eq!(again["created"], false);

    let listed = data(rpc(&http, &ai, "list_findings", json!({"repo":repo.key,"blocking":true,"severity":"high","limit":5})));
    assert_eq!(listed["findings"].as_array().unwrap().len(), 1);
    assert!(listed["nextBefore"].is_null());
    let got = data(rpc(&http, &ai, "get_finding", json!({"repo":repo.key,"id":id})));
    assert_eq!(got["history"].as_array().unwrap().len(), 1);

    // a human confirms through REST, then the AI tool confirms: still deduplicated per reporter
    let confirmed = data(rpc(&http, &ai, "confirm_finding", json!({"repo":repo.key,"id":id})));
    assert_eq!(confirmed["finding"]["reporterCount"], 1);
    repo.post(&format!("/findings/{id}/confirm"), &json!({})).send().expect(200);
    assert_eq!(detail(&repo, &id)["reporterCount"], 2);

    // validation and permission errors surface as tool errors
    let bad =
        rpc(&http, &ai, "report_finding", json!({"repo":repo.key,"ref":"main","path":"nope.py","category":"bug","severity":"low","title":"t"}));
    assert_eq!(bad["isError"], true);
    assert!(bad["content"][0]["text"].as_str().unwrap().starts_with("invalid_request: "), "{bad}");
    // the AI may flag a blocking finding but not close it
    let moved = data(rpc(&http, &ai, "update_finding_status", json!({"repo":repo.key,"id":id,"status":"confirmed","reason":"reproduced"})));
    assert_eq!(moved["finding"]["status"], "confirmed");
    let blocked = rpc(&http, &ai, "update_finding_status", json!({"repo":repo.key,"id":id,"status":"fixed","reason":"done"}));
    assert_eq!(blocked["isError"], true);
    assert!(blocked["content"][0]["text"].as_str().unwrap().starts_with("human_approval_required: "), "{blocked}");
    assert_eq!(detail(&repo, &id)["status"], "confirmed");
    let invalid = http.req("POST", "/mcp")
        .auth(&ai)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"update_finding_status","arguments":{"repo":repo.key,"id":id,"status":"fixed"}}}))
        .send()
        .ok();
    assert_eq!(invalid["error"]["code"], -32602);
    // a reader token cannot change status
    let reader = http.new_user();
    grant(&repo, &reader, perms_with(false, &[("canRead", true)]));
    let reader_pat = http.new_pat(&reader, "reader");
    let denied =
        rpc(&http, &basic(&reader, &reader_pat), "update_finding_status", json!({"repo":repo.key,"id":id,"status":"dismissed","reason":"x"}));
    assert_eq!(denied["isError"], true);
    assert!(denied["content"][0]["text"].as_str().unwrap().starts_with("permission_denied: "), "{denied}");

    let audit = repo.get("/audit").query("limit", "200").send().ok();
    assert!(!audit.to_string().contains("secret-description-text"));
    assert!(audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["action"] == "mcp.call" && e["target"] == "report_finding" && e["outcome"] == "allowed"));})
    .await;
}
