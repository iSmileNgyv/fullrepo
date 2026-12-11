//! Experimental runners and workspaces (docs/AI-CODING-PLAN.md, S0), through MCP.
//!
//! Tests marked `ignored` start real containers and need a container engine with `python:3.12-slim`:
//! `cargo test -p fullrepo-server --test workspaces -- --include-ignored --nocapture`
mod common;

use common::{granted_user, Http, Repo, Server, User};
use fullrepo_runner::{
    agent::{self, Exit},
    identity::{self, Config, Policy},
    protocol::{self, JobRef, Message, SeqRef},
    sandbox::Sandbox,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message as Frame;
use tokio_util::sync::CancellationToken;

/// Test-only signing key.
const KEY: &str = "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=";

async fn start() -> (Server, Http) {
    let server = Server::start_config(|config| {
        config.fullrepo.runners.enabled = true;
        config.fullrepo.runners.signing_key = KEY.into();
        config.fullrepo.mcp.calls_per_minute = 10_000;
    })
    .await;
    fullrepo_server::runners::prepare(&server.state.pool)
        .await
        .unwrap();
    let http = Http::new(&server);
    (server, http)
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(work).await {
        Ok(value) => value,
        Err(error) => std::panic::resume_unwind(error.into_panic()),
    }
}

/// An MCP client with one credential and repository.
#[derive(Clone)]
struct Mcp {
    http: Http,
    token: String,
    repo: String,
}

impl Mcp {
    fn result(&self, name: &str, mut arguments: Value) -> Value {
        if arguments.get("repo").is_none() && name != "get_image_probe" {
            arguments["repo"] = json!(self.repo);
        }
        self.http
            .req("POST", "/mcp")
            .bearer(&self.token)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}}))
            .send()
            .ok()
    }

    async fn call(&self, name: &'static str, arguments: Value) -> Value {
        let client = self.clone();
        let answer = blocking(move || client.result(name, arguments)).await;
        assert_eq!(answer["result"]["isError"], false, "{name}: {answer}");
        answer["result"]["structuredContent"].clone()
    }

    async fn refused(&self, name: &'static str, arguments: Value) -> String {
        let client = self.clone();
        let answer = blocking(move || client.result(name, arguments)).await;
        assert_eq!(answer["result"]["isError"], true, "{name}: {answer}");
        answer["result"]["structuredContent"]["error"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    /// Runs a command to its end.
    async fn run(&self, workspace: &str, command: &str) -> Value {
        self.run_for(workspace, command, 60).await
    }

    async fn run_for(&self, workspace: &str, command: &str, seconds: u64) -> Value {
        let started = self
            .call(
                "start_execution",
                json!({"workspaceId":workspace,"command":command,"timeoutSeconds":seconds}),
            )
            .await;
        for _ in 0..10 {
            let state = self
                .call(
                    "get_execution",
                    json!({"executionId":started["id"],"waitSeconds":15}),
                )
                .await;
            if state["status"] != "running" {
                return state;
            }
        }
        panic!("{command} did not end");
    }
}

fn token(http: &Http, user: &User, kind: &str) -> String {
    http.req("POST", "/api/auth/tokens")
        .auth(&user.jwt())
        .json(&json!({"tokenName":format!("{kind} token"),"kind":kind}))
        .send()
        .ok()["rawToken"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// An AI token of the repository's owner.
fn owner(http: &Http, repo: &Repo) -> Mcp {
    Mcp {
        http: http.clone(),
        token: token(http, &repo.owner, "ai"),
        repo: repo.key.clone(),
    }
}

/// An AI token of another user with the given permissions on the repository.
fn member(http: &Http, repo: &Repo) -> (User, Mcp) {
    let flags = json!({"canRead":true,"canPull":true,"canPush":true,"canCreateBranch":true,
        "canDeleteBranch":true,"canMerge":true,"canCreateTag":true,"canDeleteTag":true,
        "canManageRepo":true,"canBypassTaskPolicy":false});
    let user = granted_user(repo, flags.clone());
    let created = http
        .req("POST", "/api/auth/tokens")
        .auth(&user.jwt())
        .json(&json!({"tokenName":"ai token","kind":"ai"}))
        .send()
        .ok();
    // Tokens of members need an explicit permission row.
    http.req(
        "PUT",
        &format!(
            "/api/auth/tokens/{}/permissions/{}",
            created["id"], repo.key
        ),
    )
    .auth(&user.jwt())
    .json(&flags)
    .send()
    .expect(200);
    let client = Mcp {
        http: http.clone(),
        token: created["rawToken"].as_str().unwrap().to_owned(),
        repo: repo.key.clone(),
    };
    (user, client)
}

fn enrollment(http: &Http, user: &User, repo: &str) -> String {
    http.req("POST", "/api/runners/enrollments")
        .auth(&user.jwt())
        .json(&json!({"name":"test runner","repositories":[repo]}))
        .send()
        .expect(201)
        .json()["enrollToken"]
        .as_str()
        .unwrap()
        .to_owned()
}

struct Runner {
    id: String,
    directory: tempfile::TempDir,
    stop: CancellationToken,
    task: tokio::task::JoinHandle<anyhow::Result<Exit>>,
}

fn policy() -> Policy {
    Policy {
        memory_mb: 256,
        pids: 64,
        disk_mb: 16,
        log_bytes: 64 * 1024,
        ..Policy::default()
    }
}

impl Runner {
    async fn start(http: &Http, user: &User, repo: &str) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let (http, user, repo) = (http.clone(), user.clone(), repo.to_owned());
        let path = directory.path().join("state");
        let state = path.clone();
        let config = blocking(move || {
            let token = enrollment(&http, &user, &repo);
            identity::enroll(&state, http.base().parse().unwrap(), &token, policy()).unwrap()
        })
        .await;
        let stop = CancellationToken::new();
        let task = Self::spawn(&path, stop.clone());
        Self {
            id: config.runner_id,
            directory,
            stop,
            task,
        }
    }

    fn spawn(
        state: &std::path::Path,
        stop: CancellationToken,
    ) -> tokio::task::JoinHandle<anyhow::Result<Exit>> {
        let (config, key) = identity::load(state).unwrap();
        tokio::spawn(agent::run(config, key, stop))
    }

    fn config(&self) -> Config {
        identity::load(&self.directory.path().join("state"))
            .unwrap()
            .0
    }

    fn sandbox(&self) -> Sandbox {
        Sandbox::new(self.id.clone(), policy())
    }

    /// Stops the process and removes what it created.
    async fn finish(self) {
        self.stop.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(30), self.task).await;
        let sandbox = Sandbox::new(self.id.clone(), policy());
        for workspace in sandbox.list().await.unwrap() {
            sandbox.destroy(&workspace.id).await.unwrap();
        }
        assert!(sandbox.list().await.unwrap().is_empty());
    }
}

async fn status(client: &Mcp, runner: &str, wanted: &str) {
    for _ in 0..150 {
        let list = client.call("list_runners", json!({})).await;
        let found = list["runners"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == runner)
            .map(|item| item["status"].clone());
        if found == Some(json!(wanted)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("runner did not become {wanted}");
}

async fn workspace(client: &Mcp, runner: &str) -> String {
    let created = client
        .call("create_workspace", json!({"runnerId":runner}))
        .await;
    assert_eq!(created["status"], "ready", "{created}");
    created["id"].as_str().unwrap().to_owned()
}

fn evidence(name: &str, value: impl std::fmt::Display) {
    eprintln!("[evidence] {name}: {value}");
}

// ------------------------------------------------------------------ without containers

#[tokio::test]
async fn the_feature_is_off_by_default() {
    common::run(|http| {
        let repo = http.new_repo();
        let list = http
            .req("POST", "/mcp")
            .auth(&repo.auth())
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))
            .send()
            .ok();
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 42);
        assert!(!list.to_string().contains("create_workspace"));
        let client = owner(&http, &repo);
        let answer = client.result("list_runners", json!({}));
        assert_eq!(answer["error"]["code"], -32602);
        for (method, path) in [
            ("GET", "/api/runners".to_owned()),
            ("POST", "/runner/v1/enroll".into()),
            ("GET", format!("/api/repositories/{}/runners", repo.key)),
        ] {
            let response = http
                .req(method, &path)
                .auth(&repo.owner.jwt())
                .json(&json!({}))
                .send();
            assert_eq!(response.status, 404, "{path}");
        }
    })
    .await;
}

