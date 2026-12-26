//! `AiTranslationJob` (packs/ai_tools/app/jobs/ai_translation_job.rb), as Sidekiq runs it:
//!
//! - `perform(arabic_text, user_id, resume_id = nil, options = {})`: the row the controller saved
//!   (`options["translation_id"]`, the user's), `pending` moved to `processing` by the conditional
//!   update, a finished row left alone, one `AiModel.complete` with the job's prompts (the Ruby
//!   file's, as ported: `crate::ported`), `temperature`/`max_tokens` from the
//!   options and the job's Jev question; the reply shaped as `parse_openai_response` shapes it;
//!   then in one transaction the résumé's English summary (professional summary translations of a
//!   résumé) and the translation completed (`update!`, its validations).
//! - A retryable provider failure (`RETRYABLE_ERRORS`, the open breaker included) keeps the row
//!   `processing` with `retryable_error`, `last_error` and `error_code` merged into `metadata`, and
//!   raises; any other failure fails the row (`handle_translation_error`) and refunds its credit.
//! - `sidekiq_retry_in`: `AiCircuit.retry_delay(error) || 5 * (count + 1)`.
//! - `sidekiq_retries_exhausted`: the row's `fail_unfinished!` (and its refund), or the refund
//!   alone when the row is gone.
//!
//! Rails runs the job instead (it goes back before anything is written) when the options have no
//! `translation_id` (a job queued before the controller saved the row), name a work experience,
//! carry a `temperature`/`max_tokens` Ruby cannot convert, or when the résumé to update is gone or
//! (not a draft) already invalid: those write paths are not ported.

#[cfg(test)]
use std::path::Path;
use std::sync::OnceLock;
use std::time::SystemTime;

use regex::Regex;
use serde_json::{Map, Value, json};
use sqlx::Row;

use super::bedrock::{OPEN_ERROR, Reply, ruby_to_f, ruby_to_i};
#[cfg(test)]
use super::imports::heredoc;
use super::imports::{blank, index, record_id, ruby_strip, truthy};
use super::jobs::Jobs;
use super::sweeper::{json_object, truncate};
use super::{Failure, Outcome};
use crate::effects::as_json::ruby_float;
use crate::effects::pg::timestamp;
use crate::units::resume_update::has_arabic;
use crate::units::writes::{self, Stamp};

/// The job's Ruby file, under the Rails root.
#[cfg(test)]
const PATH: &str = "packs/ai_tools/app/jobs/ai_translation_job.rb";
/// The `check:` question `call_azure_openai_api` asks Jev.
const CHECK: &str = "Is the output an accurate, natural, professional English version of the CV text in the input, with nothing invented or left out?";
/// The Ruby lines this file mirrors; `from_ruby` fails when any changed.
#[cfg(test)]
const MIRRORED: &[&str] = &[
    "sidekiq_options retry: 3, backtrace: true",
    "sidekiq_retry_in { |count, error| AiCircuit.retry_delay(error) || 5 * (count + 1) }",
    "temperature: (@options[:temperature] || 0.7).to_f, max_tokens: (@options[:max_tokens] || 500).to_i,",
    "raise EmptyTranslationError, \"No translated job descriptions in the reply\" if @options[:job_descriptions] && !translated_jobs?(result)",
    "content = ProfessionalSummaryText.extract_from_markdown_fence(content) || content.to_s.strip",
    "english_text: parsed_content.to_json, # Store full response as english_text",
    "translation_notes: \"Response was not in expected JSON format\",",
    "score += 10 if result[:raw_response].length > 100",
    "english_text = ProfessionalSummaryText.normalize(result[:english_text]).to_s[0, 1000]",
    "backtrace: Array(error.backtrace).first(5)",
];
/// `RETRYABLE_ERRORS`.
const RETRYABLE: &[&str] = &[
    "RubyLLM::RateLimitError",
    "RubyLLM::OverloadedError",
    "RubyLLM::ServerError",
    "RubyLLM::ServiceUnavailableError",
    "Faraday::TimeoutError",
    "Faraday::ConnectionFailed",
    OPEN_ERROR,
];
const EMPTY_ERROR: &str = "AiTranslationJob::EmptyTranslationError";
/// `AiTranslation::STATUSES`.
const STATUSES: &[&str] = &["pending", "processing", "completed", "failed"];
const ARABIC_SUMMARY: &str =
    "Validation failed: Professional summary english must be translated to English with AI";

/// The job's four prompts (`<<~PROMPT` heredocs), the user ones split around `@arabic_text`.
#[derive(Debug)]
pub struct TranslationPrompts {
    summary_system: String,
    jobs_system: String,
    summary_user: (String, String),
    jobs_user: (String, String),
}

