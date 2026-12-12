//! Optional start-on-login integration for the `fr` background agent.

use std::path::{Path, PathBuf};

/// Installs the platform start-on-login unit for `fr agent run` without starting it.
pub fn enable(exe: &Path, state_dir: &Path) -> anyhow::Result<String> {
    platform::enable(exe, state_dir)
}

/// Disables and removes the platform start-on-login unit if installed.
pub fn disable() -> anyhow::Result<String> {
    platform::disable()
}

/// Returns the path of the installed start-on-login unit file, if present.
pub fn status() -> Option<PathBuf> {
    platform::status()
}

/// Escapes XML special characters for plist string values.
#[allow(dead_code)]
fn xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Quotes a path for systemd `ExecStart` when it contains spaces, quotes, or backslashes.
#[allow(dead_code)]
fn systemd_quote(input: &str) -> String {
    if !input.is_empty()
        && !input
            .chars()
            .any(|c| c.is_whitespace() || c == '"' || c == '\\')
    {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len() + 2);
    out.push('"');
    for ch in input.chars() {
        if ch == '\\' || ch == '"' {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn write_atomic(path: &Path, content: &str) -> anyhow::Result<()> {
    use std::fs::{self, File, Permissions};
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("invalid unit path"))?;
    fs::create_dir_all(parent)?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("unit");
    let tmp = parent.join(format!(".{name}.{}.tmp", std::process::id()));
    let res = (|| -> anyhow::Result<()> {
        let mut f = File::create(&tmp)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
        fs::set_permissions(&tmp, Permissions::from_mode(0o644))?;
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn path_str(path: &Path) -> anyhow::Result<&str> {
    path.to_str()
        .ok_or_else(|| anyhow::anyhow!("path is not valid UTF-8: {}", path.display()))
}

#[cfg(target_os = "macos")]
mod platform {
    use super::{path_str, write_atomic, xml_escape};
    use std::{
        env, fs, io,
        path::{Path, PathBuf},
        process::Command,
    };

    fn unit_path() -> anyhow::Result<PathBuf> {
        let home = env::var_os("HOME").ok_or_else(|| anyhow::anyhow!("HOME is not set"))?;
        Ok(PathBuf::from(home).join("Library/LaunchAgents/net.fullrepo.agent.plist"))
    }

    pub fn enable(exe: &Path, state_dir: &Path) -> anyhow::Result<String> {
        let path = unit_path()?;
        let exe_s = xml_escape(path_str(exe)?);
        let state_s = xml_escape(path_str(state_dir)?);
        let log_path = state_dir.join("agent.log");
        let log_s = xml_escape(path_str(&log_path)?);
        let plist = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
             <plist version=\"1.0\">\n<dict>\n\
             \t<key>Label</key>\n\t<string>net.fullrepo.agent</string>\n\
             \t<key>ProgramArguments</key>\n\t<array>\n\
             \t\t<string>{exe_s}</string>\n\t\t<string>agent</string>\n\t\t<string>run</string>\n\
             \t</array>\n\
             \t<key>EnvironmentVariables</key>\n\t<dict>\n\
             \t\t<key>FULLREPO_AGENT_HOME</key>\n\t\t<string>{state_s}</string>\n\
             \t</dict>\n\
             \t<key>RunAtLoad</key>\n\t<true/>\n\
             \t<key>KeepAlive</key>\n\t<dict>\n\t\t<key>SuccessfulExit</key>\n\t\t<false/>\n\t</dict>\n\
             \t<key>StandardOutPath</key>\n\t<string>{log_s}</string>\n\
             \t<key>StandardErrorPath</key>\n\t<string>{log_s}</string>\n\
             \t<key>ProcessType</key>\n\t<string>Background</string>\n\
             </dict>\n</plist>\n"
        );
        write_atomic(&path, &plist)?;
        Ok(format!(
            "Installed {}. The agent will start at your next login; run `fr agent start` to start it now.",
            path.display()
        ))
    }

    pub fn disable() -> anyhow::Result<String> {
        let path = unit_path()?;
        if let Ok(out) = Command::new("id").arg("-u").output() {
            if out.status.success() {
                let uid = String::from_utf8_lossy(&out.stdout).trim().to_string();
                let _ = Command::new("launchctl")
                    .args(["bootout", &format!("gui/{uid}")])
                    .arg(&path)
                    .output();
            }
        }
        match fs::remove_file(&path) {
            Ok(()) => Ok(format!(
                "Removed {}. Start on login disabled.",
                path.display()
            )),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                Ok("Start on login is already disabled.".into())
            }
            Err(e) => Err(e.into()),
        }
    }

    pub fn status() -> Option<PathBuf> {
        unit_path().ok().filter(|p| p.is_file())
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::{path_str, systemd_quote, write_atomic};
    use std::{
        env, fs, io,
        path::{Path, PathBuf},
        process::Command,
    };

    const UNIT_NAME: &str = "fullrepo-agent.service";

    fn unit_path() -> anyhow::Result<PathBuf> {
        let base = match env::var_os("XDG_CONFIG_HOME") {
            Some(dir) if !dir.is_empty() => PathBuf::from(dir),
            _ => PathBuf::from(
                env::var_os("HOME").ok_or_else(|| anyhow::anyhow!("HOME is not set"))?,
            )
            .join(".config"),
        };
        Ok(base.join("systemd/user").join(UNIT_NAME))
    }

    pub fn enable(exe: &Path, state_dir: &Path) -> anyhow::Result<String> {
        let path = unit_path()?;
        let exec = systemd_quote(path_str(exe)?);
        let state = path_str(state_dir)?
            .replace('\\', "\\\\")
            .replace('"', "\\\"");
        let unit = format!(
            "[Unit]\nDescription=FullRepo agent\nAfter=network-online.target\n\n\
             [Service]\nExecStart={exec} agent run\nEnvironment=\"FULLREPO_AGENT_HOME={state}\"\n\
             Restart=on-failure\nRestartSec=5\n\n\
             [Install]\nWantedBy=default.target\n"
        );
        write_atomic(&path, &unit)?;
        let reloaded = Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        let enabled = reloaded
            && Command::new("systemctl")
                .args(["--user", "enable", UNIT_NAME])
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
        if enabled {
            Ok(format!(
                "Installed and enabled {}. Run `fr agent start` to start it now.",
                path.display()
            ))
        } else {
            Ok(format!("Installed {}, but systemctl failed; run `systemctl --user enable {UNIT_NAME}` manually.", path.display()))
        }
    }

    pub fn disable() -> anyhow::Result<String> {
        let path = unit_path()?;
        let _ = Command::new("systemctl")
            .args(["--user", "disable", UNIT_NAME])
            .output();
        let removed = match fs::remove_file(&path) {
            Ok(()) => true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => return Err(e.into()),
        };
        let _ = Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .output();
        if removed {
            Ok(format!(
                "Removed {}. Start on login disabled.",
                path.display()
            ))
        } else {
            Ok("Start on login is already disabled.".into())
        }
    }

    pub fn status() -> Option<PathBuf> {
        unit_path().ok().filter(|p| p.is_file())
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod platform {
    use std::path::{Path, PathBuf};

    pub fn enable(_exe: &Path, _state_dir: &Path) -> anyhow::Result<String> {
        anyhow::bail!("Start on login is not supported on this platform")
    }

    pub fn disable() -> anyhow::Result<String> {
        anyhow::bail!("Start on login is not supported on this platform")
    }

    pub fn status() -> Option<PathBuf> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{systemd_quote, xml_escape};

    #[test]
    fn escapes_xml_entities() {
        assert_eq!(
            xml_escape(r#"a&b<c>d"e'f"#),
            "a&amp;b&lt;c&gt;d&quot;e&apos;f"
        );
        assert_eq!(xml_escape("/usr/local/bin/fr"), "/usr/local/bin/fr");
    }

    #[test]
    fn quotes_systemd_paths() {
        assert_eq!(systemd_quote("/usr/local/bin/fr"), "/usr/local/bin/fr");
        assert_eq!(systemd_quote("/opt/my app/fr"), "\"/opt/my app/fr\"");
        assert_eq!(systemd_quote(r#"/opt/a"b\c/fr"#), r#""/opt/a\"b\\c/fr""#);
    }
}