#[tokio::test]
async fn tools_are_listed_with_annotations_and_the_image_probe_hides_its_answer() {
    let (server, http) = start().await;
    blocking(move || {
        let repo = http.new_repo();
        let client = owner(&http, &repo);
        let list = http
            .req("POST", "/mcp")
            .bearer(&client.token)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))
            .send()
            .ok();
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 42 + 11);
        for (name, read_only, destructive) in [
            ("list_runners", true, Value::Null),
            ("get_workspace", true, Value::Null),
            ("read_workspace_file", true, Value::Null),
            ("get_execution", true, Value::Null),
            ("get_execution_logs", true, Value::Null),
            ("get_image_probe", true, Value::Null),
            ("create_workspace", false, json!(false)),
            ("write_workspace_file", false, json!(false)),
            ("start_execution", false, json!(false)),
            ("cancel_execution", false, json!(false)),
            ("destroy_workspace", false, json!(true)),
        ] {
            let tool = tools.iter().find(|tool| tool["name"] == name).unwrap();
            assert_eq!(tool["annotations"]["readOnlyHint"], read_only, "{name}");
            assert_eq!(
                tool["annotations"]["destructiveHint"], destructive,
                "{name}"
            );
            assert!(tool["description"].as_str().unwrap().len() <= 600);
        }
        let probe = || client.result("get_image_probe", json!({"seed":"s0"}));
        let first = probe();
        assert_eq!(first, probe(), "deterministic");
        let image = &first["result"]["content"][1];
        assert_eq!(image["type"], "image");
        assert_eq!(image["mimeType"], "image/png");
        assert!(image["data"].as_str().unwrap().starts_with("iVBORw0KGgo"));
        let answer = http
            .req("GET", "/api/image-probe/s0")
            .auth(&repo.owner.jwt())
            .send()
            .ok();
        let text = first["result"]["content"][0]["text"].as_str().unwrap();
        assert!(!text.contains(answer["number"].as_str().unwrap()), "{text}");
        for key in ["topLeft", "topRight", "bottomLeft", "bottomRight"] {
            let color = answer[key].as_str().unwrap().split(' ').next().unwrap();
            assert!(!text.contains(color), "{text}");
        }
        http.req("GET", "/api/image-probe/s0")
            .bearer(&client.token)
            .send()
            .expect(403);
        evidence("image probe expected answer (seed s0)", answer);
    })
    .await;
    server.close().await;
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// A protocol-level runner without a sandbox, to send messages a correct runner would not.
struct Fake {
    id: String,
    key: ed25519_dalek::SigningKey,
    url: String,
}

impl Fake {
    fn enroll(http: &Http, token: &str, seed: u8, capabilities: &[&str]) -> (u16, Value, Self) {
        let key = ed25519_dalek::SigningKey::from_bytes(&[seed; 32]);
        let response = http
            .req("POST", "/runner/v1/enroll")
            .json(&json!({"enroll_token":token,"public_key":protocol::encode_public(&key),"kind":"sandbox",
                "version":"test","capabilities":capabilities,"host":{"os":"linux","arch":"test"}}))
            .send();
        let (status, body) = (response.status, response.json());
        let fake = Self {
            id: body["runner_id"].as_str().unwrap_or_default().into(),
            key,
            url: http.base().replace("http://", "ws://") + "/runner/v1",
        };
        (status, body, fake)
    }

