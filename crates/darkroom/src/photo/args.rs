//! Pure construction of `vips` / `vipsheader` command lines (libvips 8.16).
//!
//! Every path passed here is absolute and lives in the job's scratch directory.
//! Save options use libvips' `filename[option=value,...]` syntax.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::error::JobError;
use crate::profile::{ImageFormat, ImageQuality};

use super::header::{Summary, VipsHeader};

/// libvips' largest coordinate (`VIPS_MAX_COORD`); used as the thumbnail height so
/// only the width constrains the resize.
pub const UNBOUNDED_HEIGHT: u32 = 10_000_000;

/// Loaders accepted for input. Anything else is `unsupported_format`, even if the
/// installed libvips could read it.
pub const ALLOWED_LOADERS: &[&str] = &[
    "jpegload", "pngload", "webpload", "heifload", "tiffload", "gifload",
];

/// Colour space of a resized image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ColourTarget {
    /// Converted to sRGB with libvips' built-in profile, which stays attached.
    Srgb,
    /// Pixels stay in the source's RGB space and its ICC profile (e.g. Display P3) is kept.
    Source,
}

impl ColourTarget {
    pub fn tag(self) -> &'static str {
        match self {
            ColourTarget::Srgb => "srgb",
            ColourTarget::Source => "src",
        }
    }
}

/// JPEG always goes to sRGB. AVIF and WebP keep the source's own RGB profile when it
/// has one (Display P3 on iPhones), otherwise sRGB. CMYK, grey, Lab and other spaces
/// are converted to sRGB.
pub fn colour_target(format: ImageFormat, src: &VipsHeader) -> ColourTarget {
    let rgb = matches!(src.bands, 3 | 4) && matches!(src.interpretation.as_str(), "srgb" | "rgb16");
    match format {
        ImageFormat::Jpeg => ColourTarget::Srgb,
        ImageFormat::Avif | ImageFormat::Webp if src.has_icc && rgb => ColourTarget::Source,
        ImageFormat::Avif | ImageFormat::Webp => ColourTarget::Srgb,
    }
}

/// `{prefix}w{width}.{ext}`, e.g. `w400.jpg` or `poster-w400.avif`.
pub fn output_file_name(prefix: &str, width: u32, format: ImageFormat) -> String {
    format!("{prefix}w{width}.{}", format.extension())
}

/// `name_prefix` comes from code (`""` or `"poster-"`), but it becomes part of file
/// names and output keys, so keep it to a safe alphabet.
pub fn check_name_prefix(prefix: &str) -> Result<(), JobError> {
    let ok = prefix.len() <= 32
        && prefix
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    if ok {
        Ok(())
    } else {
        Err(JobError::internal("invalid image name prefix"))
    }
}

/// Tag for intermediate file names, so photo and poster runs in one scratch
/// directory never collide.
pub fn intermediate_tag(prefix: &str) -> String {
    let p = prefix.trim_end_matches(['-', '_']);
    if p.is_empty() {
        "photo".into()
    } else {
        p.to_string()
    }
}

/// Decompression-bomb guard, from the header only.
pub fn check_megapixels(width: u32, height: u32, max_megapixels: f64) -> Result<(), JobError> {
    let mp = width as f64 * height as f64 / 1_000_000.0;
    if mp > max_megapixels {
        return Err(JobError::too_large(format!(
            "image is {width}x{height} ({mp:.1} megapixels); the limit is {max_megapixels} megapixels"
        )));
    }
    Ok(())
}

/// Size after applying EXIF `orientation` (5 to 8 swap the sides).
pub fn rotated_size(width: u32, height: u32, orientation: u8) -> (u32, u32) {
    if (5..=8).contains(&orientation) {
        (height, width)
    } else {
        (width, height)
    }
}

/// Only the loaders in [`ALLOWED_LOADERS`] may read input.
pub fn check_loader(h: &VipsHeader) -> Result<(), JobError> {
    match h.loader.as_deref() {
        Some(l) if ALLOWED_LOADERS.contains(&l) => Ok(()),
        Some(l) => Err(JobError::unsupported(format!(
            "unsupported image format (libvips loader {l})"
        ))),
        None => Err(JobError::unsupported("unsupported image format")),
    }
}

