//! S3.1 native agent (docs/NATIVE-AGENT.md), through MCP, with the real agent code in this process
//! and real commands on this machine. No container engine is used.
//!
//! Its own harness (`harness = false`): the agent starts each command under a supervisor that
//! re-executes the running binary, which is this test binary. Run:
//! `cargo test -p fullrepo-server --test native [-- <name filter>]`.
mod common;

use common::{granted_user, Http, Repo, Server, User};
use fullrepo_runner::{
    agent::{self, Exit},
    identity::{self, Project},
    native::{self, SUPERVISE_ARG},
};
use serde_json::{json, Value};
use std::{future::Future, path::PathBuf, pin::Pin, time::Duration};
use tokio_util::sync::CancellationToken;

const KEY: &str = "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=";

type Test = fn() -> Pin<Box<dyn Future<Output = ()>>>;

macro_rules! tests {
    ($($name:ident),* $(,)?) => {
        [$((stringify!($name), (|| Box::pin($name()) as Pin<Box<dyn Future<Output = ()>>>) as Test)),*]
    };
}

fn main() {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() == Some(std::ffi::OsStr::new(SUPERVISE_ARG)) {
        let dir = PathBuf::from(args.next().expect("run directory"));
        std::process::exit(native::supervise(&dir));
    }
    let filter: Vec<String> = std::env::args()
        .skip(1)
        .filter(|arg| !arg.starts_with('-'))
        .collect();
    let all = tests![
        native_sessions_are_off_unless_the_server_enables_them,
        a_device_shares_projects_and_runs_native_commands,
        long_commands_stream_output_and_terminals_take_input,
        large_responses_are_processed_and_read_on_the_device,
        restarts_and_disconnections_recover_or_report_commands,
        duplicates_strangers_and_unshared_capabilities_are_refused,
        the_device_owner_ends_sessions_and_unshares_projects,
    ];
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(8)
        .enable_all()
        .build()
        .unwrap();
    let mut failed = Vec::new();
    for (name, test) in all {
        if !filter.is_empty() && !filter.iter().any(|wanted| name.contains(wanted.as_str())) {
            continue;
        }
        let started = std::time::Instant::now();
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| runtime.block_on(test())));
        match result {
            Ok(()) => println!(
                "test {name} ... ok ({:.1} s)",
                started.elapsed().as_secs_f64()
            ),
            Err(_) => {
                println!("test {name} ... FAILED");
                failed.push(name);
            }
        }
    }
    if failed.is_empty() {
        println!("\ntest result: ok");
    } else {
        println!("\ntest result: FAILED {failed:?}");
        std::process::exit(1);
    }
}

// ------------------------------------------------------------------ helpers

async fn start(native: bool) -> (Server, Http) {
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

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(work).await {
        Ok(value) => value,
        Err(error) => std::panic::resume_unwind(error.into_panic()),
    }
}

#[derive(Clone)]
struct Mcp {
    http: Http,
    token: String,
    repo: String,
}

