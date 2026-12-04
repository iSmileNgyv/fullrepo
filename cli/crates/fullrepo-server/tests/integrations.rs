//! Task integrations are server-wide and hold credentials: only a platform admin manages or runs them.
mod common;

use common::*;
use serde_json::json;

#[tokio::test]
async fn only_admins_manage_integrations_and_fetching_stays_off_private_targets() {
    let server = Server::start().await;
    let http = Http::new(&server);
    tokio::task::spawn_blocking(move || {
        let admin = http
            .user_from(Spec::new("sub-integrations-admin", "root@contract.test"))
            .jwt();
        let user = http.new_user().jwt();
        // A live local target: the fetch must never reach it.
        let target = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        target.set_nonblocking(true).unwrap();
        let api_url = format!(
            "http://127.0.0.1:{}/tasks",
            target.local_addr().unwrap().port()
        );
        let body = json!({"type":"GENERIC","name":"tracker","enabled":true,
            "apiUrl":api_url,"httpMethod":"GET",
            "headers":[{"key":"Authorization","value":"Bearer secret"}]});
        {
            let (method, path) = ("POST", "/api/task-integrations");
            let response = http.req(method, path).auth(&user).json(&body).send();
            expect_error(response, 403, "permission_denied");
        }
        let created = http
            .req("POST", "/api/task-integrations")
            .auth(&admin)
            .json(&body)
            .send()
            .expect(200)
            .json();
        let id = created["id"].as_i64().unwrap();
        let path = format!("/api/task-integrations/{id}");
        for (method, path) in [
            ("GET", path.clone()),
            ("PUT", path.clone()),
            ("DELETE", path.clone()),
            ("POST", format!("{path}/fetch-tasks")),
        ] {
            let response = http
                .req(method, &path)
                .auth(&user)
                .json(&json!({"type":"GENERIC","name":"tracker","taskIds":["1"]}))
                .send();
            expect_error(response, 403, "permission_denied");
        }
        let listed = http
            .req("GET", "/api/task-integrations")
            .auth(&user)
            .send()
            .expect(200)
            .json();
        assert_eq!(
            listed[0]["headers"],
            json!([{"key":"Authorization","value":""}])
        );
        let listed = http
            .req("GET", "/api/task-integrations")
            .auth(&admin)
            .send()
            .expect(200)
            .json();
        assert_eq!(listed[0]["headers"][0]["value"], "Bearer secret");
        let refused = http
            .req("POST", &format!("{path}/fetch-tasks"))
            .auth(&admin)
            .json(&json!({"taskIds":["1"]}))
            .send();
        assert_eq!(refused.status, 502, "{}", refused.text());
        assert_eq!(
            target.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    })
    .await
    .unwrap();
    server.close().await;
}
