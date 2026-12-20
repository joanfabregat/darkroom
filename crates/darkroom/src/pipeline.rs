//! Context shared by the photo and video pipelines.

use std::path::Path;
use std::time::Duration;

use tokio::time::Instant;

use crate::config::LimitsConfig;
use crate::tools::{ProcessLimits, Tools};

pub struct PipelineCtx<'a> {
    pub tools: &'a Tools,
    pub limits: &'a LimitsConfig,
    /// The job's scratch directory. Pipelines write every file here and nowhere else.
    pub work_dir: &'a Path,
    /// When the whole job must be done.
    pub deadline: Instant,
}

impl PipelineCtx<'_> {
    /// Limits for one external process: the time left until the deadline, plus the
    /// configured memory and CPU limits.
    pub fn process_limits(&self) -> ProcessLimits {
        let left = self
            .deadline
            .saturating_duration_since(Instant::now())
            .max(Duration::from_millis(1));
        ProcessLimits::from_config(self.limits, left)
    }
}
