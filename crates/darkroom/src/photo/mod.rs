//! Photo pipeline with the libvips command line (`vips`, `vipsheader`, libvips 8.16):
//! inspect, decode and rotate once, colour-manage, resize, encode, strip metadata,
//! thumbhash. Also encodes video posters.
//!
//! Every step is a separate process run through [`Tools::run`](crate::tools::Tools::run)
//! (no shell, resource limits), and every file lives in the job's scratch directory
//! under a name chosen here.
//!
//! Steps:
//! 1. `vipsheader -a INPUT`: size, loader, orientation, ICC. Only allow-listed loaders
//!    are accepted, and the megapixel limit is checked before any pixel is decoded.
//! 2. `vips autorot INPUT {tag}-decoded.v`: the only full decode of the untrusted input
//!    (HEIF primary image, first frame of GIF/WebP, first TIFF page; gain maps ignored,
//!    so output is SDR). The `.v` file is libvips' native, memory-mappable format.
//! 3. For each width and colour target: `vips thumbnail` from the `.v` (lanczos3, never
//!    enlarged, `--export-profile srgb` for the sRGB target), then 16-bit → 8-bit if
//!    needed, then one `vips copy`/`vips flatten` per output format with saver options
//!    (`keep=icc` strips EXIF, XMP, IPTC, GPS and orientation). Two units at a time.
//! 4. Thumbhash: ≤100×100 sRGB RGBA thumbnail, `rawsave`, then the `thumbhash` crate.
//!    Focal point: ≤400×400 sRGB thumbnail, then `vips smartcrop --interesting
//!    attention`, which prints the centre of attention; the image centre if it gives
//!    none.
//! 5. One `vipsheader` over all outputs for their real sizes.
//!
//! Colour: JPEG is converted to sRGB and carries libvips' built-in sRGB profile
//! (embedded so browsers that only colour-manage tagged images, e.g. Firefox by
//! default, show it right on wide-gamut screens). AVIF and WebP keep the source's own
//! RGB profile and pixel values (Display P3 for iPhones) when it has one, and are
//! converted to sRGB otherwise (no profile, CMYK, grey, Lab, ...).

mod args;
mod header;
mod placeholder;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Instant;

use futures::stream::{self, StreamExt, TryStreamExt};

use crate::error::JobError;
use crate::pipeline::PipelineCtx;
use crate::profile::{ImageFormat, ImageQuality, ImageSet, effective_widths};
use crate::schema::FocalPoint;
use crate::tools::{Tool, ToolError, ToolOutput, arg_path};

pub use header::{Summary, VipsHeader, parse_all as parse_vipsheader_all};
pub use placeholder::{THUMBHASH_MAX_SIDE, thumbhash_from_rgba};

use args::ColourTarget;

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
    /// True when an EXIF orientation other than 1 was applied. HEIF rotation (`irot`)
    /// is applied by libheif itself and not reported here.
    pub orientation_applied: bool,
    /// True when the source carries an HDR gain map (the output is SDR regardless).
    /// Always false here: the job layer ORs in exiftool's gain-map detection.
    pub hdr: bool,
    /// Sorted by width, then format.
    pub images: Vec<EncodedImage>,
    /// Base64 thumbhash, when asked for.
    pub thumbhash: Option<String>,
    /// Where the subject is, as fractions of the rotated image.
    pub focal_point: FocalPoint,
    /// Milliseconds spent inspecting and decoding the input (`vipsheader` and
    /// `autorot` to the `.v` file). The rest of the pipeline counts as encoding.
    pub decode_ms: u64,
}

/// Images processed at the same time (each `vips` process also uses
/// [`VIPS_CONCURRENCY`] threads). Sized for 2 vCPU.
const PARALLEL_UNITS: usize = 2;
/// libvips worker threads per process.
const VIPS_CONCURRENCY: &str = "2";
/// Longest side of the thumbnail the focal point is computed on: plenty for
/// libvips' attention analysis, which downsamples further anyway.
const FOCAL_MAX_SIDE: u32 = 400;

/// Which part of the pipeline a tool ran in, for error mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Reading the untrusted input: failures are `decode_failed` (or
    /// `unsupported_format` when libvips does not know the format).
    Decode,
    /// Resizing and colour conversion of the decoded image: still driven by the input
    /// (e.g. its ICC profile), so `decode_failed`.
    Resize,
    /// Encoding and reading back our own outputs: `internal`.
    Encode,
}

