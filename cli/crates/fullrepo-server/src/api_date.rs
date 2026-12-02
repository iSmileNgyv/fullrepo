//! API date-times. Stored as UTC `timestamp` columns, sent as RFC 3339 with milliseconds
//! and `Z` (`2026-11-22T23:56:38.700Z`).

use chrono::NaiveDateTime;
use serde::Serializer;

pub fn format(value: NaiveDateTime) -> String {
    value.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

pub fn required<S: Serializer>(value: &NaiveDateTime, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&format(*value))
}

pub fn optional<S: Serializer>(
    value: &Option<NaiveDateTime>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match value {
        Some(value) => serializer.serialize_some(&format(*value)),
        None => serializer.serialize_none(),
    }
}
