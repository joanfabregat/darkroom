//! End-to-end tests: real vips, ffmpeg and exiftool, filesystem storage, generated
//! inputs (no binary fixtures). They only run with `DARKROOM_E2E=1`, which the
//! Dockerfile's `test` stage sets; elsewhere they pass without doing anything.
//!
//! Sample files from real devices (iPhone HEIC/HDR video, Samsung HEIF, …) are
//! exercised by `samples.rs` when the sample library is present.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use darkroom::config::Config;
use darkroom::error::ErrorCode;
use darkroom::schema::{JobKind, JobRequest, OffsetSource, OutputRef, OutputRole, SourceRef};
use darkroom::state::AppState;
use darkroom::storage::Storage;
use darkroom::tools::Tools;
use tokio::sync::Semaphore;

fn enabled() -> bool {
    std::env::var("DARKROOM_E2E").as_deref() == Ok("1")
}

struct Env {
    _dir: tempfile::TempDir,
    store: PathBuf,
    state: AppState,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let scratch = dir.path().join("scratch");
    std::fs::create_dir_all(store.join("originals")).unwrap();
    std::fs::create_dir_all(&scratch).unwrap();
    let toml = format!(
        "scratch_dir = {scratch:?}\n[storage]\nbackend = \"filesystem\"\nroot = {store:?}\n"
    );
    let config = Config::from_toml_and_env(&toml, []).unwrap();
    let state = AppState {
        tools: Tools::new(config.tools.clone()),
        storage: Storage::filesystem(&store).unwrap(),
        jobs: Arc::new(Semaphore::new(1)),
        auth_secret: None,
        config,
    };
    Env {
        _dir: dir,
        store,
        state,
    }
}

