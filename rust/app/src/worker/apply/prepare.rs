//! `PrepareJob` and what it builds with: the application rows (`Application#transition!`,
//! `finish_pack!`, `fallback!`, `Document.store!`), `PackBuilder`, `TailoredSummary`,
//! `CoverLetter` and `Answerer`.

use std::time::{Duration, SystemTime};

use serde_json::{Map, Value, json};
use sqlx::{PgPool, Row};

use super::answers::{self, Known, Profile, Question};
use super::matching::{Counter, bump, cv_facts, latest_complete, read_resume};
use super::questions::{PostingRef, questions};
use super::{Running, find_user, text};
use crate::cv_pdf;
use crate::effects::as_json::encode as active_support_json;
use crate::effects::pg::timestamp;
use crate::worker::bedrock::{AiModel, OPEN_ERROR, OPEN_FOR};
use crate::worker::jobs::Jobs;
use crate::worker::{Failure, Outcome, routing};

const CLASS: &str = "JobApplications::PrepareJob";
/// `Application::STATUSES - TERMINAL`.
pub const UNFINISHED: &[&str] = &[
    "preparing",
    "needs_answer",
    "needs_approval",
    "queued",
    "sending",
];
/// `Document::MAX_BYTES`.
const CV_PDF_MAX: usize = 2 * 1024 * 1024;
pub const PROOF_MAX: usize = 1024 * 1024;

const SUMMARY_MAX_CHARS: usize = 1_200;
const DESCRIPTION_CHARS: usize = 3_000;
const COVER_LETTER_MAX_CHARS: usize = 5_000;

/// `TailoredSummary::SYSTEM_PROMPT`.
pub const SUMMARY_SYSTEM_PROMPT: &str = "You rewrite the professional summary of a CV for one job. Use only the CV facts given.\nNever invent employers, degrees, dates, numbers or skills.\n1. Make the professional summary concise and impactful (3-4 sentences)\n2. Include relevant keywords from the job description\n3. Emphasize achievements and skills that match the role\n4. Use strong action verbs and specific metrics\n5. Write the professional summary in English, even when the job description or the existing CV is in Arabic or another language\nReply with the summary text only: no heading, no quotes, no markdown.\n";
/// `CoverLetter::SYSTEM_PROMPT`.
pub const COVER_LETTER_SYSTEM_PROMPT: &str = "You write a cover letter of 150-250 words for the candidate, for the job given.\nUse only the CV facts given. Never invent employers, degrees, dates, numbers or skills.\nPlain text only: no placeholders, no address block, no subject line, no sign-off name.\nWrite in English.\n";
/// `Answerer::SYSTEM_PROMPT`.
pub const ANSWERER_SYSTEM_PROMPT: &str = "You fill in a job application form for the candidate. Answer only from the CV facts and candidate facts given.\nIf they do not say, the value is null. Never invent anything.\nFor select and radio questions the value must be exactly one of the options. For checkbox questions it is an array of options.\nAnswer in English. Keep text answers short and factual.\nQuestions about visas, sponsorship, salary, criminal records, disability, gender, or any consent or legal statement are always null.\nReply JSON {\"answers\":[{\"id\":\"...\",\"value\":\"...\" or [\"...\"] or null}]}.\n";

/// An application row as the jobs read it.
#[derive(Debug, Clone)]
pub struct ApplicationRow {
    pub id: i64,
    pub user_id: i64,
    pub posting_id: i64,
    pub status: String,
    pub channel: String,
    pub questions: Value,
    pub answers: Value,
    pub summary: Option<String>,
    pub hold: Option<String>,
    pub attempts: i32,
    pub approved: bool,
    pub submit_clicked: bool,
}

const APPLICATION_COLUMNS: &str = "id, user_id, posting_id, status, channel, \
     questions::text AS questions, answers::text AS answers, summary, hold, attempts, approved_at IS NOT NULL AS approved, \
     submit_clicked_at IS NOT NULL AS submit_clicked";

/// A `jsonb` column read as text and parsed.
fn json_column(r: &sqlx::postgres::PgRow, name: &str) -> Value {
    let raw: String = r.get(name);
    serde_json::from_str(&raw).unwrap_or(Value::Null)
}

fn application_row(r: &sqlx::postgres::PgRow) -> ApplicationRow {
    ApplicationRow {
        id: r.get("id"),
        user_id: r.get("user_id"),
        posting_id: r.get("posting_id"),
        status: r.get("status"),
        channel: r.get("channel"),
        questions: json_column(r, "questions"),
        answers: json_column(r, "answers"),
        summary: r.get("summary"),
        hold: r.get("hold"),
        attempts: r.get("attempts"),
        approved: r.get("approved"),
        submit_clicked: r.get("submit_clicked"),
    }
}

