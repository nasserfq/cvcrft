//! What the billing units share (packs/billing): the credit wallet's writes as
//! `Billing::Credits` makes them, the packs, the signup bonus and the number formats the pages
//! print.
//!
//! Every change to the wallet is what `Billing::Credits.record!` and `insert!` do, in one
//! transaction: the user's row locked (`user.with_lock`, `SELECT ... FOR UPDATE`, so Rails and
//! Rust writers wait for each other), the idempotency key looked up (`find_by`), and only when it
//! is new: `users.credit_balance` set to the old balance plus the amount (`update_column`, no
//! `updated_at`) and a `credit_ledger_entries` row with that `balance_after`, the reason, key and
//! metadata, `created_at` and `updated_at` the same UTC time to the microsecond, as Active Record
//! writes them. A failure before the commit rolls everything back, and the request goes to Rails,
//! which does the same work itself.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sqlx::postgres::{PgPool, PgPoolOptions};
use sqlx::{PgConnection, Row};

use crate::headers;
use crate::rails_session;

/// `Billing::PACKS`: id, credits, price in halalas. A test checks this against
/// packs/billing/app/services/billing.rb.
pub const PACKS: [(&str, i32, i32); 2] = [("credits_100", 100, 1900), ("credits_300", 300, 4900)];

/// `CreditLedgerEntry::REASONS`, which `billing.reasons.*` translates on the credits page.
pub const REASONS: [&str; 11] = [
    "signup_bonus",
    "purchase",
    "coupon",
    "coach_message",
    "refund",
    "admin_adjustment",
    "overage_summary_translation",
    "overage_jobs_translation",
    "overage_job_based_generation",
    "overage_document_ai",
    "overage_job_application",
];

/// The app's database with writes allowed, for the wallet and purchases. Connects on first use,
/// as config/database.yml's production block says (`rails_session::connect_options_from_env`).
#[derive(Clone)]
pub struct Ledger {
    pool: PgPool,
    /// `Billing::SIGNUP_BONUS`.
    pub signup_bonus: i32,
}

impl Ledger {
    /// From the environment Rails reads: the database variables and `SIGNUP_BONUS_CREDITS`
    /// (`ENV.fetch("SIGNUP_BONUS_CREDITS", 10).to_i`; anything but an optional `-` and digits
    /// keeps the billing units off, as Ruby's `to_i` would read more forms than Rust does).
    pub fn from_env(var: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let signup_bonus = signup_bonus(var("SIGNUP_BONUS_CREDITS").as_deref())?;
        let pool = PgPoolOptions::new()
            .max_connections(4)
            .acquire_timeout(Duration::from_secs(5))
            .connect_lazy_with(
                rails_session::connect_options_from_env().application_name("seera-front-door"),
            );
        Ok(Self { pool, signup_bonus })
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// `Billing::Credits.balance(user)`: `ensure_signup_bonus!`, then the balance read again.
    /// `Ok(None)` when the user is gone.
    pub async fn balance(&self, user_id: i64) -> Result<Option<i32>, sqlx::Error> {
        if self.signup_bonus > 0 {
            let mut tx = self.pool.begin().await?;
            let granted = record(
                &mut tx,
                user_id,
                self.signup_bonus,
                "signup_bonus",
                &format!("signup_bonus:{user_id}"),
                "{}",
                SystemTime::now(),
            )
            .await?;
            if granted.is_none() {
                return Ok(None);
            }
            tx.commit().await?;
        }
        sqlx::query_scalar::<_, i32>("SELECT credit_balance FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_optional(&self.pool)
            .await
    }

    /// `header_credit_balance` (CreditsHelper) for a user billing is on for: the balance as loaded
    /// when it is positive, else `Billing::Credits.balance`, which may grant the signup bonus.
    pub async fn header_balance(&self, user_id: i64) -> Result<Option<i32>, sqlx::Error> {
        let loaded = sqlx::query_scalar::<_, i32>("SELECT credit_balance FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_optional(&self.pool)
            .await?;
        match loaded {
            None => Ok(None),
            Some(balance) if balance > 0 => Ok(Some(balance)),
            Some(_) => self.balance(user_id).await,
        }
    }
}

/// What `record!` did: the key was new and a row was written, or it was there already.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recorded {
    Inserted,
    Existing,
}

/// `Billing::Credits.record!` inside the caller's transaction: lock the user, look the key up,
/// insert when it is new. `Ok(None)` when the user is gone (Rails would raise). `metadata` is the
/// JSON text of the hash Rails stores (jsonb, so key order and spacing do not matter).
pub async fn record(
    conn: &mut PgConnection,
    user_id: i64,
    amount: i32,
    reason: &str,
    key: &str,
    metadata: &str,
    now: SystemTime,
) -> Result<Option<Recorded>, sqlx::Error> {
    // `validates :amount, numericality: { other_than: 0 }`: Rails would raise.
    if amount == 0 {
        return Err(sqlx::Error::Protocol("a ledger entry of 0 credits".into()));
    }
    let balance = sqlx::query_scalar::<_, i32>(
        "SELECT credit_balance FROM users WHERE id = $1 LIMIT 1 FOR UPDATE",
    )
    .bind(user_id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(balance) = balance else {
        return Ok(None);
    };
    let existing =
        sqlx::query("SELECT 1 FROM credit_ledger_entries WHERE idempotency_key = $1 LIMIT 1")
            .bind(key)
            .fetch_optional(&mut *conn)
            .await?;
    if existing.is_some() {
        return Ok(Some(Recorded::Existing));
    }
    // Ruby's Integer has no overflow; the integer column does, and Rails' update would fail.
    let new_balance = balance
        .checked_add(amount)
        .ok_or_else(|| sqlx::Error::Protocol(format!("balance {balance} + {amount} overflows")))?;
    sqlx::query("UPDATE users SET credit_balance = $2 WHERE id = $1")
        .bind(user_id)
        .bind(new_balance)
        .execute(&mut *conn)
        .await?;
    let at = db_time(now);
    sqlx::query(
        "INSERT INTO credit_ledger_entries \
         (user_id, amount, balance_after, reason, idempotency_key, metadata, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6::jsonb, $7::timestamp, $7::timestamp) RETURNING id",
    )
    .bind(user_id)
    .bind(amount)
    .bind(new_balance)
    .bind(reason)
    .bind(key)
    .bind(metadata)
    .bind(at)
    .fetch_one(&mut *conn)
    .await
    .map(|row| row.get::<i64, _>(0))?;
    Ok(Some(Recorded::Inserted))
}

/// `ENV.fetch("SIGNUP_BONUS_CREDITS", 10).to_i`, for the plain forms only.
pub fn signup_bonus(value: Option<&str>) -> Result<i32, String> {
    let Some(value) = value else {
        return Ok(10);
    };
    let digits = value.strip_prefix('-').unwrap_or(value);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!(
            "SIGNUP_BONUS_CREDITS={value:?} is not a plain integer"
        ));
    }
    value
        .parse()
        .map_err(|_| format!("SIGNUP_BONUS_CREDITS={value:?} is out of range"))
}

/// A time as Active Record writes it to a `timestamp` column: UTC, to the microsecond.
pub fn db_time(time: SystemTime) -> String {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = i64::try_from(since.as_secs()).unwrap_or(i64::MAX);
    let (year, month, day) = headers::civil_from_days(secs.div_euclid(86_400));
    let of_day = secs.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}.{:06}",
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60,
        since.subsec_micros()
    )
}

