//! Local Smart Commands (Phase I).

use std::io::{self, Write};

use clap::Args;
use fullrepo_core::{fsutil, oplog, ops, report, stash, status};
use serde::{Deserialize, Serialize};

use crate::{open_repo, print_json, remote, short, specs};

#[derive(Debug, Args)]
pub struct SaveArgs {
    /// Commit message, followed by optional paths. With -m, pass only paths here.
    #[arg(value_name = "MESSAGE_OR_PATH", required_unless_present = "message")]
    values: Vec<String>,
    /// Commit message
    #[arg(short, long)]
    message: Option<String>,
}

#[derive(Debug, Args)]
pub struct ChangesArgs {
    /// Emit one JSON document
    #[arg(long)]
    json: bool,
    /// Fetch from origin before computing ahead and behind
    #[arg(long)]
    fetch: bool,
}

#[derive(Debug, Args)]
pub struct UndoArgs {
    /// Show the last ten recorded operations
    #[arg(long)]
    list: bool,
    /// Restore affected files even if they have local edits
    #[arg(long, conflicts_with = "list")]
    force: bool,
    /// Emit one JSON document
    #[arg(long)]
    json: bool,
}

pub fn save(out: &mut impl Write, args: SaveArgs) -> anyhow::Result<i32> {
    let (message, paths) = match args.message.as_deref() {
        Some(message) => (message, args.values.as_slice()),
        None => args
            .values
            .split_first()
            .map_or(("", &[][..]), |(m, p)| (m.as_str(), p)),
    };
    if message.trim().is_empty() {
        eprintln!(
            "error: commit message must not be empty\nhint: use fr save \"message\" [paths…]"
        );
        return Ok(2);
    }
    smart_result(
        save_inner(out, message, paths),
        "review your changes with 'fr changes'",
    )
}

fn save_inner(out: &mut impl Write, message: &str, paths: &[String]) -> anyhow::Result<()> {
    let repo = open_repo()?;
    let paths = specs(&repo, paths)?;
    let lock = repo.lock()?;
    match ops::save(&repo, &lock, message, &paths)? {
        Some(result) => {
            let branch = result.branch.as_deref().unwrap_or("detached HEAD");
            let message = crate::first_line(&result.commit.message);
            writeln!(
                out,
                "Saved {} on {branch}: {message} ({} files)",
                short(&result.commit.id),
                result.changes
            )?;
        }
        None => writeln!(out, "Nothing to save")?,
    }
    Ok(())
}

#[derive(Serialize)]
struct Upstream {
    ahead: usize,
    behind: usize,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Task {
    task_ref: String,
    branch: String,
}

#[derive(Serialize)]
struct Changes {
    branch: Option<String>,
    head: Option<String>,
    upstream: Option<Upstream>,
    staged: Vec<String>,
    modified: Vec<String>,
    deleted: Vec<String>,
    untracked: Vec<String>,
    conflicted: Vec<String>,
    stashes: usize,
    task: Option<Task>,
}

pub fn changes(out: &mut impl Write, args: ChangesArgs) -> anyhow::Result<i32> {
    let hint = if args.fetch {
        "check the remote configuration and run 'fr login' before retrying"
    } else {
        "run 'fr status' to inspect the repository"
    };
    smart_result(changes_inner(out, args), hint)
}

fn changes_inner(out: &mut impl Write, args: ChangesArgs) -> anyhow::Result<()> {
    let repo = open_repo()?;
    if args.fetch {
        remote::fetch_cmd(&mut io::sink())?;
    }
    let branch = repo.current_branch()?;
    let head = repo.head_commit_id()?;
    let upstream = match &branch {
        Some(name) => report::upstream_info(&repo, name, head.as_deref())?.map(|info| Upstream {
            ahead: info.ahead,
            behind: info.behind,
        }),
        None => None,
    };
    let status = status::status(&repo, status::StatusOptions::default())?;
    let (deleted, modified): (Vec<_>, Vec<_>) = status
        .unstaged
        .into_iter()
        .partition(|(_, change)| *change == status::Change::Deleted);
    let paths =
        |group: Vec<(String, status::Change)>| group.into_iter().map(|(path, _)| path).collect();
    let task = fsutil::read_optional(&repo.vcs_dir().join("task.json"))?
        .map(|bytes| {
            serde_json::from_slice(&bytes)
                .map_err(|_| anyhow::anyhow!("cannot read task metadata from .fullrepo/task.json"))
        })
        .transpose()?;
    let changes = Changes {
        branch,
        head,
        upstream,
        staged: paths(status.staged),
        modified: paths(modified),
        deleted: paths(deleted),
        untracked: status.untracked,
        conflicted: status.conflicts,
        stashes: stash::list(&repo)?.len(),
        task,
    };
    if args.json {
        return print_json(out, &changes);
    }

    let detached = format!(
        "detached HEAD at {}",
        short(changes.head.as_deref().unwrap_or("unknown"))
    );
    let label = changes.branch.as_deref().unwrap_or(&detached);
    let groups = [
        ("Staged", &changes.staged),
        ("Modified", &changes.modified),
        ("Deleted", &changes.deleted),
        ("Untracked", &changes.untracked),
        ("Conflicted", &changes.conflicted),
    ];
    let in_sync = changes
        .upstream
        .as_ref()
        .is_none_or(|u| u.ahead == 0 && u.behind == 0);
    if groups.iter().all(|(_, files)| files.is_empty()) && in_sync {
        writeln!(out, "Nothing changed on {label}")?;
    } else {
        writeln!(out, "Changes on {label}")?;
    }
    if let (Some(branch), Some(upstream)) = (&changes.branch, &changes.upstream) {
        writeln!(
            out,
            "origin/{branch}: {} ahead, {} behind",
            upstream.ahead, upstream.behind
        )?;
    }
    for (label, files) in groups {
        if !files.is_empty() {
            writeln!(out, "{label}:")?;
            for path in files {
                writeln!(out, "  {path}")?;
            }
        }
    }
    writeln!(out, "Stashes: {}", changes.stashes)?;
    if let Some(task) = changes.task {
        writeln!(out, "Task {} ({})", task.task_ref, task.branch)?;
    }
    Ok(())
}

#[derive(Serialize)]
struct Operation<'a> {
    id: u64,
    kind: &'a str,
    time: &'a str,
    args: &'a str,
}

