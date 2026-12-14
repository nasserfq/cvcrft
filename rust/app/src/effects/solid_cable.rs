//! Action Cable over Solid Cable 3.0.12 (config/cable.yml's production adapter), as Rails writes
//! and reads it:
//!
//! - `broadcast`: `ActionCable.server.broadcast(channel, payload)`: the payload encoded as
//!   `ActiveSupport::JSON` encodes it (the caller passes the encoded text), one row inserted
//!   into `solid_cable_messages` (`channel` and `payload` as bytes, `created_at`, and
//!   `channel_hash`, the first 8 bytes of the channel's SHA-256 as a signed big-endian integer),
//!   then `SolidCable::TrimJob.perform_now`: with probability `trim_chance / trim_batch_size`
//!   (2/100), up to 100 rows older than `message_retention` (1 day) deleted, skipping rows
//!   another trim holds.
//! - `last_id` and `since`: what `SolidCable::Listener` polls: the newest id when a channel is
//!   subscribed, then each row past it for the subscribed channels' hashes, in id order.
//!
//! config/cable.yml is pinned by its SHA-256 (`CONFIG`): a change to the adapter, the polling
//! interval, the retention or autotrim must be checked against this file first.

use std::time::{Duration, SystemTime};

use sha2::{Digest, Sha256};
use sqlx::PgPool;

use super::pg::timestamp;

/// config/cable.yml as this file follows it.
pub const CONFIG: (&str, &str) = (
    "config/cable.yml",
    "7cc97f213d9d71421b1d3c0d79170114630e35c7610cf42447b7939d5e4db47f",
);
/// `message_retention: 1.day`.
const RETENTION: Duration = Duration::from_secs(86_400);
/// `SolidCable.trim_batch_size` (no `trim_batch_size` in cable.yml) and `trim_chance`.
const TRIM_BATCH_SIZE: u64 = 100;
const TRIM_CHANCE: f64 = 2.0;

/// `SolidCable::Message.channel_hash_for(channel)`.
pub fn channel_hash(channel: &str) -> i64 {
    let digest = Sha256::digest(channel.as_bytes());
    i64::from_be_bytes(digest[..8].try_into().expect("8 bytes"))
}

/// `ActionCable.server.broadcast(channel, payload)` with `payload` already encoded.
pub async fn broadcast(pool: &PgPool, channel: &str, payload: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO \"solid_cable_messages\" (\"created_at\", \"channel\", \"payload\", \"channel_hash\") \
         VALUES ($1::timestamp, $2, $3, $4)",
    )
    .bind(timestamp(SystemTime::now()))
    .bind(channel.as_bytes())
    .bind(payload.as_bytes())
    .bind(channel_hash(channel))
    .execute(pool)
    .await?;
    trim(pool).await
}

/// `SolidCable::TrimJob#perform`.
async fn trim(pool: &PgPool) -> Result<(), sqlx::Error> {
    let expires_per_write = (1.0 / TRIM_BATCH_SIZE as f64) * TRIM_CHANCE;
    let mut random = [0u8; 8];
    getrandom::fill(&mut random).expect("the system's random numbers");
    let rand = (u64::from_le_bytes(random) >> 11) as f64 / (1u64 << 53) as f64;
    if rand >= expires_per_write - expires_per_write.floor() {
        return Ok(());
    }
    let cutoff = timestamp(SystemTime::now() - RETENTION);
    let mut tx = pool.begin().await?;
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT \"solid_cable_messages\".\"id\" FROM \"solid_cable_messages\" \
         WHERE \"solid_cable_messages\".\"created_at\" < $1::timestamp LIMIT $2 FOR UPDATE SKIP LOCKED",
    )
    .bind(cutoff)
    .bind(TRIM_BATCH_SIZE as i64)
    .fetch_all(&mut *tx)
    .await?;
    if !ids.is_empty() {
        sqlx::query(
            "DELETE FROM \"solid_cable_messages\" WHERE \"solid_cable_messages\".\"id\" = ANY($1)",
        )
        .bind(&ids)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Digest::SHA256.digest("coach:1").unpack1("q>")`.
    #[test]
    fn hashes_channels_as_solid_cable_does() {
        assert_eq!(channel_hash("coach:1"), -2_843_783_282_901_596_672);
    }

    #[test]
    fn config_is_as_followed() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let bytes = std::fs::read(root.join(CONFIG.0)).unwrap();
        let found: String = Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(found, CONFIG.1);
    }
}
