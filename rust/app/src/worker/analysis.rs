//! `CvAnalysisJob` (packs/ai_tools/app/jobs/cv_analysis_job.rb), as Sidekiq runs it:
//!
//! - `perform(cv_analysis_id)`: the row (`find`), a finished one left alone, `mark_processing!`
//!   (`update!`: status, `progress: 3`, no error; validations), then the two parts (`PARTS`:
//!   scores, details) side by side, each one streamed `AiModel.complete` (ConverseStream) with its
//!   system prompt, the shared user prompt, temperature 0.3, 8000 tokens and the job's Jev
//!   question. Every chunk's characters move `progress` as `ProgressTracker` does (5-95 %, only
//!   up, at most every 0.75 s, `update_column`). Both parts are waited for; the first failure in
//!   `PARTS` order is raised. The replies' JSON merged as `merge_parts` does, then
//!   `mark_completed!` (status, `progress: 100`, results, `AiModel.default`, the tokens).
//! - `sidekiq_retry_in`: `AiCircuit.retry_delay(error)`, else Sidekiq's own.
//! - `sidekiq_retries_exhausted`: `fail_unfinished!(error.message)` under the row lock.
//!
//! The prompts are the Ruby file's, as ported (`crate::ported`). An
//! `extracted_text` Rust cannot decrypt sends the job back to Rails before anything is written.

#[cfg(test)]
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Map, Value};
use sqlx::Row;

use super::imports::{index, json_body, record_id, truthy};
use super::jobs::Jobs;
use super::{Failure, Outcome};
use crate::effects::pg::timestamp;
use crate::units::writes;

#[cfg(test)]
const PATH: &str = "packs/ai_tools/app/jobs/cv_analysis_job.rb";
const CHECK: &str =
    "Is the output a specific, accurate and useful analysis of the CV in the input?";
/// The Ruby lines this file mirrors; `from_ruby` fails when any changed.
#[cfg(test)]
const MIRRORED: &[&str] = &[
    "sidekiq_options queue: :default, retry: 3",
    "sidekiq_retry_in { |_count, error| AiCircuit.retry_delay(error) }",
    "CvAnalysis.find_by(id: job[\"args\"].first)&.fail_unfinished!(error.message)",
    "PARTS = %i[scores details].freeze",
    "\"ar\" => { scores: 5500, details: 3200 },",
    "\"en\" => { scores: 4500, details: 2600 }",
    "return if @analysis.completed? || @analysis.failed?",
    "temperature: 0.3, max_tokens: 8000,",
    "tracker.add(part, chunk.content.to_s.length)",
    "tracker = ProgressTracker.new(@analysis, EXPECTED_CHARS.fetch(@analysis.language, EXPECTED_CHARS[\"en\"]))",
    "language = @analysis.language == \"ar\" ? \"Arabic\" : \"English\"",
    "context << \"Target Job: #{target_job}\" if target_job.present?",
    "context << \"Target Industry: #{target_industry}\" if target_industry.present?",
    "context_text = context.any? ? \"\\n\\nContext for Analysis:\\n#{context.join(\"\\n\")}\" : \"\"",
    "JSON.parse(AiModel.json_body(response.content))",
    "raise \"Failed to parse AI response as JSON: #{e.message}\"",
    "\"overall_score\" => scores[\"overall_score\"] || 0,",
    "\"section_scores\" => scores[\"section_scores\"] || {},",
    "\"strengths\" => scores[\"strengths\"] || [],",
    "\"improvements\" => scores[\"improvements\"] || [],",
    "\"ats_tips\" => scores[\"ats_tips\"] || [],",
    "\"detailed_feedback\" => details[\"detailed_feedback\"] || {},",
    "\"keyword_analysis\" => details[\"keyword_analysis\"] || {}",
    "model: AiModel.default,",
    "tokens: replies.values.sum { |response| AiModel.token_count(response) || 0 }",
    "THROTTLE_SECONDS = 0.75",
    "FLOOR = 5",
    "CEILING = 95",
    "(FLOOR + (CEILING - FLOOR) * ratio).round.clamp(FLOOR, CEILING)",
];
const SYSTEM_PART: &str = "#{part == :scores ? scores_instructions : details_instructions}";
const THROTTLE: Duration = Duration::from_millis(750);

/// The job's prompts: the system frame and the two parts' instructions, the user prompt split
/// around its two interpolations.
#[derive(Debug)]
pub struct AnalysisPrompts {
    system: String,
    scores: String,
    details: String,
    user: String,
}

