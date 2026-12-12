// `fullrepo` — command-line front end. Thin: parse args, call `fullrepo-core`, print, map
// errors to exit codes (0 ok, 1 failed, 2 usage, 128 not a repository / corrupted).

#[cfg(unix)]
mod agent;
mod doctor;
mod remote;
mod selfupdate;
mod smart;
mod sync;
mod task;

use anyhow::Context;
use clap::{Parser, Subcommand};
use fullrepo_core::checkout;
use fullrepo_core::merge::{self, ConflictKind, MergeOutcome, MergeState};
use fullrepo_core::ops::{self, ResetMode};
use fullrepo_core::status::{Change, StatusOptions};
use fullrepo_core::{fsck, revision, Head, Repository};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(name = env!("CARGO_BIN_NAME"), version = fullrepo_remote::release::VERSION, about = "FullRepo version control")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Stage and commit changes in one operation
    Save(smart::SaveArgs),
    /// Summarize local changes and upstream divergence
    Changes(smart::ChangesArgs),
    /// Undo or list recent local operations
    Undo(smart::UndoArgs),
    /// Create an empty repository
    Init { dir: Option<PathBuf> },
    /// Stage files (directories recursively, including deletions)
    Add {
        /// Stage everything in the work tree
        #[arg(short = 'A', long = "all")]
        all: bool,
        /// Allow adding ignored files
        #[arg(short, long)]
        force: bool,
        paths: Vec<String>,
    },
    /// Remove files from the index (and the work tree)
    Rm {
        #[arg(long)]
        cached: bool,
        #[arg(short = 'r')]
        recursive: bool,
        #[arg(short, long)]
        force: bool,
        #[arg(required = true)]
        paths: Vec<String>,
    },
    /// Restore work-tree files from the index, or unstage (--staged)
    Restore {
        #[arg(long, alias = "cached")]
        staged: bool,
        #[arg(required = true)]
        paths: Vec<String>,
    },
    /// Record the index as a new commit
    Commit {
        #[arg(short, long)]
        message: Option<String>,
        #[arg(long)]
        allow_empty: bool,
    },
    /// Show the working tree status
    Status {
        #[arg(short, long)]
        short: bool,
        #[arg(short, long)]
        verbose: bool,
        /// Machine-readable output (DESIGN §3.1); paths are repository-root relative
        #[arg(long, conflicts_with_all = ["short", "verbose"])]
        json: bool,
    },
    /// Show changes (work tree vs index, or index vs HEAD with --staged)
    Diff {
        #[arg(long, alias = "cached")]
        staged: bool,
        paths: Vec<String>,
    },
    /// Show commit history
    Log {
        #[arg(short = 'n', long = "max-count")]
        n: Option<usize>,
        #[arg(long)]
        oneline: bool,
        /// One line per commit: short id, date, message
        #[arg(long)]
        short: bool,
        /// List changed files (vs first parent) with +/- line counts
        #[arg(long)]
        stat: bool,
        #[arg(long)]
        graph: bool,
        /// Start from this revision instead of HEAD
        #[arg(short = 'r', long = "rev")]
        rev: Option<String>,
        /// Start from every branch and remote-tracking tip
        #[arg(long, conflicts_with = "rev")]
        all: bool,
        /// Machine-readable output: a JSON array of commits (with --stat: changed files)
        #[arg(long, conflicts_with_all = ["oneline", "short", "graph"])]
        json: bool,
        /// Only commits touching this path
        path: Option<String>,
    },
    /// Show a commit (with changed files), or a file's content with `<rev>:<path>` / `:<path>`
    Show {
        /// Machine-readable commit output (not with `<rev>:<path>`)
        #[arg(long)]
        json: bool,
        /// `<rev>` | `<rev>:<path>` (file at that commit) | `:<path>` (file in the index)
        target: String,
    },
    /// Save tracked changes (index + work tree) away and restore them later
    Stash {
        #[command(subcommand)]
        cmd: Option<StashCmd>,
        /// Stash message (same as `stash push -m`)
        #[arg(short, long)]
        message: Option<String>,
    },
    /// List, create, delete or rename branches
    Branch {
        #[arg(short = 'd', long = "delete", conflicts_with_all = ["force_delete", "rename"])]
        delete: bool,
        #[arg(short = 'D', long = "force-delete", conflicts_with = "rename")]
        force_delete: bool,
        #[arg(short = 'm', long = "move")]
        rename: bool,
        #[arg(short = 'r', long = "remotes")]
        remotes: bool,
        #[arg(short = 'a', long = "all")]
        all: bool,
        /// Machine-readable listing of local and remote-tracking branches (-r: remote only)
        #[arg(long, conflicts_with_all = ["delete", "force_delete", "rename"])]
        json: bool,
        args: Vec<String>,
    },
    /// Switch branches, detach at a commit, or restore files (-- <paths>)
    Checkout {
        #[arg(short = 'b')]
        new_branch: Option<String>,
        #[arg(short, long)]
        force: bool,
        target: Option<String>,
        #[arg(last = true)]
        paths: Vec<String>,
    },
    /// Merge a branch into the current branch
    Merge {
        #[arg(long = "continue", conflicts_with = "abort")]
        cont: bool,
        #[arg(long)]
        abort: bool,
        branch: Option<String>,
    },
    /// Move HEAD (and optionally index / work tree) to a commit
    Reset {
        #[arg(long, conflicts_with_all = ["mixed", "hard"])]
        soft: bool,
        #[arg(long, conflicts_with = "hard")]
        mixed: bool,
        #[arg(long)]
        hard: bool,
        rev: Option<String>,
    },
    /// Show the reflog
    Reflog {
        #[arg(short = 'b', long)]
        branch: Option<String>,
        #[arg(short = 'n', long = "max-count")]
        n: Option<usize>,
    },
    /// Verify repository integrity
    Fsck {
        #[arg(short, long)]
        quiet: bool,
    },
    /// Show cached path access for this repository
    Access {
        /// Repository-relative file or directory
        path: Option<String>,
        #[arg(long)]
        json: bool,
    },
    // ---- network commands (see remote.rs) ----
    /// Sign in to a FullRepo server through the browser (SSO device login)
    Login(remote::LoginArgs),
    /// Revoke the stored access token and sign out of a FullRepo server
    Logout(remote::LogoutArgs),
    /// Configure the remote (.fullrepo/remote.json)
    RemoteConfig(remote::RemoteConfigArgs),
    /// Check access to the remote repository
    RemoteHandshake,
    /// Clone a repository
    Clone(remote::CloneArgs),
    /// Download new commits/objects and update origin/* refs
    Fetch,
    /// Create or delete a tag on the configured remote
    Tag {
        /// Tag name
        name: String,
        /// Tag message
        #[arg(short, long, conflicts_with = "delete")]
        message: Option<String>,
        /// Delete the tag on the server
        #[arg(short, long)]
        delete: bool,
    },
    /// Fetch and merge origin/<branch> into the current branch
    Pull(remote::PullArgs),
    /// Upload the current branch
    Push,
    /// Check out a release snapshot (detached)
    Revert(remote::RevertArgs),
    /// Pull the current branch, then push what the server does not have yet
    Sync(sync::SyncArgs),
    /// Show who the server thinks you are (user, token kind, task)
    Whoami(doctor::JsonArgs),
    /// Check the repository, credentials, server and task for problems
    Doctor(doctor::JsonArgs),
    /// Work on a task: task token + ai/<taskRef> branch (start, status, finish)
    #[command(subcommand)]
    Task(task::TaskCmd),
    /// Install a newer fr from your FullRepo server, verified by SHA-256 (or --check, --rollback)
    SelfUpdate(selfupdate::SelfUpdateArgs),
    /// Connect this machine to FullRepo for your AI clients (setup, share, start, stop, status)
    #[cfg(unix)]
    #[command(subcommand)]
    Agent(agent::AgentCmd),
}

