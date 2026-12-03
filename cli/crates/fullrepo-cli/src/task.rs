//! `fr task start | status | finish` (Phase I3). The task itself lives in the external system;
//! FullRepo only provides the repository side: a task token and the `ai/<taskRef>` branch.
//! The token secret is kept in `.fullrepo/task.json` (mode 0600); while that file exists every
//! remote command of this repository authenticates with it (see `remote::credential_for`).

use std::io::Write;

use anyhow::{bail, Context};
use clap::{Args, Subcommand};
use fullrepo_core::checkout;
use fullrepo_core::merge::MergeState;
use fullrepo_core::status::{status, StatusOptions};
use fullrepo_core::Repository;
use fullrepo_remote::flows::fetch;
use fullrepo_remote::task_file::TaskFile;
use fullrepo_remote::{CoreRepo, RemoteClient, RemoteConfig, RemoteError};
use serde_json::{json, Value};

use crate::remote::{
    client, client_for, client_with, explain, load_remote, print_fetch, progress_printer,
    refresh_access,
};
use crate::sync::{sync_inner, Outcome};
use crate::{open_repo, print_json, print_switch};

#[derive(Debug, Subcommand)]
pub enum TaskCmd {
    /// Start working on a task: task token + the ai/<taskRef> branch
    Start(StartArgs),
    /// Show the active task and what the server knows about it
    Status {
        /// Print one JSON document on stdout
        #[arg(long)]
        json: bool,
    },
    /// Finish the task: sync, write the report, revoke the token
    Finish(FinishArgs),
}

#[derive(Debug, Args)]
pub struct StartArgs {
    /// Task reference in the external system (letters, digits, '.', '_', '-')
    pub task_ref: String,
    /// Branch/commit the task branch starts from (default: the default branch)
    #[arg(long)]
    pub from: Option<String>,
    /// Paths the task may write, comma separated (default: the whole repository)
    #[arg(long, value_delimiter = ',')]
    pub paths: Vec<String>,
    /// Token lifetime in minutes (server default 120)
    #[arg(long)]
    pub ttl: Option<i64>,
    /// Allow the token to merge pull requests
    #[arg(long)]
    pub can_merge: bool,
    /// Mark the token as an AI agent token with this agent name
    #[arg(long)]
    pub agent: Option<String>,
}

#[derive(Debug, Args)]
pub struct FinishArgs {
    /// Summary for the task report
    #[arg(short, long, required_unless_present = "forget")]
    pub message: Option<String>,
    /// Outcome
    #[arg(long, default_value = "done", value_parser = ["done", "failed", "cancelled"])]
    pub status: String,
    /// Only delete the local .fullrepo/task.json (token already expired/revoked)
    #[arg(long)]
    pub forget: bool,
}

pub fn task_cmd(out: &mut impl Write, cmd: TaskCmd) -> anyhow::Result<i32> {
    match cmd {
        TaskCmd::Start(a) => start(out, &a),
        TaskCmd::Status { json } => task_status(out, json),
        TaskCmd::Finish(a) => finish(out, &a),
    }
}

fn active(repo: &Repository) -> anyhow::Result<Option<TaskFile>> {
    Ok(TaskFile::load(repo.vcs_dir())?)
}

