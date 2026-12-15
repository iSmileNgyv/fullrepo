//! Browser for native sessions (S4): Playwright's Chromium on the device, driven by a small Node
//! script (`browser/driver.mjs`) that the agent starts per session and talks to over its standard
//! input and output, one JSON line per request.
//!
//! The browser uses a profile of its own per project under the agent's state directory, never the
//! person's browser profile. Pages may only be opened on loopback addresses and on origins the
//! device's owner listed for the project. Screenshots are written to the device first; only a
//! bounded copy goes back to the server. Ending a session closes its browser; a browser idle for
//! [`IDLE`] is closed too and opens again on the next request.
//!
//! Browser handoff: on request of the AI the driver gives the browser to the person at the device in
//! a visible window (sign-in, MFA, CAPTCHA) and refuses the AI everything but `handoff_status` and
//! `close` until the person hands it back or cancels (see the driver). It needs a desktop session.

use crate::{identity::Project, protocol::JobError};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, MutexGuard,
    },
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

/// The driver, written next to the agent's Playwright install.
pub const DRIVER: &str = include_str!("browser/driver.mjs");
/// The Playwright release `fr agent browser install` puts in place.
pub const PLAYWRIGHT_VERSION: &str = "1.66.0";
/// One operation, from the request to its answer; below the server's 25 s job limit.
const OPERATION: Duration = Duration::from_secs(23);
/// Starting Node and loading Playwright.
const START: Duration = Duration::from_secs(15);
/// A browser nobody used for this long is closed (`FULLREPO_AGENT_BROWSER_IDLE_SECONDS`).
pub const IDLE: Duration = Duration::from_secs(30 * 60);
/// Screenshots kept on the device: deleted after a day (`FULLREPO_AGENT_BROWSER_SHOT_RETENTION_SECONDS`),
/// or earlier beyond this size (oldest first).
const SHOT_RETENTION: Duration = Duration::from_secs(24 * 3600);

/// The engines `fr agent browser install --engine` offers; chromium is the default.
pub const ENGINES: [&str; 3] = ["chromium", "firefox", "webkit"];

fn seconds_from_env(name: &str, default: Duration) -> Duration {
    std::env::var(name)
        .ok()
        .and_then(|text| text.parse().ok())
        .map_or(default, Duration::from_secs)
}
const SHOTS_BYTES: u64 = 512 * 1024 * 1024;
/// The driver's environment comes from these variables of the agent's own; nothing else.
const PASSED_ENV: [&str; 10] = [
    "PATH",
    "HOME",
    "USER",
    "LANG",
    "TMPDIR",
    "TZ",
    "XDG_RUNTIME_DIR",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "PLAYWRIGHT_BROWSERS_PATH",
];

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

/// Where the agent keeps its browser: the driver, Playwright (`node_modules`), the per-project
/// profiles and the screenshots. `FULLREPO_AGENT_BROWSER_DIR` points Playwright elsewhere.
pub fn modules_dir(state: &Path) -> PathBuf {
    std::env::var_os("FULLREPO_AGENT_BROWSER_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| state.join("browser"))
}

/// Node.js: `FULLREPO_AGENT_NODE`, else the first `node` on `PATH`, else the usual install places
/// (an agent started at login may have a short `PATH`).
pub fn node_binary() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("FULLREPO_AGENT_NODE") {
        return Some(PathBuf::from(path));
    }
    let on_path = std::env::var_os("PATH")
        .into_iter()
        .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .map(|dir| dir.join("node"));
    on_path
        .chain(
            [
                "/opt/homebrew/bin/node",
                "/usr/local/bin/node",
                "/usr/bin/node",
            ]
            .into_iter()
            .map(PathBuf::from),
        )
        .find(|path| path.is_file())
}

/// An origin the device's owner allows besides loopback: `scheme://host[:port]` (http or https,
/// as the browser writes it), or `*` for any.
pub fn normalize_origin(text: &str) -> Option<String> {
    if text == "*" {
        return Some(text.to_owned());
    }
    let url = url::Url::parse(text).ok()?;
    let bare = url.path() == "/" && url.query().is_none() && url.fragment().is_none();
    (matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && bare
        && url.username().is_empty())
    .then(|| url.origin().ascii_serialization())
}

struct Io {
    replies: mpsc::UnboundedReceiver<Value>,
}

struct Driver {
    child: Mutex<Child>,
    stdin: Mutex<Option<ChildStdin>>,
    io: tokio::sync::Mutex<Io>,
    next: AtomicU64,
    used: Mutex<Instant>,
    /// Until when a person may have the browser (a handoff): not closed as idle before then.
    handoff_until: Mutex<Option<Instant>>,
}