fn run(cmd: &str, args: &[&str]) {
    let out = Command::new(cmd).args(args).output().expect(cmd);
    assert!(
        out.status.success(),
        "{cmd} {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn output_of(cmd: &str, args: &[&str]) -> String {
    let out = Command::new(cmd).args(args).output().expect(cmd);
    assert!(out.status.success(), "{cmd} {args:?} failed");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn path_str(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn request(job_id: &str, key: &str, profile: &str) -> JobRequest {
    JobRequest {
        job_id: job_id.into(),
        source: SourceRef { key: key.into() },
        output: OutputRef {
            prefix: format!("derived/{job_id}/"),
        },
        profile: profile.into(),
        options: None,
    }
}

/// A 3000×2000 JPEG tagged as "rotate 90° CW", with date, offset, GPS and camera.
fn make_tagged_jpeg(path: &Path, with_offset: bool) {
    run(
        "ffmpeg",
        &[
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=3000x2000",
            "-frames:v",
            "1",
            "-q:v",
            "3",
            path_str(path),
        ],
    );
    let mut args = vec![
        "-q",
        "-overwrite_original",
        "-Orientation#=6",
        "-DateTimeOriginal=2024:06:15 14:30:00",
        "-GPSLatitude=48.8584",
        "-GPSLatitudeRef=N",
        "-GPSLongitude=2.2945",
        "-GPSLongitudeRef=E",
        "-GPSAltitude=35",
        "-GPSAltitudeRef=0",
        "-Make=TestMake",
        "-Model=TestModel",
    ];
    if with_offset {
        args.push("-OffsetTimeOriginal=+02:00");
    }
    args.push(path_str(path));
    run("exiftool", &args);
}

#[tokio::test]
async fn photo_jpeg_rotated_with_metadata() {
    if !enabled() {
        return;
    }
    let e = env();
    make_tagged_jpeg(&e.store.join("originals/rot.jpg"), true);

    let res = darkroom::job::run(&e.state, request("rot", "originals/rot.jpg", "web-photo"))
        .await
        .expect("job succeeds");

    assert_eq!(res.kind, JobKind::Photo);
    assert_eq!(res.source.format, "jpeg");
    assert_eq!(res.source.sha256.len(), 64);
    let m = &res.metadata;
    assert_eq!(
        (m.width, m.height),
        (2000, 3000),
        "dimensions after rotation"
    );
    assert!(m.orientation_applied);
    assert_eq!(m.taken_at_local.as_deref(), Some("2024-06-15T14:30:00"));
    assert_eq!(m.utc_offset.as_deref(), Some("+02:00"));
    assert_eq!(m.utc_offset_source, Some(OffsetSource::Exif));
    assert_eq!(m.taken_at_utc.as_deref(), Some("2024-06-15T12:30:00Z"));
    let gps = m.gps.as_ref().expect("gps");
    assert!((gps.lat - 48.8584).abs() < 1e-4 && (gps.lon - 2.2945).abs() < 1e-4);
    let cam = m.camera.as_ref().expect("camera");
    assert_eq!(cam.make.as_deref(), Some("TestMake"));
    assert!(res.placeholder.thumbhash.is_some());

    // 2400 is not below 2000 px, so 400/800/1600 × avif/jpeg.
    let widths: Vec<(u32, &str)> = res
        .outputs
        .iter()
        .map(|o| (o.width, o.format.as_str()))
        .collect();
    assert_eq!(
        widths,
        vec![
            (400, "avif"),
            (400, "jpeg"),
            (800, "avif"),
            (800, "jpeg"),
            (1600, "avif"),
            (1600, "jpeg")
        ]
    );
    for o in &res.outputs {
        assert_eq!(o.role, OutputRole::Image);
        assert_eq!(
            o.height,
            o.width * 3 / 2,
            "portrait after rotation: {}",
            o.key
        );
        let file = e.store.join(&o.key);
        assert_eq!(std::fs::metadata(&file).unwrap().len(), o.bytes);
        // No metadata survives except the ICC profile.
        let tags = output_of(
            "exiftool",
            &[
                "-s",
                "-G1",
                "-EXIF:all",
                "-XMP:all",
                "-IPTC:all",
                "-GPS:all",
                "-MakerNotes:all",
                path_str(&file),
            ],
        );
        assert!(tags.trim().is_empty(), "metadata left in {}: {tags}", o.key);
        // Real size matches the response.
        let size = output_of("vipsheader", &["-f", "width", path_str(&file)]);
        assert_eq!(size.trim(), o.width.to_string());
    }
    assert!(e.store.join("derived/rot/w400.jpg").exists());
    assert!(e.store.join("derived/rot/w1600.avif").exists());
}

#[tokio::test]
async fn photo_offset_from_gps() {
    if !enabled() {
        return;
    }
    let e = env();
    make_tagged_jpeg(&e.store.join("originals/nooff.jpg"), false);
    let res = darkroom::job::run(
        &e.state,
        request("nooff", "originals/nooff.jpg", "web-photo"),
    )
    .await
    .unwrap();
    // Paris in June: CEST.
    assert_eq!(res.metadata.utc_offset.as_deref(), Some("+02:00"));
    assert_eq!(res.metadata.utc_offset_source, Some(OffsetSource::Gps));
    assert_eq!(
        res.metadata.taken_at_utc.as_deref(),
        Some("2024-06-15T12:30:00Z")
    );
}

#[tokio::test]
async fn small_png_is_never_enlarged() {
    if !enabled() {
        return;
    }
    let e = env();
    run(
        "ffmpeg",
        &[
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=300x200",
            "-frames:v",
            "1",
            path_str(&e.store.join("originals/small.png")),
        ],
    );
    let res = darkroom::job::run(
        &e.state,
        request("small", "originals/small.png", "web-photo"),
    )
    .await
    .unwrap();
    assert!(!res.metadata.orientation_applied);
    assert!(
        res.outputs
            .iter()
            .all(|o| o.width == 300 && o.height == 200)
    );
    assert_eq!(res.outputs.len(), 2);
}

/// Encode a test clip with ffmpeg's synthetic sources.
fn make_clip(path: &Path, extra_input: &[&str], extra_output: &[&str], size: &str, seconds: &str) {
    let src = format!("testsrc2=size={size}:rate=30");
    let mut args: Vec<&str> = vec!["-nostdin", "-hide_banner", "-loglevel", "error", "-y"];
    args.extend_from_slice(extra_input);
    args.extend_from_slice(&[
        "-f",
        "lavfi",
        "-i",
        &src,
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000",
    ]);
    args.extend_from_slice(&["-t", seconds, "-shortest"]);
    args.extend_from_slice(extra_output);
    args.push(path_str(path));
    run("ffmpeg", &args);
}

fn probe(path: &Path) -> serde_json::Value {
    let out = output_of(
        "ffprobe",
        &[
            "-v",
            "error",
            "-show_streams",
            "-show_format",
            "-of",
            "json",
            path_str(path),
        ],
    );
    serde_json::from_str(&out).unwrap()
}

/// True when the `moov` box comes before `mdat`.
fn is_faststart(path: &Path) -> bool {
    let data = std::fs::read(path).unwrap();
    let mut off = 0usize;
    while off + 8 <= data.len() {
        let size = u32::from_be_bytes(data[off..off + 4].try_into().unwrap()) as usize;
        match &data[off + 4..off + 8] {
            b"moov" => return true,
            b"mdat" => return false,
            _ => {}
        }
        if size < 8 {
            return false;
        }
        off += size;
    }
    false
}

#[tokio::test]
async fn video_sdr_landscape() {
    if !enabled() {
        return;
    }
    let e = env();
    make_clip(
        &e.store.join("originals/clip.mp4"),
        &[],
        &["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"],
        "1920x1080",
        "4",
    );
    let res = darkroom::job::run(&e.state, request("clip", "originals/clip.mp4", "web-video"))
        .await
        .expect("video job");
    assert_eq!(res.kind, JobKind::Video);
    assert_eq!((res.metadata.width, res.metadata.height), (1920, 1080));
    assert!(!res.metadata.hdr);
    let info = res.metadata.video.as_ref().unwrap();
    assert!((info.duration_s - 4.0).abs() < 0.2);
    assert!(info.has_audio);
    assert_eq!(info.codec, "h264");
    assert!(res.placeholder.thumbhash.is_some());

    let video = res
        .outputs
        .iter()
        .find(|o| o.role == OutputRole::Video)
        .unwrap();
    assert_eq!(video.key, "derived/clip/video-1080p.mp4");
    assert_eq!((video.width, video.height), (1920, 1080));
    assert_eq!(video.has_audio, Some(true));
    let file = e.store.join(&video.key);
    assert!(is_faststart(&file), "moov before mdat");
    let p = probe(&file);
    let v = &p["streams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["codec_type"] == "video")
        .unwrap();
    assert_eq!(v["codec_name"], "h264");
    assert_eq!(v["pix_fmt"], "yuv420p");

    let preview = res
        .outputs
        .iter()
        .find(|o| o.role == OutputRole::Preview)
        .unwrap();
    assert_eq!(preview.key, "derived/clip/preview.mp4");
    assert_eq!(preview.has_audio, Some(false));
    assert_eq!(preview.width.max(preview.height), 480);
    assert!(
        preview.bytes < 400_000,
        "preview is {} bytes",
        preview.bytes
    );
    let pp = probe(&e.store.join(&preview.key));
    assert!(
        pp["streams"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["codec_type"] != "audio")
    );

    let posters: Vec<_> = res
        .outputs
        .iter()
        .filter(|o| o.role == OutputRole::Poster)
        .collect();
    // A 1920-px source: the configured widths below it (400, 800, 1600) × 2 formats.
    assert_eq!(posters.len(), 6, "3 widths × 2 formats");
    assert!(e.store.join("derived/clip/poster-w1600.avif").exists());
    assert!(e.store.join("derived/clip/poster-w400.jpg").exists());
}

#[tokio::test]
async fn video_rotated_becomes_portrait() {
    if !enabled() {
        return;
    }
    let e = env();
    // Store 1280×720 pixels with a display matrix saying "rotate 90°".
    let raw = e.store.join("originals/raw.mp4");
    make_clip(
        &raw,
        &[],
        &["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"],
        "1280x720",
        "3",
    );
    run(
        "ffmpeg",
        &[
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-display_rotation",
            "90",
            "-i",
            path_str(&raw),
            "-c",
            "copy",
            path_str(&e.store.join("originals/rot.mp4")),
        ],
    );
    let res = darkroom::job::run(&e.state, request("vrot", "originals/rot.mp4", "web-video"))
        .await
        .expect("video job");
    assert!(res.metadata.orientation_applied);
    assert_eq!((res.metadata.width, res.metadata.height), (720, 1280));
    let video = res
        .outputs
        .iter()
        .find(|o| o.role == OutputRole::Video)
        .unwrap();
    assert_eq!((video.width, video.height), (720, 1280));
    // The output carries no rotation: players show the pixels as they are.
    let p = probe(&e.store.join(&video.key));
    let v = p["streams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["codec_type"] == "video")
        .unwrap()
        .clone();
    assert_eq!(
        (v["width"].as_u64(), v["height"].as_u64()),
        (Some(720), Some(1280))
    );
    let rotation = v["side_data_list"]
        .as_array()
        .and_then(|l| l.iter().find_map(|s| s["rotation"].as_i64()))
        .unwrap_or(0);
    assert_eq!(rotation, 0);
}

#[tokio::test]
async fn video_hlg_is_tone_mapped_to_bt709() {
    if !enabled() {
        return;
    }
    let e = env();
    make_clip(
        &e.store.join("originals/hlg.mov"),
        &[],
        &[
            "-c:v",
            "libx265",
            // ffmpeg 7 writes the tags carried by the frames, not -color_trc and friends.
            "-vf",
            "format=yuv420p10le,setparams=color_primaries=bt2020:color_trc=arib-std-b67:colorspace=bt2020nc:range=tv",
            "-tag:v",
            "hvc1",
            "-x265-params",
            "log-level=error",
            "-c:a",
            "aac",
        ],
        "1280x720",
        "3",
    );
    let res = darkroom::job::run(&e.state, request("hlg", "originals/hlg.mov", "web-video"))
        .await
        .expect("hdr job");
    assert!(res.metadata.hdr);
    assert_eq!(res.metadata.video.as_ref().unwrap().codec, "hevc");
    for role in [OutputRole::Video, OutputRole::Preview] {
        let o = res.outputs.iter().find(|o| o.role == role).unwrap();
        let p = probe(&e.store.join(&o.key));
        let v = p["streams"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["codec_type"] == "video")
            .unwrap()
            .clone();
        assert_eq!(v["color_transfer"], "bt709", "{}", o.key);
        assert_eq!(v["color_primaries"], "bt709", "{}", o.key);
        assert_eq!(v["pix_fmt"], "yuv420p", "{}", o.key);
    }
}

#[tokio::test]
async fn errors_and_cleanup() {
    if !enabled() {
        return;
    }
    let e = env();
    std::fs::write(e.store.join("originals/notes.txt"), b"just some text").unwrap();
    let mut dng = b"II*\0\x08\0\0\0\x01\0\x12\xC6\x01\0\x04\0\0\0\x01\x04\0\0".to_vec();
    dng.resize(64, 0);
    std::fs::write(e.store.join("originals/raw.dng"), dng).unwrap();
    make_clip(
        &e.store.join("originals/clip.mp4"),
        &[],
        &["-c:v", "libx264", "-pix_fmt", "yuv420p"],
        "640x360",
        "2",
    );
    // A JPEG header followed by garbage: sniffs as a photo, fails to decode.
    let mut broken = vec![0xFF, 0xD8, 0xFF, 0xE0];
    broken.extend(std::iter::repeat_n(0x42u8, 4096));
    std::fs::write(e.store.join("originals/broken.jpg"), broken).unwrap();

    let cases = [
        (
            "missing",
            "originals/nope.jpg",
            "web-photo",
            ErrorCode::SourceNotFound,
        ),
        (
            "text",
            "originals/notes.txt",
            "web-photo",
            ErrorCode::UnsupportedFormat,
        ),
        (
            "dng",
            "originals/raw.dng",
            "web-photo",
            ErrorCode::UnsupportedFormat,
        ),
        (
            "mismatch",
            "originals/clip.mp4",
            "web-photo",
            ErrorCode::UnsupportedFormat,
        ),
        (
            "broken",
            "originals/broken.jpg",
            "web-photo",
            ErrorCode::DecodeFailed,
        ),
        (
            "escape",
            "originals/../secret",
            "web-photo",
            ErrorCode::InvalidRequest,
        ),
        (
            "outside",
            "elsewhere/x.jpg",
            "web-photo",
            ErrorCode::InvalidRequest,
        ),
    ];
    for (id, key, profile, code) in cases {
        let err = darkroom::job::run(&e.state, request(id, key, profile))
            .await
            .expect_err(id);
        assert_eq!(err.code, code, "{id}: {}", err.message);
        assert!(
            !e.store.join("derived").join(id).exists()
                || std::fs::read_dir(e.store.join("derived").join(id))
                    .unwrap()
                    .next()
                    .is_none(),
            "{id}: no outputs left behind"
        );
    }
    // Scratch directories are gone.
    let scratch = &e.state.config.scratch_dir;
    assert_eq!(std::fs::read_dir(scratch).unwrap().count(), 0);
}

/// `darkroom process` and `darkroom doctor`, run as the real binary.
fn darkroom(args: &[&std::ffi::OsStr]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_darkroom"))
        .args(args)
        .env("TMPDIR", std::env::temp_dir())
        .output()
        .expect("darkroom binary")
}

#[test]
fn cli_process_photo_and_video() {
    if !enabled() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let jpeg = dir.path().join("photo.jpg");
    make_tagged_jpeg(&jpeg, true);
    let clip = dir.path().join("clip.mp4");
    make_clip(
        &clip,
        &[],
        &["-c:v", "libx264", "-pix_fmt", "yuv420p"],
        "1280x720",
        "3",
    );

    // Photo, default output directory next to the input, profile chosen from the file.
    let out = darkroom(&["process".as_ref(), jpeg.as_os_str()]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let resp: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(resp["kind"], "photo");
    assert_eq!(resp["profile"], "web-photo");
    assert_eq!(
        resp["source"]["key"],
        jpeg.canonicalize().unwrap().to_str().unwrap()
    );
    let out_dir = dir.path().join("photo.darkroom");
    let outputs = resp["outputs"].as_array().unwrap();
    assert!(!outputs.is_empty());
    for o in outputs {
        let name = o["key"].as_str().unwrap();
        assert!(!name.contains('/'), "{name}");
        let meta = std::fs::metadata(out_dir.join(name)).unwrap();
        assert_eq!(meta.len(), o["bytes"].as_u64().unwrap());
    }
    // Nothing but the outputs is left behind.
    assert_eq!(std::fs::read_dir(&out_dir).unwrap().count(), outputs.len());

    // Video, explicit output directory and profile.
    let vout = dir.path().join("v");
    let out = darkroom(&[
        "process".as_ref(),
        clip.as_os_str(),
        "--out".as_ref(),
        vout.as_os_str(),
        "--profile".as_ref(),
        "web-video".as_ref(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let resp: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(resp["kind"], "video");
    let outputs = resp["outputs"].as_array().unwrap();
    for role in ["video", "poster", "preview"] {
        assert!(
            outputs.iter().any(|o| o["role"] == role),
            "no {role} output"
        );
    }
    for o in outputs {
        assert!(vout.join(o["key"].as_str().unwrap()).exists());
    }

    // Errors: JSON error body on stdout, exit code 1.
    let out = darkroom(&["process".as_ref(), dir.path().join("nope.jpg").as_os_str()]);
    assert_eq!(out.status.code(), Some(1));
    let err: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(err["error"]["code"], "source_not_found");
}

#[test]
fn cli_doctor_finds_the_tools() {
    if !enabled() {
        return;
    }
    let out = darkroom(&["doctor".as_ref()]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{text}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    for name in [
        "vips",
        "ffmpeg",
        "ffprobe",
        "exiftool",
        "ffmpeg zscale",
        "ffmpeg libx264",
    ] {
        assert!(
            text.lines()
                .any(|l| l.starts_with("ok") && l.contains(name)),
            "{text}"
        );
    }
}
