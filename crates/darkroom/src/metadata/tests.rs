//! Fixture tests for [`normalize`]. The fixtures follow exiftool's
//! `-json -n -G1:4` output format; values are invented and positions are public
//! landmarks.

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use super::*;
use crate::config::ToolsConfig;
use crate::error::ErrorCode;

const EIFFEL: (f64, f64) = (48.858222, 2.2945);

fn photo(json: Value) -> Extracted {
    normalize(&json, JobKind::Photo)
}

fn video(json: Value) -> Extracted {
    normalize(&json, JobKind::Video)
}

fn codes(e: &Extracted) -> Vec<&str> {
    e.warnings.iter().map(|w| w.code.as_str()).collect()
}

fn date(
    e: &Extracted,
) -> (
    Option<&str>,
    Option<&str>,
    Option<OffsetSource>,
    Option<&str>,
) {
    (
        e.taken_at_local.as_deref(),
        e.utc_offset.as_deref(),
        e.utc_offset_source,
        e.taken_at_utc.as_deref(),
    )
}

/// An Android-style JPEG at the Eiffel Tower with no recorded offset.
fn paris_jpeg(datetime: &str) -> Value {
    json!([{
        "SourceFile": "/scratch/job/source",
        "IFD0:Make": "ExampleMaker",
        "IFD0:Model": "Example Phone 9",
        "ExifIFD:DateTimeOriginal": datetime,
        "ExifIFD:CreateDate": datetime,
        "GPS:GPSLatitudeRef": "N",
        "GPS:GPSLatitude": EIFFEL.0,
        "GPS:GPSLongitudeRef": "E",
        "GPS:GPSLongitude": EIFFEL.1,
        "Composite:GPSLatitude": EIFFEL.0,
        "Composite:GPSLongitude": EIFFEL.1,
    }])
}

#[test]
fn iphone_heic_with_offset() {
    let e = photo(json!([{
        "SourceFile": "/scratch/job/source",
        "IFD0:Make": "Apple",
        "IFD0:Model": "iPhone 17 Pro",
        "ExifIFD:DateTimeOriginal": "2026:12:19 10:42:07",
        "ExifIFD:CreateDate": "2026:12:19 10:42:07",
        "ExifIFD:OffsetTime": "+01:00",
        "ExifIFD:OffsetTimeOriginal": "+01:00",
        "ExifIFD:OffsetTimeDigitized": "+01:00",
        "ExifIFD:LensModel": "iPhone 17 Pro back triple camera 6.765mm f/1.78",
        "ExifIFD:LensInfo": "2.22 9 1.78 2.8",
        "GPS:GPSLatitudeRef": "N",
        "GPS:GPSLatitude": 48.8582222222222,
        "GPS:GPSLongitudeRef": "E",
        "GPS:GPSLongitude": 2.29450277777778,
        "GPS:GPSAltitudeRef": 0,
        "GPS:GPSAltitude": 35.2412,
        "Composite:GPSLatitude": 48.8582222222222,
        "Composite:GPSLongitude": 2.29450277777778,
        "Composite:GPSAltitude": 35.2412,
        "QuickTime:AuxiliaryImageType": "urn:com:apple:photo:2020:aux:hdrgainmap",
        "Apple:HDRHeadroom": 1.21,
        "QuickTime:CreationDate": "ignored for photos",
    }]));
    assert_eq!(
        date(&e),
        (
            Some("2026-12-19T10:42:07"),
            Some("+01:00"),
            Some(OffsetSource::Exif),
            Some("2026-12-19T09:42:07Z")
        )
    );
    assert_eq!(
        e.gps,
        Some(Gps {
            lat: 48.858222,
            lon: 2.294503,
            alt_m: Some(35.2)
        })
    );
    assert_eq!(
        e.camera,
        Some(Camera {
            make: Some("Apple".into()),
            model: Some("iPhone 17 Pro".into()),
            lens: Some("iPhone 17 Pro back triple camera 6.765mm f/1.78".into()),
        })
    );
    assert!(e.hdr_gain_map);
    assert!(e.warnings.is_empty(), "{:?}", e.warnings);
}

#[test]
fn offset_time_is_the_fallback_offset() {
    let e = photo(json!([{
        "ExifIFD:DateTimeOriginal": "2026:06:01 08:00:00",
        "ExifIFD:OffsetTime": "-0700",
    }]));
    assert_eq!(
        date(&e),
        (
            Some("2026-06-01T08:00:00"),
            Some("-07:00"),
            Some(OffsetSource::Exif),
            Some("2026-06-01T15:00:00Z")
        )
    );
}

