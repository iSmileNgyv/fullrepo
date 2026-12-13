//! The in-process native agent harness shared by the S3.1 native tests and the S5 handoff tests:
//! a device enrolled with `fr agent setup` semantics, its agent running in this process, and an MCP
//! client. Test binaries using it need `harness = false` (the agent re-executes the test binary as
//! its command supervisor).
#![allow(dead_code)]

use crate::common::{granted_user, Http, Repo, Server, User};
use fullrepo_runner::{
    agent::{self, Exit},
    identity::{self, Project},
};
use serde_json::{json, Value};
use std::{future::Future, path::PathBuf, time::Duration};
use tokio_util::sync::CancellationToken;

pub const KEY: &str = "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=";

pub async fn start(native: bool) -> (Server, Http) {
    let server = Server::start_config(|config| {
        config.fullrepo.runners.enabled = true;
        config.fullrepo.runners.signing_key = KEY.into();
        config.fullrepo.runners.native_enabled = native;
        config.fullrepo.mcp.calls_per_minute = 10_000;
        config.fullrepo.runners.max_executions_per_minute = 1000;
    })
    .await;
    fullrepo_server::runners::prepare(&server.state.pool)
        .await
        .unwrap();
    let http = Http::new(&server);
    (server, http)
}

pub async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(work).await {
        Ok(value) => value,
        Err(error) => std::panic::resume_unwind(error.into_panic()),
    }
}

#[derive(Clone)]
pub struct Mcp {
    pub http: Http,
    pub token: String,
    pub repo: String,
}

