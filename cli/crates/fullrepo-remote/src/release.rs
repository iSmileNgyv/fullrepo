//! Product releases (S3.2): the version of these binaries, the release manifest the server publishes
//! for downloads, platform selection, channels, compatibility and checksum verification.
//!
//! One product version covers the server, the CLI and the native agent (they are built from one
//! Cargo workspace). Compatibility between them is decided by `minimumServer` and the runner
//! protocol, not by equal versions. The VS Code extension has its own version and requires a
//! minimum CLI version.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;

pub use semver::Version;

/// The version of this build: `FULLREPO_BUILD_VERSION` at compile time (release builds set it), else
/// the Cargo package version.
pub const VERSION: &str = match option_env!("FULLREPO_BUILD_VERSION") {
    Some(version) if !version.is_empty() => version,
    _ => env!("CARGO_PKG_VERSION"),
};

/// The commit this build was made from, when the build recorded it.
pub const COMMIT: Option<&str> = match option_env!("FULLREPO_BUILD_COMMIT") {
    Some(commit) if !commit.is_empty() => Some(commit),
    _ => None,
};

/// Wire protocol of runners and the native agent (`fullrepo-runner::protocol::PROTOCOL`).
pub const RUNNER_PROTOCOL: u32 = 1;

pub const MANIFEST_SCHEMA: u32 = 1;
pub const PRODUCT: &str = "fullrepo";

pub const STABLE: &str = "stable";
pub const BETA: &str = "beta";

pub const COMPONENT_CLI: &str = "cli";
pub const COMPONENT_VSCODE: &str = "vscode";
pub const COMPONENT_SERVER: &str = "server";

/// `GET /api/version`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerVersion {
    pub product: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    pub runner_protocol: u32,
    /// The oldest CLI and agent version this server accepts.
    pub minimum_client: String,
    /// Whether this server publishes downloads (`/api/downloads`).
    #[serde(default)]
    pub downloads: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Compatibility {
    /// The oldest server these binaries work with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_server: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_protocol: Option<u32>,
    /// VS Code extension: the oldest CLI it works with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_cli: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Artifact {
    pub name: String,
    /// `cli` (fr, with the native agent where `agent` is true), `vscode`, `server`.
    pub component: String,
    /// `macos`, `linux`, `windows` or `any`.
    pub os: String,
    /// `arm64`, `x86_64` or `any`.
    pub arch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// CLI only: whether `fr agent` is in this build (not on Windows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<bool>,
    pub size: u64,
    pub sha256: String,
    /// Filled in by the server: where to download it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub schema: u32,
    pub product: String,
    pub version: String,
    pub channel: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(default)]
    pub compatibility: Compatibility,
    pub artifacts: Vec<Artifact>,
}

// ------------------------------------------------------------------ versions and channels

pub fn parse_version(version: &str) -> Result<semver::Version, String> {
    semver::Version::parse(version.trim())
        .map_err(|error| format!("not a semantic version ({version}): {error}"))
}

/// The channel a version belongs on: a pre-release (`1.2.0-beta.1`) only on `beta`.
pub fn check_channel(version: &str, channel: &str) -> Result<(), String> {
    let parsed = parse_version(version)?;
    match channel {
        STABLE if !parsed.pre.is_empty() => Err(format!(
            "{version} is a pre-release; publish it on the beta channel"
        )),
        STABLE | BETA => Ok(()),
        other => Err(format!("unknown channel {other} (stable or beta)")),
    }
}

/// Channels whose releases a subscriber of `channel` receives: beta also gets stable releases.
pub fn channels_for(channel: &str) -> Result<&'static [&'static str], String> {
    match channel {
        STABLE => Ok(&[STABLE]),
        BETA => Ok(&[STABLE, BETA]),
        other => Err(format!("unknown channel {other} (stable or beta)")),
    }
}

