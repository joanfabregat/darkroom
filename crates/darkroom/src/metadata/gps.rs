//! GPS position from EXIF (photos) or QuickTime/ISO 6709 (videos).

use super::tags::{Tags, number, text};
use crate::schema::{Gps, Warning};

/// A raw position before validation.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Raw {
    lat: f64,
    lon: f64,
    alt: Option<f64>,
}

/// Find the position, validate and round it. A position that is present but unusable
/// (out of range, or exactly 0,0) gives `None` and a `gps_invalid` warning.
pub(crate) fn extract(tags: &Tags<'_>, warnings: &mut Vec<Warning>) -> Option<Gps> {
    let raw = from_exif(tags)
        .or_else(|| from_coordinates(tags))
        .or_else(|| from_signed(tags, "Composite"))
        .or_else(|| from_signed(tags, "XMP-exif"))?;
    let valid = raw.lat.is_finite()
        && raw.lon.is_finite()
        && (-90.0..=90.0).contains(&raw.lat)
        && (-180.0..=180.0).contains(&raw.lon)
        && !(raw.lat == 0.0 && raw.lon == 0.0);
    if !valid {
        warnings.push(Warning::new(
            "gps_invalid",
            "the GPS position in the metadata is out of range or 0,0; it was ignored",
        ));
        return None;
    }
    // Deeper than the deepest mine or higher than an airliner flies: not a position fix.
    let alt = raw
        .alt
        .filter(|a| a.is_finite() && (-12_000.0..=20_000.0).contains(a));
    Some(Gps {
        lat: round(raw.lat, 1e6),
        lon: round(raw.lon, 1e6),
        alt_m: alt.map(|a| round(a, 10.0)),
    })
}

fn round(v: f64, scale: f64) -> f64 {
    let r = (v * scale).round() / scale;
    // Avoid "-0.0" in the JSON.
    if r == 0.0 { 0.0 } else { r }
}

/// EXIF GPS IFD: with `-n` the coordinates are unsigned and the sign is in the
/// `…Ref` tags (`N`/`S`, `E`/`W`; altitude ref `1` is below sea level).
fn from_exif(tags: &Tags<'_>) -> Option<Raw> {
    let g = &["GPS"][..];
    let lat = tags.number("GPSLatitude", g)?;
    let lon = tags.number("GPSLongitude", g)?;
    let lat = apply_ref(lat, tags.text("GPSLatitudeRef", g).as_deref(), "S");
    let lon = apply_ref(lon, tags.text("GPSLongitudeRef", g).as_deref(), "W");
    let alt = tags.number("GPSAltitude", g).map(|a| {
        let below = tags
            .get("GPSAltitudeRef", g)
            .and_then(number)
            .is_some_and(|r| r == 1.0);
        if below { -a.abs() } else { a }
    });
    Some(Raw { lat, lon, alt })
}

fn apply_ref(v: f64, reference: Option<&str>, negative: &str) -> f64 {
    match reference {
        Some(r) if r.eq_ignore_ascii_case(negative) => -v.abs(),
        Some(_) => v.abs(),
        None => v,
    }
}

/// Signed decimal coordinates (exiftool's Composite tags and XMP with `-n`).
fn from_signed(tags: &Tags<'_>, group: &str) -> Option<Raw> {
    let g = &[group][..];
    Some(Raw {
        lat: tags.number("GPSLatitude", g)?,
        lon: tags.number("GPSLongitude", g)?,
        alt: tags.number("GPSAltitude", g),
    })
}

/// QuickTime `GPSCoordinates`: Apple's `com.apple.quicktime.location.ISO6709` (Keys)
/// or Android's `©xyz` (UserData). With `-n` exiftool prints `lat lon [alt]`; the raw
/// ISO 6709 string (`+48.8577+002.2950+035.000/`) is accepted too.
fn from_coordinates(tags: &Tags<'_>) -> Option<Raw> {
    let value = tags.get(
        "GPSCoordinates",
        &["Keys", "UserData", "ItemList", "QuickTime", "*"],
    )?;
    parse_coordinates(&text(value)?)
}

fn parse_coordinates(s: &str) -> Option<Raw> {
    let s = s.trim();
    if s.contains(|c: char| c.is_whitespace() || c == ',') {
        let parts: Vec<f64> = s
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|p| !p.is_empty())
            .map(|p| p.parse::<f64>().ok())
            .collect::<Option<_>>()?;
        return match parts[..] {
            [lat, lon] => Some(Raw {
                lat,
                lon,
                alt: None,
            }),
            [lat, lon, alt] => Some(Raw {
                lat,
                lon,
                alt: Some(alt),
            }),
            _ => None,
        };
    }
    parse_iso6709(s)
}

