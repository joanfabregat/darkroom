//! HTTP API: `GET /healthz` and `POST /v1/jobs`, authentication, error bodies
//! (contract v1 with amendments 1 to 4).
//!
//! `POST /v1/jobs` handles a request in this order:
//!
//! 1. authenticate (`auth.mode`); for `hmac` the headers are checked first, then the
//!    body is read and the signature verified. The body is never parsed before
//!    authentication succeeds;
//! 2. read the raw body, at most `server.max_body_bytes` and within
//!    `server.body_timeout_s`;
//! 3. require a JSON content type and deserialize [`JobRequest`] (unknown fields are
//!    rejected, `options` included);
//! 4. validate `job_id`, `profile` and the shape of `output.prefix` (allow-lists and
//!    traversal checks are left to [`crate::job::run`]);
//! 5. take a concurrency permit (`503 busy` when none is free) and run the job in its
//!    own task, which holds the permit until the job ends, even if the client goes away.
//!
//! Every error from this route uses the contract's error body. Unknown paths (`404`)
//! and wrong methods (`405`) keep axum's default empty responses: the contract has no
//! error code for them, and reusing `invalid_request` would break the rule that each
//! code maps to one status.

mod auth;
#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Instant;

use axum::Json;
use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures::future::BoxFuture;
use serde_json::{Map, Value};
use tokio::sync::OnceCell;
use tracing::{debug, error, info};

use crate::config::AuthMode;
use crate::error::{ErrorCode, JobError};
use crate::schema::{ErrorResponse, JobRequest, JobResponse};
use crate::state::AppState;

/// Runs one validated job. [`router`] uses [`crate::job::run`]; tests can pass a fake.
pub type JobRunner = Arc<
    dyn Fn(Arc<AppState>, JobRequest) -> BoxFuture<'static, Result<JobResponse, JobError>>
        + Send
        + Sync,
>;

/// The API with the real job pipeline.
pub fn router(state: Arc<AppState>) -> Router {
    let runner: JobRunner =
        Arc::new(|state, req| Box::pin(async move { crate::job::run(&state, req).await }));
    router_with_runner(state, runner)
}

/// The API with a custom job runner.
pub fn router_with_runner(state: Arc<AppState>, runner: JobRunner) -> Router {
    let api = ApiState {
        app: state,
        runner,
        health: Arc::new(OnceCell::new()),
    };
    Router::new()
        .route("/healthz", get(healthz))
        .route("/v1/jobs", post(create_job))
        .with_state(api)
}

#[derive(Clone)]
struct ApiState {
    app: Arc<AppState>,
    runner: JobRunner,
    /// `/healthz` body, computed once: tool versions need a process per tool.
    health: Arc<OnceCell<Value>>,
}

// ---------------------------------------------------------------- healthz

async fn healthz(State(api): State<ApiState>) -> Response {
    let body = api
        .health
        .get_or_init(|| async {
            let mut tools = Map::new();
            for (name, version) in api.app.tools.versions().await {
                tools.insert(name.to_string(), version.map_or(Value::Null, Value::String));
            }
            serde_json::json!({
                "status": "ok",
                "version": env!("CARGO_PKG_VERSION"),
                "tools": tools,
            })
        })
        .await
        .clone();
    debug!(path = "/healthz", status = 200, "request");
    Json(body).into_response()
}

// ---------------------------------------------------------------- jobs

/// What a job request ended with, for the response and the log line.
struct Outcome {
    job_id: Option<String>,
    profile: Option<String>,
    result: Result<JobResponse, JobError>,
}

impl Outcome {
    fn fail(job_id: Option<String>, profile: Option<String>, err: JobError) -> Self {
        Self {
            job_id,
            profile,
            result: Err(err),
        }
    }
}

async fn create_job(State(api): State<ApiState>, req: Request) -> Response {
    let started = Instant::now();
    let outcome = handle_job(&api, req).await;
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let job_id = outcome.job_id.as_deref();
    let profile = outcome.profile.as_deref();
    match outcome.result {
        Ok(resp) => {
            info!(job_id, profile, status = 200, elapsed_ms, "job finished");
            (StatusCode::OK, Json(resp)).into_response()
        }
        Err(err) => {
            let status = err.code.http_status();
            info!(
                job_id,
                profile,
                status,
                code = err.code.as_str(),
                message = %err.message,
                elapsed_ms,
                "job failed"
            );
            error_response(&err, outcome.job_id)
        }
    }
}

