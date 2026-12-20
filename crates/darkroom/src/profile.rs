//! Processing profiles. A profile says what to produce for a photo source and/or a
//! video source. The job kind comes from sniffing the source; a profile without a
//! section for that kind rejects the job with `415 unsupported_format`.

use std::collections::BTreeMap;

use serde::Deserialize;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    #[serde(default)]
    pub photo: Option<PhotoProfile>,
    #[serde(default)]
    pub video: Option<VideoProfile>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageFormat {
    Avif,
    Jpeg,
    Webp,
}

impl ImageFormat {
    /// The `format` value in responses.
    pub fn name(self) -> &'static str {
        match self {
            ImageFormat::Avif => "avif",
            ImageFormat::Jpeg => "jpeg",
            ImageFormat::Webp => "webp",
        }
    }
    /// File extension used in output keys.
    pub fn extension(self) -> &'static str {
        match self {
            ImageFormat::Avif => "avif",
            ImageFormat::Jpeg => "jpg",
            ImageFormat::Webp => "webp",
        }
    }
    pub fn mime(self) -> &'static str {
        match self {
            ImageFormat::Avif => "image/avif",
            ImageFormat::Jpeg => "image/jpeg",
            ImageFormat::Webp => "image/webp",
        }
    }
}

/// Encoder settings shared by photos and posters.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ImageQuality {
    pub avif_quality: u8,
    /// libvips AVIF effort, 0 (fast) to 9 (slow).
    pub avif_effort: u8,
    pub jpeg_quality: u8,
    pub webp_quality: u8,
}

impl Default for ImageQuality {
    fn default() -> Self {
        Self {
            avif_quality: 50,
            avif_effort: 4,
            jpeg_quality: 82,
            webp_quality: 80,
        }
    }
}

/// A set of resized still images: `{prefix}{name}w{width}.{ext}` for every width and format.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageSet {
    /// Target widths in pixels. Never enlarged: widths at or above the source width are
    /// skipped, and if every width is skipped the source width itself is used once.
    pub widths: Vec<u32>,
    pub formats: Vec<ImageFormat>,
    #[serde(default)]
    pub quality: ImageQuality,
}