#[test]
fn create_date_is_the_fallback_date_and_subseconds_are_ignored() {
    let e = photo(json!([{
        "ExifIFD:DateTimeOriginal": "0000:00:00 00:00:00",
        "ExifIFD:CreateDate": "2026:06:01 08:00:00.250",
        "ExifIFD:OffsetTimeDigitized": "+05:30",
    }]));
    assert_eq!(
        date(&e),
        (
            Some("2026-06-01T08:00:00"),
            Some("+05:30"),
            Some(OffsetSource::Exif),
            Some("2026-06-01T02:30:00Z")
        )
    );
}

#[test]
fn xmp_date_with_zone() {
    let e = photo(json!([{
        "XMP-exif:DateTimeOriginal": "2026:06:01 08:00:00+02:00",
    }]));
    assert_eq!(
        date(&e),
        (
            Some("2026-06-01T08:00:00"),
            Some("+02:00"),
            Some(OffsetSource::Exif),
            Some("2026-06-01T06:00:00Z")
        )
    );
}

#[test]
fn android_jpeg_offset_from_gps_in_winter_and_summer() {
    let winter = photo(paris_jpeg("2026:01:15 14:00:00"));
    assert_eq!(
        date(&winter),
        (
            Some("2026-01-15T14:00:00"),
            Some("+01:00"),
            Some(OffsetSource::Gps),
            Some("2026-01-15T13:00:00Z")
        )
    );
    assert!(winter.warnings.is_empty(), "{:?}", winter.warnings);
    assert_eq!(winter.gps.as_ref().unwrap().alt_m, None);
    assert!(!winter.hdr_gain_map);

    let summer = photo(paris_jpeg("2026:07:14 21:30:00"));
    assert_eq!(
        date(&summer),
        (
            Some("2026-07-14T21:30:00"),
            Some("+02:00"),
            Some(OffsetSource::Gps),
            Some("2026-07-14T19:30:00Z")
        )
    );
}

#[test]
fn dst_gap_and_fold_use_compatible_and_warn() {
    // 2026-03-29 02:30 does not exist in Paris: the gap moves it forward, so the
    // instant is 01:30Z and the offset that maps the recorded time to it is +01:00.
    let gap = photo(paris_jpeg("2026:03:29 02:30:00"));
    assert_eq!(
        date(&gap),
        (
            Some("2026-03-29T02:30:00"),
            Some("+01:00"),
            Some(OffsetSource::Gps),
            Some("2026-03-29T01:30:00Z")
        )
    );
    assert_eq!(codes(&gap), ["ambiguous_local_time"]);

    // 2026-10-25 02:30 happens twice: the earlier one (+02:00) is used.
    let fold = photo(paris_jpeg("2026:10:25 02:30:00"));
    assert_eq!(
        date(&fold),
        (
            Some("2026-10-25T02:30:00"),
            Some("+02:00"),
            Some(OffsetSource::Gps),
            Some("2026-10-25T00:30:00Z")
        )
    );
    assert_eq!(codes(&fold), ["ambiguous_local_time"]);
}

