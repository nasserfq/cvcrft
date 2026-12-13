//! ActiveSupport's message formats, as the cookie jars use them (activesupport-8.1.4):
//! `MessageEncryptor` (lib/active_support/message_encryptor.rb), `MessageVerifier`
//! (message_verifier.rb), the metadata envelope (messages/metadata.rb), Base64 as `Codec` does it
//! (messages/codec.rb) and the `:json` cookie serializer (messages/serializer_with_fallback.rb).
//!
//! The cookie jars build both with `ActiveSupport::MessageEncryptor::NullSerializer`, which is not
//! one of `Metadata::ENVELOPE_SERIALIZERS`, so even with `use_message_serializer_for_metadata`
//! on, the envelope is the legacy one: the payload is Base64'd into `message` and the envelope is
//! JSON, `{"_rails":{"message":"…","exp":"…"|null,"pur":"cookie.<name>"|null}}`.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aes_gcm::Aes256Gcm;
use aes_gcm::aead::{Aead, KeyInit};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use cbc::cipher::block_padding::Pkcs7;
use cbc::cipher::{BlockModeDecrypt, KeyIvInit};
use hmac::{Hmac, Mac};
use serde_json::{Map, Value};
use sha1::Sha1;

use crate::headers;

/// Why a message was refused, as the `throw`s in ActiveSupport tell them apart: a format failure
/// (`:invalid_message_format`, `:invalid_message_serialization`) lets a rotation try, a content
/// failure (`:invalid_message_content`: expired, wrong purpose, missing metadata) does not.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Refused {
    Format,
    Content,
}

const SEPARATOR: &str = "--";
/// `MessageEncryptor::AUTH_TAG_LENGTH`.
const AUTH_TAG_LENGTH: usize = 16;
const GCM_IV_LENGTH: usize = 12;
const CBC_IV_LENGTH: usize = 16;
/// `Metadata#dual_serialized_metadata_envelope_json?`.
const LEGACY_ENVELOPE: &[u8] = br#"{"_rails":{"message":"#;

// Base64