/// `Application.find_by(id:)`.
pub async fn find_application(db: &PgPool, id: i64) -> Result<Option<ApplicationRow>, Failure> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {APPLICATION_COLUMNS} FROM apply_applications WHERE id = $1 LIMIT 1"
    )))
    .bind(id)
    .fetch_optional(db)
    .await
    .map_err(Failure::pg)?;
    Ok(row.as_ref().map(application_row))
}

/// The same row read inside a transaction (after a lock).
pub async fn find_application_in(
    tx: &mut sqlx::PgConnection,
    id: i64,
) -> Result<Option<ApplicationRow>, Failure> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {APPLICATION_COLUMNS} FROM apply_applications WHERE id = $1 LIMIT 1"
    )))
    .bind(id)
    .fetch_optional(tx)
    .await
    .map_err(Failure::pg)?;
    Ok(row.as_ref().map(application_row))
}

/// A posting with its employer.
#[derive(Debug, Clone)]
pub struct PostingRow {
    pub external_id: String,
    pub title: String,
    pub apply_url: String,
    pub location: Option<String>,
    pub description: Option<String>,
    pub apply_email: Option<String>,
    pub employer: String,
    pub ats: String,
    pub identifier: String,
    pub site: Option<String>,
}

impl PostingRow {
    pub fn reference(&self) -> PostingRef<'_> {
        PostingRef {
            identifier: &self.identifier,
            site: self.site.as_deref(),
            external_id: &self.external_id,
            apply_url: &self.apply_url,
        }
    }

    /// `"Job: #{posting.title} at #{posting.employer.name}, #{posting.location}"`.
    fn job_line(&self) -> String {
        format!(
            "Job: {} at {}, {}",
            self.title,
            self.employer,
            self.location.as_deref().unwrap_or("")
        )
    }

    fn description(&self) -> String {
        text::first(self.description.as_deref().unwrap_or(""), DESCRIPTION_CHARS)
    }
}

/// `application.posting` with `posting.employer`.
pub async fn find_posting(db: &PgPool, id: i64) -> Result<Option<PostingRow>, Failure> {
    let row = sqlx::query(
        "SELECT p.external_id, p.title, p.apply_url, p.location, p.description, \
         p.apply_email, e.name AS employer, e.ats, e.identifier, e.site \
         FROM apply_postings p JOIN apply_employers e ON e.id = p.employer_id WHERE p.id = $1 LIMIT 1",
    )
    .bind(id)
    .fetch_optional(db)
    .await
    .map_err(Failure::pg)?;
    Ok(row.map(|r| PostingRow {
        external_id: r.get("external_id"),
        title: r.get("title"),
        apply_url: r.get("apply_url"),
        location: r.get("location"),
        description: r.get("description"),
        apply_email: r.get("apply_email"),
        employer: r.get("employer"),
        ats: r.get("ats"),
        identifier: r.get("identifier"),
        site: r.get("site"),
    }))
}

const PROFILE_COLUMNS: &str = "id, nationality, visa_status, notice_period, expected_salary_sar, \
     phone, linkedin_url, state, consent_version, consented_at IS NOT NULL AS consented, saved_answers::text AS saved_answers";

fn profile_row(r: &sqlx::postgres::PgRow) -> Profile {
    let saved = json_column(r, "saved_answers");
    Profile {
        id: r.get("id"),
        nationality: r.get("nationality"),
        visa_status: r.get("visa_status"),
        notice_period: r.get("notice_period"),
        expected_salary_sar: r.get("expected_salary_sar"),
        phone: r.get("phone"),
        linkedin_url: r.get("linkedin_url"),
        state: r.get("state"),
        consent_version: r.get("consent_version"),
        consented: r.get("consented"),
        saved_answers: match saved {
            Value::Object(map) => map,
            _ => Map::new(),
        },
    }
}

/// `Profile.find_by(user_id:)`.
pub async fn find_profile(db: &PgPool, user_id: i64) -> Result<Option<Profile>, Failure> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {PROFILE_COLUMNS} FROM apply_profiles WHERE user_id = $1 LIMIT 1"
    )))
    .bind(user_id)
    .fetch_optional(db)
    .await
    .map_err(Failure::pg)?;
    Ok(row.as_ref().map(profile_row))
}

