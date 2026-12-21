//! Video pipeline with ffprobe/ffmpeg: probe, HDR detection and tone mapping, H.264
//! renditions with faststart, poster frame (encoded by the photo pipeline), preview loop.
//!
//! ffprobe and ffmpeg run as separate programs through [`Tools::run`], never through a
//! shell. Every input is opened with `-protocol_whitelist file` and a demuxer allow-list
//! ([`plan::INPUT_FORMATS`]), so a crafted file cannot make ffmpeg open URLs or other
//! files. The command lines are built by pure functions in [`plan`] and [`filters`].
//!
//! Rotation: ffmpeg's autorotate (on by default) applies the display matrix before the
//! filter graph, so the encoded pixels are upright, and ffmpeg ≥ 7.0 does not carry the
//! matrix over to the output once it has applied it. Each output is probed afterwards
//! and rejected (`internal`) if it still carries a rotation, metadata tags outside a
//! small allow-list, or an index (`moov`) after the media data.
//!
//! [`Tools::run`]: crate::tools::Tools::run

pub mod filters;
pub mod mp4;
pub mod plan;
pub mod probe;

#[cfg(test)]
mod e2e_tests;

use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::error::JobError;
use crate::photo::PhotoResult;
use crate::pipeline::PipelineCtx;
use crate::profile::VideoProfile;
use crate::schema::{OutputRole, VideoInfo, Warning};
use crate::tools::{Tool, ToolError, arg_path};

use plan::{EncodeJob, PosterJob, Threads};
use probe::MediaInfo;

/// Previews above this size get a `preview_too_large` warning.
pub const PREVIEW_WARN_BYTES: u64 = 400 * 1024;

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
    /// File size in bytes.
    pub bytes: u64,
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
    /// Renditions, then the preview when enabled.
    pub videos: Vec<EncodedVideo>,
    /// Poster images (`poster-w{width}.{ext}`) and the thumbhash of the poster frame.
    pub poster: PhotoResult,
    /// Non-fatal problems (e.g. `preview_too_large`, `dolby_vision_unsupported`).
    pub warnings: Vec<Warning>,
    /// Milliseconds spent probing and checking the input before the first encode.
    /// Everything after counts as encoding.
    pub decode_ms: u64,
}

pub async fn process(
    ctx: &PipelineCtx<'_>,
    input: &Path,
    profile: &VideoProfile,
) -> Result<VideoResult, JobError> {
    let started = Instant::now();
    let tonemap = filters::tonemap_curve(&profile.tonemap).ok_or_else(|| {
        JobError::internal(format!(
            "profile tonemap {:?} is not one of {:?}",
            profile.tonemap,
            filters::TONEMAP_CURVES
        ))
    })?;
    let input = arg_path(input);
    let info = probe_input(ctx, &input).await?;
    let src = probe::analyse(&info, ctx.limits)?;
    let decode_ms = started.elapsed().as_millis() as u64;

    let out_dir = ctx.work_dir.join("video-out");
    tokio::fs::create_dir_all(&out_dir)
        .await
        .map_err(|e| JobError::internal(format!("cannot create the output directory: {e}")))?;
    let plan = plan::build(&src, &input, &out_dir, profile, Threads::detect(), tonemap);
    let mut warnings = src.warnings.clone();

    // Poster first: it is quick and fails fast on undecodable input.
    let frame = extract_poster(ctx, &plan.poster).await?;
    let poster = crate::photo::process(
        ctx,
        &frame,
        &profile.poster.images,
        "poster-",
        profile.thumbhash,
    )
    .await?;

    let mut videos = Vec::with_capacity(plan.renditions.len() + 1);
    for job in &plan.renditions {
        videos.push(encode(ctx, job).await?);
    }
    if let Some(job) = &plan.preview {
        let v = encode(ctx, job).await?;
        if v.bytes > PREVIEW_WARN_BYTES {
            warnings.push(Warning::new(
                "preview_too_large",
                format!(
                    "preview.mp4 is {} KB, above the {} KB target",
                    v.bytes / 1024,
                    PREVIEW_WARN_BYTES / 1024
                ),
            ));
        }
        videos.push(v);
    }

    Ok(VideoResult {
        width: src.display_width,
        height: src.display_height,
        hdr: src.hdr,
        orientation_applied: src.video.rotation_cw != 0,
        info: VideoInfo {
            duration_s: src.duration_s,
            fps: src
                .fps
                .map(|f| (f * 1000.0).round() / 1000.0)
                .unwrap_or(0.0),
            codec: src.video.codec.clone(),
            has_audio: src.audio.is_some(),
        },
        videos,
        poster,
        warnings,
        decode_ms,
    })
}

