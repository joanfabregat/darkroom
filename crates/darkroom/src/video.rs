//! Video pipeline with ffprobe/ffmpeg: probe, HDR detection and tone mapping, H.264
//! renditions with faststart, poster frame (encoded by the photo pipeline), preview loop.

use std::path::{Path, PathBuf};

use crate::error::JobError;
use crate::photo::PhotoResult;
use crate::pipeline::PipelineCtx;
use crate::profile::VideoProfile;
use crate::schema::{OutputRole, VideoInfo};

/// One encoded MP4 in the scratch directory.
#[derive(Debug, Clone)]
pub struct EncodedVideo {
    pub path: PathBuf,
    /// `video-{label}.mp4` or `preview.mp4`.
    pub file_name: String,
    /// `OutputRole::Video` or `OutputRole::Preview`.
    pub role: OutputRole,
    pub width: u32,
    pub height: u32,
    pub duration_s: f64,
    pub has_audio: bool,
}

#[derive(Debug, Clone)]
pub struct VideoResult {
    /// Display size of the source after rotation.
    pub width: u32,
    pub height: u32,
    pub hdr: bool,
    /// True when rotation metadata other than 0 was applied.
    pub orientation_applied: bool,
    pub info: VideoInfo,
    pub videos: Vec<EncodedVideo>,
    /// Poster images (`poster-w{width}.{ext}`) and the thumbhash of the poster frame.
    pub poster: PhotoResult,
}

pub async fn process(
    _ctx: &PipelineCtx<'_>,
    _input: &Path,
    _profile: &VideoProfile,
) -> Result<VideoResult, JobError> {
    todo!("video task")
}