impl TranslationPrompts {
    /// The prompts as ported (`crate::ported`).
    pub fn load() -> Result<Self, String> {
        const KEY: &str = "translation_prompts";
        let pair = |field: &str| -> Result<(String, String), String> {
            match crate::ported::get(KEY)?
                .get(field)
                .and_then(|v| v.as_array())
                .map(Vec::as_slice)
            {
                Some([a, b]) => match (a.as_str(), b.as_str()) {
                    (Some(a), Some(b)) => Ok((a.to_string(), b.to_string())),
                    _ => Err(format!("ported.json: {KEY}.{field} is not two texts")),
                },
                _ => Err(format!("ported.json: {KEY}.{field} is not two texts")),
            }
        };
        Ok(Self {
            summary_system: crate::ported::field(KEY, "summary_system")?,
            jobs_system: crate::ported::field(KEY, "jobs_system")?,
            summary_user: pair("summary_user")?,
            jobs_user: pair("jobs_user")?,
        })
    }

    /// What `crate::ported` stores.
    #[cfg(test)]
    pub fn to_json(&self) -> Value {
        json!({
            "summary_system": self.summary_system,
            "jobs_system": self.jobs_system,
            "summary_user": [self.summary_user.0, self.summary_user.1],
            "jobs_user": [self.jobs_user.0, self.jobs_user.1],
        })
    }

    /// The prompts from the Ruby file Rails runs, for `crate::ported`: `Err` when it is not
    /// there, a prompt is not a plain heredoc Rust reads, or a mirrored line changed.
    #[cfg(test)]
    pub fn from_ruby(root: &Path) -> Result<Self, String> {
        let path = root.join(PATH);
        let source =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let check = format!("check: \"{CHECK}\")");
        for line in MIRRORED.iter().copied().chain([check.as_str()]) {
            if !source.contains(line) {
                return Err(format!("{PATH}: no longer has `{line}`"));
            }
        }
        // `#{' '}` is a literal space RuboCop asks for at a line's end.
        let read = |def: &str| -> Result<String, String> {
            Ok(heredoc(&source, def)?.replace("#{' '}", " "))
        };
        let system = |def: &str| -> Result<String, String> {
            let text = read(def)?;
            if text.contains("#{") {
                return Err(format!("{} interpolates", def.trim()));
            }
            Ok(text)
        };
        let user = |def: &str| -> Result<(String, String), String> {
            let text = read(def)?;
            let (before, after) = text
                .split_once("#{@arabic_text}")
                .ok_or_else(|| format!("{} without #{{@arabic_text}}", def.trim()))?;
            if before.contains("#{") || after.contains("#{") {
                return Err(format!("{} interpolates more", def.trim()));
            }
            Ok((before.to_string(), after.to_string()))
        };
        Ok(Self {
            summary_system: system("def build_professional_summary_system_prompt\n")?,
            jobs_system: system("def build_job_descriptions_system_prompt\n")?,
            summary_user: user("def build_professional_summary_user_prompt\n")?,
            jobs_user: user("def build_job_descriptions_user_prompt\n")?,
        })
    }

    fn system(&self, jobs: bool) -> &str {
        if jobs {
            &self.jobs_system
        } else {
            &self.summary_system
        }
    }

    fn user(&self, jobs: bool, arabic_text: &str) -> String {
        let (before, after) = if jobs {
            &self.jobs_user
        } else {
            &self.summary_user
        };
        format!("{before}{arabic_text}{after}")
    }
}

/// The job's arguments, as Rust reads them.
struct Args {
    arabic_text: String,
    user_id: i64,
    resume_id: Option<i64>,
    options: Map<String, Value>,
}

impl Args {
    fn read(arguments: &[Value]) -> Option<Self> {
        if !(2..=4).contains(&arguments.len()) {
            return None;
        }
        let arabic_text = arguments[0].as_str()?.to_string();
        let user_id = record_id(&arguments[1])?;
        let resume_id = match arguments.get(2) {
            None | Some(Value::Null) => None,
            Some(id) => Some(record_id(id)?),
        };
        let options = match arguments.get(3) {
            None => Map::new(),
            Some(Value::Object(options)) => options.clone(),
            Some(_) => return None,
        };
        Some(Self {
            arabic_text,
            user_id,
            resume_id,
            options,
        })
    }

    fn jobs(&self) -> bool {
        truthy(self.options.get("job_descriptions"))
    }

    /// `update_resume_with_translation` writes the résumé's summary.
    fn updates_summary(&self) -> bool {
        self.resume_id.is_some() && !self.jobs() && truthy(self.options.get("professional_summary"))
    }

    /// `(@options[:temperature] || 0.7).to_f`; `None` for a value without `to_f`.
    fn temperature(&self) -> Option<f64> {
        match self.options.get("temperature") {
            None | Some(Value::Null | Value::Bool(false)) => Some(0.7),
            Some(Value::Number(n)) => n.as_f64(),
            Some(Value::String(s)) => Some(ruby_to_f(s)),
            Some(_) => None,
        }
    }

