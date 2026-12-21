//! One job from request to response: validate, download, sniff, extract, process,
//! upload, and clean up on failure.

use std::path::Path;
use std::time::{Duration, Instant};

use tokio::io::AsyncReadExt;
use tracing::{info, warn};

use crate::error::JobError;
use crate::keys::{validate_output_prefix, validate_source_key};
use crate::metadata::{self, Extracted};
use crate::photo::{self, PhotoResult};
use crate::pipeline::PipelineCtx;
use crate::profile::Profile;
use crate::schema::{
    JobKind, JobRequest, JobResponse, Metadata, Output, OutputRole, Placeholder, SCHEMA_VERSION,
    SourceInfo, Timings, Warning, sort_outputs,
};
use crate::scratch::Scratch;
use crate::sniff::{SNIFF_LEN, Sniffed, sniff};
use crate::state::AppState;
use crate::video::{self, VideoResult};

/// Run a job to completion. The caller has already authenticated the request and holds
/// a concurrency permit. Enforces `limits.job_timeout_s` itself, so it can delete
/// partial outputs before returning `timeout`.
pub async fn run(state: &AppState, req: JobRequest) -> Result<JobResponse, JobError> {
    let limit = Duration::from_secs(state.config.limits.job_timeout_s);
    let deadline = tokio::time::Instant::now() + limit;
    // Keys are recorded *before* each upload starts, so an upload cut short by the
    // timeout is still cleaned up.
    let mut written: Vec<String> = Vec::new();
    let result =
        match tokio::time::timeout(limit, run_inner(state, &req, deadline, &mut written)).await {
            Ok(r) => r,
            Err(_) => Err(JobError::timeout(format!(
                "job did not finish within {} s",
                limit.as_secs()
            ))),
        };
    if let Err(err) = &result {
        warn!(
            job_id = %req.job_id,
            profile = %req.profile,
            code = err.code.as_str(),
            message = %err.message,
            "job failed"
        );
        cleanup(state, &req.job_id, &written).await;
    }
    result
}

/// Best-effort deletion of the keys this request wrote (contract amendment 1).
async fn cleanup(state: &AppState, job_id: &str, keys: &[String]) {
    for key in keys {
        if let Err(e) = state.storage.delete(key).await {
            warn!(job_id, key, error = %e.message, "could not delete partial output");
        }
    }
}

async fn run_inner(
    state: &AppState,
    req: &JobRequest,
    deadline: tokio::time::Instant,
    written: &mut Vec<String>,
) -> Result<JobResponse, JobError> {
    let cfg = &state.config;
    let total = Instant::now();

    validate_source_key(&req.source.key, &cfg.paths)?;
    validate_output_prefix(&req.output.prefix, &cfg.paths)?;
    let profile = cfg
        .profiles
        .get(&req.profile)
        .ok_or_else(|| JobError::invalid(format!("unknown profile {:?}", req.profile)))?;

    let scratch = Scratch::create(&cfg.scratch_dir, &req.job_id)?;
    let work = scratch.path();
    let source_path = work.join("source");

    // Download.
    let t = Instant::now();
    let downloaded = state
        .storage
        .download(&req.source.key, &source_path, cfg.limits.max_input_bytes)
        .await?;
    let download_ms = ms(t);

    // Identify by content.
    let sniffed = sniff(&read_head(&source_path).await?)?;
    check_profile_supports(profile, &sniffed, &req.profile)?;

    let ctx = PipelineCtx {
        tools: &state.tools,
        limits: &cfg.limits,
        work_dir: work,
        deadline,
    };

    // Metadata and pixels in parallel: exiftool is cheap next to the encoders.
    let t = Instant::now();
    let meta_fut = metadata::extract(
        &state.tools,
        ctx.process_limits(),
        &source_path,
        sniffed.kind,
    );
    let processed = match sniffed.kind {
        JobKind::Photo => {
            let p = profile.photo.as_ref().expect("checked above");
            let (meta, photo) = tokio::join!(
                meta_fut,
                photo::process(&ctx, &source_path, &p.images, "", p.thumbhash)
            );
            Processed::Photo(meta?, photo?)
        }
        JobKind::Video => {
            let v = profile.video.as_ref().expect("checked above");
            let (meta, video) = tokio::join!(meta_fut, video::process(&ctx, &source_path, v));
            Processed::Video(meta?, Box::new(video?))
        }
    };
    let pipeline_ms = ms(t);

    // Upload every file.
    let t = Instant::now();
    let mut outputs = Vec::new();
    for file in processed.files() {
        let key = format!("{}{}", req.output.prefix, file.name);
        written.push(key.clone());
        let bytes = state.storage.upload(&key, file.path, file.mime).await?;
        outputs.push(Output {
            role: file.role,
            key,
            format: file.format.to_string(),
            mime: file.mime.to_string(),
            width: file.width,
            height: file.height,
            bytes,
            duration_s: file.duration_s,
            has_audio: file.has_audio,
        });
    }
    sort_outputs(&mut outputs);
    let upload_ms = ms(t);

    let decode_ms = processed.decode_ms().min(pipeline_ms);
    let timings = Timings {
        download: download_ms,
        decode: decode_ms,
        encode: pipeline_ms - decode_ms,
        upload: upload_ms,
        total: ms(total),
    };
    let (metadata, placeholder, warnings) = processed.into_metadata();

    info!(
        job_id = %req.job_id,
        profile = %req.profile,
        kind = ?sniffed.kind,
        format = sniffed.format,
        input_bytes = downloaded.bytes,
        output_bytes = outputs.iter().map(|o| o.bytes).sum::<u64>(),
        outputs = outputs.len(),
        download_ms = timings.download,
        decode_ms = timings.decode,
        encode_ms = timings.encode,
        upload_ms = timings.upload,
        total_ms = timings.total,
        warnings = warnings.len(),
        "job done"
    );

    Ok(JobResponse {
        schema_version: SCHEMA_VERSION,
        job_id: req.job_id.clone(),
        kind: sniffed.kind,
        profile: req.profile.clone(),
        source: SourceInfo {
            key: req.source.key.clone(),
            format: sniffed.format.to_string(),
            mime: sniffed.mime.to_string(),
            bytes: downloaded.bytes,
            sha256: downloaded.sha256,
        },
        metadata,
        placeholder,
        outputs,
        timings_ms: timings,
        warnings,
    })
    // `scratch` is dropped here (and on every early return), removing the directory.
}

