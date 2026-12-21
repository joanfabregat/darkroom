use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::{Parser, Subcommand};
use darkroom::config::{AuthMode, Config};
use darkroom::schema::ErrorResponse;
use darkroom::state::AppState;
use darkroom::storage::Storage;
use darkroom::tools::Tools;
use tokio::sync::Semaphore;
use tracing::{error, info, warn};

/// Original in, web-ready outputs and trustworthy metadata out.
#[derive(Parser)]
#[command(name = "darkroom", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the HTTP service (the default). Configured by $DARKROOM_CONFIG and
    /// DARKROOM__* variables.
    Serve,
    /// Convert one local file: outputs go to a directory, the job response (JSON) to
    /// stdout.
    Process {
        /// The photo or video to convert.
        input: PathBuf,
        /// Output directory [default: <input stem>.darkroom next to the input].
        #[arg(short, long)]
        out: Option<PathBuf>,
        /// Profile name [default: web-photo or web-video, from the file].
        #[arg(short, long)]
        profile: Option<String>,
        /// Configuration file, for profiles and limits [default: $DARKROOM_CONFIG].
        #[arg(short, long)]
        config: Option<PathBuf>,
        /// Job id, used in logs and the response.
        #[arg(long, default_value = "cli")]
        job_id: String,
    },
    /// Check that vips, ffmpeg, ffprobe and exiftool are installed and capable.
    Doctor {
        /// Configuration file, for tool paths [default: $DARKROOM_CONFIG].
        #[arg(short, long)]
        config: Option<PathBuf>,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command.unwrap_or(Command::Serve) {
        Command::Serve => {
            init_json_logging();
            match serve().await {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    error!(error = %e, "darkroom stopped");
                    ExitCode::FAILURE
                }
            }
        }
        Command::Process {
            input,
            out,
            profile,
            config,
            job_id,
        } => {
            init_text_logging();
            process(input, out, profile, config, job_id).await
        }
        Command::Doctor { config } => {
            init_text_logging();
            doctor(config).await
        }
    }
}

/// The configuration file named on the command line, else $DARKROOM_CONFIG, else none.
fn config_text(path: Option<PathBuf>) -> Result<String, String> {
    match path.or_else(|| std::env::var_os("DARKROOM_CONFIG").map(PathBuf::from)) {
        Some(p) => std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display())),
        None => Ok(String::new()),
    }
}

async fn process(
    input: PathBuf,
    out: Option<PathBuf>,
    profile: Option<String>,
    config: Option<PathBuf>,
    job_id: String,
) -> ExitCode {
    let text = match config_text(config) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("darkroom: cannot read config {e}");
            return ExitCode::from(2);
        }
    };
    let out_dir = out.unwrap_or_else(|| darkroom::cli::default_out_dir(&input));
    let req = darkroom::cli::ProcessRequest {
        input: &input,
        out_dir: &out_dir,
        profile: profile.as_deref(),
        job_id: &job_id,
        config_text: &text,
    };
    let (json, code) = match darkroom::cli::process(&req, std::env::vars()).await {
        Ok(resp) => {
            eprintln!(
                "darkroom: {} outputs in {}",
                resp.outputs.len(),
                out_dir.display()
            );
            (serde_json::to_string_pretty(&resp), ExitCode::SUCCESS)
        }
        Err(err) => {
            eprintln!("darkroom: {}: {}", err.code.as_str(), err.message);
            (
                serde_json::to_string_pretty(&ErrorResponse::from_error(
                    &err,
                    Some(job_id.clone()),
                )),
                ExitCode::FAILURE,
            )
        }
    };
    let json = json.expect("responses serialise");
    let _ = writeln!(std::io::stdout(), "{json}");
    code
}

async fn doctor(config: Option<PathBuf>) -> ExitCode {
    let tools_config = match config_text(config).and_then(|t| {
        let mut table: toml::Table = toml::from_str(&t).map_err(|e| e.to_string())?;
        // Only the tools section matters here; storage is not needed.
        table.insert(
            "storage".into(),
            toml::toml! { backend = "filesystem" root = "/" }.into(),
        );
        let t = toml::to_string(&table).map_err(|e| e.to_string())?;
        Config::from_toml_and_env(&t, std::env::vars()).map_err(|e| e.to_string())
    }) {
        Ok(c) => c.tools,
        Err(e) => {
            eprintln!("darkroom: config: {e}");
            return ExitCode::from(2);
        }
    };
    let checks = darkroom::cli::doctor(&Tools::new(tools_config)).await;
    let mut ok = true;
    for c in &checks {
        ok &= c.ok;
        println!(
            "{} {:<16} {}",
            if c.ok { "ok  " } else { "FAIL" },
            c.name,
            c.detail
        );
    }
    if ok {
        ExitCode::SUCCESS
    } else {
        eprintln!(
            "darkroom: some tools are missing. Install libvips (with HEIF support), \
             ffmpeg (with libx264 and zimg) and exiftool."
        );
        ExitCode::FAILURE
    }
}

/// JSON logs on stdout for the service. Level from `RUST_LOG` (default `info`).
fn init_json_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .json()
        .flatten_event(true)
        .with_current_span(false)
        .with_env_filter(filter)
        .init();
}

/// Plain logs on stderr for the CLI, so stdout carries only JSON. Default `warn`.
fn init_text_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_target(false)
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