/// `profile.lock!`: the row again, `FOR UPDATE`, inside the transaction.
pub async fn lock_profile(
    tx: &mut sqlx::PgConnection,
    id: i64,
) -> Result<Option<Profile>, Failure> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {PROFILE_COLUMNS} FROM apply_profiles WHERE id = $1 LIMIT 1 FOR UPDATE"
    )))
    .bind(id)
    .fetch_optional(tx)
    .await
    .map_err(Failure::pg)?;
    Ok(row.as_ref().map(profile_row))
}

/// A column value `update_all` writes.
#[derive(Debug, Clone)]
pub enum Set {
    Text(Option<String>),
    Json(Value),
    Bool(bool),
    Int(i32),
    Time(SystemTime),
    Null,
}

/// The `SET` list and its binds after `$1` (id) and `$2` (statuses).
fn update_sql(attrs: &[(&str, Set)], to: Option<&str>) -> String {
    let mut sets = Vec::new();
    for (n, (column, value)) in attrs.iter().enumerate() {
        let at = n + 3;
        sets.push(match value {
            Set::Time(_) => format!("{column} = ${at}::timestamp"),
            Set::Json(_) => format!("{column} = ${at}::jsonb"),
            Set::Null => format!("{column} = NULL"),
            _ => format!("{column} = ${at}"),
        });
    }
    let mut n = attrs.len() + 3;
    if to.is_some() {
        sets.push(format!("status = ${n}"));
        n += 1;
    }
    sets.push(format!("updated_at = ${n}::timestamp"));
    sets.join(", ")
}

fn bind_all<'q>(
    mut query: sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>,
    attrs: &[(&str, Set)],
    to: Option<&str>,
    now: SystemTime,
) -> sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments> {
    for (_, value) in attrs {
        query = match value {
            Set::Text(v) => query.bind(v.clone()),
            Set::Json(v) => query.bind(v.to_string()),
            Set::Bool(v) => query.bind(*v),
            Set::Int(v) => query.bind(*v),
            Set::Time(v) => query.bind(timestamp(*v)),
            Set::Null => query.bind(Option::<String>::None),
        };
    }
    if let Some(to) = to {
        query = query.bind(to.to_string());
    }
    query.bind(timestamp(now))
}

/// `Application.where(id:, status: from).update_all(attrs.merge(status: to, updated_at: now))`,
/// on the pool or inside a transaction. True when it moved the row.
pub async fn update_where(
    conn: &mut sqlx::PgConnection,
    id: i64,
    from: &[&str],
    to: Option<&str>,
    attrs: &[(&str, Set)],
    extra: &str,
) -> Result<bool, Failure> {
    let sql = format!(
        "UPDATE apply_applications SET {} WHERE id = $1 AND status = ANY($2){extra}",
        update_sql(attrs, to)
    );
    let from: Vec<String> = from.iter().map(|s| s.to_string()).collect();
    let query = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(id).bind(from);
    let done = bind_all(query, attrs, to, SystemTime::now())
        .execute(conn)
        .await
        .map_err(Failure::pg)?;
    Ok(done.rows_affected() == 1)
}

/// `Application#transition!(from:, to:, **attrs)`: one conditional `update_all` with
/// `updated_at: Time.current`. True for the caller that moved the row.
pub async fn transition(
    db: &PgPool,
    id: i64,
    from: &[&str],
    to: &str,
    attrs: &[(&str, Set)],
) -> Result<bool, Failure> {
    let mut conn = db.acquire().await.map_err(Failure::pg)?;
    update_where(&mut conn, id, from, Some(to), attrs, "").await
}

/// `Application#fallback!(code)`: any unfinished row to `failed_fallback`. Never charged.
pub async fn fallback(db: &PgPool, id: i64, code: &str) -> Result<bool, Failure> {
    transition(
        db,
        id,
        UNFINISHED,
        "failed_fallback",
        &[
            ("error_code", Set::Text(Some(code.into()))),
            ("hold", Set::Null),
        ],
    )
    .await
}

/// `approval_needed?`: fewer than `APPROVALS_REQUIRED` sent rows for the user.
pub async fn approval_needed(db: &PgPool, user_id: i64) -> Result<bool, Failure> {
    let sent: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM apply_applications WHERE user_id = $1 AND status = 'sent'",
    )
    .bind(user_id)
    .fetch_one(db)
    .await
    .map_err(Failure::pg)?;
    Ok(sent < super::APPROVALS_REQUIRED)
}

