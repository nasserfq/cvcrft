//! The Rails session, read and written as this app's Rails 8.1.4 does it, so Rust and Rails can
//! serve the same visitor in turn: the `_cvcraft_session` cookie, Devise's `remember_user_token`,
//! the Warden user in the session, and CSRF tokens.
//!
//! Every parameter below is Rails' own (the gem paths are in `rust/README.md`, Session), and
//! `fixture_tests` proves both directions against what real Rails wrote and accepted:
//! `rust/fixtures/rails.json` is what Rails wrote, read here; `rust.json` is what this module
//! wrote and Rails read (`rust/fixtures/verify.rb`), read back here, and what it writes now must
//! keep its shape. `rust/fixtures/write-session-fixtures` writes both again with Rails.
//!
//! - Keys: `ActiveSupport::KeyGenerator` (PBKDF2, 1000 iterations, from `SECRET_KEY_BASE`) with
//!   ActionDispatch's salts. The digest is HMAC-SHA1, not the SHA256 `load_defaults 8.0`
//!   configures: config/initializers/active_record_encryption.rb builds the app's key generator
//!   before `after_initialize` sets SHA256 (when credentials hold no Active Record encryption
//!   keys), and the generator keeps the class default, SHA1. See `KeyDigest`.
//! - Encrypted cookies (`cookies.encrypted`, which the cookie session store uses): AES-256-GCM in
//!   the metadata envelope with purpose `cookie.<name>` and the cookie's expiry. Rails also reads
//!   the legacy AES-256-CBC + HMAC-SHA1 format and rewrites it; `Read::rotated` says when.
//!   `cookies_rotations` is empty in this app.
//! - Signed cookies (`cookies.signed`, Devise's remember-me): HMAC-SHA1 in the same envelope.
//! - Payloads are JSON (`cookies_serializer = :json`).

mod credentials;
mod csrf;
mod encryption;
mod message;
mod warden;

#[cfg(test)]
mod fixture_tests;

use std::time::{Duration, SystemTime};

use axum::http::{HeaderMap, header};
use serde_json::{Map, Value};

pub use credentials::derived_column_keys;
pub use credentials::string as credentials_string;
pub use csrf::{
    NullOrigin, RealToken, SESSION_KEY as CSRF_SESSION_KEY, generate_csrf_token,
    valid_request_origin, verified_request,
};
pub use encryption::ArEncryption;
pub use message::as_json_encode;
pub(crate) use warden::connect_options;
pub use warden::{
    PgUsers, SessionUser, USER_KEY as WARDEN_USER_KEY, UserLookup, WardenUser,
    authenticatable_salt, connect_options_from_env, current_user_id,
};

/// `config/initializers/session_store.rb`: the cookie store's key.
pub const SESSION_COOKIE: &str = "_cvcraft_session";
/// `expire_after: 30.days`: the cookie's `expires` and the envelope's `exp`, from each write.
pub const EXPIRE_AFTER: Duration = Duration::from_secs(30 * 86_400);
/// Devise's `remember_#{scope}_token` for the `user` scope.
pub const REMEMBER_COOKIE: &str = "remember_user_token";
/// Devise's default `remember_for` (2 weeks; config/initializers/devise.rb leaves it).
pub const REMEMBER_FOR: Duration = Duration::from_secs(14 * 86_400);

/// railties-8.1.4/lib/rails/application.rb `key_generator`: `iterations: 1000`.
const ITERATIONS: u32 = 1000;
/// actionpack-8.1.4/lib/action_dispatch/railtie.rb.
const AUTHENTICATED_ENCRYPTED_COOKIE_SALT: &str = "authenticated encrypted cookie";
const ENCRYPTED_COOKIE_SALT: &str = "encrypted cookie";
const ENCRYPTED_SIGNED_COOKIE_SALT: &str = "signed encrypted cookie";
const SIGNED_COOKIE_SALT: &str = "signed cookie";

/// The cookie keys Rails derives from `SECRET_KEY_BASE`. Derive once at start.
#[derive(Clone)]
pub struct Keys {
    /// `aes-256-gcm`, the current format: 32 bytes from "authenticated encrypted cookie".
    gcm: [u8; 32],
    /// The legacy `aes-256-cbc` fallback: 32 bytes from "encrypted cookie" ...
    cbc: [u8; 32],
    /// ... signed with 64 bytes from "signed encrypted cookie".
    cbc_sign: [u8; 64],
    /// `cookies.signed`: 64 bytes from "signed cookie".
    signed: [u8; 64],
}

