//! The POSTs that start AI work (Phase 4b), for a signed-in user, with every effect Rails has
//! before its Sidekiq worker takes over: the `rate_limit_per_user` counter in Solid Cache
//! (`effects::solid_cache`), `refuse_when_ai_busy` (`AiCircuit.busy?`: the breaker's Solid Cache
//! entry, then the length of the job's Sidekiq queue), `Billing::UsageGate` (`charge`: the free
//! counters under the user's row lock, the coupons' bonuses and `unlimited`, then credits from
//! the wallet while billing is on, refunded exactly as Rails refunds them), the rows, and the job
//! JSON in Redis (`effects::sidekiq::NativeJob`), so Rails' worker calls the AI provider as if
//! Rails had enqueued it.
//!
//! What every one of them shares, decided before the first write (from the first write on Rust
//! answers, as Rails would):
//! - who: a write `units::writes` reads (session, CSRF, JSON or form body), `track_event`
//!   through `effects::posthog` (consent with no client Rust can send with: Rails answers while it
//!   is there, else the event is skipped), an incoming trace continued into the job, and what
//!   billing knows about the user (`charge::Payer`: `Billing.enabled_for?`, the coupons redeemed
//!   in `CouponRedemptionStore` and allowed for them);
//! - where a refusal goes: `render_rate_limited` and `render_ai_busy` answer 429 JSON for a JSON
//!   request and `redirect_back(fallback_location: root_path)` otherwise (a bare `fetch` sends
//!   `*/*`): no `Referer` is `/`, a `Referer` on the request's own base URL is itself, any other
//!   goes to Rails;
//! - `AiCircuit.busy?`, read before the counter: an expired breaker entry is deleted after the
//!   counter, as `Store#read` deletes it; an entry Rust cannot read, or Redis not answering
//!   `LLEN`, sends the request to Rails.
//!
//! The jobs carry sentry-sidekiq's `trace_propagation_headers` for the trace Rails would start for
//! the request (`effects::sentry`), with or without `SENTRY_DSN`, as the email code's do.

pub mod apply;
pub mod charge;
pub mod coach;
pub mod coach_resume;
pub mod cv_analysis;
pub mod cv_import;
pub mod generation_writes;
pub mod generations;
pub mod linkedin_import;
pub mod translations;
pub mod uploads;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use serde_json::json;

use super::ai_tools::Coupons;
use super::buy::coupon::Registry;
use super::html::{Format, Site, Visit};
use super::resume_edit::Flag;
use super::writes::Write;
use crate::effects::pg::Databases;
use crate::effects::sentry::Sentry;
use crate::effects::sidekiq::Redis;
use crate::effects::solid_cache::{self, Read, namespaced};
use crate::rails_session::{self, PgUsers, SessionUser};
use crate::units::account::usage as account_usage;
use charge::Payer;

/// A job's `trace_propagation_headers` (`effects::sentry`).
type Trace = serde_json::Map<String, serde_json::Value>;

/// `Rails.env`: the cache's namespace (config/cache.yml).
const RAILS_ENV: &str = "production";
/// `AiCircuit::OPEN_KEY`.
const OPEN_KEY: &str = "ai_circuit:open_until";
/// `AiCircuit::OPEN_FOR`, the `Retry-After` of `render_ai_busy`.
const RETRY_AFTER: &str = "60";
/// `AiCircuit::DEFAULT_QUEUE_LIMIT`.
const DEFAULT_QUEUE_LIMIT: i64 = 200;

/// The texts the refusals print, checked at start for both locales.
const TEXTS: [&str; 2] = ["ux_i18n.rate_limited", "ux_i18n.ai_busy"];