/// ISO 6709 string form: `±DD.D±DDD.D[±AAA.A][CRS…]/`, also `±DDMM.M±DDDMM.M` and
/// `±DDMMSS.S±DDDMMSS.S`.
fn parse_iso6709(s: &str) -> Option<Raw> {
    let s = s.trim().trim_end_matches('/');
    let s = s.split("CRS").next()?;
    let mut parts = Vec::new();
    let mut start = None;
    for (i, c) in s.char_indices() {
        if c == '+' || c == '-' {
            if let Some(st) = start {
                parts.push(&s[st..i]);
            }
            start = Some(i);
        } else if !(c.is_ascii_digit() || c == '.') {
            return None;
        }
    }
    parts.push(&s[start?..]);
    let (lat, lon, alt) = match parts[..] {
        [lat, lon] => (lat, lon, None),
        [lat, lon, alt] => (lat, lon, Some(alt)),
        _ => return None,
    };
    Some(Raw {
        lat: angle(lat, 2)?,
        lon: angle(lon, 3)?,
        alt: match alt {
            Some(a) => Some(a.parse::<f64>().ok()?),
            None => None,
        },
    })
}

/// One signed ISO 6709 angle; `deg_digits` is 2 for latitude, 3 for longitude.
fn angle(s: &str, deg_digits: usize) -> Option<f64> {
    let (sign, body) = match s.as_bytes().first()? {
        b'-' => (-1.0, &s[1..]),
        b'+' => (1.0, &s[1..]),
        _ => return None,
    };
    let int_len = body.find('.').unwrap_or(body.len());
    let value: f64 = body.parse().ok()?;
    let deg = if int_len == deg_digits {
        value
    } else if int_len == deg_digits + 2 {
        let d = (value / 100.0).trunc();
        d + (value - d * 100.0) / 60.0
    } else if int_len == deg_digits + 4 {
        let d = (value / 10_000.0).trunc();
        let m = ((value - d * 10_000.0) / 100.0).trunc();
        d + m / 60.0 + (value - d * 10_000.0 - m * 100.0) / 3600.0
    } else {
        return None;
    };
    Some(sign * deg)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn iso6709_forms() {
        let r = parse_coordinates("+48.8577+002.2950+035.000/").unwrap();
        assert!(close(r.lat, 48.8577) && close(r.lon, 2.295));
        assert_eq!(r.alt, Some(35.0));

        let r = parse_coordinates("-33.8568+151.2153/").unwrap();
        assert!(close(r.lat, -33.8568) && close(r.lon, 151.2153));
        assert_eq!(r.alt, None);

        let r = parse_coordinates("+40.6892-074.0445-002.500CRSWGS_84/").unwrap();
        assert!(close(r.lat, 40.6892) && close(r.lon, -74.0445));
        assert_eq!(r.alt, Some(-2.5));

        // Degrees and minutes: 48°51.5' N, 2°17.7' E.
        let r = parse_coordinates("+4851.5+00217.7/").unwrap();
        assert!(close(r.lat, 48.0 + 51.5 / 60.0));
        assert!(close(r.lon, 2.0 + 17.7 / 60.0));

        // Degrees, minutes and seconds.
        let r = parse_coordinates("+485130-0021742/").unwrap();
        assert!(close(r.lat, 48.0 + 51.0 / 60.0 + 30.0 / 3600.0));
        assert!(close(r.lon, -(2.0 + 17.0 / 60.0 + 42.0 / 3600.0)));
    }

    #[test]
    fn space_separated_form() {
        let r = parse_coordinates("48.8577 2.295 35").unwrap();
        assert!(close(r.lat, 48.8577) && close(r.lon, 2.295));
        assert_eq!(r.alt, Some(35.0));
        let r = parse_coordinates("-22.9519 -43.2105").unwrap();
        assert!(close(r.lat, -22.9519) && close(r.lon, -43.2105));
    }

    #[test]
    fn garbage_is_rejected() {
        for bad in [
            "",
            "/",
            "abc",
            "+48.8577/",
            "48.8 x",
            "+1.0+2.0+3.0+4.0/",
            "+4.0+2.0/",
        ] {
            assert!(parse_coordinates(bad).is_none(), "{bad:?}");
        }
    }
}
