//! `fr self-update` (S3.2): install a newer `fr` from the FullRepo server's published releases,
//! verified by size and SHA-256, keeping the replaced binary for `--rollback`.
//!
//! Only the binaries change. Credentials (`~/.fullrepo/credentials.json`, the OS keychain) and the
//! native agent's identity, configuration and sessions (`~/.fullrepo-agent`) are never written. A
//! running agent is restarted with the new binary; its commands keep running (`fr agent restart`).

use anyhow::{bail, ensure, Context};
use clap::Args;
use fullrepo_remote::release::{self, Artifact, Manifest, ServerVersion};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Args)]
pub struct SelfUpdateArgs {
    /// Only report the installed and the available version, and whether they fit the server
    #[arg(long)]
    check: bool,
    /// stable or beta (remembered)
    #[arg(long)]
    channel: Option<String>,
    /// Install exactly this version
    #[arg(long, conflicts_with = "channel")]
    version: Option<String>,
    /// The FullRepo server to update from (remembered; default: the one fr was installed from)
    #[arg(long)]
    server: Option<String>,
    /// Allow installing an older version than the one installed
    #[arg(long)]
    allow_downgrade: bool,
    /// Install even if the release says it does not fit the server
    #[arg(long)]
    force: bool,
    /// Do not restart a running native agent with the new binary
    #[arg(long)]
    no_agent_restart: bool,
    /// Go back to the binary the last update replaced
    #[arg(long, conflicts_with_all = ["check", "channel", "version", "allow_downgrade", "force"])]
    rollback: bool,
}

/// `~/.fullrepo/update.json`, written by the installer and by `--server`/`--channel`.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Settings {
    #[serde(default)]
    server: Option<String>,
    #[serde(default)]
    channel: Option<String>,
}

fn home() -> anyhow::Result<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|h| !h.is_empty()))
        .map(PathBuf::from)
        .context("HOME is not set")
}

fn settings_path() -> anyhow::Result<PathBuf> {
    Ok(home()?.join(".fullrepo").join("update.json"))
}

fn load_settings() -> anyhow::Result<Settings> {
    match std::fs::read(settings_path()?) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes).context("~/.fullrepo/update.json")?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(error) => Err(error.into()),
    }
}

fn save_settings(settings: &Settings) -> anyhow::Result<()> {
    let path = settings_path()?;
    let dir = path.parent().expect("settings file has a directory");
    std::fs::create_dir_all(dir)?;
    let temp = dir.join(format!(".update.json.{}", std::process::id()));
    std::fs::write(&temp, serde_json::to_vec(settings)?)?;
    std::fs::rename(&temp, &path)?;
    Ok(())
}

/// Plain HTTP only to this machine: anything else could swap the manifest and the binary together.
fn check_transport(server: &str) -> anyhow::Result<()> {
    let url = url::Url::parse(server).with_context(|| format!("invalid server URL {server}"))?;
    let loopback = matches!(
        url.host_str(),
        Some("localhost" | "127.0.0.1" | "[::1]" | "::1")
    );
    match url.scheme() {
        "https" => Ok(()),
        "http" if loopback || std::env::var_os("FULLREPO_ALLOW_HTTP_UPDATE").is_some() => Ok(()),
        _ => bail!("updates need an https server ({server}); plain http is accepted for localhost only"),
    }
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(120))
        .user_agent(&format!("fullrepo-cli/{}", release::VERSION))
        .build()
}

fn get_json<T: serde::de::DeserializeOwned>(http: &ureq::Agent, url: &str) -> anyhow::Result<T> {
    match http.get(url).call() {
        Ok(response) => Ok(response.into_json()?),
        Err(ureq::Error::Status(status, response)) => {
            let body = response.into_string().unwrap_or_default();
            let message = serde_json::from_str::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| v["message"].as_str().map(str::to_owned))
                .unwrap_or(body);
            bail!("{url}: HTTP {status}: {message}")
        }
        Err(error) => Err(error).with_context(|| format!("cannot reach {url}")),
    }
}

