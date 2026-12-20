//! Shared server state.

use std::sync::Arc;

use tokio::sync::Semaphore;

use crate::config::Config;
use crate::storage::Storage;
use crate::tools::Tools;

pub struct AppState {
    pub config: Config,
    pub tools: Tools,
    pub storage: Storage,
    /// One permit per job allowed to run at once (`server.max_concurrent_jobs`).
    pub jobs: Arc<Semaphore>,
    /// Auth secret read from the environment at startup (bearer token or HMAC key).
    pub auth_secret: Option<Vec<u8>>,
}
