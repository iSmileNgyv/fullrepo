//! `fr agent`: this machine as a native FullRepo runner (S3.1, docs/NATIVE-AGENT.md).
//!
//! The agent connects outbound to FullRepo and runs, on this machine, what authorized AI clients ask
//! through MCP: file operations in the directories its owner shared and, only where the owner allowed
//! it, shell commands. Native execution is trusted, not sandboxed: commands run with this OS
//! account's permissions.

mod autostart;

use anyhow::{bail, ensure, Context};
use clap::{Args, Subcommand};
use fullrepo_remote::device_login::{fetch_config, poll_for_token, start_device_flow, DeviceCode};
use fullrepo_remote::ClientConfig;
use fullrepo_runner::identity::{self, Config, Project};
use fullrepo_runner::native::{self, SUPERVISE_ARG, TERMINATE_REQUEST};
use fullrepo_runner::protocol::valid_project_name;
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Subcommand)]
pub enum AgentCmd {
    /// Register this device with FullRepo (sign-in in the browser), or change its repositories
    Setup(SetupArgs),
    /// Share a project directory with your AI clients (files only, unless --allow-exec)
    Share(ShareArgs),
    /// Stop sharing a project directory; its sessions end
    Unshare {
        /// Project name or directory
        project: String,
    },
    /// Start the agent in the background
    Start,
    /// Run the agent in the foreground (for service managers)
    Run,
    /// Stop the agent; commands it runs are interrupted (never repeated)
    Stop,
    /// Restart the agent (for example with a new fr binary); running commands continue, terminals end
    Restart,
    /// Show registration, shared projects, sessions and running commands
    Status {
        #[arg(long)]
        json: bool,
    },
    /// End every session on this device now and stop what they run
    EndSessions,
    /// Start the agent when you log in: on or off
    Autostart {
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
    /// The browser AI clients may use (S4): install Playwright's Chromium for the agent, or check it
    Browser {
        #[command(subcommand)]
        action: BrowserCmd,
    },
}

#[derive(Debug, Subcommand)]
pub enum BrowserCmd {
    /// Install Playwright and a browser engine for the agent (needs Node.js 18 or later and npm)
    Install {
        /// chromium (default), firefox or webkit; repeat for several
        #[arg(long = "engine", value_parser = ["chromium", "firefox", "webkit"])]
        engines: Vec<String>,
    },
    /// Show whether Node.js, Playwright and Chromium are ready
    Status,
}

#[derive(Debug, Args)]
pub struct SetupArgs {
    /// Server base URL; default: the remote of the repository in this directory
    #[arg(long)]
    pub server: Option<String>,
    /// Device name shown to you and your AI clients; default: this machine's host name
    #[arg(long)]
    pub name: Option<String>,
    /// Repository whose AI clients may use this device (repeat); default: this directory's
    #[arg(long = "repository")]
    pub repositories: Vec<String>,
    /// Do not try to open the sign-in page in a browser
    #[arg(long)]
    pub no_browser: bool,
}

#[derive(Debug, Args)]
pub struct ShareArgs {
    /// Directory to share; default: the current one
    pub dir: Option<PathBuf>,
    /// Name AI clients use for it; default: the directory's name
    #[arg(long)]
    pub name: Option<String>,
    /// Repository whose authorization covers it; default: the checkout's own repository
    #[arg(long)]
    pub repository: Option<String>,
    /// Files can be read but not changed
    #[arg(long)]
    pub read_only: bool,
    /// Allow native shell commands, with this OS account's permissions (not a sandbox)
    #[arg(long)]
    pub allow_exec: bool,
    /// Also allow interactive terminals (implies --allow-exec)
    #[arg(long)]
    pub allow_pty: bool,
    /// Allow a browser on this device for AI clients (local addresses only, unless --browser-origin)
    #[arg(long)]
    pub allow_browser: bool,
    /// An origin the browser may open besides loopback, such as https://staging.example.com (repeat;
    /// implies --allow-browser; * allows any)
    #[arg(long = "browser-origin")]
    pub browser_origins: Vec<String>,
}

/// Where the agent keeps its key, configuration, sessions and command output.
pub fn state_dir() -> anyhow::Result<PathBuf> {
    if let Some(dir) = std::env::var_os("FULLREPO_AGENT_HOME") {
        return Ok(PathBuf::from(dir));
    }
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home).join(".fullrepo-agent"))
}