/// A path for libvips. Refuses non-UTF-8 paths and paths with `[` or `]`, which
/// libvips would read as load/save options.
pub fn vips_path(path: &Path) -> Result<&str, JobError> {
    match path.to_str() {
        Some(s) if path.is_absolute() && !s.contains(['[', ']']) => Ok(s),
        _ => Err(JobError::internal(
            "scratch paths must be absolute UTF-8 without '[' or ']'",
        )),
    }
}

/// `path[options]`.
pub fn with_options(path: &Path, options: &str) -> OsString {
    let mut s = path.as_os_str().to_owned();
    s.push("[");
    s.push(options);
    s.push("]");
    s
}

fn os(items: &[&str]) -> Vec<OsString> {
    items.iter().map(OsString::from).collect()
}

/// `vipsheader -a FILE`.
pub fn header_all_args(path: &Path) -> Vec<OsString> {
    vec!["-a".into(), path.into()]
}

/// `vipsheader FILE...` (one summary line per file).
pub fn header_summary_args(paths: &[PathBuf]) -> Vec<OsString> {
    paths.iter().map(OsString::from).collect()
}

/// `vips autorot IN OUT.v`: decode once with the loader's defaults (HEIF primary
/// image, first page of GIF/WebP/TIFF), rotate upright, drop the orientation tag.
pub fn autorot_args(input: &Path, out: &Path) -> Vec<OsString> {
    vec!["autorot".into(), input.into(), out.into()]
}

/// `vips thumbnail IN OUT WIDTH --height H --size down [--export-profile srgb]`.
/// Lanczos3 (libvips' default kernel), alpha premultiplied while resizing, never
/// enlarged. With `Srgb` the image is imported with its embedded profile (or sRGB /
/// CMYK by default) and exported to sRGB; with `Source` no colour transform is made
/// (CMYK sources are never given `Source`).
pub fn thumbnail_args(
    src: &Path,
    out: &Path,
    width: u32,
    height: Option<u32>,
    target: ColourTarget,
) -> Vec<OsString> {
    let mut v = vec!["thumbnail".into(), src.into(), out.into()];
    v.extend(os(&[
        &width.to_string(),
        "--height",
        &height.unwrap_or(UNBOUNDED_HEIGHT).to_string(),
        "--size",
        "down",
    ]));
    if target == ColourTarget::Srgb {
        v.extend(os(&["--export-profile", "srgb"]));
    }
    v
}

/// If a resized image is not 8-bit, the colour space to convert it to before saving
/// (`vips colourspace` scales 16-bit to 8-bit and keeps the ICC profile).
pub fn eight_bit_space(s: &Summary) -> Option<&'static str> {
    if s.format == "uchar" {
        return None;
    }
    match s.interpretation.as_str() {
        "grey16" | "b-w" => Some("b-w"),
        _ => Some("srgb"),
    }
}

/// `vips colourspace IN OUT SPACE`.
pub fn colourspace_args(src: &Path, out: &Path, space: &str) -> Vec<OsString> {
    vec!["colourspace".into(), src.into(), out.into(), space.into()]
}

/// Saver options. Every saver gets `keep=icc`: EXIF (and with it orientation, GPS,
/// maker notes), XMP and IPTC are dropped; only the ICC profile is written.
pub fn save_options(format: ImageFormat, q: &ImageQuality) -> String {
    match format {
        // libjpeg-turbo: progressive + optimised Huffman tables; 4:2:0 below Q 90.
        ImageFormat::Jpeg => format!(
            "Q={},interlace=true,optimize_coding=true,keep=icc",
            q.jpeg_quality
        ),
        // libheif + AV1 encoder: 8-bit, 4:2:0.
        ImageFormat::Avif => format!(
            "Q={},effort={},bitdepth=8,subsample_mode=on,compression=av1,keep=icc",
            q.avif_quality, q.avif_effort
        ),
        ImageFormat::Webp => format!("Q={},keep=icc", q.webp_quality),
    }
}

