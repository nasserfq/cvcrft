//! `POST /api/translate_professional_summary` and `POST /api/translate_job_descriptions`:
//! Api::TranslationsController#translate_professional_summary and #translate_job_descriptions
//! (packs/ai_tools), as the résumé builder posts them (JSON, `X-CSRF-Token`, a bare `fetch`'s
//! `*/*`), for a user `AiWrites` serves.
//!
//! In Rails' order: `rate_limit_per_user` `translate` (20 a minute), `refuse_when_ai_busy`, then
//! the action: the free translations left (`UserUsageLimits`: the base plus the coupons' bonuses
//! less the higher of the counter and the completed rows, `nil` when unlimited);
//! `UsageGate.available?` (a free use, or billing on and the balance, the signup bonus granted
//! first, covering the cost), else `render_translation_limit` (429: `no_credits` while billing is
//! on, else `limit_reached`, with `credits_upsell`); the résumé named must be the user's; the
//! text (or the job descriptions, combined as Rails combines them) checked (422 for none);
//! `UsageGate.allow!` under the new `job_id` (`charge::allow`: a free use, else a credit) or the
//! limit; the `ai_translations` row (`pending`, `AiModel.default`, `metadata` with the `job_id`
//! and `overage_kind` when a credit paid) saved; `AiTranslationJob` pushed with Rails' arguments
//! (text, user id, résumé id, `metadata` with `translation_id`); the JSON with `charge_json`.
//!
//! Rails keeps: a résumé that is not the user's (the `rescue` prints the exception),
//! values Rails reads differently (a NUL, a résumé id that is not plain digits, job descriptions
//! that are not objects of text), and whatever `AiWrites` and `units::writes` leave to it. With
//! no Rails Rust answers the résumé that is not the user's and job
//! descriptions given as text (`NoMethodError`), each with the `rescue`'s 500 and Ruby's message.
//!
//! A push that fails after the row is saved is answered as `translation_enqueue_failed` does (the
//! row failed with `error_code: internal` and its credit refunded by `overage_kind`; with no row,
//! the credit refunded by the `job_id`; 500 JSON), with Rust's error text in place of Ruby's.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value as Json, json};

use super::charge::{self, Charge, Payer};
use super::{AiWrites, Refusal, Throttle, Trace, Usage};
use crate::effects::pg::timestamp;
use crate::effects::sidekiq::NativeJob;
use crate::original::{self, Original};
use crate::units::writes::{self, Csrf, Write};

/// The unit's name in the front door's log (`<name> off: <why>` when it cannot load).
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_AI_TRANSLATE";

pub const PATHS: [&str; 2] = [
    "/api/translate_professional_summary",
    "/api/translate_job_descriptions",
];

/// The texts the action prints (`render_translation_limit`), checked at start.
pub(super) const TEXTS: [&str; 5] = [
    "ux_overage.translations.summary_translation.limit_reached",
    "ux_overage.translations.jobs_translation.limit_reached",
    "ux_overage.translations.summary_translation.no_credits",
    "ux_overage.translations.jobs_translation.no_credits",
    "ux_credits.get_credits",
];

const THROTTLE: Throttle = Throttle {
    controller_path: "api/translations",
    name: "translate",
    to: 20,
    within: Duration::from_secs(60),
};

/// `AiTranslationJob`'s `get_sidekiq_options`: Sidekiq's `retry` and `queue`, then
/// `sidekiq_options retry: 3, backtrace: true`.
fn sidekiq_options() -> [(&'static str, Json); 3] {
    [
        ("retry", json!(3)),
        ("queue", json!("default")),
        ("backtrace", json!(true)),
    ]
}

/// `AiTranslation`'s length limits on `arabic_text` (`validates length: 5..5000`).
const MIN_TEXT: usize = 5;
const MAX_TEXT: usize = 5000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Summary,
    Jobs,
}

impl Kind {
    fn from_path(path: &str) -> Option<Self> {
        match path {
            "/api/translate_professional_summary" => Some(Self::Summary),
            "/api/translate_job_descriptions" => Some(Self::Jobs),
            _ => None,
        }
    }