/// A cookie Rails would accept, and what it holds.
#[derive(Debug, Clone, PartialEq)]
pub struct Read {
    pub value: Value,
    /// Read through the legacy format: Rails writes the cookie again in the current one.
    pub rotated: bool,
}

/// The HMAC digest of the app's `Rails.application.key_generator`.
///
/// `ActiveSupport::KeyGenerator` takes `KeyGenerator.hash_digest_class` when it is built, and
/// `Rails.application.key_generator` is built once per secret. The `active_support` railtie sets
/// the class to SHA256 in `after_initialize`, but config/initializers/active_record_encryption.rb
/// builds the generator earlier whenever credentials hold no `active_record_encryption` keys, so
/// it keeps SHA1. Moving those keys into credentials would switch every cookie key to SHA256 and
/// sign everyone out. `rust/fixtures/rails.json` records which one Rails used
/// (`key_generator_digest`), and the tests fail when it changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyDigest {
    Sha1,
    Sha256,
}

impl KeyDigest {
    /// What this app's Rails uses: SHA1 (see above). `RAILS_KEY_GENERATOR_DIGEST=sha256`
    /// overrides it, for a production whose credentials hold the Active Record encryption keys.
    pub const APP: Self = Self::Sha1;

    pub fn from_env() -> Result<Self, String> {
        match std::env::var("RAILS_KEY_GENERATOR_DIGEST").as_deref() {
            Err(_) | Ok("") => Ok(Self::APP),
            Ok("sha1") => Ok(Self::Sha1),
            Ok("sha256") => Ok(Self::Sha256),
            Ok(other) => Err(format!(
                "RAILS_KEY_GENERATOR_DIGEST must be sha1 or sha256, not {other}"
            )),
        }
    }
}

/// `ActiveSupport::KeyGenerator#generate_key`: PBKDF2-HMAC of the secret with the salt, 1000
/// iterations, `N` bytes.
pub fn generate_key<const N: usize>(
    digest: KeyDigest,
    secret_key_base: &str,
    salt: &str,
) -> [u8; N] {
    let mut key = [0u8; N];
    let (secret, salt) = (secret_key_base.as_bytes(), salt.as_bytes());
    match digest {
        KeyDigest::Sha1 => pbkdf2::pbkdf2_hmac::<sha1::Sha1>(secret, salt, ITERATIONS, &mut key),
        KeyDigest::Sha256 => {
            pbkdf2::pbkdf2_hmac::<sha2::Sha256>(secret, salt, ITERATIONS, &mut key);
        }
    }
    key
}

impl Keys {
    /// The keys this app's Rails derives from `secret_key_base` (`KeyDigest::APP`).
    pub fn derive(secret_key_base: &str) -> Self {
        Self::derive_with(KeyDigest::APP, secret_key_base)
    }

    pub fn derive_with(digest: KeyDigest, secret_key_base: &str) -> Self {
        Self {
            gcm: generate_key(digest, secret_key_base, AUTHENTICATED_ENCRYPTED_COOKIE_SALT),
            cbc: generate_key(digest, secret_key_base, ENCRYPTED_COOKIE_SALT),
            cbc_sign: generate_key(digest, secret_key_base, ENCRYPTED_SIGNED_COOKIE_SALT),
            signed: generate_key(digest, secret_key_base, SIGNED_COOKIE_SALT),
        }
    }

    /// From `SECRET_KEY_BASE`, which Rails reads before its credentials: the front door and Rails
    /// must see the same value (`rust/README.md`, Session). `RAILS_KEY_GENERATOR_DIGEST` as in
    /// `KeyDigest::from_env`.
    pub fn from_env() -> Result<Self, String> {
        let digest = KeyDigest::from_env()?;
        match std::env::var("SECRET_KEY_BASE") {
            Ok(secret) if !secret.is_empty() => Ok(Self::derive_with(digest, &secret)),
            _ => Err("SECRET_KEY_BASE is not set".into()),
        }
    }