#[derive(Subcommand)]
enum StashCmd {
    /// Save the changes and reset tracked files to HEAD (default)
    Push {
        #[arg(short, long)]
        message: Option<String>,
    },
    /// Re-apply the newest stash and drop it (refuses on conflicts)
    Pop,
    /// List stashes, newest first
    List,
}

fn print_json(out: &mut impl Write, v: &impl serde::Serialize) -> anyhow::Result<()> {
    serde_json::to_writer(&mut *out, v)?;
    writeln!(out)?;
    Ok(())
}

fn main() {
    #[cfg(unix)]
    agent::supervise_if_asked();
    let cli = Cli::parse();
    let code = match run(cli) {
        Ok(c) => c,
        Err(e) => report(&e),
    };
    let _ = std::io::stdout().flush();
    std::process::exit(code);
}

fn report(e: &anyhow::Error) -> i32 {
    let core = e
        .chain()
        .find_map(|c| c.downcast_ref::<fullrepo_core::Error>());
    let code = core.map(|c| c.exit_code()).unwrap_or(1);
    let msg = format!("{e:#}");
    if code == 128 {
        eprintln!("fatal: {msg}");
    } else {
        eprintln!("error: {msg}");
    }
    code
}

fn cwd() -> anyhow::Result<PathBuf> {
    let c = std::env::current_dir().context("cannot determine current directory")?;
    Ok(std::fs::canonicalize(&c).unwrap_or(c))
}

fn open_repo() -> anyhow::Result<Repository> {
    Ok(Repository::discover(&cwd()?)?)
}

fn specs(repo: &Repository, paths: &[String]) -> anyhow::Result<Vec<String>> {
    let cwd = cwd()?;
    paths
        .iter()
        .map(|p| {
            Ok(fullrepo_core::paths::user_path_to_repo(
                repo.root(),
                &cwd,
                p,
            )?)
        })
        .collect()
}

fn short(id: &str) -> &str {
    let n = id
        .char_indices()
        .nth(12)
        .map(|(i, _)| i)
        .unwrap_or(id.len());
    &id[..n]
}

