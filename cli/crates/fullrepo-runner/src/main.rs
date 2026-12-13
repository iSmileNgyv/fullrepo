use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use fullrepo_runner::{
    agent::{self, Exit},
    identity,
    sandbox::Sandbox,
};
use std::path::PathBuf;
use tokio_util::sync::CancellationToken;
use url::Url;

/// Runs FullRepo workspaces in containers on this machine (experimental).
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Directory with the runner's key and configuration.
    #[arg(
        long,
        env = "FULLREPO_RUNNER_STATE",
        default_value = ".fullrepo-runner"
    )]
    state_dir: PathBuf,
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Exchange a one-time enrollment token for an identity.
    Enroll {
        #[arg(long)]
        hub: Url,
        /// Prefer the environment variable: arguments are visible to other users of this machine.
        #[arg(long, env = "FULLREPO_RUNNER_TOKEN", hide_env_values = true)]
        token: String,
    },
    /// Connect to the server and execute assignments until stopped.
    Run,
    /// Remove every workspace of this runner from this machine.
    Cleanup,
    /// Replace the runner's key: the running process does it within a heartbeat, otherwise the
    /// next start does. The old key stops working once the server confirms the new one.
    RotateKey,
    /// Check the container engine and show what this runner reports about its isolation.
    Check,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    let cli = Cli::parse();
    match cli.command {
        Action::Enroll { hub, token } => {
            let config = tokio::task::spawn_blocking(move || {
                identity::enroll(
                    &cli.state_dir,
                    hub,
                    token.trim(),
                    identity::Policy::default(),
                    identity::SANDBOX,
                )
            })
            .await??;
            println!("Enrolled as {}", config.runner_id);
        }
        Action::Run => {
            let (config, key) = identity::load(&cli.state_dir)?;
            let stop = CancellationToken::new();
            tokio::spawn({
                let stop = stop.clone();
                async move {
                    interrupted().await;
                    stop.cancel();
                }
            });
            match agent::run(config, key, stop).await? {
                Exit::Stopped | Exit::Detached => {}
                Exit::Revoked => bail!("This runner was revoked; its workspaces were removed"),
                Exit::Replaced => bail!("Another process runs with this identity"),
            }
        }
        Action::RotateKey => {
            identity::load(&cli.state_dir)?;
            std::fs::write(cli.state_dir.join(identity::ROTATE_REQUEST), b"")?;
            println!("Key rotation requested");
        }
        Action::Check => {
            let (config, _) = identity::load(&cli.state_dir)?;
            let sandbox = Sandbox::new(config.runner_id.clone(), config.policy);
            sandbox.check_engine().await?;
            println!("{}", sandbox.isolation().await?);
        }
        Action::Cleanup => {
            let (config, _) = identity::load(&cli.state_dir)?;
            let sandbox = Sandbox::new(config.runner_id, config.policy);
            for workspace in sandbox.list().await? {
                sandbox
                    .destroy(&workspace.id)
                    .await
                    .map_err(|error| anyhow::anyhow!("{error}"))?;
                println!("Removed {}", workspace.id);
            }
        }
    }
    Ok(())
}

async fn interrupted() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = terminate.recv() => {},
                _ = tokio::signal::ctrl_c() => {},
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}