/// The command supervisor, when the executable was started as one (see `native::supervise`).
pub fn supervise_if_asked() {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() == Some(std::ffi::OsStr::new(SUPERVISE_ARG)) {
        let code = match args.next() {
            Some(dir) => native::supervise(Path::new(&dir)),
            None => 2,
        };
        std::process::exit(code);
    }
}

pub fn run(out: &mut impl Write, cmd: AgentCmd) -> anyhow::Result<i32> {
    let dir = state_dir()?;
    match cmd {
        AgentCmd::Setup(args) => setup(out, &dir, args),
        AgentCmd::Share(args) => share(out, &dir, args),
        AgentCmd::Unshare { project } => unshare(out, &dir, &project),
        AgentCmd::Start => start(out, &dir),
        AgentCmd::Run => run_foreground(&dir),
        AgentCmd::Stop => stop(out, &dir),
        AgentCmd::Restart => restart(out, &dir),
        AgentCmd::Status { json } => status(out, &dir, json),
        AgentCmd::EndSessions => {
            load(&dir)?;
            std::fs::write(dir.join(TERMINATE_REQUEST), b"")?;
            match running_pid(&dir) {
                Some(_) => writeln!(out, "Every session ends within a few seconds.")?,
                None => writeln!(
                    out,
                    "The agent is not running; sessions end when it starts."
                )?,
            }
            Ok(0)
        }
        AgentCmd::Browser { action } => browser_command(out, &dir, action),
        AgentCmd::Autostart { state } => {
            let message = if state == "on" {
                load(&dir)?;
                autostart::enable(&std::env::current_exe()?, &dir)?
            } else {
                autostart::disable()?
            };
            writeln!(out, "{message}")?;
            Ok(0)
        }
    }
}

fn load(dir: &Path) -> anyhow::Result<Config> {
    ensure!(
        dir.join("config.json").exists(),
        "This device is not set up; run 'fr agent setup'"
    );
    let (config, _) = identity::load(dir)?;
    ensure!(
        config.kind == identity::NATIVE,
        "{} belongs to a sandbox runner, not to fr agent",
        dir.display()
    );
    Ok(config)
}

fn save(config: &Config) -> anyhow::Result<()> {
    identity::save(config)
}

// ------------------------------------------------------------------ setup