/// Print a repo-relative path relative to the current directory (like git).
fn display_path(repo: &Repository, cwd: &Path, rel: &str) -> String {
    match cwd.strip_prefix(repo.root()) {
        Ok(c) if !c.as_os_str().is_empty() => {}
        _ => return rel.to_string(),
    }
    let abs = fullrepo_core::paths::to_fs_path(repo.root(), rel);
    let mut up = PathBuf::new();
    let mut base = cwd.to_path_buf();
    loop {
        if let Ok(r) = abs.strip_prefix(&base) {
            return up.join(r).to_string_lossy().replace('\\', "/");
        }
        if !base.pop() {
            return rel.to_string();
        }
        up.push("..");
    }
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("")
}

fn run(cli: Cli) -> anyhow::Result<i32> {
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    let code = run_cmd(cli.cmd, &mut out)?;
    out.flush()?;
    Ok(code)
}

fn run_cmd(cmd: Cmd, out: &mut impl Write) -> anyhow::Result<i32> {
    match cmd {
        Cmd::Save(args) => return smart::save(out, args),
        Cmd::Changes(args) => return smart::changes(out, args),
        Cmd::Undo(args) => return smart::undo(out, args),
        Cmd::Init { dir } => {
            let d = match dir {
                Some(d) => d,
                None => cwd()?,
            };
            let repo = Repository::init(&d)?;
            writeln!(
                out,
                "Initialized empty FullRepo repository in {}",
                repo.vcs_dir().display()
            )?;
        }
        Cmd::Add { all, force, paths } => {
            let repo = open_repo()?;
            let specs = if all && paths.is_empty() {
                vec![String::new()]
            } else if paths.is_empty() {
                anyhow::bail!(
                    "nothing specified, nothing added (maybe you wanted 'add -A' or 'add .')"
                );
            } else {
                specs(&repo, &paths)?
            };
            let lock = repo.lock()?;
            let r = ops::add(&repo, &lock, &specs, force)?;
            for p in &r.resolved {
                writeln!(out, "resolved: {p}")?;
            }
            for p in &r.skipped {
                eprintln!("warning: skipping '{p}': not a regular file");
            }
        }
        Cmd::Rm {
            cached,
            recursive,
            force,
            paths,
        } => {
            let repo = open_repo()?;
            let specs = specs(&repo, &paths)?;
            let lock = repo.lock()?;
            for p in ops::rm(&repo, &lock, &specs, cached, recursive, force)? {
                writeln!(out, "rm '{p}'")?;
            }
        }
        Cmd::Restore { staged, paths } => {
            let repo = open_repo()?;
            let specs = specs(&repo, &paths)?;
            let lock = repo.lock()?;
            ops::restore(&repo, &lock, &specs, staged)?;
        }
        Cmd::Commit {
            message,
            allow_empty,
        } => {
            let repo = open_repo()?;
            let lock = repo.lock()?;
            let r = ops::commit(&repo, &lock, message.as_deref(), allow_empty)?;
            let where_ = r.branch.clone().unwrap_or_else(|| "detached HEAD".into());
            let root = if r.root_commit { " (root-commit)" } else { "" };
            writeln!(
                out,
                "[{where_}{root} {}] {}",
                short(&r.commit.id),
                first_line(&r.commit.message)
            )?;
            writeln!(out, " {} file(s) changed", r.changes)?;
        }
        Cmd::Status { json: true, .. } => {
            let repo = open_repo()?;
            print_json(out, &fullrepo_core::report::status_report(&repo)?)?;
        }
        Cmd::Status {
            short: s, verbose, ..
        } => {
            let repo = open_repo()?;
            let st = fullrepo_core::status::status(&repo, StatusOptions::default())?;
            print_status(out, &repo, &st, s, verbose)?;
        }
        Cmd::Diff { staged, paths } => {
            let repo = open_repo()?;
            let specs = specs(&repo, &paths)?;
            let diffs = if staged {
                fullrepo_core::diff::diff_staged(&repo, &specs)?
            } else {
                fullrepo_core::diff::diff_worktree(&repo, &specs)?
            };
            for d in diffs {
                out.write_all(d.as_bytes())?;
            }
        }
        Cmd::Log {
            n,
            oneline,
            short: short_fmt,
            stat,
            graph,
            rev,
            all,
            json,
            path,
        } => {
            let repo = open_repo()?;
            let starts = if all {
                repo.all_ref_tips()?
            } else {
                match rev {
                    Some(r) => vec![revision::resolve(&repo, &r)?],
                    None => match repo.head_commit_id()? {
                        Some(id) => vec![id],
                        None if json => vec![],
                        None => {
                            let b = repo.current_branch()?.unwrap_or_default();
                            anyhow::bail!(
                                "your current branch '{b}' does not have any commits yet"
                            );
                        }
                    },
                }
            };
            let path = match path {
                Some(p) => Some(specs(&repo, &[p])?.remove(0)),
                None => None,
            };
            let head = repo.head_commit_id()?;
            let commits = fullrepo_core::log::walk(
                &repo,
                &starts,
                &fullrepo_core::log::LogOptions {
                    max: n,
                    path: path.clone(),
                },
            )?;
            if json {
                let list = commits
                    .iter()
                    .map(|c| fullrepo_core::report::commit_report(&repo, c, stat, path.as_deref()))
                    .collect::<Result<Vec<_>, _>>()?;
                print_json(out, &list)?;
                return Ok(0);
            }
            for c in commits {
                let star = match (graph, c.merge_parent.is_some()) {
                    (false, _) => "",
                    (true, true) => "*   ",
                    (true, false) => "* ",
                };
                let bar = if graph { "| " } else { "" };
                if oneline || short_fmt {
                    if oneline {
                        writeln!(out, "{star}{} {}", short(&c.id), first_line(&c.message))?;
                    } else {
                        let mark = if head.as_deref() == Some(c.id.as_str()) {
                            "(HEAD) "
                        } else {
                            ""
                        };
                        writeln!(
                            out,
                            "{star}{} {mark}{} {}",
                            short(&c.id),
                            display_date(&c.timestamp),
                            first_line(&c.message)
                        )?;
                    }
                    if stat {
                        print_stat(out, &repo, &c, path.as_deref(), bar)?;
                    }
                    continue;
                }
                writeln!(out, "{star}commit {}", c.id)?;
                if let (Some(p1), Some(p2)) = (&c.parent, &c.merge_parent) {
                    writeln!(out, "{bar}Merge: {} {}", short(p1), short(p2))?;
                }
                if let Some(a) = &c.author_uid {
                    writeln!(out, "{bar}Author: {a}")?;
                }
                writeln!(out, "{bar}Date:   {}", c.timestamp)?;
                writeln!(out, "{bar}")?;
                for l in c.message.lines() {
                    writeln!(out, "{bar}    {l}")?;
                }
                writeln!(out, "{bar}")?;
                if stat {
                    print_stat(out, &repo, &c, path.as_deref(), bar)?;
                }
            }
        }
        Cmd::Branch {
            delete,
            force_delete,
            rename,
            remotes,
            all,
            json,
            args,
        } => {
            let repo = open_repo()?;
            if json {
                if !args.is_empty() {
                    anyhow::bail!("--json only lists branches");
                }
                let r = fullrepo_core::report::branch_report(&repo, !remotes || all, true)?;
                print_json(out, &r)?;
                return Ok(0);
            }
            if delete || force_delete {
                if args.is_empty() {
                    anyhow::bail!("branch name required");
                }
                let lock = repo.lock()?;
                for name in &args {
                    let tip = ops::delete_branch(&repo, &lock, name, force_delete)?;
                    writeln!(
                        out,
                        "Deleted branch {name} (was {}).",
                        tip.as_deref().map(short).unwrap_or("unborn")
                    )?;
                }
            } else if rename {
                let (old, new) = match args.as_slice() {
                    [new] => (
                        repo.current_branch()?
                            .context("HEAD is detached; specify the branch to rename")?,
                        new.clone(),
                    ),
                    [old, new] => (old.clone(), new.clone()),
                    _ => anyhow::bail!("usage: fullrepo branch -m [<old>] <new>"),
                };
                let lock = repo.lock()?;
                ops::rename_branch(&repo, &lock, &old, &new)?;
                writeln!(out, "Renamed branch '{old}' to '{new}'")?;
            } else if args.is_empty() || remotes || all {
                if !args.is_empty() {
                    anyhow::bail!("-r/-a only list branches");
                }
                let show_local = !remotes || all;
                let list = ops::list_branches(&repo, show_local, remotes || all)?;
                if let Head::Detached(id) = repo.head()? {
                    if show_local {
                        writeln!(out, "* (HEAD detached at {})", short(&id))?;
                    }
                }
                for b in list {
                    let mark = if b.current { "* " } else { "  " };
                    let name = if b.remote && all {
                        format!("remotes/{}", b.name)
                    } else {
                        b.name.clone()
                    };
                    match &b.tip {
                        Some(t) => writeln!(out, "{mark}{name}  {}", short(t))?,
                        None => writeln!(out, "{mark}{name}  (no commits yet)")?,
                    }
                }
            } else {
                let (name, start) = match args.as_slice() {
                    [n] => (n.clone(), None),
                    [n, s] => (n.clone(), Some(s.clone())),
                    _ => anyhow::bail!("usage: fullrepo branch <name> [<start>]"),
                };
                let lock = repo.lock()?;
                let id = ops::create_branch(&repo, &lock, &name, start.as_deref())?;
                writeln!(out, "Created branch '{name}' at {}", short(&id))?;
            }
        }
        Cmd::Show { json, target } => {
            let repo = open_repo()?;
            return show_cmd(out, &repo, json, &target);
        }
        Cmd::Stash { cmd, message } => {
            let repo = open_repo()?;
            match cmd {
                None | Some(StashCmd::Push { .. }) => {
                    let message = match cmd {
                        Some(StashCmd::Push { message: m }) => m.or(message),
                        _ => message,
                    };
                    let lock = repo.lock()?;
                    let e = fullrepo_core::stash::push(&repo, &lock, message.as_deref())?;
                    writeln!(
                        out,
                        "Saved working directory and index state: {}",
                        e.message
                    )?;
                }
                Some(StashCmd::Pop) => {
                    let lock = repo.lock()?;
                    let e = fullrepo_core::stash::pop(&repo, &lock)?;
                    writeln!(out, "Applied and dropped stash: {}", e.message)?;
                }
                Some(StashCmd::List) => {
                    for (i, e) in fullrepo_core::stash::list(&repo)?.iter().enumerate() {
                        let on = e.branch.as_deref().unwrap_or("(detached HEAD)");
                        writeln!(out, "stash@{{{i}}}: On {on}: {}", e.message)?;
                    }
                }
            }
        }
        Cmd::Checkout {
            new_branch,
            force,
            target,
            paths,
        } => {
            let repo = open_repo()?;
            if !paths.is_empty() {
                if new_branch.is_some() {
                    anyhow::bail!("-b cannot be used with paths");
                }
                let specs = specs(&repo, &paths)?;
                let lock = repo.lock()?;
                let restored = checkout::checkout_paths(&repo, &lock, target.as_deref(), &specs)?;
                writeln!(out, "Updated {} path(s)", restored.len())?;
                return Ok(0);
            }
            let lock = repo.lock()?;
            if let Some(name) = new_branch {
                let o =
                    checkout::checkout_new_branch(&repo, &lock, &name, target.as_deref(), force)?;
                print_switch(out, &o.report)?;
                writeln!(out, "Switched to a new branch '{name}'")?;
                return Ok(0);
            }
            let Some(target) = target else {
                anyhow::bail!(
                    "usage: fullrepo checkout <branch> | <commit> | -b <name> [<start>] | -- <paths>"
                );
            };
            if repo.refs().branch_exists(&target) {
                let o = checkout::checkout_branch(&repo, &lock, &target, force)?;
                print_switch(out, &o.report)?;
                if o.already_there {
                    writeln!(out, "Already on '{target}'")?;
                } else {
                    writeln!(out, "Switched to branch '{target}'")?;
                }
            } else {
                let id = revision::resolve(&repo, &target)?;
                let o = checkout::checkout_detached(&repo, &lock, &id, force)?;
                print_switch(out, &o.report)?;
                writeln!(out, "HEAD is now at {} (detached)", short(&id))?;
                writeln!(
                    out,
                    "You are in 'detached HEAD' state. Commits made here move HEAD only;\n\
                     create a branch with 'fullrepo checkout -b <name>' to keep them."
                )?;
            }
        }
        Cmd::Merge {
            cont,
            abort,
            branch,
        } => return run_merge(out, cont, abort, branch),
        Cmd::Reset {
            soft,
            mixed: _,
            hard,
            rev,
        } => {
            let repo = open_repo()?;
            let mode = if soft {
                ResetMode::Soft
            } else if hard {
                ResetMode::Hard
            } else {
                ResetMode::Mixed
            };
            let rev = rev.unwrap_or_else(|| "HEAD".to_string());
            let lock = repo.lock()?;
            let id = ops::reset(&repo, &lock, &rev, mode)?;
            let c = repo.read_commit(&id)?;
            let prefix = match mode {
                ResetMode::Mixed => "Mixed reset: HEAD is now at",
                _ => "HEAD is now at",
            };
            writeln!(out, "{prefix} {} {}", short(&id), first_line(&c.message))?;
        }
        Cmd::Reflog { branch, n } => {
            let repo = open_repo()?;
            let (label, entries) = match &branch {
                Some(b) => (b.clone(), repo.reflog().read_branch(b)?),
                None => ("HEAD".to_string(), repo.reflog().read_head()?),
            };
            for (i, e) in entries.iter().enumerate().take(n.unwrap_or(usize::MAX)) {
                if e.message.is_empty() {
                    writeln!(out, "{} {label}@{{{i}}}: {}", short(&e.new), e.action)?;
                } else {
                    writeln!(
                        out,
                        "{} {label}@{{{i}}}: {}: {}",
                        short(&e.new),
                        e.action,
                        e.message
                    )?;
                }
            }
        }
        Cmd::Fsck { quiet } => {
            let repo = open_repo()?;
            let r = fsck::fsck(&repo)?;
            for f in &r.findings {
                let tag = match f.severity {
                    fsck::Severity::Info => "info",
                    fsck::Severity::Warning => "warning",
                    fsck::Severity::Error => "error",
                };
                if quiet && f.severity != fsck::Severity::Error {
                    continue;
                }
                writeln!(out, "{tag}: {}", f.message)?;
            }
            if !quiet {
                writeln!(
                    out,
                    "checked {} commit(s), {} blob(s)",
                    r.commits_checked, r.blobs_checked
                )?;
            }
            if r.has_errors() {
                return Ok(1);
            }
        }
        Cmd::Access { path, json } => {
            use fullrepo_core::path_access::{validate_pattern, EffectiveAccess, PathAccess};
            let repo = open_repo()?;
            let policy = EffectiveAccess::load(&repo)?;
            let label = |access| match access {
                PathAccess::Read => "read",
                PathAccess::Write => "write",
            };
            if let Some(path) = path {
                validate_pattern(&path)?;
                let access = policy.access(&path);
                if json {
                    writeln!(out, "{}", serde_json::json!({"path":path,"access":access}))?;
                } else {
                    writeln!(out, "{path}\t{}", label(access))?;
                }
            } else if json {
                writeln!(out, "{}", serde_json::to_string(&policy)?)?;
            } else {
                writeln!(out, "Default: {}", label(policy.default))?;
                for rule in policy.rules {
                    writeln!(out, "{}\t{}", rule.path, label(rule.access))?;
                }
            }
        }
        Cmd::Login(a) => return remote::login_cmd(out, &a),
        Cmd::SelfUpdate(a) => return selfupdate::run(out, a),
        #[cfg(unix)]
        Cmd::Agent(a) => return agent::run(out, a),
        Cmd::Logout(a) => return remote::logout_cmd(out, &a),
        Cmd::RemoteConfig(a) => return remote::remote_config_cmd(out, &a),
        Cmd::RemoteHandshake => return remote::handshake_cmd(out),
        Cmd::Clone(a) => return remote::clone_cmd(out, &a),
        Cmd::Fetch => return remote::fetch_cmd(out),
        Cmd::Tag {
            name,
            message,
            delete,
        } => return remote::tag_cmd(out, &name, message.as_deref(), delete),
        Cmd::Pull(a) => return remote::pull_cmd(out, &a),
        Cmd::Push => return remote::push_cmd(out),
        Cmd::Revert(a) => return remote::revert_cmd(out, &a),
        Cmd::Sync(a) => return sync::sync_cmd(out, &a),
        Cmd::Whoami(a) => return doctor::whoami_cmd(out, &a),
        Cmd::Doctor(a) => return doctor::doctor_cmd(out, &a),
        Cmd::Task(c) => return task::task_cmd(out, c),
    }
    Ok(0)
}

