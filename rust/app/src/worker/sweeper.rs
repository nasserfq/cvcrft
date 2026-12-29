//! `StaleWorkSweeperJob#perform` (packs/ai_tools/app/jobs/stale_work_sweeper_job.rb): every
//! model's `fail_stale!(older_than: 30.minutes.ago)`, in `MODEL_NAMES` order, each row as Rails
//! moves it (docs/state-machines.md, StaleWorkSweeperJob):
//!
//! - `CvGeneration`: `processing` rows, by id, each `fail_processing!("timed out")` under the row
//!   lock (`metadata` merged with `"error"`), then `CvGeneratorJob.refund_overage`.
//! - `CvAnalysis`: `pending`/`processing` rows, by id, each `fail_unfinished!("timed out")` under the
//!   row lock (`update!`: status, `error_message`, `updated_at`; its validations checked first).
//! - `AiTranslation`: `pending`/`processing` rows, by id, each `fail_unfinished!` under the row lock
//!   (`english_text`, `metadata` merged with `error` and `error_code: timeout`), then
//!   `AiTranslationJob.refund_overage`.
//! - `CvImport`, `LinkedinImport`: `fail_active!(id, "timed out")`, the conditional update, then the
//!   `document_ai` refund under `"<kind>:<id>"`.
//! - `JobApplications::Application`: stale `preparing` rows to `failed_fallback`
//!   (`prepare_failed`), stale `sending` rows as `fail_stale_send` moves them, then stale `sent`
//!   rows still without a charge through `Sender#charge!` (`apply::send`, `UsageGate.allow!`).
//!
//! - Coach turns (not in Rails' `MODEL_NAMES`; added when Rails was removed, so a turn whose job
//!   died is not left charged): a user message created in the 7 days before the cutoff, not ended
//!   (`updated_at <= created_at`) and not followed by the assistant's reply, ended and refunded
//!   under the chat lock as the job's rescue does (`coach::end_unanswered_turn`).
//!
//! Refunds are `Billing::UsageGate.refund!`: the charge found by its ledger key, `Credits.grant!`
//! of its amount back under `refund:<ledger key>` (`units::billing::record`, the user row lock).
//!
//! While Rust cannot read Seera Apply's settings (`apply::Apply`), `sent` applications waiting for
//! their charge are left for a later run (logged); everything else is swept.
//!
//! `CvBuilderPdfJob` has no row (`builder_pdf`): nothing of it is swept.

use std::time::{Duration, SystemTime};

use serde_json::{Map, Value};
use sqlx::{PgConnection, Row};

use super::jobs::Jobs;
use super::{Failure, Outcome};
use crate::effects::pg::timestamp;

/// `StaleWorkSweeperJob::STALE_AFTER`.
pub const STALE_AFTER: Duration = Duration::from_secs(30 * 60);
const MESSAGE: &str = "timed out";
/// `JobApplications::Application::STATUSES - TERMINAL`.
const APPLICATION_UNFINISHED: &str =
    "('preparing', 'needs_answer', 'needs_approval', 'queued', 'sending')";
/// `JobApplications::Application::MAX_ATTEMPTS`.
const MAX_ATTEMPTS: i32 = 3;
/// How far back before the cutoff coach turns are swept: older ones predate the sweep.
const COACH_LOOKBACK: Duration = Duration::from_secs(7 * 86_400);

impl Jobs {
    pub(super) async fn stale_work_sweeper(&self) -> Result<Outcome, Failure> {
        let now = SystemTime::now();
        let cutoff = timestamp(now - STALE_AFTER);
        let counts = [
            ("cv_generations", self.sweep_generations(&cutoff).await?),
            ("cv_analyses", self.sweep_analyses(&cutoff).await?),
            ("ai_translations", self.sweep_translations(&cutoff).await?),
            (
                "cv_imports",
                self.sweep_imports("cv_imports", "cv_import", &cutoff)
                    .await?,
            ),
            (
                "linkedin_imports",
                self.sweep_imports("linkedin_imports", "linkedin_import", &cutoff)
                    .await?,
            ),
            (
                "job_applications_applications",
                self.sweep_applications(&cutoff).await?,
            ),
            (
                "coach_turns",
                self.sweep_coach_turns(now - STALE_AFTER).await?,
            ),
        ];
        let line: Vec<String> = counts
            .iter()
            .map(|(name, count)| format!("{name}_failed={count}"))
            .collect();
        eprintln!("worker: [StaleWorkSweeperJob] {}", line.join(" "));
        Ok(Outcome::Done)
    }