fn start(out: &mut impl Write, a: &StartArgs) -> anyhow::Result<i32> {
    let repo = open_repo()?;
    if let Some(t) = active(&repo)? {
        bail!(
            "task {} is active; finish it first\nhint: fr task finish -m \"summary\"",
            t.task_ref
        );
    }
    if MergeState::load(&repo)?.is_some() {
        bail!("a merge is in progress\nhint: finish it first ('fr save \"...\"')");
    }
    let st = status(
        &repo,
        StatusOptions {
            untracked: false,
            refresh: true,
        },
    )?;
    if !st.is_clean() {
        bail!("the work tree has uncommitted changes\nhint: 'fr save \"...\"' or 'fr stash' first");
    }
    let cfg = load_remote(&repo)?;
    // Normal (user) credentials create the token.
    let user_client = client(&cfg.base_url, &cfg.repo_key)?;
    let mut body = json!({
        "name": format!("task {}", a.task_ref),
        "kind": if a.agent.is_some() { "ai" } else { "human" },
        "agent": a.agent,
        "writablePaths": if a.paths.is_empty() { vec!["/".to_string()] } else { a.paths.clone() },
        "canMerge": a.can_merge,
        "taskRef": a.task_ref,
    });
    if let Some(t) = a.ttl {
        body["ttlMinutes"] = json!(t);
    }
    if let Some(f) = &a.from {
        body["from"] = json!(f);
    }
    let resp = user_client
        .api_post("task-tokens", &body)
        .map_err(explain)?;
    let s = |k: &str| resp[k].as_str().map(str::to_string);
    let token = s("token").context("server returned no token")?;
    let branch = s("branch").unwrap_or_else(|| format!("ai/{}", a.task_ref));
    let task = TaskFile {
        task_ref: a.task_ref.clone(),
        token_id: resp["id"].as_i64().context("server returned no token id")?,
        branch: branch.clone(),
        expires_at: s("expiresAt").unwrap_or_default(),
        previous_branch: repo.current_branch()?,
        server: cfg.base_url.clone(),
        repository: cfg.repo_key.clone(),
        email: s("email").context("server returned no email")?,
        token,
    };
    // Persist first: the secret must not be lost if a later step fails.
    task.save(repo.vcs_dir())?;

    let task_client = client_with(&cfg, &task.credential())?;
    let lock = repo.lock()?;
    let pp = progress_printer();
    let r = fetch(&task_client, &CoreRepo::new(&repo, &lock), Some(&pp)).map_err(explain)?;
    refresh_access(&repo, &task_client);
    print_fetch(&mut std::io::stderr(), &r)?;
    let outcome = if repo.refs().branch_exists(&branch) {
        checkout::checkout_branch(&repo, &lock, &branch, false)?
    } else if let Some(tip) = repo.refs().remote_tip(&branch)? {
        repo.refs().set_branch(&branch, Some(&tip))?;
        repo.reflog().record_branch_only(
            &branch,
            None,
            &tip,
            "branch",
            &format!("Created from origin/{branch}"),
        )?;
        checkout::checkout_branch(&repo, &lock, &branch, false)?
    } else {
        checkout::checkout_new_branch(&repo, &lock, &branch, None, false)?
    };
    drop(lock);
    print_switch(&mut std::io::stderr(), &outcome.report)?;
    writeln!(out, "Started task {} on branch {branch}", task.task_ref)?;
    let paths = resp["writablePaths"]
        .as_array()
        .map(|p| {
            p.iter()
                .filter_map(|x| x.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    writeln!(out, "  Writable paths: {paths}")?;
    writeln!(out, "  Expires       : {}", task.expires_at)?;
    writeln!(out, "When done: fr task finish -m \"summary\"")?;
    Ok(0)
}

fn count(v: &Value) -> usize {
    v.as_array().map_or(0, Vec::len)
}

fn server_summary(client: &RemoteClient, task_ref: &str) -> Result<Value, RemoteError> {
    let d = client.api_get(&format!(
        "tasks/{}",
        fullrepo_remote::client::encode_path_segment(task_ref)
    ))?;
    let mut by_severity = serde_json::Map::new();
    for f in d["findings"].as_array().into_iter().flatten() {
        let k = f["severity"].as_str().unwrap_or("unknown").to_string();
        let n = by_severity.get(&k).and_then(Value::as_u64).unwrap_or(0) + 1;
        by_severity.insert(k, json!(n));
    }
    Ok(json!({
        "branchHead": d["branchHead"],
        "changedFiles": count(&d["changes"]["files"]),
        "changedFilesTruncated": d["changes"]["truncated"],
        "blockedAttempts": count(&d["blocked"]),
        "findings": {"total": count(&d["findings"]), "bySeverity": by_severity},
        "pulls": count(&d["pulls"]),
    }))
}

fn task_status(out: &mut impl Write, as_json: bool) -> anyhow::Result<i32> {
    let repo = open_repo()?;
    let Some(t) = active(&repo)? else {
        if as_json {
            print_json(out, &json!({"task": null}))?;
        } else {
            writeln!(out, "No active task")?;
        }
        return Ok(0);
    };
    let local = json!({"taskRef": t.task_ref, "branch": t.branch, "tokenId": t.token_id,
        "expiresAt": t.expires_at, "previousBranch": t.previous_branch,
        "server": t.server, "repository": t.repository});
    let remote = client_for(&repo)
        .map_err(|e| format!("{e:#}"))
        .and_then(|(_, c)| server_summary(&c, &t.task_ref).map_err(|e| e.to_string()));
    let (summary, error) = match remote {
        Ok(v) => (Some(v), None),
        Err(e) => (None, Some(e)),
    };
    if as_json {
        print_json(
            out,
            &json!({"task": local, "server": summary, "error": error}),
        )?;
    } else {
        writeln!(out, "Task    : {}", t.task_ref)?;
        writeln!(out, "Branch  : {}", t.branch)?;
        writeln!(out, "Expires : {}", t.expires_at)?;
        if let Some(p) = &t.previous_branch {
            writeln!(out, "Back to : {p} (after finish)")?;
        }
        if let Some(s) = &summary {
            writeln!(out, "Changed files   : {}", s["changedFiles"])?;
            writeln!(out, "Blocked attempts: {}", s["blockedAttempts"])?;
            writeln!(out, "Findings        : {}", s["findings"]["total"])?;
        }
    }
    if let Some(e) = error {
        eprintln!("error: could not read the task from the server: {e}");
        eprintln!(
            "hint: the token may have expired; 'fr task finish --forget' drops the local task"
        );
        return Ok(1);
    }
    Ok(0)
}

fn finish(out: &mut impl Write, a: &FinishArgs) -> anyhow::Result<i32> {
    let repo = open_repo()?;
    let Some(t) = active(&repo)? else {
        bail!("no active task\nhint: fr task start <taskRef>");
    };
    if a.forget {
        TaskFile::remove(repo.vcs_dir())?;
        writeln!(
            out,
            "Forgot local task {} (token not revoked on the server)",
            t.task_ref
        )?;
        return Ok(0);
    }
    let summary = a
        .message
        .as_deref()
        .filter(|m| !m.trim().is_empty())
        .context("a summary is required: fr task finish -m \"summary\"")?;
    let cfg: RemoteConfig = load_remote(&repo)?;
    if !t.matches(&cfg) {
        bail!(
            "task {} was started against {}/{}, but the remote is now {}/{}\nhint: fr task finish --forget",
            t.task_ref, t.server, t.repository, cfg.base_url, cfg.repo_key
        );
    }

    // Push unpushed work on the task branch first.
    if let Some(tip) = repo.refs().branch_tip(&t.branch)?.flatten() {
        if repo.refs().remote_tip(&t.branch)?.as_deref() != Some(tip.as_str()) {
            if repo.current_branch()?.as_deref() != Some(t.branch.as_str()) {
                bail!(
                    "task branch {0} has unpushed commits\nhint: fr checkout {0}, then fr task finish again",
                    t.branch
                );
            }
            match sync_inner(&repo, &mut std::io::stderr())? {
                Outcome::Done { .. } => {}
                Outcome::Conflicts => {
                    eprintln!("error: sync failed; the task stays active");
                    return Ok(1);
                }
            }
        }
    }

    let (_, client) = client_for(&repo)?;
    let path = format!("task-tokens/{}/finish", t.token_id);
    let resp = match client.api_post(&path, &json!({"status": a.status, "summary": summary})) {
        Ok(v) => v,
        Err(e) => {
            let hint = match &e {
                RemoteError::Unauthorized { .. } => {
                    "the task token is expired or revoked; 'fr task finish --forget' drops the local task"
                }
                RemoteError::Server { status: 409, .. } => {
                    "the task is already finished; 'fr task finish --forget' drops the local task"
                }
                _ => "the task stays active; fix the problem and retry, or 'fr task finish --forget' to drop the local task",
            };
            bail!("{}\nhint: {hint}", explain(e));
        }
    };
    TaskFile::remove(repo.vcs_dir())?;
    writeln!(out, "Task {} finished ({})", t.task_ref, a.status)?;
    if let Some(prev) = &t.previous_branch {
        if prev != &t.branch && repo.refs().branch_exists(prev) {
            let lock = repo.lock()?;
            match checkout::checkout_branch(&repo, &lock, prev, false) {
                Ok(o) => {
                    print_switch(&mut std::io::stderr(), &o.report)?;
                    writeln!(out, "Switched back to '{prev}'")?;
                }
                Err(e) => eprintln!("warning: could not switch back to '{prev}': {e}"),
            }
        }
    }
    if let Some(id) = resp["report"]["pageId"].as_i64() {
        writeln!(
            out,
            "Report: {}/{}/docs/{id} (version {})",
            cfg.base_url.trim_end_matches('/'),
            fullrepo_remote::client::encode_path_segment(&cfg.repo_key),
            resp["report"]["version"]
        )?;
    }
    Ok(0)
}
