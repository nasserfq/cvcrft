//! The job classes the Rust worker runs, each as its Ruby `perform` does it.

mod load_test;

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::Value;
use sqlx::PgPool;

use super::analysis::AnalysisPrompts;
use super::bedrock::{AiModel, OPEN_ERROR, OPEN_FOR};
use super::coach::CoachPrompts;
use super::generation::{GenerationPrompts, NON_RETRYABLE};
use super::imports::{Import, Prompts};
use super::ses::Ses;
use super::translation::TranslationPrompts;
use super::{Failure, Outcome, email};
use crate::cv_pdf::Fonts;
use crate::effects::pg::timestamp;
use crate::effects::sentry::Sentry;
use crate::effects::sentry_report::Reporter;
use crate::rails_session::{ArEncryption, derived_column_keys};

/// What the jobs need.
pub struct Jobs {
    pub db: PgPool,
    /// `Err` when Rust cannot send mail as Rails does (`SendOtpEmailJob` stays in Rails).
    pub ses: Result<Ses, String>,
    /// `Err` when Rust cannot reach the model as Rails does (the AI jobs stay in Rails).
    pub ai: Result<AiModel, String>,
    /// The `encrypts` columns' key, `Err` when Rust cannot read them as Rails does.
    pub encryption: Result<ArEncryption, String>,
    /// `CvImportJob`'s and `LinkedinImportJob`'s prompts, from their Ruby files.
    cv_import: Result<Prompts, String>,
    linkedin_import: Result<Prompts, String>,
    /// `AiTranslationJob`'s prompts, from its Ruby file.
    pub(super) translation_prompts: Result<TranslationPrompts, String>,
    /// `CvAnalysisJob`'s prompts, from its Ruby file.
    pub(super) analysis_prompts: Result<AnalysisPrompts, String>,
    /// The Rails root (`SEERA_ROOT`): Prawn's `tmp/pdfs/generated` is under it.
    pub(super) root: PathBuf,
    /// The PDF font (`PdfFonts`), for `CvGeneratorJob` and `CvBuilderPdfJob`.
    pub(super) fonts: Result<Fonts, String>,
    /// `CvGeneratorJob`'s prompts, as ported (`crate::ported`).
    pub(super) generation_prompts: Result<GenerationPrompts, String>,
    /// Solid Cable's database, where `Coach::TurnJob` broadcasts.
    pub(super) cable: PgPool,
    /// What `Coach::TurnJob` copies from its Ruby files (worker/coach/prompts.json).
    pub(super) coach_prompts: Result<CoachPrompts, String>,
    /// Solid Cache's database and `Rails.cache`'s namespace (`RAILS_ENV`), for `SloCheckJob`.
    pub(super) cache: PgPool,
    pub(super) cache_namespace: String,
    /// Sidekiq's Redis, for `SloCheckJob`'s dead set.
    pub(super) redis: redis::Client,
    /// Where `SloCheckJob` warns: `Ok(None)` when Sentry sends nothing (as Rails' would not),
    /// `Err` when Rust cannot tell (the job stays in Rails).
    pub(super) sentry: Result<Option<Reporter>, String>,
    /// Seera Apply's settings (`apply`), `Err` when Rust cannot run its jobs as Rails does.
    pub(super) apply: Result<super::apply::Apply, String>,
}

/// A class's `sidekiq_retry_in` answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryIn {
    /// Sidekiq's own delay (`count**4 + 15`).
    Default,
    Seconds(i64),
    /// `:kill`: `sidekiq_retries_exhausted`, then the dead set.
    Kill,
}

