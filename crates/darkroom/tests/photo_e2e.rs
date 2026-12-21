//! End-to-end tests of the photo pipeline with the real `vips` tools.
//!
//! They only run with `DARKROOM_E2E=1` (CI runs them inside the Docker image, where
//! libvips is installed); otherwise each test returns early. Inputs are generated
//! with `vips` at test time: no binary fixtures.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use darkroom::config::{LimitsConfig, ToolsConfig};
use darkroom::error::ErrorCode;
use darkroom::photo::{self, PhotoResult};
use darkroom::pipeline::PipelineCtx;
use darkroom::profile::{ImageFormat, ImageQuality, ImageSet};
use darkroom::tools::Tools;

fn enabled() -> bool {
    std::env::var("DARKROOM_E2E").is_ok_and(|v| v == "1")
}

/// Run `vips` (or `vipsheader`) directly to build inputs and inspect outputs.
fn sh(program: &str, args: &[&str]) -> String {
    let out = Command::new(program)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("{program}: {e}"));
    assert!(
        out.status.success(),
        "{program} {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn p(dir: &Path, name: &str) -> String {
    dir.join(name).to_string_lossy().into_owned()
}

/// A `w`×`h` RGB test pattern (a gradient, so the encoders have something to do).
fn pattern(dir: &Path, name: &str, w: u32, h: u32) -> String {
    let xyz = p(dir, "xyz.v");
    let out = p(dir, name);
    sh("vips", &["xyz", &xyz, &w.to_string(), &h.to_string()]);
    // Two bands (x, y) → three: x, y, constant, scaled into 0..255.
    let three = p(dir, "xyz3.v");
    sh("vips", &["bandjoin_const", &xyz, &three, "64"]);
    let scale = format!("{}", 255.0 / w.max(h) as f64);
    let lin = p(dir, "lin.v");
    sh("vips", &["linear", &three, &lin, &scale, "0", "--uchar"]);
    let srgb = p(dir, "srgb.v");
    sh("vips", &["copy", &lin, &srgb, "--interpretation", "srgb"]);
    sh("vips", &["copy", &srgb, &out]);
    out
}

/// Insert an EXIF APP1 segment with the given orientation right after the JPEG SOI.
fn set_jpeg_orientation(path: &str, orientation: u16) {
    let data = std::fs::read(path).unwrap();
    assert_eq!(&data[..2], &[0xFF, 0xD8]);
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"MM\0\x2A\0\0\0\x08"); // big-endian, IFD at 8
    tiff.extend_from_slice(&1u16.to_be_bytes()); // one entry
    tiff.extend_from_slice(&0x0112u16.to_be_bytes()); // Orientation
    tiff.extend_from_slice(&3u16.to_be_bytes()); // SHORT
    tiff.extend_from_slice(&1u32.to_be_bytes()); // count
    tiff.extend_from_slice(&orientation.to_be_bytes());
    tiff.extend_from_slice(&[0, 0]);
    tiff.extend_from_slice(&0u32.to_be_bytes()); // no next IFD
    let mut app1 = b"Exif\0\0".to_vec();
    app1.extend_from_slice(&tiff);
    let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
    out.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(&app1);
    out.extend_from_slice(&data[2..]);
    std::fs::write(path, out).unwrap();
}

struct Env {
    /// The job's scratch directory.
    dir: tempfile::TempDir,
    /// Where test inputs are built.
    gen_dir: tempfile::TempDir,
    tools: Tools,
    limits: LimitsConfig,
}

impl Env {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            gen_dir: tempfile::tempdir().unwrap(),
            tools: Tools::new(ToolsConfig::default()),
            limits: LimitsConfig::default(),
        }
    }
    fn path(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }
    fn gen_path(&self) -> PathBuf {
        self.gen_dir.path().canonicalize().unwrap()
    }
    /// Copy a generated file into the scratch directory as `source` (no extension,
    /// like the job layer's download).
    fn input(&self, generated: &str) -> String {
        let to = self.path().join("source");
        std::fs::copy(generated, &to).unwrap();
        to.to_string_lossy().into_owned()
    }
    async fn run(
        &self,
        input: &str,
        set: &ImageSet,
        prefix: &str,
        thumbhash: bool,
    ) -> Result<PhotoResult, darkroom::error::JobError> {
        let work = self.path();
        let ctx = PipelineCtx {
            tools: &self.tools,
            limits: &self.limits,
            work_dir: &work,
            deadline: tokio::time::Instant::now() + Duration::from_secs(120),
        };
        photo::process(&ctx, Path::new(input), set, prefix, thumbhash).await
    }
}

