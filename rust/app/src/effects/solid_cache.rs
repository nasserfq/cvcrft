//! `Rails.cache.increment(name, 1, expires_in:)` on this app's production cache: Solid Cache 1.0.10
//! (`SolidCache::Store::Api#adjust`, `SolidCache::Entry.lock_and_write`) with ActiveSupport 8.1's
//! cache format 7.1 (`ActiveSupport::Cache::Coder`, Marshal for the value), `namespace:
//! production`, no encryption. `rate_limit` counts with it.
//!
//! An entry is one row of `solid_cache_entries`: `key` (the namespaced key, bytes), `key_hash` (the
//! first 8 bytes of its SHA-256, big-endian, signed), `value` (the coder's payload), `byte_size`
//! (key + value + 140) and `created_at` (`CURRENT_TIMESTAMP` on insert). An increment locks the row
//! (`SELECT ... FOR UPDATE`), adds to a live entry keeping its expiry or starts a new one at the
//! amount expiring `expires_in` later, and upserts it, in one transaction.
//!
//! Not reproduced: Solid Cache's expiry, which a Rails process starts on about 2% of its writes
//! (`track_writes`) to trim the table to `max_size` and `max_age`. It runs on Rails' own writes
//! still; it deletes no live rate-limit entry sooner or later because of it.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use sqlx::{Postgres, Transaction};

/// `ActiveSupport::Cache::Coder::SIGNATURE`.
const SIGNATURE: [u8; 2] = [0x00, 0x11];
/// `OBJECT_DUMP_TYPE`: the value is Marshal.
const OBJECT_DUMP_TYPE: u8 = 0x01;
/// The coder's header: signature, type, `expires_at` (f64 LE), version length (i32 LE).
const HEADER: usize = 2 + 1 + 8 + 4;
/// `ESTIMATED_ROW_OVERHEAD` (no encryption).
const ROW_OVERHEAD: usize = 140;
/// `DEFAULT_MAX_KEY_BYTESIZE`: longer keys are truncated and hashed (not reproduced).
pub const MAX_KEY_BYTES: usize = 1024;

/// `normalize_key`: the cache's namespace, then the name. `None` when Solid Cache would truncate
/// it.
pub fn namespaced(namespace: &str, name: &str) -> Option<String> {
    let key = format!("{namespace}:{name}");
    (key.len() <= MAX_KEY_BYTES).then_some(key)
}

/// `SolidCache::Entry.key_hash_for`.
pub fn key_hash(key: &str) -> i64 {
    let digest = Sha256::digest(key.as_bytes());
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest[..8]);
    i64::from_be_bytes(first)
}

/// An integer entry as the 7.1 coder dumps it: no version, not compressed (far below the 1 KB
/// threshold), the value in Marshal.
pub fn dump(value: i64, expires_at: f64) -> Option<Vec<u8>> {
    let mut out = SIGNATURE.to_vec();
    out.push(OBJECT_DUMP_TYPE);
    out.extend_from_slice(&expires_at.to_le_bytes());
    out.extend_from_slice(&(-1i32).to_le_bytes());
    out.extend_from_slice(&marshal_fixnum(value)?);
    Some(out)
}

/// What an existing row holds, as far as `adjusted_entry` reads it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Stored {
    /// No row, or a row for another key with the same hash.
    Missing,
    /// An integer entry and its `expires_at` (`None`: never expires).
    Count { value: i64, expires_at: Option<f64> },
    /// Anything else (a version, compression, another type, a legacy payload): Rust leaves the
    /// request to Rails.
    Unknown,
}

/// `Coder#load` and `entry.value.to_i`, for what Rust can read exactly.
pub fn load(payload: &[u8]) -> Stored {
    if payload.len() < HEADER || payload[..2] != SIGNATURE {
        return Stored::Unknown;
    }
    let kind = payload[2];
    let expires_at = f64::from_le_bytes(payload[3..11].try_into().expect("8 bytes"));
    let version_length = i32::from_le_bytes(payload[11..15].try_into().expect("4 bytes"));
    if kind != OBJECT_DUMP_TYPE || version_length != -1 {
        return Stored::Unknown;
    }
    match load_marshal_fixnum(&payload[HEADER..]) {
        Some(value) => Stored::Count {
            value,
            expires_at: (expires_at >= 0.0).then_some(expires_at),
        },
        None => Stored::Unknown,
    }
}