impl Jobs {
    pub fn load(
        root: &Path,
        db: PgPool,
        cache: PgPool,
        cable: PgPool,
        redis: redis::Client,
        env: &impl Fn(&str) -> Option<String>,
    ) -> Self {
        let rails_env = env("RAILS_ENV").unwrap_or_else(|| "development".into());
        let encryption =
            derived_column_keys(root, &rails_env, env).and_then(|()| ArEncryption::from_env());
        Self {
            db,
            ses: Ses::from_credentials(root, &rails_env, env),
            ai: AiModel::from_env(env, cache.clone()),
            encryption,
            cv_import: Import::Cv.load(),
            linkedin_import: Import::Linkedin.load(),
            translation_prompts: TranslationPrompts::load(),
            analysis_prompts: AnalysisPrompts::load(),
            root: root.to_path_buf(),
            fonts: Fonts::load(root),
            generation_prompts: GenerationPrompts::load(),
            cable,
            coach_prompts: CoachPrompts::load(env),
            cache,
            cache_namespace: rails_env.clone(),
            redis,
            sentry: Sentry::from_env(env).and_then(|sentry| Reporter::from_sentry(&sentry)),
            apply: super::apply::Apply::load(root, env),
        }
    }

    /// Why the worker cannot run `class` now (its jobs fail terminally), or `Ok`.
    pub fn ready(&self, class: &str) -> Result<(), String> {
        match class {
            "SendOtpEmailJob" => self.ses.as_ref().map(|_| ()).map_err(Clone::clone),
            "DataRetentionJob" | "StaleWorkSweeperJob" => Ok(()),
            // Every send fails before SES (`load_test`), and the batch job only enqueues.
            "EmailLoadTestJob" | "BatchEmailService" => Ok(()),
            "SimultaneousEmailLoadTestJob" => self.ses.as_ref().map(|_| ()).map_err(Clone::clone),
            "SloCheckJob" => self.sentry.as_ref().map(|_| ()).map_err(Clone::clone),
            "CvImportJob" | "LinkedinImportJob" => {
                self.ai.as_ref().map_err(Clone::clone)?;
                self.encryption.as_ref().map_err(Clone::clone)?;
                self.import_prompts(Import::from_class(class).expect("an import class"))
                    .map(|_| ())
            }
            "CvAnalysisJob" => {
                self.ai.as_ref().map_err(Clone::clone)?;
                self.encryption.as_ref().map_err(Clone::clone)?;
                self.analysis_prompts
                    .as_ref()
                    .map(|_| ())
                    .map_err(Clone::clone)
            }
            "AiTranslationJob" => {
                self.ai.as_ref().map_err(Clone::clone)?;
                self.translation_prompts
                    .as_ref()
                    .map(|_| ())
                    .map_err(Clone::clone)
            }
            "CvGeneratorJob" => {
                self.ai.as_ref().map_err(Clone::clone)?;
                self.fonts.as_ref().map_err(Clone::clone)?;
                self.generation_prompts
                    .as_ref()
                    .map(|_| ())
                    .map_err(Clone::clone)
            }
            "CvBuilderPdfJob" => self.fonts.as_ref().map(|_| ()).map_err(Clone::clone),
            "Coach::TurnJob" => {
                self.ai.as_ref().map_err(Clone::clone)?;
                self.encryption.as_ref().map_err(Clone::clone)?;
                self.coach_prompts
                    .as_ref()
                    .map(|_| ())
                    .map_err(Clone::clone)
            }
            _ if super::apply::CLASSES.contains(&class) => self.apply_ready(class),
            _ => Err("not ported".into()),
        }
    }

    /// `perform(*arguments)` of an ActiveJob class.
    pub async fn perform(
        &self,
        class: &str,
        arguments: &[Value],
        running: &super::apply::Running,
    ) -> Result<Outcome, Failure> {
        if super::apply::CLASSES.contains(&class) {
            return self.apply_perform(class, arguments, running).await;
        }
        match (class, arguments) {
            ("SendOtpEmailJob", [Value::Number(id)]) => match id.as_i64() {
                Some(id) => self.send_otp_email(id).await,
                None => Ok(Outcome::Rails("an id that is not an integer".into())),
            },
            ("DataRetentionJob", []) => self.data_retention().await,
            ("StaleWorkSweeperJob", []) => self.stale_work_sweeper().await,
            ("SloCheckJob", []) => self.slo_check().await,
            ("EmailLoadTestJob", _) => self.email_load_test(arguments, running).await,
            ("SimultaneousEmailLoadTestJob", _) => {
                self.simultaneous_email_load_test(arguments, running).await
            }
            ("BatchEmailService", _) => self.batch_email_service(arguments, running).await,
            ("CvImportJob" | "LinkedinImportJob", _) => {
                let kind = Import::from_class(class).expect("an import class");
                self.import(kind, arguments).await
            }
            ("AiTranslationJob", _) => self.translation(arguments).await,
            ("CvAnalysisJob", _) => self.analysis(arguments).await,
            ("CvGeneratorJob", _) => self.generation(arguments).await,
            ("CvBuilderPdfJob", _) => self.builder_pdf(arguments).await,
            ("Coach::TurnJob", _) => self.coach_turn(arguments).await,
            _ => Ok(Outcome::Rails(format!(
                "{class} with arguments Rust does not read"
            ))),
        }
    }