fn setup(out: &mut impl Write, dir: &Path, args: SetupArgs) -> anyhow::Result<i32> {
    let enrolled = dir.join("config.json").exists();
    let mut repositories = args.repositories.clone();
    if repositories.is_empty() && !enrolled {
        repositories.push(checkout_repository(&std::env::current_dir()?).context(
            "Name the repositories this device works for with --repository (or run this in a checkout)",
        )?);
    }
    let server = match (&args.server, enrolled) {
        (Some(server), _) => fullrepo_remote::credentials::normalize_server_url(server)?,
        (None, true) => load(dir)?.hub_url.as_str().trim_end_matches('/').to_owned(),
        (None, false) => checkout_server(&std::env::current_dir()?)
            .context("Name the server with --server (or run this in a checkout)")?,
    };
    if enrolled {
        let config = load(dir)?;
        if repositories.is_empty() {
            writeln!(
                out,
                "This device is set up as {} ({}).",
                config.runner_id, config.hub_url
            )?;
            writeln!(
                out,
                "Add repositories with: fr agent setup --repository <key>"
            )?;
            return Ok(0);
        }
        // A change of what this device may do is authorized like its registration: signed in
        // through the browser, never with a stored token.
        let access = sso_token(&server, args.no_browser)?;
        let own: Value = http(ureq::get(&format!("{server}/api/runners")), &access, None)?;
        let mut keys: Vec<String> = own["runners"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|runner| runner["id"] == config.runner_id.as_str())
            .context("The server no longer knows this device; remove the agent's directory and set it up again")?
            ["repositories"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|key| key.as_str().map(str::to_owned))
            .collect();
        for key in repositories {
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        http(
            ureq::put(&format!(
                "{server}/api/runners/{}/repositories",
                config.runner_id
            )),
            &access,
            Some(json!({"repositories":keys})),
        )?;
        writeln!(out, "This device now works for: {}", keys.join(", "))?;
        return Ok(0);
    }
    let name = args.name.unwrap_or_else(host_name);
    let token = match std::env::var("FULLREPO_ENROLL_TOKEN") {
        // Created elsewhere (POST /api/runners/enrollments by the owner, signed in through SSO).
        Ok(token) if !token.trim().is_empty() => token.trim().to_owned(),
        _ => {
            let access = sso_token(&server, args.no_browser)?;
            let created = http(
                ureq::post(&format!("{server}/api/runners/enrollments")),
                &access,
                Some(json!({"name":name,"repositories":repositories})),
            )?;
            created["enrollToken"]
                .as_str()
                .context("The server returned no enrollment token")?
                .to_owned()
        }
    };
    let hub = url::Url::parse(&server)?;
    let policy = identity::Policy::default();
    let config = identity::enroll(dir, hub, &token, policy, identity::NATIVE)?;
    writeln!(
        out,
        "This device is set up as {} on {server}.",
        config.runner_id
    )?;
    writeln!(
        out,
        "Next: fr agent share <dir> [--allow-exec], then fr agent start"
    )?;
    Ok(0)
}

fn host_name() -> String {
    std::process::Command::new("hostname")
        .output()
        .ok()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "device".into())
}

fn checkout_remote(dir: &Path) -> Option<fullrepo_remote::RemoteConfig> {
    let repo = fullrepo_core::Repository::discover(dir).ok()?;
    fullrepo_remote::RemoteConfig::load(repo.vcs_dir()).ok()
}

fn checkout_repository(dir: &Path) -> Option<String> {
    checkout_remote(dir).map(|remote| remote.repo_key)
}

fn checkout_server(dir: &Path) -> Option<String> {
    fullrepo_remote::credentials::normalize_server_url(&checkout_remote(dir)?.base_url).ok()
}

