//! Parsing `vipsheader` output.
//!
//! `vipsheader FILE...` prints one summary line per file:
//! `FILE: 4032x3024 uchar, 3 bands, srgb, jpegload`.
//! `vipsheader -a FILE` prints that line, then one `name: value` line per field
//! (`width: 4032`, `orientation: 6`, `icc-profile-data: 536 bytes of binary data`, ...).

/// The fields of one image header that the pipeline needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VipsHeader {
    pub width: u32,
    pub height: u32,
    pub bands: u32,
    /// Band format nickname: `uchar`, `ushort`, `float`, ...
    pub format: String,
    /// Interpretation nickname: `srgb`, `rgb16`, `b-w`, `grey16`, `cmyk`, ...
    pub interpretation: String,
    /// Loader nickname without `_source`/`_file`/`_buffer`, e.g. `jpegload`.
    pub loader: Option<String>,
    /// EXIF orientation as libvips reports it (1 to 8; 1 when absent or invalid).
    pub orientation: u8,
    pub has_icc: bool,
    pub n_pages: u32,
}

impl VipsHeader {
    pub fn has_alpha(&self) -> bool {
        self.bands == 2 || self.bands == 4
    }
}

/// One summary line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    pub width: u32,
    pub height: u32,
    pub format: String,
    pub bands: u32,
    pub interpretation: String,
    pub loader: Option<String>,
}

impl Summary {
    pub fn has_alpha(&self) -> bool {
        self.bands == 2 || self.bands == 4
    }
}

/// Strip the variant suffix libvips may add to a loader nickname.
pub fn normalise_loader(loader: &str) -> String {
    let l = loader.trim();
    for suffix in ["_source", "_file", "_buffer"] {
        if let Some(base) = l.strip_suffix(suffix) {
            return base.to_string();
        }
    }
    l.to_string()
}

/// Parse the value part of a summary line: `4032x3024 uchar, 3 bands, srgb, jpegload`.
pub fn parse_summary_value(value: &str) -> Option<Summary> {
    let mut parts = value.trim().split(", ");
    let mut first = parts.next()?.split_whitespace();
    let (w, h) = first.next()?.split_once('x')?;
    let width = w.parse().ok()?;
    let height = h.parse().ok()?;
    let format = first.next()?.to_string();
    let bands = parts.next()?.split_whitespace().next()?.parse().ok()?;
    let interpretation = parts.next()?.trim().to_string();
    let loader = parts.next().map(normalise_loader).filter(|l| !l.is_empty());
    Some(Summary {
        width,
        height,
        format,
        bands,
        interpretation,
        loader,
    })
}

/// Parse `vipsheader FILE...` output into `(file, summary)` pairs. Lines that do not
/// parse are skipped.
pub fn parse_summaries(text: &str) -> Vec<(String, Summary)> {
    text.lines()
        .filter_map(|line| {
            let (file, value) = line.rsplit_once(": ")?;
            Some((file.to_string(), parse_summary_value(value)?))
        })
        .collect()
}

/// Parse `vipsheader -a FILE` output.
pub fn parse_all(text: &str) -> Result<VipsHeader, String> {
    let mut h = VipsHeader {
        width: 0,
        height: 0,
        bands: 0,
        format: String::new(),
        interpretation: String::new(),
        loader: None,
        orientation: 1,
        has_icc: false,
        n_pages: 1,
    };
    let mut lines = text.lines();
    // The summary line comes first; the named fields below override it.
    let summary = lines
        .clone()
        .next()
        .and_then(|first| first.rsplit_once(": "))
        .and_then(|(_, value)| parse_summary_value(value));
    if let Some(s) = summary {
        h.width = s.width;
        h.height = s.height;
        h.bands = s.bands;
        h.format = s.format;
        h.interpretation = s.interpretation;
        h.loader = s.loader;
        lines.next();
    }
    for line in lines {
        let Some((key, value)) = line.split_once(": ") else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "width" => h.width = value.parse().map_err(|_| "bad width")?,
            "height" => h.height = value.parse().map_err(|_| "bad height")?,
            "bands" => h.bands = value.parse().map_err(|_| "bad band count")?,
            "format" => h.format = value.to_string(),
            "interpretation" => h.interpretation = value.to_string(),
            "vips-loader" => h.loader = Some(normalise_loader(value)).filter(|l| !l.is_empty()),
            "orientation" => {
                h.orientation = value
                    .parse::<u8>()
                    .ok()
                    .filter(|o| (1..=8).contains(o))
                    .unwrap_or(1)
            }
            "icc-profile-data" => h.has_icc = !value.starts_with("0 bytes"),
            "n-pages" => h.n_pages = value.parse().unwrap_or(1).max(1),
            _ => {}
        }
    }
    if h.width == 0 || h.height == 0 || h.bands == 0 {
        return Err("no image size in the header".into());
    }
    Ok(h)
}

