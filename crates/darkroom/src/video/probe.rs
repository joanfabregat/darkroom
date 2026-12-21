//! Parsing `ffprobe -show_format -show_streams -of json` output into typed facts, and
//! turning the facts about a source into the decisions the encoder needs.
//!
//! Everything here is pure so it can be tested with fixture JSON.

use serde_json::Value;

use crate::config::LimitsConfig;
use crate::error::JobError;
use crate::schema::Warning;

/// What ffprobe says about one file.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaInfo {
    /// The first real video stream (cover art and thumbnails skipped).
    pub video: Option<VideoStream>,
    /// The first audio stream ffmpeg can decode, preferring common codecs.
    pub audio: Option<AudioStream>,
    /// Number of audio streams of any kind.
    pub audio_streams: usize,
    /// Container duration, else the video stream's, in seconds.
    pub duration_s: Option<f64>,
    /// ffprobe's demuxer name, e.g. `mov,mp4,m4a,3gp,3g2,mj2`.
    pub format_name: String,
    /// Keys of the container-level tags.
    pub format_tag_keys: Vec<String>,
    /// `(stream index, key)` of every stream-level tag.
    pub stream_tag_keys: Vec<(u32, String)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VideoStream {
    /// Absolute stream index in the file (used with `-map 0:{index}`).
    pub index: u32,
    pub codec: String,
    /// Coded size, before sample aspect ratio and rotation.
    pub width: u32,
    pub height: u32,
    /// Sample aspect ratio when it is known and not 1:1.
    pub sar: Option<(u32, u32)>,
    /// Clockwise rotation a player applies to display the frames: 0, 90, 180 or 270.
    pub rotation_cw: u16,
    pub avg_fps: Option<f64>,
    pub r_fps: Option<f64>,
    pub duration_s: Option<f64>,
    pub color: ColorInfo,
    pub dovi: Option<DoviConfig>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ColorInfo {
    /// ffprobe names: `arib-std-b67`, `smpte2084`, `bt709`, …
    pub transfer: Option<String>,
    pub primaries: Option<String>,
    pub matrix: Option<String>,
    /// `tv` or `pc`.
    pub range: Option<String>,
}

/// Dolby Vision configuration record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DoviConfig {
    pub profile: u32,
    /// `dv_bl_signal_compatibility_id`: 0 none, 1 HDR10, 2 SDR, 4 HLG, 6 HDR10 (Blu-ray).
    pub compatibility_id: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioStream {
    pub index: u32,
    pub codec: String,
    pub sample_rate: Option<u32>,
    pub channels: Option<u32>,
}

/// Parse ffprobe's JSON. Fails only when the JSON itself is unreadable.
pub fn parse(json: &[u8]) -> Result<MediaInfo, String> {
    let root: Value =
        serde_json::from_slice(json).map_err(|e| format!("unreadable ffprobe output: {e}"))?;
    let empty = Vec::new();
    let streams = root
        .get("streams")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let format = root.get("format");

    let mut video = None;
    let mut audio_candidates = Vec::new();
    let mut stream_tag_keys = Vec::new();
    for (pos, s) in streams.iter().enumerate() {
        let index = s
            .get("index")
            .and_then(Value::as_u64)
            .map(|i| i as u32)
            .unwrap_or(pos as u32);
        if let Some(tags) = s.get("tags").and_then(Value::as_object) {
            stream_tag_keys.extend(tags.keys().map(|k| (index, k.clone())));
        }
        match s.get("codec_type").and_then(Value::as_str) {
            Some("video") if video.is_none() && !is_still_picture(s) => {
                video = parse_video(s, index);
            }
            Some("audio") => audio_candidates.push(AudioStream {
                index,
                codec: str_field(s, "codec_name").unwrap_or_default(),
                sample_rate: num_field(s, "sample_rate").map(|v| v as u32),
                channels: num_field(s, "channels").map(|v| v as u32),
            }),
            _ => {}
        }
    }
    let audio_streams = audio_candidates.len();
    let audio = pick_audio(audio_candidates);

    let duration_s = format
        .and_then(|f| num_field(f, "duration"))
        .filter(|d| d.is_finite() && *d > 0.0)
        .or_else(|| video.as_ref().and_then(|v| v.duration_s));
    let format_name = format
        .and_then(|f| str_field(f, "format_name"))
        .unwrap_or_default();
    let format_tag_keys = format
        .and_then(|f| f.get("tags"))
        .and_then(Value::as_object)
        .map(|t| t.keys().cloned().collect())
        .unwrap_or_default();

    Ok(MediaInfo {
        video,
        audio,
        audio_streams,
        duration_s,
        format_name,
        format_tag_keys,
        stream_tag_keys,
    })
}

/// Cover art (`attached_pic`) and timed thumbnails are video streams that are not the
/// video.
fn is_still_picture(s: &Value) -> bool {
    let flag = |k: &str| {
        s.get("disposition")
            .and_then(|d| d.get(k))
            .and_then(Value::as_i64)
            .unwrap_or(0)
            != 0
    };
    flag("attached_pic") || flag("timed_thumbnails")
}

fn parse_video(s: &Value, index: u32) -> Option<VideoStream> {
    let width = num_field(s, "width")? as u32;
    let height = num_field(s, "height")? as u32;
    if width == 0 || height == 0 {
        return None;
    }
    let side_data = s
        .get("side_data_list")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let side = |ty: &str| {
        side_data
            .iter()
            .find(|d| d.get("side_data_type").and_then(Value::as_str) == Some(ty))
    };

    // The display matrix wins over the legacy `rotate` tag. ffprobe reports the matrix
    // rotation counter-clockwise (an iPhone portrait clip says -90); the tag clockwise.
    let rotation_cw = side("Display Matrix")
        .and_then(|d| num_field(d, "rotation"))
        .map(|ccw| -ccw)
        .or_else(|| s.get("tags").and_then(|t| num_field(t, "rotate")))
        .map(normalize_rotation)
        .unwrap_or(0);

    let dovi = side("DOVI configuration record").map(|d| DoviConfig {
        profile: num_field(d, "dv_profile").unwrap_or(0.0) as u32,
        compatibility_id: num_field(d, "dv_bl_signal_compatibility_id").unwrap_or(0.0) as u32,
    });

    let sar = str_field(s, "sample_aspect_ratio")
        .and_then(|r| parse_ratio(&r, ':'))
        .filter(|&(n, d)| n != d);

    let duration_s = num_field(s, "duration")
        .or_else(|| {
            s.get("tags")
                .and_then(|t| t.get("DURATION"))
                .and_then(Value::as_str)
                .and_then(parse_clock)
        })
        .filter(|d| d.is_finite() && *d > 0.0);

    let color = ColorInfo {
        transfer: color_field(s, "color_transfer"),
        primaries: color_field(s, "color_primaries"),
        matrix: color_field(s, "color_space"),
        range: color_field(s, "color_range"),
    };

    Some(VideoStream {
        index,
        codec: str_field(s, "codec_name").unwrap_or_else(|| "unknown".into()),
        width,
        height,
        sar,
        rotation_cw,
        avg_fps: str_field(s, "avg_frame_rate").and_then(|r| parse_rate(&r)),
        r_fps: str_field(s, "r_frame_rate").and_then(|r| parse_rate(&r)),
        duration_s,
        color,
        dovi,
    })
}

/// The first audio stream with a codec ffmpeg names, preferring common ones (an iPhone
/// may carry a spatial-audio track ffmpeg cannot decode next to a stereo AAC one).
fn pick_audio(candidates: Vec<AudioStream>) -> Option<AudioStream> {
    const COMMON: &[&str] = &[
        "aac", "mp3", "ac3", "eac3", "opus", "vorbis", "flac", "alac", "mp2",
    ];
    let usable = |a: &AudioStream| !a.codec.is_empty() && a.codec != "none" && a.codec != "unknown";
    let common =
        |a: &AudioStream| COMMON.contains(&a.codec.as_str()) || a.codec.starts_with("pcm_");
    candidates
        .iter()
        .find(|a| usable(a) && common(a))
        .or_else(|| candidates.iter().find(|a| usable(a)))
        .cloned()
}

fn str_field(v: &Value, k: &str) -> Option<String> {
    v.get(k)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn color_field(v: &Value, k: &str) -> Option<String> {
    str_field(v, k).filter(|s| s != "unknown" && s != "unspecified" && s != "reserved")
}

/// A number that ffprobe prints either as a JSON number or as a string.
fn num_field(v: &Value, k: &str) -> Option<f64> {
    match v.get(k)? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
    .filter(|x: &f64| x.is_finite())
}

fn normalize_rotation(deg: f64) -> u16 {
    let quarter = (deg / 90.0).round() as i64;
    (quarter.rem_euclid(4) * 90) as u16
}

fn parse_ratio(s: &str, sep: char) -> Option<(u32, u32)> {
    let (a, b) = s.split_once(sep)?;
    let (a, b) = (a.trim().parse().ok()?, b.trim().parse().ok()?);
    (a > 0 && b > 0).then_some((a, b))
}

/// `30000/1001` → 29.97; `0/0` → None.
pub fn parse_rate(s: &str) -> Option<f64> {
    let (n, d) = parse_ratio(s, '/')?;
    let r = n as f64 / d as f64;
    (r.is_finite() && r > 0.0 && r < 1_000_000.0).then_some(r)
}

/// Matroska `DURATION` tag: `HH:MM:SS.fraction`.
fn parse_clock(s: &str) -> Option<f64> {
    let mut parts = s.trim().split(':');
    let h: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let sec: f64 = parts.next()?.parse().ok()?;
    parts
        .next()
        .is_none()
        .then_some(h * 3600.0 + m * 60.0 + sec)
}

// ---------------------------------------------------------------- source analysis

/// How colours are converted to 8-bit BT.709.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorPath {
    /// SDR; `matrix` is the swscale name of the source YUV matrix.
    Sdr { matrix: &'static str },
    /// SDR with BT.2020 primaries: gamut conversion, no tone mapping.
    WideGamut,
    /// HLG (also Dolby Vision 8.4): tone mapped.
    Hlg,
    /// PQ / HDR10 (also Dolby Vision 8.1): tone mapped.
    Pq,
}

impl ColorPath {
    pub fn tone_mapped(self) -> bool {
        matches!(self, ColorPath::Hlg | ColorPath::Pq)
    }
}

/// Everything the planner needs to know about the source.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub video: VideoStream,
    pub audio: Option<AudioStream>,
    pub duration_s: f64,
    /// Longest output an encode may write (`limits.max_video_duration_s`). The
    /// duration above comes from the container and a crafted file can understate it;
    /// encodes stop here whatever the streams really hold.
    pub max_encode_s: f64,
    /// Size a player shows, after sample aspect ratio and rotation.
    pub display_width: u32,
    pub display_height: u32,
    pub color: ColorPath,
    /// Source range is full (`pc`).
    pub full_range: bool,
    pub hdr: bool,
    /// Frame rate used for decisions (average, else nominal).
    pub fps: Option<f64>,
    pub warnings: Vec<Warning>,
}

/// Check the probed source against the limits and work out the decisions.
pub fn analyse(info: &MediaInfo, limits: &LimitsConfig) -> Result<Source, JobError> {
    let video = info
        .video
        .clone()
        .ok_or_else(|| JobError::decode("the file has no video stream"))?;
    let megapixels = video.width as f64 * video.height as f64 / 1_000_000.0;
    if megapixels > limits.max_megapixels {
        return Err(JobError::too_large(format!(
            "video frame is {:.1} megapixels; the limit is {}",
            megapixels, limits.max_megapixels
        )));
    }
    let duration_s = info
        .duration_s
        .ok_or_else(|| JobError::decode("the video duration is unknown"))?;
    if duration_s > limits.max_video_duration_s {
        return Err(JobError::too_large(format!(
            "video is {:.1} s long; the limit is {} s",
            duration_s, limits.max_video_duration_s
        )));
    }

    let (display_width, display_height) = display_size(&video);
    let mut warnings = Vec::new();
    let color = color_path(&video, &mut warnings);
    let hdr = color.tone_mapped() || video.dovi.is_some();
    // A nominal rate above 1000 is a time base (90000 in MPEG-TS, VFR phones), not a
    // frame rate.
    let fps = video.avg_fps.or(video.r_fps.filter(|r| *r <= 1000.0));
    Ok(Source {
        full_range: video.color.range.as_deref() == Some("pc"),
        audio: info.audio.clone(),
        video,
        duration_s,
        max_encode_s: limits.max_video_duration_s,
        display_width,
        display_height,
        color,
        hdr,
        fps,
        warnings,
    })
}

/// Coded size corrected by the sample aspect ratio, then swapped for 90°/270°.
pub fn display_size(v: &VideoStream) -> (u32, u32) {
    let mut w = v.width;
    if let Some((n, d)) = v.sar {
        w = ((w as f64 * n as f64 / d as f64).round() as u32).max(1);
    }
    if v.rotation_cw % 180 == 90 {
        (v.height, w)
    } else {
        (w, v.height)
    }
}

fn color_path(v: &VideoStream, warnings: &mut Vec<Warning>) -> ColorPath {
    match v.color.transfer.as_deref() {
        Some("arib-std-b67") => return ColorPath::Hlg,
        Some("smpte2084") => return ColorPath::Pq,
        _ => {}
    }
    if let Some(dv) = v.dovi {
        match dv.compatibility_id {
            4 => return ColorPath::Hlg,
            1 | 6 => return ColorPath::Pq,
            2 => {}
            _ => {
                warnings.push(Warning::new(
                    "dolby_vision_unsupported",
                    format!(
                        "Dolby Vision profile {} has no HDR10, HLG or SDR base layer; \
                         colours may be wrong",
                        dv.profile
                    ),
                ));
                return ColorPath::Pq;
            }
        }
    }
    if v.color.primaries.as_deref() == Some("bt2020") {
        return ColorPath::WideGamut;
    }
    ColorPath::Sdr {
        matrix: sws_matrix(v),
    }
}

/// swscale name of the source matrix; untagged sources follow the usual player rule
/// (HD and larger is BT.709, SD is BT.601).
fn sws_matrix(v: &VideoStream) -> &'static str {
    match v.color.matrix.as_deref() {
        Some("bt709") => "bt709",
        Some("smpte170m") | Some("bt470bg") => "bt601",
        Some("bt2020nc") | Some("bt2020c") => "bt2020",
        Some("smpte240m") => "smpte240m",
        Some("fcc") => "fcc",
        _ if v.width >= 1280 || v.height >= 720 => "bt709",
        _ => "bt601",
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    //! ffprobe output modelled on real devices (values made up, no private data).

    /// iPhone 4K60 HEVC Main 10, HLG, Dolby Vision 8.4, shot in portrait (display
    /// matrix -90), with AAC audio, an APAC-like spatial track, and QuickTime metadata.
    pub const IPHONE_HLG_4K60_PORTRAIT: &str = r#"{
      "streams": [
        {
          "index": 0, "codec_name": "hevc", "profile": "Main 10", "codec_type": "video",
          "codec_tag_string": "hvc1", "width": 3840, "height": 2160,
          "coded_width": 3840, "coded_height": 2160, "sample_aspect_ratio": "1:1",
          "display_aspect_ratio": "16:9", "pix_fmt": "yuv420p10le", "level": 153,
          "color_range": "tv", "color_space": "bt2020nc", "color_transfer": "arib-std-b67",
          "color_primaries": "bt2020", "r_frame_rate": "60/1", "avg_frame_rate": "60/1",
          "time_base": "1/600", "duration": "12.016667", "nb_frames": "721",
          "disposition": { "default": 1, "attached_pic": 0, "timed_thumbnails": 0 },
          "tags": {
            "creation_time": "2026-06-01T10:00:00.000000Z", "language": "und",
            "handler_name": "Core Media Video", "vendor_id": "[0][0][0][0]",
            "encoder": "HEVC"
          },
          "side_data_list": [
            { "side_data_type": "DOVI configuration record", "dv_version_major": 1,
              "dv_version_minor": 0, "dv_profile": 8, "dv_level": 9,
              "rpu_present_flag": 1, "el_present_flag": 0, "bl_present_flag": 1,
              "dv_bl_signal_compatibility_id": 4 },
            { "side_data_type": "Display Matrix",
              "displaymatrix": "\n00000000:            0       65536           0\n",
              "rotation": -90 }
          ]
        },
        {
          "index": 1, "codec_name": "aac", "codec_type": "audio", "sample_fmt": "fltp",
          "sample_rate": "44100", "channels": 2, "channel_layout": "stereo",
          "duration": "12.000000", "disposition": { "default": 1, "attached_pic": 0 },
          "tags": { "handler_name": "Core Media Audio" }
        },
        {
          "index": 2, "codec_type": "audio", "codec_tag_string": "apac",
          "sample_rate": "48000", "channels": 4,
          "disposition": { "default": 0, "attached_pic": 0 }
        },
        {
          "index": 3, "codec_type": "data", "codec_tag_string": "mebx",
          "tags": { "handler_name": "Core Media Metadata" }
        }
      ],
      "format": {
        "filename": "/scratch/job/source", "nb_streams": 4,
        "format_name": "mov,mp4,m4a,3gp,3g2,mj2", "duration": "12.016667",
        "size": "60000000", "bit_rate": "40000000",
        "tags": {
          "major_brand": "qt  ", "creation_time": "2026-06-01T10:00:00.000000Z",
          "com.apple.quicktime.location.ISO6709": "+12.3456+065.4321+012.000/",
          "com.apple.quicktime.make": "Apple",
          "com.apple.quicktime.creationdate": "2026-06-01T12:00:00+0200"
        }
      }
    }"#;

    /// SDR H.264 1080p MP4, no audio.
    pub const SDR_1080P_NO_AUDIO: &str = r#"{
      "streams": [
        { "index": 0, "codec_name": "h264", "codec_type": "video", "width": 1920,
          "height": 1080, "sample_aspect_ratio": "1:1", "pix_fmt": "yuv420p",
          "color_range": "tv", "color_space": "bt709", "color_transfer": "bt709",
          "color_primaries": "bt709", "r_frame_rate": "30000/1001",
          "avg_frame_rate": "30000/1001", "duration": "10.010000",
          "disposition": { "default": 1, "attached_pic": 0 } }
      ],
      "format": { "format_name": "mov,mp4,m4a,3gp,3g2,mj2", "duration": "10.010000",
                  "tags": { "major_brand": "isom", "encoder": "Lavf61.7.100" } }
    }"#;

    /// Portrait video stored portrait (no rotation), untagged colours, 720x1280.
    pub const PORTRAIT_NATIVE: &str = r#"{
      "streams": [
        { "index": 0, "codec_name": "h264", "codec_type": "video", "width": 720,
          "height": 1280, "pix_fmt": "yuv420p", "r_frame_rate": "25/1",
          "avg_frame_rate": "25/1", "duration": "4.0" },
        { "index": 1, "codec_name": "aac", "codec_type": "audio",
          "sample_rate": "48000", "channels": 1 }
      ],
      "format": { "format_name": "mov,mp4,m4a,3gp,3g2,mj2", "duration": "4.0" }
    }"#;

    /// Android-style VFR clip: nominal rate 90k-ish, average ~29.6, legacy rotate tag.
    pub const VFR_PHONE: &str = r#"{
      "streams": [
        { "index": 0, "codec_name": "h264", "codec_type": "video", "width": 1920,
          "height": 1080, "pix_fmt": "yuv420p", "color_range": "tv",
          "color_space": "bt709", "color_transfer": "bt709", "color_primaries": "bt709",
          "r_frame_rate": "90000/1", "avg_frame_rate": "1777000/60033",
          "duration": "60.033000", "tags": { "rotate": "90" } },
        { "index": 1, "codec_name": "aac", "codec_type": "audio",
          "sample_rate": "48000", "channels": 2 }
      ],
      "format": { "format_name": "mov,mp4,m4a,3gp,3g2,mj2", "duration": "60.033000" }
    }"#;

    /// MP4 whose first video stream is cover art.
    pub const WITH_COVER_ART: &str = r#"{
      "streams": [
        { "index": 0, "codec_name": "mjpeg", "codec_type": "video", "width": 600,
          "height": 600, "r_frame_rate": "90000/1", "avg_frame_rate": "0/0",
          "disposition": { "default": 0, "attached_pic": 1 } },
        { "index": 1, "codec_name": "h264", "codec_type": "video", "width": 1280,
          "height": 720, "r_frame_rate": "24/1", "avg_frame_rate": "0/0",
          "disposition": { "default": 1, "attached_pic": 0 } },
        { "index": 2, "codec_name": "aac", "codec_type": "audio", "sample_rate": "22050" }
      ],
      "format": { "format_name": "mov,mp4,m4a,3gp,3g2,mj2", "duration": "3.5" }
    }"#;

    /// PQ (HDR10) 4K, no Dolby Vision.
    pub const PQ_4K: &str = r#"{
      "streams": [
        { "index": 0, "codec_name": "hevc", "codec_type": "video", "width": 3840,
          "height": 2160, "color_range": "tv", "color_space": "bt2020nc",
          "color_transfer": "smpte2084", "color_primaries": "bt2020",
          "r_frame_rate": "24000/1001", "avg_frame_rate": "24000/1001" }
      ],
      "format": { "format_name": "matroska,webm", "duration": "5.005" }
    }"#;

    /// Matroska with no duration anywhere but a `DURATION` tag.
    pub const MKV_TAG_DURATION: &str = r#"{
      "streams": [
        { "index": 0, "codec_name": "vp9", "codec_type": "video", "width": 640,
          "height": 360, "r_frame_rate": "30/1", "avg_frame_rate": "30/1",
          "tags": { "DURATION": "00:01:02.500000000" } }
      ],
      "format": { "format_name": "matroska,webm" }
    }"#;

    /// Audio only.
    pub const AUDIO_ONLY: &str = r#"{
      "streams": [ { "index": 0, "codec_name": "mp3", "codec_type": "audio" } ],
      "format": { "format_name": "mp3", "duration": "100.0" }
    }"#;
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;
    use crate::error::ErrorCode;

    fn p(json: &str) -> MediaInfo {
        parse(json.as_bytes()).unwrap()
    }

    fn src(json: &str) -> Source {
        analyse(&p(json), &LimitsConfig::default()).unwrap()
    }

    #[test]
    fn iphone_hlg_dolby_vision_portrait() {
        let info = p(IPHONE_HLG_4K60_PORTRAIT);
        let v = info.video.as_ref().unwrap();
        assert_eq!(v.index, 0);
        assert_eq!(v.codec, "hevc");
        assert_eq!((v.width, v.height), (3840, 2160));
        assert_eq!(v.rotation_cw, 90);
        assert_eq!(v.sar, None);
        assert_eq!(v.avg_fps, Some(60.0));
        assert_eq!(
            v.dovi,
            Some(DoviConfig {
                profile: 8,
                compatibility_id: 4
            })
        );
        assert_eq!(v.color.transfer.as_deref(), Some("arib-std-b67"));
        assert_eq!(v.color.primaries.as_deref(), Some("bt2020"));
        // The AAC track, not the undecodable spatial one.
        let a = info.audio.as_ref().unwrap();
        assert_eq!((a.index, a.codec.as_str()), (1, "aac"));
        assert_eq!(a.sample_rate, Some(44100));
        assert_eq!(info.audio_streams, 2);
        assert!((info.duration_s.unwrap() - 12.016667).abs() < 1e-9);
        assert!(
            info.format_tag_keys
                .iter()
                .any(|k| k == "com.apple.quicktime.location.ISO6709")
        );

        let s = src(IPHONE_HLG_4K60_PORTRAIT);
        assert_eq!((s.display_width, s.display_height), (2160, 3840));
        assert_eq!(s.color, ColorPath::Hlg);
        assert!(s.hdr);
        assert!(!s.full_range);
        assert_eq!(s.fps, Some(60.0));
        assert!(s.warnings.is_empty());
    }

    #[test]
    fn sdr_1080p_without_audio() {
        let info = p(SDR_1080P_NO_AUDIO);
        assert!(info.audio.is_none());
        assert_eq!(info.audio_streams, 0);
        let s = src(SDR_1080P_NO_AUDIO);
        assert_eq!((s.display_width, s.display_height), (1920, 1080));
        assert_eq!(s.color, ColorPath::Sdr { matrix: "bt709" });
        assert!(!s.hdr);
        assert!((s.fps.unwrap() - 29.97).abs() < 0.001);
        assert_eq!(s.video.rotation_cw, 0);
    }

    #[test]
    fn native_portrait_untagged() {
        let s = src(PORTRAIT_NATIVE);
        assert_eq!((s.display_width, s.display_height), (720, 1280));
        // Untagged 720-wide portrait: the 1280 coded height makes it HD → BT.709.
        assert_eq!(s.color, ColorPath::Sdr { matrix: "bt709" });
        assert_eq!(s.audio.as_ref().unwrap().channels, Some(1));
    }

    #[test]
    fn vfr_phone_uses_average_rate_and_legacy_rotate_tag() {
        let s = src(VFR_PHONE);
        assert!((s.fps.unwrap() - 29.6004).abs() < 0.001);
        assert_eq!(s.video.r_fps, Some(90000.0));
        assert_eq!(s.video.rotation_cw, 90);
        assert_eq!((s.display_width, s.display_height), (1080, 1920));

        // Without an average, a time-base-like nominal rate is not used as the fps.
        let mut info = p(VFR_PHONE);
        info.video.as_mut().unwrap().avg_fps = None;
        let s = analyse(&info, &LimitsConfig::default()).unwrap();
        assert_eq!(s.fps, None);
    }

    #[test]
    fn cover_art_is_skipped() {
        let info = p(WITH_COVER_ART);
        let v = info.video.as_ref().unwrap();
        assert_eq!((v.index, v.codec.as_str()), (1, "h264"));
        // avg 0/0 falls back to r_frame_rate.
        assert_eq!(v.avg_fps, None);
        let s = src(WITH_COVER_ART);
        assert_eq!(s.fps, Some(24.0));
        assert_eq!(s.audio.as_ref().unwrap().sample_rate, Some(22050));
    }

    #[test]
    fn pq_is_hdr() {
        let s = src(PQ_4K);
        assert_eq!(s.color, ColorPath::Pq);
        assert!(s.hdr);
    }

    #[test]
    fn duration_falls_back_to_stream_tag() {
        assert_eq!(p(MKV_TAG_DURATION).duration_s, Some(62.5));
    }

    #[test]
    fn no_video_is_decode_failed() {
        let e = analyse(&p(AUDIO_ONLY), &LimitsConfig::default()).unwrap_err();
        assert_eq!(e.code, ErrorCode::DecodeFailed);
        let e = analyse(&p(r#"{}"#), &LimitsConfig::default()).unwrap_err();
        assert_eq!(e.code, ErrorCode::DecodeFailed);
        assert!(parse(b"not json").is_err());
    }

    #[test]
    fn limits() {
        let mut limits = LimitsConfig {
            max_video_duration_s: 10.0,
            ..LimitsConfig::default()
        };
        let e = analyse(&p(IPHONE_HLG_4K60_PORTRAIT), &limits).unwrap_err();
        assert_eq!(e.code, ErrorCode::TooLarge);
        limits.max_video_duration_s = 600.0;
        limits.max_megapixels = 8.0;
        let e = analyse(&p(IPHONE_HLG_4K60_PORTRAIT), &limits).unwrap_err();
        assert_eq!(e.code, ErrorCode::TooLarge);
        limits.max_megapixels = 8.3;
        assert!(analyse(&p(IPHONE_HLG_4K60_PORTRAIT), &limits).is_ok());
    }

    #[test]
    fn hdr_detection_variants() {
        let mut v = p(SDR_1080P_NO_AUDIO).video.unwrap();
        let mut w = Vec::new();
        assert!(matches!(color_path(&v, &mut w), ColorPath::Sdr { .. }));

        v.color.primaries = Some("bt2020".into());
        assert_eq!(color_path(&v, &mut w), ColorPath::WideGamut);

        // Dolby Vision without transfer tags: the compatibility id decides.
        v.color = ColorInfo::default();
        for (id, want) in [(4, ColorPath::Hlg), (1, ColorPath::Pq), (6, ColorPath::Pq)] {
            v.dovi = Some(DoviConfig {
                profile: 8,
                compatibility_id: id,
            });
            assert_eq!(color_path(&v, &mut w), want);
        }
        assert!(w.is_empty());
        v.dovi = Some(DoviConfig {
            profile: 5,
            compatibility_id: 0,
        });
        assert_eq!(color_path(&v, &mut w), ColorPath::Pq);
        assert_eq!(w[0].code, "dolby_vision_unsupported");
        // DV with an SDR base layer is still reported as HDR by `analyse`.
        v.dovi = Some(DoviConfig {
            profile: 8,
            compatibility_id: 2,
        });
        assert!(matches!(color_path(&v, &mut w), ColorPath::Sdr { .. }));
    }

    #[test]
    fn rotation_and_sar_math() {
        assert_eq!(normalize_rotation(-90.0), 270);
        assert_eq!(normalize_rotation(90.0), 90);
        assert_eq!(normalize_rotation(-180.0), 180);
        assert_eq!(normalize_rotation(270.0), 270);
        assert_eq!(normalize_rotation(-270.0), 90);
        assert_eq!(normalize_rotation(360.0), 0);
        assert_eq!(normalize_rotation(89.6), 90);

        let mut v = p(SDR_1080P_NO_AUDIO).video.unwrap();
        v.width = 1440;
        v.sar = Some((4, 3));
        assert_eq!(display_size(&v), (1920, 1080));
        v.rotation_cw = 270;
        assert_eq!(display_size(&v), (1080, 1920));
        v.rotation_cw = 180;
        assert_eq!(display_size(&v), (1920, 1080));
    }

    #[test]
    fn rate_parsing() {
        assert_eq!(parse_rate("0/0"), None);
        assert_eq!(parse_rate("30/0"), None);
        assert_eq!(parse_rate("0/1"), None);
        assert_eq!(parse_rate("25/1"), Some(25.0));
        assert!((parse_rate("30000/1001").unwrap() - 29.97003).abs() < 1e-4);
        assert_eq!(parse_rate("garbage"), None);
    }
}
