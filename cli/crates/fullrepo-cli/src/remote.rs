//! Network commands (DESIGN §6), on top of `fullrepo-remote`.
//!
//! Output: results on stdout, progress on stderr. Errors bubble up as `anyhow` errors and
//! are reported by `main` (exit 1; 128 for "not a repository"/corruption).

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context};
use clap::Args;
use fullrepo_core::merge;
use fullrepo_core::ops::{self, ResetMode};
use fullrepo_core::path_access::EffectiveAccess;
use fullrepo_core::{RepoLock, Repository};
use fullrepo_remote::credentials::{normalize_server_url, TokenStorage};
use fullrepo_remote::device_login::{device_login, logout, DeviceCode};
use fullrepo_remote::flows::{
    clone_repository, fetch, fetch_release_snapshot, push, CloneOutcome, FetchReport, Progress,
};
use fullrepo_remote::{
    BasicAuth, ClientConfig, CommitId, CoreRepo, CredentialStore, LockedRepo, RemoteClient,
    RemoteConfig, RemoteError,
};

use crate::{cwd, open_repo, print_merge_outcome, print_switch, short};

#[derive(Debug, Args)]
pub struct LoginArgs {
    /// Server base URL (e.g. https://fullrepo.example.org); default: the remote of this repository
    pub server: Option<String>,
    /// Do not try to open the verification page in a browser
    #[arg(long)]
    pub no_browser: bool,
}

#[derive(Debug, Args)]
pub struct LogoutArgs {
    /// Server base URL; default: the remote of this repository
    pub server: Option<String>,
}

#[derive(Debug, Args)]
pub struct RemoteConfigArgs {
    /// Server base URL
    #[arg(long)]
    pub url: String,
    /// Repository key on the server
    #[arg(long)]
    pub repo: String,
}

#[derive(Debug, Args)]
pub struct CloneArgs {
    /// Server base URL
    pub url: String,
    /// Repository key
    pub repo_key: String,
    /// Target directory (default: <repo_key>); must not exist or be empty
    pub dir: Option<PathBuf>,
    /// Check out a release snapshot (version or 'latest') instead of the default branch
    #[arg(long)]
    pub release: Option<String>,
}

#[derive(Debug, Args)]
pub struct PullArgs {
    /// Branch to update from origin (default: the current branch). A branch that is not
    /// checked out is only fast-forwarded.
    #[arg(long, conflicts_with = "release")]
    pub branch: Option<String>,
    /// Check out a release snapshot (version or 'latest'), detached
    #[arg(long)]
    pub release: Option<String>,
}

#[derive(Debug, Args)]
pub struct RevertArgs {
    /// Release version to check out (or 'latest')
    #[arg(long, required = true)]
    pub release: String,
}

// ---------------------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------------------

pub(crate) fn progress_printer() -> impl Fn(Progress) + Sync {
    let tty = std::io::stderr().is_terminal();
    move |p: Progress| {
        let mut e = std::io::stderr().lock();
        let _ = match p {
            Progress::CommitsReceived(n) if n > 0 => writeln!(e, "Received {n} commit(s)"),
            Progress::BlobsToDownload(n) if n > 0 => writeln!(e, "Downloading {n} object(s)"),
            Progress::BlobDownloaded { done, total } => {
                if done == total {
                    if tty {
                        writeln!(e, "\rReceiving objects: 100% ({done}/{total}), done.")
                    } else {
                        writeln!(e, "Receiving objects: {done}/{total}, done.")
                    }
                } else if tty && done % 50 == 0 {
                    write!(
                        e,
                        "\rReceiving objects: {}% ({done}/{total})",
                        done * 100 / total
                    )
                } else {
                    Ok(())
                }
            }
            Progress::CommitsToPush(n) => writeln!(e, "Pushing {n} commit(s)"),
            Progress::BlobsToUpload(n) => writeln!(e, "Uploading {n} object(s)"),
            Progress::BlobsUploaded { done, total } => {
                writeln!(e, "Uploaded {done}/{total} object(s)")
            }
            _ => Ok(()),
        };
    }
}

pub(crate) fn load_remote(repo: &Repository) -> anyhow::Result<RemoteConfig> {
    match RemoteConfig::load(repo.vcs_dir()) {
        Ok(c) => Ok(c),
        Err(fullrepo_remote::remote_config::RemoteConfigError::NotFound) => bail!(
            "no remote configured (.fullrepo/remote.json missing); run 'fullrepo remote-config --url <url> --repo <key>'"
        ),
        Err(e) => Err(e.into()),
    }
}

