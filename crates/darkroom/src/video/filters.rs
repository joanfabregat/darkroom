//! Pure decisions: output sizes, frame-rate caps, poster time, preview window, and the
//! ffmpeg filter graphs (scaling and HDR → SDR tone mapping).
//!
//! Rotation is not in the graphs: ffmpeg's autorotate (on by default) applies the
//! display matrix before the `-vf` graph runs, so the graph sees upright frames of the
//! display size.

use super::probe::ColorPath;

/// ffmpeg `tonemap` curves accepted in profiles. The value ends up inside a filter graph,
/// so nothing else is let through.
pub const TONEMAP_CURVES: &[&str] = &[
    "none", "clip", "linear", "gamma", "reinhard", "hable", "mobius",
];

pub fn tonemap_curve(name: &str) -> Option<&'static str> {
    TONEMAP_CURVES.iter().copied().find(|c| *c == name)
}

/// Fit `(w, h)` so the long edge is at most `max_long_edge`, never enlarging, keeping
/// the aspect ratio and orientation, with even dimensions (4:2:0 needs them).
pub fn fit_even(w: u32, h: u32, max_long_edge: u32) -> (u32, u32) {
    let long = w.max(h).max(1) as f64;
    let scale = (max_long_edge as f64 / long).min(1.0);
    let even = |x: u32| -> u32 {
        let v = (x as f64 * scale).round() as u32;
        (v / 2 * 2).max(2)
    };
    (even(w), even(h))
}

/// Poster frame size: full display resolution, but frames much wider than the largest
/// poster width are reduced to 1.25 × that width, which keeps every poster width
/// strictly below the frame width (the photo pipeline skips widths at or above it).
pub fn poster_size(w: u32, h: u32, max_poster_width: u32) -> (u32, u32) {
    let cap = (max_poster_width as u64 * 5 / 4).div_ceil(2) as u32 * 2;
    if w <= cap || cap == 0 {
        return (w, h);
    }
    let nh = ((h as f64 * cap as f64 / w as f64).round() as u32).max(1);
    (cap, nh)
}

/// Frame rate to force with the `fps` filter, or `None` to keep the source timing
/// (VFR stays VFR). Only sources measurably above the cap are converted; unknown rates
/// are left alone rather than risking duplicated frames.
pub fn fps_cap(source_fps: Option<f64>, max_fps: f64) -> Option<f64> {
    match source_fps {
        Some(f) if f > max_fps * 1.001 => Some(max_fps),
        _ => None,
    }
}

/// Poster time: `at_s`, or the middle of clips shorter than `2 × at_s`.
pub fn poster_time(duration_s: f64, at_s: f64) -> f64 {
    let at = at_s.max(0.0);
    if duration_s < 2.0 * at {
        (duration_s / 2.0).max(0.0)
    } else {
        at
    }
}

/// Preview window `(start, length)`; clips shorter than `start + length` use the whole
/// clip, signalled by a start of 0 and the clip duration.
pub fn preview_window(duration_s: f64, start_s: f64, length_s: f64) -> (f64, f64) {
    let start = start_s.max(0.0);
    if duration_s < start + length_s {
        (0.0, duration_s)
    } else {
        (start, length_s)
    }
}

/// `60.0` → `60`, `29.97` → `29.97`.
pub fn num(v: f64) -> String {
    let s = format!("{v:.3}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// What the graph produces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphOutput {
    /// 8-bit 4:2:0 limited-range BT.709 for libx264.
    Video,
    /// 8-bit RGB tagged sRGB for a PNG still.
    Rgb,
}

#[derive(Debug, Clone, Copy)]
pub struct GraphSpec<'a> {
    pub color: ColorPath,
    pub full_range: bool,
    /// `fps` filter value, applied first so dropped frames cost nothing downstream.
    pub fps: Option<f64>,
    pub width: u32,
    pub height: u32,
    pub tonemap: &'a str,
    pub output: GraphOutput,
}

const SRGB_TAGS: &str = "setparams=color_primaries=bt709:color_trc=iec61966-2-1:range=pc";
/// ffmpeg 7 takes the colour tags it writes from the frames, not from the output
/// options (`-color_trc` and friends are ignored once frames carry properties), so
/// video frames are tagged here.
const BT709_TAGS: &str =
    "setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv";