impl Driver {
    async fn request(&self, mut request: Value, wait: Duration) -> Result<Value, JobError> {
        let mut io = self.io.lock().await;
        *lock(&self.used) = Instant::now();
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        request["id"] = json!(id);
        {
            let mut stdin = lock(&self.stdin);
            let stdin = stdin
                .as_mut()
                .ok_or_else(|| JobError::new("browser_closed", "The browser was closed"))?;
            let mut line = serde_json::to_vec(&request).unwrap_or_default();
            line.push(b'\n');
            stdin
                .write_all(&line)
                .and_then(|()| stdin.flush())
                .map_err(|_| JobError::new("browser_closed", "The browser driver ended"))?;
        }
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let reply = tokio::time::timeout_at(deadline, io.replies.recv())
                .await
                .map_err(|_| {
                    JobError::new(
                        "browser_timeout",
                        "The browser did not answer in time; it was closed and opens again on the next request",
                    )
                })?
                .ok_or_else(|| {
                    JobError::new(
                        "browser_closed",
                        "The browser driver ended; see browser/driver.log on the device",
                    )
                })?;
            if reply["id"] != json!(id) {
                continue; // An answer to an earlier request that timed out.
            }
            *lock(&self.used) = Instant::now();
            if reply["ok"] == true {
                return Ok(reply["result"].clone());
            }
            return Err(JobError::new(
                reply["code"].as_str().unwrap_or("browser_error"),
                reply["message"].as_str().unwrap_or("The browser failed"),
            ));
        }
    }

    /// Closes standard input, so the driver closes the browser and exits; ends it by force when it
    /// does not within a few seconds.
    fn end(self: Arc<Self>) {
        lock(&self.stdin).take();
        std::thread::spawn(move || {
            let pid = lock(&self.child).id() as i32;
            for (wait, signal) in [(5000, libc::SIGTERM), (3000, libc::SIGKILL)] {
                let started = Instant::now();
                while started.elapsed() < Duration::from_millis(wait) {
                    if matches!(lock(&self.child).try_wait(), Ok(Some(_)) | Err(_)) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                // The driver leads its own process group.
                unsafe {
                    libc::kill(-pid, signal);
                }
            }
            let _ = lock(&self.child).wait();
        });
    }
}

/// The browsers of one device's sessions.
pub struct Browsers {
    /// The agent's state directory.
    root: PathBuf,
    /// `<root>/browser`: driver, profiles, screenshots, log.
    state: PathBuf,
    drivers: Mutex<HashMap<String, Arc<Driver>>>,
    /// Held while a browser starts, so that two first calls do not start two.
    starting: tokio::sync::Mutex<()>,
}

impl Browsers {
    pub fn new(state: &Path) -> Self {
        Self {
            root: state.to_owned(),
            state: state.join("browser"),
            drivers: Mutex::default(),
            starting: tokio::sync::Mutex::new(()),
        }
    }

    /// One operation in the session's browser, which starts when needed.
    pub async fn call(
        &self,
        session: &str,
        project_name: &str,
        project: &Project,
        request: Value,
    ) -> Result<Value, JobError> {
        let op = request["op"].as_str().unwrap_or_default().to_owned();
        if op == "handoff" {
            ensure_display()?;
        }
        let existing = lock(&self.drivers).get(session).cloned();
        let driver = match existing {
            Some(driver) => driver,
            None if op == "close" => return Ok(json!({"closed":false})),
            None if op == "handoff_status" => return Ok(json!({"handoff":"none"})),
            None => {
                let _starting = self.starting.lock().await;
                let started = lock(&self.drivers).get(session).cloned();
                match started {
                    Some(driver) => driver,
                    None => {
                        let driver = self.start(session, project_name, project).await?;
                        lock(&self.drivers).insert(session.to_owned(), driver.clone());
                        driver
                    }
                }
            }
        };
        let result = driver.request(request, OPERATION).await;
        if let Ok(answer) = &result {
            if op == "handoff" || op == "handoff_status" {
                *lock(&driver.handoff_until) = match answer["handoff"].as_str() {
                    // The driver ends the handoff at expiresAt; a minute of margin to finish.
                    Some("waiting" | "resuming" | "ending") => Some(Instant::now() + HANDOFF_HOLD),
                    _ => None,
                };
            }
        }
        if matches!(&result, Err(error) if matches!(error.code.as_str(), "browser_timeout" | "browser_closed"))
            || op == "close"
        {
            self.close(session);
        }
        result
    }