fn check_profile_supports(
    profile: &Profile,
    sniffed: &Sniffed,
    name: &str,
) -> Result<(), JobError> {
    let ok = match sniffed.kind {
        JobKind::Photo => profile.photo.is_some(),
        JobKind::Video => profile.video.is_some(),
    };
    if ok {
        Ok(())
    } else {
        Err(JobError::unsupported(format!(
            "profile {name:?} has no settings for {} sources ({})",
            match sniffed.kind {
                JobKind::Photo => "photo",
                JobKind::Video => "video",
            },
            sniffed.format
        )))
    }
}

async fn read_head(path: &Path) -> Result<Vec<u8>, JobError> {
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|e| JobError::internal(format!("cannot open downloaded source: {e}")))?;
    let mut buf = Vec::with_capacity(SNIFF_LEN);
    (&mut file)
        .take(SNIFF_LEN as u64)
        .read_to_end(&mut buf)
        .await
        .map_err(|e| JobError::internal(format!("cannot read downloaded source: {e}")))?;
    Ok(buf)
}

fn ms(since: Instant) -> u64 {
    since.elapsed().as_millis().try_into().unwrap_or(u64::MAX)
}

enum Processed {
    Photo(Extracted, PhotoResult),
    Video(Extracted, Box<VideoResult>),
}

/// A file to upload.
struct LocalFile<'a> {
    path: &'a Path,
    name: &'a str,
    role: OutputRole,
    format: &'static str,
    mime: &'static str,
    width: u32,
    height: u32,
    duration_s: Option<f64>,
    has_audio: Option<bool>,
}

impl Processed {
    fn decode_ms(&self) -> u64 {
        match self {
            Processed::Photo(_, p) => p.decode_ms,
            Processed::Video(_, v) => v.decode_ms,
        }
    }

    fn files(&self) -> Vec<LocalFile<'_>> {
        match self {
            Processed::Photo(_, p) => image_files(p, OutputRole::Image),
            Processed::Video(_, v) => {
                let mut files = image_files(&v.poster, OutputRole::Poster);
                files.extend(v.videos.iter().map(|f| LocalFile {
                    path: &f.path,
                    name: &f.file_name,
                    role: f.role,
                    format: "mp4",
                    mime: "video/mp4",
                    width: f.width,
                    height: f.height,
                    duration_s: Some(f.duration_s),
                    has_audio: Some(f.has_audio),
                }));
                files
            }
        }
    }

    fn into_metadata(self) -> (Metadata, Placeholder, Vec<Warning>) {
        match self {
            Processed::Photo(meta, photo) => {
                let md = Metadata {
                    width: photo.width,
                    height: photo.height,
                    orientation_applied: photo.orientation_applied,
                    hdr: photo.hdr || meta.hdr_gain_map,
                    video: None,
                    ..metadata_fields(&meta)
                };
                (
                    md,
                    Placeholder {
                        thumbhash: photo.thumbhash,
                        focal_point: photo.focal_point,
                    },
                    meta.warnings,
                )
            }
            Processed::Video(meta, video) => {
                let video = *video;
                let md = Metadata {
                    width: video.width,
                    height: video.height,
                    orientation_applied: video.orientation_applied,
                    hdr: video.hdr,
                    video: Some(video.info),
                    ..metadata_fields(&meta)
                };
                let mut warnings = meta.warnings;
                warnings.extend(video.warnings);
                (
                    md,
                    Placeholder {
                        thumbhash: video.poster.thumbhash,
                        focal_point: video.poster.focal_point,
                    },
                    warnings,
                )
            }
        }
    }
}

fn metadata_fields(m: &Extracted) -> Metadata {
    Metadata {
        taken_at_local: m.taken_at_local.clone(),
        utc_offset: m.utc_offset.clone(),
        utc_offset_source: m.utc_offset_source,
        taken_at_utc: m.taken_at_utc.clone(),
        gps: m.gps.clone(),
        camera: m.camera.clone(),
        ..Metadata::default()
    }
}

fn image_files(p: &PhotoResult, role: OutputRole) -> Vec<LocalFile<'_>> {
    p.images
        .iter()
        .map(|i| LocalFile {
            path: &i.path,
            name: &i.file_name,
            role,
            format: i.format.name(),
            mime: i.format.mime(),
            width: i.width,
            height: i.height,
            duration_s: None,
            has_audio: None,
        })
        .collect()
}