    /// `(@options[:max_tokens] || 500).to_i`; `None` for a value without `to_i`.
    fn max_tokens(&self) -> Option<i64> {
        match self.options.get("max_tokens") {
            None | Some(Value::Null | Value::Bool(false)) => Some(500),
            Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f.trunc() as i64)),
            Some(Value::String(s)) => Some(ruby_to_i(s)),
            Some(_) => None,
        }
    }
}

/// The translation row's attributes `update!` validates and writes, as the job holds them.
#[derive(Clone, Debug)]
struct Translation {
    id: i64,
    user_exists: bool,
    arabic_text: Option<String>,
    english_text: Option<String>,
    translation_quality: Option<String>,
    status: String,
    ai_model: Option<String>,
    tokens_used: Option<i64>,
    metadata: Map<String, Value>,
}

impl Translation {
    /// `AiTranslation`'s validations, in the order Rails adds their messages.
    fn errors(&self) -> Vec<&'static str> {
        let mut errors = Vec::new();
        if !self.user_exists {
            errors.push("User must exist");
        }
        let arabic = self.arabic_text.as_deref();
        if writes::blank(arabic) {
            errors.push("Arabic text can't be blank");
        }
        let length = arabic.map_or(0, |t| t.chars().count());
        if length < 5 {
            errors.push("Arabic text is too short (minimum is 5 characters)");
        } else if length > 5000 {
            errors.push("Arabic text is too long (maximum is 5000 characters)");
        }
        if self
            .english_text
            .as_deref()
            .is_some_and(|t| t.chars().count() > 5000)
        {
            errors.push("English text is too long (maximum is 5000 characters)");
        }
        if self
            .translation_quality
            .as_deref()
            .is_some_and(|q| !["low", "medium", "high"].contains(&q))
        {
            errors.push("Translation quality is not included in the list");
        }
        if !STATUSES.contains(&self.status.as_str()) {
            errors.push("Status is not included in the list");
        }
        if writes::blank(self.ai_model.as_deref()) {
            errors.push("Ai model can't be blank");
        }
        if self.tokens_used.is_some_and(|t| t <= 0) {
            errors.push("Tokens used must be greater than 0");
        }
        errors
    }

    fn validate(&self) -> Result<(), Failure> {
        let errors = self.errors();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(Failure::new(
                "ActiveRecord::RecordInvalid",
                format!("Validation failed: {}", errors.join(", ")),
            ))
        }
    }

    /// `update!`'s write: every attribute it holds (the unchanged ones keep their values) and
    /// `updated_at`.
    async fn write(&self, conn: &mut sqlx::PgConnection) -> Result<(), Failure> {
        sqlx::query(
            "UPDATE ai_translations SET english_text = $2, translation_quality = $3, \
             tokens_used = $4, status = $5, metadata = $6::jsonb, updated_at = $7::timestamp \
             WHERE id = $1",
        )
        .bind(self.id)
        .bind(&self.english_text)
        .bind(&self.translation_quality)
        .bind(self.tokens_used)
        .bind(&self.status)
        .bind(Value::Object(self.metadata.clone()).to_string())
        .bind(timestamp(SystemTime::now()))
        .execute(conn)
        .await
        .map_err(Failure::pg)?;
        Ok(())
    }
}

/// `parse_openai_response`'s result.
struct Parsed {
    jobs: Option<Value>,
    english_text: Option<Value>,
    skills: Vec<Value>,
    notes: Option<Value>,
    tokens_used: i64,
    raw_response: String,
}