/// A fresh sign-in through the identity provider's device flow.
fn sso_token(server: &str, no_browser: bool) -> anyhow::Result<String> {
    let cfg = ClientConfig::default();
    let auth = fetch_config(server, &cfg)?;
    let code: DeviceCode = start_device_flow(&auth, &cfg)?;
    let url = code
        .verification_uri_complete
        .as_deref()
        .unwrap_or(&code.verification_uri);
    eprintln!(
        "To authorize this device, open:\n  {url}\nand confirm the code: {}",
        code.user_code
    );
    if !no_browser {
        let opener = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        let _ = std::process::Command::new(opener)
            .arg(url)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
    Ok(poll_for_token(&auth, &code, &cfg, &std::thread::sleep)?)
}

fn http(request: ureq::Request, bearer: &str, body: Option<Value>) -> anyhow::Result<Value> {
    let request = request
        .set("Authorization", &format!("Bearer {bearer}"))
        .timeout(Duration::from_secs(30));
    let response = match body {
        Some(body) => request.send_json(body),
        None => request.call(),
    };
    match response {
        Ok(response) => Ok(response.into_json().unwrap_or(Value::Null)),
        Err(ureq::Error::Status(status, response)) => bail!(
            "The server refused ({status}): {}",
            response.into_string().unwrap_or_default()
        ),
        Err(error) => Err(error.into()),
    }
}

// ------------------------------------------------------------------ projects

fn share(out: &mut impl Write, dir: &Path, args: ShareArgs) -> anyhow::Result<i32> {
    let mut config = load(dir)?;
    let path = std::fs::canonicalize(match &args.dir {
        Some(path) => path.clone(),
        None => std::env::current_dir()?,
    })
    .context("No such directory")?;
    ensure!(path.is_dir(), "{} is not a directory", path.display());
    let home = std::env::var_os("HOME").map(PathBuf::from);
    // A project is a project: never the whole disk or home directory.
    ensure!(
        path.parent().is_some() && Some(&path) != home.as_ref(),
        "Share a project directory, not {}",
        path.display()
    );
    ensure!(
        !path.starts_with(dir) && !dir.starts_with(&path),
        "The agent's own directory cannot be shared or be inside a shared one"
    );
    let repository = match args.repository.or_else(|| checkout_repository(&path)) {
        Some(repository) => repository,
        None => bail!("Name the repository whose AI clients may use it: --repository <key>"),
    };
    let name = args.name.unwrap_or_else(|| {
        path.file_name()
            .map(|name| {
                name.to_string_lossy()
                    .chars()
                    .map(|ch| {
                        if ch.is_ascii_alphanumeric() || "._-".contains(ch) {
                            ch
                        } else {
                            '-'
                        }
                    })
                    .collect::<String>()
                    .trim_start_matches('.')
                    .to_owned()
            })
            .unwrap_or_default()
    });
    ensure!(
        valid_project_name(&name),
        "Use a name of letters, digits, '.', '_' and '-' (--name)"
    );
    if let Some((other, _)) = config
        .projects
        .iter()
        .find(|(other, project)| project.path == path && **other != name)
    {
        bail!("{} is already shared as {other}", path.display());
    }
    let exec = args.allow_exec || args.allow_pty;
    let mut browser_origins = Vec::new();
    for origin in &args.browser_origins {
        let Some(origin) = fullrepo_runner::browser::normalize_origin(origin) else {
            bail!("--browser-origin {origin:?}: use scheme://host[:port], such as https://staging.example.com, or *");
        };
        if !browser_origins.contains(&origin) {
            browser_origins.push(origin);
        }
    }
    let browser = args.allow_browser || !browser_origins.is_empty();
    config.projects.insert(
        name.clone(),
        Project {
            path: path.clone(),
            repository: repository.clone(),
            write: !args.read_only,
            exec,
            pty: args.allow_pty,
            browser,
            browser_origins: browser_origins.clone(),
        },
    );
    save(&config)?;
    writeln!(
        out,
        "Shared {} as {name} for repository {repository}.",
        path.display()
    )?;
    writeln!(
        out,
        "  files: {}; native commands: {}; terminals: {}",
        if args.read_only {
            "read"
        } else {
            "read and write"
        },
        if exec { "allowed" } else { "off" },
        if args.allow_pty { "allowed" } else { "off" }
    )?;
    if browser {
        writeln!(
            out,
            "  browser: allowed for loopback addresses{} (its own profile in the agent's directory)",
            if browser_origins.is_empty() {
                String::new()
            } else {
                format!(" and {}", browser_origins.join(", "))
            }
        )?;
        if fullrepo_runner::browser::node_binary().is_none()
            || !dir.join("browser/node_modules/playwright").exists()
                && std::env::var_os("FULLREPO_AGENT_BROWSER_DIR").is_none()
        {
            writeln!(
                out,
                "  The browser is not installed yet: fr agent browser install"
            )?;
        }
    }
    if exec {
        writeln!(
            out,
            "  Warning: commands run as {} with all its permissions. This is not a sandbox.",
            std::env::var("USER").unwrap_or_else(|_| "this account".into())
        )?;
    }
    Ok(0)
}

fn unshare(out: &mut impl Write, dir: &Path, project: &str) -> anyhow::Result<i32> {
    let mut config = load(dir)?;
    let path = std::fs::canonicalize(project).ok();
    let name = config
        .projects
        .iter()
        .find(|(name, shared)| *name == project || Some(&shared.path) == path.as_ref())
        .map(|(name, _)| name.clone())
        .with_context(|| format!("No shared project {project}"))?;
    config.projects.remove(&name);
    save(&config)?;
    writeln!(out, "{name} is no longer shared; its sessions end.")?;
    Ok(0)
}

// ------------------------------------------------------------------ process

fn running_pid(dir: &Path) -> Option<i32> {
    let pid: i32 = std::fs::read_to_string(dir.join("agent.pid"))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    (pid > 0 && unsafe { libc::kill(pid, 0) } == 0).then_some(pid)
}

fn start(out: &mut impl Write, dir: &Path) -> anyhow::Result<i32> {
    use std::os::unix::process::CommandExt;
    load(dir)?;
    if let Some(pid) = running_pid(dir) {
        writeln!(out, "The agent is already running (process {pid}).")?;
        return Ok(0);
    }
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("agent.log"))?;
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command
        .args(["agent", "run"])
        .env("FULLREPO_AGENT_HOME", dir)
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let child = command.spawn()?;
    std::thread::sleep(Duration::from_millis(500));
    match running_pid(dir) {
        Some(pid) => writeln!(
            out,
            "The agent runs (process {pid}); log: {}",
            dir.join("agent.log").display()
        )?,
        None => {
            bail!(
                "The agent did not start (process {}); see {}",
                child.id(),
                dir.join("agent.log").display()
            )
        }
    }
    Ok(0)
}

