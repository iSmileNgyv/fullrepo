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
