//! `fullrepo-release`: release tooling for FullRepo maintainers (S3.2). Not shipped to users.
//!
//! ```text
//! fullrepo-release manifest  <dist> --version V [--channel C] [--notes FILE] [--commit ID] ...
//! fullrepo-release verify    <dist>
//! fullrepo-release publish   <dist> --server URL --repository KEY [--no-publish]
//! fullrepo-release components <release/components.toml> [--json]
//! fullrepo-release status    <release/components.toml> [--target NAME] [--json]
//! ```
//!
//! `release/build.sh` builds the artifacts into `<dist>` and runs `manifest`. Publishing uploads them
//! as assets of a release of a FullRepo repository on the user's own server; no other service is
//! involved.

mod components;

use anyhow::{bail, ensure, Context};
use base64::Engine;
use clap::{Parser, Subcommand};
use fullrepo_remote::credentials::CredentialStore;
use fullrepo_remote::release::{
    self, check_channel, Artifact, Compatibility, Manifest, MANIFEST_SCHEMA, PRODUCT,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Parser)]
#[command(name = "fullrepo-release", version = release::VERSION, about = "FullRepo release tooling")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Write manifest.json and SHA256SUMS for the artifacts in a dist directory
    Manifest {
        dist: PathBuf,
        #[arg(long)]
        version: String,
        #[arg(long, default_value = "stable")]
        channel: String,
        /// Release notes (Markdown)
        #[arg(long)]
        notes: Option<PathBuf>,
        /// The commit the artifacts were built from
        #[arg(long)]
        commit: Option<String>,
        /// The oldest server these binaries work with (default: <major>.<minor>.0 of this version)
        #[arg(long)]
        minimum_server: Option<String>,
        /// The oldest CLI the VS Code extension of this release works with
        #[arg(long)]
        minimum_cli: Option<String>,
    },
    /// Check every artifact against manifest.json and SHA256SUMS
    Verify { dist: PathBuf },
    /// Upload the artifacts as assets of a release on a FullRepo server, then publish it
    Publish {
        dist: PathBuf,
        #[arg(long)]
        server: String,
        /// The repository whose releases carry the downloads (the server's downloads repository)
        #[arg(long)]
        repository: String,
        /// Upload only; publish later with POST /releases/{version}/publish
        #[arg(long)]
        no_publish: bool,
    },
    /// Check the deployment metadata (components, targets, health checks, rollback)
    Components {
        file: PathBuf,
        /// Print it as JSON
        #[arg(long)]
        json: bool,
    },
    /// What runs on each deployment target: version and commit (GET /api/version), newest downloads
    Status {
        file: PathBuf,
        /// Only this target
        #[arg(long)]
        target: Option<String>,
        /// Print it as JSON
        #[arg(long)]
        json: bool,
    },
}

fn main() {
    let cli = Cli::parse();
    let result = match cli.cmd {
        Cmd::Manifest {
            dist,
            version,
            channel,
            notes,
            commit,
            minimum_server,
            minimum_cli,
        } => manifest_cmd(&dist, &version, &channel, notes, commit, minimum_server, minimum_cli),
        Cmd::Verify { dist } => verify(&dist).map(|manifest| {
            println!(
                "{} {} ({}): {} artifacts verified",
                PRODUCT,
                manifest.version,
                manifest.channel,
                manifest.artifacts.len()
            );
        }),
        Cmd::Publish {
            dist,
            server,
            repository,
            no_publish,
        } => publish(&dist, &server, &repository, !no_publish),
        Cmd::Components { file, json } => components::check(&file, json),
        Cmd::Status { file, target, json } => components::status(&file, target.as_deref(), json),
    };
    if let Err(error) = result {
        eprintln!("error: {error:#}");
        std::process::exit(1);
    }
}

// ------------------------------------------------------------------ manifest