/// Map a tool failure to a job error with a short message that names no host path
/// outside the scratch directory (scratch paths are shortened to bare file names).
fn map_tool_error(err: ToolError, stage: Stage, what: &str, work_dir: &Path) -> JobError {
    let detail = match &err {
        ToolError::Failed { stderr, status, .. } => {
            let s = if stderr.is_empty() { status } else { stderr };
            clean_message(s, work_dir)
        }
        _ => String::new(),
    };
    match err {
        ToolError::Failed { .. } => {
            let msg = format!("{what}: {detail}");
            match stage {
                Stage::Decode if detail.contains("not a known file format") => {
                    JobError::unsupported(format!("unsupported image format: {detail}"))
                }
                Stage::Decode | Stage::Resize => JobError::decode(msg),
                Stage::Encode => JobError::internal(msg),
            }
        }
        other => other.into_job_error(),
    }
}

/// Shorten scratch paths, collapse whitespace and cap the length.
fn clean_message(text: &str, work_dir: &Path) -> String {
    let mut s = text.to_string();
    if let Some(dir) = work_dir.to_str().filter(|d| !d.is_empty()) {
        s = s.replace(&format!("{dir}/"), "").replace(dir, "");
    }
    let s: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() > 300 {
        let cut: String = s.chars().take(300).collect();
        format!("{cut}…")
    } else {
        s
    }
}

/// Shared state of one `process` call.
struct Job<'a> {
    ctx: &'a PipelineCtx<'a>,
    /// Environment for processes that only read our own files.
    env: [(&'a str, &'a str); 2],
    decoded: PathBuf,
    tag: String,
    name_prefix: &'a str,
    quality: &'a ImageQuality,
}

impl Job<'_> {
    fn scratch(&self, name: &str) -> PathBuf {
        self.ctx.work_dir.join(format!("{}-{name}", self.tag))
    }

    async fn run(
        &self,
        tool: Tool,
        args: Vec<OsString>,
        stage: Stage,
        what: &str,
    ) -> Result<ToolOutput, JobError> {
        run_tool(self.ctx, tool, args, &self.env, stage, what).await
    }

    async fn summary(&self, path: &Path, stage: Stage) -> Result<Summary, JobError> {
        let out = self
            .run(
                Tool::Vipsheader,
                args::header_summary_args(&[path.to_path_buf()]),
                stage,
                "cannot read an intermediate image",
            )
            .await?;
        header::parse_summaries(&String::from_utf8_lossy(&out.stdout))
            .into_iter()
            .next()
            .map(|(_, s)| s)
            .ok_or_else(|| JobError::internal("unexpected vipsheader output"))
    }
}

async fn run_tool(
    ctx: &PipelineCtx<'_>,
    tool: Tool,
    args: Vec<OsString>,
    env: &[(&str, &str)],
    stage: Stage,
    what: &str,
) -> Result<ToolOutput, JobError> {
    ctx.tools
        .run(tool, args, ctx.work_dir, ctx.process_limits(), env)
        .await
        .map_err(|e| map_tool_error(e, stage, what, ctx.work_dir))
}

/// One independent piece of work after decoding.
enum Unit {
    /// One width in one colour space, encoded to each of `formats`.
    Resize {
        width: u32,
        target: ColourTarget,
        formats: Vec<ImageFormat>,
    },
    Thumbhash,
    FocalPoint,
}

enum UnitOut {
    Images(Vec<EncodedImage>),
    Thumbhash(String),
    FocalPoint(FocalPoint),
}