async fn handle_job(api: &ApiState, req: Request) -> Outcome {
    let state = &api.app;
    let (parts, body) = req.into_parts();
    let headers = &parts.headers;

    // 1. Authentication, before the body is parsed.
    let secret = match (state.config.auth.mode, state.auth_secret.as_deref()) {
        (AuthMode::None, _) => None,
        (_, Some(secret)) => Some(secret),
        (_, None) => {
            error!("auth mode needs a secret but none is configured");
            return Outcome::fail(
                None,
                None,
                JobError::internal("authentication is not configured"),
            );
        }
    };
    let hmac = match (state.config.auth.mode, secret) {
        (AuthMode::Bearer, Some(secret)) => {
            if let Err(e) = auth::check_bearer(headers, secret) {
                return Outcome::fail(None, None, e);
            }
            None
        }
        (AuthMode::Hmac, Some(secret)) => {
            match auth::hmac_headers(headers, state.config.auth.hmac_tolerance_s, now_unix()) {
                Ok(h) => Some((secret, h)),
                Err(e) => return Outcome::fail(None, None, e),
            }
        }
        _ => None,
    };

    // 2. Raw body, bounded.
    let limit = state.config.server.max_body_bytes;
    let body_timeout = std::time::Duration::from_secs(state.config.server.body_timeout_s);
    let bytes = match tokio::time::timeout(body_timeout, axum::body::to_bytes(body, limit)).await {
        Ok(Ok(b)) => b,
        Err(_) => {
            return Outcome::fail(
                None,
                None,
                JobError::invalid(format!(
                    "request body was not received within {} s",
                    body_timeout.as_secs()
                )),
            );
        }
        Ok(Err(_)) => {
            return Outcome::fail(
                None,
                None,
                JobError::invalid(format!(
                    "request body is larger than {limit} bytes or could not be read"
                )),
            );
        }
    };
    if let Some((secret, h)) = hmac {
        if let Err(e) = auth::verify_hmac(secret, &h, &bytes) {
            return Outcome::fail(None, None, e);
        }
    }

    // 3. Parse.
    if !is_json_content_type(headers) {
        return Outcome::fail(
            None,
            None,
            JobError::invalid("Content-Type must be application/json"),
        );
    }
    let req: JobRequest = match serde_json::from_slice(&bytes) {
        Ok(r) => r,
        Err(e) => {
            return Outcome::fail(
                job_id_from_raw(&bytes),
                None,
                JobError::invalid(format!("invalid job request: {e}")),
            );
        }
    };

    // 4. Validate what the API owns.
    let job_id = is_valid_job_id(&req.job_id).then(|| req.job_id.clone());
    let profile = Some(req.profile.clone());
    if job_id.is_none() {
        return Outcome::fail(
            None,
            profile,
            JobError::invalid("job_id must match ^[A-Za-z0-9_-]{1,128}$"),
        );
    }
    if !state.config.profiles.contains_key(&req.profile) {
        return Outcome::fail(
            job_id,
            profile,
            JobError::invalid(format!("unknown profile {:?}", req.profile)),
        );
    }
    if !req.output.prefix.ends_with('/') {
        return Outcome::fail(
            job_id,
            profile,
            JobError::invalid("output.prefix must end with '/'"),
        );
    }

    // 5. Run, holding a permit for the whole job.
    let Ok(permit) = state.jobs.clone().try_acquire_owned() else {
        return Outcome::fail(
            job_id,
            profile,
            JobError::new(ErrorCode::Busy, "concurrency limit reached"),
        );
    };
    let runner = api.runner.clone();
    let app = state.clone();
    let task = tokio::spawn(async move {
        let _permit = permit;
        runner(app, req).await
    });
    let result = match task.await {
        Ok(result) => result,
        Err(e) => {
            let detail = if e.is_panic() {
                panic_message(e.into_panic())
            } else {
                "job task was cancelled".to_string()
            };
            error!(job_id = job_id.as_deref(), panic = %detail, "job task failed");
            Err(JobError::internal("internal error"))
        }
    };
    Outcome {
        job_id,
        profile,
        result,
    }
}

fn error_response(err: &JobError, job_id: Option<String>) -> Response {
    let status =
        StatusCode::from_u16(err.code.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(ErrorResponse::from_error(err, job_id))).into_response()
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// `application/json`, with optional parameters such as `; charset=utf-8`.
fn is_json_content_type(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
}

/// `^[A-Za-z0-9_-]{1,128}$`.
fn is_valid_job_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The `job_id` of a body that failed to deserialize, when it is JSON with a valid one.
fn job_id_from_raw(bytes: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(bytes).ok()?;
    let id = value.get("job_id")?.as_str()?;
    is_valid_job_id(id).then(|| id.to_string())
}

fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "panic with a non-string payload".to_string()
    }
}