/// The installed binary, with links resolved, and whether a package manager owns it.
fn installed_binary() -> anyhow::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    let text = exe.to_string_lossy();
    ensure!(
        !text.contains("/Cellar/"),
        "fr was installed with Homebrew ({}); update it with: brew upgrade fullrepo",
        exe.display()
    );
    Ok(exe)
}

fn previous_of(binary: &Path) -> PathBuf {
    let name = binary.file_name().unwrap_or_default().to_string_lossy();
    match name.strip_suffix(".exe") {
        Some(stem) => binary.with_file_name(format!("{stem}.previous.exe")),
        None => binary.with_file_name(format!("{name}.previous")),
    }
}

/// The other name of the CLI next to `binary` (`fr` ↔ `fullrepo`) when it is a separate file
/// rather than a link, so it is updated too.
fn sibling(binary: &Path) -> Option<PathBuf> {
    let name = binary.file_name()?.to_string_lossy().into_owned();
    let other = match name.as_str() {
        "fr" => "fullrepo",
        "fullrepo" => "fr",
        "fr.exe" => "fullrepo.exe",
        "fullrepo.exe" => "fr.exe",
        _ => return None,
    };
    let path = binary.with_file_name(other);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    meta.file_type().is_file().then_some(path)
}

/// `<binary> --version`, e.g. `fr 0.2.0`; the version part.
fn reported_version(binary: &Path) -> anyhow::Result<String> {
    let output = std::process::Command::new(binary)
        .arg("--version")
        .output()
        .with_context(|| format!("cannot run {}", binary.display()))?;
    ensure!(output.status.success(), "{} --version failed", binary.display());
    let text = String::from_utf8_lossy(&output.stdout);
    text.split_whitespace()
        .nth(1)
        .map(str::to_owned)
        .with_context(|| format!("{} --version printed {text:?}", binary.display()))
}

