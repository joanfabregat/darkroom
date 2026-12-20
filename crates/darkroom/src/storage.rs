//! Object storage: S3-compatible services and the local filesystem, through `object_store`.

use std::path::Path;

use crate::config::StorageConfig;
use crate::error::JobError;

/// Result of a download.
#[derive(Debug, Clone)]
pub struct Downloaded {
    pub bytes: u64,
    /// Lowercase hex SHA-256 of the downloaded bytes.
    pub sha256: String,
}

pub struct Storage {}

impl Storage {
    /// Build the storage client. Credentials come from the environment, never the request.
    pub fn from_config(_config: &StorageConfig) -> Result<Self, String> {
        todo!("storage task")
    }

    /// Stream `key` to `dest`. `source_not_found` if missing, `too_large` if over
    /// `max_bytes` (checked from the size first, then while streaming), `storage_error`
    /// for anything else.
    pub async fn download(
        &self,
        _key: &str,
        _dest: &Path,
        _max_bytes: u64,
    ) -> Result<Downloaded, JobError> {
        todo!("storage task")
    }

    /// Upload `src` to `key` with `content_type`. Returns the byte count.
    pub async fn upload(
        &self,
        _key: &str,
        _src: &Path,
        _content_type: &str,
    ) -> Result<u64, JobError> {
        todo!("storage task")
    }

    /// Delete `key`. Deleting a missing key is not an error.
    pub async fn delete(&self, _key: &str) -> Result<(), JobError> {
        todo!("storage task")
    }
}