/// `Document.store!(application, kind:, data:, content_type:, filename:)`: the row of this kind
/// written or replaced (only the changed columns, as `update!` does), within its size cap.
pub async fn store_document(
    db: &PgPool,
    application_id: i64,
    kind: &str,
    data: &[u8],
    content_type: &str,
    filename: &str,
) -> Result<(), Failure> {
    let cap = if kind == "cv_pdf" {
        CV_PDF_MAX
    } else {
        PROOF_MAX
    };
    let mut errors = Vec::new();
    if text::blank(content_type) {
        errors.push("Content type can't be blank".to_string());
    }
    if text::blank(filename) {
        errors.push("Filename can't be blank".to_string());
    }
    if data.is_empty() {
        errors.push("Data can't be blank".to_string());
    }
    if data.len() > cap {
        errors.push(format!("Data is too long (maximum is {cap} characters)"));
    }
    if !errors.is_empty() {
        return Err(Failure::new(
            "ActiveRecord::RecordInvalid",
            format!("Validation failed: {}", errors.join(", ")),
        ));
    }
    let now = timestamp(SystemTime::now());
    let existing = sqlx::query(
        "SELECT id, content_type, filename, data, byte_size FROM apply_documents \
         WHERE application_id = $1 AND kind = $2 LIMIT 1",
    )
    .bind(application_id)
    .bind(kind)
    .fetch_optional(db)
    .await
    .map_err(Failure::pg)?;
    let size = i32::try_from(data.len()).unwrap_or(i32::MAX);
    match existing {
        None => {
            sqlx::query(
                "INSERT INTO apply_documents (application_id, kind, content_type, filename, byte_size, \
                 data, created_at, updated_at) VALUES ($1, $2, $3, $4, $5, $6, $7::timestamp, $7::timestamp)",
            )
            .bind(application_id)
            .bind(kind)
            .bind(content_type)
            .bind(filename)
            .bind(size)
            .bind(data)
            .bind(&now)
            .execute(db)
            .await
            .map_err(Failure::pg)?;
        }
        Some(row) => {
            let id: i64 = row.get("id");
            let old_type: String = row.get("content_type");
            let old_name: String = row.get("filename");
            let old_data: Vec<u8> = row.get("data");
            let old_size: i32 = row.get("byte_size");
            if old_type == content_type
                && old_name == filename
                && old_data == data
                && old_size == size
            {
                return Ok(());
            }
            sqlx::query(
                "UPDATE apply_documents SET content_type = $2, filename = $3, data = $4, byte_size = $5, \
                 updated_at = $6::timestamp WHERE id = $1",
            )
            .bind(id)
            .bind(content_type)
            .bind(filename)
            .bind(data)
            .bind(size)
            .bind(&now)
            .execute(db)
            .await
            .map_err(Failure::pg)?;
        }
    }
    Ok(())
}

/// Why a pack stopped.
enum Stop {
    /// Before any write: Rails runs the job.
    Rails(String),
    Failed(Failure),
}

impl From<Failure> for Stop {
    fn from(failure: Failure) -> Self {
        Self::Failed(failure)
    }
}

/// `PackBuilder#call`'s hash.
struct Pack {
    questions: Vec<Question>,
    answers: Map<String, Value>,
    missing: Vec<String>,
    summary: String,
    cover_letter: Option<String>,
}

/// What `PackBuilder#answer` returns.
type Answered = (Map<String, Value>, Vec<String>, Option<String>);

impl Jobs {
    /// `PrepareJob#perform(application_id)` with its two `retry_on`s.
    pub(in crate::worker) async fn prepare_job(
        &self,
        id: i64,
        running: &Running,
    ) -> Result<Outcome, Failure> {
        match self.prepare(id).await {
            Ok(outcome) => Ok(outcome),
            Err(Stop::Rails(why)) => Ok(Outcome::Rails(why)),
            Err(Stop::Failed(failure)) => self.prepare_failed(id, failure, running).await,
        }
    }

    async fn prepare(&self, id: i64) -> Result<Outcome, Stop> {
        let apply = self.apply().map_err(Stop::Rails)?;
        let Some(application) = find_application(&self.db, id).await? else {
            return Ok(Outcome::Done);
        };
        if application.status != "preparing" {
            return Ok(Outcome::Done);
        }
        let Some(user) = find_user(&self.db, application.user_id).await? else {
            return Ok(Outcome::Done);
        };
        if !apply.enabled_for(user.email.as_deref()) {
            return Ok(Outcome::Done);
        }
        let pack = self.build_pack(&application, user.id).await?;
        if application.channel == "manual" {
            fallback(&self.db, id, "unsupported").await?;
        } else {
            self.finish_pack(&application, pack).await?;
        }
        Ok(Outcome::Done)
    }