pub fn run(out: &mut impl Write, args: SelfUpdateArgs) -> anyhow::Result<i32> {
    let binary = installed_binary()?;
    if let Some(dir) = binary.parent() {
        remove_stale(dir);
    }
    if args.rollback {
        rollback(out, &binary)?;
        restart_agent(out, &binary, args.no_agent_restart)?;
        return Ok(0);
    }
    let mut settings = load_settings()?;
    let server = args
        .server
        .clone()
        .or_else(|| std::env::var("FULLREPO_UPDATE_SERVER").ok())
        .or_else(|| settings.server.clone())
        .context("No update server known: pass --server https://<your FullRepo server> (it is remembered)")?;
    let server = server.trim_end_matches('/').to_owned();
    check_transport(&server)?;
    let channel = args
        .channel
        .clone()
        .or_else(|| settings.channel.clone())
        .unwrap_or_else(|| release::STABLE.into());
    release::channels_for(&channel).map_err(anyhow::Error::msg)?;
    if args.server.is_some() || args.channel.is_some() {
        settings.server = Some(server.clone());
        settings.channel = Some(channel.clone());
        save_settings(&settings)?;
    }

    let http = agent();
    let server_version: ServerVersion = get_json(&http, &format!("{server}/api/version"))
        .context("the server has no release information (it predates FullRepo 0.2)")?;
    let query = match &args.version {
        Some(version) => format!("version={version}"),
        None => format!("channel={channel}"),
    };
    let manifest: Manifest = get_json(&http, &format!("{server}/api/downloads/manifest?{query}"))?;
    manifest.validate().map_err(anyhow::Error::msg)?;
    if let Some(version) = &args.version {
        ensure!(&manifest.version == version, "the server answered {} for {version}", manifest.version);
    }
    let (os, arch) = release::current_platform();
    let current = release::VERSION;
    let compatible = manifest.compatible_with(&server_version);
    let artifact = manifest.select(release::COMPONENT_CLI, os, arch);

    let newer = release::older(current, &manifest.version).map_err(anyhow::Error::msg)?;
    let same = release::parse_version(current).map_err(anyhow::Error::msg)?
        == release::parse_version(&manifest.version).map_err(anyhow::Error::msg)?;
    if args.check {
        writeln!(out, "Installed : fr {current} ({os} {arch}) at {}", binary.display())?;
        writeln!(out, "Server    : {server} runs {} (runner protocol {})", server_version.version, server_version.runner_protocol)?;
        writeln!(out, "Available : fr {} on {}", manifest.version, manifest.channel)?;
        writeln!(out, "Build     : {}", artifact.map_or("none for this platform".to_owned(), |a| format!("{} ({} bytes)", a.name, a.size)))?;
        writeln!(out, "Fits      : {}", compatible.as_ref().map_or_else(|e| format!("no: {e}"), |()| "yes".into()))?;
        let state = if same { "up to date" } else if newer { "update available: fr self-update" } else { "installed is newer" };
        writeln!(out, "State     : {state}")?;
        return Ok(0);
    }
    if same && args.version.is_none() {
        writeln!(out, "fr {current} is up to date ({channel}).")?;
        return Ok(0);
    }
    if !newer && !same && !args.allow_downgrade {
        bail!("fr {} is older than the installed {current}; pass --allow-downgrade to install it", manifest.version);
    }
    if let Err(error) = compatible {
        if !args.force {
            bail!("{error}; pass --force to install anyway");
        }
        writeln!(out, "warning: {error}")?;
    }
    let artifact = artifact.with_context(|| {
        format!("fr {} has no build for {os} {arch}", manifest.version)
    })?;
    let url = match artifact.url.as_deref() {
        Some(url) if url.starts_with("http://") || url.starts_with("https://") => url.to_owned(),
        Some(path) => format!("{server}{path}"),
        None => format!("{server}/api/downloads/{}/{}", manifest.version, artifact.name),
    };
    check_transport(&url)?;

    let dir = binary.parent().context("the binary has no directory")?;
    let staging = tempfile::Builder::new()
        .prefix(".fr-update-")
        .tempdir_in(dir)
        .with_context(|| format!("cannot write to {}", dir.display()))?;
    let archive = staging.path().join(&artifact.name);
    download(&http, &url, &archive, artifact)?;
    release::verify_file(&archive, artifact).map_err(anyhow::Error::msg)?;
    writeln!(out, "Downloaded {} ({} bytes), SHA-256 verified.", artifact.name, artifact.size)?;
    let fresh = staging.path().join(binary.file_name().unwrap_or_default());
    extract(&archive, &fresh)?;
    let reported = reported_version(&fresh)?;
    ensure!(reported == manifest.version, "the downloaded binary reports {reported}, not {}", manifest.version);

    replace(&binary, &fresh)?;
    if let Some(sibling) = sibling(&binary) {
        let copy = staging.path().join(sibling.file_name().unwrap_or_default());
        std::fs::copy(&binary, &copy)?;
        replace(&sibling, &copy)?;
    }
    writeln!(out, "Updated fr {current} → {} in {}.", manifest.version, dir.display())?;
    writeln!(out, "The previous binary is kept as {} (fr self-update --rollback).", previous_of(&binary).display())?;
    restart_agent(out, &binary, args.no_agent_restart)?;
    Ok(0)
}

fn download(http: &ureq::Agent, url: &str, to: &Path, artifact: &Artifact) -> anyhow::Result<()> {
    let response = match http.get(url).call() {
        Ok(response) => response,
        Err(ureq::Error::Status(status, _)) => bail!("{url}: HTTP {status}"),
        Err(error) => return Err(error).with_context(|| format!("cannot download {url}")),
    };
    let mut file = std::fs::File::create(to)?;
    // One byte more than announced is enough to know the file is wrong.
    let copied = std::io::copy(
        &mut std::io::Read::take(response.into_reader(), artifact.size + 1),
        &mut file,
    )?;
    file.sync_all()?;
    ensure!(copied == artifact.size, "{}: received {copied} bytes, expected {}", artifact.name, artifact.size);
    Ok(())
}

