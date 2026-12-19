//! `Billing::UsageGate` and `UserUsageLimits` (packs/billing, packs/accounts) as the AI requests
//! use them, for every signed-in user: the free allowance first (the coupons' bonuses and
//! `unlimited` included), then, only while billing is on for the user (`Billing.enabled_for?`),
//! credits from the wallet; otherwise blocked.
//!
//! Every write is the one Rails makes, under the same row lock and in the same order:
//! - `consume!`: the user's row `FOR UPDATE`, the count again, the counter up by one
//!   (`increment!`, no `updated_at`).
//! - `allow!`: the ledger key `overage:<kind>:<user id>:<key>` looked up (`:credit` when it is
//!   there), `consume!`, then billing off is `:blocked`, else `Credits.spend!`:
//!   `ensure_signup_bonus!` (`signup_bonus:<id>`), then under the user's row lock the key again,
//!   the balance against the cost, and `credit_balance` down with a `credit_ledger_entries` row
//!   (reason `overage_<kind>`, metadata `kind` and `request_key`), as `units::billing::record`
//!   writes it.
//! - `refund!`: the charge found by key and user, then `grant!` of its amount back under
//!   `refund:<ledger key>` (reason `refund`, metadata `kind` and `refunded_entry_id`). Both
//!   idempotent: a second call finds the key and writes nothing.

use serde_json::{Map, Value as Json, json};
use sqlx::{PgConnection, PgPool};
use std::time::SystemTime;

use super::Usage;
use crate::units::billing::{self, Recorded};
use crate::units::buy::coupon::Coupon;

/// What billing knows about the signed-in user, read once per request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Payer {
    pub id: i64,
    /// `Billing.enabled_for?(user)`.
    pub billing: bool,
    /// `usage_limits.unlimited?` and `unlimited_coach?`.
    pub unlimited: bool,
    pub unlimited_coach: bool,
    /// `coupon_bonus(:bonus_summary_translations)`, `:bonus_jobs_translations`,
    /// `:bonus_job_based_generations`.
    pub bonus_summary: i64,
    pub bonus_jobs: i64,
    pub bonus_job_based: i64,
}

impl Payer {
    /// The user's payer from `redeemed_coupons` (the registry's coupons the user redeemed and that
    /// are allowed for them).
    pub fn new(id: i64, billing: bool, coupons: &[&Coupon]) -> Self {
        let sum = |field: fn(&Coupon) -> i64| coupons.iter().map(|c| field(c)).sum::<i64>();
        Self {
            id,
            billing,
            unlimited: coupons.iter().any(|c| c.unlimited == Some(true)),
            unlimited_coach: coupons.iter().any(|c| c.unlimited_coach),
            bonus_summary: sum(|c| c.bonus_summary_translations),
            bonus_jobs: sum(|c| c.bonus_jobs_translations),
            bonus_job_based: sum(|c| c.bonus_job_based_generations),
        }
    }

    /// `max_*` for the kind: `None` when unlimited (`max_document_ai` has no coupon bonus).
    pub fn max(&self, usage: Usage) -> Option<i64> {
        if self.unlimited {
            return None;
        }
        let bonus = match usage {
            Usage::SummaryTranslation => self.bonus_summary,
            Usage::JobsTranslation => self.bonus_jobs,
            Usage::JobBasedGeneration => self.bonus_job_based,
            Usage::DocumentAi => 0,
        };
        Some(usage.base() + bonus)
    }

    /// `max || "∞"`, as the limit texts print it.
    pub fn max_text(&self, usage: Usage) -> String {
        self.max(usage)
            .map_or_else(|| "∞".into(), |m| m.to_string())
    }

    /// `credits_upsell`: `upgrade_url` and `upgrade_label` while billing is on, else nothing.
    pub fn upsell(&self, label: impl FnOnce() -> Option<String>) -> Option<Map<String, Json>> {
        let mut out = Map::new();
        if self.billing {
            out.insert("upgrade_url".into(), json!("/credits"));
            out.insert("upgrade_label".into(), Json::String(label()?));
        }
        Some(out)
    }
}

