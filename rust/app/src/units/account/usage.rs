//! `UserUsageLimits` (packs/accounts): the free allowances, what is used and what is left, with
//! the bonuses of the coupons the user redeemed (`CouponRedemptionStore`'s Redis sets, read for
//! every coupon of the registry, as `redeemed_codes_for` does) and that are allowed for them.

use serde_json::{Map, Value as Json};
use sqlx::PgPool;

use crate::effects::sidekiq::Redis;
use crate::units::buy::coupon::{Coupon, Registry};

/// `UserUsageLimits::BASE_SUMMARY_TRANSLATIONS`, `BASE_JOBS_TRANSLATIONS`,
/// `BASE_JOB_BASED_GENERATIONS`.
pub const BASE_SUMMARY_TRANSLATIONS: i64 = 5;
pub const BASE_JOBS_TRANSLATIONS: i64 = 5;
pub const BASE_JOB_BASED_GENERATIONS: i64 = 20;

/// What the allowances read about one user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Usage {
    /// `unlimited?`.
    pub unlimited: bool,
    pub summary_used: i64,
    pub jobs_used: i64,
    pub job_based_used: i64,
    pub document_ai_used: i64,
    /// The coupons' bonuses (`coupon_bonus`).
    pub bonus_summary: i64,
    pub bonus_jobs: i64,
    pub bonus_job_based: i64,
    /// `@user.ai_translations.count`.
    pub translations: i64,
}

/// The counters and the legacy counts (`[counter, completed rows].max` for each kind), and the
/// user's translations.
const COUNTS_SQL: &str = "SELECT u.summary_translations_count, u.jobs_translations_count, \
     u.job_based_generations_count, u.document_ai_count, \
     (SELECT COUNT(*) FROM ai_translations WHERE user_id = u.id \
      AND (metadata->>'professional_summary' = 'true') AND status = 'completed'), \
     (SELECT COUNT(*) FROM ai_translations WHERE user_id = u.id \
      AND (metadata->>'job_descriptions' = 'true') AND status = 'completed'), \
     (SELECT COUNT(*) FROM cv_generations WHERE user_id = u.id \
      AND (metadata->>'source' = 'job_description') AND status = 'completed'), \
     (SELECT COUNT(*) FROM ai_translations WHERE user_id = u.id) \
     FROM users u WHERE u.id = $1";

/// The four counters, the three legacy counts and the translations (`COUNTS_SQL`).
type CountsRow = (i32, i32, i32, i32, i64, i64, i64, i64);

/// `redeemed_coupons`: the registry's coupons the user redeemed (`SISMEMBER
/// coupon:redemptions:<code> <id>`, one each, in the registry's order) and that are allowed for
/// them. `Err` for an email that is not ASCII while Rails is behind the front door (with no Rails,
/// `coupon::digest` upper-cases it as Ruby does), or Redis failing.
pub async fn redeemed<'a>(
    registry: &'a Registry,
    redis: &Redis,
    user_id: i64,
    email: &str,
) -> Result<Vec<&'a Coupon>, String> {
    let coupons = registry.coupons();
    if coupons.is_empty() {
        return Ok(Vec::new());
    }
    if !email.is_ascii() && !crate::units::not_found::no_original() {
        return Err("an email that is not ASCII".into());
    }
    let member = user_id.to_string();
    let keys: Vec<String> = coupons
        .iter()
        .map(|c| format!("coupon:redemptions:{}", c.code))
        .collect();
    let commands: Vec<Vec<&[u8]>> = keys
        .iter()
        .map(|key| vec![b"SISMEMBER".as_slice(), key.as_bytes(), member.as_bytes()])
        .collect();
    let members = redis.integers(&commands).await?;
    Ok(coupons
        .iter()
        .zip(members)
        .filter(|(_, member)| *member == 1)
        .filter_map(|(coupon, _)| {
            // `CouponRegistry.all.find { |c| c.code == code && c.allowed_for?(@user) }`.
            coupons
                .iter()
                .find(|c| c.code == coupon.code && c.allowed_for(email))
        })
        .collect())
}

impl Usage {
    /// The user's usage, or `Ok(None)` when the user is gone.
    pub async fn load(
        pool: &PgPool,
        registry: &Registry,
        redis: &Redis,
        user_id: i64,
        email: &str,
    ) -> Result<Option<Self>, String> {
        let coupons = redeemed(registry, redis, user_id, email).await?;
        let row: Option<CountsRow> = sqlx::query_as(COUNTS_SQL)
            .bind(user_id)
            .fetch_optional(pool)
            .await
            .map_err(|e| e.to_string())?;
        let Some((summary, jobs, job_based, document_ai, summary_rows, jobs_rows, job_rows, all)) =
            row
        else {
            return Ok(None);
        };
        let sum = |field: fn(&Coupon) -> i64| coupons.iter().map(|c| field(c)).sum::<i64>();
        Ok(Some(Self {
            unlimited: coupons.iter().any(|c| c.unlimited == Some(true)),
            summary_used: i64::from(summary).max(summary_rows),
            jobs_used: i64::from(jobs).max(jobs_rows),
            job_based_used: i64::from(job_based).max(job_rows),
            document_ai_used: i64::from(document_ai),
            bonus_summary: sum(|c| c.bonus_summary_translations),
            bonus_jobs: sum(|c| c.bonus_jobs_translations),
            bonus_job_based: sum(|c| c.bonus_job_based_generations),
            translations: all,
        }))
    }