/// The `fr` (`fr.exe`) entry of a release archive, and nothing else: no paths, no links.
fn extract(archive: &Path, to: &Path) -> anyhow::Result<()> {
    let wanted = if cfg!(windows) { "fr.exe" } else { "fr" };
    let file = std::fs::File::open(archive)?;
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
    for entry in tar.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        if path.as_os_str() != wanted {
            continue;
        }
        ensure!(entry.header().entry_type().is_file(), "{wanted} in the archive is not a regular file");
        let mut output = std::fs::File::create(to)?;
        std::io::copy(&mut entry, &mut output)?;
        output.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(to, std::fs::Permissions::from_mode(0o755))?;
        }
        return Ok(());
    }
    bail!("the archive has no {wanted}")
}

/// Puts `fresh` at `binary`, keeping the current file as `<binary>.previous`. On Unix the final
/// step is one rename, so the binary is never missing or half written.
fn replace(binary: &Path, fresh: &Path) -> anyhow::Result<()> {
    let previous = previous_of(binary);
    #[cfg(unix)]
    {
        if binary.exists() {
            let keep = binary.with_file_name(format!(".fr-previous-{}", std::process::id()));
            std::fs::copy(binary, &keep)?;
            std::fs::rename(&keep, &previous)?;
        }
        std::fs::rename(fresh, binary)
            .with_context(|| format!("cannot replace {}", binary.display()))?;
    }
    #[cfg(windows)]
    {
        // A running .exe cannot be overwritten, but it can be renamed.
        let _ = std::fs::remove_file(&previous);
        if binary.exists() {
            std::fs::rename(binary, &previous)?;
        }
        if let Err(error) = std::fs::rename(fresh, binary) {
            let _ = std::fs::rename(&previous, binary);
            return Err(error).with_context(|| format!("cannot replace {}", binary.display()));
        }
    }
    Ok(())
}

/// Swaps the binary and `<binary>.previous`, so a second rollback undoes the first. Both are copied
/// first and the binary is replaced by one rename, so it is never missing, even when interrupted.
fn rollback(out: &mut impl Write, binary: &Path) -> anyhow::Result<()> {
    let previous = previous_of(binary);
    ensure!(previous.is_file(), "no previous binary at {} to go back to", previous.display());
    let version = reported_version(&previous)
        .with_context(|| format!("{} does not run; not rolling back", previous.display()))?;
    let current = release::VERSION;
    let pid = std::process::id();
    let incoming = binary.with_file_name(format!(".fr-rollback-new-{pid}"));
    let outgoing = binary.with_file_name(format!(".fr-rollback-old-{pid}"));
    let result = (|| -> anyhow::Result<()> {
        std::fs::copy(&previous, &incoming)?;
        std::fs::copy(binary, &outgoing)?;
        #[cfg(windows)]
        {
            // A running .exe cannot be overwritten; it can be renamed out of the way.
            let parked = binary.with_file_name(format!(".fr-rollback-parked-{pid}.exe"));
            std::fs::rename(binary, &parked)?;
            if let Err(error) = std::fs::rename(&incoming, binary) {
                std::fs::rename(&parked, binary)?;
                return Err(error.into());
            }
            let _ = std::fs::remove_file(&parked);
        }
        #[cfg(unix)]
        std::fs::rename(&incoming, binary)?;
        std::fs::rename(&outgoing, &previous)?;
        Ok(())
    })();
    let _ = std::fs::remove_file(&incoming);
    let _ = std::fs::remove_file(&outgoing);
    result.with_context(|| format!("rollback of {} failed; it was not changed", binary.display()))?;
    if let Some(sibling) = sibling(binary) {
        let copy = binary.with_file_name(format!(".fr-sibling-{pid}"));
        std::fs::copy(binary, &copy)?;
        replace(&sibling, &copy)?;
    }
    writeln!(out, "Rolled back fr {current} → {version}; fr {current} is kept as {}.", previous.display())?;
    Ok(())
}