/// Credentials for `server` → authenticated client.
pub(crate) fn client(server: &str, repo_key: &str) -> anyhow::Result<RemoteClient> {
    let store = CredentialStore::system()?;
    let cred = store
        .lookup(server)?
        .with_context(|| format!("no credentials found for {server}; run 'fr login {server}'"))?;
    let auth = BasicAuth::from_credential(&cred)?;
    Ok(RemoteClient::new(
        server,
        repo_key,
        Some(auth),
        ClientConfig::default(),
    )?)
}

/// Credentials of this repository's remote: the active task token (`.fullrepo/task.json`)
/// if there is one for this server and repository, else the user's stored/env credentials.
pub(crate) fn credential_for(
    repo: &Repository,
    cfg: &RemoteConfig,
) -> anyhow::Result<fullrepo_remote::Credential> {
    if let Some(cred) = fullrepo_remote::task_file::active_task_credential(repo.vcs_dir(), cfg)? {
        return Ok(cred);
    }
    let store = CredentialStore::system()?;
    store.lookup(&cfg.base_url)?.with_context(|| {
        format!(
            "no credentials found for {0}; run 'fr login {0}'",
            cfg.base_url
        )
    })
}

pub(crate) fn client_with(
    cfg: &RemoteConfig,
    cred: &fullrepo_remote::Credential,
) -> anyhow::Result<RemoteClient> {
    let auth = BasicAuth::from_credential(cred)?;
    Ok(RemoteClient::new(
        &cfg.base_url,
        &cfg.repo_key,
        Some(auth),
        ClientConfig::default(),
    )?)
}

pub(crate) fn client_for(repo: &Repository) -> anyhow::Result<(RemoteConfig, RemoteClient)> {
    let cfg = load_remote(repo)?;
    let cred = credential_for(repo, &cfg)?;
    let c = client_with(&cfg, &cred)?;
    Ok((cfg, c))
}

/// Turn a remote error into the user-facing error.
pub(crate) fn explain(e: RemoteError) -> anyhow::Error {
    match e {
        RemoteError::NonFastForward { .. } => anyhow::anyhow!(
            "{e}\nhint: the remote branch contains commits you do not have; fetch/pull first ('fullrepo pull'), then push again"
        ),
        other => other.into(),
    }
}

pub(crate) fn refresh_access(repo: &Repository, client: &RemoteClient) {
    let result = client
        .effective_access()
        .map_err(anyhow::Error::from)
        .and_then(|access| {
            match access {
                Some(access) => access.save(repo)?,
                None => EffectiveAccess::clear(repo)?,
            }
            Ok(())
        });
    if let Err(error) = result {
        eprintln!("warning: could not refresh .fullrepo/access.json: {error}");
    }
}

pub(crate) fn print_fetch(out: &mut impl Write, r: &FetchReport) -> anyhow::Result<()> {
    for u in &r.updated {
        match &u.old {
            Some(o) => writeln!(
                out,
                "   {}..{}  {} -> origin/{}",
                short(o.as_str()),
                short(u.new.as_str()),
                u.branch,
                u.branch
            )?,
            None => writeln!(
                out,
                " * [new branch]      {} -> origin/{}",
                u.branch, u.branch
            )?,
        }
    }
    for b in &r.skipped_branches {
        eprintln!("warning: ignoring remote branch with invalid name '{b}'");
    }
    Ok(())
}

/// Server named on the command line, or the base URL of this repository's remote.
fn login_server(arg: &Option<String>) -> anyhow::Result<String> {
    if let Some(server) = arg {
        return Ok(normalize_server_url(server)?);
    }
    let repo =
        open_repo().map_err(|_| anyhow::anyhow!("no server given; run 'fr login <server-url>'"))?;
    Ok(normalize_server_url(&load_remote(&repo)?.base_url)?)
}