    async fn authenticate(&self, as_runner: &str, capabilities: &[&str]) -> Socket {
        let (mut socket, _) = tokio_tungstenite::connect_async(&self.url).await.unwrap();
        let Message::Challenge { nonce, .. } = next(&mut socket).await.unwrap() else {
            panic!("expected a challenge")
        };
        let auth = Message::Auth {
            runner_id: as_runner.into(),
            signature: protocol::sign(&self.key, &protocol::auth_payload(&nonce, as_runner)),
            version: "test".into(),
            capabilities: capabilities.iter().map(|name| name.to_string()).collect(),
        };
        put(&mut socket, &auth).await;
        socket
    }
}

async fn put(socket: &mut Socket, message: &Message) {
    let text = serde_json::to_string(message).unwrap();
    socket.send(Frame::text(text)).await.unwrap();
}

/// The next message, or the close code.
async fn next(socket: &mut Socket) -> Result<Message, u16> {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(10), socket.next()).await;
        match frame.unwrap().unwrap().unwrap() {
            Frame::Text(text) => return Ok(serde_json::from_str(&text).unwrap()),
            Frame::Close(close) => return Err(close.unwrap().code.into()),
            _ => {}
        }
    }
}

#[tokio::test]
async fn enrollment_is_for_people_once_and_for_repositories_they_can_change() {
    let (server, http) = start().await;
    blocking(move || {
        let repo = http.new_repo();
        let foreign = http.new_repo();
        let request = |auth: &common::Auth, key: &str| {
            http.req("POST", "/api/runners/enrollments")
                .auth(auth)
                .json(&json!({"name":"r","repositories":[key]}))
                .send()
                .status
        };
        assert_eq!(
            request(&repo.auth(), &repo.key),
            403,
            "a PAT cannot add runners"
        );
        assert_eq!(request(&repo.owner.jwt(), &foreign.key), 403);
        let token = enrollment(&http, &repo.owner, &repo.key);
        assert_eq!(Fake::enroll(&http, &token, 1, &protocol::tool::ALL).0, 200);
        assert_eq!(
            Fake::enroll(&http, &token, 2, &protocol::tool::ALL).0,
            401,
            "used twice"
        );
        assert_eq!(
            Fake::enroll(&http, "fre_wrong", 3, &protocol::tool::ALL).0,
            401
        );
    })
    .await;
    server.close().await;
}

#[tokio::test]
async fn a_runner_without_a_sandbox_connects_but_gets_no_work() {
    let (server, http) = start().await;
    let (client, fake) = blocking({
        let http = http.clone();
        move || {
            let repo = http.new_repo();
            let token = enrollment(&http, &repo.owner, &repo.key);
            let (_, _, fake) = Fake::enroll(&http, &token, 1, &["fs.read", "exec.run"]);
            (owner(&http, &repo), fake)
        }
    })
    .await;
    let mut socket = fake.authenticate(&fake.id, &["fs.read", "exec.run"]).await;
    assert!(matches!(next(&mut socket).await, Ok(Message::Ready { .. })));
    status(&client, &fake.id, "unsupported").await;
    let code = client
        .refused("create_workspace", json!({"runnerId":fake.id}))
        .await;
    assert_eq!(code, "runner_unsupported");
    server.close().await;
}

