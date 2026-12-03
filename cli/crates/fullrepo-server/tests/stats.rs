mod common;

use common::*;
use serde_json::{json, Value};

#[tokio::test]
async fn counts_activity_between_utc_midnights_and_current_state() {
    let server = Server::start().await;
    let http = Http::new(&server);
    let repo = tokio::task::spawn_blocking(move || http.new_repo())
        .await
        .unwrap();

    sqlx::raw_sql(
        r#"
INSERT INTO fullrepo_commits (repository_id,commit_id,branch,files,created_at)
SELECT r.id, data.commit_id, data.branch, '[]', data.stamp::timestamp
FROM fullrepo_repositories r CROSS JOIN (VALUES
    ('before','main','2026-11-30 23:59:59.999999'),
    ('first','main','2026-12-01'),
    ('last','main','2026-12-02 23:59:59.999999'),
    ('topic','alpha','2026-12-02'),
    ('after','main','2026-12-03')
) data(commit_id,branch,stamp);

INSERT INTO fullrepo_commits (repository_id,commit_id,branch,files,created_at)
SELECT r.id, 'extra-' || n, 'b' || n, '[]', '2026-12-02'
FROM fullrepo_repositories r CROSS JOIN generate_series(1,9) AS n;

INSERT INTO fullrepo_audit_events (repository_id,occurred_at,actor_kind,action,outcome,reason,details)
SELECT r.id, data.stamp::timestamp, data.actor_kind, data.action, data.outcome, data.reason, data.details::jsonb
FROM fullrepo_repositories r CROSS JOIN (VALUES
    ('2026-12-01','human','push','allowed',NULL,'{"commits":3}'),
    ('2026-12-02','ai','push','allowed',NULL,'{"commits":2}'),
    ('2026-12-02','ai','commit.create','allowed',NULL,'{}'),
    ('2026-12-02','human','push','failed',NULL,'{"commits":99}'),
    ('2026-12-02','ai','push','blocked','task_branch_only','{"commits":99}'),
    ('2026-12-02','ai','push','blocked','task_branch_only','{}'),
    ('2026-12-02','human','push','blocked',NULL,'{}'),
    ('2026-12-03','ai','push','allowed',NULL,'{"commits":99}')
) data(stamp,actor_kind,action,outcome,reason,details);

INSERT INTO fullrepo_pull_requests (repository_id,title,status,source_branch,target_branch,created_at,updated_at)
SELECT r.id, data.status, data.status, 'topic', 'main', data.created::timestamp, data.updated::timestamp
FROM fullrepo_repositories r CROSS JOIN (VALUES
    ('OPEN','2026-11-30','2026-12-01'),
    ('MERGED','2026-11-30','2026-12-01'),
    ('CLOSED','2026-12-02','2026-12-02'),
    ('CLOSED','2026-12-02','2026-12-03')
) data(status,created,updated);

INSERT INTO fullrepo_findings (repository_id,branch,commit_id,path,category,severity,title,
    fingerprint,status,created_at,created_by,actor_kind)
SELECT r.id, 'main', 'first', 'a', data.category, data.severity, data.category, data.category,
    data.status, data.stamp::timestamp, r.owner_id, 'human'
FROM fullrepo_repositories r CROSS JOIN (VALUES
    ('security','high','fixed','2026-12-01'),
    ('bug','low','confirmed','2026-12-02'),
    ('quality','critical','needs_recheck','2026-11-30')
) data(category,severity,status,stamp);

INSERT INTO fullrepo_finding_events (finding_id,to_status,reason,created_at)
SELECT f.id, data.status, 'fixture', data.stamp::timestamp
FROM fullrepo_findings f CROSS JOIN (VALUES
    ('false_positive','2026-12-01'), ('fixed','2026-12-02'), ('dismissed','2026-12-03')
) data(status,stamp) WHERE f.category='security';

INSERT INTO fullrepo_doc_pages (repository_id,section,context_kind,title,slug,content,version,
    outdated,archived,created_at,updated_at)
SELECT r.id, data.section, data.context_kind, data.slug, data.slug, '', 1,
    data.outdated, data.archived, '2026-12-01', '2026-12-01'
FROM fullrepo_repositories r CROSS JOIN (VALUES
    ('docs',NULL,'guide',true,false),
    ('docs',NULL,'archived',true,true),
    ('context','overview','overview',false,false),
    ('reports',NULL,'report',false,false)
) data(section,context_kind,slug,outdated,archived);

INSERT INTO fullrepo_doc_versions (page_id,version,title,content,user_id,actor_kind,created_at)
SELECT p.id, 1, p.title, '', r.owner_id, 'human',
    CASE WHEN p.archived THEN '2026-11-30'::timestamp ELSE p.created_at END
FROM fullrepo_doc_pages p JOIN fullrepo_repositories r ON r.id=p.repository_id;

INSERT INTO fullrepo_doc_events (page_id,kind,reason,created_at)
SELECT id, 'outdated', 'fixture', '2026-12-02' FROM fullrepo_doc_pages WHERE slug='guide';

INSERT INTO fullrepo_user_tokens (user_id,token_name,token_prefix,token_hash,is_revoked,repository_id,
    task_ref,created_at,expires_at,finished_at,finish_status)
SELECT r.owner_id, 'fixture', 'fixture', 'fixture', data.finished IS NOT NULL, r.id,
    data.task_ref, data.stamp::timestamp, '2026-12-04', data.finished::timestamp, data.status
FROM fullrepo_repositories r CROSS JOIN (VALUES
    ('T-1','2026-12-01','2026-12-02','done'),
    ('T-2','2026-12-02','2026-12-03','failed'),
    ('T-3','2026-11-30','2026-12-01','cancelled'),
    (NULL,'2026-12-01',NULL,NULL)
) data(task_ref,stamp,finished,status);
"#,
    )
    .execute(&server.state.pool)
    .await
    .unwrap();

    let result = tokio::task::spawn_blocking(move || {
        let mut stats = repo.get("/stats")
            .query("from", "2026-12-01").query("to", "2026-12-02").send().ok();
        let generated = stats.as_object_mut().unwrap().remove("generatedAt").unwrap();
        chrono::DateTime::parse_from_rfc3339(generated.as_str().unwrap()).unwrap();
        let branches: Vec<_> = [json!({"branch":"main","commits":2}), json!({"branch":"alpha","commits":1})]
            .into_iter()
            .chain((1..=8).map(|n| json!({"branch":format!("b{n}"),"commits":1})))
            .collect();
        assert_eq!(stats, json!({
            "period":{"from":"2026-12-01","to":"2026-12-02"},
            "commits":{"total":12,"human":3,"ai":3,"branches":branches},
            "pulls":{"opened":2,"merged":1,"closed":1,"openNow":1},
            "findings":{"new":2,
                "bySeverity":{"info":0,"low":1,"medium":0,"high":1,"critical":0},
                "byCategory":{"security":1,"bug":1,"performance":0,"quality":0,"documentation":0,"other":0},
                "closed":{"fixed":1,"dismissed":0,"false_positive":1},"openNow":2,"blockingNow":1},
            "docs":{"updated":2,"flaggedOutdated":1,"outdatedNow":1},
            "tasks":{"started":2,"finished":{"done":1,"failed":0,"cancelled":1}},
            "blocked":{"total":3,"byReason":[{"reason":"task_branch_only","count":2},{"reason":"unknown","count":1}]}
        }));
        let other = repo.http.new_repo();
        let empty = other.get("/stats").query("to", "2026-12-02").send().ok();
        assert_eq!(empty["period"], json!({"from":"2026-11-26","to":"2026-12-02"}));
        assert_eq!(empty["commits"], json!({"total":0,"human":0,"ai":0,"branches":[]}));
        assert_eq!(empty["blocked"], json!({"total":0,"byReason":[]}));
    }).await;
    server.close().await;
    result.unwrap();
}

