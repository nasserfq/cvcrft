//! What the front door and the worker once read from the Rails app's Ruby files when they started
//! (constants, prompts, the import map's pins, the social logos), now owned by Rust:
//! rust/app/src/ported.json, compiled into the binary, so no Ruby file is read at runtime.
//!
//! While the Rails app is still in the repository, `tests::matches_the_ruby` reads every value
//! again from the Ruby files, as the units read them before, and fails when one changed: change
//! the Rust port, then write the file again with `SEERA_WRITE_PORTED=1 cargo test ported`.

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
pub fn pair_list(pairs: &[(String, String)]) -> Value {
    Value::Array(
        pairs
            .iter()
            .map(|(a, b)| Value::Array(vec![a.clone().into(), b.clone().into()]))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use serde_json::{Map, Value};

    use crate::units;
    use crate::worker;

    /// Every value, read from the Ruby files under `root` as the units read them before.
    fn from_ruby(root: &Path) -> Result<Map<String, Value>, String> {
        let mut out = Map::new();
        let mut put = |key: &str, value: Value| {
            out.insert(key.to_string(), value);
        };
        put(
            "privacy_policy_version",
            units::pages::policy_version_from_ruby(root)?.into(),
        );
        put(
            "social_logos",
            Value::Object(units::login::social_logos_from_ruby(root)?),
        );
        put(
            "importmap_pins",
            super::pair_list(&units::html::assets::importmap_pins_from_ruby(root)?),
        );
        let (stale_after, regenerate_cost) = units::ai_pages::generations::from_ruby(root)?;
        put("stale_after_minutes", stale_after.into());
        put("regenerate_cost", regenerate_cost.into());
        put(
            "ats_templates",
            super::pair_list(&units::resume_show::template_catalog_from_ruby(root)?),
        );
        put(
            "job_applications",
            units::my_jobs::constants_from_ruby(root)?,
        );
        units::ai_writes::apply::mirrored_from_ruby(root)?;
        put(
            "faraday_agent",
            units::social::faraday_agent_from_ruby(root)?.into(),
        );
        for (key, value) in worker::ported_from_ruby(root)? {
            put(key, value);
        }
        Ok(out)
    }

    #[test]
    fn matches_the_ruby() {
        let root = Path::new(crate::original::ROOT);
        let found = Value::Object(from_ruby(root).expect("the Ruby files"));
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/ported.json");
        if std::env::var("SEERA_WRITE_PORTED").is_ok_and(|v| v == "1") {
            let text = serde_json::to_string_pretty(&found).expect("JSON") + "\n";
            std::fs::write(&path, text).expect("writes ported.json");
        }
        let committed: Value = serde_json::from_str(super::SOURCE).expect("ported.json");
        assert!(
            committed == found,
            "rust/app/src/ported.json no longer matches the Ruby files: port the change, then run \
             SEERA_WRITE_PORTED=1 cargo test ported"
        );
    }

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