/// Process the still image at `input` into `set`. `name_prefix` is `""` for photos and
/// `"poster-"` for video posters.
pub async fn process(
    ctx: &PipelineCtx<'_>,
    input: &Path,
    set: &ImageSet,
    name_prefix: &str,
    want_thumbhash: bool,
) -> Result<PhotoResult, JobError> {
    let started = Instant::now();
    args::check_name_prefix(name_prefix)?;
    let input = arg_path(input);
    args::vips_path(&input)?;
    let tmpdir = args::vips_path(ctx.work_dir)?;
    // Processes that read the untrusted input may only use fuzzed loaders. Temporary
    // files (large random-access decodes) go to the scratch directory.
    let untrusted_env = [
        ("VIPS_BLOCK_UNTRUSTED", "1"),
        ("VIPS_CONCURRENCY", VIPS_CONCURRENCY),
        ("TMPDIR", tmpdir),
    ];
    let tag = args::intermediate_tag(name_prefix);
    let job = Job {
        ctx,
        env: [("VIPS_CONCURRENCY", VIPS_CONCURRENCY), ("TMPDIR", tmpdir)],
        decoded: ctx.work_dir.join(format!("{tag}-decoded.v")),
        tag,
        name_prefix,
        quality: &set.quality,
    };

    // 1. Inspect, without decoding pixels.
    let out = run_tool(
        ctx,
        Tool::Vipsheader,
        args::header_all_args(&input),
        &untrusted_env,
        Stage::Decode,
        "cannot read the image header",
    )
    .await?;
    let src = header::parse_all(&String::from_utf8_lossy(&out.stdout))
        .map_err(|e| JobError::decode(format!("cannot read the image header: {e}")))?;
    args::check_loader(&src)?;
    args::check_megapixels(src.width, src.height, ctx.limits.max_megapixels)?;

    // 2. to 5.
    let result = decode_and_encode(
        &job,
        &input,
        &src,
        &untrusted_env,
        set,
        want_thumbhash,
        started,
    )
    .await;
    let _ = tokio::fs::remove_file(&job.decoded).await;
    result
}

async fn decode_and_encode(
    job: &Job<'_>,
    input: &Path,
    src: &VipsHeader,
    untrusted_env: &[(&str, &str)],
    set: &ImageSet,
    want_thumbhash: bool,
    started: Instant,
) -> Result<PhotoResult, JobError> {
    let ctx = job.ctx;
    // 2. Decode once, upright, into a .v file.
    run_tool(
        ctx,
        Tool::Vips,
        args::autorot_args(input, &job.decoded),
        untrusted_env,
        Stage::Decode,
        "cannot decode the image",
    )
    .await?;
    let out = job
        .run(
            Tool::Vipsheader,
            args::header_all_args(&job.decoded),
            Stage::Decode,
            "cannot read the decoded image",
        )
        .await?;
    let decoded = header::parse_all(&String::from_utf8_lossy(&out.stdout))
        .map_err(|e| JobError::internal(format!("decoded image: {e}")))?;
    let decode_ms = started.elapsed().as_millis() as u64;
    let expected = args::rotated_size(src.width, src.height, src.orientation);
    if (decoded.width, decoded.height) != expected {
        tracing::debug!(
            header = ?(src.width, src.height, src.orientation),
            decoded = ?(decoded.width, decoded.height),
            "decoded size differs from the header"
        );
    }

    // 3. and 4. Resize, encode, thumbhash.
    let mut units = Vec::new();
    for width in effective_widths(&set.widths, decoded.width) {
        let mut by_target: Vec<(ColourTarget, Vec<ImageFormat>)> = Vec::new();
        for &format in &set.formats {
            let target = args::colour_target(format, &decoded);
            match by_target.iter_mut().find(|(t, _)| *t == target) {
                Some((_, fs)) if !fs.contains(&format) => fs.push(format),
                Some(_) => {}
                None => by_target.push((target, vec![format])),
            }
        }
        for (target, formats) in by_target {
            units.push(Unit::Resize {
                width,
                target,
                formats,
            });
        }
    }
    if want_thumbhash {
        units.push(Unit::Thumbhash);
    }
    units.push(Unit::FocalPoint);
    let outs: Vec<UnitOut> = stream::iter(units.into_iter().map(|u| run_unit(job, u)))
        .buffer_unordered(PARALLEL_UNITS)
        .try_collect()
        .await?;

    let mut images = Vec::new();
    let mut thumbhash = None;
    let mut focal_point = FocalPoint::CENTER;
    for o in outs {
        match o {
            UnitOut::Images(v) => images.extend(v),
            UnitOut::Thumbhash(t) => thumbhash = Some(t),
            UnitOut::FocalPoint(p) => focal_point = p,
        }
    }

    // 5. Real sizes of the outputs.
    if !images.is_empty() {
        let paths: Vec<PathBuf> = images.iter().map(|i| i.path.clone()).collect();
        let out = job
            .run(
                Tool::Vipsheader,
                args::header_summary_args(&paths),
                Stage::Encode,
                "cannot read back the outputs",
            )
            .await?;
        let sizes = header::parse_summaries(&String::from_utf8_lossy(&out.stdout));
        for img in &mut images {
            let key = img.path.to_string_lossy();
            let (_, s) = sizes
                .iter()
                .find(|(f, _)| *f == key)
                .ok_or_else(|| JobError::internal(format!("no header for {}", img.file_name)))?;
            img.width = s.width;
            img.height = s.height;
        }
    }
    images.sort_by_key(|i| (i.width, i.format));

    Ok(PhotoResult {
        width: decoded.width,
        height: decoded.height,
        orientation_applied: src.orientation != 1,
        hdr: false,
        images,
        thumbhash,
        focal_point,
        decode_ms,
    })
}