impl ImageSet {
    fn validate(&self) -> Result<(), String> {
        if self.widths.is_empty() || self.formats.is_empty() {
            return Err("widths and formats must not be empty".into());
        }
        if self.widths.iter().any(|&w| !(16..=16384).contains(&w)) {
            return Err("widths must be between 16 and 16384".into());
        }
        let q = &self.quality;
        if [q.avif_quality, q.jpeg_quality, q.webp_quality]
            .iter()
            .any(|&v| !(1..=100).contains(&v))
            || q.avif_effort > 9
        {
            return Err("qualities must be 1-100 and avif_effort 0-9".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhotoProfile {
    #[serde(flatten)]
    pub images: ImageSet,
    #[serde(default = "yes")]
    pub thumbhash: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoProfile {
    /// One MP4 per rendition: `{prefix}video-{label}.mp4`.
    pub renditions: Vec<VideoRendition>,
    /// Still frame: `{prefix}poster-w{width}.{ext}`.
    pub poster: PosterProfile,
    /// Short silent loop: `{prefix}preview.mp4`.
    #[serde(default)]
    pub preview: PreviewProfile,
    /// Thumbhash of the poster frame.
    #[serde(default = "yes")]
    pub thumbhash: bool,
    /// ffmpeg `tonemap` curve used for HDR sources.
    #[serde(default = "default_tonemap")]
    pub tonemap: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoRendition {
    /// Used in the key: `video-{label}.mp4`. Letters, digits, `-` and `_` only.
    pub label: String,
    /// Longest side in pixels; never enlarged. Orientation is kept.
    pub max_long_edge: u32,
    #[serde(default = "default_crf")]
    pub crf: u8,
    #[serde(default = "default_maxrate")]
    pub maxrate: String,
    #[serde(default = "default_bufsize")]
    pub bufsize: String,
    /// The source frame rate is kept up to this value.
    #[serde(default = "default_max_fps")]
    pub max_fps: f64,
    /// x264 preset.
    #[serde(default = "default_preset")]
    pub preset: String,
    #[serde(default = "default_audio_bitrate")]
    pub audio_bitrate: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PosterProfile {
    #[serde(flatten)]
    pub images: ImageSet,
    /// Frame time in seconds; clips shorter than twice this use their middle frame.
    #[serde(default = "default_poster_at")]
    pub at_s: f64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct PreviewProfile {
    pub enabled: bool,
    /// Start time; clips shorter than `start_s + duration_s` use the whole clip.
    pub start_s: f64,
    pub duration_s: f64,
    pub long_edge: u32,
    pub fps: f64,
    pub crf: u8,
    pub maxrate: String,
    pub bufsize: String,
}

impl Default for PreviewProfile {
    fn default() -> Self {
        Self {
            enabled: true,
            start_s: 1.0,
            duration_s: 3.0,
            long_edge: 480,
            fps: 24.0,
            crf: 28,
            maxrate: "900k".into(),
            bufsize: "1800k".into(),
        }
    }
}

fn yes() -> bool {
    true
}
fn default_tonemap() -> String {
    "hable".into()
}
fn default_crf() -> u8 {
    23
}
fn default_maxrate() -> String {
    "6M".into()
}
fn default_bufsize() -> String {
    "12M".into()
}
fn default_max_fps() -> f64 {
    60.0
}
fn default_preset() -> String {
    "medium".into()
}
fn default_audio_bitrate() -> String {
    "128k".into()
}
fn default_poster_at() -> f64 {
    1.0
}

impl Profile {
    pub fn validate(&self) -> Result<(), String> {
        if self.photo.is_none() && self.video.is_none() {
            return Err("needs a photo or a video section".into());
        }
        if let Some(p) = &self.photo {
            p.images.validate()?;
        }
        if let Some(v) = &self.video {
            if v.renditions.is_empty() {
                return Err("video.renditions must not be empty".into());
            }
            let mut labels = std::collections::HashSet::new();
            for r in &v.renditions {
                let ok = !r.label.is_empty()
                    && r.label.len() <= 32
                    && r.label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
                if !ok || !labels.insert(r.label.as_str()) {
                    return Err(format!("bad or duplicate rendition label {:?}", r.label));
                }
                if !(16..=8192).contains(&r.max_long_edge) || r.crf > 51 || r.max_fps <= 0.0 {
                    return Err(format!("rendition {}: bad size, crf or fps", r.label));
                }
            }
            v.poster.images.validate()?;
            if v.preview.enabled
                && (v.preview.duration_s <= 0.0 || v.preview.long_edge < 16 || v.preview.fps <= 0.0)
            {
                return Err("preview: bad duration, size or fps".into());
            }
        }
        Ok(())
    }
}

/// Built-in profiles (contract v1, "Default profiles", with amendment 2).
pub fn default_profiles() -> BTreeMap<String, Profile> {
    let web_widths = vec![400, 800, 1600, 2400];
    let web_formats = vec![ImageFormat::Avif, ImageFormat::Jpeg];
    let mut map = BTreeMap::new();
    map.insert(
        "web-photo".to_string(),
        Profile {
            photo: Some(PhotoProfile {
                images: ImageSet {
                    widths: web_widths.clone(),
                    formats: web_formats.clone(),
                    quality: ImageQuality::default(),
                },
                thumbhash: true,
            }),
            video: None,
        },
    );
    map.insert(
        "web-video".to_string(),
        Profile {
            photo: None,
            video: Some(VideoProfile {
                renditions: vec![VideoRendition {
                    label: "1080p".into(),
                    max_long_edge: 1920,
                    crf: default_crf(),
                    maxrate: default_maxrate(),
                    bufsize: default_bufsize(),
                    max_fps: default_max_fps(),
                    preset: default_preset(),
                    audio_bitrate: default_audio_bitrate(),
                }],
                poster: PosterProfile {
                    images: ImageSet {
                        widths: web_widths,
                        formats: web_formats,
                        quality: ImageQuality::default(),
                    },
                    at_s: default_poster_at(),
                },
                preview: PreviewProfile::default(),
                thumbhash: true,
                tonemap: default_tonemap(),
            }),
        },
    );
    map
}

/// Widths to produce for a source of `source_width` pixels: the configured widths below
/// the source width, or the source width alone if none is below it. Sorted, deduplicated.
pub fn effective_widths(configured: &[u32], source_width: u32) -> Vec<u32> {
    let mut widths: Vec<u32> = configured
        .iter()
        .copied()
        .filter(|&w| w < source_width)
        .collect();
    widths.sort_unstable();
    widths.dedup();
    if widths.is_empty() {
        widths.push(source_width.max(1));
    }
    widths
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_validate() {
        for (name, p) in default_profiles() {
            p.validate().unwrap_or_else(|e| panic!("{name}: {e}"));
        }
    }

    #[test]
    fn never_enlarges() {
        assert_eq!(
            effective_widths(&[400, 800, 1600, 2400], 4032),
            vec![400, 800, 1600, 2400]
        );
        assert_eq!(
            effective_widths(&[400, 800, 1600, 2400], 1000),
            vec![400, 800]
        );
        assert_eq!(effective_widths(&[400, 800, 1600, 2400], 800), vec![400]);
        assert_eq!(effective_widths(&[400, 800], 300), vec![300]);
        assert_eq!(effective_widths(&[800, 400, 400], 5000), vec![400, 800]);
    }

    #[test]
    fn rejects_bad_labels() {
        let mut p = default_profiles().remove("web-video").unwrap();
        p.video.as_mut().unwrap().renditions[0].label = "../x".into();
        assert!(p.validate().is_err());
    }
}