impl Jobs {
    /// `AiTranslationJob#perform`.
    pub(super) async fn translation(&self, arguments: &[Value]) -> Result<Outcome, Failure> {
        let Some(args) = Args::read(arguments) else {
            return Ok(Outcome::Rails("arguments Rust does not read".into()));
        };
        let Ok(ai) = &self.ai else {
            return Ok(Outcome::Rails("no Bedrock settings".into()));
        };
        let prompts = match &self.translation_prompts {
            Ok(prompts) => prompts,
            Err(why) => return Ok(Outcome::Rails(why.clone())),
        };
        let Some(translation_id) = args
            .options
            .get("translation_id")
            .filter(|v| !blank(Some(v)))
            .map(record_id)
        else {
            return Ok(Outcome::Rails("no translation_id (found by job_id)".into()));
        };
        let Some(translation_id) = translation_id else {
            return Ok(Outcome::Rails("a translation_id Rust does not read".into()));
        };
        if args.resume_id.is_some()
            && !args.jobs()
            && truthy(args.options.get("work_experience_id"))
        {
            return Ok(Outcome::Rails("a work experience translation".into()));
        }
        let (Some(temperature), Some(max_tokens)) = (args.temperature(), args.max_tokens()) else {
            return Ok(Outcome::Rails(
                "temperature or max_tokens without to_f/to_i".into(),
            ));
        };
        if args.updates_summary() {
            let resume_id = args.resume_id.expect("a résumé");
            match self.resume_row(resume_id, args.user_id).await? {
                None => return Ok(Outcome::Rails("the résumé to update is gone".into())),
                Some(row) => {
                    let draft = row.get("is_draft") == Some(&Value::Bool(true));
                    if !draft && writes::resume_valid(&row) != Some(true) {
                        return Ok(Outcome::Rails("the résumé to update is invalid".into()));
                    }
                }
            }
        }
        let Some(mut translation) = self.translation_row(translation_id, args.user_id).await?
        else {
            eprintln!("worker: AI Translation {translation_id} is gone");
            return Ok(Outcome::Done);
        };
        if translation.status == "pending" {
            sqlx::query(
                "UPDATE ai_translations SET status = 'processing', updated_at = $2::timestamp \
                 WHERE id = $1 AND status = 'pending'",
            )
            .bind(translation.id)
            .bind(timestamp(SystemTime::now()))
            .execute(&self.db)
            .await
            .map_err(Failure::pg)?;
            match self.translation_row(translation_id, args.user_id).await? {
                Some(row) => translation = row,
                None => {
                    return Err(Failure::new(
                        "ActiveRecord::RecordNotFound",
                        format!("Couldn't find AiTranslation with 'id'={translation_id}"),
                    ));
                }
            }
        }
        if translation.status == "completed" || translation.status == "failed" {
            return Ok(Outcome::Done);
        }
        let jobs = args.jobs();
        let reply = ai
            .complete(
                prompts.system(jobs),
                &prompts.user(jobs, &args.arabic_text),
                temperature,
                max_tokens,
                Some(CHECK),
            )
            .await;
        let reply = match reply {
            Ok(reply) => reply,
            Err(failure) if RETRYABLE.contains(&failure.class.as_str()) => {
                self.mark_retryable(&translation, &failure).await?;
                return Err(failure);
            }
            Err(failure) => return self.translation_failed(translation, &args, failure).await,
        };
        let parsed = match parse(&reply, jobs) {
            Ok(parsed) => parsed,
            Err(failure) => return self.translation_failed(translation, &args, failure).await,
        };
        if jobs && !translated_jobs(parsed.jobs.as_ref()) {
            let failure = Failure::new(EMPTY_ERROR, "No translated job descriptions in the reply");
            return self.translation_failed(translation, &args, failure).await;
        }
        // `update_translation_success` assigns before it validates: a failed save leaves the
        // attributes on the record, and `handle_translation_error` saves them with the failure.
        let mut dirty = translation.clone();
        match self.save_translation(&args, &mut dirty, &parsed).await {
            Ok(()) => Ok(Outcome::Done),
            Err(failure) => self.translation_failed(dirty, &args, failure).await,
        }
    }

    async fn resume_row(
        &self,
        resume_id: i64,
        user_id: i64,
    ) -> Result<Option<Map<String, Value>>, Failure> {
        let text: Option<String> = sqlx::query_scalar(
            "SELECT row_to_json(r)::text FROM (SELECT * FROM resumes \
             WHERE id = $1 AND user_id = $2 LIMIT 1) r",
        )
        .bind(resume_id)
        .bind(user_id)
        .fetch_optional(&self.db)
        .await
        .map_err(Failure::pg)?;
        Ok(text.and_then(|text| serde_json::from_str(&text).ok()))
    }

