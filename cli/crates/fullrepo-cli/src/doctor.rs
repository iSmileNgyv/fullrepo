//! `fr whoami` and `fr doctor` (Phase I2).

use std::io::Write;
use std::path::Path;

use clap::Args;
use fullrepo_core::{fsck, Graph, Repository};
use fullrepo_remote::credentials::CredentialSource;
use fullrepo_remote::task_file::TaskFile;
use fullrepo_remote::{Credential, RemoteClient, RemoteConfig, RemoteError};
use serde_json::{json, Value};

use crate::remote::{client_with, credential_for, load_remote};
use crate::{open_repo, print_json};

#[derive(Debug, Args)]
pub struct JsonArgs {
    /// Print one JSON document on stdout
    #[arg(long)]
    pub json: bool,
}

fn source_label(c: &Credential) -> &'static str {
    match c.source {
        CredentialSource::Task => "task token",
        CredentialSource::Env => "environment (FULLREPO_TOKEN)",
        CredentialSource::Keyring => "stored PAT (OS keychain)",
        CredentialSource::File => "stored PAT (credentials file)",
    }
}

fn source_key(c: &Credential) -> &'static str {
    match c.source {
        CredentialSource::Task => "task",
        CredentialSource::Env => "env",
        CredentialSource::Keyring | CredentialSource::File => "stored",
    }
}

/// One-line explanation of a remote error plus a hint.
fn describe(e: &RemoteError) -> (String, &'static str) {
    match e {
        RemoteError::Unauthorized { .. } => (
            e.to_string(),
            "run 'fr login <server>' (or finish/forget the task: 'fr task finish --forget')",
        ),
        RemoteError::Network(_) => (e.to_string(), "check the server URL and your network"),
        _ => (e.to_string(), "check your access with the server admin"),
    }
}

// ---------------------------------------------------------------------------------------
// whoami
// ---------------------------------------------------------------------------------------

pub fn whoami_cmd(out: &mut impl Write, a: &JsonArgs) -> anyhow::Result<i32> {
    let repo = open_repo()?;
    let cfg = load_remote(&repo)?;
    let task = TaskFile::load(repo.vcs_dir())?.filter(|t| t.matches(&cfg));
    let cred = credential_for(&repo, &cfg);

    let mut doc = json!({
        "server": cfg.base_url,
        "repository": cfg.repo_key,
        "credentials": null,
        "user": null,
        "token": null,
        "permissions": null,
    });
    let mut human: Vec<String> = vec![
        format!("Server      : {}", cfg.base_url),
        format!("Repository  : {}", cfg.repo_key),
    ];
    let mut failure: Option<(String, String)> = None;

    match &cred {
        Err(e) => {
            human.push("Credentials : none".into());
            failure = Some((format!("{e:#}"), format!("run 'fr login {}'", cfg.base_url)));
        }
        Ok(c) => {
            doc["credentials"] = json!({"source": source_key(c), "label": source_label(c)});
            human.push(format!("Credentials : {}", source_label(c)));
            if let Some(t) = &task {
                doc["token"] = json!({"kind": null, "taskRef": t.task_ref, "branch": t.branch,
                    "expiresAt": t.expires_at, "tokenId": t.token_id});
            }
            let client = client_with(&cfg, c)?;
            match client.server_get("/api/auth/self") {
                Err(e) => {
                    let (m, h) = describe(&e);
                    failure = Some((m, h.to_string()));
                }
                Ok((me, _)) => {
                    let name = me["displayName"].as_str().unwrap_or("");
                    let email = me["email"].as_str().unwrap_or("?");
                    doc["user"] = json!({"email": email, "displayName": me["displayName"],
                        "userUid": me["userUid"], "userId": me["userId"]});
                    human.push(if name.is_empty() {
                        format!("User        : {email}")
                    } else {
                        format!("User        : {name} <{email}>")
                    });
                    let kind = me["actorKind"].as_str().unwrap_or("human");
                    let agent = me["agent"].as_str();
                    let mut tok = doc["token"].take();
                    if tok.is_null() {
                        tok = json!({});
                    }
                    tok["kind"] = json!(kind);
                    tok["agent"] = json!(agent);
                    if tok.get("tokenId").is_none() {
                        tok["tokenId"] = me["tokenId"].clone();
                    }
                    let mut line = format!("Token kind  : {kind}");
                    if let Some(a) = agent {
                        line.push_str(&format!(" (agent {a})"));
                    }
                    human.push(line);
                    if let Some(t) = &task {
                        human.push(format!("Task        : {} on {}", t.task_ref, t.branch));
                        human.push(format!("Expires     : {}", t.expires_at));
                    }
                    doc["token"] = tok;
                    // Permission for this repository (best effort).
                    if let Ok(h) = client.handshake() {
                        if let Some(p) = &h.permissions {
                            doc["permissions"] = json!({"read": p.can_read, "pull": p.can_pull,
                                "push": p.can_push, "merge": p.can_merge});
                            human.push(format!(
                                "Permissions : read={} pull={} push={} merge={}",
                                p.can_read, p.can_pull, p.can_push, p.can_merge
                            ));
                        }
                    }
                }
            }
        }
    }

    if let Some((m, h)) = &failure {
        doc["error"] = json!({"message": m, "hint": h});
    }
    if a.json {
        print_json(out, &doc)?;
    } else {
        for l in &human {
            writeln!(out, "{l}")?;
        }
    }
    if let Some((m, h)) = failure {
        eprintln!("error: {m}\nhint: {h}");
        return Ok(1);
    }
    Ok(0)
}

