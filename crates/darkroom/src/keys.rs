//! Validation of caller-supplied object keys and prefixes.
//!
//! Keys are checked before any storage call, so a request can only read below
//! `paths.source_prefixes` and only write below `paths.output_prefixes`.
//!
//! The rules, for both source keys and output prefixes:
//!
//! - not empty, at most [`MAX_KEY_BYTES`] bytes (the S3 limit);
//! - no leading `/`, no `\`, no control characters (C0, DEL and C1, which
//!   includes NUL);
//! - no empty segment (`a//b`), and no `.` or `..` segment;
//! - starts with one of the configured prefixes.
//!
//! A source key must not end with `/` (it names an object); an output prefix must
//! end with `/` (output names are appended to it).
//!
//! Percent signs are ordinary characters. Object keys are opaque strings in S3 and
//! darkroom never URL-decodes them, so `originals/%2e%2e/x` is a key with a literal
//! `%2e%2e` segment, not a traversal, and it is accepted (the filesystem backend
//! stores it under that literal name too). Any other Unicode text (accents, emoji,
//! non-Latin scripts, spaces) is allowed.

use crate::config::PathsConfig;
use crate::error::JobError;

/// Longest accepted key or prefix, in bytes (S3's own limit).
pub const MAX_KEY_BYTES: usize = 1024;

/// Check `source.key`: a plain relative key inside one of `paths.source_prefixes`.
pub fn validate_source_key(key: &str, paths: &PathsConfig) -> Result<(), JobError> {
    check_shape(key, "source.key")?;
    if key.ends_with('/') {
        return Err(JobError::invalid("source.key must not end with '/'"));
    }
    check_prefix(key, "source.key", &paths.source_prefixes)
}

/// Check `output.prefix`: ends in `/`, plain relative, inside one of `paths.output_prefixes`.
pub fn validate_output_prefix(prefix: &str, paths: &PathsConfig) -> Result<(), JobError> {
    check_shape(prefix, "output.prefix")?;
    if !prefix.ends_with('/') {
        return Err(JobError::invalid("output.prefix must end with '/'"));
    }
    check_prefix(prefix, "output.prefix", &paths.output_prefixes)
}

/// Rules shared by keys and prefixes.
fn check_shape(value: &str, what: &str) -> Result<(), JobError> {
    if value.is_empty() {
        return Err(JobError::invalid(format!("{what} must not be empty")));
    }
    if value.len() > MAX_KEY_BYTES {
        return Err(JobError::invalid(format!(
            "{what} is longer than {MAX_KEY_BYTES} bytes"
        )));
    }
    if value.starts_with('/') {
        return Err(JobError::invalid(format!("{what} must not start with '/'")));
    }
    if value.contains('\\') {
        return Err(JobError::invalid(format!("{what} must not contain '\\'")));
    }
    if value.chars().any(char::is_control) {
        return Err(JobError::invalid(format!(
            "{what} must not contain control characters"
        )));
    }
    // A single trailing '/' is checked by the callers; every other segment must be
    // a real name.
    let body = value.strip_suffix('/').unwrap_or(value);
    for segment in body.split('/') {
        match segment {
            "" => {
                return Err(JobError::invalid(format!(
                    "{what} must not contain an empty segment ('//')"
                )));
            }
            "." | ".." => {
                return Err(JobError::invalid(format!(
                    "{what} must not contain '.' or '..' segments"
                )));
            }
            _ => {}
        }
    }
    Ok(())
}

