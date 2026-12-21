//! An index over exiftool's `-json -G1:4` output: every key is `Group:Tag` or
//! `Group:CopyN:Tag`, and values are numbers, strings or arrays (`-n` output).

use serde_json::Value;

struct Entry<'a> {
    group: &'a str,
    name: &'a str,
    value: &'a Value,
}

/// The tags of one file.
pub(crate) struct Tags<'a> {
    entries: Vec<Entry<'a>>,
}

impl<'a> Tags<'a> {
    /// Index the first object of exiftool's JSON array (or a bare object).
    pub fn new(json: &'a Value) -> Self {
        let object = match json {
            Value::Array(items) => items.first().and_then(Value::as_object),
            Value::Object(object) => Some(object),
            _ => None,
        };
        let entries = object
            .into_iter()
            .flatten()
            .map(|(key, value)| {
                let (group, name) = match key.split_once(':') {
                    Some((group, _)) => (group, key.rsplit(':').next().unwrap_or(key)),
                    None => ("", key.as_str()),
                };
                Entry { group, name, value }
            })
            .collect();
        Self { entries }
    }

    /// Whether the JSON was a usable exiftool result at all.
    pub fn is_object(json: &Value) -> bool {
        match json {
            Value::Array(items) => items.first().is_some_and(Value::is_object),
            Value::Object(_) => true,
            _ => false,
        }
    }

    /// Every value of tag `name`, in any group.
    pub fn all<'s>(&'s self, name: &'s str) -> impl Iterator<Item = (&'a str, &'a Value)> + 's {
        self.entries
            .iter()
            .filter(move |e| e.name == name)
            .map(|e| (e.group, e.value))
    }

    /// Every entry of a group.
    pub fn in_group<'s>(
        &'s self,
        group: &'s str,
    ) -> impl Iterator<Item = (&'a str, &'a Value)> + 's {
        self.entries
            .iter()
            .filter(move |e| e.group == group)
            .map(|e| (e.name, e.value))
    }

    /// The first value of tag `name` whose group matches one of `groups`, tried in
    /// order. A pattern ending in `*` matches a prefix; `*` alone matches any group.
    pub fn get(&self, name: &str, groups: &[&str]) -> Option<&'a Value> {
        groups.iter().find_map(|pattern| {
            self.entries
                .iter()
                .find(|e| e.name == name && group_matches(e.group, pattern))
                .map(|e| e.value)
        })
    }

    /// Like [`Tags::get`], but the first value that is usable text.
    pub fn text(&self, name: &str, groups: &[&str]) -> Option<String> {
        groups.iter().find_map(|pattern| {
            self.entries
                .iter()
                .filter(|e| e.name == name && group_matches(e.group, pattern))
                .find_map(|e| text(e.value))
        })
    }

    /// Like [`Tags::get`], but the first value that is a finite number.
    pub fn number(&self, name: &str, groups: &[&str]) -> Option<f64> {
        groups.iter().find_map(|pattern| {
            self.entries
                .iter()
                .filter(|e| e.name == name && group_matches(e.group, pattern))
                .find_map(|e| number(e.value))
        })
    }
}

fn group_matches(group: &str, pattern: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => group.starts_with(prefix),
        None => group == pattern,
    }
}

/// A value as trimmed, non-empty text. Binary placeholders are not text.
pub(crate) fn text(value: &Value) -> Option<String> {
    let s = match value {
        Value::String(s) => s.as_str(),
        Value::Number(n) => return Some(n.to_string()),
        _ => return None,
    };
    let s = s.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    if s.is_empty() || s.starts_with("base64:") || s.starts_with("(Binary data") {
        return None;
    }
    Some(s.to_string())
}

/// A value as a finite number (exiftool prints some numbers as strings).
pub(crate) fn number(value: &Value) -> Option<f64> {
    let n = match value {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    n.is_finite().then_some(n)
}

/// Every string inside a value (a list tag is a JSON array).
pub(crate) fn strings(value: &Value) -> Vec<&str> {
    match value {
        Value::String(s) => vec![s.as_str()],
        Value::Array(items) => items.iter().flat_map(strings).collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn groups_and_copies() {
        let json = json!([{
            "SourceFile": "/x/a.heic",
            "IFD0:Make": "  Apple\u{0}",
            "QuickTime:AuxiliaryImageType": "urn:a",
            "QuickTime:Copy1:AuxiliaryImageType": "urn:b",
            "XMP-exif:GPSLatitude": "-12.5",
        }]);
        let tags = Tags::new(&json);
        assert_eq!(tags.text("Make", &["IFD0"]).as_deref(), Some("Apple"));
        assert_eq!(tags.all("AuxiliaryImageType").count(), 2);
        assert_eq!(tags.number("GPSLatitude", &["XMP-*"]), Some(-12.5));
        assert_eq!(tags.number("GPSLatitude", &["GPS"]), None);
        assert!(tags.get("SourceFile", &[""]).is_some());
    }
}
