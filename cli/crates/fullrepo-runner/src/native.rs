//! Native backend (S3.1): the device's own environment, not a sandbox.
//!
//! A workspace of a native runner is a *session* on a directory its owner shared
//! (`fr agent share`). Nothing is copied: file tools act on the directory itself, without following
//! symbolic links (the same `fsops` as the sandbox helper), and commands run as the OS account that
//! runs the agent, with that account's permissions. Ending a session never deletes files.
//!
//! Commands run under a detached supervisor process (`__fullrepo_supervise`) that writes their
//! output to a spool directory on the device and their exit status to a file, so a command outlives
//! an agent restart and its result is recovered afterwards. Interactive (PTY) commands are held by
//! the agent itself and end with it. Nothing is ever started again after an interruption.

use crate::{
    browser::Browsers,
    identity::{self, Config, Project},
    protocol::{
        tool, JobError, ProjectCapability, BATCH_BYTES, LOG_CHUNK_BYTES, MANIFEST_BYTES,
        MAX_FILE_BYTES, NATIVE_BACKEND,
    },
};
use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::Utc;
use fullrepo_sandbox_helper::fsops;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

/// The hidden first argument that turns the agent's executable into a command supervisor.
pub const SUPERVISE_ARG: &str = "__fullrepo_supervise";
/// Open sessions on one device.
pub const MAX_SESSIONS: usize = 16;
/// Output kept on the device per stream of one execution; what is beyond is counted, not kept.
pub const SPOOL_BYTES: u64 = 256 * 1024 * 1024;
/// Spools of finished executions are deleted after this, or earlier when they exceed
/// [`RUNS_BYTES`] together (oldest first).
pub const RUN_RETENTION_SECONDS: u64 = 24 * 3600;
pub const RUNS_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Largest part of a file or an output returned at once.
pub const RANGE_BYTES: u64 = 1024 * 1024;
const POLL: Duration = Duration::from_millis(150);
const KILL_GRACE: Duration = Duration::from_secs(2);
/// Present in the state directory: end every session now (`fr agent end-sessions`).
pub const TERMINATE_REQUEST: &str = "end-sessions";
const SESSIONS_FILE: &str = "sessions.json";
const RUNS_DIR: &str = "runs";
/// Environment variables a command gets from the agent's own environment; everything else it gets
/// only when the request names it. Not a security boundary: files such as `~/.aws` stay readable.
const PASSED_ENV: [&str; 12] = [
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TMPDIR",
    "TZ",
    "SSH_AUTH_SOCK",
    "XDG_RUNTIME_DIR",
];

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

fn internal(error: impl std::fmt::Display) -> JobError {
    JobError::new("runner_error", error.to_string())
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Session {
    pub project: String,
    pub expires: i64,
}

/// What the agent records for one execution before it starts (no environment values).
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RunInfo {
    pub job_id: String,
    pub workspace: String,
    pub pty: bool,
    pub log_bytes: u64,
    pub boot: String,
    pub started_ms: i64,
}

/// What the supervisor (or the PTY waiter) writes when the command ended.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ExitInfo {
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub timed_out: bool,
    /// Bytes beyond [`SPOOL_BYTES`], not kept.
    pub dropped: u64,
    pub error: Option<String>,
    pub ended_ms: i64,
}

/// Sent so far, for a recovery after a restart.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct Progress {
    stdout: u64,
    stderr: u64,
    sent: u64,
    truncated: bool,
}

/// What the supervisor reads on standard input: never stored on disk.
#[derive(Deserialize, Serialize)]
struct Spec {
    command: String,
    cwd: PathBuf,
    env: BTreeMap<String, String>,
    timeout_s: u64,
}

/// A command that is running now.
struct Live {
    workspace: String,
    dir: PathBuf,
    /// The process group of the command (its first process); 0 until known.
    pgid: Mutex<i32>,
    pty: Option<Pty>,
}

struct Pty {
    writer: Mutex<Box<dyn Write + Send>>,
    killer: Mutex<Box<dyn portable_pty::ChildKiller + Send + Sync>>,
}

pub struct Native {
    state: PathBuf,
    projects: Mutex<BTreeMap<String, Project>>,
    sessions: Mutex<BTreeMap<String, Session>>,
    live: Mutex<HashMap<String, Arc<Live>>>,
    /// S4: the sessions' browsers.
    browsers: Browsers,
    boot: String,
    /// Set when the agent stops: results produced from then on cannot be delivered, so they stay
    /// unreported for the next agent process.
    stopping: std::sync::atomic::AtomicBool,
}

/// The identity of the current boot: a process ID from before a reboot means nothing.
fn boot_id() -> String {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .map(|text| text.trim().to_owned())
            .unwrap_or_default()
    }
    #[cfg(not(target_os = "linux"))]
    {
        std::process::Command::new("/usr/sbin/sysctl")
            .args(["-n", "kern.boottime"])
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
            .unwrap_or_default()
    }
}

fn alive(pid: i32) -> bool {
    pid > 0
        && (unsafe { libc::kill(pid, 0) } == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM))
}

fn signal_group(pgid: i32, signal: i32) {
    if pgid > 1 {
        unsafe {
            libc::kill(-pgid, signal);
        }
    }
}

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Written completely or not at all.
fn write_json(path: &Path, value: &impl Serialize) -> std::io::Result<()> {
    let temporary = path.with_extension("tmp");
    std::fs::write(&temporary, serde_json::to_vec(value)?)?;
    std::fs::rename(temporary, path)
}