    async fn start(
        &self,
        session: &str,
        project_name: &str,
        project: &Project,
    ) -> Result<Arc<Driver>, JobError> {
        let not_installed = |what: &str| {
            JobError::new(
                "browser_not_installed",
                format!("{what} on the device: run fr agent browser install"),
            )
        };
        let node = node_binary().ok_or_else(|| not_installed("Node.js is missing"))?;
        let modules = modules_dir(&self.root);
        create_private(&self.state).map_err(internal)?;
        let driver_path = self.state.join("driver.mjs");
        if std::fs::read_to_string(&driver_path).ok().as_deref() != Some(DRIVER) {
            crate::identity::write_private(&driver_path, DRIVER.as_bytes(), true)
                .map_err(internal)?;
        }
        // Appended: the log of a driver that ended is what explains it. Started anew past 1 MiB.
        let log_path = self.state.join("driver.log");
        if std::fs::metadata(&log_path).is_ok_and(|meta| meta.len() > 1024 * 1024) {
            let _ = std::fs::remove_file(&log_path);
        }
        let mut log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .map_err(internal)?;
        let _ = writeln!(
            log,
            "--- driver started {} for {session}",
            chrono::Utc::now()
        );
        let mut command = Command::new(&node);
        command
            .arg(&driver_path)
            .current_dir(&self.state)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(log);
        for name in PASSED_ENV {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        for (name, value) in display_fallback() {
            command.env(name, value);
        }
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let mut child = command
            .spawn()
            .map_err(|error| not_installed(&format!("Node.js could not start ({error})")))?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("piped");
        let (sender, replies) = mpsc::unbounded_channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Ok(value) = serde_json::from_str::<Value>(&line) {
                    if sender.send(value).is_err() {
                        break;
                    }
                }
            }
        });
        let driver = Arc::new(Driver {
            child: Mutex::new(child),
            stdin: Mutex::new(stdin),
            io: tokio::sync::Mutex::new(Io { replies }),
            next: AtomicU64::new(1),
            used: Mutex::new(Instant::now()),
            handoff_until: Mutex::new(None),
        });
        let headless = std::env::var("FULLREPO_AGENT_BROWSER_HEADED").as_deref() != Ok("1");
        let init = json!({"op":"init","moduleDir":modules,
            "profileDir":self.state.join("profiles").join(project_name),
            "shotsDir":self.state.join("shots").join(session),
            "origins":project.browser_origins,"headless":headless,
            "hostRules":std::env::var("FULLREPO_AGENT_BROWSER_TEST_HOST_RULES").ok(),
            // Tests only: act as the person in the visible window; end a handoff sooner.
            "testDebugPort":std::env::var("FULLREPO_AGENT_BROWSER_TEST_DEBUG_PORT").ok(),
            "testHandoffMs":std::env::var("FULLREPO_AGENT_BROWSER_TEST_HANDOFF_MS").ok()});
        if let Err(error) = driver.request(init, START).await {
            driver.end();
            return Err(error);
        }
        Ok(driver)
    }

    /// Closes the session's browser, if it has one.
    pub fn close(&self, session: &str) {
        if let Some(driver) = lock(&self.drivers).remove(session) {
            driver.end();
        }
    }

    pub fn close_all(&self) {
        let all: Vec<Arc<Driver>> = lock(&self.drivers).drain().map(|(_, d)| d).collect();
        for driver in all {
            driver.end();
        }
    }

    /// Closes idle browsers and deletes old screenshots.
    pub fn reap(&self) {
        let idle = seconds_from_env("FULLREPO_AGENT_BROWSER_IDLE_SECONDS", IDLE);
        let idle: Vec<String> = lock(&self.drivers)
            .iter()
            .filter(|(_, driver)| lock(&driver.used).elapsed() > idle)
            .filter(|(_, driver)| {
                !lock(&driver.handoff_until).is_some_and(|until| until > Instant::now())
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in idle {
            tracing::info!(session = id, "idle browser closed");
            self.close(&id);
        }
        let retention = seconds_from_env(
            "FULLREPO_AGENT_BROWSER_SHOT_RETENTION_SECONDS",
            SHOT_RETENTION,
        );
        prune_shots(&self.state.join("shots"), retention, SHOTS_BYTES);
    }
}

/// The longest handoff (30 minutes, as in the driver) and a minute to hand back.
const HANDOFF_HOLD: Duration = Duration::from_secs(31 * 60);

/// A desktop session the browser can show a window in. macOS: the agent runs in the person's login
/// session (fr agent autostart). Linux, and Windows through WSL: an X11 or Wayland display, also
/// one the agent's service was started without ([`display_fallback`]).
fn ensure_display() -> Result<(), JobError> {
    if !cfg!(target_os = "linux") {
        return Ok(());
    }
    let set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    if set("DISPLAY") || set("WAYLAND_DISPLAY") || !display_fallback().is_empty() {
        return Ok(());
    }
    Err(JobError::new(
        "handoff_unavailable",
        "The device has no desktop session to show a browser window in (no DISPLAY or WAYLAND_DISPLAY): \
         the person at the device has to sign in to a desktop, or on Windows use WSLg",
    ))
}

/// Display variables the agent's environment lacks while the desktop has them: a user service
/// (systemd --user) usually starts without them, also under WSLg on Windows.
fn display_fallback() -> Vec<(&'static str, String)> {
    let mut found = Vec::new();
    if !cfg!(target_os = "linux") {
        return found;
    }
    let unset = |name: &str| std::env::var_os(name).is_none_or(|value| value.is_empty());
    if unset("DISPLAY") && Path::new("/tmp/.X11-unix/X0").exists() {
        found.push(("DISPLAY", ":0".to_owned()));
    }
    if unset("WAYLAND_DISPLAY") {
        if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
            if Path::new(&runtime).join("wayland-0").exists() {
                found.push(("WAYLAND_DISPLAY", "wayland-0".to_owned()));
            }
        }
    }
    found
}

