//! Parsing exiftool date/time and offset strings, time-zone lookup from GPS, and the
//! contract's output formats.

use std::sync::LazyLock;

use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::{AmbiguousOffset, Offset, TimeZone};

/// Largest UTC offset accepted from metadata (real zones span -12:00 to +14:00).
const MAX_OFFSET_S: i32 = 18 * 3600;

/// Parse an exiftool date/time: `YYYY:MM:DD HH:MM:SS`, also with `-` in the date or
/// `T` before the time, optional fractional seconds (ignored) and an optional zone
/// (`Z`, `+HH:MM`, `+HHMM`, `+HH`). Impossible values (`0000:00:00 00:00:00`, blanks,
/// month 0) give `None`. An unreadable zone is dropped, not fatal.
pub(crate) fn parse_datetime(s: &str) -> Option<(DateTime, Option<Offset>)> {
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() < 19 || !b[..19].is_ascii() {
        return None;
    }
    let sep_ok = matches!(b[4], b':' | b'-')
        && b[7] == b[4]
        && matches!(b[10], b' ' | b'T')
        && b[13] == b':'
        && b[16] == b':';
    if !sep_ok {
        return None;
    }
    let year = digits(&s[0..4])?;
    let month = digits(&s[5..7])?;
    let day = digits(&s[8..10])?;
    let hour = digits(&s[11..13])?;
    let minute = digits(&s[14..16])?;
    let mut second = digits(&s[17..19])?;
    if year == 0 {
        return None;
    }
    if second == 60 {
        // A leap second, as some cameras write it.
        second = 59;
    }
    let dt = DateTime::new(
        i16::try_from(year).ok()?,
        i8::try_from(month).ok()?,
        i8::try_from(day).ok()?,
        i8::try_from(hour).ok()?,
        i8::try_from(minute).ok()?,
        i8::try_from(second).ok()?,
        0,
    )
    .ok()?;

    let mut rest = &s[19..];
    if let Some(frac) = rest.strip_prefix('.') {
        rest = frac.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    let rest = rest.trim();
    let offset = if rest.is_empty() {
        None
    } else {
        parse_offset(rest)
    };
    Some((dt, offset))
}

/// Parse a UTC offset: `Z`, `+HH:MM`, `+HHMM` or `+HH` (and `-`).
pub(crate) fn parse_offset(s: &str) -> Option<Offset> {
    let s = s.trim();
    if s.eq_ignore_ascii_case("z") {
        return Some(Offset::UTC);
    }
    let (sign, rest) = match s.as_bytes().first()? {
        b'+' => (1, &s[1..]),
        b'-' => (-1, &s[1..]),
        _ => return None,
    };
    if !rest.is_ascii() {
        return None;
    }
    let (h, m) = match rest.len() {
        2 => (rest, "00"),
        4 => (&rest[..2], &rest[2..]),
        5 if rest.as_bytes()[2] == b':' => (&rest[..2], &rest[3..]),
        _ => return None,
    };
    let (h, m) = (digits(h)?, digits(m)?);
    if m >= 60 {
        return None;
    }
    let seconds = i32::try_from(h * 3600 + m * 60).ok()?;
    if seconds > MAX_OFFSET_S {
        return None;
    }
    Offset::from_seconds(sign * seconds).ok()
}

fn digits(s: &str) -> Option<i64> {
    if s.is_empty() || !s.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// The instant at `dt` read as UTC.
pub(crate) fn as_utc(dt: DateTime) -> Option<Timestamp> {
    Offset::UTC.to_timestamp(dt).ok()
}

/// The instant of local time `dt` at `offset`.
pub(crate) fn at_offset(dt: DateTime, offset: Offset) -> Option<Timestamp> {
    offset.to_timestamp(dt).ok()
}

/// How a local time maps to the GPS zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ambiguity {
    None,
    /// The local time does not exist (clocks jumped forward).
    Gap,
    /// The local time happened twice (clocks went back).
    Fold,
}

/// The zone at a position, from the offline tzf-rs polygons.
pub(crate) fn zone_at(lat: f64, lon: f64) -> Option<TimeZone> {
    static FINDER: LazyLock<tzf_rs::DefaultFinder> = LazyLock::new(tzf_rs::DefaultFinder::new);
    let name = FINDER.get_tz_name(lon, lat);
    if name.is_empty() {
        return None;
    }
    TimeZone::get(name).ok()
}

/// Resolve local time `dt` in `tz` with jiff's "compatible" rule (a gap moves forward,
/// a fold takes the earlier instant). Returns the offset that turns `dt` into that
/// instant, so `dt - offset` is always the returned instant.
pub(crate) fn resolve_local(dt: DateTime, tz: &TimeZone) -> Option<(Offset, Timestamp, Ambiguity)> {
    let ambiguous = tz.to_ambiguous_timestamp(dt);
    let ambiguity = match ambiguous.offset() {
        AmbiguousOffset::Unambiguous { .. } => Ambiguity::None,
        AmbiguousOffset::Gap { .. } => Ambiguity::Gap,
        AmbiguousOffset::Fold { .. } => Ambiguity::Fold,
    };
    let instant = ambiguous.compatible().ok()?;
    let seconds = as_utc(dt)?.as_second() - instant.as_second();
    let offset = Offset::from_seconds(i32::try_from(seconds).ok()?).ok()?;
    Some((offset, instant, ambiguity))
}

/// Local time and offset of `instant` in `tz`.
pub(crate) fn local_in(instant: Timestamp, tz: &TimeZone) -> (DateTime, Offset) {
    let zoned = instant.to_zoned_datetime(tz.clone());
    (zoned.datetime(), zoned.offset())
}

/// `YYYY-MM-DDTHH:MM:SS`.
pub(crate) fn fmt_local(dt: DateTime) -> String {
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        dt.year(),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second()
    )
}