#[tokio::test]
async fn runners_cannot_impersonate_or_touch_each_others_jobs() {
    let (server, http) = start().await;
    let (repo, a, b) = blocking({
        let http = http.clone();
        move || {
            let (a, b) = (http.new_repo(), http.new_repo());
            let ta = enrollment(&http, &a.owner, &a.key);
            let tb = enrollment(&http, &b.owner, &b.key);
            let a_runner = Fake::enroll(&http, &ta, 1, &protocol::tool::ALL).2;
            let b_runner = Fake::enroll(&http, &tb, 2, &protocol::tool::ALL).2;
            (a, a_runner, b_runner)
        }
    })
    .await;
    // B's key with A's identity.
    let mut thief = b.authenticate(&a.id, &protocol::tool::ALL).await;
    assert_eq!(next(&mut thief).await.unwrap_err(), protocol::CLOSE_REVOKED);

    // A running job of A's runner.
    let pool = &server.state.pool;
    let (repo_id, user_id): (i64, i64) =
        sqlx::query_as("SELECT id,owner_id FROM fullrepo_repositories WHERE repo_key=$1")
            .bind(&repo.key)
            .fetch_one(pool)
            .await
            .unwrap();
    let (workspace, job_id) = (
        "wsp_00000000000000000000000001",
        "job_00000000000000000000000001",
    );
    sqlx::query("INSERT INTO fullrepo_workspaces (id,repository_id,user_id,runner_id,profile,status,created_at,expires_at)
         VALUES ($1,$2,$3,$4,'python','ready',now(),now()+interval '1 hour')")
        .bind(workspace).bind(repo_id).bind(user_id).bind(&a.id).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO fullrepo_executions (id,workspace_id,runner_id,command,timeout_seconds,status,lease_expires_at,created_at)
         VALUES ($1,$2,$3,'true',600,'running',(now() AT TIME ZONE 'UTC')+interval '1 minute',now() AT TIME ZONE 'UTC')")
        .bind(job_id).bind(workspace).bind(&a.id).execute(pool).await.unwrap();
    let execution = || async {
        sqlx::query_as::<_, (String, Option<i32>, i64)>(
            "SELECT status,exit_code,log_bytes FROM fullrepo_executions WHERE id=$1",
        )
        .bind(job_id)
        .fetch_one(pool)
        .await
        .unwrap()
    };

    let mut socket = b.authenticate(&b.id, &[]).await;
    match next(&mut socket).await.unwrap() {
        Message::Ready { leases, .. } => assert!(leases.is_empty(), "B sees no job of A"),
        other => panic!("{other:?}"),
    }
    let job = JobRef {
        job_id: job_id.into(),
        attempt: 1,
    };
    let reference = |seq| SeqRef {
        job: job.clone(),
        seq,
    };
    let event = |seq| Message::JobEvent {
        reference: reference(seq),
        at: String::new(),
        kind: "log".into(),
        stream: Some("stdout".into()),
        text: Some("forged".into()),
    };
    let result = |code: i32| Message::JobResult {
        reference: reference(9),
        status: protocol::Status::Succeeded,
        output: Some(json!({"exit_code":code})),
        error: None,
    };
    put(&mut socket, &Message::JobAccept { job: job.clone() }).await;
    for forged in [event(1), result(0)] {
        put(&mut socket, &forged).await;
        assert!(matches!(
            next(&mut socket).await,
            Ok(Message::JobRevoked(_))
        ));
    }
    assert_eq!(execution().await, ("running".into(), None, 0));
    evidence(
        "foreign runner's log and result",
        "answered job.revoked; execution unchanged",
    );

    // The right runner: a repeated message is stored once and the first result stays.
    let mut socket = a.authenticate(&a.id, &[]).await;
    match next(&mut socket).await.unwrap() {
        Message::Ready { leases, .. } => assert_eq!(leases, std::slice::from_ref(&job)),
        other => panic!("{other:?}"),
    }
    for message in [event(1), event(1), result(3)] {
        put(&mut socket, &message).await;
        assert!(matches!(next(&mut socket).await, Ok(Message::Ack(_))));
    }
    put(&mut socket, &result(0)).await;
    assert!(matches!(
        next(&mut socket).await,
        Ok(Message::JobRevoked(_))
    ));
    assert_eq!(execution().await, ("completed".into(), Some(3), 6));
    server.close().await;
}

/// No runner is connected: the lease ends, the execution is reported as lost and not repeated.
#[tokio::test]
async fn a_lost_execution_is_reported_and_the_expired_workspace_ends() {
    let (server, http) = start().await;
    let (client, fake) = blocking(move || {
        let repo = http.new_repo();
        let token = enrollment(&http, &repo.owner, &repo.key);
        let fake = Fake::enroll(&http, &token, 1, &protocol::tool::ALL).2;
        (owner(&http, &repo), fake)
    })
    .await;
    let pool = &server.state.pool;
    sqlx::query("INSERT INTO fullrepo_workspaces (id,repository_id,user_id,runner_id,profile,status,created_at,expires_at)
         SELECT 'wsp_1',id,owner_id,$2,'python','ready',now() AT TIME ZONE 'UTC',(now() AT TIME ZONE 'UTC')-interval '1 second'
         FROM fullrepo_repositories WHERE repo_key=$1")
        .bind(&client.repo).bind(&fake.id).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO fullrepo_executions (id,workspace_id,runner_id,command,timeout_seconds,status,lease_expires_at,created_at)
         VALUES ('job_1','wsp_1',$1,'true',600,'running',(now() AT TIME ZONE 'UTC')-interval '1 second',now() AT TIME ZONE 'UTC')")
        .bind(&fake.id).execute(pool).await.unwrap();
    fullrepo_server::runners::tick(&server.state).await.unwrap();
    let execution = client
        .call("get_execution", json!({"executionId":"job_1"}))
        .await;
    assert_eq!(execution["status"], "lost");
    let workspace = client
        .call("get_workspace", json!({"workspaceId":"wsp_1"}))
        .await;
    assert_eq!(workspace["status"], "expired");
    status(&client, &fake.id, "offline").await;
    server.close().await;
}

// ------------------------------------------------------------------ with real containers

const BROKEN: &str = "def add(a, b):\n    return a - b\n";
const TESTS: &str = "import unittest\nfrom calculator import add\n\n\nclass CalculatorTest(unittest.TestCase):\n    def test_add(self):\n        self.assertEqual(add(2, 3), 5)\n\n\nif __name__ == \"__main__\":\n    unittest.main()\n";

#[tokio::test]
#[ignore = "needs a container engine"]
async fn failing_tests_are_fixed_through_mcp() {
    let (server, http) = start().await;
    let (repo, client) = blocking({
        let http = http.clone();
        move || {
            let repo = http.new_repo();
            let client = owner(&http, &repo);
            (repo, client)
        }
    })
    .await;
    let runner = Runner::start(&http, &repo.owner, &repo.key).await;
    status(&client, &runner.id, "online").await;
    let request = json!({"runnerId":runner.id,"idempotencyKey":"poc"});
    let created = client.call("create_workspace", request.clone()).await;
    assert_eq!(created["status"], "ready", "{created}");
    let again = client.call("create_workspace", request).await;
    assert_eq!(
        again["id"], created["id"],
        "a repeated request creates nothing"
    );
    let id = created["id"].as_str().unwrap().to_owned();
    evidence("workspace", &created);
    for (path, content) in [("calculator.py", BROKEN), ("test_calculator.py", TESTS)] {
        let written = client
            .call(
                "write_workspace_file",
                json!({"workspaceId":id,"path":path,"content":content}),
            )
            .await;
        assert_eq!(written["created"], true);
        assert_eq!(written["hash"], protocol::sha256_hex(content.as_bytes()));
    }
    let test = "python3 -m unittest -v test_calculator";
    let failed = client.run(&id, test).await;
    evidence("first run", &failed);
    assert_eq!(failed["status"], "completed");
    assert_eq!(failed["exitCode"], 1);
    assert!(failed["logTail"]
        .as_str()
        .unwrap()
        .contains("AssertionError: -1 != 5"));
    let logs = client
        .call(
            "get_execution_logs",
            json!({"executionId":failed["id"],"stream":"stderr"}),
        )
        .await;
    assert!(logs.to_string().contains("FAILED (failures=1)"), "{logs}");

    let source = client
        .call(
            "read_workspace_file",
            json!({"workspaceId":id,"path":"calculator.py"}),
        )
        .await;
    assert_eq!(source["content"], BROKEN);
    let line = client
        .call(
            "read_workspace_file",
            json!({"workspaceId":id,"path":"calculator.py","startLine":2,"endLine":2}),
        )
        .await;
    assert_eq!(line["content"], "    return a - b\n");
    let fixed = BROKEN.replace("a - b", "a + b");
    let change = |hash: &Value| json!({"workspaceId":id,"path":"calculator.py","content":fixed,"expectedHash":hash});
    client
        .call("write_workspace_file", change(&source["hash"]))
        .await;
    let stale = client
        .refused("write_workspace_file", change(&source["hash"]))
        .await;
    assert_eq!(stale, "conflict", "the old hash no longer allows a write");

    let start = json!({"workspaceId":id,"command":test,"idempotencyKey":"second"});
    let first = client.call("start_execution", start.clone()).await;
    let repeated = client.call("start_execution", start).await;
    assert_eq!(
        first["id"], repeated["id"],
        "a repeated request runs nothing"
    );
    let passed = client
        .call(
            "get_execution",
            json!({"executionId":first["id"],"waitSeconds":20}),
        )
        .await;
    evidence("second run", &passed);
    assert_eq!(passed["status"], "completed");
    assert_eq!(passed["exitCode"], 0);
    assert!(passed["logTail"].as_str().unwrap().contains("OK"));
    let last = client
        .call(
            "read_workspace_file",
            json!({"workspaceId":id,"path":"calculator.py"}),
        )
        .await;
    assert_eq!(last["content"], fixed);

    // A dropped connection: the workspace and its files are still there.
    runner.stop.cancel();
    status(&client, &runner.id, "offline").await;
    let code = client
        .refused(
            "read_workspace_file",
            json!({"workspaceId":id,"path":"calculator.py"}),
        )
        .await;
    assert_eq!(code, "runner_offline");
    let mut runner = runner;
    runner.stop = CancellationToken::new();
    let state = runner.directory.path().join("state");
    tokio::time::sleep(Duration::from_secs(2)).await;
    runner.task = Runner::spawn(&state, runner.stop.clone());
    status(&client, &runner.id, "online").await;
    let last = client
        .call(
            "read_workspace_file",
            json!({"workspaceId":id,"path":"calculator.py"}),
        )
        .await;
    assert_eq!(last["content"], fixed);
    evidence("runner restart", "workspace files recovered");

    assert_eq!(runner.sandbox().list().await.unwrap().len(), 1);
    let destroyed = client
        .call("destroy_workspace", json!({"workspaceId":id}))
        .await;
    assert_eq!(destroyed["status"], "destroyed");
    assert!(runner.sandbox().list().await.unwrap().is_empty());
    let gone = client
        .refused(
            "start_execution",
            json!({"workspaceId":id,"command":"true"}),
        )
        .await;
    assert_eq!(gone, "workspace_not_ready");

    let audited: Vec<(String, i64)> = sqlx::query_as(
        "SELECT CASE WHEN action='mcp.call' THEN 'mcp:'||target ELSE action END,count(*)
         FROM fullrepo_audit_events WHERE action LIKE 'workspace.%' OR action LIKE 'execution.%'
            OR action LIKE 'runner.%' OR details ? 'workspaceId' OR details ? 'executionId'
         GROUP BY 1 ORDER BY 1",
    )
    .fetch_all(&server.state.pool)
    .await
    .unwrap();
    evidence("audit", format!("{audited:?}"));
    for action in [
        "runner.enrollment",
        "workspace.create",
        "execution.start",
        "workspace.destroy",
        "mcp:start_execution",
    ] {
        assert!(audited.iter().any(|(name, _)| name == action), "{action}");
    }
    let leaked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM fullrepo_audit_events WHERE details::text LIKE '%unittest%' OR details::text LIKE '%return a%'",
    )
    .fetch_one(&server.state.pool)
    .await
    .unwrap();
    assert_eq!(leaked, 0, "commands and content stay out of the audit");
    runner.finish().await;
    server.close().await;
}

#[tokio::test]
#[ignore = "needs a container engine"]
async fn another_user_gets_nothing_even_with_full_repository_rights() {
    let (server, http) = start().await;
    let (repo, a, b_user, b, task) = blocking({
        let http = http.clone();
        move || {
            let repo = http.new_repo();
            let a = owner(&http, &repo);
            let (user, b) = member(&http, &repo);
            let task = repo
                .post(
                    "/task-tokens",
                    &json!({"name":"task","writablePaths":["src/"]}),
                )
                .send()
                .expect(201)
                .json()["token"]
                .as_str()
                .unwrap()
                .to_owned();
            (repo, a, user, b, task)
        }
    })
    .await;
    let runner = Runner::start(&http, &repo.owner, &repo.key).await;
    status(&a, &runner.id, "online").await;
    let id = workspace(&a, &runner.id).await;
    let secret = json!({"workspaceId":id,"path":"a.txt","content":"A's file"});
    a.call("write_workspace_file", secret).await;
    let execution = a.run(&id, "echo private output").await["id"].clone();
    let sleeping = a
        .call(
            "start_execution",
            json!({"workspaceId":id,"command":"sleep 50"}),
        )
        .await["id"]
        .clone();

    let found = b.call("list_runners", json!({})).await;
    assert_eq!(found["runners"], json!([]));
    evidence("B list_runners", &found);
    // A task token of A's own does not reach a workspace it did not create either.
    let task = Mcp {
        token: task,
        ..a.clone()
    };
    for client in [&b, &task] {
        for (tool, arguments, code) in [
            (
                "get_workspace",
                json!({"workspaceId":id}),
                "workspace_not_found",
            ),
            (
                "read_workspace_file",
                json!({"workspaceId":id,"path":"a.txt"}),
                "workspace_not_found",
            ),
            (
                "write_workspace_file",
                json!({"workspaceId":id,"path":"a.txt","content":"x"}),
                "workspace_not_found",
            ),
            (
                "start_execution",
                json!({"workspaceId":id,"command":"id"}),
                "workspace_not_found",
            ),
            (
                "get_execution",
                json!({"executionId":execution}),
                "execution_not_found",
            ),
            (
                "get_execution_logs",
                json!({"executionId":execution}),
                "execution_not_found",
            ),
            (
                "cancel_execution",
                json!({"executionId":sleeping}),
                "execution_not_found",
            ),
            (
                "destroy_workspace",
                json!({"workspaceId":id}),
                "workspace_not_found",
            ),
        ] {
            assert_eq!(client.refused(tool, arguments).await, code, "{tool}");
            evidence("refused", format!("{tool} -> {code}"));
        }
    }
    let create = b
        .refused("create_workspace", json!({"runnerId":runner.id}))
        .await;
    assert_eq!(create, "runner_not_found");
    evidence("B create_workspace on A's runner", create);
    // The right user with another repository's key.
    let other = blocking({
        let http = http.clone();
        let user = repo.owner.clone();
        move || http.new_repo_for(&user, json!({})).key
    })
    .await;
    let crossed = a
        .refused("get_workspace", json!({"repo":other,"workspaceId":id}))
        .await;
    assert_eq!(crossed, "workspace_not_found");
    let not_allowed = a
        .refused(
            "create_workspace",
            json!({"repo":other,"runnerId":runner.id}),
        )
        .await;
    assert_eq!(
        not_allowed, "runner_not_found",
        "the owner did not allow this repository"
    );
    // B cannot revoke A's runner.
    let revoke = format!("/api/runners/{}", runner.id);
    let status_code = blocking({
        let (http, revoke, auth) = (http.clone(), revoke.clone(), b_user.jwt());
        move || http.req("DELETE", &revoke).auth(&auth).send().status
    })
    .await;
    assert_eq!(status_code, 404);

    // Nothing of A changed.
    let file = a
        .call(
            "read_workspace_file",
            json!({"workspaceId":id,"path":"a.txt"}),
        )
        .await;
    assert_eq!(file["content"], "A's file");
    let state = a
        .call("get_execution", json!({"executionId":sleeping}))
        .await;
    assert_eq!(state["status"], "running");

    // A revoked token cannot do anything new.
    let revoked = blocking({
        let (http, user) = (http.clone(), repo.owner.clone());
        move || {
            let tokens = http
                .req("GET", "/api/auth/tokens")
                .auth(&user.jwt())
                .send()
                .ok();
            let id = tokens
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["kind"] == "ai")
                .unwrap()["id"]
                .clone();
            http.req("DELETE", &format!("/api/auth/tokens/{id}"))
                .auth(&user.jwt())
                .send()
                .expect(204);
            id
        }
    })
    .await;
    let http_status = blocking({
        let a = a.clone();
        move || {
            a.http.req("POST", "/mcp").bearer(&a.token)
                .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"start_execution",
                    "arguments":{"repo":a.repo,"workspaceId":"x","command":"id"}}}))
                .send().status
        }
    })
    .await;
    assert_eq!(http_status, 401);
    evidence(
        "revoked token",
        format!("token {revoked} -> HTTP {http_status}"),
    );

    // A revoked runner is disconnected, removes its sandboxes and cannot come back.
    blocking({
        let (http, auth) = (http.clone(), repo.owner.jwt());
        move || http.req("DELETE", &revoke).auth(&auth).send().expect(204)
    })
    .await;
    let mut runner = runner;
    let exit = tokio::time::timeout(Duration::from_secs(30), &mut runner.task)
        .await
        .unwrap();
    assert_eq!(exit.unwrap().unwrap(), Exit::Revoked);
    assert!(runner.sandbox().list().await.unwrap().is_empty());
    let (config, key) = identity::load(&runner.directory.path().join("state")).unwrap();
    let again = agent::run(config, key, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(again, Exit::Revoked);
    evidence(
        "revoked runner",
        "disconnected, sandboxes removed, reconnect refused",
    );
    server.close().await;
}

