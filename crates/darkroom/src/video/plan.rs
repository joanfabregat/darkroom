//! Exact ffprobe/ffmpeg command lines, built by pure functions from the probed source
//! and the profile.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::filters::{
    GraphOutput, GraphSpec, build_graph, fit_even, fps_cap, num, poster_size, poster_time,
    preview_window,
};
use super::probe::Source;
use crate::profile::{VideoProfile, VideoRendition};
use crate::schema::OutputRole;

/// Demuxers ffmpeg may use: the containers the sniffer accepts as video. This keeps
/// demuxers that open other files or URLs (concat, hls, image2, …) out of reach of a
/// crafted input. A demuxer matches when any of its comma-separated names is listed.
pub const INPUT_FORMATS: &str = "mov,matroska,avi,mpegts,mpeg,mpegvideo";
/// Our own outputs are always MP4.
pub const OUTPUT_FORMATS: &str = "mov";

/// Thread counts for one ffmpeg run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Threads {
    pub decode: usize,
    pub filter: usize,
    pub encode: usize,
}

impl Threads {
    /// From the CPUs this process may use. Rust's `available_parallelism` honours cgroup
    /// CPU quotas, so a 2-vCPU container gets 2 even on a large host, where ffmpeg's own
    /// auto-detection would start one thread per host core.
    pub fn detect() -> Self {
        let n = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2);
        Self::for_cpus(n)
    }

    pub fn for_cpus(n: usize) -> Self {
        let n = n.clamp(1, 16);
        Self {
            decode: n,
            filter: n,
            // x264 keeps cores busy with a few more frame threads than cores.
            encode: n + n.div_ceil(2),
        }
    }
}

/// One MP4 to produce.
#[derive(Debug, Clone, PartialEq)]
pub struct EncodeJob {
    pub file_name: String,
    pub role: OutputRole,
    pub path: PathBuf,
    pub args: Vec<OsString>,
    pub with_audio: bool,
}

/// The poster frame, with a second try from the first frame when seeking finds nothing
/// (a VFR clip whose last frame comes before the container duration).
#[derive(Debug, Clone, PartialEq)]
pub struct PosterJob {
    pub path: PathBuf,
    pub at_s: f64,
    pub args: Vec<OsString>,
    pub fallback_args: Option<Vec<OsString>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub poster: PosterJob,
    pub renditions: Vec<EncodeJob>,
    pub preview: Option<EncodeJob>,
}

pub fn probe_args(path: &Path, formats: &str) -> Vec<OsString> {
    let mut a = strs(&[
        "-hide_banner",
        "-loglevel",
        "error",
        "-protocol_whitelist",
        "file",
        "-format_whitelist",
        formats,
        "-show_format",
        "-show_streams",
        "-of",
        "json",
    ]);
    a.push(path.into());
    a
}

pub fn build(
    src: &Source,
    input: &Path,
    out_dir: &Path,
    profile: &VideoProfile,
    threads: Threads,
    tonemap: &str,
) -> Plan {
    Plan {
        poster: poster_job(src, input, out_dir, profile, threads, tonemap),
        renditions: profile
            .renditions
            .iter()
            .map(|r| rendition_job(src, input, out_dir, r, threads, tonemap))
            .collect(),
        preview: profile
            .preview
            .enabled
            .then(|| preview_job(src, input, out_dir, profile, threads, tonemap)),
    }
}

fn strs(v: &[&str]) -> Vec<OsString> {
    v.iter().map(OsString::from).collect()
}

fn push(a: &mut Vec<OsString>, v: &[&str]) {
    a.extend(v.iter().map(OsString::from));
}

/// Global options and the input, with an optional fast and frame-accurate input seek
/// (`-ss` before `-i` seeks to the preceding keyframe, then decodes and drops frames up
/// to the exact time).
fn input_args(input: &Path, seek_s: Option<f64>, threads: Threads) -> Vec<OsString> {
    let mut a = strs(&["-nostdin", "-hide_banner", "-loglevel", "error"]);
    push(&mut a, &["-filter_threads", &threads.filter.to_string()]);
    push(&mut a, &["-threads", &threads.decode.to_string()]);
    if let Some(t) = seek_s.filter(|t| *t > 0.0) {
        push(&mut a, &["-ss", &num(t)]);
    }
    push(
        &mut a,
        &[
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            INPUT_FORMATS,
            "-i",
        ],
    );
    a.push(input.into());
    a
}