    /// The import job's prompts, or why Rust cannot use them.
    pub(super) fn import_prompts(&self, kind: Import) -> Result<&Prompts, String> {
        match kind {
            Import::Cv => &self.cv_import,
            Import::Linkedin => &self.linkedin_import,
        }
        .as_ref()
        .map_err(Clone::clone)
    }

    /// The class's `sidekiq_retry_in` for this failure at retry `count`. `rand` is a random
    /// number.
    pub fn retry_in(&self, class: &str, count: i64, failure: &Failure, rand: u32) -> RetryIn {
        // `AiCircuit.retry_delay(error)`: past the open breaker.
        let circuit = (failure.class == OPEN_ERROR).then(|| OPEN_FOR + i64::from(rand % 30));
        let delay = match class {
            "CvImportJob" | "LinkedinImportJob" => circuit.or(Some(10 * (count + 1))),
            "AiTranslationJob" => circuit.or(Some(5 * (count + 1))),
            "CvAnalysisJob" => circuit,
            "CvGeneratorJob" if NON_RETRYABLE.contains(&failure.class.as_str()) => {
                return RetryIn::Kill;
            }
            "CvGeneratorJob" => circuit,
            _ => None,
        };
        delay.map_or(RetryIn::Default, RetryIn::Seconds)
    }

    /// The class's `sidekiq_retries_exhausted` block, before the job goes to the dead set. Its
    /// errors are logged, as Sidekiq's `handle_exception` does.
    pub async fn retries_exhausted(&self, class: &str, arguments: &[Value], failure: &Failure) {
        let done = match (class, Import::from_class(class)) {
            (_, Some(kind)) => self.import_exhausted(kind, arguments, failure).await,
            ("AiTranslationJob", None) => self.translation_exhausted(arguments, failure).await,
            ("CvAnalysisJob", None) => self.analysis_exhausted(arguments, failure).await,
            ("CvGeneratorJob", None) => self.generation_exhausted(arguments, failure).await,
            ("Coach::TurnJob", None) => self.coach_turn_exhausted(arguments, failure).await,
            ("CvBuilderPdfJob", None) => {
                super::builder_pdf::builder_pdf_exhausted(failure);
                Ok(())
            }
            _ => Ok(()),
        };
        if let Err(e) = done {
            eprintln!(
                "worker: {class}: Error calling retries_exhausted: {}: {}",
                e.class, e.message
            );
        }
    }

