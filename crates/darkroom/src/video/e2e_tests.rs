//! End-to-end tests against real ffmpeg/ffprobe. They run only with `DARKROOM_E2E=1`
//! and generate their inputs with ffmpeg's `lavfi` sources; no video files live in the
//! repository. `full_process_*` also needs the photo pipeline (vips).

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::time::Instant;

use super::plan::{self, Threads};
use super::probe::{self, ColorPath};
use super::{encode, extract_poster, probe_input};
use crate::config::{LimitsConfig, ToolsConfig};
use crate::pipeline::PipelineCtx;
use crate::profile::{VideoProfile, default_profiles};
use crate::tools::Tools;

fn enabled() -> bool {
    std::env::var("DARKROOM_E2E").as_deref() == Ok("1")
}

fn web_video() -> VideoProfile {
    default_profiles()
        .remove("web-video")
        .unwrap()
        .video
        .unwrap()
}

/// Run the test-input generator (ffmpeg from PATH).
async fn ffmpeg(dir: &Path, args: &[&str]) {
    let out = tokio::process::Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .current_dir(dir)
        .output()
        .await
        .expect("ffmpeg in PATH");
    assert!(
        out.status.success(),
        "ffmpeg {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

async fn has_encoder(name: &str) -> bool {
    let out = tokio::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
        .await
        .expect("ffmpeg in PATH");
    String::from_utf8_lossy(&out.stdout).contains(name)
}

struct Env {
    dir: tempfile::TempDir,
    tools: Tools,
    limits: LimitsConfig,
}

impl Env {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            tools: Tools::new(ToolsConfig::default()),
            limits: LimitsConfig::default(),
        }
    }
    fn path(&self) -> &Path {
        self.dir.path()
    }
    fn ctx(&self) -> PipelineCtx<'_> {
        PipelineCtx {
            tools: &self.tools,
            limits: &self.limits,
            work_dir: self.dir.path(),
            deadline: Instant::now() + Duration::from_secs(300),
        }
    }
}

/// Probe, plan and run every ffmpeg step except the photo pipeline.
async fn run_all(env: &Env, input: &Path, profile: &VideoProfile) -> RunOut {
    let ctx = env.ctx();
    let info = probe_input(&ctx, input).await.unwrap();
    let src = probe::analyse(&info, &env.limits).unwrap();
    let out_dir = env.path().join("video-out");
    std::fs::create_dir_all(&out_dir).unwrap();
    let plan = plan::build(&src, input, &out_dir, profile, Threads::detect(), "hable");
    let poster = extract_poster(&ctx, &plan.poster).await.unwrap();
    let mut videos = Vec::new();
    for job in &plan.renditions {
        videos.push(encode(&ctx, job).await.unwrap());
    }
    let preview = match &plan.preview {
        Some(job) => Some(encode(&ctx, job).await.unwrap()),
        None => None,
    };
    RunOut {
        src,
        poster,
        videos,
        preview,
    }
}

struct RunOut {
    src: probe::Source,
    poster: PathBuf,
    videos: Vec<super::EncodedVideo>,
    preview: Option<super::EncodedVideo>,
}

async fn probe_file(env: &Env, p: &Path) -> probe::MediaInfo {
    probe_input(&env.ctx(), p).await.unwrap()
}

/// PNG IHDR width and height.
fn png_size(p: &Path) -> (u32, u32) {
    let b = std::fs::read(p).unwrap();
    assert_eq!(&b[1..4], b"PNG");
    let w = u32::from_be_bytes(b[16..20].try_into().unwrap());
    let h = u32::from_be_bytes(b[20..24].try_into().unwrap());
    assert_eq!(b[24], 8, "8-bit PNG");
    (w, h)
}

#[tokio::test]
async fn sdr_with_audio() {
    if !enabled() {
        return;
    }
    let env = Env::new();
    ffmpeg(
        env.path(),
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=1280x720:rate=30:duration=5",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=5:sample_rate=44100",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-metadata",
            "location=+12.3456+065.4321/",
            "-metadata:s:v",
            "handler_name=Secret Handler",
            "-shortest",
            "src.mp4",
        ],
    )
    .await;
    let input = env.path().join("src.mp4");
    let out = run_all(&env, &input, &web_video()).await;
    assert!(!out.src.hdr);
    assert!(out.src.audio.is_some());

    let v = &out.videos[0];
    assert_eq!((v.width, v.height), (1280, 720));
    assert!(v.has_audio);
    assert!((v.duration_s - 5.0).abs() < 0.2, "{}", v.duration_s);
    let info = probe_file(&env, &v.path).await;
    let vs = info.video.unwrap();
    assert_eq!(vs.codec, "h264");
    assert_eq!(vs.color.transfer.as_deref(), Some("bt709"));
    assert_eq!(vs.color.primaries.as_deref(), Some("bt709"));
    assert!((vs.avg_fps.unwrap() - 30.0).abs() < 0.1);
    assert!(!info.format_tag_keys.iter().any(|k| k == "location"));

    let p = out.preview.unwrap();
    assert_eq!((p.width, p.height), (480, 270));
    assert!(!p.has_audio);
    assert!((p.duration_s - 3.0).abs() < 0.2, "{}", p.duration_s);
    assert!(p.bytes < super::PREVIEW_WARN_BYTES, "{} bytes", p.bytes);

    assert_eq!(png_size(&out.poster), (1280, 720));
}