    /// `cookies.encrypted[name]` from the cookie's raw (unescaped) value. As
    /// `AbstractCookieJar#[]`: first with purpose `cookie.<name>`, then with none, so a message
    /// without metadata is accepted too; expired, tampered or other-purpose cookies are not.
    pub fn read_encrypted(&self, name: &str, raw: &str, now: SystemTime) -> Option<Read> {
        let purpose = format!("cookie.{name}");
        [Some(purpose.as_str()), None]
            .into_iter()
            .find_map(|purpose| self.decrypt_and_verify(raw, purpose, now))
    }

    /// `MessageEncryptor#decrypt_and_verify` with the legacy CBC rotation behind it, then the JSON
    /// serializer.
    fn decrypt_and_verify(
        &self,
        raw: &str,
        purpose: Option<&str>,
        now: SystemTime,
    ) -> Option<Read> {
        let (data, rotated) = match message::gcm_decrypt(&self.gcm, raw) {
            Ok(plain) => (message::unwrap(&plain, purpose, now).ok()?, false),
            Err(_) => {
                let plain = message::cbc_decrypt(&self.cbc, &self.cbc_sign, raw).ok()?;
                (message::unwrap(&plain, purpose, now).ok()?, true)
            }
        };
        let value = message::load_json(&data)?;
        (!value.is_null()).then_some(Read { value, rotated })
    }

    /// `cookies.encrypted[name] = { value:, expires: }`: the raw cookie value, before escaping.
    pub fn write_encrypted(
        &self,
        name: &str,
        value: &Value,
        expires: Option<SystemTime>,
    ) -> String {
        let data = message::as_json_encode(value);
        let wrapped = message::wrap(data.as_bytes(), Some(&format!("cookie.{name}")), expires);
        message::gcm_encrypt(&self.gcm, &wrapped)
    }

    /// `cookies.signed[name]` from the cookie's raw value, as `read_encrypted`.
    pub fn read_signed(&self, name: &str, raw: &str, now: SystemTime) -> Option<Read> {
        let purpose = format!("cookie.{name}");
        [Some(purpose.as_str()), None]
            .into_iter()
            .find_map(|purpose| {
                let plain = message::verify(&self.signed, raw).ok()?;
                let data = message::unwrap(&plain, purpose, now).ok()?;
                let value = message::load_json(&data)?;
                (!value.is_null()).then_some(Read {
                    value,
                    rotated: false,
                })
            })
    }

    /// `cookies.signed[name] = { value:, expires: }`: the raw cookie value, before escaping.
    pub fn write_signed(&self, name: &str, value: &Value, expires: Option<SystemTime>) -> String {
        let data = message::as_json_encode(value);
        let wrapped = message::wrap(data.as_bytes(), Some(&format!("cookie.{name}")), expires);
        message::sign(&self.signed, &wrapped)
    }

    /// The session the cookie store loads from the request: `None` without a valid
    /// `_cvcraft_session` (Rails then starts an empty one). A payload that is not a JSON object
    /// is refused here; Rails would raise on it.
    pub fn read_session(&self, headers: &HeaderMap, now: SystemTime) -> Option<Session> {
        let raw = request_cookie(headers, SESSION_COOKIE)?;
        let Read { value, rotated } = self.read_encrypted(SESSION_COOKIE, &raw, now)?;
        match value {
            Value::Object(data) => Some(Session { data, rotated }),
            _ => None,
        }
    }

    /// The `Set-Cookie` Rails sends for this session in production, written at `now`:
    /// `_cvcraft_session=…; path=/; expires=…; secure; httponly; samesite=lax`, expiring
    /// `EXPIRE_AFTER` later. The session should hold a `session_id` (`new_session_id`), as every
    /// session the cookie store writes does.
    pub fn session_set_cookie(&self, session: &Map<String, Value>, now: SystemTime) -> String {
        let expires = now + EXPIRE_AFTER;
        let raw = self.write_encrypted(
            SESSION_COOKIE,
            &Value::Object(session.clone()),
            Some(expires),
        );
        set_cookie(SESSION_COOKIE, &raw, expires, true)
    }