#[test]
fn southern_and_western_hemispheres() {
    // Sydney Opera House, December (daylight time, +11:00).
    let e = photo(json!([{
        "ExifIFD:DateTimeOriginal": "2026:12:19 10:00:00",
        "GPS:GPSLatitudeRef": "S",
        "GPS:GPSLatitude": 33.856784,
        "GPS:GPSLongitudeRef": "E",
        "GPS:GPSLongitude": 151.215297,
    }]));
    let gps = e.gps.clone().unwrap();
    assert_eq!((gps.lat, gps.lon), (-33.856784, 151.215297));
    assert_eq!(
        date(&e),
        (
            Some("2026-12-19T10:00:00"),
            Some("+11:00"),
            Some(OffsetSource::Gps),
            Some("2026-12-18T23:00:00Z")
        )
    );

    // Christ the Redeemer, Rio de Janeiro (-03:00, no daylight time).
    let e = photo(json!([{
        "ExifIFD:DateTimeOriginal": "2026:12:19 10:00:00",
        "GPS:GPSLatitudeRef": "S",
        "GPS:GPSLatitude": 22.951916,
        "GPS:GPSLongitudeRef": "W",
        "GPS:GPSLongitude": 43.210487,
    }]));
    let gps = e.gps.clone().unwrap();
    assert_eq!((gps.lat, gps.lon), (-22.951916, -43.210487));
    assert_eq!(e.utc_offset.as_deref(), Some("-03:00"));
    assert_eq!(e.taken_at_utc.as_deref(), Some("2026-12-19T13:00:00Z"));

    // Statue of Liberty, from signed Composite tags only (winter, -05:00).
    let e = photo(json!([{
        "ExifIFD:DateTimeOriginal": "2026:01:10 09:15:00",
        "Composite:GPSLatitude": 40.689247,
        "Composite:GPSLongitude": -74.044502,
        "Composite:GPSAltitude": 3.04,
    }]));
    assert_eq!(
        e.gps,
        Some(Gps {
            lat: 40.689247,
            lon: -74.044502,
            alt_m: Some(3.0)
        })
    );
    assert_eq!(e.utc_offset.as_deref(), Some("-05:00"));
    assert_eq!(e.taken_at_utc.as_deref(), Some("2026-01-10T14:15:00Z"));
}

#[test]
fn altitude_below_sea_level() {
    // Dead Sea shore.
    let e = photo(json!([{
        "ExifIFD:DateTimeOriginal": "2026:04:02 12:00:00",
        "ExifIFD:OffsetTimeOriginal": "+03:00",
        "GPS:GPSLatitudeRef": "N",
        "GPS:GPSLatitude": 31.559,
        "GPS:GPSLongitudeRef": "E",
        "GPS:GPSLongitude": 35.4732,
        "GPS:GPSAltitudeRef": 1,
        "GPS:GPSAltitude": 430.04,
        "Composite:GPSAltitude": -430.04,
    }]));
    assert_eq!(
        e.gps,
        Some(Gps {
            lat: 31.559,
            lon: 35.4732,
            alt_m: Some(-430.0)
        })
    );
    // A recorded offset wins over the GPS zone.
    assert_eq!(e.utc_offset_source, Some(OffsetSource::Exif));
}

#[test]
fn iphone_mov_with_creation_date_and_iso6709() {
    for coordinates in ["+48.8577+002.2950+035.000/", "48.8577 2.295 35"] {
        let e = video(json!([{
            "SourceFile": "/scratch/job/source",
            "QuickTime:CreateDate": "2026:12:19 09:42:08",
            "Track1:CreateDate": "2026:12:19 09:42:08",
            "Keys:CreationDate": "2026:12:19 10:42:07+01:00",
            "Keys:GPSCoordinates": coordinates,
            "Keys:Make": "Apple",
            "Keys:Model": "iPhone 17 Pro",
            "Composite:GPSLatitude": 48.8577,
            "Composite:GPSLongitude": 2.295,
            "Composite:GPSAltitude": 35,
        }]));
        assert_eq!(
            date(&e),
            (
                Some("2026-12-19T10:42:07"),
                Some("+01:00"),
                Some(OffsetSource::Quicktime),
                Some("2026-12-19T09:42:07Z")
            ),
            "{coordinates}"
        );
        assert_eq!(
            e.gps,
            Some(Gps {
                lat: 48.8577,
                lon: 2.295,
                alt_m: Some(35.0)
            })
        );
        assert_eq!(
            e.camera,
            Some(Camera {
                make: Some("Apple".into()),
                model: Some("iPhone 17 Pro".into()),
                lens: None,
            })
        );
        assert!(!e.hdr_gain_map);
        assert!(e.warnings.is_empty(), "{:?}", e.warnings);
    }
}

#[test]
fn android_video_utc_only_with_gps() {
    let e = video(json!([{
        "QuickTime:CreateDate": "2026:07:14 19:30:00",
        "UserData:GPSCoordinates": "+48.8582+002.2945/",
        "Keys:AndroidMake": "ExampleMaker",
        "Keys:AndroidModel": "Example Phone 9",
    }]));
    assert_eq!(
        date(&e),
        (
            Some("2026-07-14T21:30:00"),
            Some("+02:00"),
            Some(OffsetSource::Gps),
            Some("2026-07-14T19:30:00Z")
        )
    );
    assert_eq!(
        e.camera,
        Some(Camera {
            make: Some("ExampleMaker".into()),
            model: Some("Example Phone 9".into()),
            lens: None,
        })
    );
    assert!(e.warnings.is_empty(), "{:?}", e.warnings);
}