fn open_browser(url: &str) {
    let (program, args): (&str, Vec<&str>) = if cfg!(target_os = "macos") {
        ("open", vec![url])
    } else if cfg!(target_os = "windows") {
        ("cmd", vec!["/c", "start", "", url])
    } else {
        ("xdg-open", vec![url])
    };
    let _ = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

// ---------------------------------------------------------------------------------------
// commands
// ---------------------------------------------------------------------------------------

pub fn login_cmd(out: &mut impl Write, a: &LoginArgs) -> anyhow::Result<i32> {
    let server = login_server(&a.server)?;
    let store = CredentialStore::system()?;
    let host = std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_else(|_| "cli".into());
    let name = format!("fr-cli@{host}");
    let no_browser = a.no_browser;
    let mut prompt = |code: &DeviceCode| {
        let url = code
            .verification_uri_complete
            .as_deref()
            .unwrap_or(&code.verification_uri);
        eprintln!("To sign in, open:\n  {url}");
        eprintln!("and confirm the code: {}", code.user_code);
        eprintln!("Waiting for approval...");
        if !no_browser {
            open_browser(url);
        }
    };
    let o = device_login(
        &store,
        &server,
        &name,
        &ClientConfig::default(),
        &mut prompt,
        &std::thread::sleep,
    )?;
    if let Some(w) = &o.save.warning {
        eprintln!("{w}");
    }
    writeln!(out, "Login successful.")?;
    writeln!(out, "  Server : {server}")?;
    writeln!(out, "  User   : {}", o.credential.email)?;
    let loc = match o.save.storage {
        TokenStorage::Keyring => "OS keychain".to_string(),
        TokenStorage::File => store.paths().store_file.display().to_string(),
    };
    writeln!(out, "  Token  : access token '{name}' stored in {loc}")?;
    Ok(0)
}

pub fn logout_cmd(out: &mut impl Write, a: &LogoutArgs) -> anyhow::Result<i32> {
    let server = login_server(&a.server)?;
    let store = CredentialStore::system()?;
    let o = logout(&store, &server, &ClientConfig::default())?;
    if !o.removed {
        writeln!(out, "Not logged in to {server}.")?;
        return Ok(0);
    }
    writeln!(out, "Logged out of {server}.")?;
    if !o.revoked {
        eprintln!(
            "warning: the access token could not be revoked on the server; revoke it in the web UI"
        );
    }
    Ok(0)
}

pub fn remote_config_cmd(out: &mut impl Write, a: &RemoteConfigArgs) -> anyhow::Result<i32> {
    let repo = open_repo()?;
    normalize_server_url(&a.url)?;
    if a.repo.trim().is_empty() {
        bail!("--repo must not be empty");
    }
    let _lock = repo.lock()?;
    let mut cfg =
        RemoteConfig::load(repo.vcs_dir()).unwrap_or_else(|_| RemoteConfig::new("x", "x"));
    let base_url = a.url.trim().trim_end_matches('/').to_string();
    let repo_key = a.repo.trim().to_string();
    if cfg.base_url != base_url || cfg.repo_key != repo_key {
        EffectiveAccess::clear(&repo)?;
    }
    cfg.base_url = base_url;
    cfg.repo_key = repo_key;
    cfg.save(repo.vcs_dir())?;
    writeln!(out, "Remote configuration saved to .fullrepo/remote.json")?;
    writeln!(out, "  baseUrl : {}", cfg.base_url)?;
    writeln!(out, "  repoKey : {}", cfg.repo_key)?;
    Ok(0)
}

pub fn handshake_cmd(out: &mut impl Write) -> anyhow::Result<i32> {
    let repo = open_repo()?;
    let (cfg, client) = client_for(&repo)?;
    let h = client.handshake()?;
    writeln!(
        out,
        "Connected to {} (repository '{}')",
        cfg.base_url, cfg.repo_key
    )?;
    if let Some(u) = &h.user {
        writeln!(
            out,
            "  User        : {} ({})",
            u.email.as_deref().unwrap_or("?"),
            u.user_uid.as_deref().unwrap_or("?")
        )?;
    }
    if let Some(r) = &h.repository {
        writeln!(
            out,
            "  Repository  : {}, default branch {}",
            r.name.as_deref().or(r.repo_key.as_deref()).unwrap_or("?"),
            r.default_branch.as_deref().unwrap_or("?")
        )?;
    }
    if let Some(p) = &h.permissions {
        writeln!(
            out,
            "  Permissions : read={} pull={} push={} merge={}",
            p.can_read, p.can_pull, p.can_push, p.can_merge
        )?;
    }
    Ok(0)
}

pub fn clone_cmd(out: &mut impl Write, a: &CloneArgs) -> anyhow::Result<i32> {
    let dir = a.dir.clone().unwrap_or_else(|| PathBuf::from(&a.repo_key));
    let dir = if dir.is_absolute() {
        dir
    } else {
        cwd()?.join(dir)
    };
    let base = a.url.trim().trim_end_matches('/').to_string();
    let client = client(&base, &a.repo_key)?;
    let cfg = RemoteConfig::new(&base, &a.repo_key);
    eprintln!(
        "Cloning '{}' from {base} into {}...",
        a.repo_key,
        dir.display()
    );
    let pp = progress_printer();
    let init = |d: &Path, branch: &str| -> Result<LockedRepo, fullrepo_remote::LocalError> {
        let repo = Repository::init(d)?;
        if branch != fullrepo_core::repo::DEFAULT_BRANCH {
            repo.refs().set_branch(branch, None)?;
            repo.refs().set_head_branch(branch)?;
            repo.refs()
                .delete_branch(fullrepo_core::repo::DEFAULT_BRANCH)?;
        }
        Ok(LockedRepo::new(repo)?)
    };
    let CloneOutcome {
        local,
        default_branch,
        head,
        fetch,
        guard,
    } = clone_repository(&dir, &cfg, &client, init, Some(&pp)).map_err(explain)?;
    print_fetch(out, &fetch)?;
    // Any error from here on drops `guard`, which removes the partial clone.
    if let Some(v) = &a.release {
        let snap = fetch_release_snapshot(&client, &local, v, Some(&pp)).map_err(explain)?;
        let o = fullrepo_core::checkout::checkout_detached(
            &local.repo,
            &local.lock,
            snap.commit.as_str(),
            false,
        )?;
        print_switch(out, &o.report)?;
        writeln!(
            out,
            "Checked out release {} at {} (detached)",
            snap.release.version.as_deref().unwrap_or(v),
            short(snap.commit.as_str())
        )?;
    } else if let Some(head) = &head {
        ops::reset(&local.repo, &local.lock, head.as_str(), ResetMode::Hard)?;
        writeln!(
            out,
            "Checked out '{default_branch}' at {}",
            short(head.as_str())
        )?;
    } else {
        eprintln!("warning: you appear to have cloned an empty repository.");
    }
    refresh_access(&local.repo, &client);
    let root = local.repo.root().to_path_buf();
    drop(local); // releases .fullrepo/index.lock
    guard.keep();
    writeln!(out, "Cloned into {}", root.display())?;
    Ok(0)
}

pub fn fetch_cmd(out: &mut impl Write) -> anyhow::Result<i32> {
    let repo = open_repo()?;
    let (_, client) = client_for(&repo)?;
    let lock = repo.lock()?;
    let pp = progress_printer();
    let r = fetch(&client, &CoreRepo::new(&repo, &lock), Some(&pp)).map_err(explain)?;
    refresh_access(&repo, &client);
    print_fetch(out, &r)?;
    if r.updated.is_empty() {
        writeln!(out, "Already up to date.")?;
    }
    Ok(0)
}

pub fn pull_cmd(out: &mut impl Write, a: &PullArgs) -> anyhow::Result<i32> {
    let repo = open_repo()?;
    let (_, client) = client_for(&repo)?;
    let lock = repo.lock()?;
    if let Some(v) = &a.release {
        let result = checkout_release(out, &repo, &lock, &client, v, true)?;
        refresh_access(&repo, &client);
        return Ok(result);
    }
    let pp = progress_printer();
    let r = fetch(&client, &CoreRepo::new(&repo, &lock), Some(&pp)).map_err(explain)?;
    refresh_access(&repo, &client);
    print_fetch(out, &r)?;
    let current = repo.current_branch()?;
    let branch = match (&a.branch, &current) {
        (Some(b), _) => b.clone(),
        (None, Some(c)) => c.clone(),
        (None, None) => {
            bail!("HEAD is detached; use 'pull --branch <name>' or check out a branch")
        }
    };
    let Some(theirs) = repo.refs().remote_tip(&branch)? else {
        bail!("remote branch '{branch}' does not exist (origin/{branch} unknown)");
    };
    if current.as_deref() != Some(branch.as_str()) {
        return update_other_branch(out, &repo, &lock, &branch, &theirs);
    }
    let label = format!("origin/{branch}");
    let o = merge::merge_for_pull(&repo, &lock, &theirs, &label)?;
    print_merge_outcome(out, o)
}

/// Update a branch that is not checked out: fast-forward only, no work-tree change.
fn update_other_branch(
    out: &mut impl Write,
    repo: &Repository,
    lock: &RepoLock,
    branch: &str,
    theirs: &str,
) -> anyhow::Result<i32> {
    let old = repo.refs().branch_tip(branch)?.flatten();
    if let Some(t) = &old {
        if t == theirs {
            writeln!(out, "Branch '{branch}' is already up to date.")?;
            return Ok(0);
        }
        if !fullrepo_core::Graph::new(repo).is_ancestor(t, theirs)? {
            bail!(
                "branch '{branch}' has diverged from origin/{branch}; check it out and run 'fullrepo pull' to merge"
            );
        }
    }
    let journal =
        fullrepo_core::oplog::Journal::begin(repo, lock, "pull", format!("fast-forward {branch}"))?;
    repo.refs().set_branch(branch, Some(theirs))?;
    repo.reflog().record_branch_only(
        branch,
        old.as_deref(),
        theirs,
        "pull",
        &format!("fast-forward to origin/{branch}"),
    )?;
    journal.finish()?;
    writeln!(
        out,
        "Updated branch '{branch}' to {} (fast-forward)",
        short(theirs)
    )?;
    Ok(0)
}

fn checkout_release(
    out: &mut impl Write,
    repo: &Repository,
    lock: &RepoLock,
    client: &RemoteClient,
    version: &str,
    from_pull: bool,
) -> anyhow::Result<i32> {
    let pp = progress_printer();
    let local = CoreRepo::new(repo, lock);
    let snap = fetch_release_snapshot(client, &local, version, Some(&pp)).map_err(explain)?;
    let id = snap.commit.as_str();
    let o = if from_pull {
        fullrepo_core::checkout::checkout_pull_release(repo, lock, id)?
    } else {
        fullrepo_core::checkout::checkout_detached(repo, lock, id, false)?
    };
    print_switch(out, &o.report)?;
    writeln!(
        out,
        "HEAD is now at {} (release {}, detached)",
        short(snap.commit.as_str()),
        snap.release.version.as_deref().unwrap_or(version)
    )?;
    Ok(0)
}

pub fn push_cmd(out: &mut impl Write) -> anyhow::Result<i32> {
    let repo = open_repo()?;
    let (cfg, client) = client_for(&repo)?;
    let Some(branch) = repo.current_branch()? else {
        bail!("HEAD is detached; check out a branch to push");
    };
    let Some(head) = repo.head_commit_id()? else {
        bail!("branch '{branch}' has no commits yet; nothing to push");
    };
    if merge::MergeState::load(&repo)?.is_some() {
        bail!("a merge is in progress; finish it ('merge --continue') before pushing");
    }
    let head = CommitId::new(head)?;
    let lock = repo.lock()?;
    let pp = progress_printer();
    let r = push(
        &client,
        &CoreRepo::new(&repo, &lock),
        &branch,
        &head,
        Some(&pp),
    )
    .map_err(explain)?;
    if r.up_to_date {
        writeln!(out, "Everything up-to-date")?;
        writeln!(out, "New HEAD commit: {}", r.new_head)?;
        return Ok(0);
    }
    writeln!(out, "To {}/{}", cfg.base_url, cfg.repo_key)?;
    match &r.old_head {
        Some(o) => writeln!(
            out,
            "   {}..{}  {branch} -> {branch}",
            short(o.as_str()),
            short(r.new_head.as_str())
        )?,
        None => writeln!(out, " * [new branch]      {branch} -> {branch}")?,
    }
    writeln!(
        out,
        "{} commit(s), {} object(s) uploaded",
        r.commits_sent, r.blobs_uploaded
    )?;
    writeln!(out, "New HEAD commit: {}", r.new_head)?;
    Ok(0)
}

pub fn tag_cmd(
    out: &mut impl Write,
    name: &str,
    message: Option<&str>,
    delete: bool,
) -> anyhow::Result<i32> {
    if let Some(reason) = fullrepo_core::paths::remote_branch_error(name) {
        bail!("invalid tag name '{name}': {reason}");
    }
    let repo = open_repo()?;
    let (_, client) = client_for(&repo)?;
    if delete {
        client.delete_tag(name)?;
        writeln!(out, "Deleted tag {name}")?;
    } else {
        let head = repo.head_commit_id()?.context("HEAD has no commits")?;
        client.create_tag(name, &head, message)?;
        writeln!(out, "Created tag {name} at {head}")?;
    }
    Ok(0)
}

pub fn revert_cmd(out: &mut impl Write, a: &RevertArgs) -> anyhow::Result<i32> {
    let repo = open_repo()?;
    let (_, client) = client_for(&repo)?;
    let lock = repo.lock()?;
    checkout_release(out, &repo, &lock, &client, &a.release, false)
}
