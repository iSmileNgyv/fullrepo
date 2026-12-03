//! Graph build deadline, cancellation, database backoff and graceful shutdown (AI-NATIVE-PLAN J1).
mod common;

use common::*;
use fullrepo_server::{config::Config, graph, search, AppState};
use serde_json::Value;
use sqlx::postgres::PgPoolOptions;
use std::{
    io::Read,
    net::TcpListener,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

async fn step<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(work).await.unwrap()
}

fn files() -> Vec<(&'static str, &'static [u8])> {
    vec![
        ("src/a.ts", b"export function a() { return 1; }\n"),
        (
            "src/b.ts",
            b"import { a } from \"./a\";\nexport const b = a();\n",
        ),
        (
            "src/c.ts",
            b"import { b } from \"./b\";\nexport const c = b;\n",
        ),
        (
            "src/d.ts",
            b"import { c } from \"./c\";\nexport const d = c;\n",
        ),
    ]
}

async fn index_everything(state: &AppState) {
    while search::index_pending(state).await.unwrap() > 0 {}
}

fn status(repo: &Arc<Repo>) -> Value {
    repo.get("/graph/status").send().ok()
}

async fn snapshots(state: &AppState) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM fullrepo_graph_snapshots")
        .fetch_one(&state.pool)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_build_over_max_build_ms_is_aborted_reported_failed_and_not_retried() {
    let server = Server::start_config(|config| {
        config.fullrepo.graph.max_build_ms = 300;
        config.fullrepo.graph.debug_link_delay_ms = 250;
        // The worker is driven by hand below.
        config.fullrepo.graph.enabled = false;
    })
    .await;
    let http = Http::new(&server);
    let repo = Arc::new(step(move || http.new_repo()).await);
    {
        let repo = Arc::clone(&repo);
        step(move || push1(&repo, "main", None, "initial", &files())).await;
    }
    index_everything(&server.state).await;

    // The request that starts the build sees `building` while it runs ...
    let first = {
        let repo = Arc::clone(&repo);
        step(move || status(&repo)).await
    };
    assert_eq!(first["status"], "building", "{first}");
    // ... and `failed` with reason `timeout` once the deadline aborted it.
    let started = Instant::now();
    let failed = loop {
        let repo = Arc::clone(&repo);
        let value = step(move || status(&repo)).await;
        if value["status"] != "building" {
            break value;
        }
        assert!(started.elapsed() < Duration::from_secs(10), "never aborted");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(failed["status"], "failed", "{failed}");
    assert_eq!(failed["reason"], "timeout");
    assert_eq!(
        snapshots(&server.state).await,
        0,
        "nothing partial is stored"
    );

    // Not retried before the backoff: answers at once, without a new build.
    let again = Instant::now();
    let map = {
        let repo = Arc::clone(&repo);
        step(move || repo.get("/graph/map").send().ok()).await
    };
    assert_eq!(map["status"], "failed", "{map}");
    assert_eq!(map["reason"], "timeout");
    assert!(again.elapsed() < Duration::from_millis(200));
    assert_eq!(graph::build_default_tips(&server.state).await.unwrap(), 0);
    assert_eq!(snapshots(&server.state).await, 0);
    server.close().await;
}

/// A TCP server that accepts connections and never answers, counting them.
fn black_hole() -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let count = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&count);
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for stream in listener.incoming().flatten() {
            seen.fetch_add(1, Ordering::SeqCst);
            held.push(stream);
        }
    });
    (port, count)
}

fn unreachable_state(port: u16) -> AppState {
    let pool = PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(50))
        .connect_lazy(&format!("postgres://u:p@127.0.0.1:{port}/db"))
        .unwrap();
    let mut config = Config::default();
    config.fullrepo.auth.issuer = "http://127.0.0.1:1".into();
    config.fullrepo.auth.public_base_url = "http://127.0.0.1:1".into();
    config.fullrepo.graph.interval_ms = 50;
    config.fullrepo.search.interval_ms = 50;
    AppState::new(pool, config).unwrap()
}

async fn attempts_in_window(
    run: impl FnOnce(AppState, CancellationToken) -> tokio::task::JoinHandle<anyhow::Result<()>>,
) -> usize {
    let (port, count) = black_hole();
    let stop = CancellationToken::new();
    let task = run(unreachable_state(port), stop.clone());
    tokio::time::sleep(Duration::from_secs(3)).await;
    let attempts = count.load(Ordering::SeqCst);
    stop.cancel();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("the loop stops promptly")
        .unwrap()
        .unwrap();
    attempts
}