    /// `DeadJobReporter.call(job, exception)` (Sidekiq's death handler): one Sentry error naming
    /// the class, the queue (as Rails names it, without `rust_`) and the error class; never the
    /// arguments or the message.
    pub fn dead_job(&self, job: &serde_json::Map<String, Value>, failure: &Failure) {
        let Ok(Some(reporter)) = &self.sentry else {
            return;
        };
        let class = job
            .get("wrapped")
            .and_then(Value::as_str)
            .filter(|c| !c.trim().is_empty())
            .or_else(|| job.get("class").and_then(Value::as_str))
            .unwrap_or("")
            .to_string();
        let queue = job.get("queue").and_then(Value::as_str).unwrap_or("");
        let queue = queue.strip_prefix(super::routing::PREFIX).unwrap_or(queue);
        let mut tags = serde_json::Map::new();
        tags.insert("job_class".into(), Value::from(class.as_str()));
        tags.insert("queue".into(), Value::from(queue));
        tags.insert("error_class".into(), Value::from(failure.class.as_str()));
        reporter.message(
            "error",
            &format!("Sidekiq job died: {class}"),
            &tags,
            &serde_json::Map::new(),
            &[
                "sidekiq-dead-job".to_string(),
                class.clone(),
                failure.class.clone(),
            ],
            "",
        );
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

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// The jobs as the worker loads them with no settings, on the test database named by
    /// `RAILS_SESSION_TEST_DATABASE_URL` (`None`, and the test skipped, when it names none).
    pub(in crate::worker) async fn on_test_database() -> Option<Jobs> {
        let Ok(url) = std::env::var("RAILS_SESSION_TEST_DATABASE_URL") else {
            eprintln!("RAILS_SESSION_TEST_DATABASE_URL not set: skipped");
            return None;
        };
        let db = PgPool::connect(&url).await.expect("the test database");
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let redis = redis::Client::open("redis://localhost:6379/15").expect("a Redis URL");
        Some(Jobs::load(
            &root,
            db.clone(),
            db.clone(),
            db,
            redis,
            &|_: &str| None,
        ))
    }

    pub(in crate::worker) fn unique() -> String {
        let mut bytes = [0u8; 8];
        getrandom::fill(&mut bytes).expect("the system's random numbers");
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    pub(in crate::worker) async fn user(db: &PgPool, balance: i32) -> i64 {
        sqlx::query_scalar(
            "INSERT INTO users (email, created_at, updated_at, credit_balance) \
             VALUES ($1, now(), now(), $2) RETURNING id",
        )
        .bind(format!("worker-test-{}@example.com", unique()))
        .bind(balance)
        .fetch_one(db)
        .await
        .expect("a user")
    }

    /// A charge as `UsageGate.allow!` / `Coach.charge!` leaves it: -1 credit under `key`.
    pub(in crate::worker) async fn charge(db: &PgPool, user_id: i64, key: &str) {
        let mut tx = db.begin().await.unwrap();
        crate::units::billing::record(&mut tx, user_id, -1, "spend", key, "{}", SystemTime::now())
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    pub(in crate::worker) async fn refunds(db: &PgPool, user_id: i64) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT idempotency_key FROM credit_ledger_entries WHERE user_id = $1 \
             AND reason = 'refund' ORDER BY id",
        )
        .bind(user_id)
        .fetch_all(db)
        .await
        .unwrap()
    }

    /// A charged translation whose job cannot run (no AI settings here): `retries_exhausted`
    /// fails the row and refunds once; a second run refunds nothing more.
    #[tokio::test]
    async fn an_unrunnable_translation_fails_and_refunds_once() {
        let Some(jobs) = on_test_database().await else {
            return;
        };
        let db = jobs.db.clone();
        assert!(
            jobs.ready("AiTranslationJob").is_err(),
            "no AI settings in a test"
        );
        let user_id = user(&db, 5).await;
        let job_id = unique();
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO ai_translations (user_id, status, metadata, created_at, updated_at) \
             VALUES ($1, 'pending', $2::jsonb, now(), now()) RETURNING id",
        )
        .bind(user_id)
        .bind(serde_json::json!({"overage_kind": "translation", "job_id": job_id}).to_string())
        .fetch_one(&db)
        .await
        .unwrap();
        let key = format!("overage:translation:{user_id}:{job_id}");
        charge(&db, user_id, &key).await;
        let arguments = [
            Value::from("text"),
            Value::from(user_id),
            Value::Null,
            serde_json::json!({"translation_id": id, "overage_kind": "translation", "job_id": job_id}),
        ];
        let failure = Failure::new(super::super::NOT_RUNNABLE, "no Bedrock settings");
        jobs.retries_exhausted("AiTranslationJob", &arguments, &failure)
            .await;
        jobs.retries_exhausted("AiTranslationJob", &arguments, &failure)
            .await;
        let status: String = sqlx::query_scalar("SELECT status FROM ai_translations WHERE id = $1")
            .bind(id)
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(status, "failed");
        assert_eq!(refunds(&db, user_id).await, vec![format!("refund:{key}")]);
        let balance: i32 = sqlx::query_scalar("SELECT credit_balance FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(balance, 5);
    }
}