impl Mcp {
    fn result(&self, name: &str, mut arguments: Value) -> Value {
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

    async fn start(&self, session: &str, arguments: Value) -> String {
        let mut request = json!({"workspaceId":session,"timeoutSeconds":120});
        for (key, value) in arguments.as_object().unwrap() {
            request[key] = value.clone();
        }
        self.call("start_execution", request).await["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn wait(&self, execution: &str) -> Value {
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

    async fn run(&self, session: &str, command: &str) -> Value {
        let id = self.start(session, json!({"command":command})).await;
        self.wait(&id).await
    }

    async fn open(&self, device: &str, project: &str) -> String {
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

fn ai_token(http: &Http, user: &User) -> String {
    http.req("POST", "/api/auth/tokens")
        .auth(&user.jwt())
        .json(&json!({"tokenName":"ai token","kind":"ai"}))
        .send()
        .ok()["rawToken"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn owner(http: &Http, repo: &Repo) -> Mcp {
    Mcp {
        http: http.clone(),
        token: ai_token(http, &repo.owner),
        repo: repo.key.clone(),
    }
}

/// A member with push permission and an AI token for the repository.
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

/// A device set up with `fr agent setup` semantics, its agent running in this process.
struct Device {
    id: String,
    state: PathBuf,
    projects: tempfile::TempDir,
    _home: tempfile::TempDir,
    stop: CancellationToken,
    /// The agent in a runtime of its own, so that a crash ends every task it started.
    task: Option<(
        std::thread::JoinHandle<Option<anyhow::Result<Exit>>>,
        tokio::sync::oneshot::Sender<()>,
    )>,
}

impl Device {
    async fn setup(http: &Http, user: &User, repositories: &[&str]) -> Self {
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
    fn share(&self, name: &str, repository: &str, exec: bool, pty: bool, write: bool) -> PathBuf {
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
            },
        );
        identity::save(&config).unwrap();
        path
    }

    fn unshare(&self, name: &str) {
        let (mut config, _) = identity::load(&self.state).unwrap();
        config.projects.remove(name);
        identity::save(&config).unwrap();
    }

    fn start(&mut self) {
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
    async fn crash(&mut self) {
        if let Some((thread, crash)) = self.task.take() {
            let _ = crash.send(());
            blocking(move || thread.join()).await.unwrap();
        }
    }

    /// `fr agent stop`, or the end the agent chose itself (revocation).
    async fn stop(&mut self) -> Exit {
        self.stop.cancel();
        self.exit().await
    }

    async fn exit(&mut self) -> Exit {
        let (thread, _crash) = self.task.take().unwrap();
        blocking(move || thread.join())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
    }

    fn runs(&self) -> PathBuf {
        self.state.join("runs")
    }
}

async fn online(client: &Mcp, device: &str) -> Value {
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

async fn eventually<F, Fut>(what: &str, seconds: u64, mut check: F)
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

fn logs_text(client_logs: &Value) -> String {
    client_logs["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["text"].as_str().unwrap())
        .collect()
}

async fn all_logs(client: &Mcp, execution: &str) -> String {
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

fn evidence(name: &str, value: impl std::fmt::Display) {
    println!("[evidence] {name}: {value}");
}

// ------------------------------------------------------------------ tests

async fn native_sessions_are_off_unless_the_server_enables_them() {
    let (_server, http) = start(false).await;
    let repo = http.new_repo();
    let client = owner(&http, &repo);
    let mut device = Device::setup(&http, &repo.owner, &[&repo.key]).await;
    device.share("app", &repo.key, true, false, true);
    device.start();
    let listed = online(&client, &device.id).await;
    // Discovery works; using the device needs the server's explicit switch.
    assert_eq!(listed["kind"], "native");
    assert_eq!(listed["projects"][0]["name"], "app");
    assert_eq!(listed["projects"][0]["exec"], true);
    assert_eq!(
        client
            .refused(
                "create_workspace",
                json!({"runnerId":device.id,"project":"app"})
            )
            .await,
        "native_disabled"
    );
    assert_eq!(device.stop().await, Exit::Stopped);
}

async fn a_device_shares_projects_and_runs_native_commands() {
    let (_server, http) = start(true).await;
    let repo = http.new_repo();
    let client = owner(&http, &repo);
    let mut device = Device::setup(&http, &repo.owner, &[&repo.key]).await;
    let path = device.share("app", &repo.key, true, false, true);
    device.start();
    let listed = online(&client, &device.id).await;
    evidence("device", &listed);
    assert_eq!(listed["kind"], "native");
    assert_eq!(listed["projects"].as_array().unwrap().len(), 1);
    let session = client.open(&device.id, "app").await;
    let view = client
        .call("get_workspace", json!({"workspaceId":session}))
        .await;
    assert_eq!(view["backend"], "native");
    assert_eq!(view["project"], "app");
    // Files: the project directory itself.
    let file = client
        .call(
            "read_workspace_file",
            json!({"workspaceId":session,"path":"src/main.py"}),
        )
        .await;
    assert!(file["content"].as_str().unwrap().contains("VALUE = 1"));
    let found = client
        .call(
            "search_workspace",
            json!({"workspaceId":session,"query":"VALUE"}),
        )
        .await;
    assert_eq!(found["matches"][0]["path"], "src/main.py");
    let edited = client
        .call(
            "edit_workspace_file",
            json!({"workspaceId":session,"path":"src/main.py","expectedHash":file["hash"],
                "edits":[{"oldText":"VALUE = 1","newText":"VALUE = 2"}]}),
        )
        .await;
    assert_eq!(edited["edits"], 1);
    assert_eq!(
        std::fs::read_to_string(path.join("src/main.py")).unwrap(),
        "print('hello')\nVALUE = 2\n"
    );
    // A stale hash is a conflict, not an overwrite.
    assert_eq!(
        client
            .refused(
                "edit_workspace_file",
                json!({"workspaceId":session,"path":"src/main.py","expectedHash":file["hash"],
                    "edits":[{"oldText":"VALUE = 2","newText":"VALUE = 3"}]}),
            )
            .await,
        "conflict"
    );
    std::os::unix::fs::symlink("/etc/hosts", path.join("hosts")).unwrap();
    assert_eq!(
        client
            .refused(
                "read_workspace_file",
                json!({"workspaceId":session,"path":"hosts"})
            )
            .await,
        "symlink_refused"
    );
    // Commands: the device's own shell and tools, in the project directory, no container engine.
    std::env::set_var("FULLREPO_TEST_AGENT_SECRET", "agent-only");
    let done = client
        .run(
            &session,
            "pwd; echo out; echo err >&2; echo secret=${FULLREPO_TEST_AGENT_SECRET:-absent}; \
             echo session=$FULLREPO_SESSION; python3 src/main.py; exit 3",
        )
        .await;
    evidence("native execution", &done);
    assert_eq!(done["status"], "completed");
    assert_eq!(done["exitCode"], 3);
    let text = all_logs(&client, done["id"].as_str().unwrap()).await;
    assert!(text.contains(&format!("{}\n", path.display())), "{text}");
    assert!(text.contains("out\n") && text.contains("err\n") && text.contains("hello\n"));
    // The agent's own environment is not passed on, apart from a few basics such as PATH.
    assert!(text.contains("secret=absent"), "{text}");
    assert!(text.contains(&format!("session={session}")), "{text}");
    let docker = client
        .run(
            &session,
            "ls -l /var/run/docker.sock 2>&1 | head -1; echo native-without-docker",
        )
        .await;
    assert_eq!(docker["status"], "completed");
    let cwd = client
        .call(
            "start_execution",
            json!({"workspaceId":session,"command":"pwd","workingDirectory":"src"}),
        )
        .await;
    let cwd = client.wait(cwd["id"].as_str().unwrap()).await;
    assert!(cwd["logTail"].as_str().unwrap().ends_with("/src\n"));
    // The changes are the edit, against the commit the session started from.
    let changes = client
        .call("get_workspace_changes", json!({"workspaceId":session}))
        .await;
    evidence("changes", &changes["counts"]);
    assert!(changes["changes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|change| change["path"] == "src/main.py"));
    // Ending the session keeps the files.
    let ended = client
        .call("destroy_workspace", json!({"workspaceId":session}))
        .await;
    assert_eq!(ended["status"], "destroyed");
    assert!(path.join("src/main.py").exists() && path.join("README.md").exists());
    assert_eq!(device.stop().await, Exit::Stopped);
}

async fn long_commands_stream_output_and_terminals_take_input() {
    let (_server, http) = start(true).await;
    let repo = http.new_repo();
    let client = owner(&http, &repo);
    let mut device = Device::setup(&http, &repo.owner, &[&repo.key]).await;
    device.share("app", &repo.key, true, true, true);
    device.start();
    online(&client, &device.id).await;
    let session = client.open(&device.id, "app").await;
    // Output arrives while the command runs, read with a cursor.
    let id = client
        .start(
            &session,
            json!({"command":"for i in 1 2 3 4 5 6; do echo line$i; sleep 1; done"}),
        )
        .await;
    let mut after = 0;
    let mut seen = String::new();
    let mut batches_while_running = 0;
    loop {
        let page = client
            .call(
                "get_execution_logs",
                json!({"executionId":id,"after":after,"limit":20}),
            )
            .await;
        let text = logs_text(&page);
        if !text.is_empty() && page["status"] == "running" {
            batches_while_running += 1;
        }
        seen.push_str(&text);
        if let Some(next) = page["nextAfter"].as_i64() {
            after = next;
        }
        if page["status"] != "running" && page["nextAfter"].is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(700)).await;
    }
    evidence("incremental batches while running", batches_while_running);
    assert!(batches_while_running >= 2, "{batches_while_running}");
    assert_eq!(
        seen,
        (1..=6).map(|i| format!("line{i}\n")).collect::<String>()
    );
    // A terminal: input is typed, interrupt is Ctrl-C.
    let terminal = client
        .start(
            &session,
            json!({"command":"printf 'name? '; read name; echo \"hello $name\"; sleep 300","pty":true,
                "timeoutSeconds":600}),
        )
        .await;
    eventually("prompt", 10, || async {
        client
            .call("get_execution", json!({"executionId":terminal}))
            .await["logTail"]
            .as_str()
            .unwrap()
            .contains("name?")
    })
    .await;
    client
        .call(
            "send_execution_input",
            json!({"executionId":terminal,"data":"world\n"}),
        )
        .await;
    eventually("echo", 10, || async {
        client
            .call("get_execution", json!({"executionId":terminal}))
            .await["logTail"]
            .as_str()
            .unwrap()
            .contains("hello world")
    })
    .await;
    client
        .call(
            "send_execution_input",
            json!({"executionId":terminal,"signal":"interrupt"}),
        )
        .await;
    let ended = client.wait(&terminal).await;
    evidence("terminal after interrupt", &ended);
    assert_eq!(ended["status"], "completed");
    assert_ne!(ended["exitCode"], 0);
    assert_eq!(ended["pty"], true);
    // Not a terminal: no input; a signal still reaches it.
    let plain = client
        .start(
            &session,
            json!({"command":"sleep 300","timeoutSeconds":600}),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        client
            .refused(
                "send_execution_input",
                json!({"executionId":plain,"data":"x\n"}),
            )
            .await,
        "no_terminal"
    );
    client
        .call(
            "send_execution_input",
            json!({"executionId":plain,"signal":"interrupt"}),
        )
        .await;
    let ended = client.wait(&plain).await;
    assert_eq!(ended["exitCode"], 130, "{ended}");
    // The time limit is enforced on the device.
    let slow = client
        .start(&session, json!({"command":"sleep 30","timeoutSeconds":2}))
        .await;
    let slow = client.wait(&slow).await;
    assert_eq!(slow["status"], "timed_out");
    // A sandbox-only limit does not apply: a native command may run up to a day.
    let long = client
        .start(&session, json!({"command":"true","timeoutSeconds":86400}))
        .await;
    assert_eq!(client.wait(&long).await["status"], "completed");
    assert_eq!(device.stop().await, Exit::Stopped);
}

async fn large_responses_are_processed_and_read_on_the_device() {
    let (server, http) = start(true).await;
    let repo = http.new_repo();
    let client = owner(&http, &repo);
    let mut device = Device::setup(&http, &repo.owner, &[&repo.key]).await;
    let path = device.share("app", &repo.key, true, false, true);
    device.start();
    online(&client, &device.id).await;
    let serving = client.open(&device.id, "app").await;
    let working = client.open(&device.id, "app").await;
    // A local HTTP service answering with 50 MB of JSON.
    std::fs::create_dir_all(path.join("served")).unwrap();
    let items: Vec<String> = (0..400_000)
        .map(|n| {
            format!(
                "{{\"id\":{n},\"name\":\"item-{n:08}\",\"payload\":\"{}\"}}",
                "x".repeat(96)
            )
        })
        .collect();
    let body = format!("{{\"items\":[{}]}}", items.join(","));
    assert!(body.len() > 50_000_000, "{}", body.len());
    std::fs::write(path.join("served/big.json"), &body).unwrap();
    let port = {
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        socket.local_addr().unwrap().port()
    };
    let service = client
        .start(
            &serving,
            json!({"command":format!("exec python3 -m http.server {port} --bind 127.0.0.1 --directory served"),
                "timeoutSeconds":600}),
        )
        .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let script = format!(
        "python3 - <<'EOF'\n\
import json, urllib.request\n\
data = urllib.request.urlopen('http://127.0.0.1:{port}/big.json').read()\n\
open('response.json', 'wb').write(data)\n\
items = json.loads(data)['items']\n\
print('bytes', len(data), 'items', len(items), 'last', items[-1]['name'])\n\
EOF"
    );
    let processed = client.run(&working, &script).await;
    evidence("processed locally", &processed);
    assert_eq!(processed["status"], "completed", "{processed}");
    let text = processed["logTail"].as_str().unwrap();
    assert!(
        text.contains(&format!(
            "bytes {} items 400000 last item-00399999",
            body.len()
        )),
        "{text}"
    );
    // What crossed the network is the answer, not the response.
    assert!(processed["logBytes"].as_i64().unwrap() < 200);
    // The saved response is read in parts where it is.
    let first = client
        .call(
            "read_workspace_file_range",
            json!({"workspaceId":working,"path":"response.json","length":131072,"wholeHash":true}),
        )
        .await;
    assert_eq!(first["size"], body.len(), "{first}");
    assert_eq!(first["length"], 131_072);
    assert_eq!(first["eof"], false);
    assert_eq!(
        first["sha256"],
        fullrepo_runner::protocol::sha256_hex(body.as_bytes())
    );
    assert!(first["text"]
        .as_str()
        .unwrap()
        .starts_with("{\"items\":[{\"id\":0,"));
    let last = client
        .call(
            "read_workspace_file_range",
            json!({"workspaceId":working,"path":"response.json","offset":body.len() - 100,"length":1000}),
        )
        .await;
    assert_eq!(last["eof"], true);
    assert_eq!(last["text"].as_str().unwrap(), &body[body.len() - 100..]);
    // Output beyond the log limit stays on the device, readable by range.
    let printed = client
        .start(
            &working,
            json!({"command":"head -c 3000000 response.json","maxOutputBytes":65536}),
        )
        .await;
    let printed = client.wait(&printed).await;
    assert_eq!(printed["status"], "completed");
    assert_eq!(printed["logTruncated"], true);
    assert!(printed["logBytes"].as_i64().unwrap() <= 65536);
    assert_eq!(printed["outputOnDevice"]["stdoutBytes"], 3_000_000);
    let part = client
        .call(
            "read_execution_output",
            json!({"executionId":printed["id"],"offset":2_900_000,"length":131072}),
        )
        .await;
    evidence(
        "output range",
        json!({"offset":part["offset"],"length":part["length"],"size":part["size"],"complete":part["complete"]}),
    );
    assert_eq!(part["size"], 3_000_000);
    assert_eq!(part["length"], 100_000);
    assert_eq!(part["eof"], true);
    assert_eq!(part["text"].as_str().unwrap(), &body[2_900_000..3_000_000]);
    let stored: i64 = sqlx::query_scalar(
        "SELECT coalesce(sum(length(text)),0) FROM fullrepo_execution_logs WHERE execution_id=$1",
    )
    .bind(printed["id"].as_str().unwrap())
    .fetch_one(&server.state.pool)
    .await
    .unwrap();
    evidence("log bytes stored on the server for 3 MB of output", stored);
    assert!(stored <= 65536);
    client
        .call("cancel_execution", json!({"executionId":service}))
        .await;
    assert_eq!(client.wait(&service).await["status"], "cancelled");
    assert_eq!(device.stop().await, Exit::Stopped);
}

async fn restarts_and_disconnections_recover_or_report_commands() {
    let (server, http) = start(true).await;
    let repo = http.new_repo();
    let client = owner(&http, &repo);
    let mut device = Device::setup(&http, &repo.owner, &[&repo.key]).await;
    let path = device.share("app", &repo.key, true, true, true);
    device.start();
    online(&client, &device.id).await;
    let session = client.open(&device.id, "app").await;

    // The agent disappears (crash, lost connection) and comes back: the command went on.
    let id = client
        .start(
            &session,
            json!({"command":"echo start; sleep 3; echo $$ >> runs.txt; echo done"}),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    device.crash().await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    device.start();
    let state = client.wait(&id).await;
    evidence("after an agent restart", &state);
    assert_eq!(state["status"], "completed", "{state}");
    assert_eq!(state["recovered"], true);
    let text = all_logs(&client, &id).await;
    assert!(
        text.contains("start\n") && text.contains("done\n"),
        "{text}"
    );

    // Away longer than the lease: lost first, then taken back when the device reports it.
    online(&client, &device.id).await;
    let id = client
        .start(&session, json!({"command":"sleep 4; echo late"}))
        .await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    device.crash().await;
    sqlx::query("UPDATE fullrepo_executions SET lease_expires_at=now() AT TIME ZONE 'UTC' - interval '1 minute' WHERE id=$1")
        .bind(&id)
        .execute(&server.state.pool)
        .await
        .unwrap();
    fullrepo_server::runners::tick(&server.state).await.unwrap();
    let lost = client
        .call("get_execution", json!({"executionId":id}))
        .await;
    assert_eq!(lost["status"], "lost");
    device.start();
    online(&client, &device.id).await;
    eventually("taken back", 15, || async {
        client
            .call("get_execution", json!({"executionId":id}))
            .await["status"]
            != "lost"
    })
    .await;
    let state = client.wait(&id).await;
    evidence("lost, then recovered", &state);
    assert_eq!(state["status"], "completed", "{state}");
    assert_eq!(state["recovered"], true);
    assert!(all_logs(&client, &id).await.contains("late\n"));

    // Stopped on the device: interrupted, and never run again.
    online(&client, &device.id).await;
    let id = client
        .start(
            &session,
            json!({"command":"echo once >> interrupted.txt; sleep 60","timeoutSeconds":600}),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(device.stop().await, Exit::Stopped);
    device.start();
    let state = client.wait(&id).await;
    evidence("stopped on the device", &state);
    assert_eq!(state["status"], "interrupted", "{state}");
    // A terminal does not survive a restart either.
    online(&client, &device.id).await;
    let terminal = client
        .start(&session, json!({"command":"sleep 60","pty":true}))
        .await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    device.crash().await;
    device.start();
    let state = client.wait(&terminal).await;
    assert_eq!(state["status"], "interrupted", "{state}");

    // The host went down: no supervisor, no exit status. Lost, never repeated.
    online(&client, &device.id).await;
    let id = client
        .start(
            &session,
            json!({"command":"echo once >> lost.txt; sleep 60","timeoutSeconds":600}),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    device.crash().await;
    let run = device.runs().join(&id);
    for file in ["supervisor", "pgid"] {
        let pid: i32 = std::fs::read_to_string(run.join(file))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        unsafe {
            libc::kill(if file == "pgid" { -pid } else { pid }, libc::SIGKILL);
        }
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let _ = std::fs::remove_file(run.join("exit.json"));
    device.start();
    let state = client.wait(&id).await;
    evidence("host went down", &state);
    assert_eq!(state["status"], "lost", "{state}");
    tokio::time::sleep(Duration::from_secs(2)).await;
    for file in ["runs.txt", "interrupted.txt", "lost.txt"] {
        let lines = std::fs::read_to_string(path.join(file))
            .unwrap()
            .lines()
            .count();
        assert_eq!(lines, 1, "{file} ran {lines} times");
    }
    assert_eq!(device.stop().await, Exit::Stopped);
}

async fn duplicates_strangers_and_unshared_capabilities_are_refused() {
    let (_server, http) = start(true).await;
    let repo = http.new_repo();
    let other = http.new_repo_for(&repo.owner, json!({}));
    let client = owner(&http, &repo);
    let mut device = Device::setup(&http, &repo.owner, &[&repo.key, &other.key]).await;
    let path = device.share("app", &repo.key, true, false, true);
    device.share("docs", &repo.key, false, false, false);
    device.start();
    online(&client, &device.id).await;
    let session = client.open(&device.id, "app").await;
    // The same request twice starts one command.
    let request =
        json!({"workspaceId":session,"command":"echo run >> dup.txt","idempotencyKey":"once"});
    let first = client.call("start_execution", request.clone()).await;
    let second = client.call("start_execution", request).await;
    assert_eq!(first["id"], second["id"]);
    client.wait(first["id"].as_str().unwrap()).await;
    assert_eq!(
        std::fs::read_to_string(path.join("dup.txt")).unwrap(),
        "run\n"
    );
    // A second command while one runs in the session.
    let busy = client.start(&session, json!({"command":"sleep 5"})).await;
    assert_eq!(
        client
            .refused(
                "start_execution",
                json!({"workspaceId":session,"command":"true"})
            )
            .await,
        "execution_running"
    );
    client
        .call("cancel_execution", json!({"executionId":busy}))
        .await;
    // Projects allow only what their owner shared.
    let docs = client.open(&device.id, "docs").await;
    assert_eq!(
        client
            .refused(
                "start_execution",
                json!({"workspaceId":docs,"command":"true"})
            )
            .await,
        "not_authorized"
    );
    assert_eq!(
        client
            .refused(
                "write_workspace_file",
                json!({"workspaceId":docs,"path":"x.txt","content":"x"}),
            )
            .await,
        "not_authorized"
    );
    assert_eq!(
        client
            .refused(
                "start_execution",
                json!({"workspaceId":session,"command":"true","pty":true}),
            )
            .await,
        "not_authorized"
    );
    // A project belongs to the repository it was shared for.
    let elsewhere = Mcp {
        repo: other.key.clone(),
        ..client.clone()
    };
    assert_eq!(
        elsewhere
            .refused(
                "create_workspace",
                json!({"runnerId":device.id,"project":"app"})
            )
            .await,
        "project_not_allowed"
    );
    assert_eq!(
        client
            .refused(
                "create_workspace",
                json!({"runnerId":device.id,"project":"nope"})
            )
            .await,
        "project_not_found"
    );
    // Another user, even with push permission on the repository, never reaches this device.
    let (_, stranger) = member(&http, &repo);
    let theirs = stranger.call("list_runners", json!({})).await;
    assert!(theirs["runners"].as_array().unwrap().is_empty(), "{theirs}");
    assert_eq!(
        stranger
            .refused(
                "create_workspace",
                json!({"runnerId":device.id,"project":"app"})
            )
            .await,
        "runner_not_found"
    );
    assert_eq!(
        stranger
            .refused(
                "read_workspace_file",
                json!({"workspaceId":session,"path":"README.md"})
            )
            .await,
        "workspace_not_found"
    );
    assert_eq!(
        stranger
            .refused("get_execution", json!({"executionId":first["id"]}))
            .await,
        "execution_not_found"
    );
    // Another user's device cannot be used by this one either.
    let (stranger_user, stranger_client) = member(&http, &repo);
    let mut theirs = Device::setup(&http, &stranger_user, &[&repo.key]).await;
    theirs.share("app", &repo.key, true, false, true);
    theirs.start();
    online(&stranger_client, &theirs.id).await;
    assert_eq!(
        client
            .refused(
                "create_workspace",
                json!({"runnerId":theirs.id,"project":"app"})
            )
            .await,
        "runner_not_found"
    );
    assert_eq!(theirs.stop().await, Exit::Stopped);
    assert_eq!(device.stop().await, Exit::Stopped);
}

async fn the_device_owner_ends_sessions_and_unshares_projects() {
    let (_server, http) = start(true).await;
    let repo = http.new_repo();
    let client = owner(&http, &repo);
    let mut device = Device::setup(&http, &repo.owner, &[&repo.key]).await;
    let path = device.share("app", &repo.key, true, false, true);
    device.share("lib", &repo.key, true, false, true);
    device.start();
    online(&client, &device.id).await;
    let session = client.open(&device.id, "app").await;
    let running = client
        .start(
            &session,
            json!({"command":"sleep 120","timeoutSeconds":600}),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    // `fr agent end-sessions`.
    std::fs::write(device.state.join(native::TERMINATE_REQUEST), b"").unwrap();
    let ended = client.wait(&running).await;
    evidence("ended on the device", &ended);
    assert_eq!(ended["status"], "cancelled", "{ended}");
    eventually("session gone", 20, || async {
        client
            .call("get_workspace", json!({"workspaceId":session}))
            .await["status"]
            != "ready"
    })
    .await;
    assert!(path.join("README.md").exists());
    // `fr agent unshare lib`: no longer offered, its sessions end.
    online(&client, &device.id).await;
    let lib = client.open(&device.id, "lib").await;
    device.unshare("lib");
    eventually("lib unshared", 20, || async {
        let listed = client.call("list_runners", json!({})).await;
        listed["runners"][0]["projects"]
            .as_array()
            .is_some_and(|projects| projects.len() == 1)
    })
    .await;
    eventually("lib session ended", 20, || async {
        client
            .call("get_workspace", json!({"workspaceId":lib}))
            .await["status"]
            != "ready"
    })
    .await;
    // Revoking the device ends it; the files stay.
    let owner_jwt = repo.owner.jwt();
    let device_id = device.id.clone();
    let http2 = http.clone();
    blocking(move || {
        http2
            .req("DELETE", &format!("/api/runners/{device_id}"))
            .auth(&owner_jwt)
            .send()
            .expect(204);
    })
    .await;
    assert_eq!(device.exit().await, Exit::Revoked);
    assert!(path.join("README.md").exists() && path.join("src/main.py").exists());
}