impl Native {
    pub fn new(config: &Config) -> anyhow::Result<Self> {
        let state = config
            .state_dir
            .clone()
            .ok_or_else(|| anyhow::anyhow!("A native runner needs its state directory"))?;
        let runs = state.join(RUNS_DIR);
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&runs)?;
        let sessions = read_json(&state.join(SESSIONS_FILE)).unwrap_or_default();
        Ok(Self {
            browsers: Browsers::new(&state),
            state,
            projects: Mutex::new(config.projects.clone()),
            sessions: Mutex::new(sessions),
            live: Mutex::default(),
            boot: boot_id(),
            stopping: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// Reported when connecting: the backend, the platform, which restrictions are enforced
    /// (none: native execution is not a sandbox) and the shared projects.
    pub fn capabilities(&self) -> Vec<String> {
        let mut list = vec![
            NATIVE_BACKEND.to_owned(),
            format!("os:{}", std::env::consts::OS),
            "restriction:none".to_owned(),
        ];
        list.extend(tool::NATIVE.map(String::from));
        list.push(tool::BROWSER_HANDOFF.to_owned());
        list.push(tool::BROWSER_ARTIFACT.to_owned());
        for (name, project) in lock(&self.projects).iter() {
            list.push(
                ProjectCapability {
                    name: name.clone(),
                    repository: project.repository.clone(),
                    write: project.write,
                    exec: project.exec,
                    pty: project.exec && project.pty,
                    browser: project.browser,
                }
                .encode(),
            );
        }
        list
    }

    /// Re-reads the shared projects; `true` when they changed (the agent then reconnects to
    /// report them). Sessions of a project that was removed or changed end.
    pub fn reload(&self) -> bool {
        let Ok(text) = std::fs::read(self.state.join("config.json")) else {
            return false;
        };
        let Ok(config) = serde_json::from_slice::<Config>(&text) else {
            return false;
        };
        let mut projects = lock(&self.projects);
        if *projects == config.projects {
            return false;
        }
        let gone: Vec<String> = projects
            .iter()
            .filter(|(name, project)| config.projects.get(*name) != Some(project))
            .map(|(name, _)| name.clone())
            .collect();
        *projects = config.projects;
        drop(projects);
        let ended: Vec<String> = lock(&self.sessions)
            .iter()
            .filter(|(_, session)| gone.contains(&session.project))
            .map(|(id, _)| id.clone())
            .collect();
        for id in ended {
            self.end_session(&id);
        }
        true
    }

    fn save_sessions(&self) {
        let sessions = lock(&self.sessions).clone();
        let _ = identity::write_private(
            &self.state.join(SESSIONS_FILE),
            &serde_json::to_vec(&sessions).unwrap_or_default(),
            true,
        );
    }

    fn session(&self, id: &str) -> Result<(Session, Project), JobError> {
        let session = lock(&self.sessions)
            .get(id)
            .cloned()
            .filter(|session| session.expires > Utc::now().timestamp())
            .ok_or_else(|| {
                JobError::new("workspace_not_found", "No such session on this device")
            })?;
        let project = lock(&self.projects)
            .get(&session.project)
            .cloned()
            .ok_or_else(|| {
                JobError::new("workspace_not_found", "The project is no longer shared")
            })?;
        Ok((session, project))
    }

    /// Kills what runs in a session, closes its browser and forgets it. Its files stay.
    pub fn end_session(&self, id: &str) {
        self.browsers.close(id);
        let runs: Vec<Arc<Live>> = lock(&self.live)
            .values()
            .filter(|live| live.workspace == id)
            .cloned()
            .collect();
        for live in runs {
            let _ = std::fs::write(live.dir.join("ended"), b"");
            kill(&live, libc::SIGKILL);
        }
        if lock(&self.sessions).remove(id).is_some() {
            self.save_sessions();
        }
    }

    pub fn session_ids(&self) -> Vec<String> {
        lock(&self.sessions).keys().cloned().collect()
    }

    /// Sessions with a running command.
    pub fn busy(&self) -> Vec<String> {
        lock(&self.live)
            .values()
            .map(|live| live.workspace.clone())
            .collect()
    }

    /// Ends expired sessions, deletes old spools; `true` when the owner asked to end every
    /// session on this device.
    pub fn reap(&self) -> bool {
        let now = Utc::now().timestamp();
        let expired: Vec<String> = lock(&self.sessions)
            .iter()
            .filter(|(_, session)| session.expires <= now)
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired {
            tracing::info!(session = id, "expired session ended");
            self.end_session(&id);
        }
        self.prune_runs();
        self.browsers.reap();
        let request = self.state.join(TERMINATE_REQUEST);
        if request.exists() {
            let _ = std::fs::remove_file(&request);
            for id in self.session_ids() {
                self.end_session(&id);
            }
            tracing::info!("every session ended on request of the device's owner");
            return true;
        }
        false
    }

    /// Kills every running command; `interrupted` marks them for the report after a restart.
    pub fn stop_all(&self) {
        self.stopping
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.browsers.close_all();
        let runs: Vec<Arc<Live>> = lock(&self.live).values().cloned().collect();
        for live in runs {
            let _ = std::fs::write(live.dir.join("interrupted"), b"");
            kill(&live, libc::SIGKILL);
        }
    }

    fn prune_runs(&self) {
        let Ok(entries) = std::fs::read_dir(self.state.join(RUNS_DIR)) else {
            return;
        };
        let live: Vec<PathBuf> = lock(&self.live)
            .values()
            .map(|live| live.dir.clone())
            .collect();
        let mut finished: Vec<(std::time::SystemTime, u64, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let dir = entry.path();
            if live.contains(&dir) || !dir.join("reported").exists() {
                continue;
            }
            let modified = std::fs::metadata(dir.join("reported"))
                .and_then(|metadata| metadata.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            let size = ["stdout", "stderr"]
                .iter()
                .filter_map(|name| std::fs::metadata(dir.join(name)).ok())
                .map(|metadata| metadata.len())
                .sum();
            finished.push((modified, size, dir));
        }
        finished.sort();
        let mut total: u64 = finished.iter().map(|(_, size, _)| size).sum();
        for (modified, size, dir) in finished {
            let old = modified
                .elapsed()
                .is_ok_and(|age| age.as_secs() > RUN_RETENTION_SECONDS);
            if old || total > RUNS_BYTES {
                let _ = std::fs::remove_dir_all(&dir);
                total = total.saturating_sub(size);
            }
        }
    }

    // ------------------------------------------------------------------ jobs

    pub fn create(&self, input: &Value) -> Result<Value, JobError> {
        let id = input["workspace_id"]
            .as_str()
            .ok_or_else(|| JobError::new("invalid_input", "workspace_id is required"))?;
        let name = input["project"].as_str().unwrap_or_default();
        let project = lock(&self.projects).get(name).cloned().ok_or_else(|| {
            JobError::new(
                "unknown_project",
                format!("No project {name:?} is shared on this device"),
            )
        })?;
        // The server checks this too; the device decides for its own directories.
        if input["repository"].as_str() != Some(project.repository.as_str()) {
            return Err(JobError::new(
                "unknown_project",
                "The project is shared for another repository",
            ));
        }
        if !project.path.is_dir() {
            return Err(JobError::new(
                "workspace_missing",
                "The shared directory no longer exists",
            ));
        }
        let ttl = input["ttl_s"]
            .as_i64()
            .unwrap_or(3600)
            .clamp(60, 7 * 86_400);
        {
            let mut sessions = lock(&self.sessions);
            if !sessions.contains_key(id) && sessions.len() >= MAX_SESSIONS {
                return Err(JobError::new(
                    "runner_full",
                    format!("At most {MAX_SESSIONS} sessions on this device"),
                ));
            }
            sessions.insert(
                id.to_owned(),
                Session {
                    project: name.to_owned(),
                    expires: Utc::now().timestamp() + ttl,
                },
            );
        }
        self.save_sessions();
        Ok(
            json!({"limits":{},"project":{"name":name,"write":project.write,"exec":project.exec,
            "pty":project.exec && project.pty,"browser":project.browser},"localHead":local_head(&project.path)}),
        )
    }

    /// Forgets sessions the server no longer knows. Never deletes files.
    pub fn reconcile(&self, keep: &[String]) -> Value {
        let mut removed = Vec::new();
        for id in self.session_ids() {
            if !keep.contains(&id) {
                self.end_session(&id);
                removed.push(id);
            }
        }
        json!({"removed":removed,"present":self.session_ids()})
    }

    /// A file tool on the session's directory.
    pub fn files(&self, tool_name: &str, input: &Value) -> Result<Value, JobError> {
        let id = input["worktree_id"].as_str().unwrap_or_default();
        let (_, project) = self.session(id)?;
        let writes = matches!(
            tool_name,
            tool::WRITE | tool::DELETE | tool::UNPACK | tool::MOVE
        );
        if writes && !project.write {
            return Err(JobError::new(
                "not_authorized",
                "The device's owner shared this project read-only",
            ));
        }
        let mut request = match tool_name {
            tool::READ_RANGE => {
                let mut request = json!({"op":"read_range","path":input["path"],
                    "offset":input["offset"].as_u64().unwrap_or(0),
                    "length":input["length"].as_u64().unwrap_or(RANGE_BYTES).min(RANGE_BYTES)});
                request["whole_hash"] = json!(input["whole_hash"] == true);
                request
            }
            other => helper_request(other, input)?,
        };
        request["root"] = json!(project.path.to_string_lossy());
        fsops::answer(&request).map_err(|fail| JobError::new(fail.code, fail.message))
    }

    /// Input or a signal for a running execution of this session.
    pub fn input(&self, input: &Value) -> Result<Value, JobError> {
        let workspace = input["worktree_id"].as_str().unwrap_or_default();
        self.session(workspace)?;
        let execution = input["execution_id"].as_str().unwrap_or_default();
        let live = lock(&self.live)
            .get(execution)
            .cloned()
            .filter(|live| live.workspace == workspace)
            .ok_or_else(|| JobError::new("not_running", "The execution is not running"))?;
        let data = input["data"].as_str().unwrap_or_default();
        let signal = input["signal"].as_str().unwrap_or_default();
        if !data.is_empty() {
            let pty = live.pty.as_ref().ok_or_else(|| {
                JobError::new(
                    "no_terminal",
                    "Only an execution started with pty=true takes input",
                )
            })?;
            let mut writer = lock(&pty.writer);
            writer
                .write_all(data.as_bytes())
                .and_then(|()| writer.flush())
                .map_err(internal)?;
        }
        match (signal, &live.pty) {
            ("", _) => {}
            // Ctrl-C through the terminal reaches its foreground program, as typed.
            ("interrupt", Some(pty)) => {
                let _ = lock(&pty.writer).write_all(b"\x03");
                let _ = lock(&pty.writer).flush();
            }
            ("interrupt", None) => signal_group(*lock(&live.pgid), libc::SIGINT),
            ("eof", Some(pty)) => {
                let _ = lock(&pty.writer).write_all(b"\x04");
                let _ = lock(&pty.writer).flush();
            }
            ("terminate", _) => signal_group(*lock(&live.pgid), libc::SIGTERM),
            ("kill", _) => kill(&live, libc::SIGKILL),
            (other, _) => {
                return Err(JobError::new(
                    "invalid_input",
                    format!("Unknown signal {other:?}: use interrupt, eof, terminate or kill"),
                ))
            }
        }
        Ok(
            json!({"executionId":execution,"bytes":data.len(),"signal":(!signal.is_empty()).then_some(signal)}),
        )
    }

    /// S4: one operation in the session's browser (see `browser`), where the device's owner
    /// allowed a browser for the project.
    pub async fn browser(&self, input: &Value) -> Result<Value, JobError> {
        let id = input["worktree_id"].as_str().unwrap_or_default();
        let (session, project) = self.session(id)?;
        if !project.browser {
            return Err(JobError::new(
                "not_authorized",
                "The device's owner did not allow a browser for this project (fr agent share --allow-browser)",
            ));
        }
        let mut request = input.clone();
        if let Some(fields) = request.as_object_mut() {
            for signed in ["worktree_id", "runner_id", "owner"] {
                fields.remove(signed);
            }
        }
        self.browsers
            .call(id, &session.project, &project, request)
            .await
    }

    /// A range of an execution's output as kept on the device.
    pub fn output(&self, input: &Value) -> Result<Value, JobError> {
        let workspace = input["worktree_id"].as_str().unwrap_or_default();
        self.session(workspace)?;
        let execution = input["execution_id"].as_str().unwrap_or_default();
        if !crate::protocol::valid_id(execution, "job") {
            return Err(JobError::new("invalid_input", "execution_id"));
        }
        let dir = self.state.join(RUNS_DIR).join(execution);
        let info: RunInfo = read_json(&dir.join("run.json"))
            .filter(|info: &RunInfo| info.workspace == workspace)
            .ok_or_else(|| {
                JobError::new(
                    "output_not_found",
                    "No output of this execution is kept on the device (deleted after 24 hours)",
                )
            })?;
        let stream = match input["stream"].as_str().unwrap_or("stdout") {
            "stderr" if !info.pty => "stderr",
            _ => "stdout",
        };
        let offset = input["offset"].as_u64().unwrap_or(0);
        let length = input["length"]
            .as_u64()
            .unwrap_or(RANGE_BYTES)
            .min(RANGE_BYTES);
        let mut bytes = Vec::new();
        let size = match std::fs::File::open(dir.join(stream)) {
            Ok(mut file) => {
                let size = file.metadata().map_err(internal)?.len();
                file.seek(SeekFrom::Start(offset.min(size)))
                    .map_err(internal)?;
                file.take(length)
                    .read_to_end(&mut bytes)
                    .map_err(internal)?;
                size
            }
            Err(_) => 0,
        };
        let exit: Option<ExitInfo> = read_json(&dir.join("exit.json"));
        Ok(
            json!({"executionId":execution,"stream":stream,"offset":offset.min(size),
            "length":bytes.len(),"size":size,"eof":offset.min(size) + bytes.len() as u64 >= size,
            "complete":exit.is_some(),"dropped":exit.map_or(0, |exit| exit.dropped),
            "content":STANDARD.encode(&bytes)}),
        )
    }

    /// Starts a command and follows it to its end.
    pub async fn exec(
        &self,
        job_id: &str,
        input: &Value,
        cancel: &CancellationToken,
        log: impl Fn(&'static str, String),
    ) -> Result<Value, JobError> {
        let workspace = input["worktree_id"].as_str().unwrap_or_default();
        let (_, project) = self.session(workspace)?;
        let pty = input["pty"] == true;
        if !project.exec {
            return Err(JobError::new(
                "not_authorized",
                "Native execution is off for this project; the device's owner allows it with fr agent share --allow-exec",
            ));
        }
        if pty && !project.pty {
            return Err(JobError::new(
                "not_authorized",
                "Interactive terminals are off for this project; the device's owner allows them with fr agent share --allow-pty",
            ));
        }
        let command = input["command"]
            .as_str()
            .ok_or_else(|| JobError::new("invalid_input", "command is required"))?;
        let cwd = input["cwd"].as_str().unwrap_or_default();
        // Reached without following links, as the file tools do; the command itself may go anywhere.
        let root = project.path.to_string_lossy().into_owned();
        fsops::Root::open(&root)
            .and_then(|root| root.directory(cwd))
            .map_err(|fail| {
                JobError::new(
                    "invalid_working_directory",
                    format!("{cwd}: {}", fail.message),
                )
            })?;
        let mut env: BTreeMap<String, String> = PASSED_ENV
            .iter()
            .filter_map(|name| Some((name.to_string(), std::env::var(name).ok()?)))
            .collect();
        env.insert(
            "TERM".into(),
            if pty { "xterm-256color" } else { "dumb" }.into(),
        );
        env.insert("FULLREPO_SESSION".into(), workspace.into());
        for (name, value) in input["env"].as_object().into_iter().flatten() {
            env.insert(name.clone(), value.as_str().unwrap_or_default().to_owned());
        }
        let spec = Spec {
            command: command.to_owned(),
            cwd: if cwd.is_empty() {
                project.path.clone()
            } else {
                project.path.join(cwd)
            },
            env,
            timeout_s: input["timeout_s"].as_u64().unwrap_or(600).max(1),
        };
        let dir = self.state.join(RUNS_DIR).join(job_id);
        std::fs::create_dir(&dir).map_err(internal)?;
        let info = RunInfo {
            job_id: job_id.to_owned(),
            workspace: workspace.to_owned(),
            pty,
            log_bytes: input["log_bytes"].as_u64().unwrap_or(1 << 20),
            boot: self.boot.clone(),
            started_ms: now_ms(),
        };
        write_json(&dir.join("run.json"), &info).map_err(internal)?;
        let live = Arc::new(if pty {
            start_pty(&spec, &dir, workspace).map_err(|error| {
                JobError::new(
                    "cannot_start",
                    format!("The terminal could not be started: {error}"),
                )
            })?
        } else {
            start_supervisor(&spec, &dir).map_err(|error| {
                JobError::new(
                    "cannot_start",
                    format!("The command could not be started: {error}"),
                )
            })?;
            Live {
                workspace: workspace.to_owned(),
                dir: dir.clone(),
                pgid: Mutex::new(0),
                pty: None,
            }
        });
        lock(&self.live).insert(job_id.to_owned(), live.clone());
        let result = self
            .follow(&live, &info, Progress::default(), false, cancel, log)
            .await;
        lock(&self.live).remove(job_id);
        result
    }

    /// Executions of an earlier agent process that were not reported: each one is followed again
    /// (`Some`), or reported as interrupted or lost.
    pub fn recoverable(&self) -> Vec<RunInfo> {
        let Ok(entries) = std::fs::read_dir(self.state.join(RUNS_DIR)) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter(|entry| !entry.path().join("reported").exists())
            .filter_map(|entry| read_json::<RunInfo>(&entry.path().join("run.json")))
            .collect()
    }

    /// Follows an execution an earlier agent process started.
    pub async fn resume(
        &self,
        info: &RunInfo,
        cancel: &CancellationToken,
        log: impl Fn(&'static str, String),
    ) -> Result<Value, JobError> {
        let dir = self.state.join(RUNS_DIR).join(&info.job_id);
        let exit: Option<ExitInfo> = read_json(&dir.join("exit.json"));
        let interrupted = dir.join("interrupted").exists();
        let pgid: i32 = std::fs::read_to_string(dir.join("pgid"))
            .ok()
            .and_then(|text| text.trim().parse().ok())
            .unwrap_or(0);
        let supervisor: i32 = std::fs::read_to_string(dir.join("supervisor"))
            .ok()
            .and_then(|text| text.trim().parse().ok())
            .unwrap_or(0);
        let same_boot = info.boot == self.boot && !self.boot.is_empty();
        if exit.is_none() {
            if info.pty {
                return Err(JobError::new(
                    "interrupted",
                    "The agent restarted; an interactive terminal does not survive that. The command was not repeated",
                ));
            }
            if interrupted {
                return Err(JobError::new(
                    "interrupted",
                    "The agent was stopped on the device while the command ran. It was not repeated",
                ));
            }
            if !same_boot || !alive(supervisor) {
                return Err(JobError::new(
                    "lost",
                    "The command ended without a recorded exit (the device restarted or it was killed). It was not repeated",
                ));
            }
        }
        let live = Arc::new(Live {
            workspace: info.workspace.clone(),
            dir: dir.clone(),
            pgid: Mutex::new(pgid),
            pty: None,
        });
        lock(&self.live).insert(info.job_id.clone(), live.clone());
        let progress = read_json(&dir.join("progress.json")).unwrap_or_default();
        let result = self.follow(&live, info, progress, true, cancel, log).await;
        lock(&self.live).remove(&info.job_id);
        result
    }

    /// Marks an execution's result as handed to the connection: it is not reported again.
    pub fn reported(&self, job_id: &str) {
        if self.stopping.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let dir = self.state.join(RUNS_DIR).join(job_id);
        if dir.is_dir() {
            let _ = std::fs::write(dir.join("reported"), b"");
        }
    }

    /// Sends new output until the command ends; kills it on cancellation.
    async fn follow(
        &self,
        live: &Live,
        info: &RunInfo,
        mut progress: Progress,
        recovered: bool,
        cancel: &CancellationToken,
        log: impl Fn(&'static str, String),
    ) -> Result<Value, JobError> {
        let streams: &[&'static str] = if info.pty {
            &["stdout"]
        } else {
            &["stdout", "stderr"]
        };
        let mut pending: HashMap<&'static str, Vec<u8>> = HashMap::new();
        let mut cancelled_at: Option<tokio::time::Instant> = None;
        loop {
            if *lock(&live.pgid) == 0 {
                if let Some(pgid) = std::fs::read_to_string(live.dir.join("pgid"))
                    .ok()
                    .and_then(|text| text.trim().parse().ok())
                {
                    *lock(&live.pgid) = pgid;
                }
            }
            // Read the exit status first: output written before it is then complete.
            let exit: Option<ExitInfo> = read_json(&live.dir.join("exit.json"));
            let mut more = false;
            for stream in streams {
                let offset = if *stream == "stdout" {
                    progress.stdout
                } else {
                    progress.stderr
                };
                let mut chunk = Vec::new();
                if let Ok(mut file) = std::fs::File::open(live.dir.join(stream)) {
                    let _ = file.seek(SeekFrom::Start(offset));
                    let _ = file.take(256 * 1024).read_to_end(&mut chunk);
                }
                if chunk.is_empty() {
                    continue;
                }
                more = more || chunk.len() == 256 * 1024;
                if *stream == "stdout" {
                    progress.stdout += chunk.len() as u64;
                } else {
                    progress.stderr += chunk.len() as u64;
                }
                let buffer = pending.entry(stream).or_default();
                buffer.extend_from_slice(&chunk);
                let text = take_text(buffer, exit.is_some() && !more);
                for part in split(&text, LOG_CHUNK_BYTES) {
                    if progress.sent + part.len() as u64 > info.log_bytes {
                        progress.truncated = true;
                        continue;
                    }
                    progress.sent += part.len() as u64;
                    log(stream, part.to_owned());
                }
            }
            let _ = write_json(&live.dir.join("progress.json"), &progress);
            if let Some(exit) = exit.filter(|_| !more) {
                for (stream, buffer) in pending.iter_mut() {
                    let text = String::from_utf8_lossy(buffer).into_owned();
                    buffer.clear();
                    for part in split(&text, LOG_CHUNK_BYTES) {
                        if progress.sent + part.len() as u64 <= info.log_bytes {
                            progress.sent += part.len() as u64;
                            log(stream, part.to_owned());
                        } else {
                            progress.truncated = true;
                        }
                    }
                }
                let duration = exit.ended_ms.saturating_sub(info.started_ms);
                let output = json!({"output":{"stdoutBytes":progress.stdout,"stderrBytes":progress.stderr,
                    "dropped":exit.dropped,"keptOnDevice":true}});
                if cancelled_at.is_some() || cancel.is_cancelled() {
                    return Err(JobError::new("cancelled", "The execution was cancelled"));
                }
                if live.dir.join("ended").exists() {
                    return Err(JobError::new(
                        "cancelled",
                        "The session ended on the device (its owner, an unshared project or its expiry)",
                    ));
                }
                if live.dir.join("interrupted").exists() {
                    return Err(JobError::new(
                        "interrupted",
                        "The agent was stopped on the device while the command ran. It was not repeated",
                    ));
                }
                if exit.timed_out {
                    return Err(JobError::new(
                        "timeout",
                        "The command ran out of time and was stopped",
                    ));
                }
                if let Some(error) = exit.error {
                    return Err(JobError::new("cannot_start", error));
                }
                let mut result = output;
                result["exit_code"] = json!(exit
                    .exit_code
                    .or(exit.signal.map(|signal| 128 + signal))
                    .unwrap_or(-1));
                result["signal"] = json!(exit.signal);
                result["duration_ms"] = json!(duration);
                result["log_truncated"] = json!(progress.truncated || exit.dropped > 0);
                result["recovered"] = json!(recovered);
                return Ok(result);
            }
            if cancel.is_cancelled() && cancelled_at.is_none() {
                cancelled_at = Some(tokio::time::Instant::now());
                kill(live, libc::SIGTERM);
            }
            if let Some(at) = cancelled_at {
                if at.elapsed() > KILL_GRACE {
                    kill(live, libc::SIGKILL);
                }
                if at.elapsed() > Duration::from_secs(15) {
                    return Err(JobError::new("cancelled", "The execution was cancelled"));
                }
            }
            if !more {
                tokio::time::sleep(POLL).await;
            }
        }
    }
}

/// The text of `buffer` up to its last complete character; `all`: everything, invalid bytes
/// replaced.
fn take_text(buffer: &mut Vec<u8>, all: bool) -> String {
    let cut = if all {
        buffer.len()
    } else {
        match std::str::from_utf8(buffer) {
            Ok(_) => buffer.len(),
            Err(error) if error.error_len().is_none() => error.valid_up_to(),
            Err(_) => buffer.len(),
        }
    };
    let text = String::from_utf8_lossy(&buffer[..cut]).into_owned();
    buffer.drain(..cut);
    text
}

/// Parts of at most `limit` bytes, cut at character boundaries.
fn split(text: &str, limit: usize) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let mut end = rest.len().min(limit);
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        parts.push(&rest[..end]);
        rest = &rest[end..];
    }
    parts
}

fn kill(live: &Live, signal: i32) {
    if let Some(pty) = &live.pty {
        if signal == libc::SIGKILL {
            let _ = lock(&pty.killer).kill();
        }
    }
    signal_group(*lock(&live.pgid), signal);
}

/// The commit a FullRepo checkout in `path` is on, if it is one.
fn local_head(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path.join(".fullrepo/HEAD")).ok()?;
    let text = text.trim();
    let commit = match text.strip_prefix("ref:").map(str::trim) {
        Some(reference) => {
            reference.strip_prefix("refs/heads/")?;
            fullrepo_sandbox_helper::fsops::parts(reference).ok()?;
            std::fs::read_to_string(path.join(".fullrepo").join(reference)).ok()?
        }
        None => text.to_owned(),
    };
    let commit = commit.trim();
    (commit.len() >= 40 && commit.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| commit.to_owned())
}

fn start_supervisor(spec: &Spec, dir: &Path) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command
        .arg(SUPERVISE_ARG)
        .arg(dir)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // Its own session: a signal to the agent or its terminal does not reach it.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn()?;
    std::fs::write(dir.join("supervisor"), child.id().to_string())?;
    let mut stdin = child.stdin.take().expect("piped");
    stdin.write_all(&serde_json::to_vec(spec)?)?;
    drop(stdin);
    // Reaped by a thread so it does not linger as a zombie while the agent runs.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn start_pty(spec: &Spec, dir: &Path, workspace: &str) -> anyhow::Result<Live> {
    use portable_pty::{CommandBuilder, PtySize};
    let pair = portable_pty::native_pty_system().openpty(PtySize {
        rows: 40,
        cols: 120,
        pixel_width: 0,
        pixel_height: 0,
    })?;
    let mut command = CommandBuilder::new("/bin/sh");
    command.arg("-c");
    command.arg(&spec.command);
    command.cwd(&spec.cwd);
    command.env_clear();
    for (name, value) in &spec.env {
        command.env(name, value);
    }
    let mut child = pair.slave.spawn_command(command)?;
    drop(pair.slave);
    let pgid = child.process_id().map_or(0, |pid| pid as i32);
    std::fs::write(dir.join("pgid"), pgid.to_string())?;
    let mut reader = pair.master.try_clone_reader()?;
    let writer = pair.master.take_writer()?;
    let killer = child.clone_killer();
    let out = std::fs::OpenOptions::new()
        .create_new(true)
        .append(true)
        .open(dir.join("stdout"))?;
    let copier = std::thread::spawn(move || copy_capped(&mut reader, out));
    let dir_path = dir.to_owned();
    let dir = dir.to_owned();
    let timeout = Duration::from_secs(spec.timeout_s);
    let master = pair.master;
    std::thread::spawn(move || {
        let started = std::time::Instant::now();
        let mut timed_out = false;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) => {}
                Err(_) => break None,
            }
            if started.elapsed() > timeout && !timed_out {
                timed_out = true;
                signal_group(pgid, libc::SIGKILL);
                let _ = child.kill();
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        // Whatever it left in the terminal's process group ends with it.
        signal_group(pgid, libc::SIGKILL);
        drop(master);
        let dropped = copier.join().unwrap_or(0);
        let exit = ExitInfo {
            exit_code: status.as_ref().map(|status| status.exit_code() as i32),
            signal: None,
            timed_out,
            dropped,
            error: None,
            ended_ms: now_ms(),
        };
        let _ = write_json(&dir.join("exit.json"), &exit);
    });
    Ok(Live {
        workspace: workspace.to_owned(),
        dir: dir_path,
        pgid: Mutex::new(pgid),
        pty: Some(Pty {
            writer: Mutex::new(writer),
            killer: Mutex::new(killer),
        }),
    })
}

/// Copies into `out` up to [`SPOOL_BYTES`]; returns the bytes beyond, which are read and dropped.
fn copy_capped(reader: &mut dyn Read, mut out: std::fs::File) -> u64 {
    let mut buffer = vec![0; 64 * 1024];
    let (mut kept, mut dropped) = (0u64, 0u64);
    loop {
        let size = match reader.read(&mut buffer) {
            Ok(0) | Err(_) => return dropped,
            Ok(size) => size,
        };
        let room = SPOOL_BYTES.saturating_sub(kept).min(size as u64) as usize;
        if room > 0 && out.write_all(&buffer[..room]).is_err() {
            dropped += room as u64;
        } else {
            kept += room as u64;
        }
        dropped += (size - room) as u64;
    }
}

/// The supervisor process: runs one command in its own process group, writes its output to the
/// spool and its exit status to `exit.json`, enforces the time limit and kills what the command
/// left in its group. Detached from the agent, so it survives an agent restart.
pub fn supervise(dir: &Path) -> i32 {
    unsafe {
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
    }
    let finish = |exit: ExitInfo| {
        let _ = write_json(&dir.join("exit.json"), &exit);
    };
    let mut input = Vec::new();
    let spec: Spec = match std::io::stdin()
        .take(4 << 20)
        .read_to_end(&mut input)
        .map_err(|error| error.to_string())
        .and_then(|_| serde_json::from_slice(&input).map_err(|error| error.to_string()))
    {
        Ok(spec) => spec,
        Err(error) => {
            finish(ExitInfo {
                error: Some(format!("Invalid request: {error}")),
                ended_ms: now_ms(),
                ..ExitInfo::default()
            });
            return 2;
        }
    };
    let open = |name: &str| {
        std::fs::OpenOptions::new()
            .create_new(true)
            .append(true)
            .open(dir.join(name))
    };
    let (Ok(stdout), Ok(stderr)) = (open("stdout"), open("stderr")) else {
        return 2;
    };
    use std::os::unix::process::CommandExt;
    let mut command = std::process::Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(&spec.command)
        .current_dir(&spec.cwd)
        .env_clear()
        .envs(&spec.env)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .process_group(0);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            finish(ExitInfo {
                error: Some(error.to_string()),
                ended_ms: now_ms(),
                ..ExitInfo::default()
            });
            return 2;
        }
    };
    let pgid = child.id() as i32;
    let _ = std::fs::write(dir.join("pgid"), pgid.to_string());
    let (done, finished) = std::sync::mpsc::channel();
    for (mut pipe, out) in [
        (
            Box::new(child.stdout.take().expect("piped")) as Box<dyn Read + Send>,
            stdout,
        ),
        (Box::new(child.stderr.take().expect("piped")), stderr),
    ] {
        let done = done.clone();
        std::thread::spawn(move || {
            let _ = done.send(copy_capped(&mut pipe, out));
        });
    }
    let started = std::time::Instant::now();
    let timeout = Duration::from_secs(spec.timeout_s);
    let mut timed_out = false;
    let mut term_at: Option<std::time::Instant> = None;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(_) => break None,
        }
        if started.elapsed() > timeout && term_at.is_none() {
            timed_out = true;
            term_at = Some(std::time::Instant::now());
            signal_group(pgid, libc::SIGTERM);
        }
        if term_at.is_some_and(|at| at.elapsed() > KILL_GRACE) {
            signal_group(pgid, libc::SIGKILL);
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    // Nothing of the command keeps running unobserved.
    signal_group(pgid, libc::SIGKILL);
    let mut dropped = 0;
    for _ in 0..2 {
        // A process that left the group may hold a pipe open: do not wait for it forever.
        match finished.recv_timeout(Duration::from_secs(2)) {
            Ok(bytes) => dropped += bytes,
            Err(_) => break,
        }
    }
    use std::os::unix::process::ExitStatusExt;
    finish(ExitInfo {
        exit_code: status.and_then(|status| status.code()),
        signal: status.and_then(|status| status.signal()),
        timed_out,
        dropped,
        error: None,
        ended_ms: now_ms(),
    });
    0
}

