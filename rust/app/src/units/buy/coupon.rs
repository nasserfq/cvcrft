//! `POST /profile/redeem_coupon`: ProfilesController#redeem_coupon, the profile page's coupon form.
//!
//! In Rails' order: the forgery check (Rails answers a failure), `rate_limit_per_user` `coupon` (5
//! per 10 minutes per user: past it, `redirect_back` with "too many requests"), then
//! `params[:code].to_s.strip` (blank: "enter a code"), `CouponService.redeem`:
//! `CouponRegistry.find` (the code's SHA-256 among config/coupons.yml's keys, read at start),
//! `redeemable?` (active, not expired) and `allowed_for?` (no `emails:`, or the digest of the
//! user's email among them; either failing: "invalid or expired"), `CouponRedemptionStore`
//! (`SISMEMBER coupon:redemptions:<code> <user id>`: "already used"; then `redeem!`'s own
//! `SISMEMBER` and `SADD`, on `REDIS_URL`, default database 1), and `Billing::Credits.grant!` of the
//! coupon's `bonus_credits` (`coupon:<code>:<user id>`, so a second grant is a no-op), then
//! "coupon applied" and the profile page. What Rails does not rescue (Redis or the database
//! failing after the counter) gets Rails' 500 page.
//!
//! `unlimited`, `unlimited_coach` and the other bonuses are read by `UserUsageLimits` from the
//! redemption set, which this writes as Rails does; the redemption itself only checks the keys
//! Rust reads below. A coupons file Rust cannot read exactly as Psych does keeps the unit off.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::Value as Json;
use sha2::{Digest, Sha256};
use yaml_rust2::{Yaml, YamlLoader};

use super::{Buy, back_location, rate_limit_key, ruby_strip};
use crate::effects::sidekiq::Redis;
use crate::headers::civil_from_days;
use crate::original::{self, Original};
use crate::units::billing::{self, Recorded};
use crate::units::html::Format;
use crate::units::not_found::no_original;
use crate::units::writes::{self, Csrf, Write};

/// Kill switch: `RUST_ANYTHING_UNIT_REDEEM_COUPON=original` leaves the coupon form to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_REDEEM_COUPON";

pub const PATH: &str = "/profile/redeem_coupon";

/// `rate_limit_per_user to: 5, within: 10.minutes, only: :redeem_coupon, name: "coupon"`.
pub(super) const LIMIT: i64 = 5;
pub(super) const WITHIN: Duration = Duration::from_secs(600);

/// One coupon of config/coupons.yml, as `ConfigCoupon` reads what the redemption checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coupon {
    /// The key, stripped and upper-cased: the code's SHA-256 in hex.
    pub code: String,
    active: bool,
    /// Digests of the emails allowed to redeem it; empty for anyone.
    emails: Vec<String>,
    pub bonus_credits: i64,
    /// `unlimited?`: `attrs.fetch("unlimited", false)`, so `nil` when the file says `null`.
    pub unlimited: Option<bool>,
    /// `expires_at` as seconds since the epoch (UTC, `Time.zone.parse`).
    expires_at: Option<i64>,
    /// What `UserUsageLimits` and `ConfigCoupon#as_json` read (`units::account::usage`).
    pub unlimited_coach: bool,
    pub bonus_summary_translations: i64,
    pub bonus_jobs_translations: i64,
    pub bonus_cv_builder_generations: i64,
    pub bonus_job_based_generations: i64,
}

impl Coupon {
    /// `redeemable?` at `now`.
    pub(crate) fn redeemable(&self, now: SystemTime) -> bool {
        let now = now
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
        // `expires_at <= Time.current`, to the second: the file's times are whole seconds, and a
        // time within the same second counts as expired by both.
        self.active && self.expires_at.is_none_or(|at| at > now)
    }

    /// `allowed_for?(user)` for an email Rust has checked is ASCII.
    pub(crate) fn allowed_for(&self, email: &str) -> bool {
        self.emails.is_empty() || self.emails.contains(&digest(email))
    }
}

/// `CouponRegistry.all`, in the file's order.
#[derive(Debug, Default)]
pub struct Registry {
    coupons: Vec<Coupon>,
}