    /// `Application#finish_pack!`.
    async fn finish_pack(&self, application: &ApplicationRow, pack: Pack) -> Result<bool, Failure> {
        let approval = approval_needed(&self.db, application.user_id).await?;
        let to = if !pack.missing.is_empty() {
            "needs_answer"
        } else if approval {
            "needs_approval"
        } else {
            "queued"
        };
        transition(
            &self.db,
            application.id,
            &["preparing"],
            to,
            &[
                (
                    "questions",
                    Set::Json(Value::Array(
                        pack.questions.iter().map(Question::to_json).collect(),
                    )),
                ),
                ("answers", Set::Json(Value::Object(pack.answers))),
                ("missing", Set::Json(json!(pack.missing))),
                ("summary", Set::Text(Some(pack.summary))),
                ("cover_letter", Set::Text(pack.cover_letter)),
                ("approval_required", Set::Bool(approval)),
                ("error_code", Set::Null),
            ],
        )
        .await
    }

    /// `PackBuilder#call`.
    async fn build_pack(&self, application: &ApplicationRow, user_id: i64) -> Result<Pack, Stop> {
        let apply = self.apply().map_err(Stop::Rails)?;
        let ai = self.ai.as_ref().map_err(|e| Stop::Rails(e.clone()))?;
        let fonts = self.fonts.as_ref().map_err(|e| Stop::Rails(e.clone()))?;
        let posting = find_posting(&self.db, application.posting_id)
            .await?
            .ok_or_else(|| Failure::new("NoMethodError", "undefined method 'employer' for nil"))?;

        // 1. The form's questions.
        let questions: Vec<Question> = if application.channel == "browser" {
            questions(apply, &posting.ats, &posting.reference())
                .await?
                .unwrap_or_default()
                .iter()
                .map(Question::normalize)
                .collect()
        } else {
            Vec::new()
        };

        // 2. The tailored summary and the PDF with it.
        let resume_id = latest_complete(&self.db, user_id).await?.ok_or_else(|| {
            Failure::new(
                "JobApplications::PackBuilder::NoResume",
                format!("user {user_id} has no finished resume"),
            )
        })?;
        let cv = read_resume(&self.db, user_id, resume_id)
            .await?
            .ok_or_else(|| Failure::new("ActiveRecord::RecordNotFound", "Couldn't find Resume"))?;
        let facts = cv_facts(&cv);
        let mut saved = match cv_pdf::load::saved_resume(&self.db, user_id, resume_id).await {
            Ok(saved) => saved,
            Err(cv_pdf::load::LoadError::NotFound) => {
                return Err(
                    Failure::new("ActiveRecord::RecordNotFound", "Couldn't find Resume").into(),
                );
            }
            Err(cv_pdf::load::LoadError::Unsupported(why)) => {
                return Err(Stop::Rails(format!(
                    "a résumé Rust does not draw: {}",
                    why.0
                )));
            }
            Err(cv_pdf::load::LoadError::Database(e)) => return Err(Failure::pg(e).into()),
        };
        let Some(filename) =
            crate::worker::generation::pdf_filename(saved.resume.complete_name.as_deref())
        else {
            return Err(Stop::Rails("a name parameterize transliterates".into()));
        };
        let summary = self.tailored_summary(ai, &posting, &facts, &cv).await?;
        if let Some(summary) = text::presence(&summary) {
            saved.data.professional_summary = Some(summary.to_string());
        }
        let template = cv_pdf::template("").key;
        let pdf = cv_pdf::render(fonts, template, &saved.resume, &saved.data)
            .map_err(|why| Stop::Rails(format!("a PDF Rust does not draw: {}", why.0)))?;
        // `PublicApi.pdf` writes the file under tmp/pdfs/generated, reads it and deletes it.
        let path = crate::worker::generation::write_pdf(&self.root, &pdf)?;
        let _ = std::fs::remove_file(path);
        let filename = if text::blank(&filename) {
            "cv.pdf".to_string()
        } else {
            filename
        };
        store_document(
            &self.db,
            application.id,
            "cv_pdf",
            &pdf,
            "application/pdf",
            &filename,
        )
        .await?;

        // 3. The answers.
        let (answers, missing, cover_letter) = self
            .answer(
                ai,
                application.id,
                &posting,
                user_id,
                &questions,
                &cv,
                &facts,
            )
            .await?;

        // 4. One pack counted.
        bump(&self.db, user_id, Counter::Packs, 1).await?;
        Ok(Pack {
            questions,
            answers,
            missing,
            summary,
            cover_letter,
        })
    }

