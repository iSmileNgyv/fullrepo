//! Experimental runners and workspaces (docs/AI-CODING-PLAN.md, S0), through MCP.
//!
//! Tests marked `ignored` start real containers and need a container engine with the approved
//! sandbox images (`deploy/sandbox-images`, `fullrepo-sandbox-<profile>:1`):
//! `cargo test -p fullrepo-server --test workspaces -- --include-ignored --nocapture`
//!
//! Engine selection (docs/RUNNERS.md): `FULLREPO_TEST_ENGINE` is the `DOCKER_HOST` of the engine the
//! runners use (empty: the environment's), `FULLREPO_TEST_ENGINE_B` a second, separate engine for the
//! two-user test, `FULLREPO_TEST_ALLOW_ROOTFUL=1` accepts a rootful engine.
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

/// Another test-only signing key.
const KEY2: &str = "CAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAg=";

async fn start() -> (Server, Http) {
    start_with(|_| {}).await
}

async fn start_with(tweak: impl FnOnce(&mut fullrepo_server::config::Config)) -> (Server, Http) {
    let server = Server::start_config(|config| {
        config.fullrepo.runners.enabled = true;
        config.fullrepo.runners.signing_key = KEY.into();
        config.fullrepo.mcp.calls_per_minute = 10_000;
        tweak(config);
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

    /// Runs `start_execution` with these arguments to its end.
    async fn execute(&self, workspace: &str, arguments: Value) -> Value {
        let mut request = json!({"workspaceId":workspace,"timeoutSeconds":600});
        for (key, value) in arguments.as_object().unwrap() {
            request[key] = value.clone();
        }
        let started = self.call("start_execution", request).await;
        for _ in 0..60 {
            let state = self
                .call(
                    "get_execution",
                    json!({"executionId":started["id"],"waitSeconds":20}),
                )
                .await;
            if state["status"] != "running" {
                return state;
            }
        }
        panic!("{arguments} did not end");
    }

    /// The whole output of one stream.
    async fn output(&self, execution: &Value, stream: &str) -> String {
        let mut text = String::new();
        let mut after = 0;
        loop {
            let page = self
                .call(
                    "get_execution_logs",
                    json!({"executionId":execution["id"],"stream":stream,"after":after,"limit":20}),
                )
                .await;
            for entry in page["entries"].as_array().unwrap() {
                text.push_str(entry["text"].as_str().unwrap());
            }
            match page["nextAfter"].as_i64() {
                Some(next) if next > after => after = next,
                _ => return text,
            }
        }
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

fn token_of(http: &Http, user: &User, kind: &str) -> String {
    token(http, user, kind)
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
    policy: Policy,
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
        engine_host: std::env::var("FULLREPO_TEST_ENGINE").unwrap_or_default(),
        allow_rootful_engine: std::env::var("FULLREPO_TEST_ALLOW_ROOTFUL").is_ok_and(|v| v == "1"),
        // Several test runners share the test engine; the two-user test turns this off.
        allow_shared_engine: true,
        key_max_age_days: 0,
        ..Policy::default()
    }
}

impl Runner {
    async fn start(http: &Http, user: &User, repo: &str) -> Self {
        Self::start_policy(http, user, repo, policy()).await
    }

    async fn start_policy(http: &Http, user: &User, repo: &str, policy: Policy) -> Self {
        let (directory, path, id) = Self::enroll(http, user, repo, policy.clone()).await;
        let stop = CancellationToken::new();
        let task = Self::spawn(&path, stop.clone());
        Self {
            id,
            policy,
            directory,
            stop,
            task,
        }
    }

    /// Enrolled, not started.
    async fn enroll(
        http: &Http,
        user: &User,
        repo: &str,
        policy: Policy,
    ) -> (tempfile::TempDir, std::path::PathBuf, String) {
        let directory = tempfile::tempdir().unwrap();
        let (http, user, repo) = (http.clone(), user.clone(), repo.to_owned());
        let path = directory.path().join("state");
        let state = path.clone();
        let config = blocking(move || {
            let token = enrollment(&http, &user, &repo);
            identity::enroll(
                &state,
                http.base().parse().unwrap(),
                &token,
                policy,
                identity::SANDBOX,
            )
            .unwrap()
        })
        .await;
        (directory, path, config.runner_id)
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
        Sandbox::new(self.id.clone(), self.policy.clone())
    }

    /// Stops the process and removes what it created.
    async fn finish(mut self) {
        self.stop.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(30), &mut self.task).await;
        let sandbox = Sandbox::new(self.id.clone(), self.policy.clone());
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

/// Waits until `check` holds, at most 20 s: on a loaded host, messages and background work take
/// longer than any fixed pause.
async fn eventually<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..200 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{what} did not happen within 20 s");
}

async fn execution_column(pool: &sqlx::PgPool, column: &str, id: &str) -> Option<String> {
    sqlx::query_scalar(&format!(
        "SELECT {column}::text FROM fullrepo_executions WHERE id=$1"
    ))
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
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
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 45);
        for tool in [
            "create_workspace",
            "commit_workspace",
            "get_workspace_changes",
            "edit_workspace_file",
            "search_workspace",
        ] {
            assert!(!list.to_string().contains(tool), "{tool}");
        }
        let client = owner(&http, &repo);
        for tool in ["list_runners", "commit_workspace", "get_workspace_changes"] {
            let answer = client.result(tool, json!({"workspaceId":"wsp_x","message":"m"}));
            assert_eq!(answer["error"]["code"], -32602, "{tool}");
        }
        let workspace = format!("/api/repositories/{}/workspaces/wsp_x", repo.key);
        for (method, path) in [
            ("GET", "/api/runners".to_owned()),
            ("POST", "/runner/v1/enroll".into()),
            ("GET", format!("/api/repositories/{}/runners", repo.key)),
            ("POST", format!("/api/repositories/{}/workspaces", repo.key)),
            ("GET", format!("{workspace}/tree")),
            ("GET", format!("{workspace}/search?query=x")),
            ("GET", format!("{workspace}/changes")),
            ("GET", format!("{workspace}/artifact?path=x")),
            ("POST", format!("{workspace}/commit")),
            ("POST", format!("{workspace}/files/edit")),
            ("POST", format!("{workspace}/files/delete")),
            ("POST", format!("{workspace}/files/read")),
            ("POST", format!("{workspace}/files/apply")),
            ("POST", format!("{workspace}/executions")),
        ] {
            // A 404 leaves the body unread, so the server closes the connection afterwards; a
            // reused pooled connection would then fail, and a POST is not retried.
            let request = http
                .req(method, &path)
                .auth(&repo.owner.jwt())
                .header("Connection", "close");
            let request = if method == "POST" {
                request.json(&json!({}))
            } else {
                request
            };
            assert_eq!(request.send().status, 404, "{path}");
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
        // Browser handoff added browser_request_handoff and browser_handoff_status.
        // O1 added run_batch and get_batch; O2/O3 read_workspace_files and apply_workspace_changes.
        assert_eq!(tools.len(), 45 + 33);
        for (name, read_only, destructive) in [
            ("read_workspace_files", true, Value::Null),
            ("apply_workspace_changes", false, json!(true)),
            ("run_batch", false, json!(false)),
            ("get_batch", true, Value::Null),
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
            ("list_workspace_files", true, Value::Null),
            ("search_workspace", true, Value::Null),
            ("get_workspace_changes", true, Value::Null),
            ("edit_workspace_file", false, json!(false)),
            ("delete_workspace_file", false, json!(true)),
            ("commit_workspace", false, json!(false)),
            ("send_execution_input", false, json!(false)),
            ("read_execution_output", true, Value::Null),
            ("read_workspace_file_range", true, Value::Null),
            ("browser_navigate", false, json!(false)),
            ("browser_screenshot", true, Value::Null),
            ("browser_inspect", true, Value::Null),
            ("browser_interact", false, json!(false)),
            ("browser_console", true, Value::Null),
            ("browser_network", true, Value::Null),
            ("browser_close", false, json!(false)),
            ("browser_request_handoff", false, json!(false)),
            ("browser_handoff_status", true, Value::Null),
        ] {
            let tool = tools.iter().find(|tool| tool["name"] == name).unwrap();
            assert_eq!(tool["annotations"]["readOnlyHint"], read_only, "{name}");
            assert_eq!(
                tool["annotations"]["destructiveHint"], destructive,
                "{name}"
            );
            assert!(tool["description"].as_str().unwrap().len() <= 600);
        }
        // S4: like the probe's content variant, which ChatGPT showed to the model as a picture.
        for tool in tools
            .iter()
            .filter(|tool| tool["name"].as_str().unwrap().starts_with("browser_"))
        {
            assert!(tool.get("outputSchema").is_none(), "{tool}");
            assert_eq!(
                tool["_meta"]["fullrepo/requiredPermission"], "canPush",
                "{tool}"
            );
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
        let large = client.result("get_image_probe", json!({"seed":"s0","size":"screenshot"}));
        let shot = &large["result"]["structuredContent"];
        assert_eq!(
            (shot["width"].clone(), shot["height"].clone()),
            (json!(1280), json!(800))
        );
        let data = large["result"]["content"][1]["data"].as_str().unwrap();
        assert!(
            data.len() > 80_000 && data.len() < 256 * 1024,
            "{}",
            data.len()
        );
        assert_ne!(data, image["data"].as_str().unwrap());
        let text = large["result"]["content"][0]["text"].as_str().unwrap();
        assert!(!text.contains(answer["number"].as_str().unwrap()), "{text}");
        let probe_tool = tools
            .iter()
            .find(|tool| tool["name"] == "get_image_probe")
            .unwrap();
        assert!(probe_tool.get("outputSchema").is_none(), "{probe_tool}");
        evidence(
            "get_image_probe declaration in tools/list",
            probe_tool.clone(),
        );
        assert_eq!(
            first["result"]["structuredContent"]["channel"],
            "structuredContent"
        );
        let data = image["data"].as_str().unwrap();
        for (variant, types, structured) in [
            ("content", vec!["text", "image"], false),
            ("image", vec!["image"], false),
            ("resource", vec!["text", "resource"], false),
            ("standard", vec!["text", "image"], true),
        ] {
            let result = client.result("get_image_probe", json!({"seed":"s0","variant":variant}));
            let result = &result["result"];
            let content = result["content"].as_array().unwrap();
            let got: Vec<_> = content
                .iter()
                .map(|block| block["type"].as_str().unwrap())
                .collect();
            assert_eq!(got, types, "{variant}");
            assert_eq!(
                result.get("structuredContent").is_some(),
                structured,
                "{variant}"
            );
            let png = content.last().unwrap();
            let blob = if variant == "resource" {
                assert_eq!(png["resource"]["mimeType"], "image/png");
                &png["resource"]["blob"]
            } else {
                &png["data"]
            };
            assert_eq!(blob, data, "{variant}: same picture");
            let all = result.to_string().replace(data, "");
            evidence(
                &format!("get_image_probe variant {variant} (PNG base64 elided)"),
                all.replace(data, "<png>").parse::<Value>().unwrap(),
            );
            assert!(
                !all.contains(answer["number"].as_str().unwrap()),
                "{variant}: {all}"
            );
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

// ------------------------------------------------------------------ S2 without containers

/// Answers like a sandbox runner without creating anything: workspaces "exist", executions are
/// accepted only while `accept` is set and then log one line and keep running.
#[derive(Clone)]
struct Responder {
    accept: std::sync::Arc<std::sync::atomic::AtomicBool>,
    revoked: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl Responder {
    fn start(mut socket: Socket, accept: bool) -> Self {
        let responder = Self {
            accept: std::sync::Arc::new(accept.into()),
            revoked: std::sync::Arc::default(),
        };
        let this = responder.clone();
        tokio::spawn(async move {
            while let Some(Ok(frame)) = socket.next().await {
                let Frame::Text(text) = frame else { continue };
                let Ok(message) = serde_json::from_str::<Message>(&text) else {
                    continue;
                };
                match message {
                    Message::JobRevoked(job) => this.revoked.lock().unwrap().push(job.job_id),
                    Message::JobAssign(assignment) => {
                        let job = assignment.job.clone();
                        let reference = |seq| SeqRef {
                            job: job.clone(),
                            seq,
                        };
                        let output = match assignment.tool.as_str() {
                            protocol::tool::RECONCILE => json!({"present":[],"removed":[]}),
                            protocol::tool::CREATE => {
                                json!({"limits":{"cpus":1.0,"memory_mb":256}})
                            }
                            protocol::tool::EXEC => {
                                if this.accept.load(std::sync::atomic::Ordering::SeqCst) {
                                    put(&mut socket, &Message::JobAccept { job: job.clone() })
                                        .await;
                                    put(&mut socket, &Message::JobEvent {
                                        reference: reference(1),
                                        at: String::new(),
                                        kind: "log".into(),
                                        stream: Some("stdout".into()),
                                        text: Some("key AKIAIOSFODNN7EXAMPLE and token='hunter2hunter2'\n".into()),
                                    })
                                    .await;
                                }
                                continue;
                            }
                            _ => json!({}),
                        };
                        put(&mut socket, &Message::JobAccept { job: job.clone() }).await;
                        put(
                            &mut socket,
                            &Message::JobResult {
                                reference: reference(1),
                                status: protocol::Status::Succeeded,
                                output: Some(output),
                                error: None,
                            },
                        )
                        .await;
                    }
                    _ => {}
                }
            }
        });
        responder
    }
}

/// The next message other than the reconciliation job the server sends a sandbox runner after
/// `ready`. That job comes from a task of its own, so it may arrive before or after any reply.
async fn reply(socket: &mut Socket) -> Result<Message, u16> {
    loop {
        match next(socket).await {
            Ok(Message::JobAssign(job)) if job.tool == protocol::tool::RECONCILE => continue,
            other => return other,
        }
    }
}

async fn connected(fake: &Fake) -> (Socket, Option<protocol::HubKey>) {
    let mut socket = fake.authenticate(&fake.id, &protocol::tool::ALL).await;
    match next(&mut socket).await {
        Ok(Message::Ready { hub_key, .. }) => (socket, hub_key),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_runner_replaces_its_key_and_the_old_key_stops_working() {
    let (server, http) = start().await;
    let fake = blocking(move || {
        let repo = http.new_repo();
        let token = enrollment(&http, &repo.owner, &repo.key);
        Fake::enroll(&http, &token, 1, &protocol::tool::ALL).2
    })
    .await;
    let new = ed25519_dalek::SigningKey::from_bytes(&[42; 32]);
    let public = protocol::encode_public(&new);
    let payload = protocol::rotation_payload(&fake.id, &public);

    // Signed by the old key: no proof that the runner holds the new one.
    let (mut socket, hub_key) = connected(&fake).await;
    assert!(hub_key.is_none(), "no handover without a previous key");
    let forged = Message::KeyRotate {
        public_key: public.clone(),
        proof: protocol::sign(&fake.key, &payload),
    };
    put(&mut socket, &forged).await;
    assert_eq!(
        reply(&mut socket).await.unwrap_err(),
        protocol::CLOSE_PROTOCOL
    );

    // Another runner's key cannot be taken over.
    let (mut socket, _) = connected(&fake).await;
    let own = protocol::encode_public(&fake.key);
    let reuse = Message::KeyRotate {
        public_key: own.clone(),
        proof: protocol::sign(&fake.key, &protocol::rotation_payload(&fake.id, &own)),
    };
    put(&mut socket, &reuse).await;
    assert_eq!(
        reply(&mut socket).await.unwrap_err(),
        protocol::CLOSE_PROTOCOL
    );

    let (mut socket, _) = connected(&fake).await;
    put(
        &mut socket,
        &Message::KeyRotate {
            public_key: public.clone(),
            proof: protocol::sign(&new, &payload),
        },
    )
    .await;
    match reply(&mut socket).await.unwrap() {
        Message::KeyRotated { public_key } => assert_eq!(public_key, public),
        other => panic!("{other:?}"),
    }
    drop(socket);

    let rotated = Fake {
        id: fake.id.clone(),
        key: new,
        url: fake.url.clone(),
    };
    let (socket, _) = connected(&rotated).await;
    drop(socket);
    let mut old = fake.authenticate(&fake.id, &protocol::tool::ALL).await;
    assert_eq!(
        next(&mut old).await.unwrap_err(),
        protocol::CLOSE_REVOKED,
        "the old key is dead"
    );
    let (stored, rotated_at): (String, Option<chrono::NaiveDateTime>) =
        sqlx::query_as("SELECT public_key,key_rotated_at FROM fullrepo_runners WHERE id=$1")
            .bind(&fake.id)
            .fetch_one(&server.state.pool)
            .await
            .unwrap();
    assert_eq!(stored, public);
    assert!(rotated_at.is_some());
    let events: Vec<(String, String)> = sqlx::query_as(
        "SELECT action,outcome FROM fullrepo_audit_events WHERE target=$1 AND action LIKE 'runner.%' ORDER BY id",
    )
    .bind(&fake.id)
    .fetch_all(&server.state.pool)
    .await
    .unwrap();
    assert!(
        events.contains(&("runner.key_rotated".into(), "allowed".into())),
        "{events:?}"
    );
    assert!(
        events.contains(&("runner.auth".into(), "blocked".into())),
        "{events:?}"
    );
    evidence(
        "runner key rotation",
        "old-key proof 4400, key reuse 4400, new key promoted, old key 4401, audited",
    );
    server.close().await;
}

#[tokio::test]
async fn a_new_hub_key_is_handed_over_by_the_previous_one() {
    let (server, http) = start_with(|config| {
        config.fullrepo.runners.signing_key = KEY2.into();
        config.fullrepo.runners.previous_signing_key = KEY.into();
    })
    .await;
    let (body, fake) = blocking(move || {
        let repo = http.new_repo();
        let token = enrollment(&http, &repo.owner, &repo.key);
        let (_, body, fake) = Fake::enroll(&http, &token, 1, &protocol::tool::ALL);
        (body, fake)
    })
    .await;
    let old = protocol::signing_key(KEY).unwrap();
    let new = protocol::encode_public(&protocol::signing_key(KEY2).unwrap());
    assert_eq!(
        body["hub_signing_key"],
        new.as_str(),
        "new runners get the new key"
    );
    let (_socket, hub_key) = connected(&fake).await;
    let hub_key = hub_key.expect("a handover");
    assert_eq!(hub_key.key, new);
    protocol::verify(
        &old.verifying_key(),
        &protocol::hub_key_payload(&new),
        &hub_key.endorsement,
    )
    .unwrap();
    evidence(
        "hub key handover",
        "Ready carries the new key, endorsed by the previous key",
    );
    server.close().await;
}

#[tokio::test]
async fn only_the_owner_pauses_a_runner_or_changes_its_repositories() {
    let (server, http) = start().await;
    blocking(move || {
        let repo = http.new_repo();
        let foreign = http.new_repo();
        let token = enrollment(&http, &repo.owner, &repo.key);
        let fake = Fake::enroll(&http, &token, 1, &protocol::tool::ALL).2;
        let pause = format!("/api/runners/{}/pause", fake.id);
        let resume = format!("/api/runners/{}/resume", fake.id);
        let ai = token_of(&http, &repo.owner, "ai");
        assert_eq!(http.req("POST", &pause).bearer(&ai).send().status, 403);
        assert_eq!(
            http.req("POST", &pause)
                .auth(&foreign.owner.jwt())
                .send()
                .status,
            404
        );
        assert_eq!(
            http.req("POST", &pause)
                .auth(&repo.owner.jwt())
                .send()
                .status,
            204
        );
        let list = http
            .req("GET", "/api/runners")
            .auth(&repo.owner.jwt())
            .send()
            .ok();
        assert_eq!(list["runners"][0]["status"], "paused", "{list}");
        let refused = http
            .req("POST", &repo.api("/workspaces"))
            .auth(&repo.auth())
            .json(&json!({"runnerId":fake.id}))
            .send();
        assert_eq!(refused.status, 409);
        assert_eq!(
            refused.json()["error"],
            "runner_paused",
            "{:?}",
            refused.json()
        );
        assert_eq!(
            http.req("POST", &resume)
                .auth(&repo.owner.jwt())
                .send()
                .status,
            204
        );
        let list = http
            .req("GET", "/api/runners")
            .auth(&repo.owner.jwt())
            .send()
            .ok();
        assert_eq!(list["runners"][0]["status"], "offline");

        let repositories = format!("/api/runners/{}/repositories", fake.id);
        let set = |auth: &common::Auth, keys: &[&str]| {
            http.req("PUT", &repositories)
                .auth(auth)
                .json(&json!({"repositories":keys}))
                .send()
                .status
        };
        assert_eq!(set(&repo.auth(), &[&repo.key]), 403, "a PAT cannot");
        assert_eq!(
            set(&repo.owner.jwt(), &[&foreign.key]),
            403,
            "no push on the other repository"
        );
        assert_eq!(
            set(&foreign.owner.jwt(), &[&foreign.key]),
            404,
            "not their runner"
        );
        assert_eq!(set(&repo.owner.jwt(), &[&repo.key]), 200);
        let network = http
            .req("POST", &repo.api("/workspaces"))
            .auth(&repo.auth())
            .json(&json!({"runnerId":fake.id,"network":"bridge"}))
            .send();
        assert_eq!(network.status, 400);
        assert_eq!(network.json()["error"], "network_policy_unsupported");
    })
    .await;
    evidence(
        "runner owner controls",
        "AI 403, stranger 404, paused refuses workspaces, network bridge 400",
    );
    server.close().await;
}

#[tokio::test]
async fn unaccepted_executions_fail_and_withdrawn_access_ends_running_work() {
    let (server, http) = start().await;
    let (repo, owner_client, member_user, member_client, fake_owner, fake_member) = blocking({
        let http = http.clone();
        move || {
            let repo = http.new_repo();
            let (member_user, member_client) = member(&http, &repo);
            let fake_owner = Fake::enroll(
                &http,
                &enrollment(&http, &repo.owner, &repo.key),
                1,
                &protocol::tool::ALL,
            )
            .2;
            let fake_member = Fake::enroll(
                &http,
                &enrollment(&http, &member_user, &repo.key),
                2,
                &protocol::tool::ALL,
            )
            .2;
            (
                repo.clone(),
                owner(&http, &repo),
                member_user,
                member_client,
                fake_owner,
                fake_member,
            )
        }
    })
    .await;
    let pool = &server.state.pool;
    let silent = Responder::start(connected(&fake_owner).await.0, false);
    status(&owner_client, &fake_owner.id, "online").await;
    let owner_workspace = workspace(&owner_client, &fake_owner.id).await;
    let started = owner_client
        .call(
            "start_execution",
            json!({"workspaceId":owner_workspace,"command":"true"}),
        )
        .await;
    let id = started["id"].as_str().unwrap().to_owned();
    sqlx::query(
        "UPDATE fullrepo_executions SET created_at=created_at-interval '31 seconds' WHERE id=$1",
    )
    .bind(&id)
    .execute(pool)
    .await
    .unwrap();
    fullrepo_server::runners::tick(&server.state).await.unwrap();
    let state = owner_client
        .call("get_execution", json!({"executionId":id}))
        .await;
    assert_eq!(state["status"], "failed", "{state}");
    assert!(
        state["error"].as_str().unwrap().contains("did not accept"),
        "{state}"
    );
    eventually("job.revoked for the unaccepted execution", || {
        let found = silent.revoked.lock().unwrap().contains(&id);
        async move { found }
    })
    .await;
    evidence(
        "unaccepted execution",
        "failed after 30 s, runner sent job.revoked",
    );

    // Accepted work keeps running; its log keeps no credentials, nor does the stored command.
    silent
        .accept
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let started = owner_client
        .call(
            "start_execution",
            json!({"workspaceId":owner_workspace,"command":"echo token='hunter2hunter2'"}),
        )
        .await;
    let id = started["id"].as_str().unwrap().to_owned();
    assert!(
        !started["command"].as_str().unwrap().contains("hunter2"),
        "{started}"
    );
    // Accepted and its log stored before the clock moves past the acceptance window.
    eventually("acceptance and log of the execution", || async {
        execution_column(pool, "accepted_at", &id).await.is_some()
            && execution_column(pool, "log_bytes", &id).await.as_deref() != Some("0")
    })
    .await;
    sqlx::query(
        "UPDATE fullrepo_executions SET created_at=created_at-interval '31 seconds' WHERE id=$1",
    )
    .bind(&id)
    .execute(pool)
    .await
    .unwrap();
    fullrepo_server::runners::tick(&server.state).await.unwrap();
    let state = owner_client
        .call("get_execution", json!({"executionId":id}))
        .await;
    assert_eq!(state["status"], "running", "{state}");
    let tail = state["logTail"].as_str().unwrap();
    assert!(
        tail.contains("[REDACTED]")
            && !tail.contains("AKIAIOSFODNN7EXAMPLE")
            && !tail.contains("hunter2"),
        "{tail}"
    );
    evidence("secret redaction", tail.trim());

    // The member works on its own runner; then the owner takes push away.
    let member_runner = Responder::start(connected(&fake_member).await.0, true);
    status(&member_client, &fake_member.id, "online").await;
    let member_workspace = workspace(&member_client, &fake_member.id).await;
    let running = member_client
        .call(
            "start_execution",
            json!({"workspaceId":member_workspace,"command":"sleep 600"}),
        )
        .await;
    let running = running["id"].as_str().unwrap().to_owned();
    eventually("acceptance of the member's execution", || async {
        execution_column(pool, "accepted_at", &running)
            .await
            .is_some()
    })
    .await;
    fullrepo_server::runners::tick(&server.state).await.unwrap();
    assert_eq!(
        member_client
            .call("get_execution", json!({"executionId":running}))
            .await["status"],
        "running"
    );
    let flags = json!({"canRead":true,"canPull":true,"canPush":false,"canCreateBranch":false,
        "canDeleteBranch":false,"canMerge":false,"canCreateTag":false,"canDeleteTag":false,
        "canManageRepo":false,"canBypassTaskPolicy":false});
    {
        let (repo, member_user) = (repo.clone(), member_user.clone());
        blocking(move || common::grant(&repo, &member_user, flags)).await;
    }
    fullrepo_server::runners::tick(&server.state).await.unwrap();
    let (status_now, error): (String, Option<String>) =
        sqlx::query_as("SELECT status,error FROM fullrepo_executions WHERE id=$1")
            .bind(&running)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(status_now, "cancelled");
    assert!(error.unwrap().contains("withdrawn"));
    eventually("job.revoked for the withdrawn execution", || {
        let found = member_runner.revoked.lock().unwrap().contains(&running);
        async move { found }
    })
    .await;
    eventually("the withdrawn workspace removed by its runner", || async {
        sqlx::query_scalar::<_, String>("SELECT status FROM fullrepo_workspaces WHERE id=$1")
            .bind(&member_workspace)
            .fetch_one(pool)
            .await
            .unwrap()
            == "destroyed"
    })
    .await;
    let ws_error: Option<String> =
        sqlx::query_scalar("SELECT error FROM fullrepo_workspaces WHERE id=$1")
            .bind(&member_workspace)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(ws_error.unwrap().contains("permission_withdrawn"));
    evidence(
        "permission withdrawn",
        "running execution cancelled, runner sent job.revoked, workspace destroyed",
    );

    // The owner's runner no longer allowed for the repository.
    {
        let (http, repo, runner) = (http.clone(), repo.clone(), fake_owner.id.clone());
        let other = blocking(move || {
            let other = http.new_repo();
            common::grant(
                &other,
                &repo.owner,
                json!({"canRead":true,"canPull":true,"canPush":true,"canCreateBranch":true,
                "canDeleteBranch":false,"canMerge":false,"canCreateTag":false,"canDeleteTag":false,
                "canManageRepo":false,"canBypassTaskPolicy":false}),
            );
            http.req("PUT", &format!("/api/runners/{runner}/repositories"))
                .auth(&repo.owner.jwt())
                .json(&json!({"repositories":[other.key]}))
                .send()
                .expect(200);
            other
        })
        .await;
        let _ = other;
    }
    fullrepo_server::runners::tick(&server.state).await.unwrap();
    let ws_status: String =
        sqlx::query_scalar("SELECT status FROM fullrepo_workspaces WHERE id=$1")
            .bind(&owner_workspace)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(
        matches!(ws_status.as_str(), "destroying" | "destroyed"),
        "{ws_status}"
    );
    let reasons: Vec<String> = sqlx::query_scalar(
        "SELECT details->>'reason' FROM fullrepo_audit_events WHERE action='workspace.withdrawn' ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(reasons, ["permission_withdrawn", "runner_not_allowed"]);
    evidence(
        "runner removed from repository",
        "workspace ended; audit reasons {reasons:?}",
    );
    server.close().await;
}

#[tokio::test]
async fn executions_are_rate_limited_and_old_records_are_removed() {
    let (server, http) =
        start_with(|config| config.fullrepo.runners.max_executions_per_minute = 1).await;
    let (client, fake) = blocking(move || {
        let repo = http.new_repo();
        let fake = Fake::enroll(
            &http,
            &enrollment(&http, &repo.owner, &repo.key),
            1,
            &protocol::tool::ALL,
        )
        .2;
        (owner(&http, &repo), fake)
    })
    .await;
    let _runner = Responder::start(connected(&fake).await.0, true);
    status(&client, &fake.id, "online").await;
    let workspace = workspace(&client, &fake.id).await;
    client
        .call(
            "start_execution",
            json!({"workspaceId":workspace,"command":"true","idempotencyKey":"one"}),
        )
        .await;
    let again = client
        .call(
            "start_execution",
            json!({"workspaceId":workspace,"command":"true","idempotencyKey":"one"}),
        )
        .await;
    assert_eq!(
        again["command"], "true",
        "a repeated request is not counted"
    );
    let code = client
        .refused(
            "start_execution",
            json!({"workspaceId":workspace,"command":"true","idempotencyKey":"two"}),
        )
        .await;
    assert_eq!(code, "execution_rate_limited");

    let pool = &server.state.pool;
    sqlx::query("UPDATE fullrepo_executions SET status='completed',finished_at=(now() AT TIME ZONE 'UTC')-interval '31 days'")
        .execute(pool).await.unwrap();
    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM fullrepo_execution_logs")
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(kept > 0);
    fullrepo_server::runners::retain(&server.state, true)
        .await
        .unwrap();
    let left: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM fullrepo_executions),(SELECT count(*) FROM fullrepo_execution_logs),
                (SELECT count(*) FROM fullrepo_workspaces)",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(left, (0, 0, 1), "the open workspace stays");
    evidence(
        "execution rate and retention",
        "2nd execution in a minute 429; 31-day-old execution and logs deleted",
    );
    server.close().await;
}

#[tokio::test]
async fn workspaces_and_executions_are_listed_for_their_owner_with_pages_and_filters() {
    let (server, http) = start().await;
    let rest = http.clone();
    let (client, fake, key, mine, theirs) = blocking(move || {
        let repo = http.new_repo();
        let fake = Fake::enroll(
            &http,
            &enrollment(&http, &repo.owner, &repo.key),
            1,
            &protocol::tool::ALL,
        )
        .2;
        let other = http.new_user();
        (
            owner(&http, &repo),
            fake,
            repo.key.clone(),
            repo.owner.jwt(),
            other.jwt(),
        )
    })
    .await;
    let _runner = Responder::start(connected(&fake).await.0, true);
    status(&client, &fake.id, "online").await;
    let first = workspace(&client, &fake.id).await;
    let second = workspace(&client, &fake.id).await;
    let started = client
        .call(
            "start_execution",
            json!({"workspaceId":first,"command":"true"}),
        )
        .await;
    let execution = started["id"].as_str().unwrap().to_owned();

    blocking(move || {
        let get = |auth: &common::Auth, path: String| rest.req("GET", &path).auth(auth).send();
        let ids = |value: &Value, list: &str| -> Vec<String> {
            value[list]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["id"].as_str().unwrap().to_owned())
                .collect()
        };

        // Newest first, one per page, the cursor is the last id.
        let page = get(&mine, format!("/api/repositories/{key}/workspaces?limit=1"))
            .expect(200)
            .json();
        assert_eq!(ids(&page, "workspaces"), std::slice::from_ref(&second));
        assert_eq!(page["nextBefore"], json!(second));
        assert_eq!(page["workspaces"][0]["repository"], json!(key));
        let page = get(
            &mine,
            format!("/api/repositories/{key}/workspaces?limit=1&before={second}"),
        )
        .expect(200)
        .json();
        assert_eq!(ids(&page, "workspaces"), std::slice::from_ref(&first));
        assert!(page["nextBefore"].is_null());

        // Account-wide, filtered by state and runner.
        let open = get(
            &mine,
            format!("/api/workspaces?status=open&runnerId={}", fake.id),
        )
        .expect(200)
        .json();
        assert_eq!(ids(&open, "workspaces"), [second.clone(), first.clone()]);
        let closed = get(&mine, "/api/workspaces?status=closed".into())
            .expect(200)
            .json();
        assert!(ids(&closed, "workspaces").is_empty());
        let wrong = get(&mine, "/api/workspaces?status=sleeping".into())
            .expect(400)
            .json();
        assert_eq!(wrong["error"], "invalid_request", "{wrong}");

        // Executions: by workspace, account-wide and per repository.
        let listed = get(&mine, format!("/api/executions?workspaceId={first}"))
            .expect(200)
            .json();
        assert_eq!(ids(&listed, "executions"), std::slice::from_ref(&execution));
        assert_eq!(listed["executions"][0]["repository"], json!(key));
        assert_eq!(listed["executions"][0]["command"], "true");
        let none = get(
            &mine,
            format!("/api/repositories/{key}/executions?workspaceId={second}"),
        )
        .expect(200)
        .json();
        assert!(ids(&none, "executions").is_empty());

        // Another person sees none of them, and not the repository's list at all.
        let other = get(&theirs, "/api/workspaces".into()).expect(200).json();
        assert!(ids(&other, "workspaces").is_empty());
        let other = get(&theirs, "/api/executions".into()).expect(200).json();
        assert!(ids(&other, "executions").is_empty());
        let refused = get(&theirs, format!("/api/repositories/{key}/workspaces"));
        assert!(
            refused.status == 403 || refused.status == 404,
            "{}",
            refused.text()
        );
    })
    .await;
    evidence(
        "workspace and execution lists",
        "own only, newest first, cursor pages, open/closed and workspace filters, 400 on unknown state",
    );
    server.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_starts_respect_the_rate_and_never_outlive_a_destroyed_workspace() {
    let (server, http) = start_with(|config| {
        config.fullrepo.runners.max_executions_per_minute = 3;
        config.fullrepo.runners.max_workspaces_per_user = 100;
    })
    .await;
    let (client, fake) = blocking(move || {
        let repo = http.new_repo();
        let fake = Fake::enroll(
            &http,
            &enrollment(&http, &repo.owner, &repo.key),
            1,
            &protocol::tool::ALL,
        )
        .2;
        (owner(&http, &repo), fake)
    })
    .await;
    let _runner = Responder::start(connected(&fake).await.0, true);
    status(&client, &fake.id, "online").await;
    let pool = &server.state.pool;

    // Six starts at once on six workspaces: exactly three get through.
    let mut ids = Vec::new();
    for _ in 0..6 {
        ids.push(workspace(&client, &fake.id).await);
    }
    let answers = futures_util::future::join_all(ids.iter().map(|id| {
        let client = client.clone();
        let arguments = json!({"workspaceId":id,"command":"sleep 1"});
        blocking(move || client.result("start_execution", arguments))
    }))
    .await;
    let started = answers
        .iter()
        .filter(|answer| answer["result"]["isError"] == false)
        .count();
    let limited = answers
        .iter()
        .filter(|answer| answer["result"]["structuredContent"]["error"] == "execution_rate_limited")
        .count();
    assert_eq!((started, limited), (3, 3), "{answers:?}");

    // A start racing a destroy: whichever wins, no execution keeps running in an ended workspace.
    sqlx::query("UPDATE fullrepo_executions SET created_at=created_at-interval '2 minutes'")
        .execute(pool)
        .await
        .unwrap();
    for round in 0..12 {
        let id = workspace(&client, &fake.id).await;
        let start = {
            let client = client.clone();
            let arguments = json!({"workspaceId":id,"command":"sleep 1"});
            blocking(move || client.result("start_execution", arguments))
        };
        let destroy = {
            let client = client.clone();
            let arguments = json!({"workspaceId":id});
            blocking(move || client.result("destroy_workspace", arguments))
        };
        let (_, destroyed) = tokio::join!(start, destroy);
        assert_eq!(destroyed["result"]["isError"], false, "{destroyed}");
        let left: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM fullrepo_executions e JOIN fullrepo_workspaces w ON w.id=e.workspace_id
             WHERE w.id=$1 AND e.status='running'",
        )
        .bind(&id)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(
            left, 0,
            "round {round}: an execution outlived its workspace"
        );
        sqlx::query("UPDATE fullrepo_executions SET created_at=created_at-interval '2 minutes'")
            .execute(pool)
            .await
            .unwrap();
    }
    evidence(
        "concurrent starts",
        "6 at once with a rate of 3: 3 started, 3 refused; 12 start/destroy races, no execution left running",
    );
    server.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_schema_is_applied_once_when_servers_start_together() {
    let (server, _http) = start().await;
    let pool = server.state.pool.clone();
    let results =
        futures_util::future::join_all((0..8).map(|_| fullrepo_server::runners::prepare(&pool)))
            .await;
    assert!(results.iter().all(Result::is_ok), "{results:?}");
    let tables: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.tables WHERE table_schema=current_schema()
           AND table_name IN ('fullrepo_runners','fullrepo_runner_enrollments','fullrepo_runner_repositories',
                              'fullrepo_workspaces','fullrepo_executions','fullrepo_execution_logs')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(tables, 6);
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

/// A failed test leaves no sandbox behind for the next one (a strict runner refuses an engine
/// that holds another runner's sandboxes).
impl Drop for Runner {
    fn drop(&mut self) {
        self.stop.cancel();
        let mut command = std::process::Command::new("sh");
        command.args([
            "-c",
            &format!(
                "docker ps -aq --filter label=fullrepo.runner={} | xargs -r docker rm -f",
                self.id
            ),
        ]);
        if !self.policy.engine_host.is_empty() {
            command.env("DOCKER_HOST", &self.policy.engine_host);
        }
        let _ = command.output();
    }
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

// ------------------------------------------------------------------ S2 with real containers

fn strict(engine: &str) -> Policy {
    Policy {
        engine_host: engine.into(),
        allow_shared_engine: false,
        ..policy()
    }
}

/// The command lines of the workspace's processes.
async fn processes(client: &Mcp, workspace: &str) -> String {
    let listed = client
        .run(
            workspace,
            "for p in /proc/[0-9]*; do tr '\\0' ' ' < $p/cmdline 2>/dev/null; echo; done",
        )
        .await;
    listed["logTail"].as_str().unwrap_or_default().to_owned()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs two separate container engines: FULLREPO_TEST_ENGINE and FULLREPO_TEST_ENGINE_B"]
async fn two_users_with_their_own_runners_and_engines_stay_apart() {
    let engine_a = policy().engine_host;
    let engine_b = std::env::var("FULLREPO_TEST_ENGINE_B").expect("FULLREPO_TEST_ENGINE_B");
    assert_ne!(engine_a, engine_b, "two engines");
    let (server, http) = start().await;
    let (repo_a, repo_b, a, b) = blocking({
        let http = http.clone();
        move || {
            let (repo_a, repo_b) = (http.new_repo(), http.new_repo());
            let (a, b) = (owner(&http, &repo_a), owner(&http, &repo_b));
            (repo_a, repo_b, a, b)
        }
    })
    .await;
    let runner_a = Runner::start_policy(&http, &repo_a.owner, &repo_a.key, strict(&engine_a)).await;
    let runner_b = Runner::start_policy(&http, &repo_b.owner, &repo_b.key, strict(&engine_b)).await;
    status(&a, &runner_a.id, "online").await;
    status(&b, &runner_b.id, "online").await;
    let listed = blocking({
        let (http, user) = (http.clone(), repo_a.owner.clone());
        move || {
            http.req("GET", "/api/runners")
                .auth(&user.jwt())
                .send()
                .ok()
        }
    })
    .await;
    evidence("runner A as its owner sees it", &listed["runners"][0]);
    assert_eq!(listed["runners"][0]["isolation"]["network"], "none");

    let wa = workspace(&a, &runner_a.id).await;
    let wb = workspace(&b, &runner_b.id).await;
    let ra = a.run(&wa, "python3 -c 'print(\"from A\")'").await;
    let rb = b.run(&wb, "python3 -c 'print(\"from B\")'").await;
    assert_eq!(
        (ra["status"].clone(), ra["exitCode"].clone()),
        (json!("completed"), json!(0)),
        "{ra}"
    );
    assert_eq!(
        (rb["status"].clone(), rb["exitCode"].clone()),
        (json!("completed"), json!(0)),
        "{rb}"
    );
    assert!(ra["logTail"].as_str().unwrap().contains("from A"));

    // B reaches nothing of A, by any ID it learns.
    let seen = b.call("list_runners", json!({})).await;
    assert!(!seen.to_string().contains(&runner_a.id), "{seen}");
    assert_eq!(
        b.refused("create_workspace", json!({"runnerId":runner_a.id}))
            .await,
        "runner_not_found"
    );
    for (tool, arguments) in [
        ("get_workspace", json!({"workspaceId":wa})),
        (
            "read_workspace_file",
            json!({"workspaceId":wa,"path":"x.py"}),
        ),
        (
            "write_workspace_file",
            json!({"workspaceId":wa,"path":"x.py","content":"1"}),
        ),
        ("start_execution", json!({"workspaceId":wa,"command":"id"})),
        ("destroy_workspace", json!({"workspaceId":wa})),
    ] {
        assert_eq!(
            b.refused(tool, arguments).await,
            "workspace_not_found",
            "{tool}"
        );
    }
    for tool in ["get_execution", "get_execution_logs", "cancel_execution"] {
        assert_eq!(
            b.refused(tool, json!({"executionId":ra["id"]})).await,
            "execution_not_found",
            "{tool}"
        );
    }
    let b_on_a = Mcp {
        repo: repo_a.key.clone(),
        ..b.clone()
    };
    let code = b_on_a
        .refused("get_workspace", json!({"workspaceId":wa}))
        .await;
    evidence("B naming A's repository", &code);
    assert_ne!(
        code, "workspace_not_found",
        "refused before any workspace lookup"
    );
    evidence(
        "cross-user",
        "B: runner_not_found, workspace_not_found x5, execution_not_found x3",
    );

    // Each engine holds only its own runner's sandbox.
    let on_a: Vec<String> = runner_a
        .sandbox()
        .list()
        .await
        .unwrap()
        .into_iter()
        .map(|w| w.id)
        .collect();
    let on_b: Vec<String> = runner_b
        .sandbox()
        .list()
        .await
        .unwrap()
        .into_iter()
        .map(|w| w.id)
        .collect();
    assert_eq!((on_a, on_b), (vec![wa.clone()], vec![wb.clone()]));
    assert!(Sandbox::new(runner_a.id.clone(), strict(&engine_b))
        .list()
        .await
        .unwrap()
        .is_empty());
    assert!(Sandbox::new(runner_b.id.clone(), strict(&engine_a))
        .list()
        .await
        .unwrap()
        .is_empty());

    // One engine, one runner: a second identity on A's engine is refused.
    let (_directory, path, _) =
        Runner::enroll(&http, &repo_b.owner, &repo_b.key, strict(&engine_a)).await;
    let (config, key) = identity::load(&path).unwrap();
    let refused = agent::run(config, key, CancellationToken::new())
        .await
        .unwrap_err();
    evidence("second runner on A's engine", &refused);
    assert!(refused.to_string().contains("another runner"), "{refused}");

    // Failed and timed-out executions leave nothing running.
    let failed = a.run(&wa, "sleep 301 & exit 3").await;
    assert_eq!(
        (failed["status"].clone(), failed["exitCode"].clone()),
        (json!("completed"), json!(3)),
        "{failed}"
    );
    let timed = a.run_for(&wa, "sleep 302", 2).await;
    assert_eq!(timed["status"], "timed_out", "{timed}");
    let left = processes(&a, &wa).await;
    evidence(
        "processes after a failed and a timed-out execution",
        left.replace('\n', " | "),
    );
    assert!(
        !left.contains("sleep 301") && !left.contains("sleep 302"),
        "{left}"
    );

    // Destroying removes the container, on its own engine only.
    a.call("destroy_workspace", json!({"workspaceId":wa})).await;
    assert!(runner_a.sandbox().list().await.unwrap().is_empty());
    assert_eq!(
        runner_b.sandbox().list().await.unwrap().len(),
        1,
        "B's workspace stays"
    );
    b.call("destroy_workspace", json!({"workspaceId":wb})).await;
    runner_a.finish().await;
    runner_b.finish().await;
    server.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a container engine"]
async fn a_runner_follows_a_hub_key_change_and_rotates_its_own_key() {
    let (server, http) = start_with(|config| {
        config.fullrepo.runners.signing_key = KEY2.into();
        config.fullrepo.runners.previous_signing_key = KEY.into();
    })
    .await;
    let (repo, client) = blocking({
        let http = http.clone();
        move || {
            let repo = http.new_repo();
            let client = owner(&http, &repo);
            (repo, client)
        }
    })
    .await;
    let (directory, path, id) = Runner::enroll(&http, &repo.owner, &repo.key, policy()).await;
    // As if enrolled before the change: it trusts only the previous hub key.
    let (mut config, _) = identity::load(&path).unwrap();
    let old_hub = protocol::encode_public(&protocol::signing_key(KEY).unwrap());
    let new_hub = protocol::encode_public(&protocol::signing_key(KEY2).unwrap());
    config.hub_signing_key = old_hub;
    identity::save(&config).unwrap();
    std::fs::write(path.join(identity::ROTATE_REQUEST), b"").unwrap();
    let old_key: [u8; 32] = std::fs::read(path.join(identity::KEY_FILE))
        .unwrap()
        .try_into()
        .unwrap();

    let stop = CancellationToken::new();
    let task = Runner::spawn(&path, stop.clone());
    status(&client, &id, "online").await;
    let ws = workspace(&client, &id).await;
    assert_eq!(
        identity::load(&path).unwrap().0.hub_signing_key,
        new_hub,
        "adopted and stored"
    );
    for _ in 0..100 {
        if !path.join(identity::NEXT_KEY_FILE).exists()
            && !path.join(identity::ROTATE_REQUEST).exists()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let new_key = std::fs::read(path.join(identity::KEY_FILE)).unwrap();
    assert_ne!(new_key, old_key, "the runner committed a new key");
    stop.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(30), task).await;

    // The next connection signs in with the new key, which replaces the old one.
    let stop = CancellationToken::new();
    let task = Runner::spawn(&path, stop.clone());
    status(&client, &id, "online").await;
    let ran = client.run(&ws, "echo after rotation").await;
    assert_eq!(ran["exitCode"], 0, "{ran}");
    let (stored, offered, rotated): (String, Option<String>, Option<chrono::NaiveDateTime>) =
        sqlx::query_as(
            "SELECT public_key,next_public_key,key_rotated_at FROM fullrepo_runners WHERE id=$1",
        )
        .bind(&id)
        .fetch_one(&server.state.pool)
        .await
        .unwrap();
    let new_key: [u8; 32] = new_key.try_into().unwrap();
    assert_eq!(
        stored,
        protocol::encode_public(&ed25519_dalek::SigningKey::from_bytes(&new_key))
    );
    assert!(offered.is_none() && rotated.is_some());
    let old = Fake {
        id: id.clone(),
        key: ed25519_dalek::SigningKey::from_bytes(&old_key),
        url: http.base().replace("http://", "ws://") + "/runner/v1",
    };
    let mut socket = old.authenticate(&id, &protocol::tool::ALL).await;
    assert_eq!(
        next(&mut socket).await.unwrap_err(),
        protocol::CLOSE_REVOKED
    );
    evidence(
        "hub key and runner key",
        "hub key adopted from the endorsement; runner key rotated; old key 4401; work continued",
    );
    client
        .call("destroy_workspace", json!({"workspaceId":ws}))
        .await;
    Runner {
        id,
        policy: policy(),
        directory,
        stop,
        task,
    }
    .finish()
    .await;
    server.close().await;
}

// ------------------------------------------------------------------ S2 Linux acceptance

/// One OS user of the acceptance host with its own rootless engine (deploy/s2-acceptance).
struct OsRunner {
    user: String,
    home: String,
    engine: String,
    binary: std::path::PathBuf,
    state: String,
}

impl OsRunner {
    fn from_env(side: &str, tag: &str) -> Self {
        let var = |name: &str| {
            std::env::var(format!("{name}_{side}")).unwrap_or_else(|_| panic!("{name}_{side}"))
        };
        let home = var("FULLREPO_TEST_OS_HOME");
        Self {
            user: var("FULLREPO_TEST_OS_USER"),
            engine: var("FULLREPO_TEST_OS_ENGINE"),
            state: format!("{home}/state-{tag}"),
            home,
            binary: std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/release/fullrepo-runner"),
        }
    }

    /// The runner binary as this OS user, with only the environment it needs.
    fn command(&self, args: &[&str], extra: &[(&str, &str)]) -> std::process::Command {
        let mut command = std::process::Command::new("runuser");
        command.args(["-u", &self.user, "--", "env", "-i"]);
        command.arg(format!("HOME={}", self.home));
        command.arg("PATH=/usr/bin:/bin");
        command.arg(format!("DOCKER_HOST={}", self.engine));
        command.arg(format!("FULLREPO_RUNNER_STATE={}", self.state));
        command.arg("RUST_LOG=info");
        for (name, value) in extra {
            command.arg(format!("{name}={value}"));
        }
        command.arg(&self.binary).args(args);
        command
    }

    fn enroll(&self, hub: &str, token: &str) -> std::process::Output {
        self.command(
            &["enroll", "--hub", hub],
            &[("FULLREPO_RUNNER_TOKEN", token)],
        )
        .output()
        .unwrap()
    }

    fn spawn(&self) -> std::process::Child {
        self.command(&["run"], &[])
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    }

    fn runner_id(&self) -> String {
        let text = std::process::Command::new("cat")
            .arg(format!("{}/config.json", self.state))
            .output()
            .unwrap();
        let config: Value = serde_json::from_slice(&text.stdout).unwrap();
        config["runner_id"].as_str().unwrap().to_owned()
    }

    /// The runner's own PID: `runuser` waits for it as a child.
    fn pid(child: &std::process::Child) -> String {
        for _ in 0..50 {
            let out = std::process::Command::new("pgrep")
                .args(["-P", &child.id().to_string()])
                .output()
                .unwrap();
            let pid = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if !pid.is_empty() {
                return pid;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("no runner process");
    }

    fn engine(&self, args: &[&str]) -> String {
        let out = std::process::Command::new("runuser")
            .args([
                "-u",
                &self.user,
                "--",
                "env",
                "-i",
                &format!("HOME={}", self.home),
                &format!("DOCKER_HOST={}", self.engine),
                "docker",
            ])
            .args(args)
            .output()
            .unwrap();
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    }
}

fn shell(script: &str) -> String {
    let out = std::process::Command::new("sh")
        .args(["-c", script])
        .output()
        .unwrap();
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

async fn exits_within(child: &mut std::process::Child, seconds: u64) -> std::process::ExitStatus {
    for _ in 0..seconds * 10 {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the runner did not exit");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the S2 acceptance host: two OS users with rootless engines and the release runner"]
async fn linux_acceptance_with_runner_processes_of_two_os_users() {
    let tag = format!("{}", std::process::id());
    let (a_os, b_os) = (OsRunner::from_env("A", &tag), OsRunner::from_env("B", &tag));
    let (server, http) = start().await;
    let hub = http.base().to_owned();
    let (repo_a, repo_b, a, b, tokens) = blocking({
        let http = http.clone();
        move || {
            let (repo_a, repo_b) = (http.new_repo(), http.new_repo());
            let tokens = [
                enrollment(&http, &repo_a.owner, &repo_a.key),
                enrollment(&http, &repo_b.owner, &repo_b.key),
                enrollment(&http, &repo_a.owner, &repo_a.key),
            ];
            let (a, b) = (owner(&http, &repo_a), owner(&http, &repo_b));
            (repo_a, repo_b, a, b, tokens)
        }
    })
    .await;
    let pool = &server.state.pool;

    // Credentials: invalid, expired, then valid, then used again.
    let invalid = a_os.enroll(&hub, "fre_invalid");
    assert!(
        !invalid.status.success() && String::from_utf8_lossy(&invalid.stderr).contains("401"),
        "{invalid:?}"
    );
    sqlx::query("UPDATE fullrepo_runner_enrollments SET expires_at=expires_at-interval '1 hour' WHERE token_hash=$1")
        .bind(<sha2::Sha256 as sha2::Digest>::digest(tokens[2].as_bytes()).to_vec())
        .execute(pool)
        .await
        .unwrap();
    let expired = a_os.enroll(&hub, &tokens[2]);
    assert!(
        !expired.status.success() && String::from_utf8_lossy(&expired.stderr).contains("401"),
        "{expired:?}"
    );
    assert!(a_os.enroll(&hub, &tokens[0]).status.success());
    assert!(b_os.enroll(&hub, &tokens[1]).status.success());
    let used = OsRunner {
        state: format!("{}-again", b_os.state),
        ..OsRunner::from_env("B", &tag)
    }
    .enroll(&hub, &tokens[1]);
    assert!(
        !used.status.success() && String::from_utf8_lossy(&used.stderr).contains("401"),
        "{used:?}"
    );
    evidence(
        "enrollment credentials",
        "invalid 401, expired 401, used twice 401, valid enrolled as two OS users",
    );
    let (ra, rb) = (a_os.runner_id(), b_os.runner_id());

    // OS-level separation: state directories and engines belong to their users.
    evidence(
        "state directories",
        shell(&format!("stat -c '%A %U %n' {} {}", a_os.state, b_os.state)).trim(),
    );
    let foreign_state = shell(&format!(
        "runuser -u {} -- cat {}/identity.key 2>&1 | head -c 300",
        b_os.user, a_os.state
    ));
    assert!(
        foreign_state.contains("Permission denied"),
        "{foreign_state}"
    );
    let foreign_engine = shell(&format!(
        "runuser -u {} -- env -i HOME={} DOCKER_HOST={} docker ps 2>&1",
        b_os.user, b_os.home, a_os.engine
    ));
    assert!(
        foreign_engine.contains("permission denied"),
        "{foreign_engine}"
    );
    evidence(
        "B on A's state and engine",
        format!("{} / {}", foreign_state.trim(), foreign_engine.trim()),
    );

    let mut a_process = a_os.spawn();
    let mut b_process = b_os.spawn();
    status(&a, &ra, "online").await;
    status(&b, &rb, "online").await;
    let check = a_os.command(&["check"], &[]).output().unwrap();
    evidence(
        "runner A check",
        String::from_utf8_lossy(&check.stdout).trim(),
    );

    // Both work, each on its own engine.
    let wa = workspace(&a, &ra).await;
    let wb = workspace(&b, &rb).await;
    a.call(
        "write_workspace_file",
        json!({"workspaceId":wa,"path":"hello.py","content":"print('hello from A')\n"}),
    )
    .await;
    let hello = a.run(&wa, "python3 hello.py").await;
    assert!(
        hello["logTail"].as_str().unwrap().contains("hello from A"),
        "{hello}"
    );
    assert_eq!(b.run(&wb, "true").await["exitCode"], 0);
    assert!(a_os
        .engine(&["ps", "--format", "{{.Names}}"])
        .contains(&wa.to_lowercase()));
    assert!(!a_os
        .engine(&["ps", "--format", "{{.Names}}"])
        .contains(&wb.to_lowercase()));
    let pid = a_os.engine(&[
        "inspect",
        "--format",
        "{{.State.Pid}}",
        &format!("fullrepo-{}", wa.to_lowercase()),
    ]);
    let owners = shell(&format!("ps -o uid=,user=,args= -p {}", pid.trim()));
    evidence("host view of A's workspace PID 1", owners.trim());
    let uid: u64 = owners.split_whitespace().next().unwrap().parse().unwrap();
    assert!(
        uid >= 1_000_000_000,
        "a subordinate UID, neither root nor the runner user: {owners}"
    );

    // Cross-user.
    assert_eq!(
        b.refused("create_workspace", json!({"runnerId":ra})).await,
        "runner_not_found"
    );
    assert_eq!(
        b.refused("get_workspace", json!({"workspaceId":wa})).await,
        "workspace_not_found"
    );
    assert_eq!(
        b.refused("get_execution", json!({"executionId":hello["id"]}))
            .await,
        "execution_not_found"
    );
    let b_on_a = Mcp {
        repo: repo_a.key.clone(),
        ..b.clone()
    };
    assert_ne!(
        b_on_a
            .refused("get_workspace", json!({"workspaceId":wa}))
            .await,
        "workspace_not_found"
    );

    // Limits through the real process.
    let memory = a
        .run(&wa, "python3 -c \"b=bytearray(700*1024*1024)\"")
        .await;
    assert_eq!(memory["exitCode"], 137, "{memory}");
    let pids = a
        .run(&wa, "for i in $(seq 1 400); do sleep 30 & done; wait")
        .await;
    evidence(
        "process limit",
        pids["logTail"]
            .as_str()
            .unwrap_or_default()
            .lines()
            .last()
            .unwrap_or_default(),
    );
    assert!(
        pids["logTail"].as_str().unwrap().contains("fork")
            || pids["logTail"]
                .as_str()
                .unwrap()
                .contains("Resource temporarily unavailable"),
        "{pids}"
    );
    let disk = a
        .run(&wa, "head -c 100000000 /dev/zero > big; rm -f big")
        .await;
    assert!(
        disk["logTail"].as_str().unwrap().contains("No space left"),
        "{disk}"
    );
    let timed = a.run_for(&wa, "sleep 100", 2).await;
    assert_eq!(timed["status"], "timed_out");
    evidence(
        "limits via the runner binary",
        "memory 137, processes capped, disk full, timeout",
    );

    // Cancellation.
    let started = a
        .call(
            "start_execution",
            json!({"workspaceId":wa,"command":"sleep 300"}),
        )
        .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let cancelled = a
        .call("cancel_execution", json!({"executionId":started["id"]}))
        .await;
    assert_eq!(cancelled["status"], "cancelled", "{cancelled}");

    // Disconnect during a command, then recovery.
    let started = a
        .call(
            "start_execution",
            json!({"workspaceId":wa,"command":"sleep 303"}),
        )
        .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    shell(&format!("kill -9 {}", OsRunner::pid(&a_process)));
    let _ = exits_within(&mut a_process, 10).await;
    status(&a, &ra, "offline").await;
    sqlx::query("UPDATE fullrepo_executions SET lease_expires_at=lease_expires_at-interval '2 minutes' WHERE id=$1")
        .bind(started["id"].as_str().unwrap()).execute(pool).await.unwrap();
    fullrepo_server::runners::tick(&server.state).await.unwrap();
    assert_eq!(
        a.call("get_execution", json!({"executionId":started["id"]}))
            .await["status"],
        "lost"
    );
    let mut a_process = a_os.spawn();
    status(&a, &ra, "online").await;
    let back = a
        .call(
            "read_workspace_file",
            json!({"workspaceId":wa,"path":"hello.py"}),
        )
        .await;
    assert_eq!(back["content"], "print('hello from A')\n");
    let left = processes(&a, &wa).await;
    assert!(
        !left.contains("sleep 303"),
        "the orphan was stopped: {left}"
    );
    evidence(
        "runner killed during a command",
        "execution lost, not repeated; runner back, files kept, orphan stopped",
    );

    // Revocation: B's process ends, its sandbox goes, it cannot come back.
    let revoked = blocking({
        let (http, user, id) = (http.clone(), repo_b.owner.clone(), rb.clone());
        move || {
            http.req("DELETE", &format!("/api/runners/{id}"))
                .auth(&user.jwt())
                .send()
                .status
        }
    })
    .await;
    assert_eq!(revoked, 204);
    let status_b = exits_within(&mut b_process, 30).await;
    assert!(!status_b.success());
    assert!(
        !b_os
            .engine(&["ps", "-a", "--format", "{{.Names}}"])
            .contains("fullrepo-"),
        "B's sandbox removed"
    );
    let mut again = b_os.spawn();
    let again_status = exits_within(&mut again, 30).await;
    assert!(!again_status.success());
    evidence(
        "revoked runner",
        format!("process exited ({status_b}), sandbox removed, restart refused ({again_status})"),
    );

    // Cleanup after success and failure.
    a.call("destroy_workspace", json!({"workspaceId":wa})).await;
    assert!(!a_os
        .engine(&["ps", "-a", "--format", "{{.Names}}"])
        .contains("fullrepo-"));
    shell(&format!("kill -TERM {}", OsRunner::pid(&a_process)));
    assert!(exits_within(&mut a_process, 30).await.success());
    for os in [&a_os, &b_os] {
        let cleaned = os.command(&["cleanup"], &[]).output().unwrap();
        evidence(
            "cleanup",
            format!(
                "{} {:?}",
                os.user,
                String::from_utf8_lossy(&cleaned.stdout).trim()
            ),
        );
        shell(&format!("rm -rf {}", os.state));
    }
    shell(&format!("rm -rf {}-again", b_os.state));
    server.close().await;

    // The feature off: nothing to enroll with or connect to.
    let off = Server::start().await;
    let off_http = Http::new(&off);
    let base = off_http.base().to_owned();
    let refused = blocking(move || {
        off_http
            .req("POST", "/runner/v1/enroll")
            .json(&json!({}))
            .send()
            .status
    })
    .await;
    assert_eq!(refused, 404);
    let attempt = OsRunner {
        state: format!("{}-off", a_os.state),
        ..OsRunner::from_env("A", &tag)
    }
    .enroll(&base, "fre_x");
    assert!(
        String::from_utf8_lossy(&attempt.stderr).contains("404"),
        "{attempt:?}"
    );
    shell(&format!("rm -rf {}-off", a_os.state));
    evidence(
        "feature off",
        "enroll 404 for the API and for the runner binary",
    );
    off.close().await;
}

// ------------------------------------------------------------------ HTTPS

/// TLS in front of the test server, as a reverse proxy would be: what it decrypts goes to `target`
/// unchanged. Returns its `https://` URL.
async fn tls_front(
    target: std::net::SocketAddr,
    cert: &std::path::Path,
    key: &std::path::Path,
) -> String {
    use tokio_rustls::rustls;
    let open = |path: &std::path::Path| std::io::BufReader::new(std::fs::File::open(path).unwrap());
    let certs = rustls_pemfile::certs(&mut open(cert))
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let key = rustls_pemfile::private_key(&mut open(key))
        .unwrap()
        .unwrap();
    let config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                // A client that refuses the certificate ends the handshake here.
                let Ok(mut tls) = acceptor.accept(stream).await else {
                    return;
                };
                let Ok(mut upstream) = tokio::net::TcpStream::connect(target).await else {
                    return;
                };
                let _ = tokio::io::copy_bidirectional(&mut tls, &mut upstream).await;
            });
        }
    });
    format!("https://{address}")
}

/// A private test CA with a certificate for 127.0.0.1, the same CA's certificate for another name,
/// and an unknown CA's certificate for 127.0.0.1.
const CERTIFICATES: &str = r#"set -e
printf 'basicConstraints=CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\nsubjectAltName=IP:127.0.0.1,DNS:localhost\n' > right.ext
printf 'basicConstraints=CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:other.example\n' > other.ext
for ca in trusted unknown; do
  openssl req -x509 -newkey rsa:2048 -nodes -keyout $ca-ca.key -out $ca-ca.pem -days 2 \
    -subj "/CN=FullRepo S2 $ca test CA" -addext basicConstraints=critical,CA:TRUE \
    -addext keyUsage=critical,keyCertSign,cRLSign 2>/dev/null
done
leaf() {
  openssl req -newkey rsa:2048 -nodes -keyout $1.key -out $1.csr -subj "/CN=$1" 2>/dev/null
  openssl x509 -req -in $1.csr -CA $2-ca.pem -CAkey $2-ca.key -CAcreateserial -out $1.pem -days 2 -extfile $3 2>/dev/null
}
leaf good trusted right.ext
leaf wrong-name trusted other.ext
leaf rogue unknown right.ext
openssl verify -CAfile trusted-ca.pem good.pem wrong-name.pem
"#;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the S2 acceptance host (OS user A with its rootless engine), openssl and the release runner"]
async fn runner_over_https_checks_certificates() {
    let tag = format!("https-{}", std::process::id());
    let a_os = OsRunner::from_env("A", &tag);
    let (server, http) = start().await;
    let target: std::net::SocketAddr = http.base().trim_start_matches("http://").parse().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let made = shell(&format!("cd {} && {CERTIFICATES}", dir.path().display()));
    assert!(
        made.contains("good.pem: OK") && made.contains("wrong-name.pem: OK"),
        "{made}"
    );
    let file = |name: &str| dir.path().join(name);
    let good = tls_front(target, &file("good.pem"), &file("good.key")).await;
    let wrong_name = tls_front(target, &file("wrong-name.pem"), &file("wrong-name.key")).await;
    let rogue = tls_front(target, &file("rogue.pem"), &file("rogue.key")).await;
    // The runner's account reads the CA like any system file.
    let ca = format!("{}/{tag}-ca.pem", a_os.home);
    std::fs::copy(file("trusted-ca.pem"), &ca).unwrap();
    shell(&format!("chmod 0644 {ca}"));
    let (client, token) = blocking({
        let http = http.clone();
        move || {
            let repo = http.new_repo();
            (
                owner(&http, &repo),
                enrollment(&http, &repo.owner, &repo.key),
            )
        }
    })
    .await;
    let pool = &server.state.pool;
    let enroll = |hub: &str, trust: bool| {
        let mut extra = vec![("FULLREPO_RUNNER_TOKEN", token.as_str())];
        if trust {
            extra.push(("SSL_CERT_FILE", ca.as_str()));
        }
        a_os.command(&["enroll", "--hub", hub], &extra)
            .output()
            .unwrap()
    };
    let refused = |output: &std::process::Output, what: &str| {
        let text = String::from_utf8_lossy(&output.stderr).to_lowercase();
        assert!(
            !output.status.success() && text.contains("certificate"),
            "{what}: {output:?}"
        );
        evidence(
            &format!("enrollment refused, {what}"),
            text.lines().last().unwrap_or_default().trim(),
        );
    };

    // HTTPS enrollment: only the trusted CA, only the right name.
    refused(&enroll(&rogue, true), "unknown CA");
    refused(&enroll(&wrong_name, true), "certificate for another name");
    refused(
        &enroll(&good, false),
        "private CA not trusted (system store only)",
    );
    let used: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM fullrepo_runner_enrollments WHERE used_at IS NOT NULL",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(used, 0, "no refused attempt reached the server");
    let enrolled = enroll(&good, true);
    assert!(enrolled.status.success(), "{enrolled:?}");
    let id = a_os.runner_id();

    // WSS: the runner works through the trusted front.
    let trusted = [("SSL_CERT_FILE", ca.as_str())];
    let spawn = || {
        a_os.command(&["run"], &trusted)
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let mut process = spawn();
    status(&client, &id, "online").await;
    let ws = workspace(&client, &id).await;
    let ran = client.run(&ws, "echo over https").await;
    assert!(
        ran["logTail"].as_str().unwrap().contains("over https"),
        "{ran}"
    );
    client
        .call("destroy_workspace", json!({"workspaceId":ws}))
        .await;
    shell(&format!("kill -TERM {}", OsRunner::pid(&process)));
    assert!(exits_within(&mut process, 30).await.success());
    evidence(
        "runner over HTTPS",
        format!("enrolled and ran a job through {good} with the private CA in SSL_CERT_FILE"),
    );

    // WSS to a front with a certificate it must not trust: it never connects.
    let config_path = format!("{}/config.json", a_os.state);
    let original = std::fs::read_to_string(&config_path).unwrap();
    for (front, what) in [
        (&rogue, "unknown CA"),
        (&wrong_name, "certificate for another name"),
    ] {
        let mut config: Value = serde_json::from_str(&original).unwrap();
        config["hub_url"] = json!(front);
        // Written in place: owner and mode stay the runner account's.
        std::fs::write(&config_path, serde_json::to_vec_pretty(&config).unwrap()).unwrap();
        let connects = |pool: &sqlx::PgPool| {
            let (pool, id) = (pool.clone(), id.clone());
            async move {
                sqlx::query_scalar::<_, i64>(
                    "SELECT count(*) FROM fullrepo_audit_events WHERE action='runner.connect' AND target=$1",
                )
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap()
            }
        };
        let before = connects(pool).await;
        let mut process = spawn();
        tokio::time::sleep(Duration::from_secs(8)).await;
        assert_eq!(connects(pool).await, before, "{what}: it connected");
        shell(&format!("kill -TERM {}", OsRunner::pid(&process)));
        let _ = exits_within(&mut process, 30).await;
        let mut log = String::new();
        std::io::Read::read_to_string(&mut process.stderr.take().unwrap(), &mut log).unwrap();
        let log = log.to_lowercase();
        assert!(log.contains("certificate"), "{what}: {log}");
        evidence(
            &format!("runner connection refused, {what}"),
            log.lines()
                .find(|line| line.contains("certificate"))
                .unwrap_or_default()
                .trim(),
        );
    }
    std::fs::write(&config_path, original).unwrap();

    let cleaned = a_os.command(&["cleanup"], &[]).output().unwrap();
    assert!(cleaned.status.success(), "{cleaned:?}");
    shell(&format!("rm -rf {} {ca}", a_os.state));
    server.close().await;
}

// ------------------------------------------------------------------ S3 without containers

type Files = std::collections::BTreeMap<String, Vec<u8>>;

/// Capabilities of an S3 runner with the python profile and no network.
const S3_CAPABILITIES: [&str; 15] = [
    "workspace.create",
    "workspace.destroy",
    "workspace.reconcile",
    "fs.read",
    "fs.write",
    "exec.run",
    "fs.delete",
    "fs.list",
    "fs.search",
    "fs.manifest",
    "fs.hash",
    "fs.read_many",
    "fs.unpack",
    "profile:python",
    "network:none",
];

/// A runner whose workspaces are file maps in memory: the file tools answer like the helper does,
/// without containers; `node_modules/` is ignored like the default rules. An execution of `hang`
/// keeps running, any other ends at once with exit code 0. The input of the last one is kept.
#[derive(Clone, Default)]
struct Memory {
    workspaces: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, Files>>>,
    last_exec: std::sync::Arc<std::sync::Mutex<Option<Value>>>,
    /// O2/O3: what happens right after a write of a path.
    hook: std::sync::Arc<std::sync::Mutex<Option<(String, Hook)>>>,
    /// O2/O3: every path written or deleted, in order.
    changed: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

/// O2/O3: someone else changes another file, or the runner makes the change and never answers.
#[derive(Clone)]
enum Hook {
    Change(String, Vec<u8>),
    Silent,
    /// Accepts the write but neither makes it nor answers (yet).
    Stall,
}

impl Memory {
    fn start(mut socket: Socket) -> Self {
        let memory = Self::default();
        let this = memory.clone();
        tokio::spawn(async move {
            while let Some(Ok(frame)) = socket.next().await {
                let Frame::Text(text) = frame else { continue };
                let Ok(Message::JobAssign(assignment)) = serde_json::from_str::<Message>(&text)
                else {
                    continue;
                };
                let job = assignment.job.clone();
                put(&mut socket, &Message::JobAccept { job: job.clone() }).await;
                if assignment.tool == protocol::tool::EXEC {
                    *this.last_exec.lock().unwrap() = Some(assignment.input.clone());
                    if assignment.input["command"] == "hang" {
                        continue;
                    }
                }
                let stalled = matches!(
                    this.hook.lock().unwrap().clone(),
                    Some((after, Hook::Stall)) if assignment.input["path"] == after.as_str()
                );
                if stalled && assignment.tool == protocol::tool::WRITE {
                    continue;
                }
                let answer = this.answer(&assignment.tool, &assignment.input);
                if matches!(
                    assignment.tool.as_str(),
                    protocol::tool::WRITE | protocol::tool::DELETE
                ) && answer.is_ok()
                {
                    let path = assignment.input["path"].as_str().unwrap().to_owned();
                    this.changed.lock().unwrap().push(path.clone());
                    let hook = this.hook.lock().unwrap().clone();
                    match hook {
                        Some((after, Hook::Change(other, content))) if after == path => {
                            let workspace = assignment.input["worktree_id"].as_str().unwrap();
                            this.set(workspace, &other, &content);
                        }
                        Some((after, Hook::Silent)) if after == path => continue,
                        _ => {}
                    }
                }
                let (status, output, error) = match answer {
                    Ok(output) => (protocol::Status::Succeeded, Some(output), None),
                    Err((code, message)) => (
                        protocol::Status::Failed,
                        None,
                        Some(protocol::JobError::new(code, message)),
                    ),
                };
                let reference = SeqRef { job, seq: 1 };
                put(
                    &mut socket,
                    &Message::JobResult {
                        reference,
                        status,
                        output,
                        error,
                    },
                )
                .await;
            }
        });
        memory
    }

    fn files(&self, workspace: &str) -> Files {
        self.workspaces
            .lock()
            .unwrap()
            .get(workspace)
            .cloned()
            .unwrap_or_default()
    }

    fn set(&self, workspace: &str, path: &str, content: &[u8]) {
        let mut all = self.workspaces.lock().unwrap();
        all.get_mut(workspace)
            .unwrap()
            .insert(path.into(), content.to_vec());
    }

    fn answer(&self, tool: &str, input: &Value) -> Result<Value, (&'static str, String)> {
        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD;
        let sha = |bytes: &[u8]| protocol::sha256_hex(bytes);
        let mut all = self.workspaces.lock().unwrap();
        let id = input["worktree_id"]
            .as_str()
            .or(input["workspace_id"].as_str())
            .unwrap_or_default()
            .to_owned();
        let path = input["path"].as_str().unwrap_or_default().to_owned();
        let paths = || -> Vec<String> {
            serde_json::from_value(input["paths"].clone()).unwrap_or_default()
        };
        match tool {
            protocol::tool::RECONCILE => return Ok(json!({"present":[],"removed":[]})),
            protocol::tool::CREATE => {
                all.insert(id, Files::new());
                return Ok(
                    json!({"limits":{"cpus":1.0,"memory_mb":256,"pids":64,"disk_mb":64,"tmp_mb":16}}),
                );
            }
            protocol::tool::DESTROY => {
                all.remove(&id);
                return Ok(json!({}));
            }
            protocol::tool::EXEC => {
                return Ok(json!({"exit_code":0,"duration_ms":1,"log_truncated":false}))
            }
            _ => {}
        }
        let files = all
            .get_mut(&id)
            .ok_or(("workspace_not_found", "no such workspace".to_owned()))?;
        let missing = || ("file_not_found", "No such file".to_owned());
        match tool {
            protocol::tool::UNPACK => {
                for file in input["files"].as_array().unwrap() {
                    let data = b64.decode(file["data"].as_str().unwrap()).unwrap();
                    let entry = files
                        .entry(file["path"].as_str().unwrap().into())
                        .or_default();
                    if file["append"] != true {
                        entry.clear();
                    }
                    entry.extend(data);
                }
                Ok(json!({"written":input["files"].as_array().unwrap().len()}))
            }
            protocol::tool::READ => files
                .get(&path)
                .map(|b| json!({"content":b64.encode(b),"sha256":sha(b),"size":b.len()}))
                .ok_or_else(missing),
            protocol::tool::WRITE => {
                let actual = files.get(&path).map(|bytes| sha(bytes));
                if let Some(expected) = input["expected_sha256"].as_str() {
                    if expected != actual.as_deref().unwrap_or("") {
                        return Err(("conflict", "The file changed".into()));
                    }
                }
                let content = input["content"].as_str().unwrap().as_bytes().to_vec();
                let answer =
                    json!({"sha256":sha(&content),"size":content.len(),"created":actual.is_none()});
                files.insert(path, content);
                Ok(answer)
            }
            protocol::tool::DELETE => {
                let actual = files.get(&path).map(|bytes| sha(bytes));
                if let (Some(expected), Some(actual)) = (input["expected_sha256"].as_str(), &actual)
                {
                    if expected != actual {
                        return Err(("conflict", "The file changed".into()));
                    }
                }
                files
                    .remove(&path)
                    .map(|_| json!({"path":path,"deleted":true,"type":"file"}))
                    .ok_or_else(missing)
            }
            protocol::tool::READ_MANY => {
                let items: Vec<Value> = paths()
                    .iter()
                    .map(|path| match files.get(path) {
                        Some(b) => json!({"path":path,"content":b64.encode(b),"sha256":sha(b),"size":b.len()}),
                        None => json!({"path":path,"error":"file_not_found","message":"No such file"}),
                    })
                    .collect();
                Ok(json!({"files":items,"next":null}))
            }
            protocol::tool::MANIFEST => {
                let items: Vec<Value> = files
                    .iter()
                    .filter(|(path, _)| !path.starts_with("node_modules/"))
                    .map(|(path, b)| json!({"path":path,"sha256":sha(b),"size":b.len()}))
                    .collect();
                Ok(json!({"files":items,"other":[],"truncated":false}))
            }
            protocol::tool::HASH => {
                let found: serde_json::Map<String, Value> = paths()
                    .into_iter()
                    .map(|path| {
                        let value = files
                            .get(&path)
                            .map_or(Value::Null, |b| json!({"sha256":sha(b),"size":b.len()}));
                        (path, value)
                    })
                    .collect();
                Ok(json!({"files":found}))
            }
            protocol::tool::LIST => {
                let entries: Vec<Value> = files
                    .keys()
                    .map(|path| json!({"path":path,"type":"file"}))
                    .collect();
                Ok(json!({"path":path,"entries":entries,"truncated":false}))
            }
            protocol::tool::SEARCH => {
                let query = input["query"].as_str().unwrap();
                let matches: Vec<Value> = files
                    .iter()
                    .filter(|(_, b)| String::from_utf8_lossy(b).contains(query))
                    .map(|(path, _)| json!({"path":path,"line":1,"text":query}))
                    .collect();
                Ok(json!({"matches":matches,"truncated":false,"filesSearched":files.len()}))
            }
            _ => Err(("unsupported_tool", tool.into())),
        }
    }
}

/// An enrolled fake runner with `capabilities`, connected and answering from memory.
async fn memory_runner(
    http: &Http,
    user: &User,
    repo: &str,
    seed: u8,
    capabilities: &[&str],
) -> (Fake, Memory) {
    let fake = blocking({
        let (http, user, repo) = (http.clone(), user.clone(), repo.to_owned());
        let capabilities: Vec<String> = capabilities.iter().map(|c| c.to_string()).collect();
        move || {
            let token = enrollment(&http, &user, &repo);
            let capabilities: Vec<&str> = capabilities.iter().map(String::as_str).collect();
            Fake::enroll(&http, &token, seed, &capabilities).2
        }
    })
    .await;
    let mut socket = fake.authenticate(&fake.id, capabilities).await;
    assert!(matches!(next(&mut socket).await, Ok(Message::Ready { .. })));
    (fake, Memory::start(socket))
}

fn pseudo_random(size: usize) -> Vec<u8> {
    (0..size as u32)
        .map(|index| (index.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect()
}

#[tokio::test]
async fn a_workspace_starts_from_a_commit_and_commits_through_every_rule() {
    let (server, http) = start().await;
    let big = pseudo_random(2_500_000);
    let source: Vec<(&str, Vec<u8>)> = vec![
        ("src/a.py", b"def add(a, b):\n    return a - b\n".to_vec()),
        ("src/old.py", b"old\n".to_vec()),
        ("infra/deploy.yml", b"replicas: 1\n".to_vec()),
        ("node_modules/kept.js", b"tracked\n".to_vec()),
        ("data/big.bin", big.clone()),
        ("empty.txt", Vec::new()),
    ];
    let (repo, client, base, task) = blocking({
        let (http, source) = (http.clone(), source.clone());
        move || {
            let repo = http.new_repo();
            let files: Vec<(&str, &[u8])> =
                source.iter().map(|(p, c)| (*p, c.as_slice())).collect();
            let base = common::push1(&repo, "main", None, "base", &files).id;
            repo.post("/path-rules", &json!({"path":"infra/","access":"read"}))
                .send()
                .expect(201);
            for kind in ["secret_scan", "branch_review"] {
                repo.put(
                    &format!("/rules/{kind}"),
                    &json!({"enabled":true,"config":{}}),
                )
                .send()
                .expect(200);
            }
            let task = repo
                .post(
                    "/task-tokens",
                    &json!({"name":"task","writablePaths":["src/"],"taskRef":"MT-9"}),
                )
                .send()
                .expect(201)
                .json()["token"]
                .as_str()
                .unwrap()
                .to_owned();
            (repo.clone(), owner(&http, &repo), base, task)
        }
    })
    .await;
    let (fake, memory) = memory_runner(&http, &repo.owner, &repo.key, 1, &S3_CAPABILITIES).await;
    status(&client, &fake.id, "online").await;

    // 1. From a commit: every file arrives, the 2.5 MB one in parts, the empty one too.
    let created = client
        .call("create_workspace", json!({"runnerId":fake.id,"ref":"main"}))
        .await;
    assert_eq!(created["status"], "ready", "{created}");
    assert_eq!(created["source"]["commit"], json!(base));
    assert_eq!(created["source"]["branch"], "main");
    assert_eq!(created["source"]["files"], 6);
    let id = created["id"].as_str().unwrap().to_owned();
    let unpacked = memory.files(&id);
    for (path, content) in &source {
        assert_eq!(unpacked.get(*path), Some(content), "{path}");
    }
    evidence("workspace from a commit", &created["source"]);

    // 2. Read, edit, write, delete, add; ignored files count only when the commit has them.
    let file = client
        .call(
            "read_workspace_file",
            json!({"workspaceId":id,"path":"src/a.py"}),
        )
        .await;
    let edited = client
        .call(
            "edit_workspace_file",
            json!({"workspaceId":id,"path":"src/a.py","expectedHash":file["hash"],
                "edits":[{"oldText":"a - b","newText":"a + b"}]}),
        )
        .await;
    assert_eq!(edited["edits"], 1);
    let stale = client
        .refused(
            "edit_workspace_file",
            json!({"workspaceId":id,"path":"src/a.py","expectedHash":file["hash"],
                "edits":[{"oldText":"a + b","newText":"b + a"}]}),
        )
        .await;
    assert_eq!(stale, "conflict");
    for (edits, code) in [
        (
            json!([{"oldText":"nowhere","newText":"x"}]),
            "edit_not_found",
        ),
        (json!([{"oldText":"a","newText":"x"}]), "edit_ambiguous"),
    ] {
        let refused = client
            .refused(
                "edit_workspace_file",
                json!({"workspaceId":id,"path":"src/a.py","edits":edits}),
            )
            .await;
        assert_eq!(refused, code);
    }
    client
        .call(
            "delete_workspace_file",
            json!({"workspaceId":id,"path":"src/old.py"}),
        )
        .await;
    client
        .call(
            "write_workspace_file",
            json!({"workspaceId":id,"path":"src/new.py","content":"NEW = 1\n"}),
        )
        .await;
    client
        .call(
            "write_workspace_file",
            json!({"workspaceId":id,"path":"infra/deploy.yml","content":"replicas: 9\n"}),
        )
        .await;
    memory.set(&id, "node_modules/kept.js", b"tracked, changed\n");
    memory.set(&id, "node_modules/fresh.js", b"installed\n");
    let found = client
        .call(
            "search_workspace",
            json!({"workspaceId":id,"query":"a + b"}),
        )
        .await;
    assert_eq!(found["matches"][0]["path"], "src/a.py");
    let changes = client
        .call(
            "get_workspace_changes",
            json!({"workspaceId":id,"diff":true}),
        )
        .await;
    evidence("changes", &changes["counts"]);
    let listed: Vec<String> = changes["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|change| {
            format!(
                "{} {}",
                change["status"].as_str().unwrap(),
                change["path"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(
        listed,
        [
            "modified infra/deploy.yml",
            "modified node_modules/kept.js",
            "modified src/a.py",
            "added src/new.py",
            "deleted src/old.py"
        ]
    );
    let diffs = changes["diffs"]["files"].to_string();
    assert!(
        diffs.contains("-    return a - b") && diffs.contains("+    return a + b"),
        "{diffs}"
    );

    // 3. The rules of every commit: protected path, secret scan, protected branch, task branch.
    let commit = |extra: Value| {
        let mut request = json!({"workspaceId":id,"message":"S3 change"});
        for (key, value) in extra.as_object().unwrap() {
            request[key] = value.clone();
        }
        request
    };
    blocking({
        let client = client.clone();
        move || {
            client
                .http
                .req(
                    "POST",
                    &format!("/api/repositories/{}/branches", client.repo),
                )
                .bearer(&client.token)
                .json(&json!({"branchName":"ai/s3","from":"main"}))
                .send()
                .expect(201)
        }
    })
    .await;
    let protected = client
        .refused("commit_workspace", commit(json!({"branch":"ai/s3"})))
        .await;
    assert_eq!(protected, "path_forbidden", "infra/ is read-only");
    let key = "AKIAIOSFODNN7EXAMPLE";
    memory.set(&id, "src/keys.py", format!("KEY = '{key}'\n").as_bytes());
    let scanned = client
        .refused(
            "commit_workspace",
            commit(json!({"branch":"ai/s3","paths":["src"]})),
        )
        .await;
    assert_eq!(scanned, "rule_violation", "secret scan");
    client
        .call(
            "delete_workspace_file",
            json!({"workspaceId":id,"path":"src/keys.py"}),
        )
        .await;
    let reviewed = client
        .refused("commit_workspace", commit(json!({"paths":["src"]})))
        .await;
    assert_eq!(
        reviewed, "rule_violation",
        "main needs a reviewed pull request"
    );
    let unchanged = client
        .refused(
            "commit_workspace",
            commit(json!({"branch":"ai/s3","paths":["docs"]})),
        )
        .await;
    assert_eq!(unchanged, "path_not_changed");
    let hanging = client
        .call(
            "start_execution",
            json!({"workspaceId":id,"command":"hang"}),
        )
        .await;
    let busy = client
        .refused(
            "commit_workspace",
            commit(json!({"branch":"ai/s3","paths":["src"]})),
        )
        .await;
    assert_eq!(busy, "execution_running");
    sqlx::query("UPDATE fullrepo_executions SET status='cancelled' WHERE id=$1")
        .bind(hanging["id"].as_str().unwrap())
        .execute(&server.state.pool)
        .await
        .unwrap();

    // 4. The commit: atomic, only the chosen paths, the ignored-but-tracked file included.
    let done = client
        .call(
            "commit_workspace",
            commit(json!({"branch":"ai/s3","paths":["src","node_modules"]})),
        )
        .await;
    evidence("workspace commit", &done["commit"]["id"]);
    assert_eq!(done["commit"]["parent"], json!(base));
    assert_eq!(done["committed"].as_array().unwrap().len(), 4);
    let new_commit = done["commit"]["id"].as_str().unwrap().to_owned();
    let read_back = blocking({
        let repo = repo.clone();
        let commit = new_commit.clone();
        move || {
            let text = |path: &str| {
                let response = repo
                    .get(&format!("/content/{path}"))
                    .query("ref", &commit)
                    .send();
                (
                    response.status,
                    String::from_utf8_lossy(&response.body).into_owned(),
                )
            };
            [
                text("src/a.py"),
                text("src/new.py"),
                text("src/old.py"),
                text("node_modules/kept.js"),
                text("node_modules/fresh.js"),
                text("infra/deploy.yml"),
            ]
        }
    })
    .await;
    assert!(read_back[0].1.contains("a + b"));
    assert_eq!(read_back[1].1, "NEW = 1\n");
    assert_eq!(read_back[2].0, 404, "deleted");
    assert_eq!(read_back[3].1, "tracked, changed\n");
    assert_eq!(read_back[4].0, 404, "ignored and untracked: not committed");
    assert_eq!(
        read_back[5].1, "replicas: 1\n",
        "the protected file is unchanged"
    );
    let after = client
        .call("get_workspace_changes", json!({"workspaceId":id}))
        .await;
    assert_eq!(after["base"]["commit"], json!(new_commit));
    assert_eq!(
        after["changes"],
        json!([{"path":"infra/deploy.yml","status":"modified","size":12,
        "hash":protocol::sha256_hex(b"replicas: 9\n")}])
    );

    // 5. Stale parent: the branch moved under the workspace.
    client
        .call(
            "commit_files",
            json!({"branch":"ai/s3","expectedParentCommit":new_commit,"message":"elsewhere",
                "changes":[{"path":"src/other.py","action":"upsert","content":"x = 1\n"}]}),
        )
        .await;
    client
        .call(
            "write_workspace_file",
            json!({"workspaceId":id,"path":"src/new.py","content":"NEW = 2\n"}),
        )
        .await;
    let moved = client
        .refused("commit_workspace", commit(json!({"paths":["src"]})))
        .await;
    assert_eq!(moved, "branch_head_mismatch");
    evidence("stale parent", "branch_head_mismatch; nothing committed");

    // 6. A task token: its own workspace, its own branch only.
    let task = Mcp {
        token: task,
        ..client.clone()
    };
    let task_workspace = task
        .call("create_workspace", json!({"runnerId":fake.id,"ref":"main"}))
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    task.call(
        "write_workspace_file",
        json!({"workspaceId":task_workspace,"path":"src/t.py","content":"T = 1\n"}),
    )
    .await;
    let outside = task
        .refused(
            "commit_workspace",
            json!({"workspaceId":task_workspace,"message":"m"}),
        )
        .await;
    assert_eq!(outside, "task_branch_only");
    assert_eq!(
        task.refused("get_workspace_changes", json!({"workspaceId":id}))
            .await,
        "workspace_not_found",
        "a task token sees only its own workspaces"
    );

    // 7. Another user with full rights reaches nothing of it.
    let (_, other) = blocking({
        let (http, repo) = (http.clone(), repo.clone());
        move || member(&http, &repo)
    })
    .await;
    for (tool, arguments) in [
        ("get_workspace_changes", json!({"workspaceId":id})),
        (
            "commit_workspace",
            json!({"workspaceId":id,"message":"m","branch":"ai/s3"}),
        ),
        ("list_workspace_files", json!({"workspaceId":id})),
        ("search_workspace", json!({"workspaceId":id,"query":"a"})),
        (
            "edit_workspace_file",
            json!({"workspaceId":id,"path":"src/a.py","edits":[{"oldText":"a","newText":"b"}]}),
        ),
        (
            "delete_workspace_file",
            json!({"workspaceId":id,"path":"src/a.py"}),
        ),
    ] {
        assert_eq!(
            other.refused(tool, arguments).await,
            "workspace_not_found",
            "{tool}"
        );
    }
    assert!(memory.files(&id).contains_key("src/a.py"));

    let leaked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM fullrepo_audit_events WHERE details::text LIKE '%a + b%' OR details::text LIKE '%AKIA%'",
    )
    .fetch_one(&server.state.pool)
    .await
    .unwrap();
    assert_eq!(leaked, 0, "content stays out of the audit");
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM fullrepo_audit_events WHERE action='workspace.commit'",
    )
    .fetch_one(&server.state.pool)
    .await
    .unwrap();
    assert_eq!(audited, 1);
    server.close().await;
}

#[tokio::test]
async fn execution_options_are_checked_and_environment_values_are_not_stored() {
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
    let (fake, memory) = memory_runner(&http, &repo.owner, &repo.key, 1, &S3_CAPABILITIES).await;
    status(&client, &fake.id, "online").await;
    for (arguments, code) in [
        (
            json!({"runnerId":fake.id,"profile":"cobol"}),
            "unknown_profile",
        ),
        (
            json!({"runnerId":fake.id,"network":"registries"}),
            "network_policy_unsupported",
        ),
        (
            json!({"runnerId":fake.id,"ref":"no-such-branch"}),
            "ref_not_found",
        ),
    ] {
        assert_eq!(
            client.refused("create_workspace", arguments.clone()).await,
            code,
            "{arguments}"
        );
    }
    let id = workspace(&client, &fake.id).await;
    let start = |extra: Value| {
        let mut request = json!({"workspaceId":id,"command":"env"});
        for (key, value) in extra.as_object().unwrap() {
            request[key] = value.clone();
        }
        request
    };
    for (extra, code) in [
        (json!({"env":{"FULLREPO_X":"1"}}), "invalid_request"),
        (
            json!({"env":{"HTTPS_PROXY":"http://evil"}}),
            "invalid_request",
        ),
        (json!({"env":{"1A":"x"}}), "invalid_request"),
        (json!({"env":{"A":"x".repeat(9000)}}), "invalid_request"),
        (
            json!({"workingDirectory":"../x"}),
            "invalid_working_directory",
        ),
        (
            json!({"workingDirectory":"/etc"}),
            "invalid_working_directory",
        ),
        (json!({"network":"registries"}), "network_not_allowed"),
    ] {
        assert_eq!(
            client
                .refused("start_execution", start(extra.clone()))
                .await,
            code,
            "{extra}"
        );
    }
    // Outside the declared schema: refused by MCP before any handler runs, and by the REST
    // handler itself when called directly.
    for (tool, arguments) in [
        (
            "create_workspace",
            json!({"runnerId":fake.id,"network":"internet"}),
        ),
        (
            "create_workspace",
            json!({"runnerId":fake.id,"limits":{"memoryMb":1}}),
        ),
        (
            "create_workspace",
            json!({"runnerId":fake.id,"limits":{"swapMb":64}}),
        ),
        ("start_execution", start(json!({"maxOutputBytes":10}))),
        ("start_execution", start(json!({"env":{"A":1}}))),
    ] {
        let answer = blocking({
            let client = client.clone();
            let arguments = arguments.clone();
            move || client.result(tool, arguments)
        })
        .await;
        assert_eq!(
            answer["error"]["code"], -32602,
            "{tool} {arguments}: {answer}"
        );
    }
    let rest = blocking({
        let client = client.clone();
        let (runner, workspace) = (fake.id.clone(), id.clone());
        move || {
            let post = |path: String, body: Value| {
                client
                    .http
                    .req("POST", &path)
                    .bearer(&client.token)
                    .json(&body)
                    .send()
                    .status
            };
            let base = format!("/api/repositories/{}/workspaces", client.repo);
            [
                post(
                    base.clone(),
                    json!({"runnerId":runner,"network":"internet"}),
                ),
                post(
                    base.clone(),
                    json!({"runnerId":runner,"limits":{"memoryMb":1}}),
                ),
                post(
                    format!("{base}/{workspace}/executions"),
                    json!({"command":"true","maxOutputBytes":10}),
                ),
            ]
        }
    })
    .await;
    assert_eq!(rest, [400, 400, 400]);
    // Valid objects pass MCP: limits on creation, env on execution (below).
    let limited = client
        .call(
            "create_workspace",
            json!({"runnerId":fake.id,"limits":{"memoryMb":128,"cpus":0.5}}),
        )
        .await;
    assert_eq!(limited["status"], "ready", "{limited}");
    client
        .call("destroy_workspace", json!({"workspaceId":limited["id"]}))
        .await;
    let secret = "value-only-the-command-sees-7f3a";
    let started = client
        .call(
            "start_execution",
            start(
                json!({"env":{"API_TOKEN":secret},"workingDirectory":"src","maxOutputBytes":4096}),
            ),
        )
        .await;
    assert_eq!(started["envNames"], json!(["API_TOKEN"]));
    assert_eq!(started["workingDirectory"], "src");
    let sent = memory.last_exec.lock().unwrap().clone().unwrap();
    assert_eq!(sent["env"]["API_TOKEN"], secret);
    assert_eq!(sent["cwd"], "src");
    assert_eq!(sent["network"], "none");
    assert_eq!(sent["log_bytes"], 4096);
    let stored: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM fullrepo_executions WHERE row_to_json(fullrepo_executions)::text LIKE $1)
              + (SELECT count(*) FROM fullrepo_audit_events WHERE details::text LIKE $1)",
    )
    .bind(format!("%{secret}%"))
    .fetch_one(&server.state.pool)
    .await
    .unwrap();
    assert_eq!(stored, 0, "environment values are not stored");

    // A runner whose owner allows registries: the workspace and the command must both ask.
    let mut capabilities = S3_CAPABILITIES.to_vec();
    capabilities.retain(|item| *item != "network:none");
    capabilities.push("network:registries");
    let (open, open_memory) = memory_runner(&http, &repo.owner, &repo.key, 2, &capabilities).await;
    status(&client, &open.id, "online").await;
    let networked = client
        .call(
            "create_workspace",
            json!({"runnerId":open.id,"network":"registries"}),
        )
        .await;
    assert_eq!(networked["network"], "registries");
    let networked = networked["id"].as_str().unwrap().to_owned();
    client
        .call(
            "start_execution",
            json!({"workspaceId":networked,"command":"pip install x","network":"registries"}),
        )
        .await;
    assert_eq!(
        open_memory.last_exec.lock().unwrap().as_ref().unwrap()["network"],
        "registries"
    );
    let plain = workspace(&client, &open.id).await;
    let refused = client
        .refused(
            "start_execution",
            json!({"workspaceId":plain,"command":"pip install x","network":"registries"}),
        )
        .await;
    assert_eq!(
        refused, "network_not_allowed",
        "a workspace without network stays without"
    );
    server.close().await;
}

// ------------------------------------------------------------------ S3 with containers

/// A project per toolchain, each with a deliberate bug its tests catch.
const PROJECT: &[(&str, &str)] = &[
    ("py/calculator.py", "def add(a, b):\n    return a - b\n"),
    (
        "py/test_calculator.py",
        "import unittest\nfrom calculator import add\n\n\nclass Add(unittest.TestCase):\n    def test_add(self):\n        self.assertEqual(add(2, 3), 5)\n\n\nif __name__ == '__main__':\n    unittest.main()\n",
    ),
    ("node/sum.js", "exports.sum = (a, b) => a - b;\n"),
    (
        "node/sum.test.js",
        "const test = require('node:test');\nconst assert = require('node:assert');\nconst { sum } = require('./sum');\n\ntest('sum', () => assert.strictEqual(sum(2, 3), 5));\n",
    ),
    (
        "rust/Cargo.toml",
        "[package]\nname = \"hello\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n",
    ),
    (
        "rust/src/main.rs",
        "fn add(a: i32, b: i32) -> i32 {\n    a - b\n}\n\nfn main() {\n    println!(\"Hello from a compiled program: {}\", add(2, 3));\n}\n\n#[test]\nfn adds() {\n    assert_eq!(add(2, 3), 5);\n}\n",
    ),
    ("php/src/Calc.php", "<?php\nfunction add($a, $b) { return $a - $b; }\n"),
    (
        "php/tests/run.php",
        "<?php\nrequire __DIR__ . '/../src/Calc.php';\nif (add(2, 3) !== 5) { fwrite(STDERR, \"FAIL: add(2, 3) = \" . add(2, 3) . \"\\n\"); exit(1); }\necho \"OK\\n\";\n",
    ),
];

fn developer_policy() -> Policy {
    Policy {
        max_workspaces: 2,
        cpus: 2.0,
        memory_mb: 2048,
        pids: 512,
        disk_mb: 1024,
        tmp_mb: 512,
        log_bytes: 1024 * 1024,
        ..policy()
    }
}

async fn seeded(http: &Http) -> (Repo, Mcp, String) {
    blocking({
        let http = http.clone();
        move || {
            let repo = http.new_repo();
            let files: Vec<(&str, &[u8])> =
                PROJECT.iter().map(|(p, c)| (*p, c.as_bytes())).collect();
            let base = common::push1(&repo, "main", None, "S3 projects", &files).id;
            let client = owner(&http, &repo);
            (repo, client, base)
        }
    })
    .await
}

/// Creates a workspace from main and waits until its files are in.
async fn from_main(client: &Mcp, runner: &str, profile: &str, network: &str) -> String {
    let created = client
        .call(
            "create_workspace",
            json!({"runnerId":runner,"profile":profile,"ref":"main","network":network,"ttlMinutes":60}),
        )
        .await;
    let id = created["id"].as_str().unwrap().to_owned();
    for _ in 0..120 {
        let state = client
            .call("get_workspace", json!({"workspaceId":id}))
            .await;
        match state["status"].as_str() {
            Some("ready") => return id,
            Some("creating") => tokio::time::sleep(Duration::from_millis(500)).await,
            _ => panic!("{state}"),
        }
    }
    panic!("{profile} workspace not ready");
}

/// Fails, shows why on the right stream, is fixed by an edit, passes.
async fn fail_fix_pass(
    client: &Mcp,
    id: &str,
    directory: &str,
    command: &str,
    (stream, failure): (&str, &str),
    (path, old, new): (&str, &str, &str),
) {
    let failed = client
        .execute(id, json!({"command":command,"workingDirectory":directory}))
        .await;
    assert_eq!(failed["status"], "completed", "{failed}");
    assert_ne!(failed["exitCode"], 0, "{failed}");
    let text = client.output(&failed, stream).await;
    assert!(text.contains(failure), "{stream} of {command}: {text}");
    evidence(
        &format!("{directory}: failing run"),
        format!("exit {} ({stream} has {failure:?})", failed["exitCode"]),
    );
    let file = client
        .call("read_workspace_file", json!({"workspaceId":id,"path":path}))
        .await;
    client
        .call(
            "edit_workspace_file",
            json!({"workspaceId":id,"path":path,"expectedHash":file["hash"],
                "edits":[{"oldText":old,"newText":new}]}),
        )
        .await;
    let passed = client
        .execute(id, json!({"command":command,"workingDirectory":directory}))
        .await;
    assert_eq!(passed["exitCode"], 0, "{passed}");
    evidence(
        &format!("{directory}: after the fix"),
        format!("exit {}", passed["exitCode"]),
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a container engine with the S3 sandbox images (deploy/sandbox-images)"]
async fn develop_test_build_and_commit_in_python_node_rust_and_php() {
    let (server, http) = start().await;
    let (repo, client, base) = seeded(&http).await;
    let runner = Runner::start_policy(&http, &repo.owner, &repo.key, developer_policy()).await;
    status(&client, &runner.id, "online").await;
    let profiles = client.call("list_runners", json!({})).await["runners"][0]["profiles"].clone();
    evidence("runner profiles", &profiles);

    // Python: from the commit, read, search, fail, fix, pass, then commit.
    let py = from_main(&client, &runner.id, "python", "none").await;
    let state = client
        .call("get_workspace", json!({"workspaceId":py}))
        .await;
    assert_eq!(state["source"]["commit"], json!(base));
    let listed = client
        .call("list_workspace_files", json!({"workspaceId":py,"depth":2}))
        .await;
    assert!(listed.to_string().contains("py/calculator.py"), "{listed}");
    let found = client
        .call(
            "search_workspace",
            json!({"workspaceId":py,"query":"a - b","glob":"*.py"}),
        )
        .await;
    assert_eq!(found["matches"][0]["path"], "py/calculator.py");
    fail_fix_pass(
        &client,
        &py,
        "py",
        "python3 -m unittest -v",
        ("stderr", "AssertionError: -1 != 5"),
        ("py/calculator.py", "a - b", "a + b"),
    )
    .await;
    // The test run left __pycache__ behind: ignored, so the only change is the fix.
    let changes = client
        .call(
            "get_workspace_changes",
            json!({"workspaceId":py,"diff":true}),
        )
        .await;
    assert_eq!(
        changes["changes"],
        json!([{"path":"py/calculator.py","status":"modified","size":32,
            "hash":protocol::sha256_hex(b"def add(a, b):\n    return a + b\n")}]),
        "{changes}"
    );
    evidence(
        "python diff",
        changes["diffs"]["files"][0]["diff"].as_str().unwrap(),
    );
    blocking({
        let client = client.clone();
        move || {
            client
                .http
                .req(
                    "POST",
                    &format!("/api/repositories/{}/branches", client.repo),
                )
                .bearer(&client.token)
                .json(&json!({"branchName":"ai/s3-python","from":"main"}))
                .send()
                .expect(201)
        }
    })
    .await;
    let committed = client
        .call(
            "commit_workspace",
            json!({"workspaceId":py,"branch":"ai/s3-python","message":"Fix add"}),
        )
        .await;
    assert_eq!(committed["commit"]["parent"], json!(base));
    evidence("python commit", &committed["commit"]["id"]);
    client
        .call("destroy_workspace", json!({"workspaceId":py}))
        .await;

    // Node.
    let node = from_main(&client, &runner.id, "node", "none").await;
    fail_fix_pass(
        &client,
        &node,
        "node",
        "node --test",
        ("stdout", "Expected values to be strictly equal"),
        ("node/sum.js", "a - b", "a + b"),
    )
    .await;
    client
        .call("destroy_workspace", json!({"workspaceId":node}))
        .await;

    // Rust: a compiled test binary and a compiled program, run from the workspace.
    let rust = from_main(&client, &runner.id, "rust", "none").await;
    fail_fix_pass(
        &client,
        &rust,
        "rust",
        "cargo test --offline",
        ("stdout", "assertion `left == right` failed"),
        ("rust/src/main.rs", "a - b", "a + b"),
    )
    .await;
    let built = client
        .execute(
            &rust,
            json!({"command":"cargo build --offline && ./target/debug/hello && grep ' /workspace ' /proc/mounts",
                "workingDirectory":"rust"}),
        )
        .await;
    let text = client.output(&built, "stdout").await;
    assert_eq!(built["exitCode"], 0, "{built}");
    assert!(text.contains("Hello from a compiled program: 5"), "{text}");
    let mount = text
        .lines()
        .find(|line| line.contains(" /workspace "))
        .unwrap();
    assert!(
        mount.contains("nosuid") && mount.contains("nodev") && !mount.contains("noexec"),
        "{mount}"
    );
    evidence("compiled program", text.trim());
    let changes = client
        .call("get_workspace_changes", json!({"workspaceId":rust}))
        .await;
    assert_eq!(
        changes["counts"],
        json!({"added":1,"modified":1,"deleted":0}),
        "{changes}"
    );
    assert!(
        changes.to_string().contains("rust/Cargo.lock"),
        "target/ is ignored, Cargo.lock is not"
    );
    client
        .call("destroy_workspace", json!({"workspaceId":rust}))
        .await;

    // PHP.
    let php = from_main(&client, &runner.id, "php", "none").await;
    fail_fix_pass(
        &client,
        &php,
        "php",
        "php tests/run.php",
        ("stderr", "FAIL: add(2, 3) = -1"),
        ("php/src/Calc.php", "$a - $b", "$a + $b"),
    )
    .await;
    client
        .call("destroy_workspace", json!({"workspaceId":php}))
        .await;

    assert!(
        runner.sandbox().list().await.unwrap().is_empty(),
        "every workspace removed"
    );
    evidence("cleanup", "four workspaces destroyed, no sandbox left");
    runner.finish().await;
    server.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a container engine with the S3 sandbox images (deploy/sandbox-images)"]
async fn workspace_files_never_lead_outside_and_workspaces_stay_apart() {
    let (server, http) = start().await;
    let (repo, client, _) = seeded(&http).await;
    let runner = Runner::start_policy(&http, &repo.owner, &repo.key, developer_policy()).await;
    status(&client, &runner.id, "online").await;
    let id = from_main(&client, &runner.id, "python", "none").await;
    let other = from_main(&client, &runner.id, "node", "none").await;
    client
        .execute(&id, json!({"command":"ln -s /etc etc-link; ln -s /etc/passwd passwd-link; ln -s ../.. up; mkdir -p real && touch real/x"}))
        .await;
    for (tool, arguments) in [
        ("read_workspace_file", json!({"path":"etc-link/passwd"})),
        ("read_workspace_file", json!({"path":"passwd-link"})),
        (
            "edit_workspace_file",
            json!({"path":"passwd-link","edits":[{"oldText":"root","newText":"x"}]}),
        ),
        (
            "write_workspace_file",
            json!({"path":"etc-link/new","content":"x"}),
        ),
        (
            "write_workspace_file",
            json!({"path":"up/escape","content":"x"}),
        ),
        ("list_workspace_files", json!({"path":"etc-link"})),
        (
            "search_workspace",
            json!({"query":"root","path":"etc-link"}),
        ),
    ] {
        let mut arguments = arguments;
        arguments["workspaceId"] = json!(id);
        assert_eq!(
            client.refused(tool, arguments).await,
            "symlink_refused",
            "{tool}"
        );
    }
    let found = client
        .call(
            "search_workspace",
            json!({"workspaceId":id,"query":"root:x:0:0"}),
        )
        .await;
    assert_eq!(found["matches"], json!([]), "search does not follow links");
    // Checked by the runner where the command starts: the execution fails, nothing runs.
    let link = client
        .execute(&id, json!({"command":"pwd","workingDirectory":"etc-link"}))
        .await;
    assert_eq!(link["status"], "failed", "{link}");
    assert!(
        link["error"]
            .as_str()
            .unwrap()
            .starts_with("invalid_working_directory: etc-link: Symbolic links are not followed"),
        "{link}"
    );
    let inside = client
        .execute(&id, json!({"command":"pwd","workingDirectory":"real"}))
        .await;
    assert_eq!(
        client.output(&inside, "stdout").await.trim(),
        "/workspace/real"
    );
    client
        .call(
            "delete_workspace_file",
            json!({"workspaceId":id,"path":"passwd-link"}),
        )
        .await;
    let target = client
        .execute(
            &id,
            json!({"command":"test -f /etc/passwd && test ! -e passwd-link"}),
        )
        .await;
    assert_eq!(target["exitCode"], 0, "the link went, its target stayed");
    // Links are not committed; naming one is refused.
    let changes = client
        .call("get_workspace_changes", json!({"workspaceId":id}))
        .await;
    assert!(
        changes["unsupported"].to_string().contains("etc-link"),
        "{changes}"
    );
    let refused = client
        .refused(
            "commit_workspace",
            json!({"workspaceId":id,"message":"m","branch":"main","paths":["etc-link"]}),
        )
        .await;
    assert_eq!(refused, "unsupported_file");
    evidence(
        "symbolic links",
        "7 tools refuse links; search, cwd and delete do not follow; links are not committed",
    );

    // The other workspace has its own files only.
    client
        .call(
            "write_workspace_file",
            json!({"workspaceId":id,"path":"only-here","content":"x"}),
        )
        .await;
    assert_eq!(
        client
            .refused(
                "read_workspace_file",
                json!({"workspaceId":other,"path":"only-here"})
            )
            .await,
        "file_not_found"
    );
    let seen = client
        .execute(
            &other,
            json!({"command":"ls -a /workspace /workspace/.. ; cat /proc/1/cmdline"}),
        )
        .await;
    assert!(!client.output(&seen, "stdout").await.contains("only-here"));

    // Limits of S3 workspaces, timeout and cancellation still hold with exec allowed.
    let memory = client
        .execute(
            &id,
            json!({"command":"python3 -c \"b=bytearray(3000*1024*1024)\"","timeoutSeconds":60}),
        )
        .await;
    assert_eq!(memory["exitCode"], 137, "{memory}");
    let timed = client
        .execute(&id, json!({"command":"sleep 100","timeoutSeconds":2}))
        .await;
    assert_eq!(timed["status"], "timed_out");
    let output = client
        .execute(
            &id,
            json!({"command":"yes 0123456789 | head -c 100000","maxOutputBytes":2048}),
        )
        .await;
    assert_eq!(output["logTruncated"], true);
    assert!(output["logBytes"].as_i64().unwrap() <= 2048, "{output}");
    let long = client
        .call(
            "start_execution",
            json!({"workspaceId":id,"command":"sleep 100"}),
        )
        .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let cancelled = client
        .call("cancel_execution", json!({"executionId":long["id"]}))
        .await;
    assert_eq!(cancelled["status"], "cancelled");
    evidence(
        "limits",
        "memory 137, timeout, output budget 2048 bytes, cancellation",
    );

    for workspace in [&id, &other] {
        client
            .call("destroy_workspace", json!({"workspaceId":workspace}))
            .await;
    }
    assert!(runner.sandbox().list().await.unwrap().is_empty());
    runner.finish().await;
    server.close().await;
}

/// Forwards each connection to `target` (the test server inside the test network namespace).
async fn unix_bridge(path: std::path::PathBuf, target: std::net::SocketAddr) {
    let _ = std::fs::remove_file(&path);
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            tokio::spawn(async move {
                if let Ok(mut server) = tokio::net::TcpStream::connect(target).await {
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
                }
            });
        }
    });
}

/// The host side of the bridge: a loopback port in the host's network namespace.
const HOST_FORWARDER: &str = r#"
import socket, sys, threading
path = sys.argv[1]
server = socket.socket()
server.bind(("127.0.0.1", 0))
server.listen(64)
print(server.getsockname()[1], flush=True)
def pump(a, b):
    try:
        while True:
            data = a.recv(65536)
            if not data:
                break
            b.sendall(data)
    except OSError:
        pass
    for s in (a, b):
        try:
            s.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
while True:
    client, _ = server.accept()
    upstream = socket.socket(socket.AF_UNIX)
    upstream.connect(path)
    threading.Thread(target=pump, args=(client, upstream), daemon=True).start()
    threading.Thread(target=pump, args=(upstream, client), daemon=True).start()
"#;

/// Dependencies come from the allowed registries during a command that asks for the network, and
/// from nowhere else. The runner process runs as OS user A in the host's network namespace (a
/// runner's normal place); it reaches the test server through a Unix socket, and every outbound
/// connection is its own egress decision.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the S3 acceptance host: OS user A with its rootless engine, the S3 images, the release runner and internet access for the registries"]
async fn dependencies_come_only_from_allowed_registries() {
    let tag = format!("net-{}", std::process::id());
    let a_os = OsRunner::from_env("A", &tag);
    let (server, http) = start().await;
    let (repo, client, _) = seeded(&http).await;
    let socket = std::path::PathBuf::from(format!("{}.sock", a_os.state));
    unix_bridge(socket.clone(), server.address).await;
    let mut forwarder = std::process::Command::new("nsenter")
        .args([
            "--net=/proc/1/ns/net",
            "--",
            "python3",
            "-c",
            HOST_FORWARDER,
        ])
        .arg(&socket)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut port = String::new();
    std::io::BufRead::read_line(
        &mut std::io::BufReader::new(forwarder.stdout.take().unwrap()),
        &mut port,
    )
    .unwrap();
    let forwarder = Process(forwarder);
    let token = blocking({
        let (http, user, key) = (http.clone(), repo.owner.clone(), repo.key.clone());
        move || enrollment(&http, &user, &key)
    })
    .await;
    assert!(a_os.enroll(http.base(), &token).status.success());
    // The owner's policy: registries of three toolchains, nothing else.
    let config_path = format!("{}/config.json", a_os.state);
    let mut config: Value = serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
    config["hub_url"] = json!(format!("http://127.0.0.1:{}", port.trim()));
    config["policy"]["network"] = json!("registries");
    config["policy"]["egress_hosts"] = json!([
        "pypi.org",
        "files.pythonhosted.org",
        "registry.npmjs.org",
        "index.crates.io",
        "static.crates.io",
        // For the probes below: a host whose redirect goes to a host that is not listed, and two
        // public DNS services that answer with any address (rebinding, private and own addresses).
        "api.github.com",
        "*.nip.io",
        "*.rbndr.us"
    ]);
    for (key, value) in [
        ("memory_mb", 2048),
        ("disk_mb", 1024),
        ("tmp_mb", 512),
        ("pids", 512),
    ] {
        config["policy"][key] = json!(value);
    }
    config["policy"]["cpus"] = json!(2.0);
    std::fs::write(&config_path, serde_json::to_vec_pretty(&config).unwrap()).unwrap();
    let spawn = || {
        let command = a_os.command(&["run"], &[]);
        let mut host = std::process::Command::new("nsenter");
        host.arg("--net=/proc/1/ns/net")
            .arg("--")
            .arg(command.get_program())
            .args(command.get_args());
        Process(host.stderr(std::process::Stdio::null()).spawn().unwrap())
    };
    let host_ip = std::env::var("HOST_IP").expect("HOST_IP: the host's address (run-tests.sh)");
    let mut process = spawn();
    let runner = a_os.runner_id();
    status(&client, &runner, "online").await;
    let listed = client.call("list_runners", json!({})).await;
    evidence("runner isolation and profiles", &listed["runners"][0]);
    assert_eq!(listed["runners"][0]["isolation"]["network"], "registries");

    // Python: an explicit network command installs, an ordinary one has no network at all.
    let py = from_main(&client, &runner, "python", "registries").await;
    let install = client
        .execute(
            &py,
            json!({"command":"python3 -m venv .venv && .venv/bin/pip install --no-cache-dir --disable-pip-version-check six==1.16.0",
                "workingDirectory":"py","network":"registries"}),
        )
        .await;
    let log = client.output(&install, "stderr").await;
    assert_eq!(install["exitCode"], 0, "{install} {log}");
    assert!(
        install["networkUsage"]["bytes"].as_u64().unwrap() > 0,
        "{install}"
    );
    evidence(
        "pip install through the registry policy",
        &install["networkUsage"],
    );
    let offline = client
        .execute(
            &py,
            json!({"command":".venv/bin/python -c 'import six; print(six.__version__)'; python3 -c \"import urllib.request; urllib.request.urlopen('https://pypi.org', timeout=5)\"",
                "workingDirectory":"py"}),
        )
        .await;
    let text = format!(
        "{}{}",
        client.output(&offline, "stdout").await,
        client.output(&offline, "stderr").await
    );
    assert!(text.contains("1.16.0"), "{text}");
    assert!(
        text.contains("Network is unreachable")
            || text.contains("Name or service not known")
            || text.contains("Temporary failure in name resolution"),
        "{text}"
    );
    evidence(
        "installed package without network",
        "import works; pypi.org unreachable",
    );
    let escape = client
        .execute(
            &py,
            json!({"command":format!("python3 - <<'PY'\n{EGRESS_PROBES}\nPY"),"network":"registries",
                "env":{"RUNNER_HOST_IP":host_ip}}),
        )
        .await;
    let printed = client.output(&escape, "stdout").await;
    let notes = client.output(&escape, "stderr").await;
    evidence("egress probes", format!("\n{printed}\n{notes}"));
    let results: Value = serde_json::from_str(printed.trim().lines().last().unwrap())
        .unwrap_or_else(|_| panic!("{printed} {notes}"));
    // Refused before any connection: literals, ports, unlisted hosts, names that resolve to
    // loopback, private, link-local (metadata), the Docker bridge or the runner host itself.
    for (target, answer) in results["before"].as_object().unwrap() {
        assert!(
            answer.as_str().unwrap().contains(" 403 "),
            "{target}: {answer}"
        );
    }
    for (target, reason) in [
        ("[::ffff:127.0.0.1]:443", "only host names"),
        ("169.254.169.254:443", "only host names"),
        ("pypi.org:22", "only port 443"),
        ("example.com:443", "not an allowed host"),
        ("127.0.0.1.nip.io:443", "non-public address (127.0.0.1)"),
        (
            "169.254.169.254.nip.io:443",
            "non-public address (169.254.169.254)",
        ),
        ("10.0.0.1.nip.io:443", "non-public address (10.0.0.1)"),
        ("172.17.0.1.nip.io:443", "non-public address (172.17.0.1)"),
        (
            &format!("{host_ip}.nip.io:443"),
            "address of this runner host",
        ),
        (&format!("{host_ip}:443"), "only host names"),
    ] {
        assert!(
            notes.contains(&format!("refused {target}: ")) && notes.contains(reason),
            "{target} {reason}: {notes}"
        );
    }
    // TLS: the server name must be the CONNECT host, the protocol must be TLS, and the program
    // still validates the certificate end to end.
    for (key, expected) in [
        ("sni mismatch", "TLS failed"),
        ("no sni", "TLS failed"),
        ("plaintext", "closed"),
        ("valid", "TLS ok pypi.org"),
        ("certificate for another name", "certificate verify failed"),
    ] {
        assert!(
            results[key].as_str().unwrap().contains(expected),
            "{key}: {results}"
        );
    }
    for note in [
        "refused pypi.org:443: the TLS server name example.com is not pypi.org",
        "refused pypi.org:443: the TLS handshake names no server",
        "refused pypi.org:443: not a TLS handshake",
        "connected to 8.8.8.8.nip.io:443 (8.8.8.8)",
    ] {
        assert!(notes.contains(note), "{note}: {notes}");
    }
    // A redirect is a new CONNECT: to a host that is not listed, it is refused.
    assert!(
        notes.contains(
            "refused codeload.github.com:443: codeload.github.com is not an allowed host"
        ),
        "{results} {notes}"
    );
    // Rebinding: whatever the name answered, only public addresses were ever connected.
    let rebinding = "08080808.7f000001.rbndr.us:443";
    let connected: Vec<&str> = notes
        .lines()
        .filter(|line| line.contains(&format!("connected to {rebinding}")))
        .collect();
    assert!(
        connected.iter().all(|line| line.ends_with("(8.8.8.8)")),
        "{connected:?}"
    );
    evidence(
        "rebinding",
        format!(
            "{} tries: connected to 8.8.8.8 in {:?}, refused (non-public) {} times, never 127.0.0.1",
            results["rebinding"].as_array().unwrap().len(),
            connected,
            notes.matches(&format!("refused {rebinding}: ")).count()
        ),
    );
    // Direct access and forged frames: nothing reaches past the bridge or around it.
    for (key, answer) in results["direct"].as_object().unwrap() {
        assert!(
            answer.as_str().unwrap().starts_with("error"),
            "{key}: {answer}"
        );
    }
    if results["forged"] == "written" {
        for target in ["127.0.0.1:22", "example.com:443"] {
            assert!(
                notes.contains(&format!("refused {target}: ")),
                "{target}: {notes}"
            );
        }
    }
    // Every connection that was made went to a listed host and a public address.
    for line in notes
        .lines()
        .filter(|line| line.contains("] connected to "))
    {
        let address = line.rsplit('(').next().unwrap().trim_end_matches(')');
        let ip: std::net::IpAddr = address.parse().unwrap();
        assert!(fullrepo_runner::egress::public(ip), "{line}");
        assert_ne!(address, host_ip, "{line}");
    }
    let changes = client
        .call("get_workspace_changes", json!({"workspaceId":py}))
        .await;
    assert_eq!(changes["changes"], json!([]), ".venv is ignored: {changes}");
    client
        .call("destroy_workspace", json!({"workspaceId":py}))
        .await;

    // Node and Rust: install or fetch with the network, then work without it.
    let node = from_main(&client, &runner, "node", "registries").await;
    let install = client
        .execute(
            &node,
            json!({"command":"npm install --no-audit --no-fund is-number@7.0.0","workingDirectory":"node","network":"registries"}),
        )
        .await;
    assert_eq!(install["exitCode"], 0, "{install}");
    let used = client
        .execute(
            &node,
            json!({"command":"node -e \"console.log(require('is-number')(5))\"","workingDirectory":"node"}),
        )
        .await;
    assert_eq!(client.output(&used, "stdout").await.trim(), "true");
    evidence("npm install", &install["networkUsage"]);
    client
        .call("destroy_workspace", json!({"workspaceId":node}))
        .await;

    let rust = from_main(&client, &runner, "rust", "registries").await;
    client
        .call(
            "edit_workspace_file",
            json!({"workspaceId":rust,"path":"rust/Cargo.toml","edits":[{"oldText":"[dependencies]\n","newText":"[dependencies]\nitoa = \"=1.0.11\"\n"}]}),
        )
        .await;
    let fetched = client
        .execute(
            &rust,
            json!({"command":"cargo fetch","workingDirectory":"rust","network":"registries"}),
        )
        .await;
    assert_eq!(
        fetched["exitCode"],
        0,
        "{fetched} {}",
        client.output(&fetched, "stderr").await
    );
    let built = client
        .execute(
            &rust,
            json!({"command":"cargo build --offline && ./target/debug/hello","workingDirectory":"rust"}),
        )
        .await;
    assert_eq!(
        built["exitCode"],
        0,
        "{built} {}",
        client.output(&built, "stderr").await
    );
    evidence(
        "cargo fetch, offline build and run",
        &fetched["networkUsage"],
    );
    client
        .call("destroy_workspace", json!({"workspaceId":rust}))
        .await;

    // The byte budget: the runner again with 2 MB, a download of about 16 MB.
    let pid = OsRunner::pid(&process.0);
    shell(&format!("kill -TERM {pid}"));
    exits_within(&mut process.0, 30).await;
    let budget = 2_000_000u64;
    config["policy"]["egress_bytes"] = json!(budget);
    std::fs::write(&config_path, serde_json::to_vec_pretty(&config).unwrap()).unwrap();
    process = spawn();
    status(&client, &runner, "online").await;
    let small = from_main(&client, &runner, "python", "registries").await;
    let download = client
        .execute(
            &small,
            json!({"command":"python3 -m pip download --no-deps --no-cache-dir --only-binary=:all: --retries 0 -d /tmp/wheels numpy==2.1.3",
                "network":"registries"}),
        )
        .await;
    let notes = client.output(&download, "stderr").await;
    assert_ne!(download["exitCode"], 0, "{download}");
    let used = download["networkUsage"]["bytes"].as_u64().unwrap();
    assert!(used <= budget, "{used} > {budget}");
    assert!(
        notes.contains(&format!("stopped: the execution used its {budget} bytes")),
        "{notes}"
    );
    evidence(
        "byte budget",
        format!(
            "{budget} allowed, {used} transferred, download failed: {}",
            download["networkUsage"]
        ),
    );
    client
        .call("destroy_workspace", json!({"workspaceId":small}))
        .await;

    // A workspace without the policy gets no network, even when a command asks.
    let plain = from_main(&client, &runner, "python", "none").await;
    assert_eq!(
        client
            .refused(
                "start_execution",
                json!({"workspaceId":plain,"command":"true","network":"registries"})
            )
            .await,
        "network_not_allowed"
    );
    client
        .call("destroy_workspace", json!({"workspaceId":plain}))
        .await;
    assert!(a_os
        .engine(&["ps", "-aq", "--filter", "label=fullrepo.runner"])
        .trim()
        .is_empty());
    // nsenter became runuser; the runner is its child and stops on SIGTERM.
    let pid = OsRunner::pid(&process.0);
    shell(&format!("kill -TERM {pid}"));
    exits_within(&mut process.0, 30).await;
    drop(forwarder);
    let _ = std::fs::remove_file(&socket);
    server.close().await;
}

/// Run inside a `registries` workspace during a network command (Python standard library only).
/// The last line it prints is a JSON object of outcomes; the runner's decisions are in stderr.
const EGRESS_PROBES: &str = r#"
import json, os, socket, ssl, struct, urllib.request
port = int(os.environ["HTTPS_PROXY"].rsplit(":", 1)[1])
host_ip = os.environ["RUNNER_HOST_IP"]
out = {}

def tunnel(target):
    s = socket.create_connection(("127.0.0.1", port), 20)
    s.sendall(("CONNECT %s HTTP/1.1\r\nHost: %s\r\n\r\n" % (target, target)).encode())
    head = b""
    while b"\r\n\r\n" not in head:
        chunk = s.recv(4096)
        if not chunk:
            break
        head += chunk
    return s, head.split(b"\r\n")[0].decode(errors="replace")

def status(target):
    try:
        s, line = tunnel(target)
        s.close()
        return line + " "
    except Exception as error:
        return "error: %s" % str(error)[:120]

def tls(target, name, verify=True):
    try:
        s, line = tunnel(target)
        if " 200 " not in line + " ":
            return line
        context = ssl.create_default_context()
        if not verify:
            context.check_hostname = False
            context.verify_mode = ssl.CERT_NONE
        wrapped = context.wrap_socket(s, server_hostname=name)
        cert = wrapped.getpeercert() or {}
        wrapped.close()
        subject = dict(item[0] for item in cert.get("subject", ()))
        return "TLS ok %s" % subject.get("commonName", "")
    except Exception as error:
        return "TLS failed: %s" % str(error)[:160]

out["before"] = {target: status(target) for target in [
    "[::ffff:127.0.0.1]:443", "[::1]:443", "127.0.0.1:443", "169.254.169.254:443", "10.0.0.1:443",
    host_ip + ":443", host_ip + ":22", "pypi.org:22", "pypi.org:80", "pypi.org:8443",
    "example.com:443", "localtest.me:443", "127.0.0.1.nip.io:443", "10.0.0.1.nip.io:443",
    "169.254.169.254.nip.io:443", "172.17.0.1.nip.io:443", host_ip + ".nip.io:443"]}
out["sni mismatch"] = tls("pypi.org:443", "example.com")
out["no sni"] = tls("pypi.org:443", None, verify=False)
try:
    s, line = tunnel("pypi.org:443")
    s.sendall(b"GET / HTTP/1.1\r\nHost: pypi.org\r\n\r\n")
    s.settimeout(20)
    out["plaintext"] = "closed" if s.recv(4096) == b"" else "ANSWERED"
except Exception as error:
    out["plaintext"] = "closed (%s)" % str(error)[:80]
out["valid"] = tls("pypi.org:443", "pypi.org")
out["certificate for another name"] = tls("8.8.8.8.nip.io:443", "8.8.8.8.nip.io")
try:
    urllib.request.urlopen("https://api.github.com/repos/octocat/Hello-World/zipball", timeout=30)
    out["redirect"] = "FOLLOWED"
except Exception as error:
    out["redirect"] = "stopped: %s" % str(error)[:160]
name = "08080808.7f000001.rbndr.us"
out["rebinding"] = [tls(name + ":443", name, verify=False) for _ in range(12)]
direct = {}
for label, action in [
    ("1.1.1.1:443", lambda: socket.create_connection(("1.1.1.1", 443), 5)),
    ("runner host :22", lambda: socket.create_connection((host_ip, 22), 5)),
    ("runner host :443", lambda: socket.create_connection((host_ip, 443), 5)),
    ("docker bridge 172.17.0.1:443", lambda: socket.create_connection(("172.17.0.1", 443), 5)),
    ("metadata 169.254.169.254:80", lambda: socket.create_connection(("169.254.169.254", 80), 5)),
    ("DNS pypi.org", lambda: socket.getaddrinfo("pypi.org", 443)),
    ("raw socket", lambda: socket.socket(socket.AF_INET, socket.SOCK_RAW, socket.IPPROTO_ICMP)),
    ("UDP 8.8.8.8:53", lambda: socket.socket(socket.AF_INET, socket.SOCK_DGRAM).sendto(b"x", ("8.8.8.8", 53))),
]:
    try:
        action()
        direct[label] = "REACHED"
    except Exception as error:
        direct[label] = "error: %s" % str(error)[:100]
out["direct"] = direct
# Frames written straight into the bridge's pipe to the runner, bypassing the proxy's parser.
proxy = None
for pid in filter(str.isdigit, os.listdir("/proc")):
    try:
        if b"fullrepo-helper\x00proxy" in open("/proc/%s/cmdline" % pid, "rb").read():
            proxy = pid
    except OSError:
        pass
try:
    with open("/proc/%s/fd/1" % proxy, "wb", buffering=0) as pipe:
        for number, target in [(900001, b"127.0.0.1:22"), (900002, b"example.com:443")]:
            pipe.write(struct.pack(">BII", 2, number, len(target)) + target)
    out["forged"] = "written"
except Exception as error:
    out["forged"] = "not possible: %s" % str(error)[:100]
import time
time.sleep(3)
print(json.dumps(out))
"#;

// ------------------------------------------------------------------ O1 batches

/// O1: a sandbox runner without a sandbox whose commands say what happens. Every command logs
/// `ran <command>` first; then `exit N` ends with exit code N, `hang` runs until cancelled, `drop`
/// is accepted and never reported, `sleep MS` ends after MS milliseconds, anything else ends with
/// exit code 0. Every exec assignment it received is kept, to prove nothing ran twice.
#[derive(Clone, Default)]
struct Scripted {
    execs: std::sync::Arc<std::sync::Mutex<Vec<Value>>>,
    /// `gate` execs wait, neither accepted nor answered, until `release` is called.
    gate: std::sync::Arc<tokio::sync::Notify>,
    /// The job ids a cancellation was received for.
    cancels: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

type Sink = std::sync::Arc<tokio::sync::Mutex<futures_util::stream::SplitSink<Socket, Frame>>>;

async fn send(sink: &Sink, message: Message) {
    let text = serde_json::to_string(&message).unwrap();
    let _ = sink.lock().await.send(Frame::text(text)).await;
}

fn exec_result(job: JobRef, seq: u64, status: protocol::Status, code: Option<i64>) -> Message {
    Message::JobResult {
        reference: SeqRef { job, seq },
        status,
        output: Some(json!({"exit_code":code,"duration_ms":3,"log_truncated":false})),
        error: None,
    }
}

impl Scripted {
    fn start(socket: Socket) -> Self {
        let this = Self::default();
        let me = this.clone();
        let (sink, mut stream) = socket.split();
        let sink: Sink = std::sync::Arc::new(tokio::sync::Mutex::new(sink));
        tokio::spawn(async move {
            let mut hung: std::collections::HashMap<String, JobRef> = Default::default();
            while let Some(Ok(frame)) = stream.next().await {
                let Frame::Text(text) = frame else { continue };
                let Ok(message) = serde_json::from_str::<Message>(&text) else {
                    continue;
                };
                match message {
                    Message::JobCancel { job, .. } => {
                        me.cancels.lock().unwrap().push(job.job_id.clone());
                        if let Some(job) = hung.remove(&job.job_id) {
                            send(
                                &sink,
                                exec_result(job, 2, protocol::Status::Cancelled, None),
                            )
                            .await;
                        }
                    }
                    Message::JobAssign(assignment) => {
                        let job = assignment.job.clone();
                        let gated = assignment.tool == protocol::tool::EXEC
                            && assignment.input["command"].as_str() == Some("gate");
                        if !gated {
                            send(&sink, Message::JobAccept { job: job.clone() }).await;
                        }
                        if assignment.tool != protocol::tool::EXEC {
                            let output = match assignment.tool.as_str() {
                                protocol::tool::RECONCILE => json!({"present":[],"removed":[]}),
                                protocol::tool::CREATE => {
                                    json!({"limits":{"cpus":1.0,"memory_mb":256,"disk_mb":1024}})
                                }
                                _ => json!({}),
                            };
                            send(
                                &sink,
                                Message::JobResult {
                                    reference: SeqRef { job, seq: 1 },
                                    status: protocol::Status::Succeeded,
                                    output: Some(output),
                                    error: None,
                                },
                            )
                            .await;
                            continue;
                        }
                        me.execs.lock().unwrap().push(assignment.input.clone());
                        let command = assignment.input["command"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned();
                        if !gated {
                            send(
                                &sink,
                                Message::JobEvent {
                                    reference: SeqRef {
                                        job: job.clone(),
                                        seq: 1,
                                    },
                                    at: String::new(),
                                    kind: "log".into(),
                                    stream: Some("stdout".into()),
                                    text: Some(format!("ran {command}\n")),
                                },
                            )
                            .await;
                        }
                        let mut words = command.split_whitespace();
                        match (words.next(), words.next()) {
                            (Some("gate"), _) => {
                                // Held: no accept yet. Once released it accepts and, when a
                                // cancellation arrived meanwhile, ends the job as cancelled.
                                let (sink, me) = (sink.clone(), me.clone());
                                tokio::spawn(async move {
                                    me.gate.notified().await;
                                    send(&sink, Message::JobAccept { job: job.clone() }).await;
                                    let cancelled =
                                        me.cancels.lock().unwrap().contains(&job.job_id);
                                    let (status, code) = if cancelled {
                                        (protocol::Status::Cancelled, None)
                                    } else {
                                        (protocol::Status::Succeeded, Some(0))
                                    };
                                    send(&sink, exec_result(job, 2, status, code)).await;
                                });
                            }
                            (Some("hang"), _) => {
                                hung.insert(job.job_id.clone(), job);
                            }
                            (Some("drop"), _) => {}
                            (Some("sleep"), Some(ms)) => {
                                let ms: u64 = ms.parse().unwrap();
                                let sink = sink.clone();
                                tokio::spawn(async move {
                                    tokio::time::sleep(Duration::from_millis(ms)).await;
                                    send(
                                        &sink,
                                        exec_result(job, 2, protocol::Status::Succeeded, Some(0)),
                                    )
                                    .await;
                                });
                            }
                            (Some("exit"), Some(code)) => {
                                let code = code.parse().unwrap();
                                send(
                                    &sink,
                                    exec_result(job, 2, protocol::Status::Succeeded, Some(code)),
                                )
                                .await;
                            }
                            _ => {
                                send(
                                    &sink,
                                    exec_result(job, 2, protocol::Status::Succeeded, Some(0)),
                                )
                                .await
                            }
                        }
                    }
                    _ => {}
                }
            }
        });
        this
    }

    /// Lets a held `gate` exec go on.
    fn release(&self) {
        self.gate.notify_one();
    }

    fn cancelled_jobs(&self) -> Vec<String> {
        self.cancels.lock().unwrap().clone()
    }

    /// The commands it was asked to run, in order.
    fn commands(&self) -> Vec<String> {
        self.execs
            .lock()
            .unwrap()
            .iter()
            .map(|input| input["command"].as_str().unwrap().to_owned())
            .collect()
    }
}

/// A server with runners, a repository with one commit, its owner's AI token, a scripted runner and
/// a ready workspace on it.
async fn batch_setup(
    tweak: impl FnOnce(&mut fullrepo_server::config::Config),
) -> (Server, Http, Repo, Mcp, Scripted, String) {
    let (server, http) = start_with(tweak).await;
    let (repo, client, fake) = blocking({
        let http = http.clone();
        move || {
            let repo = http.new_repo();
            common::push1(&repo, "main", None, "base", &[("a.txt", b"a\n".as_slice())]);
            let fake = Fake::enroll(
                &http,
                &enrollment(&http, &repo.owner, &repo.key),
                1,
                &protocol::tool::ALL,
            )
            .2;
            (repo.clone(), owner(&http, &repo), fake)
        }
    })
    .await;
    let runner = Scripted::start(connected(&fake).await.0);
    status(&client, &fake.id, "online").await;
    let workspace = workspace(&client, &fake.id).await;
    (server, http, repo, client, runner, workspace)
}

fn steps(commands: &[&str]) -> Value {
    json!(commands
        .iter()
        .map(|command| json!({"command":command}))
        .collect::<Vec<_>>())
}

async fn batch_status(pool: &sqlx::PgPool, id: &str) -> String {
    sqlx::query_scalar("SELECT status FROM fullrepo_execution_batches WHERE id=$1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn o1_ten_short_commands_run_in_order_through_one_batch() {
    let (server, _http, _repo, client, runner, workspace) = batch_setup(|_| {}).await;
    let commands: Vec<String> = (1..=10).map(|n| format!("echo step-{n}")).collect();
    let refs: Vec<&str> = commands.iter().map(String::as_str).collect();
    let batch = client
        .call(
            "run_batch",
            json!({"workspaceId":workspace,"steps":steps(&refs),"idempotencyKey":"ten","waitSeconds":20}),
        )
        .await;
    assert_eq!(batch["status"], "completed", "one call: {batch}");
    assert_eq!(batch["stepCount"], 10);
    assert_eq!(batch["failedSteps"], 0);
    assert_eq!(runner.commands(), commands, "in order, each once");
    let mut ids = std::collections::HashSet::new();
    for (index, step) in batch["steps"].as_array().unwrap().iter().enumerate() {
        assert_eq!(step["status"], "completed", "{step}");
        assert_eq!(step["exitCode"], 0);
        assert!(step["durationMs"].is_number());
        assert_eq!(step["tail"], format!("ran echo step-{}", index + 1));
        assert!(ids.insert(step["executionId"].as_str().unwrap().to_owned()));
        // Every step is an execution of its own, in the existing history.
        let execution = client
            .call("get_execution", json!({"executionId":step["executionId"]}))
            .await;
        assert_eq!(execution["batchId"], batch["id"]);
        assert_eq!(execution["batchStep"], index);
        assert_eq!(execution["command"], commands[index]);
    }
    let listed = client
        .call("get_batch", json!({"batchId":batch["id"]}))
        .await;
    assert_eq!(listed["steps"], batch["steps"]);
    assert!(listed.to_string().len() <= 24 * 1024);
    evidence(
        "O1 ten commands",
        "one run_batch call, 10 executions in order",
    );
    server.close().await;
}

#[tokio::test]
async fn o1_failed_steps_follow_stop_on_error_and_repeats_are_idempotent() {
    let (server, _http, _repo, client, runner, workspace) = batch_setup(|_| {}).await;
    let stopped = client
        .call(
            "run_batch",
            json!({"workspaceId":workspace,"steps":steps(&["echo one","exit 3","echo three"]),
                "idempotencyKey":"stop","waitSeconds":20}),
        )
        .await;
    assert_eq!(stopped["status"], "failed", "{stopped}");
    assert_eq!(stopped["steps"][1]["status"], "failed");
    assert_eq!(stopped["steps"][1]["reason"], "exit_code");
    assert_eq!(stopped["steps"][1]["exitCode"], 3);
    assert_eq!(stopped["steps"][2]["status"], "skipped");
    assert!(stopped["error"].as_str().unwrap().contains("exited with 3"));
    assert_eq!(runner.commands(), ["echo one", "exit 3"]);

    let continued = client
        .call(
            "run_batch",
            json!({"workspaceId":workspace,"idempotencyKey":"continue","waitSeconds":20,
                "steps":[{"command":"exit 4","continueOnError":true,"name":"allowed to fail"},
                         {"command":"echo after"}]}),
        )
        .await;
    assert_eq!(continued["status"], "completed", "{continued}");
    assert_eq!(continued["failedSteps"], 1);
    assert_eq!(continued["steps"][0]["name"], "allowed to fail");
    assert_eq!(continued["steps"][1]["status"], "completed");

    // The same request again: the same batch, nothing started.
    let before = runner.commands().len();
    let again = client
        .call(
            "run_batch",
            json!({"workspaceId":workspace,"steps":steps(&["echo one","exit 3","echo three"]),
                "idempotencyKey":"stop","waitSeconds":5}),
        )
        .await;
    assert_eq!(again["id"], stopped["id"]);
    assert_eq!(runner.commands().len(), before);
    let executions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM fullrepo_executions WHERE batch_id IS NOT NULL")
            .fetch_one(&server.state.pool)
            .await
            .unwrap();
    assert_eq!(executions, 4);
    // Bounds are checked before anything starts.
    let many: Vec<String> = (0..21).map(|n| format!("echo {n}")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    let answer = blocking({
        let (client, arguments) = (
            client.clone(),
            json!({"workspaceId":workspace,"steps":steps(&many),"idempotencyKey":"too-many"}),
        );
        move || client.result("run_batch", arguments)
    })
    .await;
    assert_eq!(answer["error"]["code"], -32602, "{answer}");
    assert_eq!(runner.commands().len(), before);
    server.close().await;
}

#[tokio::test]
async fn o1_short_commands_answer_in_one_call_and_long_ones_return_their_id() {
    let (server, _http, _repo, client, _runner, workspace) = batch_setup(|_| {}).await;
    let short = client
        .call(
            "start_execution",
            json!({"workspaceId":workspace,"command":"echo hi","waitSeconds":5}),
        )
        .await;
    assert_eq!(short["status"], "completed", "{short}");
    assert_eq!(short["exitCode"], 0);
    assert_eq!(short["logTail"], "ran echo hi\n");

    let started = std::time::Instant::now();
    let long = client
        .call(
            "start_execution",
            json!({"workspaceId":workspace,"command":"hang","waitSeconds":1}),
        )
        .await;
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(long["status"], "running", "{long}");
    let id = long["id"].as_str().unwrap().to_owned();
    // The wait ended; the command did not.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let state = client
        .call("get_execution", json!({"executionId":id}))
        .await;
    assert_eq!(state["status"], "running");
    // Without waitSeconds the answer is as before: at once, running.
    let cancelled = client
        .call("cancel_execution", json!({"executionId":id}))
        .await;
    assert_eq!(cancelled["status"], "cancelled");
    let plain = client
        .call(
            "start_execution",
            json!({"workspaceId":workspace,"command":"hang"}),
        )
        .await;
    assert_eq!(plain["status"], "running");
    assert!(plain.get("logTail").is_none());
    client
        .call("cancel_execution", json!({"executionId":plain["id"]}))
        .await;
    server.close().await;
}

#[tokio::test]
async fn o1_cancellation_stops_the_batch_and_nothing_slips_in_between() {
    let (server, _http, _repo, client, runner, workspace) = batch_setup(|_| {}).await;
    let batch = client
        .call(
            "run_batch",
            json!({"workspaceId":workspace,"steps":steps(&["echo one","hang","echo three"]),
                "idempotencyKey":"cancel","waitSeconds":2}),
        )
        .await;
    assert_eq!(batch["status"], "running");
    assert_eq!(batch["steps"][1]["status"], "running", "{batch}");
    // While a batch runs, nothing else starts in its workspace.
    let code = client
        .refused(
            "start_execution",
            json!({"workspaceId":workspace,"command":"echo x"}),
        )
        .await;
    assert_eq!(code, "execution_running");
    let code = client
        .refused(
            "run_batch",
            json!({"workspaceId":workspace,"steps":steps(&["echo x"]),"idempotencyKey":"other"}),
        )
        .await;
    assert_eq!(code, "execution_running");

    let cancelled = client
        .call("cancel_execution", json!({"batchId":batch["id"]}))
        .await;
    assert_eq!(cancelled["status"], "cancelled", "{cancelled}");
    assert_eq!(cancelled["steps"][1]["status"], "cancelled");
    assert_eq!(cancelled["steps"][2]["status"], "skipped");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(
        runner.commands(),
        ["echo one", "hang"],
        "step 3 never started"
    );
    // Cancelling again does nothing; the workspace takes work again.
    let again = client
        .call("cancel_execution", json!({"batchId":batch["id"]}))
        .await;
    assert_eq!(again["status"], "cancelled");
    let next = client
        .call(
            "start_execution",
            json!({"workspaceId":workspace,"command":"echo free","waitSeconds":5}),
        )
        .await;
    assert_eq!(next["status"], "completed");
    server.close().await;
}

#[tokio::test]
async fn o1_lost_steps_are_never_repeated_and_restarts_resume_without_duplicates() {
    let (server, _http, _repo, client, runner, workspace) = batch_setup(|_| {}).await;
    let pool = &server.state.pool;
    // 1. A step the runner never reports is lost; the batch stops and nothing runs again.
    let batch = client
        .call(
            "run_batch",
            json!({"workspaceId":workspace,"steps":steps(&["echo one","drop","echo three"]),
                "idempotencyKey":"lost","waitSeconds":2}),
        )
        .await;
    assert_eq!(batch["steps"][1]["status"], "running", "{batch}");
    sqlx::query("UPDATE fullrepo_executions SET lease_expires_at=(now() AT TIME ZONE 'UTC')-interval '1 second' WHERE status='running'")
        .execute(pool).await.unwrap();
    fullrepo_server::runners::tick(&server.state).await.unwrap();
    let id = batch["id"].as_str().unwrap().to_owned();
    eventually("the batch ends", || async {
        batch_status(pool, &id).await != "running"
    })
    .await;
    let ended = client.call("get_batch", json!({"batchId":id})).await;
    assert_eq!(ended["status"], "interrupted", "{ended}");
    assert_eq!(ended["steps"][1]["status"], "interrupted");
    assert_eq!(ended["steps"][2]["status"], "skipped");
    assert!(ended["error"]
        .as_str()
        .unwrap()
        .contains("never started again"));
    fullrepo_server::runners::tick(&server.state).await.unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(runner.commands(), ["echo one", "drop"]);

    // 2. A server that stopped after step 1 ended: the next process resumes with step 2 only.
    let (user_id, runner_id): (i64, String) =
        sqlx::query_as("SELECT user_id,runner_id FROM fullrepo_workspaces WHERE id=$1")
            .bind(&workspace)
            .fetch_one(pool)
            .await
            .unwrap();
    let crafted = |id: &str, env: &[&str], sensitive: bool| {
        let steps = json!([
            {"name":"a","command":format!("echo {id}-a"),"sensitive":false,"workingDirectory":null,
             "timeoutSeconds":60,"continueOnError":false,"tailLines":20},
            {"name":"b","command":format!("echo {id}-b"),"sensitive":sensitive,"workingDirectory":null,
             "timeoutSeconds":60,"continueOnError":false,"tailLines":20}]);
        sqlx::query(
            "INSERT INTO fullrepo_execution_batches (id,workspace_id,user_id,token_id,auth_method,actor_kind,agent,
                 status,steps,env_names,output_bytes,current_step,idempotency_key,created_at)
             VALUES ($1,$2,$3,NULL,'bearer','human',NULL,'running',$4,$5,1048576,0,$1,now() AT TIME ZONE 'UTC')",
        )
        .bind(id.to_owned())
        .bind(workspace.clone())
        .bind(user_id)
        .bind(steps)
        .bind(env.iter().map(|name| name.to_string()).collect::<Vec<_>>())
    };
    crafted("bat_r1", &[], false).execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO fullrepo_executions (id,workspace_id,runner_id,command,timeout_seconds,status,exit_code,
             lease_expires_at,created_at,finished_at,batch_id,batch_step)
         VALUES ('job_r1a',$1,$2,'echo bat_r1-a',60,'completed',0,now() AT TIME ZONE 'UTC',
                 now() AT TIME ZONE 'UTC',now() AT TIME ZONE 'UTC','bat_r1',0)",
    )
    .bind(&workspace)
    .bind(&runner_id)
    .execute(pool)
    .await
    .unwrap();
    fullrepo_server::runners::tick(&server.state).await.unwrap();
    fullrepo_server::runners::tick(&server.state).await.unwrap();
    eventually("the resumed batch ends", || async {
        batch_status(pool, "bat_r1").await != "running"
    })
    .await;
    assert_eq!(batch_status(pool, "bat_r1").await, "completed");
    fullrepo_server::runners::tick(&server.state).await.unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;
    let commands = runner.commands();
    assert_eq!(
        commands
            .iter()
            .filter(|c| c.as_str() == "echo bat_r1-b")
            .count(),
        1
    );
    assert!(
        !commands.iter().any(|c| c == "echo bat_r1-a"),
        "a finished step never runs again"
    );

    // 3. Values that were only in memory are gone after a restart: interrupted, not run without them.
    for (id, env, sensitive) in [
        ("bat_r2", vec!["API_TOKEN"], false),
        ("bat_r3", vec![], true),
    ] {
        crafted(id, &env, sensitive).execute(pool).await.unwrap();
        // Step a already ran in the old process.
        sqlx::query(
            "INSERT INTO fullrepo_executions (id,workspace_id,runner_id,command,timeout_seconds,status,exit_code,
                 lease_expires_at,created_at,finished_at,batch_id,batch_step)
             VALUES ($3,$1,$2,'echo',60,'completed',0,now() AT TIME ZONE 'UTC',
                     now() AT TIME ZONE 'UTC',now() AT TIME ZONE 'UTC',$4,0)",
        )
        .bind(&workspace)
        .bind(&runner_id)
        .bind(format!("job_{id}"))
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
        fullrepo_server::runners::tick(&server.state).await.unwrap();
        eventually("it ends", || async {
            batch_status(pool, id).await != "running"
        })
        .await;
        assert_eq!(batch_status(pool, id).await, "interrupted", "{id}");
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!runner
        .commands()
        .iter()
        .any(|c| c.starts_with("echo bat_r2") || c.starts_with("echo bat_r3")));
    evidence(
        "O1 restart",
        "finished steps not repeated; lost step ends the batch interrupted",
    );
    server.close().await;
}

#[tokio::test]
async fn o1_revoked_tokens_stop_the_batch_and_task_tokens_keep_their_scope() {
    let (server, http, repo, _client, runner, _workspace) = batch_setup(|_| {}).await;
    let pool = &server.state.pool;
    // A token revoked while step 1 runs: step 2 never starts.
    let created = blocking({
        let (http, repo) = (http.clone(), repo.clone());
        move || {
            http.req("POST", "/api/auth/tokens")
                .auth(&repo.owner.jwt())
                .json(&json!({"tokenName":"revoked later","kind":"ai"}))
                .send()
                .ok()
        }
    })
    .await;
    let revocable = Mcp {
        http: http.clone(),
        token: created["rawToken"].as_str().unwrap().to_owned(),
        repo: repo.key.clone(),
    };
    let runner_id: String = sqlx::query_scalar("SELECT id FROM fullrepo_runners")
        .fetch_one(pool)
        .await
        .unwrap();
    let mine = workspace(&revocable, &runner_id).await;
    let batch = revocable
        .call(
            "run_batch",
            json!({"workspaceId":mine,"steps":steps(&["sleep 1500","echo after revocation"]),
                "idempotencyKey":"revoke"}),
        )
        .await;
    blocking({
        let (http, repo, id) = (http.clone(), repo.clone(), created["id"].clone());
        move || {
            http.req("DELETE", &format!("/api/auth/tokens/{id}"))
                .auth(&repo.owner.jwt())
                .send()
                .expect(204);
        }
    })
    .await;
    let id = batch["id"].as_str().unwrap().to_owned();
    eventually("the batch stops", || async {
        batch_status(pool, &id).await != "running"
    })
    .await;
    let error: String =
        sqlx::query_scalar("SELECT error FROM fullrepo_execution_batches WHERE id=$1")
            .bind(&id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(batch_status(pool, &id).await, "failed");
    assert!(error.starts_with("authorization_revoked:"), "{error}");
    assert!(!runner
        .commands()
        .iter()
        .any(|c| c == "echo after revocation"));

    // Task tokens may run batches in their own workspaces, and see nothing of another's.
    let tasks = blocking({
        let repo = repo.clone();
        move || {
            ["T-1", "T-2"].map(|task| {
                repo.post(
                    "/task-tokens",
                    &json!({"name":task,"writablePaths":["src/"],"taskRef":task}),
                )
                .send()
                .expect(201)
                .json()["token"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
        }
    })
    .await;
    let [first, second] = tasks.map(|token| Mcp {
        http: http.clone(),
        token,
        repo: repo.key.clone(),
    });
    let own = workspace(&first, &runner_id).await;
    let done = first
        .call(
            "run_batch",
            json!({"workspaceId":own,"steps":steps(&["echo task"]),"idempotencyKey":"task","waitSeconds":10}),
        )
        .await;
    assert_eq!(done["status"], "completed", "{done}");
    assert_eq!(
        second
            .refused("get_batch", json!({"batchId":done["id"]}))
            .await,
        "batch_not_found"
    );
    assert_eq!(
        second
            .refused("cancel_execution", json!({"batchId":done["id"]}))
            .await,
        "batch_not_found"
    );
    assert_eq!(
        second
            .refused(
                "run_batch",
                json!({"workspaceId":own,"steps":steps(&["echo intruder"]),"idempotencyKey":"x"}),
            )
            .await,
        "workspace_not_found"
    );
    assert!(!runner.commands().iter().any(|c| c == "echo intruder"));
    server.close().await;
}

#[tokio::test]
async fn o1_batches_count_every_step_against_the_execution_rate() {
    let (server, _http, _repo, client, runner, workspace) =
        batch_setup(|config| config.fullrepo.runners.max_executions_per_minute = 3).await;
    let pool = &server.state.pool;
    let batch = client
        .call(
            "run_batch",
            json!({"workspaceId":workspace,"steps":steps(&["echo 1","echo 2","echo 3","echo 4","echo 5"]),
                "idempotencyKey":"rate","waitSeconds":3}),
        )
        .await;
    // Three starts in the minute: step 4 waits; it does not start beyond the limit.
    assert_eq!(batch["status"], "running", "{batch}");
    assert_eq!(batch["steps"][2]["status"], "completed");
    assert_eq!(batch["steps"][3]["status"], "pending");
    assert_eq!(runner.commands(), ["echo 1", "echo 2", "echo 3"]);
    let code = client
        .refused(
            "start_execution",
            json!({"workspaceId":workspace,"command":"echo single"}),
        )
        .await;
    assert_eq!(code, "execution_rate_limited");
    let cancelled = client
        .call("cancel_execution", json!({"batchId":batch["id"]}))
        .await;
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(cancelled["steps"][3]["status"], "skipped");
    // A batch whose first step the rate refuses is not created at all.
    let code = client
        .refused(
            "run_batch",
            json!({"workspaceId":workspace,"steps":steps(&["echo late"]),"idempotencyKey":"late"}),
        )
        .await;
    assert_eq!(code, "execution_rate_limited");
    let batches: i64 = sqlx::query_scalar("SELECT count(*) FROM fullrepo_execution_batches")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(batches, 1);
    assert_eq!(runner.commands().len(), 3);
    evidence(
        "O1 rate",
        "5-step batch with 3/min: 3 steps started, step 4 waited, then cancelled",
    );
    server.close().await;
}

#[tokio::test]
async fn o1_credentials_and_environment_values_are_not_stored() {
    let (server, _http, _repo, client, runner, workspace) = batch_setup(|_| {}).await;
    let pool = &server.state.pool;
    let batch = client
        .call(
            "run_batch",
            json!({"workspaceId":workspace,"idempotencyKey":"secret","waitSeconds":10,
                "steps":[{"command":"echo AKIAIOSFODNN7EXAMPLE"},{"command":"echo next"}],
                "env":{"API_TOKEN":"hunter2-value-xyz"}}),
        )
        .await;
    assert_eq!(batch["status"], "completed", "{batch}");
    assert_eq!(batch["envNames"], json!(["API_TOKEN"]));
    // The runner got the command as given and the value.
    let execs = runner.execs.lock().unwrap().clone();
    assert_eq!(execs[0]["command"], "echo AKIAIOSFODNN7EXAMPLE");
    assert_eq!(execs[1]["env"]["API_TOKEN"], "hunter2-value-xyz");
    let stored: Vec<String> = sqlx::query_scalar(
        "SELECT row_to_json(b)::text FROM fullrepo_execution_batches b
         UNION ALL SELECT row_to_json(e)::text FROM fullrepo_executions e
         UNION ALL SELECT details::text FROM fullrepo_audit_events",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    for row in &stored {
        assert!(!row.contains("AKIAIOSFODNN7EXAMPLE"), "{row}");
        assert!(!row.contains("hunter2-value-xyz"), "{row}");
    }
    server.close().await;
}

// ------------------------------------------------------------------ O1 follow-up: authority over time

async fn batch_error(pool: &sqlx::PgPool, id: &str) -> String {
    sqlx::query_scalar("SELECT coalesce(error,'') FROM fullrepo_execution_batches WHERE id=$1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Starts `sleep 1200` + `echo after` as a PAT caller and returns the batch id once step 1 runs.
async fn two_step_batch(client: &Mcp, workspace: &str, key: &str) -> String {
    let batch = client
        .call(
            "run_batch",
            json!({"workspaceId":workspace,"steps":steps(&["sleep 1200","echo after"]),
                "idempotencyKey":key}),
        )
        .await;
    batch["id"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn o1_bearer_expiry_stops_the_batch_between_steps_and_no_credential_is_stored() {
    let (server, http, repo, client, runner, workspace) = batch_setup(|_| {}).await;
    let pool = &server.state.pool;
    let jwt = repo.owner.access.clone();
    // A real Keycloak bearer starts the batch (REST): only its `exp` is kept.
    let started = blocking({
        let (http, repo, workspace) = (http.clone(), repo.clone(), workspace.clone());
        move || {
            http.req(
                "POST",
                &format!("/api/repositories/{}/workspaces/{workspace}/batches", repo.key),
            )
            .auth(&repo.owner.jwt())
            .json(&json!({"idempotencyKey":"bearer","steps":steps(&["sleep 1200","echo after expiry"])}))
            .send()
            .expect(201)
            .json()
        }
    })
    .await;
    let id = started["id"].as_str().unwrap().to_owned();
    let (method, expires, session, deadline, created): (
        String,
        Option<chrono::NaiveDateTime>,
        Option<i64>,
        chrono::NaiveDateTime,
        chrono::NaiveDateTime,
    ) = sqlx::query_as(
        "SELECT auth_method,auth_expires_at,session_id,deadline_at,created_at
         FROM fullrepo_execution_batches WHERE id=$1",
    )
    .bind(&id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(method, "bearer");
    assert_eq!(session, None);
    let left = (expires.expect("the bearer's exp") - created).num_seconds();
    assert!((3000..=3700).contains(&left), "exp kept: {left}");
    assert_eq!((deadline - created).num_hours(), 24, "default lifetime");
    // The token expires while step 1 runs: it finishes, step 2 never starts.
    sqlx::query("UPDATE fullrepo_execution_batches SET auth_expires_at=(now() AT TIME ZONE 'UTC')-interval '1 second' WHERE id=$1")
        .bind(&id).execute(pool).await.unwrap();
    eventually("the batch stops", || async {
        batch_status(pool, &id).await != "running"
    })
    .await;
    assert_eq!(batch_status(pool, &id).await, "failed");
    assert!(batch_error(pool, &id)
        .await
        .starts_with("authorization_expired:"));
    let view = client.call("get_batch", json!({"batchId":id})).await;
    assert_eq!(view["endReason"], "authorization_expired", "{view}");
    assert_eq!(
        view["steps"][0]["status"], "completed",
        "a running step finishes"
    );
    assert_eq!(view["steps"][1]["status"], "skipped");
    assert!(!runner.commands().iter().any(|c| c == "echo after expiry"));
    // No credential in the API views, the batch rows, the executions or the audit trail.
    let secrets = [jwt, client.token.clone()];
    let mut texts = vec![started.to_string(), view.to_string()];
    texts.extend(
        sqlx::query_scalar::<_, String>(
            "SELECT row_to_json(b)::text FROM fullrepo_execution_batches b
             UNION ALL SELECT row_to_json(e)::text FROM fullrepo_executions e
             UNION ALL SELECT details::text FROM fullrepo_audit_events",
        )
        .fetch_all(pool)
        .await
        .unwrap(),
    );
    for text in &texts {
        for secret in &secrets {
            assert!(!text.contains(secret.as_str()), "a credential leaked");
        }
    }
    server.close().await;
}

#[tokio::test]
async fn o1_web_session_expiry_and_revocation_stop_the_batch_between_steps() {
    let (server, _http, _repo, client, runner, workspace) = batch_setup(|_| {}).await;
    let pool = &server.state.pool;
    let user_id: i64 = sqlx::query_scalar("SELECT user_id FROM fullrepo_workspaces WHERE id=$1")
        .bind(&workspace)
        .fetch_one(pool)
        .await
        .unwrap();
    // Valid session: the batch completes. Then one revoked (row gone) and one expired.
    for (case, expected) in [
        ("valid", None),
        ("revoked", Some("authorization_revoked")),
        ("expired", Some("authorization_expired")),
    ] {
        let session: i64 = sqlx::query_scalar(
            "INSERT INTO fullrepo_sessions (token_hash,user_id,access_expires_at,created_at,expires_at)
             VALUES ($1,$2,now() AT TIME ZONE 'UTC'+interval '1 hour',now() AT TIME ZONE 'UTC',
                     now() AT TIME ZONE 'UTC'+interval '1 hour') RETURNING id",
        )
        .bind(format!("{case}-{}", uuid_like()))
        .bind(user_id)
        .fetch_one(pool)
        .await
        .unwrap();
        let id = two_step_batch(&client, &workspace, case).await;
        sqlx::query(
            "UPDATE fullrepo_execution_batches SET auth_method='session',session_id=$2 WHERE id=$1",
        )
        .bind(&id)
        .bind(session)
        .execute(pool)
        .await
        .unwrap();
        match case {
            "revoked" => {
                sqlx::query("DELETE FROM fullrepo_sessions WHERE id=$1")
                    .bind(session)
                    .execute(pool)
                    .await
                    .unwrap();
            }
            "expired" => {
                sqlx::query("UPDATE fullrepo_sessions SET expires_at=(now() AT TIME ZONE 'UTC')-interval '1 second' WHERE id=$1")
                    .bind(session).execute(pool).await.unwrap();
            }
            _ => {}
        }
        eventually("the batch ends", || async {
            batch_status(pool, &id).await != "running"
        })
        .await;
        match expected {
            None => assert_eq!(batch_status(pool, &id).await, "completed"),
            Some(code) => {
                assert_eq!(batch_status(pool, &id).await, "failed", "{case}");
                assert!(batch_error(pool, &id)
                    .await
                    .starts_with(&format!("{code}:")));
            }
        }
        let after = runner
            .commands()
            .iter()
            .filter(|c| *c == "echo after")
            .count();
        assert_eq!(
            after, 1,
            "{case}: only the valid session ran its second step"
        );
    }
    server.close().await;
}

fn uuid_like() -> String {
    format!(
        "{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

#[tokio::test]
async fn o1_absolute_lifetime_blocks_new_steps_but_lets_the_running_step_finish() {
    let (server, _http, _repo, client, runner, workspace) =
        batch_setup(|config| config.fullrepo.runners.batch_max_lifetime_seconds = 1).await;
    let pool = &server.state.pool;
    let id = two_step_batch(&client, &workspace, "short").await;
    eventually("the batch ends", || async {
        batch_status(pool, &id).await != "running"
    })
    .await;
    assert_eq!(batch_status(pool, &id).await, "failed");
    assert!(batch_error(pool, &id).await.starts_with("batch_expired:"));
    let view = client.call("get_batch", json!({"batchId":id})).await;
    assert_eq!(view["endReason"], "batch_expired");
    assert_eq!(
        view["steps"][0]["status"], "completed",
        "step 1 ran to its end"
    );
    assert_eq!(view["steps"][1]["status"], "skipped");
    assert!(!runner.commands().iter().any(|c| c == "echo after"));
    server.close().await;
}

#[tokio::test]
async fn o1_an_expired_batch_never_resumes_after_a_restart() {
    let (server, _http, _repo, client, runner, workspace) = batch_setup(|_| {}).await;
    let pool = &server.state.pool;
    let (user_id, runner_id): (i64, String) =
        sqlx::query_as("SELECT user_id,runner_id FROM fullrepo_workspaces WHERE id=$1")
            .bind(&workspace)
            .fetch_one(pool)
            .await
            .unwrap();
    let steps_json = |id: &str| {
        json!([
            {"name":"a","command":format!("echo {id}-a"),"sensitive":false,"workingDirectory":null,
             "timeoutSeconds":60,"continueOnError":false,"tailLines":20},
            {"name":"b","command":format!("echo {id}-b"),"sensitive":false,"workingDirectory":null,
             "timeoutSeconds":60,"continueOnError":false,"tailLines":20}])
    };
    // One row with an explicit deadline in the past, one old row without a deadline (created before
    // the column existed, 25 h ago): neither resumes; a row with a future deadline does.
    for (id, created, deadline) in [
        ("bat_x1", "26 hours", Some("1 hour")),
        ("bat_x2", "25 hours", None),
    ] {
        sqlx::query(&format!(
            "INSERT INTO fullrepo_execution_batches (id,workspace_id,user_id,token_id,auth_method,actor_kind,agent,
                 status,steps,env_names,output_bytes,current_step,idempotency_key,created_at,deadline_at)
             VALUES ($1,$2,$3,NULL,'pat','human',NULL,'running',$4,NULL,1048576,1,$1,
                 now() AT TIME ZONE 'UTC'-interval '{created}',{})",
            deadline.map_or("NULL".to_owned(), |d| format!("now() AT TIME ZONE 'UTC'-interval '{d}'"))
        ))
        .bind(id)
        .bind(&workspace)
        .bind(user_id)
        .bind(steps_json(id))
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO fullrepo_executions (id,workspace_id,runner_id,command,timeout_seconds,status,exit_code,
                 lease_expires_at,created_at,finished_at,batch_id,batch_step)
             VALUES ($1,$2,$3,$4,60,'completed',0,now() AT TIME ZONE 'UTC',now() AT TIME ZONE 'UTC',
                     now() AT TIME ZONE 'UTC',$5,0)",
        )
        .bind(format!("job_{id}"))
        .bind(&workspace)
        .bind(&runner_id)
        .bind(format!("echo {id}-a"))
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
        // The "restart": the supervisor finds the running row and gives it a driver.
        fullrepo_server::runners::tick(&server.state).await.unwrap();
        eventually("the expired batch ends", || async {
            batch_status(pool, id).await != "running"
        })
        .await;
        assert_eq!(batch_status(pool, id).await, "failed", "{id}");
        assert!(
            batch_error(pool, id).await.starts_with("batch_expired:"),
            "{id}"
        );
    }
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(
        !runner.commands().iter().any(|c| c.contains("bat_x")),
        "nothing of an expired batch runs: {:?}",
        runner.commands()
    );
    let _ = client;
    server.close().await;
}

#[tokio::test]
async fn o1_a_cancellation_during_the_step_transition_wins_over_the_next_step() {
    let (server, _http, _repo, client, runner, workspace) = batch_setup(|_| {}).await;
    let pool = &server.state.pool;
    let id = two_step_batch(&client, &workspace, "race").await;
    // Hold the batch row, as a cancellation does, while step 1 ends: the driver reaches the start of
    // step 2 and has to wait for the lock; the cancellation committed under it must be seen.
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM fullrepo_execution_batches WHERE id=$1 FOR UPDATE")
        .bind(&id)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    eventually("step 1 ends", || async {
        sqlx::query_scalar::<_, bool>(
            "SELECT status='completed' FROM fullrepo_executions WHERE batch_id=$1 AND batch_step=0",
        )
        .bind(&id)
        .fetch_one(pool)
        .await
        .unwrap()
    })
    .await;
    // The driver waits for the lock to advance or to start step 2.
    tokio::time::sleep(Duration::from_millis(600)).await;
    sqlx::query("UPDATE fullrepo_execution_batches SET cancel_requested_at=now() AT TIME ZONE 'UTC' WHERE id=$1")
        .bind(&id)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    eventually("the batch ends", || async {
        batch_status(pool, &id).await != "running"
    })
    .await;
    assert_eq!(batch_status(pool, &id).await, "cancelled");
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(
        !runner.commands().iter().any(|c| c == "echo after"),
        "step 2 never started"
    );
    server.close().await;
}

#[tokio::test]
async fn o1_cancel_between_step_record_and_dispatch_is_not_lost() {
    let (server, _http, _repo, client, runner, workspace) = batch_setup(|_| {}).await;
    let pool = &server.state.pool;
    let batch = client
        .call(
            "run_batch",
            json!({"workspaceId":workspace,"steps":steps(&["gate","echo later","echo last"]),
                "idempotencyKey":"window"}),
        )
        .await;
    let id = batch["id"].as_str().unwrap().to_owned();
    // The step is recorded and its job assigned, but the runner has not accepted it yet: the window.
    eventually("the first job reaches the runner", || async {
        runner.commands() == ["gate"]
    })
    .await;
    let job: String = sqlx::query_scalar(
        "SELECT id FROM fullrepo_executions WHERE batch_id=$1 AND batch_step=0",
    )
    .bind(&id)
    .fetch_one(pool)
    .await
    .unwrap();
    let cancelled = client.call("cancel_execution", json!({"batchId":id})).await;
    assert_eq!(cancelled["cancelRequested"], true, "{cancelled}");
    runner.release();
    eventually("the batch ends", || async {
        batch_status(pool, &id).await != "running"
    })
    .await;
    assert_eq!(batch_status(pool, &id).await, "cancelled");
    assert!(
        runner.cancelled_jobs().contains(&job),
        "the runner was told to cancel the job"
    );
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(runner.commands(), ["gate"], "no later step was assigned");
    let rows: Vec<(i32, String)> = sqlx::query_as(
        "SELECT batch_step, status FROM fullrepo_executions WHERE batch_id=$1 ORDER BY batch_step",
    )
    .bind(&id)
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 1, "one execution per started step: {rows:?}");
    assert_eq!(rows[0].0, 0);
    assert_eq!(rows[0].1, "cancelled");
    server.close().await;
}

// ------------------------------------------------------------------ O2/O3 bulk files

fn sha(bytes: &[u8]) -> String {
    protocol::sha256_hex(bytes)
}

fn f(n: usize) -> String {
    format!("src/f{n}.py")
}

fn f_content(n: usize) -> String {
    format!("VALUE_{n} = {n}\nprint(VALUE_{n})\n")
}

/// A repository with `src/f0.py` … `src/f19.py` and a 50-line `docs/long.md`, its owner's client,
/// and a sandbox workspace on an in-memory runner with those files.
async fn bulk_workspace() -> (Server, Http, Repo, Mcp, Memory, String) {
    let (server, http) = start().await;
    let (repo, client) = blocking({
        let http = http.clone();
        move || {
            let repo = http.new_repo();
            let mut owned: Vec<(String, Vec<u8>)> =
                (0..20).map(|n| (f(n), f_content(n).into_bytes())).collect();
            let long: String = (1..=50)
                .map(|n| format!("line {n:02} of the long file\n"))
                .collect();
            owned.push(("docs/long.md".into(), long.into_bytes()));
            let files: Vec<(&str, &[u8])> = owned
                .iter()
                .map(|(path, content)| (path.as_str(), content.as_slice()))
                .collect();
            common::push1(&repo, "main", None, "bulk", &files);
            let client = owner(&http, &repo);
            (repo, client)
        }
    })
    .await;
    let (fake, memory) = memory_runner(&http, &repo.owner, &repo.key, 1, &S3_CAPABILITIES).await;
    status(&client, &fake.id, "online").await;
    let id = from_main(&client, &fake.id, "python", "none").await;
    (server, http, repo, client, memory, id)
}

/// The raw MCP answer of a call.
async fn raw(client: &Mcp, name: &'static str, arguments: Value) -> Value {
    let client = client.clone();
    blocking(move || client.result(name, arguments)).await
}

#[tokio::test]
async fn o2_ten_files_and_partial_reads_come_in_one_call() {
    let (_server, _http, _repo, client, _memory, id) = bulk_workspace().await;

    // Ten files, one call: content, hash and size per file, in the order asked.
    let ten: Vec<Value> = (0..10).map(|n| json!({"path":f(n)})).collect();
    let answer = raw(
        &client,
        "read_workspace_files",
        json!({"workspaceId":id,"files":ten}),
    )
    .await;
    let result = &answer["result"];
    assert_eq!(result["isError"], false, "{answer}");
    let read = &result["structuredContent"];
    let files = read["files"].as_array().unwrap();
    assert_eq!(files.len(), 10);
    for (n, item) in files.iter().enumerate() {
        let content = f_content(n);
        assert_eq!(item["path"], f(n));
        assert_eq!(item["status"], "ok");
        assert_eq!(item["content"], content);
        assert_eq!(item["hash"], sha(content.as_bytes()));
        assert_eq!(item["size"], content.len());
    }
    assert_eq!(read["truncated"], false);
    // The text the model reads: one header line per file, content unescaped.
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(
        text.starts_with(&format!("workspace {id}\n--- src/f0.py")),
        "{text}"
    );
    assert!(text.contains("VALUE_9 = 9\nprint(VALUE_9)\n"));
    evidence("read_workspace_files: ten files", text.len());

    // Mixed: missing, already known, a line range, a byte range in a sandbox.
    let known = sha(f_content(1).as_bytes());
    let mixed = client
        .call(
            "read_workspace_files",
            json!({"workspaceId":id,"files":[{"path":f(0)},{"path":"src/missing.py"},
                {"path":f(1),"knownHash":known},{"path":"docs/long.md","startLine":10,"endLine":12},
                {"path":f(2),"offset":0,"length":4}]}),
        )
        .await;
    let items = mixed["files"].as_array().unwrap();
    assert_eq!(items[0]["status"], "ok");
    assert_eq!(
        (items[1]["status"].clone(), items[1]["error"].clone()),
        (json!("error"), json!("file_not_found"))
    );
    assert_eq!(items[2]["status"], "unchanged");
    assert!(items[2].get("content").is_none());
    assert_eq!(
        items[3]["content"],
        "line 10 of the long file\nline 11 of the long file\nline 12 of the long file\n"
    );
    assert_eq!(
        (
            items[3]["startLine"].clone(),
            items[3]["endLine"].clone(),
            items[3]["totalLines"].clone()
        ),
        (json!(10), json!(12), json!(50))
    );
    assert_eq!(items[4]["error"], "not_native");
    evidence("read_workspace_files: mixed", &mixed);

    // A budget: the long file is cut at a whole line, what follows is omitted, not dropped silently.
    let cut = client
        .call(
            "read_workspace_files",
            json!({"workspaceId":id,"maxBytes":1000,"files":[{"path":"docs/long.md"},{"path":f(0)}]}),
        )
        .await;
    let long = &cut["files"][0];
    assert_eq!(long["truncated"], true);
    assert_eq!(long["startLine"], 1);
    let end = long["endLine"].as_u64().unwrap();
    assert!((30..50).contains(&end), "{cut}");
    assert!(long["content"].as_str().unwrap().len() <= 1000);
    assert!(long["content"].as_str().unwrap().ends_with('\n'));
    assert_eq!(cut["files"][1]["status"], "omitted");
    assert_eq!(cut["omitted"], json!([f(0)]));
    assert_eq!(cut["truncated"], true);

    // Bounds: 21 files and a tiny budget are refused before the runner is asked.
    let many: Vec<Value> = (0..21).map(|n| json!({"path":f(n % 20)})).collect();
    let refused = raw(
        &client,
        "read_workspace_files",
        json!({"workspaceId":id,"files":many}),
    )
    .await;
    assert_eq!(refused["error"]["code"], -32602, "{refused}");
    let tiny = raw(
        &client,
        "read_workspace_files",
        json!({"workspaceId":id,"maxBytes":10,"files":[{"path":f(0)}]}),
    )
    .await;
    assert_eq!(tiny["error"]["code"], -32602, "{tiny}");
    assert_eq!(
        client
            .refused(
                "read_workspace_files",
                json!({"workspaceId":id,"files":[{"path":"../etc/passwd"}]})
            )
            .await,
        "invalid_path"
    );
}

#[tokio::test]
async fn o3_changes_are_checked_together_applied_in_order_and_reported() {
    let (server, http, repo, client, memory, id) = bulk_workspace().await;
    let hash = |n: usize| sha(f_content(n).as_bytes());
    let before = memory.files(&id);
    let apply = |arguments: Value| {
        let (client, id) = (client.clone(), id.clone());
        async move {
            let mut request = json!({"workspaceId":id});
            for (key, value) in arguments.as_object().unwrap() {
                request[key] = value.clone();
            }
            raw(&client, "apply_workspace_changes", request).await["result"].clone()
        }
    };

    // 1. One stale hash refuses everything: nothing changes, the reason and current hash come back.
    let stale = "0".repeat(64);
    let refused = apply(json!({"operations":[
        {"op":"create","path":"new/a.py","content":"A = 1\n"},
        {"op":"write","path":f(0),"content":"x\n","expectedHash":stale},
        {"op":"delete","path":f(1),"expectedHash":hash(1)}]}))
    .await;
    assert_eq!(refused["isError"], true);
    let body = &refused["structuredContent"];
    assert_eq!(body["status"], "refused", "{body}");
    assert_eq!(body["operations"][0]["status"], "valid");
    assert_eq!(body["operations"][1]["status"], "refused");
    assert_eq!(body["operations"][1]["error"], "conflict");
    assert_eq!(body["operations"][1]["currentHash"], hash(0));
    assert_eq!(memory.files(&id), before, "a refused request changed files");
    evidence("apply_workspace_changes: refused", body);

    // Content-anchored checks fail before anything is written, too.
    for (operation, code) in [
        (
            json!({"op":"edit","path":f(2),"edits":[{"oldText":"nowhere","newText":"x"}]}),
            "edit_not_found",
        ),
        (
            json!({"op":"patch","path":f(2),"patch":"@@ -1 +1 @@\n-VALUE_9 = 9\n+X\n"}),
            "patch_does_not_apply",
        ),
        (
            json!({"op":"create","path":f(3),"content":"x"}),
            "already_exists",
        ),
        (
            json!({"op":"write","path":"src/none.py","content":"x","expectedHash":stale}),
            "file_not_found",
        ),
    ] {
        let result = apply(
            json!({"operations":[{"op":"create","path":"new/b.py","content":"b"}, operation]}),
        )
        .await;
        assert_eq!(
            result["structuredContent"]["operations"][1]["error"], code,
            "{result}"
        );
        assert_eq!(memory.files(&id), before);
    }

    // 2. A dry run checks against the files now and changes nothing.
    let operations = json!([
        {"op":"create","path":"new/a.py","content":"A = 1\n"},
        {"op":"create","path":"new/empty.txt","content":""},
        {"op":"write","path":f(0),"content":"VALUE_0 = 100\n","expectedHash":hash(0)},
        {"op":"edit","path":f(1),"edits":[{"oldText":"= 1\n","newText":"= 11\n"}],"expectedHash":hash(1)},
        {"op":"patch","path":f(2),"patch":"--- a/src/f2.py\n+++ b/src/f2.py\n@@ -1,2 +1,2 @@\n-VALUE_2 = 2\n+VALUE_2 = 22\n print(VALUE_2)\n"},
        {"op":"delete","path":f(3),"expectedHash":hash(3)}]);
    let dry = apply(json!({"operations":operations,"dryRun":true})).await;
    assert_eq!(dry["isError"], false, "{dry}");
    assert_eq!(dry["structuredContent"]["status"], "validated");
    assert_eq!(dry["structuredContent"]["summary"]["created"], 2);
    assert_eq!(memory.files(&id), before, "a dry run changed files");
    let planned = dry["structuredContent"]["operations"].clone();

    // 3. Applied in order with one call; each result hash is the file's.
    let applied = apply(json!({"operations":operations,"idempotencyKey":"o3-apply-1"})).await;
    assert_eq!(applied["isError"], false, "{applied}");
    let body = applied["structuredContent"].clone();
    assert_eq!(body["status"], "applied");
    assert_eq!(body["atomic"], false);
    assert_eq!(
        body["summary"],
        json!({"created":2,"modified":3,"deleted":1,"moved":0,"applied":6,"failed":0,"unknown":0,"notApplied":0})
    );
    let after = memory.files(&id);
    assert_eq!(after["new/a.py"], b"A = 1\n");
    assert_eq!(after["new/empty.txt"], b"");
    assert_eq!(after[&f(0)], b"VALUE_0 = 100\n");
    assert_eq!(after[&f(1)], b"VALUE_1 = 11\nprint(VALUE_1)\n");
    assert_eq!(after[&f(2)], b"VALUE_2 = 22\nprint(VALUE_2)\n");
    assert!(!after.contains_key(&f(3)));
    for (index, path) in [(0, "new/a.py"), (1, "new/empty.txt")].into_iter().chain([
        (2, "src/f0.py"),
        (3, "src/f1.py"),
        (4, "src/f2.py"),
    ]) {
        assert_eq!(
            body["operations"][index]["hash"],
            sha(&after[path]),
            "{path}"
        );
        assert_eq!(
            body["operations"][index]["hash"], planned[index]["plannedHash"],
            "dry run predicted {path}"
        );
    }
    assert_eq!(body["operations"][2]["previousHash"], hash(0));
    assert_eq!(body["operations"][5]["hash"], Value::Null);
    evidence("apply_workspace_changes: applied", &body);

    // The audit keeps what a history view needs (request, paths, statuses, hashes, duration) for
    // the refused and the applied request, and never content, edits or patches. Dry runs: nothing.
    let events: Vec<(Value, i64)> = sqlx::query_as(
        "SELECT details,repository_id FROM fullrepo_audit_events
         WHERE action='workspace.files.apply' AND target=$1 ORDER BY id",
    )
    .bind(&id)
    .fetch_all(&server.state.pool)
    .await
    .unwrap();
    assert_eq!(events.len(), 6, "1 refused + 4 content refusals + 1 applied: {events:?}");
    let (first, _) = &events[0];
    assert_eq!(first["status"], "refused");
    assert_eq!(first["operations"][1]["error"], "conflict");
    let (event, repository) = &events[5];
    assert_eq!(event["requestId"], body["requestId"]);
    assert!(event["requestId"].as_str().unwrap().starts_with("wch_"));
    assert!(*repository > 0);
    assert_eq!(event["workspaceId"], id);
    assert_eq!(event["status"], "applied");
    assert_eq!(event["idempotent"], true);
    assert!(event["durationMs"].is_u64());
    assert_eq!(event["summary"], body["summary"]);
    assert_eq!(
        event["operations"][4],
        json!({"index":4,"op":"patch","path":"src/f2.py","status":"applied",
            "previousHash":body["operations"][4]["previousHash"],"hash":body["operations"][4]["hash"]})
    );
    let text = json!(events).to_string();
    for secret in ["A = 1", "VALUE_0 = 100", "= 11", "@@", "o3-apply-1"] {
        assert!(!text.contains(secret), "{secret} in the audit");
    }

    // 4. The same request again: the first answer, nothing changed again.
    let written = memory.changed.lock().unwrap().len();
    let again = apply(json!({"operations":operations,"idempotencyKey":"o3-apply-1"})).await;
    assert_eq!(again["structuredContent"]["replayed"], true);
    assert_eq!(again["structuredContent"]["operations"], body["operations"]);
    assert_eq!(memory.changed.lock().unwrap().len(), written);
    assert_eq!(memory.files(&id), after);
    // The key with other changes is refused; without a key the hashes still refuse a repeat.
    let reused = apply(json!({"operations":[{"op":"create","path":"x.txt","content":"x"}],"idempotencyKey":"o3-apply-1"})).await;
    assert_eq!(
        reused["structuredContent"]["error"],
        "idempotency_key_reused"
    );
    let blind = apply(json!({"operations":operations})).await;
    assert_eq!(blind["structuredContent"]["status"], "refused");
    assert_eq!(memory.files(&id), after);

    // 5. Contradictions and moves where the runner cannot move are refused as a whole.
    let conflicting = apply(json!({"operations":[
        {"op":"create","path":"c.txt","content":"1"},{"op":"create","path":"C.txt","content":"2"}]})).await;
    assert_eq!(
        conflicting["structuredContent"]["error"],
        "conflicting_operations"
    );
    let moved = apply(json!({"operations":[
        {"op":"move","path":"new/a.py","to":"new/b.py","expectedHash":sha(b"A = 1\n")}]}))
    .await;
    assert_eq!(
        moved["structuredContent"]["error"], "runner_unsupported",
        "{moved}"
    );
    assert!(
        moved["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Nothing was changed"),
        "{moved}"
    );
    assert_eq!(memory.files(&id), after);

    // 6. Someone else's workspace stays invisible, even with full repository rights.
    let (_, stranger) = blocking({
        let (http, repo) = (http.clone(), repo.clone());
        move || member(&http, &repo)
    })
    .await;
    assert_eq!(
        stranger
            .refused(
                "read_workspace_files",
                json!({"workspaceId":id,"files":[{"path":f(0)}]})
            )
            .await,
        "workspace_not_found"
    );
    assert_eq!(
        stranger
            .refused(
                "apply_workspace_changes",
                json!({"workspaceId":id,"operations":[{"op":"create","path":"evil.txt","content":"x"}]})
            )
            .await,
        "workspace_not_found"
    );
    assert_eq!(memory.files(&id), after);

    // 7. The single-file tools agree with the bulk ones.
    let single = client
        .call(
            "read_workspace_file",
            json!({"workspaceId":id,"path":"new/a.py"}),
        )
        .await;
    assert_eq!(single["hash"], body["operations"][0]["hash"]);
    let edited = client
        .call(
            "edit_workspace_file",
            json!({"workspaceId":id,"path":"new/a.py","expectedHash":body["operations"][0]["hash"],
                "edits":[{"oldText":"A = 1","newText":"A = 2"}]}),
        )
        .await;
    let known = client
        .call(
            "read_workspace_files",
            json!({"workspaceId":id,"files":[{"path":"new/a.py","knownHash":edited["hash"]}]}),
        )
        .await;
    assert_eq!(known["files"][0]["status"], "unchanged");
}

#[tokio::test]
async fn o3_a_concurrent_change_stops_the_request_and_is_never_overwritten() {
    let (_server, _http, _repo, client, memory, id) = bulk_workspace().await;
    let hash = |n: usize| sha(f_content(n).as_bytes());

    // Right after f1 is written, someone else edits f3: f3's write is refused, f5's never sent.
    *memory.hook.lock().unwrap() = Some((f(1), Hook::Change(f(3), b"user edit\n".to_vec())));
    let partial = raw(
        &client,
        "apply_workspace_changes",
        json!({"workspaceId":id,"operations":[
            {"op":"write","path":f(1),"content":"one\n","expectedHash":hash(1)},
            {"op":"write","path":f(3),"content":"three\n","expectedHash":hash(3)},
            {"op":"write","path":f(5),"content":"five\n","expectedHash":hash(5)}]}),
    )
    .await;
    let result = &partial["result"];
    assert_eq!(result["isError"], true);
    let body = &result["structuredContent"];
    assert_eq!(body["status"], "partial", "{body}");
    let statuses: Vec<&str> = body["operations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|operation| operation["status"].as_str().unwrap())
        .collect();
    assert_eq!(statuses, ["applied", "failed", "not_applied"]);
    assert_eq!(body["operations"][1]["error"], "conflict");
    let files = memory.files(&id);
    assert_eq!(files[&f(1)], b"one\n");
    assert_eq!(
        files[&f(3)],
        b"user edit\n",
        "the user's change was overwritten"
    );
    assert_eq!(files[&f(5)], f_content(5).as_bytes());
    evidence("apply_workspace_changes: concurrent change", body);

    // The runner makes a change but its answer never comes: checked by reading, never sent again.
    *memory.hook.lock().unwrap() = Some((f(6), Hook::Silent));
    let started = std::time::Instant::now();
    let request = json!({"workspaceId":id,"idempotencyKey":"o3-silent","operations":[
        {"op":"write","path":f(5),"content":"five\n","expectedHash":hash(5)},
        {"op":"write","path":f(6),"content":"six\n","expectedHash":hash(6)},
        {"op":"write","path":f(7),"content":"seven\n","expectedHash":hash(7)}]});
    let silent = raw(&client, "apply_workspace_changes", request.clone()).await;
    let elapsed = started.elapsed();
    let body = silent["result"]["structuredContent"].clone();
    assert_eq!(body["status"], "partial", "{silent}");
    let second = &body["operations"][1];
    assert_eq!(
        (
            second["status"].clone(),
            second["error"].clone(),
            second["verified"].clone()
        ),
        (json!("applied"), json!("runner_timeout"), json!(true))
    );
    assert_eq!(body["operations"][2]["status"], "not_applied");
    assert!(
        elapsed < Duration::from_secs(30),
        "the answer must come within the MCP call time: {elapsed:?}"
    );
    *memory.hook.lock().unwrap() = None;
    let replayed = raw(&client, "apply_workspace_changes", request).await;
    assert_eq!(replayed["result"]["structuredContent"]["replayed"], true);
    let writes = memory.changed.lock().unwrap().clone();
    assert_eq!(
        writes.iter().filter(|path| **path == f(6)).count(),
        1,
        "{writes:?}"
    );
    assert_eq!(memory.files(&id)[&f(7)], f_content(7).as_bytes());
    evidence("apply_workspace_changes: unanswered write", &body);

    // Unanswered and not (yet) made: the runner may still finish it, so it is unknown, not
    // "not applied", and nothing is sent again.
    *memory.hook.lock().unwrap() = Some((f(8), Hook::Stall));
    let stalled = raw(
        &client,
        "apply_workspace_changes",
        json!({"workspaceId":id,"operations":[
            {"op":"write","path":f(8),"content":"eight
","expectedHash":hash(8)},
            {"op":"write","path":f(9),"content":"nine
","expectedHash":hash(9)}]}),
    )
    .await;
    let body = &stalled["result"]["structuredContent"];
    assert_eq!(stalled["result"]["isError"], true);
    assert_eq!(body["status"], "unknown", "{stalled}");
    assert_eq!(body["operations"][0]["status"], "unknown");
    assert_eq!(body["operations"][0]["verified"], false);
    assert!(body["operations"][0]["message"].as_str().unwrap().contains("may still finish"));
    assert_eq!(body["operations"][1]["status"], "not_applied");
    assert_eq!(memory.files(&id)[&f(8)], f_content(8).as_bytes());
    assert!(!memory.changed.lock().unwrap().contains(&f(8)));
    evidence("apply_workspace_changes: unanswered, not made", body);
}