#[test]
fn video_utc_only_without_gps() {
    let e = video(json!([{ "QuickTime:CreateDate": "2026:07:14 19:30:00" }]));
    assert_eq!(date(&e), (None, None, None, Some("2026-07-14T19:30:00Z")));
    assert_eq!(codes(&e), ["utc_only"]);
}

#[test]
fn creation_date_without_offset_uses_gps() {
    let e = video(json!([{
        "Keys:CreationDate": "2026:01:15 14:00:00",
        "QuickTime:CreateDate": "2026:01:15 13:00:00",
        "Keys:GPSCoordinates": "+48.8582+002.2945/",
    }]));
    assert_eq!(e.utc_offset_source, Some(OffsetSource::Gps));
    assert_eq!(e.taken_at_utc.as_deref(), Some("2026-01-15T13:00:00Z"));
}

#[test]
fn zero_and_epoch_dates_are_missing() {
    let e = photo(json!([{
        "ExifIFD:DateTimeOriginal": "0000:00:00 00:00:00",
        "ExifIFD:CreateDate": "    :  :     :  :  ",
        "ExifIFD:OffsetTimeOriginal": "+01:00",
    }]));
    assert_eq!(date(&e), (None, None, None, None));
    assert_eq!(codes(&e), ["no_date"]);

    for bogus in [
        "0000:00:00 00:00:00",
        "1904:01:01 00:00:00",
        "1970:01:01 00:00:00",
        "",
    ] {
        let e = video(json!([{
            "QuickTime:CreateDate": bogus,
            "Keys:CreationDate": "",
        }]));
        assert_eq!(date(&e), (None, None, None, None), "{bogus:?}");
        assert_eq!(codes(&e), ["no_date"], "{bogus:?}");
    }
}

#[test]
fn no_offset_and_no_gps() {
    let e = photo(json!([{ "ExifIFD:DateTimeOriginal": "2026:05:05 05:05:05" }]));
    assert_eq!(date(&e), (Some("2026-05-05T05:05:05"), None, None, None));
    assert_eq!(codes(&e), ["no_utc_offset"]);
    assert_eq!(e.camera, None);
    assert_eq!(e.gps, None);
}

#[test]
fn null_island_and_out_of_range_gps_are_rejected() {
    let e = photo(json!([{
        "ExifIFD:DateTimeOriginal": "2026:05:05 05:05:05",
        "GPS:GPSLatitudeRef": "N",
        "GPS:GPSLatitude": 0,
        "GPS:GPSLongitudeRef": "E",
        "GPS:GPSLongitude": 0,
        "GPS:GPSAltitude": 0,
    }]));
    assert_eq!(e.gps, None);
    assert_eq!(codes(&e), ["gps_invalid", "no_utc_offset"]);

    let e = photo(json!([{
        "Composite:GPSLatitude": 95.0,
        "Composite:GPSLongitude": 10.0,
    }]));
    assert_eq!(e.gps, None);
    assert_eq!(codes(&e), ["gps_invalid", "no_date"]);

    let e = video(json!([{ "Keys:GPSCoordinates": "+00.0000+000.0000/" }]));
    assert_eq!(e.gps, None);
    assert!(codes(&e).contains(&"gps_invalid"));
}

#[test]
fn unusable_altitude_is_dropped_alone() {
    let e = photo(json!([{
        "Composite:GPSLatitude": 48.858222,
        "Composite:GPSLongitude": 2.2945,
        "Composite:GPSAltitude": 99999999,
    }]));
    assert_eq!(
        e.gps,
        Some(Gps {
            lat: 48.858222,
            lon: 2.2945,
            alt_m: None
        })
    );
}