/// The newest of `(version, channel)` pairs visible on `channel`, by semantic version order.
/// Entries that are not semantic versions are ignored.
pub fn newest<'a, T>(
    releases: &'a [T],
    channel: &str,
    key: impl Fn(&T) -> (&str, &str),
) -> Result<Option<&'a T>, String> {
    let allowed = channels_for(channel)?;
    Ok(releases
        .iter()
        .filter_map(|release| {
            let (version, channel) = key(release);
            if !allowed.contains(&channel) {
                return None;
            }
            parse_version(version).ok().map(|parsed| (parsed, release))
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, release)| release))
}

/// `a < b` in semantic version order.
pub fn older(a: &str, b: &str) -> Result<bool, String> {
    Ok(parse_version(a)? < parse_version(b)?)
}

// ------------------------------------------------------------------ platforms

/// This build's platform in manifest terms.
pub fn current_platform() -> (&'static str, &'static str) {
    (platform_os(std::env::consts::OS), platform_arch(std::env::consts::ARCH))
}

pub fn platform_os(os: &str) -> &'static str {
    match os {
        "macos" | "darwin" => "macos",
        "linux" => "linux",
        "windows" => "windows",
        _ => "unknown",
    }
}

pub fn platform_arch(arch: &str) -> &'static str {
    match arch {
        "aarch64" | "arm64" => "arm64",
        "x86_64" | "amd64" | "x64" => "x86_64",
        _ => "unknown",
    }
}

/// The Rust target of a supported CLI platform.
pub fn rust_target(os: &str, arch: &str) -> Option<&'static str> {
    Some(match (os, arch) {
        ("macos", "arm64") => "aarch64-apple-darwin",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        ("linux", "arm64") => "aarch64-unknown-linux-gnu",
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
        ("windows", "x86_64") => "x86_64-pc-windows-gnu",
        _ => return None,
    })
}

/// The CLI archive name for a version and platform: `fr-<version>-<os>-<arch>.tar.gz`.
pub fn cli_archive_name(version: &str, os: &str, arch: &str) -> String {
    format!("fr-{version}-{os}-{arch}.tar.gz")
}

impl Manifest {
    /// The artifact of `component` for a platform; `any` matches every platform.
    pub fn select(&self, component: &str, os: &str, arch: &str) -> Option<&Artifact> {
        self.artifacts.iter().find(|artifact| {
            artifact.component == component
                && (artifact.os == os || artifact.os == "any")
                && (artifact.arch == arch || artifact.arch == "any")
        })
    }

    /// Structural checks every published manifest must pass.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema != MANIFEST_SCHEMA {
            return Err(format!("unsupported manifest schema {}", self.schema));
        }
        check_channel(&self.version, &self.channel)?;
        if let Some(minimum) = &self.compatibility.minimum_server {
            parse_version(minimum)?;
        }
        if let Some(minimum) = &self.compatibility.minimum_cli {
            parse_version(minimum)?;
        }
        let mut names = std::collections::HashSet::new();
        let mut platforms = std::collections::HashSet::new();
        for artifact in &self.artifacts {
            check_asset_name(&artifact.name)?;
            if !names.insert(&artifact.name) {
                return Err(format!("duplicate artifact {}", artifact.name));
            }
            if artifact.component != "checksums"
                && !platforms.insert((&artifact.component, &artifact.os, &artifact.arch))
            {
                return Err(format!(
                    "more than one {} artifact for {} {}",
                    artifact.component, artifact.os, artifact.arch
                ));
            }
            if !is_sha256(&artifact.sha256) {
                return Err(format!("artifact {}: invalid sha256", artifact.name));
            }
        }
        Ok(())
    }

    /// Whether these binaries may talk to `server`: the server is new enough and speaks the same
    /// runner protocol.
    pub fn compatible_with(&self, server: &ServerVersion) -> Result<(), String> {
        if let Some(minimum) = &self.compatibility.minimum_server {
            if older(&server.version, minimum)? {
                return Err(format!(
                    "{} {} needs server {minimum} or newer; the server runs {}",
                    PRODUCT, self.version, server.version
                ));
            }
        }
        if let Some(protocol) = self.compatibility.runner_protocol {
            if protocol != server.runner_protocol {
                return Err(format!(
                    "{} {} speaks runner protocol {protocol}; the server speaks {}",
                    PRODUCT, self.version, server.runner_protocol
                ));
            }
        }
        if older(&self.version, &server.minimum_client)? {
            return Err(format!(
                "the server accepts clients from {} on; {} is older",
                server.minimum_client, self.version
            ));
        }
        Ok(())
    }
}

