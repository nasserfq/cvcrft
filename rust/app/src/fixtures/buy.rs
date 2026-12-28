//! The buying cases' recording state (rust/README.md, Buying; was rust/fixtures/buy_state.rb):
//! what POST /profile/redeem_coupon and POST /credits/purchase write besides the wallet rows
//! rust/fixtures/db-dump.sql prints (the redemption sets in Redis, the rate-limit counters in
//! Solid Cache). Touches only rust/fixtures/coupons.yml's `coupon:redemptions:*` sets and the
//! `profiles:coupon` and `credits:purchase` rate limits of billing.rb's users.

use super::{
    Redis, Result, bytea, cache_database, cache_insert, now_nanos, psql, rate_limits, to_f,
};

/// billing.rb's users, and the one whose coupon counter starts at the limit (5). The purchase
/// limit lasts a minute, shorter than a recording: its cases count up to it themselves.
const USER_IDS: std::ops::RangeInclusive<i64> = 3_000_000_011..=3_000_000_019;
const LIMITED_USER_ID: i64 = 3_000_000_018;
const LIMITS: [(&str, u32); 2] = [("profiles:coupon", 600), ("credits:purchase", 60)];
/// Live for 3 hours, not the 10-minute window: the coupon cases can start more than 10 minutes
/// into a recording, and the limited user must still be at the limit then.
const PRESEEDED: [&str; 1] = ["profiles:coupon"];
const PRESEEDED_FOR: f64 = 3.0 * 3600.0;

/// The codes rust/fixtures/coupons.yml lists, in its order.
pub(super) fn codes() -> Result<Vec<String>> {
    let path = format!("{}/rust/fixtures/coupons.yml", crate::original::ROOT);
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
    let docs = yaml_rust2::YamlLoader::load_from_str(&text).map_err(|e| format!("{path}: {e}"))?;
    let coupons = docs
        .first()
        .and_then(|doc| doc["coupons"].as_hash())
        .ok_or_else(|| format!("{path}: no coupons"))?;
    Ok(coupons
        .keys()
        .filter_map(|key| key.as_str().map(String::from))
        .collect())
}

fn keys() -> Vec<String> {
    LIMITS
        .iter()
        .flat_map(|(scope, _)| {
            USER_IDS.map(move |id| format!("production:rate-limit:{scope}:{id}"))
        })
        .collect()
}

fn key_list() -> String {
    keys()
        .iter()
        .map(|k| bytea(k))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn reset() -> Result<()> {
    let mut r = Redis::open()?;
    for code in codes()? {
        r.call::<i64>("DEL", &[format!("coupon:redemptions:{code}").as_bytes()])?;
    }
    let now = to_f(now_nanos());
    let mut sql = format!(
        "BEGIN;\nDELETE FROM solid_cache_entries WHERE key IN ({});\n",
        key_list()
    );
    for scope in PRESEEDED {
        let key = format!("production:rate-limit:{scope}:{LIMITED_USER_ID}");
        sql += &cache_insert(&key, 5, now + PRESEEDED_FOR)?;
    }
    sql += "COMMIT;\n";
    psql(&cache_database()?, &sql).map(drop)
}

pub fn dump() -> Result<Vec<String>> {
    let now = to_f(now_nanos());
    let mut out = vec!["coupon redemptions:".to_string()];
    let mut r = Redis::open()?;
    for code in codes()? {
        let mut members = r.smembers(&format!("coupon:redemptions:{code}"))?;
        members.sort();
        let prefix: String = code.chars().take(12).collect();
        out.push(format!("  {prefix} {}", members.join(",")));
    }
    out.push("buy rate limits:".into());
    for limit in rate_limits(&format!("key IN ({})", key_list()))? {
        let scope = limit
            .key
            .split(':')
            .skip(2)
            .take(2)
            .collect::<Vec<_>>()
            .join(":");
        let within = LIMITS
            .iter()
            .find(|(name, _)| *name == scope)
            .map(|(_, within)| *within)
            .ok_or_else(|| format!("key not found: {scope:?}"))?;
        // Not whether it is still live: a recording outlasts both windows, so that flips with timing.
        out.push(limit.line(&limit.ttl_within(now, within)));
    }
    Ok(out)
}
