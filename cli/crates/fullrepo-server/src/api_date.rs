use chrono::NaiveDateTime;
use serde::Serializer;

pub fn format(value: NaiveDateTime) -> String {
    let formatted = value.format("%Y-%m-%dT%H:%M:%S%.f").to_string();
    if formatted.contains('.') {
        formatted
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned()
    } else {
        formatted
    }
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
