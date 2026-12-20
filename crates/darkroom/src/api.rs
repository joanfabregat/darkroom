//! HTTP API: `GET /healthz` and `POST /v1/jobs`, authentication, error bodies.

use std::sync::Arc;

use axum::Router;

use crate::state::AppState;

pub fn router(_state: Arc<AppState>) -> Router {
    todo!("api task")
}