fn run_foreground(dir: &Path) -> anyhow::Result<i32> {
    let config = load(dir)?;
    let (_, key) = identity::load(dir)?;
    if let Some(pid) = running_pid(dir) {
        bail!("The agent is already running (process {pid})");
    }
    std::fs::write(dir.join("agent.pid"), std::process::id().to_string())?;
    // The version this process runs, for `fr agent status` after the binary was replaced (S3.2).
    std::fs::write(dir.join("agent.version"), fullrepo_remote::release::VERSION)?;
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_writer(std::io::stderr)
        .try_init();
    let runtime = tokio::runtime::Runtime::new()?;
    let exit = runtime.block_on(async move {
        let stop = tokio_util::sync::CancellationToken::new();
        let detach_token = tokio_util::sync::CancellationToken::new();
        tokio::spawn({
            let stop = stop.clone();
            let detach = detach_token.clone();
            async move {
                use tokio::signal::unix::{signal, SignalKind};
                let mut terminate = signal(SignalKind::terminate())?;
                let mut hangup = signal(SignalKind::hangup())?;
                tokio::select! {
                    _ = terminate.recv() => stop.cancel(),
                    _ = tokio::signal::ctrl_c() => stop.cancel(),
                    // `fr agent restart`: leave commands running for the next process.
                    _ = hangup.recv() => detach.cancel(),
                }
                anyhow::Ok(())
            }
        });
        fullrepo_runner::agent::run_with(config, key, stop, detach_token).await
    });
    let _ = std::fs::remove_file(dir.join("agent.pid"));
    match exit? {
        fullrepo_runner::agent::Exit::Stopped | fullrepo_runner::agent::Exit::Detached => Ok(0),
        fullrepo_runner::agent::Exit::Revoked => {
            bail!("This device was revoked on the server; its sessions ended (files are untouched)")
        }
        fullrepo_runner::agent::Exit::Replaced => {
            bail!("Another process runs with this device's identity")
        }
    }
}

