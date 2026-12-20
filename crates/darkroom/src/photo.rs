//! Photo pipeline with the `vips` command line: decode, rotate, colour-manage, resize,
//! encode, strip metadata, thumbhash. Also encodes video posters.

use std::path::{Path, PathBuf};

use crate::error::JobError;
use crate::pipeline::PipelineCtx;
use crate::profile::{ImageFormat, ImageSet};

/// One encoded file in the scratch directory.
#[derive(Debug, Clone)]
pub struct EncodedImage {
    pub path: PathBuf,
    /// Final file name, appended to the output prefix: `{name_prefix}w{width}.{ext}`.
    pub file_name: String,
    pub format: ImageFormat,
    /// Real pixel size of the file.
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone)]
pub struct PhotoResult {
    /// Source size after rotation.
    pub width: u32,
    pub height: u32,
    /// True when an EXIF orientation other than 1 was applied.
    pub orientation_applied: bool,
    /// True when the source carries an HDR gain map (the output is SDR regardless).
    pub hdr: bool,
    pub images: Vec<EncodedImage>,
    /// Base64 thumbhash, when asked for.
    pub thumbhash: Option<String>,
}

/// Process the still image at `input` into `set`. `name_prefix` is `""` for photos and
/// `"poster-"` for video posters.
pub async fn process(
    _ctx: &PipelineCtx<'_>,
    _input: &Path,
    _set: &ImageSet,
    _name_prefix: &str,
    _want_thumbhash: bool,
) -> Result<PhotoResult, JobError> {
    todo!("photo task")
}