// Without backoff a 50 ms loop whose attempt lasts 50 ms would connect ~30 times in 3 s;
// with doubling pauses (50, 100, 200, ...) it is about 6.
#[tokio::test]
async fn the_graph_worker_backs_off_when_the_database_is_unreachable() {
    let attempts = attempts_in_window(|state, stop| tokio::spawn(graph::run(state, stop))).await;
    assert!((1..=12).contains(&attempts), "{attempts} attempts in 3 s");
}

#[tokio::test]
async fn the_search_indexer_backs_off_when_the_database_is_unreachable() {
    let attempts = attempts_in_window(|state, stop| tokio::spawn(search::run(state, stop))).await;
    assert!((1..=12).contains(&attempts), "{attempts} attempts in 3 s");
}

struct Spawned {
    child: std::process::Child,
    log: tempfile::NamedTempFile,
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// Starts the server binary on the schema of `server`, whose worker builds the pushed tip slowly.
fn spawn_binary(server: &Server, link_delay_ms: u64, shutdown_timeout_ms: u64) -> (Spawned, u16) {
    let port = free_port();
    let log = tempfile::NamedTempFile::new().unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_fullrepo-server"))
        .env("FULLREPO_PORT", port.to_string())
        .env("FULLREPO_DATABASE_URL", server.database_url())
        .env("FULLREPO_BLOB_PATH", server.blob_path())
        .env("FULLREPO_AUTH_ISSUER", &server.idp.issuer)
        .env("FULLREPO_AUTH_WEB_CLIENT_SECRET", "test-secret")
        .env(
            "FULLREPO_PUBLIC_BASE_URL",
            format!("http://127.0.0.1:{port}"),
        )
        .env("FULLREPO_AUTH_COOKIE_SECURE", "false")
        .env(
            "FULLREPO_GRAPH_DEBUG_LINK_DELAY_MS",
            link_delay_ms.to_string(),
        )
        .env(
            "FULLREPO_SHUTDOWN_TIMEOUT_MS",
            shutdown_timeout_ms.to_string(),
        )
        .env("RUST_LOG", "info")
        .stdout(log.reopen().unwrap())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    (Spawned { child, log }, port)
}

async fn wait_listening(port: u16) {
    for _ in 0..100 {
        if tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok()
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("server did not start");
}

fn log_of(spawned: &Spawned) -> String {
    let mut text = String::new();
    std::fs::File::open(spawned.log.path())
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    text
}

/// SIGTERM while the worker is in a long build; returns (exit time, exit code, log).
async fn terminate_during_build(
    link_delay_ms: u64,
    shutdown_timeout_ms: u64,
) -> (Duration, i32, String) {
    let server = Server::start().await;
    let http = Http::new(&server);
    let repo = step(move || http.new_repo()).await;
    step(move || push1(&repo, "main", None, "initial", &files())).await;
    index_everything(&server.state).await;
    let (mut spawned, port) = spawn_binary(&server, link_delay_ms, shutdown_timeout_ms);
    wait_listening(port).await;
    // The worker starts at once; give it time to be inside the link loop.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let signalled = Instant::now();
    unsafe { libc::kill(spawned.child.id() as i32, libc::SIGTERM) };
    let code = loop {
        if let Some(status) = spawned.child.try_wait().unwrap() {
            break status.code().unwrap_or(-1);
        }
        if signalled.elapsed() > Duration::from_secs(30) {
            spawned.child.kill().unwrap();
            panic!("server did not exit after SIGTERM");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let elapsed = signalled.elapsed();
    let log = log_of(&spawned);
    server.close().await;
    (elapsed, code, log)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sigterm_during_a_long_build_cancels_it_and_exits_within_the_timeout() {
    let (elapsed, code, log) = terminate_during_build(400, 10_000).await;
    assert!(elapsed < Duration::from_secs(5), "exited after {elapsed:?}");
    assert_eq!(code, 0, "{log}");
    assert!(log.contains("graph build cancelled"), "{log}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_task_that_does_not_cooperate_cannot_hold_the_process_past_the_timeout() {
    // One file takes 60 s without checking anything: only the timeout can end the process.
    let (elapsed, code, log) = terminate_during_build(60_000, 700).await;
    assert!(elapsed < Duration::from_secs(5), "exited after {elapsed:?}");
    assert_eq!(code, 1, "{log}");
    assert!(log.contains("shutdown timed out"), "{log}");
}
