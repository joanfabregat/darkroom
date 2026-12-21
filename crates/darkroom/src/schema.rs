//! Request and response bodies of `POST /v1/jobs` (contract v1 with amendments 1 to 4).
//!
//! Field names and nullability here are the contract the callers build against:
//! change them only after agreeing the change on the tracking issue.

use serde::{Deserialize, Serialize};

pub const SCHEMA_VERSION: u32 = 1;

// ---------------------------------------------------------------- request

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobRequest {
    pub job_id: String,
    pub source: SourceRef,
    pub output: OutputRef,
    pub profile: String,
    #[serde(default)]
    pub options: Option<JobOptions>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRef {
    pub key: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputRef {
    pub prefix: String,
}

/// v1 knows no options (amendment 2 removed `raw_strategy`): any field is rejected.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobOptions {}

// ---------------------------------------------------------------- response

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    Photo,
    Video,
}

#[derive(Debug, Clone, Serialize)]
pub struct JobResponse {
    pub schema_version: u32,
    pub job_id: String,
    pub kind: JobKind,
    pub profile: String,
    pub source: SourceInfo,
    pub metadata: Metadata,
    pub placeholder: Placeholder,
    pub outputs: Vec<Output>,
    pub timings_ms: Timings,
    pub warnings: Vec<Warning>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SourceInfo {
    pub key: String,
    /// Short format name, e.g. `heic`, `jpeg`, `mov`.
    pub format: String,
    pub mime: String,
    pub bytes: u64,
    /// Lowercase hex SHA-256 of the original bytes.
    pub sha256: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Metadata {
    /// Size of the source after rotation.
    pub width: u32,
    pub height: u32,
    /// `YYYY-MM-DDTHH:MM:SS`, wall-clock time as recorded, no zone.
    pub taken_at_local: Option<String>,
    /// `+HH:MM` / `-HH:MM`.
    pub utc_offset: Option<String>,
    pub utc_offset_source: Option<OffsetSource>,
    /// RFC 3339 UTC (`...Z`), only when the offset is known.
    pub taken_at_utc: Option<String>,
    pub gps: Option<Gps>,
    pub camera: Option<Camera>,
    pub orientation_applied: bool,
    pub hdr: bool,
    pub video: Option<VideoInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OffsetSource {
    Exif,
    Quicktime,
    Gps,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Gps {
    pub lat: f64,
    pub lon: f64,
    pub alt_m: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Camera {
    pub make: Option<String>,
    pub model: Option<String>,
    pub lens: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VideoInfo {
    pub duration_s: f64,
    pub fps: f64,
    /// Source video codec as ffprobe names it, e.g. `hevc`, `h264`.
    pub codec: String,
    pub has_audio: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Placeholder {
    /// Base64 (standard alphabet, padded) thumbhash, or null when the profile disables it.
    pub thumbhash: Option<String>,
    /// Where the subject is, for crops that differ from the original aspect ratio
    /// (amendment 4). Of the photo, or of the poster for a video.
    pub focal_point: FocalPoint,
}

/// A point of the output image (after rotation), as fractions of its width and height
/// from the top-left corner.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct FocalPoint {
    pub x: f64,
    pub y: f64,
    pub source: FocalSource,
}

impl FocalPoint {
    /// The image centre: the fallback when no analysis gives a point.
    pub const CENTER: Self = Self {
        x: 0.5,
        y: 0.5,
        source: FocalSource::Center,
    };

    /// The point at pixel (`px`, `py`) of a `width`×`height` image, rounded to three
    /// decimals and kept inside the image. `None` for an empty image.
    pub fn from_pixels(px: u32, py: u32, width: u32, height: u32) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        let frac = |p: u32, size: u32| {
            let f = (f64::from(p.min(size)) / f64::from(size)).clamp(0.0, 1.0);
            (f * 1000.0).round() / 1000.0
        };
        Some(Self {
            x: frac(px, width),
            y: frac(py, height),
            source: FocalSource::Attention,
        })
    }
}

impl Default for FocalPoint {
    fn default() -> Self {
        Self::CENTER
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FocalSource {
    /// libvips' attention analysis (edges, skin tones, saturated colours).
    Attention,
    /// No analysis result: the image centre.
    Center,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputRole {
    // Declaration order is the sort order of `outputs`.
    Image,
    Poster,
    Preview,
    Video,
}

#[derive(Debug, Clone, Serialize)]
pub struct Output {
    pub role: OutputRole,
    pub key: String,
    pub format: String,
    pub mime: String,
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
    /// Only on `video` (and `preview`) outputs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_s: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_audio: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Timings {
    pub download: u64,
    pub decode: u64,
    pub encode: u64,
    pub upload: u64,
    pub total: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Warning {
    pub code: String,
    pub message: String,
}

impl Warning {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

// ---------------------------------------------------------------- error body

#[derive(Debug, Clone, Serialize)]
pub struct ErrorResponse {
    pub schema_version: u32,
    pub error: ErrorDetail,
}

#[derive(Debug, Clone, Serialize)]
pub struct ErrorDetail {
    pub code: crate::error::ErrorCode,
    pub message: String,
    pub job_id: Option<String>,
    pub retryable: bool,
}

impl ErrorResponse {
    pub fn from_error(err: &crate::error::JobError, job_id: Option<String>) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            error: ErrorDetail {
                code: err.code,
                message: err.message.clone(),
                job_id,
                retryable: err.code.retryable(),
            },
        }
    }
}

/// Sort outputs by role, then width, then format, as the contract requires.
pub fn sort_outputs(outputs: &mut [Output]) {
    outputs.sort_by(|a, b| {
        a.role
            .cmp(&b.role)
            .then(a.width.cmp(&b.width))
            .then(a.format.cmp(&b.format))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focal_point_from_pixels() {
        let p = FocalPoint::from_pixels(300, 103, 400, 300).unwrap();
        assert_eq!((p.x, p.y, p.source), (0.75, 0.343, FocalSource::Attention));
        // Kept inside the image.
        let p = FocalPoint::from_pixels(500, 0, 400, 300).unwrap();
        assert_eq!((p.x, p.y), (1.0, 0.0));
        assert_eq!(FocalPoint::from_pixels(1, 1, 0, 300), None);
    }

    #[test]
    fn focal_point_json() {
        let json = serde_json::to_value(Placeholder::default()).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "thumbhash": null,
                "focal_point": { "x": 0.5, "y": 0.5, "source": "center" }
            })
        );
    }
}