    async fn ids(&self, sql: &'static str, cutoff: &str) -> Result<Vec<i64>, Failure> {
        sqlx::query_scalar(sql)
            .bind(cutoff)
            .fetch_all(&self.db)
            .await
            .map_err(Failure::pg)
    }

    /// `CvGeneration.fail_stale!`.
    async fn sweep_generations(&self, cutoff: &str) -> Result<u64, Failure> {
        let ids = self
            .ids(
                "SELECT id FROM cv_generations WHERE status = 'processing' \
                 AND updated_at < $1::timestamp ORDER BY id",
                cutoff,
            )
            .await?;
        let mut count = 0;
        for id in ids {
            let mut tx = self.db.begin().await.map_err(Failure::pg)?;
            let row = sqlx::query(
                "SELECT status, metadata::text AS metadata, user_id FROM cv_generations \
                 WHERE id = $1 LIMIT 1 FOR UPDATE",
            )
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(Failure::pg)?;
            let Some(row) = row else { continue };
            let status: Option<String> = row.get("status");
            if status.as_deref() != Some("processing") {
                continue;
            }
            let mut metadata = json_object(row.get("metadata"))?;
            metadata.insert("error".into(), Value::from(MESSAGE));
            sqlx::query(
                "UPDATE cv_generations SET status = 'failed', metadata = $2::json, \
                 updated_at = $3::timestamp WHERE id = $1",
            )
            .bind(id)
            .bind(Value::Object(metadata.clone()).to_string())
            .bind(timestamp(SystemTime::now()))
            .execute(&mut *tx)
            .await
            .map_err(Failure::pg)?;
            tx.commit().await.map_err(Failure::pg)?;
            count += 1;
            // `CvGeneratorJob.refund_overage(user_id, metadata)`.
            if let Some(key) = present(metadata.get("overage_key")) {
                let user_id: i64 = row.get("user_id");
                self.refund(user_id, "job_based_generation", &key).await?;
            }
        }
        Ok(count)
    }

    /// `CvAnalysis.fail_stale!`.
    async fn sweep_analyses(&self, cutoff: &str) -> Result<u64, Failure> {
        let ids = self
            .ids(
                "SELECT id FROM cv_analyses WHERE status IN ('pending', 'processing') \
                 AND updated_at < $1::timestamp ORDER BY id",
                cutoff,
            )
            .await?;
        let mut count = 0;
        for id in ids {
            if self.analysis_fail_unfinished(id, MESSAGE).await? {
                count += 1;
            }
        }
        Ok(count)
    }

    /// `AiTranslation.fail_stale!`.
    async fn sweep_translations(&self, cutoff: &str) -> Result<u64, Failure> {
        let ids = self
            .ids(
                "SELECT id FROM ai_translations WHERE status IN ('pending', 'processing') \
                 AND updated_at < $1::timestamp ORDER BY id",
                cutoff,
            )
            .await?;
        let mut count = 0;
        for id in ids {
            if self
                .translation_fail_unfinished(id, MESSAGE, "timeout")
                .await?
            {
                count += 1;
            }
        }
        Ok(count)
    }