impl AnalysisPrompts {
    /// The prompts as ported (`crate::ported`).
    pub fn load() -> Result<Self, String> {
        const KEY: &str = "analysis_prompts";
        Ok(Self {
            system: crate::ported::field(KEY, "system")?,
            scores: crate::ported::field(KEY, "scores")?,
            details: crate::ported::field(KEY, "details")?,
            user: crate::ported::field(KEY, "user")?,
        })
    }

    /// What `crate::ported` stores.
    #[cfg(test)]
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "system": self.system,
            "scores": self.scores,
            "details": self.details,
            "user": self.user,
        })
    }

    /// The prompts from the Ruby file Rails runs under `root`, for `crate::ported`.
    #[cfg(test)]
    pub fn from_ruby(root: &Path) -> Result<Self, String> {
        let path = root.join(PATH);
        let source =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let check = format!("check: \"{CHECK}\") do |chunk|");
        for line in MIRRORED.iter().copied().chain([check.as_str()]) {
            if !source.contains(line) {
                return Err(format!("{PATH}: no longer has `{line}`"));
            }
        }
        let plain = |def: &str| -> Result<String, String> {
            let text = heredoc_in(&source, def)?;
            if text.contains("#{") {
                return Err(format!("{} interpolates", def.trim()));
            }
            Ok(text)
        };
        let system = heredoc_in(&source, "def build_system_prompt(part)\n")?;
        let rest = system.replace("#{language}", "").replace(SYSTEM_PART, "");
        if rest.contains("#{") || system.matches(SYSTEM_PART).count() != 1 {
            return Err("build_system_prompt interpolates something else".into());
        }
        let user = heredoc_in(
            &source,
            "def build_user_prompt(extracted_text, target_job, target_industry)\n",
        )?;
        let rest = user
            .replace("#{context_text}", "")
            .replace("#{extracted_text}", "");
        if rest.contains("#{")
            || user.matches("#{context_text}").count() != 1
            || user.matches("#{extracted_text}").count() != 1
        {
            return Err("build_user_prompt interpolates something else".into());
        }
        Ok(Self {
            system,
            scores: plain("def scores_instructions\n")?,
            details: plain("def details_instructions\n")?,
            user,
        })
    }

    /// `build_system_prompt(part)`.
    fn system(&self, part: Part, language: Option<&str>) -> String {
        let language = if language == Some("ar") {
            "Arabic"
        } else {
            "English"
        };
        let instructions = match part {
            Part::Scores => &self.scores,
            Part::Details => &self.details,
        };
        self.system
            .replace("#{language}", language)
            .replace(SYSTEM_PART, instructions)
    }

    /// `build_user_prompt(extracted_text, target_job, target_industry)`.
    fn user(
        &self,
        extracted_text: &str,
        target_job: Option<&str>,
        target_industry: Option<&str>,
    ) -> String {
        let mut context = Vec::new();
        if let Some(job) = target_job.filter(|t| !writes::blank(Some(t))) {
            context.push(format!("Target Job: {job}"));
        }
        if let Some(industry) = target_industry.filter(|t| !writes::blank(Some(t))) {
            context.push(format!("Target Industry: {industry}"));
        }
        let context_text = if context.is_empty() {
            String::new()
        } else {
            format!("\n\nContext for Analysis:\n{}", context.join("\n"))
        };
        // One pass, so text inside the CV is never read as the other placeholder.
        let (before, after) = self
            .user
            .split_once("#{context_text}")
            .expect("checked when loaded");
        let (middle, end) = after
            .split_once("#{extracted_text}")
            .expect("checked when loaded");
        format!("{before}{context_text}{middle}{extracted_text}{end}")
    }
}

/// The `<<~PROMPT` heredoc of the method `def_line` opens, after any lines of code before it.
#[cfg(test)]
fn heredoc_in(source: &str, def_line: &str) -> Result<String, String> {
    let start = source
        .find(def_line)
        .ok_or_else(|| format!("no {}", def_line.trim()))?;
    let body = &source[start..];
    let end = body[def_line.len()..]
        .find("\n  def ")
        .map_or(body.len(), |at| at + def_line.len());
    let method = &body[..end];
    let at = method
        .find("<<~PROMPT\n")
        .ok_or_else(|| format!("{} has no <<~PROMPT heredoc", def_line.trim()))?;
    let line_start = method[..at].rfind('\n').map_or(0, |i| i + 1);
    if !method[line_start..at].trim().is_empty() {
        return Err(format!(
            "{}: the heredoc is not on its own line",
            def_line.trim()
        ));
    }
    // `heredoc` reads the heredoc after the line it is given.
    let prelude = format!("{def_line}{}", &method[line_start..]);
    super::imports::heredoc(&prelude, def_line)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Scores,
    Details,
}

