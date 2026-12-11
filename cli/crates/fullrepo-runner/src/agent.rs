//! The runner process: one outbound connection, verified assignments, results kept until the server
//! acknowledges them.

use crate::{
    identity::{endpoint, Config},
    protocol::*,
    sandbox::{Limits, Sandbox},
};
use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use ed25519_dalek::{SigningKey, VerifyingKey};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio::{
    sync::{Notify, RwLock},
    time::{interval, timeout, Instant},
};
use tokio_tungstenite::tungstenite::{protocol::WebSocketConfig, Message as Frame};
use tokio_util::sync::CancellationToken;

const IO_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_JOBS: usize = 32;

#[derive(Debug, PartialEq, Eq)]
pub enum Exit {
    Stopped,
    /// The server no longer knows this identity; its sandboxes were removed.
    Revoked,
    /// Another process connected with this identity.
    Replaced,
}

struct Job {
    cancel: CancellationToken,
    exec: bool,
}

#[derive(Default)]
struct Outbox {
    next: u64,
    items: VecDeque<(u64, SeqRef, Message)>,
}

/// Per workspace: one execution at a time, and no file operation while its processes are killed.
#[derive(Default)]
struct Gate {
    exec: tokio::sync::Mutex<()>,
    files: RwLock<()>,
}

struct Agent {
    config: Config,
    key: SigningKey,
    hub: VerifyingKey,
    sandbox: Sandbox,
    jobs: Mutex<HashMap<JobRef, Job>>,
    /// Accepted assignments until their deadline, so that a repeated one does not run twice.
    seen: Mutex<HashMap<JobRef, DateTime<Utc>>>,
    gates: Mutex<HashMap<String, Arc<Gate>>>,
    outbox: Mutex<Outbox>,
    outgoing: Notify,
    /// Creation checks and takes a slot; serialize it.
    creating: tokio::sync::Mutex<()>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

pub async fn run(config: Config, key: SigningKey, stop: CancellationToken) -> Result<Exit> {
    let agent = Arc::new(Agent {
        hub: public_key(&config.hub_signing_key)?,
        sandbox: Sandbox::new(config.runner_id.clone(), config.policy.clone()),
        config,
        key,
        jobs: Mutex::default(),
        seen: Mutex::default(),
        gates: Mutex::default(),
        outbox: Mutex::default(),
        outgoing: Notify::new(),
        creating: tokio::sync::Mutex::default(),
    });
    agent.sandbox.check_engine().await?;
    // Commands of an earlier process are out of control: stop them. The files stay.
    for workspace in agent.sandbox.list().await? {
        if workspace.running {
            let _ = agent.sandbox.kill_all(&workspace.id).await;
        }
    }
    let reaper = tokio::spawn({
        let agent = agent.clone();
        async move {
            let mut tick = interval(Duration::from_secs(10));
            loop {
                tick.tick().await;
                agent.reap().await;
            }
        }
    });
    let mut failures = 0u32;
    let exit = loop {
        let connected = Instant::now();
        let end = tokio::select! {
            () = stop.cancelled() => break Exit::Stopped,
            end = agent.clone().connection() => end,
        };
        match end {
            Ok(exit) => break exit,
            Err(error) => tracing::warn!("connection lost: {error:#}"),
        }
        failures = if connected.elapsed() > Duration::from_secs(60) {
            0
        } else {
            failures + 1
        };
        // 1, 2, 4 ... 60 s with some jitter.
        let base = 1000u64 << failures.min(6);
        let wait =
            base.min(60_000) * (80 + u64::from(Utc::now().timestamp_subsec_nanos() % 41)) / 100;
        tokio::select! {
            () = stop.cancelled() => break Exit::Stopped,
            () = tokio::time::sleep(Duration::from_millis(wait / 2)) => {}
        }
    };
    reaper.abort();
    for job in lock(&agent.jobs).values() {
        job.cancel.cancel();
    }
    for workspace in agent.sandbox.list().await.unwrap_or_default() {
        if exit == Exit::Revoked {
            let _ = agent.sandbox.destroy(&workspace.id).await;
        } else if exit == Exit::Stopped && workspace.running {
            let _ = agent.sandbox.kill_all(&workspace.id).await;
        }
    }
    Ok(exit)
}

impl Agent {
    async fn reap(&self) {
        let now = Utc::now();
        lock(&self.seen).retain(|_, deadline| *deadline > now);
        for workspace in self.sandbox.list().await.unwrap_or_default() {
            if workspace.expires <= now.timestamp() {
                match self.sandbox.destroy(&workspace.id).await {
                    Ok(()) => tracing::info!(workspace = workspace.id, "expired workspace removed"),
                    Err(error) => {
                        tracing::warn!(workspace = workspace.id, %error, "could not remove")
                    }
                }
                lock(&self.gates).remove(&workspace.id);
            }
        }
    }

