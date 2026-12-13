//! S5 development checkpoints and cross-client handoff (docs/AI-CODING-S5-REPORT.md), through MCP.
//! Two AI tokens of one user stand for two AI clients (say ChatGPT and Claude Code); the second
//! never sees the first one's conversation, only what FullRepo returns. Native sessions use the real
//! agent code in this process and real commands on this machine; no container engine is used.
//!
//! Its own harness (`harness = false`, like `native`): the agent re-executes this test binary as its
//! command supervisor. Run: `cargo test -p fullrepo-server --test handoff [-- <name filter>]`.
mod common;
mod native_support;

use common::{Http, Repo};
use fullrepo_runner::{agent::Exit, native::SUPERVISE_ARG};
use native_support::*;
use serde_json::{json, Value};
use std::{future::Future, path::PathBuf, pin::Pin, time::Duration};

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
        std::process::exit(fullrepo_runner::native::supervise(&dir));
    }
    let filter: Vec<String> = std::env::args()
        .skip(1)
        .filter(|arg| !arg.starts_with('-'))
        .collect();
    let all = tests![
        uncommitted_native_changes_are_handed_over_and_conflicts_refused,
        a_branch_commit_is_handed_over_and_stale_checkpoints_are_detected,
        running_interrupted_and_lost_executions_are_reported_never_repeated,
        checkpoints_are_private_bounded_and_free_of_secrets,
        history_and_recovery_after_the_session_ended,
        checkpoints_work_without_runners,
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

/// Another AI client of the same user: its own AI token, named by its agent.
fn client(http: &Http, repo: &Repo, agent: &str) -> Mcp {
    let token = http
        .req("POST", "/api/auth/tokens")
        .auth(&repo.owner.jwt())
        .json(&json!({"tokenName":agent,"kind":"ai","agent":agent}))
        .send()
        .ok()["rawToken"]
        .as_str()
        .unwrap()
        .to_owned();
    Mcp {
        http: http.clone(),
        token,
        repo: repo.key.clone(),
    }
}

/// The default branch with the same files `Device::share` writes: a session starts with no changes.
async fn seed(client: &Mcp) -> String {
    client
        .call("create_branch", json!({"branchName":"main"}))
        .await;
    client
        .call(
            "commit_files",
            json!({"branch":"main","message":"base","changes":[
                {"path":"README.md","action":"upsert","content":"# app\nnative test project\n"},
                {"path":"src/main.py","action":"upsert","content":"print('hello')\nVALUE = 1\n"}]}),
        )
        .await["headCommitId"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn summary(next: &str) -> Value {
    json!({"objective":"Make VALUE configurable and covered by a test",
        "acceptanceCriteria":["VALUE comes from src/main.py","the check command exits 0"],
        "completed":["Changed VALUE to 2"],"remaining":["Add the settings file"],
        "decisions":[{"decision":"Keep VALUE in src/main.py","reason":"one place to change"}],
        "blockers":[],"evidence":[{"label":"check","ref":"src/main.py"}],
        "nextAction":next})
}

async fn checkpoint(client: &Mcp, task: &str) -> Value {
    client.call("get_checkpoint", json!({"taskRef":task})).await
}

async fn wait_end(client: &Mcp, execution: &str) -> Value {
    client.wait(execution).await
}

// ------------------------------------------------------------------ tests

/// AI A edits a native session and runs a check, saves a checkpoint; AI B finds it without the
/// conversation, sees the same uncommitted changes and continues. Local edits made outside FullRepo
/// show up as changed, and nothing is reset. Two writers of the same version: one wins.
async fn uncommitted_native_changes_are_handed_over_and_conflicts_refused() {
    let (_server, http) = start(true).await;
    let repo = http.new_repo();
    let a = client(&http, &repo, "ChatGPT");
    let b = client(&http, &repo, "Claude Code");
    seed(&a).await;
    let mut device = Device::setup(&http, &repo.owner, &[&repo.key]).await;
    let path = device.share("app", &repo.key, true, false, true);
    device.start();
    online(&a, &device.id).await;

    let session = a.open(&device.id, "app").await;
    a.call(
        "write_workspace_file",
        json!({"workspaceId":session,"path":"src/main.py","content":"print('hello')\nVALUE = 2\n"}),
    )
    .await;
    let check = a
        .run(&session, "grep -q 'VALUE = 2' src/main.py && echo check-ok")
        .await;
    assert_eq!(check["status"], "completed", "{check}");
    let saved = a
        .call(
            "save_checkpoint",
            json!({"taskRef":"S5-1","expectedVersion":0,"workspaceId":session,
                "executionIds":[check["id"]],"summary":summary("Add the settings file")}),
        )
        .await;
    evidence("A saved", &saved);
    assert_eq!(saved["version"], 1);
    assert_eq!(saved["author"]["agent"], "ChatGPT");
    let verified = &saved["verified"];
    assert_eq!(verified["branch"]["name"], "main");
    let changes = &verified["workspace"]["changes"];
    assert_eq!(changes["state"], "captured", "{verified}");
    assert_eq!(changes["count"], 1);
    assert_eq!(changes["files"][0]["path"], "src/main.py");
    assert_eq!(changes["files"][0]["status"], "modified");
    assert_eq!(verified["workspace"]["backend"], "native");
    assert_eq!(
        verified["workspace"]["device"]["runnerId"],
        device.id.as_str()
    );
    assert_eq!(verified["executions"][0]["status"], "completed");
    assert_eq!(verified["executions"][0]["exitCode"], 0);

    // B: no conversation, only FullRepo.
    let list = b.call("list_checkpoints", json!({})).await;
    assert_eq!(list["checkpoints"][0]["taskRef"], "S5-1");
    assert_eq!(list["checkpoints"][0]["changedFiles"], 1);
    let resumed = checkpoint(&b, "S5-1").await;
    evidence("B resumed", &resumed["freshness"]);
    assert_eq!(resumed["freshness"]["verdict"], "current", "{resumed}");
    assert_eq!(resumed["freshness"]["workspace"]["changes"], "same");
    assert_eq!(resumed["summary"]["nextAction"], "Add the settings file");
    let file = b
        .call(
            "read_workspace_file",
            json!({"workspaceId":session,"path":"src/main.py"}),
        )
        .await;
    assert!(file["content"].as_str().unwrap().contains("VALUE = 2"));

    // B continues in the same session and saves the next version.
    b.call(
        "write_workspace_file",
        json!({"workspaceId":session,"path":"settings.toml","content":"value = 2\n"}),
    )
    .await;
    let second = b
        .call(
            "save_checkpoint",
            json!({"taskRef":"S5-1","expectedVersion":1,"workspaceId":session,
                "summary":summary("Read VALUE from settings.toml")}),
        )
        .await;
    assert_eq!(second["version"], 2);
    assert_eq!(second["author"]["agent"], "Claude Code");
    assert_eq!(second["verified"]["workspace"]["changes"]["count"], 2);

    // A, still at version 1, saves too: refused, nothing overwritten.
    let conflict = {
        let (a, session) = (a.clone(), session.clone());
        blocking(move || {
            a.result(
                "save_checkpoint",
                json!({"taskRef":"S5-1","expectedVersion":1,"workspaceId":session,
                    "summary":summary("stale")}),
            )
        })
        .await
    };
    let refused = &conflict["result"]["structuredContent"];
    assert_eq!(refused["error"], "checkpoint_conflict", "{conflict}");
    assert_eq!(refused["currentVersion"], 2);
    assert!(conflict["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("by Claude Code"));

    // A save that names the changes hash it saw is refused once the files moved on.
    let seen = second["verified"]["workspace"]["changes"]["hash"]
        .as_str()
        .unwrap()
        .to_owned();
    // The person edits a file on the device, outside FullRepo.
    std::fs::write(path.join("README.md"), "# app\nedited by hand\n").unwrap();
    let moved = b
        .refused(
            "save_checkpoint",
            json!({"taskRef":"S5-1","expectedVersion":2,"workspaceId":session,
                "expectedChangesHash":seen,"summary":summary("x")}),
        )
        .await;
    assert_eq!(moved, "workspace_changed");
    let fresh = checkpoint(&a, "S5-1").await;
    evidence("after a local edit", &fresh["freshness"]);
    assert_eq!(fresh["freshness"]["verdict"], "changed");
    assert_eq!(fresh["freshness"]["workspace"]["changes"], "changed");
    let differences = fresh["freshness"]["workspace"]["differences"]
        .as_array()
        .unwrap();
    assert_eq!(differences.len(), 1, "{differences:?}");
    assert_eq!(differences[0]["path"], "README.md");
    assert_eq!(differences[0]["atCheckpoint"]["status"], "unchanged");
    assert_eq!(differences[0]["now"]["status"], "modified");
    // Reading a checkpoint changed nothing on the device.
    assert_eq!(
        std::fs::read_to_string(path.join("README.md")).unwrap(),
        "# app\nedited by hand\n"
    );
    assert_eq!(
        std::fs::read_to_string(path.join("settings.toml")).unwrap(),
        "value = 2\n"
    );
    assert_eq!(device.stop().await, Exit::Stopped);
}

/// Work committed to a branch, no workspace: the next client sees commits made after the checkpoint
/// and a version superseded by a newer one.
async fn a_branch_commit_is_handed_over_and_stale_checkpoints_are_detected() {
    let (_server, http) = start(false).await;
    let repo = http.new_repo();
    let a = client(&http, &repo, "Codex");
    let b = client(&http, &repo, "Gemini");
    let tip = seed(&a).await;
    a.call("create_branch", json!({"branchName":"ai/S5-2"}))
        .await;
    let committed = a
        .call(
            "commit_files",
            json!({"branch":"ai/S5-2","expectedParentCommit":tip,"message":"settings",
                "changes":[{"path":"settings.toml","action":"upsert","content":"value = 2\n"}]}),
        )
        .await;
    let head = committed["headCommitId"].as_str().unwrap().to_owned();
    let saved = a
        .call(
            "save_checkpoint",
            json!({"taskRef":"S5-2","expectedVersion":0,"branch":"ai/S5-2",
                "summary":summary("Read settings.toml in src/main.py")}),
        )
        .await;
    assert_eq!(saved["verified"]["branch"]["head"], head.as_str());
    assert_eq!(saved["verified"]["workspace"], Value::Null);

    let resumed = checkpoint(&b, "S5-2").await;
    assert_eq!(resumed["freshness"]["verdict"], "current", "{resumed}");
    assert_eq!(resumed["freshness"]["branch"]["status"], "same");

    // B commits; A (or anyone) reading version 1 sees the branch moved on.
    b.call(
        "commit_files",
        json!({"branch":"ai/S5-2","expectedParentCommit":head,"message":"read settings in main",
            "changes":[{"path":"src/main.py","action":"upsert","content":"VALUE = open('settings.toml').read()\n"}]}),
    )
    .await;
    let stale = checkpoint(&a, "S5-2").await;
    evidence("after a commit", &stale["freshness"]);
    let branch = &stale["freshness"]["branch"];
    assert_eq!(stale["freshness"]["verdict"], "changed");
    assert_eq!(branch["status"], "advanced");
    assert_eq!(branch["commitsSince"], 1);
    assert_eq!(branch["commits"][0]["message"], "read settings in main");
    // The commit on the default branch that the task branch started from did not move.
    assert_eq!(stale["freshness"]["defaultBranch"]["moved"], false);

    // B saves version 2; version 1 is superseded, and says so.
    b.call(
        "save_checkpoint",
        json!({"taskRef":"S5-2","expectedVersion":1,"summary":summary("Open a pull request")}),
    )
    .await;
    let old = a
        .call("get_checkpoint", json!({"taskRef":"S5-2","version":1}))
        .await;
    assert_eq!(old["version"], 1);
    assert_eq!(old["freshness"]["superseded"], true);
    assert_eq!(old["freshness"]["latestVersion"], 2);
    assert!(old["freshness"]["warnings"][0]
        .as_str()
        .unwrap()
        .contains("Version 2 (by Gemini)"));
    let latest = checkpoint(&a, "S5-2").await;
    assert_eq!(latest["version"], 2);
    assert_eq!(
        latest["verified"]["branch"]["name"], "ai/S5-2",
        "inherited from version 1"
    );
    assert_eq!(latest["freshness"]["verdict"], "current");
    assert!(latest["provenance"]
        .as_str()
        .unwrap()
        .contains("summary: written by the AI client"));

    // Six clients save from version 2 at the same moment: exactly one wins, the others are told
    // which version is current, and nothing is lost or duplicated.
    let racers: Vec<_> = (0..6)
        .map(|index| {
            let client = client(&http, &repo, &format!("racer-{index}"));
            tokio::task::spawn_blocking(move || {
                client.result(
                    "save_checkpoint",
                    json!({"taskRef":"S5-2","expectedVersion":2,"summary":summary(&format!("racer {index}"))}),
                )
            })
        })
        .collect();
    let mut won = 0;
    for racer in racers {
        let answer = racer.await.unwrap();
        let result = &answer["result"];
        if result["isError"] == false {
            won += 1;
            assert_eq!(result["structuredContent"]["version"], 3);
        } else {
            assert_eq!(
                result["structuredContent"]["error"], "checkpoint_conflict",
                "{answer}"
            );
            assert_eq!(result["structuredContent"]["currentVersion"], 3);
        }
    }
    assert_eq!(won, 1);
    let history = a.call("list_checkpoints", json!({"taskRef":"S5-2"})).await;
    assert_eq!(history["checkpoints"].as_array().unwrap().len(), 3);
    assert!(history["provenance"].is_string());
    assert!(history["checkpoints"][0]["summary"]["nextAction"]
        .as_str()
        .unwrap()
        .starts_with("racer "));
}

/// A command still running when the next client arrives, one interrupted by an agent stop and one
/// lost with its device: reported as they are, never started again.
async fn running_interrupted_and_lost_executions_are_reported_never_repeated() {
    let (server, http) = start(true).await;
    let repo = http.new_repo();
    let a = client(&http, &repo, "ChatGPT");
    let b = client(&http, &repo, "Claude Code");
    seed(&a).await;
    let mut device = Device::setup(&http, &repo.owner, &[&repo.key]).await;
    let path = device.share("app", &repo.key, true, false, true);
    device.start();
    online(&a, &device.id).await;
    let session = a.open(&device.id, "app").await;

    // Still running: added to the checkpoint by itself, followed by B, not restarted.
    let running = a
        .start(
            &session,
            json!({"command":"echo once >> ran.txt; sleep 4; echo finished"}),
        )
        .await;
    let saved = a
        .call(
            "save_checkpoint",
            json!({"taskRef":"S5-3","expectedVersion":0,"workspaceId":session,
                "summary":summary("Wait for the test run")}),
        )
        .await;
    assert_eq!(saved["verified"]["executions"][0]["id"], running.as_str());
    assert_eq!(saved["verified"]["executions"][0]["status"], "running");
    assert_eq!(
        saved["verified"]["workspace"]["changes"]["whileRunning"],
        true
    );
    let seen = checkpoint(&b, "S5-3").await;
    evidence(
        "B finds a running command",
        &seen["freshness"]["executions"],
    );
    let execution = &seen["freshness"]["executions"][0];
    assert_eq!(execution["status"], "running");
    assert_eq!(execution["runnerOnline"], true);
    assert!(execution["advice"]
        .as_str()
        .unwrap()
        .contains("do not start it again"));
    let ended = wait_end(&b, &running).await;
    assert_eq!(ended["status"], "completed");
    let later = checkpoint(&b, "S5-3").await;
    assert_eq!(later["freshness"]["executions"][0]["status"], "completed");
    assert_eq!(
        later["freshness"]["executions"][0]["checkpointStatus"],
        "running"
    );
    assert_eq!(later["freshness"]["verdict"], "changed");

    // Started after the checkpoint by someone else: listed, with a warning.
    let other = a.start(&session, json!({"command":"sleep 3"})).await;
    let busy = checkpoint(&b, "S5-3").await;
    let listed = busy["freshness"]["executions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|execution| execution["id"] == other.as_str())
        .unwrap()
        .clone();
    assert_eq!(listed["startedAfterCheckpoint"], true);
    assert!(busy["freshness"]["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|warning| warning
            .as_str()
            .unwrap()
            .contains("another client may be working")));
    wait_end(&a, &other).await;

    // Interrupted: the agent stopped while it ran.
    let interrupted = a
        .start(
            &session,
            json!({"command":"echo once >> interrupted.txt; sleep 60","timeoutSeconds":600}),
        )
        .await;
    b.call(
        "save_checkpoint",
        json!({"taskRef":"S5-3","expectedVersion":1,"workspaceId":session,
            "summary":summary("Check the long run")}),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(device.stop().await, Exit::Stopped);
    device.start();
    assert_eq!(wait_end(&a, &interrupted).await["status"], "interrupted");
    let after = checkpoint(&a, "S5-3").await;
    evidence("interrupted", &after["freshness"]["executions"]);
    let execution = &after["freshness"]["executions"][0];
    assert_eq!(execution["status"], "interrupted");
    assert!(execution["advice"]
        .as_str()
        .unwrap()
        .contains("never repeated"));

    // Lost: the device disappears and its lease ends.
    online(&a, &device.id).await;
    let lost = a
        .start(
            &session,
            json!({"command":"echo once >> lost.txt; sleep 60","timeoutSeconds":600}),
        )
        .await;
    a.call(
        "save_checkpoint",
        json!({"taskRef":"S5-3","expectedVersion":2,"workspaceId":session,
            "summary":summary("Check the long run again")}),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    device.crash().await;
    sqlx::query("UPDATE fullrepo_executions SET lease_expires_at=now() AT TIME ZONE 'UTC' - interval '1 minute' WHERE id=$1")
        .bind(&lost)
        .execute(&server.state.pool)
        .await
        .unwrap();
    fullrepo_server::runners::tick(&server.state).await.unwrap();
    let gone = checkpoint(&b, "S5-3").await;
    evidence("lost", &gone["freshness"]);
    let execution = &gone["freshness"]["executions"][0];
    assert_eq!(execution["status"], "lost");
    assert_eq!(execution["runnerOnline"], false);
    assert!(execution["advice"]
        .as_str()
        .unwrap()
        .contains("never repeated"));
    assert_eq!(gone["freshness"]["workspace"]["changes"], "unknown");
    assert_eq!(gone["freshness"]["verdict"], "changed");

    // Each command ran exactly once.
    for file in ["ran.txt", "interrupted.txt", "lost.txt"] {
        let lines = std::fs::read_to_string(path.join(file))
            .unwrap()
            .lines()
            .count();
        assert_eq!(lines, 1, "{file} ran {lines} times");
    }
}

/// Another user (with push on the repository), a task token of another task: 404, as with
/// workspaces. Summaries are bounded and refused when they hold a secret.
async fn checkpoints_are_private_bounded_and_free_of_secrets() {
    let (_server, http) = start(true).await;
    let repo = http.new_repo();
    let a = client(&http, &repo, "ChatGPT");
    seed(&a).await;
    let (_, stranger) = member(&http, &repo);
    let mut device = Device::setup(&http, &repo.owner, &[&repo.key]).await;
    device.share("app", &repo.key, true, false, true);
    device.start();
    online(&a, &device.id).await;
    let session = a.open(&device.id, "app").await;
    let run = a.run(&session, "true").await;
    a.call(
        "save_checkpoint",
        json!({"taskRef":"S5-4","expectedVersion":0,"workspaceId":session,
            "summary":summary("next")}),
    )
    .await;

    assert_eq!(
        stranger
            .refused("get_checkpoint", json!({"taskRef":"S5-4"}))
            .await,
        "checkpoint_not_found"
    );
    assert_eq!(
        stranger
            .call("list_checkpoints", json!({"taskRef":"S5-4"}))
            .await["checkpoints"],
        json!([])
    );
    assert_eq!(
        stranger
            .refused(
                "save_checkpoint",
                json!({"taskRef":"S5-4","expectedVersion":0,"workspaceId":session,
                    "summary":summary("steal")}),
            )
            .await,
        "workspace_not_found"
    );
    assert_eq!(
        stranger
            .refused(
                "save_checkpoint",
                json!({"taskRef":"S5-4","expectedVersion":0,"executionIds":[run["id"]],
                    "summary":summary("steal")}),
            )
            .await,
        "execution_not_found"
    );
    // The stranger's own chain of the same name is separate.
    let own = stranger
        .call(
            "save_checkpoint",
            json!({"taskRef":"S5-4","expectedVersion":0,"summary":summary("mine")}),
        )
        .await;
    assert_eq!(own["version"], 1);
    assert_eq!(
        checkpoint(&a, "S5-4").await["summary"]["nextAction"],
        "next"
    );

    // A task token reaches only its own task.
    let token = http
        .req("POST", &repo.api("/task-tokens"))
        .auth(&repo.owner.jwt())
        .json(&json!({"name":"task","taskRef":"S5-5","writablePaths":["src/"]}))
        .send()
        .expect(201)
        .json();
    let task = Mcp {
        http: http.clone(),
        token: token["token"].as_str().unwrap().to_owned(),
        repo: repo.key.clone(),
    };
    assert_eq!(
        task.refused("get_checkpoint", json!({"taskRef":"S5-4"}))
            .await,
        "checkpoint_not_found"
    );
    let bound = task
        .call(
            "save_checkpoint",
            json!({"expectedVersion":0,"summary":summary("task token")}),
        )
        .await;
    assert_eq!(bound["taskRef"], "S5-5");
    assert_eq!(bound["verified"]["branch"]["name"], "ai/S5-5");
    let listed = task.call("list_checkpoints", json!({})).await;
    assert_eq!(listed["taskRef"], "S5-5");
    assert_eq!(
        task.refused("list_checkpoints", json!({"taskRef":"S5-4"}))
            .await,
        "checkpoint_not_found"
    );
    // The owner sees it on the task view as well.
    let view = repo.get("/tasks/S5-5").send().ok();
    assert_eq!(view["checkpoint"]["version"], 1);

    // Secrets, size, required fields.
    let mut secret = summary("next");
    secret["completed"] = json!(["Logged in with AKIAIOSFODNN7EXAMPLE"]);
    assert_eq!(
        a.refused(
            "save_checkpoint",
            json!({"taskRef":"S5-4","expectedVersion":1,"summary":secret}),
        )
        .await,
        "secret_in_checkpoint"
    );
    let mut long = summary("next");
    long["objective"] = json!("x".repeat(4001));
    assert_eq!(
        a.refused(
            "save_checkpoint",
            json!({"taskRef":"S5-4","expectedVersion":1,"summary":long}),
        )
        .await,
        "invalid_request"
    );
    let mut many = summary("next");
    many["remaining"] = json!(vec!["item"; 31]);
    assert_eq!(
        a.refused(
            "save_checkpoint",
            json!({"taskRef":"S5-4","expectedVersion":1,"summary":many}),
        )
        .await,
        "invalid_request"
    );
    assert_eq!(
        a.refused(
            "save_checkpoint",
            json!({"taskRef":"bad ref","expectedVersion":0,"summary":summary("x")}),
        )
        .await,
        "invalid_request"
    );
    assert_eq!(checkpoint(&a, "S5-4").await["version"], 1);
    assert_eq!(device.stop().await, Exit::Stopped);
}

/// The session ended (usage limit, the client gone, the TTL): the next client opens a new session on
/// the same project and compares it with the checkpoint; history pages back to earlier versions.
async fn history_and_recovery_after_the_session_ended() {
    let (server, http) = start(true).await;
    let repo = http.new_repo();
    let a = client(&http, &repo, "ChatGPT");
    let b = client(&http, &repo, "Gemini");
    let base = seed(&a).await;
    let mut device = Device::setup(&http, &repo.owner, &[&repo.key]).await;
    device.share("app", &repo.key, true, false, true);
    device.start();
    online(&a, &device.id).await;
    let first = a.open(&device.id, "app").await;
    a.call(
        "write_workspace_file",
        json!({"workspaceId":first,"path":"src/main.py","content":"VALUE = 3\n"}),
    )
    .await;
    a.call(
        "save_checkpoint",
        json!({"taskRef":"S5-6","expectedVersion":0,"workspaceId":first,
            "summary":summary("one")}),
    )
    .await;
    a.call("destroy_workspace", json!({"workspaceId":first}))
        .await;

    let ended = checkpoint(&b, "S5-6").await;
    evidence("session ended", &ended["freshness"]["workspace"]);
    assert_eq!(ended["freshness"]["workspace"]["changes"], "unknown");
    assert_eq!(ended["freshness"]["verdict"], "unknown");

    let second = b.open(&device.id, "app").await;
    let recovered = b
        .call(
            "get_checkpoint",
            json!({"taskRef":"S5-6","workspaceId":second}),
        )
        .await;
    evidence(
        "compared with a new session",
        &recovered["freshness"]["workspace"],
    );
    assert_eq!(recovered["freshness"]["workspace"]["compared"], "other");
    assert_eq!(recovered["freshness"]["workspace"]["changes"], "same");
    assert_eq!(recovered["freshness"]["verdict"], "current");

    for (version, next) in [(1, "two"), (2, "three")] {
        b.call(
            "save_checkpoint",
            json!({"taskRef":"S5-6","expectedVersion":version,"workspaceId":second,
                "summary":summary(next)}),
        )
        .await;
    }
    let page = b
        .call("list_checkpoints", json!({"taskRef":"S5-6","limit":2}))
        .await;
    let versions: Vec<_> = page["checkpoints"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["version"].clone())
        .collect();
    assert_eq!(versions, [json!(3), json!(2)]);
    assert_eq!(page["more"], true);
    let rest = b
        .call(
            "list_checkpoints",
            json!({"taskRef":"S5-6","before":page["nextBefore"],"limit":2}),
        )
        .await;
    assert_eq!(rest["checkpoints"][0]["version"], 1);
    assert_eq!(rest["checkpoints"][0]["author"]["agent"], "ChatGPT");
    assert_eq!(rest["more"], false);
    let one = b
        .call("get_checkpoint", json!({"taskRef":"S5-6","version":1}))
        .await;
    assert_eq!(one["summary"]["nextAction"], "one");
    assert_eq!(one["verified"]["workspace"]["id"], first.as_str());
    assert_eq!(
        b.refused("get_checkpoint", json!({"taskRef":"S5-6","version":9}))
            .await,
        "checkpoint_not_found"
    );

    // The default branch moved on and a new session starts from the new commit: equal change
    // lists over different bases are not reported as the same work.
    a.call(
        "commit_files",
        json!({"branch":"main","expectedParentCommit":base,"message":"elsewhere",
            "changes":[{"path":"NOTES.md","action":"upsert","content":"x\n"}]}),
    )
    .await;
    let third = b.open(&device.id, "app").await;
    let rebased = b
        .call(
            "get_checkpoint",
            json!({"taskRef":"S5-6","workspaceId":third}),
        )
        .await;
    evidence(
        "new session on a newer base",
        &rebased["freshness"]["workspace"],
    );
    assert_eq!(rebased["freshness"]["workspace"]["baseCommitChanged"], true);
    assert_ne!(rebased["freshness"]["workspace"]["changes"], "same");
    assert_eq!(rebased["freshness"]["verdict"], "changed");
    assert!(rebased["freshness"]["defaultBranch"]["moved"] == true);

    // The checkpoint's session expired (TTL): unknown, with the reason; nothing is touched.
    sqlx::query("UPDATE fullrepo_workspaces SET expires_at=now() AT TIME ZONE 'UTC' - interval '1 minute' WHERE id=$1")
        .bind(&second)
        .execute(&server.state.pool)
        .await
        .unwrap();
    let expired = checkpoint(&b, "S5-6").await;
    evidence("session expired", &expired["freshness"]["workspace"]);
    assert_eq!(expired["freshness"]["workspace"]["status"], "expired");
    assert_eq!(expired["freshness"]["workspace"]["changes"], "unknown");
    assert!(expired["freshness"]["workspace"]["reason"]
        .as_str()
        .unwrap()
        .contains("expired"));
    assert_eq!(
        expired["freshness"]["verdict"], "changed",
        "main moved since version 3"
    );
    assert_eq!(device.stop().await, Exit::Stopped);
}

/// Runners off: the three checkpoint tools are there, branches work, workspaces are refused.
async fn checkpoints_work_without_runners() {
    let server = common::Server::start().await;
    let http = Http::new(&server);
    let repo = http.new_repo();
    let a = client(&http, &repo, "ChatGPT");
    seed(&a).await;
    let listed = {
        let a = a.clone();
        blocking(move || {
            a.http
                .req("POST", "/mcp")
                .bearer(&a.token)
                .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))
                .send()
                .ok()
        })
        .await
    };
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), 45);
    for name in ["save_checkpoint", "get_checkpoint", "list_checkpoints"] {
        assert!(names.contains(&name), "{name}");
    }
    assert_eq!(
        a.refused(
            "save_checkpoint",
            json!({"taskRef":"S5-7","expectedVersion":0,"workspaceId":"wks_x","summary":summary("x")}),
        )
        .await,
        "runners_disabled"
    );
    a.call(
        "save_checkpoint",
        json!({"taskRef":"S5-7","expectedVersion":0,"branch":"main","summary":summary("x")}),
    )
    .await;
    assert_eq!(
        checkpoint(&a, "S5-7").await["freshness"]["verdict"],
        "current"
    );
}
