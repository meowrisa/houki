//! Small lenient helpers shared by the parsers.

use aaacord_types::json::Json;
use aaacord_types::{Id, Text};
use chrono::{DateTime, NaiveDateTime, Utc};
use serde_json::Value;
use std::cmp::Ordering;

/// A 32-bit integer field; anything else (including out of range) reads as missing.
pub(crate) fn number(value: &Value, key: &str) -> Option<i32> {
    value.int(key).and_then(|n| i32::try_from(n).ok())
}

/// A non-negative 32-bit count.
pub(crate) fn count(value: &Value, key: &str) -> Option<u32> {
    number(value, key).map(|n| n.max(0) as u32)
}

/// Whether the key is present at all, even as `null`. Partial updates depend on this.
pub(crate) fn has(value: &Value, key: &str) -> bool {
    value.get(key).is_some()
}

/// The non-empty strings of an array field.
pub(crate) fn strings(value: &Value, key: &str) -> Vec<Id> {
    value
        .list(key)
        .iter()
        .filter_map(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(Into::into)
        .collect()
}

pub(crate) fn non_empty(text: &str) -> Option<&str> {
    Some(text).filter(|s| !s.is_empty())
}

pub(crate) fn text(value: &str) -> Text {
    value.into()
}

/// Ordering that ignores case, like .NET `OrdinalIgnoreCase`.
pub(crate) fn cmp_ignore_case(a: &str, b: &str) -> Ordering {
    a.chars()
        .flat_map(char::to_uppercase)
        .cmp(b.chars().flat_map(char::to_uppercase))
}

/// `needle_lower` must already be lowercase.
pub(crate) fn contains_ignore_case(haystack: &str, needle_lower: &str) -> bool {
    haystack.to_lowercase().contains(needle_lower)
}

/// ISO 8601 time. A missing offset means UTC.
pub(crate) fn parse_time(text: &str) -> Option<DateTime<Utc>> {
    if let Ok(at) = DateTime::parse_from_rfc3339(text) {
        return Some(at.with_timezone(&Utc));
    }
    NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f")
        .ok()
        .map(|at| at.and_utc())
}
