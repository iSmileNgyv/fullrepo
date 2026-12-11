use fullrepo_server::{config::Config, AppState};
use std::{net::SocketAddr, time::Duration};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    let config = Config::load()?;
    let port = config.server.port;
    let timeout = Duration::from_millis(config.fullrepo.shutdown_timeout_ms);
    let state = AppState::connect(config).await?;
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port)).await?;
    tracing::info!(address = %listener.local_addr()?, "FullRepo listening");
    let stop = tokio_util::sync::CancellationToken::new();
    let collector = tokio::spawn(fullrepo_server::gc::run(state.clone(), stop.clone()));
    let sender = tokio::spawn(fullrepo_server::webhooks::run(state.clone(), stop.clone()));
    let indexer = tokio::spawn(fullrepo_server::search::run(state.clone(), stop.clone()));
    let grapher = tokio::spawn(fullrepo_server::graph::run(state.clone(), stop.clone()));
    let scheduler = tokio::spawn(fullrepo_server::automations::run(
        state.clone(),
        stop.clone(),
    ));
    let supervisor = tokio::spawn(fullrepo_server::runners::run(state.clone(), stop.clone()));
    let result = axum::serve(
        listener,
        state
            .router()?
            .into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown({
        let stop = stop.clone();
        let state = state.clone();
        async move {
            shutdown().await;
            tracing::info!("shutting down");
            // Stop background work first; running builds notice the cancellation between files.
            stop.cancel();
            fullrepo_server::graph::cancel_builds(&state);
            exit_after(timeout);
        }
    })
    .await;
    stop.cancel();
    collector.await??;
    sender.await??;
    indexer.await??;
    grapher.await??;
    fullrepo_server::graph::drain_builds(&state).await;
    scheduler.await??;
    supervisor.await??;
    result?;
    state.pool.close().await;
    Ok(())
}

async fn shutdown() {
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

/// Exits the process after `timeout` even when a task does not stop. A plain thread, so that
/// tasks hogging the async workers cannot delay it.
fn exit_after(timeout: Duration) {
    std::thread::spawn(move || {
        std::thread::sleep(timeout);
        tracing::error!(
            timeout_ms = timeout.as_millis() as u64,
            "shutdown timed out; exiting"
        );
        std::process::exit(1);
    });
}