impl<'a> From<&'a oplog::Entry> for Operation<'a> {
    fn from(entry: &'a oplog::Entry) -> Self {
        Self {
            id: entry.id,
            kind: &entry.kind,
            time: &entry.time,
            args: &entry.args,
        }
    }
}

pub fn undo(out: &mut impl Write, args: UndoArgs) -> anyhow::Result<i32> {
    smart_result(
        undo_inner(out, args),
        "review the latest operation with 'fr undo --list'",
    )
}

fn undo_inner(out: &mut impl Write, args: UndoArgs) -> anyhow::Result<()> {
    let repo = open_repo()?;
    let lock = repo.lock()?;
    if args.list {
        let entries = oplog::list(&repo, 10)?;
        if args.json {
            return print_json(
                out,
                &entries.iter().map(Operation::from).collect::<Vec<_>>(),
            );
        }
        if entries.is_empty() {
            writeln!(out, "No operations recorded")?;
        }
        for entry in entries {
            writeln!(
                out,
                "{} {} {} {}",
                entry.id, entry.kind, entry.time, entry.args
            )?;
        }
        return Ok(());
    }

    let Some(entry) = oplog::undo(&repo, &lock, args.force)? else {
        if args.json {
            return print_json(out, &serde_json::json!({"undone": null}));
        }
        writeln!(out, "Nothing to undo")?;
        return Ok(());
    };
    if args.json {
        return print_json(
            out,
            &serde_json::json!({
                "undone": Operation::from(&entry),
                "head_before": entry.head_after,
                "head_after": entry.head_before,
            "tip_before": entry.tip_after(),
            "tip_after": entry.tip_before(),
            }),
        );
    }
    let old = entry
        .head_after
        .strip_prefix("ref: refs/heads/")
        .unwrap_or_else(|| short(&entry.head_after));
    let new = entry
        .head_before
        .strip_prefix("ref: refs/heads/")
        .unwrap_or_else(|| short(&entry.head_before));
    let old_tip = entry.tip_after().map(short).unwrap_or("unborn");
    let new_tip = entry.tip_before().map(short).unwrap_or("unborn");
    writeln!(
        out,
        "Undid {} ({}): HEAD {old} [{old_tip}] → {new} [{new_tip}]",
        entry.kind, entry.args
    )?;
    Ok(())
}

fn smart_result(result: anyhow::Result<()>, fallback_hint: &str) -> anyhow::Result<i32> {
    match result {
        Ok(()) => Ok(0),
        Err(error) => {
            let message = format!("{error:#}");
            let (message, hint) = if message == "already pushed; make a new commit that reverts it"
            {
                (
                    "the operation would undo a pushed commit".to_string(),
                    message.as_str(),
                )
            } else if let Some((line, hint)) = message.split_once("\nhint: ") {
                (line.lines().collect::<Vec<_>>().join(" "), hint)
            } else if let Some((line, hint)) = message
                .rsplit_once('\n')
                .filter(|(_, hint)| hint.starts_with("fix them"))
            {
                (
                    line.lines().map(str::trim).collect::<Vec<_>>().join(" "),
                    hint,
                )
            } else {
                (
                    message.lines().map(str::trim).collect::<Vec<_>>().join(" "),
                    fallback_hint,
                )
            };
            eprintln!("error: {message}\nhint: {hint}");
            Ok(1)
        }
    }
}