    /// `TailoredSummary#call`: AI errors raise (the job retries).
    async fn tailored_summary(
        &self,
        ai: &AiModel,
        posting: &PostingRow,
        facts: &str,
        cv: &Map<String, Value>,
    ) -> Result<String, Failure> {
        let prompt = format!(
            "{}\n{}\n\nCV facts:\n{facts}",
            posting.job_line(),
            posting.description()
        );
        let reply = ai
            .complete(SUMMARY_SYSTEM_PROMPT, &prompt, 0.4, 400, None)
            .await?;
        let squished = text::squish(reply.content.as_deref().unwrap_or(""));
        let unquoted = squished.strip_prefix('"').unwrap_or(&squished);
        let unquoted = unquoted.strip_suffix('"').unwrap_or(unquoted);
        let summary = text::first(unquoted, SUMMARY_MAX_CHARS);
        if text::blank(&summary) || arabic(&summary) {
            let english = cv
                .get("professional_summary_english")
                .cloned()
                .unwrap_or(Value::Null);
            return Ok(if text::value_present(&english) {
                text::to_s(&english)
            } else {
                text::to_s(cv.get("professional_summary").unwrap_or(&Value::Null))
            });
        }
        Ok(summary)
    }

    /// `PackBuilder#answer`: `[answers, missing, cover_letter]`.
    #[allow(clippy::too_many_arguments)]
    async fn answer(
        &self,
        ai: &AiModel,
        application_id: i64,
        posting: &PostingRow,
        user_id: i64,
        questions: &[Question],
        cv: &Map<String, Value>,
        facts: &str,
    ) -> Result<Answered, Failure> {
        let mut answers = Map::new();
        let mut blocked: Vec<&Question> = Vec::new();
        let mut remaining: Vec<&Question> = Vec::new();
        let mut cover_letter: Option<String> = None;
        let mut profile: Option<Profile> = None;
        for q in questions {
            if answers::cover_letter(q) && !text::sensitive(&q.label) {
                if !q.required {
                    continue;
                }
                if cover_letter.is_none() {
                    cover_letter = self
                        .cover_letter(ai, application_id, posting, facts)
                        .await?;
                }
                match &cover_letter {
                    Some(letter) => {
                        answers.insert(q.id.clone(), Value::from(letter.as_str()));
                    }
                    None => blocked.push(q),
                }
                continue;
            }
            if profile.is_none() {
                profile = Some(self.profile_of(user_id).await?);
            }
            let profile = profile.as_ref().expect("loaded above");
            let value = answers::known(q, profile, cv);
            if matches!(value, Known::Unknown | Known::Sensitive)
                && let Some(saved) = saved_answer(q, profile)
            {
                answers.insert(q.id.clone(), saved);
                continue;
            }
            match value {
                Known::Unknown => remaining.push(q),
                Known::Sensitive => blocked.push(q),
                Known::Value(v) => {
                    answers.insert(q.id.clone(), Value::from(v));
                }
            }
        }
        let profile = match profile {
            Some(profile) => profile,
            None => self.profile_of(user_id).await?,
        };
        let (ai_answers, ai_missing) = self
            .answerer(ai, application_id, posting, &profile, facts, &remaining)
            .await?;
        let mut missing: Vec<String> = blocked
            .iter()
            .filter(|q| q.required)
            .map(|q| q.id.clone())
            .collect();
        missing.extend(ai_missing);
        for (k, v) in ai_answers {
            answers.insert(k, v);
        }
        Ok((answers, missing, cover_letter))
    }

    /// `Profile.find_by!(user:)`.
    async fn profile_of(&self, user_id: i64) -> Result<Profile, Failure> {
        find_profile(&self.db, user_id).await?.ok_or_else(|| {
            Failure::new(
                "ActiveRecord::RecordNotFound",
                "Couldn't find JobApplications::Profile",
            )
        })
    }

    /// `CoverLetter#call`: the letter, or `None` when the AI fails; an open breaker raises.
    async fn cover_letter(
        &self,
        ai: &AiModel,
        application_id: i64,
        posting: &PostingRow,
        facts: &str,
    ) -> Result<Option<String>, Failure> {
        let prompt = format!(
            "CV facts:\n{facts}\n\n{}\n{}",
            posting.job_line(),
            posting.description()
        );
        match ai
            .complete(COVER_LETTER_SYSTEM_PROMPT, &prompt, 0.4, 700, None)
            .await
        {
            Ok(reply) => {
                let letter = text::first(
                    text::strip(reply.content.as_deref().unwrap_or("")),
                    COVER_LETTER_MAX_CHARS,
                );
                Ok(text::presence(&letter).map(str::to_string))
            }
            Err(f) if f.class == OPEN_ERROR => Err(f),
            Err(f) => {
                eprintln!(
                    "worker: [seera_apply] cover letter failed for application {application_id}: {}: {}",
                    f.class, f.message
                );
                Ok(None)
            }
        }
    }

