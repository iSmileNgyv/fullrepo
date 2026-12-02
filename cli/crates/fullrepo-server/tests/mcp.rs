mod common;

use common::{Http, Server};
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

    let rows: Vec<(
        String,
        Option<i64>,
        String,
        Option<String>,
        serde_json::Value,
    )> = sqlx::query_as(
        "SELECT target,repository_id,outcome,reason,details FROM fullrepo_audit_events
             WHERE action='mcp.call' ORDER BY id",
    )
    .fetch_all(&server.state.pool)
    .await
    .unwrap();
    server.close().await;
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

#[tokio::test]
async fn expired_pat_and_task_tokens_are_rejected() {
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
            (repo.pat, task)
        }
    })
    .await
    .unwrap();
    sqlx::query("UPDATE fullrepo_user_tokens SET expires_at=timezone('UTC', now()) - interval '1 hour' WHERE id=$1 OR id=$2")
        .bind(pat.id)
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
