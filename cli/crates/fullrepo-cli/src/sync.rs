//! `fr sync` (Phase I1): `pull` for the current branch, then `push` if there is something
//! to push. Built from the same fetch/merge/push flows as the `pull` and `push` commands.

use std::io::Write;

use anyhow::bail;
use clap::Args;
use fullrepo_core::merge::{self, MergeOutcome};
use fullrepo_core::{Graph, Repository};
use fullrepo_remote::flows::{fetch, push};
use fullrepo_remote::{CommitId, CoreRepo, RemoteError};
use serde_json::json;

use crate::open_repo;
use crate::remote::{client_for, explain, print_fetch, progress_printer, refresh_access};

#[derive(Debug, Args)]
pub struct SyncArgs {
    /// Print one JSON document on stdout: {"pulled","pushed","branch","head"}
    #[arg(long)]
    pub json: bool,
}

/// Server rejections of a push in a readable form (code, rule names, server message).
pub(crate) fn explain_push(e: RemoteError) -> anyhow::Error {
    match e {
        RemoteError::Forbidden {
            message,
            code,
            detail,
        } => {
            let mut line = String::from("push rejected by the server");
            if let Some(code) = &code {
                line.push_str(&format!(" ({code}"));
                if !detail.is_empty() {
                    line.push_str(&format!(": {}", detail.join(", ")));
                }
                line.push(')');
            }
            if !message.is_empty() {
                line.push_str(&format!(": {message}"));
            }
            let hint = match code.as_deref() {
                Some("task_branch_only") => {
                    "this task token may only change its task branch; commit there or run 'fr task finish'"
                }
                Some("path_forbidden") => {
                    "the change touches paths you may not write; undo those edits"
                }
                Some("rule_violation") => {
                    "a repository rule blocks this change; fix it or open a pull request"
                }
                _ => "check your access with 'fr whoami'",
            };
            anyhow::anyhow!("{line}\nhint: {hint}")
        }
        other => explain(other),
    }
}

pub fn sync_cmd(out: &mut impl Write, a: &SyncArgs) -> anyhow::Result<i32> {
    let repo = open_repo()?;
    let mut err = std::io::stderr();
    // With --json stdout carries only the JSON document; the rest goes to stderr.
    let r = if a.json {
        sync_inner(&repo, &mut err)?
    } else {
        sync_inner(&repo, out)?
    };
    let Outcome::Done {
        pulled,
        pushed,
        branch,
        head,
    } = r
    else {
        return Ok(1);
    };
    if a.json {
        serde_json::to_writer(
            &mut *out,
            &json!({"pulled": pulled, "pushed": pushed, "branch": branch, "head": head}),
        )?;
        writeln!(out)?;
    } else if pulled == 0 && pushed == 0 {
        writeln!(out, "Already in sync")?;
    } else {
        writeln!(
            out,
            "Pulled {pulled} commit{}, pushed {pushed} commit{}",
            plural(pulled),
            plural(pushed)
        )?;
    }
    Ok(0)
}

fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

pub(crate) enum Outcome {
    Conflicts,
    Done {
        pulled: usize,
        pushed: usize,
        branch: String,
        head: Option<String>,
    },
}

/// Fetch + merge `origin/<branch>` + push. Used by `fr sync` and `fr task finish`.
pub(crate) fn sync_inner(repo: &Repository, mut out: &mut dyn Write) -> anyhow::Result<Outcome> {
    let Some(branch) = repo.current_branch()? else {
        bail!("HEAD is detached; nothing to sync\nhint: check out a branch first ('fr checkout <branch>')");
    };
    if merge::MergeState::load(repo)?.is_some() {
        bail!("a merge is in progress\nhint: resolve the conflicts, then 'fr save \"...\"' and 'fr sync' again");
    }
    let (cfg, client) = client_for(repo)?;
    let lock = repo.lock()?;
    let pp = progress_printer();
    let report = fetch(&client, &CoreRepo::new(repo, &lock), Some(&pp)).map_err(explain)?;
    refresh_access(repo, &client);
    print_fetch(&mut out, &report)?;

    // pull: merge origin/<branch> into the current branch
    let mut pulled = 0usize;
    if let Some(theirs) = repo.refs().remote_tip(&branch)? {
        let old_head = repo.head_commit_id()?;
        let label = format!("origin/{branch}");
        match merge::merge(repo, &lock, &theirs, &label)? {
            MergeOutcome::UpToDate => {}
            MergeOutcome::Conflicts {
                conflicts,
                warnings,
                ..
            } => {
                for w in warnings {
                    eprintln!("{w}");
                }
                writeln!(out, "Merge conflicts in {} file(s):", conflicts.len())?;
                for c in &conflicts {
                    writeln!(out, "  CONFLICT: {}", c.path)?;
                }
                eprintln!(
                    "hint: resolve, then fr save \"...\" and fr sync again (nothing was pushed)"
                );
                return Ok(Outcome::Conflicts);
            }
            MergeOutcome::FastForward { .. } | MergeOutcome::Merged { .. } => {
                let haves: Vec<String> = old_head.into_iter().collect();
                pulled = Graph::new(repo)
                    .reachable_not(std::slice::from_ref(&theirs), &haves)?
                    .len();
            }
        }
    }

    // push, only if the remote does not already have HEAD
    let mut pushed = 0usize;
    let head = repo.head_commit_id()?;
    if let Some(h) = &head {
        if repo.refs().remote_tip(&branch)?.as_deref() != Some(h.as_str()) {
            let id = CommitId::new(h.clone())?;
            let r = push(
                &client,
                &CoreRepo::new(repo, &lock),
                &branch,
                &id,
                Some(&pp),
            )
            .map_err(explain_push)?;
            if !r.up_to_date {
                pushed = r.commits_sent;
                writeln!(out, "Pushed {branch} to {}/{}", cfg.base_url, cfg.repo_key)?;
            }
        }
    }
    Ok(Outcome::Done {
        pulled,
        pushed,
        branch,
        head,
    })
}