/// What the AI write units load at start.
pub struct AiWrites {
    site: Arc<Site>,
    users: PgUsers,
    db: Databases,
    redis: Redis,
    sentry: Sentry,
    /// config/coupons.yml (or `COUPONS_FILE`) as `CouponRegistry` reads it, and the redemptions'
    /// Redis (`REDIS_URL`, default database 1). `Err` when Rust cannot read the file as Psych
    /// does: then a user who redeemed a coupon goes to Rails (`coupons` tells who).
    registry: Result<Registry, String>,
    coupon_redis: Redis,
    coupons: Coupons,
    billing: Flag,
    /// `Billing::SIGNUP_BONUS`.
    signup_bonus: i32,
    /// `AiModel.default`: `ENV.fetch("AI_MODEL", "gpt-4.1-mini")`.
    ai_model: String,
    /// `AiCircuit.queue_limit`: `ENV.fetch("AI_QUEUE_LIMIT", 200).to_i`.
    queue_limit: i64,
    /// public/500.html, what Rails sends when an HTML action raises.
    error_page: axum::body::Bytes,
    /// `CvGeneratorJob` as `regenerate` runs it in the request, `Err` (that regenerate stays in
    /// Rails) when Rust cannot run it as Rails does.
    inline: Result<crate::worker::generation::Inline, String>,
}

