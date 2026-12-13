mod common;

use common::{mint, Auth, Http, Server, Spec};
use serde_json::json;

#[tokio::test]
async fn repositoryless_calls_and_invalid_arguments_are_audited_once() {
    let server = Server::start().await;
    let http = Http::new(&server);
    tokio::task::spawn_blocking(move || {
        let repo = http.new_repo();
        let auth = repo.auth();
        for method in ["initialize", "ping", "tools/list"] {
            let response = http
                .req("POST", "/mcp")
                .auth(&auth)
                .json(&json!({"jsonrpc":"2.0","id":1,"method":method}))
                .send()
                .ok();
            assert!(response.get("result").is_some(), "{response}");
        }
        for (params, valid) in [
            (json!({"name":"list_repositories"}), true),
            (
                json!({"name":"get_tree","arguments":{"repo":repo.key,"unexpected":"discard me"}}),
                false,
            ),
        ] {
            let response = http
                .req("POST", "/mcp")
                .auth(&auth)
                .json(&json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":params}))
                .send()
                .ok();
            if valid {
                assert_eq!(response["result"]["isError"], false);
            } else {
                assert_eq!(response["error"]["code"], -32602);
            }
        }
    })
    .await
    .unwrap();

    type AuditRow = (
        String,
        Option<i64>,
        String,
        Option<String>,
        serde_json::Value,
    );
    let mut rows: Vec<AuditRow> = sqlx::query_as(
        "SELECT target,repository_id,outcome,reason,details FROM fullrepo_audit_events
             WHERE action='mcp.call' ORDER BY id",
    )
    .fetch_all(&server.state.pool)
    .await
    .unwrap();
    server.close().await;
    // O1: every call records how long it took on the server.
    for row in &mut rows {
        let duration = row.4.as_object_mut().unwrap().remove("durationMs");
        assert!(duration.is_some_and(|ms| ms.is_u64()), "{:?}", row.4);
    }
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows[0],
        (
            "list_repositories".into(),
            None,
            "allowed".into(),
            None,
            json!({"tool":"list_repositories"})
        )
    );
    assert!(rows[1].1.is_some());
    assert_eq!(rows[1].0, "get_tree");
    assert_eq!(rows[1].2, "failed");
    assert_eq!(rows[1].3.as_deref(), Some("invalid_params"));
    assert_eq!(rows[1].4, json!({"tool":"get_tree"}));
}

/// Both tokens are used first, so a verification already made for them must not outlive revocation or expiry.
#[tokio::test]
async fn used_tokens_are_rejected_once_revoked_or_expired() {
    let server = Server::start().await;
    let http = Http::new(&server);
    let (pat, task) = tokio::task::spawn_blocking({
        let http = http.clone();
        move || {
            let repo = http.new_repo();
            let task = repo
                .post(
                    "/task-tokens",
                    &json!({"name":"expires","writablePaths":["src/"]}),
                )
                .send()
                .expect(201)
                .json();
            for token in [&repo.pat.raw, task["token"].as_str().unwrap()] {
                for _ in 0..2 {
                    http.req("POST", "/mcp")
                        .bearer(token)
                        .json(&json!({"jsonrpc":"2.0","id":1,"method":"ping"}))
                        .send()
                        .expect(200);
                }
            }
            (repo.pat, task)
        }
    })
    .await
    .unwrap();
    sqlx::query("UPDATE fullrepo_user_tokens SET is_revoked=true WHERE id=$1")
        .bind(pat.id)
        .execute(&server.state.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE fullrepo_user_tokens SET expires_at=timezone('UTC', now()) - interval '1 hour' WHERE id=$1")
        .bind(task["id"].as_i64().unwrap())
        .execute(&server.state.pool)
        .await
        .unwrap();
    tokio::task::spawn_blocking(move || {
        for token in [&pat.raw, task["token"].as_str().unwrap()] {
            let rejected = http
                .req("POST", "/mcp")
                .bearer(token)
                .json(&json!({"jsonrpc":"2.0","id":1,"method":"ping"}))
                .send()
                .expect(401);
            assert!(rejected
                .header("www-authenticate")
                .unwrap()
                .ends_with(", error=\"invalid_token\""));
        }
    })
    .await
    .unwrap();
    server.close().await;
}

#[tokio::test]
async fn tool_deadline_records_one_timeout_event() {
    let server =
        Server::start_config(|config| config.fullrepo.mcp.call_timeout = "50ms".into()).await;
    let http = Http::new(&server);
    let repo = tokio::task::spawn_blocking({
        let http = http.clone();
        move || http.new_repo()
    })
    .await
    .unwrap();
    let mut tx = server.state.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE fullrepo_mcp_call_windows IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await
        .unwrap();
    let response = tokio::task::spawn_blocking(move || {
        http.req("POST", "/mcp")
            .auth(&repo.auth())
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
                "params":{"name":"list_branches","arguments":{"repo":repo.key}}}))
            .send()
            .ok()
    })
    .await
    .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(response["result"]["isError"], true);
    assert_eq!(response["result"]["structuredContent"]["error"], "timeout");
    let rows: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT outcome,reason FROM fullrepo_audit_events WHERE action='mcp.call'")
            .fetch_all(&server.state.pool)
            .await
            .unwrap();
    assert_eq!(rows, [("failed".into(), Some("timeout".into()))]);
    server.close().await;
}