/// `ProgressTracker`: streamed characters as a 5-95 % progress, only up, at most every 0.75 s.
struct Tracker {
    expected: [usize; 2],
    received: [usize; 2],
    written: i64,
    last_write: Option<Instant>,
}

impl Tracker {
    fn new(language: Option<&str>, written: i64) -> Self {
        let expected = if language == Some("ar") {
            [5500, 3200]
        } else {
            [4500, 2600]
        };
        Self {
            expected,
            received: [0, 0],
            written,
            last_write: None,
        }
    }

    /// `add(part, chars)`: the value to write, if any.
    fn add(&mut self, part: Part, chars: usize, now: Instant) -> Option<i64> {
        self.received[part as usize] += chars;
        if self
            .last_write
            .is_some_and(|last| now.duration_since(last) < THROTTLE)
        {
            return None;
        }
        let done: usize = (0..2).map(|i| self.received[i].min(self.expected[i])).sum();
        let ratio = done as f64 / self.expected.iter().sum::<usize>() as f64;
        let value = ((5.0 + 90.0 * ratio).round() as i64).clamp(5, 95);
        if value <= self.written {
            return None;
        }
        self.written = value;
        self.last_write = Some(now);
        Some(value)
    }
}

/// `CvAnalysis`'s validations, as `update!` runs them.
pub(super) fn analysis_errors(
    user_exists: bool,
    status: Option<&str>,
    language: Option<&str>,
    original_filename: Option<&str>,
) -> Vec<&'static str> {
    let mut errors = Vec::new();
    if !user_exists {
        errors.push("User must exist");
    }
    if writes::blank(status) {
        errors.push("Status can't be blank");
    }
    if !matches!(
        status,
        Some("pending" | "processing" | "completed" | "failed")
    ) {
        errors.push("Status is not included in the list");
    }
    if !writes::blank(language) && !matches!(language, Some("ar" | "en")) {
        errors.push("Language is not included in the list");
    }
    if writes::blank(original_filename) {
        errors.push("Original filename can't be blank");
    }
    errors
}

fn invalid(errors: &[&str]) -> Result<(), Failure> {
    if errors.is_empty() {
        Ok(())
    } else {
        Err(Failure::new(
            "ActiveRecord::RecordInvalid",
            format!("Validation failed: {}", errors.join(", ")),
        ))
    }
}