impl AiWrites {
    /// `Err` (the units stay off) when Rails would not run as this port assumes: another
    /// `RAILS_ENV` (another cache), a Redis URL Rust does not speak, Sentry with a DSN, a blank
    /// `AI_MODEL` (the rows' validation would fail), a missing text.
    pub fn load(
        root: &Path,
        site: Arc<Site>,
        users: PgUsers,
        db: Databases,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, String> {
        let rails_env = env("RAILS_ENV").unwrap_or_default();
        if rails_env != RAILS_ENV {
            return Err(format!(
                "RAILS_ENV is {rails_env:?}: the rate limits count in production's Solid Cache"
            ));
        }
        let redis = Redis::from_env(&env)?;
        let sentry = Sentry::from_env(&env)?;
        let ai_model = env("AI_MODEL").unwrap_or_else(|| "gpt-4.1-mini".into());
        if ai_model.chars().all(char::is_whitespace) {
            return Err("AI_MODEL is blank: Rails refuses every row".into());
        }
        let queue_limit = match env("AI_QUEUE_LIMIT") {
            None => DEFAULT_QUEUE_LIMIT,
            Some(text) => ruby_to_i(&text).ok_or_else(|| format!("AI_QUEUE_LIMIT {text:?}"))?,
        };
        for locale in ["ar", "en"] {
            let texts = TEXTS
                .iter()
                .chain(&translations::TEXTS)
                .chain(&generations::TEXTS)
                .chain(&generations::inline::TEXTS)
                .chain(&cv_import::TEXTS)
                .chain(&cv_analysis::TEXTS);
            for key in texts {
                site.views.text_with(locale, key, &[("max", "5".into())])?;
            }
        }
        let path = root.join("public/500.html");
        let error_page = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let inline = crate::worker::generation::Inline::load(root, &env, db.cache().clone());
        if let Err(why) = &inline {
            eprintln!("front door: a regenerate with a free use stays in Rails: {why}");
        }
        Ok(Self {
            inline,
            error_page: axum::body::Bytes::from(error_page),
            registry: Registry::load(root, env("COUPONS_FILE").as_deref()),
            coupon_redis: Redis::from_env_or(&env, "redis://localhost:6379/1")?,
            coupons: Coupons::load(root, env("REDIS_URL"))?,
            billing: Flag::load(&env, "BILLING"),
            signup_bonus: crate::units::billing::signup_bonus(
                env("SIGNUP_BONUS_CREDITS").as_deref(),
            )?,
            site,
            users,
            db,
            redis,
            sentry,
            ai_model,
            queue_limit,
        })
    }

    /// The job's sentry-sidekiq `trace_propagation_headers`, for the trace Rails would start for
    /// this request (`effects::sentry`). `None` when Rust cannot tell the sampler's answer.
    fn trace(&self, headers: &HeaderMap) -> Option<Trace> {
        Some(self.sentry.request(headers)?.trace_propagation_headers())
    }

    /// The signed-in user, as Devise finds them, with what billing knows about them
    /// (`Billing.enabled_for?`, the coupons they redeemed). `None` sends the request to Rails:
    /// an email whose `downcase` Ruby and Rust might read apart while Rails is there, Redis or
    /// the database failing. With consent but no PostHog client Rust can send with
    /// (`Analytics::Unknown`): Rails answers while it is there; with no Rails, the event is
    /// skipped, as `track_event` skips it when PostHog cannot take it.
    async fn user(&self, write: &mut Write, switch: &str) -> Option<Member> {
        let no_rails = crate::units::not_found::no_original();
        if write.analytics.unknown() {
            if !no_rails {
                return None;
            }
            write.analytics = crate::effects::posthog::Analytics::Off;
        }
        let user = self
            .users
            .session_user(&write.user)
            .await
            .map_err(|why| eprintln!("front door: {switch}: finding the user: {why}"))
            .ok()??;
        write.visit.sign_in_as(user.id, &user.locale).await?;
        let billing = match self.billing.off_for(&user.email) {
            Some(off) => !off,
            None if no_rails => self.billing.on_for(&user.email),
            None => return None,
        };
        let payer = match &self.registry {
            Ok(registry) => {
                let coupons =
                    account_usage::redeemed(registry, &self.coupon_redis, user.id, &user.email)
                        .await
                        .map_err(|why| eprintln!("front door: {switch}: coupons: {why}"))
                        .ok()?;
                Payer::new(user.id, billing, &coupons)
            }
            Err(_) => {
                let redeemed = self
                    .coupons
                    .any_redeemed(user.id)
                    .await
                    .map_err(|why| eprintln!("front door: {switch}: coupons: {why}"))
                    .ok()?;
                if redeemed {
                    return None;
                }
                Payer::new(user.id, billing, &[])
            }
        };
        Some(Member { user, payer })
    }

    /// `AiCircuit.busy?(queue:)`, read: `Some(state)`, or `None` (Rails answers) when the breaker's
    /// entry or the queue cannot be read.
    async fn busy(&self, queue: &str, now: SystemTime, switch: &str) -> Option<Busy> {
        let key = namespaced(RAILS_ENV, OPEN_KEY)?;
        let entry = solid_cache::read(self.db.cache(), &key, now)
            .await
            .map_err(|why| eprintln!("front door: {switch}: AiCircuit: {why}"))
            .ok()?;
        let expired = match entry {
            Read::Live => {
                return Some(Busy {
                    busy: true,
                    expired: None,
                });
            }
            Read::Unknown => return None,
            Read::Missing => None,
            Read::Expired => Some(key),
        };
        let size = self
            .redis
            .queue_size(queue)
            .await
            .map_err(|why| eprintln!("front door: {switch}: queue size: {why}"))
            .ok()?;
        Some(Busy {
            busy: size > self.queue_limit,
            expired,
        })
    }

    /// `rate_limit` then `refuse_when_ai_busy`, the first writes: the counter (`None` when its
    /// entry holds what Rust cannot read: nothing written, Rails answers), then the expired
    /// breaker entry deleted. `Some(Err(answer))` when Rails would refuse here.
    async fn gate(
        &self,
        visit: Visit,
        refusal: &Refusal,
        throttle: &Throttle,
        user_id: i64,
        busy: &Busy,
        switch: &str,
    ) -> Option<Result<Visit, Response>> {
        let now = SystemTime::now();
        let key = namespaced(
            RAILS_ENV,
            &format!(
                "rate-limit:{}:{}:{user_id}",
                throttle.controller_path, throttle.name
            ),
        )?;
        let count = async {
            let mut tx = self.db.cache().begin().await?;
            let count = solid_cache::increment(&mut tx, &key, throttle.within, now).await?;
            match count {
                Some(_) => {
                    tx.commit().await?;
                    solid_cache::track_writes(self.db.cache(), 1);
                }
                None => tx.rollback().await?,
            }
            Ok::<_, sqlx::Error>(count)
        }
        .await
        .map_err(|why| eprintln!("front door: {switch}: rate limit: {why}"))
        .ok()??;
        if count > throttle.to {
            return Some(Err(self.refuse(
                visit,
                refusal,
                "ux_i18n.rate_limited",
                false,
            )?));
        }
        if let Some(expired) = &busy.expired
            && let Err(why) = solid_cache::delete(self.db.cache(), expired).await
        {
            // `Store#read` rescues a failed delete (`failsafe`) and carries on.
            eprintln!("front door: {switch}: AiCircuit: deleting the expired entry: {why}");
        }
        if busy.busy {
            return Some(Err(self.refuse(visit, refusal, "ux_i18n.ai_busy", true)?));
        }
        Some(Ok(visit))
    }

    /// `render_rate_limited` or `render_ai_busy` (with `Retry-After`).
    fn refuse(
        &self,
        mut visit: Visit,
        refusal: &Refusal,
        key: &str,
        retry_after: bool,
    ) -> Option<Response> {
        let message = self.site.views.text(visit.locale, key).ok()?;
        let mut response = match refusal {
            Refusal::Json => {
                let body = rails_session::as_json_encode(&json!({ "error": message }));
                visit.respond_json_status(&self.site, body, StatusCode::TOO_MANY_REQUESTS)?
            }
            Refusal::Back(location) => {
                visit.set_flash("alert", message);
                visit.redirect(&self.site, location)?
            }
        };
        if retry_after {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static(RETRY_AFTER));
        }
        Some(response)
    }