impl Registry {
    /// `CouponRegistry.path` outside tests: `COUPONS_FILE` (default config/coupons.yml) under the
    /// app's root; `[]` when there is no file.
    pub fn load(root: &Path, file: Option<&str>) -> Result<Self, String> {
        let path = root.join(file.unwrap_or("config/coupons.yml"));
        match std::fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text).map_err(|why| format!("{}: {why}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// The file as `YAML.load_file` and `ConfigCoupon.new` read it, for the forms whose reading
    /// Psych (YAML 1.1) and yaml-rust2 (1.2) agree on; `Err` for anything else.
    pub fn parse(text: &str) -> Result<Self, String> {
        guard(text)?;
        let docs = YamlLoader::load_from_str(text).map_err(|e| e.to_string())?;
        let [doc] = docs.as_slice() else {
            return Err("not one YAML document".into());
        };
        let Yaml::Hash(top) = doc else {
            return Err("not a mapping".into());
        };
        let coupons = match top.get(&Yaml::String("coupons".into())) {
            None | Some(Yaml::Null) => return Ok(Self::default()),
            Some(Yaml::Hash(coupons)) => coupons,
            Some(_) => return Err("coupons: not a mapping".into()),
        };
        let mut out = Vec::with_capacity(coupons.len());
        for (key, attrs) in coupons {
            let code = match key {
                Yaml::String(key) if hex_digest(key) => key.to_ascii_uppercase(),
                other => return Err(format!("{other:?}: not a SHA-256 digest")),
            };
            let empty = yaml_rust2::yaml::Hash::new();
            let attrs = match attrs {
                Yaml::Null => &empty,
                Yaml::Hash(attrs) => attrs,
                _ => return Err(format!("{code}: not a mapping")),
            };
            let get = |name: &str| attrs.get(&Yaml::String(name.into()));
            let flag = |name: &str, default: bool| match get(name) {
                None => Ok(default),
                Some(Yaml::Null) => Ok(false),
                Some(Yaml::Boolean(value)) => Ok(*value),
                Some(other) => Err(format!("{code}: {name}: {other:?}")),
            };
            let active = flag("active", true)?;
            let unlimited = match get("unlimited") {
                Some(Yaml::Null) => None,
                _ => Some(flag("unlimited", false)?),
            };
            let unlimited_coach = flag("unlimited_coach", false)?;
            let mut bonuses = [0i64; 5];
            for (i, name) in [
                "bonus_summary_translations",
                "bonus_jobs_translations",
                "bonus_cv_builder_generations",
                "bonus_job_based_generations",
                "bonus_credits",
            ]
            .into_iter()
            .enumerate()
            {
                let value = match get(name) {
                    None | Some(Yaml::Null) => 0,
                    Some(Yaml::Integer(value)) => *value,
                    Some(other) => return Err(format!("{code}: {name}: {other:?}")),
                };
                // A grant past the integer column fails in Rails after the redemption.
                if name == "bonus_credits" && value > i64::from(i32::MAX) {
                    return Err(format!("{code}: bonus_credits {value} is out of range"));
                }
                bonuses[i] = value;
            }
            let [
                bonus_summary_translations,
                bonus_jobs_translations,
                bonus_cv_builder_generations,
                bonus_job_based_generations,
                bonus_credits,
            ] = bonuses;
            let emails = match get("emails") {
                None | Some(Yaml::Null) => Vec::new(),
                Some(Yaml::String(email)) if hex_digest(email) => vec![email.to_ascii_uppercase()],
                Some(Yaml::Array(emails)) => emails
                    .iter()
                    .map(|email| match email {
                        Yaml::String(email) if hex_digest(email) => Ok(email.to_ascii_uppercase()),
                        other => Err(format!("{code}: emails: {other:?}")),
                    })
                    .collect::<Result<_, _>>()?,
                Some(other) => return Err(format!("{code}: emails: {other:?}")),
            };
            let expires_at = match get("expires_at") {
                None | Some(Yaml::Null) => None,
                Some(Yaml::String(text)) if text.is_empty() => None,
                Some(Yaml::String(text)) => {
                    Some(parse_time(text).ok_or_else(|| format!("{code}: expires_at {text:?}"))?)
                }
                Some(other) => return Err(format!("{code}: expires_at: {other:?}")),
            };
            out.push(Coupon {
                code,
                active,
                emails,
                bonus_credits,
                unlimited,
                expires_at,
                unlimited_coach,
                bonus_summary_translations,
                bonus_jobs_translations,
                bonus_cv_builder_generations,
                bonus_job_based_generations,
            });
        }
        Ok(Self { coupons: out })
    }

    /// `CouponRegistry.all`, in the file's order.
    pub fn coupons(&self) -> &[Coupon] {
        &self.coupons
    }

    /// `CouponRegistry.find(code)` for a code that is not blank (and ASCII): the first coupon
    /// whose key is the code's digest.
    pub fn find(&self, code: &str) -> Option<&Coupon> {
        let fingerprint = digest(code);
        self.coupons.iter().find(|c| c.code == fingerprint)
    }
}

/// `CouponRegistry.digest(code)`: SHA-256 of `strip.upcase`, upper-case hex. `String#upcase` is
/// Unicode's full upper-case mapping with no context (`ß` is `SS`), as `str::to_uppercase`.
pub fn digest(text: &str) -> String {
    Sha256::digest(ruby_strip(text).to_uppercase().as_bytes())
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect()
}

/// 64 hex digits with at least one letter: Psych reads it as this string (all digits would be an
/// Integer), and yaml-rust2 agrees.
fn hex_digest(text: &str) -> bool {
    text.len() == 64
        && text.bytes().all(|b| b.is_ascii_hexdigit())
        && text.bytes().any(|b| b.is_ascii_alphabetic())
}

/// The raw text's shapes for the keys whose values Psych and yaml-rust2 could read differently:
/// booleans only as `true`/`false` (Psych also takes `yes`, `on`...), integers only in plain
/// decimal (Psych reads `010` as octal, `1_000` and `1:30` as numbers), dates only as
/// `YYYY-MM-DD[ HH:MM:SS]`, list items only as digests; no anchors, aliases, tags, merge keys or
/// flow collections anywhere.
fn guard(text: &str) -> Result<(), String> {
    for (n, line) in text.lines().enumerate() {
        let n = n + 1;
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with("<<") || trimmed.starts_with(['&', '*', '!', '{', '[', '?', '%']) {
            return Err(format!("line {n}: {trimmed:?}"));
        }
        if let Some(item) = trimmed.strip_prefix('-') {
            let item = unquote(without_comment(item).trim());
            if !hex_digest(item) {
                return Err(format!("line {n}: list item {item:?}"));
            }
            continue;
        }
        let Some((key, value)) = trimmed.split_once(':') else {
            return Err(format!("line {n}: {trimmed:?}"));
        };
        let value = value.trim_start();
        // `YAML.load_file` is Psych 4's safe load: a plain scalar Psych reads as a Date, Time or
        // Symbol raises (DisallowedClass), on every redemption.
        let unsafe_scalar = value.starts_with(':')
            || (value.len() >= 5
                && value.as_bytes()[..4].iter().all(u8::is_ascii_digit)
                && value.as_bytes()[4] == b'-');
        if unsafe_scalar || value.starts_with(['&', '*', '!']) {
            return Err(format!("line {n}: {trimmed:?}"));
        }
        if key == "description" {
            continue;
        }
        let value = without_comment(value).trim_end();
        if value.starts_with(['{', '[', '|', '>']) {
            return Err(format!("line {n}: {trimmed:?}"));
        }
        let null = matches!(value, "" | "~" | "null" | "Null" | "NULL");
        let ok = match key {
            "active" | "unlimited" | "unlimited_coach" => {
                null || matches!(
                    value,
                    "true" | "True" | "TRUE" | "false" | "False" | "FALSE"
                )
            }
            "bonus_summary_translations"
            | "bonus_jobs_translations"
            | "bonus_cv_builder_generations"
            | "bonus_job_based_generations"
            | "bonus_credits" => null || plain_integer(value),
            "expires_at" => {
                null || (unquote(value) != value && parse_time(unquote(value)).is_some())
            }
            "emails" => null || hex_digest(unquote(value)),
            "coupons" => null,
            // A coupon's key (checked when read) or a key ConfigCoupon ignores.
            _ => true,
        };
        if !ok {
            return Err(format!("line {n}: {trimmed:?}"));
        }
    }
    Ok(())
}

/// The value before a ` #` comment.
fn without_comment(value: &str) -> &str {
    match value.find(" #") {
        Some(at) => &value[..at],
        None => value,
    }
}

/// A scalar without its single or double quotes (no escapes inside).
fn unquote(value: &str) -> &str {
    for quote in ['"', '\''] {
        if let Some(inner) = value
            .strip_prefix(quote)
            .and_then(|v| v.strip_suffix(quote))
            .filter(|inner| !inner.contains([quote, '\\']))
        {
            return inner;
        }
    }
    value
}

/// `-?(0|[1-9][0-9]*)` within i64.
fn plain_integer(value: &str) -> bool {
    let digits = value.strip_prefix('-').unwrap_or(value);
    let canonical = digits == "0"
        || (!digits.is_empty()
            && !digits.starts_with('0')
            && digits.bytes().all(|b| b.is_ascii_digit()));
    canonical && value.parse::<i64>().is_ok()
}

/// `Time.zone.parse` (UTC) of a quoted `YYYY-MM-DD` or `YYYY-MM-DD[ T]HH:MM:SS`, a real date and
/// time: seconds since the epoch. (Unquoted, Psych's safe load refuses it as a Date or Time.)
fn parse_time(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    let digits = |range: std::ops::Range<usize>| -> Option<i64> {
        let part = text.get(range)?;
        part.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| part.parse().ok())?
    };
    if !(bytes.len() == 10 || bytes.len() == 19) || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let (year, month, day) = (digits(0..4)?, digits(5..7)?, digits(8..10)?);
    let (hour, minute, second) = if bytes.len() == 19 {
        if !matches!(bytes[10], b' ' | b'T') || bytes[13] != b':' || bytes[16] != b':' {
            return None;
        }
        (digits(11..13)?, digits(14..16)?, digits(17..19)?)
    } else {
        (0, 0, 0)
    };
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let days_in_month = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    if year < 1970 || day < 1 || day > days_in_month || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    // Days since the epoch, by counting back from civil_from_days' inverse.
    let days = days_from_civil(year, month, day);
    debug_assert_eq!(civil_from_days(days), (year, month, day));
    Some(days * 86_400 + hour * 3600 + minute * 60 + second)
}

/// Howard Hinnant's `days_from_civil`.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// What the unit loads at start, besides `Buy`.
pub struct Coupons {
    pub(super) buy: Arc<Buy>,
    pub(crate) registry: Registry,
    /// `CouponRedemptionStore::RedisBackend`'s client: `REDIS_URL`, default database 1.
    pub(crate) redis: Redis,
}

impl Coupons {
    pub fn load(
        root: &Path,
        buy: Arc<Buy>,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, String> {
        Ok(Self {
            buy,
            registry: Registry::load(root, env("COUPONS_FILE").as_deref())?,
            redis: Redis::from_env_or(env, "redis://localhost:6379/1")?,
        })
    }
}

/// What the action does after the counter, decided from what was read before it.
enum Plan {
    CodeRequired,
    Invalid,
    Redeem(Coupon),
}

pub async fn serve(
    coupons: Arc<Coupons>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let headers = req.headers().clone();
    let (write, sent) = match writes::read(req, coupons.buy.site.keys(), Csrf::Always).await {
        Ok(read) => read,
        Err(why) => return (StatusCode::PAYLOAD_TOO_LARGE, why).into_response(),
    };
    if let Some(write) = write
        && let Some(response) = answer(&coupons, write, &headers).await
    {
        return response;
    }
    original::fallback(
        "buy/coupon",
        "declined",
        State(original),
        sent.into_request(),
    )
    .await
}

async fn answer(
    coupons: &Coupons,
    mut write: Write,
    headers: &axum::http::HeaderMap,
) -> Option<Response> {
    let buy = &coupons.buy;
    if write.visit.path != PATH
        || write.method != Method::POST
        || write.json_body
        || write.visit.format != Format::Html
        || write.analytics.unknown()
    {
        return None;
    }
    // `params[:code].to_s`: a string, or nothing; a list or hash would print as Ruby's inspect.
    let code = match write.params.get("code") {
        None => String::new(),
        Some(Json::String(code)) if code.is_ascii() || no_original() => code.clone(),
        Some(_) => return None,
    };
    let back = back_location(headers, &write.base_url)?;
    let user = buy
        .db
        .session_user(&write.user)
        .await
        .map_err(|why| eprintln!("front door: {SWITCH}: finding the user: {why}"))
        .ok()??;
    // The email's digest (`allowed_for?`) upper-cases it. With Rails behind the front door, ASCII
    // only (where the two are sure to agree); with no Rails, `digest` as Ruby's `upcase`.
    if !user.email.is_ascii() && !no_original() {
        return None;
    }
    write.visit.sign_in_as(user.id, &user.locale).await?;
    let key = rate_limit_key("profiles", "coupon", user.id)?;
    let now = SystemTime::now();
    let code = ruby_strip(&code);
    let plan = if code.is_empty() {
        Plan::CodeRequired
    } else {
        match coupons.registry.find(code) {
            Some(coupon) if coupon.redeemable(now) && coupon.allowed_for(&user.email) => {
                Plan::Redeem(coupon.clone())
            }
            _ => Plan::Invalid,
        }
    };

    let count = buy
        .count(&key, WITHIN, now)
        .await
        .map_err(|why| eprintln!("front door: {SWITCH}: rate limit: {why}"))
        .ok()??;
    let Write {
        visit,
        base_url,
        analytics,
        ..
    } = write;
    let locale = visit.locale;
    let redirect = |visit, kind, key: &str| {
        Some(buy.redirect(visit, &base_url, kind, buy.text(locale, key), "/profile"))
    };
    if count > LIMIT {
        let text = buy.text(locale, "ux_i18n.rate_limited");
        return Some(buy.redirect_to(visit, "alert", text, &back));
    }
    let coupon = match plan {
        Plan::CodeRequired => return redirect(visit, "alert", "coupons.code_required"),
        Plan::Invalid => return redirect(visit, "alert", "coupons.invalid_or_expired"),
        Plan::Redeem(coupon) => coupon,
    };
    match redeem(coupons, &coupon, user.id).await {
        Ok(Redeemed::Already) => redirect(visit, "alert", "coupons.already_redeemed"),
        Ok(Redeemed::Now) => {
            analytics.track(
                user.id,
                "coupon_redeemed",
                serde_json::json!({"coupon_code": coupon.code, "unlimited": coupon.unlimited}),
            );
            redirect(visit, "notice", "coupons.redeemed_success")
        }
        Err(why) => {
            eprintln!(
                "front door: {SWITCH}: redeeming for user {}: {why}",
                user.id
            );
            Some(buy.server_error(&visit))
        }
    }
}

pub(super) enum Redeemed {
    Already,
    Now,
}

/// `CouponRedemptionStore.redeemed?`, `.redeem!` and the bonus `grant!`, in Rails' order.
pub(super) async fn redeem(
    coupons: &Coupons,
    coupon: &Coupon,
    user_id: i64,
) -> Result<Redeemed, String> {
    let key = format!("coupon:redemptions:{}", coupon.code);
    let member = user_id.to_string();
    let ismember = vec![b"SISMEMBER".as_slice(), key.as_bytes(), member.as_bytes()];
    if coupons
        .redis
        .integers(std::slice::from_ref(&ismember))
        .await?[0]
        == 1
    {
        return Ok(Redeemed::Already);
    }
    // `redeem!` asks again before adding (a parallel request may have added it since).
    if coupons
        .redis
        .integers(std::slice::from_ref(&ismember))
        .await?[0]
        == 0
    {
        let add = vec![b"SADD".as_slice(), key.as_bytes(), member.as_bytes()];
        coupons.redis.integers(&[add]).await?;
    }
    if coupon.bonus_credits > 0 {
        let amount = i32::try_from(coupon.bonus_credits).map_err(|e| e.to_string())?;
        let metadata = serde_json::json!({ "coupon": coupon.code }).to_string();
        let ledger = &coupons.buy.ledger;
        let mut tx = ledger.pool().begin().await.map_err(|e| e.to_string())?;
        let recorded = billing::record(
            &mut tx,
            user_id,
            amount,
            "coupon",
            &format!("coupon:{}:{user_id}", coupon.code),
            &metadata,
            SystemTime::now(),
        )
        .await
        .map_err(|e| e.to_string())?;
        match recorded {
            Some(Recorded::Inserted | Recorded::Existing) => {
                tx.commit().await.map_err(|e| e.to_string())?;
            }
            None => return Err(format!("user {user_id} is gone")),
        }
    }
    Ok(Redeemed::Now)
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "07D78B3FF724E36B3DBB807C0823A326BD7C68AD96AEEB6CA5218C181C76B1A6";
    const B: &str = "2769C4A506902D7E335FA656650F7C620955FF4B67CDF1B03A64403F8CC199BF";

    impl Coupon {
        /// A coupon with nothing set but its code, as `ConfigCoupon.new(code)` makes it.
        pub fn plain(code: &str) -> Self {
            Coupon {
                code: code.into(),
                active: true,
                emails: Vec::new(),
                bonus_credits: 0,
                expires_at: None,
                unlimited: Some(false),
                unlimited_coach: false,
                bonus_summary_translations: 0,
                bonus_jobs_translations: 0,
                bonus_cv_builder_generations: 0,
                bonus_job_based_generations: 0,
            }
        }
    }

    #[test]
    fn digests_as_coupon_registry() {
        // `CouponRegistry.digest(" abc\t")` as Ruby printed it.
        assert_eq!(digest("abc"), digest(" ABC\t"));
        assert_eq!(
            digest(" abc\t"),
            "B5D4045C3F466FA91FE2CC6ABE79232A1A57CDF104F7A26E716E0A1E2789DF78"
        );
    }

    #[test]
    fn reads_the_repositorys_coupons() {
        let root = Path::new(crate::original::ROOT);
        let registry = Registry::load(root, None).expect("config/coupons.yml");
        let fixtures = Registry::load(root, Some("rust/fixtures/coupons.yml"))
            .expect("the recording's coupons");
        assert!(fixtures.coupons.len() >= 6);
        assert!(registry.coupons.len() >= 3);
        let gift = registry
            .coupons
            .iter()
            .find(|c| c.bonus_credits == 100)
            .expect("the gift coupon");
        assert!(gift.active && gift.emails.is_empty());
        let owner = registry
            .coupons
            .iter()
            .find(|c| c.code == B)
            .expect("the owner's coupon");
        assert_eq!(owner.emails.len(), 1);
    }

    #[test]
    fn reads_what_psych_reads_the_same() {
        let yaml = format!(
            "# c\ncoupons:\n  {A}:\n    description: x # y\n    active: false\n    bonus_credits: 25\n    expires_at: \"2027-01-02 03:04:05\"\n  '{}':\n    emails:\n      - {B}\n    unlimited: true\n",
            B.to_ascii_lowercase()
        );
        let registry = Registry::parse(&yaml).expect("readable");
        assert_eq!(
            registry.coupons,
            vec![
                Coupon {
                    code: A.into(),
                    active: false,
                    emails: vec![],
                    bonus_credits: 25,
                    unlimited: Some(false),
                    expires_at: Some(1_798_859_045),
                    ..Coupon::plain(A)
                },
                Coupon {
                    code: B.into(),
                    active: true,
                    emails: vec![B.into()],
                    bonus_credits: 0,
                    unlimited: Some(true),
                    expires_at: None,
                    ..Coupon::plain(B)
                }
            ]
        );
        assert!(
            Registry::parse("coupons:\n")
                .expect("empty")
                .coupons
                .is_empty()
        );
        assert!(
            Registry::parse("other: 1\n")
                .expect("none")
                .coupons
                .is_empty()
        );
        for unread in [
            format!("coupons:\n  {A}:\n    active: yes\n"),
            format!("coupons:\n  {A}:\n    active: 'false'\n"),
            format!("coupons:\n  {A}:\n    bonus_credits: 010\n"),
            format!("coupons:\n  {A}:\n    bonus_credits: 1_000\n"),
            format!("coupons:\n  {A}:\n    bonus_credits: 3000000000\n"),
            format!("coupons:\n  {A}:\n    expires_at: '2027-02-30'\n"),
            format!("coupons:\n  {A}:\n    expires_at: 2027-01-01\n"),
            format!("coupons:\n  {A}:\n    description: 2027-01-01\n"),
            format!("coupons:\n  {A}:\n    description: :x\n"),
            format!("coupons:\n  {A}:\n    expires_at: next week\n"),
            format!("coupons:\n  {A}: &a\n    active: true\n"),
            format!("coupons:\n  {A}:\n    emails: [{B}]\n"),
            format!("coupons:\n  {A}:\n    emails:\n      - someone@example.com\n"),
            format!("coupons:\n  {}:\n    active: true\n", "1".repeat(64)),
            "coupons:\n  NAIF2026:\n    active: true\n".to_string(),
            "coupons: []\n".to_string(),
            "- 1\n".to_string(),
        ] {
            assert!(Registry::parse(&unread).is_err(), "{unread}");
        }
    }

    #[test]
    fn redeemable_as_config_coupon() {
        let mut coupon = Coupon {
            code: A.into(),
            active: true,
            emails: vec![digest("Owner@Example.com")],
            bonus_credits: 0,
            unlimited: Some(false),
            expires_at: Some(1_000),
            ..Coupon::plain(A)
        };
        let at = |secs| UNIX_EPOCH + Duration::from_secs(secs);
        assert!(coupon.redeemable(at(999)));
        assert!(!coupon.redeemable(at(1_000)));
        coupon.expires_at = None;
        assert!(coupon.redeemable(at(5_000)));
        assert!(coupon.allowed_for("owner@example.com"));
        assert!(!coupon.allowed_for("other@example.com"));
        coupon.active = false;
        assert!(!coupon.redeemable(at(0)));
        assert_eq!(parse_time("1970-01-02"), Some(86_400));
        assert_eq!(parse_time("2024-02-29T23:59:59"), Some(1_709_251_199));
        assert_eq!(parse_time("2023-02-29"), None);
    }

    /// The Rails lines this unit copies: change them together.
    #[test]
    fn copies_what_rails_declares() {
        let root = Path::new(crate::original::ROOT);
        let read = |path: &str| std::fs::read_to_string(root.join(path)).expect("the Rails source");
        let controller = read("packs/accounts/app/controllers/profiles_controller.rb");
        for line in [
            "rate_limit_per_user to: 5, within: 10.minutes, only: :redeem_coupon, name: \"coupon\"",
            "code = params[:code].to_s.strip",
            "redirect_to profile_path, alert: t(\"coupons.code_required\") and return",
            "coupon = CouponService.redeem(current_user, code)",
            "redirect_to profile_path, notice: t(\"coupons.redeemed_success\")",
            "redirect_to profile_path, alert: t(\"coupons.already_redeemed\")",
            "redirect_to profile_path, alert: t(\"coupons.invalid_or_expired\")",
        ] {
            assert!(controller.contains(line), "profiles_controller.rb: {line}");
        }
        let service = read("packs/accounts/app/services/coupon_service.rb");
        for line in [
            "raise InvalidCouponError.new(:invalid_or_expired) unless coupon&.redeemable?",
            "raise InvalidCouponError.new(:invalid_or_expired) unless coupon.allowed_for?(user)",
            "if CouponRedemptionStore.redeemed?(user.id, coupon.code)",
            "CouponRedemptionStore.redeem!(user.id, coupon.code)",
            "reason: \"coupon\", key: \"coupon:#{coupon.code}:#{user.id}\",",
            "metadata: { coupon: coupon.code })",
        ] {
            assert!(service.contains(line), "coupon_service.rb: {line}");
        }
        let store = read("packs/accounts/app/services/coupon_redemption_store.rb");
        for line in [
            "\"coupon:redemptions:#{code}\"",
            "redis.sismember(key(code), user_id.to_s)",
            "redis.sadd(key(code), user_id.to_s)",
            "return true if redeemed?(user_id, normalized)",
            "Redis.new(url: ENV.fetch(\"REDIS_URL\", \"redis://localhost:6379/1\"))",
        ] {
            assert!(store.contains(line), "coupon_redemption_store.rb: {line}");
        }
        let limit = read("app/controllers/concerns/user_rate_limit.rb");
        assert!(limit.contains("by: -> { current_user&.id || request.remote_ip }, with: with"));
        assert!(limit.contains("redirect_back fallback_location: root_path, alert: message"));
        let registry = read("packs/accounts/app/services/coupon_registry.rb");
        assert!(registry.contains("Digest::SHA256.hexdigest(code.to_s.strip.upcase).upcase"));
        assert!(
            registry
                .contains("Rails.root.join(ENV.fetch(\"COUPONS_FILE\", \"config/coupons.yml\"))")
        );
    }
}
