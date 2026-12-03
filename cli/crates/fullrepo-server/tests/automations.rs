mod common;

use chrono::{Duration, NaiveDateTime, Utc};
use common::{api_client::Client, server::Server};
use fullrepo_server::{automations::tick, webhooks::deliver_due};
use serde_json::{json, Value};

fn date(value: &Value) -> NaiveDateTime {
    chrono::DateTime::parse_from_rfc3339(value.as_str().unwrap())
        .unwrap()
        .naive_utc()
}

async fn request(
    client: &Client,
    method: &'static str,
    path: &str,
    body: Option<Value>,
    expected: u16,
) -> Value {
    let (status, response) = client.send(false, method, path, body).await;
    assert_eq!(status, expected, "{method} {path}: {response}");
    response
}

#[tokio::test]
async fn schedule_uses_local_time_skips_backlog_and_never_overlaps() {
    let server = Server::start().await;
    let client = Client::setup(&server, "automation-schedule").await;
    let auto = request(
        &client,
        "POST",
        "/automations",
        Some(json!({
            "kind":"weekly_report","schedule":"0 9 * * 1","timezone":"Asia/Baku"
        })),
        201,
    )
    .await;
    let id = auto["id"].as_i64().unwrap();
    let path = format!("/automations/{id}");

    // Monday morning in Baku, still Sunday in UTC. This also simulates months of downtime.
    let at = NaiveDateTime::parse_from_str("2030-06-02 21:00:00", "%Y-%m-%d %H:%M:%S").unwrap();
    sqlx::query("UPDATE fullrepo_automations SET next_run_at=$2 WHERE id=$1")
        .bind(id)
        .bind(at - Duration::days(90))
        .execute(&server.state.pool)
        .await
        .unwrap();
    let (first, concurrent) = tokio::join!(tick(&server.state, at), tick(&server.state, at));
    first.unwrap();
    concurrent.unwrap();
    let auto = request(&client, "GET", &path, None, 200).await;
    assert_eq!(auto["lastRunAt"], "2030-06-02T21:00:00.000Z");
    assert_eq!(auto["nextRunAt"], "2030-06-03T05:00:00.000Z");
    let runs = request(&client, "GET", "/automation-runs", None, 200).await;
    let runs = runs["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["trigger"], "schedule");
    assert_eq!(
        runs[0]["context"]["period"],
        json!({"from":"2030-05-27","to":"2030-06-02"})
    );

    tick(&server.state, date(&auto["nextRunAt"])).await.unwrap();
    let auto = request(&client, "GET", &path, None, 200).await;
    assert_eq!(auto["nextRunAt"], "2030-06-10T05:00:00.000Z");
    assert_eq!(auto["skippedRuns"], 1);
    tick(&server.state, at + Duration::hours(24)).await.unwrap();
    let runs = request(&client, "GET", "/automation-runs", None, 200).await;
    assert_eq!(runs["runs"].as_array().unwrap().len(), 1);
    assert_eq!(runs["runs"][0]["status"], "failed");
    assert_eq!(runs["runs"][0]["error"], "no_agent");
    server.close().await;
}

#[tokio::test]
async fn lease_expiry_retries_then_fails_and_agent_can_opt_out() {
    let server = Server::start().await;
    let client = Client::setup(&server, "automation-lease").await;
    let auto = request(
        &client,
        "POST",
        "/automations",
        Some(json!({"kind":"custom","enabled":false})),
        201,
    )
    .await;
    let manual = format!("/automations/{}/run", auto["id"]);
    let pending = request(&client, "POST", &manual, None, 201).await;
    let path = format!("/automation-runs/{}", pending["id"]);

    for attempt in 1..=3 {
        let claimed = request(&client, "POST", &format!("{path}/claim"), None, 200).await;
        assert_eq!(claimed["attempts"], attempt - 1);
        let renewed = request(&client, "POST", &format!("{path}/heartbeat"), None, 200).await;
        assert!(date(&renewed["leaseExpiresAt"]) >= date(&claimed["leaseExpiresAt"]));
        tick(
            &server.state,
            date(&renewed["leaseExpiresAt"]) + Duration::seconds(1),
        )
        .await
        .unwrap();
        let run = request(&client, "GET", &path, None, 200).await;
        assert_eq!(run["attempts"], attempt);
        if attempt < 3 {
            assert_eq!(run["status"], "pending");
            assert!(run["claimedAt"].is_null());
        } else {
            assert_eq!(run["status"], "failed");
            assert_eq!(run["error"], "timeout");
        }
    }

    let pending = request(&client, "POST", &manual, None, 201).await;
    let path = format!("/automation-runs/{}", pending["id"]);
    for retry in [true, false] {
        request(&client, "POST", &format!("{path}/claim"), None, 200).await;
        let result = request(
            &client,
            "POST",
            &format!("{path}/complete"),
            Some(json!({
                "status":"failed","summary":"Unable to complete","error":"agent_error","retry":retry
            })),
            200,
        )
        .await;
        assert_eq!(result["status"], if retry { "pending" } else { "failed" });
    }
    server.close().await;
}

#[tokio::test]
async fn pending_and_finished_webhooks_are_delivered() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let server = Server::start_config(|config| config.fullrepo.webhooks.allow_private = true).await;
    let client = Client::setup(&server, "automation-webhooks").await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/hook", listener.local_addr().unwrap());
    let receiver = tokio::spawn(async move {
        let mut bodies = Vec::new();
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            let mut buffer = [0; 4096];
            let (head, length) = loop {
                let count = stream.read(&mut buffer).await.unwrap();
                assert!(count > 0);
                bytes.extend_from_slice(&buffer[..count]);
                if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&bytes[..end]).to_ascii_lowercase();
                    let length: usize = headers
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length: "))
                        .unwrap()
                        .parse()
                        .unwrap();
                    break (end + 4, length);
                }
            };
            while bytes.len() < head + length {
                let count = stream.read(&mut buffer).await.unwrap();
                assert!(count > 0);
                bytes.extend_from_slice(&buffer[..count]);
            }
            bodies.push(serde_json::from_slice::<Value>(&bytes[head..head + length]).unwrap());
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
        }
        bodies
    });
    request(
        &client,
        "POST",
        "/webhooks",
        Some(json!({"name":"Automation webhook","url":url,
            "events":["automation.run.pending","automation.run.finished"]
        })),
        201,
    )
    .await;
    let automation = request(
        &client,
        "POST",
        "/automations",
        Some(json!({
            "kind":"custom","instructions":"é".repeat(2100)
        })),
        201,
    )
    .await;
    let run = request(
        &client,
        "POST",
        &format!("/automations/{}/run", automation["id"]),
        None,
        201,
    )
    .await;
    request(
        &client,
        "POST",
        &format!("/automation-runs/{}/cancel", run["id"]),
        None,
        200,
    )
    .await;

    assert_eq!(deliver_due(&server.state).await.unwrap(), 2);
    let bodies = tokio::time::timeout(std::time::Duration::from_secs(5), receiver)
        .await
        .unwrap()
        .unwrap();
    let pending = bodies
        .iter()
        .find(|body| body["event"] == "automation.run.pending")
        .unwrap();
    assert_eq!(pending["runId"], run["id"]);
    assert_eq!(pending["automationId"], automation["id"]);
    assert_eq!(pending["truncated"], true);
    assert_eq!(
        pending["instructions"].as_str().unwrap().chars().count(),
        2000
    );
    let finished = bodies
        .iter()
        .find(|body| body["event"] == "automation.run.finished")
        .unwrap();
    assert_eq!(finished["status"], "cancelled");
    assert!(finished.get("instructions").is_none());
    assert!(date(&run["createdAt"]) <= Utc::now().naive_utc());
    server.close().await;
}