    /// `AiTranslation.where(user_id:).find_by(id:)`.
    async fn translation_row(&self, id: i64, user_id: i64) -> Result<Option<Translation>, Failure> {
        let row = sqlx::query(
            "SELECT t.id, t.arabic_text, t.english_text, t.translation_quality, t.status, \
             t.ai_model, t.tokens_used::bigint AS tokens_used, t.metadata::text AS metadata, \
             EXISTS (SELECT 1 FROM users u WHERE u.id = t.user_id) AS user_exists \
             FROM ai_translations t WHERE t.user_id = $1 AND t.id = $2 LIMIT 1",
        )
        .bind(user_id)
        .bind(id)
        .fetch_optional(&self.db)
        .await
        .map_err(Failure::pg)?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(Translation {
            id: row.get("id"),
            user_exists: row.get("user_exists"),
            arabic_text: row.get("arabic_text"),
            english_text: row.get("english_text"),
            translation_quality: row.get("translation_quality"),
            status: row.get::<Option<String>, _>("status").unwrap_or_default(),
            ai_model: row.get("ai_model"),
            tokens_used: row.get("tokens_used"),
            metadata: json_object(row.get("metadata"))?,
        }))
    }

    /// `mark_translation_retryable`: `update!(status: "processing", metadata: merged)`, a write
    /// only when something changes.
    async fn mark_retryable(
        &self,
        translation: &Translation,
        failure: &Failure,
    ) -> Result<(), Failure> {
        let mut next = translation.clone();
        next.status = "processing".into();
        next.metadata
            .insert("retryable_error".into(), Value::Bool(true));
        next.metadata
            .insert("last_error".into(), Value::from(failure.message.as_str()));
        next.metadata
            .insert("error_code".into(), Value::from(error_code_for(failure)));
        next.validate()?;
        if next.status != translation.status || next.metadata != translation.metadata {
            let mut conn = self.db.acquire().await.map_err(Failure::pg)?;
            next.write(&mut conn).await?;
        }
        eprintln!(
            "worker: AI Translation transient failure for user, translation {}: {}: {}",
            translation.id, failure.class, failure.message
        );
        Ok(())
    }

    /// `handle_translation_error`: the row failed (`update!`), then the job's refund.
    async fn translation_failed(
        &self,
        mut translation: Translation,
        args: &Args,
        failure: Failure,
    ) -> Result<Outcome, Failure> {
        translation.status = "failed".into();
        translation.english_text = Some(truncate(
            &format!("Translation failed: {}", failure.message),
            5000,
        ));
        translation
            .metadata
            .insert("error".into(), Value::from(failure.message.as_str()));
        translation
            .metadata
            .insert("error_code".into(), Value::from(error_code_for(&failure)));
        // No Ruby backtrace in Rust (rust/README.md Worker).
        translation
            .metadata
            .insert("backtrace".into(), Value::Array(Vec::new()));
        translation.validate()?;
        let mut conn = self.db.acquire().await.map_err(Failure::pg)?;
        translation.write(&mut conn).await?;
        drop(conn);
        self.translation_refund_overage(args.user_id, &args.options)
            .await?;
        eprintln!(
            "worker: AI Translation {} failed: {}: {}",
            translation.id, failure.class, failure.message
        );
        Ok(Outcome::Done)
    }

    /// The transaction: `update_resume_with_translation`, then `update_translation_success`.
    /// `translation` holds the attributes as assigned, also when the save fails.
    async fn save_translation(
        &self,
        args: &Args,
        translation: &mut Translation,
        parsed: &Parsed,
    ) -> Result<(), Failure> {
        let mut tx = self.db.begin().await.map_err(Failure::pg)?;
        let mut resume_updated_at = None;
        let english_present = !blank(parsed.english_text.as_ref());
        if args.updates_summary() && english_present {
            let resume_id = args.resume_id.expect("a résumé");
            let text: Option<String> = sqlx::query_scalar(
                "SELECT row_to_json(r)::text FROM (SELECT * FROM resumes \
                 WHERE id = $1 AND user_id = $2 LIMIT 1) r",
            )
            .bind(resume_id)
            .bind(args.user_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(Failure::pg)?;
            let Some(row) = text.and_then(|t| serde_json::from_str::<Map<String, Value>>(&t).ok())
            else {
                return Err(Failure::new(
                    "ActiveRecord::RecordNotFound",
                    "Couldn't find Resume with [WHERE \"resumes\".\"id\" = $1 AND \"resumes\".\"user_id\" = $2]",
                ));
            };
            let summary: String = ruby_to_s(&normalize(parsed.english_text.as_ref()))
                .chars()
                .take(1000)
                .collect();
            let english_before = row
                .get("professional_summary_english")
                .and_then(Value::as_str);
            let summary_before = row.get("summary").and_then(Value::as_str);
            let english_changed = english_before != Some(summary.as_str());
            let summary_changed = summary_before != Some(summary.as_str());
            if english_changed && has_arabic(&summary) {
                return Err(Failure::new("ActiveRecord::RecordInvalid", ARABIC_SUMMARY));
            }
            let stamp = if english_changed || summary_changed {
                let now = Stamp::now();
                sqlx::query(
                    "UPDATE resumes SET professional_summary_english = $2, summary = $3, \
                     updated_at = $4::timestamp WHERE id = $1",
                )
                .bind(resume_id)
                .bind(&summary)
                .bind(&summary)
                .bind(now.column())
                .execute(&mut *tx)
                .await
                .map_err(Failure::pg)?;
                Some(now)
            } else {
                row.get("updated_at")
                    .and_then(Value::as_str)
                    .and_then(Stamp::from_row)
            };
            resume_updated_at = stamp.map(|s| s.iso8601(6));
        }
        translation.english_text = parsed.english_text.as_ref().and_then(|v| match v {
            Value::Null => None,
            other => Some(ruby_to_s(&Some(other.clone()))),
        });
        translation.translation_quality = Some(quality(parsed).into());
        translation.tokens_used = Some(parsed.tokens_used);
        translation.status = "completed".into();
        let mut additions = Map::new();
        additions.insert(
            "skills_extracted".into(),
            Value::Array(parsed.skills.clone()),
        );
        if let Some(notes) = parsed.notes.as_ref().filter(|n| !n.is_null()) {
            additions.insert("translation_notes".into(), notes.clone());
        }
        additions.insert(
            "raw_response".into(),
            Value::from(parsed.raw_response.as_str()),
        );
        if let Some(at) = resume_updated_at {
            additions.insert("resume_updated_at".into(), Value::from(at));
        }
        translation.metadata.extend(additions);
        translation.validate()?;
        translation.write(&mut tx).await?;
        tx.commit().await.map_err(Failure::pg)
    }

    /// `sidekiq_retries_exhausted`.
    pub(super) async fn translation_exhausted(
        &self,
        arguments: &[Value],
        failure: &Failure,
    ) -> Result<(), Failure> {
        let Some(user_id) = arguments.get(1).and_then(record_id) else {
            return Ok(());
        };
        let options = match arguments.get(3) {
            Some(Value::Object(options)) => options.clone(),
            _ => Map::new(),
        };
        let found: Option<i64> = if !blank(options.get("translation_id")) {
            match options.get("translation_id").and_then(record_id) {
                Some(id) => sqlx::query_scalar(
                    "SELECT id FROM ai_translations WHERE user_id = $1 AND id = $2 LIMIT 1",
                )
                .bind(user_id)
                .bind(id)
                .fetch_optional(&self.db)
                .await
                .map_err(Failure::pg)?,
                None => None,
            }
        } else if let Some(job_id) = super::sweeper::present(options.get("job_id")) {
            sqlx::query_scalar(
                "SELECT id FROM ai_translations WHERE user_id = $1 AND (metadata @> $2::jsonb) \
                 ORDER BY created_at DESC LIMIT 1",
            )
            .bind(user_id)
            .bind(json!({"job_id": job_id}).to_string())
            .fetch_optional(&self.db)
            .await
            .map_err(Failure::pg)?
        } else {
            None
        };
        match found {
            Some(id) => {
                self.translation_fail_unfinished(id, &failure.message, error_code_for(failure))
                    .await?;
            }
            None => self.translation_refund_overage(user_id, &options).await?,
        }
        Ok(())
    }
}