/// Asset names: one path segment of letters, digits, `.`, `_`, `-`, `+`, not starting with a dot.
pub fn check_asset_name(name: &str) -> Result<(), String> {
    let valid = !name.is_empty()
        && name.len() <= 200
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'.' | b'_' | b'-' | b'+'));
    if valid {
        Ok(())
    } else {
        Err(format!("invalid asset name {name:?}"))
    }
}

pub fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|ch| ch.is_ascii_digit() || (b'a'..=b'f').contains(&ch))
}

// ------------------------------------------------------------------ integrity

/// SHA-256 (lower-case hex) and length of everything `reader` yields.
pub fn sha256_reader(mut reader: impl Read) -> std::io::Result<(String, u64)> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        total += read as u64;
    }
    Ok((hex(&hasher.finalize()), total))
}

pub fn sha256_file(path: &std::path::Path) -> std::io::Result<(String, u64)> {
    sha256_reader(std::fs::File::open(path)?)
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Checks a downloaded file against its manifest entry.
pub fn verify_file(path: &std::path::Path, artifact: &Artifact) -> Result<(), String> {
    let (sha256, size) =
        sha256_file(path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    if size != artifact.size {
        return Err(format!(
            "{}: {size} bytes, the manifest says {}",
            artifact.name, artifact.size
        ));
    }
    if sha256 != artifact.sha256 {
        return Err(format!(
            "{}: SHA-256 {sha256} does not match the manifest ({})",
            artifact.name, artifact.sha256
        ));
    }
    Ok(())
}

/// `SHA256SUMS` lines (`<hash>  <name>`), the format `sha256sum -c` and `shasum -a 256 -c` read.
pub fn sha256sums(artifacts: &[Artifact]) -> String {
    let mut sorted: Vec<_> = artifacts.iter().collect();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));
    sorted
        .iter()
        .map(|artifact| format!("{}  {}\n", artifact.sha256, artifact.name))
        .collect()
}

// ------------------------------------------------------------------ Homebrew

/// A Homebrew formula for the CLI of `manifest` (artifact URLs as the server filled them in), with
/// `homepage` = the FullRepo server it came from. macOS and Linux, arm64 and x86_64; platforms
/// without an artifact are left out.
pub fn homebrew_formula(manifest: &Manifest, class: &str, homepage: &str) -> Result<String, String> {
    let mut blocks = String::new();
    for (os, block) in [("macos", "on_macos"), ("linux", "on_linux")] {
        let mut inner = String::new();
        for (arch, cpu) in [("arm64", "on_arm"), ("x86_64", "on_intel")] {
            let Some(artifact) = manifest
                .artifacts
                .iter()
                .find(|a| a.component == COMPONENT_CLI && a.os == os && a.arch == arch)
            else {
                continue;
            };
            let url = artifact
                .url
                .as_deref()
                .ok_or_else(|| format!("artifact {} has no URL", artifact.name))?;
            inner.push_str(&format!(
                "    {cpu} do\n      url \"{}\"\n      sha256 \"{}\"\n    end\n",
                ruby_string(url),
                artifact.sha256
            ));
        }
        if !inner.is_empty() {
            blocks.push_str(&format!("  {block} do\n{inner}  end\n\n"));
        }
    }
    if blocks.is_empty() {
        return Err(format!(
            "release {} has no macOS or Linux CLI artifact",
            manifest.version
        ));
    }
    Ok(format!(
        "# Generated by the FullRepo server for release {version} ({channel}). Do not edit: fetch it again.\n\
         class {class} < Formula\n  \
         desc \"FullRepo version control CLI and native agent (fr)\"\n  \
         homepage \"{homepage}\"\n  \
         version \"{version}\"\n  \
         license \"MIT\"\n\n\
         {blocks}  \
         def install\n    \
         bin.install \"fr\"\n    \
         bin.install_symlink \"fr\" => \"fullrepo\"\n  \
         end\n\n  \
         test do\n    \
         assert_match version.to_s, shell_output(\"#{{bin}}/fr --version\")\n  \
         end\nend\n",
        version = ruby_string(&manifest.version),
        channel = manifest.channel,
        homepage = ruby_string(homepage),
    ))
}