/// `show <rev>`, `show <rev>:<path>`, `show :<path>`.
fn show_cmd(
    out: &mut impl Write,
    repo: &Repository,
    json: bool,
    target: &str,
) -> anyhow::Result<i32> {
    if let Some((rev, path)) = target.split_once(':') {
        if json {
            anyhow::bail!("--json cannot be combined with <rev>:<path>");
        }
        fullrepo_core::validate_repo_path(path)?;
        let (hash, what) = if rev.is_empty() {
            (
                repo.load_index()?.entries.get(path).map(|e| e.hash),
                "the index".to_string(),
            )
        } else {
            let id = revision::resolve(repo, rev)?;
            (
                repo.read_commit(&id)?.files.get(path).copied(),
                format!("'{rev}'"),
            )
        };
        let hash = hash.with_context(|| format!("path '{path}' does not exist in {what}"))?;
        out.write_all(&repo.objects().read(&hash)?)?;
        return Ok(0);
    }
    let id = revision::resolve(repo, target)?;
    let c = repo.read_commit(&id)?;
    if json {
        print_json(
            out,
            &fullrepo_core::report::commit_report(repo, &c, true, None)?,
        )?;
        return Ok(0);
    }
    writeln!(out, "commit {}", c.id)?;
    if let (Some(p1), Some(p2)) = (&c.parent, &c.merge_parent) {
        writeln!(out, "Merge: {} {}", short(p1), short(p2))?;
    }
    if let Some(a) = &c.author_uid {
        writeln!(out, "Author: {a}")?;
    }
    writeln!(out, "Date:   {}\n", c.timestamp)?;
    for l in c.message.lines() {
        writeln!(out, "    {l}")?;
    }
    writeln!(out)?;
    print_stat(out, repo, &c, None, "")?;
    Ok(0)
}