    /// The `UsageGate` kind.
    fn name(self) -> &'static str {
        match self {
            Self::Summary => "summary_translation",
            Self::Jobs => "jobs_translation",
        }
    }

    /// The `UsageGate` kind's counter.
    fn usage(self) -> Usage {
        match self {
            Self::Summary => Usage::SummaryTranslation,
            Self::Jobs => Usage::JobsTranslation,
        }
    }
}

/// The request, as far as the action reads it before charging.
#[derive(Debug, PartialEq)]
enum Text {
    /// `render json: { error: <message> }, status: :unprocessable_entity`.
    Refused(&'static str),
    /// `render_invalid_translation`: the model's one error message (422).
    Invalid(&'static str),
    /// An exception the action raises reading them (`translation_enqueue_failed`'s 500, nothing
    /// to undo): its message.
    Raised(&'static str),
    /// The text to translate, the `metadata` options in the action's order, and the job count.
    Translate {
        text: String,
        options: Vec<(&'static str, Json)>,
        job_count: Option<usize>,
    },
}

/// `params[:arabic_text]`: `None` when Rails reads it differently (not text, a NUL) or its
/// validation would refuse it (Rails answers).
fn summary_text(params: &Map<String, Json>) -> Option<Text> {
    let text = match params.get("arabic_text") {
        None | Some(Json::Null) => None,
        Some(Json::String(text)) => Some(text),
        Some(_) => return None,
    };
    let Some(text) = text.filter(|text| !writes::blank(Some(text))) else {
        return Some(Text::Refused("Arabic text is required"));
    };
    if text.contains('\0') {
        return None;
    }
    length_error(text).or(Some(Text::Translate {
        text: text.clone(),
        options: vec![
            ("temperature", json!(0.7)),
            ("max_tokens", json!(500)),
            ("professional_summary", json!(true)),
        ],
        job_count: None,
    }))
}

/// `params[:job_descriptions]`, filtered and combined as the action does.
fn jobs_text(params: &Map<String, Json>) -> Option<Text> {
    // `blank? || !is_a?(Array)`: anything but a non-empty list is refused alike.
    let jobs = match params.get("job_descriptions") {
        Some(Json::Array(jobs)) if !jobs.is_empty() => jobs,
        _ => return Some(Text::Refused("Job descriptions array is required")),
    };
    let mut valid = Vec::new();
    // `job["responsibilities"]&.any?` on a string (a job given as text that holds the word, or
    // responsibilities given as text): `NoMethodError`, which Rust prints.
    const NO_ANY: &str = "undefined method `any?' for an instance of String";
    for job in jobs {
        // `job["responsibilities"]` on a string is the substring (nil unless it holds the word: no
        // responsibilities); on a string that holds it, or anything else, it raises (a 500).
        let job = match job {
            Json::Object(job) => job,
            Json::String(text) if !text.contains("responsibilities") && !text.contains('\0') => {
                continue;
            }
            Json::String(text) if !text.contains('\0') => {
                return Some(Text::Raised(NO_ANY));
            }
            _ => return None,
        };
        let responsibilities: Vec<&str> = match job.get("responsibilities") {
            None | Some(Json::Null) => Vec::new(),
            Some(Json::String(_)) => return Some(Text::Raised(NO_ANY)),
            Some(Json::Array(items)) => items
                .iter()
                .map(|item| item.as_str().filter(|text| !text.contains('\0')))
                .collect::<Option<_>>()?,
            Some(_) => return None,
        };
        let text = |name| match job.get(name) {
            None | Some(Json::Null) => Some(String::new()),
            Some(Json::String(text)) if !text.contains('\0') => Some(text.clone()),
            Some(_) => None,
        };
        let (title, company) = (text("job_title")?, text("company")?);
        let index = match job.get("index") {
            None => Json::Null,
            Some(index @ (Json::Null | Json::Number(_) | Json::String(_))) => index.clone(),
            Some(_) => return None,
        };
        // `r.to_s.strip.present?` and `select(&:present?)` agree on text with no NUL.
        let present: Vec<&str> = responsibilities
            .into_iter()
            .filter(|text| !writes::blank(Some(text)))
            .collect();
        if !present.is_empty() {
            valid.push((title, company, present.join("\n"), index));
        }
    }
    if valid.is_empty() {
        return Some(Text::Refused(
            "No job descriptions with responsibilities to translate",
        ));
    }
    let text = valid
        .iter()
        .map(|(title, company, lines, _)| format!("[{title} - {company}]\n{lines}"))
        .collect::<Vec<_>>()
        .join("\n\n---\n\n");
    let indices: Vec<Json> = valid.iter().map(|(.., index)| index.clone()).collect();
    length_error(&text).or(Some(Text::Translate {
        text,
        options: vec![
            ("temperature", json!(0.7)),
            ("max_tokens", json!(2000)),
            ("job_descriptions", json!(true)),
            ("job_indices", Json::Array(indices)),
        ],
        job_count: Some(valid.len()),
    }))
}

/// `validates :arabic_text, length: { minimum: 5, maximum: 5000 }` (characters): the error's
/// full message, in English for both locales (config/locales/ar.yml has no `activerecord` texts and
/// `i18n.fallbacks` is `[:en]`).
fn length_error(text: &str) -> Option<Text> {
    let length = text.chars().count();
    if length < MIN_TEXT {
        Some(Text::Invalid(
            "Arabic text is too short (minimum is 5 characters)",
        ))
    } else if length > MAX_TEXT {
        Some(Text::Invalid(
            "Arabic text is too long (maximum is 5000 characters)",
        ))
    } else {
        None
    }
}

/// `owned_resume_id`'s input: `Some(None)` for a blank one, else the id `find` casts it to
/// (`to_i`: `"123.0"`, the float `123.0` as the reader spells it, is 123; `"abc"` is 0, no row)
/// with the text its `RecordNotFound` prints. `None` for a list, a hash or an id past `bigint`.
fn resume_param(params: &Map<String, Json>) -> Option<Option<(i64, String)>> {
    match params.get("resume_id") {
        None | Some(Json::Null) | Some(Json::Bool(false)) => Some(None),
        Some(Json::String(text)) if writes::blank(Some(text)) => Some(None),
        Some(Json::String(text)) => Some(Some((super::ruby_to_i(text)?, text.clone()))),
        Some(Json::Number(n)) => Some(Some((n.as_i64()?, n.to_string()))),
        // `Integer#cast(true)` is 1.
        Some(Json::Bool(true)) => Some(Some((1, "true".into()))),
        Some(_) => None,
    }
}

pub async fn serve(ai: Arc<AiWrites>, State(original): State<Original>, req: Request) -> Response {
    let Some(kind) = Kind::from_path(req.uri().path()) else {
        return original::fallback(
            "ai_writes/translations",
            "other-route",
            State(original),
            req,
        )
        .await;
    };
    let headers = req.headers().clone();
    let (write, sent) = match writes::read(req, ai.site.keys(), Csrf::Always).await {
        Ok(read) => read,
        Err(why) => return (StatusCode::PAYLOAD_TOO_LARGE, why).into_response(),
    };
    if let Some(write) = write
        && let Some(trace) = ai.trace(&headers)
        && let Some(response) = translate(&ai, write, kind, &headers, &trace).await
    {
        return response;
    }
    original::fallback(
        "ai_writes/translations",
        "declined",
        State(original),
        sent.into_request(),
    )
    .await
}

async fn translate(
    ai: &AiWrites,
    mut write: Write,
    kind: Kind,
    headers: &axum::http::HeaderMap,
    trace: &Trace,
) -> Option<Response> {
    if write.method != Method::POST {
        return None;
    }
    let user = ai.user(&mut write, SWITCH).await?;
    let refusal = Refusal::read(&write.visit, headers, &write.base_url)?;
    let text = match kind {
        Kind::Summary => summary_text(&write.params)?,
        Kind::Jobs => jobs_text(&write.params)?,
    };
    let resume = resume_param(&write.params)?;
    let resume_id = resume.as_ref().map(|(id, _)| *id);
    let pool = ai.db.primary();
    // `owned_resume_id`'s `find`, which raises after the limits (the `rescue`'s 500): Rust
    // answers that with no Rails behind the front door.
    let mut not_found = None;
    if let Some((id, printed)) = &resume {
        let owned: Option<i64> = sqlx::query_scalar(
            "SELECT \"resumes\".\"id\" FROM \"resumes\" WHERE \"resumes\".\"user_id\" = $1 \
             AND \"resumes\".\"id\" = $2 LIMIT 1",
        )
        .bind(user.id)
        .bind(id)
        .fetch_optional(pool)
        .await
        .map_err(|why| eprintln!("front door: {SWITCH}: finding the résumé: {why}"))
        .ok()?;
        if owned.is_none() {
            not_found = Some(format!(
                "Couldn't find Resume with 'id'={printed} [WHERE \"resumes\".\"user_id\" = $1]"
            ));
        }
    }
    let busy = ai.busy("default", SystemTime::now(), SWITCH).await?;
    let analytics = write.analytics.clone();
    let visit = match ai
        .gate(write.visit, &refusal, &THROTTLE, user.id, &busy, SWITCH)
        .await?
    {
        Ok(visit) => visit,
        Err(refused) => return Some(refused),
    };
    // From here Rust answers whatever happens: the counter is written.
    let payer = &user.payer;
    let remaining = match charge::remaining(pool, payer, kind.usage()).await {
        Ok(remaining) => remaining,
        Err(why) => return internal_error(ai, visit, &why),
    };
    match charge::available(pool, payer, kind.usage(), ai.signup_bonus).await {
        Ok(true) => {}
        Ok(false) => return limit(ai, visit, kind, payer),
        Err(why) => return internal_error(ai, visit, &why),
    }
    if let Some(message) = not_found {
        return raised(ai, visit, kind, &message);
    }
    let (text, options, job_count) = match text {
        Text::Raised(message) => return raised(ai, visit, kind, message),
        Text::Refused(error) => {
            return ai.json(
                visit,
                &json!({ "error": error }),
                StatusCode::UNPROCESSABLE_ENTITY,
            );
        }
        Text::Invalid(error) => {
            return ai.json(
                visit,
                &json!({ "error": error, "errors": [error] }),
                StatusCode::UNPROCESSABLE_ENTITY,
            );
        }
        Text::Translate {
            text,
            options,
            job_count,
        } => (text, options, job_count),
    };
    let job_id = random_hex(12);
    let mut metadata = Map::new();
    for (key, value) in options {
        metadata.insert(key.into(), value);
    }
    metadata.insert("job_id".into(), Json::String(job_id.clone()));
    let charged = match charge::allow(pool, payer, kind.usage(), &job_id, ai.signup_bonus).await {
        Ok(Charge::Blocked) => return limit(ai, visit, kind, payer),
        Ok(charged) => charged,
        Err(why) => return internal_error(ai, visit, &why),
    };
    // `enqueue_translation`: a credit is named on the row, so a failure refunds it.
    if let Charge::Credit { .. } = charged {
        metadata.insert("overage_kind".into(), Json::String(kind.name().into()));
    }
    let id = match insert(ai, user.id, resume_id, &text, &metadata).await {
        Ok(id) => id,
        Err(why) => {
            // `translation_enqueue_failed` with no row saved: the credit given back.
            if let Charge::Credit { .. } = charged
                && let Err(failed) = charge::refund(pool, user.id, kind.usage(), &job_id).await
            {
                eprintln!("front door: {SWITCH}: refunding {job_id}: {failed}");
            }
            return internal_error(ai, visit, &why);
        }
    };
    let mut job_options = metadata.clone();
    job_options.insert("translation_id".into(), json!(id));
    let options = sidekiq_options();
    let job = NativeJob {
        class: "AiTranslationJob",
        options: &options,
        args: vec![
            Json::String(text),
            json!(user.id),
            resume_id.map_or(Json::Null, Json::from),
            Json::Object(job_options),
        ],
    };
    if let Err(why) = ai
        .redis
        .push(job.queue(), &job.payload(trace.clone(), SystemTime::now()))
        .await
    {
        if let Err(failed) = fail_unfinished(pool, user.id, id, &why).await {
            eprintln!("front door: {SWITCH}: failing translation {id}: {failed}");
        }
        eprintln!("front door: {SWITCH}: {} error: {why}", kind.name());
        return ai.json(
            visit,
            &json!({ "error": "Translation failed", "message": why }),
            StatusCode::INTERNAL_SERVER_ERROR,
        );
    }
    // `projected_remaining`: the count read before the charge, less this one; `nil` when
    // unlimited.
    let projected = remaining.map_or(Json::Null, |left| json!((left - 1).max(0)));
    let resume = resume_id.map_or(Json::Null, Json::from);
    let event = match job_count {
        None => {
            json!({"type": "professional_summary", "resume_id": resume, "remaining": projected})
        }
        Some(count) => json!({
            "type": "job_descriptions",
            "resume_id": resume,
            "job_count": count,
            "remaining": projected,
        }),
    };
    analytics.track(user.id, "translation_requested", event);
    let mut body = Map::new();
    body.insert("job_id".into(), json!(job_id));
    body.insert("status".into(), json!("queued"));
    match job_count {
        None => {
            body.insert("remaining_summary".into(), projected);
        }
        Some(count) => {
            body.insert("job_count".into(), json!(count));
            body.insert("remaining_jobs".into(), projected);
        }
    }
    body.insert("unlimited".into(), json!(payer.unlimited));
    // `charge_json`.
    match charged {
        Charge::Credit { balance } => {
            body.insert("charged".into(), json!("credit"));
            body.insert("credits_spent".into(), json!(kind.usage().cost()));
            body.insert("credit_balance".into(), json!(balance));
        }
        _ => {
            body.insert("charged".into(), json!("free"));
        }
    }
    let message = match job_count {
        None => "Translation job has been queued. Please poll for status.".to_string(),
        Some(count) => format!("Translation job has been queued for {count} job descriptions."),
    };
    body.insert("message".into(), Json::String(message));
    ai.json(visit, &Json::Object(body), StatusCode::OK)
}

/// `translation_enqueue_failed` for an exception before anything was charged or saved: the
/// message in the 500 JSON.
fn raised(
    ai: &AiWrites,
    visit: crate::units::html::Visit,
    kind: Kind,
    message: &str,
) -> Option<Response> {
    eprintln!("front door: {SWITCH}: {} error: {message}", kind.name());
    ai.json(
        visit,
        &json!({ "error": "Translation failed", "message": message }),
        StatusCode::INTERNAL_SERVER_ERROR,
    )
}

/// `render_translation_limit(kind)`: `no_credits` while billing is on, else `limit_reached`,
/// with `max` (or `∞`) and `credits_upsell`.
fn limit(
    ai: &AiWrites,
    visit: crate::units::html::Visit,
    kind: Kind,
    payer: &Payer,
) -> Option<Response> {
    let variant = if payer.billing {
        "no_credits"
    } else {
        "limit_reached"
    };
    let error = ai
        .site
        .views
        .text_with(
            visit.locale,
            &format!("ux_overage.translations.{}.{variant}", kind.name()),
            &[("max", payer.max_text(kind.usage()))],
        )
        .ok()?;
    let mut body = Map::new();
    body.insert("error".into(), Json::String(error));
    body.insert("limit_reached".into(), json!(true));
    body.insert("remaining".into(), json!(0));
    let locale = visit.locale;
    body.extend(payer.upsell(|| ai.site.views.text(locale, "ux_credits.get_credits").ok())?);
    ai.json(visit, &Json::Object(body), StatusCode::TOO_MANY_REQUESTS)
}

/// A database error after the counter: the action's `rescue` (500 JSON with the message).
fn internal_error(ai: &AiWrites, visit: crate::units::html::Visit, why: &str) -> Option<Response> {
    eprintln!("front door: {SWITCH}: {why}");
    ai.json(
        visit,
        &json!({ "error": "Translation failed", "message": why }),
        StatusCode::INTERNAL_SERVER_ERROR,
    )
}

/// `translation.save!`: the row as `build_translation` makes it.
async fn insert(
    ai: &AiWrites,
    user_id: i64,
    resume_id: Option<i64>,
    text: &str,
    metadata: &Map<String, Json>,
) -> Result<i64, String> {
    let now = timestamp(SystemTime::now());
    sqlx::query_scalar(
        "INSERT INTO \"ai_translations\" (\"user_id\", \"resume_id\", \"arabic_text\", \
         \"ai_model\", \"status\", \"created_at\", \"updated_at\", \"metadata\") \
         VALUES ($1, $2, $3, $4, 'pending', $5::timestamp, $5::timestamp, $6::jsonb) RETURNING \"id\"",
    )
    .bind(user_id)
    .bind(resume_id)
    .bind(text)
    .bind(&ai.ai_model)
    .bind(&now)
    .bind(Json::Object(metadata.clone()).to_string())
    .fetch_one(ai.db.primary())
    .await
    .map_err(|e| e.to_string())
}

/// `AiTranslation#fail_unfinished!(message, error_code: "internal")` on the row just saved, then
/// `AiTranslationJob.refund_overage`: the credit named by `overage_kind` given back under the
/// row's `job_id`.
async fn fail_unfinished(
    pool: &sqlx::PgPool,
    user_id: i64,
    id: i64,
    message: &str,
) -> Result<(), String> {
    let english: String = format!("Translation failed: {message}")
        .chars()
        .take(MAX_TEXT)
        .collect();
    let result = async {
        let mut tx = pool.begin().await?;
        let row: Option<(String, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT \"status\", \"metadata\"->>'overage_kind', \"metadata\"->>'job_id' \
             FROM \"ai_translations\" WHERE \"ai_translations\".\"id\" = $1 LIMIT 1 FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((status, kind, job_id)) = row else {
            tx.commit().await?;
            return Ok(None);
        };
        let failed = matches!(status.as_str(), "pending" | "processing");
        if failed {
            sqlx::query(
                "UPDATE \"ai_translations\" SET \"status\" = 'failed', \"english_text\" = $1, \
                 \"metadata\" = COALESCE(\"metadata\", '{}'::jsonb) || $2::jsonb, \
                 \"updated_at\" = $3::timestamp WHERE \"ai_translations\".\"id\" = $4",
            )
            .bind(&english)
            .bind(json!({ "error": message, "error_code": "internal" }).to_string())
            .bind(timestamp(SystemTime::now()))
            .bind(id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok::<_, sqlx::Error>(failed.then_some((kind, job_id)))
    }
    .await;
    // `refund_overage`: `overage_kind.presence`, the charge under the row's `job_id`.
    if let Some((Some(kind), job_id)) = result.map_err(|e| e.to_string())?
        && !writes::blank(Some(&kind))
    {
        let key = format!("overage:{kind}:{user_id}:{}", job_id.unwrap_or_default());
        charge::give_back(
            pool,
            user_id,
            &key,
            |charge_id| json!({ "kind": kind, "refunded_entry_id": charge_id }),
        )
        .await?;
    }
    Ok(())
}

/// `SecureRandom.hex(n)`.
fn random_hex(n: usize) -> String {
    let mut bytes = vec![0u8; n];
    getrandom::fill(&mut bytes).expect("the system's random numbers");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(value: Json) -> Map<String, Json> {
        match value {
            Json::Object(map) => map,
            _ => unreachable!(),
        }
    }

    #[test]
    fn reads_the_summary_as_rails() {
        assert_eq!(
            summary_text(&params(json!({}))),
            Some(Text::Refused("Arabic text is required"))
        );
        assert_eq!(
            summary_text(&params(json!({"arabic_text": " \u{a0}"}))),
            Some(Text::Refused("Arabic text is required"))
        );
        assert_eq!(
            summary_text(&params(json!({"arabic_text": "abcd"}))),
            Some(Text::Invalid(
                "Arabic text is too short (minimum is 5 characters)"
            ))
        );
        assert_eq!(summary_text(&params(json!({"arabic_text": 12345}))), None);
        assert_eq!(
            summary_text(&params(json!({"arabic_text": "ab\u{0}cdef"}))),
            None
        );
        assert_eq!(
            summary_text(&params(json!({"arabic_text": "x".repeat(5001)}))),
            Some(Text::Invalid(
                "Arabic text is too long (maximum is 5000 characters)"
            ))
        );
        let Some(Text::Translate { text, options, .. }) =
            summary_text(&params(json!({"arabic_text": "مطور برمجيات"})))
        else {
            panic!("a text")
        };
        assert_eq!(text, "مطور برمجيات");
        assert_eq!(options[1], ("max_tokens", json!(500)));
    }

    #[test]
    fn combines_job_descriptions_as_rails() {
        for refused in [
            json!({}),
            json!({"job_descriptions": []}),
            json!({"job_descriptions": "x"}),
        ] {
            assert_eq!(
                jobs_text(&params(refused)),
                Some(Text::Refused("Job descriptions array is required"))
            );
        }
        assert_eq!(
            jobs_text(&params(json!({"job_descriptions": ["x"]}))),
            Some(Text::Refused(
                "No job descriptions with responsibilities to translate"
            ))
        );
        assert_eq!(jobs_text(&params(json!({"job_descriptions": [1]}))), None);
        assert_eq!(
            jobs_text(&params(
                json!({"job_descriptions": [{"responsibilities": [" "]}]})
            )),
            Some(Text::Refused(
                "No job descriptions with responsibilities to translate"
            ))
        );
        let Some(Text::Translate {
            text,
            options,
            job_count,
        }) = jobs_text(&params(json!({"job_descriptions": [
            {"index": 0, "job_title": "مهندس", "company": "Acme", "responsibilities": ["قاد", " ", "شحن"]},
            {"index": 1, "responsibilities": []},
            {"index": "2", "responsibilities": ["كتب"]},
        ]})))
        else {
            panic!("a text")
        };
        assert_eq!(text, "[مهندس - Acme]\nقاد\nشحن\n\n---\n\n[ - ]\nكتب");
        assert_eq!(options[3], ("job_indices", json!([0, "2"])));
        assert_eq!(job_count, Some(2));
    }

    #[test]
    fn job_descriptions_as_text_raise() {
        let no_any = Some(Text::Raised(
            "undefined method `any?' for an instance of String",
        ));
        for raising in [
            json!({"job_descriptions": ["responsibilities"]}),
            json!({"job_descriptions": ["x", "responsibilities"]}),
            json!({"job_descriptions": [{"responsibilities": "قاد"}]}),
        ] {
            assert_eq!(jobs_text(&params(raising)), no_any);
        }
        assert_eq!(jobs_text(&params(json!({"job_descriptions": [1]}))), None);
    }

    #[test]
    fn reads_resume_ids_as_find_does() {
        let read = |id: Json| resume_param(&params(json!({ "resume_id": id })));
        assert_eq!(resume_param(&params(json!({}))), Some(None));
        assert_eq!(read(json!("")), Some(None));
        assert_eq!(read(json!(12)), Some(Some((12, "12".into()))));
        assert_eq!(read(json!("12")), Some(Some((12, "12".into()))));
        // A float as the reader spells it (`Float#to_s`), then `to_i`.
        assert_eq!(read(json!("123.0")), Some(Some((123, "123.0".into()))));
        assert_eq!(read(json!("1.5")), Some(Some((1, "1.5".into()))));
        assert_eq!(read(json!("12abc")), Some(Some((12, "12abc".into()))));
        assert_eq!(read(json!("abc")), Some(Some((0, "abc".into()))));
        assert_eq!(read(json!("-3")), Some(Some((-3, "-3".into()))));
        assert_eq!(read(json!(true)), Some(Some((1, "true".into()))));
        assert_eq!(read(json!([1])), None);
    }
}