impl Usage {
    /// The `UsageGate` kind.
    pub fn kind(self) -> &'static str {
        match self {
            Self::SummaryTranslation => "summary_translation",
            Self::JobsTranslation => "jobs_translation",
            Self::JobBasedGeneration => "job_based_generation",
            Self::DocumentAi => "document_ai",
        }
    }

    /// `UsageGate::COSTS`.
    pub fn cost(self) -> i32 {
        match self {
            Self::SummaryTranslation | Self::JobsTranslation => 1,
            Self::JobBasedGeneration => 3,
            Self::DocumentAi => 2,
        }
    }
}

/// `UsageGate.cost(:coach_message)`.
pub const COACH_MESSAGE_COST: i32 = 1;

/// What `allow!` returned. `Credit` carries `current_user.credit_balance` after it (what
/// `charge_json` prints).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Charge {
    Free,
    Credit { balance: i32 },
    Blocked,
}

/// `remaining_*` for the kind: `None` when unlimited; the max less the higher of the counter and
/// the completed rows, never below 0.
pub async fn remaining(pool: &PgPool, payer: &Payer, usage: Usage) -> Result<Option<i64>, String> {
    let Some(max) = payer.max(usage) else {
        return Ok(None);
    };
    let used = used(pool, payer.id, usage)
        .await
        .map_err(|e| e.to_string())?;
    Ok(Some((max - used).max(0)))
}

/// `free_available?(kind)`: unlimited, or a use left.
pub async fn free_available(pool: &PgPool, payer: &Payer, usage: Usage) -> Result<bool, String> {
    Ok(remaining(pool, payer, usage)
        .await?
        .is_none_or(|left| left > 0))
}

async fn used<'e>(
    conn: impl sqlx::PgExecutor<'e>,
    user_id: i64,
    usage: Usage,
) -> Result<i64, sqlx::Error> {
    let (counter, rows): (i32, i64) = sqlx::query_as(usage.used_sql())
        .bind(user_id)
        .fetch_one(conn)
        .await?;
    Ok(i64::from(counter).max(rows))
}