fn set(widths: &[u32], formats: &[ImageFormat]) -> ImageSet {
    ImageSet {
        widths: widths.to_vec(),
        formats: formats.to_vec(),
        quality: ImageQuality::default(),
    }
}

fn header_all(path: &Path) -> String {
    sh("vipsheader", &["-a", &path.to_string_lossy()])
}

fn field<'a>(header: &'a str, name: &str) -> Option<&'a str> {
    header
        .lines()
        .find_map(|l| l.strip_prefix(&format!("{name}: ")))
}

#[tokio::test]
async fn jpeg_with_orientation_6_is_rotated_and_stripped() {
    if !enabled() {
        return;
    }
    let env = Env::new();
    let src = pattern(&env.gen_path(), "src.jpg", 600, 400);
    set_jpeg_orientation(&src, 6);
    let input = env.input(&src);
    assert_eq!(
        field(&header_all(Path::new(&input)), "orientation"),
        Some("6")
    );

    let all = [ImageFormat::Avif, ImageFormat::Jpeg, ImageFormat::Webp];
    let r = env
        .run(&input, &set(&[200, 1000], &all), "", true)
        .await
        .unwrap();
    assert!(r.orientation_applied);
    assert_eq!((r.width, r.height), (400, 600));
    assert!(!r.hdr);
    let names: Vec<_> = r.images.iter().map(|i| i.file_name.as_str()).collect();
    assert_eq!(names, ["w200.avif", "w200.jpg", "w200.webp"]);
    for img in &r.images {
        assert_eq!((img.width, img.height), (200, 300), "{}", img.file_name);
        let h = header_all(&img.path);
        assert_eq!(field(&h, "width"), Some("200"));
        for gone in ["exif-data", "xmp-data", "iptc-data", "orientation"] {
            assert!(
                field(&h, gone).is_none(),
                "{} keeps {gone}:\n{h}",
                img.file_name
            );
        }
    }
    let jpeg = &r.images[1];
    let h = header_all(&jpeg.path);
    assert_eq!(field(&h, "jpeg-multiscan"), Some("1"), "progressive:\n{h}");
    assert!(
        field(&h, "icc-profile-data").is_some(),
        "sRGB profile:\n{h}"
    );

    let th = r.thumbhash.expect("thumbhash");
    assert!(th.len() >= 8 && th.len() % 4 == 0, "{th}");
    // The work dir holds only the input and the outputs.
    let mut left: Vec<String> = std::fs::read_dir(env.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(left, ["source", "w200.avif", "w200.jpg", "w200.webp"]);
}

#[tokio::test]
async fn png_16_bit_with_alpha_flattens_for_jpeg_and_keeps_alpha_for_avif() {
    if !enabled() {
        return;
    }
    let env = Env::new();
    let d = env.gen_path();
    let rgb = pattern(&d, "rgb.v", 300, 200);
    let rgba = p(&d, "rgba.v");
    sh("vips", &["bandjoin_const", &rgb, &rgba, "128"]);
    let rgba16 = p(&d, "rgba16.v");
    sh("vips", &["colourspace", &rgba, &rgba16, "rgb16"]);
    let png = p(&d, "in.png");
    sh("vips", &["pngsave", &rgba16, &png, "--bitdepth", "16"]);
    assert_eq!(
        field(&header_all(Path::new(&png)), "format"),
        Some("ushort")
    );
    let input = env.input(&png);

    let r = env
        .run(
            &input,
            &set(&[100, 400], &[ImageFormat::Jpeg, ImageFormat::Avif]),
            "poster-",
            true,
        )
        .await
        .unwrap();
    assert!(!r.orientation_applied);
    assert_eq!((r.width, r.height), (300, 200));
    let names: Vec<_> = r.images.iter().map(|i| i.file_name.as_str()).collect();
    assert_eq!(names, ["poster-w100.avif", "poster-w100.jpg"]);
    let jpeg = header_all(&r.images[1].path);
    assert_eq!(field(&jpeg, "bands"), Some("3"));
    assert_eq!(field(&jpeg, "format"), Some("uchar"));
    let avif = header_all(&r.images[0].path);
    assert_eq!(field(&avif, "bands"), Some("4"), "{avif}");
    assert_eq!(field(&avif, "format"), Some("uchar"), "{avif}");
    assert!(r.thumbhash.is_some());
}

#[tokio::test]
async fn small_grey_image_uses_its_own_width_once() {
    if !enabled() {
        return;
    }
    let env = Env::new();
    let d = env.gen_path();
    let grey = p(&d, "grey.v");
    sh("vips", &["black", &grey, "120", "80"]);
    let lit = p(&d, "lit.v");
    sh("vips", &["linear", &grey, &lit, "1", "90", "--uchar"]);
    let bw = p(&d, "bw.v");
    sh("vips", &["copy", &lit, &bw, "--interpretation", "b-w"]);
    let png = p(&d, "grey.png");
    sh("vips", &["copy", &bw, &png]);
    let input = env.input(&png);

    let r = env
        .run(
            &input,
            &set(&[400, 800], &[ImageFormat::Avif, ImageFormat::Jpeg]),
            "",
            true,
        )
        .await
        .unwrap();
    assert_eq!((r.width, r.height), (120, 80));
    assert!(r.images.iter().all(|i| (i.width, i.height) == (120, 80)));
    assert!(r.images.iter().all(|i| i.file_name.starts_with("w120.")));
}

#[tokio::test]
async fn megapixel_limit_is_checked_before_decoding() {
    if !enabled() {
        return;
    }
    let mut env = Env::new();
    env.limits.max_megapixels = 0.1;
    let input = env.input(&pattern(&env.gen_path(), "big.png", 400, 300));
    let err = env
        .run(&input, &set(&[100], &[ImageFormat::Jpeg]), "", false)
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::TooLarge, "{err}");
    assert!(!env.path().join("photo-decoded.v").exists());
}