/// Probe the source. A format ffprobe does not recognise is `unsupported_format`; any
/// other failure is `decode_failed`.
pub(crate) async fn probe_input(
    ctx: &PipelineCtx<'_>,
    input: &Path,
) -> Result<MediaInfo, JobError> {
    let out = ctx
        .tools
        .run(
            Tool::Ffprobe,
            plan::probe_args(input, plan::INPUT_FORMATS),
            ctx.work_dir,
            ctx.process_limits(),
            &[],
        )
        .await
        .map_err(|e| match &e {
            ToolError::Failed { stderr, .. }
                if stderr.contains("Invalid data found when processing input") =>
            {
                JobError::unsupported("ffprobe does not recognise this video format")
            }
            _ => tool_error(e, "ffprobe", ctx.work_dir),
        })?;
    probe::parse(&out.stdout).map_err(JobError::decode)
}

/// Write the poster frame PNG; retry from the first frame if seeking produced nothing.
pub(crate) async fn extract_poster(
    ctx: &PipelineCtx<'_>,
    job: &PosterJob,
) -> Result<PathBuf, JobError> {
    let attempts = std::iter::once(&job.args).chain(job.fallback_args.as_ref());
    for args in attempts {
        let _ = tokio::fs::remove_file(&job.path).await;
        run_ffmpeg(ctx, args).await?;
        if tokio::fs::metadata(&job.path)
            .await
            .is_ok_and(|m| m.len() > 0)
        {
            return Ok(job.path.clone());
        }
    }
    Err(JobError::decode("ffmpeg could not extract a poster frame"))
}

/// Run one encode and check the result.
pub(crate) async fn encode(
    ctx: &PipelineCtx<'_>,
    job: &EncodeJob,
) -> Result<EncodedVideo, JobError> {
    run_ffmpeg(ctx, &job.args).await?;
    let out = ctx
        .tools
        .run(
            Tool::Ffprobe,
            plan::probe_args(&job.path, plan::OUTPUT_FORMATS),
            ctx.work_dir,
            ctx.process_limits(),
            &[],
        )
        .await
        .map_err(|e| JobError::internal(format!("cannot probe {}: {e}", job.file_name)))?;
    let info = probe::parse(&out.stdout).map_err(JobError::internal)?;
    let facts = verify_output(&info, job.with_audio)
        .map_err(|m| JobError::internal(format!("{}: {m}", job.file_name)))?;

    let path = job.path.clone();
    let layout = tokio::task::spawn_blocking(move || mp4::file_layout(&path))
        .await
        .map_err(|e| JobError::internal(e.to_string()))?
        .map_err(|e| JobError::internal(format!("cannot read {}: {e}", job.file_name)))?;
    if layout != mp4::Layout::MoovFirst {
        return Err(JobError::internal(format!(
            "{} is not faststart ({layout:?})",
            job.file_name
        )));
    }
    let bytes = tokio::fs::metadata(&job.path)
        .await
        .map_err(|e| JobError::internal(format!("cannot stat {}: {e}", job.file_name)))?
        .len();

    Ok(EncodedVideo {
        path: job.path.clone(),
        file_name: job.file_name.clone(),
        role: job.role,
        width: facts.width,
        height: facts.height,
        duration_s: facts.duration_s,
        has_audio: facts.has_audio,
        bytes,
    })
}

async fn run_ffmpeg(ctx: &PipelineCtx<'_>, args: &[std::ffi::OsString]) -> Result<(), JobError> {
    ctx.tools
        .run(Tool::Ffmpeg, args, ctx.work_dir, ctx.process_limits(), &[])
        .await
        .map(|_| ())
        .map_err(|e| tool_error(e, "ffmpeg", ctx.work_dir))
}

/// Map a tool failure: missing tool → `internal`, timeout → `timeout`, failure →
/// `decode_failed` with the last lines of stderr, scratch paths shortened.
fn tool_error(e: ToolError, tool: &str, work_dir: &Path) -> JobError {
    match e {
        ToolError::Failed { status, stderr, .. } => JobError::decode(format!(
            "{tool} failed ({status}): {}",
            short_stderr(&stderr, work_dir)
        )),
        other => other.into_job_error(),
    }
}

/// The last three non-empty lines, with the scratch directory replaced by `.`, at most
/// 300 characters.
pub fn short_stderr(stderr: &str, work_dir: &Path) -> String {
    let dir = work_dir.to_string_lossy();
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let tail = lines[lines.len().saturating_sub(3)..].join(" | ");
    let tail = if dir.is_empty() {
        tail
    } else {
        tail.replace(dir.as_ref(), ".")
    };
    if tail.is_empty() {
        return "no error output".into();
    }
    match tail.char_indices().nth(300) {
        Some((i, _)) => format!("{}…", &tail[..i]),
        None => tail,
    }
}

/// Facts about an encoded output.
#[derive(Debug, Clone, PartialEq)]
pub struct OutputFacts {
    pub width: u32,
    pub height: u32,
    pub duration_s: f64,
    pub has_audio: bool,
}

const ALLOWED_FORMAT_TAGS: &[&str] = &[
    "major_brand",
    "minor_version",
    "compatible_brands",
    "encoder",
];
const ALLOWED_STREAM_TAGS: &[&str] = &["language", "handler_name", "vendor_id", "encoder"];

