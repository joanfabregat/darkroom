//! Validation of caller-supplied object keys and prefixes.

use crate::config::PathsConfig;
use crate::error::JobError;

/// Check `source.key`: a plain relative key inside one of `paths.source_prefixes`.
pub fn validate_source_key(_key: &str, _paths: &PathsConfig) -> Result<(), JobError> {
    todo!("storage task")
}

/// Check `output.prefix`: ends in `/`, plain relative, inside one of `paths.output_prefixes`.
pub fn validate_output_prefix(_prefix: &str, _paths: &PathsConfig) -> Result<(), JobError> {
    todo!("storage task")
}