async fn run_unit(job: &Job<'_>, unit: Unit) -> Result<UnitOut, JobError> {
    match unit {
        Unit::Resize {
            width,
            target,
            formats,
        } => resize_and_encode(job, width, target, &formats)
            .await
            .map(UnitOut::Images),
        Unit::Thumbhash => thumbhash(job).await.map(UnitOut::Thumbhash),
        Unit::FocalPoint => Ok(UnitOut::FocalPoint(focal_point(job).await)),
    }
}

/// The centre of attention of the decoded (upright) image. Never fails the job: any
/// problem gives the image centre, with `source: center`.
async fn focal_point(job: &Job<'_>) -> FocalPoint {
    let small = job.scratch("focal.v");
    let cropped = job.scratch("focal-crop.v");
    let result = async {
        job.run(
            Tool::Vips,
            args::thumbnail_args(
                &job.decoded,
                &small,
                FOCAL_MAX_SIDE,
                Some(FOCAL_MAX_SIDE),
                ColourTarget::Srgb,
            ),
            Stage::Resize,
            "cannot make the focal point thumbnail",
        )
        .await?;
        let s = job.summary(&small, Stage::Encode).await?;
        let out = job
            .run(
                Tool::Vips,
                args::smartcrop_args(&small, &cropped, s.width, s.height),
                Stage::Encode,
                "cannot find the focal point",
            )
            .await?;
        Ok::<_, JobError>(
            args::parse_attention(&String::from_utf8_lossy(&out.stdout))
                .and_then(|(x, y)| FocalPoint::from_pixels(x, y, s.width, s.height)),
        )
    }
    .await;
    for p in [&small, &cropped] {
        let _ = tokio::fs::remove_file(p).await;
    }
    match result {
        Ok(Some(p)) => p,
        Ok(None) => FocalPoint::CENTER,
        Err(e) => {
            tracing::warn!(error = %e.message, "focal point analysis failed, using the centre");
            FocalPoint::CENTER
        }
    }
}

async fn resize_and_encode(
    job: &Job<'_>,
    width: u32,
    target: ColourTarget,
    formats: &[ImageFormat],
) -> Result<Vec<EncodedImage>, JobError> {
    let resized = job.scratch(&format!("w{width}-{}.v", target.tag()));
    let eight = job.scratch(&format!("w{width}-{}-8bit.v", target.tag()));
    let result = async {
        job.run(
            Tool::Vips,
            args::thumbnail_args(&job.decoded, &resized, width, None, target),
            Stage::Resize,
            "cannot resize the image",
        )
        .await?;
        let summary = job.summary(&resized, Stage::Resize).await?;
        let source = match args::eight_bit_space(&summary) {
            Some(space) => {
                job.run(
                    Tool::Vips,
                    args::colourspace_args(&resized, &eight, space),
                    Stage::Resize,
                    "cannot convert the image to 8 bits",
                )
                .await?;
                &eight
            }
            None => &resized,
        };
        let mut images = Vec::new();
        for &format in formats {
            let file_name = args::output_file_name(job.name_prefix, width, format);
            let path = job.ctx.work_dir.join(&file_name);
            job.run(
                Tool::Vips,
                args::encode_args(source, &path, format, job.quality, summary.has_alpha()),
                Stage::Encode,
                &format!("cannot encode {}", format.name()),
            )
            .await?;
            images.push(EncodedImage {
                path,
                file_name,
                format,
                width: 0,
                height: 0,
            });
        }
        Ok(images)
    }
    .await;
    for p in [&resized, &eight] {
        let _ = tokio::fs::remove_file(p).await;
    }
    result
}