    /// `RecordNotFound` raised in an action (`set_cv_generation`, a résumé that is not the
    /// user's): public/404.html, or PublicExceptions' JSON for a JSON request. Only with no Rails
    /// behind the front door (`SEERA_ORIGINAL=none`); `None` leaves it to Rails.
    fn record_not_found(&self, visit: &Visit) -> Option<Response> {
        if !crate::units::not_found::no_original() {
            return None;
        }
        if visit.format == crate::units::html::Format::Json {
            return Some(crate::units::not_found::json_not_found(
                false,
                Some(visit.request_id()),
                visit.started(),
            ));
        }
        let pages = crate::units::not_found::pages()?;
        Some(crate::units::html::not_found(
            pages.page(visit),
            false,
            Some(visit.request_id()),
            visit.started(),
        ))
    }

    /// `render json: body, status:` (with the ETag of a 200 or 201).
    fn json(&self, visit: Visit, body: &serde_json::Value, status: StatusCode) -> Option<Response> {
        let body = rails_session::as_json_encode(body);
        if status == StatusCode::OK {
            visit.respond_json(&self.site, body)
        } else {
            visit.respond_json_status(&self.site, body, status)
        }
    }
}

/// The signed-in user an AI request is served for, and what billing knows about them.
pub struct Member {
    pub user: SessionUser,
    pub payer: Payer,
}

impl std::ops::Deref for Member {
    type Target = SessionUser;

    fn deref(&self) -> &SessionUser {
        &self.user
    }
}

/// What `AiCircuit.busy?` read: the answer, and the expired breaker entry `Store#read` deletes.
struct Busy {
    busy: bool,
    expired: Option<String>,
}

impl Busy {
    /// A `before_action` halted the chain before `refuse_when_ai_busy`: nothing read.
    fn unread() -> Self {
        Self {
            busy: false,
            expired: None,
        }
    }
}

/// One `rate_limit_per_user`: `rate-limit:<controller_path>:<name>:<user id>`, `to` per `within`.
struct Throttle {
    controller_path: &'static str,
    name: &'static str,
    to: i64,
    within: Duration,
}

/// How `render_rate_limited` and `render_ai_busy` answer this request.
enum Refusal {
    /// `request.format.json?`: 429 JSON.
    Json,
    /// `redirect_back(fallback_location: root_path, alert:)` to this absolute URL.
    Back(String),
}

impl Refusal {
    /// `None` when Rails' redirect could go elsewhere than Rust can tell (a `Referer` on another
    /// host or with characters Rails might refuse in a `Location`).
    fn read(visit: &Visit, headers: &HeaderMap, base_url: &str) -> Option<Self> {
        if visit.format == Format::Json {
            return Some(Self::Json);
        }
        // With no Rails, `redirect_back` as `units::buy` reads it: the `Referer` on the request's
        // host (`_url_host_allowed?`), else `/`.
        if crate::units::not_found::no_original() {
            return crate::units::buy::back_location(headers, base_url).map(Self::Back);
        }
        let mut referers = headers.get_all(header::REFERER).iter();
        match (referers.next(), referers.next()) {
            (None, _) => Some(Self::Back(format!("{base_url}/"))),
            (Some(referer), None) => {
                let referer = referer.to_str().ok()?;
                let path = referer.strip_prefix(base_url)?;
                let plain = path.starts_with('/')
                    && !path.starts_with("//")
                    && path
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"/-._~?=&%+:@!$'()*,;".contains(&b));
                plain.then(|| Self::Back(referer.to_string()))
            }
            _ => None,
        }
    }
}