/// `number_with_delimiter` for an integer with the default (English) format: a `,` every three
/// digits.
pub fn delimit(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    if n < 0 {
        out.push('-');
    }
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delimits_as_number_with_delimiter() {
        assert_eq!(delimit(0), "0");
        assert_eq!(delimit(999), "999");
        assert_eq!(delimit(1000), "1,000");
        assert_eq!(delimit(1_234_567), "1,234,567");
        assert_eq!(delimit(-1234), "-1,234");
    }

    #[test]
    fn writes_times_as_active_record() {
        let t = UNIX_EPOCH + Duration::from_micros(1_797_093_531_000_042);
        assert_eq!(db_time(t), "2026-12-12 16:38:51.000042");
    }

    #[test]
    fn reads_the_signup_bonus_as_to_i_for_plain_integers() {
        assert_eq!(signup_bonus(None), Ok(10));
        assert_eq!(signup_bonus(Some("25")), Ok(25));
        assert_eq!(signup_bonus(Some("0")), Ok(0));
        assert_eq!(signup_bonus(Some("-5")), Ok(-5));
        for odd in ["", " 5", "5x", "1_000", "+5", "99999999999"] {
            assert!(signup_bonus(Some(odd)).is_err(), "{odd:?}");
        }
    }

    /// `Billing::PACKS` and `CreditLedgerEntry::REASONS` in the Rails source, as Rust has them.
    #[test]
    fn packs_and_reasons_match_the_rails_source() {
        let root = std::path::Path::new(crate::original::ROOT);
        let billing = std::fs::read_to_string(root.join("packs/billing/app/services/billing.rb"))
            .expect("billing.rb");
        let packs: Vec<String> = billing
            .lines()
            .filter(|line| line.trim_start().starts_with("\"credits_"))
            .map(|line| line.trim().trim_end_matches(',').to_string())
            .collect();
        let expected: Vec<String> = PACKS
            .iter()
            .map(|(id, credits, halalas)| {
                format!(
                    "\"{id}\" => {{ credits: {credits}, amount_halalas: {}_{:02} }}",
                    halalas / 100,
                    halalas % 100
                )
            })
            .collect();
        assert_eq!(packs, expected);
        let entry =
            std::fs::read_to_string(root.join("packs/billing/app/models/credit_ledger_entry.rb"))
                .expect("credit_ledger_entry.rb");
        let list = entry
            .split("REASONS = %w[")
            .nth(1)
            .and_then(|rest| rest.split(']').next())
            .expect("REASONS");
        let reasons: Vec<&str> = list.split_whitespace().collect();
        assert_eq!(reasons, REASONS);
    }
}