/// `Base64.strict_encode64`.
pub(super) fn strict_encode(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

/// `Base64.strict_decode64`: padded, canonical, no whitespace.
pub(super) fn strict_decode(text: &str) -> Option<Vec<u8>> {
    STANDARD.decode(text).ok()
}

/// `Base64.urlsafe_encode64(bytes, padding: false)`.
pub(super) fn urlsafe_encode(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// `Base64.urlsafe_decode64`: pads to a multiple of 4 when there is no `=` at the end, maps `-_`
/// to `+/` (so the standard alphabet passes too), then decodes strictly.
pub(super) fn urlsafe_decode(text: &str) -> Option<Vec<u8>> {
    let mut text = text.replace('-', "+").replace('_', "/");
    if !text.ends_with('=') && !text.len().is_multiple_of(4) {
        let padded = (text.len() + 3) & !3;
        text.extend(std::iter::repeat_n('=', padded - text.len()));
    }
    strict_decode(&text)
}

// Encryption

/// `MessageEncryptor#encrypt` with `aes-256-gcm`: `data--iv--auth_tag`, each strict Base64, an
/// empty `auth_data`, a random 12-byte IV.
pub(super) fn gcm_encrypt(key: &[u8; 32], plain: &[u8]) -> String {
    let cipher = Aes256Gcm::new_from_slice(key).expect("a 32-byte key");
    let mut iv = [0u8; GCM_IV_LENGTH];
    getrandom::fill(&mut iv).expect("the system's random numbers");
    let mut sealed = cipher
        .encrypt(&iv.into(), plain)
        .expect("AES-GCM encrypts any cookie-sized message");
    let tag = sealed.split_off(sealed.len() - AUTH_TAG_LENGTH);
    [
        strict_encode(&sealed),
        strict_encode(&iv),
        strict_encode(&tag),
    ]
    .join(SEPARATOR)
}

/// `MessageEncryptor#decrypt` with `aes-256-gcm`: the tag and IV are cut from the end at their
/// Base64 lengths (24 and 16), each after a `--`; what is left is the data.
pub(super) fn gcm_decrypt(key: &[u8; 32], message: &str) -> Result<Vec<u8>, Refused> {
    let [data, iv, tag] = split_from_end(message, &[24, 16])?;
    let (data, iv, tag) = (
        strict_decode(data).ok_or(Refused::Format)?,
        strict_decode(iv).ok_or(Refused::Format)?,
        strict_decode(tag).ok_or(Refused::Format)?,
    );
    if tag.len() != AUTH_TAG_LENGTH || iv.len() != GCM_IV_LENGTH {
        return Err(Refused::Format);
    }
    let iv: [u8; GCM_IV_LENGTH] = iv.try_into().map_err(|_| Refused::Format)?;
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| Refused::Format)?;
    let sealed = [data, tag].concat();
    cipher
        .decrypt(&iv.into(), sealed.as_slice())
        .map_err(|_| Refused::Format)
}

/// `MessageEncryptor#decrypt` with `aes-128-gcm` (`ActiveSupport::EncryptedFile`, the credentials),
/// as `gcm_decrypt`.
pub(super) fn gcm128_decrypt(key: &[u8; 16], message: &str) -> Result<Vec<u8>, Refused> {
    let [data, iv, tag] = split_from_end(message, &[24, 16])?;
    let (data, iv, tag) = (
        strict_decode(data).ok_or(Refused::Format)?,
        strict_decode(iv).ok_or(Refused::Format)?,
        strict_decode(tag).ok_or(Refused::Format)?,
    );
    if tag.len() != AUTH_TAG_LENGTH || iv.len() != GCM_IV_LENGTH {
        return Err(Refused::Format);
    }
    let iv: [u8; GCM_IV_LENGTH] = iv.try_into().map_err(|_| Refused::Format)?;
    let cipher = aes_gcm::Aes128Gcm::new_from_slice(key).map_err(|_| Refused::Format)?;
    let sealed = [data, tag].concat();
    cipher
        .decrypt(&iv.into(), sealed.as_slice())
        .map_err(|_| Refused::Format)
}

/// The legacy cookie format Rails still reads when `use_authenticated_cookie_encryption` is on
/// (`EncryptedKeyRotatingCookieJar#upgrade_legacy_hmac_aes_cbc_cookies?`): `aes-256-cbc` inside a
/// `MessageVerifier` with HMAC-SHA1, `base64("data--iv")--hexdigest`.
pub(super) fn cbc_decrypt(
    key: &[u8; 32],
    sign_key: &[u8; 64],
    message: &str,
) -> Result<Vec<u8>, Refused> {
    let inner = verify(sign_key, message)?;
    let inner = std::str::from_utf8(&inner).map_err(|_| Refused::Format)?;
    let [data, iv] = split_from_end(inner, &[24])?;
    let data = strict_decode(data).ok_or(Refused::Format)?;
    let iv = strict_decode(iv).ok_or(Refused::Format)?;
    if iv.len() != CBC_IV_LENGTH {
        return Err(Refused::Format);
    }
    cbc::Decryptor::<aes::Aes256>::new_from_slices(key, &iv)
        .map_err(|_| Refused::Format)?
        .decrypt_padded_vec::<Pkcs7>(&data)
        .map_err(|_| Refused::Format)
}

/// `MessageEncryptor#extract_parts`: N parts of fixed Base64 lengths cut from the end, each after a
/// `--`, then the rest. Returned first to last.
fn split_from_end<'a, const N: usize>(
    message: &'a str,
    lengths: &[usize],
) -> Result<[&'a str; N], Refused> {
    if !message.is_ascii() || lengths.len() + 1 != N {
        return Err(Refused::Format);
    }
    let mut parts = [""; N];
    let mut end = message.len();
    for (slot, &length) in parts.iter_mut().rev().zip(lengths) {
        let start = end.checked_sub(length).ok_or(Refused::Format)?;
        let separator = start.checked_sub(SEPARATOR.len()).ok_or(Refused::Format)?;
        if &message[separator..start] != SEPARATOR {
            return Err(Refused::Format);
        }
        *slot = &message[start..end];
        end = separator;
    }
    parts[0] = &message[..end];
    Ok(parts)
}