/// Build the `-vf` graph.
///
/// HDR: one zscale pass scales the 10-bit YUV frames to the target size while
/// converting to linear light (so tone mapping runs on output-sized frames, a quarter
/// of the pixels for 4K → 1080p), then float RGB, BT.2020 → BT.709 primaries, `tonemap`,
/// and back to BT.709 (or sRGB for stills).
pub fn build_graph(spec: &GraphSpec<'_>) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(f) = spec.fps {
        parts.push(format!("fps={}", num(f)));
    }
    let (w, h) = (spec.width, spec.height);
    let rin = if spec.full_range { "full" } else { "tv" };
    match spec.color {
        ColorPath::Sdr { matrix } => match spec.output {
            GraphOutput::Video => {
                parts.push(format!(
                    "scale=w={w}:h={h}:flags=bicubic:in_color_matrix={matrix}\
                     :out_color_matrix=bt709:out_range=tv"
                ));
                parts.push("format=yuv420p".into());
                parts.push(BT709_TAGS.into());
            }
            GraphOutput::Rgb => {
                parts.push(format!(
                    "scale=w={w}:h={h}:flags=bicubic:in_color_matrix={matrix}"
                ));
                parts.push("format=rgb24".into());
                parts.push(SRGB_TAGS.into());
            }
        },
        ColorPath::WideGamut | ColorPath::Hlg | ColorPath::Pq => {
            let (tin, npl) = match spec.color {
                ColorPath::Hlg => ("arib-std-b67", ":npl=100"),
                ColorPath::Pq => ("smpte2084", ":npl=100"),
                // SDR BT.2020 uses the BT.709 curve.
                _ => ("bt709", ""),
            };
            parts.push(format!(
                "zscale=w={w}:h={h}:f=bicubic:tin={tin}:pin=bt2020:min=bt2020nc:rin={rin}\
                 :t=linear{npl}"
            ));
            parts.push("format=gbrpf32le".into());
            parts.push("zscale=p=bt709".into());
            if spec.color.tone_mapped() {
                parts.push(format!("tonemap=tonemap={}:desat=0", spec.tonemap));
            }
            match spec.output {
                GraphOutput::Video => {
                    parts.push("zscale=t=bt709:m=bt709:r=tv".into());
                    parts.push("format=yuv420p".into());
                    parts.push(BT709_TAGS.into());
                }
                GraphOutput::Rgb => {
                    parts.push("zscale=t=iec61966-2-1".into());
                    parts.push("format=gbrp".into());
                    parts.push("format=rgb24".into());
                    parts.push(SRGB_TAGS.into());
                }
            }
        }
    }
    parts.push("setsar=1".into());
    parts.join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(color: ColorPath, output: GraphOutput) -> GraphSpec<'static> {
        GraphSpec {
            color,
            full_range: false,
            fps: None,
            width: 1080,
            height: 1920,
            tonemap: "hable",
            output,
        }
    }

    #[test]
    fn sizes() {
        // 4K landscape, 4K portrait (after rotation), small sources never enlarged.
        assert_eq!(fit_even(3840, 2160, 1920), (1920, 1080));
        assert_eq!(fit_even(2160, 3840, 1920), (1080, 1920));
        assert_eq!(fit_even(1280, 720, 1920), (1280, 720));
        assert_eq!(fit_even(640, 360, 480), (480, 270));
        assert_eq!(fit_even(1920, 1080, 480), (480, 270));
        assert_eq!(fit_even(1080, 1920, 480), (270, 480));
        // Odd sources are rounded down to even, never up.
        assert_eq!(fit_even(1081, 721, 1920), (1080, 720));
        assert_eq!(fit_even(1, 1, 1920), (2, 2));
        // Non-16:9 keeps its aspect.
        assert_eq!(fit_even(4032, 3024, 1920), (1920, 1440));
        assert_eq!(fit_even(1920, 1440, 480), (480, 360));
    }

    #[test]
    fn poster_sizes() {
        assert_eq!(poster_size(3840, 2160, 2400), (3000, 1688));
        assert_eq!(poster_size(2160, 3840, 2400), (2160, 3840));
        assert_eq!(poster_size(1920, 1080, 2400), (1920, 1080));
        assert_eq!(poster_size(3001, 1000, 2400), (3000, 1000));
        // Always strictly wider than the largest poster width when reduced.
        let (w, _) = poster_size(8000, 4000, 2400);
        assert!(w > 2400);
    }

    #[test]
    fn fps_caps() {
        assert_eq!(fps_cap(Some(60.0), 60.0), None);
        assert_eq!(fps_cap(Some(59.94), 60.0), None);
        assert_eq!(fps_cap(Some(60.04), 60.0), None);
        assert_eq!(fps_cap(Some(120.0), 60.0), Some(60.0));
        assert_eq!(fps_cap(Some(240.0), 60.0), Some(60.0));
        assert_eq!(fps_cap(Some(29.6), 60.0), None); // VFR average below the cap
        assert_eq!(fps_cap(None, 60.0), None);
        assert_eq!(fps_cap(Some(60.0), 24.0), Some(24.0));
        assert_eq!(fps_cap(Some(15.0), 24.0), None); // never duplicates frames
    }

    #[test]
    fn poster_times() {
        assert_eq!(poster_time(12.0, 1.0), 1.0);
        assert_eq!(poster_time(2.0, 1.0), 1.0);
        assert_eq!(poster_time(1.5, 1.0), 0.75);
        assert_eq!(poster_time(0.2, 1.0), 0.1);
        assert_eq!(poster_time(5.0, 0.0), 0.0);
    }

    #[test]
    fn preview_windows() {
        assert_eq!(preview_window(12.0, 1.0, 3.0), (1.0, 3.0));
        assert_eq!(preview_window(4.0, 1.0, 3.0), (1.0, 3.0));
        assert_eq!(preview_window(3.5, 1.0, 3.0), (0.0, 3.5));
        assert_eq!(preview_window(0.8, 1.0, 3.0), (0.0, 0.8));
    }

    #[test]
    fn numbers() {
        assert_eq!(num(60.0), "60");
        assert_eq!(num(29.97), "29.97");
        assert_eq!(num(1.5), "1.5");
        assert_eq!(num(0.0), "0");
        assert_eq!(num(0.1234), "0.123");
    }

    #[test]
    fn tonemap_names_are_checked() {
        assert_eq!(tonemap_curve("hable"), Some("hable"));
        assert_eq!(tonemap_curve("mobius"), Some("mobius"));
        assert_eq!(tonemap_curve("hable,drawtext=x"), None);
        assert_eq!(tonemap_curve(""), None);
    }

    #[test]
    fn sdr_graphs() {
        let g = build_graph(&spec(
            ColorPath::Sdr { matrix: "bt601" },
            GraphOutput::Video,
        ));
        assert_eq!(
            g,
            "scale=w=1080:h=1920:flags=bicubic:in_color_matrix=bt601:out_color_matrix=bt709\
             :out_range=tv,format=yuv420p,setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv,setsar=1"
        );
        assert!(!g.contains("zscale") && !g.contains("tonemap"));
        let g = build_graph(&spec(ColorPath::Sdr { matrix: "bt709" }, GraphOutput::Rgb));
        assert_eq!(
            g,
            "scale=w=1080:h=1920:flags=bicubic:in_color_matrix=bt709,format=rgb24,\
             setparams=color_primaries=bt709:color_trc=iec61966-2-1:range=pc,setsar=1"
        );
    }

    #[test]
    fn hlg_graph() {
        let g = build_graph(&spec(ColorPath::Hlg, GraphOutput::Video));
        assert_eq!(
            g,
            "zscale=w=1080:h=1920:f=bicubic:tin=arib-std-b67:pin=bt2020:min=bt2020nc:rin=tv\
             :t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=tonemap=hable:desat=0,\
             zscale=t=bt709:m=bt709:r=tv,format=yuv420p,setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv,setsar=1"
        );
    }

    #[test]
    fn pq_graph_with_fps_cap_and_full_range() {
        let mut s = spec(ColorPath::Pq, GraphOutput::Video);
        s.fps = Some(60.0);
        s.full_range = true;
        s.tonemap = "mobius";
        let g = build_graph(&s);
        assert!(g.starts_with("fps=60,zscale=w=1080:h=1920:f=bicubic:tin=smpte2084:"));
        assert!(g.contains(":rin=full:"));
        assert!(g.contains("tonemap=tonemap=mobius:desat=0"));
        assert!(g.ends_with("format=yuv420p,setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv,setsar=1"));
    }

    #[test]
    fn hdr_still_graph_is_srgb() {
        let g = build_graph(&spec(ColorPath::Hlg, GraphOutput::Rgb));
        assert!(g.contains("tonemap=tonemap=hable"));
        assert!(g.ends_with(
            "zscale=t=iec61966-2-1,format=gbrp,format=rgb24,\
             setparams=color_primaries=bt709:color_trc=iec61966-2-1:range=pc,setsar=1"
        ));
    }

    #[test]
    fn wide_gamut_sdr_is_not_tone_mapped() {
        let g = build_graph(&spec(ColorPath::WideGamut, GraphOutput::Video));
        assert!(g.contains("tin=bt709:pin=bt2020"));
        assert!(g.contains("zscale=p=bt709"));
        assert!(!g.contains("tonemap") && !g.contains("npl"));
    }
}