async fn thumbhash(job: &Job<'_>) -> Result<String, JobError> {
    let small = job.scratch("thumb.v");
    let srgb = job.scratch("thumb-srgb.v");
    let rgba = job.scratch("thumb-rgba.v");
    let raw = job.scratch("thumb.raw");
    let result = async {
        job.run(
            Tool::Vips,
            args::thumbnail_args(
                &job.decoded,
                &small,
                THUMBHASH_MAX_SIDE,
                Some(THUMBHASH_MAX_SIDE),
                ColourTarget::Srgb,
            ),
            Stage::Resize,
            "cannot make the thumbhash thumbnail",
        )
        .await?;
        // 8-bit sRGB (grey becomes RGB, 16-bit is scaled down, alpha is kept).
        job.run(
            Tool::Vips,
            args::colourspace_args(&small, &srgb, "srgb"),
            Stage::Resize,
            "cannot convert the thumbhash thumbnail",
        )
        .await?;
        let s = job.summary(&srgb, Stage::Encode).await?;
        if s.format != "uchar" {
            return Err(JobError::internal(format!(
                "thumbhash thumbnail is {}, not uchar",
                s.format
            )));
        }
        let with_alpha = match s.bands {
            4 => &srgb,
            3 => {
                job.run(
                    Tool::Vips,
                    args::add_alpha_args(&srgb, &rgba),
                    Stage::Encode,
                    "cannot add alpha to the thumbhash thumbnail",
                )
                .await?;
                &rgba
            }
            n => {
                return Err(JobError::internal(format!(
                    "thumbhash thumbnail has {n} bands"
                )));
            }
        };
        job.run(
            Tool::Vips,
            args::rawsave_args(with_alpha, &raw),
            Stage::Encode,
            "cannot save the thumbhash thumbnail",
        )
        .await?;
        let bytes = tokio::fs::read(&raw)
            .await
            .map_err(|e| JobError::internal(format!("cannot read the thumbhash pixels: {e}")))?;
        thumbhash_from_rgba(s.width, s.height, &bytes).map_err(JobError::internal)
    }
    .await;
    for p in [&small, &srgb, &rgba, &raw] {
        let _ = tokio::fs::remove_file(p).await;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCode;

    fn failed(stderr: &str) -> ToolError {
        ToolError::Failed {
            tool: "vips",
            status: "exit 1".into(),
            stderr: stderr.into(),
        }
    }

    #[test]
    fn error_mapping_by_stage() {
        let wd = Path::new("/tmp/darkroom/job-1");
        let e = map_tool_error(
            failed("VipsForeignLoad: \"/tmp/darkroom/job-1/source\" is not a known file format\n"),
            Stage::Decode,
            "cannot read the image header",
            wd,
        );
        assert_eq!(e.code, ErrorCode::UnsupportedFormat);
        assert!(!e.message.contains("/tmp"), "{}", e.message);
        assert!(e.message.contains("\"source\""), "{}", e.message);

        let e = map_tool_error(
            failed("heifload: Invalid input: No 'ftyp' box\n"),
            Stage::Decode,
            "cannot decode the image",
            wd,
        );
        assert_eq!(e.code, ErrorCode::DecodeFailed);
        assert_eq!(
            e.message,
            "cannot decode the image: heifload: Invalid input: No 'ftyp' box"
        );

        let e = map_tool_error(failed("icc_transform: bad profile"), Stage::Resize, "x", wd);
        assert_eq!(e.code, ErrorCode::DecodeFailed);
        let e = map_tool_error(failed("heifsave: no encoder"), Stage::Encode, "x", wd);
        assert_eq!(e.code, ErrorCode::Internal);
        let e = map_tool_error(ToolError::Timeout { tool: "vips" }, Stage::Encode, "x", wd);
        assert_eq!(e.code, ErrorCode::Timeout);
        let e = map_tool_error(
            ToolError::Spawn {
                tool: "vips",
                source: std::io::Error::from(std::io::ErrorKind::NotFound),
            },
            Stage::Decode,
            "x",
            wd,
        );
        assert_eq!(e.code, ErrorCode::Internal);
        let e = map_tool_error(
            ToolError::Failed {
                tool: "vips",
                status: "killed (memory or CPU limit?)".into(),
                stderr: String::new(),
            },
            Stage::Decode,
            "cannot decode the image",
            wd,
        );
        assert_eq!(e.code, ErrorCode::DecodeFailed);
        assert!(e.message.contains("killed"), "{}", e.message);
    }

    #[test]
    fn messages_are_short() {
        let long = "x ".repeat(1000);
        assert!(clean_message(&long, Path::new("/w")).chars().count() <= 301);
    }
}