fn run_merge(
    out: &mut impl Write,
    cont: bool,
    abort: bool,
    branch: Option<String>,
) -> anyhow::Result<i32> {
    let repo = open_repo()?;
    if abort {
        let lock = repo.lock()?;
        let ours = merge::abort(&repo, &lock)?;
        writeln!(out, "Merge aborted; restored {}", short(&ours))?;
        return Ok(0);
    }
    if cont {
        if MergeState::load(&repo)?.is_none() {
            anyhow::bail!("there is no merge in progress (MERGE_STATE missing)");
        }
        let lock = repo.lock()?;
        let r = ops::commit_merge(&repo, &lock)?;
        writeln!(out, "Merge completed: {}", short(&r.commit.id))?;
        return Ok(0);
    }
    let Some(branch) = branch else {
        match MergeState::load(&repo)? {
            Some(s) => {
                writeln!(out, "Merge in progress with '{}'", s.theirs_label)?;
                for c in &s.conflicts {
                    writeln!(out, "  unresolved: {c}")?;
                }
            }
            None => writeln!(out, "No merge in progress")?,
        }
        return Ok(0);
    };
    let theirs = revision::resolve(&repo, &branch)?;
    let lock = repo.lock()?;
    let o = merge::merge(&repo, &lock, &theirs, &branch)?;
    print_merge_outcome(out, o)
}