/// `adjusted_entry(value, amount, expires_in:)` at `now`: the new count and its `expires_at`.
/// `None` for an entry Rust cannot read.
pub fn adjusted(
    stored: Stored,
    amount: i64,
    expires_in: Duration,
    now: SystemTime,
) -> Option<(i64, f64)> {
    let now = now.duration_since(UNIX_EPOCH).ok()?.as_secs_f64();
    match stored {
        Stored::Count {
            value,
            expires_at: Some(at),
        } if at > now => Some((value.checked_add(amount)?, at)),
        // A live entry that never expires: rate limits never write one, so Rails answers.
        Stored::Count {
            expires_at: None, ..
        } => None,
        Stored::Missing | Stored::Count { .. } => Some((amount, now + expires_in.as_secs_f64())),
        Stored::Unknown => None,
    }
}

/// One increment inside `tx`, as `SolidCache::Entry.lock_and_write` runs it: `Some(count)`, or
/// `None` when the row holds what Rust cannot read (nothing is written; roll back).
pub async fn increment(
    tx: &mut Transaction<'_, Postgres>,
    key: &str,
    expires_in: Duration,
    now: SystemTime,
) -> Result<Option<i64>, sqlx::Error> {
    let hash = key_hash(key);
    let row: Option<(Vec<u8>, Vec<u8>)> = sqlx::query_as(
        "SELECT \"solid_cache_entries\".\"key\", \"solid_cache_entries\".\"value\" \
         FROM \"solid_cache_entries\" WHERE \"solid_cache_entries\".\"key_hash\" = $1 \
         LIMIT $2 FOR UPDATE",
    )
    .bind(hash)
    .bind(1i64)
    .fetch_optional(&mut **tx)
    .await?;
    let stored = match &row {
        Some((stored_key, value)) if stored_key.as_slice() == key.as_bytes() => load(value),
        _ => Stored::Missing,
    };
    let Some((count, expires_at)) = adjusted(stored, 1, expires_in, now) else {
        return Ok(None);
    };
    let Some(value) = dump(count, expires_at) else {
        return Ok(None);
    };
    let byte_size = i32::try_from(key.len() + value.len() + ROW_OVERHEAD).unwrap_or(i32::MAX);
    sqlx::query(
        "INSERT INTO \"solid_cache_entries\" (\"key\",\"value\",\"key_hash\",\"byte_size\",\"created_at\") \
         VALUES ($1, $2, $3, $4, CURRENT_TIMESTAMP) ON CONFLICT (\"key_hash\") DO UPDATE SET \
         \"key\"=excluded.\"key\",\"value\"=excluded.\"value\",\"byte_size\"=excluded.\"byte_size\" \
         RETURNING \"id\"",
    )
    .bind(key.as_bytes())
    .bind(value)
    .bind(hash)
    .bind(byte_size)
    .execute(&mut **tx)
    .await?;
    Ok(Some(count))
}

/// `Marshal.dump(Integer)` for a Fixnum (`0..2**30`): `\x04\x08i` and Marshal's compact integer.
fn marshal_fixnum(value: i64) -> Option<Vec<u8>> {
    if !(0..1 << 30).contains(&value) {
        return None;
    }
    let mut out = vec![0x04, 0x08, b'i'];
    match value {
        0 => out.push(0),
        1..=122 => out.push(u8::try_from(value + 5).ok()?),
        _ => {
            let bytes = value.to_le_bytes();
            let len = bytes.iter().rposition(|&b| b != 0).map_or(1, |i| i + 1);
            out.push(u8::try_from(len).ok()?);
            out.extend_from_slice(&bytes[..len]);
        }
    }
    Some(out)
}

