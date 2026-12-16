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
//! Expiry (`track_writes`, `expire`): Solid Cache trims the table on about 2 % of its writes, and
//! Rust's writes count as Rails' do. Every caller that writes (`increment`, `write_unless_exist`
//! when it wrote, `write`) calls `track_writes` after its commit; the trim runs in the background
//! as Solid Cache's `:thread` expiry does, with config/cache.yml's settings: `max_size` 256 MB,
//! `max_age` 2 weeks (the gem's default; cache.yml's is commented out), batches of 100.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};

use super::pg::timestamp;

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

/// `Rails.cache.write(key, value)` with no `expires_in` (`Store#write_entry`, `Entry.write`): the
/// row upserted by `key_hash`, whatever it held, then `track_writes(1)`.
pub async fn write(pool: &PgPool, key: &str, value: i64) -> Result<(), sqlx::Error> {
    let Some(marshal) = marshal_integer(value) else {
        return Ok(());
    };
    let mut payload = SIGNATURE.to_vec();
    payload.push(OBJECT_DUMP_TYPE);
    payload.extend_from_slice(&(-1.0f64).to_le_bytes());
    payload.extend_from_slice(&(-1i32).to_le_bytes());
    payload.extend_from_slice(&marshal);
    upsert(pool, key.as_bytes(), &payload).await?;
    track_writes(pool, 1);
    Ok(())
}

/// `Rails.cache.read(key)` of an Integer written with no expiry (or not yet expired); `None` for no
/// entry, an expired one (deleted, as `Store#read` does) or one Rust does not read.
pub async fn read_integer(
    pool: &PgPool,
    key: &str,
    now: SystemTime,
) -> Result<Option<i64>, sqlx::Error> {
    let row: Option<(Vec<u8>, Vec<u8>)> = sqlx::query_as(
        "SELECT \"solid_cache_entries\".\"key\", \"solid_cache_entries\".\"value\" \
         FROM \"solid_cache_entries\" WHERE \"solid_cache_entries\".\"key_hash\" = $1",
    )
    .bind(key_hash(key))
    .fetch_optional(pool)
    .await?;
    let Some((stored_key, value)) = row else {
        return Ok(None);
    };
    if stored_key.as_slice() != key.as_bytes() {
        return Ok(None);
    }
    let now = now
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    match load(&value) {
        Stored::Count {
            expires_at: Some(at),
            ..
        } if at <= now => {
            delete(pool, key).await?;
            Ok(None)
        }
        Stored::Count { value, .. } => Ok(Some(value)),
        Stored::Missing | Stored::Unknown => Ok(None),
    }
}

/// `Entry.write(key, value)`: `upsert_all` on `key_hash`, `byte_size` the key and value plus
/// `ESTIMATED_ROW_OVERHEAD`.
async fn upsert(pool: &PgPool, key: &[u8], value: &[u8]) -> Result<(), sqlx::Error> {
    let byte_size = i32::try_from(key.len() + value.len() + ROW_OVERHEAD).unwrap_or(i32::MAX);
    let key_hash = {
        let digest = Sha256::digest(key);
        i64::from_be_bytes(digest[..8].try_into().expect("8 bytes"))
    };
    sqlx::query(
        "INSERT INTO \"solid_cache_entries\" (\"key\",\"value\",\"key_hash\",\"byte_size\",\"created_at\") \
         VALUES ($1, $2, $3, $4, CURRENT_TIMESTAMP) ON CONFLICT (\"key_hash\") DO UPDATE SET \
         \"key\"=excluded.\"key\",\"value\"=excluded.\"value\",\"byte_size\"=excluded.\"byte_size\" \
         RETURNING \"id\"",
    )
    .bind(key)
    .bind(value)
    .bind(key_hash)
    .bind(byte_size)
    .execute(pool)
    .await?;
    Ok(())
}

// Solid Cache 1.0.10's expiry (`SolidCache::Store::Expiry`, `Entry::Expiration`, `Entry::Size`),
// with config/cache.yml's options.