#[tokio::test]
async fn garbage_is_rejected_without_host_paths() {
    if !enabled() {
        return;
    }
    let env = Env::new();
    let input = env.path().join("source");
    std::fs::write(&input, b"definitely not an image, just some text\n").unwrap();
    let err = env
        .run(
            &input.to_string_lossy(),
            &set(&[100], &[ImageFormat::Jpeg]),
            "",
            false,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            err.code,
            ErrorCode::UnsupportedFormat | ErrorCode::DecodeFailed
        ),
        "{err}"
    );
    assert!(
        !err.message.contains(&*env.path().to_string_lossy()),
        "{}",
        err.message
    );
}

#[tokio::test]
async fn avif_input_with_alpha_round_trips() {
    if !enabled() {
        return;
    }
    let env = Env::new();
    let d = env.gen_path();
    let rgb = pattern(&d, "rgb.v", 640, 480);
    let rgba = p(&d, "rgba.v");
    sh("vips", &["bandjoin_const", &rgb, &rgba, "255"]);
    let avif = p(&d, "in.avif");
    sh("vips", &["copy", &rgba, &avif]);
    let input = env.input(&avif);
    let r = env
        .run(
            &input,
            &set(&[320], &[ImageFormat::Avif, ImageFormat::Jpeg]),
            "",
            false,
        )
        .await
        .unwrap();
    assert_eq!((r.width, r.height), (640, 480));
    assert_eq!(r.images.len(), 2);
    assert!(r.images.iter().all(|i| (i.width, i.height) == (320, 240)));
    assert!(r.thumbhash.is_none());
}

#[tokio::test]
async fn webp_tiff_and_gif_inputs_are_converted() {
    if !enabled() {
        return;
    }
    for ext in ["webp", "tiff", "gif"] {
        let env = Env::new();
        let d = env.gen_path();
        let rgb = pattern(&d, "rgb.v", 600, 400);
        let file = p(&d, &format!("in.{ext}"));
        sh("vips", &["copy", &rgb, &file]);
        let input = env.input(&file);
        let r = env
            .run(
                &input,
                &set(&[300], &[ImageFormat::Avif, ImageFormat::Jpeg]),
                "",
                true,
            )
            .await
            .unwrap_or_else(|e| panic!("{ext}: {e:?}"));
        assert_eq!((r.width, r.height), (600, 400), "{ext}");
        assert_eq!(r.images.len(), 2, "{ext}");
        assert!(
            r.images.iter().all(|i| (i.width, i.height) == (300, 200)),
            "{ext}"
        );
        assert!(r.thumbhash.is_some(), "{ext}");
    }
}