    /// Devise's remember-me cookie for a user, as `Devise::Controllers::Rememberable#remember_me`
    /// writes it at `now`, `Set-Cookie` included. `remember_value` is Devise's `rememberable_value`
    /// (the user's `authenticatable_salt`: users has no `remember_token` column).
    pub fn remember_set_cookie(
        &self,
        user_id: i64,
        remember_value: &str,
        now: SystemTime,
    ) -> String {
        let generated_at = now
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64());
        let value = serde_json::json!([[user_id], remember_value, ruby_float(generated_at)]);
        let expires = now + REMEMBER_FOR;
        let raw = self.write_signed(REMEMBER_COOKIE, &value, Some(expires));
        // httponly from Devise; secure added by ActionDispatch::SSL (`force_ssl`).
        set_cookie(REMEMBER_COOKIE, &raw, expires, false)
    }
}

/// The session as the cookie store loaded it.
#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    pub data: Map<String, Value>,
    /// Read through the legacy format: Rails would write it again.
    pub rotated: bool,
}

/// Devise's remember-me cookie value, `[[id], remember_value, generated_at]`
/// (`serialize_into_cookie`). Checking it against the user (`remember_me?`) is Phase 7's.
#[derive(Debug, Clone, PartialEq)]
pub struct RememberToken {
    pub id: i64,
    pub remember_value: String,
    pub generated_at: String,
}

impl RememberToken {
    pub fn from_value(value: &Value) -> Option<Self> {
        let [key, remember_value, generated_at] = value.as_array()?.as_slice() else {
            return None;
        };
        let [id] = key.as_array()?.as_slice() else {
            return None;
        };
        Some(Self {
            id: id.as_i64()?,
            remember_value: remember_value.as_str()?.into(),
            generated_at: generated_at.as_str()?.into(),
        })
    }
}

/// Rack's `parse_cookies_header` for one cookie: pairs split on `;` and the spaces after it, the
/// first pair with this name wins, the value form-decoded (kept as sent when that fails). Several
/// `Cookie` headers are read as one, joined with `; `.
pub fn request_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    let joined = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect::<Vec<_>>()
        .join("; ");
    let pair = joined
        .split(';')
        .enumerate()
        .map(|(i, pair)| {
            if i == 0 {
                pair
            } else {
                pair.trim_start_matches(' ')
            }
        })
        .filter(|pair| !pair.is_empty())
        .find(|pair| pair.split_once('=').map_or(*pair, |(key, _)| key) == name)?;
    let (_, value) = pair.split_once('=')?;
    Some(
        crate::headers::form_decode(value)
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .unwrap_or_else(|| value.to_string()),
    )
}

/// A new `session_id`, as the cookie store makes one (`Rack::Session::SessionId`'s public id:
/// 16 random bytes in hex).
pub fn new_session_id() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("the system's random numbers");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `Rack::Utils.set_cookie_header` with the cookie jar's defaults (path `/`, `samesite=lax`) and
/// httponly. `secure_option` puts `secure` where Rack does (the session store sets it); without
/// it, ActionDispatch::SSL appends it at the end, as production's `force_ssl` does.
fn set_cookie(name: &str, raw: &str, expires: SystemTime, secure_option: bool) -> String {
    let value = escape(raw);
    let expires = crate::headers::http_date(expires);
    if secure_option {
        format!("{name}={value}; path=/; expires={expires}; secure; httponly; samesite=lax")
    } else {
        format!("{name}={value}; path=/; expires={expires}; httponly; samesite=lax; secure")
    }
}

/// `URI.encode_www_form_component`, which Rack uses for cookie values.
pub fn escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        match b {
            b'*' | b'-' | b'.' | b'_' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' => {
                out.push(char::from(b));
            }
            b' ' => out.push('+'),
            b => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Ruby's `Float#to_s` for a Unix time (`Time.now.utc.to_f.to_s`): the shortest digits that
/// read back, at least one decimal.
fn ruby_float(value: f64) -> String {
    let text = format!("{value}");
    if text.contains('.') {
        text
    } else {
        format!("{text}.0")
    }
}

#[cfg(test)]
mod tests {
    use std::time::UNIX_EPOCH;

    use axum::http::HeaderValue;

    use super::*;

