//! Whether Rails encrypts `encrypts` columns with the keys `ArEncryption` derives: what
//! config/initializers/active_record_encryption.rb decides from the credentials
//! (`Rails.application.credentials.dig(:active_record_encryption, :primary_key).blank?`).
//!
//! The credentials as railties 8.1 finds them (`Configuration#credentials_defaults`):
//! config/credentials/<env>.yml.enc, else config/credentials.yml.enc; the key from
//! `RAILS_MASTER_KEY`, else config/credentials/<env>.key, else config/master.key. No file, or no
//! key, reads as no credentials (`EncryptedConfiguration#read` rescues `MissingContentError`).
//! Otherwise the file is `ActiveSupport::EncryptedFile`'s: `aes-128-gcm` `MessageEncryptor`
//! output holding a `Marshal`ed string of YAML.
//!
//! Rust answers only what it reads for certain: YAML its parser reads as Psych would (no tags, no
//! merge keys), whose `active_record_encryption` (a string or `:symbol` key) holds no
//! `primary_key` that is not blank. Anything else is an `Err`, and the units that write encrypted
//! columns stay off.

use std::path::Path;

use yaml_rust2::{Yaml, YamlLoader};

use super::message::gcm128_decrypt;

/// `Ok` when Rails derives the column keys from `secret_key_base`; `Err` says why not, or why Rust
/// cannot tell.
pub fn derived_column_keys(
    root: &Path,
    rails_env: &str,
    env: impl Fn(&str) -> Option<String>,
) -> Result<(), String> {
    let Some(yaml) = text(root, rails_env, env)? else {
        return Ok(());
    };
    match primary_key_set(&yaml) {
        Some(false) => Ok(()),
        Some(true) => Err("the credentials hold active_record_encryption keys".into()),
        None => Err("the credentials' YAML is not one Rust reads as Psych does".into()),
    }
}

/// The credentials' YAML text as Rails finds and decrypts it; `None` when Rails reads no
/// credentials (no file or no key).
pub fn text(
    root: &Path,
    rails_env: &str,
    env: impl Fn(&str) -> Option<String>,
) -> Result<Option<String>, String> {
    let per_env = root.join(format!("config/credentials/{rails_env}.yml.enc"));
    let content_path = if per_env.exists() {
        per_env
    } else {
        root.join("config/credentials.yml.enc")
    };
    let key_path = {
        let per_env = root.join(format!("config/credentials/{rails_env}.key"));
        if per_env.exists() {
            per_env
        } else {
            root.join("config/master.key")
        }
    };
    // `ENV[env_key].presence || key_path.binread.strip`.
    let key = match env("RAILS_MASTER_KEY").filter(|key| !ruby_blank(key)) {
        Some(key) => Some(key),
        None if key_path.exists() => Some(
            String::from_utf8(std::fs::read(&key_path).map_err(|e| e.to_string())?)
                .map_err(|_| "the master key file is not text".to_string())?
                .trim_matches(ruby_strip_space)
                .to_string(),
        ),
        None => None,
    };
    let (Some(key), true) = (key, content_path.exists()) else {
        return Ok(None);
    };
    let content = std::fs::read(&content_path).map_err(|e| e.to_string())?;
    let content = String::from_utf8(content).map_err(|_| "the credentials are not text")?;
    read(&key, content.trim_matches(ruby_strip_space))
        .map(Some)
        .ok_or_else(|| "the credentials do not decrypt as Rails reads them".to_string())
}

/// `Rails.application.credentials.dig(section, key)` for plain string values: `Ok(None)` when it
/// is not there (or there are no credentials), `Err` when Rust cannot read the YAML as Psych would
/// (tags, merge keys, several documents) or the value is not a string.
pub fn string(
    root: &Path,
    rails_env: &str,
    env: impl Fn(&str) -> Option<String>,
    section: &str,
    key: &str,
) -> Result<Option<String>, String> {
    let Some(text) = text(root, rails_env, env)? else {
        return Ok(None);
    };
    if text.contains('!') || text.contains("<<") {
        return Err("the credentials' YAML is not one Rust reads as Psych does".into());
    }
    let docs = YamlLoader::load_from_str(&text).map_err(|e| e.to_string())?;
    let top = match docs.as_slice() {
        [] => return Ok(None),
        [Yaml::Hash(top)] => top,
        [Yaml::Null] => return Ok(None),
        _ => return Err("the credentials are not one YAML hash".into()),
    };
    let unread = || format!("credentials {section}.{key}: not read as Psych reads it");
    let Some(section) = find(top, section).ok_or_else(unread)? else {
        return Ok(None);
    };
    let Yaml::Hash(section) = section else {
        return Err(unread());
    };
    match find(section, key).ok_or_else(unread)? {
        None | Some(Yaml::Null) => Ok(None),
        Some(Yaml::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(unread()),
    }
}

/// The YAML text the file holds.
fn read(key: &str, message: &str) -> Option<String> {
    if key.len() != 32 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut bytes = [0u8; 16];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&key[2 * i..2 * i + 2], 16).ok()?;
    }
    let plain = gcm128_decrypt(&bytes, message).ok()?;
    String::from_utf8(marshal_string(&plain)?.to_vec()).ok()
}