/// `expiry_batch_size` (default).
const EXPIRY_BATCH_SIZE: usize = 100;
/// `Expiry::EXPIRY_MULTIPLIER`.
const EXPIRY_MULTIPLIER: f64 = 2.0;
/// `max_age`: the gem's default, 2 weeks (cache.yml's own is commented out).
pub const MAX_AGE: Duration = Duration::from_secs(14 * 24 * 60 * 60);
/// cache.yml's `max_size: 256.megabytes`.
pub const MAX_SIZE: i64 = 256 * 1024 * 1024;
/// `SolidCache.configuration.size_estimate_samples` (default).
const SIZE_ESTIMATE_SAMPLES: i64 = 10_000;
/// `MovingAverageEstimate::ESTIMATES_KEY`, `MAX_RETAINED_ESTIMATES`, `TARGET_SAMPLED_FRACTION`.
const ESTIMATES_KEY: &str = "__solid_cache_entry_size_moving_average_estimates";
const MAX_RETAINED_ESTIMATES: usize = 50;
const TARGET_SAMPLED_FRACTION: f64 = 0.0005;

/// `Expiry#track_writes(count)`: `expiry_batches(count)` expiries in the background (Solid
/// Cache's `:thread` method), each `Entry.expire(100, max_age:, max_entries: nil, max_size:)`.
/// Errors are logged, as the store's `error_handler` does.
pub fn track_writes(pool: &PgPool, count: u64) {
    for _ in 0..expiry_batches(count, random_unit()) {
        let pool = pool.clone();
        tokio::spawn(async move {
            if let Err(e) = expire(&pool, SystemTime::now()).await {
                eprintln!("solid cache: expiry: {e}");
            }
        });
    }
}

/// `expiry_batches(count)`: `count * expires_per_write` (2 % a write) batches, the fraction left
/// over as a chance of one more; `rand` in `0.0..1.0`.
pub fn expiry_batches(count: u64, rand: f64) -> u64 {
    let expires_per_write = (1.0 / EXPIRY_BATCH_SIZE as f64) * EXPIRY_MULTIPLIER;
    let exact = count as f64 * expires_per_write;
    let batches = exact.floor();
    batches as u64 + u64::from(rand < exact - batches)
}

/// `Entry.expire(100, ...)`: when the cache is over `MAX_SIZE` (by the moving-average estimate)
/// any of the 300 oldest rows by id, otherwise those of them created over `MAX_AGE` ago; 100 of
/// them at random deleted. Returns how many it deleted.
pub async fn expire(pool: &PgPool, now: SystemTime) -> Result<u64, sqlx::Error> {
    let full = MAX_SIZE < estimated_size(pool).await?;
    let cutoff = timestamp(now - MAX_AGE);
    let candidates: Vec<i64> = sqlx::query_scalar(
        "SELECT \"candidates\".\"id\" FROM (SELECT \"solid_cache_entries\".\"id\", \
         \"solid_cache_entries\".\"created_at\" FROM \"solid_cache_entries\" \
         ORDER BY \"solid_cache_entries\".\"id\" ASC LIMIT $1) \"candidates\" \
         WHERE $2 OR \"candidates\".\"created_at\" < $3::timestamp",
    )
    .bind((EXPIRY_BATCH_SIZE * 3) as i64)
    .bind(full)
    .bind(cutoff)
    .fetch_all(pool)
    .await?;
    let ids = sample(candidates, EXPIRY_BATCH_SIZE);
    if ids.is_empty() {
        return Ok(0);
    }
    let deleted = sqlx::query(
        "DELETE FROM \"solid_cache_entries\" WHERE \"solid_cache_entries\".\"id\" = ANY($1)",
    )
    .bind(&ids)
    .execute(pool)
    .await?
    .rows_affected();
    Ok(deleted)
}