/// What a dist file is, from its name.
fn classify(name: &str, version: &str) -> anyhow::Result<Option<Artifact>> {
    if matches!(name, "manifest.json" | "SHA256SUMS" | "NOTES.md") || name.starts_with('.') {
        return Ok(None);
    }
    if let Some(rest) = name.strip_prefix(&format!("fr-{version}-")) {
        let Some(platform) = rest.strip_suffix(".tar.gz") else {
            bail!("{name}: CLI archives are .tar.gz");
        };
        let (os, arch) = platform
            .split_once('-')
            .with_context(|| format!("{name}: expected fr-{version}-<os>-<arch>.tar.gz"))?;
        let target = release::rust_target(os, arch)
            .with_context(|| format!("{name}: {os} {arch} is not a supported CLI platform"))?;
        return Ok(Some(Artifact {
            name: name.into(),
            component: release::COMPONENT_CLI.into(),
            os: os.into(),
            arch: arch.into(),
            target: Some(target.into()),
            agent: Some(os != "windows"),
            size: 0,
            sha256: String::new(),
            url: None,
        }));
    }
    if name.starts_with("fullrepo-vscode-") && name.ends_with(".vsix") {
        return Ok(Some(Artifact {
            name: name.into(),
            component: release::COMPONENT_VSCODE.into(),
            os: "any".into(),
            arch: "any".into(),
            target: None,
            agent: None,
            size: 0,
            sha256: String::new(),
            url: None,
        }));
    }
    bail!("{name}: not a release artifact of {version} (fr-{version}-<os>-<arch>.tar.gz or fullrepo-vscode-<v>.vsix)")
}

#[allow(clippy::too_many_arguments)]
fn manifest_cmd(
    dist: &Path,
    version: &str,
    channel: &str,
    notes: Option<PathBuf>,
    commit: Option<String>,
    minimum_server: Option<String>,
    minimum_cli: Option<String>,
) -> anyhow::Result<()> {
    let manifest = build_manifest(dist, version, channel, notes, commit, minimum_server, minimum_cli)?;
    write_manifest(dist, &manifest)?;
    println!(
        "{}: {} artifacts, {}",
        dist.join("manifest.json").display(),
        manifest.artifacts.len(),
        manifest.version
    );
    Ok(())
}

