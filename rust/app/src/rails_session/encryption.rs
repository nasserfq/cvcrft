//! Active Record encryption (`encrypts :column`) as this app configures it
//! (config/initializers/active_record_encryption.rb), for the columns Rust reads: activerecord-8.1.4
//! `ActiveRecord::Encryption` with its defaults under `load_defaults 8.0`.
//!
//! - Keys: the initializer derives `primary_key` and `key_derivation_salt` from
//!   `Rails.application.key_generator` (`generate_key("active_record_encryption.<name>", 32)`, as
//!   hex), when credentials hold none. `DerivedSecretKeyProvider` then derives the AES key from the
//!   primary key with `ActiveSupport::KeyGenerator.new(primary_key, hash_digest_class: SHA256)`
//!   (65536 iterations) and the salt: `encryption/key_generator.rb#derive_key_from`.
//! - Message: `MessageSerializer` JSON, `{"p":base64(data),"h":{"iv":base64,"at":base64}}`, plus
//!   `"c":true` when the text was over 140 bytes and Zlib-deflated first (`encryptor.rb`), AES-256-GCM
//!   with a random 12-byte IV and empty auth data (`cipher/aes256_gcm.rb`). No key references
//!   (`store_key_references` is off).
//! - `support_unencrypted_data` is on: Rails reads a value that is not such a message as plain text.
//!   Rust does not guess: `decrypt` answers `None` and the unit leaves the request to Rails.

use aes_gcm::Aes256Gcm;
use aes_gcm::aead::{Aead, KeyInit};
use serde_json::Value;

use super::message::{strict_decode, strict_encode};
use super::{KeyDigest, generate_key};

/// `ActiveSupport::KeyGenerator`'s default iterations (`2**16`).
const DERIVE_ITERATIONS: u32 = 65_536;
/// `Encryptor::THRESHOLD_TO_JUSTIFY_COMPRESSION`.
const COMPRESS_OVER: usize = 140;
const IV_LENGTH: usize = 12;
const TAG_LENGTH: usize = 16;

/// The key `encrypts` columns are read and written with. Derive once at start (65536 rounds).
#[derive(Clone)]
pub struct ArEncryption {
    key: [u8; 32],
}

impl ArEncryption {
    /// From `secret_key_base` as the initializer derives it, with the app's key generator digest.
    pub fn derive_with(digest: KeyDigest, secret_key_base: &str) -> Self {
        let hex = |name: &str| -> String {
            let key: [u8; 32] = generate_key(
                digest,
                secret_key_base,
                &format!("active_record_encryption.{name}"),
            );
            key.iter().map(|b| format!("{b:02x}")).collect()
        };
        let (primary_key, salt) = (hex("primary_key"), hex("key_derivation_salt"));
        let mut key = [0u8; 32];
        pbkdf2::pbkdf2_hmac::<sha2::Sha256>(
            primary_key.as_bytes(),
            salt.as_bytes(),
            DERIVE_ITERATIONS,
            &mut key,
        );
        Self { key }
    }

    /// From `SECRET_KEY_BASE` and `RAILS_KEY_GENERATOR_DIGEST`, as `Keys::from_env`.
    pub fn from_env() -> Result<Self, String> {
        let digest = KeyDigest::from_env()?;
        match std::env::var("SECRET_KEY_BASE") {
            Ok(secret) if !secret.is_empty() => Ok(Self::derive_with(digest, &secret)),
            _ => Err("SECRET_KEY_BASE is not set".into()),
        }
    }

    /// The column's text, or `None` when Rails might read it otherwise: not a message in this
    /// format (plain text from before encryption, other headers), a failed tag, text that is not
    /// UTF-8.
    pub fn decrypt(&self, stored: &str) -> Option<String> {
        let Value::Object(message) = serde_json::from_str::<Value>(stored).ok()? else {
            return None;
        };
        if message.len() != 2 {
            return None;
        }
        let payload = strict_decode(message.get("p")?.as_str()?)?;
        let Value::Object(headers) = message.get("h")? else {
            return None;
        };
        let mut compressed = false;
        let mut ascii = false;
        for (name, value) in headers {
            match (name.as_str(), value) {
                ("iv" | "at", Value::String(_)) => {}
                ("c", Value::Bool(true)) => compressed = true,
                // Text Ruby held in US-ASCII (`encrypt_encoded`): the same bytes in UTF-8.
                ("e", Value::String(encoding)) if encoding == "US-ASCII" => ascii = true,
                _ => return None,
            }
        }
        let iv = strict_decode(headers.get("iv")?.as_str()?)?;
        let tag = strict_decode(headers.get("at")?.as_str()?)?;
        let iv: [u8; IV_LENGTH] = iv.try_into().ok()?;
        if tag.len() != TAG_LENGTH {
            return None;
        }
        let cipher = Aes256Gcm::new_from_slice(&self.key).ok()?;
        let plain = cipher
            .decrypt(&iv.into(), [payload, tag].concat().as_slice())
            .ok()?;
        let plain = if compressed {
            use std::io::Read;
            let mut out = Vec::new();
            flate2::read::ZlibDecoder::new(plain.as_slice())
                .read_to_end(&mut out)
                .ok()?;
            out
        } else {
            plain
        };
        if ascii && !plain.is_ascii() {
            return None;
        }
        String::from_utf8(plain).ok()
    }

