//! One job from request to response: validate, download, sniff, extract, process,
//! upload, and clean up on failure.

use crate::error::JobError;
use crate::schema::{JobRequest, JobResponse};
use crate::state::AppState;

/// Run a job to completion. The caller has already authenticated the request and holds
/// a concurrency permit. Enforces `limits.job_timeout_s` itself, so it can delete
/// partial outputs before returning `timeout`.
pub async fn run(_state: &AppState, _req: JobRequest) -> Result<JobResponse, JobError> {
    todo!("integration")
}
