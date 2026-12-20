//! Per-job scratch directories, wiped when the job ends, even on failure or panic.

use std::path::Path;

use crate::error::JobError;

/// A job's private directory under `scratch_dir`. Dropping it removes the directory.
pub struct Scratch {}

impl Scratch {
    pub fn create(_parent: &Path, _job_id: &str) -> Result<Self, JobError> {
        todo!("storage task")
    }

    pub fn path(&self) -> &Path {
        todo!("storage task")
    }
}

/// Remove leftovers of earlier runs (e.g. after a crash). Called once at startup.
pub fn clean_stale(_parent: &Path) -> std::io::Result<()> {
    todo!("storage task")
}
