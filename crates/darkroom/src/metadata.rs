//! Metadata extraction with exiftool: date taken and UTC offset, GPS, camera.

use std::path::Path;

use crate::error::JobError;
use crate::schema::{Camera, Gps, JobKind, OffsetSource, Warning};
use crate::tools::{ProcessLimits, Tools};

/// What exiftool tells us. Dimensions, orientation, HDR and video facts come from the
/// photo and video pipelines instead.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Extracted {
    pub taken_at_local: Option<String>,
    pub utc_offset: Option<String>,
    pub utc_offset_source: Option<OffsetSource>,
    pub taken_at_utc: Option<String>,
    pub gps: Option<Gps>,
    pub camera: Option<Camera>,
    pub warnings: Vec<Warning>,
}

/// Run exiftool on `path` and normalise the result. Metadata problems are warnings,
/// not errors: only an exiftool that cannot run at all is an error.
pub async fn extract(
    _tools: &Tools,
    _limits: ProcessLimits,
    _path: &Path,
    _kind: JobKind,
) -> Result<Extracted, JobError> {
    todo!("metadata task")
}