impl Jobs {
    /// `CvAnalysisJob#perform(cv_analysis_id)`.
    pub(super) async fn analysis(&self, arguments: &[Value]) -> Result<Outcome, Failure> {
        let ([argument], Some(id)) = (arguments, arguments.first().and_then(record_id)) else {
            return Ok(Outcome::Rails("arguments Rust does not read".into()));
        };
        let _ = argument;
        let Ok(ai) = &self.ai else {
            return Ok(Outcome::Rails("no Bedrock settings".into()));
        };
        let Ok(encryption) = &self.encryption else {
            return Ok(Outcome::Rails("no column key".into()));
        };
        let prompts = match &self.analysis_prompts {
            Ok(prompts) => prompts,
            Err(why) => return Ok(Outcome::Rails(why.clone())),
        };
        let row = sqlx::query(
            "SELECT a.status, a.extracted_text, a.target_job, a.target_industry, a.language, \
             a.original_filename, a.progress::bigint AS progress, a.error_message, \
             EXISTS (SELECT 1 FROM users u WHERE u.id = a.user_id) AS user_exists \
             FROM cv_analyses a WHERE a.id = $1 LIMIT 1",
        )
        .bind(id)
        .fetch_optional(&self.db)
        .await
        .map_err(Failure::pg)?;
        let Some(row) = row else {
            return Err(Failure::new(
                "ActiveRecord::RecordNotFound",
                format!("Couldn't find CvAnalysis with 'id'={id}"),
            ));
        };
        let status: Option<String> = row.get("status");
        if matches!(status.as_deref(), Some("completed" | "failed")) {
            return Ok(Outcome::Done);
        }
        let stored: Option<String> = row.get("extracted_text");
        let extracted_text = match &stored {
            None => String::new(),
            Some(stored) => match encryption.decrypt(stored) {
                Some(text) => text,
                None => {
                    return Ok(Outcome::Rails("extracted_text Rust cannot decrypt".into()));
                }
            },
        };
        let language: Option<String> = row.get("language");
        let filename: Option<String> = row.get("original_filename");
        // `mark_processing!`.
        invalid(&analysis_errors(
            row.get("user_exists"),
            Some("processing"),
            language.as_deref(),
            filename.as_deref(),
        ))?;
        let progress: i64 = row.get("progress");
        let error_message: Option<String> = row.get("error_message");
        if status.as_deref() != Some("processing") || progress != 3 || error_message.is_some() {
            sqlx::query(
                "UPDATE cv_analyses SET status = 'processing', progress = 3, error_message = NULL, \
                 updated_at = $2::timestamp WHERE id = $1",
            )
            .bind(id)
            .bind(timestamp(SystemTime::now()))
            .execute(&self.db)
            .await
            .map_err(Failure::pg)?;
        }
        eprintln!("worker: [CvAnalysis] Starting analysis for {id}");
        let target_job: Option<String> = row.get("target_job");
        let target_industry: Option<String> = row.get("target_industry");
        let user = prompts.user(
            &extracted_text,
            target_job.as_deref(),
            target_industry.as_deref(),
        );
        let result = self.analyze(id, prompts, &user, language.as_deref()).await;
        let (results, tokens) = match result {
            Ok(done) => done,
            Err(failure) => {
                eprintln!(
                    "worker: [CvAnalysis] Failed to analyze CV {id}: {}",
                    failure.message
                );
                return Err(failure);
            }
        };
        // `mark_completed!`: `update!` on the record as the job holds it.
        let row = sqlx::query(
            "SELECT a.original_filename, a.language, \
             EXISTS (SELECT 1 FROM users u WHERE u.id = a.user_id) AS user_exists \
             FROM cv_analyses a WHERE a.id = $1 LIMIT 1",
        )
        .bind(id)
        .fetch_optional(&self.db)
        .await
        .map_err(Failure::pg)?;
        let user_exists = row.as_ref().is_some_and(|r| r.get("user_exists"));
        if let Err(failure) = invalid(&analysis_errors(
            user_exists,
            Some("completed"),
            language.as_deref(),
            filename.as_deref(),
        )) {
            eprintln!(
                "worker: [CvAnalysis] Failed to analyze CV {id}: {}",
                failure.message
            );
            return Err(failure);
        }
        sqlx::query(
            "UPDATE cv_analyses SET status = 'completed', progress = 100, \
             analysis_results = $2::jsonb, ai_model = $3, tokens_used = $4, \
             updated_at = $5::timestamp WHERE id = $1",
        )
        .bind(id)
        .bind(Value::Object(results).to_string())
        .bind(&self.ai.as_ref().expect("checked").default_model)
        .bind(i32::try_from(tokens).unwrap_or(i32::MAX))
        .bind(timestamp(SystemTime::now()))
        .execute(&self.db)
        .await
        .map_err(Failure::pg)?;
        let _ = ai;
        eprintln!("worker: [CvAnalysis] Successfully analyzed CV {id}");
        Ok(Outcome::Done)
    }