// ---------------------------------------------------------------------------------------
// doctor
// ---------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Ok,
    Warn,
    Fail,
}

struct Check {
    name: &'static str,
    status: Status,
    message: String,
    hint: String,
}

#[derive(Default)]
struct Checks(Vec<Check>);

impl Checks {
    fn add(&mut self, name: &'static str, status: Status, message: impl Into<String>, hint: &str) {
        self.0.push(Check {
            name,
            status,
            message: message.into(),
            hint: hint.to_string(),
        });
    }
    fn ok(&mut self, name: &'static str, message: impl Into<String>) {
        self.add(name, Status::Ok, message, "");
    }
}

/// Leftover `*.lock` files under `.fullrepo` (depth <= 3).
fn lock_files(dir: &Path, depth: u32, out: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            if depth > 0 && e.file_name() != "objects" {
                lock_files(&p, depth - 1, out);
            }
        } else if p.extension().is_some_and(|x| x == "lock") {
            out.push(p.display().to_string());
        }
    }
}

fn ahead_behind(repo: &Repository, local: &str, remote: &str) -> anyhow::Result<(usize, usize)> {
    let mut g = Graph::new(repo);
    let ahead = g
        .reachable_not(&[local.to_string()], &[remote.to_string()])?
        .len();
    let behind = g
        .reachable_not(&[remote.to_string()], &[local.to_string()])?
        .len();
    Ok((ahead, behind))
}

fn clock_skew_secs(date_header: &str) -> Option<i64> {
    let server = chrono::DateTime::parse_from_rfc2822(date_header).ok()?;
    Some((chrono::Utc::now().timestamp() - server.timestamp()).abs())
}

pub fn doctor_cmd(out: &mut impl Write, a: &JsonArgs) -> anyhow::Result<i32> {
    let mut c = Checks::default();
    run_checks(&mut c);
    let failed = c.0.iter().any(|x| x.status == Status::Fail);
    if a.json {
        let checks: Vec<Value> =
            c.0.iter()
                .map(|x| {
                    json!({"name": x.name, "status": match x.status {
                    Status::Ok => "ok", Status::Warn => "warn", Status::Fail => "fail"},
                    "message": x.message, "hint": x.hint})
                })
                .collect();
        print_json(out, &json!({ "checks": checks }))?;
    } else {
        for x in &c.0 {
            let tag = match x.status {
                Status::Ok => "ok  ",
                Status::Warn => "warn",
                Status::Fail => "FAIL",
            };
            writeln!(out, "[{tag}] {}: {}", x.name, x.message)?;
            if x.status != Status::Ok && !x.hint.is_empty() {
                writeln!(out, "       hint: {}", x.hint)?;
            }
        }
    }
    Ok(if failed { 1 } else { 0 })
}