/// `AiTranslationJob.error_code_for(error)`.
fn error_code_for(failure: &Failure) -> &'static str {
    static KEY: OnceLock<Regex> = OnceLock::new();
    let class = failure.class.as_str();
    match class {
        "RubyLLM::UnauthorizedError" => "ai_key_invalid",
        "RubyLLM::ForbiddenError" => {
            let key = KEY.get_or_init(|| {
                Regex::new(r"(?i)security token|UnrecognizedClient|signature").expect("regex")
            });
            if key.is_match(&failure.message) {
                "ai_key_invalid"
            } else {
                "ai_no_model_access"
            }
        }
        _ if RETRYABLE.contains(&class) => "ai_unavailable",
        "RubyLLM::PaymentRequiredError" => "ai_billing",
        "RubyLLM::BadRequestError" | "RubyLLM::ContextLengthExceededError" => "ai_bad_request",
        "RubyLLM::ConfigurationError" | "RubyLLM::ModelNotFoundError" => "ai_config",
        EMPTY_ERROR => "ai_empty_reply",
        _ => "internal",
    }
}

/// `parse_openai_response(response)`.
fn parse(reply: &Reply, jobs: bool) -> Result<Parsed, Failure> {
    let Some(content) = reply.content.as_deref() else {
        return Err(Failure::new(
            "NoMethodError",
            "undefined method `match' for nil",
        ));
    };
    let content = fence(content).unwrap_or_else(|| ruby_strip(content).to_string());
    let tokens_used = reply.input_tokens.unwrap_or(0) + reply.output_tokens.unwrap_or(0);
    let Ok(parsed) = serde_json::from_str::<Value>(&content) else {
        return Ok(Parsed {
            jobs: None,
            english_text: normalize(Some(&Value::from(content.as_str()))),
            skills: Vec::new(),
            notes: Some(Value::from("Response was not in expected JSON format")),
            tokens_used,
            raw_response: content,
        });
    };
    if jobs {
        let found = index(&parsed, "jobs")?;
        let jobs = if truthy(found.as_ref()) {
            found
        } else {
            Some(Value::Array(Vec::new()))
        };
        Ok(Parsed {
            jobs,
            english_text: Some(Value::from(active_support_json(&parsed))),
            skills: normalize_skills(index(&parsed, "skills_extracted")?),
            notes: index(&parsed, "translation_notes")?,
            tokens_used,
            raw_response: content,
        })
    } else {
        let english = index(&parsed, "english_text")?;
        Ok(Parsed {
            jobs: None,
            english_text: normalize(english.as_ref()),
            skills: normalize_skills(index(&parsed, "skills_extracted")?),
            notes: index(&parsed, "translation_notes")?,
            tokens_used,
            raw_response: content,
        })
    }
}