/// `Marshal.load` of a String: `"\x04\x08"`, then `I"<len><bytes>\x06:\x06E(T|F)` (UTF-8 or
/// US-ASCII) or `"<len><bytes>` (binary). `None` for anything else.
fn marshal_string(data: &[u8]) -> Option<&[u8]> {
    let rest = data.strip_prefix(b"\x04\x08")?;
    let (ivars, rest) = match rest.first()? {
        b'I' => (true, rest[1..].strip_prefix(b"\"")?),
        b'"' => (false, &rest[1..]),
        _ => return None,
    };
    let (length, rest) = marshal_long(rest)?;
    let length = usize::try_from(length).ok()?;
    let (text, rest) = (rest.get(..length)?, rest.get(length..)?);
    let tail: &[u8] = rest;
    let ok = if ivars {
        tail == b"\x06:\x06ET" || tail == b"\x06:\x06EF"
    } else {
        tail.is_empty()
    };
    ok.then_some(text)
}

/// Marshal's `w_long`, for a length (not negative).
fn marshal_long(data: &[u8]) -> Option<(i64, &[u8])> {
    let first = *data.first()? as i8;
    match first {
        0 => Some((0, &data[1..])),
        5..=127 => Some((i64::from(first) - 5, &data[1..])),
        1..=4 => {
            let count = first as usize;
            let bytes = data.get(1..1 + count)?;
            let value = bytes
                .iter()
                .rev()
                .fold(0i64, |value, byte| (value << 8) | i64::from(*byte));
            Some((value, &data[1 + count..]))
        }
        _ => None,
    }
}

/// Whether `active_record_encryption.primary_key` is set (not blank): `None` when Psych might
/// read the YAML otherwise.
fn primary_key_set(text: &str) -> Option<bool> {
    // Tags (`!ruby/...`) and merge keys (`<<`) mean something to Psych only.
    if text.contains('!') || text.contains("<<") {
        return None;
    }
    let docs = YamlLoader::load_from_str(text).ok()?;
    let config = match docs.as_slice() {
        [] => return Some(false),
        [doc] => doc,
        _ => return None,
    };
    let top = match config {
        Yaml::Null => return Some(false),
        // `config.presence || {}`: a blank string is no credentials.
        Yaml::String(text) if ruby_blank(text) => return Some(false),
        Yaml::Hash(top) => top,
        _ => return None,
    };
    let section = find(top, "active_record_encryption")?;
    let Some(Yaml::Hash(section)) = section else {
        // Absent, or not a hash: `dig` finds no key (a string would raise, and Rails not boot).
        return match section {
            None | Some(Yaml::Null) => Some(false),
            _ => None,
        };
    };
    Some(match find(section, "primary_key")? {
        None | Some(Yaml::Null) | Some(Yaml::Boolean(false)) => false,
        Some(Yaml::String(text)) => !ruby_blank(text),
        Some(Yaml::Array(items)) => !items.is_empty(),
        Some(Yaml::Hash(items)) => !items.is_empty(),
        Some(_) => true,
    })
}

/// The value under `name` or `:name` (`deep_symbolize_keys` makes both the same key; with both,
/// which wins depends on order: `None`). `Some(None)` when neither is there; a key that is not a
/// string is `None` (Psych's `to_sym` might match it).
fn find<'a>(hash: &'a yaml_rust2::yaml::Hash, name: &str) -> Option<Option<&'a Yaml>> {
    let mut found = None;
    for (key, value) in hash {
        let Yaml::String(key) = key else {
            return None;
        };
        if key == name || key.strip_prefix(':') == Some(name) {
            if found.is_some() {
                return None;
            }
            found = Some(value);
        }
    }
    Some(found)
}