    /// `CvImport.fail_stale!` / `LinkedinImport.fail_stale!`: `fail_active!` per id, then
    /// `refund_charge!` (`document_ai`, key `"<prefix>:<id>"`).
    async fn sweep_imports(
        &self,
        table: &'static str,
        prefix: &str,
        cutoff: &str,
    ) -> Result<u64, Failure> {
        let select = format!(
            "SELECT id FROM {table} WHERE status IN ('pending', 'processing') \
             AND updated_at < $1::timestamp"
        );
        // `table` is one of this file's constants; values are bound.
        let ids: Vec<i64> = sqlx::query_scalar(sqlx::AssertSqlSafe(select.as_str()))
            .bind(cutoff)
            .fetch_all(&self.db)
            .await
            .map_err(Failure::pg)?;
        let mut count = 0;
        for id in ids {
            if self.fail_active(table, prefix, id, MESSAGE).await? {
                count += 1;
            }
        }
        Ok(count)
    }

    /// `CvImport.fail_active!(id, message)` / `LinkedinImport.fail_active!`: the conditional update,
    /// then `refund_charge!` (`document_ai`, key `"<prefix>:<id>"`). Whether it changed the row.
    pub(super) async fn fail_active(
        &self,
        table: &str,
        prefix: &str,
        id: i64,
        message: &str,
    ) -> Result<bool, Failure> {
        let update = format!(
            "UPDATE {table} SET status = 'failed', error_message = $2, updated_at = $3::timestamp \
             WHERE id = $1 AND status IN ('pending', 'processing') RETURNING user_id"
        );
        // `table` is `cv_imports` or `linkedin_imports`; values are bound.
        let user_id: Option<i64> = sqlx::query_scalar(sqlx::AssertSqlSafe(update.as_str()))
            .bind(id)
            .bind(message)
            .bind(timestamp(SystemTime::now()))
            .fetch_optional(&self.db)
            .await
            .map_err(Failure::pg)?;
        let Some(user_id) = user_id else {
            return Ok(false);
        };
        if !self.user_exists(user_id).await? {
            // `find_by(id:)&.refund_charge!` calls `user.id` on a missing user.
            return Err(Failure::new(
                "NoMethodError",
                "undefined method `id' for nil",
            ));
        }
        self.refund(user_id, "document_ai", &format!("{prefix}:{id}"))
            .await?;
        Ok(true)
    }

    /// `JobApplications::Application.fail_stale!`.
    async fn sweep_applications(&self, cutoff: &str) -> Result<u64, Failure> {
        let mut count = 0;
        let preparing = self
            .ids(
                "SELECT id FROM apply_applications WHERE status = 'preparing' \
                 AND updated_at < $1::timestamp ORDER BY id",
                cutoff,
            )
            .await?;
        for id in preparing {
            if self.application_fallback(id, "prepare_failed").await? {
                count += 1;
            }
        }
        let sending: Vec<(i64, bool, i32)> = sqlx::query_as(
            "SELECT id, submit_clicked_at IS NOT NULL, attempts FROM apply_applications \
             WHERE status = 'sending' AND claimed_at < $1::timestamp ORDER BY id",
        )
        .bind(cutoff)
        .fetch_all(&self.db)
        .await
        .map_err(Failure::pg)?;
        for (id, clicked, attempts) in sending {
            let moved = if clicked {
                self.application_fallback(id, "unconfirmed").await?
            } else {
                let set = if attempts >= MAX_ATTEMPTS {
                    "status = 'failed_fallback', error_code = 'timeout'"
                } else {
                    "status = 'queued', claimed_at = NULL"
                };
                let sql = format!(
                    "UPDATE apply_applications SET {set}, updated_at = $2::timestamp \
                     WHERE id = $1 AND status = 'sending' AND submit_clicked_at IS NULL"
                );
                // `set` is one of the two constants above; values are bound.
                sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
                    .bind(id)
                    .bind(timestamp(SystemTime::now()))
                    .execute(&self.db)
                    .await
                    .map_err(Failure::pg)?
                    .rows_affected()
                    == 1
            };
            if moved {
                count += 1;
            }
        }
        let unpaid = self
            .ids(
                "SELECT id FROM apply_applications WHERE status = 'sent' AND charge IS NULL \
                 AND sent_at < $1::timestamp ORDER BY id",
                cutoff,
            )
            .await?;
        if let (Some(id), Err(why)) = (unpaid.first(), self.apply()) {
            eprintln!(
                "worker: [StaleWorkSweeperJob] application {id} and {} more wait for Sender#charge!; \
                 left for a later run: Seera Apply's settings are not read: {why}",
                unpaid.len() - 1
            );
            return Ok(count);
        }
        for id in unpaid {
            if self.charge(id).await?.is_some() {
                count += 1;
            }
        }
        Ok(count)
    }

