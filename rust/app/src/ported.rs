//! What the front door and the worker once read from the Rails app's Ruby files when they started
//! (constants, prompts, the import map's pins, the social logos), now owned by Rust:
//! rust/app/src/ported.json, compiled into the binary, so no Ruby file is read at runtime.
//!
//! ported.json is the source of truth: change a value there, and the tests that use it.

use std::sync::OnceLock;

use serde_json::{Map, Value};

const SOURCE: &str = include_str!("ported.json");

fn all() -> Result<&'static Map<String, Value>, String> {
    static PARSED: OnceLock<Result<Map<String, Value>, String>> = OnceLock::new();
    PARSED
        .get_or_init(|| match serde_json::from_str(SOURCE) {
            Ok(Value::Object(map)) => Ok(map),
            Ok(_) => Err("ported.json: not an object".into()),
            Err(e) => Err(format!("ported.json: {e}")),
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// The value stored under `key`.
pub fn get(key: &str) -> Result<&'static Value, String> {
    all()?
        .get(key)
        .ok_or_else(|| format!("ported.json: no {key}"))
}

/// The text stored under `key`.
pub fn text(key: &str) -> Result<String, String> {
    get(key)?
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| format!("ported.json: {key} is not a text"))
}

/// The integer stored under `key`.
pub fn integer(key: &str) -> Result<i64, String> {
    get(key)?
        .as_i64()
        .ok_or_else(|| format!("ported.json: {key} is not an integer"))
}

/// The pairs of texts stored under `key` (`[["a", "b"], ...]`).
pub fn pairs(key: &str) -> Result<Vec<(String, String)>, String> {
    get(key)?
        .as_array()
        .and_then(|list| {
            list.iter()
                .map(|pair| match pair.as_array()?.as_slice() {
                    [a, b] => Some((a.as_str()?.to_string(), b.as_str()?.to_string())),
                    _ => None,
                })
                .collect()
        })
        .ok_or_else(|| format!("ported.json: {key} is not a list of pairs"))
}

/// The text `field` of the object stored under `key`.
pub fn field(key: &str, field: &str) -> Result<String, String> {
    get(key)?
        .get(field)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("ported.json: no {key}.{field}"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_values() {
        assert!(super::text("privacy_policy_version").is_ok());
        assert!(super::integer("regenerate_cost").is_ok());
        assert!(super::pairs("importmap_pins").is_ok_and(|pins| !pins.is_empty()));
        assert!(super::get("no such key").is_err());
        assert!(
            super::field("social_logos", "google_oauth2").is_ok_and(|svg| svg.contains("<svg"))
        );
    }
}