    /// Whether `stored` has a message's shape (a JSON object with a payload and headers), which
    /// `decrypt` may still refuse (another key, other headers). What has not is text from before
    /// the column was encrypted, which `support_unencrypted_data` reads as it is.
    pub fn is_message(stored: &str) -> bool {
        serde_json::from_str::<Value>(stored)
            .is_ok_and(|value| value.get("p").is_some() && value.get("h").is_some())
    }

    /// `encrypt` as `encrypts :content` stores it: deflated when over 140 bytes, a new IV each
    /// time, the headers in Rails' order (`iv`, `at`, then `c`).
    pub fn encrypt(&self, text: &str) -> String {
        self.encrypt_encoded(text, None)
    }

    /// `encrypt` of a text Ruby holds in another encoding than UTF-8: its name in the `e` header,
    /// after `at`.
    pub fn encrypt_encoded(&self, text: &str, encoding: Option<&str>) -> String {
        let (data, compressed) = if text.len() > COMPRESS_OVER {
            use std::io::Write;
            let mut encoder =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            encoder
                .write_all(text.as_bytes())
                .expect("deflating into memory");
            (encoder.finish().expect("deflating into memory"), true)
        } else {
            (text.as_bytes().to_vec(), false)
        };
        let cipher = Aes256Gcm::new_from_slice(&self.key).expect("a 32-byte key");
        let mut iv = [0u8; IV_LENGTH];
        getrandom::fill(&mut iv).expect("the system's random numbers");
        let mut sealed = cipher
            .encrypt(&iv.into(), data.as_slice())
            .expect("AES-GCM encrypts any column-sized text");
        let tag = sealed.split_off(sealed.len() - TAG_LENGTH);
        let mut headers = serde_json::Map::new();
        headers.insert("iv".into(), Value::String(strict_encode(&iv)));
        headers.insert("at".into(), Value::String(strict_encode(&tag)));
        if let Some(encoding) = encoding {
            headers.insert("e".into(), Value::String(encoding.into()));
        }
        if compressed {
            headers.insert("c".into(), Value::Bool(true));
        }
        let mut message = serde_json::Map::new();
        message.insert("p".into(), Value::String(strict_encode(&sealed)));
        message.insert("h".into(), Value::Object(headers));
        Value::Object(message).to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Written by Rails (`ActiveRecord::Encryption::Encryptor.new.encrypt`) with
    /// The recording's dummy `SECRET_KEY_BASE` (rust/fixtures/env.sh): short, deflated (over 140
    /// bytes) and empty.
    const RAILS: &[(&str, &str)] = &[
        (
            "Sara <Dev> & \"Co\"",
            r#"{"p":"5XLVJbXgrn6ibLld7cokYIw=","h":{"iv":"7ZGoi48l8RskjH5T","at":"2oNfA2U8i1UeztwBV8QkSA=="}}"#,
        ),
        (
            "مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا مرحبا ",
            r#"{"p":"z6ZaI+8XCLWmFqFlAfoSsUvNifK/pkON/A==","h":{"iv":"+gvcIyVIuj2dXWMg","at":"UA1XLTf5jlI6JTdd+G75sg==","c":true}}"#,
        ),
        (
            "",
            r#"{"p":"","h":{"iv":"fs3o2Dp4OTx5Fiqa","at":"TAB6owF3wniqeDuW1s8y1Q=="}}"#,
        ),
    ];

    fn keys() -> ArEncryption {
        ArEncryption::derive_with(KeyDigest::APP, "rust-record-not-a-secret")
    }

    #[test]
    fn reads_what_rails_encrypted() {
        let keys = keys();
        for (plain, stored) in RAILS {
            assert_eq!(keys.decrypt(stored).as_deref(), Some(*plain), "{stored}");
        }
    }

    #[test]
    fn reads_back_us_ascii_text() {
        let keys = keys();
        let stored = keys.encrypt_encoded("5", Some("US-ASCII"));
        assert!(stored.contains(r#""e":"US-ASCII""#), "{stored}");
        assert_eq!(keys.decrypt(&stored).as_deref(), Some("5"));
        let other = keys.encrypt_encoded("5", Some("ISO-8859-1"));
        assert_eq!(keys.decrypt(&other), None);
    }

    #[test]
    fn tells_messages_from_plain_text() {
        for (_, stored) in RAILS {
            assert!(ArEncryption::is_message(stored), "{stored}");
        }
        for plain in [
            "Plain text from before encryption",
            "{}",
            "[1]",
            r#"{"p":"x"}"#,
            "",
        ] {
            assert!(!ArEncryption::is_message(plain), "{plain}");
        }
    }

    #[test]
    fn reads_back_what_it_encrypts_in_rails_format() {
        let keys = keys();
        for (plain, _) in RAILS {
            let stored = keys.encrypt(plain);
            assert!(stored.starts_with(r#"{"p":""#), "{stored}");
            assert_eq!(
                stored.contains(r#","c":true}"#),
                plain.len() > 140,
                "{stored}"
            );
            assert_eq!(keys.decrypt(&stored).as_deref(), Some(*plain));
        }
    }

    #[test]
    fn leaves_anything_else_to_rails() {
        let keys = keys();
        let (_, short) = RAILS[0];
        for stored in [
            "Plain text from before encryption",
            r#"{"p":"x"}"#,
            &short.replace(r#""at""#, r#""k":"a","at""#),
            &short.replace("5XLV", "5XLW"),
        ] {
            assert_eq!(keys.decrypt(stored), None, "{stored}");
        }
        let other = ArEncryption::derive_with(KeyDigest::APP, "another-secret");
        assert_eq!(other.decrypt(short), None);
    }
}