    /// Coach turns whose job died: each user message created between `cutoff - COACH_LOOKBACK`
    /// and `cutoff`, not ended, whose next message is not the assistant's, ended and refunded
    /// (`end_unanswered_turn`, under the chat lock, which checks it all again).
    pub(super) async fn sweep_coach_turns(&self, cutoff: SystemTime) -> Result<u64, Failure> {
        let turns: Vec<(i64, i64, i64)> = sqlx::query_as(
            "SELECT m.id, m.coach_chat_id, c.user_id FROM coach_messages m \
             JOIN coach_chats c ON c.id = m.coach_chat_id \
             WHERE m.role = 'user' AND m.created_at < $1::timestamp \
             AND m.created_at > $2::timestamp AND m.updated_at <= m.created_at \
             AND (SELECT n.role FROM coach_messages n WHERE n.coach_chat_id = m.coach_chat_id \
                  AND n.id > m.id ORDER BY n.id LIMIT 1) IS DISTINCT FROM 'assistant' \
             ORDER BY m.id",
        )
        .bind(timestamp(cutoff))
        .bind(timestamp(cutoff - COACH_LOOKBACK))
        .fetch_all(&self.db)
        .await
        .map_err(Failure::pg)?;
        let mut count = 0;
        for (turn, chat_id, user_id) in turns {
            if self
                .end_unanswered_turn(chat_id, user_id, Some(turn))
                .await?
                .is_some()
            {
                count += 1;
            }
        }
        Ok(count)
    }

    /// `Application#fallback!(code)`: `transition!(from: STATUSES - TERMINAL, to: "failed_fallback",
    /// error_code:, hold: nil)`.
    async fn application_fallback(&self, id: i64, code: &str) -> Result<bool, Failure> {
        let sql = format!(
            "UPDATE apply_applications SET error_code = $2, hold = NULL, status = 'failed_fallback', \
             updated_at = $3::timestamp WHERE id = $1 AND status IN {APPLICATION_UNFINISHED}"
        );
        let done = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
            .bind(id)
            .bind(code)
            .bind(timestamp(SystemTime::now()))
            .execute(&self.db)
            .await
            .map_err(Failure::pg)?
            .rows_affected();
        Ok(done == 1)
    }