#[cfg(test)]
mod tests {
    use super::*;

    const JPEG6: &str = include_str!("fixtures/jpeg_orientation6.txt");
    const HEIC_P3: &str = include_str!("fixtures/heic_p3.txt");
    const PNG_ALPHA16: &str = include_str!("fixtures/png_alpha16.txt");

    #[test]
    fn jpeg_with_orientation_6() {
        let h = parse_all(JPEG6).unwrap();
        assert_eq!((h.width, h.height, h.bands), (4032, 3024, 3));
        assert_eq!(h.format, "uchar");
        assert_eq!(h.interpretation, "srgb");
        assert_eq!(h.loader.as_deref(), Some("jpegload"));
        assert_eq!(h.orientation, 6);
        assert!(h.has_icc);
        assert_eq!(h.n_pages, 1);
        assert!(!h.has_alpha());
    }

    #[test]
    fn heic_with_p3_profile() {
        let h = parse_all(HEIC_P3).unwrap();
        assert_eq!((h.width, h.height), (5712, 4284));
        assert_eq!(h.loader.as_deref(), Some("heifload"));
        // libheif applies the rotation itself; libvips reports no orientation.
        assert_eq!(h.orientation, 1);
        assert!(h.has_icc);
    }

    #[test]
    fn png_with_alpha_16_bit() {
        let h = parse_all(PNG_ALPHA16).unwrap();
        assert_eq!((h.width, h.height, h.bands), (640, 480, 4));
        assert_eq!(h.format, "ushort");
        assert_eq!(h.interpretation, "rgb16");
        assert_eq!(h.loader.as_deref(), Some("pngload"));
        assert!(!h.has_icc);
        assert!(h.has_alpha());
    }

    #[test]
    fn fields_without_summary_line_and_bad_orientation() {
        let h = parse_all(
            "width: 10\nheight: 20\nbands: 1\nformat: uchar\ninterpretation: b-w\n\
             orientation: 42\nvips-loader: gifload_source\nn-pages: 7\n",
        )
        .unwrap();
        assert_eq!((h.width, h.height, h.bands), (10, 20, 1));
        assert_eq!(h.orientation, 1);
        assert_eq!(h.loader.as_deref(), Some("gifload"));
        assert_eq!(h.n_pages, 7);
    }

    #[test]
    fn empty_or_garbage_is_an_error() {
        assert!(parse_all("").is_err());
        assert!(parse_all("hello\nworld\n").is_err());
        assert!(parse_all("width: x\n").is_err());
    }

    #[test]
    fn summaries_of_several_files() {
        let text = "/w/a b/w400.jpg: 400x300 uchar, 3 bands, srgb, jpegload\n\
                    /w/a b/w400.avif: 400x300 uchar, 4 bands, srgb, heifload\n\
                    /w/x.v: 2x1 ushort, 1 band, grey16, vipsload\n\
                    junk\n";
        let s = parse_summaries(text);
        assert_eq!(s.len(), 3);
        assert_eq!(s[0].0, "/w/a b/w400.jpg");
        assert_eq!((s[0].1.width, s[0].1.height), (400, 300));
        assert!(s[1].1.has_alpha());
        assert_eq!(s[2].1.bands, 1);
        assert_eq!(s[2].1.format, "ushort");
        assert_eq!(s[2].1.loader.as_deref(), Some("vipsload"));
    }
}