    /// `analyze_cv`: both parts at once, the progress written as it streams.
    async fn analyze(
        &self,
        id: i64,
        prompts: &AnalysisPrompts,
        user: &str,
        language: Option<&str>,
    ) -> Result<(Map<String, Value>, i64), Failure> {
        let ai = self
            .ai
            .as_ref()
            .map_err(|e| Failure::new("RuntimeError", e.clone()))?;
        let tracker = Arc::new(Mutex::new(Tracker::new(language, 3)));
        let (scores_tx, mut scores_rx) = tokio::sync::mpsc::unbounded_channel::<usize>();
        let (details_tx, mut details_rx) = tokio::sync::mpsc::unbounded_channel::<usize>();
        let db = self.db.clone();
        // The tracker's writes, one at a time, as its mutex orders them.
        let writer = {
            let tracker = tracker.clone();
            tokio::spawn(async move {
                let (mut scores_open, mut details_open) = (true, true);
                while scores_open || details_open {
                    let (part, chars) = tokio::select! {
                        got = scores_rx.recv(), if scores_open => match got {
                            Some(chars) => (Part::Scores, chars),
                            None => { scores_open = false; continue; }
                        },
                        got = details_rx.recv(), if details_open => match got {
                            Some(chars) => (Part::Details, chars),
                            None => { details_open = false; continue; }
                        },
                    };
                    let value =
                        tracker
                            .lock()
                            .expect("the tracker")
                            .add(part, chars, Instant::now());
                    if let Some(value) = value {
                        let _ = sqlx::query("UPDATE cv_analyses SET progress = $2 WHERE id = $1")
                            .bind(id)
                            .bind(i32::try_from(value).unwrap_or(95))
                            .execute(&db)
                            .await;
                    }
                }
            })
        };
        let scores_system = prompts.system(Part::Scores, language);
        let details_system = prompts.system(Part::Details, language);
        let (scores, details) = tokio::join!(
            async {
                let reply = ai
                    .complete_streaming(&scores_system, user, 0.3, 8000, Some(CHECK), &scores_tx)
                    .await;
                drop(scores_tx);
                reply
            },
            async {
                let reply = ai
                    .complete_streaming(&details_system, user, 0.3, 8000, Some(CHECK), &details_tx)
                    .await;
                drop(details_tx);
                reply
            },
        );
        let _ = writer.await;
        let (scores, details) = (scores?, details?);
        let tokens = [&scores, &details]
            .iter()
            .map(|r| r.input_tokens.unwrap_or(0) + r.output_tokens.unwrap_or(0))
            .sum();
        let scores = parse_part(scores.content.as_deref())?;
        let details = parse_part(details.content.as_deref())?;
        Ok((merge_parts(&scores, &details)?, tokens))
    }