    fn headers(cookie: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(cookie).expect("ASCII"),
        );
        headers
    }

    #[test]
    fn keys_as_ruby_derives_them() {
        let secret = "rust-fixtures-not-a-secret-0123456789abcdef";
        // OpenSSL::PKCS5.pbkdf2_hmac(secret, "signed cookie", 1000, 16, OpenSSL::Digest::SHA1.new)
        let sha1: [u8; 16] = generate_key(KeyDigest::Sha1, secret, SIGNED_COOKIE_SALT);
        let sha256: [u8; 16] = generate_key(KeyDigest::Sha256, secret, SIGNED_COOKIE_SALT);
        let hex = |b: &[u8]| b.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(hex(&sha1), "73cac62342b68f06fa487d6d391ccc9f");
        assert_eq!(hex(&sha256), "0d60a83e8916c8452f0270fc9db08b09");
    }

    #[test]
    fn cookies_as_rack_parses_them() {
        let h = headers("a=1;b=x%2By+z;  a=2; c; d=%zz; e=; c=3");
        assert_eq!(request_cookie(&h, "a").as_deref(), Some("1"));
        assert_eq!(request_cookie(&h, "b").as_deref(), Some("x+y z"));
        assert_eq!(request_cookie(&h, "c"), None, "the first `c` has no value");
        assert_eq!(request_cookie(&h, "d").as_deref(), Some("%zz"));
        assert_eq!(request_cookie(&h, "e").as_deref(), Some(""));
        assert_eq!(escape("a+b/c=d--e f"), "a%2Bb%2Fc%3Dd--e+f");
    }

    #[test]
    fn sessions_round_trip() {
        let keys = Keys::derive("a secret");
        let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let mut session = Map::new();
        session.insert("session_id".into(), Value::String(new_session_id()));
        session.insert("flash".into(), serde_json::json!({"msg": "<سيرة> & 🎉"}));
        let line = keys.session_set_cookie(&session, now);
        assert!(line.ends_with(
            "; path=/; expires=Sun, 14 Feb 2027 08:00:00 GMT; secure; httponly; samesite=lax"
        ));
        let cookie = line.split(';').next().expect("a pair");
        let read = keys.read_session(&headers(cookie), now).expect("readable");
        assert_eq!(read.data, session);
        assert!(!read.rotated);
        assert_eq!(
            keys.read_session(&headers(cookie), now + EXPIRE_AFTER),
            None
        );
        assert_eq!(
            Keys::derive("another").read_session(&headers(cookie), now),
            None
        );
    }

    #[test]
    fn the_purpose_is_the_cookie_name() {
        let keys = Keys::derive("a secret");
        let now = UNIX_EPOCH;
        let raw = keys.write_encrypted("other", &serde_json::json!({"a": 1}), None);
        assert_eq!(
            keys.read_encrypted("other", &raw, now).map(|r| r.value),
            Some(serde_json::json!({"a": 1}))
        );
        assert_eq!(keys.read_encrypted(SESSION_COOKIE, &raw, now), None);
        let signed = keys.write_signed("x", &serde_json::json!([1]), None);
        assert!(keys.read_signed("x", &signed, now).is_some());
        assert_eq!(keys.read_signed("y", &signed, now), None);
    }

    #[test]
    fn remember_tokens() {
        let keys = Keys::derive("a secret");
        let now = UNIX_EPOCH + Duration::from_millis(1_800_000_000_250);
        let line = keys.remember_set_cookie(7, "$2a$04$abc", now);
        assert!(line.starts_with("remember_user_token="));
        assert!(line.ends_with(
            "; path=/; expires=Fri, 29 Jan 2027 08:00:00 GMT; httponly; samesite=lax; secure"
        ));
        let raw = request_cookie(
            &headers(line.split(';').next().expect("pair")),
            REMEMBER_COOKIE,
        )
        .expect("cookie");
        let read = keys.read_signed(REMEMBER_COOKIE, &raw, now).expect("valid");
        assert_eq!(
            RememberToken::from_value(&read.value),
            Some(RememberToken {
                id: 7,
                remember_value: "$2a$04$abc".into(),
                generated_at: "1800000000.25".into()
            })
        );
        assert_eq!(ruby_float(1_800_000_000.0), "1800000000.0");
    }
}