// Signing

/// `MessageVerifier#generate` with SHA1 and no metadata of its own: `base64(data)--hexdigest`.
pub(super) fn sign(key: &[u8; 64], data: &[u8]) -> String {
    let encoded = strict_encode(data);
    let digest = hex(&hmac_sha1(key, encoded.as_bytes()));
    format!("{encoded}{SEPARATOR}{digest}")
}

/// `MessageVerifier#read_message` before the metadata: the 40 hex digits after the last `--` must
/// be the HMAC-SHA1 of what precedes it, which is then Base64 (strict, else URL-safe).
pub(super) fn verify(key: &[u8; 64], signed: &str) -> Result<Vec<u8>, Refused> {
    const HEX_LENGTH: usize = 40;
    if !signed.is_ascii() {
        return Err(Refused::Format);
    }
    let index = signed
        .len()
        .checked_sub(HEX_LENGTH + SEPARATOR.len())
        .ok_or(Refused::Format)?;
    if &signed[index..index + SEPARATOR.len()] != SEPARATOR {
        return Err(Refused::Format);
    }
    let (encoded, digest) = (&signed[..index], &signed[index + SEPARATOR.len()..]);
    // `data.present?`: not empty, not only whitespace.
    if encoded.bytes().all(|b| b.is_ascii_whitespace()) {
        return Err(Refused::Format);
    }
    let expected = hex(&hmac_sha1(key, encoded.as_bytes()));
    if !bool::from(subtle::ConstantTimeEq::ct_eq(
        expected.as_bytes(),
        digest.as_bytes(),
    )) {
        return Err(Refused::Format);
    }
    strict_decode(encoded)
        .or_else(|| urlsafe_decode(encoded))
        .ok_or(Refused::Format)
}

fn hmac_sha1(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = <Hmac<Sha1> as KeyInit>::new_from_slice(key).expect("HMAC takes any key");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// The metadata envelope

/// `Metadata#wrap_in_metadata_legacy_envelope`, as JSON: the data Base64'd into `message`, then
/// `exp` (`Time#iso8601(3)`) and `pur`, both `null` when absent.
pub(super) fn wrap(data: &[u8], purpose: Option<&str>, expires: Option<SystemTime>) -> Vec<u8> {
    let mut envelope = Map::new();
    envelope.insert("message".into(), Value::String(strict_encode(data)));
    envelope.insert(
        "exp".into(),
        expires.map_or(Value::Null, |at| Value::String(iso8601_ms(at))),
    );
    envelope.insert(
        "pur".into(),
        purpose.map_or(Value::Null, |p| Value::String(p.into())),
    );
    let mut outer = Map::new();
    outer.insert("_rails".into(), Value::Object(envelope));
    as_json_encode(&Value::Object(outer)).into_bytes()
}

/// `Metadata#deserialize_with_metadata` with the null serializer. A legacy envelope must be
/// unexpired (`exp` absent, or after `now`) and carry the expected purpose (`pur.to_s` equal to
/// `purpose.to_s`); anything else is the data itself, accepted only when no purpose is expected.
pub(super) fn unwrap(
    plain: &[u8],
    purpose: Option<&str>,
    now: SystemTime,
) -> Result<Vec<u8>, Refused> {
    if !plain.starts_with(LEGACY_ENVELOPE) {
        return match purpose {
            None => Ok(plain.to_vec()),
            Some(_) => Err(Refused::Content),
        };
    }
    let envelope: Value = serde_json::from_slice(plain).map_err(|_| Refused::Format)?;
    let hash = envelope.get("_rails").ok_or(Refused::Format)?;
    match hash.get("exp") {
        None | Some(Value::Null | Value::Bool(false)) => {}
        Some(Value::String(at)) => {
            let at = parse_iso8601(at).ok_or(Refused::Content)?;
            if now >= at {
                return Err(Refused::Content);
            }
        }
        Some(_) => return Err(Refused::Content),
    }
    let pur = match hash.get("pur") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(p)) => p.clone(),
        Some(other) => other.to_string(),
    };
    if pur != purpose.unwrap_or("") {
        return Err(Refused::Content);
    }
    match hash.get("message") {
        Some(Value::String(message)) => strict_decode(message).ok_or(Refused::Format),
        _ => Err(Refused::Format),
    }
}