#[tokio::test]
async fn oauth_scope_audience_and_repository_permissions() {
    let server = Server::start_config(|config| {
        config.fullrepo.mcp.required_scope = "custom:mcp".into();
    })
    .await;
    let audience = server.state.config.fullrepo.mcp.audience.clone();
    let http = Http::new(&server);
    tokio::task::spawn_blocking(move || {
        let repo = http.new_repo();
        let other = http.new_repo();
        let mut spec = Spec::new(&repo.owner.uid, &repo.owner.email);
        let tool = |auth: &Auth, key: &str| {
            http.req("POST", "/mcp")
                .auth(auth)
                .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
                    "params":{"name":"list_branches","arguments":{"repo":key}}}))
                .send()
        };
        let bearer = |spec: &Spec| Auth::Bearer(mint(&http.issuer, spec));

        spec.scope = Some("custom:mcp".into());
        let api = bearer(&spec);
        tool(&api, &repo.key).expect(401);
        let info = repo.get("/info").send().ok();
        assert_eq!(info["key"], repo.key);
        assert_eq!(repo.get("/info").auth(&api).send().ok(), info);

        spec.aud = vec![audience];
        for scope in [None, Some("openid mcp:tools custom:mcp:extra".into())] {
            spec.scope = scope;
            let response = tool(&bearer(&spec), &repo.key).expect(403);
            assert_eq!(
                response.header("www-authenticate"),
                Some(format!("Bearer error=\"insufficient_scope\", scope=\"custom:mcp\", resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\"", http.base()).as_str())
            );
            assert_eq!(response.json()["error"], "insufficient_scope");
        }
        spec.scope = Some("openid custom:mcp email".into());
        let mcp = bearer(&spec);
        repo.get("/info").auth(&mcp).send().expect(401);

        let pat = Auth::Bearer(repo.pat.raw.clone());
        for auth in [mcp, pat] {
            assert_eq!(tool(&auth, &repo.key).ok()["result"]["isError"], false);
            let blocked = tool(&auth, &other.key).ok();
            assert_eq!(blocked["result"]["isError"], true);
            assert_eq!(blocked["result"]["structuredContent"]["error"], "permission_denied");
        }
        let task = repo
            .post("/task-tokens", &json!({"name":"mcp","writablePaths":["src/"]}))
            .send()
            .expect(201)
            .json();
        let task = Auth::Bearer(task["token"].as_str().unwrap().to_owned());
        assert_eq!(tool(&task, &repo.key).ok()["result"]["isError"], false);
        let blocked = tool(&task, &other.key).ok();
        assert_eq!(blocked["result"]["isError"], true);
        assert_eq!(blocked["result"]["structuredContent"]["error"], "permission_denied");
        repo.get("/info").auth(&task).send().expect(200);
        other.get("/info").auth(&task).send().expect(403);
    })
    .await
    .unwrap();
    server.close().await;
}