#[tokio::test]
async fn validates_periods_and_checks_read_permission() {
    run(|http| {
        let repo = http.new_repo();
        for (from, to, field) in [
            ("2026-2-01", "2026-12-01", "from"),
            ("2026-12-01", "2026-02-29", "to"),
            ("2026-12-02", "2026-12-01", "from"),
            ("2023-12-31", "2024-12-31", "from"),
        ] {
            let request = repo.get("/stats").query("from", from).query("to", to);
            assert_eq!(
                expect_error(request.send(), 400, "invalid_request")["field"],
                field
            );
        }
        repo.get("/stats")
            .query("from", "2024-01-01")
            .query("to", "2024-12-31")
            .send()
            .expect(200);
        let defaults = repo.get("/stats").send().ok();
        let generated_at = defaults["generatedAt"].as_str().unwrap();
        let today = chrono::DateTime::parse_from_rfc3339(generated_at)
            .unwrap()
            .date_naive();
        assert_eq!(
            defaults["period"],
            json!({"from":(today-chrono::Days::new(6)).to_string(),"to":today.to_string()})
        );
        let reader = http.new_user();
        expect_error(
            repo.get("/stats").auth(&reader.jwt()).send(),
            403,
            "permission_denied",
        );
        grant(&repo, &reader, perms_with(false, &[("canRead", true)]));
        repo.get("/stats").auth(&reader.jwt()).send().expect(200);
        let input = json!({"from":"2026-12-01","to":"2026-12-02","commentary":"Read only"});
        expect_error(
            repo.post("/reports", &input).auth(&reader.jwt()).send(),
            403,
            "permission_denied",
        );
    })
    .await;
}

