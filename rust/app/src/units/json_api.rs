//! What the JSON endpoints of the imports and AI tools units share: their routes' ids and
//! formats as Rails' router reads them, rows read as `row_to_json`, and JSON values printed only
//! when Ruby would print them the same way.

use serde_json::{Map, Value as Json};

use super::resumes;

/// `ActiveSupport::JSON.decode`'s (`JSON.parse`) default `max_nesting`: deeper text raises.
const MAX_NESTING: usize = 100;

/// A record id segment of a route with `(.:format)`: plain digits (Rails casts `12abc` to 12,
/// so anything else goes to Rails), and whether it ended in `.json`. `None` for any other format.
pub fn record_id(segment: &str) -> Option<(i64, bool)> {
    let (id, json) = match segment.strip_suffix(".json") {
        Some(id) => (id, true),
        None => (segment, false),
    };
    plain_id(id).map(|id| (id, json))
}

/// Digits only, no leading zero, within `bigint`.
pub fn plain_id(id: &str) -> Option<i64> {
    let plain = !id.is_empty()
        && id.len() <= 18
        && id.bytes().all(|b| b.is_ascii_digit())
        && !id.starts_with('0');
    plain.then(|| id.parse().ok()).flatten()
}

/// A static segment with `(.:format)`: `Some(json)` when `segment` is `name` or `name.json`.
pub fn action(segment: &str, name: &str) -> Option<bool> {
    if segment == name {
        Some(false)
    } else {
        (segment.strip_suffix(".json") == Some(name)).then_some(true)
    }
}

/// One row as `row_to_json` writes it, as an object.
pub fn object(row: &str) -> Result<Map<String, Json>, String> {
    match serde_json::from_str::<Json>(row).map_err(|e| format!("row: {e}"))? {
        Json::Object(fields) => Ok(fields),
        _ => Err("a row that is not an object".into()),
    }
}

/// A value Ruby decoded from a `json` or `jsonb` column and `ActiveSupport::JSON.encode` prints
/// as `rails_session::as_json_encode` does (floats as Ruby spells them): no number serde reads as a
/// float that Ruby might read as an Integer (past `u64`, so 1e19 or more), no deeper than
/// `JSON.parse` reads.
pub fn plain(value: Json) -> Result<Json, String> {
    plain_as(value, false)
}

/// `plain` with no float at all, for a value serde prints (`JSON.pretty_generate`'s, say).
pub fn plain_integers(value: Json) -> Result<Json, String> {
    plain_as(value, true)
}

fn plain_as(value: Json, no_floats: bool) -> Result<Json, String> {
    fn check(value: &Json, depth: usize, no_floats: bool) -> Result<(), String> {
        match value {
            Json::Number(n) if !(n.is_i64() || n.is_u64()) && no_floats => Err("a float".into()),
            Json::Number(n)
                if !(n.is_i64() || n.is_u64())
                    && !n.as_f64().is_some_and(|f| f.is_finite() && f.abs() < 1e19) =>
            {
                Err("a number past u64 read as a float".into())
            }
            Json::Array(_) | Json::Object(_) if depth >= MAX_NESTING => {
                Err("nested deeper than JSON.parse reads".into())
            }
            Json::Array(items) => items
                .iter()
                .try_for_each(|v| check(v, depth + 1, no_floats)),
            Json::Object(fields) => fields
                .values()
                .try_for_each(|v| check(v, depth + 1, no_floats)),
            _ => Ok(()),
        }
    }
    check(&value, 0, no_floats)?;
    Ok(value)
}

/// A field of a row: `Ok(None)` when the row has no such column.
pub fn field<'a>(row: &'a Map<String, Json>, name: &str) -> Result<&'a Json, String> {
    row.get(name).ok_or_else(|| format!("no column {name}"))
}

/// A text or null column.
pub fn text_or_null(row: &Map<String, Json>, name: &str) -> Result<Json, String> {
    match field(row, name)? {
        value @ (Json::Null | Json::String(_)) => Ok(value.clone()),
        other => Err(format!("{name}: {other} for a text column")),
    }
}

/// An integer or null column.
pub fn integer_or_null(row: &Map<String, Json>, name: &str) -> Result<Json, String> {
    match field(row, name)? {
        value @ Json::Null => Ok(value.clone()),
        value @ Json::Number(n) if n.is_i64() => Ok(value.clone()),
        other => Err(format!("{name}: {other} for an integer column")),
    }
}

/// A `timestamp` column as `TimeWithZone#as_json` prints it in UTC (`xmlschema(3)`).
pub fn timestamp(row: &Map<String, Json>, name: &str) -> Result<Json, String> {
    match field(row, name)? {
        Json::Null => Ok(Json::Null),
        Json::String(text) => resumes::xmlschema(text, 3)
            .map(Json::String)
            .ok_or_else(|| format!("{name}: timestamp {text}")),
        other => Err(format!("{name}: {other} for a timestamp")),
    }
}

/// A `json`/`jsonb` column, as `row_to_json` embeds it, decoded as Ruby decodes it.
pub fn json_column(row: &Map<String, Json>, name: &str) -> Result<Json, String> {
    plain(field(row, name)?.clone()).map_err(|why| format!("{name}: {why}"))
}

/// `String#blank?`: empty or only Unicode white space (`[[:space:]]`).
pub fn blank(text: &str) -> bool {
    text.chars().all(char::is_whitespace)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_formats_as_the_router_reads_them() {
        assert_eq!(record_id("12"), Some((12, false)));
        assert_eq!(record_id("12.json"), Some((12, true)));
        for bad in [
            "12.xml",
            "012",
            "12abc",
            "",
            ".json",
            "1.json.json",
            "9999999999999999999",
        ] {
            assert_eq!(record_id(bad), None, "{bad}");
        }
        assert_eq!(action("status", "status"), Some(false));
        assert_eq!(action("status.json", "status"), Some(true));
        assert_eq!(action("status.xml", "status"), None);
        assert_eq!(action("edit", "status"), None);
    }

    #[test]
    fn plain_values_only() {
        assert!(plain(serde_json::json!({"a": [1, "x", null, {"b": true}]})).is_ok());
        assert!(plain(serde_json::json!({"a": 0.5})).is_ok());
        assert!(plain(serde_json::json!({"a": 1e19})).is_err());
        let mut deep = Json::Null;
        for _ in 0..100 {
            deep = Json::Array(vec![deep]);
        }
        assert!(plain(deep.clone()).is_ok());
        assert!(plain(Json::Array(vec![deep])).is_err());
    }

    #[test]
    fn blank_as_active_support() {
        assert!(blank(""));
        assert!(blank(" \n\u{a0}\u{3000}"));
        assert!(!blank(" x "));
    }
}