fn check_prefix(value: &str, what: &str, allowed: &[String]) -> Result<(), JobError> {
    if allowed.iter().any(|p| value.starts_with(p.as_str())) {
        Ok(())
    } else {
        Err(JobError::invalid(format!(
            "{what} must start with one of the allowed prefixes: {}",
            allowed.join(", ")
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCode;

    fn paths() -> PathsConfig {
        PathsConfig {
            source_prefixes: vec!["originals/".into(), "uploads/in/".into()],
            output_prefixes: vec!["derived/".into()],
        }
    }

    #[test]
    fn source_keys() {
        let long_ok = format!("originals/{}", "a".repeat(MAX_KEY_BYTES - 10));
        let long_bad = format!("originals/{}", "a".repeat(MAX_KEY_BYTES - 9));
        let table: &[(&str, bool)] = &[
            // Accepted.
            ("originals/a.jpg", true),
            ("originals/2024/06/IMG_0001.HEIC", true),
            ("uploads/in/x.mp4", true),
            ("originals/ünïcødé/写真 1.jpg", true),
            ("originals/emoji-📷.jpg", true),
            ("originals/with space.jpg", true),
            ("originals/.hidden", true),
            ("originals/a..b", true),
            ("originals/...", true),
            ("originals/a.", true),
            // Literal percent sequences: keys are never decoded.
            ("originals/%2e%2e/secret", true),
            ("originals/%2F..%2F", true),
            ("originals/a%00b", true),
            (long_ok.as_str(), true),
            // Rejected: shape.
            ("", false),
            (long_bad.as_str(), false),
            ("/originals/a.jpg", false),
            ("originals/a.jpg/", false),
            ("originals/", false),
            ("originals\\a.jpg", false),
            ("originals/a\\..\\b", false),
            ("originals//a.jpg", false),
            ("originals/a//b.jpg", false),
            ("originals/./a.jpg", false),
            ("originals/../derived/a.jpg", false),
            ("originals/a/..", false),
            ("originals/a/.", false),
            ("originals/..", false),
            // Rejected: control characters.
            ("originals/a\0b", false),
            ("originals/a\nb", false),
            ("originals/a\tb", false),
            ("originals/a\rb", false),
            ("originals/a\u{7f}b", false),
            ("originals/a\u{85}b", false),
            ("originals/a\u{9f}b", false),
            // Rejected: prefix.
            ("derived/a.jpg", false),
            ("original/a.jpg", false),
            ("originalsX/a.jpg", false),
            ("Originals/a.jpg", false),
            ("uploads/a.jpg", false),
            ("../originals/a.jpg", false),
            ("./originals/a.jpg", false),
        ];
        for (key, ok) in table {
            let result = validate_source_key(key, &paths());
            assert_eq!(result.is_ok(), *ok, "{key:?}: {result:?}");
            if let Err(e) = result {
                assert_eq!(e.code, ErrorCode::InvalidRequest, "{key:?}");
                assert!(e.message.starts_with("source.key"), "{key:?}: {e}");
            }
        }
    }

    #[test]
    fn output_prefixes() {
        let long_bad = format!("derived/{}/", "a".repeat(MAX_KEY_BYTES));
        let table: &[(&str, bool)] = &[
            ("derived/", true),
            ("derived/m1/r1/", true),
            ("derived/médias/ä/", true),
            ("derived/%2e%2e/", true),
            ("derived/m1/r1", false),
            ("derived", false),
            ("", false),
            ("/", false),
            ("//", false),
            ("/derived/m1/", false),
            ("derived//", false),
            ("derived//m1/", false),
            ("derived/../originals/", false),
            ("derived/./", false),
            ("derived/m1/../", false),
            ("derived/a\\b/", false),
            ("derived/a\0/", false),
            ("derived/a\u{1b}/", false),
            ("originals/m1/", false),
            ("derivedX/m1/", false),
            (long_bad.as_str(), false),
        ];
        for (prefix, ok) in table {
            let result = validate_output_prefix(prefix, &paths());
            assert_eq!(result.is_ok(), *ok, "{prefix:?}: {result:?}");
            if let Err(e) = result {
                assert_eq!(e.code, ErrorCode::InvalidRequest, "{prefix:?}");
                assert!(e.message.starts_with("output.prefix"), "{prefix:?}: {e}");
            }
        }
    }

    #[test]
    fn messages_are_clear() {
        let e = validate_source_key("derived/a.jpg", &paths()).unwrap_err();
        assert!(e.message.contains("originals/, uploads/in/"), "{e}");
        let e = validate_output_prefix("derived/x", &paths()).unwrap_err();
        assert!(e.message.contains("end with '/'"), "{e}");
        let e = validate_source_key("originals/../x", &paths()).unwrap_err();
        assert!(e.message.contains("'..'"), "{e}");
    }
}
