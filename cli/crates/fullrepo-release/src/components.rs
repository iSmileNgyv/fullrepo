//! Deployment metadata (`release/components.toml`): what FullRepo is made of, how each part is
//! built, where it is deployed, how its version is checked and how it is rolled back.
//!
//! The file is data for people, scripts and a future management page. This module only checks it
//! and prints it as JSON; it does not run any command.

use anyhow::{bail, ensure, Context};
use fullrepo_remote::release;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Metadata {
    pub schema: u32,
    pub product: String,
    /// Where the product version is declared.
    pub version_file: String,
    pub components: Vec<Component>,
    #[serde(default)]
    pub targets: Vec<Target>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Component {
    pub name: String,
    /// `service`, `binary` or `extension`.
    pub kind: String,
    pub description: String,
    /// Built and shipped inside another component.
    #[serde(default)]
    pub part_of: Option<String>,
    #[serde(default)]
    pub build: Option<String>,
    #[serde(default)]
    pub artifacts: Vec<String>,
    /// `<os>-<arch>` for binaries.
    #[serde(default)]
    pub platforms: Vec<String>,
    /// How users get it.
    #[serde(default)]
    pub distribution: Vec<String>,
    /// Version rules relative to the other components.
    #[serde(default)]
    pub compatibility: Vec<String>,
    /// How to read the version that runs.
    #[serde(default)]
    pub version_check: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub name: String,
    pub component: String,
    pub description: String,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    /// Ordered steps; `{version}`, `{commit}` and `{url}` are filled in by the person or script.
    pub deploy: Vec<String>,
    pub health: Vec<String>,
    pub rollback: Vec<String>,
    #[serde(default)]
    pub notes: Vec<String>,
}

pub fn load(file: &Path) -> anyhow::Result<Metadata> {
    let text =
        std::fs::read_to_string(file).with_context(|| format!("cannot read {}", file.display()))?;
    toml::from_str(&text).with_context(|| format!("{}", file.display()))
}

pub fn validate(metadata: &Metadata) -> anyhow::Result<()> {
    ensure!(metadata.schema == 1, "unsupported schema {}", metadata.schema);
    ensure!(metadata.product == release::PRODUCT, "product must be {}", release::PRODUCT);
    let mut names = HashSet::new();
    for component in &metadata.components {
        let name = &component.name;
        ensure!(names.insert(name.as_str()), "component {name} is defined twice");
        ensure!(
            matches!(component.kind.as_str(), "service" | "binary" | "extension"),
            "component {name}: kind must be service, binary or extension"
        );
        ensure!(!component.description.trim().is_empty(), "component {name}: description is empty");
        if component.part_of.is_none() {
            ensure!(
                component.build.as_deref().is_some_and(|b| !b.trim().is_empty()),
                "component {name}: build command missing"
            );
            ensure!(!component.artifacts.is_empty(), "component {name}: no artifacts");
            ensure!(
                component.version_check.is_some(),
                "component {name}: version_check missing"
            );
        }
        for platform in &component.platforms {
            let (os, arch) = platform
                .split_once('-')
                .with_context(|| format!("component {name}: platform {platform} is not <os>-<arch>"))?;
            ensure!(
                release::rust_target(os, arch).is_some(),
                "component {name}: unsupported platform {platform}"
            );
        }
        if component.kind == "binary" {
            ensure!(!component.platforms.is_empty(), "component {name}: no platforms");
        }
    }
    for component in &metadata.components {
        if let Some(parent) = &component.part_of {
            ensure!(
                names.contains(parent.as_str()),
                "component {}: part_of {parent} is not a component",
                component.name
            );
        }
    }
    let mut targets = HashSet::new();
    for target in &metadata.targets {
        let name = &target.name;
        ensure!(targets.insert(name.as_str()), "target {name} is defined twice");
        if !names.contains(target.component.as_str()) {
            bail!("target {name}: component {} is not defined", target.component);
        }
        ensure!(!target.deploy.is_empty(), "target {name}: no deploy steps");
        ensure!(!target.health.is_empty(), "target {name}: no health checks");
        ensure!(!target.rollback.is_empty(), "target {name}: no rollback steps");
        if let Some(url) = &target.url {
            ensure!(url.starts_with("https://"), "target {name}: url must be https");
        }
    }
    Ok(())
}

pub fn check(file: &Path, json: bool) -> anyhow::Result<()> {
    let metadata = load(file)?;
    validate(&metadata)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&metadata)?);
    } else {
        println!(
            "{}: {} components, {} deployment targets: valid",
            file.display(),
            metadata.components.len(),
            metadata.targets.len()
        );
        for component in &metadata.components {
            let platforms = if component.platforms.is_empty() {
                String::new()
            } else {
                format!(" [{}]", component.platforms.join(", "))
            };
            println!("  {:<8} {:<9}{platforms}", component.name, component.kind);
        }
        for target in &metadata.targets {
            println!(
                "  target {} → {} ({} deploy steps, {} health checks, {} rollback steps)",
                target.name,
                target.component,
                target.deploy.len(),
                target.health.len(),
                target.rollback.len()
            );
        }
    }
    Ok(())
}