// JSON

/// `ActiveSupport::JSON.encode`: compact JSON with `<`, `>`, `&`, U+2028 and U+2029 escaped
/// (`escape_html_entities_in_json` is on by default). Those characters only occur inside strings
/// in serde_json's output, so replacing them everywhere is exact.
pub fn as_json_encode(value: &Value) -> String {
    let json = serde_json::to_string(value).expect("a serde_json::Value always serializes");
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        match c {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c => out.push(c),
        }
    }
    out
}

/// `SerializerWithFallback[:json].load`, as the cookie jars call it: Marshal (`\x04\x08`) is
/// refused, MessagePack (`\xCC\x80`, never written by this app) is not read, anything else is
/// parsed as JSON. `None` where the jar's `rescue StandardError` returns `nil`.
pub(super) fn load_json(dumped: &[u8]) -> Option<Value> {
    if dumped.starts_with(b"\x04\x08") || dumped.starts_with(b"\xCC\x80") {
        return None;
    }
    serde_json::from_slice(dumped).ok()
}

// Time

/// `Time#utc.iso8601(3)`: `2027-01-11T17:24:25.823Z`, milliseconds truncated.
pub(super) fn iso8601_ms(time: SystemTime) -> String {
    let secs = headers::unix_seconds(time);
    let millis = time
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_millis());
    let (year, month, day) = headers::civil_from_days(secs.div_euclid(86_400));
    let of_day = secs.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60
    )
}