/// Leftovers of an update or rollback that was killed (a staging directory, temporary copies) in the
/// binary's directory, older than ten minutes. The binary itself is never among them.
fn remove_stale(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let ours = [".fr-update-", ".fr-previous-", ".fr-rollback-", ".fr-sibling-", ".fr-swap-"]
            .iter()
            .any(|prefix| name.starts_with(prefix));
        let old = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|time| time.elapsed().ok())
            .is_some_and(|age| age > Duration::from_secs(600));
        if ours && old {
            let path = entry.path();
            let _ = if path.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
        }
    }
}

#[cfg(unix)]
fn restart_agent(out: &mut impl Write, binary: &Path, skip: bool) -> anyhow::Result<()> {
    if !crate::agent::is_running()? {
        return Ok(());
    }
    if skip {
        writeln!(out, "The native agent still runs the previous binary; run 'fr agent restart' when convenient.")?;
        return Ok(());
    }
    out.flush()?;
    // The new binary restarts the agent, so the agent runs from the file now installed.
    let status = std::process::Command::new(binary)
        .args(["agent", "restart"])
        .status()
        .with_context(|| format!("cannot run {} agent restart", binary.display()))?;
    ensure!(status.success(), "'fr agent restart' failed; run it again");
    Ok(())
}

#[cfg(not(unix))]
fn restart_agent(_: &mut impl Write, _: &Path, _: bool) -> anyhow::Result<()> {
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fake(path: &Path, version: &str) {
        std::fs::write(path, format!("#!/bin/sh\necho 'fr {version}'\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn replace_keeps_previous_and_rollback_swaps_back_and_forth() {
        let dir = tempfile::tempdir().unwrap();
        let fr = dir.path().join("fr");
        let fullrepo = dir.path().join("fullrepo");
        fake(&fr, "1.0.0");
        fake(&fullrepo, "1.0.0");
        let fresh = dir.path().join("new");
        fake(&fresh, "1.1.0");
        replace(&fr, &fresh).unwrap();
        assert_eq!(reported_version(&fr).unwrap(), "1.1.0");
        assert_eq!(reported_version(&dir.path().join("fr.previous")).unwrap(), "1.0.0");
        assert!(!fresh.exists());
        assert_eq!(sibling(&fr).as_deref(), Some(fullrepo.as_path()));

        let mut out = Vec::new();
        rollback(&mut out, &fr).unwrap();
        assert_eq!(reported_version(&fr).unwrap(), "1.0.0");
        assert_eq!(reported_version(&dir.path().join("fr.previous")).unwrap(), "1.1.0");
        assert_eq!(reported_version(&fullrepo).unwrap(), "1.0.0");
        rollback(&mut out, &fr).unwrap();
        assert_eq!(reported_version(&fr).unwrap(), "1.1.0", "a second rollback undoes the first");
        assert_eq!(reported_version(&fullrepo).unwrap(), "1.1.0", "the separate fullrepo file follows");
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.starts_with('.'))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn rollback_refuses_without_a_working_previous() {
        let dir = tempfile::tempdir().unwrap();
        let fr = dir.path().join("fr");
        fake(&fr, "1.0.0");
        let mut out = Vec::new();
        assert!(rollback(&mut out, &fr).unwrap_err().to_string().contains("no previous binary"));
        std::fs::write(dir.path().join("fr.previous"), b"not a program").unwrap();
        assert!(rollback(&mut out, &fr).is_err());
        assert_eq!(reported_version(&fr).unwrap(), "1.0.0", "nothing changed");
    }

    #[test]
    fn a_failed_replace_or_rollback_keeps_the_working_binary() {
        let dir = tempfile::tempdir().unwrap();
        let fr = dir.path().join("fr");
        fake(&fr, "1.0.0");
        // The new file is gone (e.g. the staging directory was removed): nothing changes.
        assert!(replace(&fr, &dir.path().join("missing")).is_err());
        assert_eq!(reported_version(&fr).unwrap(), "1.0.0");
        // Rollback that cannot write its copy (read-only directory): nothing changes.
        fake(&dir.path().join("fr.previous"), "0.9.0");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let mut out = Vec::new();
        let failed = rollback(&mut out, &fr);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(failed.is_err());
        assert_eq!(reported_version(&fr).unwrap(), "1.0.0");
        assert_eq!(reported_version(&dir.path().join("fr.previous")).unwrap(), "0.9.0");
    }

    #[test]
    fn stale_leftovers_are_removed_but_never_the_binary() {
        let dir = tempfile::tempdir().unwrap();
        let fr = dir.path().join("fr");
        fake(&fr, "1.0.0");
        std::fs::create_dir(dir.path().join(".fr-update-abc")).unwrap();
        std::fs::write(dir.path().join(".fr-rollback-new-1"), b"x").unwrap();
        std::fs::write(dir.path().join("other"), b"x").unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(3600);
        for name in [".fr-update-abc", ".fr-rollback-new-1", "other", "fr"] {
            let file = std::fs::File::open(dir.path().join(name)).unwrap();
            file.set_modified(old).unwrap();
        }
        std::fs::write(dir.path().join(".fr-update-fresh"), b"x").unwrap();
        remove_stale(dir.path());
        assert!(!dir.path().join(".fr-update-abc").exists());
        assert!(!dir.path().join(".fr-rollback-new-1").exists());
        assert!(dir.path().join(".fr-update-fresh").exists(), "a running update is not touched");
        assert!(dir.path().join("other").exists() && fr.exists());
    }

    #[test]
    fn links_are_not_siblings() {
        let dir = tempfile::tempdir().unwrap();
        let fr = dir.path().join("fr");
        fake(&fr, "1.0.0");
        std::os::unix::fs::symlink("fr", dir.path().join("fullrepo")).unwrap();
        assert!(sibling(&fr).is_none());
    }

    #[test]
    fn extract_takes_only_the_fr_entry() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("a.tar.gz");
        let gz = flate2::write::GzEncoder::new(std::fs::File::create(&archive).unwrap(), flate2::Compression::fast());
        let mut tar = tar::Builder::new(gz);
        let mut header = tar::Header::new_gnu();
        header.set_size(3);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, "README", &b"hi\n"[..]).unwrap();
        let mut header = tar::Header::new_gnu();
        header.set_size(5);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, "fr", &b"BIN!\n"[..]).unwrap();
        tar.into_inner().unwrap().finish().unwrap();
        let to = dir.path().join("out");
        extract(&archive, &to).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"BIN!\n");
        assert_eq!(std::fs::metadata(&to).unwrap().permissions().mode() & 0o777, 0o755);

        let empty = dir.path().join("b.tar.gz");
        let gz = flate2::write::GzEncoder::new(std::fs::File::create(&empty).unwrap(), flate2::Compression::fast());
        tar::Builder::new(gz).into_inner().unwrap().finish().unwrap();
        assert!(extract(&empty, &to).unwrap_err().to_string().contains("no fr"));
    }

    #[test]
    fn transport_must_be_https_except_locally() {
        assert!(check_transport("https://fullrepo.example.org").is_ok());
        assert!(check_transport("http://127.0.0.1:8081").is_ok());
        assert!(check_transport("http://localhost:8081").is_ok());
        if std::env::var_os("FULLREPO_ALLOW_HTTP_UPDATE").is_none() {
            assert!(check_transport("http://fullrepo.example.org").is_err());
        }
        assert!(check_transport("ftp://x").is_err());
    }
}