/// One deployment target's live state.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetStatus {
    pub target: String,
    pub component: String,
    pub url: String,
    /// `GET {url}/api/version`, or why it could not be read.
    pub server: Result<release::ServerVersion, String>,
    /// Newest published version per channel (`GET {url}/api/downloads`), when downloads are on.
    pub downloads: Option<serde_json::Value>,
}

fn get_json(http: &ureq::Agent, url: &str) -> Result<serde_json::Value, String> {
    match http.get(url).call() {
        Ok(response) => response.into_json().map_err(|error| format!("{url}: {error}")),
        Err(ureq::Error::Status(status, _)) => Err(format!("{url}: HTTP {status}")),
        Err(error) => Err(format!("{url}: {error}")),
    }
}

/// Reads what each target with a URL runs. Read-only: two anonymous GETs per target.
pub fn status(file: &Path, only: Option<&str>, json: bool) -> anyhow::Result<()> {
    let metadata = load(file)?;
    validate(&metadata)?;
    let http = ureq::AgentBuilder::new()
        .timeout(std::time::Duration::from_secs(20))
        .user_agent(&format!("fullrepo-release/{}", release::VERSION))
        .build();
    let mut report = Vec::new();
    for target in &metadata.targets {
        if only.is_some_and(|name| name != target.name) {
            continue;
        }
        let Some(url) = target.url.as_deref().map(|u| u.trim_end_matches('/')) else {
            continue;
        };
        let server = get_json(&http, &format!("{url}/api/version"))
            .map_err(|error| {
                if error.ends_with("HTTP 404") {
                    format!("{error} (a server before 0.2.0 has no version endpoint)")
                } else {
                    error
                }
            })
            .and_then(|value| {
            serde_json::from_value::<release::ServerVersion>(value).map_err(|error| {
                format!("{url}/api/version: {error} (a server before 0.2.0 has no version endpoint)")
            })
        });
        let downloads = match &server {
            Ok(version) if version.downloads => {
                get_json(&http, &format!("{url}/api/downloads")).ok().map(|v| v["latest"].clone())
            }
            _ => None,
        };
        report.push(TargetStatus {
            target: target.name.clone(),
            component: target.component.clone(),
            url: url.to_owned(),
            server,
            downloads,
        });
    }
    if let Some(name) = only {
        ensure!(!report.is_empty(), "no target {name} with a url in {}", file.display());
    }
    if json {
        let value: Vec<_> = report
            .iter()
            .map(|status| {
                serde_json::json!({
                    "target": status.target,
                    "component": status.component,
                    "url": status.url,
                    "server": status.server.as_ref().ok(),
                    "error": status.server.as_ref().err(),
                    "downloads": status.downloads,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(());
    }
    for status in &report {
        match &status.server {
            Ok(server) => println!(
                "{:<11} {} runs {} {} (commit {}, runner protocol {}, clients from {}, downloads {})",
                status.target,
                status.url,
                server.product,
                server.version,
                server.commit.as_deref().unwrap_or("unknown"),
                server.runner_protocol,
                server.minimum_client,
                if server.downloads { "on" } else { "off" },
            ),
            Err(error) => println!("{:<11} {} unknown: {error}", status.target, status.url),
        }
        if let Some(latest) = &status.downloads {
            println!(
                "{:<11} newest downloads: stable {}, beta {}",
                "",
                latest["stable"].as_str().unwrap_or("none"),
                latest["beta"].as_str().unwrap_or("none")
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repository_metadata_is_valid() {
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../release/components.toml");
        let metadata = load(&file).unwrap();
        validate(&metadata).unwrap();
        let cli = metadata.components.iter().find(|c| c.name == "cli").unwrap();
        assert!(cli.platforms.contains(&"windows-x86_64".to_owned()));
        let agent = metadata.components.iter().find(|c| c.name == "agent").unwrap();
        assert!(!agent.platforms.iter().any(|p| p.starts_with("windows")), "no Windows agent");
        assert!(metadata.targets.iter().any(|t| t.component == "server"));
    }

    #[test]
    fn invalid_metadata_is_refused() {
        let base = |extra: &str| {
            format!(
                "schema = 1\nproduct = \"fullrepo\"\nversion_file = \"cli/Cargo.toml\"\n{extra}"
            )
        };
        let parse = |text: String| -> anyhow::Result<()> { validate(&toml::from_str(&text)?) };
        let component = "[[components]]\nname = \"cli\"\nkind = \"binary\"\ndescription = \"d\"\nbuild = \"b\"\nartifacts = [\"a\"]\nversion_check = \"v\"\n";
        assert!(parse(base(&format!("{component}platforms = [\"linux-arm64\"]\n"))).is_ok());
        assert!(parse(base(&format!("{component}platforms = [\"plan9-mips\"]\n"))).is_err());
        assert!(parse(base(&format!("{component}platforms = []\n"))).is_err());
        let target = "[[targets]]\nname = \"p\"\ncomponent = \"server\"\ndescription = \"d\"\ndeploy = [\"x\"]\nhealth = [\"h\"]\nrollback = [\"r\"]\n";
        assert!(
            parse(base(&format!("{component}platforms = [\"linux-arm64\"]\n{target}"))).is_err(),
            "target of an unknown component"
        );
        assert!(parse(base("unknown = 1\n")).is_err());
    }
}