/// A `UsageGate` kind with a free allowance Rust takes (`UserUsageLimits::COUNTERS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Usage {
    SummaryTranslation,
    JobsTranslation,
    JobBasedGeneration,
    /// CV analysis, CV import and LinkedIn import's shared allowance.
    DocumentAi,
}

impl Usage {
    /// `BASE_*` for a user with no coupon.
    fn base(self) -> i64 {
        match self {
            Self::SummaryTranslation | Self::JobsTranslation => 5,
            Self::JobBasedGeneration | Self::DocumentAi => 20,
        }
    }

    /// `*_used`: the counter and the legacy count of completed rows.
    fn used_sql(self) -> &'static str {
        match self {
            Self::SummaryTranslation => {
                "SELECT u.\"summary_translations_count\", (SELECT COUNT(*) FROM \"ai_translations\" \
                 WHERE \"ai_translations\".\"user_id\" = u.id \
                 AND (metadata->>'professional_summary' = 'true') \
                 AND \"ai_translations\".\"status\" = 'completed') FROM \"users\" u WHERE u.id = $1"
            }
            Self::JobsTranslation => {
                "SELECT u.\"jobs_translations_count\", (SELECT COUNT(*) FROM \"ai_translations\" \
                 WHERE \"ai_translations\".\"user_id\" = u.id \
                 AND (metadata->>'job_descriptions' = 'true') \
                 AND \"ai_translations\".\"status\" = 'completed') FROM \"users\" u WHERE u.id = $1"
            }
            Self::JobBasedGeneration => {
                "SELECT u.\"job_based_generations_count\", (SELECT COUNT(*) FROM \"cv_generations\" \
                 WHERE \"cv_generations\".\"user_id\" = u.id \
                 AND (metadata->>'source' = 'job_description') \
                 AND \"cv_generations\".\"status\" = 'completed') FROM \"users\" u WHERE u.id = $1"
            }
            // `document_ai_used` is the counter alone: the higher of it and itself.
            Self::DocumentAi => {
                "SELECT u.\"document_ai_count\", u.\"document_ai_count\"::bigint FROM \"users\" u \
                 WHERE u.id = $1"
            }
        }
    }

    /// `increment!(column)`: `update_counters`, no `updated_at`.
    fn increment_sql(self) -> &'static str {
        match self {
            Self::SummaryTranslation => {
                "UPDATE \"users\" SET \"summary_translations_count\" = \
                 COALESCE(\"summary_translations_count\", 0) + $1 WHERE \"users\".\"id\" = $2"
            }
            Self::JobsTranslation => {
                "UPDATE \"users\" SET \"jobs_translations_count\" = \
                 COALESCE(\"jobs_translations_count\", 0) + $1 WHERE \"users\".\"id\" = $2"
            }
            Self::JobBasedGeneration => {
                "UPDATE \"users\" SET \"job_based_generations_count\" = \
                 COALESCE(\"job_based_generations_count\", 0) + $1 WHERE \"users\".\"id\" = $2"
            }
            Self::DocumentAi => {
                "UPDATE \"users\" SET \"document_ai_count\" = \
                 COALESCE(\"document_ai_count\", 0) + $1 WHERE \"users\".\"id\" = $2"
            }
        }
    }
}

/// Ruby's `String#to_i` for what Rust reads the same: optional leading white space, a sign and
/// digits (`_` between them), then anything. `None` past `i64`.
fn ruby_to_i(text: &str) -> Option<i64> {
    let text = text.trim_start_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r']);
    let (negative, rest) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    let mut value: i64 = 0;
    let mut previous_digit = false;
    for b in rest.bytes() {
        match b {
            b'0'..=b'9' => {
                value = value.checked_mul(10)?.checked_add(i64::from(b - b'0'))?;
                previous_digit = true;
            }
            b'_' if previous_digit => previous_digit = false,
            _ => break,
        }
    }
    Some(if negative { -value } else { value })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_i_as_ruby() {
        for (text, ruby) in [
            ("200", 200),
            (" 50x", 50),
            ("", 0),
            ("abc", 0),
            ("-3", -3),
            ("1_000", 1000),
            ("1__0", 1),
        ] {
            assert_eq!(ruby_to_i(text), Some(ruby), "{text:?}");
        }
    }
}