/// `+HH:MM` / `-HH:MM` (UTC is `+00:00`).
pub(crate) fn fmt_offset(offset: Offset) -> String {
    let seconds = offset.seconds();
    let sign = if seconds < 0 { '-' } else { '+' };
    let abs = seconds.unsigned_abs();
    format!("{sign}{:02}:{:02}", abs / 3600, (abs % 3600) / 60)
}

/// RFC 3339 in UTC, `YYYY-MM-DDTHH:MM:SSZ`.
pub(crate) fn fmt_utc(instant: Timestamp) -> String {
    let (dt, _) = local_in(instant, &TimeZone::UTC);
    format!("{}Z", fmt_local(dt))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn off(s: &str) -> Option<String> {
        parse_offset(s).map(fmt_offset)
    }

    #[test]
    fn offsets_are_normalised() {
        assert_eq!(off("Z").as_deref(), Some("+00:00"));
        assert_eq!(off("+01:00").as_deref(), Some("+01:00"));
        assert_eq!(off("+0100").as_deref(), Some("+01:00"));
        assert_eq!(off("+01").as_deref(), Some("+01:00"));
        assert_eq!(off("-05:30").as_deref(), Some("-05:30"));
        assert_eq!(off("-0330").as_deref(), Some("-03:30"));
        assert_eq!(off(" +05:45 ").as_deref(), Some("+05:45"));
        assert_eq!(off("-00:00").as_deref(), Some("+00:00"));
        for bad in [
            "",
            "   :  ",
            "01:00",
            "+1:00",
            "+01:60",
            "+19:00",
            "+0a:00",
            "+01:00:00",
        ] {
            assert_eq!(off(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn datetimes() {
        let (dt, o) = parse_datetime("2026:12:19 10:42:07").unwrap();
        assert_eq!(fmt_local(dt), "2026-12-19T10:42:07");
        assert!(o.is_none());

        let (dt, o) = parse_datetime("2026:12:19 10:42:07.123+01:00").unwrap();
        assert_eq!(fmt_local(dt), "2026-12-19T10:42:07");
        assert_eq!(fmt_offset(o.unwrap()), "+01:00");

        let (dt, o) = parse_datetime("2026-12-19T10:42:07Z").unwrap();
        assert_eq!(fmt_local(dt), "2026-12-19T10:42:07");
        assert_eq!(fmt_offset(o.unwrap()), "+00:00");

        let (_, o) = parse_datetime("2026:12:19 10:42:07-0800").unwrap();
        assert_eq!(fmt_offset(o.unwrap()), "-08:00");

        // An unreadable zone is dropped.
        let (_, o) = parse_datetime("2026:12:19 10:42:07 DST").unwrap();
        assert!(o.is_none());

        for bad in [
            "",
            "0000:00:00 00:00:00",
            "    :  :     :  :  ",
            "2026:00:10 10:00:00",
            "2026:02:30 10:00:00",
            "2026:12:19 25:00:00",
            "2026:12:19",
            "2026:12-19 10:42:07",
            "2026/12/19 10:42:07",
            "ééééééééééééééééééé",
        ] {
            assert!(parse_datetime(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn utc_format() {
        let (dt, _) = parse_datetime("2026:12:19 10:42:07").unwrap();
        let ts = at_offset(dt, parse_offset("+01:00").unwrap()).unwrap();
        assert_eq!(fmt_utc(ts), "2026-12-19T09:42:07Z");
    }
}