/// The helper request of a file tool: only the fields that tool uses, with the runner's limits.
pub fn helper_request(tool_name: &str, input: &Value) -> Result<Value, JobError> {
    let pick = |op: &str, keys: &[&str]| {
        let mut request = json!({"op":op});
        for key in keys {
            if let Some(value) = input.get(*key).filter(|value| !value.is_null()) {
                request[*key] = value.clone();
            }
        }
        request
    };
    let mut request = match tool_name {
        tool::READ => pick("read", &["path"]),
        tool::WRITE => {
            let content = input["content"].as_str().unwrap_or_default();
            if content.len() > MAX_FILE_BYTES {
                return Err(JobError::new("file_too_large", "The content is too large"));
            }
            pick("write", &["path", "content", "expected_sha256"])
        }
        tool::DELETE => pick("delete", &["path", "expected_sha256"]),
        tool::MOVE => pick("move", &["path", "to", "expected_sha256"]),
        tool::LIST => pick("list", &["path", "depth", "max_entries"]),
        tool::SEARCH => pick(
            "search",
            &[
                "query",
                "regex",
                "ignore_case",
                "path",
                "glob",
                "max_results",
            ],
        ),
        tool::MANIFEST => json!({"op":"manifest","max_bytes":MANIFEST_BYTES}),
        tool::HASH => pick("hash", &["paths"]),
        tool::READ_MANY => {
            let mut request = pick("read_many", &["paths"]);
            request["limit"] = json!(BATCH_BYTES);
            request["max_bytes"] = json!(BATCH_BYTES);
            request
        }
        tool::UNPACK => {
            let files = input["files"].as_array().map_or(0, Vec::len);
            if files == 0 || files > 10_000 {
                return Err(JobError::new("invalid_input", "files: 1 to 10000 entries"));
            }
            pick("unpack", &["files"])
        }
        other => return Err(JobError::new("unsupported_tool", other)),
    };
    if tool_name == tool::READ {
        request["limit"] = json!(MAX_FILE_BYTES);
    }
    Ok(request)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_cut_at_character_boundaries() {
        let mut buffer = "aə".as_bytes().to_vec();
        buffer.push(0xc9); // the first byte of another ə
        assert_eq!(take_text(&mut buffer, false), "aə");
        assert_eq!(buffer, [0xc9]);
        buffer.push(0x99);
        assert_eq!(take_text(&mut buffer, false), "ə");
        let text = "ə".repeat(10);
        for part in split(&text, 5) {
            assert!(part.len() <= 5 && !part.is_empty());
        }
        assert_eq!(split(&text, 5).concat(), text);
    }

    #[test]
    fn a_checkout_reports_its_commit() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(local_head(dir.path()), None);
        std::fs::create_dir_all(dir.path().join(".fullrepo/refs/heads")).unwrap();
        std::fs::write(dir.path().join(".fullrepo/HEAD"), "ref: refs/heads/main\n").unwrap();
        let commit = "a".repeat(64);
        std::fs::write(dir.path().join(".fullrepo/refs/heads/main"), &commit).unwrap();
        assert_eq!(local_head(dir.path()), Some(commit));
        std::fs::write(dir.path().join(".fullrepo/HEAD"), "ref: ../../etc/passwd\n").unwrap();
        assert_eq!(local_head(dir.path()), None);
    }
}
