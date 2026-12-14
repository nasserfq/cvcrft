//! The job classes the Rust worker runs, each as its Ruby `perform` does it.

use std::path::Path;
use std::time::{Duration, SystemTime};

use serde_json::Value;
use sqlx::PgPool;

use super::ses::Ses;
use super::{Failure, Outcome, email};
use crate::effects::pg::timestamp;

/// What the jobs need.
pub struct Jobs {
    pub db: PgPool,
    /// `None` when Rust cannot send mail as Rails does (`SendOtpEmailJob` stays in Rails).
    pub ses: Result<Ses, String>,
}

impl Jobs {
    pub fn load(root: &Path, db: PgPool, env: &impl Fn(&str) -> Option<String>) -> Self {
        let rails_env = env("RAILS_ENV").unwrap_or_else(|| "development".into());
        Self {
            db,
            ses: Ses::from_credentials(root, &rails_env, env),
        }
    }

    /// Why Rust cannot run `class` now (it goes back to Rails), or `Ok`.
    pub fn ready(&self, class: &str) -> Result<(), String> {
        match class {
            "SendOtpEmailJob" => self.ses.as_ref().map(|_| ()).map_err(Clone::clone),
            "DataRetentionJob" | "StaleWorkSweeperJob" => Ok(()),
            _ => Err("not ported".into()),
        }
    }

    /// `perform(*arguments)` of an ActiveJob class.
    pub async fn perform(&self, class: &str, arguments: &[Value]) -> Result<Outcome, Failure> {
        match (class, arguments) {
            ("SendOtpEmailJob", [Value::Number(id)]) => match id.as_i64() {
                Some(id) => self.send_otp_email(id).await,
                None => Ok(Outcome::Rails("an id that is not an integer".into())),
            },
            ("DataRetentionJob", []) => self.data_retention().await,
            ("StaleWorkSweeperJob", []) => self.stale_work_sweeper().await,
            _ => Ok(Outcome::Rails(format!(
                "{class} with arguments Rust does not read"
            ))),
        }
    }

    /// `SendOtpEmailJob#perform(otp_verification_id)`: the code only while it is still `valid`
    /// (not expired, not verified, under `MAX_FAILED_ATTEMPTS`), then `SeeraEmail.otp(code)`
    /// delivered through SES. Neither the code nor the address is logged.
    async fn send_otp_email(&self, id: i64) -> Result<Outcome, Failure> {
        let Ok(ses) = &self.ses else {
            return Ok(Outcome::Rails("no SES settings".into()));
        };
        let row: Option<(i64, String, String)> = sqlx::query_as(
            "SELECT id, email, otp_code FROM otp_verifications \
             WHERE id = $1 AND (expires_at > $2::timestamp) AND verified = FALSE \
             AND (failed_attempts < 5) LIMIT 1",
        )
        .bind(id)
        .bind(timestamp(SystemTime::now()))
        .fetch_optional(&self.db)
        .await
        .map_err(Failure::pg)?;
        let Some((id, address, code)) = row else {
            return Ok(Outcome::Done);
        };
        eprintln!("worker: Sending OTP email (otp_verification_id={id})");
        ses.send_email(&address, &email::otp(&code)).await?;
        eprintln!("worker: OTP email sent (otp_verification_id={id})");
        Ok(Outcome::Done)
    }

    /// `DataRetentionJob#perform`: OTP codes older than a day deleted; failed CV analyses, CV
    /// imports and LinkedIn imports older than 30 days deleted, and the extracted text of the
    /// rest cleared (`updated_at` set), in batches of 1000 by id. Logs the counts only.
    async fn data_retention(&self) -> Result<Outcome, Failure> {
        let now = SystemTime::now();
        let otp_cutoff = timestamp(now - Duration::from_secs(86_400));
        let cv_cutoff = timestamp(now - Duration::from_secs(30 * 86_400));
        let mut counts = vec![(
            "otp_verifications_deleted".to_string(),
            self.delete_in_batches(
                "otp_verifications",
                "created_at < $1::timestamp",
                &otp_cutoff,
            )
            .await?,
        )];
        for table in ["cv_analyses", "cv_imports", "linkedin_imports"] {
            let deleted = self
                .delete_in_batches(
                    table,
                    "created_at < $1::timestamp AND status = 'failed'",
                    &cv_cutoff,
                )
                .await?;
            counts.push((format!("{table}_failed_deleted"), deleted));
            let cleared = self.clear_text_in_batches(table, &cv_cutoff).await?;
            counts.push((format!("{table}_text_cleared"), cleared));
        }
        let line: Vec<String> = counts.iter().map(|(k, v)| format!("{k}={v}")).collect();
        eprintln!("worker: [DataRetentionJob] {}", line.join(" "));
        Ok(Outcome::Done)
    }

    async fn delete_in_batches(
        &self,
        table: &str,
        condition: &str,
        cutoff: &str,
    ) -> Result<u64, Failure> {
        let sql = format!(
            "DELETE FROM {table} WHERE id IN \
             (SELECT id FROM {table} WHERE {condition} ORDER BY id LIMIT {BATCH_SIZE})"
        );
        let mut total = 0;
        loop {
            // `table` and `condition` are this file's constants; values are bound.
            let done = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
                .bind(cutoff)
                .execute(&self.db)
                .await
                .map_err(Failure::pg)?
                .rows_affected();
            total += done;
            if done < BATCH_SIZE {
                return Ok(total);
            }
        }
    }

    async fn clear_text_in_batches(&self, table: &str, cutoff: &str) -> Result<u64, Failure> {
        let sql = format!(
            "UPDATE {table} SET extracted_text = NULL, updated_at = $2::timestamp WHERE id IN \
             (SELECT id FROM {table} WHERE created_at < $1::timestamp \
              AND extracted_text IS NOT NULL ORDER BY id LIMIT {BATCH_SIZE})"
        );
        let mut total = 0;
        loop {
            // `table` and `condition` are this file's constants; values are bound.
            let done = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
                .bind(cutoff)
                .bind(timestamp(SystemTime::now()))
                .execute(&self.db)
                .await
                .map_err(Failure::pg)?
                .rows_affected();
            total += done;
            if done < BATCH_SIZE {
                return Ok(total);
            }
        }
    }
}

/// `DataRetentionJob::BATCH_SIZE`.
const BATCH_SIZE: u64 = 1_000;
