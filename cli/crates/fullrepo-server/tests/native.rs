//! S3.1 native agent (docs/NATIVE-AGENT.md), through MCP, with the real agent code in this process
//! and real commands on this machine. No container engine is used.
//!
//! Its own harness (`harness = false`): the agent starts each command under a supervisor that
//! re-executes the running binary, which is this test binary. Run:
//! `cargo test -p fullrepo-server --test native [-- <name filter>]`.
mod common;
mod native_support;

use fullrepo_runner::{
    agent::Exit,
    identity::{self, Project},
    native::{self, SUPERVISE_ARG},
};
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
        a_browser_on_the_device_finds_a_visual_fault_and_verifies_the_fix,
        browser_forms_origin_boundary_redaction_cleanup_and_engines,
        browser_handoff_a_person_signs_in_and_hands_back,
        browser_handoff_acceptance_with_a_real_sign_in,
        o1_native_batches_run_on_the_device_and_survive_an_agent_restart,
        o3_native_bulk_files_on_a_real_directory,
        o2_o3_benchmark_single_file_tools_against_bulk_tools,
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

/// Saves a picture as acceptance evidence when `FULLREPO_EVIDENCE_DIR` is set.
fn keep_picture(name: &str, image: &(String, Vec<u8>)) {
    if let Some(dir) = std::env::var_os("FULLREPO_EVIDENCE_DIR") {
        let extension = if image.0 == "image/png" { "png" } else { "jpg" };
        std::fs::write(
            PathBuf::from(dir).join(format!("{name}.{extension}")),
            &image.1,
        )
        .unwrap();
    }
}

