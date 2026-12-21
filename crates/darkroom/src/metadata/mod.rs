//! Metadata extraction with exiftool: date taken and UTC offset, GPS, camera, and
//! whether a photo carries an HDR gain map.
//!
//! [`extract`] runs exiftool (read-only, JSON output); [`normalize`] turns that JSON
//! into contract fields and is pure, so it is tested with fixture JSON.

mod gps;
mod tags;
mod time;

use std::ffi::OsString;
use std::path::Path;

use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::Offset;
use serde_json::Value;

use crate::error::JobError;
use crate::schema::{Camera, Gps, JobKind, OffsetSource, Warning};
use crate::tools::{ProcessLimits, Tool, ToolError, Tools, arg_path};
use tags::Tags;
use time::Ambiguity;

/// What exiftool tells us. Dimensions, orientation and video facts come from the
/// photo and video pipelines instead.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Extracted {
    pub taken_at_local: Option<String>,
    pub utc_offset: Option<String>,
    pub utc_offset_source: Option<OffsetSource>,
    pub taken_at_utc: Option<String>,
    pub gps: Option<Gps>,
    pub camera: Option<Camera>,
    /// The photo carries an HDR gain map (Apple HDR gain map, Adobe / ISO 21496-1 /
    /// Ultra HDR gain map). Always `false` for videos. The photo pipeline combines this
    /// with what it decodes to set `metadata.hdr`.
    pub hdr_gain_map: bool,
    pub warnings: Vec<Warning>,
}

/// Tags requested from exiftool. Listing them keeps the output small; exiftool
/// returns every group that has a tag of that name.
const REQUESTED_TAGS: &[&str] = &[
    // Date taken.
    "DateTimeOriginal",
    "CreateDate",
    "DateTimeDigitized",
    "DateCreated",
    "OffsetTimeOriginal",
    "OffsetTimeDigitized",
    "OffsetTime",
    "CreationDate",
    // Position.
    "GPSLatitude",
    "GPSLatitudeRef",
    "GPSLongitude",
    "GPSLongitudeRef",
    "GPSAltitude",
    "GPSAltitudeRef",
    "GPSCoordinates",
    // Camera.
    "Make",
    "Model",
    "LensModel",
    "Lens",
    "LensInfo",
    "AndroidMake",
    "AndroidModel",
    "AndroidManufacturer",
    // HDR gain map.
    "AuxiliaryImageType",
    "HDRGainMapVersion",
    "HDRGainMapHeadroom",
    "HDRHeadroom",
    "DirectoryItemSemantic",
    "XMP-hdrgm:all",
    // exiftool's own diagnostics.
    "Error",
];