    /// `AiTranslation#fail_unfinished!(message, error_code:)`: under the row lock and only while
    /// it is unfinished, `update_columns` (status, `english_text`, `metadata` merged with `error`
    /// and `error_code`, `updated_at`), then `AiTranslationJob.refund_overage(user_id, metadata)`.
    /// Whether it changed the row.
    pub(super) async fn translation_fail_unfinished(
        &self,
        id: i64,
        message: &str,
        error_code: &str,
    ) -> Result<bool, Failure> {
        let mut tx = self.db.begin().await.map_err(Failure::pg)?;
        let row = sqlx::query(
            "SELECT status, metadata::text AS metadata, user_id FROM ai_translations \
             WHERE id = $1 LIMIT 1 FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(Failure::pg)?;
        let Some(row) = row else {
            return Err(Failure::new(
                "ActiveRecord::RecordNotFound",
                format!("Couldn't find AiTranslation with 'id'={id}"),
            ));
        };
        let status: Option<String> = row.get("status");
        if !matches!(status.as_deref(), Some("pending" | "processing")) {
            return Ok(false);
        }
        let mut metadata = json_object(row.get("metadata"))?;
        metadata.insert("error".into(), Value::from(message));
        metadata.insert("error_code".into(), Value::from(error_code));
        sqlx::query(
            "UPDATE ai_translations SET status = 'failed', english_text = $2, \
             metadata = $3::jsonb, updated_at = $4::timestamp WHERE id = $1",
        )
        .bind(id)
        .bind(truncate(&format!("Translation failed: {message}"), 5000))
        .bind(Value::Object(metadata.clone()).to_string())
        .bind(timestamp(SystemTime::now()))
        .execute(&mut *tx)
        .await
        .map_err(Failure::pg)?;
        tx.commit().await.map_err(Failure::pg)?;
        let user_id: i64 = row.get("user_id");
        self.translation_refund_overage(user_id, &metadata).await?;
        Ok(true)
    }

    /// `AiTranslationJob.refund_overage(user_id, options)`: the `overage_kind` charge under the
    /// `job_id` key, when there is a kind and the user is still there.
    pub(super) async fn translation_refund_overage(
        &self,
        user_id: i64,
        options: &Map<String, Value>,
    ) -> Result<(), Failure> {
        let Some(kind) = present(options.get("overage_kind")) else {
            return Ok(());
        };
        if !self.user_exists(user_id).await? {
            return Ok(());
        }
        let Some(key) = present(options.get("job_id")) else {
            return Err(Failure::new("ArgumentError", "key is required"));
        };
        self.refund(user_id, &kind, &key).await?;
        Ok(())
    }

    pub(super) async fn user_exists(&self, user_id: i64) -> Result<bool, Failure> {
        let found: Option<i32> = sqlx::query_scalar("SELECT 1 FROM users WHERE id = $1 LIMIT 1")
            .bind(user_id)
            .fetch_optional(&self.db)
            .await
            .map_err(Failure::pg)?;
        Ok(found.is_some())
    }

    /// `Billing::UsageGate.refund!(user, kind, key:)`: the charge under
    /// `overage:<kind>:<user id>:<key>`, given back once (`Credits.grant!`, reason `refund`, key
    /// `refund:<ledger key>`). Nothing when the user is gone or nothing was charged.
    pub(super) async fn refund(
        &self,
        user_id: i64,
        kind: &str,
        key: &str,
    ) -> Result<bool, Failure> {
        if !self.user_exists(user_id).await? {
            return Ok(false);
        }
        let ledger_key = format!("overage:{kind}:{user_id}:{key}");
        let charge: Option<(i64, i32)> = sqlx::query_as(
            "SELECT id, amount FROM credit_ledger_entries WHERE idempotency_key = $1 \
             AND user_id = $2 LIMIT 1",
        )
        .bind(&ledger_key)
        .bind(user_id)
        .fetch_optional(&self.db)
        .await
        .map_err(Failure::pg)?;
        let Some((charge_id, amount)) = charge else {
            return Ok(false);
        };
        let refund = amount
            .checked_neg()
            .filter(|n| *n > 0)
            .ok_or_else(|| Failure::new("ArgumentError", "amount must be positive"))?;
        let metadata =
            serde_json::json!({"kind": kind, "refunded_entry_id": charge_id}).to_string();
        let mut tx = self.db.begin().await.map_err(Failure::pg)?;
        let conn: &mut PgConnection = &mut tx;
        crate::units::billing::record(
            conn,
            user_id,
            refund,
            "refund",
            &format!("refund:{ledger_key}"),
            &metadata,
            SystemTime::now(),
        )
        .await
        .map_err(Failure::pg)?;
        tx.commit().await.map_err(Failure::pg)?;
        Ok(true)
    }
}

/// `(metadata || {})` of a json/jsonb column read as text: `Err` for a value Ruby cannot `merge`.
pub(super) fn json_object(text: Option<String>) -> Result<Map<String, Value>, Failure> {
    let value = match text {
        None => Value::Null,
        Some(text) => serde_json::from_str(&text)
            .map_err(|e| Failure::new("JSON::ParserError", e.to_string()))?,
    };
    match value {
        Value::Null => Ok(Map::new()),
        Value::Object(map) => Ok(map),
        _ => Err(Failure::new(
            "NoMethodError",
            "undefined method `merge' for a metadata that is not a Hash",
        )),
    }
}

/// ActiveSupport's `String#truncate(length)`: past `length` characters, the first
/// `length - 3` and `...`.
pub(super) fn truncate(text: &str, length: usize) -> String {
    if text.chars().count() <= length {
        return text.to_string();
    }
    let mut out: String = text.chars().take(length - 3).collect();
    out.push_str("...");
    out
}

/// Ruby's `value.presence`, as the string a key is built from (`to_s`): `None` for nil, false,
/// a blank string or an empty collection.
pub(super) fn present(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::Null | Value::Bool(false) => None,
        Value::String(s) if s.trim().is_empty() => None,
        Value::String(s) => Some(s.clone()),
        Value::Array(a) if a.is_empty() => None,
        Value::Object(o) if o.is_empty() => None,
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(true) => Some("true".into()),
        // An array or hash key: Ruby's `to_s` of it is not JSON; no such key is ever written.
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_presence_as_ruby_does() {
        assert_eq!(present(None), None);
        assert_eq!(present(Some(&Value::Null)), None);
        assert_eq!(present(Some(&Value::from("  "))), None);
        assert_eq!(present(Some(&Value::from("k1"))), Some("k1".into()));
        assert_eq!(present(Some(&Value::from(7))), Some("7".into()));
        assert_eq!(present(Some(&Value::from(false))), None);
    }

    #[test]
    fn merges_into_metadata_as_ruby_does() {
        assert!(json_object(None).unwrap().is_empty());
        assert!(json_object(Some("null".into())).unwrap().is_empty());
        let mut map = json_object(Some(r#"{"error":"x","overage_key":"k"}"#.into())).unwrap();
        map.insert("error".into(), Value::from(MESSAGE));
        assert_eq!(
            Value::Object(map).to_string(),
            r#"{"error":"timed out","overage_key":"k"}"#
        );
        assert!(json_object(Some("[1]".into())).is_err());
    }

    /// The job's constants, as stale_work_sweeper_job.rb and application.rb had them.
    #[test]
    fn keeps_the_ruby_constants() {
        assert_eq!(STALE_AFTER.as_secs(), 1800);
    }

    /// A charged turn whose job died 31 minutes ago is ended and refunded once; a fresh turn and
    /// an answered one are left alone.
    #[tokio::test]
    async fn sweeps_coach_turns_whose_job_died() {
        use crate::worker::coach::tests::{chat_with_turn, turn_ended};
        use crate::worker::jobs::tests::{charge, on_test_database, refunds, user};
        let Some(jobs) = on_test_database().await else {
            return;
        };
        let db = jobs.db.clone();
        let user_id = user(&db, 5).await;
        let (_, stale) = chat_with_turn(&db, user_id, 31 * 60, false).await;
        let (_, fresh) = chat_with_turn(&db, user_id, 5, false).await;
        let (_, answered) = chat_with_turn(&db, user_id, 31 * 60, true).await;
        for turn in [stale, fresh, answered] {
            charge(&db, user_id, &format!("coach_message:{turn}")).await;
        }
        let cutoff = SystemTime::now() - STALE_AFTER;
        assert!(jobs.sweep_coach_turns(cutoff).await.unwrap() >= 1);
        jobs.sweep_coach_turns(cutoff).await.unwrap();
        assert!(turn_ended(&db, stale).await);
        assert!(!turn_ended(&db, fresh).await);
        assert!(!turn_ended(&db, answered).await);
        assert_eq!(
            refunds(&db, user_id).await,
            vec![format!("refund:coach_message:{stale}")]
        );
    }
}
