use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use darkroom::config::{AuthMode, Config};
use darkroom::state::AppState;
use darkroom::storage::Storage;
use darkroom::tools::Tools;
use tokio::sync::Semaphore;
use tracing::{error, info, warn};

#[tokio::main]
async fn main() -> ExitCode {
    init_logging();
    match serve().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            error!(error = %e, "darkroom stopped");
            ExitCode::FAILURE
        }
    }
}

/// JSON logs on stdout. Level from `RUST_LOG` (default `info`).
fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .json()
        .flatten_event(true)
        .with_current_span(false)
        .with_env_filter(filter)
        .init();
}

async fn serve() -> Result<(), String> {
    let config = Config::load().map_err(|e| e.to_string())?;
    let storage = Storage::from_config(&config.storage)?;
    let auth_secret = match config.auth.mode {
        AuthMode::None => None,
        _ => std::env::var(&config.auth.secret_env)
            .ok()
            .map(String::into_bytes),
    };
    std::fs::create_dir_all(&config.scratch_dir)
        .map_err(|e| format!("cannot create scratch dir: {e}"))?;
    if let Err(e) = darkroom::scratch::clean_stale(&config.scratch_dir) {
        warn!(error = %e, "could not clean stale scratch directories");
    }

    let listen = config.server.listen;
    let grace = Duration::from_secs(config.server.shutdown_grace_s);
    let max_jobs = config.server.max_concurrent_jobs;
    let state = Arc::new(AppState {
        tools: Tools::new(config.tools.clone()),
        storage,
        jobs: Arc::new(Semaphore::new(max_jobs)),
        auth_secret,
        config,
    });
    for (tool, version) in state.tools.versions().await {
        match version {
            Some(v) => info!(tool, version = %v, "tool found"),
            None => warn!(tool, "tool not found"),
        }
    }

    let app = darkroom::api::router(state.clone());
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .map_err(|e| format!("cannot listen on {listen}: {e}"))?;
    info!(%listen, auth = ?state.config.auth.mode, max_jobs, "darkroom listening");

    let server = axum::serve(listener, app).with_graceful_shutdown(shutdown_signal());
    let server = tokio::spawn(async move { server.await });

    // `with_graceful_shutdown` stops accepting connections on a signal and waits for
    // in-flight requests (running jobs). Bound that wait by the grace period.
    let mut server = server;
    tokio::select! {
        res = &mut server => {
            return res.map_err(|e| e.to_string())?.map_err(|e| e.to_string());
        }
        _ = async { shutdown_signal().await; tokio::time::sleep(grace).await } => {
            warn!(grace_s = grace.as_secs(), "grace period over; stopping with jobs still running");
        }
    }
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = term => {},
    }
    info!("shutdown requested; finishing running jobs");
}