fn stop(out: &mut impl Write, dir: &Path) -> anyhow::Result<i32> {
    let Some(pid) = running_pid(dir) else {
        writeln!(out, "The agent is not running.")?;
        return Ok(0);
    };
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
    for _ in 0..100 {
        if running_pid(dir).is_none() {
            writeln!(out, "The agent stopped.")?;
            return Ok(0);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    bail!("The agent (process {pid}) did not stop within 10 seconds")
}

/// Whether the agent of this account runs (for `fr self-update`).
pub fn is_running() -> anyhow::Result<bool> {
    Ok(running_pid(&state_dir()?).is_some())
}

/// Ends the running agent without stopping its commands (SIGHUP), then starts this binary.
fn restart(out: &mut impl Write, dir: &Path) -> anyhow::Result<i32> {
    load(dir)?;
    if let Some(pid) = running_pid(dir) {
        unsafe {
            libc::kill(pid, libc::SIGHUP);
        }
        let mut stopped = false;
        for _ in 0..100 {
            if running_pid(dir).is_none() {
                stopped = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        ensure!(
            stopped,
            "The agent (process {pid}) did not leave within 10 seconds"
        );
        writeln!(
            out,
            "The agent (process {pid}) left; its running commands continue."
        )?;
    }
    start(out, dir)
}

fn status(out: &mut impl Write, dir: &Path, as_json: bool) -> anyhow::Result<i32> {
    if !dir.join("config.json").exists() {
        if as_json {
            writeln!(out, "{}", json!({"setUp":false}))?;
        } else {
            writeln!(out, "This device is not set up; run 'fr agent setup'.")?;
        }
        return Ok(0);
    }
    let config = load(dir)?;
    let sessions: Value = std::fs::read(dir.join("sessions.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_else(|| json!({}));
    let running: Vec<String> = std::fs::read_dir(dir.join("runs"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            !entry.path().join("exit.json").exists() && entry.path().join("run.json").exists()
        })
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    let pid = running_pid(dir);
    let projects: Vec<Value> = config
        .projects
        .iter()
        .map(|(name, project)| {
            json!({"name":name,"path":project.path,"repository":project.repository,
                "write":project.write,"exec":project.exec,"pty":project.exec && project.pty,
                "browser":project.browser,"browserOrigins":project.browser_origins})
        })
        .collect();
    let installed = fullrepo_remote::release::VERSION;
    let agent_version = pid.and_then(|_| {
        std::fs::read_to_string(dir.join("agent.version"))
            .ok()
            .map(|v| v.trim().to_owned())
    });
    let value = json!({"setUp":true,"deviceId":config.runner_id,"server":config.hub_url.as_str(),
        "running":pid.is_some(),"pid":pid,"version":agent_version,"installedVersion":installed,"projects":projects,
        "sessions":sessions.as_object().map_or(0, |map| map.len()),"runningCommands":running,
        "autostart":autostart::status(),"stateDir":dir});
    if as_json {
        writeln!(out, "{value}")?;
        return Ok(0);
    }
    writeln!(out, "Device   : {} on {}", config.runner_id, config.hub_url)?;
    match pid {
        Some(pid) => match agent_version.as_deref() {
            Some(version) if version != installed => writeln!(
                out,
                "Agent    : running (process {pid}) fr {version}; fr {installed} is installed: fr agent restart"
            )?,
            Some(version) => writeln!(out, "Agent    : running (process {pid}) fr {version}")?,
            None => writeln!(out, "Agent    : running (process {pid})")?,
        },
        None => writeln!(out, "Agent    : stopped (fr agent start)")?,
    }
    writeln!(
        out,
        "Sessions : {}; running commands: {}",
        value["sessions"],
        running.len()
    )?;
    if config.projects.is_empty() {
        writeln!(out, "Projects : none (fr agent share <dir>)")?;
    }
    for (name, project) in &config.projects {
        writeln!(
            out,
            "Project  : {name} → {} [{}] files {}, commands {}, terminals {}, browser {}",
            project.path.display(),
            project.repository,
            if project.write { "rw" } else { "ro" },
            if project.exec { "on" } else { "off" },
            if project.exec && project.pty {
                "on"
            } else {
                "off"
            },
            match (project.browser, project.browser_origins.is_empty()) {
                (false, _) => "off".to_owned(),
                (true, true) => "on (loopback)".to_owned(),
                (true, false) => format!("on (loopback, {})", project.browser_origins.join(", ")),
            }
        )?;
    }
    Ok(0)
}

/// `fr agent browser install|status`: Playwright and its Chromium in the agent's own directory
/// (`browser/`), never in a project. Chromium itself goes to Playwright's shared download cache.
fn browser_command(out: &mut impl Write, dir: &Path, action: BrowserCmd) -> anyhow::Result<i32> {
    use fullrepo_runner::browser::{modules_dir, node_binary, ENGINES, PLAYWRIGHT_VERSION};
    let modules = modules_dir(dir);
    let node = node_binary();
    let installed = || {
        std::fs::read_to_string(modules.join("node_modules/playwright/package.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|value| value["version"].as_str().map(str::to_owned))
    };
    match action {
        BrowserCmd::Status => {
            let node_version = node.as_ref().and_then(|node| {
                std::process::Command::new(node)
                    .arg("--version")
                    .output()
                    .ok()
                    .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
            });
            writeln!(
                out,
                "Node.js    : {}",
                match (&node, &node_version) {
                    (Some(path), Some(version)) => format!("{version} ({})", path.display()),
                    _ => "missing (install Node.js 18 or later, or set FULLREPO_AGENT_NODE)".into(),
                }
            )?;
            writeln!(
                out,
                "Playwright : {} in {}",
                installed().unwrap_or_else(|| "missing: fr agent browser install".into()),
                modules.display()
            )?;
            let ready = node.is_some() && installed().is_some();
            if ready {
                let probe = std::process::Command::new(node.as_ref().unwrap())
                    .current_dir(&modules)
                    .args([
                        "-e",
                        "const fs=require('fs');const p=require('playwright');for(const e of ['chromium','firefox','webkit']){const x=p[e].executablePath();console.log(e+' '+(fs.existsSync(x)?x:''))}",
                    ])
                    .output();
                let text = probe
                    .ok()
                    .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
                    .unwrap_or_default();
                let mut chromium = false;
                for engine in ENGINES {
                    let path = text
                        .lines()
                        .find_map(|line| line.strip_prefix(&format!("{engine} ")))
                        .unwrap_or_default()
                        .trim();
                    chromium |= engine == "chromium" && !path.is_empty();
                    let label = format!("{}{}", engine[..1].to_uppercase(), &engine[1..]);
                    let state = if !path.is_empty() {
                        path.to_owned()
                    } else if engine == "chromium" {
                        "missing: fr agent browser install".to_owned()
                    } else {
                        format!(
                            "not installed (optional: fr agent browser install --engine {engine})"
                        )
                    };
                    writeln!(out, "{label:<11}: {state}")?;
                }
                return Ok(if chromium { 0 } else { 1 });
            }
            Ok(1)
        }
        BrowserCmd::Install { mut engines } => {
            if engines.is_empty() {
                engines.push("chromium".into());
            }
            let node =
                node.context("Node.js is missing: install Node.js 18 or later (and npm) first")?;
            let npm = node.with_file_name("npm");
            let npm = if npm.is_file() {
                npm
            } else {
                PathBuf::from("npm")
            };
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true);
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            builder.create(&modules)?;
            let package = modules.join("package.json");
            if !package.exists() {
                std::fs::write(
                    &package,
                    "{\"name\":\"fullrepo-agent-browser\",\"private\":true}\n",
                )?;
            }
            writeln!(
                out,
                "Installing Playwright {PLAYWRIGHT_VERSION} in {} ...",
                modules.display()
            )?;
            let status = std::process::Command::new(&npm)
                .current_dir(&modules)
                .args(["install", "--no-audit", "--no-fund", "--save-exact"])
                .arg(format!("playwright@{PLAYWRIGHT_VERSION}"))
                .status()
                .with_context(|| format!("Could not run {}", npm.display()))?;
            ensure!(status.success(), "npm install failed");
            for engine in &engines {
                writeln!(out, "Installing {engine} for Playwright ...")?;
                let status = std::process::Command::new(&node)
                    .current_dir(&modules)
                    .args(["node_modules/playwright/cli.js", "install", engine])
                    .status()?;
                ensure!(status.success(), "playwright install {engine} failed");
            }
            if cfg!(target_os = "linux") {
                writeln!(
                    out,
                    "On Linux the engines need system libraries; if one does not start, run as administrator: \
                     {}/node_modules/.bin/playwright install-deps {}",
                    modules.display(),
                    engines.join(" ")
                )?;
            }
            writeln!(
                out,
                "Browser ready. Allow it per project: fr agent share --allow-browser"
            )?;
            Ok(0)
        }
    }
}