    /// `Answerer#call(questions)`: `{answers:, missing:}`.
    async fn answerer(
        &self,
        ai: &AiModel,
        application_id: i64,
        posting: &PostingRow,
        profile: &Profile,
        facts: &str,
        questions: &[&Question],
    ) -> Result<(Map<String, Value>, Vec<String>), Failure> {
        let askable: Vec<&Question> = questions
            .iter()
            .copied()
            .filter(|q| answers::askable(q))
            .take(answers::MAX_QUESTIONS)
            .collect();
        let values = if askable.is_empty() {
            Map::new()
        } else {
            self.ask(ai, application_id, posting, profile, facts, &askable)
                .await?
        };
        let mut out = Map::new();
        let mut missing = Vec::new();
        for q in questions {
            let value = if askable.contains(q) {
                answers::clean(q, values.get(&q.id).unwrap_or(&Value::Null))
            } else {
                None
            };
            match value {
                None => {
                    if q.required {
                        missing.push(q.id.clone());
                    }
                }
                Some(v) => {
                    out.insert(q.id.clone(), v);
                }
            }
        }
        Ok((out, missing))
    }

    /// `Answerer#ask`: an open breaker raises; any other failure answers nothing.
    async fn ask(
        &self,
        ai: &AiModel,
        application_id: i64,
        posting: &PostingRow,
        profile: &Profile,
        facts: &str,
        questions: &[&Question],
    ) -> Result<Map<String, Value>, Failure> {
        let mut candidate = Map::new();
        if let Some(n) = &profile.nationality {
            candidate.insert("nationality".into(), Value::from(n.as_str()));
        }
        if let Some(n) = answers::notice_text(profile.notice_period.as_deref()) {
            candidate.insert("notice_period".into(), Value::from(n));
        }
        let shown: Vec<Value> = questions
            .iter()
            .map(|q| json!({"id": q.id, "label": q.label, "type": q.kind, "options": q.options}))
            .collect();
        let prompt = format!(
            "CV facts:\n{facts}\n\nCandidate facts:\n{}\n\n{}\n\nQuestions:\n{}",
            active_support_json(&Value::Object(candidate)),
            posting.job_line(),
            active_support_json(&Value::Array(shown))
        );
        let failed = |class: &str, message: &str| {
            eprintln!(
                "worker: [seera_apply] answers failed for application {application_id}: {class}: {message}"
            );
        };
        let reply = match ai
            .complete(ANSWERER_SYSTEM_PROMPT, &prompt, 0.1, 1_500, None)
            .await
        {
            Ok(reply) => reply,
            Err(f) if f.class == OPEN_ERROR => return Err(f),
            Err(f) => {
                failed(&f.class, &f.message);
                return Ok(Map::new());
            }
        };
        let body = crate::worker::imports::json_body(reply.content.as_deref());
        let parsed = match crate::worker::generation::ruby_json(&body) {
            crate::worker::generation::RubyJson::Parsed(value) => value,
            _ => {
                failed("JSON::ParserError", "unexpected token");
                return Ok(Map::new());
            }
        };
        let Value::Object(parsed) = parsed else {
            // `["answers"]` on anything else raises or gives no rows.
            return Ok(Map::new());
        };
        let mut values = Map::new();
        for row in text::array(parsed.get("answers").unwrap_or(&Value::Null)) {
            if let Value::Object(row) = row {
                values.insert(
                    text::to_s(row.get("id").unwrap_or(&Value::Null)),
                    row.get("value").cloned().unwrap_or(Value::Null),
                );
            }
        }
        Ok(values)
    }