/// `Time.iso8601` for the forms Rails writes: `YYYY-MM-DDTHH:MM:SS`, optional fraction, then `Z`
/// or `±HH:MM`.
pub(super) fn parse_iso8601(text: &str) -> Option<SystemTime> {
    let b = text.as_bytes();
    let num = |range: std::ops::Range<usize>| -> Option<i64> {
        let digits = b.get(range)?;
        if !digits.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(digits).ok()?.parse().ok()
    };
    if b.get(4) != Some(&b'-') || b.get(7) != Some(&b'-') || b.get(10) != Some(&b'T') {
        return None;
    }
    if b.get(13) != Some(&b':') || b.get(16) != Some(&b':') {
        return None;
    }
    let (year, month, day) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hour, minute, second) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 {
        return None;
    }
    if second > 60 {
        return None;
    }
    let mut i = 19;
    let mut nanos: u32 = 0;
    if b.get(i) == Some(&b'.') {
        let start = i + 1;
        i = start;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == start {
            return None;
        }
        let fraction = &text[start..i.min(start + 9)];
        nanos = format!("{fraction:0<9}").parse().ok()?;
    }
    let offset = match &text[i..] {
        "Z" => 0,
        zone if zone.len() == 6 && (zone.starts_with('+') || zone.starts_with('-')) => {
            let z = zone.as_bytes();
            if z[3] != b':' {
                return None;
            }
            let hours = num(i + 1..i + 3)?;
            let minutes = num(i + 4..i + 6)?;
            let sign = if z[0] == b'-' { -1 } else { 1 };
            sign * (hours * 3600 + minutes * 60)
        }
        _ => return None,
    };
    let secs =
        headers::days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second
            - offset;
    let secs = u64::try_from(secs).ok()?;
    Some(UNIX_EPOCH + Duration::new(secs, nanos))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_as_ruby_decodes_it() {
        assert_eq!(strict_decode("AA=="), Some(vec![0]));
        // Strict: no missing padding, no stray bits.
        assert_eq!(strict_decode("AA"), None);
        assert_eq!(strict_decode("AB=="), None);
        // URL-safe pads when there is no `=` at the end, and takes `+/` as well.
        assert_eq!(urlsafe_decode("AA"), Some(vec![0]));
        assert_eq!(urlsafe_decode("AB"), None);
        assert_eq!(urlsafe_decode("AA="), None);
        assert_eq!(urlsafe_decode("A"), None);
        assert_eq!(urlsafe_decode("-_8"), urlsafe_decode("+/8"));
    }

    #[test]
    fn times_as_rails_writes_and_reads_them() {
        let at = UNIX_EPOCH + Duration::from_millis(1_799_689_465_823);
        assert_eq!(iso8601_ms(at), "2027-01-11T17:44:25.823Z");
        assert_eq!(parse_iso8601("2027-01-11T17:44:25.823Z"), Some(at));
        assert_eq!(
            parse_iso8601("2027-01-11T20:44:25.823+03:00"),
            Some(at),
            "an offset"
        );
        assert_eq!(
            parse_iso8601("2027-01-11T17:44:25Z"),
            Some(at - Duration::from_millis(823))
        );
        assert_eq!(parse_iso8601("2027-01-11 17:44:25Z"), None);
        assert_eq!(parse_iso8601("2027-01-11T17:44:25.Z"), None);
    }

    #[test]
    fn gcm_round_trip_and_tampering() {
        let key = [7u8; 32];
        let sealed = gcm_encrypt(&key, b"hello");
        assert_eq!(gcm_decrypt(&key, &sealed), Ok(b"hello".to_vec()));
        assert_eq!(gcm_decrypt(&[8u8; 32], &sealed), Err(Refused::Format));
        let mut bytes = sealed.into_bytes();
        bytes[0] = if bytes[0] == b'A' { b'B' } else { b'A' };
        let tampered = String::from_utf8(bytes).expect("ASCII");
        assert_eq!(gcm_decrypt(&key, &tampered), Err(Refused::Format));
        assert_eq!(gcm_decrypt(&key, "short"), Err(Refused::Format));
    }

    #[test]
    fn signatures() {
        let key = [3u8; 64];
        let signed = sign(&key, b"data");
        assert_eq!(verify(&key, &signed), Ok(b"data".to_vec()));
        assert_eq!(verify(&[4u8; 64], &signed), Err(Refused::Format));
        assert_eq!(verify(&key, &signed[1..]), Err(Refused::Format));
    }

    #[test]
    fn envelopes() {
        let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let later = now + Duration::from_secs(60);
        let wrapped = wrap(b"{}", Some("cookie.a"), Some(later));
        assert_eq!(unwrap(&wrapped, Some("cookie.a"), now), Ok(b"{}".to_vec()));
        assert_eq!(
            unwrap(&wrapped, Some("cookie.b"), now),
            Err(Refused::Content)
        );
        assert_eq!(unwrap(&wrapped, None, now), Err(Refused::Content));
        assert_eq!(
            unwrap(&wrapped, Some("cookie.a"), later),
            Err(Refused::Content),
            "expired at exp itself"
        );
        let bare = wrap(b"{}", None, None);
        assert_eq!(
            String::from_utf8(bare.clone()).expect("JSON"),
            r#"{"_rails":{"message":"e30=","exp":null,"pur":null}}"#
        );
        assert_eq!(unwrap(&bare, None, now), Ok(b"{}".to_vec()));
        assert_eq!(unwrap(b"{}", None, now), Ok(b"{}".to_vec()));
        assert_eq!(unwrap(b"{}", Some("cookie.a"), now), Err(Refused::Content));
    }

    #[test]
    fn json_as_active_support_encodes_it() {
        let value = serde_json::json!({"a": "<b> & \u{2028}", "z": 1, "m": [null, true]});
        assert_eq!(
            as_json_encode(&value),
            r#"{"a":"\u003cb\u003e \u0026 \u2028","z":1,"m":[null,true]}"#
        );
        assert_eq!(load_json(b"\x04\x08{}"), None);
        assert_eq!(load_json(b"[1]"), Some(serde_json::json!([1])));
    }
}