/// `Marshal.load` of what `marshal_fixnum` writes; `None` for anything else.
fn load_marshal_fixnum(bytes: &[u8]) -> Option<i64> {
    let rest = bytes.strip_prefix(&[0x04, 0x08, b'i'])?;
    let (&first, rest) = rest.split_first()?;
    let value = match first {
        0 if rest.is_empty() => 0,
        6..=127 if rest.is_empty() => i64::from(first) - 5,
        1..=4 if rest.len() == usize::from(first) => {
            let mut le = [0u8; 8];
            le[..rest.len()].copy_from_slice(rest);
            i64::from_le_bytes(le)
        }
        _ => return None,
    };
    // Only the canonical form `marshal_fixnum` would write back.
    (marshal_fixnum(value)?.as_slice() == bytes).then_some(value)
}

/// What `Rails.cache.read(key)` finds, as far as `AiCircuit.open?` asks (`read(key).present?`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Read {
    /// No row for the key (or a row for another key with the same hash).
    Missing,
    /// A live entry whose value is an Integer (`present?`).
    Live,
    /// An entry past its `expires_at`: `Store#read` deletes it (`delete_entry`) and answers nil.
    Expired,
    /// Anything else (a version, compression, a value that is not an Integer): Rails answers.
    Unknown,
}

/// The entry's state at `now`, from the coder's header: an uncompressed Marshal payload with no
/// version, whose value is a Fixnum (`i`) or a positive Bignum (`l+`), as `Integer#to_i` writes.
pub fn read_payload(payload: &[u8], now: SystemTime) -> Read {
    if payload.len() < HEADER + 3 || payload[..2] != SIGNATURE {
        return Read::Unknown;
    }
    let expires_at = f64::from_le_bytes(payload[3..11].try_into().expect("8 bytes"));
    let version_length = i32::from_le_bytes(payload[11..15].try_into().expect("4 bytes"));
    let value = &payload[HEADER..];
    let integer =
        value.starts_with(&[0x04, 0x08, b'i']) || value.starts_with(&[0x04, 0x08, b'l', b'+']);
    if payload[2] != OBJECT_DUMP_TYPE || version_length != -1 || !integer {
        return Read::Unknown;
    }
    let Ok(now) = now.duration_since(UNIX_EPOCH) else {
        return Read::Unknown;
    };
    // `Entry#expired?`: `expires_at` set and not after now.
    if expires_at >= 0.0 && expires_at <= now.as_secs_f64() {
        Read::Expired
    } else {
        Read::Live
    }
}

/// `SolidCache::Entry.read(key)`: the row by `key_hash`, kept only when its key is this one.
pub async fn read(pool: &sqlx::PgPool, key: &str, now: SystemTime) -> Result<Read, sqlx::Error> {
    let row: Option<(Vec<u8>, Vec<u8>)> = sqlx::query_as(
        "SELECT \"solid_cache_entries\".\"key\", \"solid_cache_entries\".\"value\" \
         FROM \"solid_cache_entries\" WHERE \"solid_cache_entries\".\"key_hash\" = $1",
    )
    .bind(key_hash(key))
    .fetch_optional(pool)
    .await?;
    Ok(match row {
        Some((stored_key, value)) if stored_key.as_slice() == key.as_bytes() => {
            read_payload(&value, now)
        }
        _ => Read::Missing,
    })
}

/// `SolidCache::Entry.delete_by_key(key)`, as `Store#read` runs it on an expired entry.
pub async fn delete(pool: &sqlx::PgPool, key: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM \"solid_cache_entries\" WHERE \"solid_cache_entries\".\"key_hash\" = $1",
    )
    .bind(key_hash(key))
    .execute(pool)
    .await?;
    Ok(())
}

/// `Marshal.dump(Integer)` for any non-negative Integer: a Fixnum below `2**30`, else a positive
/// Bignum (`l+`, its length in 16-bit words, the bytes little-endian), as Ruby writes an epoch
/// time.
fn marshal_integer(value: i64) -> Option<Vec<u8>> {
    if value < 1 << 30 {
        return marshal_fixnum(value);
    }
    let bytes = value.to_le_bytes();
    let mut len = bytes.iter().rposition(|&b| b != 0).map_or(1, |i| i + 1);
    len += len % 2;
    let words = u8::try_from(len / 2 + 5).ok()?;
    let mut out = vec![0x04, 0x08, b'l', b'+', words];
    out.extend_from_slice(&bytes[..len]);
    Some(out)
}