#[tokio::test]
#[ignore = "needs a container engine"]
async fn the_sandbox_holds() {
    let (server, http) = start().await;
    let (repo, client) = blocking({
        let http = http.clone();
        move || {
            let repo = http.new_repo();
            let client = owner(&http, &repo);
            (repo, client)
        }
    })
    .await;
    let runner = Runner::start(&http, &repo.owner, &repo.key).await;
    status(&client, &runner.id, "online").await;
    let id = workspace(&client, &runner.id).await;
    let other = workspace(&client, &runner.id).await;
    // The server allows three; this runner's owner allows two.
    let full = client
        .call("create_workspace", json!({"runnerId":runner.id}))
        .await;
    assert_eq!(full["status"], "failed");
    assert!(
        full["error"].as_str().unwrap().starts_with("runner_full"),
        "{full}"
    );
    evidence("workspace limit of the runner", &full["error"]);

    for path in ["../x", "/etc/passwd", "a/../../x", "a//b", "a\\b", "."] {
        let code = client
            .refused("read_workspace_file", json!({"workspaceId":id,"path":path}))
            .await;
        assert_eq!(code, "invalid_path", "{path}");
        let code = client
            .refused(
                "write_workspace_file",
                json!({"workspaceId":id,"path":path,"content":"x"}),
            )
            .await;
        assert_eq!(code, "invalid_path", "{path}");
    }
    evidence("path traversal", "6 forms refused for read and write");

    client.run(&id, "ln -s /etc/passwd link; ln -s /etc dir; ln -s ../../etc/passwd up; mkfifo pipe; mkdir real").await;
    for path in ["link", "dir/passwd", "up"] {
        let code = client
            .refused("read_workspace_file", json!({"workspaceId":id,"path":path}))
            .await;
        assert_eq!(code, "symlink_refused", "{path}");
        let code = client
            .refused(
                "write_workspace_file",
                json!({"workspaceId":id,"path":path,"content":"x"}),
            )
            .await;
        assert_eq!(code, "symlink_refused", "{path}");
    }
    let code = client
        .refused(
            "read_workspace_file",
            json!({"workspaceId":id,"path":"pipe"}),
        )
        .await;
    assert_eq!(code, "invalid_path");
    evidence(
        "symlinks",
        "file, directory and relative links refused; FIFO refused without hanging",
    );

    // Host, credentials, network, privileges.
    let state = runner.directory.path().join("state");
    let secret = std::fs::read(state.join("identity.key")).unwrap();
    assert_eq!(secret.len(), 32);
    let script = format!(
        "id; echo caps $(grep CapEff /proc/self/status); grep -E 'NoNewPrivs|Seccomp:' /proc/self/status; \
         ls {state} /Users /home/* /var/run/docker.sock /run/docker.sock 2>&1; \
         env; cat /proc/mounts | grep -vE '^(proc|sysfs|cgroup|mqueue|devpts) '; \
         touch /usr/x /etc/x 2>&1; ls /sys/class/net; \
         python3 -c \"import socket; socket.create_connection(('1.1.1.1',443),3)\" 2>&1 | tail -1; \
         python3 -c \"import socket; socket.create_connection(('host.docker.internal',{port}),3)\" 2>&1 | tail -1; \
         ps aux 2>/dev/null; ls /proc | grep -E '^[0-9]+$' | wc -l",
        state = state.display(),
        port = server.address.port()
    );
    let probe = client.run(&id, &script).await;
    let text = client
        .call(
            "get_execution_logs",
            json!({"executionId":probe["id"],"limit":20}),
        )
        .await["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["text"].as_str().unwrap())
        .collect::<String>();
    evidence("inside the sandbox", format!("\n{text}"));
    assert!(text.contains("uid=10001"));
    assert!(text.contains("CapEff: 0000000000000000"));
    assert!(text.contains("NoNewPrivs:\t1"));
    assert!(text.contains("Seccomp:\t2"));
    assert!(
        text.matches("No such file").count() >= 4,
        "host paths and engine socket are absent"
    );
    assert!(text.matches("Read-only file system").count() == 2);
    assert!(text.contains("Network is unreachable"));
    assert!(
        text.contains("Name or service not known")
            || text.contains("Temporary failure in name resolution")
    );
    assert!(!text.contains(&runner.id) && !text.contains("fr_") && !text.contains("FULLREPO"));
    // Another workspace of the same runner.
    client
        .call(
            "write_workspace_file",
            json!({"workspaceId":other,"path":"only-here","content":"x"}),
        )
        .await;
    let code = client
        .refused(
            "read_workspace_file",
            json!({"workspaceId":id,"path":"only-here"}),
        )
        .await;
    assert_eq!(code, "file_not_found");

    // Limits.
    let memory = client
        .run(
            &id,
            "python3 -c \"b=bytearray(400*1024*1024); print('allocated')\"",
        )
        .await;
    assert_eq!(memory["exitCode"], 137, "{memory}");
    evidence(
        "memory limit",
        format!(
            "400 MB in a 256 MB workspace -> exit {}",
            memory["exitCode"]
        ),
    );
    let disk = client
        .run(&id, "head -c 40000000 /dev/zero > big; ls -l big; rm big")
        .await;
    assert!(
        disk["logTail"].as_str().unwrap().contains("No space left"),
        "{disk}"
    );
    evidence(
        "disk limit",
        "40 MB into a 16 MB workspace -> No space left on device",
    );
    let logs = client.run(&id, "yes 0123456789 | head -c 5000000").await;
    assert_eq!(logs["logTruncated"], true);
    assert!(logs["logBytes"].as_i64().unwrap() <= 64 * 1024);
    evidence(
        "log limit",
        format!("5 MB of output -> {} bytes kept", logs["logBytes"]),
    );
    let cpu = client.run(&id, "cat /sys/fs/cgroup/cpu.max /sys/fs/cgroup/pids.max /sys/fs/cgroup/memory.max /sys/fs/cgroup/memory.swap.max").await;
    evidence(
        "cgroup cpu.max pids.max memory.max memory.swap.max",
        cpu["logTail"].to_string(),
    );
    assert!(
        cpu["logTail"]
            .as_str()
            .unwrap()
            .starts_with("100000 100000\n64\n268435456\n0\n"),
        "{cpu}"
    );

    // A timeout stops a process that detached itself and ignores SIGTERM, and a fork bomb.
    let alive = "ls /proc | grep -cE '^[0-9]+$'";
    let baseline = client.run(&id, alive).await["logTail"].clone();
    let hidden =
        "setsid sh -c 'trap \"\" TERM HUP; while :; do date >> beat; sleep 0.2; done' & sleep 100";
    let timed = client.run_for(&id, hidden, 2).await;
    assert_eq!(timed["status"], "timed_out", "{timed}");
    let beat = client
        .run(
            &id,
            "a=$(wc -l < beat); sleep 1; b=$(wc -l < beat); echo $a $b",
        )
        .await;
    let beat = beat["logTail"].as_str().unwrap().trim().to_owned();
    let (before, after) = beat.split_once(' ').unwrap();
    assert_eq!(before, after, "the detached process is gone");
    evidence(
        "timeout",
        format!(
            "timed_out after {}; detached process stopped ({beat})",
            timed["error"]
        ),
    );
    let bomb = client
        .run_for(&id, "f() { f | f & }; f; sleep 100", 4)
        .await;
    assert!(
        matches!(
            bomb["status"].as_str(),
            Some("timed_out" | "completed" | "failed")
        ),
        "{bomb}"
    );
    let after = client.run(&id, alive).await;
    assert_eq!(after["logTail"], baseline, "no process is left: {after}");
    evidence(
        "fork bomb",
        format!(
            "{}; processes before and after: {}",
            bomb["status"], baseline
        ),
    );
    let state = client
        .call("get_workspace", json!({"workspaceId":id}))
        .await;
    assert_eq!(state["status"], "ready");

    // Cancellation, and one execution at a time.
    let long = client
        .call(
            "start_execution",
            json!({"workspaceId":id,"command":"echo begun; sleep 100"}),
        )
        .await;
    let second = client
        .refused(
            "start_execution",
            json!({"workspaceId":id,"command":"true"}),
        )
        .await;
    assert_eq!(second, "execution_running");
    tokio::time::sleep(Duration::from_secs(1)).await;
    let cancelled = client
        .call("cancel_execution", json!({"executionId":long["id"]}))
        .await;
    assert_eq!(cancelled["status"], "cancelled", "{cancelled}");
    let again = client
        .call("cancel_execution", json!({"executionId":long["id"]}))
        .await;
    assert_eq!(again["status"], "cancelled");
    evidence("cancellation", &cancelled);

    // Cleanup touches this workspace only.
    client
        .call("destroy_workspace", json!({"workspaceId":id}))
        .await;
    let left = runner.sandbox().list().await.unwrap();
    assert_eq!(
        left.iter().map(|w| w.id.as_str()).collect::<Vec<_>>(),
        [other.as_str()]
    );
    let file = client
        .call(
            "read_workspace_file",
            json!({"workspaceId":other,"path":"only-here"}),
        )
        .await;
    assert_eq!(file["content"], "x");
    evidence("cleanup", "destroyed workspace gone, the other one intact");
    assert_eq!(runner.config().policy.max_workspaces, 2);
    runner.finish().await;
    server.close().await;
}

/// Ends the process also when the test fails.
struct Process(std::process::Child);

impl Process {
    /// SIGKILL: the runner gets no chance to clean up.
    fn kill(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.kill();
    }
}

/// The real runner binary, killed without warning in the middle of a command.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a container engine and the built fullrepo-runner binary"]
async fn a_killed_runner_process_recovers_and_expired_workspaces_are_removed() {
    let binary =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/fullrepo-runner");
    let (server, http) = start().await;
    let (repo, client, enroll_token) = blocking({
        let http = http.clone();
        move || {
            let repo = http.new_repo();
            let client = owner(&http, &repo);
            let token = enrollment(&http, &repo.owner, &repo.key);
            (repo, client, token)
        }
    })
    .await;
    assert_eq!(repo.key, client.repo);
    let directory = tempfile::tempdir().unwrap();
    let state = directory.path().join("state");
    let command = |action: &[&str]| {
        let mut command = std::process::Command::new(&binary);
        command.env("FULLREPO_RUNNER_STATE", &state).args(action);
        command
    };
    let enrolled = command(&["enroll", "--hub", http.base()])
        .env("FULLREPO_RUNNER_TOKEN", &enroll_token)
        .output()
        .unwrap();
    assert!(enrolled.status.success(), "{enrolled:?}");
    let runner = identity::load(&state).unwrap().0.runner_id;
    let mut process = Process(command(&["run"]).spawn().unwrap());
    status(&client, &runner, "online").await;
    let kept = workspace(&client, &runner).await;
    let short = client
        .call(
            "create_workspace",
            json!({"runnerId":runner,"ttlMinutes":1}),
        )
        .await["id"]
        .clone();
    let beating = "while :; do date >> beat; sleep 0.2; done";
    let execution = client
        .call(
            "start_execution",
            json!({"workspaceId":kept,"command":beating,"timeoutSeconds":600}),
        )
        .await["id"]
        .clone();
    tokio::time::sleep(Duration::from_secs(1)).await;
    process.kill();
    status(&client, &runner, "offline").await;
    let mut process = Process(command(&["run"]).spawn().unwrap());
    status(&client, &runner, "online").await;
    let beat = || {
        client.call(
            "read_workspace_file",
            json!({"workspaceId":kept,"path":"beat"}),
        )
    };
    let first = beat().await;
    assert!(first["size"].as_i64().unwrap() > 0, "files survived");
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(
        beat().await["hash"],
        first["hash"],
        "the orphaned command was stopped"
    );
    let mut last = String::new();
    for _ in 0..80 {
        fullrepo_server::runners::tick(&server.state).await.unwrap();
        let state = client
            .call("get_execution", json!({"executionId":execution}))
            .await;
        last = state["status"].as_str().unwrap().to_owned();
        if last != "running" {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert_eq!(last, "lost");
    evidence(
        "SIGKILL of the runner",
        "files recovered, orphaned command stopped, execution lost",
    );
    let sandbox = Sandbox::new(runner.clone(), policy());
    for _ in 0..40 {
        if sandbox.list().await.unwrap().len() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let left = sandbox.list().await.unwrap();
    assert_eq!(left.iter().map(|w| &w.id).collect::<Vec<_>>(), [&kept]);
    let expired = client
        .call("get_workspace", json!({"workspaceId":short}))
        .await;
    assert_eq!(expired["status"], "expired");
    evidence(
        "TTL",
        "the one-minute workspace was removed, the other one stayed",
    );
    process.kill();
    let cleaned = command(&["cleanup"]).output().unwrap();
    assert!(cleaned.status.success(), "{cleaned:?}");
    assert!(sandbox.list().await.unwrap().is_empty());
    server.close().await;
}