/// An upright `w`×`h` grey image with a red disc centred at (`cx`, `cy`), rotated
/// back for storage so that EXIF `orientation` shows it upright again (1, 3, 6 or 8),
/// saved as JPEG with that orientation.
fn subject_jpeg(dir: &Path, w: u32, h: u32, cx: u32, cy: u32, orientation: u16) -> String {
    let black = p(dir, "black.v");
    let grey = p(dir, "grey.v");
    sh(
        "vips",
        &[
            "black",
            &black,
            &w.to_string(),
            &h.to_string(),
            "--bands",
            "3",
        ],
    );
    sh("vips", &["linear", &black, &grey, "1", "128", "--uchar"]);
    let r = (w.min(h) / 8).to_string();
    sh(
        "vips",
        &[
            "draw_circle",
            &grey,
            "255 0 0",
            &cx.to_string(),
            &cy.to_string(),
            &r,
            "--fill",
        ],
    );
    let upright = p(dir, "upright.v");
    sh(
        "vips",
        &["copy", &grey, &upright, "--interpretation", "srgb"],
    );
    // Stored = the rotation that the orientation undoes.
    let stored = p(dir, "stored.v");
    match orientation {
        1 => sh("vips", &["copy", &upright, &stored]),
        3 => sh("vips", &["rot", &upright, &stored, "d180"]),
        6 => sh("vips", &["rot", &upright, &stored, "d270"]),
        8 => sh("vips", &["rot", &upright, &stored, "d90"]),
        o => panic!("orientation {o}"),
    };
    let out = p(dir, &format!("subject-{orientation}.jpg"));
    sh("vips", &["copy", &stored, &out]);
    if orientation != 1 {
        set_jpeg_orientation(&out, orientation);
    }
    out
}

fn assert_near(actual: f64, expected: f64, what: &str) {
    assert!(
        (actual - expected).abs() <= 0.1,
        "{what}: {actual}, expected about {expected}"
    );
}

#[tokio::test]
async fn focal_point_finds_an_off_centre_subject_after_rotation() {
    if !enabled() {
        return;
    }
    use darkroom::schema::FocalSource;
    // Upright: 400×600 portrait, subject in the top-right quarter.
    for orientation in [1, 6, 8, 3] {
        let env = Env::new();
        let src = subject_jpeg(&env.gen_path(), 400, 600, 300, 120, orientation);
        let input = env.input(&src);
        let r = env
            .run(&input, &set(&[200], &[ImageFormat::Jpeg]), "", false)
            .await
            .unwrap();
        assert_eq!((r.width, r.height), (400, 600), "orientation {orientation}");
        let fp = r.focal_point;
        assert_eq!(
            fp.source,
            FocalSource::Attention,
            "orientation {orientation}"
        );
        assert_near(fp.x, 0.75, &format!("x, orientation {orientation}"));
        assert_near(fp.y, 0.2, &format!("y, orientation {orientation}"));
        // Scratch files are cleaned up.
        let mut left: Vec<String> = std::fs::read_dir(env.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["source", "w200.jpg"]);
    }
}

#[tokio::test]
async fn focal_point_of_a_flat_image_is_the_centre() {
    if !enabled() {
        return;
    }
    use darkroom::schema::FocalPoint;
    let env = Env::new();
    let dir = env.gen_path();
    let black = p(&dir, "black.v");
    sh("vips", &["black", &black, "300", "200", "--bands", "3"]);
    let src = p(&dir, "flat.png");
    sh("vips", &["copy", &black, &src, "--interpretation", "srgb"]);
    let input = env.input(&src);
    let r = env
        .run(&input, &set(&[100], &[ImageFormat::Jpeg]), "", false)
        .await
        .unwrap();
    assert_eq!(r.focal_point, FocalPoint::CENTER);
}