#[test]
fn gain_map_detection() {
    let cases = [
        (
            json!({ "QuickTime:AuxiliaryImageType": "urn:com:apple:photo:2020:aux:hdrgainmap" }),
            true,
        ),
        (
            json!({
                "QuickTime:AuxiliaryImageType": "urn:com:apple:photo:2020:aux:hdrgainmap",
                "QuickTime:Copy1:AuxiliaryImageType": "urn:com:apple:photo:2018:aux:portraiteffectsmatte",
            }),
            true,
        ),
        (
            json!({ "QuickTime:AuxiliaryImageType": "urn:iso:std:iso:ts:21496:-1" }),
            true,
        ),
        (json!({ "XMP-HDRGainMap:HDRGainMapVersion": 65536 }), true),
        (json!({ "Apple:HDRHeadroom": 1.5 }), true),
        (json!({ "Apple:HDRHeadroom": 0 }), false),
        (json!({ "XMP-hdrgm:Version": "1.0" }), true),
        (
            json!({ "XMP-GContainer:DirectoryItemSemantic": ["Primary", "GainMap"] }),
            true,
        ),
        (
            json!({ "XMP-GContainer:DirectoryItemSemantic": ["Primary", "Depth"] }),
            false,
        ),
        (
            json!({ "QuickTime:AuxiliaryImageType": "urn:mpeg:hevc:2015:auxid:2" }),
            false,
        ),
        (json!({ "IFD0:Make": "Apple" }), false),
    ];
    for (fixture, expected) in cases {
        let e = photo(json!([fixture.clone()]));
        assert_eq!(e.hdr_gain_map, expected, "{fixture}");
        // Videos never report a photo gain map.
        assert!(!video(json!([fixture])).hdr_gain_map);
    }
}

#[test]
fn camera_fields_are_trimmed_and_independent() {
    let e = photo(json!([{
        "IFD0:Make": "   ",
        "IFD0:Model": " Example Camera X ",
        "ExifIFD:LensInfo": "24 70 2.8 2.8",
    }]));
    assert_eq!(
        e.camera,
        Some(Camera {
            make: None,
            model: Some("Example Camera X".into()),
            lens: Some("24 70 2.8 2.8".into()),
        })
    );

    // A numeric model (exiftool prints it as a number with -n).
    let e = photo(json!([{ "IFD0:Model": 5 }]));
    assert_eq!(e.camera.unwrap().model.as_deref(), Some("5"));

    let e = photo(json!([{ "IFD0:Make": "", "ExifIFD:LensModel": "" }]));
    assert_eq!(e.camera, None);
}

#[test]
fn unreadable_json() {
    for bad in [json!(null), json!([]), json!("text"), json!([1])] {
        let e = photo(bad);
        assert_eq!(codes(&e), ["metadata_unreadable"]);
        assert_eq!(date(&e), (None, None, None, None));
    }
    let e = photo(json!([{ "ExifTool:Error": "Unknown file type" }]));
    assert_eq!(codes(&e), ["metadata_unreadable", "no_date"]);
}

#[test]
fn exiftool_command_line() {
    let args = exiftool_args(Path::new("/scratch/job/-source"));
    let args: Vec<&str> = args.iter().map(|a| a.to_str().unwrap()).collect();
    assert_eq!(&args[..2], ["-config", ""]);
    assert_eq!(&args[args.len() - 2..], ["--", "/scratch/job/-source"]);
    for required in ["-json", "-n", "-G1:4", "-a", "-api", "LargeFileSupport=1"] {
        assert!(args.contains(&required), "{required}");
    }
    for forbidden in ["-o", "-tagsFromFile", "-overwrite_original", "-w"] {
        assert!(!args.contains(&forbidden), "{forbidden}");
    }
    assert!(
        args.iter()
            .all(|a| !a.contains('=') || *a == "LargeFileSupport=1")
    );
}

fn tools_with(exiftool: &str) -> Tools {
    Tools::new(ToolsConfig {
        exiftool: exiftool.into(),
        ..ToolsConfig::default()
    })
}

fn limits() -> ProcessLimits {
    ProcessLimits {
        timeout: Duration::from_secs(5),
        memory_bytes: 0,
        cpu_s: 0,
    }
}

#[tokio::test]
async fn failing_or_non_json_exiftool_is_a_warning() {
    let path = std::env::temp_dir().join("source");
    // `false` exits non-zero; `echo` prints the arguments, which are not JSON.
    for program in ["/bin/false", "/bin/echo"] {
        let e = extract(&tools_with(program), limits(), &path, JobKind::Photo)
            .await
            .unwrap();
        assert_eq!(codes(&e), ["metadata_unreadable"], "{program}");
    }
}

#[tokio::test]
async fn missing_exiftool_is_internal() {
    let path = std::env::temp_dir().join("source");
    let err = extract(
        &tools_with("/nonexistent/exiftool"),
        limits(),
        &path,
        JobKind::Photo,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::Internal);
}