fn print_merge_outcome(out: &mut impl Write, o: MergeOutcome) -> anyhow::Result<i32> {
    match o {
        MergeOutcome::UpToDate => writeln!(out, "Already up to date.")?,
        MergeOutcome::FastForward { from, to, report } => {
            writeln!(
                out,
                "Updating {}..{}",
                from.as_deref().map(short).unwrap_or("(none)"),
                short(&to)
            )?;
            writeln!(out, "Fast-forward")?;
            print_switch(out, &report)?;
        }
        MergeOutcome::Merged {
            commit,
            changed,
            warnings,
            ..
        } => {
            for w in warnings {
                eprintln!("{w}");
            }
            writeln!(
                out,
                "Merge made by the 'three-way' strategy: {} ({changed} file(s) changed)",
                short(&commit)
            )?;
        }
        MergeOutcome::Conflicts {
            conflicts,
            warnings,
            ..
        } => {
            for w in warnings {
                eprintln!("{w}");
            }
            for c in &conflicts {
                let what = match c.kind {
                    ConflictKind::Content => "content",
                    ConflictKind::AddAdd => "add/add",
                    ConflictKind::DeletedByUs => "modify/delete (deleted in HEAD)",
                    ConflictKind::DeletedByThem => "modify/delete (deleted in theirs)",
                    ConflictKind::Binary => "binary (theirs saved as <path>~theirs)",
                };
                writeln!(out, "CONFLICT ({what}): {}", c.path)?;
            }
            writeln!(
                out,
                "Automatic merge failed; fix conflicts, 'fullrepo add' them, then run 'fullrepo merge --continue'."
            )?;
            return Ok(1);
        }
    }
    Ok(0)
}

