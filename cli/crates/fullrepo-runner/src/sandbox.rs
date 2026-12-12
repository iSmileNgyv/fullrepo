//! Workspaces as locked-down containers, driven through the container engine's CLI.
//!
//! Nothing of the host is mounted: the workspace is a size-limited in-memory file system inside the
//! container, files go in and out through `fullrepo-helper`, which the approved images carry and
//! which runs there as the same unprivileged user, and there is no network. The runner's key and
//! connection stay in the runner process.

use crate::{
    egress,
    identity::Policy,
    protocol::{
        check_path, valid_id, JobError, LOG_CHUNK_BYTES, MAX_MESSAGE_BYTES, PROXY_VARIABLES,
    },
};
use anyhow::{bail, ensure, Context, Result};
use fullrepo_sandbox_helper as helper;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
};
use tokio_util::sync::CancellationToken;

const ROOT: &str = helper::ROOT;
const USER: &str = "10001:10001";
/// What a helper call may print: a result message must still fit.
const HELPER_OUTPUT: u64 = (MAX_MESSAGE_BYTES - 64 * 1024) as u64;
const ENGINE_TIMEOUT: Duration = Duration::from_secs(30);
/// Room for a kill command when the workspace used up its process limit.
const SPARE_PIDS: u64 = 16;
/// PID 1 ignores signals from inside, restarts its sleep when everything is killed and reaps orphans.
const IDLE: &str = "while :; do sleep 3600 & wait; done";

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Limits {
    pub cpus: f64,
    pub memory_mb: u64,
    pub pids: u64,
    pub disk_mb: u64,
    pub tmp_mb: u64,
}