    async fn connection(self: Arc<Self>) -> Result<Exit> {
        let url = endpoint(&self.config.hub_url, "/runner/v1", true)?;
        let limits = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE_BYTES))
            .max_frame_size(Some(MAX_MESSAGE_BYTES));
        let (socket, _) = timeout(
            IO_TIMEOUT,
            tokio_tungstenite::connect_async_with_config(url.as_str(), Some(limits), false),
        )
        .await
        .context("Connecting timed out")??;
        let (mut sink, mut stream) = socket.split();
        let mut sent = 0u64;
        let mut ready = false;
        let mut heard = Instant::now();
        let mut heartbeat = interval(Duration::from_secs(HEARTBEAT_SECONDS));
        macro_rules! send {
            ($message:expr) => {
                timeout(
                    IO_TIMEOUT,
                    sink.send(Frame::text(serde_json::to_string(&$message)?)),
                )
                .await
                .context("Sending timed out")??
            };
        }
        loop {
            tokio::select! {
                frame = stream.next() => {
                    let frame = frame.ok_or_else(|| anyhow!("The server closed the connection"))??;
                    heard = Instant::now();
                    let text = match frame {
                        Frame::Text(text) => text,
                        Frame::Close(close) => match close.as_ref().map(|close| u16::from(close.code)) {
                            Some(CLOSE_REVOKED) => return Ok(Exit::Revoked),
                            Some(CLOSE_REPLACED) => return Ok(Exit::Replaced),
                            _ => bail!("The server closed the connection: {close:?}"),
                        },
                        _ => continue,
                    };
                    match serde_json::from_str::<Message>(&text).context("Invalid message")? {
                        Message::Challenge { nonce, protocol } => {
                            if protocol != PROTOCOL {
                                bail!("Unsupported protocol {protocol}");
                            }
                            let id = &self.config.runner_id;
                            send!(Message::Auth {
                                runner_id: id.clone(),
                                signature: sign(&self.key, &auth_payload(&nonce, id)),
                                version: env!("CARGO_PKG_VERSION").into(),
                                capabilities: tool::ALL.map(String::from).to_vec(),
                            });
                        }
                        Message::Ready { leases, acked } => {
                            tracing::info!(runner = self.config.runner_id, "connected");
                            // Executions the server gave up on must stop.
                            for (job, state) in lock(&self.jobs).iter() {
                                if state.exec && !leases.contains(job) {
                                    state.cancel.cancel();
                                }
                            }
                            for last in acked {
                                self.acknowledge(&last, true);
                            }
                            ready = true;
                            sent = 0;
                            self.outgoing.notify_one();
                        }
                        Message::JobAssign(assignment) => {
                            let job = assignment.job.clone();
                            match self.clone().assign(*assignment) {
                                Ok(()) => send!(Message::JobAccept { job }),
                                Err((reason, message)) => {
                                    tracing::warn!(job = job.job_id, reason, message, "assignment refused");
                                    send!(Message::JobReject { job, reason: reason.into(), message: Some(message) });
                                }
                            }
                        }
                        Message::JobCancel { job, .. } => self.cancel(&job),
                        Message::JobRevoked(job) => {
                            self.cancel(&job);
                            lock(&self.outbox).items.retain(|(_, item, _)| item.job != job);
                        }
                        Message::Ack(last) => self.acknowledge(&last, false),
                        _ => {}
                    }
                }
                () = self.outgoing.notified(), if ready => {
                    loop {
                        let next = lock(&self.outbox).items.iter()
                            .find(|(index, ..)| *index >= sent)
                            .map(|(index, _, message)| (*index, message.clone()));
                        let Some((index, message)) = next else { break };
                        send!(message);
                        sent = index + 1;
                    }
                }
                _ = heartbeat.tick(), if ready => {
                    if heard.elapsed() > Duration::from_secs(DEAD_SECONDS) {
                        bail!("The server stopped answering");
                    }
                    let jobs = lock(&self.jobs).keys().cloned().collect();
                    send!(Message::Ping { jobs: Some(jobs) });
                }
            }
        }
    }

    fn cancel(&self, job: &JobRef) {
        if let Some(state) = lock(&self.jobs).get(job) {
            state.cancel.cancel();
        }
    }

    /// `cumulative`: everything up to this sequence number, otherwise this message only.
    fn acknowledge(&self, last: &SeqRef, cumulative: bool) {
        lock(&self.outbox).items.retain(|(_, item, _)| {
            item.job != last.job
                || if cumulative {
                    item.seq > last.seq
                } else {
                    item.seq != last.seq
                }
        });
    }

    fn push(&self, reference: SeqRef, message: Message) {
        let mut outbox = lock(&self.outbox);
        let index = outbox.next;
        outbox.next += 1;
        outbox.items.push_back((index, reference, message));
        drop(outbox);
        self.outgoing.notify_one();
    }

    fn assign(self: Arc<Self>, assignment: Assignment) -> Result<(), (&'static str, String)> {
        let payload = assignment_payload(&assignment)
            .map_err(|error| ("invalid_input", error.to_string()))?;
        verify(&self.hub, &payload, &assignment.sig)
            .map_err(|_| ("bad_signature", "The signature is not valid".to_owned()))?;
        if assignment.input["runner_id"] != self.config.runner_id.as_str() {
            return Err(("bad_signature", "Signed for another runner".into()));
        }
        let deadline = DateTime::parse_from_rfc3339(&assignment.deadline)
            .map_err(|error| ("invalid_input", error.to_string()))?
            .to_utc();
        if deadline <= Utc::now() {
            return Err(("expired", "The deadline has passed".into()));
        }
        if !tool::ALL.contains(&assignment.tool.as_str()) {
            return Err(("unsupported_tool", assignment.tool));
        }
        let job = assignment.job.clone();
        let cancel = CancellationToken::new();
        {
            let mut jobs = lock(&self.jobs);
            if lock(&self.seen).contains_key(&job) {
                return Ok(()); // Already accepted: do not run it again.
            }
            if jobs.len() >= MAX_JOBS {
                return Err(("overloaded", "Too many jobs".into()));
            }
            lock(&self.seen).insert(job.clone(), deadline);
            let exec = assignment.tool == tool::EXEC;
            jobs.insert(
                job.clone(),
                Job {
                    cancel: cancel.clone(),
                    exec,
                },
            );
        }
        tokio::spawn(async move {
            let seq = std::sync::atomic::AtomicU64::new(0);
            let reference = || SeqRef {
                job: job.clone(),
                seq: 1 + seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            };
            let log = |stream: &'static str, text: String| {
                let reference = reference();
                self.push(
                    reference.clone(),
                    Message::JobEvent {
                        reference,
                        at: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
                        kind: "log".into(),
                        stream: Some(stream.into()),
                        text: Some(text),
                    },
                );
            };
            let result = self.perform(&assignment, &cancel, log).await;
            let reference = reference();
            let (status, output, error) = match result {
                Ok(output) => (Status::Succeeded, Some(output), None),
                Err(error) if error.code == "cancelled" => (Status::Cancelled, None, Some(error)),
                Err(error) => (Status::Failed, None, Some(error)),
            };
            self.push(
                reference.clone(),
                Message::JobResult {
                    reference,
                    status,
                    output,
                    error,
                },
            );
            lock(&self.jobs).remove(&job);
        });
        Ok(())
    }

    fn gate(&self, workspace: &str) -> Arc<Gate> {
        lock(&self.gates)
            .entry(workspace.to_owned())
            .or_default()
            .clone()
    }

    async fn perform(
        &self,
        assignment: &Assignment,
        cancel: &CancellationToken,
        log: impl Fn(&'static str, String),
    ) -> Result<Value, JobError> {
        let input = &assignment.input;
        let text = |key: &str| {
            input[key]
                .as_str()
                .ok_or_else(|| JobError::new("invalid_input", format!("{key} is required")))
        };
        match assignment.tool.as_str() {
            tool::CREATE => {
                let _slot = self.creating.lock().await;
                let limits: Limits = serde_json::from_value(input["limits"].clone())
                    .map_err(|error| JobError::new("invalid_input", error.to_string()))?;
                let ttl = input["ttl_s"].as_u64().unwrap_or(0);
                self.sandbox
                    .create(text("workspace_id")?, text("profile")?, ttl, &limits)
                    .await
            }
            tool::DESTROY => {
                let id = text("workspace_id")?;
                self.sandbox.destroy(id).await?;
                lock(&self.gates).remove(id);
                Ok(json!({}))
            }
            tool::RECONCILE => {
                let keep: Vec<String> = serde_json::from_value(input["keep"].clone())
                    .map_err(|error| JobError::new("invalid_input", error.to_string()))?;
                let mut removed = Vec::new();
                let present = self
                    .sandbox
                    .list()
                    .await
                    .map_err(|error| JobError::new("runner_error", error.to_string()))?;
                for workspace in &present {
                    if !keep.contains(&workspace.id) {
                        self.sandbox.destroy(&workspace.id).await?;
                        removed.push(workspace.id.clone());
                    }
                }
                let present: Vec<_> = present
                    .into_iter()
                    .filter(|workspace| workspace.running && !removed.contains(&workspace.id))
                    .map(|workspace| workspace.id)
                    .collect();
                Ok(json!({"removed":removed,"present":present}))
            }
            tool::READ | tool::WRITE => {
                let id = text("worktree_id")?;
                let gate = self.gate(id);
                let _files = gate.files.read().await;
                let request = if assignment.tool == tool::READ {
                    json!({"op":"read"})
                } else {
                    let content = text("content")?;
                    if content.len() > MAX_FILE_BYTES {
                        return Err(JobError::new("file_too_large", "The content is too large"));
                    }
                    json!({"op":"write","content":content,"expected_sha256":input.get("expected_sha256")})
                };
                self.sandbox.file(id, text("path")?, request).await
            }
            tool::EXEC => {
                let id = text("worktree_id")?;
                let gate = self.gate(id);
                let _exec = gate
                    .exec
                    .try_lock()
                    .map_err(|_| JobError::new("workspace_busy", "An execution is running"))?;
                let seconds = input["timeout_s"].as_u64().unwrap_or(0);
                let result = self
                    .sandbox
                    .exec(id, text("command")?, seconds, cancel, log)
                    .await;
                // Also after success: nothing may keep running unobserved.
                let _files = gate.files.write().await;
                let killed = self.sandbox.kill_all(id).await;
                let output = result?;
                killed?;
                Ok(output)
            }
            other => Err(JobError::new("unsupported_tool", other)),
        }
    }
}