/// S4: the browser workflow an AI client follows, through MCP, with the real agent, a real dev
/// server started as a native command and Playwright's Chromium on this machine. Needs
/// `FULLREPO_AGENT_BROWSER_DIR` (a directory with `node_modules/playwright`, as
/// `fr agent browser install` makes); skipped without it.
async fn a_browser_on_the_device_finds_a_visual_fault_and_verifies_the_fix() {
    let Some(modules) = std::env::var_os("FULLREPO_AGENT_BROWSER_DIR") else {
        println!("skipped: FULLREPO_AGENT_BROWSER_DIR is not set");
        return;
    };
    assert!(PathBuf::from(modules)
        .join("node_modules/playwright")
        .is_dir());
    let (_server, http) = start(true).await;
    let repo = http.new_repo();
    let client = owner(&http, &repo);
    let mut device = Device::setup(&http, &repo.owner, &[&repo.key]).await;
    let path = device.share_web_app("web", &repo.key, true);
    device.share_web_app("no-browser", &repo.key, false);
    device.start();
    let listed = online(&client, &device.id).await;
    let web = listed["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|project| project["name"] == "web")
        .unwrap();
    assert_eq!(web["browser"], true);
    let session = client.open(&device.id, "web").await;

    // The project's dev server, started like any native command, on a free loopback port.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let server = client
        .start(
            &session,
            json!({"command":format!("exec python3 -m http.server {port} --bind 127.0.0.1"),
                "timeoutSeconds":600}),
        )
        .await;
    let url = format!("http://127.0.0.1:{port}/");
    eventually("dev server", 20, || {
        let url = url.clone();
        async move {
            blocking(move || std::net::TcpStream::connect(url[7..url.len() - 1].to_owned()).is_ok())
                .await
        }
    })
    .await;

    // 1. Open it and look.
    let (opened, picture) = client
        .browser(
            "browser_navigate",
            json!({"workspaceId":session,"url":url,"screenshot":true}),
        )
        .await;
    evidence("navigate", &opened);
    assert_eq!(opened["status"], 200);
    assert_eq!(opened["title"], "Lumen Notes: plans");
    assert_eq!(opened["viewport"]["name"], "desktop");
    assert_eq!(opened["consoleErrors"], 2, "{opened}");
    assert_eq!(opened["failedRequests"], 1, "{opened}");
    let picture = picture.expect("a picture");
    assert_eq!(picture.0, "image/png");
    assert_eq!(&picture.1[..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!(opened["screenshot"]["width"], 1280);
    assert_eq!(opened["screenshot"]["height"], 800);
    let kept = PathBuf::from(opened["screenshot"]["path"].as_str().unwrap());
    assert!(
        kept.starts_with(&device.state),
        "full screenshot kept on the device: {kept:?}"
    );
    assert_eq!(std::fs::read(&kept).unwrap(), picture.1);
    keep_picture("01-desktop-before", &picture);

    // 2. The page's text says nothing is wrong; the layout shows white on white.
    let (aria, none) = client
        .browser(
            "browser_inspect",
            json!({"workspaceId":session,"mode":"aria"}),
        )
        .await;
    assert!(none.is_none());
    assert!(aria["text"]
        .as_str()
        .unwrap()
        .contains("button \"Start free trial\""));
    let (layout, _) = client
        .browser(
            "browser_inspect",
            json!({"workspaceId":session,"mode":"layout","selector":".cta"}),
        )
        .await;
    evidence("cta before", &layout["elements"][0]);
    let style = &layout["elements"][0]["style"];
    assert_eq!(style["color"], style["background"]);

    // 3. Console and network explain the two errors.
    let (console, _) = client
        .browser(
            "browser_console",
            json!({"workspaceId":session,"levels":["error","pageerror"]}),
        )
        .await;
    assert_eq!(console["entries"].as_array().unwrap().len(), 2, "{console}");
    assert!(console.to_string().contains("Announcement failed to load"));
    let (failed, _) = client
        .browser(
            "browser_network",
            json!({"workspaceId":session,"failedOnly":true,"headers":true}),
        )
        .await;
    evidence("failed requests", &failed["entries"]);
    let request = &failed["entries"][0];
    assert_eq!(request["status"], 404);
    assert!(request["url"]
        .as_str()
        .unwrap()
        .ends_with("/api/announcement.json"));
    let (body, _) = client
        .browser(
            "browser_network",
            json!({"workspaceId":session,"bodyOf":request["seq"]}),
        )
        .await;
    assert!(body["text"].as_str().unwrap().contains("404"), "{body}");

    // 4. Mobile: the plans overflow the screen.
    let (mobile, picture) = client
        .browser(
            "browser_screenshot",
            json!({"workspaceId":session,"viewport":"mobile"}),
        )
        .await;
    assert_eq!(mobile["viewport"]["name"], "mobile");
    assert_eq!(mobile["viewport"]["mobile"], true);
    keep_picture("02-mobile-before", &picture.expect("a mobile picture"));
    let (plans, _) = client
        .browser(
            "browser_inspect",
            json!({"workspaceId":session,"mode":"layout","selector":".plans"}),
        )
        .await;
    evidence("mobile page before", &plans["page"]);
    assert_eq!(plans["page"]["horizontalOverflow"], true);

    // 5. Fix the source, reload, verify: the button is readable, the plans fit.
    let css = client
        .call(
            "read_workspace_file",
            json!({"workspaceId":session,"path":"styles.css"}),
        )
        .await;
    client
        .call(
            "edit_workspace_file",
            json!({"workspaceId":session,"path":"styles.css","expectedHash":css["hash"],"edits":[
                {"oldText":".cta { background: var(--brand-fg);","newText":".cta { background: var(--brand);"},
                {"oldText":"grid-template-columns: repeat(3, 320px);","newText":"grid-template-columns: repeat(auto-fit, minmax(240px, 320px));"}]}),
        )
        .await;
    assert!(std::fs::read_to_string(path.join("styles.css"))
        .unwrap()
        .contains("background: var(--brand);"));
    let (reloaded, picture) = client
        .browser(
            "browser_navigate",
            json!({"workspaceId":session,"reload":true,"screenshot":true}),
        )
        .await;
    assert_eq!(reloaded["viewport"]["name"], "mobile", "the viewport stays");
    keep_picture("03-mobile-after", &picture.expect("a picture"));
    let (plans, _) = client
        .browser(
            "browser_inspect",
            json!({"workspaceId":session,"mode":"layout","selector":".plans"}),
        )
        .await;
    assert_eq!(plans["page"]["horizontalOverflow"], false, "{plans}");
    let (desktop, picture) = client
        .browser(
            "browser_navigate",
            json!({"workspaceId":session,"viewport":"desktop","screenshot":true}),
        )
        .await;
    assert_eq!(desktop["viewport"]["width"], 1280);
    keep_picture("04-desktop-after", &picture.expect("a picture"));
    let (layout, _) = client
        .browser(
            "browser_inspect",
            json!({"workspaceId":session,"mode":"layout","selector":".cta"}),
        )
        .await;
    evidence("cta after", &layout["elements"][0]["style"]);
    let style = &layout["elements"][0]["style"];
    assert_ne!(style["color"], style["background"]);
    assert_eq!(style["background"], "rgb(79, 70, 229)");

    // 6. Interaction, an element picture and a full page.
    let (clicked, _) = client
        .browser(
            "browser_interact",
            json!({"workspaceId":session,"action":"click","role":"button","name":"Start free trial"}),
        )
        .await;
    assert_eq!(clicked["action"], "click");
    let (_, picture) = client
        .browser(
            "browser_screenshot",
            json!({"workspaceId":session,"selector":".plan.featured"}),
        )
        .await;
    keep_picture("05-element", &picture.expect("an element picture"));
    let (full, picture) = client
        .browser(
            "browser_screenshot",
            json!({"workspaceId":session,"fullPage":true}),
        )
        .await;
    assert!(picture.is_some(), "{full}");
    assert_eq!(
        client
            .refused(
                "browser_interact",
                json!({"workspaceId":session,"action":"click","selector":"#missing"}),
            )
            .await,
        "action_timeout"
    );

    // 7. Limits: other origins, a project without a browser, unknown arguments.
    assert_eq!(
        client
            .refused(
                "browser_navigate",
                json!({"workspaceId":session,"url":"https://example.com/"}),
            )
            .await,
        "origin_not_allowed"
    );
    assert_eq!(
        client
            .refused(
                "browser_navigate",
                json!({"workspaceId":session,"url":"file:///etc/hosts"}),
            )
            .await,
        "invalid_request"
    );
    let plain = client.open(&device.id, "no-browser").await;
    assert_eq!(
        client
            .refused("browser_navigate", json!({"workspaceId":plain,"url":url}))
            .await,
        "not_authorized"
    );
    let (stranger, stranger_client) = member(&http, &repo);
    let _ = stranger;
    let error = stranger_client
        .refused("browser_screenshot", json!({"workspaceId":session}))
        .await;
    assert_eq!(error, "workspace_not_found", "another user's session");

    // 8. Ending the session closes its browser.
    let profile = device.state.join("browser/profiles/web");
    assert!(profile.is_dir());
    let running = || {
        let profile = profile.clone();
        async move {
            blocking(move || {
                std::process::Command::new("pgrep")
                    .args(["-f", &profile.to_string_lossy()])
                    .output()
                    .map(|output| !output.stdout.is_empty())
                    .unwrap_or(false)
            })
            .await
        }
    };
    assert!(running().await, "Chromium runs with the project's profile");
    client
        .call("cancel_execution", json!({"executionId":server}))
        .await;
    client
        .call("destroy_workspace", json!({"workspaceId":session}))
        .await;
    eventually("browser closed with the session", 15, || async {
        !running().await
    })
    .await;
    client
        .call("destroy_workspace", json!({"workspaceId":plain}))
        .await;
    assert_eq!(device.stop().await, Exit::Stopped);
}

/// Browser handoff: the AI asks the person at the device to sign in. The visible window opens with
/// the project's profile; while it is open the AI can see and do nothing in the browser; the person
/// signs in (a session-only cookie, a one-time code, tokens in storage) and presses Resume AI; the
/// AI goes on signed in without any of the secrets reaching it. Then: Cancel on the device, the AI
/// withdrawing (browser_close), a closed window, a timeout, the session ending and the agent stopping
/// during a handoff; refusals for other projects, users and arguments. The person is
/// `fixtures/handoff-person.mjs`, connected to the window through a debugging port opened for tests.
async fn browser_handoff_a_person_signs_in_and_hands_back() {
    if std::env::var_os("FULLREPO_AGENT_BROWSER_DIR").is_none() {
        println!("skipped: FULLREPO_AGENT_BROWSER_DIR is not set");
        return;
    }
    let free = || {
        std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    };
    let debug = free();
    std::env::set_var("FULLREPO_AGENT_BROWSER_TEST_DEBUG_PORT", debug.to_string());
    std::env::set_var(
        "FULLREPO_AGENT_BROWSER_TEST_HOST_RULES",
        "MAP blocked.test 127.0.0.1",
    );
    // Left by earlier tests in this process.
    std::env::remove_var("FULLREPO_AGENT_BROWSER_IDLE_SECONDS");
    std::env::remove_var("FULLREPO_AGENT_BROWSER_TEST_HANDOFF_MS");
    let (test_server, http) = start(true).await;
    let repo = http.new_repo();
    let client = owner(&http, &repo);
    let mut device = Device::setup(&http, &repo.owner, &[&repo.key]).await;
    share_browser_project(&device, "app", &repo.key);
    // Like the ProcuraX acceptance: read-only, no commands, a browser only.
    let path = device.projects.path().join("signin");
    std::fs::create_dir_all(&path).unwrap();
    let (mut config, _) = identity::load(&device.state).unwrap();
    config.projects.insert(
        "signin".into(),
        Project {
            path: std::fs::canonicalize(path).unwrap(),
            repository: repo.key.clone(),
            write: false,
            exec: false,
            pty: false,
            browser: true,
            browser_origins: Vec::new(),
        },
    );
    identity::save(&config).unwrap();
    device.share_web_app("no-browser", &repo.key, false);
    device.start();
    online(&client, &device.id).await;
    let app_session = client.open(&device.id, "app").await;
    let port = free();
    let app =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/browser-app.mjs");
    let server = client
        .start(
            &app_session,
            json!({"command":format!("exec node {} {port}", app.display()),"timeoutSeconds":900}),
        )
        .await;
    eventually("test app", 20, || async move {
        blocking(move || std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()).await
    })
    .await;
    let base = format!("http://127.0.0.1:{port}");
    let session = client.open(&device.id, "signin").await;
    let profile = device.state.join("browser/profiles/signin");
    let with = |extra: Value| {
        let mut request = json!({"workspaceId":session});
        for (key, value) in extra.as_object().unwrap() {
            request[key] = value.clone();
        }
        request
    };
    let secrets = [
        "person-password-8",
        "session-cookie-10",
        "oauth-code-11",
        "storage-token-12",
    ];
    let reason = "Sign in to the test app so I can check the account page";

    // 1. The AI lands on the sign-in page and cannot go on alone.
    let (landing, _) = client
        .browser(
            "browser_navigate",
            with(json!({"url":format!("{base}/account")})),
        )
        .await;
    assert!(
        landing["url"].as_str().unwrap().ends_with("/signin"),
        "{landing}"
    );
    let (none, _) = client
        .browser("browser_handoff_status", with(json!({})))
        .await;
    assert_eq!(none["handoff"], "none", "{none}");

    // 2. It hands the browser to the person.
    let (asked, _) = client
        .browser(
            "browser_request_handoff",
            with(json!({"reason":reason,"timeoutSeconds":300})),
        )
        .await;
    evidence("handoff requested", &asked);
    assert_eq!(asked["handoff"], "waiting", "{asked}");
    assert_eq!(asked["origin"], json!(base));
    assert!(asked["handoffId"].as_str().unwrap().starts_with("hof_"));

    // 3. Meanwhile nothing can be seen or done in the browser.
    for (tool, arguments) in [
        ("browser_screenshot", json!({})),
        ("browser_inspect", json!({"mode":"text"})),
        ("browser_console", json!({})),
        ("browser_network", json!({"headers":true})),
        (
            "browser_interact",
            json!({"action":"click","role":"button","name":"Sign in"}),
        ),
        ("browser_navigate", json!({"reload":true})),
        ("browser_request_handoff", json!({})),
    ] {
        assert_eq!(
            client.refused(tool, with(arguments)).await,
            "handoff_active",
            "{tool}"
        );
    }
    let (waiting, _) = client
        .browser("browser_handoff_status", with(json!({"wait":1})))
        .await;
    assert_eq!(waiting["handoff"], "waiting", "{waiting}");

    // 4. The person signs in in the visible window and hands back.
    let seen = person(
        debug,
        "signin-resume",
        Some(format!("http://blocked.test:{port}/landing")),
    )
    .await;
    evidence("the person saw", &seen);
    let control = seen["control"].as_str().unwrap();
    assert!(
        control.contains("The AI is paused") && control.contains(reason),
        "{seen}"
    );
    assert_eq!(seen["controlReopened"], true, "{seen}");
    assert_eq!(
        seen["stillOpen"], true,
        "a page cannot press Resume AI: {seen}"
    );
    assert!(!seen["forged"].as_str().unwrap().contains("200"), "{seen}");
    assert!(
        seen["lastUrl"]
            .as_str()
            .unwrap()
            .contains("/callback?code="),
        "{seen}"
    );
    assert_ne!(seen["blocked"], "opened", "{seen}");

    // 5. Control is back: signed in, cookies and storage kept, the one-time code not sent again.
    let (back, _) = client
        .browser("browser_handoff_status", with(json!({"wait":20})))
        .await;
    evidence("handed back", &back);
    assert_eq!(back["handoff"], "resumed", "{back}");
    assert_eq!(
        back["page"]["url"],
        json!(format!("{base}/account")),
        "{back}"
    );
    let (account, _) = client
        .browser("browser_inspect", with(json!({"mode":"text"})))
        .await;
    let text = account["text"].as_str().unwrap();
    evidence("account page", text);
    assert!(text.contains("Signed in as ada"), "{text}");
    assert!(
        text.contains("session storage kept, local storage kept"),
        "{text}"
    );
    let counted = hits(port);
    assert!(counted.get("code reused").is_none(), "{counted}");
    assert!(
        counted.get("blocked.test /landing").is_none(),
        "the boundary held for the person: {counted}"
    );

    // 6. Nothing of the sign-in reached the AI: not in the console, the network log, the page or
    // the answers; only which origin was refused.
    let (console, _) = client
        .browser("browser_console", with(json!({"limit":200})))
        .await;
    let (network, _) = client
        .browser("browser_network", with(json!({"limit":200,"headers":true})))
        .await;
    let (html, _) = client
        .browser("browser_inspect", with(json!({"mode":"html"})))
        .await;
    let everything = format!("{asked}{waiting}{back}{console}{network}{html}{account}");
    for secret in secrets {
        assert!(!everything.contains(secret), "{secret} reached the AI");
    }
    for entry in network["entries"].as_array().unwrap() {
        let url = entry["url"].as_str().unwrap();
        assert!(
            !url.contains("/callback") && !(url.contains("/signin") && entry["method"] == "POST"),
            "a request of the person was recorded: {entry}"
        );
    }
    let note = console["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["level"] == "blocked")
        .unwrap_or_else(|| panic!("{console}"));
    evidence("blocked during the handoff", &note["text"]);
    assert!(note["text"]
        .as_str()
        .unwrap()
        .contains(&format!("http://blocked.test:{port} were blocked")));

    // 7. Cancel on the device: the AI gets its browser back as it was, still signed in.
    client
        .browser(
            "browser_request_handoff",
            with(json!({"reason":"Check the page"})),
        )
        .await;
    person(debug, "cancel", None).await;
    let (cancelled, _) = client
        .browser("browser_handoff_status", with(json!({"wait":20})))
        .await;
    evidence("cancelled on the device", &cancelled);
    assert_eq!(cancelled["handoff"], "cancelled", "{cancelled}");
    assert_eq!(cancelled["detail"], "Cancelled on the device");
    let (again, _) = client
        .browser(
            "browser_navigate",
            with(json!({"url":format!("{base}/account")})),
        )
        .await;
    assert_eq!(again["title"], "Account", "{again}");

    // 8. The person closes the whole window: cancelled, the AI's browser comes back.
    client
        .browser("browser_request_handoff", with(json!({})))
        .await;
    person(debug, "close-window", None).await;
    let (closed, _) = client
        .browser("browser_handoff_status", with(json!({"wait":20})))
        .await;
    assert_eq!(closed["handoff"], "cancelled", "{closed}");
    assert_eq!(closed["detail"], "The window was closed on the device");
    assert_eq!(closed["page"]["title"], "Account", "{closed}");

    // 9. The AI withdraws its request: the window closes and no browser is left.
    client
        .browser("browser_request_handoff", with(json!({})))
        .await;
    let (withdrawn, _) = client.browser("browser_close", with(json!({}))).await;
    assert_eq!(withdrawn["handoff"], "cancelled", "{withdrawn}");
    let (ended, _) = client
        .browser("browser_handoff_status", with(json!({})))
        .await;
    assert_eq!(
        ended["handoff"], "none",
        "the driver ended with the browser: {ended}"
    );
    eventually("no browser left", 15, || async {
        !chromium_with(&profile).await
    })
    .await;
    assert!(!chromium_with(&profile).await);

    // 10. Nobody answers: the handoff times out (shortened for the test).
    std::env::set_var("FULLREPO_AGENT_BROWSER_TEST_HANDOFF_MS", "3000");
    client
        .browser(
            "browser_navigate",
            with(json!({"url":format!("{base}/signin")})),
        )
        .await;
    let (asked, _) = client
        .browser("browser_request_handoff", with(json!({})))
        .await;
    assert_eq!(asked["handoff"], "waiting");
    let (timed_out, _) = client
        .browser("browser_handoff_status", with(json!({"wait":20})))
        .await;
    evidence("timed out", &timed_out);
    assert_eq!(timed_out["handoff"], "timed_out", "{timed_out}");
    std::env::remove_var("FULLREPO_AGENT_BROWSER_TEST_HANDOFF_MS");
    client.browser("browser_close", with(json!({}))).await;

    // 11. Arguments, other projects and other people.
    // Outside the tool's schema or the server's checks: refused before anything reaches the device.
    for arguments in [
        json!({"timeoutSeconds":5}),
        json!({"reason":"x".repeat(301)}),
        json!({"password":"hunter2"}),
    ] {
        let client = client.clone();
        let request = with(arguments.clone());
        let answer = blocking(move || client.result("browser_request_handoff", request)).await;
        assert!(
            answer["error"]["code"] == -32602
                || answer["result"]["structuredContent"]["error"] == "invalid_request",
            "{arguments}: {answer}"
        );
    }
    assert_eq!(
        client
            .refused(
                "browser_request_handoff",
                with(json!({"url":"https://example.com/"})),
            )
            .await,
        "origin_not_allowed"
    );
    let plain = client.open(&device.id, "no-browser").await;
    assert_eq!(
        client
            .refused(
                "browser_request_handoff",
                json!({"workspaceId":plain,"url":format!("{base}/signin")}),
            )
            .await,
        "not_authorized"
    );
    let (_, stranger) = member(&http, &repo);
    assert_eq!(
        stranger
            .refused("browser_handoff_status", with(json!({})))
            .await,
        "workspace_not_found"
    );

    // An agent before the handoff (0.7.0) does not report it: refused on the server, nothing sent.
    // Its record is changed here; it reports its capabilities again when it reconnects.
    sqlx::query(
        "UPDATE fullrepo_runners SET capabilities = capabilities - 'browser.handoff' WHERE id=$1",
    )
    .bind(&device.id)
    .execute(&test_server.state.pool)
    .await
    .unwrap();
    let old = client.open(&device.id, "signin").await;
    for (tool, arguments) in [
        (
            "browser_request_handoff",
            json!({"workspaceId":old,"url":format!("{base}/signin")}),
        ),
        ("browser_handoff_status", json!({"workspaceId":old})),
    ] {
        assert_eq!(
            client.refused(tool, arguments).await,
            "runner_unsupported",
            "{tool}"
        );
    }
    assert!(
        !chromium_with(&profile).await,
        "nothing started on the device"
    );
    client
        .call("destroy_workspace", json!({"workspaceId":old}))
        .await;
    sqlx::query("UPDATE fullrepo_runners SET capabilities = capabilities || '[\"browser.handoff\"]'::jsonb WHERE id=$1")
        .bind(&device.id)
        .execute(&test_server.state.pool)
        .await
        .unwrap();

    // 12. The session ends during a handoff: the window closes.
    client
        .browser(
            "browser_request_handoff",
            with(json!({"url":format!("{base}/signin")})),
        )
        .await;
    assert!(chromium_with(&profile).await);
    client
        .call("destroy_workspace", json!({"workspaceId":session}))
        .await;
    eventually("window closed with the session", 15, || async {
        !chromium_with(&profile).await
    })
    .await;

    // 13. The agent stops during a handoff: the window closes too.
    let session = client.open(&device.id, "signin").await;
    client
        .browser(
            "browser_request_handoff",
            json!({"workspaceId":session,"url":format!("{base}/signin")}),
        )
        .await;
    assert!(chromium_with(&profile).await);
    client
        .call("cancel_execution", json!({"executionId":server}))
        .await;
    assert_eq!(device.stop().await, Exit::Stopped);
    eventually("window closed with the agent", 15, || async {
        !chromium_with(&profile).await
    })
    .await;
    std::env::remove_var("FULLREPO_AGENT_BROWSER_TEST_DEBUG_PORT");
}

/// Browser handoff acceptance with a real application and a real person (docs/BROWSER-HANDOFF.md):
/// skipped unless `FULLREPO_HANDOFF_ACCEPTANCE_URL` is set. A dedicated read-only project with only a
/// browser, limited to `FULLREPO_HANDOFF_ACCEPTANCE_ORIGINS`; the AI opens the URL, follows the sign-in
/// button (`FULLREPO_HANDOFF_ACCEPTANCE_SIGN_IN`, its accessible name) to the identity provider and asks
/// for a handoff; the owner signs in in the window and presses Resume AI (up to 15 minutes); the AI then
/// looks at the signed-in application. Evidence holds no page content: URL path, title, sizes, checks.
async fn browser_handoff_acceptance_with_a_real_sign_in() {
    let Ok(url) = std::env::var("FULLREPO_HANDOFF_ACCEPTANCE_URL") else {
        println!("skipped: FULLREPO_HANDOFF_ACCEPTANCE_URL is not set");
        return;
    };
    if std::env::var_os("FULLREPO_AGENT_BROWSER_DIR").is_none() {
        println!("skipped: FULLREPO_AGENT_BROWSER_DIR is not set");
        return;
    }
    for name in [
        "FULLREPO_AGENT_BROWSER_TEST_DEBUG_PORT",
        "FULLREPO_AGENT_BROWSER_TEST_HANDOFF_MS",
        "FULLREPO_AGENT_BROWSER_TEST_HOST_RULES",
        "FULLREPO_AGENT_BROWSER_IDLE_SECONDS",
    ] {
        std::env::remove_var(name);
    }
    let origins: Vec<String> = std::env::var("FULLREPO_HANDOFF_ACCEPTANCE_ORIGINS")
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let app = url::Url::parse(&url).unwrap();
    let (_server, http) = start(true).await;
    let repo = http.new_repo();
    let client = owner(&http, &repo);
    let mut device = Device::setup(&http, &repo.owner, &[&repo.key]).await;
    let path = device.projects.path().join("browser-handoff");
    std::fs::create_dir_all(&path).unwrap();
    let (mut config, _) = identity::load(&device.state).unwrap();
    config.projects.insert(
        "browser-handoff".into(),
        Project {
            path: std::fs::canonicalize(path).unwrap(),
            repository: repo.key.clone(),
            write: false,
            exec: false,
            pty: false,
            browser: true,
            browser_origins: origins.clone(),
        },
    );
    identity::save(&config).unwrap();
    device.start();
    let shared = online(&client, &device.id).await;
    evidence("project", &shared["projects"][0]);
    let session = client.open(&device.id, "browser-handoff").await;
    let with = |extra: Value| {
        let mut request = json!({"workspaceId":session});
        for (key, value) in extra.as_object().unwrap() {
            request[key] = value.clone();
        }
        request
    };
    let place = |page: &Value| {
        let url = url::Url::parse(page["url"].as_str().unwrap_or("about:blank")).unwrap();
        format!(
            "{}{} (title {:?})",
            url.origin().ascii_serialization(),
            url.path(),
            page["title"]
        )
    };

    // 1. The AI opens the application and is sent to sign in.
    let (landing, _) = client
        .browser("browser_navigate", with(json!({"url":url})))
        .await;
    evidence("1. AI opened", place(&landing));
    if let Ok(button) = std::env::var("FULLREPO_HANDOFF_ACCEPTANCE_SIGN_IN") {
        let (mut current, _) = client
            .browser(
                "browser_interact",
                with(json!({"action":"click","role":"button","name":button})),
            )
            .await;
        for _ in 0..20 {
            let host = url::Url::parse(current["url"].as_str().unwrap())
                .unwrap()
                .host_str()
                .map(str::to_owned);
            if host.as_deref() != app.host_str() {
                break;
            }
            let (waited, _) = client
                .browser("browser_interact", with(json!({"action":"wait","ms":500})))
                .await;
            current = waited;
        }
        evidence("1. AI followed the sign-in button to", place(&current));
    }
    let (before, _) = client
        .browser("browser_console", with(json!({"limit":1})))
        .await;
    let cursor = before["cursor"].as_u64().unwrap();

    // 2. It hands the browser to the owner.
    let (asked, _) = client
        .browser(
            "browser_request_handoff",
            with(json!({"timeoutSeconds":900,
                "reason":"Acceptance test of the browser handoff: sign in, then press Resume AI in the other tab."})),
        )
        .await;
    evidence("2. handoff requested", &asked);
    assert_eq!(asked["handoff"], "waiting", "{asked}");
    assert_eq!(
        client.refused("browser_screenshot", with(json!({}))).await,
        "handoff_active"
    );
    println!(">>> Sign in in the window that opened, then press Resume AI (15 minutes).");

    // 3. It waits for the owner.
    let started = std::time::Instant::now();
    let mut polls = vec![asked.clone()];
    let status = loop {
        let (status, _) = client
            .browser("browser_handoff_status", with(json!({"wait":20})))
            .await;
        polls.push(status.clone());
        if !matches!(status["handoff"].as_str(), Some("waiting" | "resuming")) {
            break status;
        }
        assert!(started.elapsed() < Duration::from_secs(16 * 60), "{status}");
    };
    evidence(
        "3. status",
        json!({"handoff":status["handoff"],"detail":status["detail"],"blockedOrigins":status["blockedOrigins"],
            "waitedSeconds":started.elapsed().as_secs()}),
    );
    assert_eq!(status["handoff"], "resumed", "{status}");
    evidence("3. AI is back at", place(&status["page"]));
    let page = url::Url::parse(status["page"]["url"].as_str().unwrap()).unwrap();
    assert_eq!(page.host_str(), app.host_str(), "back on the application");

    // 4. The AI inspects the signed-in application.
    let (aria, _) = client
        .browser(
            "browser_inspect",
            with(json!({"mode":"aria","maxBytes":131072})),
        )
        .await;
    let tree = aria["text"].as_str().unwrap();
    let (shot, image) = client.browser("browser_screenshot", with(json!({}))).await;
    let (image_type, image_bytes) = image.expect("a picture");
    evidence(
        "4. AI inspected",
        json!({"page":place(&aria),"ariaCharacters":tree.len(),
            "links":tree.matches("- link").count(),"buttons":tree.matches("- button").count(),
            "signInFormShown":tree.contains("textbox \"Password\"") || tree.contains("Daxil ol"),
            "screenshot":{"type":image_type,"bytes":image_bytes.len(),"width":shot["screenshot"]["width"],"height":shot["screenshot"]["height"]}}),
    );

    // 5. Nothing of the sign-in reached the AI.
    let (console, _) = client
        .browser("browser_console", with(json!({"after":cursor,"limit":200})))
        .await;
    let (network, _) = client
        .browser(
            "browser_network",
            with(json!({"after":cursor,"limit":200,"headers":true})),
        )
        .await;
    let entries = network["entries"].as_array().unwrap();
    let identity_provider: Vec<&Value> = entries
        .iter()
        .filter(|entry| {
            let url = url::Url::parse(entry["url"].as_str().unwrap()).unwrap();
            url.host_str() != app.host_str()
        })
        .collect();
    let callbacks = entries
        .iter()
        .filter(|entry| entry["url"].as_str().unwrap().contains("callback"))
        .count();
    // While the person had control, the AI got the handoff's own fields only: no URL, title or
    // text of their window.
    let allowed = [
        "handoff",
        "handoffId",
        "origin",
        "reason",
        "startedAt",
        "expiresAt",
        "endedAt",
        "detail",
        "blockedOrigins",
        "page",
    ];
    for poll in &polls {
        for key in poll.as_object().unwrap().keys() {
            assert!(allowed.contains(&key.as_str()), "{key} in {poll}");
        }
        if poll["handoff"] != "resumed" {
            assert!(poll.get("page").is_none(), "{poll}");
        }
    }
    // Blocked requests are reported as bare origins, nothing of their paths or queries.
    let origin_only = |text: &str| {
        url::Url::parse(text).is_ok_and(|url| url.origin().ascii_serialization() == text)
    };
    for origin in status["blockedOrigins"].as_array().into_iter().flatten() {
        assert!(origin_only(origin.as_str().unwrap()), "{origin}");
    }
    // The console holds only the note of blocked origins: no message of the sign-in pages.
    for entry in console["entries"].as_array().unwrap() {
        assert_eq!(entry["level"], "blocked", "{entry}");
        let text = entry["text"].as_str().unwrap();
        let listed = text
            .strip_prefix("During the browser handoff, requests to ")
            .and_then(|rest| rest.strip_suffix(" were blocked: not allowed origins"))
            .unwrap_or_else(|| panic!("{entry}"));
        assert!(listed.split(", ").all(origin_only), "{entry}");
    }
    // The page the AI is back on carries no sign-in callback.
    let back = url::Url::parse(status["page"]["url"].as_str().unwrap()).unwrap();
    for name in ["code", "state", "session_state", "iss"] {
        assert!(!back.query_pairs().any(|(key, _)| key == name), "{back}");
    }
    // Credentials, tokens, cookies, callback codes and the identity provider's login actions, in
    // every answer since the handoff and in the signed-in page as the AI reads it. Case-insensitive,
    // credential-shaped: the note of blocked origins may name passwordsleakcheck-pa.googleapis.com.
    let answers = format!("{}{console}{network}", json!(polls)).to_lowercase();
    let page_text = tree.to_lowercase();
    let mut leaks: Vec<String> = Vec::new();
    for (needle, in_page) in [
        ("password=", true),
        ("\"password\":", true),
        ("passwd", true),
        ("access_token", true),
        ("refresh_token", true),
        ("id_token", true),
        ("bearer ", true),
        ("keycloak_session", true),
        ("keycloak_identity", true),
        ("auth_session_id", true),
        ("authjs.session-token", true),
        ("authjs.csrf-token", true),
        ("authjs.pkce", true),
        ("authjs.state", true),
        ("login-actions", true),
        ("code=", false),
        ("session_state", false),
        ("/protocol/openid-connect", false),
        ("/api/auth/callback", false),
    ] {
        if answers.contains(needle) {
            leaks.push(format!("answers: {needle}"));
        }
        if in_page && page_text.contains(needle) {
            leaks.push(format!("page: {needle}"));
        }
    }
    evidence(
        "5. after the handoff",
        json!({"statusAnswers":polls.len(),"consoleEntries":console["entries"].as_array().unwrap().len(),
            "networkEntries":entries.len(),"requestsToOtherOrigins":identity_provider.len(),
            "callbackRequests":callbacks,"leaks":leaks}),
    );
    assert!(identity_provider.is_empty(), "{identity_provider:?}");
    assert_eq!(callbacks, 0);
    assert!(leaks.is_empty(), "{leaks:?}");

    client.browser("browser_close", with(json!({}))).await;
    client
        .call("destroy_workspace", json!({"workspaceId":session}))
        .await;
    assert_eq!(device.stop().await, Exit::Stopped);
}

/// `fixtures/handoff-person.mjs`: the person at the device, acting in the visible window.
async fn person(debug: u16, action: &str, blocked: Option<String>) -> Value {
    let script =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/handoff-person.mjs");
    let action = action.to_owned();
    blocking(move || {
        let output = std::process::Command::new("node")
            .arg(script)
            .arg(debug.to_string())
            .arg(&action)
            .args(blocked)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "person {action}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(output.stdout.trim_ascii()).unwrap()
    })
    .await
}

/// A project with a browser for the test application `fixtures/browser-app.mjs`.
fn share_browser_project(device: &Device, name: &str, repository: &str) -> PathBuf {
    let path = device.projects.path().join(name);
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(path.join("README.md"), "browser checks\n").unwrap();
    let path = std::fs::canonicalize(path).unwrap();
    let (mut config, _) = identity::load(&device.state).unwrap();
    config.projects.insert(
        name.into(),
        Project {
            path: path.clone(),
            repository: repository.into(),
            write: true,
            exec: true,
            pty: false,
            browser: true,
            browser_origins: Vec::new(),
        },
    );
    identity::save(&config).unwrap();
    path
}

async fn chromium_with(profile: &std::path::Path) -> bool {
    let profile = profile.to_string_lossy().into_owned();
    blocking(move || {
        std::process::Command::new("pgrep")
            .args(["-f", &profile])
            .output()
            .map(|output| !output.stdout.is_empty())
            .unwrap_or(false)
    })
    .await
}

fn hits(port: u16) -> Value {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(stream, "GET /hits HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n").unwrap();
    let mut text = String::new();
    stream.read_to_string(&mut text).unwrap();
    serde_json::from_str(text.split("\r\n\r\n").nth(1).unwrap()).unwrap()
}

/// S4 final checks: form actions end to end; the origin boundary for redirects, subresources,
/// frames and WebSockets (a request that should be blocked must never reach the server);
/// redaction of credentials in network logs; idle closing, screenshot retention, closing on
/// end-sessions and on agent stop; the other engines named in `FULLREPO_TEST_ENGINES`.
async fn browser_forms_origin_boundary_redaction_cleanup_and_engines() {
    if std::env::var_os("FULLREPO_AGENT_BROWSER_DIR").is_none() {
        println!("skipped: FULLREPO_AGENT_BROWSER_DIR is not set");
        return;
    }
    // blocked.test reaches the test server inside Chromium only: a leak would be counted.
    std::env::set_var(
        "FULLREPO_AGENT_BROWSER_TEST_HOST_RULES",
        "MAP blocked.test 127.0.0.1",
    );
    std::env::set_var("FULLREPO_AGENT_BROWSER_IDLE_SECONDS", "4");
    std::env::set_var("FULLREPO_AGENT_BROWSER_SHOT_RETENTION_SECONDS", "4");
    let (_server, http) = start(true).await;
    let repo = http.new_repo();
    let client = owner(&http, &repo);
    let mut device = Device::setup(&http, &repo.owner, &[&repo.key]).await;
    share_browser_project(&device, "forms", &repo.key);
    share_browser_project(&device, "other", &repo.key);
    device.start();
    online(&client, &device.id).await;
    let session = client.open(&device.id, "forms").await;
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let app =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/browser-app.mjs");
    let server = client
        .start(
            &session,
            json!({"command":format!("exec node {} {port}", app.display()),"timeoutSeconds":900}),
        )
        .await;
    eventually("test app", 20, || async move {
        blocking(move || std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()).await
    })
    .await;
    let base = format!("http://127.0.0.1:{port}");
    let nav = |url: String| json!({"workspaceId":session,"url":url});

    // 1. Forms: fill, type, select, check, click; the page's own answer proves the values.
    client
        .browser("browser_navigate", nav(format!("{base}/form")))
        .await;
    for step in [
        json!({"action":"fill","label":"Name","value":"Ada Lovelace"}),
        json!({"action":"type","selector":"#notes","value":"hello there"}),
        json!({"action":"select","label":"Plan","value":"team"}),
        json!({"action":"check","label":"I agree"}),
        json!({"action":"uncheck","label":"I agree"}),
        json!({"action":"check","label":"I agree"}),
        json!({"action":"click","role":"button","name":"Send"}),
        json!({"action":"wait","selector":"#result:not(:empty)"}),
    ] {
        let mut request = step.clone();
        request["workspaceId"] = json!(session);
        let (done, _) = client.browser("browser_interact", request).await;
        assert_eq!(done["action"], step["action"], "{done}");
    }
    let (result, _) = client
        .browser(
            "browser_inspect",
            json!({"workspaceId":session,"mode":"text","selector":"#result"}),
        )
        .await;
    let text = result["text"].as_str().unwrap();
    evidence("form result", text);
    assert!(
        text.contains("received name=Ada Lovelace;notes=hello there;plan=team;terms=yes"),
        "{text}"
    );
    let token = format!("ghp_{}", "a".repeat(36));
    assert!(!text.contains(&token), "page text is redacted: {text}");

    // 2. Redaction in network and console.
    let (requests, _) = client
        .browser(
            "browser_network",
            json!({"workspaceId":session,"urlContains":"/api/echo","headers":true}),
        )
        .await;
    let echo = &requests["entries"][0];
    evidence("echo request", echo);
    for (headers, name) in [
        ("requestHeaders", "authorization"),
        ("requestHeaders", "x-api-key"),
        ("requestHeaders", "x-session-id"),
        ("requestHeaders", "cookie"),
        ("responseHeaders", "set-cookie"),
        ("responseHeaders", "x-auth-token"),
    ] {
        assert_eq!(
            echo[headers][name], "[redacted]",
            "{headers} {name}: {echo}"
        );
    }
    let url = echo["url"].as_str().unwrap();
    assert!(
        url.contains("token=redacted")
            && url.contains("code=redacted")
            && url.contains("user=alice"),
        "{url}"
    );
    let (body, _) = client
        .browser(
            "browser_network",
            json!({"workspaceId":session,"bodyOf":echo["seq"]}),
        )
        .await;
    let (console, _) = client
        .browser("browser_console", json!({"workspaceId":session}))
        .await;
    let everything = format!("{requests}{body}{console}");
    for secret in [
        "query-secret-1",
        "oauth-code-2",
        "header-secret-3",
        "key-secret-4",
        "session-secret-5",
        "cookie-secret-6",
        "response-secret-7",
        token.as_str(),
    ] {
        assert!(!everything.contains(secret), "{secret} leaked");
    }
    assert!(
        body["text"].as_str().unwrap().contains("received name=Ada"),
        "{body}"
    );

    // 3. Origin boundary: nothing reaches blocked.test, whichever way a page tries.
    assert_eq!(
        client
            .refused("browser_navigate", nav("http://blocked.test/".into()))
            .await,
        "origin_not_allowed"
    );
    let (redirected, _) = client
        .browser("browser_navigate", nav(format!("{base}/redirect-out")))
        .await;
    assert_eq!(redirected["url"], "about:blank", "{redirected}");
    let (redirected, _) = client
        .browser("browser_navigate", nav(format!("{base}/redirect-in")))
        .await;
    assert_eq!(
        redirected["title"], "Landing",
        "a redirect within loopback works"
    );
    client
        .browser("browser_navigate", nav(format!("{base}/sub")))
        .await;
    client
        .browser(
            "browser_interact",
            json!({"workspaceId":session,"action":"wait","selector":"#ws:not(:empty)"}),
        )
        .await;
    let (sockets, _) = client
        .browser(
            "browser_inspect",
            json!({"workspaceId":session,"mode":"text","selector":"#ws"}),
        )
        .await;
    let sockets = sockets["text"].as_str().unwrap();
    assert!(
        sockets.contains("local:hello") && !sockets.contains("blocked:hello"),
        "{sockets}"
    );
    let (blocked, _) = client
        .browser(
            "browser_console",
            json!({"workspaceId":session,"levels":["blocked"]}),
        )
        .await;
    let blocked = blocked.to_string();
    for kind in [
        "Request (image)",
        "Request (script)",
        "WebSocket",
        "blocked.test",
    ] {
        assert!(blocked.contains(kind), "{kind} not reported: {blocked}");
    }
    let counted = hits(port);
    evidence("server hits", &counted);
    assert!(
        counted
            .as_object()
            .unwrap()
            .keys()
            .all(|key| !key.starts_with("blocked.test")),
        "{counted}"
    );
    assert_eq!(counted["127.0.0.1 ws"], 1, "{counted}");

    // 4. Other engines (the same tools), as installed on this machine.
    let engines = std::env::var("FULLREPO_TEST_ENGINES").unwrap_or_default();
    for engine in engines.split(',').filter(|engine| !engine.is_empty()) {
        let (opened, picture) = client
            .browser(
                "browser_navigate",
                json!({"workspaceId":session,"url":format!("{base}/form"),"engine":engine,"screenshot":true,"viewport":"mobile"}),
            )
            .await;
        evidence(&format!("engine {engine}"), &opened);
        assert_eq!(opened["engine"], engine);
        assert!(picture.is_some());
        let profile = device
            .state
            .join(format!("browser/profiles/forms/{engine}"));
        assert!(profile.is_dir(), "isolated profile per engine: {profile:?}");
    }
    let (back, _) = client
        .browser(
            "browser_navigate",
            json!({"workspaceId":session,"url":format!("{base}/landing"),"engine":"chromium","viewport":"desktop"}),
        )
        .await;
    assert_eq!(back["engine"], "chromium");
    let unknown = {
        let client = client.clone();
        let session = session.clone();
        blocking(move || {
            client.result(
                "browser_navigate",
                json!({"workspaceId":session,"engine":"opera"}),
            )
        })
        .await
    };
    assert_eq!(
        unknown["error"]["code"], -32602,
        "an unknown engine: {unknown}"
    );

    // 5. Screenshot retention and idle closing (both 4 s here; the agent reaps every 10 s).
    let (shot, _) = client
        .browser("browser_screenshot", json!({"workspaceId":session}))
        .await;
    let file = PathBuf::from(shot["screenshot"]["path"].as_str().unwrap());
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(file.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    let profile = device.state.join("browser/profiles/forms/chromium");
    assert!(chromium_with(&profile).await);
    eventually("idle browser closed", 40, || {
        let profile = profile.clone();
        async move { !chromium_with(&profile).await }
    })
    .await;
    eventually("old screenshot deleted", 40, || {
        let file = file.clone();
        async move { !file.exists() }
    })
    .await;
    let (reopened, _) = client
        .browser("browser_navigate", nav(format!("{base}/landing")))
        .await;
    assert_eq!(reopened["title"], "Landing", "the next call opens it again");
    std::env::set_var("FULLREPO_AGENT_BROWSER_IDLE_SECONDS", "3600");

    // 6. fr agent end-sessions closes the browser; so does stopping the agent.
    std::fs::write(device.state.join(native::TERMINATE_REQUEST), b"").unwrap();
    eventually("browser closed on end-sessions", 40, || {
        let profile = profile.clone();
        async move { !chromium_with(&profile).await }
    })
    .await;
    tokio::time::sleep(Duration::from_secs(2)).await; // the agent reconnects after ending sessions
    online(&client, &device.id).await;
    let other = client.open(&device.id, "other").await;
    client
        .start(
            &other,
            json!({"command":format!("exec node {} {port}", app.display()),"timeoutSeconds":900}),
        )
        .await;
    eventually("test app again", 20, || async move {
        blocking(move || std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()).await
    })
    .await;
    client
        .browser(
            "browser_navigate",
            json!({"workspaceId":other,"url":format!("{base}/landing")}),
        )
        .await;
    let other_profile = device.state.join("browser/profiles/other/chromium");
    assert!(chromium_with(&other_profile).await);
    let _ = server;
    assert_eq!(device.stop().await, Exit::Stopped);
    eventually("browser closed with the agent", 20, || {
        let profile = other_profile.clone();
        async move { !chromium_with(&profile).await }
    })
    .await;
    for name in [
        "FULLREPO_AGENT_BROWSER_TEST_HOST_RULES",
        "FULLREPO_AGENT_BROWSER_IDLE_SECONDS",
        "FULLREPO_AGENT_BROWSER_SHOT_RETENTION_SECONDS",
    ] {
        std::env::remove_var(name);
    }
}

/// O1: a batch in a native session runs its steps on the device in order; an agent that restarts
/// during a step neither repeats it nor loses the rest.
async fn o1_native_batches_run_on_the_device_and_survive_an_agent_restart() {
    let (_server, http) = start(true).await;
    let repo = http.new_repo();
    let client = owner(&http, &repo);
    let mut device = Device::setup(&http, &repo.owner, &[&repo.key]).await;
    let path = device.share("app", &repo.key, true, false, true);
    device.start();
    online(&client, &device.id).await;
    let session = client.open(&device.id, "app").await;
    let batch = client
        .call(
            "run_batch",
            json!({"workspaceId":session,"idempotencyKey":"native","waitSeconds":20,"env":{"FR_X":"value"},
                "steps":[{"command":"pwd","workingDirectory":"src"},
                         {"command":"false","continueOnError":true},
                         {"command":"echo $FR_X >> batch.txt"}]}),
        )
        .await;
    evidence("native batch", &batch);
    assert_eq!(batch["status"], "completed", "{batch}");
    let codes: Vec<Value> = batch["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|step| step["exitCode"].clone())
        .collect();
    assert_eq!(codes, [json!(0), json!(1), json!(0)]);
    assert!(
        batch["steps"][0]["tail"]
            .as_str()
            .unwrap()
            .ends_with("/src"),
        "{batch}"
    );
    assert_eq!(
        std::fs::read_to_string(path.join("batch.txt")).unwrap(),
        "value\n"
    );

    let batch = client
        .call(
            "run_batch",
            json!({"workspaceId":session,"idempotencyKey":"restart",
                "steps":[{"command":"sleep 3; echo one >> once.txt"},{"command":"echo two >> once.txt"}]}),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    device.crash().await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    device.start();
    let mut ended = Value::Null;
    for _ in 0..6 {
        ended = client
            .call("get_batch", json!({"batchId":batch["id"],"waitSeconds":20}))
            .await;
        if ended["status"] != "running" {
            break;
        }
    }
    evidence("native batch after an agent restart", &ended);
    assert_eq!(ended["status"], "completed", "{ended}");
    assert_eq!(
        std::fs::read_to_string(path.join("once.txt")).unwrap(),
        "one\ntwo\n",
        "each step ran exactly once"
    );
}

// ------------------------------------------------------------------ O2/O3 bulk files

fn sha(bytes: &[u8]) -> String {
    fullrepo_runner::protocol::sha256_hex(bytes)
}

/// The raw MCP answer of a call, off the runtime's threads.
async fn raw(client: &Mcp, name: &'static str, arguments: Value) -> Value {
    let client = client.clone();
    blocking(move || client.result(name, arguments)).await
}

async fn o3_native_bulk_files_on_a_real_directory() {
    use std::os::unix::fs::PermissionsExt;
    let (_server, http) = start(true).await;
    let repo = http.new_repo();
    let client = owner(&http, &repo);
    let mut device = Device::setup(&http, &repo.owner, &[&repo.key]).await;
    let path = device.share("app", &repo.key, false, false, true);
    let readonly = device.share("ro", &repo.key, false, false, false);
    // Outside the shared directory: must never be read or written through it.
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.txt"), "outside\n").unwrap();
    std::os::unix::fs::symlink(outside.path(), path.join("outdir")).unwrap();
    std::os::unix::fs::symlink(outside.path().join("secret.txt"), path.join("link.txt")).unwrap();
    for n in 0..10 {
        std::fs::write(path.join(format!("src/m{n}.py")), format!("M{n} = {n}\n")).unwrap();
    }
    let big: String = (0..20_000).map(|n| format!("row {n:05}\n")).collect();
    std::fs::write(path.join("data.log"), &big).unwrap();
    std::fs::write(path.join("run.sh"), "#!/bin/sh\necho run\n").unwrap();
    std::fs::set_permissions(path.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    device.start();
    online(&client, &device.id).await;
    let session = client.open(&device.id, "app").await;
    let hash_of = |file: &str| sha(&std::fs::read(path.join(file)).unwrap());

    // Reads: ten real files, a byte range of a large one, links refused per item.
    let mut items: Vec<Value> = (0..10)
        .map(|n| json!({"path":format!("src/m{n}.py")}))
        .collect();
    items.push(json!({"path":"data.log","offset":100_000,"length":20}));
    items.push(json!({"path":"link.txt"}));
    items.push(json!({"path":"outdir/secret.txt"}));
    let read = client
        .call(
            "read_workspace_files",
            json!({"workspaceId":session,"files":items}),
        )
        .await;
    for n in 0..10 {
        assert_eq!(
            read["files"][n]["content"],
            format!("M{n} = {n}\n"),
            "{read}"
        );
    }
    let range = &read["files"][10];
    assert_eq!(range["status"], "ok", "{read}");
    assert_eq!(
        (range["offset"].clone(), range["length"].clone()),
        (json!(100_000), json!(20))
    );
    assert_eq!(range["content"], &big[100_000..100_020]);
    assert_eq!(
        range["hash"],
        sha(big.as_bytes()),
        "the range carries the whole file's hash"
    );
    assert_eq!(read["files"][11]["error"], "symlink_refused");
    assert_eq!(read["files"][12]["error"], "symlink_refused");
    assert!(!read.to_string().contains("outside\\n"));
    evidence("native read_workspace_files", &read["files"][10]);

    // Changes on the real directory, a move keeps the file and its executable bit.
    let script = hash_of("run.sh");
    let applied = raw(
        &client,
        "apply_workspace_changes",
        json!({"workspaceId":session,"idempotencyKey":"native-1","operations":[
            {"op":"create","path":"pkg/new.py","content":"NEW = 1\n"},
            {"op":"write","path":"src/m0.py","content":"M0 = 100\n","expectedHash":hash_of("src/m0.py")},
            {"op":"edit","path":"src/m1.py","edits":[{"oldText":"= 1","newText":"= 101"}]},
            {"op":"patch","path":"src/m2.py","patch":"@@ -1 +1 @@\n-M2 = 2\n+M2 = 102\n"},
            {"op":"delete","path":"src/m3.py","expectedHash":hash_of("src/m3.py")},
            {"op":"move","path":"run.sh","to":"bin/run.sh","expectedHash":script}]}),
    )
    .await;
    let body = &applied["result"]["structuredContent"];
    assert_eq!(body["status"], "applied", "{applied}");
    assert_eq!(
        std::fs::read_to_string(path.join("pkg/new.py")).unwrap(),
        "NEW = 1\n"
    );
    assert_eq!(
        std::fs::read_to_string(path.join("src/m0.py")).unwrap(),
        "M0 = 100\n"
    );
    assert_eq!(
        std::fs::read_to_string(path.join("src/m1.py")).unwrap(),
        "M1 = 101\n"
    );
    assert_eq!(
        std::fs::read_to_string(path.join("src/m2.py")).unwrap(),
        "M2 = 102\n"
    );
    assert!(!path.join("src/m3.py").exists() && !path.join("run.sh").exists());
    assert_eq!(hash_of("bin/run.sh"), script);
    let mode = std::fs::metadata(path.join("bin/run.sh"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o755);
    assert_eq!(body["operations"][5]["status"], "applied");
    evidence("native apply_workspace_changes", body);

    // Links, traversal, a taken destination: refused, nothing changes, nothing leaves the share.
    let refused = raw(
        &client,
        "apply_workspace_changes",
        json!({"workspaceId":session,"operations":[
            {"op":"create","path":"outdir/planted.txt","content":"x"},
            {"op":"write","path":"link.txt","content":"x","expectedHash":sha(b"outside\n")},
            {"op":"move","path":"pkg/new.py","to":"src/m4.py","expectedHash":hash_of("pkg/new.py")},
            {"op":"create","path":"fine.txt","content":"x"}]}),
    )
    .await;
    let body = &refused["result"]["structuredContent"];
    assert_eq!(body["status"], "refused", "{refused}");
    let errors: Vec<&Value> = body["operations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|op| &op["error"])
        .collect();
    assert_eq!(
        errors,
        [
            &json!("symlink_refused"),
            &json!("symlink_refused"),
            &json!("already_exists"),
            &Value::Null
        ]
    );
    assert!(!path.join("fine.txt").exists());
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 1);
    assert_eq!(
        std::fs::read_to_string(outside.path().join("secret.txt")).unwrap(),
        "outside\n"
    );
    assert_eq!(
        std::fs::read_to_string(path.join("src/m4.py")).unwrap(),
        "M4 = 4\n"
    );
    assert_eq!(
        client
            .refused(
                "apply_workspace_changes",
                json!({"workspaceId":session,"operations":[{"op":"create","path":"../escape.txt","content":"x"}]})
            )
            .await,
        "invalid_path"
    );
    assert!(!path.parent().unwrap().join("escape.txt").exists());

    // The user edits a file after a dry run validated a change to it: the apply refuses it.
    let planned = json!([{"op":"write","path":"src/m5.py","content":"M5 = 105\n","expectedHash":hash_of("src/m5.py")},
        {"op":"create","path":"after.txt","content":"x"}]);
    let dry = client
        .call(
            "apply_workspace_changes",
            json!({"workspaceId":session,"dryRun":true,"operations":planned}),
        )
        .await;
    assert_eq!(dry["status"], "validated");
    std::fs::write(path.join("src/m5.py"), "M5 = 'user'\n").unwrap();
    let late = raw(
        &client,
        "apply_workspace_changes",
        json!({"workspaceId":session,"operations":planned}),
    )
    .await;
    assert_eq!(
        late["result"]["structuredContent"]["status"], "refused",
        "{late}"
    );
    assert_eq!(
        std::fs::read_to_string(path.join("src/m5.py")).unwrap(),
        "M5 = 'user'\n"
    );
    assert!(!path.join("after.txt").exists());

    // A real failure part-way: a folder the device account cannot write to. What was applied
    // before stays, the failing file and everything after are untouched and reported so.
    std::fs::create_dir(path.join("locked")).unwrap();
    std::fs::write(path.join("locked/l.txt"), "locked\n").unwrap();
    std::fs::set_permissions(path.join("locked"), std::fs::Permissions::from_mode(0o555)).unwrap();
    let partial = raw(
        &client,
        "apply_workspace_changes",
        json!({"workspaceId":session,"operations":[
            {"op":"write","path":"src/m6.py","content":"M6 = 106\n","expectedHash":hash_of("src/m6.py")},
            {"op":"write","path":"locked/l.txt","content":"changed\n","expectedHash":sha(b"locked\n")},
            {"op":"write","path":"src/m7.py","content":"M7 = 107\n","expectedHash":hash_of("src/m7.py")}]}),
    )
    .await;
    std::fs::set_permissions(path.join("locked"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let body = &partial["result"]["structuredContent"];
    assert_eq!(partial["result"]["isError"], true);
    assert_eq!(body["status"], "partial", "{partial}");
    let statuses: Vec<&Value> = body["operations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|op| &op["status"])
        .collect();
    assert_eq!(
        statuses,
        [&json!("applied"), &json!("failed"), &json!("not_applied")]
    );
    assert_eq!(
        std::fs::read_to_string(path.join("src/m6.py")).unwrap(),
        "M6 = 106\n"
    );
    assert_eq!(
        std::fs::read_to_string(path.join("locked/l.txt")).unwrap(),
        "locked\n"
    );
    assert_eq!(
        std::fs::read_to_string(path.join("src/m7.py")).unwrap(),
        "M7 = 7\n"
    );
    evidence("native partial failure", body);

    // A project shared read-only: refused before anything, dry run included.
    let ro_session = client.open(&device.id, "ro").await;
    for dry_run in [true, false] {
        assert_eq!(
            client
                .refused(
                    "apply_workspace_changes",
                    json!({"workspaceId":ro_session,"dryRun":dry_run,
                        "operations":[{"op":"create","path":"x.txt","content":"x"}]})
                )
                .await,
            "not_authorized"
        );
    }
    assert!(!readonly.join("x.txt").exists());
    let ro_read = client
        .call(
            "read_workspace_files",
            json!({"workspaceId":ro_session,"files":[{"path":"README.md"}]}),
        )
        .await;
    assert_eq!(ro_read["files"][0]["status"], "ok");
    assert_eq!(device.stop().await, Exit::Stopped);
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(|a, b| a.partial_cmp(b).unwrap());
    values[values.len() / 2]
}

/// O2/O3 benchmark: N files read and changed with the single-file tools (one call each) and with
/// the bulk tools (one call), on the same device and directory. Bytes are the JSON-RPC request
/// and response as serialized; time is the client's wall time over HTTP to the in-process server.
async fn o2_o3_benchmark_single_file_tools_against_bulk_tools() {
    let (_server, http) = start(true).await;
    let repo = http.new_repo();
    let client = owner(&http, &repo);
    let mut device = Device::setup(&http, &repo.owner, &[&repo.key]).await;
    let path = device.share("bench", &repo.key, false, false, true);
    // About 1.6 KB of source per file.
    let body = |n: usize, round: usize| -> String {
        (0..40)
            .map(|line| format!("def f_{n}_{line}(x):  # round {round}\n"))
            .collect()
    };
    for n in 0..20 {
        std::fs::write(path.join(format!("src/b{n}.py")), body(n, 0)).unwrap();
    }
    device.start();
    online(&client, &device.id).await;
    let session = client.open(&device.id, "bench").await;
    let mut rows = Vec::new();
    let mut round = 0;
    for count in [10usize, 20] {
        for variant in ["single", "bulk"] {
            let (mut read_ms, mut write_ms) = (Vec::new(), Vec::new());
            let mut measures = json!({});
            for _ in 0..5 {
                let mut calls = (0usize, 0usize);
                let mut bytes = [(0usize, 0usize); 2];
                let mut correct = true;
                // Read every file.
                let started = std::time::Instant::now();
                let mut hashes = Vec::new();
                if variant == "single" {
                    for n in 0..count {
                        let arguments = json!({"workspaceId":session,"path":format!("src/b{n}.py"),"repo":repo.key});
                        bytes[0].0 += json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"read_workspace_file","arguments":arguments}}).to_string().len();
                        let answer = raw(&client, "read_workspace_file", arguments).await;
                        bytes[0].1 += answer.to_string().len();
                        calls.0 += 1;
                        let file = &answer["result"]["structuredContent"];
                        correct &= file["content"] == body(n, round);
                        hashes.push(file["hash"].as_str().unwrap().to_owned());
                    }
                } else {
                    let files: Vec<Value> = (0..count)
                        .map(|n| json!({"path":format!("src/b{n}.py")}))
                        .collect();
                    let arguments = json!({"workspaceId":session,"files":files,"repo":repo.key});
                    bytes[0].0 += json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"read_workspace_files","arguments":arguments}}).to_string().len();
                    let answer = raw(&client, "read_workspace_files", arguments).await;
                    bytes[0].1 += answer.to_string().len();
                    calls.0 += 1;
                    for (n, file) in answer["result"]["structuredContent"]["files"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .enumerate()
                    {
                        correct &= file["content"] == body(n, round);
                        hashes.push(file["hash"].as_str().unwrap().to_owned());
                    }
                }
                read_ms.push(started.elapsed().as_secs_f64() * 1000.0);
                // Change one line in every file.
                let (old, new) = (
                    format!("# round {round}\n"),
                    format!("# round {}\n", round + 1),
                );
                let started = std::time::Instant::now();
                if variant == "single" {
                    for (n, hash) in hashes.iter().enumerate() {
                        let arguments = json!({"workspaceId":session,"path":format!("src/b{n}.py"),"expectedHash":hash,"repo":repo.key,
                            "edits":[{"oldText":format!("def f_{n}_0(x):  {}", old.trim_end()),"newText":format!("def f_{n}_0(x):  {}", new.trim_end())}]});
                        bytes[1].0 += json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"edit_workspace_file","arguments":arguments}}).to_string().len();
                        let answer = raw(&client, "edit_workspace_file", arguments).await;
                        bytes[1].1 += answer.to_string().len();
                        calls.1 += 1;
                        correct &= answer["result"]["isError"] == false;
                    }
                } else {
                    let operations: Vec<Value> = hashes.iter().enumerate().map(|(n, hash)| json!({"op":"edit","path":format!("src/b{n}.py"),"expectedHash":hash,
                        "edits":[{"oldText":format!("def f_{n}_0(x):  {}", old.trim_end()),"newText":format!("def f_{n}_0(x):  {}", new.trim_end())}]})).collect();
                    let arguments =
                        json!({"workspaceId":session,"operations":operations,"repo":repo.key});
                    bytes[1].0 += json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"apply_workspace_changes","arguments":arguments}}).to_string().len();
                    let answer = raw(&client, "apply_workspace_changes", arguments).await;
                    bytes[1].1 += answer.to_string().len();
                    calls.1 += 1;
                    correct &= answer["result"]["structuredContent"]["status"] == "applied";
                }
                write_ms.push(started.elapsed().as_secs_f64() * 1000.0);
                // Only the first line of each file changed; make the rest match the next round.
                for n in 0..count {
                    let text = std::fs::read_to_string(path.join(format!("src/b{n}.py"))).unwrap();
                    correct &= text.lines().next()
                        == Some(format!("def f_{n}_0(x):  # round {}", round + 1).as_str());
                    std::fs::write(path.join(format!("src/b{n}.py")), body(n, round + 1)).unwrap();
                }
                for n in count..20 {
                    std::fs::write(path.join(format!("src/b{n}.py")), body(n, round + 1)).unwrap();
                }
                round += 1;
                measures = json!({"files":count,"variant":variant,"readCalls":calls.0,"writeCalls":calls.1,
                    "readRequestBytes":bytes[0].0,"readResponseBytes":bytes[0].1,
                    "writeRequestBytes":bytes[1].0,"writeResponseBytes":bytes[1].1,
                    "confirmationsExpected":calls.1,"correct":correct});
                assert!(correct, "{measures}");
            }
            measures["readMsMedian"] = json!((median(read_ms) * 10.0).round() / 10.0);
            measures["writeMsMedian"] = json!((median(write_ms) * 10.0).round() / 10.0);
            measures["runs"] = json!(5);
            evidence("o2o3 benchmark", &measures);
            rows.push(measures);
        }
    }
    println!("[o2o3-benchmark] {}", json!(rows));
    assert_eq!(device.stop().await, Exit::Stopped);
}