fn run_checks(c: &mut Checks) {
    // 1. repository
    let repo = match open_repo() {
        Ok(r) => r,
        Err(e) => {
            c.add(
                "repository",
                Status::Fail,
                format!("not inside a repository ({e:#})"),
                "run 'fr init' or cd into a repository",
            );
            return;
        }
    };
    match repo.head() {
        Ok(_) => c.ok(
            "repository",
            format!("repository at {}", repo.root().display()),
        ),
        Err(e) => {
            c.add(
                "repository",
                Status::Fail,
                format!("repository format unreadable: {e}"),
                "restore .fullrepo from a backup or re-clone",
            );
            return;
        }
    }

    // 2. integrity
    match fsck::fsck(&repo) {
        Ok(r) if r.has_errors() => {
            let n = r
                .findings
                .iter()
                .filter(|f| f.severity == fsck::Severity::Error)
                .count();
            let first = r
                .findings
                .iter()
                .find(|f| f.severity == fsck::Severity::Error)
                .map(|f| f.message.clone())
                .unwrap_or_default();
            c.add(
                "integrity",
                Status::Fail,
                format!("{n} error(s), first: {first}"),
                "run 'fr fsck' for details; re-fetch missing objects with 'fr fetch' or re-clone",
            );
        }
        Ok(r) => c.ok(
            "integrity",
            format!(
                "{} commit(s), {} blob(s) checked",
                r.commits_checked, r.blobs_checked
            ),
        ),
        Err(e) => c.add(
            "integrity",
            Status::Fail,
            format!("fsck failed: {e}"),
            "run 'fr fsck'",
        ),
    }

    // 3. lock files
    let mut locks = Vec::new();
    lock_files(repo.vcs_dir(), 3, &mut locks);
    if locks.is_empty() {
        c.ok("locks", "no lock files");
    } else {
        c.add(
            "locks",
            Status::Warn,
            format!("lock file(s) present: {}", locks.join(", ")),
            &format!(
                "if no fr command is running, a crashed command left it; delete {}",
                locks[0]
            ),
        );
    }

    // 4. remote + credentials
    let cfg: Option<RemoteConfig> = match load_remote(&repo) {
        Ok(cfg) => {
            c.ok(
                "remote",
                format!("{} (repository {})", cfg.base_url, cfg.repo_key),
            );
            Some(cfg)
        }
        Err(e) => {
            c.add(
                "remote",
                Status::Warn,
                format!("{e:#}"),
                "fr remote-config --url <server> --repo <key>",
            );
            None
        }
    };
    let task = TaskFile::load(repo.vcs_dir()).ok().flatten();
    let mut client: Option<RemoteClient> = None;
    if let Some(cfg) = &cfg {
        match credential_for(&repo, cfg) {
            Ok(cred) => {
                c.ok("credentials", format!("using {}", source_label(&cred)));
                client = client_with(cfg, &cred).ok();
            }
            Err(e) => c.add(
                "credentials",
                Status::Fail,
                format!("{e:#}"),
                &format!("fr login {}", cfg.base_url),
            ),
        }
    }

    // 5/6. server, auth, access, clock
    if let (Some(cfg), Some(client)) = (&cfg, &client) {
        match client.server_get("/api/auth/config") {
            Ok((_, date)) => {
                c.ok("server", format!("{} reachable", cfg.base_url));
                match date.as_deref().and_then(clock_skew_secs) {
                    Some(s) if s > 300 => c.add(
                        "clock",
                        Status::Warn,
                        format!("local clock differs from the server by {s}s"),
                        "fix your system time (token expiry checks depend on it)",
                    ),
                    Some(s) => c.ok("clock", format!("skew {s}s")),
                    None => c.add(
                        "clock",
                        Status::Warn,
                        "server sent no usable Date header",
                        "",
                    ),
                }
                match client.server_get("/api/auth/self") {
                    Ok((me, _)) => {
                        c.ok(
                            "auth",
                            format!("signed in as {}", me["email"].as_str().unwrap_or("?")),
                        );
                        match client.handshake() {
                            Ok(h) => {
                                let push = h.permissions.as_ref().map(|p| p.can_push);
                                c.ok(
                                    "access",
                                    match push {
                                        Some(true) => "repository accessible (push allowed)",
                                        Some(false) => "repository accessible (read-only)",
                                        None => "repository accessible",
                                    },
                                );
                            }
                            Err(e) => {
                                let (m, h) = describe(&e);
                                c.add("access", Status::Fail, m, h);
                            }
                        }
                    }
                    Err(e) => {
                        let (m, h) = describe(&e);
                        c.add("auth", Status::Fail, m, h);
                    }
                }
            }
            Err(e) => {
                let (m, h) = describe(&e);
                c.add("server", Status::Fail, m, h);
            }
        }
    }

    // 7. upstream
    match repo.current_branch() {
        Ok(Some(branch)) => {
            if cfg.is_none() {
                // nothing to compare with
            } else {
                match (repo.head_commit_id(), repo.refs().remote_tip(&branch)) {
                    (Ok(Some(head)), Ok(Some(up))) => match ahead_behind(&repo, &head, &up) {
                        Ok((a, b)) => c.ok(
                            "upstream",
                            format!("origin/{branch}: {a} ahead, {b} behind"),
                        ),
                        Err(e) => c.add("upstream", Status::Warn, format!("{e}"), "fr fetch"),
                    },
                    (_, Ok(None)) => c.add(
                        "upstream",
                        Status::Warn,
                        format!("branch '{branch}' has no upstream (origin/{branch})"),
                        "fr sync (pushes the branch)",
                    ),
                    _ => c.add(
                        "upstream",
                        Status::Warn,
                        "cannot read branch state",
                        "fr fsck",
                    ),
                }
            }
        }
        Ok(None) => c.add(
            "upstream",
            Status::Warn,
            "HEAD is detached",
            "fr checkout <branch>",
        ),
        Err(e) => c.add("upstream", Status::Warn, format!("{e}"), "fr fsck"),
    }

    // 8. task
    match &task {
        None => c.ok("task", "no active task"),
        Some(t) => {
            let expired = chrono::DateTime::parse_from_rfc3339(&t.expires_at)
                .map(|d| d.timestamp() <= chrono::Utc::now().timestamp())
                .unwrap_or(false);
            let on_branch = repo.current_branch().ok().flatten().as_deref() == Some(&t.branch);
            if expired {
                c.add(
                    "task",
                    Status::Fail,
                    format!("task {} token expired at {}", t.task_ref, t.expires_at),
                    "fr task finish --forget (then start a new task)",
                );
            } else if !on_branch {
                c.add(
                    "task",
                    Status::Warn,
                    format!(
                        "task {} is active but HEAD is not on {}",
                        t.task_ref, t.branch
                    ),
                    &format!("fr checkout {}", t.branch),
                );
            } else {
                c.ok(
                    "task",
                    format!(
                        "task {} on {} (expires {})",
                        t.task_ref, t.branch, t.expires_at
                    ),
                );
            }
        }
    }
}