impl Mcp {
    pub fn result(&self, name: &str, mut arguments: Value) -> Value {
        if arguments.get("repo").is_none() {
            arguments["repo"] = json!(self.repo);
        }
        self.http
            .req("POST", "/mcp")
            .bearer(&self.token)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}}))
            .send()
            .ok()
    }

    pub async fn call(&self, name: &'static str, arguments: Value) -> Value {
        let client = self.clone();
        let answer = blocking(move || client.result(name, arguments)).await;
        assert_eq!(answer["result"]["isError"], false, "{name}: {answer}");
        answer["result"]["structuredContent"].clone()
    }

    /// A browser tool: its text as JSON and the picture, if any. Browser results carry no
    /// structuredContent (S4.0: ChatGPT then shows the model only that).
    pub async fn browser(
        &self,
        name: &'static str,
        arguments: Value,
    ) -> (Value, Option<(String, Vec<u8>)>) {
        let client = self.clone();
        let answer = blocking(move || client.result(name, arguments)).await;
        let result = &answer["result"];
        assert_eq!(result["isError"], false, "{name}: {answer}");
        assert!(
            result.get("structuredContent").is_none(),
            "{name}: {answer}"
        );
        let content = result["content"].as_array().unwrap();
        assert_eq!(content[0]["type"], "text");
        let text: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
        let image = content.get(1).map(|image| {
            assert_eq!(image["type"], "image");
            use base64::Engine;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(image["data"].as_str().unwrap())
                .unwrap();
            (image["mimeType"].as_str().unwrap().to_owned(), bytes)
        });
        (text, image)
    }

    pub async fn refused(&self, name: &'static str, arguments: Value) -> String {
        let client = self.clone();
        let answer = blocking(move || client.result(name, arguments)).await;
        assert_eq!(answer["result"]["isError"], true, "{name}: {answer}");
        answer["result"]["structuredContent"]["error"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    pub async fn start(&self, session: &str, arguments: Value) -> String {
        let mut request = json!({"workspaceId":session,"timeoutSeconds":120});
        for (key, value) in arguments.as_object().unwrap() {
            request[key] = value.clone();
        }
        self.call("start_execution", request).await["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    pub async fn wait(&self, execution: &str) -> Value {
        for _ in 0..30 {
            let state = self
                .call(
                    "get_execution",
                    json!({"executionId":execution,"waitSeconds":5}),
                )
                .await;
            if state["status"] != "running" {
                return state;
            }
        }
        panic!("{execution} did not end");
    }

    pub async fn run(&self, session: &str, command: &str) -> Value {
        let id = self.start(session, json!({"command":command})).await;
        self.wait(&id).await
    }

    pub async fn open(&self, device: &str, project: &str) -> String {
        let created = self
            .call(
                "create_workspace",
                json!({"runnerId":device,"project":project}),
            )
            .await;
        let id = created["id"].as_str().unwrap().to_owned();
        for _ in 0..50 {
            let state = self.call("get_workspace", json!({"workspaceId":id})).await;
            if state["status"] == "ready" {
                return id;
            }
            assert_eq!(state["status"], "creating", "{state}");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        panic!("session {id} not ready");
    }
}

pub fn ai_token(http: &Http, user: &User) -> String {
    http.req("POST", "/api/auth/tokens")
        .auth(&user.jwt())
        .json(&json!({"tokenName":"ai token","kind":"ai"}))
        .send()
        .ok()["rawToken"]
        .as_str()
        .unwrap()
        .to_owned()
}

pub fn owner(http: &Http, repo: &Repo) -> Mcp {
    Mcp {
        http: http.clone(),
        token: ai_token(http, &repo.owner),
        repo: repo.key.clone(),
    }
}

/// A member with push permission and an AI token for the repository.
pub fn member(http: &Http, repo: &Repo) -> (User, Mcp) {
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

/// The agent's thread and the switch that crashes it.
type AgentTask = (
    std::thread::JoinHandle<Option<anyhow::Result<Exit>>>,
    tokio::sync::oneshot::Sender<()>,
);

/// A device set up with `fr agent setup` semantics, its agent running in this process.
pub struct Device {
    pub id: String,
    pub state: PathBuf,
    pub projects: tempfile::TempDir,
    pub _home: tempfile::TempDir,
    pub stop: CancellationToken,
    /// The agent in a runtime of its own, so that a crash ends every task it started.
    pub task: Option<AgentTask>,
}

impl Device {
    pub async fn setup(http: &Http, user: &User, repositories: &[&str]) -> Self {
        let home = tempfile::tempdir().unwrap();
        let state = home.path().join("agent");
        let (http, user) = (http.clone(), user.clone());
        let repositories: Vec<String> = repositories.iter().map(|key| key.to_string()).collect();
        let path = state.clone();
        let config = blocking(move || {
            let token = http
                .req("POST", "/api/runners/enrollments")
                .auth(&user.jwt())
                .json(&json!({"name":"laptop","repositories":repositories}))
                .send()
                .expect(201)
                .json()["enrollToken"]
                .as_str()
                .unwrap()
                .to_owned();
            identity::enroll(
                &path,
                http.base().parse().unwrap(),
                &token,
                identity::Policy::default(),
                identity::NATIVE,
            )
            .unwrap()
        })
        .await;
        Self {
            id: config.runner_id,
            state,
            projects: tempfile::tempdir().unwrap(),
            _home: home,
            stop: CancellationToken::new(),
            task: None,
        }
    }

    /// `fr agent share`: a directory with a few files.
    pub fn share(
        &self,
        name: &str,
        repository: &str,
        exec: bool,
        pty: bool,
        write: bool,
    ) -> PathBuf {
        let path = self.projects.path().join(name);
        std::fs::create_dir_all(path.join("src")).unwrap();
        std::fs::write(path.join("README.md"), "# app\nnative test project\n").unwrap();
        std::fs::write(path.join("src/main.py"), "print('hello')\nVALUE = 1\n").unwrap();
        let path = std::fs::canonicalize(path).unwrap();
        let (mut config, _) = identity::load(&self.state).unwrap();
        config.projects.insert(
            name.into(),
            Project {
                path: path.clone(),
                repository: repository.into(),
                write,
                exec,
                pty,
                browser: false,
                browser_origins: Vec::new(),
            },
        );
        identity::save(&config).unwrap();
        path
    }

    /// `fr agent share --allow-exec --allow-browser`: the S4 acceptance web app.
    pub fn share_web_app(&self, name: &str, repository: &str, browser: bool) -> PathBuf {
        let path = self.projects.path().join(name);
        let app = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../deploy/s4-acceptance/demo-app");
        std::fs::create_dir_all(&path).unwrap();
        for file in ["index.html", "styles.css", "app.js"] {
            std::fs::copy(app.join(file), path.join(file)).unwrap();
        }
        let path = std::fs::canonicalize(path).unwrap();
        let (mut config, _) = identity::load(&self.state).unwrap();
        config.projects.insert(
            name.into(),
            Project {
                path: path.clone(),
                repository: repository.into(),
                write: true,
                exec: true,
                pty: false,
                browser,
                browser_origins: Vec::new(),
            },
        );
        identity::save(&config).unwrap();
        path
    }

    pub fn unshare(&self, name: &str) {
        let (mut config, _) = identity::load(&self.state).unwrap();
        config.projects.remove(name);
        identity::save(&config).unwrap();
    }

    pub fn start(&mut self) {
        let (config, key) = identity::load(&self.state).unwrap();
        self.stop = CancellationToken::new();
        let stop = self.stop.clone();
        let (crash, crashed) = tokio::sync::oneshot::channel::<()>();
        let thread = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();
            let exit = runtime.block_on(async move {
                tokio::select! {
                    exit = agent::run(config, key, stop) => Some(exit),
                    _ = crashed => None,
                }
            });
            // Every task of the agent ends here, as with its process.
            runtime.shutdown_background();
            exit
        });
        self.task = Some((thread, crash));
    }

    /// Like a crash or a lost connection: the agent disappears without stopping anything.
    pub async fn crash(&mut self) {
        if let Some((thread, crash)) = self.task.take() {
            let _ = crash.send(());
            blocking(move || thread.join()).await.unwrap();
        }
    }

    /// `fr agent stop`, or the end the agent chose itself (revocation).
    pub async fn stop(&mut self) -> Exit {
        self.stop.cancel();
        self.exit().await
    }

    pub async fn exit(&mut self) -> Exit {
        let (thread, _crash) = self.task.take().unwrap();
        blocking(move || thread.join())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
    }

    pub fn runs(&self) -> PathBuf {
        self.state.join("runs")
    }
}

pub async fn online(client: &Mcp, device: &str) -> Value {
    for _ in 0..100 {
        let list = client.call("list_runners", json!({})).await;
        if let Some(found) = list["runners"]
            .as_array()
            .unwrap()
            .iter()
            .find(|runner| runner["id"] == device && runner["status"] == "online")
        {
            return found.clone();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("device {device} not online");
}

pub async fn eventually<F, Fut>(what: &str, seconds: u64, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    for _ in 0..seconds * 5 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("{what}: not within {seconds} s");
}

pub fn logs_text(client_logs: &Value) -> String {
    client_logs["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["text"].as_str().unwrap())
        .collect()
}

pub async fn all_logs(client: &Mcp, execution: &str) -> String {
    let mut text = String::new();
    let mut after = 0;
    loop {
        let page = client
            .call(
                "get_execution_logs",
                json!({"executionId":execution,"after":after,"limit":20}),
            )
            .await;
        text.push_str(&logs_text(&page));
        match page["nextAfter"].as_i64() {
            Some(next) if next != after && !page["entries"].as_array().unwrap().is_empty() => {
                after = next
            }
            _ => return text,
        }
    }
}

pub fn evidence(name: &str, value: impl std::fmt::Display) {
    println!("[evidence] {name}: {value}");
}