/// `Entry.estimated_size`: `MovingAverageEstimate#size`, which reads and writes the estimates row.
async fn estimated_size(pool: &PgPool) -> Result<i64, sqlx::Error> {
    let max_records: Option<i64> = sqlx::query_scalar(
        "SELECT max(\"solid_cache_entries\".\"id\") - min(\"solid_cache_entries\".\"id\") + 1 \
         FROM \"solid_cache_entries\"",
    )
    .fetch_one(pool)
    .await?;
    let max_records = max_records.unwrap_or(0);
    let (outliers_size, _count, cutoff): (Option<i64>, i64, Option<i32>) = sqlx::query_as(
        "SELECT sum(byte_size)::bigint, count(*), min(byte_size) FROM (SELECT \"solid_cache_entries\".\"byte_size\" \
         FROM \"solid_cache_entries\" ORDER BY \"solid_cache_entries\".\"byte_size\" DESC LIMIT $1) subquery",
    )
    .bind(SIZE_ESTIMATE_SAMPLES)
    .fetch_one(pool)
    .await?;
    let fraction = sampled_fraction(max_records, SIZE_ESTIMATE_SAMPLES);
    let non_outliers = match cutoff {
        Some(cutoff) if fraction != 0.0 => {
            let (start, end) = sample_range(fraction, random_unit());
            let sampled: Option<i64> = sqlx::query_scalar(
                "SELECT SUM(\"solid_cache_entries\".\"byte_size\")::bigint FROM \"solid_cache_entries\" \
                 WHERE \"solid_cache_entries\".\"key_hash\" BETWEEN $1 AND $2 AND (byte_size <= $3)",
            )
            .bind(start)
            .bind(end)
            .bind(cutoff)
            .fetch_one(pool)
            .await?;
            (sampled.unwrap_or(0) as f64 / fraction).round() as i64
        }
        _ => 0,
    };
    let latest = outliers_size.unwrap_or(0) + non_outliers;
    let previous: Option<(Vec<u8>, Vec<u8>)> = sqlx::query_as(
        "SELECT \"solid_cache_entries\".\"key\", \"solid_cache_entries\".\"value\" \
         FROM \"solid_cache_entries\" WHERE \"solid_cache_entries\".\"key_hash\" = $1",
    )
    .bind(key_hash(ESTIMATES_KEY))
    .fetch_optional(pool)
    .await?;
    let previous = match previous {
        Some((key, value)) if key == ESTIMATES_KEY.as_bytes() => parse_estimates(&value),
        _ => Vec::new(),
    };
    let (values, size) = moving_average(previous, latest, retained_estimates(max_records));
    let joined: Vec<String> = values.iter().map(i64::to_string).collect();
    upsert(pool, ESTIMATES_KEY.as_bytes(), joined.join("|").as_bytes()).await?;
    Ok(size)
}

/// `Estimate#sampled_fraction`.
pub fn sampled_fraction(max_records: i64, samples: i64) -> f64 {
    if max_records <= samples {
        0.0
    } else {
        (samples as f64 / (max_records - samples) as f64).min(1.0)
    }
}

/// `Estimate#sample_range`: all of `KEY_HASH_ID_RANGE` at fraction 1, else a random window of
/// `(2**64 * fraction).to_i` within it; `rand` in `0.0..1.0`.
pub fn sample_range(fraction: f64, rand: f64) -> (i64, i64) {
    if fraction >= 1.0 {
        return (i64::MIN, i64::MAX);
    }
    let size = (18_446_744_073_709_551_616.0 * fraction) as i128;
    let span = (i128::from(i64::MAX) - size) - i128::from(i64::MIN);
    let start = i128::from(i64::MIN) + ((span as f64 * rand) as i128).clamp(0, span);
    let end = start + size;
    (
        i64::try_from(start).unwrap_or(i64::MIN),
        i64::try_from(end).unwrap_or(i64::MAX),
    )
}

/// `MovingAverageEstimate#retained_estimates` (`max_records / samples` in integers).
pub fn retained_estimates(max_records: i64) -> usize {
    let for_target = ((max_records / SIZE_ESTIMATE_SAMPLES) as f64 * TARGET_SAMPLED_FRACTION)
        .floor() as usize
        + 1;
    for_target.min(MAX_RETAINED_ESTIMATES)
}