fn ruby_string(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('#', "\\#")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn artifact(name: &str, component: &str, os: &str, arch: &str) -> Artifact {
        Artifact {
            name: name.into(),
            component: component.into(),
            os: os.into(),
            arch: arch.into(),
            target: None,
            agent: None,
            size: 3,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
            url: Some(format!("https://example.org/api/downloads/1.2.0/{name}")),
        }
    }

    fn manifest() -> Manifest {
        Manifest {
            schema: 1,
            product: PRODUCT.into(),
            version: "1.2.0".into(),
            channel: STABLE.into(),
            commit: None,
            published_at: None,
            notes: None,
            compatibility: Compatibility {
                minimum_server: Some("1.1.0".into()),
                runner_protocol: Some(1),
                minimum_cli: None,
            },
            artifacts: vec![
                artifact("fr-1.2.0-macos-arm64.tar.gz", "cli", "macos", "arm64"),
                artifact("fr-1.2.0-linux-x86_64.tar.gz", "cli", "linux", "x86_64"),
                artifact("fullrepo-vscode-0.5.0.vsix", "vscode", "any", "any"),
            ],
        }
    }

    fn server(version: &str, protocol: u32, minimum: &str) -> ServerVersion {
        ServerVersion {
            product: PRODUCT.into(),
            version: version.into(),
            commit: None,
            runner_protocol: protocol,
            minimum_client: minimum.into(),
            downloads: true,
        }
    }

    #[test]
    fn pre_releases_belong_on_beta() {
        assert!(check_channel("1.2.0", STABLE).is_ok());
        assert!(check_channel("1.2.0-beta.1", BETA).is_ok());
        assert!(check_channel("1.2.0", BETA).is_ok());
        assert!(check_channel("1.2.0-beta.1", STABLE).is_err());
        assert!(check_channel("1.2", STABLE).is_err());
        assert!(check_channel("1.2.0", "nightly").is_err());
    }

    #[test]
    fn newest_orders_by_semver_and_beta_sees_stable() {
        let releases = [
            ("0.9.0", STABLE),
            ("0.10.0", STABLE),
            ("0.11.0-beta.2", BETA),
            ("0.11.0-beta.10", BETA),
            ("not-a-version", STABLE),
        ];
        let pick = |channel| newest(&releases, channel, |r| (r.0, r.1)).unwrap().unwrap().0;
        assert_eq!(pick(STABLE), "0.10.0", "0.10 > 0.9 numerically, not as text");
        assert_eq!(pick(BETA), "0.11.0-beta.10");
        let with_stable = [("0.11.0-beta.1", BETA), ("0.11.0", STABLE)];
        let beta = newest(&with_stable, BETA, |r| (r.0, r.1)).unwrap().unwrap();
        assert_eq!(beta.0, "0.11.0", "a stable release supersedes its betas");
        assert!(newest(&releases, "nightly", |r| (r.0, r.1)).is_err());
    }

    #[test]
    fn select_matches_platform_and_any() {
        let manifest = manifest();
        assert_eq!(
            manifest.select("cli", "macos", "arm64").unwrap().name,
            "fr-1.2.0-macos-arm64.tar.gz"
        );
        assert!(manifest.select("cli", "macos", "x86_64").is_none());
        assert!(manifest.select("cli", "windows", "x86_64").is_none());
        assert_eq!(
            manifest.select("vscode", "linux", "arm64").unwrap().name,
            "fullrepo-vscode-0.5.0.vsix"
        );
        assert!(manifest.validate().is_ok());
    }

    #[test]
    fn validate_rejects_bad_manifests() {
        let mut bad = manifest();
        bad.artifacts.push(bad.artifacts[0].clone());
        assert!(bad.validate().unwrap_err().contains("duplicate"));
        let mut bad = manifest();
        let mut second = bad.artifacts[0].clone();
        second.name = "a-shadow.tar.gz".into();
        bad.artifacts.push(second);
        assert!(bad.validate().unwrap_err().contains("more than one cli"), "a second build per platform");
        let mut bad = manifest();
        bad.artifacts[0].sha256 = "ABC".into();
        assert!(bad.validate().unwrap_err().contains("sha256"));
        let mut bad = manifest();
        bad.artifacts[0].name = "../fr".into();
        assert!(bad.validate().unwrap_err().contains("invalid asset name"));
        let mut bad = manifest();
        bad.version = "1.3.0-rc.1".into();
        assert!(bad.validate().is_err(), "pre-release on stable");
    }

    #[test]
    fn compatibility_checks_server_protocol_and_client_floor() {
        let manifest = manifest();
        assert!(manifest.compatible_with(&server("1.1.0", 1, "0.1.0")).is_ok());
        assert!(manifest.compatible_with(&server("1.0.9", 1, "0.1.0")).unwrap_err().contains("needs server 1.1.0"));
        assert!(manifest.compatible_with(&server("1.3.0", 2, "0.1.0")).unwrap_err().contains("runner protocol"));
        assert!(manifest.compatible_with(&server("2.0.0", 1, "1.5.0")).unwrap_err().contains("accepts clients"));
    }

    #[test]
    fn verify_file_checks_size_and_hash() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        std::fs::write(&path, b"abc").unwrap();
        let good = artifact("a", "cli", "macos", "arm64");
        assert!(verify_file(&path, &good).is_ok());
        std::fs::write(&path, b"abd").unwrap();
        assert!(verify_file(&path, &good).unwrap_err().contains("does not match"));
        std::fs::write(&path, b"abcd").unwrap();
        assert!(verify_file(&path, &good).unwrap_err().contains("4 bytes"));
    }

    #[test]
    fn sha256sums_are_sorted_and_checkable() {
        let sums = sha256sums(&manifest().artifacts);
        let lines: Vec<_> = sums.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].ends_with("  fr-1.2.0-linux-x86_64.tar.gz"));
    }

    #[test]
    fn homebrew_formula_covers_available_platforms() {
        let formula = homebrew_formula(&manifest(), "Fullrepo", "https://example.org").unwrap();
        assert!(formula.contains("class Fullrepo < Formula"));
        assert!(formula.contains("on_macos do\n    on_arm do"));
        assert!(!formula.contains("on_intel do\n      url \"https://example.org/api/downloads/1.2.0/fr-1.2.0-macos"));
        assert!(formula.contains("on_linux do\n    on_intel do"));
        assert!(formula.contains("version \"1.2.0\""));
        assert!(formula.contains("homepage \"https://example.org\""));
        assert!(formula.contains("bin.install_symlink \"fr\" => \"fullrepo\""));
        let mut none = manifest();
        none.artifacts.retain(|a| a.component != "cli");
        assert!(homebrew_formula(&none, "Fullrepo", "https://example.org").is_err());
    }

    #[test]
    fn platform_names() {
        assert_eq!(platform_os("darwin"), "macos");
        assert_eq!(platform_arch("aarch64"), "arm64");
        assert_eq!(platform_arch("amd64"), "x86_64");
        assert_eq!(rust_target("linux", "arm64"), Some("aarch64-unknown-linux-gnu"));
        assert_eq!(rust_target("windows", "arm64"), None);
        assert_eq!(cli_archive_name("1.0.0", "linux", "x86_64"), "fr-1.0.0-linux-x86_64.tar.gz");
    }
}