/// `2026-11-22T10:15:30.123Z` → local `2026-11-22 14:15:30` (`--short` format);
/// unparsable timestamps are shown as stored.
fn display_date(ts: &str) -> String {
    use chrono::TimeZone;
    let ms = fullrepo_core::commit::timestamp_millis(ts);
    if ms == 0 && !ts.starts_with("1970") {
        return ts.to_string();
    }
    match chrono::Local.timestamp_millis_opt(ms).single() {
        Some(t) => t.format("%Y-%m-%d %H:%M:%S").to_string(),
        None => ts.to_string(),
    }
}

/// git-like `--stat` block for `c` vs its first parent: ` M path | N ++--` lines and a
/// summary. Every line is prefixed with `bar` (graph mode).
fn print_stat(
    out: &mut impl Write,
    repo: &Repository,
    c: &fullrepo_core::Commit,
    path: Option<&str>,
    bar: &str,
) -> anyhow::Result<()> {
    use fullrepo_core::status::Change;
    const MAX_BAR: usize = 40;
    let stats = fullrepo_core::diff::commit_stat(repo, c, path)?;
    if stats.is_empty() {
        writeln!(out, "{bar} 0 files changed")?;
        writeln!(out, "{bar}")?;
        return Ok(());
    }
    let width = stats
        .iter()
        .map(|s| s.path.chars().count())
        .max()
        .unwrap_or(0);
    let max_total = stats
        .iter()
        .map(|s| s.insertions + s.deletions)
        .max()
        .unwrap_or(0);
    let num_width = max_total.to_string().len();
    let (mut ins, mut del) = (0usize, 0usize);
    for s in &stats {
        let mark = match s.change {
            Change::Added => 'A',
            Change::Modified => 'M',
            Change::Deleted => 'D',
        };
        let name = format!("{:<width$}", s.path);
        match s.binary {
            Some((o, n)) => writeln!(out, "{bar} {mark} {name} | Bin {o} -> {n} bytes")?,
            None => {
                let total = s.insertions + s.deletions;
                // Scale the bar like git when the largest change does not fit.
                let (pi, pd) = if max_total > MAX_BAR {
                    let scale = |x: usize| {
                        if x == 0 {
                            0
                        } else {
                            (x * MAX_BAR / max_total).max(1)
                        }
                    };
                    (scale(s.insertions), scale(s.deletions))
                } else {
                    (s.insertions, s.deletions)
                };
                writeln!(
                    out,
                    "{bar} {mark} {name} | {total:>num_width$} {}{}",
                    "+".repeat(pi),
                    "-".repeat(pd)
                )?;
            }
        }
        ins += s.insertions;
        del += s.deletions;
    }
    let files = stats.len();
    let mut summary = format!(" {files} file{} changed", if files == 1 { "" } else { "s" });
    let plural = |n: usize, w: &str| format!("{n} {w}{}", if n == 1 { "" } else { "s" });
    if ins > 0 || del == 0 {
        summary.push_str(&format!(", {}(+)", plural(ins, "insertion")));
    }
    if del > 0 || ins == 0 {
        summary.push_str(&format!(", {}(-)", plural(del, "deletion")));
    }
    writeln!(out, "{bar}{summary}")?;
    writeln!(out, "{bar}")?;
    Ok(())
}