/// Write the 8-bit resized image `src` to `out` as `format`. JPEG has no alpha, so
/// an image with alpha is flattened onto white (`vips flatten --background 255`);
/// AVIF and WebP keep alpha (`vips copy`).
pub fn encode_args(
    src: &Path,
    out: &Path,
    format: ImageFormat,
    q: &ImageQuality,
    has_alpha: bool,
) -> Vec<OsString> {
    let target = with_options(out, &save_options(format, q));
    if format == ImageFormat::Jpeg && has_alpha {
        vec![
            "flatten".into(),
            src.into(),
            target,
            "--background".into(),
            "255".into(),
        ]
    } else {
        vec!["copy".into(), src.into(), target]
    }
}

/// `vips bandjoin_const IN OUT 255`: add an opaque alpha band.
pub fn add_alpha_args(src: &Path, out: &Path) -> Vec<OsString> {
    vec![
        "bandjoin_const".into(),
        src.into(),
        out.into(),
        "255".into(),
    ]
}

/// `vips rawsave IN OUT`: raw interleaved pixels, no header.
pub fn rawsave_args(src: &Path, out: &Path) -> Vec<OsString> {
    vec!["rawsave".into(), src.into(), out.into()]
}

/// `vips smartcrop IN OUT W H --interesting attention --attention-x --attention-y`:
/// prints the centre of attention of `IN` (in its pixels) as two lines. The crop is
/// the whole image, so `OUT` is only a by-product.
pub fn smartcrop_args(src: &Path, out: &Path, width: u32, height: u32) -> Vec<OsString> {
    let mut v = vec!["smartcrop".into(), src.into(), out.into()];
    v.extend(os(&[
        &width.to_string(),
        &height.to_string(),
        "--interesting",
        "attention",
        "--attention-x",
        "--attention-y",
    ]));
    v
}