/// The exiftool arguments for `file` (an absolute path).
///
/// - `-config ""` (must come first) ignores any `.ExifTool_config`;
/// - `-json -n` gives machine-readable values (signed decimal GPS, raw dates);
/// - `-G1:4` prefixes each tag with its family-1 group and, for duplicates, its copy
///   number, so tags of the same name never collide in the JSON;
/// - `-a` keeps duplicates; `-m` ignores minor errors;
/// - `-api LargeFileSupport=1` reads files over 2 GB;
/// - `--` ends the options, so the path is never read as one.
///
/// Nothing here writes: no `-o`, no `-tagsFromFile`, no tag assignment.
pub(crate) fn exiftool_args(file: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = [
        "-config",
        "",
        "-json",
        "-n",
        "-G1:4",
        "-a",
        "-m",
        "-api",
        "LargeFileSupport=1",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    args.extend(
        REQUESTED_TAGS
            .iter()
            .map(|t| OsString::from(format!("-{t}"))),
    );
    args.push("--".into());
    args.push(file.as_os_str().to_owned());
    args
}

/// Run exiftool on `path` and normalise the result. Metadata problems are warnings,
/// not errors: only an exiftool that cannot run at all (`internal`) or runs too long
/// (`timeout`) is an error. Whether the file decodes is the pipeline's call.
pub async fn extract(
    tools: &Tools,
    limits: ProcessLimits,
    path: &Path,
    kind: JobKind,
) -> Result<Extracted, JobError> {
    let file = arg_path(path);
    let cwd = file
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(std::env::temp_dir);
    let output = match tools
        .run(Tool::Exiftool, exiftool_args(&file), &cwd, limits, &[])
        .await
    {
        Ok(output) => output,
        Err(ToolError::Failed { status, stderr, .. }) => {
            tracing::warn!(%status, %stderr, "exiftool failed; continuing without metadata");
            return Ok(unreadable());
        }
        Err(e) => return Err(e.into_job_error()),
    };
    let json: Value = match serde_json::from_slice(&output.stdout) {
        Ok(json) => json,
        Err(e) => {
            tracing::warn!(error = %e, "exiftool output is not JSON; continuing without metadata");
            return Ok(unreadable());
        }
    };
    // The time-zone lookup loads its polygons on first use: keep it off the runtime.
    tokio::task::spawn_blocking(move || normalize(&json, kind))
        .await
        .map_err(|e| JobError::internal(format!("metadata normalisation failed: {e}")))
}

fn unreadable() -> Extracted {
    Extracted {
        warnings: vec![unreadable_warning()],
        ..Extracted::default()
    }
}

fn unreadable_warning() -> Warning {
    Warning::new(
        "metadata_unreadable",
        "exiftool could not read the file's metadata",
    )
}

/// Turn exiftool's `-json -n -G1:4` output into contract fields.
pub(crate) fn normalize(json: &Value, kind: JobKind) -> Extracted {
    if !Tags::is_object(json) {
        return unreadable();
    }
    let tags = Tags::new(json);
    let mut warnings = Vec::new();
    if tags.text("Error", &["ExifTool", "*"]).is_some() {
        warnings.push(unreadable_warning());
    }

    let gps = gps::extract(&tags, &mut warnings);
    let mut out = Extracted {
        gps,
        camera: camera(&tags),
        hdr_gain_map: kind == JobKind::Photo && has_gain_map(&tags),
        ..Extracted::default()
    };
    let gps = out.gps.clone();
    resolve_date(&tags, kind, gps.as_ref(), &mut out, &mut warnings);
    out.warnings = warnings;
    out
}

// ---------------------------------------------------------------- date taken

/// A recorded date: the local wall-clock time and, if recorded, its offset.
struct Recorded {
    local: DateTime,
    offset: Option<Offset>,
}

const EXIF: &[&str] = &["ExifIFD", "IFD0"];

/// Photos: EXIF `DateTimeOriginal`, then `CreateDate` (EXIF's DateTimeDigitized), then
/// the XMP equivalents. The offset comes from the matching EXIF offset tag, then
/// `OffsetTime`, or from a zone written in the value itself (XMP).
fn photo_date(tags: &Tags<'_>) -> Option<Recorded> {
    let candidates: [(&str, &[&str], &[&str]); 6] = [
        (
            "DateTimeOriginal",
            EXIF,
            &["OffsetTimeOriginal", "OffsetTime"],
        ),
        (
            "CreateDate",
            EXIF,
            &["OffsetTimeDigitized", "OffsetTimeOriginal", "OffsetTime"],
        ),
        ("DateTimeOriginal", &["XMP-exif"], &[]),
        ("DateTimeDigitized", &["XMP-exif"], &[]),
        ("DateCreated", &["XMP-photoshop"], &[]),
        ("CreateDate", &["XMP-xmp"], &[]),
    ];
    candidates.iter().find_map(|(name, groups, offset_tags)| {
        let (local, embedded) = parse_tag(tags, name, groups)?;
        let offset = embedded.or_else(|| {
            offset_tags
                .iter()
                .find_map(|t| time::parse_offset(&tags.text(t, EXIF)?))
        });
        Some(Recorded { local, offset })
    })
}

/// The first value of `name` in `groups` (tried in order) that parses as a date.
fn parse_tag(tags: &Tags<'_>, name: &str, groups: &[&str]) -> Option<(DateTime, Option<Offset>)> {
    groups.iter().find_map(|g| {
        tags.all(name)
            .filter(|(group, _)| group == g)
            .find_map(|(_, v)| time::parse_datetime(&tags::text(v)?))
    })
}

/// Videos: Apple's `com.apple.quicktime.creationdate` (local time with offset).
fn video_local_date(tags: &Tags<'_>) -> Option<Recorded> {
    let (local, offset) = parse_tag(tags, "CreationDate", &["Keys", "ItemList", "UserData"])?;
    Some(Recorded { local, offset })
}

/// Videos: the movie header's `CreateDate`, UTC by the QuickTime spec. Zero dates and
/// the 1904/1970 epochs mean "not set".
fn video_utc_date(tags: &Tags<'_>) -> Option<Timestamp> {
    let (dt, offset) = parse_tag(tags, "CreateDate", &["QuickTime"])?;
    let epoch = (dt.month(), dt.day(), dt.hour(), dt.minute(), dt.second()) == (1, 1, 0, 0, 0)
        && matches!(dt.year(), 1904 | 1970);
    if epoch {
        return None;
    }
    match offset {
        Some(o) => time::at_offset(dt, o),
        None => time::as_utc(dt),
    }
}

fn resolve_date(
    tags: &Tags<'_>,
    kind: JobKind,
    gps: Option<&Gps>,
    out: &mut Extracted,
    warnings: &mut Vec<Warning>,
) {
    let (recorded, utc_only, recorded_source) = match kind {
        JobKind::Photo => (photo_date(tags), None, OffsetSource::Exif),
        JobKind::Video => match video_local_date(tags) {
            Some(r) => (Some(r), None, OffsetSource::Quicktime),
            None => (None, video_utc_date(tags), OffsetSource::Quicktime),
        },
    };
    let zone = || gps.and_then(|g| time::zone_at(g.lat, g.lon));

    if let Some(Recorded { local, offset }) = recorded {
        out.taken_at_local = Some(time::fmt_local(local));
        // (No let chains: the crate's MSRV is 1.85.)
        let recorded_instant =
            offset.and_then(|o| time::at_offset(local, o).map(|instant| (o, instant)));
        if let Some((offset, instant)) = recorded_instant {
            set_offset(out, offset, recorded_source, instant);
            return;
        }
        if let Some((offset, instant, ambiguity)) =
            zone().and_then(|tz| time::resolve_local(local, &tz))
        {
            set_offset(out, offset, OffsetSource::Gps, instant);
            let what = match ambiguity {
                Ambiguity::None => return,
                Ambiguity::Gap => "does not exist (clocks went forward)",
                Ambiguity::Fold => "happened twice (clocks went back)",
            };
            warnings.push(Warning::new(
                "ambiguous_local_time",
                format!(
                    "the local time {what} in the zone at the GPS position; using offset {}",
                    time::fmt_offset(offset)
                ),
            ));
            return;
        }
        warnings.push(Warning::new(
            "no_utc_offset",
            "the date taken has no recorded UTC offset and no usable GPS position",
        ));
        return;
    }

    if let Some(instant) = utc_only {
        out.taken_at_utc = Some(time::fmt_utc(instant));
        if let Some(tz) = zone() {
            let (local, offset) = time::local_in(instant, &tz);
            out.taken_at_local = Some(time::fmt_local(local));
            out.utc_offset = Some(time::fmt_offset(offset));
            out.utc_offset_source = Some(OffsetSource::Gps);
            return;
        }
        warnings.push(Warning::new(
            "utc_only",
            "only a UTC creation time is recorded; the local time is unknown",
        ));
        return;
    }

    warnings.push(Warning::new("no_date", "no date taken in the metadata"));
}

fn set_offset(out: &mut Extracted, offset: Offset, source: OffsetSource, instant: Timestamp) {
    out.utc_offset = Some(time::fmt_offset(offset));
    out.utc_offset_source = Some(source);
    out.taken_at_utc = Some(time::fmt_utc(instant));
}

// ---------------------------------------------------------------- camera

const CAMERA_GROUPS: &[&str] = &[
    "IFD0",
    "ExifIFD",
    "Keys",
    "UserData",
    "ItemList",
    "QuickTime",
    "XMP-*",
    "*",
];

fn first_text(tags: &Tags<'_>, names: &[&str]) -> Option<String> {
    names.iter().find_map(|n| tags.text(n, CAMERA_GROUPS))
}

fn camera(tags: &Tags<'_>) -> Option<Camera> {
    let camera = Camera {
        make: first_text(tags, &["Make", "AndroidMake", "AndroidManufacturer"]),
        model: first_text(tags, &["Model", "AndroidModel"]),
        lens: first_text(tags, &["LensModel", "Lens", "LensInfo"]),
    };
    (camera != Camera::default()).then_some(camera)
}

// ---------------------------------------------------------------- HDR gain map

/// Apple's auxiliary image type for the HDR gain map in HEIC.
const APPLE_GAIN_MAP_URN: &str = "urn:com:apple:photo:2020:aux:hdrgainmap";
/// ISO 21496-1 gain map (as an auxiliary image type).
const ISO_GAIN_MAP_URN: &str = "urn:iso:std:iso:ts:21496:-1";

fn has_gain_map(tags: &Tags<'_>) -> bool {
    // HEIC auxiliary image (Apple, ISO 21496-1).
    let aux = tags.all("AuxiliaryImageType").any(|(_, v)| {
        tags::strings(v).iter().any(|s| {
            let s = s.to_ascii_lowercase();
            s.contains(APPLE_GAIN_MAP_URN) || s.contains(ISO_GAIN_MAP_URN)
        })
    });
    // Apple's HDRGainMap XMP namespace (iPhone JPEG/HEIC).
    let apple_xmp = tags.all("HDRGainMapVersion").next().is_some()
        || tags.all("HDRGainMapHeadroom").next().is_some();
    // Apple maker note: a positive HDR headroom.
    let apple_maker = tags
        .number("HDRHeadroom", &["Apple"])
        .is_some_and(|h| h > 0.0);
    // Adobe gain map / Ultra HDR: the hdrgm XMP namespace.
    let hdrgm = tags.in_group("XMP-hdrgm").next().is_some();
    // Ultra HDR container directory listing a GainMap item (JPEG + MPF).
    let container = tags.all("DirectoryItemSemantic").any(|(_, v)| {
        tags::strings(v)
            .iter()
            .any(|s| s.trim().eq_ignore_ascii_case("GainMap"))
    });
    aux || apple_xmp || apple_maker || hdrgm || container
}

#[cfg(test)]
mod tests;