/// `Rails.cache.write(key, value, expires_in:, unless_exist: true)` inside `tx`, as Solid Cache's
/// `write_entry` runs it (`entry_lock_and_write`): the row locked, written only when there is
/// none for the key or it has expired. `Ok(true)` when it wrote.
pub async fn write_unless_exist(
    tx: &mut Transaction<'_, Postgres>,
    key: &str,
    value: i64,
    expires_in: Duration,
    now: SystemTime,
) -> Result<bool, sqlx::Error> {
    let hash = key_hash(key);
    let row: Option<(Vec<u8>, Vec<u8>)> = sqlx::query_as(
        "SELECT \"solid_cache_entries\".\"key\", \"solid_cache_entries\".\"value\" \
         FROM \"solid_cache_entries\" WHERE \"solid_cache_entries\".\"key_hash\" = $1 \
         LIMIT $2 FOR UPDATE",
    )
    .bind(hash)
    .bind(1i64)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((stored_key, stored)) = &row
        && stored_key.as_slice() == key.as_bytes()
        && read_payload(stored, now) != Read::Expired
    {
        return Ok(false);
    }
    let expires_at = now
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
        + expires_in.as_secs_f64();
    let Some(marshal) = marshal_integer(value) else {
        return Ok(false);
    };
    let mut payload = SIGNATURE.to_vec();
    payload.push(OBJECT_DUMP_TYPE);
    payload.extend_from_slice(&expires_at.to_le_bytes());
    payload.extend_from_slice(&(-1i32).to_le_bytes());
    payload.extend_from_slice(&marshal);
    let byte_size = i32::try_from(key.len() + payload.len() + ROW_OVERHEAD).unwrap_or(i32::MAX);
    sqlx::query(
        "INSERT INTO \"solid_cache_entries\" (\"key\",\"value\",\"key_hash\",\"byte_size\",\"created_at\") \
         VALUES ($1, $2, $3, $4, CURRENT_TIMESTAMP) ON CONFLICT (\"key_hash\") DO UPDATE SET \
         \"key\"=excluded.\"key\",\"value\"=excluded.\"value\",\"byte_size\"=excluded.\"byte_size\" \
         RETURNING \"id\"",
    )
    .bind(key.as_bytes())
    .bind(payload)
    .bind(hash)
    .bind(byte_size)
    .execute(&mut **tx)
    .await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Marshal.dump(1797235435)` and `Marshal.dump(7)` in Ruby 3.3.
    #[test]
    fn dumps_integers_as_marshal_does() {
        assert_eq!(
            marshal_integer(1_797_235_435).unwrap(),
            [0x04, 0x08, b'l', b'+', 0x07, 0xeb, 0xa2, 0x1f, 0x6b]
        );
        assert_eq!(marshal_integer(7).unwrap(), [0x04, 0x08, b'i', 0x0c]);
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn marshals_integers_as_ruby_does() {
        // `Marshal.dump(n).unpack1("H*")` in Ruby 3.3.
        for (n, ruby) in [
            (1, "04086906"),
            (2, "04086907"),
            (5, "0408690a"),
            (6, "0408690b"),
            (20, "04086919"),
            (21, "0408691a"),
            (122, "0408697f"),
            (123, "040869017b"),
            (255, "04086901ff"),
            (256, "040869020001"),
            (65535, "04086902ffff"),
            (65536, "04086903000001"),
        ] {
            let dumped = marshal_fixnum(n).expect("a fixnum");
            assert_eq!(hex(&dumped), ruby, "{n}");
            assert_eq!(load_marshal_fixnum(&dumped), Some(n));
        }
        assert_eq!(marshal_fixnum(1 << 30), None);
        assert_eq!(load_marshal_fixnum(b"\x04\x08i\x01\x05"), None);
    }

    #[test]
    fn dumps_the_entry_rails_wrote() {
        // `Rails.cache.increment(k, 1, expires_in: 10.minutes)` twice, as Solid Cache stored it.
        let rails = "0011011e6c1e4c71c7da41ffffffff04086907";
        let expires_at = f64::from_le_bytes([0x1e, 0x6c, 0x1e, 0x4c, 0x71, 0xc7, 0xda, 0x41]);
        assert_eq!(hex(&dump(2, expires_at).expect("a value")), rails);
        let payload: Vec<u8> = (0..rails.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&rails[i..i + 2], 16).expect("hex"))
            .collect();
        assert_eq!(
            load(&payload),
            Stored::Count {
                value: 2,
                expires_at: Some(expires_at)
            }
        );
        assert_eq!(
            key_hash("production:rate-limit:auth:probe:c5b7a016"),
            -4105992364697390849
        );
        assert_eq!(
            "production:rate-limit:auth:probe:c5b7a016".len() + payload.len() + ROW_OVERHEAD,
            200
        );
    }

    #[test]
    fn adjusts_as_solid_cache_does() {
        let now = UNIX_EPOCH + Duration::from_secs(1_000_000);
        let ten = Duration::from_secs(600);
        assert_eq!(
            adjusted(Stored::Missing, 1, ten, now),
            Some((1, 1_000_600.0))
        );
        let live = Stored::Count {
            value: 4,
            expires_at: Some(1_000_100.5),
        };
        assert_eq!(adjusted(live, 1, ten, now), Some((5, 1_000_100.5)));
        let expired = Stored::Count {
            value: 4,
            expires_at: Some(1_000_000.0),
        };
        assert_eq!(adjusted(expired, 1, ten, now), Some((1, 1_000_600.0)));
        assert_eq!(adjusted(Stored::Unknown, 1, ten, now), None);
        let forever = Stored::Count {
            value: 4,
            expires_at: None,
        };
        assert_eq!(adjusted(forever, 1, ten, now), None);
    }

    #[test]
    fn leaves_what_it_cannot_read() {
        assert_eq!(load(b""), Stored::Unknown);
        assert_eq!(load(b"5"), Stored::Unknown);
        let mut versioned = dump(1, 5.0).expect("a value");
        versioned[11..15].copy_from_slice(&3i32.to_le_bytes());
        assert_eq!(load(&versioned), Stored::Unknown);
        let mut compressed = dump(1, 5.0).expect("a value");
        compressed[2] |= 0x80;
        assert_eq!(load(&compressed), Stored::Unknown);
        assert_eq!(namespaced("production", &"x".repeat(1014)), None);
        assert_eq!(
            namespaced("production", "rate-limit:auth:otp-send-ip:1.2.3.4").as_deref(),
            Some("production:rate-limit:auth:otp-send-ip:1.2.3.4")
        );
    }

    #[test]
    fn reads_the_breaker_entry() {
        let now = UNIX_EPOCH + Duration::from_secs(1_000_000);
        // `Rails.cache.write(k, 1_000_060, expires_in: 60)`: a Bignum past 2**30.
        let mut payload = SIGNATURE.to_vec();
        payload.push(OBJECT_DUMP_TYPE);
        payload.extend_from_slice(&1_000_060.0f64.to_le_bytes());
        payload.extend_from_slice(&(-1i32).to_le_bytes());
        payload.extend_from_slice(&[
            0x04, 0x08, b'l', b'+', 0x07, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00,
        ]);
        assert_eq!(read_payload(&payload, now), Read::Live);
        assert_eq!(
            read_payload(&payload, now + Duration::from_secs(60)),
            Read::Expired
        );
        assert_eq!(
            read_payload(&dump(3, 1_000_001.0).expect("a value"), now),
            Read::Live
        );
        assert_eq!(
            read_payload(&dump(3, -1.0).expect("a value"), now),
            Read::Live
        );
        let mut versioned = payload.clone();
        versioned[11..15].copy_from_slice(&3i32.to_le_bytes());
        assert_eq!(read_payload(&versioned, now), Read::Unknown);
        let mut text = payload[..HEADER].to_vec();
        text.extend_from_slice(b"\x04\x08I\"\x06x\x06:\x06ET");
        assert_eq!(read_payload(&text, now), Read::Unknown);
        assert_eq!(read_payload(b"", now), Read::Unknown);
    }
}