    /// `CvAnalysis#fail_unfinished!(message)`: under the row lock and only while unfinished,
    /// `mark_failed!` (`update!`: status, `error_message`; validations). Whether it changed.
    pub(super) async fn analysis_fail_unfinished(
        &self,
        id: i64,
        message: &str,
    ) -> Result<bool, Failure> {
        let mut tx = self.db.begin().await.map_err(Failure::pg)?;
        let row = sqlx::query(
            "SELECT a.status, a.original_filename, a.language, \
             EXISTS (SELECT 1 FROM users u WHERE u.id = a.user_id) AS user_exists \
             FROM cv_analyses a WHERE a.id = $1 LIMIT 1 FOR UPDATE OF a",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(Failure::pg)?;
        let Some(row) = row else {
            return Err(Failure::new(
                "ActiveRecord::RecordNotFound",
                format!("Couldn't find CvAnalysis with 'id'={id}"),
            ));
        };
        let status: Option<String> = row.get("status");
        if !matches!(status.as_deref(), Some("pending" | "processing")) {
            return Ok(false);
        }
        let language: Option<String> = row.get("language");
        let filename: Option<String> = row.get("original_filename");
        invalid(&analysis_errors(
            row.get("user_exists"),
            Some("failed"),
            language.as_deref(),
            filename.as_deref(),
        ))?;
        sqlx::query(
            "UPDATE cv_analyses SET status = 'failed', error_message = $2, \
             updated_at = $3::timestamp WHERE id = $1",
        )
        .bind(id)
        .bind(message)
        .bind(timestamp(SystemTime::now()))
        .execute(&mut *tx)
        .await
        .map_err(Failure::pg)?;
        tx.commit().await.map_err(Failure::pg)?;
        Ok(true)
    }

    /// `sidekiq_retries_exhausted`: `CvAnalysis.find_by(id:)&.fail_unfinished!(error.message)`.
    pub(super) async fn analysis_exhausted(
        &self,
        arguments: &[Value],
        failure: &Failure,
    ) -> Result<(), Failure> {
        let Some(id) = arguments.first().and_then(record_id) else {
            return Ok(());
        };
        let exists: Option<i32> = sqlx::query_scalar("SELECT 1 FROM cv_analyses WHERE id = $1")
            .bind(id)
            .fetch_optional(&self.db)
            .await
            .map_err(Failure::pg)?;
        if exists.is_some() {
            self.analysis_fail_unfinished(id, &failure.message).await?;
        }
        Ok(())
    }
}

/// `parse_part(response)`.
fn parse_part(content: Option<&str>) -> Result<Value, Failure> {
    serde_json::from_str(&json_body(content)).map_err(|e| {
        Failure::new(
            "RuntimeError",
            format!("Failed to parse AI response as JSON: {e}"),
        )
    })
}

/// `merge_parts(scores, details)`.
fn merge_parts(scores: &Value, details: &Value) -> Result<Map<String, Value>, Failure> {
    let or = |value: Option<Value>, default: Value| {
        if truthy(value.as_ref()) {
            value.unwrap_or(default)
        } else {
            default
        }
    };
    let mut out = Map::new();
    let fields: [(&str, &Value, Value); 7] = [
        ("overall_score", scores, Value::from(0)),
        ("section_scores", scores, Value::Object(Map::new())),
        ("strengths", scores, Value::Array(Vec::new())),
        ("improvements", scores, Value::Array(Vec::new())),
        ("ats_tips", scores, Value::Array(Vec::new())),
        ("detailed_feedback", details, Value::Object(Map::new())),
        ("keyword_analysis", details, Value::Object(Map::new())),
    ];
    for (key, from, default) in fields {
        out.insert(key.into(), or(index(from, key)?, default));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_prompts() {
        let prompts = AnalysisPrompts::load().unwrap();
        let system = prompts.system(Part::Scores, Some("ar"));
        assert!(system.starts_with("You are an expert CV/Resume analyst"));
        assert!(system.contains("IMPORTANT: Respond ONLY in Arabic. All text in your response must be in Arabic.\n\nYou must return a valid JSON object"));
        assert!(
            system.contains("5. ATS optimization tips specific to THIS CV\n\n\nLENGTH LIMITS"),
            "{system}"
        );
        assert!(
            system
                .ends_with("Return ONLY valid JSON, no additional text or markdown formatting.\n")
        );
        let details = prompts.system(Part::Details, Some("en"));
        assert!(
            details.contains("Respond ONLY in English") && details.contains("\"keyword_analysis\"")
        );
        let user = prompts.user("CV #{context_text}", Some("PM"), Some(" "));
        assert!(user.starts_with("Analyze the following CV.\n\nContext for Analysis:\nTarget Job: PM\n\nIMPORTANT INSTRUCTIONS:\n"), "{user}");
        assert!(user.contains("---\nCV #{context_text}\n---\n"));
        let bare = prompts.user("", None, None);
        assert!(bare.starts_with("Analyze the following CV.\n\nIMPORTANT"));
    }

    #[test]
    fn tracks_progress_as_ruby_does() {
        let start = Instant::now();
        let mut tracker = Tracker::new(Some("en"), 3);
        assert_eq!(tracker.add(Part::Scores, 0, start), Some(5));
        assert_eq!(tracker.add(Part::Scores, 4500, start), None);
        assert_eq!(
            tracker.add(Part::Details, 0, start + Duration::from_millis(800)),
            Some(62)
        );
        assert_eq!(
            tracker.add(Part::Details, 99_999, start + Duration::from_secs(2)),
            Some(95)
        );
    }

    #[test]
    fn merges_parts_as_ruby_does() {
        let scores = serde_json::json!({"overall_score": 70, "strengths": null});
        let details = serde_json::json!({"keyword_analysis": {"found_keywords": ["x"]}});
        let merged = merge_parts(&scores, &details).unwrap();
        assert_eq!(merged["overall_score"], 70);
        assert_eq!(merged["strengths"], serde_json::json!([]));
        assert_eq!(merged["detailed_feedback"], serde_json::json!({}));
        assert!(merge_parts(&serde_json::json!([1]), &details).is_err());
    }

    /// The model lines this file mirrors.
    #[test]
    fn mirrors_the_model() {
        let model = include_str!("../../../../packs/ai_tools/app/models/cv_analysis.rb");
        for line in [
            "update!(status: \"processing\", progress: 3, error_message: nil)",
            "status: \"completed\",\n      progress: 100,\n      analysis_results: results,\n      ai_model: model_name,\n      tokens_used: tokens",
            "validates :language, inclusion: { in: LANGUAGES }, allow_blank: true",
            "validates :original_filename, presence: true",
            "next false unless status.in?(UNFINISHED_STATUSES)",
        ] {
            assert!(model.contains(line), "{line}");
        }
    }

    #[test]
    fn validates_as_the_model_does() {
        assert!(analysis_errors(true, Some("failed"), Some("ar"), Some("cv.pdf")).is_empty());
        assert_eq!(
            analysis_errors(false, Some("failed"), Some("fr"), None),
            vec![
                "User must exist",
                "Language is not included in the list",
                "Original filename can't be blank"
            ]
        );
    }
}