/// `ProfessionalSummaryText.extract_from_markdown_fence(text)`: the whole text one fenced block.
fn fence(text: &str) -> Option<String> {
    static FENCE: OnceLock<Regex> = OnceLock::new();
    let fence = FENCE.get_or_init(|| {
        Regex::new(r"(?s)\A```(?:json)?(?-u:\s)*(.*?)(?-u:\s)*```\z").expect("regex")
    });
    fence
        .captures(text)
        .map(|found| ruby_strip(&found[1]).to_string())
}

/// `ProfessionalSummaryText.normalize(text)`: nil for a blank one, else the text stripped, out of
/// its fence and out of a JSON object's `english_text`/`professional_summary`/`summary`.
fn normalize(text: Option<&Value>) -> Option<Value> {
    if blank(text) {
        return None;
    }
    let value = ruby_to_s(&text.cloned());
    let value = ruby_strip(&value).to_string();
    let value = fence(&value).unwrap_or(value);
    Some(extract_from_json_object(&value).unwrap_or(Value::from(value)))
}

/// `ProfessionalSummaryText.extract_from_json_object(text)`.
fn extract_from_json_object(text: &str) -> Option<Value> {
    if !text.starts_with('{') && !text.starts_with('[') {
        return None;
    }
    let Value::Object(parsed) = serde_json::from_str::<Value>(text).ok()? else {
        return None;
    };
    ["english_text", "professional_summary", "summary"]
        .iter()
        .find_map(|key| parsed.get(*key).filter(|v| !blank(Some(v))).cloned())
}

/// Ruby's `to_s` of a value from `JSON.parse`, as a string column casts it: nil is empty. An
/// array or object is written as JSON, not Ruby's `inspect` (rust/README.md Worker).
fn ruby_to_s(value: &Option<Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => match n.as_f64() {
            Some(f) if n.is_f64() => ruby_float(f),
            _ => n.to_string(),
        },
        Some(other) => other.to_string(),
    }
}

/// ActiveSupport's `to_json`: JSON in the parsed order, with `<`, `>`, `&`, U+2028 and U+2029
/// escaped. Floats are spelled as serde_json spells them (rust/README.md Worker).
pub(super) fn active_support_json(value: &Value) -> String {
    let mut out = String::new();
    for c in value.to_string().chars() {
        match c {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c => out.push(c),
        }
    }
    out
}

/// `normalize_skills`: `Array(skills)`, a string taken as a skill's name, anything without a
/// name dropped.
fn normalize_skills(skills: Option<Value>) -> Vec<Value> {
    let items = match skills {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items,
        Some(Value::Object(map)) => map
            .into_iter()
            .map(|(k, v)| Value::Array(vec![Value::from(k), v]))
            .collect(),
        Some(other) => vec![other],
    };
    items
        .into_iter()
        .filter_map(|skill| {
            let skill = match skill {
                Value::String(name) => json!({"name": name}),
                Value::Object(map) => Value::Object(map),
                _ => return None,
            };
            let named = match skill.get("name") {
                None | Some(Value::Null) => false,
                Some(Value::String(name)) => !stripped_blank(name),
                Some(_) => true,
            };
            named.then_some(skill)
        })
        .collect()
}

/// `text.to_s.strip.present?` is false.
fn stripped_blank(text: &str) -> bool {
    ruby_strip(text).chars().all(char::is_whitespace)
}

/// `translated_jobs?(result)`.
fn translated_jobs(jobs: Option<&Value>) -> bool {
    let items = match jobs {
        None | Some(Value::Null) => return false,
        Some(Value::Array(items)) => items.clone(),
        // `Array(hash)` gives pairs, never a Hash.
        Some(Value::Object(_)) => return false,
        Some(other) => vec![other.clone()],
    };
    items.iter().any(|job| {
        let Value::Object(job) = job else {
            return false;
        };
        let lines = match job.get("responsibilities_english") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(lines)) => lines.clone(),
            Some(Value::Object(map)) => map
                .iter()
                .map(|(k, v)| Value::Array(vec![Value::from(k.as_str()), v.clone()]))
                .collect(),
            Some(other) => vec![other.clone()],
        };
        lines.iter().any(|line| match line {
            Value::Null => false,
            Value::String(s) => !stripped_blank(s),
            _ => true,
        })
    })
}