#[tokio::test]
async fn rotated_clip_is_upright_without_rotation_metadata() {
    if !enabled() {
        return;
    }
    let env = Env::new();
    ffmpeg(
        env.path(),
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=640x360:rate=30:duration=2",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "plain.mp4",
        ],
    )
    .await;
    ffmpeg(
        env.path(),
        &[
            "-display_rotation",
            "90",
            "-i",
            "plain.mp4",
            "-c",
            "copy",
            "rotated.mp4",
        ],
    )
    .await;
    let input = env.path().join("rotated.mp4");
    let out = run_all(&env, &input, &web_video()).await;
    assert_ne!(out.src.video.rotation_cw, 0);
    assert_eq!((out.src.display_width, out.src.display_height), (360, 640));
    let v = &out.videos[0];
    assert_eq!((v.width, v.height), (360, 640));
    let info = probe_file(&env, &v.path).await;
    let vs = info.video.unwrap();
    assert_eq!(vs.rotation_cw, 0);
    assert_eq!((vs.width, vs.height), (360, 640));
    // Short clip: poster from the middle, upright.
    assert_eq!(png_size(&out.poster), (360, 640));
    let p = out.preview.unwrap();
    assert_eq!((p.width, p.height), (270, 480));
}

#[tokio::test]
async fn hlg_clip_is_tone_mapped() {
    if !enabled() {
        return;
    }
    if !has_encoder("libx265").await {
        eprintln!("skipping: ffmpeg has no libx265");
        return;
    }
    let env = Env::new();
    ffmpeg(
        env.path(),
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=1920x1080:rate=30:duration=2",
            "-c:v",
            "libx265",
            "-preset",
            "ultrafast",
            // ffmpeg 7 writes the tags carried by the frames, not -color_trc and friends.
            "-vf",
            "format=yuv420p10le,setparams=color_primaries=bt2020:color_trc=arib-std-b67:colorspace=bt2020nc:range=tv",
            "-tag:v",
            "hvc1",
            "hlg.mov",
        ],
    )
    .await;
    let input = env.path().join("hlg.mov");
    let out = run_all(&env, &input, &web_video()).await;
    assert!(out.src.hdr);
    assert_eq!(out.src.color, ColorPath::Hlg);
    let v = &out.videos[0];
    assert_eq!((v.width, v.height), (1920, 1080));
    let vs = probe_file(&env, &v.path).await.video.unwrap();
    assert_eq!(vs.color.transfer.as_deref(), Some("bt709"));
    assert_eq!(vs.color.matrix.as_deref(), Some("bt709"));
    assert_eq!(png_size(&out.poster), (1920, 1080));
}

#[tokio::test]
async fn high_frame_rate_is_capped() {
    if !enabled() {
        return;
    }
    let env = Env::new();
    ffmpeg(
        env.path(),
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=120:duration=2",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "fast.mp4",
        ],
    )
    .await;
    let input = env.path().join("fast.mp4");
    let mut profile = web_video();
    profile.preview.enabled = false;
    let out = run_all(&env, &input, &profile).await;
    let vs = probe_file(&env, &out.videos[0].path).await.video.unwrap();
    assert!((vs.avg_fps.unwrap() - 60.0).abs() < 0.5, "{:?}", vs.avg_fps);
    assert_eq!((out.videos[0].width, out.videos[0].height), (320, 240));
}

#[tokio::test]
async fn garbage_is_rejected() {
    if !enabled() {
        return;
    }
    let env = Env::new();
    let input = env.path().join("garbage.mp4");
    std::fs::write(&input, b"\0\0\0\x18ftypisomnot really a video at all").unwrap();
    let err = probe_input(&env.ctx(), &input).await.unwrap_err();
    assert!(
        matches!(
            err.code,
            crate::error::ErrorCode::DecodeFailed | crate::error::ErrorCode::UnsupportedFormat
        ),
        "{err:?}"
    );
}

#[tokio::test]
async fn full_process_with_photo_pipeline() {
    if !enabled() {
        return;
    }
    let env = Env::new();
    ffmpeg(
        env.path(),
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=1280x720:rate=30:duration=3",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "src.mp4",
        ],
    )
    .await;
    let input = env.path().join("src.mp4");
    let r = super::process(&env.ctx(), &input, &web_video())
        .await
        .unwrap();
    assert_eq!((r.width, r.height), (1280, 720));
    assert!(!r.hdr && !r.orientation_applied);
    assert_eq!(r.info.codec, "h264");
    assert_eq!(r.info.fps, 30.0);
    assert!(!r.info.has_audio);
    assert_eq!(r.videos.len(), 2);
    assert!(!r.poster.images.is_empty());
    assert!(r.poster.thumbhash.is_some());
    let fp = r.poster.focal_point;
    assert!(
        (0.0..=1.0).contains(&fp.x) && (0.0..=1.0).contains(&fp.y),
        "{fp:?}"
    );
}