    /// What `retry_on` does with a failure: retry later, or `give_up` once the attempts are
    /// spent.
    async fn prepare_failed(
        &self,
        id: i64,
        failure: Failure,
        running: &Running,
    ) -> Result<Outcome, Failure> {
        let open = failure.class == OPEN_ERROR;
        let (key, attempts) = if open {
            ("[AiCircuit::OpenError]", 5)
        } else {
            ("[StandardError]", 3)
        };
        let mut job = running.active_job.clone();
        let executions = job.get("executions").and_then(Value::as_i64).unwrap_or(0) + 1;
        let mut counts = match job.get("exception_executions") {
            Some(Value::Object(map)) => map.clone(),
            _ => Map::new(),
        };
        let count = counts.get(key).and_then(Value::as_i64).unwrap_or(0) + 1;
        counts.insert(key.into(), Value::from(count));
        if count < attempts {
            let mut rand = [0u8; 4];
            getrandom::fill(&mut rand).expect("the system's random numbers");
            let rand = u32::from_le_bytes(rand);
            let delay = retry_delay(open, rand);
            eprintln!(
                "worker: Retrying {CLASS} ({}) after {executions} attempts in {:.3} seconds, due to a {} ({}).",
                job.get("job_id").and_then(Value::as_str).unwrap_or(""),
                delay.as_secs_f64(),
                failure.class,
                failure.message
            );
            job.insert("executions".into(), Value::from(executions));
            job.insert("exception_executions".into(), Value::Object(counts));
            job.insert("provider_job_id".into(), Value::from(running.jid.as_str()));
            job.remove("enqueued_at");
            job.remove("scheduled_at");
            let now = SystemTime::now();
            let at = now + delay;
            let arguments = job
                .get("arguments")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let queue = job
                .get("queue_name")
                .and_then(Value::as_str)
                .unwrap_or("default")
                .to_string();
            let payload = super::active_job_payload(
                CLASS,
                &queue,
                arguments,
                running.locale(),
                running.retry,
                Some(at),
                Some(&job),
                now,
            );
            let env = |name: &str| std::env::var(name).ok();
            let routed = routing::queue_for(CLASS, &queue, &env);
            self.push(&routed, payload, Some(at)).await?;
            return Ok(Outcome::Done);
        }
        // `give_up(error)`.
        eprintln!(
            "worker: [seera_apply] pack failed for application {id}: {}: {}",
            failure.class, failure.message
        );
        if !open {
            self.report(CLASS, &failure, &[]);
        }
        fallback(&self.db, id, "prepare_failed").await?;
        Ok(Outcome::Done)
    }
}

/// `retry_on`'s wait: `AiCircuit.retry_delay` (60 s + `rand(30)`, no jitter) for an open
/// breaker, else `3.seconds` with `retry_jitter` 0.15 (config.load_defaults 6.1+).
fn retry_delay(open: bool, rand: u32) -> Duration {
    if open {
        Duration::from_secs(u64::try_from(OPEN_FOR + i64::from(rand % 30)).unwrap_or(60))
    } else {
        Duration::from_secs_f64(3.0 + f64::from(rand) / f64::from(u32::MAX) * 3.0 * 0.15)
    }
}

/// `PackBuilder#saved`: the profile's answer to this label, if it fits the question.
fn saved_answer(question: &Question, profile: &Profile) -> Option<Value> {
    if !answers::rememberable(question) {
        return None;
    }
    answers::clean(question, &profile.saved_answer(&question.label))
}

/// `TailoredSummary::ARABIC`.
fn arabic(text: &str) -> bool {
    text.chars().any(|c| {
        ('\u{600}'..='\u{6ff}').contains(&c)
            || ('\u{750}'..='\u{77f}').contains(&c)
            || ('\u{fb50}'..='\u{fdff}').contains(&c)
            || ('\u{fe70}'..='\u{feff}').contains(&c)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_arabic() {
        assert!(arabic("Engineer مهندس"));
        assert!(!arabic("Engineer"));
    }

    #[test]
    fn waits_as_retry_on() {
        assert_eq!(retry_delay(true, 31), Duration::from_secs(61));
        let wait = retry_delay(false, u32::MAX).as_secs_f64();
        assert!((3.0..=3.45).contains(&wait), "{wait}");
    }

    #[test]
    fn prompts_are_the_ruby_heredocs() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let read = |f: &str| {
            std::fs::read_to_string(
                root.join("packs/job_applications/app/services/job_applications")
                    .join(f),
            )
            .unwrap()
        };
        let checks = [
            (read("cover_letter.rb"), COVER_LETTER_SYSTEM_PROMPT),
            (read("answerer.rb"), ANSWERER_SYSTEM_PROMPT),
        ];
        for (ruby, prompt) in checks {
            for line in prompt.lines() {
                assert!(ruby.contains(line), "{line}");
            }
        }
        let ruby = read("tailored_summary.rb");
        for line in SUMMARY_SYSTEM_PROMPT.lines() {
            let line = line
                .split_once(". ")
                .filter(|(n, _)| n.len() == 1)
                .map_or(line, |(_, rest)| rest);
            assert!(ruby.contains(line), "{line}");
        }
    }
}
