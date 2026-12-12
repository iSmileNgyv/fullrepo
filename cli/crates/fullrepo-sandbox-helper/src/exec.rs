//! Starts a workspace command: reads `{"command", "cwd", "env"}` from standard input, enters the
//! working directory without following links, and replaces itself with `/bin/sh -c command`. The
//! values of `env` reach the command only: they are never on a command line the host can see.

use crate::fsops::{fail, Root, R};
use serde_json::Value;
use std::{
    io::Read,
    os::unix::process::CommandExt,
    process::{Command, Stdio},
};

/// Exit status when the command could not be started (as `env`/`nohup` do).
pub const CANNOT_START: i32 = 125;

fn prepare(request: &Value) -> R<Command> {
    let command = request["command"]
        .as_str()
        .ok_or_else(|| fail("invalid_input", "command is required"))?;
    let root = Root::open(request["root"].as_str().unwrap_or(crate::ROOT))?;
    let directory = root.directory(request["cwd"].as_str().unwrap_or_default())?;
    rustix::process::fchdir(&directory).map_err(|errno| fail("io_error", errno.to_string()))?;
    let mut shell = Command::new("/bin/sh");
    shell.arg("-c").arg(command).stdin(Stdio::null());
    for (name, value) in request["env"].as_object().into_iter().flatten() {
        shell.env(name, value.as_str().unwrap_or_default());
    }
    Ok(shell)
}

pub fn run() -> i32 {
    let mut input = Vec::new();
    let prepared = std::io::stdin()
        .take(1 << 20)
        .read_to_end(&mut input)
        .map_err(|error| fail("invalid_input", error.to_string()))
        .and_then(|_| {
            serde_json::from_slice::<Value>(&input)
                .map_err(|error| fail("invalid_input", error.to_string()))
        })
        .and_then(|request| prepare(&request));
    let error = match prepared {
        Ok(mut shell) => fail("cannot_start", shell.exec().to_string()),
        Err(error) => error,
    };
    eprintln!("fullrepo: {}: {}", error.code, error.message);
    CANNOT_START
}