fn print_switch(out: &mut impl Write, r: &checkout::SwitchReport) -> anyhow::Result<()> {
    if !r.written.is_empty() || !r.removed.is_empty() {
        writeln!(
            out,
            " {} file(s) updated, {} removed",
            r.written.len(),
            r.removed.len()
        )?;
    }
    Ok(())
}

fn change_word(c: Change) -> &'static str {
    match c {
        Change::Added => "new file:   ",
        Change::Modified => "modified:   ",
        Change::Deleted => "deleted:    ",
    }
}

fn letter(c: Change) -> char {
    match c {
        Change::Added => 'A',
        Change::Modified => 'M',
        Change::Deleted => 'D',
    }
}

fn print_status(
    out: &mut impl Write,
    repo: &Repository,
    st: &fullrepo_core::status::Status,
    short_fmt: bool,
    verbose: bool,
) -> anyhow::Result<()> {
    let cwd = cwd()?;
    let dp = |p: &str| display_path(repo, &cwd, p);
    if short_fmt {
        let mut rows: std::collections::BTreeMap<&str, (char, char)> = Default::default();
        for (p, c) in &st.staged {
            rows.entry(p).or_insert((' ', ' ')).0 = letter(*c);
        }
        for (p, c) in &st.unstaged {
            rows.entry(p).or_insert((' ', ' ')).1 = letter(*c);
        }
        for p in &st.conflicts {
            *rows.entry(p).or_insert((' ', ' ')) = ('U', 'U');
        }
        for (p, (x, y)) in rows {
            writeln!(out, "{x}{y} {}", dp(p))?;
        }
        for p in &st.untracked {
            writeln!(out, "?? {}", dp(p))?;
        }
        return Ok(());
    }
    writeln!(out, "{}", ops::head_description(repo)?)?;
    if repo.head_commit_id()?.is_none() {
        writeln!(out, "\nNo commits yet")?;
    }
    if st.merge_in_progress {
        if st.conflicts.is_empty() {
            writeln!(
                out,
                "\nAll conflicts fixed but you are still merging.\n  (use \"fullrepo merge --continue\" to conclude merge)"
            )?;
        } else {
            writeln!(
                out,
                "\nYou have unmerged paths.\n  (fix conflicts and run \"fullrepo add <file>...\")\n  (use \"fullrepo merge --abort\" to abort the merge)\n\nUnmerged paths:"
            )?;
            for p in &st.conflicts {
                writeln!(out, "\tunmerged:   {}", dp(p))?;
            }
        }
    }
    let conflicted: std::collections::HashSet<&str> =
        st.conflicts.iter().map(String::as_str).collect();
    let staged: Vec<_> = st
        .staged
        .iter()
        .filter(|(p, _)| !conflicted.contains(p.as_str()))
        .collect();
    let unstaged: Vec<_> = st
        .unstaged
        .iter()
        .filter(|(p, _)| !conflicted.contains(p.as_str()))
        .collect();
    if !staged.is_empty() {
        writeln!(
            out,
            "\nChanges to be committed:\n  (use \"fullrepo restore --staged <file>...\" to unstage)"
        )?;
        for (p, c) in staged {
            writeln!(out, "\t{}{}", change_word(*c), dp(p))?;
        }
    }
    if !unstaged.is_empty() {
        writeln!(
            out,
            "\nChanges not staged for commit:\n  (use \"fullrepo add <file>...\" to update what will be committed)\n  (use \"fullrepo restore <file>...\" to discard changes in working directory)"
        )?;
        for (p, c) in unstaged {
            writeln!(out, "\t{}{}", change_word(*c), dp(p))?;
        }
    }
    let untracked: Vec<&String> = st
        .untracked
        .iter()
        .filter(|p| !conflicted.contains(p.as_str()))
        .collect();
    if !untracked.is_empty() {
        writeln!(
            out,
            "\nUntracked files:\n  (use \"fullrepo add <file>...\" to include in what will be committed)"
        )?;
        for p in untracked {
            writeln!(out, "\t{}", dp(p))?;
        }
    }
    if verbose && !st.special.is_empty() {
        writeln!(out)?;
        for p in &st.special {
            writeln!(out, "ignored: not a regular file: {}", dp(p))?;
        }
    }
    if st.staged.is_empty() && st.unstaged.is_empty() && !st.merge_in_progress {
        if st.untracked.is_empty() {
            writeln!(out, "\nnothing to commit, working tree clean")?;
        } else {
            writeln!(
                out,
                "\nnothing added to commit but untracked files present (use \"fullrepo add\" to track)"
            )?;
        }
    }
    Ok(())
}