impl Limits {
    /// What the server asked for (0 = no wish), never above the owner's policy.
    pub fn clamp(&self, policy: &Policy) -> Self {
        fn pick<T: PartialOrd + Default>(wish: T, max: T) -> T {
            if wish > T::default() && wish < max {
                wish
            } else {
                max
            }
        }
        Self {
            cpus: pick(self.cpus, policy.cpus),
            memory_mb: pick(self.memory_mb, policy.memory_mb),
            pids: pick(self.pids, policy.pids),
            disk_mb: pick(self.disk_mb, policy.disk_mb),
            tmp_mb: pick(self.tmp_mb, policy.tmp_mb),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Workspace {
    pub id: String,
    pub container: String,
    pub expires: i64,
    pub running: bool,
    /// The workspace's network policy: `none` or `registries`.
    pub network: String,
}

/// One command.
pub struct ExecRequest<'a> {
    pub command: &'a str,
    pub timeout_s: u64,
    /// Relative to the workspace root; empty: the root.
    pub cwd: &'a str,
    pub env: serde_json::Map<String, Value>,
    /// Through the egress bridge (`registries` workspaces only).
    pub network: bool,
    /// Output kept, at most the policy's.
    pub log_bytes: usize,
}

pub struct Sandbox {
    runner_id: String,
    policy: Policy,
}

struct Output {
    code: i32,
    stdout: Vec<u8>,
    stderr: String,
}

fn engine(host: &str, args: &[&str]) -> Command {
    let mut command = Command::new("docker");
    command.args(args).env_clear().kill_on_drop(true);
    if !host.is_empty() {
        command.env("DOCKER_HOST", host);
    }
    for name in [
        "PATH",
        "HOME",
        "DOCKER_HOST",
        "DOCKER_CONTEXT",
        "DOCKER_CONFIG",
        "XDG_RUNTIME_DIR",
    ] {
        if name == "DOCKER_HOST" && !host.is_empty() {
            continue;
        }
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

async fn run(host: &str, args: &[&str], stdin: &[u8]) -> Result<Output> {
    let work = async {
        let mut child = engine(host, args)
            .spawn()
            .context("Could not start the container engine CLI")?;
        let mut input = child.stdin.take().context("stdin")?;
        let stdout = child.stdout.take().context("stdout")?;
        let stderr = child.stderr.take().context("stderr")?;
        let (mut out, mut err) = (Vec::new(), Vec::new());
        // Output of a sandbox process is untrusted: read at most a Base64 file and some JSON.
        let mut stdout = stdout.take(HELPER_OUTPUT);
        let mut stderr = stderr.take(16 * 1024);
        let (_, read, errors) = tokio::join!(
            async move {
                let _ = input.write_all(stdin).await;
                drop(input);
            },
            stdout.read_to_end(&mut out),
            stderr.read_to_end(&mut err)
        );
        read?;
        errors?;
        let code = child.wait().await?.code().unwrap_or(-1);
        anyhow::Ok(Output {
            code,
            stdout: out,
            stderr: String::from_utf8_lossy(&err).trim().to_owned(),
        })
    };
    tokio::time::timeout(ENGINE_TIMEOUT, work)
        .await
        .context("The container engine did not answer in time")?
}

async fn checked(host: &str, args: &[&str]) -> Result<String> {
    let output = run(host, args, b"").await?;
    ensure!(
        output.code == 0,
        "{} {}: {}",
        "docker",
        args[0],
        output.stderr
    );
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn internal(error: anyhow::Error) -> JobError {
    JobError::new("runner_error", format!("{error:#}"))
}

/// Arguments of `docker run`: every restriction of a workspace is here.
fn create_args(
    name: &str,
    runner: &str,
    id: &str,
    expires: i64,
    limits: &Limits,
    image: &str,
    network: &str,
) -> Vec<String> {
    let memory = format!("{}m", limits.memory_mb);
    let mut args: Vec<String> = ["run", "--detach", "--pull=never", "--log-driver=none"]
        .map(String::from)
        .to_vec();
    args.extend([
        format!("--name={name}"),
        format!("--label=fullrepo.runner={runner}"),
        format!("--label=fullrepo.workspace={id}"),
        format!("--label=fullrepo.expires={expires}"),
        format!("--label=fullrepo.network={network}"),
        "--hostname=workspace".into(),
        "--network=none".into(),
        "--ipc=private".into(),
        "--read-only".into(),
        "--cap-drop=ALL".into(),
        "--security-opt=no-new-privileges".into(),
        format!("--user={USER}"),
        format!("--workdir={ROOT}"),
        format!("--memory={memory}"),
        format!("--memory-swap={memory}"),
        format!("--cpus={}", limits.cpus),
        format!("--pids-limit={}", limits.pids),
        "--ulimit=core=0".into(),
        "--ulimit=nofile=1024:1024".into(),
        "--shm-size=8m".into(),
        // exec: compiled programs and build scripts run here. nosuid and nodev stay.
        format!(
            "--tmpfs={ROOT}:rw,exec,nosuid,nodev,size={}m,uid=10001,gid=10001,mode=0700",
            limits.disk_mb
        ),
        format!(
            "--tmpfs=/tmp:rw,exec,nosuid,nodev,size={}m,mode=1777",
            limits.tmp_mb
        ),
        "--env=HOME=/tmp".into(),
        "--entrypoint=/bin/sh".into(),
        image.into(),
        "-c".into(),
        IDLE.into(),
    ]);
    args
}

/// Every restriction of [`create_args`] as the engine reports it for a created container. An
/// engine that changed or ignored one (a daemon default, a plugin, a different runtime) is caught
/// here, and the container is removed before any work reaches it.
fn verify_container(inspect: &Value, limits: &Limits) -> std::result::Result<(), String> {
    let host = &inspect["HostConfig"];
    let config = &inspect["Config"];
    let mut problems = Vec::new();
    let mut expect = |ok: bool, what: &str| {
        if !ok {
            problems.push(what.to_owned());
        }
    };
    expect(host["Privileged"] == false, "privileged");
    expect(host["NetworkMode"] == "none", "network is not none");
    expect(
        host["ReadonlyRootfs"] == true,
        "root file system is writable",
    );
    expect(
        host["CapDrop"]
            .as_array()
            .is_some_and(|caps| caps.iter().any(|cap| cap == "ALL" || cap == "all")),
        "capabilities not dropped",
    );
    expect(
        host["CapAdd"].as_array().is_none_or(Vec::is_empty),
        "capabilities added",
    );
    expect(
        host["SecurityOpt"].as_array().is_some_and(|options| {
            options.iter().any(|option| {
                matches!(
                    option.as_str(),
                    Some("no-new-privileges" | "no-new-privileges:true" | "no-new-privileges=true")
                )
            })
        }),
        "no-new-privileges missing",
    );
    expect(
        host["SecurityOpt"].as_array().is_none_or(|options| {
            !options.iter().any(|option| {
                option
                    .as_str()
                    .is_some_and(|text| text.contains("unconfined"))
            })
        }),
        "a security profile is off",
    );
    expect(
        host["Binds"].as_array().is_none_or(Vec::is_empty),
        "host bind mounts",
    );
    expect(
        inspect["Mounts"].as_array().is_none_or(Vec::is_empty),
        "mounts or volumes",
    );
    expect(
        host["Devices"].as_array().is_none_or(Vec::is_empty),
        "devices",
    );
    for namespace in [
        "PidMode",
        "IpcMode",
        "UTSMode",
        "UsernsMode",
        "CgroupnsMode",
    ] {
        expect(host[namespace] != "host", "a host namespace");
    }
    expect(
        host["Memory"].as_u64() == Some(limits.memory_mb * 1024 * 1024),
        "memory limit",
    );
    expect(host["MemorySwap"] == host["Memory"], "swap allowed");
    expect(
        host["PidsLimit"].as_u64() == Some(limits.pids),
        "process limit",
    );
    expect(
        host["NanoCpus"].as_f64() == Some((limits.cpus * 1e9).round()),
        "CPU limit",
    );
    expect(config["User"] == USER, "user");
    let tmpfs = |path: &str, size: u64| {
        host["Tmpfs"][path].as_str().is_some_and(|options| {
            let options: Vec<&str> = options.split(',').collect();
            options.contains(&format!("size={size}m").as_str())
                && options.contains(&"nosuid")
                && options.contains(&"nodev")
        })
    };
    expect(tmpfs(ROOT, limits.disk_mb), "workspace size or options");
    expect(tmpfs("/tmp", limits.tmp_mb), "/tmp size or options");
    expect(
        host["ShmSize"].as_u64() == Some(8 * 1024 * 1024),
        "shared memory size",
    );
    expect(
        host["OomKillDisable"] != true,
        "the memory limit does not kill",
    );
    expect(
        host["Sysctls"]
            .as_object()
            .is_none_or(serde_json::Map::is_empty),
        "kernel parameters set",
    );
    let ulimit = |name: &str| {
        host["Ulimits"].as_array().and_then(|list| {
            list.iter()
                .find(|item| item["Name"] == name)
                .map(|item| (item["Soft"].as_u64(), item["Hard"].as_u64()))
        })
    };
    expect(ulimit("core") == Some((Some(0), Some(0))), "core dumps");
    expect(
        ulimit("nofile") == Some((Some(1024), Some(1024))),
        "open file limit",
    );
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join(", "))
    }
}

impl Sandbox {
    pub fn new(runner_id: String, policy: Policy) -> Self {
        Self { runner_id, policy }
    }

    fn host(&self) -> &str {
        &self.policy.engine_host
    }

    /// What the runner reports about its isolation: engine mode and runtime.
    pub async fn isolation(&self) -> Result<Value> {
        let info: Value =
            serde_json::from_str(&checked(self.host(), &["info", "--format={{json .}}"]).await?)
                .context("Unexpected container engine information")?;
        let options = info["SecurityOptions"].to_string();
        Ok(json!({
            "engine": if options.contains("name=rootless") {"rootless"}
                else if info["OperatingSystem"].as_str().is_some_and(|name| name.contains("Docker Desktop")) {"vm"}
                else {"rootful"},
            "runtime": info["DefaultRuntime"],
            "cgroup": info["CgroupVersion"],
            "network": self.policy.network,
        }))
    }

    /// Refuses an engine that would silently ignore the limits or give too little isolation.
    pub async fn check_engine(&self) -> Result<()> {
        let info: Value =
            serde_json::from_str(&checked(self.host(), &["info", "--format={{json .}}"]).await?)
                .context("Unexpected container engine information")?;
        for limit in ["MemoryLimit", "PidsLimit", "CpuCfsQuota"] {
            ensure!(
                info[limit] == true,
                "The container engine cannot enforce {limit}"
            );
        }
        let options = info["SecurityOptions"].to_string();
        ensure!(
            options.contains("name=seccomp"),
            "The container engine has no seccomp filter"
        );
        // Docker Desktop runs its engine in a virtual machine.
        let separated = options.contains("name=rootless")
            || info["OperatingSystem"]
                .as_str()
                .is_some_and(|name| name.contains("Docker Desktop"));
        if !separated && !self.policy.allow_rootful_engine {
            bail!("The container engine runs as root on this host; use a rootless engine or set allow_rootful_engine");
        }
        self.policy.check()?;
        // One engine, one runner: workspaces of different owners never share an engine.
        let others = checked(
            self.host(),
            &[
                "ps",
                "--all",
                "--filter=label=fullrepo.runner",
                "--format={{.Label \"fullrepo.runner\"}}",
            ],
        )
        .await?;
        if let Some(other) = others
            .lines()
            .find(|runner| !runner.is_empty() && *runner != self.runner_id)
        {
            if !self.policy.allow_shared_engine {
                bail!("This container engine holds workspaces of another runner ({other}); give each runner its own engine or set allow_shared_engine");
            }
        }
        let total = info["MemTotal"].as_u64().unwrap_or(0) / 1024 / 1024;
        let wanted = self.policy.max_workspaces as u64 * self.policy.memory_mb;
        ensure!(
            wanted + self.policy.host_reserve_mb <= total,
            "{} workspaces of {} MB and a reserve of {} MB do not fit in {total} MB",
            self.policy.max_workspaces,
            self.policy.memory_mb,
            self.policy.host_reserve_mb
        );
        Ok(())
    }

    /// The sandboxes of this runner; containers of others are never listed or touched.
    pub async fn list(&self) -> Result<Vec<Workspace>> {
        let filter = format!("--filter=label=fullrepo.runner={}", self.runner_id);
        let text = checked(self.host(), &["ps", "--all", "--no-trunc", &filter,
            "--format={{.ID}}\t{{.Label \"fullrepo.workspace\"}}\t{{.Label \"fullrepo.expires\"}}\t{{.State}}\t{{.Label \"fullrepo.network\"}}"]).await?;
        Ok(text
            .lines()
            .filter_map(|line| {
                let mut fields = line.split('\t');
                Some(Workspace {
                    container: fields.next()?.into(),
                    id: fields.next()?.into(),
                    expires: fields.next()?.parse().ok()?,
                    running: fields.next()? == "running",
                    network: match fields.next() {
                        Some("registries") => "registries".into(),
                        _ => "none".into(),
                    },
                })
            })
            .collect())
    }

    async fn find(&self, id: &str) -> Result<Workspace, JobError> {
        self.list()
            .await
            .map_err(internal)?
            .into_iter()
            .find(|workspace| workspace.id == id)
            .ok_or_else(|| JobError::new("workspace_not_found", "The workspace does not exist"))
    }

    pub async fn create(
        &self,
        id: &str,
        profile: &str,
        ttl_s: u64,
        wish: &Limits,
        network: &str,
    ) -> Result<Value, JobError> {
        if !valid_id(id, "wsp") {
            return Err(JobError::new("invalid_input", "Invalid workspace ID"));
        }
        match network {
            "none" => {}
            "registries" if self.policy.network == "registries" => {}
            _ => {
                return Err(JobError::new(
                    "network_policy_unsupported",
                    format!("This runner's owner does not allow the network policy {network:?}"),
                ))
            }
        }
        let image = self.policy.images.get(profile).ok_or_else(|| {
            JobError::new(
                "unknown_profile",
                format!("This runner has no profile {profile}"),
            )
        })?;
        let image = checked(
            self.host(),
            &["image", "inspect", "--format={{.Id}}", image],
        )
        .await
        .map_err(|_| {
            JobError::new(
                "image_missing",
                format!("The image {image} is not on this runner"),
            )
        })?;
        let existing = self.list().await.map_err(internal)?;
        if existing.len() >= self.policy.max_workspaces {
            return Err(JobError::new(
                "runner_full",
                format!(
                    "This runner allows {} workspaces",
                    self.policy.max_workspaces
                ),
            ));
        }
        let limits = wish.clamp(&self.policy);
        let expires = chrono::Utc::now().timestamp() + ttl_s.clamp(1, self.policy.ttl_s) as i64;
        let name = format!("fullrepo-{}", id.to_lowercase());
        let args = create_args(
            &name,
            &self.runner_id,
            id,
            expires,
            &limits,
            &image,
            network,
        );
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        if let Err(error) = checked(self.host(), &args).await {
            // A container that was created but did not start.
            let _ = self.destroy(id).await;
            return Err(internal(error));
        }
        let inspected = checked(self.host(), &["inspect", "--type=container", &name])
            .await
            .map_err(internal)
            .and_then(|text| {
                serde_json::from_str::<Value>(&text)
                    .map_err(|error| JobError::new("runner_error", error.to_string()))
            })?;
        if let Err(problem) = verify_container(&inspected[0], &limits) {
            let _ = self.destroy(id).await;
            return Err(JobError::new(
                "isolation_failed",
                format!("The engine did not apply the workspace restrictions: {problem}"),
            ));
        }
        // Only images with the helper work: it is how files go in and out.
        let version = run(self.host(), &["exec", &name, helper::PATH, "version"], b"").await;
        if !version.is_ok_and(|output| {
            output.code == 0 && String::from_utf8_lossy(&output.stdout).trim() == helper::VERSION
        }) {
            let _ = self.destroy(id).await;
            return Err(JobError::new(
                "image_unsupported",
                format!(
                    "The image of profile {profile} has no {} at {}; build it from deploy/sandbox-images",
                    helper::VERSION,
                    helper::PATH
                ),
            ));
        }
        Ok(json!({"limits":limits,"image":image,"expires":expires,"network":network}))
    }

    pub async fn destroy(&self, id: &str) -> Result<(), JobError> {
        for workspace in self.list().await.map_err(internal)? {
            if workspace.id == id {
                checked(
                    self.host(),
                    &["rm", "--force", "--volumes", &workspace.container],
                )
                .await
                .map_err(internal)?;
            }
        }
        Ok(())
    }

    /// One request to the workspace's helper (`fsops::answer`): `{"op": ...}`.
    pub async fn helper(&self, id: &str, request: &Value) -> Result<Value, JobError> {
        if let Some(path) = request["path"].as_str().filter(|path| !path.is_empty()) {
            check_path(path).map_err(|error| JobError::new("invalid_path", error.to_string()))?;
        }
        let workspace = self.find(id).await?;
        let output = run(
            self.host(),
            &[
                "exec",
                "--interactive",
                "--workdir=/",
                &workspace.container,
                helper::PATH,
            ],
            request.to_string().as_bytes(),
        )
        .await
        .map_err(internal)?;
        let answer: Value = serde_json::from_slice(&output.stdout).map_err(|_| {
            JobError::new(
                "file_helper_failed",
                format!(
                    "The file operation failed ({}): {}",
                    output.code, output.stderr
                ),
            )
        })?;
        match answer["error"].as_str() {
            Some(code) => Err(JobError::new(
                code,
                answer["message"].as_str().unwrap_or_default(),
            )),
            None => Ok(answer),
        }
    }

    /// Kills every process of the workspace except its PID 1. Catches detached and forking
    /// processes, which a process group would miss.
    pub async fn kill_all(&self, id: &str) -> Result<(), JobError> {
        let container = self.find(id).await?.container;
        let kill = [
            "exec",
            container.as_str(),
            "/bin/sh",
            "-c",
            "kill -9 -1 2>/dev/null; exit 0",
        ];
        if run(self.host(), &kill, b"")
            .await
            .is_ok_and(|output| output.code == 0)
        {
            return Ok(());
        }
        // The process limit may be used up: give the kill room, then take it back.
        let limit = checked(
            self.host(),
            &["inspect", "--format={{.HostConfig.PidsLimit}}", &container],
        )
        .await
        .map_err(internal)?;
        let limit: u64 = limit
            .parse()
            .map_err(|_| JobError::new("runner_error", "Unexpected process limit"))?;
        let raised = format!("--pids-limit={}", limit + SPARE_PIDS);
        let restored = format!("--pids-limit={limit}");
        let _ = checked(self.host(), &["update", &raised, &container]).await;
        let killed = run(self.host(), &kill, b"")
            .await
            .is_ok_and(|output| output.code == 0);
        let restored = checked(self.host(), &["update", &restored, &container]).await;
        if killed && restored.is_ok() {
            return Ok(());
        }
        // Never leave an uncontrolled workspace behind.
        self.destroy(id).await?;
        Err(JobError::new(
            "workspace_lost",
            "The workspace could not be stopped and was removed",
        ))
    }

    /// Runs a command until it exits, times out or is cancelled. The caller then calls `kill_all`.
    pub async fn exec(
        &self,
        id: &str,
        request: ExecRequest<'_>,
        cancel: &CancellationToken,
        log: impl Fn(&'static str, String),
    ) -> Result<Value, JobError> {
        let workspace = self.find(id).await?;
        if !workspace.running {
            return Err(JobError::new(
                "workspace_stopped",
                "The workspace is not running",
            ));
        }
        if !request.cwd.is_empty() {
            self.helper(id, &json!({"op":"directory","path":request.cwd}))
                .await
                .map_err(|error| {
                    JobError::new(
                        "invalid_working_directory",
                        format!("{}: {}", request.cwd, error.message),
                    )
                })?;
        }
        let mut env = request.env;
        if PROXY_VARIABLES.iter().any(|name| env.contains_key(*name)) {
            return Err(JobError::new(
                "invalid_input",
                "Proxy variables are set by the network policy",
            ));
        }
        let (notes, mut noted) = tokio::sync::mpsc::unbounded_channel::<String>();
        let bridge = if request.network {
            if workspace.network != "registries" || self.policy.network != "registries" {
                return Err(JobError::new(
                    "network_not_allowed",
                    "This workspace has no network access",
                ));
            }
            let proxy = engine(
                self.host(),
                &[
                    "exec",
                    "--interactive",
                    &workspace.container,
                    helper::PATH,
                    "proxy",
                ],
            )
            .spawn()
            .map_err(|error| internal(error.into()))?;
            let bridge = egress::Bridge::start(proxy, self.policy.clone(), notes.clone())
                .await
                .map_err(|error| JobError::new("network_bridge_failed", error))?;
            for name in &PROXY_VARIABLES[..4] {
                env.insert(name.to_string(), json!(bridge.proxy_url()));
            }
            for name in &PROXY_VARIABLES[4..] {
                env.insert(name.to_string(), json!(""));
            }
            Some(bridge)
        } else {
            None
        };
        drop(notes);
        let started = Instant::now();
        let mut child = engine(
            self.host(),
            &[
                "exec",
                "--interactive",
                &workspace.container,
                helper::PATH,
                "exec",
            ],
        )
        .spawn()
        .map_err(|error| internal(error.into()))?;
        let (Some(mut stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(JobError::new("runner_error", "Missing output"));
        };
        // The values travel on standard input, never on a command line of the host.
        let start = json!({"command":request.command,"cwd":request.cwd,"env":env});
        stdin
            .write_all(start.to_string().as_bytes())
            .await
            .map_err(|error| internal(error.into()))?;
        drop(stdin);
        let budget = request.log_bytes.clamp(1, self.policy.log_bytes);
        let left = std::sync::atomic::AtomicUsize::new(budget);
        let finished = async {
            let (_, _, status) = tokio::join!(
                forward("stdout", stdout, &left, &log),
                forward("stderr", stderr, &left, &log),
                child.wait()
            );
            status
        };
        let notes = async {
            while let Some(note) = noted.recv().await {
                log("stderr", note);
            }
            std::future::pending::<()>().await;
        };
        let status = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(JobError::new("cancelled", "The execution was cancelled")),
            () = tokio::time::sleep(Duration::from_secs(request.timeout_s.clamp(1, self.policy.exec_timeout_s))) =>
                return Err(JobError::new("timeout", "The execution reached its time limit")),
            status = finished => status.map_err(|error| internal(error.into()))?,
            () = notes => unreachable!(),
        };
        let code = status
            .code()
            .ok_or_else(|| JobError::new("runner_error", "The container engine CLI was killed"))?;
        let mut output = json!({
            "exit_code":code,
            "duration_ms":started.elapsed().as_millis() as u64,
            "log_truncated":left.load(std::sync::atomic::Ordering::Relaxed)==0
        });
        if let Some(bridge) = bridge {
            use std::sync::atomic::Ordering::Relaxed;
            while let Ok(note) = noted.try_recv() {
                log("stderr", note);
            }
            output["network"] = json!({"connections":bridge.usage.connections.load(Relaxed),
                "refused":bridge.usage.refused.load(Relaxed),"bytes":bridge.usage.bytes.load(Relaxed)});
        }
        Ok(output)
    }
}

/// Passes output on in chunks of whole lines where possible, up to the shared budget, and drains
/// the rest so that the command does not block.
async fn forward(
    stream: &'static str,
    mut reader: impl AsyncRead + Unpin,
    left: &std::sync::atomic::AtomicUsize,
    log: &impl Fn(&'static str, String),
) {
    use std::sync::atomic::Ordering::Relaxed;
    let mut buffer = Vec::with_capacity(2 * LOG_CHUNK_BYTES);
    let mut chunk = [0; LOG_CHUNK_BYTES];
    let emit = |bytes: &[u8]| {
        let budget = left.load(Relaxed);
        if budget == 0 || bytes.is_empty() {
            return;
        }
        let kept = &bytes[..bytes.len().min(budget)];
        left.store(budget - kept.len(), Relaxed);
        log(stream, String::from_utf8_lossy(kept).into_owned());
    };
    loop {
        let size = reader.read(&mut chunk).await.unwrap_or(0);
        if size == 0 {
            emit(&buffer);
            return;
        }
        buffer.extend_from_slice(&chunk[..size]);
        let end = match buffer.iter().rposition(|&byte| byte == b'\n') {
            Some(index) => index + 1,
            // No line end in sight: cut, but not inside a UTF-8 character.
            None if buffer.len() >= LOG_CHUNK_BYTES => match std::str::from_utf8(&buffer) {
                Err(error) if error.error_len().is_none() && error.valid_up_to() > 0 => {
                    error.valid_up_to()
                }
                _ => buffer.len(),
            },
            None => continue,
        };
        emit(&buffer[..end]);
        buffer.drain(..end);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_cannot_raise_the_owners_limits() {
        let policy = Policy::default();
        let limits = Limits {
            cpus: 64.0,
            memory_mb: 1,
            pids: 0,
            disk_mb: u64::MAX,
            tmp_mb: 8,
        }
        .clamp(&policy);
        assert_eq!(limits.cpus, policy.cpus);
        assert_eq!(limits.memory_mb, 1);
        assert_eq!(limits.pids, policy.pids);
        assert_eq!(limits.disk_mb, policy.disk_mb);
        assert_eq!(limits.tmp_mb, 8);
        let limits = Limits {
            cpus: -1.0,
            ..Limits::default()
        };
        assert_eq!(limits.clamp(&policy).cpus, policy.cpus);
    }

    #[test]
    fn a_workspace_has_no_host_access() {
        let args = create_args(
            "n",
            "r",
            "w",
            1,
            &Limits::default().clamp(&Policy::default()),
            "image",
            "none",
        );
        for required in [
            "--network=none",
            "--read-only",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--user=10001:10001",
            "--memory=512m",
            "--memory-swap=512m",
            "--pids-limit=128",
            "--cpus=1",
            "--pull=never",
        ] {
            assert!(args.iter().any(|arg| arg == required), "{required}");
        }
        for arg in &args {
            for forbidden in [
                "--volume",
                "-v",
                "--mount",
                "--privileged",
                "--device",
                "docker.sock",
                "=host",
            ] {
                assert!(
                    !arg.starts_with(forbidden)
                        && !arg.contains("docker.sock")
                        && !arg.ends_with("=host"),
                    "{arg}"
                );
            }
        }
    }

    #[test]
    fn a_container_that_lost_a_restriction_is_refused() {
        let limits = Limits::default().clamp(&Policy::default());
        let good = json!({
            "HostConfig": {"Privileged":false,"NetworkMode":"none","ReadonlyRootfs":true,"CapDrop":["ALL"],
                "CapAdd":null,"SecurityOpt":["no-new-privileges"],"Binds":null,"Devices":[],
                "PidMode":"","IpcMode":"private","UTSMode":"","UsernsMode":"","CgroupnsMode":"private",
                "Memory":536870912u64,"MemorySwap":536870912u64,"PidsLimit":128,"NanoCpus":1000000000u64,
                "Tmpfs":{"/workspace":"rw,exec,nosuid,nodev,size=64m,uid=10001,gid=10001,mode=0700",
                    "/tmp":"rw,exec,nosuid,nodev,size=64m,mode=1777"},
                "ShmSize":8388608u64,"OomKillDisable":null,"Sysctls":null,
                "Ulimits":[{"Name":"core","Hard":0,"Soft":0},{"Name":"nofile","Hard":1024,"Soft":1024}]},
            "Config": {"User":"10001:10001"},
            "Mounts": []
        });
        assert_eq!(verify_container(&good, &limits), Ok(()));
        type Edit = fn(&mut Value);
        let edits: [(Edit, &str); 17] = [
            (
                |v| v["HostConfig"]["Privileged"] = json!(true),
                "privileged",
            ),
            (
                |v| v["HostConfig"]["NetworkMode"] = json!("bridge"),
                "network",
            ),
            (
                |v| v["HostConfig"]["Binds"] = json!(["/var/run/docker.sock:/var/run/docker.sock"]),
                "bind",
            ),
            (|v| v["Mounts"] = json!([{"Type":"volume"}]), "mounts"),
            (
                |v| v["HostConfig"]["PidMode"] = json!("host"),
                "host namespace",
            ),
            (
                |v| v["HostConfig"]["CapAdd"] = json!(["SYS_ADMIN"]),
                "capabilities added",
            ),
            (
                |v| {
                    v["HostConfig"]["SecurityOpt"] =
                        json!(["no-new-privileges", "seccomp=unconfined"])
                },
                "security profile",
            ),
            (|v| v["HostConfig"]["Memory"] = json!(0), "memory"),
            (|v| v["HostConfig"]["MemorySwap"] = json!(-1), "swap"),
            (|v| v["Config"]["User"] = json!("0"), "user"),
            (
                |v| v["HostConfig"]["Tmpfs"]["/tmp"] = json!("rw,size=4g"),
                "/tmp size",
            ),
            (
                |v| v["HostConfig"]["OomKillDisable"] = json!(true),
                "oom kill",
            ),
            (|v| v["HostConfig"]["Ulimits"] = json!([]), "ulimits"),
            (
                |v| v["HostConfig"]["Sysctls"] = json!({"net.ipv4.ip_forward":"1"}),
                "sysctls",
            ),
            (|v| v["HostConfig"]["ShmSize"] = json!(1u64 << 30), "shm"),
            (
                |v| v["HostConfig"]["Tmpfs"]["/workspace"] = json!("rw,exec,size=64m"),
                "setuid programs in the workspace",
            ),
            (
                |v| v["HostConfig"]["Tmpfs"]["/tmp"] = json!("rw,exec,nosuid,size=64m"),
                "devices in /tmp",
            ),
        ];
        for (edit, what) in edits {
            let mut changed = good.clone();
            edit(&mut changed);
            assert!(verify_container(&changed, &limits).is_err(), "{what}");
        }
    }

    #[tokio::test]
    async fn output_is_cut_at_the_budget_and_never_inside_a_character() {
        let seen = std::sync::Mutex::new(String::new());
        let left = std::sync::atomic::AtomicUsize::new(1 << 20);
        let text = "ə".repeat(10_000);
        forward("stdout", text.as_bytes(), &left, &|_, part| {
            seen.lock().unwrap().push_str(&part)
        })
        .await;
        assert_eq!(*seen.lock().unwrap(), text);
        let left = std::sync::atomic::AtomicUsize::new(10);
        let seen = std::sync::Mutex::new(String::new());
        forward("stdout", &b"line\n".repeat(100)[..], &left, &|_, part| {
            seen.lock().unwrap().push_str(&part)
        })
        .await;
        assert_eq!(seen.lock().unwrap().len(), 10);
    }
}