#[tokio::test]
async fn oauth_mcp_calls_are_audited_as_ai_and_rest_actions_as_human() {
    let server = Server::start().await;
    let audience = server.state.config.fullrepo.mcp.audience.clone();
    let http = Http::new(&server);
    let result = tokio::task::spawn_blocking(move || {
        let repo = http.new_repo();
        let mut spec = Spec::new(&repo.owner.uid, &repo.owner.email);
        spec.scope = Some("mcp:tools".into());
        let agent = "ə".repeat(100);
        spec.azp = Some(format!(" {agent}extra "));
        let rest = Auth::Bearer(mint(&http.issuer, &spec));
        repo.post("/branches", &json!({"branchName":"rest-oauth"}))
            .auth(&rest)
            .send()
            .expect(201);

        spec.aud = vec![audience];
        let mcp = Auth::Bearer(mint(&http.issuer, &spec));
        let result = http
            .req("POST", "/mcp")
            .auth(&mcp)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
                "params":{"name":"list_branches","arguments":{"repo":repo.key}}}))
            .send()
            .ok();
        assert_eq!(result["result"]["isError"], false);

        let audit = repo.get("/audit").send().ok();
        let events = audit["events"].as_array().unwrap();
        let mcp_event = events
            .iter()
            .find(|event| event["action"] == "mcp.call")
            .unwrap();
        assert_eq!(mcp_event["actorKind"], "ai");
        assert_eq!(mcp_event["agent"], agent);
        let rest_event = events
            .iter()
            .find(|event| event["action"] == "branch.create")
            .unwrap();
        assert_eq!(rest_event["actorKind"], "human");
        assert!(rest_event["agent"].is_null());
    })
    .await;
    server.close().await;
    result.unwrap();
}

#[tokio::test]
async fn concurrent_calls_share_one_rate_limit() {
    const LIMIT: u32 = 5;
    const CALLS: usize = 20;
    let server = Server::start_config(|config| config.fullrepo.mcp.calls_per_minute = LIMIT).await;
    let http = Http::new(&server);
    let user = tokio::task::spawn_blocking({
        let http = http.clone();
        move || http.new_user()
    })
    .await
    .unwrap();
    let mut spec = Spec::new(&user.uid, &user.email);
    spec.aud = vec![server.state.config.fullrepo.mcp.audience.clone()];
    spec.scope = Some("mcp:tools".into());
    let auth = Auth::Bearer(mint(&http.issuer, &spec));

    // Start away from the database's minute boundary so all calls share one window.
    let remaining: f64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM date_trunc('minute', statement_timestamp())
            + interval '1 minute' - statement_timestamp())::float8",
    )
    .fetch_one(&server.state.pool)
    .await
    .unwrap();
    if remaining < 5.0 {
        tokio::time::sleep(std::time::Duration::from_secs_f64(remaining + 0.1)).await;
    }

    let barrier = std::sync::Arc::new(std::sync::Barrier::new(CALLS));
    let mut calls = tokio::task::JoinSet::new();
    for id in 0..CALLS {
        let (barrier, http, auth) = (barrier.clone(), http.clone(), auth.clone());
        calls.spawn_blocking(move || {
            barrier.wait();
            http.req("POST", "/mcp")
                .auth(&auth)
                .json(&json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
                    "params":{"name":"list_repositories"}}))
                .send()
        });
    }
    let (mut allowed, mut limited) = (0, 0);
    while let Some(response) = calls.join_next().await {
        let response = response.unwrap();
        match response.status {
            200 => {
                assert_eq!(response.ok()["result"]["isError"], false);
                allowed += 1;
            }
            429 => {
                assert_eq!(
                    response.json()["error"],
                    json!({"code":-32000,"message":"rate_limited"})
                );
                limited += 1;
            }
            status => panic!("Unexpected MCP status {status}: {:?}", response.json()),
        }
    }
    server.close().await;
    assert_eq!(allowed, LIMIT as usize);
    assert_eq!(limited, CALLS - LIMIT as usize);
}

#[tokio::test]
async fn gc_removes_mcp_windows_older_than_one_hour() {
    let server = Server::start().await;
    sqlx::query(
        "INSERT INTO fullrepo_mcp_call_windows (window_start,is_token,caller_id,calls) VALUES
         (statement_timestamp() - interval '61 minutes', false, 1, 1),
         (statement_timestamp() - interval '59 minutes', false, 2, 1)",
    )
    .execute(&server.state.pool)
    .await
    .unwrap();
    fullrepo_server::gc::sweep(&server.state, chrono::Utc::now().naive_utc())
        .await
        .unwrap();
    let callers: Vec<i64> = sqlx::query_scalar("SELECT caller_id FROM fullrepo_mcp_call_windows")
        .fetch_all(&server.state.pool)
        .await
        .unwrap();
    server.close().await;
    assert_eq!(callers, [2]);
}