/// Check an encoded file: one upright video stream, audio only when expected, and no
/// metadata beyond what the MP4 muxer always writes.
pub fn verify_output(info: &MediaInfo, expect_audio: bool) -> Result<OutputFacts, String> {
    let v = info.video.as_ref().ok_or("no video stream in the output")?;
    if v.rotation_cw != 0 {
        return Err(format!(
            "output still carries a {}° rotation",
            v.rotation_cw
        ));
    }
    let has_audio = info.audio_streams > 0;
    if has_audio != expect_audio {
        return Err(format!(
            "expected audio: {expect_audio}, found {} audio stream(s)",
            info.audio_streams
        ));
    }
    if let Some(k) = info
        .format_tag_keys
        .iter()
        .find(|k| !ALLOWED_FORMAT_TAGS.contains(&k.as_str()))
    {
        return Err(format!("metadata tag {k:?} leaked into the output"));
    }
    if let Some((i, k)) = info
        .stream_tag_keys
        .iter()
        .find(|(_, k)| !ALLOWED_STREAM_TAGS.contains(&k.as_str()))
    {
        return Err(format!("stream {i} tag {k:?} leaked into the output"));
    }
    let (width, height) = probe::display_size(v);
    Ok(OutputFacts {
        width,
        height,
        duration_s: info.duration_s.unwrap_or(0.0),
        has_audio,
    })
}

#[cfg(test)]
mod tests {
    use super::probe::{fixtures, parse};
    use super::*;

    const OUTPUT_OK: &str = r#"{
      "streams": [
        { "index": 0, "codec_name": "h264", "codec_type": "video", "width": 1080,
          "height": 1920, "sample_aspect_ratio": "1:1", "avg_frame_rate": "60/1",
          "color_transfer": "bt709",
          "tags": { "language": "und", "handler_name": "VideoHandler",
                    "vendor_id": "[0][0][0][0]", "encoder": "Lavc libx264" } },
        { "index": 1, "codec_name": "aac", "codec_type": "audio", "sample_rate": "44100",
          "tags": { "language": "und", "handler_name": "SoundHandler" } }
      ],
      "format": { "format_name": "mov,mp4,m4a,3gp,3g2,mj2", "duration": "12.016000",
                  "tags": { "major_brand": "isom", "minor_version": "512",
                            "compatible_brands": "isomiso2avc1mp41" } }
    }"#;

    #[test]
    fn output_checks() {
        let info = parse(OUTPUT_OK.as_bytes()).unwrap();
        let f = verify_output(&info, true).unwrap();
        assert_eq!(
            f,
            OutputFacts {
                width: 1080,
                height: 1920,
                duration_s: 12.016,
                has_audio: true
            }
        );
        assert!(verify_output(&info, false).is_err());

        // A source-like file fails: rotation, then the QuickTime tags.
        let src = parse(fixtures::IPHONE_HLG_4K60_PORTRAIT.as_bytes()).unwrap();
        assert!(verify_output(&src, true).unwrap_err().contains("rotation"));
        let mut src = src;
        src.video.as_mut().unwrap().rotation_cw = 0;
        let e = verify_output(&src, true).unwrap_err();
        assert!(
            e.contains("creation_time") || e.contains("com.apple"),
            "{e}"
        );

        let mut leaky = info.clone();
        leaky.stream_tag_keys.push((0, "location".into()));
        assert!(
            verify_output(&leaky, true)
                .unwrap_err()
                .contains("location")
        );
    }

    #[test]
    fn stderr_is_shortened() {
        let wd = Path::new("/scratch/job-1");
        let err = "line one\n\n[mov] moov atom not found\n/scratch/job-1/source: \
                   Invalid data found when processing input\nlast\n";
        let s = short_stderr(err, wd);
        assert_eq!(
            s,
            "[mov] moov atom not found | ./source: Invalid data found when processing input | last"
        );
        assert_eq!(short_stderr("", wd), "no error output");
        let long = "x".repeat(1000);
        assert_eq!(short_stderr(&long, wd).chars().count(), 301);
    }

    #[test]
    fn tool_errors_map_to_job_errors() {
        use crate::error::ErrorCode;
        let wd = Path::new("/w");
        let failed = ToolError::Failed {
            tool: "ffmpeg",
            status: "exit 1".into(),
            stderr: "/w/source: boom".into(),
        };
        let e = tool_error(failed, "ffmpeg", wd);
        assert_eq!(e.code, ErrorCode::DecodeFailed);
        assert_eq!(e.message, "ffmpeg failed (exit 1): ./source: boom");
        let e = tool_error(ToolError::Timeout { tool: "ffmpeg" }, "ffmpeg", wd);
        assert_eq!(e.code, ErrorCode::Timeout);
        let e = tool_error(
            ToolError::Spawn {
                tool: "ffmpeg",
                source: std::io::Error::from(std::io::ErrorKind::NotFound),
            },
            "ffmpeg",
            wd,
        );
        assert_eq!(e.code, ErrorCode::Internal);
    }
}