/// `latest_values` (the previous estimates and this one, the last `retained`) and their mean,
/// rounded.
pub fn moving_average(mut previous: Vec<i64>, latest: i64, retained: usize) -> (Vec<i64>, i64) {
    previous.push(latest);
    let values = previous.split_off(previous.len().saturating_sub(retained));
    let size = (values.iter().sum::<i64>() as f64 / values.len() as f64).round() as i64;
    (values, size)
}

/// `value.split("|").map(&:to_i)` (`presence`: an empty value is none).
fn parse_estimates(value: &[u8]) -> Vec<i64> {
    String::from_utf8_lossy(value)
        .split('|')
        .filter(|_| !value.is_empty())
        .map(|part| {
            let digits: String = part
                .trim_start()
                .chars()
                .enumerate()
                .take_while(|(i, c)| c.is_ascii_digit() || (*i == 0 && (*c == '-' || *c == '+')))
                .map(|(_, c)| c)
                .collect();
            digits.parse().unwrap_or(0)
        })
        .collect()
}

/// `Array#sample(count)`: up to `count` of `items`, chosen at random.
fn sample(mut items: Vec<i64>, count: usize) -> Vec<i64> {
    let take = count.min(items.len());
    for i in 0..take {
        let mut random = [0u8; 8];
        getrandom::fill(&mut random).expect("the system's random numbers");
        let j = i + (u64::from_le_bytes(random) % (items.len() - i) as u64) as usize;
        items.swap(i, j);
    }
    items.truncate(take);
    items
}

/// `rand`: a float in `0.0..1.0`.
fn random_unit() -> f64 {
    let mut random = [0u8; 8];
    getrandom::fill(&mut random).expect("the system's random numbers");
    (u64::from_le_bytes(random) >> 11) as f64 / (1u64 << 53) as f64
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

    #[test]
    fn expires_as_solid_cache_does() {
        // 2 % a write: one write is a 2 % chance of one batch; 150 writes are 3 batches.
        assert_eq!(expiry_batches(1, 0.019), 1);
        assert_eq!(expiry_batches(1, 0.021), 0);
        assert_eq!(expiry_batches(150, 0.99), 3);
        assert_eq!(expiry_batches(125, 0.49), 3);
        assert_eq!(expiry_batches(125, 0.51), 2);
        // `sampled_fraction`: none under the sample count, capped at 1.
        assert_eq!(sampled_fraction(0, 10_000), 0.0);
        assert_eq!(sampled_fraction(10_000, 10_000), 0.0);
        assert_eq!(sampled_fraction(15_000, 10_000), 1.0);
        assert_eq!(sampled_fraction(1_010_000, 10_000), 0.01);
        assert_eq!(sample_range(1.0, 0.3), (i64::MIN, i64::MAX));
        let (start, end) = sample_range(0.5, 0.0);
        assert_eq!(start, i64::MIN);
        assert_eq!(i128::from(end) - i128::from(start), 1i128 << 63);
        let (start, end) = sample_range(0.25, 0.999_999);
        assert_eq!(i128::from(end) - i128::from(start), 1i128 << 62);
        // `retained_estimates`: 1 below 20 million rows, at most 50.
        assert_eq!(retained_estimates(0), 1);
        assert_eq!(retained_estimates(19_999_999), 1);
        assert_eq!(retained_estimates(20_000_000), 2);
        assert_eq!(retained_estimates(i64::MAX), 50);
        assert_eq!(moving_average(vec![], 7, 1), (vec![7], 7));
        assert_eq!(moving_average(vec![1, 2, 4], 5, 2), (vec![4, 5], 5));
        assert_eq!(moving_average(vec![1, 2], 4, 3), (vec![1, 2, 4], 2));
        assert_eq!(parse_estimates(b"12|x|-3"), vec![12, 0, -3]);
        assert_eq!(parse_estimates(b""), Vec::<i64>::new());
        let picked = sample((0..300).collect(), 100);
        assert_eq!(picked.len(), 100);
        let mut unique = picked.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), 100);
        assert_eq!(sample(vec![1, 2], 100).len(), 2);
    }
}