/// No metadata of any kind: `-map_metadata -1` without a specifier disables the
/// automatic copy of global, per-stream and chapter metadata (QuickTime location,
/// creation dates, make/model, handler names); `+bitexact` drops the version-stamped
/// encoder tags; no subtitle or data streams.
fn strip_args(a: &mut Vec<OsString>) {
    push(
        a,
        &[
            "-map_metadata",
            "-1",
            "-map_chapters",
            "-1",
            "-sn",
            "-dn",
            "-fflags",
            "+bitexact",
        ],
    );
}

struct X264<'a> {
    preset: &'a str,
    crf: u8,
    maxrate: &'a str,
    bufsize: &'a str,
}

fn x264_args(a: &mut Vec<OsString>, x: &X264<'_>, threads: Threads) {
    push(
        a,
        &[
            // Keep source timestamps (VFR stays VFR, no duplicated frames); the graph's
            // `fps` filter caps the rate when needed. The mp4 default would be CFR.
            "-fps_mode",
            "vfr",
            "-c:v",
            "libx264",
            "-preset",
            x.preset,
            "-profile:v",
            "high",
            "-crf",
            &x.crf.to_string(),
            "-maxrate",
            x.maxrate,
            "-bufsize",
            x.bufsize,
            "-pix_fmt",
            "yuv420p",
            "-threads",
            &threads.encode.to_string(),
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-colorspace",
            "bt709",
            "-color_range",
            "tv",
        ],
    );
}

fn mp4_tail(a: &mut Vec<OsString>, out: &Path) {
    push(a, &["-movflags", "+faststart", "-f", "mp4", "-y"]);
    a.push(out.into());
}

fn rendition_job(
    src: &Source,
    input: &Path,
    out_dir: &Path,
    r: &VideoRendition,
    threads: Threads,
    tonemap: &str,
) -> EncodeJob {
    let file_name = format!("video-{}.mp4", r.label);
    let path = out_dir.join(&file_name);
    let (w, h) = fit_even(src.display_width, src.display_height, r.max_long_edge);
    let graph = build_graph(&GraphSpec {
        color: src.color,
        full_range: src.full_range,
        fps: fps_cap(src.fps, r.max_fps),
        width: w,
        height: h,
        tonemap,
        output: GraphOutput::Video,
    });

    let mut a = input_args(input, None, threads);
    push(&mut a, &["-map", &format!("0:{}", src.video.index)]);
    if let Some(au) = &src.audio {
        push(&mut a, &["-map", &format!("0:{}", au.index)]);
    }
    strip_args(&mut a);
    push(&mut a, &["-vf", &graph]);
    x264_args(
        &mut a,
        &X264 {
            preset: &r.preset,
            crf: r.crf,
            maxrate: &r.maxrate,
            bufsize: &r.bufsize,
        },
        threads,
    );
    match &src.audio {
        Some(au) => {
            push(
                &mut a,
                &["-c:a", "aac", "-b:a", &r.audio_bitrate, "-ac", "2"],
            );
            if !matches!(au.sample_rate, Some(44100) | Some(48000)) {
                push(&mut a, &["-ar", "48000"]);
            }
        }
        None => push(&mut a, &["-an"]),
    }
    push(&mut a, &["-t", &num(src.max_encode_s)]);
    mp4_tail(&mut a, &path);
    EncodeJob {
        file_name,
        role: OutputRole::Video,
        path,
        args: a,
        with_audio: src.audio.is_some(),
    }
}