    fn limited(&self, value: i64) -> Option<i64> {
        (!self.unlimited).then_some(value)
    }

    pub fn max_summary(&self) -> Option<i64> {
        self.limited(BASE_SUMMARY_TRANSLATIONS + self.bonus_summary)
    }

    pub fn max_jobs(&self) -> Option<i64> {
        self.limited(BASE_JOBS_TRANSLATIONS + self.bonus_jobs)
    }

    pub fn max_job_based(&self) -> Option<i64> {
        self.limited(BASE_JOB_BASED_GENERATIONS + self.bonus_job_based)
    }

    pub fn remaining_summary(&self) -> Option<i64> {
        self.max_summary()
            .map(|max| (max - self.summary_used).max(0))
    }

    pub fn remaining_jobs(&self) -> Option<i64> {
        self.max_jobs().map(|max| (max - self.jobs_used).max(0))
    }

    pub fn remaining_job_based(&self) -> Option<i64> {
        self.max_job_based()
            .map(|max| (max - self.job_based_used).max(0))
    }

    /// `can_translate_summary?`.
    pub fn summary_free(&self) -> bool {
        self.unlimited || self.remaining_summary().is_some_and(|n| n > 0)
    }

    /// `can_translate_jobs?`.
    pub fn jobs_free(&self) -> bool {
        self.unlimited || self.remaining_jobs().is_some_and(|n| n > 0)
    }

    /// `UserUsageLimits#as_json`, in its order.
    pub fn as_json(&self) -> Map<String, Json> {
        let opt = |value: Option<i64>| value.map_or(Json::Null, Json::from);
        let mut out = Map::new();
        out.insert("unlimited".into(), self.unlimited.into());
        out.insert("max_summary".into(), opt(self.max_summary()));
        out.insert("used_summary".into(), self.summary_used.into());
        out.insert("remaining_summary".into(), opt(self.remaining_summary()));
        out.insert("max_jobs".into(), opt(self.max_jobs()));
        out.insert("used_jobs".into(), self.jobs_used.into());
        out.insert("remaining_jobs".into(), opt(self.remaining_jobs()));
        out.insert("max_job_based".into(), opt(self.max_job_based()));
        out.insert("used_job_based".into(), self.job_based_used.into());
        out.insert(
            "remaining_job_based".into(),
            opt(self.remaining_job_based()),
        );
        out.insert(
            "max".into(),
            opt(self.max_summary().zip(self.max_jobs()).map(|(a, b)| a + b)),
        );
        out.insert("used".into(), self.translations.into());
        out.insert(
            "remaining".into(),
            opt(self
                .remaining_summary()
                .zip(self.remaining_jobs())
                .map(|(a, b)| a + b)),
        );
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage() -> Usage {
        Usage {
            unlimited: false,
            summary_used: 7,
            jobs_used: 2,
            job_based_used: 3,
            document_ai_used: 25,
            bonus_summary: 0,
            bonus_jobs: 0,
            bonus_job_based: 0,
            translations: 9,
        }
    }

    #[test]
    fn as_json_as_user_usage_limits() {
        let json = Json::Object(usage().as_json()).to_string();
        assert_eq!(
            json,
            r#"{"unlimited":false,"max_summary":5,"used_summary":7,"remaining_summary":0,"max_jobs":5,"used_jobs":2,"remaining_jobs":3,"max_job_based":20,"used_job_based":3,"remaining_job_based":17,"max":10,"used":9,"remaining":3}"#
        );
        let unlimited = Usage {
            unlimited: true,
            ..usage()
        };
        assert_eq!(
            Json::Object(unlimited.as_json()).to_string(),
            r#"{"unlimited":true,"max_summary":null,"used_summary":7,"remaining_summary":null,"max_jobs":null,"used_jobs":2,"remaining_jobs":null,"max_job_based":null,"used_job_based":3,"remaining_job_based":null,"max":null,"used":9,"remaining":null}"#
        );
        assert!(unlimited.summary_free());
        assert!(!usage().summary_free());
        assert!(usage().jobs_free());
    }

    /// The Rails lines this copies: change them together.
    #[test]
    fn copies_what_rails_declares() {
        let root = std::path::Path::new(crate::original::ROOT);
        let source =
            std::fs::read_to_string(root.join("packs/accounts/app/services/user_usage_limits.rb"))
                .expect("the Rails source");
        for line in [
            "BASE_SUMMARY_TRANSLATIONS = 5",
            "BASE_JOBS_TRANSLATIONS = 5",
            "BASE_JOB_BASED_GENERATIONS = 20",
            "BASE_DOCUMENT_AI = 20",
            "BASE_SUMMARY_TRANSLATIONS + coupon_bonus(:bonus_summary_translations)",
            "BASE_JOBS_TRANSLATIONS + coupon_bonus(:bonus_jobs_translations)",
            "BASE_JOB_BASED_GENERATIONS + coupon_bonus(:bonus_job_based_generations)",
            ".where(\"metadata->>'source' = ?\", \"job_description\")",
            "max: unlimited? ? nil : max_summary_translations + max_jobs_translations,",
            "used: @user.ai_translations.count,",
            "remaining: unlimited? ? nil : remaining_summary_translations + remaining_jobs_translations",
            "CouponRegistry.all.find { |coupon| coupon.code == code && coupon.allowed_for?(@user) }",
        ] {
            assert!(source.contains(line), "user_usage_limits.rb: {line}");
        }
    }
}