/// Parse `smartcrop`'s printed `attention-x` and `attention-y`. `None` when the output
/// is not two numbers, or is (0, 0): libvips reports that when nothing stands out,
/// for example in a flat image.
pub fn parse_attention(stdout: &str) -> Option<(u32, u32)> {
    let mut nums = stdout.split_whitespace().map(|s| s.parse::<u32>());
    let (Some(Ok(x)), Some(Ok(y)), None) = (nums.next(), nums.next(), nums.next()) else {
        return None;
    };
    (x, y).ne(&(0, 0)).then_some((x, y))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCode;
    use crate::profile::effective_widths;

    fn strs(v: &[OsString]) -> Vec<String> {
        v.iter().map(|s| s.to_string_lossy().into_owned()).collect()
    }

    fn header(bands: u32, interp: &str, icc: bool) -> VipsHeader {
        VipsHeader {
            width: 100,
            height: 100,
            bands,
            format: "uchar".into(),
            interpretation: interp.into(),
            loader: Some("jpegload".into()),
            orientation: 1,
            has_icc: icc,
            n_pages: 1,
        }
    }

    #[test]
    fn every_saver_keeps_only_icc() {
        let q = ImageQuality::default();
        for f in [ImageFormat::Avif, ImageFormat::Jpeg, ImageFormat::Webp] {
            let o = save_options(f, &q);
            assert!(o.ends_with(",keep=icc"), "{o}");
            assert!(!o.contains("strip"), "{o}");
        }
    }

    #[test]
    fn saver_quality_options() {
        let q = ImageQuality {
            avif_quality: 50,
            avif_effort: 4,
            jpeg_quality: 82,
            webp_quality: 80,
        };
        assert_eq!(
            save_options(ImageFormat::Jpeg, &q),
            "Q=82,interlace=true,optimize_coding=true,keep=icc"
        );
        assert_eq!(
            save_options(ImageFormat::Avif, &q),
            "Q=50,effort=4,bitdepth=8,subsample_mode=on,compression=av1,keep=icc"
        );
        assert_eq!(save_options(ImageFormat::Webp, &q), "Q=80,keep=icc");
    }

    #[test]
    fn encode_command_lines() {
        let q = ImageQuality::default();
        let src = Path::new("/w/photo-w400-srgb.v");
        assert_eq!(
            strs(&encode_args(
                src,
                Path::new("/w/w400.jpg"),
                ImageFormat::Jpeg,
                &q,
                false
            )),
            [
                "copy",
                "/w/photo-w400-srgb.v",
                "/w/w400.jpg[Q=82,interlace=true,optimize_coding=true,keep=icc]"
            ]
        );
        assert_eq!(
            strs(&encode_args(
                src,
                Path::new("/w/w400.jpg"),
                ImageFormat::Jpeg,
                &q,
                true
            )),
            [
                "flatten",
                "/w/photo-w400-srgb.v",
                "/w/w400.jpg[Q=82,interlace=true,optimize_coding=true,keep=icc]",
                "--background",
                "255"
            ]
        );
        // AVIF keeps alpha.
        assert_eq!(
            strs(&encode_args(
                src,
                Path::new("/w/w400.avif"),
                ImageFormat::Avif,
                &q,
                true
            ))[0],
            "copy"
        );
    }

    #[test]
    fn thumbnail_exports_srgb_only_for_srgb_target() {
        let a = strs(&thumbnail_args(
            Path::new("/w/d.v"),
            Path::new("/w/r.v"),
            800,
            None,
            ColourTarget::Srgb,
        ));
        assert_eq!(
            a,
            [
                "thumbnail",
                "/w/d.v",
                "/w/r.v",
                "800",
                "--height",
                "10000000",
                "--size",
                "down",
                "--export-profile",
                "srgb"
            ]
        );
        let b = strs(&thumbnail_args(
            Path::new("/w/d.v"),
            Path::new("/w/r.v"),
            100,
            Some(100),
            ColourTarget::Source,
        ));
        assert_eq!(
            b,
            [
                "thumbnail",
                "/w/d.v",
                "/w/r.v",
                "100",
                "--height",
                "100",
                "--size",
                "down"
            ]
        );
    }

    #[test]
    fn colour_targets() {
        let p3 = header(3, "srgb", true);
        assert_eq!(colour_target(ImageFormat::Jpeg, &p3), ColourTarget::Srgb);
        assert_eq!(colour_target(ImageFormat::Avif, &p3), ColourTarget::Source);
        assert_eq!(colour_target(ImageFormat::Webp, &p3), ColourTarget::Source);
        let p3_16 = header(4, "rgb16", true);
        assert_eq!(
            colour_target(ImageFormat::Avif, &p3_16),
            ColourTarget::Source
        );
        let untagged = header(3, "srgb", false);
        assert_eq!(
            colour_target(ImageFormat::Avif, &untagged),
            ColourTarget::Srgb
        );
        let cmyk = header(4, "cmyk", true);
        assert_eq!(colour_target(ImageFormat::Avif, &cmyk), ColourTarget::Srgb);
        let grey = header(1, "b-w", true);
        assert_eq!(colour_target(ImageFormat::Webp, &grey), ColourTarget::Srgb);
    }

    #[test]
    fn eight_bit_conversion() {
        let s = |format: &str, interp: &str| Summary {
            width: 1,
            height: 1,
            format: format.into(),
            bands: 3,
            interpretation: interp.into(),
            loader: None,
        };
        assert_eq!(eight_bit_space(&s("uchar", "srgb")), None);
        assert_eq!(eight_bit_space(&s("ushort", "rgb16")), Some("srgb"));
        assert_eq!(eight_bit_space(&s("ushort", "grey16")), Some("b-w"));
        assert_eq!(eight_bit_space(&s("float", "scrgb")), Some("srgb"));
    }

    #[test]
    fn file_names_with_and_without_poster_prefix() {
        assert_eq!(output_file_name("", 400, ImageFormat::Jpeg), "w400.jpg");
        assert_eq!(output_file_name("", 2400, ImageFormat::Avif), "w2400.avif");
        assert_eq!(
            output_file_name("poster-", 800, ImageFormat::Webp),
            "poster-w800.webp"
        );
        assert_eq!(intermediate_tag(""), "photo");
        assert_eq!(intermediate_tag("poster-"), "poster");
        assert!(check_name_prefix("").is_ok());
        assert!(check_name_prefix("poster-").is_ok());
        assert!(check_name_prefix("../").is_err());
        assert!(check_name_prefix("a/b").is_err());
    }

    #[test]
    fn never_enlarges_after_rotation() {
        // A 4032x3024 JPEG with orientation 6 is 3024 wide once upright.
        let (w, h) = rotated_size(4032, 3024, 6);
        assert_eq!((w, h), (3024, 4032));
        assert_eq!(rotated_size(4032, 3024, 3), (4032, 3024));
        assert_eq!(rotated_size(4032, 3024, 8), (3024, 4032));
        assert_eq!(
            effective_widths(&[400, 800, 1600, 2400, 3200], w),
            vec![400, 800, 1600, 2400]
        );
        assert_eq!(effective_widths(&[400, 800], 300), vec![300]);
    }

    #[test]
    fn megapixel_guard() {
        // 48 MP iPhone photo under the default limit.
        assert!(check_megapixels(8064, 6048, 120.0).is_ok());
        assert!(check_megapixels(10_000, 12_000, 120.0).is_ok());
        let err = check_megapixels(10_000, 12_001, 120.0).unwrap_err();
        assert_eq!(err.code, ErrorCode::TooLarge);
        assert!(err.message.contains("120"), "{}", err.message);
        // No overflow on absurd headers.
        assert!(check_megapixels(u32::MAX, u32::MAX, 120.0).is_err());
    }

    #[test]
    fn loader_allow_list() {
        let mut h = header(3, "srgb", false);
        for l in ALLOWED_LOADERS {
            h.loader = Some((*l).into());
            assert!(check_loader(&h).is_ok());
        }
        for l in [
            "magickload",
            "svgload",
            "pdfload",
            "vipsload",
            "matrixload",
            "jxlload",
        ] {
            h.loader = Some(l.into());
            assert_eq!(
                check_loader(&h).unwrap_err().code,
                ErrorCode::UnsupportedFormat
            );
        }
        h.loader = None;
        assert_eq!(
            check_loader(&h).unwrap_err().code,
            ErrorCode::UnsupportedFormat
        );
    }

    #[test]
    fn vips_paths() {
        assert!(vips_path(Path::new("/tmp/darkroom/j1/source")).is_ok());
        assert!(vips_path(Path::new("relative/source")).is_err());
        assert!(vips_path(Path::new("/tmp/x[Q=1]")).is_err());
        assert_eq!(
            with_options(Path::new("/w/a.jpg"), "Q=1"),
            OsString::from("/w/a.jpg[Q=1]")
        );
    }

    #[test]
    fn other_command_lines() {
        let (i, o) = (Path::new("/w/in"), Path::new("/w/out.v"));
        assert_eq!(strs(&header_all_args(i)), ["-a", "/w/in"]);
        assert_eq!(strs(&autorot_args(i, o)), ["autorot", "/w/in", "/w/out.v"]);
        assert_eq!(
            strs(&colourspace_args(i, o, "srgb")),
            ["colourspace", "/w/in", "/w/out.v", "srgb"]
        );
        assert_eq!(
            strs(&add_alpha_args(i, o)),
            ["bandjoin_const", "/w/in", "/w/out.v", "255"]
        );
        assert_eq!(strs(&rawsave_args(i, o)), ["rawsave", "/w/in", "/w/out.v"]);
        assert_eq!(
            strs(&header_summary_args(&[
                PathBuf::from("/w/a"),
                PathBuf::from("/w/b")
            ])),
            ["/w/a", "/w/b"]
        );
        assert_eq!(
            strs(&smartcrop_args(i, o, 400, 300)),
            [
                "smartcrop",
                "/w/in",
                "/w/out.v",
                "400",
                "300",
                "--interesting",
                "attention",
                "--attention-x",
                "--attention-y"
            ]
        );
    }

    #[test]
    fn attention_output() {
        assert_eq!(parse_attention("300\n103\n"), Some((300, 103)));
        assert_eq!(parse_attention("0\n253\n"), Some((0, 253)));
        // Nothing stands out.
        assert_eq!(parse_attention("0\n0\n"), None);
        assert_eq!(parse_attention(""), None);
        assert_eq!(parse_attention("300\n"), None);
        assert_eq!(parse_attention("1\n2\n3\n"), None);
        assert_eq!(parse_attention("-1\n2\n"), None);
        assert_eq!(parse_attention("x\ny\n"), None);
    }
}