fn poster_job(
    src: &Source,
    input: &Path,
    out_dir: &Path,
    profile: &VideoProfile,
    threads: Threads,
    tonemap: &str,
) -> PosterJob {
    let path = out_dir.join("poster-frame.png");
    let max_w = profile
        .poster
        .images
        .widths
        .iter()
        .copied()
        .max()
        .unwrap_or(0);
    let (w, h) = poster_size(src.display_width, src.display_height, max_w);
    let graph = build_graph(&GraphSpec {
        color: src.color,
        full_range: src.full_range,
        fps: None,
        width: w,
        height: h,
        tonemap,
        output: GraphOutput::Rgb,
    });
    let at_s = poster_time(src.duration_s, profile.poster.at_s);
    let args_at = |seek: Option<f64>| {
        let mut a = input_args(input, seek, threads);
        push(&mut a, &["-map", &format!("0:{}", src.video.index), "-an"]);
        strip_args(&mut a);
        push(
            &mut a,
            &[
                "-vf",
                &graph,
                "-frames:v",
                "1",
                "-c:v",
                "png",
                "-compression_level",
                "3",
                "-f",
                "image2",
                "-update",
                "1",
                "-y",
            ],
        );
        a.push(path.as_os_str().into());
        a
    };
    PosterJob {
        args: args_at(Some(at_s)),
        fallback_args: (at_s > 0.0).then(|| args_at(None)),
        path: path.clone(),
        at_s,
    }
}

fn preview_job(
    src: &Source,
    input: &Path,
    out_dir: &Path,
    profile: &VideoProfile,
    threads: Threads,
    tonemap: &str,
) -> EncodeJob {
    let p = &profile.preview;
    let file_name = "preview.mp4".to_string();
    let path = out_dir.join(&file_name);
    let (start, len) = preview_window(src.duration_s, p.start_s, p.duration_s);
    let whole_clip = start == 0.0 && len == src.duration_s;
    let (w, h) = fit_even(src.display_width, src.display_height, p.long_edge);
    let graph = build_graph(&GraphSpec {
        color: src.color,
        full_range: src.full_range,
        fps: fps_cap(src.fps, p.fps),
        width: w,
        height: h,
        tonemap,
        output: GraphOutput::Video,
    });

    let mut a = input_args(input, Some(start), threads);
    push(&mut a, &["-map", &format!("0:{}", src.video.index), "-an"]);
    strip_args(&mut a);
    push(&mut a, &["-vf", &graph]);
    if !whole_clip {
        push(&mut a, &["-t", &num(len)]);
    }
    x264_args(
        &mut a,
        &X264 {
            preset: "medium",
            crf: p.crf,
            maxrate: &p.maxrate,
            bufsize: &p.bufsize,
        },
        threads,
    );
    mp4_tail(&mut a, &path);
    EncodeJob {
        file_name,
        role: OutputRole::Preview,
        path,
        args: a,
        with_audio: false,
    }
}

#[cfg(test)]
mod tests {
    use super::super::probe::{analyse, fixtures, parse};
    use super::*;
    use crate::config::LimitsConfig;
    use crate::profile::default_profiles;

    fn web_video() -> VideoProfile {
        default_profiles()
            .remove("web-video")
            .unwrap()
            .video
            .unwrap()
    }

    fn plan_for(json: &str) -> Plan {
        let src = analyse(&parse(json.as_bytes()).unwrap(), &LimitsConfig::default()).unwrap();
        build(
            &src,
            Path::new("/work/source"),
            Path::new("/work/out"),
            &web_video(),
            Threads::for_cpus(2),
            "hable",
        )
    }