/// What Ruby's `String#strip` removes: NUL and ASCII white space (vertical tab included).
fn ruby_strip_space(c: char) -> bool {
    matches!(c, '\0' | '\t' | '\n' | '\x0b' | '\x0c' | '\r' | ' ')
}

/// Ruby's `String#blank?`.
fn ruby_blank(text: &str) -> bool {
    text.chars().all(char::is_whitespace)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_marshal_strings() {
        assert_eq!(
            marshal_string(b"\x04\x08I\"\x08abc\x06:\x06ET"),
            Some(b"abc".as_slice())
        );
        let long = [
            b"\x04\x08I\"\x01\xc8".as_slice(),
            &[b'a'; 200],
            b"\x06:\x06ET",
        ]
        .concat();
        assert_eq!(marshal_string(&long), Some([b'a'; 200].as_slice()));
        assert_eq!(marshal_string(b"\x04\x08\"\x06x"), Some(b"x".as_slice()));
        assert_eq!(marshal_string(b"\x04\x08I\"\x08abc\x07:\x06ET"), None);
        assert_eq!(marshal_string(b"\x04\x08[\x00"), None);
    }

    /// Files Rails wrote (rust/fixtures/credentials/make.rb) with its dummy key.
    #[test]
    fn reads_the_files_rails_writes() {
        const KEY: &str = "00112233445566778899aabbccddeeff";
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/credentials");
        let with_key = |name: &str| {
            derived_column_keys(&fixtures.join(name), "production", |var| {
                (var == "RAILS_MASTER_KEY").then(|| KEY.to_string())
            })
        };
        assert_eq!(with_key("plain"), Ok(()));
        assert_eq!(with_key("salt_only"), Ok(()));
        assert!(with_key("column_keys").is_err());
        // No key: Rails reads no credentials.
        assert_eq!(
            derived_column_keys(&fixtures.join("column_keys"), "production", |_| None),
            Ok(())
        );
        // Another key: the file does not decrypt (Rails would not boot).
        let wrong = derived_column_keys(&fixtures.join("plain"), "production", |_| {
            Some("ffeeddccbbaa99887766554433221100".into())
        });
        assert!(wrong.is_err());
        // No file.
        assert_eq!(
            derived_column_keys(&fixtures, "production", |_| Some(KEY.into())),
            Ok(())
        );
    }

    #[test]
    fn reads_a_credentials_string_as_dig_does() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/credentials");
        const KEY: &str = "00112233445566778899aabbccddeeff";
        let key = |var: &str| (var == "RAILS_MASTER_KEY").then(|| KEY.to_string());
        let plain = fixtures.join("plain");
        assert_eq!(
            string(&plain, "production", key, "aws", "bucket"),
            Ok(Some("x".into()))
        );
        assert_eq!(string(&plain, "production", key, "aws", "region"), Ok(None));
        assert_eq!(string(&plain, "production", key, "smtp", "user"), Ok(None));
        assert!(string(&plain, "production", key, "secret_key_base", "x").is_err());
        assert_eq!(
            string(&plain, "production", |_| None, "aws", "bucket"),
            Ok(None)
        );
    }

    #[test]
    fn finds_the_primary_key_as_rails() {
        for (yaml, set) in [
            ("", Some(false)),
            ("secret_key_base: abc\n", Some(false)),
            (
                "active_record_encryption:\n  primary_key: abc\n",
                Some(true),
            ),
            (
                ":active_record_encryption:\n  :primary_key: abc\n",
                Some(true),
            ),
            (
                "active_record_encryption:\n  primary_key: ''\n",
                Some(false),
            ),
            (
                "active_record_encryption:\n  key_derivation_salt: x\n",
                Some(false),
            ),
            ("active_record_encryption:\n  primary_key: 12\n", Some(true)),
            (
                "active_record_encryption:\n  primary_key: [a]\n",
                Some(true),
            ),
            (
                "a: &x\n  primary_key: k\nactive_record_encryption:\n  <<: *x\n",
                None,
            ),
            ("active_record_encryption: !ruby/object {}\n", None),
            (
                "active_record_encryption: {}\n:active_record_encryption: {}\n",
                None,
            ),
            ("- a\n", None),
        ] {
            assert_eq!(primary_key_set(yaml), set, "{yaml:?}");
        }
    }
}