fn internal(error: impl std::fmt::Display) -> JobError {
    JobError::new("runner_error", error.to_string())
}

fn create_private(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// Deletes screenshots older than `retention`, then the oldest until they fit in `budget`.
fn prune_shots(dir: &Path, retention: Duration, budget: u64) {
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = Vec::new();
    for session in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        for file in std::fs::read_dir(session.path())
            .into_iter()
            .flatten()
            .flatten()
        {
            if let Ok(metadata) = file.metadata() {
                let modified = metadata.modified().unwrap_or(std::time::UNIX_EPOCH);
                files.push((modified, metadata.len(), file.path()));
            }
        }
    }
    files.sort();
    let mut total: u64 = files.iter().map(|(_, size, _)| size).sum();
    for (modified, size, path) in files {
        let old = modified.elapsed().is_ok_and(|age| age > retention);
        if old || total > budget {
            let _ = std::fs::remove_file(&path);
            total = total.saturating_sub(size);
        }
    }
    for session in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let _ = std::fs::remove_dir(session.path()); // only when empty
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_and_excess_screenshots_are_pruned_oldest_first() {
        let dir = tempfile::tempdir().unwrap();
        let session = dir.path().join("wsp_1");
        std::fs::create_dir_all(&session).unwrap();
        for (name, size) in [("0001.png", 400), ("0002.png", 400), ("0003.png", 400)] {
            std::fs::write(session.join(name), vec![0u8; size]).unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
        prune_shots(dir.path(), SHOT_RETENTION, 900);
        assert!(!session.join("0001.png").exists());
        assert!(session.join("0002.png").exists() && session.join("0003.png").exists());
        prune_shots(dir.path(), Duration::ZERO, u64::MAX);
        assert!(!session.exists(), "an emptied session directory is removed");
    }

    #[test]
    fn origins_are_normalized_like_the_browser_writes_them() {
        assert_eq!(
            normalize_origin("https://Staging.Example.com").as_deref(),
            Some("https://staging.example.com")
        );
        assert_eq!(
            normalize_origin("https://example.com:443/").as_deref(),
            Some("https://example.com")
        );
        assert_eq!(
            normalize_origin("http://10.0.0.5:3000").as_deref(),
            Some("http://10.0.0.5:3000")
        );
        assert_eq!(normalize_origin("*").as_deref(), Some("*"));
        for bad in [
            "file:///etc",
            "example.com",
            "https://example.com/app",
            "https://u:p@example.com",
            "ftp://x",
        ] {
            assert_eq!(normalize_origin(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_driver_is_embedded() {
        assert!(DRIVER.contains("launchPersistentContext"));
        assert!(DRIVER.contains("allowedUrl"));
        assert!(DRIVER.contains("async handoff(input)"));
        assert!(DRIVER.contains("async handoff_status(input)"));
    }

    /// The driver's helpers (redaction, sign-in callbacks) have Node tests; skipped without Node.
    #[test]
    fn the_drivers_own_tests_pass() {
        let Some(node) = node_binary() else {
            println!("skipped: no Node.js");
            return;
        };
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/browser");
        let output = Command::new(node)
            .args(["--test", "driver.test.mjs"])
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
    }

    #[test]
    fn a_handoff_needs_a_display_only_on_linux() {
        if !cfg!(target_os = "linux") {
            assert!(ensure_display().is_ok());
            assert!(display_fallback().is_empty());
        }
    }
}