fn build_manifest(
    dist: &Path,
    version: &str,
    channel: &str,
    notes: Option<PathBuf>,
    commit: Option<String>,
    minimum_server: Option<String>,
    minimum_cli: Option<String>,
) -> anyhow::Result<Manifest> {
    check_channel(version, channel).map_err(anyhow::Error::msg)?;
    let parsed = release::parse_version(version).map_err(anyhow::Error::msg)?;
    let mut artifacts = Vec::new();
    let mut names: Vec<_> = std::fs::read_dir(dist)
        .with_context(|| format!("cannot read {}", dist.display()))?
        .map(|entry| entry.map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect::<Result<_, _>>()?;
    names.sort();
    for name in names {
        let Some(mut artifact) = classify(&name, version)? else {
            continue;
        };
        let (sha256, size) = release::sha256_file(&dist.join(&name))?;
        artifact.sha256 = sha256;
        artifact.size = size;
        artifacts.push(artifact);
    }
    ensure!(!artifacts.is_empty(), "no artifacts in {}", dist.display());
    let notes = match notes {
        Some(path) => Some(
            std::fs::read_to_string(&path)
                .with_context(|| format!("cannot read {}", path.display()))?,
        ),
        None => None,
    };
    let manifest = Manifest {
        schema: MANIFEST_SCHEMA,
        product: PRODUCT.into(),
        version: version.into(),
        channel: channel.into(),
        commit,
        published_at: None,
        notes,
        compatibility: Compatibility {
            // Patch releases work with any server of their minor version; a pre-release also with
            // that version's pre-release servers.
            minimum_server: Some(minimum_server.unwrap_or_else(|| {
                let suffix = if parsed.pre.is_empty() { "" } else { "-0" };
                format!("{}.{}.0{suffix}", parsed.major, parsed.minor)
            })),
            runner_protocol: Some(release::RUNNER_PROTOCOL),
            minimum_cli,
        },
        artifacts,
    };
    manifest.validate().map_err(anyhow::Error::msg)?;
    Ok(manifest)
}

fn write_manifest(dist: &Path, manifest: &Manifest) -> anyhow::Result<()> {
    std::fs::write(
        dist.join("manifest.json"),
        serde_json::to_vec_pretty(manifest)?,
    )?;
    std::fs::write(
        dist.join("SHA256SUMS"),
        release::sha256sums(&manifest.artifacts),
    )?;
    Ok(())
}

fn verify(dist: &Path) -> anyhow::Result<Manifest> {
    let manifest: Manifest = serde_json::from_slice(
        &std::fs::read(dist.join("manifest.json")).context("manifest.json")?,
    )
    .context("manifest.json")?;
    manifest.validate().map_err(anyhow::Error::msg)?;
    for artifact in &manifest.artifacts {
        release::verify_file(&dist.join(&artifact.name), artifact).map_err(anyhow::Error::msg)?;
    }
    let sums = std::fs::read_to_string(dist.join("SHA256SUMS")).context("SHA256SUMS")?;
    ensure!(
        sums == release::sha256sums(&manifest.artifacts),
        "SHA256SUMS does not match manifest.json"
    );
    Ok(manifest)
}

// ------------------------------------------------------------------ publish

struct Api {
    http: ureq::Agent,
    server: String,
    repository: String,
    authorization: String,
}

impl Api {
    fn new(server: &str, repository: &str) -> anyhow::Result<Self> {
        let store = CredentialStore::system()?;
        let credential = store.lookup(server)?.with_context(|| {
            format!("no credentials for {server}: run `fr login {server}` or set FULLREPO_EMAIL and FULLREPO_TOKEN")
        })?;
        let basic = base64::engine::general_purpose::STANDARD
            .encode(format!("{}:{}", credential.email, credential.token.expose()));
        Ok(Self {
            http: ureq::AgentBuilder::new()
                .timeout_connect(Duration::from_secs(15))
                .timeout_read(Duration::from_secs(300))
                .timeout_write(Duration::from_secs(300))
                .build(),
            server: server.trim_end_matches('/').into(),
            repository: repository.into(),
            authorization: format!("Basic {basic}"),
        })
    }

    fn url(&self, tail: &str) -> String {
        format!(
            "{}/api/repositories/{}/releases{tail}",
            self.server, self.repository
        )
    }

    fn send(&self, request: ureq::Request, body: Option<Value>) -> anyhow::Result<(u16, Value)> {
        let request = request
            .set("Authorization", &self.authorization)
            .set("Accept", "application/json");
        let result = match body {
            Some(body) => request.send_json(body),
            None => request.call(),
        };
        response(result)
    }
}

fn response(result: Result<ureq::Response, ureq::Error>) -> anyhow::Result<(u16, Value)> {
    match result {
        Ok(response) => {
            let status = response.status();
            let text = response.into_string()?;
            Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
        }
        Err(ureq::Error::Status(status, response)) => {
            let text = response.into_string().unwrap_or_default();
            Ok((status, serde_json::from_str(&text).unwrap_or(json!({"message": text}))))
        }
        Err(error) => Err(error.into()),
    }
}

fn publish(dist: &Path, server: &str, repository: &str, make_public: bool) -> anyhow::Result<()> {
    let manifest = verify(dist)?;
    let api = Api::new(server, repository)?;
    let version = &manifest.version;

    let (status, body) = api.send(
        api.http.post(&api.url("")),
        Some(json!({
            "version": version,
            "message": manifest.notes,
            "channel": manifest.channel,
            "compatibility": manifest.compatibility,
            "sourceCommit": manifest.commit,
        })),
    )?;
    // The server's error format: {"error": "<code>", "message": "..."}.
    match (status, body["error"].as_str()) {
        (201, _) => println!("Created release {version} ({}) in {repository}", manifest.channel),
        (409, Some("release_already_exists")) => {
            let (status, existing) = api.send(api.http.get(&api.url(&format!("/{version}"))), None)?;
            ensure!(status == 200, "release {version}: HTTP {status}: {existing}");
            ensure!(
                existing["channel"] == manifest.channel.as_str(),
                "release {version} exists on channel {}, not {}",
                existing["channel"],
                manifest.channel
            );
            println!("Release {version} exists; uploading what is missing");
        }
        _ => bail!("creating release {version}: HTTP {status}: {body}"),
    }

    // (name, sha256, query parameters)
    type Upload<'a> = (String, String, Vec<(&'a str, String)>);
    let mut uploads: Vec<Upload> = manifest
        .artifacts
        .iter()
        .map(|artifact| {
            let mut query = vec![
                ("component", artifact.component.clone()),
                ("os", artifact.os.clone()),
                ("arch", artifact.arch.clone()),
            ];
            if let Some(target) = &artifact.target {
                query.push(("target", target.clone()));
            }
            if let Some(agent) = artifact.agent {
                query.push(("agent", agent.to_string()));
            }
            (artifact.name.clone(), artifact.sha256.clone(), query)
        })
        .collect();
    let (sums, _) = release::sha256_file(&dist.join("SHA256SUMS"))?;
    uploads.push(("SHA256SUMS".into(), sums, vec![("component", "checksums".into())]));
    // Already uploaded (assets are immutable): skip identical files without sending them again.
    let (status, existing) = api.send(api.http.get(&api.url(&format!("/{version}/assets"))), None)?;
    ensure!(status == 200, "listing the assets of {version}: HTTP {status}: {existing}");
    let existing: std::collections::HashMap<String, String> = existing
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|asset| Some((asset["name"].as_str()?.to_owned(), asset["sha256"].as_str()?.to_owned())))
        .collect();
    for (name, sha256, query) in uploads {
        match existing.get(&name) {
            Some(present) if *present == sha256 => {
                println!("  present   {name}  {sha256}");
                continue;
            }
            Some(present) => bail!(
                "{name} is already on the server with SHA-256 {present}, not {sha256}; assets are immutable \
                 (delete it on the server or build a new version)"
            ),
            None => {}
        }
        let mut request = api
            .http
            .put(&api.url(&format!("/{version}/assets/{name}")))
            .set("Authorization", &api.authorization)
            .set("X-Checksum-Sha256", &sha256)
            .set("Content-Type", "application/octet-stream");
        for (key, value) in &query {
            request = request.query(key, value);
        }
        let file = std::fs::File::open(dist.join(&name))?;
        let (status, body) = response(request.send(file))?;
        match status {
            201 => println!("  uploaded  {name}  {sha256}"),
            200 => println!("  present   {name}  {sha256}"),
            _ => bail!("uploading {name}: HTTP {status}: {body}"),
        }
    }
    if make_public {
        let (status, body) = api.send(api.http.post(&api.url(&format!("/{version}/publish"))), Some(json!({})))?;
        ensure!(status == 200, "publishing {version}: HTTP {status}: {body}");
        println!("Published {version}: {}/api/downloads/manifest?version={version}", api.server);
    } else {
        println!("Uploaded {version}; not published (POST {}/{version}/publish)", api.url(""));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dist() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for name in [
            "fr-1.4.0-macos-arm64.tar.gz",
            "fr-1.4.0-linux-x86_64.tar.gz",
            "fr-1.4.0-windows-x86_64.tar.gz",
            "fullrepo-vscode-0.5.0.vsix",
        ] {
            std::fs::write(dir.path().join(name), name.as_bytes()).unwrap();
        }
        dir
    }

    #[test]
    fn manifest_describes_every_artifact_and_verifies() {
        let dir = dist();
        let manifest = build_manifest(dir.path(), "1.4.0", "stable", None, Some("abc".into()), None, Some("0.2.0".into())).unwrap();
        assert_eq!(manifest.artifacts.len(), 4);
        let windows = manifest.select("cli", "windows", "x86_64").unwrap();
        assert_eq!(windows.agent, Some(false), "no native agent on Windows");
        assert_eq!(windows.target.as_deref(), Some("x86_64-pc-windows-gnu"));
        assert_eq!(manifest.select("cli", "macos", "arm64").unwrap().agent, Some(true));
        assert_eq!(manifest.compatibility.minimum_server.as_deref(), Some("1.4.0"));
        assert_eq!(manifest.compatibility.runner_protocol, Some(1));
        write_manifest(dir.path(), &manifest).unwrap();
        assert_eq!(verify(dir.path()).unwrap(), manifest);

        // One flipped byte in an artifact fails verification.
        let path = dir.path().join("fr-1.4.0-linux-x86_64.tar.gz");
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[0] ^= 1;
        std::fs::write(&path, bytes).unwrap();
        assert!(format!("{:#}", verify(dir.path()).unwrap_err()).contains("does not match"));
    }

    #[test]
    fn manifest_refuses_strays_and_wrong_channels() {
        let dir = dist();
        std::fs::write(dir.path().join("fr-1.3.9-macos-arm64.tar.gz"), b"old").unwrap();
        assert!(build_manifest(dir.path(), "1.4.0", "stable", None, None, None, None).is_err());
        let dir = dist();
        assert!(build_manifest(dir.path(), "1.4.0", "nightly", None, None, None, None).is_err());
        let dir = dist();
        std::fs::write(dir.path().join("fr-1.4.0-solaris-sparc.tar.gz"), b"x").unwrap();
        assert!(build_manifest(dir.path(), "1.4.0", "stable", None, None, None, None).is_err());
        let beta = tempfile::tempdir().unwrap();
        std::fs::write(beta.path().join("fr-1.5.0-beta.1-linux-arm64.tar.gz"), b"b").unwrap();
        assert!(build_manifest(beta.path(), "1.5.0-beta.1", "stable", None, None, None, None).is_err());
        let manifest = build_manifest(beta.path(), "1.5.0-beta.1", "beta", None, None, None, None).unwrap();
        assert_eq!(manifest.artifacts[0].arch, "arm64");
        assert_eq!(manifest.compatibility.minimum_server.as_deref(), Some("1.5.0-0"));
    }
}