/// `UserUsageLimits#consume!(kind)`: under the user's row lock (`with_lock`), unlimited or the
/// count again, then the counter up by one. Whether the use was free.
pub async fn consume(pool: &PgPool, payer: &Payer, usage: Usage) -> Result<bool, String> {
    let result = async {
        let mut tx = pool.begin().await?;
        sqlx::query("SELECT 1 FROM \"users\" WHERE \"users\".\"id\" = $1 LIMIT 1 FOR UPDATE")
            .bind(payer.id)
            .execute(&mut *tx)
            .await?;
        let allowed = match payer.max(usage) {
            None => true,
            Some(max) => max - used(&mut *tx, payer.id, usage).await? > 0,
        };
        if allowed {
            sqlx::query(usage.increment_sql())
                .bind(1i32)
                .bind(payer.id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok::<_, sqlx::Error>(allowed)
    }
    .await;
    result.map_err(|e| e.to_string())
}

/// `SecureRandom.uuid`: version 4, lowercase, hyphenated.
pub fn uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// `"overage:#{kind}:#{user.id}:#{key}"`.
pub fn ledger_key(usage: Usage, user_id: i64, key: &str) -> String {
    format!("overage:{}:{user_id}:{key}", usage.kind())
}

/// `Billing::UsageGate.allow!(user, kind, key:)`.
pub async fn allow(
    pool: &PgPool,
    payer: &Payer,
    usage: Usage,
    key: &str,
    signup_bonus: i32,
) -> Result<Charge, String> {
    let ledger_key = ledger_key(usage, payer.id, key);
    let charged: Option<i32> = sqlx::query_scalar(
        "SELECT 1 AS one FROM \"credit_ledger_entries\" \
         WHERE \"credit_ledger_entries\".\"idempotency_key\" = $1 LIMIT 1",
    )
    .bind(&ledger_key)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    if charged.is_some() {
        return Ok(Charge::Credit {
            balance: balance_as_loaded(pool, payer.id).await?,
        });
    }
    if consume(pool, payer, usage).await? {
        return Ok(Charge::Free);
    }
    if !payer.billing {
        return Ok(Charge::Blocked);
    }
    let metadata = json!({ "kind": usage.kind(), "request_key": key }).to_string();
    let reason = format!("overage_{}", usage.kind());
    let spent = async {
        let mut tx = pool.begin().await?;
        let spent = spend(
            &mut tx,
            payer.id,
            usage.cost(),
            &reason,
            &ledger_key,
            &metadata,
            signup_bonus,
        )
        .await?;
        tx.commit().await?;
        Ok::<_, sqlx::Error>(spent)
    }
    .await
    .map_err(|e| e.to_string())?;
    Ok(match spent {
        Some(balance) => Charge::Credit { balance },
        None => Charge::Blocked,
    })
}

/// `users.credit_balance` as read now.
async fn balance_as_loaded(pool: &PgPool, user_id: i64) -> Result<i32, String> {
    sqlx::query_scalar("SELECT \"credit_balance\" FROM \"users\" WHERE \"users\".\"id\" = $1")
        .bind(user_id)
        .fetch_one(pool)
        .await
        .map_err(|e| e.to_string())
}

/// `Billing::Credits.spend!(user, amount, reason:, key:, metadata:)` inside the caller's
/// transaction (the coach's charge runs inside its chat lock; Rails' nested transactions join the
/// outer one): `ensure_signup_bonus!`, then the user's row locked, a repeated key is spent
/// already, a balance below the amount records nothing. `Some(balance after)` when spent (or spent
/// before), `None` when the balance is too low.
pub async fn spend(
    conn: &mut PgConnection,
    user_id: i64,
    amount: i32,
    reason: &str,
    key: &str,
    metadata: &str,
    signup_bonus: i32,
) -> Result<Option<i32>, sqlx::Error> {
    let now = SystemTime::now();
    if signup_bonus > 0 {
        let bonus_key = format!("signup_bonus:{user_id}");
        billing::record(
            &mut *conn,
            user_id,
            signup_bonus,
            "signup_bonus",
            &bonus_key,
            "{}",
            now,
        )
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
    }
    let balance: i32 = sqlx::query_scalar(
        "SELECT \"credit_balance\" FROM \"users\" WHERE \"users\".\"id\" = $1 LIMIT 1 FOR UPDATE",
    )
    .bind(user_id)
    .fetch_one(&mut *conn)
    .await?;
    let existing: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM credit_ledger_entries WHERE idempotency_key = $1 LIMIT 1",
    )
    .bind(key)
    .fetch_optional(&mut *conn)
    .await?;
    if existing.is_some() {
        return Ok(Some(balance));
    }
    if balance < amount {
        return Ok(None);
    }
    match billing::record(&mut *conn, user_id, -amount, reason, key, metadata, now).await? {
        Some(Recorded::Inserted) => Ok(Some(balance - amount)),
        Some(Recorded::Existing) => Ok(Some(balance)),
        None => Err(sqlx::Error::RowNotFound),
    }
}

/// `Billing::Credits.balance(user)`: `ensure_signup_bonus!`, then the balance read again.
pub async fn balance(pool: &PgPool, user_id: i64, signup_bonus: i32) -> Result<i32, String> {
    if signup_bonus > 0 {
        let result = async {
            let mut tx = pool.begin().await?;
            billing::record(
                &mut tx,
                user_id,
                signup_bonus,
                "signup_bonus",
                &format!("signup_bonus:{user_id}"),
                "{}",
                SystemTime::now(),
            )
            .await?
            .ok_or(sqlx::Error::RowNotFound)?;
            tx.commit().await
        }
        .await;
        result.map_err(|e| e.to_string())?;
    }
    balance_as_loaded(pool, user_id).await
}

/// `Billing::UsageGate.available?(user, kind)`: a free use left, or billing on and a balance (the
/// signup bonus granted first) that covers the cost.
pub async fn available(
    pool: &PgPool,
    payer: &Payer,
    usage: Usage,
    signup_bonus: i32,
) -> Result<bool, String> {
    if free_available(pool, payer, usage).await? {
        return Ok(true);
    }
    Ok(payer.billing && balance(pool, payer.id, signup_bonus).await? >= usage.cost())
}

/// `available?` read without writing: the balance as `balance` would find it (the signup bonus
/// counted when its entry is not there yet). For decisions taken before the rate limit's write.
pub async fn would_be_available(
    pool: &PgPool,
    payer: &Payer,
    usage: Usage,
    signup_bonus: i32,
) -> Result<bool, String> {
    if free_available(pool, payer, usage).await? {
        return Ok(true);
    }
    if !payer.billing {
        return Ok(false);
    }
    let (balance, granted): (i32, bool) = sqlx::query_as(
        "SELECT u.\"credit_balance\", EXISTS (SELECT 1 FROM \"credit_ledger_entries\" \
         WHERE \"idempotency_key\" = 'signup_bonus:' || u.id::text) FROM \"users\" u WHERE u.id = $1",
    )
    .bind(payer.id)
    .fetch_one(pool)
    .await
    .map_err(|e| e.to_string())?;
    let bonus = if signup_bonus > 0 && !granted {
        signup_bonus
    } else {
        0
    };
    Ok(i64::from(balance) + i64::from(bonus) >= i64::from(usage.cost()))
}

/// `Billing::UsageGate.refund!(user, kind, key:)`: the charge under the ledger key, given back
/// once. Whether a refund was made (or made before).
pub async fn refund(pool: &PgPool, user_id: i64, usage: Usage, key: &str) -> Result<bool, String> {
    let ledger_key = ledger_key(usage, user_id, key);
    let metadata = |charge_id: i64| json!({ "kind": usage.kind(), "refunded_entry_id": charge_id });
    give_back(pool, user_id, &ledger_key, metadata).await
}

/// The charge under `ledger_key` (the user's), granted back under `refund:<ledger key>`.
pub async fn give_back(
    pool: &PgPool,
    user_id: i64,
    ledger_key: &str,
    metadata: impl FnOnce(i64) -> Json,
) -> Result<bool, String> {
    let result = async {
        let charge: Option<(i64, i32)> = sqlx::query_as(
            "SELECT \"id\", \"amount\" FROM \"credit_ledger_entries\" \
             WHERE \"idempotency_key\" = $1 AND \"user_id\" = $2 LIMIT 1",
        )
        .bind(ledger_key)
        .bind(user_id)
        .fetch_optional(pool)
        .await?;
        let Some((charge_id, amount)) = charge else {
            return Ok(false);
        };
        // `grant!` raises unless the amount given back is positive.
        let amount = amount
            .checked_neg()
            .filter(|n| *n > 0)
            .ok_or_else(|| sqlx::Error::Protocol("amount must be positive".into()))?;
        let mut tx = pool.begin().await?;
        billing::record(
            &mut tx,
            user_id,
            amount,
            "refund",
            &format!("refund:{ledger_key}"),
            &metadata(charge_id).to_string(),
            SystemTime::now(),
        )
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
        tx.commit().await?;
        Ok::<_, sqlx::Error>(true)
    }
    .await;
    result.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payer() -> Payer {
        Payer {
            id: 7,
            billing: true,
            unlimited: false,
            unlimited_coach: false,
            bonus_summary: 3,
            bonus_jobs: 0,
            bonus_job_based: 5,
        }
    }

    #[test]
    fn maxes_as_user_usage_limits() {
        let p = payer();
        assert_eq!(p.max(Usage::SummaryTranslation), Some(8));
        assert_eq!(p.max(Usage::JobsTranslation), Some(5));
        assert_eq!(p.max(Usage::JobBasedGeneration), Some(25));
        assert_eq!(p.max(Usage::DocumentAi), Some(20));
        let unlimited = Payer {
            unlimited: true,
            ..payer()
        };
        assert_eq!(unlimited.max(Usage::DocumentAi), None);
        assert_eq!(unlimited.max_text(Usage::JobBasedGeneration), "∞");
        assert_eq!(p.max_text(Usage::JobBasedGeneration), "25");
    }

    #[test]
    fn keys_costs_and_upsell_as_usage_gate() {
        assert_eq!(
            ledger_key(Usage::DocumentAi, 7, "cv_import:3"),
            "overage:document_ai:7:cv_import:3"
        );
        let costs: Vec<i32> = [
            Usage::SummaryTranslation,
            Usage::JobsTranslation,
            Usage::JobBasedGeneration,
            Usage::DocumentAi,
        ]
        .iter()
        .map(|u| u.cost())
        .collect();
        assert_eq!(costs, [1, 1, 3, 2]);
        let on = payer().upsell(|| Some("Get more credits".into())).unwrap();
        assert_eq!(
            Json::Object(on).to_string(),
            r#"{"upgrade_url":"/credits","upgrade_label":"Get more credits"}"#
        );
        let off = Payer {
            billing: false,
            ..payer()
        };
        assert!(off.upsell(|| None).unwrap().is_empty());
    }

    #[test]
    fn copies_what_rails_declares() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let gate =
            std::fs::read_to_string(root.join("packs/billing/app/services/billing/usage_gate.rb"))
                .unwrap();
        for line in [
            "summary_translation: 1,",
            "jobs_translation: 1,",
            "document_ai: 2,",
            "job_based_generation: 3,",
            "coach_message: 1,",
            "\"overage:#{kind}:#{user.id}:#{key}\"",
            "return :credit if CreditLedgerEntry.exists?(idempotency_key: ledger_key)",
            "return :free if user.usage_limits.consume!(kind)",
            "return :blocked unless Billing.enabled_for?(user)",
            "metadata: { \"kind\" => kind.to_s, \"request_key\" => key.to_s })",
            "Credits.grant!(user, -charge.amount, reason: \"refund\", key: \"refund:#{ledger_key}\",",
            "metadata: { \"kind\" => kind.to_s, \"refunded_entry_id\" => charge.id })",
        ] {
            assert!(gate.contains(line), "usage_gate.rb no longer says {line:?}");
        }
        let credits =
            std::fs::read_to_string(root.join("packs/billing/app/services/billing/credits.rb"))
                .unwrap();
        for line in [
            "ensure_signup_bonus!(user)\n        user.with_lock do",
            "if CreditLedgerEntry.exists?(idempotency_key: key)",
            "elsif user.credit_balance < amount.to_i",
        ] {
            assert!(credits.contains(line), "credits.rb no longer says {line:?}");
        }
        let upsell =
            std::fs::read_to_string(root.join("packs/billing/app/controllers/credits_upsell.rb"))
                .unwrap();
        assert!(upsell.contains(
            "{ upgrade_url: credits_path, upgrade_label: t(\"ux_credits.get_credits\") }"
        ));
    }

    /// Against a database with the app's schema, when `RAILS_SESSION_TEST_DATABASE_URL` names one:
    /// a new user past the free allowance, charged, refunded and blocked as `UsageGate` does.
    #[tokio::test]
    async fn charges_and_refunds_on_a_database() {
        let Ok(url) = std::env::var("RAILS_SESSION_TEST_DATABASE_URL") else {
            eprintln!("RAILS_SESSION_TEST_DATABASE_URL not set: skipped");
            return;
        };
        let pool = PgPool::connect(&url).await.expect("the test database");
        let email = format!("charge-test-{}@example.com", uuid());
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO users (email, created_at, updated_at, job_based_generations_count, \
             credit_balance) VALUES ($1, now(), now(), 20, 0) RETURNING id",
        )
        .bind(&email)
        .fetch_one(&pool)
        .await
        .expect("a user");
        let payer = Payer {
            id,
            billing: true,
            unlimited: false,
            unlimited_coach: false,
            bonus_summary: 0,
            bonus_jobs: 0,
            bonus_job_based: 0,
        };
        let usage = Usage::JobBasedGeneration;
        let rows = || async {
            sqlx::query_as::<_, (i32, i32, String, String, String)>(
                "SELECT amount, balance_after, reason, idempotency_key, metadata::text \
                 FROM credit_ledger_entries WHERE user_id = $1 ORDER BY id",
            )
            .bind(id)
            .fetch_all(&pool)
            .await
            .unwrap()
        };
        assert!(would_be_available(&pool, &payer, usage, 10).await.unwrap());
        assert!(rows().await.is_empty(), "a peek writes nothing");
        assert!(available(&pool, &payer, usage, 10).await.unwrap());
        assert_eq!(
            allow(&pool, &payer, usage, "k1", 10).await.unwrap(),
            Charge::Credit { balance: 7 }
        );
        assert_eq!(
            allow(&pool, &payer, usage, "k1", 10).await.unwrap(),
            Charge::Credit { balance: 7 }
        );
        assert!(refund(&pool, id, usage, "k1").await.unwrap());
        assert!(refund(&pool, id, usage, "k1").await.unwrap());
        assert!(!refund(&pool, id, usage, "never").await.unwrap());
        let ledger = rows().await;
        let charge_id: i64 =
            sqlx::query_scalar("SELECT id FROM credit_ledger_entries WHERE idempotency_key = $1")
                .bind(format!("overage:job_based_generation:{id}:k1"))
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            ledger,
            vec![
                (
                    10,
                    10,
                    "signup_bonus".into(),
                    format!("signup_bonus:{id}"),
                    "{}".into()
                ),
                (
                    -3,
                    7,
                    "overage_job_based_generation".into(),
                    format!("overage:job_based_generation:{id}:k1"),
                    r#"{"kind": "job_based_generation", "request_key": "k1"}"#.into()
                ),
                (
                    3,
                    10,
                    "refund".into(),
                    format!("refund:overage:job_based_generation:{id}:k1"),
                    format!(
                        r#"{{"kind": "job_based_generation", "refunded_entry_id": {charge_id}}}"#
                    )
                ),
            ]
        );
        for (key, balance) in [("k2", 7), ("k3", 4), ("k4", 1)] {
            assert_eq!(
                allow(&pool, &payer, usage, key, 10).await.unwrap(),
                Charge::Credit { balance }
            );
        }
        assert_eq!(
            allow(&pool, &payer, usage, "k5", 10).await.unwrap(),
            Charge::Blocked
        );
        assert!(!available(&pool, &payer, usage, 10).await.unwrap());
        let off = Payer {
            billing: false,
            ..payer.clone()
        };
        assert_eq!(
            allow(&pool, &off, usage, "k6", 10).await.unwrap(),
            Charge::Blocked
        );
        let bonus = Payer {
            bonus_job_based: 1,
            ..off.clone()
        };
        assert_eq!(remaining(&pool, &bonus, usage).await.unwrap(), Some(1));
        assert_eq!(
            allow(&pool, &bonus, usage, "k7", 10).await.unwrap(),
            Charge::Free
        );
        let unlimited = Payer {
            unlimited: true,
            ..off
        };
        assert_eq!(remaining(&pool, &unlimited, usage).await.unwrap(), None);
        assert!(consume(&pool, &unlimited, usage).await.unwrap());
        let (count, balance): (i32, i32) = sqlx::query_as(
            "SELECT job_based_generations_count, credit_balance FROM users WHERE id = $1",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!((count, balance), (22, 1));
        assert_eq!(rows().await.len(), 6);
        sqlx::query("DELETE FROM credit_ledger_entries WHERE user_id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
    }
}