/// `calculate_quality_score`.
fn quality(parsed: &Parsed) -> &'static str {
    let mut score = 0;
    if !blank(parsed.english_text.as_ref()) {
        score += 50;
    }
    if !parsed.skills.is_empty() {
        score += 25;
    }
    if !blank(parsed.notes.as_ref()) {
        score += 15;
    }
    if parsed.raw_response.chars().count() > 100 {
        score += 10;
    }
    match score {
        0..=50 => "low",
        51..=85 => "medium",
        _ => "high",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(text: &str) -> Reply {
        Reply {
            content: Some(text.into()),
            input_tokens: Some(100),
            output_tokens: Some(50),
        }
    }

    #[test]
    fn reads_the_four_prompts() {
        let prompts = TranslationPrompts::load().unwrap();
        assert!(prompts.summary_system.starts_with(
            "You are an AI assistant specialized in translating Arabic text to professional English for resumes and CVs. \nYour task is to:\n"
        ));
        assert!(prompts.jobs_system.contains("\n  \"jobs\": [\n"));
        let user = prompts.user(false, "نص");
        assert!(user.contains("\n\n\"نص\"\n\n"), "{user}");
        let jobs = prompts.user(true, "X");
        assert!(jobs.contains("\"---\":\n\nX\n\nIMPORTANT: Translate ALL text provided, even if it's just a short phrase or job title. \n"), "{jobs}");
    }

    #[test]
    fn parses_replies_as_the_job_does() {
        let summary = parse(
            &reply("```json\n{\"english_text\": \" Led teams \", \"skills_extracted\": [\"Go\", {\"name\": \" \"}, {\"name\": \"Rust\", \"level\": \"expert\"}, 5], \"translation_notes\": \"ok\"}\n```"),
            false,
        )
        .unwrap();
        assert_eq!(summary.english_text, Some(Value::from("Led teams")));
        assert_eq!(
            summary.skills,
            vec![
                json!({"name": "Go"}),
                json!({"name": "Rust", "level": "expert"})
            ]
        );
        assert_eq!(summary.tokens_used, 150);
        assert_eq!(quality(&summary), "high");
        let plain = parse(&reply("Just text"), false).unwrap();
        assert_eq!(plain.english_text, Some(Value::from("Just text")));
        assert_eq!(quality(&plain), "medium");
        let jobs = parse(
            &reply("{\"jobs\": [{\"responsibilities_english\": [\"<a>\"]}]}"),
            true,
        )
        .unwrap();
        assert_eq!(
            jobs.english_text,
            Some(Value::from(
                "{\"jobs\":[{\"responsibilities_english\":[\"\\u003ca\\u003e\"]}]}"
            ))
        );
        assert!(translated_jobs(jobs.jobs.as_ref()));
        let empty = parse(
            &reply("{\"jobs\": [{\"responsibilities_english\": [\" \"]}]}"),
            true,
        )
        .unwrap();
        assert!(!translated_jobs(empty.jobs.as_ref()));
        let none = Reply {
            content: None,
            input_tokens: None,
            output_tokens: None,
        };
        assert_eq!(
            parse(&none, false).err().unwrap().message,
            "undefined method `match' for nil"
        );
        assert_eq!(
            parse(&reply("[1]"), false).err().unwrap().class,
            "TypeError"
        );
    }

    #[test]
    fn normalizes_summaries_as_ruby_does() {
        assert_eq!(normalize(Some(&Value::from("  "))), None);
        assert_eq!(
            normalize(Some(&Value::from("{\"summary\": \"S\"}"))),
            Some(Value::from("S"))
        );
        assert_eq!(
            normalize(Some(&Value::from("```\nT\n```"))),
            Some(Value::from("T"))
        );
    }

    #[test]
    fn spells_floats_as_ruby_does() {
        assert_eq!(ruby_float(1e20), "1.0e+20");
        assert_eq!(ruby_float(1e15), "1.0e+15");
        assert_eq!(ruby_float(100_000_000_000_000.0), "100000000000000.0");
        assert_eq!(ruby_float(1.5e-5), "1.5e-05");
        assert_eq!(ruby_float(0.0001), "0.0001");
        assert_eq!(ruby_float(2.5), "2.5");
    }

    #[test]
    fn maps_error_codes_as_the_job_does() {
        let code = |class: &str, message: &str| error_code_for(&Failure::new(class, message));
        assert_eq!(
            code("RubyLLM::ForbiddenError", "The Signature does not match"),
            "ai_key_invalid"
        );
        assert_eq!(
            code("RubyLLM::ForbiddenError", "no access"),
            "ai_no_model_access"
        );
        assert_eq!(code(OPEN_ERROR, "x"), "ai_unavailable");
        assert_eq!(code("RubyLLM::BadRequestError", "x"), "ai_bad_request");
        assert_eq!(code(EMPTY_ERROR, "x"), "ai_empty_reply");
        assert_eq!(code("TypeError", "x"), "internal");
    }

    #[test]
    fn validates_as_the_model_does() {
        let mut t = Translation {
            id: 1,
            user_exists: true,
            arabic_text: Some("نص عربي طويل".into()),
            english_text: Some("x".repeat(5001)),
            translation_quality: Some("high".into()),
            status: "completed".into(),
            ai_model: Some("m".into()),
            tokens_used: Some(0),
            metadata: Map::new(),
        };
        assert_eq!(
            t.validate().err().unwrap().message,
            "Validation failed: English text is too long (maximum is 5000 characters), Tokens used must be greater than 0"
        );
        t.english_text = None;
        t.tokens_used = None;
        assert!(t.validate().is_ok());
    }
}