    fn s(args: &[OsString]) -> Vec<String> {
        args.iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    /// The value after `flag`, asserting the flag is present.
    fn val(args: &[String], flag: &str) -> String {
        let i = args
            .iter()
            .position(|a| a == flag)
            .unwrap_or_else(|| panic!("{flag} missing in {args:?}"));
        args[i + 1].clone()
    }

    fn has_pair(args: &[String], flag: &str, v: &str) -> bool {
        args.windows(2).any(|w| w[0] == flag && w[1] == v)
    }

    fn common_output_checks(a: &[String]) {
        assert_eq!(&a[..4], ["-nostdin", "-hide_banner", "-loglevel", "error"]);
        assert!(has_pair(a, "-protocol_whitelist", "file"));
        assert!(has_pair(a, "-format_whitelist", INPUT_FORMATS));
        assert!(has_pair(a, "-map_metadata", "-1"));
        assert!(has_pair(a, "-map_chapters", "-1"));
        assert!(a.contains(&"-sn".to_string()) && a.contains(&"-dn".to_string()));
        assert!(has_pair(a, "-fflags", "+bitexact"));
        // Options that must come after the input.
        let i = a.iter().position(|x| x == "-i").unwrap();
        assert_eq!(a[i + 1], "/work/source");
        for flag in ["-map", "-map_metadata", "-vf"] {
            assert!(a.iter().position(|x| x == flag).unwrap() > i, "{flag}");
        }
    }

    fn video_checks(a: &[String]) {
        common_output_checks(a);
        assert!(has_pair(a, "-movflags", "+faststart"));
        assert!(has_pair(a, "-pix_fmt", "yuv420p"));
        assert!(has_pair(a, "-c:v", "libx264"));
        assert!(has_pair(a, "-profile:v", "high"));
        assert!(has_pair(a, "-color_primaries", "bt709"));
        assert!(has_pair(a, "-color_trc", "bt709"));
        assert!(has_pair(a, "-colorspace", "bt709"));
        assert!(has_pair(a, "-color_range", "tv"));
        assert!(has_pair(a, "-fps_mode", "vfr"));
        assert!(has_pair(a, "-f", "mp4"));
        assert_eq!(a[a.len() - 2], "-y");
    }

    #[test]
    fn iphone_hlg_portrait_rendition() {
        let plan = plan_for(fixtures::IPHONE_HLG_4K60_PORTRAIT);
        let r = &plan.renditions[0];
        assert_eq!(r.file_name, "video-1080p.mp4");
        assert_eq!(r.path, Path::new("/work/out/video-1080p.mp4"));
        assert!(r.with_audio);
        let a = s(&r.args);
        video_checks(&a);
        assert_eq!(a.last().unwrap(), "/work/out/video-1080p.mp4");
        // Video and the AAC track by absolute index; no -ar for 44.1 kHz.
        assert!(has_pair(&a, "-map", "0:0"));
        assert!(has_pair(&a, "-map", "0:1"));
        assert!(!a.contains(&"0:2".to_string()));
        assert!(has_pair(&a, "-c:a", "aac"));
        assert!(has_pair(&a, "-b:a", "128k"));
        assert!(has_pair(&a, "-ac", "2"));
        assert!(!a.contains(&"-ar".to_string()));
        assert!(!a.contains(&"-an".to_string()));
        assert!(has_pair(&a, "-crf", "23"));
        assert!(has_pair(&a, "-maxrate", "6M"));
        assert!(has_pair(&a, "-bufsize", "12M"));
        assert!(has_pair(&a, "-preset", "medium"));
        // Output capped at the duration limit, whatever the container claims.
        assert!(has_pair(&a, "-t", "600"));
        assert!(a.iter().position(|x| x == "-t") > a.iter().position(|x| x == "-i"));
        assert!(has_pair(&a, "-threads", "2")); // decoder
        assert!(has_pair(&a, "-threads", "3")); // encoder
        let vf = val(&a, "-vf");
        // Portrait stays portrait; 60 fps is not capped; HLG is tone mapped.
        assert!(vf.starts_with("zscale=w=1080:h=1920:"), "{vf}");
        assert!(!vf.contains("fps="));
        assert!(vf.contains("tin=arib-std-b67"));
        assert!(vf.contains("tonemap=tonemap=hable:desat=0"));
        assert!(!a.contains(&"-ss".to_string()));
    }

    #[test]
    fn iphone_hlg_portrait_poster_and_preview() {
        let plan = plan_for(fixtures::IPHONE_HLG_4K60_PORTRAIT);
        let p = &plan.poster;
        assert_eq!(p.at_s, 1.0);
        let a = s(&p.args);
        common_output_checks(&a);
        assert!(has_pair(&a, "-ss", "1"));
        assert!(
            a.iter().position(|x| x == "-ss").unwrap() < a.iter().position(|x| x == "-i").unwrap()
        );
        assert!(has_pair(&a, "-frames:v", "1"));
        assert!(has_pair(&a, "-c:v", "png"));
        assert!(has_pair(&a, "-an", "-map_metadata"));
        let vf = val(&a, "-vf");
        // 2160 wide is below 1.25 × 2400: full display resolution.
        assert!(vf.starts_with("zscale=w=2160:h=3840:"), "{vf}");
        assert!(vf.contains("tonemap=tonemap=hable"));
        assert!(vf.contains("format=rgb24"));
        assert_eq!(a.last().unwrap(), "/work/out/poster-frame.png");
        let fb = s(p.fallback_args.as_ref().unwrap());
        assert!(!fb.contains(&"-ss".to_string()));

        let pv = plan.preview.as_ref().unwrap();
        assert_eq!(pv.file_name, "preview.mp4");
        assert_eq!(pv.role, OutputRole::Preview);
        assert!(!pv.with_audio);
        let a = s(&pv.args);
        video_checks(&a);
        assert!(a.contains(&"-an".to_string()));
        assert!(!a.contains(&"-c:a".to_string()));
        assert_eq!(a.iter().filter(|x| *x == "-map").count(), 1);
        assert!(has_pair(&a, "-ss", "1"));
        assert!(has_pair(&a, "-t", "3"));
        assert!(has_pair(&a, "-crf", "28"));
        assert!(has_pair(&a, "-maxrate", "900k"));
        assert!(has_pair(&a, "-bufsize", "1800k"));
        let vf = val(&a, "-vf");
        assert!(
            vf.starts_with("fps=24,zscale=w=270:h=480:"),
            "fps cap first, then 480 px long edge: {vf}"
        );
        assert!(vf.contains("tonemap="));
    }

    #[test]
    fn sdr_without_audio() {
        let plan = plan_for(fixtures::SDR_1080P_NO_AUDIO);
        let r = &plan.renditions[0];
        assert!(!r.with_audio);
        let a = s(&r.args);
        video_checks(&a);
        assert!(a.contains(&"-an".to_string()));
        assert!(!a.contains(&"-c:a".to_string()));
        assert_eq!(a.iter().filter(|x| *x == "-map").count(), 1);
        let vf = val(&a, "-vf");
        assert_eq!(
            vf,
            "scale=w=1920:h=1080:flags=bicubic:in_color_matrix=bt709:out_color_matrix=bt709\
             :out_range=tv,format=yuv420p,setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv,setsar=1"
        );
        // 29.97 fps preview: capped to 24.
        let pv = s(&plan.preview.unwrap().args);
        assert!(val(&pv, "-vf").starts_with("fps=24,scale=w=480:h=270:"));
    }

    #[test]
    fn short_clip_preview_uses_whole_clip_and_poster_middle() {
        // 3.5 s with cover art: preview is the whole clip, poster at the 1 s mark.
        let plan = plan_for(fixtures::WITH_COVER_ART);
        let pv = s(&plan.preview.unwrap().args);
        assert!(!pv.contains(&"-ss".to_string()));
        assert!(!pv.contains(&"-t".to_string()));
        assert!(has_pair(&pv, "-map", "0:1"));
        let r = s(&plan.renditions[0].args);
        assert!(has_pair(&r, "-map", "0:1"));
        assert!(has_pair(&r, "-map", "0:2"));
        // 22.05 kHz audio is resampled to 48 kHz.
        assert!(has_pair(&r, "-ar", "48000"));
        assert_eq!(plan.poster.at_s, 1.0);

        let mut src = analyse(
            &parse(fixtures::WITH_COVER_ART.as_bytes()).unwrap(),
            &LimitsConfig::default(),
        )
        .unwrap();
        src.duration_s = 1.2;
        let plan = build(
            &src,
            Path::new("/work/source"),
            Path::new("/work/out"),
            &web_video(),
            Threads::for_cpus(2),
            "hable",
        );
        assert!((plan.poster.at_s - 0.6).abs() < 1e-9);
        assert!(has_pair(&s(&plan.poster.args), "-ss", "0.6"));
    }

    #[test]
    fn small_sources_are_not_enlarged_and_high_fps_is_capped() {
        let mut src = analyse(
            &parse(fixtures::PORTRAIT_NATIVE.as_bytes()).unwrap(),
            &LimitsConfig::default(),
        )
        .unwrap();
        src.fps = Some(120.0);
        let plan = build(
            &src,
            Path::new("/work/source"),
            Path::new("/work/out"),
            &web_video(),
            Threads::for_cpus(2),
            "hable",
        );
        let vf = val(&s(&plan.renditions[0].args), "-vf");
        assert!(vf.starts_with("fps=60,scale=w=720:h=1280:"), "{vf}");
    }

    #[test]
    fn vfr_rotated_phone_clip() {
        let plan = plan_for(fixtures::VFR_PHONE);
        let a = s(&plan.renditions[0].args);
        let vf = val(&a, "-vf");
        // Rotation comes from autorotate; the graph sees portrait frames. No fps filter
        // for a ~29.6 fps average even though r_frame_rate is 90000.
        assert!(vf.starts_with("scale=w=1080:h=1920:"), "{vf}");
        assert!(!a.iter().any(|x| x == "-noautorotate"));
    }

    #[test]
    fn preview_can_be_disabled_and_renditions_multiply() {
        let src = analyse(
            &parse(fixtures::PQ_4K.as_bytes()).unwrap(),
            &LimitsConfig::default(),
        )
        .unwrap();
        let mut profile = web_video();
        profile.preview.enabled = false;
        let mut r720 = profile.renditions[0].clone();
        r720.label = "720p".into();
        r720.max_long_edge = 1280;
        profile.renditions.push(r720);
        let plan = build(
            &src,
            Path::new("/w/s"),
            Path::new("/w/o"),
            &profile,
            Threads::for_cpus(4),
            "reinhard",
        );
        assert!(plan.preview.is_none());
        assert_eq!(plan.renditions.len(), 2);
        assert_eq!(plan.renditions[1].file_name, "video-720p.mp4");
        let vf = val(&s(&plan.renditions[1].args), "-vf");
        assert!(vf.starts_with("zscale=w=1280:h=720:f=bicubic:tin=smpte2084"));
        assert!(vf.contains("tonemap=tonemap=reinhard"));
        // 4K is wider than 1.25 × 2400: poster frame reduced to 3000 px.
        assert!(val(&s(&plan.poster.args), "-vf").starts_with("zscale=w=3000:h=1688:"));
    }

    #[test]
    fn probe_command() {
        let a = s(&probe_args(Path::new("/work/source"), INPUT_FORMATS));
        assert!(has_pair(&a, "-protocol_whitelist", "file"));
        assert!(has_pair(&a, "-of", "json"));
        assert!(a.contains(&"-show_streams".to_string()));
        assert!(a.contains(&"-show_format".to_string()));
        assert_eq!(a.last().unwrap(), "/work/source");
    }

    #[test]
    fn thread_counts() {
        assert_eq!(
            Threads::for_cpus(2),
            Threads {
                decode: 2,
                filter: 2,
                encode: 3
            }
        );
        assert_eq!(Threads::for_cpus(0).decode, 1);
        assert_eq!(Threads::for_cpus(64).decode, 16);
    }

    /// Prints the command lines for an iPhone HLG 4K60 portrait clip:
    /// `cargo test -p darkroom print_iphone_commands -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn print_iphone_commands() {
        let plan = plan_for(fixtures::IPHONE_HLG_4K60_PORTRAIT);
        let show = |name: &str, a: &[OsString]| {
            let line: Vec<String> = s(a)
                .into_iter()
                .map(|x| {
                    if x.contains([',', ':', ' ', '+', '=']) {
                        format!("'{x}'")
                    } else {
                        x
                    }
                })
                .collect();
            println!("{name}:\nffmpeg {}\n", line.join(" "));
        };
        show("rendition", &plan.renditions[0].args);
        show("poster", &plan.poster.args);
        show("preview", &plan.preview.unwrap().args);
        println!(
            "probe:\nffprobe {}",
            s(&probe_args(Path::new("/work/source"), INPUT_FORMATS)).join(" ")
        );
    }
}