#[tokio::test]
async fn report_versions_keep_server_computed_stats() {
    run(|http| {
        let repo = http.new_repo();
        let ai = http
            .req("POST", "/api/auth/tokens")
            .auth(&repo.owner.jwt())
            .json(&json!({"tokenName":"Reports AI","kind":"ai","agent":"Reporter"}))
            .send()
            .ok();
        let ai = Auth::Bearer(ai["rawToken"].as_str().unwrap().to_owned());
        let mut input =
            json!({"from":"2026-01-01","to":"9999-12-31","commentary":"First private commentary"});
        expect_error(repo.post("/reports", &input).send(), 400, "invalid_request");
        let date = chrono::Utc::now().date_naive().to_string();
        input["from"] = json!(date);
        input["to"] = json!(date);
        input["stats"] = json!({"commits":{"total":999}});
        let first = repo
            .post("/reports", &input)
            .auth(&ai)
            .send()
            .expect(201)
            .json();
        assert_eq!(first["section"], "reports");
        assert_eq!(first["slug"], format!("report-{date}-{date}"));
        assert_eq!(first["title"], format!("Report {date} – {date}"));
        assert_eq!(first["content"], input["commentary"]);
        assert_eq!(first["version"], 1);
        assert_eq!(first["updatedBy"]["agent"], "Reporter");
        assert_eq!(first["stats"]["commits"]["total"], 0);

        let doc = repo
            .post(
                "/docs",
                &json!({"title":"Guide","content":"Guide","stats":{"injected":true}}),
            )
            .send()
            .expect(201)
            .json();
        assert_eq!(doc.get("stats"), Some(&Value::Null));
        input["title"] = json!("New title");
        input["commentary"] = json!("Second private commentary");
        let second = repo.post("/reports", &input).auth(&ai).send().ok();
        assert_eq!(second["id"], first["id"]);
        assert_eq!(second["version"], 2);
        assert_eq!(second["title"], input["title"]);
        assert_eq!(second["content"], input["commentary"]);
        assert_eq!(second["stats"]["docs"]["updated"], 1);
        assert_eq!(first["stats"]["docs"]["updated"], 0);

        let path = format!("/docs/{}", first["id"]);
        let edited = repo
            .put(
                &path,
                &json!({"baseVersion":2,"content":"Edited","stats":null}),
            )
            .send()
            .ok();
        assert_eq!(edited["version"], 3);
        assert_eq!(edited["stats"], second["stats"]);
        assert_eq!(
            repo.get(&path).query("version", "3").send().ok()["stats"],
            second["stats"]
        );
        assert_eq!(
            repo.get(&path).query("version", "1").send().ok()["stats"],
            first["stats"]
        );
        assert_eq!(
            repo.get(&path).query("version", "2").send().ok()["stats"],
            second["stats"]
        );

        let audit = repo.get("/audit").send().ok();
        let events = audit["events"].as_array().unwrap();
        for (action, version) in [
            ("doc.create", 1),
            ("doc.update", 2),
            ("report.write", 1),
            ("report.write", 2),
        ] {
            let event = events
                .iter()
                .find(|event| {
                    event["action"] == action
                        && event["details"]["pageId"] == first["id"]
                        && event["details"]["version"] == version
                })
                .unwrap();
            assert_eq!(event["actorKind"], "ai");
            let mut details = json!({"pageId":first["id"],"version":version});
            if action == "report.write" {
                details["from"] = json!(date);
                details["to"] = json!(date);
            }
            assert_eq!(event["details"], details);
        }
        assert!(!audit.to_string().contains("private commentary"));

        repo.post(&format!("{path}/archive"), &json!({"reason":"Superseded"}))
            .send()
            .expect(200);
        let replacement = repo.post("/reports", &input).send().expect(201).json();
        assert_ne!(replacement["id"], first["id"]);
        assert_eq!(replacement["version"], 1);
    })
    .await;
}

#[tokio::test]
async fn mcp_lists_and_dispatches_report_tools() {
    run(|http| {
        let repo = http.new_repo();
        let rpc = |method, params: Value| {
            http.req("POST", "/mcp")
                .auth(&repo.auth())
                .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
                .send()
                .ok()
        };
        let list = rpc("tools/list", json!({}));
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 26);
        for (name, read_only, permission) in [
            ("get_repo_stats", true, "canRead"),
            ("write_report", false, "canPush"),
        ] {
            let tool = tools.iter().find(|tool| tool["name"] == name).unwrap();
            assert_eq!(tool["annotations"]["readOnlyHint"], read_only);
            assert_eq!(tool["_meta"]["fullrepo/requiredPermission"], permission);
        }
        let call = |name, arguments| {
            let response = rpc("tools/call", json!({"name":name,"arguments":arguments}));
            assert_eq!(response["result"]["isError"], false, "{response}");
            response["result"]["structuredContent"].clone()
        };
        let period = json!({"repo":repo.key,"from":"2026-12-01","to":"2026-12-02"});
        let stats = call("get_repo_stats", period.clone());
        assert_eq!(
            stats["period"],
            json!({"from":"2026-12-01","to":"2026-12-02"})
        );
        let mut input = period;
        input["commentary"] = json!("No commits during the period.");
        let report = call("write_report", input);
        assert_eq!(report["version"], 1);
        assert_eq!(report["stats"]["period"], stats["period"]);
        assert_eq!(report["stats"]["commits"], stats["commits"]);
    })
    .await;
}
