//! CvGenerationsController's writes that start or stop a job-based CV (packs/ai_tools), for a user
//! `AiWrites` serves:
//!
//! - `create` (`POST /cv_generations`) as the new page posts it (a form body, `Accept:
//!   application/json`, CSRF skipped for JSON): `rate_limit_per_user` `cv-generation` (5 a minute),
//!   `ensure_user_has_resume` (422), `refuse_when_ai_busy`, the 150 finished CVs cap (422), the free
//!   generations left (429), `cv_generation` params, the résumé (422 when blank), the job
//!   description checked with the model's rule (422), `UsageGate.allow!` (`charge::allow`: a free use, else a credit while billing is on, or
//!   429 with `credits_upsell`), then
//!   `CvGenerationService#generate_cv`: the `processing` row with its options as `metadata` and
//!   `CvGeneratorJob` pushed, and the 201 JSON.
//! - `retry` (`POST /cv_generations/:id/retry`, the page's button): the same rate limit,
//!   `require_saved_resume`, `refuse_when_ai_busy`, then `retry_cv_generation`: `failed ->
//!   processing` (conditional), `allow!` under `retry:<id>:<uuid>` or back to `failed`, the
//!   `metadata` written again with the new `overage_key` when a credit paid (none otherwise),
//!   `CvGeneratorJob` with `OPTION_KEYS`; the redirect and its flash. A push that fails resets the
//!   row to `failed` and refunds the credit.
//! - `cancel` (`POST /cv_generations/:id/cancel`): `cancel!` (`processing -> cancelled`,
//!   conditional, then `refund_overage`: the credit named by `metadata["overage_key"]` given
//!   back); the redirect and its flash.
//! - `regenerate` (`generations/inline.rs` for the run): the redirects where no AI runs, and the
//!   run in the request with a free use or a credit, refunded when it fails.
//!
//!   An HTML `create` gets the same checks with `format.html`'s answers: the redirects with their
//!   flash (`need_resume_for_job` to `/resumes/new`, the limits to `/cv_generations`, a missing
//!   résumé or a refused job description to `/cv_generations/new`, the queued notice to
//!   `new?cv_generation_id=`), and Rails' 500 page where the action raises.
//!
//! Rails keeps: `resume_draft`
//! (`generation_writes`), another user's generation or résumé (404), `metadata` Rust would not
//! print back as Active Support does (floats outside plain decimals), parameters Rails reads
//! differently, and what `AiWrites` and `units::writes` leave to it. With no Rails
//! (`SEERA_ORIGINAL=none`) Rust answers the 404s (after the rate limit, as Rails), a
//! temperature `to_f` reads whole (`1e-5`; the column and the job's arguments written as the JSON
//! gem spells floats, `effects::fpconv`) and a
//! `regenerating_at` held as text (`to_i`).

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value as Json, json};

use super::charge::{self, Charge, Payer};
use super::{AiWrites, Busy, Refusal, Throttle, Trace, Usage};

pub(super) mod inline;
use crate::effects::pg::timestamp;
use crate::effects::sidekiq::NativeJob;
use crate::original::{self, Original};
use crate::units::html::{Format, Visit};
use crate::units::json_api;
use crate::units::writes::{self, Csrf, Write};

/// Kill switch: `RUST_ANYTHING_UNIT_AI_GENERATE=original` leaves create, retry, cancel and
/// regenerate to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_AI_GENERATE";

pub const PATHS: [&str; 2] = ["/cv_generations", "/cv_generations/{id}/{action}"];

/// The texts the actions print, checked at start.
pub(super) const TEXTS: [&str; 7] = [
    "resume.need_resume_for_job",
    "ux_i18n2.cv_generations.need_resume_first",
    "ux_i18n2.cv_generations.show.processing_title",
    "ux_i18n2.cv_generations.overall_limit_reached",
    "ux_i18n2.cv_generations.job_credits_used_with_max",
    "ux_i18n2.cv_generations.job_credits_used",
    "cv_generation.choose_resume",
];

const THROTTLE: Throttle = Throttle {
    controller_path: "cv_generations",
    name: "cv-generation",
    to: 5,
    within: Duration::from_secs(60),
};

/// `CvGeneration::REGENERATE_CLAIM_TTL`, in seconds.
const REGENERATE_CLAIM_TTL: i64 = 600;

/// `CvGenerationsController::MAX_CV_GENERATIONS`.
const MAX_CV_GENERATIONS: i64 = 150;
/// `CvGeneratorJob::OPTION_KEYS`, in order (`Hash#slice` keeps the order asked for).
const OPTION_KEYS: [&str; 7] = [
    "complete_name",
    "email",
    "temperature",
    "max_tokens",
    "ats_template",
    "source",
    "overage_key",
];

/// `CvGeneratorJob`'s `get_sidekiq_options`.
fn sidekiq_options() -> [(&'static str, Json); 3] {
    [
        ("retry", json!(3)),
        ("queue", json!("default")),
        ("backtrace", json!(true)),
    ]
}

/// The ATS templates `AtsTemplatePdfService.normalize_template_key` knows, the default first
/// (`AtsStylePresets::AtsStyleCatalog.styles` and each preset's `def self.key = "..."`).
pub struct Templates(Vec<String>);

impl Templates {
    /// The keys of `units::resume_show::template_catalog`, in its order.
    pub fn load() -> Result<Self, String> {
        let keys = super::super::resume_show::template_catalog()?
            .into_iter()
            .map(|(key, _)| key)
            .collect();
        Ok(Self(keys))
    }

    /// `normalize_template_key(param.to_s)`: a known key, else the default.
    fn normalize(&self, key: Option<&str>) -> String {
        let key = key.unwrap_or_default();
        if self.0.iter().any(|known| known == key) {
            key.to_string()
        } else {
            self.0[0].clone()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Create,
    Retry(i64),
    Cancel(i64),
    Regenerate(i64),
}

fn route(path: &str) -> Option<Action> {
    if path == "/cv_generations" {
        return Some(Action::Create);
    }
    let (id, action) = path.strip_prefix("/cv_generations/")?.split_once('/')?;
    let id = json_api::plain_id(id)?;
    match action {
        "retry" => Some(Action::Retry(id)),
        "cancel" => Some(Action::Cancel(id)),
        "regenerate" => Some(Action::Regenerate(id)),
        _ => None,
    }
}

pub async fn serve(
    ai: Arc<AiWrites>,
    templates: Arc<Templates>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let Some(action) = route(req.uri().path()) else {
        return original::fallback("ai_writes/generations", "other-route", State(original), req)
            .await;
    };
    let headers = req.headers().clone();
    let csrf = match action {
        Action::Create => Csrf::SkippedForJson,
        Action::Retry(_) | Action::Cancel(_) | Action::Regenerate(_) => Csrf::Always,
    };
    let (write, sent) = match writes::read(req, ai.site.keys(), csrf).await {
        Ok(read) => read,
        Err(why) => return (StatusCode::PAYLOAD_TOO_LARGE, why).into_response(),
    };
    if let Some(mut write) = write
        && write.method == Method::POST
        && let Some(trace) = ai.trace(&headers)
        && let Some(user) = ai.user(&mut write, SWITCH).await
    {
        let answer = match action {
            Action::Create => {
                let refusal = Refusal::read(&write.visit, &headers, &write.base_url);
                match refusal {
                    Some(refusal) => {
                        create(&ai, &templates, write, &user.payer, refusal, &trace).await
                    }
                    None => None,
                }
            }
            Action::Retry(id) => {
                let refusal = Refusal::read(&write.visit, &headers, &write.base_url);
                match refusal {
                    Some(refusal) => retry(&ai, write, &user.payer, id, refusal, &trace).await,
                    None => None,
                }
            }
            Action::Cancel(id) => cancel(&ai, write, user.id, id).await,
            Action::Regenerate(id) => {
                let refusal = Refusal::read(&write.visit, &headers, &write.base_url);
                match refusal {
                    Some(refusal) => regenerate(&ai, write, &user.payer, id, refusal).await,
                    None => None,
                }
            }
        };
        if let Some(response) = answer {
            return response;
        }
    }
    original::fallback(
        "ai_writes/generations",
        "declined",
        State(original),
        sent.into_request(),
    )
    .await
}

/// `cv_generation_params`, as far as `create` reads them.
struct Params {
    resume_id: Option<i64>,
    job_description: String,
    complete_name: Option<String>,
    email: Option<String>,
    temperature: f64,
    max_tokens: i64,
    ats_template: Option<String>,
}

/// `params.require(:cv_generation).permit(...)`: `None` when Rails reads it otherwise (missing,
/// not a hash, a nested value, a NUL in a name, a temperature that is not a plain decimal).
fn params(write: &Write) -> Option<Params> {
    let Some(Json::Object(fields)) = write.params.get("cv_generation") else {
        return None;
    };
    if fields.is_empty() {
        return None;
    }
    let text = |name: &str| -> Option<Option<String>> {
        match fields.get(name) {
            None | Some(Json::Null) => Some(None),
            Some(Json::String(text)) => Some(Some(text.clone())),
            Some(Json::Number(n)) if n.is_i64() => Some(Some(n.to_string())),
            Some(_) => None,
        }
    };
    let resume_id = match text("resume_id")? {
        None => None,
        Some(id) if writes::blank(Some(&id)) => None,
        Some(id) => Some(json_api::plain_id(&id)?),
    };
    // `.to_s.delete("\u0000").strip`: Ruby's `strip` takes ASCII white space (and NUL) from the ends.
    let job_description = text("job_description")?
        .unwrap_or_default()
        .replace('\0', "")
        .trim_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r'])
        .to_string();
    let complete_name = text("complete_name")?;
    let email = text("email")?;
    if complete_name.iter().chain(&email).any(|t| t.contains('\0')) {
        return None;
    }
    // `(temperature.presence || 0.7).to_f.clamp(0.0, 1.0)`, for plain decimals only; with no
    // Rails, any float `to_f` reads whole (`1e-5`), written as the JSON gem spells it.
    let temperature = match text("temperature")? {
        Some(t) if !writes::blank(Some(&t)) => match plain_decimal(&t) {
            Some(t) => t.clamp(0.0, 1.0),
            None if crate::units::not_found::no_original() => {
                let t = ruby_float_text(&t)?.clamp(0.0, 1.0);
                crate::effects::as_json::json_gem_float(t)?;
                t
            }
            None => return None,
        },
        _ => 0.7,
    };
    // `(max_tokens.presence || 10000).to_i.clamp(1000, 10000)`.
    let max_tokens = match text("max_tokens")? {
        Some(t) if !writes::blank(Some(&t)) => super::ruby_to_i(&t)?.clamp(1000, 10000),
        _ => 10000,
    };
    Some(Params {
        resume_id,
        job_description,
        complete_name,
        email,
        temperature,
        max_tokens,
        ats_template: text("ats_template")?,
    })
}

/// A `to_f` Rust and Ruby print the same after the clamp: digits, an optional point and up to
/// four decimals (so none below 0.0001 but 0).
pub(super) fn plain_decimal(text: &str) -> Option<f64> {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    (!whole.is_empty()
        && whole.len() <= 3
        && digits(whole)
        && fraction.len() <= 4
        && digits(fraction))
    .then(|| text.parse().ok())
    .flatten()
}

/// `String#to_f` of a float written out whole: an optional sign, digits with an optional
/// fraction (either side may be empty, not both), an optional exponent. `None` for anything
/// else (underscores, trailing text), which Ruby reads by rules of its own.
fn ruby_float_text(text: &str) -> Option<f64> {
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    let body = text.strip_prefix(['+', '-']).unwrap_or(text);
    let (number, exponent) = match body.split_once(['e', 'E']) {
        Some((number, exponent)) => (number, Some(exponent)),
        None => (body, None),
    };
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    let number_ok =
        (!whole.is_empty() || !fraction.is_empty()) && digits(whole) && digits(fraction);
    let exponent_ok = exponent.is_none_or(|e| {
        let e = e.strip_prefix(['+', '-']).unwrap_or(e);
        !e.is_empty() && e.len() <= 4 && digits(e)
    });
    (number_ok && exponent_ok && text.len() <= 64)
        .then(|| text.parse::<f64>().ok())
        .flatten()
        .filter(|f| f.is_finite())
}

/// `job_description_error`: the model's first error on `job_description`, in English (no
/// `activerecord` texts in config/locales; `i18n.fallbacks` is `[:en]`).
pub(super) fn job_description_error(text: &str) -> Option<&'static str> {
    if writes::blank(Some(text)) {
        return Some("Job description can't be blank");
    }
    match text.chars().count() {
        0..=9 => Some("Job description is too short (minimum is 10 characters)"),
        5001.. => Some("Job description is too long (maximum is 5000 characters)"),
        _ => None,
    }
}

async fn create(
    ai: &AiWrites,
    templates: &Templates,
    write: Write,
    payer: &Payer,
    refusal: Refusal,
    trace: &Trace,
) -> Option<Response> {
    let user_id = payer.id;
    let html = write.visit.format != Format::Json;
    let base_url = write.base_url.clone();
    // `respond_to`: the JSON, or for HTML the redirect with its flash.
    let reply =
        |mut visit: Visit, body: Json, status: StatusCode, to: (&'static str, &str, String)| {
            if !html {
                return ai.json(visit, &body, status);
            }
            let (name, path, text) = to;
            visit.set_flash(name, text);
            visit.redirect(&ai.site, &format!("{base_url}{path}"))
        };
    // An exception: Rails' 500 page for HTML, PublicExceptions' JSON 500 otherwise.
    let failed = |visit: Visit, why: &str| {
        if !html {
            return server_error(ai, visit, why);
        }
        eprintln!("front door: {SWITCH}: {why}");
        Some(crate::units::html::public_exception(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ai.error_page,
            false,
            Some(visit.request_id()),
            visit.started(),
        ))
    };
    let params = params(&write)?;
    let pool = ai.db.primary();
    let read = async {
        let has_resume: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM \"resumes\" WHERE \"resumes\".\"user_id\" = $1 \
             AND \"resumes\".\"is_draft\" = FALSE LIMIT 1",
        )
        .bind(user_id)
        .fetch_optional(pool)
        .await?;
        let owned = match params.resume_id {
            None => true,
            Some(id) => sqlx::query_scalar::<_, i64>(
                "SELECT \"resumes\".\"id\" FROM \"resumes\" WHERE \"resumes\".\"user_id\" = $1 \
                 AND \"resumes\".\"id\" = $2 LIMIT 1",
            )
            .bind(user_id)
            .bind(id)
            .fetch_optional(pool)
            .await?
            .is_some(),
        };
        Ok::<_, sqlx::Error>((has_resume.is_some(), owned))
    }
    .await
    .map_err(|why| eprintln!("front door: {SWITCH}: reading: {why}"))
    .ok()?;
    let (has_resume, owned) = read;
    // Another user's résumé: `find` raises after the checks (Rails' 404; Rust answers it with no
    // Rails behind the front door). With no saved résumé, `ensure_user_has_resume` answers first.
    if has_resume && !owned && !crate::units::not_found::no_original() {
        return None;
    }
    // `ensure_user_has_resume` halts before `refuse_when_ai_busy` reads the breaker.
    let busy = if has_resume {
        ai.busy("default", SystemTime::now(), SWITCH).await?
    } else {
        Busy::unread()
    };
    let visit = match ai
        .gate(write.visit, &refusal, &THROTTLE, user_id, &busy, SWITCH)
        .await?
    {
        Ok(visit) => visit,
        Err(refused) => return Some(refused),
    };
    let locale = visit.locale;
    let text = |key: &str, max: Option<i64>| {
        let values: Vec<(&str, String)> = max.map(|m| ("max", m.to_string())).into_iter().collect();
        ai.site.views.text_with(locale, key, &values).ok()
    };
    let text_with = |key: &str, max: &str| {
        ai.site
            .views
            .text_with(locale, key, &[("max", max.to_string())])
            .ok()
    };
    if !has_resume {
        let alert = if html {
            text("resume.need_resume_for_job", None)?
        } else {
            String::new()
        };
        return reply(
            visit,
            json!({
                "error": text("ux_i18n2.cv_generations.need_resume_first", None)?,
                "redirect_url": "/resumes/new",
            }),
            StatusCode::UNPROCESSABLE_ENTITY,
            ("alert", "/resumes/new", alert),
        );
    }
    let completed: i64 = match sqlx::query_scalar(
        "SELECT COUNT(*) FROM \"cv_generations\" WHERE \"cv_generations\".\"user_id\" = $1 \
         AND (cv_generations.ai_model IS DISTINCT FROM 'cv_builder') \
         AND \"cv_generations\".\"status\" = 'completed'",
    )
    .bind(user_id)
    .fetch_one(pool)
    .await
    {
        Ok(count) => count,
        Err(why) => return failed(visit, &why.to_string()),
    };
    if completed >= MAX_CV_GENERATIONS {
        let error = text(
            "ux_i18n2.cv_generations.overall_limit_reached",
            Some(MAX_CV_GENERATIONS),
        )?;
        return reply(
            visit,
            json!({ "error": error, "limit_reached": true }),
            StatusCode::UNPROCESSABLE_ENTITY,
            ("alert", "/cv_generations", error.clone()),
        );
    }
    let usage = Usage::JobBasedGeneration;
    let upsell = || payer.upsell(|| text("ux_credits.get_credits", None));
    match charge::available(pool, payer, usage, ai.signup_bonus).await {
        Ok(true) => {}
        Ok(false) => {
            let error = text_with(
                "ux_i18n2.cv_generations.job_credits_used_with_max",
                &payer.max_text(usage),
            )?;
            let mut body = Map::new();
            body.insert("error".into(), Json::String(error.clone()));
            body.insert("limit_reached".into(), json!(true));
            body.insert("remaining".into(), json!(0));
            body.extend(upsell()?);
            return reply(
                visit,
                Json::Object(body),
                StatusCode::TOO_MANY_REQUESTS,
                ("alert", "/cv_generations", error),
            );
        }
        Err(why) => return failed(visit, &why),
    }
    let Some(resume_id) = params.resume_id else {
        let error = text("cv_generation.choose_resume", None)?;
        return reply(
            visit,
            json!({ "error": error }),
            StatusCode::UNPROCESSABLE_ENTITY,
            ("alert", "/cv_generations/new", error.clone()),
        );
    };
    if !owned {
        // `current_user.resumes.find`'s `RecordNotFound`, before anything is charged.
        return ai.record_not_found(&visit);
    }
    if let Some(error) = job_description_error(&params.job_description) {
        return reply(
            visit,
            json!({ "error": error }),
            StatusCode::UNPROCESSABLE_ENTITY,
            ("alert", "/cv_generations/new", error.to_string()),
        );
    }
    let charge_key = charge::uuid();
    let charged = match charge::allow(pool, payer, usage, &charge_key, ai.signup_bonus).await {
        Ok(Charge::Blocked) => {
            let error = text("ux_i18n2.cv_generations.job_credits_used", None)?;
            let mut body = Map::new();
            body.insert("error".into(), Json::String(error.clone()));
            body.insert("limit_reached".into(), json!(true));
            body.insert("remaining".into(), json!(0));
            body.extend(upsell()?);
            return reply(
                visit,
                Json::Object(body),
                StatusCode::TOO_MANY_REQUESTS,
                ("alert", "/cv_generations", error),
            );
        }
        Ok(charged) => charged,
        Err(why) => return failed(visit, &why),
    };
    // `overage_key(charge, charge_key)`: the key when a credit paid, so a final failure refunds.
    let overage_key = matches!(charged, Charge::Credit { .. }).then(|| charge_key.clone());
    // `refund_generation(charge, charge_key)`, from the action's `rescue`.
    let refund = || async {
        if overage_key.is_some()
            && let Err(why) = charge::refund(pool, user_id, usage, &charge_key).await
        {
            eprintln!("front door: {SWITCH}: refunding {charge_key}: {why}");
        }
    };
    // `generate_cv`'s options, `.compact`ed, keys as strings, in the controller's order.
    let mut options = Map::new();
    if let Some(name) = params.complete_name {
        options.insert("complete_name".into(), Json::String(name));
    }
    if let Some(email) = params.email {
        options.insert("email".into(), Json::String(email));
    }
    options.insert("temperature".into(), json!(params.temperature));
    // A temperature serde spells otherwise than the JSON gem (`0.0000001`, where serde writes
    // `1e-7`): the column written as the JSON gem writes it (`params` read it only then).
    let gem_column = !crate::effects::as_json::serde_spells_as_json_gem(params.temperature);
    options.insert("max_tokens".into(), json!(params.max_tokens));
    options.insert(
        "ats_template".into(),
        Json::String(templates.normalize(params.ats_template.as_deref())),
    );
    options.insert("force_pdf_regeneration".into(), Json::Bool(true));
    options.insert("source".into(), Json::String("job_description".into()));
    if let Some(key) = &overage_key {
        options.insert("overage_key".into(), Json::String(key.clone()));
    }
    let metadata = if gem_column {
        crate::effects::as_json::json_gem_generate(&Json::Object(options.clone()))?
    } else {
        json_column(&Json::Object(options.clone()))
    };
    let now = timestamp(SystemTime::now());
    let id: i64 = match sqlx::query_scalar(
        "INSERT INTO \"cv_generations\" (\"user_id\", \"resume_id\", \"job_description\", \
         \"ai_model\", \"status\", \"metadata\", \"created_at\", \"updated_at\") \
         VALUES ($1, $2, $3, $4, 'processing', $5::json, $6::timestamp, $6::timestamp) RETURNING \"id\"",
    )
    .bind(user_id)
    .bind(resume_id)
    .bind(&params.job_description)
    .bind(&ai.ai_model)
    .bind(&metadata)
    .bind(&now)
    .fetch_one(pool)
    .await
    {
        Ok(id) => id,
        Err(why) => {
            refund().await;
            return failed(visit, &why.to_string());
        }
    };
    options.insert("cv_generation_id".into(), json!(id));
    let job_args = vec![
        Json::String(params.job_description),
        json!(user_id),
        json!(resume_id),
        Json::Object(options),
    ];
    if let Err(why) = push(ai, job_args, trace).await {
        // `reset_to_failed`, then the exception (Rails' JSON 500).
        if let Err(failed) = reset_to_failed(pool, id).await {
            eprintln!("front door: {SWITCH}: failing generation {id}: {failed}");
        }
        refund().await;
        return failed(visit, &why);
    }
    let path = format!("/cv_generations/new?cv_generation_id={id}");
    reply(
        visit,
        json!({ "redirect_url": path, "cv_generation_id": id }),
        StatusCode::CREATED,
        (
            "notice",
            &path,
            "CV generation job has been queued successfully! The results will appear below when \
             ready."
                .into(),
        ),
    )
}

/// What a `json` column stores: `ActiveRecord::Type::Json#serialize` is
/// `ActiveSupport::JSON::Encoding.encode_without_escape`, the JSON gem's compact output with no
/// HTML or U+2028/U+2029 escapes, which serde_json prints alike (`\b \t \n \f \r`, other
/// control characters as lowercase `\u00xx`, floats as `0.7` and `1.0`).
pub(super) fn json_column(value: &Json) -> String {
    serde_json::to_string(value).expect("a serde_json::Value always serializes")
}

/// An exception the action does not rescue, for a JSON request: PublicExceptions' JSON 500.
pub(super) fn server_error(ai: &AiWrites, visit: Visit, why: &str) -> Option<Response> {
    eprintln!("front door: {SWITCH}: {why}");
    ai.json(
        visit,
        &json!({ "status": 500, "error": "Internal Server Error" }),
        StatusCode::INTERNAL_SERVER_ERROR,
    )
}

/// `CvGeneratorJob.perform_async(*args)`.
pub(super) async fn push(ai: &AiWrites, args: Vec<Json>, trace: &Trace) -> Result<(), String> {
    let options = sidekiq_options();
    let job = NativeJob {
        class: "CvGeneratorJob",
        options: &options,
        args,
    };
    ai.redis
        .push(job.queue(), &job.payload(trace.clone(), SystemTime::now()))
        .await
}

/// `reset_to_failed`: `processing -> failed`, conditional.
async fn reset_to_failed(pool: &sqlx::PgPool, id: i64) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE \"cv_generations\" SET \"status\" = 'failed', \"updated_at\" = $1::timestamp \
         WHERE \"cv_generations\".\"id\" = $2 AND \"cv_generations\".\"status\" = 'processing'",
    )
    .bind(timestamp(SystemTime::now()))
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

/// A generation of the user's, as `set_cv_generation` finds it.
pub(super) struct Generation {
    pub(super) status: String,
    pub(super) job_description: Option<String>,
    pub(super) resume_id: Option<i64>,
    /// `metadata` parsed in its stored order (`None` for SQL NULL).
    pub(super) metadata: Option<Map<String, Json>>,
}

/// `status`, `job_description`, `resume_id`, `metadata::text`.
type GenerationRow = (String, Option<String>, Option<i64>, Option<String>);

pub(super) async fn find(
    pool: &sqlx::PgPool,
    user_id: i64,
    id: i64,
) -> Result<Option<Generation>, String> {
    let row: Option<GenerationRow> = sqlx::query_as(
        "SELECT \"status\", \"job_description\", \"resume_id\", \"metadata\"::text \
         FROM \"cv_generations\" WHERE \"cv_generations\".\"user_id\" = $1 AND \"cv_generations\".\"id\" = $2 LIMIT 1",
    )
    .bind(user_id)
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    let Some((status, job_description, resume_id, metadata)) = row else {
        return Ok(None);
    };
    let metadata = read_metadata(id, metadata)?;
    Ok(Some(Generation {
        status,
        job_description,
        resume_id,
        metadata,
    }))
}

/// The `metadata` column's text, parsed in its stored order: `None` for SQL NULL or JSON `null`,
/// `Err` for anything but an object Rust prints back as Rails does.
pub(super) fn read_metadata(
    id: i64,
    text: Option<String>,
) -> Result<Option<Map<String, Json>>, String> {
    let Some(text) = text else {
        return Ok(None);
    };
    match serde_json::from_str::<Json>(&text) {
        Ok(Json::Object(map)) if printable(&Json::Object(map.clone()), 0) => Ok(Some(map)),
        Ok(Json::Null) => Ok(None),
        _ => Err(format!("generation {id}: metadata Rust does not read")),
    }
}

/// Whether Active Support would print `value` back as `json_column` does: integers within
/// `i64`, floats that are plain decimals both print alike (`0.7`, `1.0`), nesting under
/// `JSON.parse`'s 100.
fn printable(value: &Json, depth: usize) -> bool {
    if depth > 99 {
        return false;
    }
    match value {
        Json::Number(n) if n.is_f64() => n.as_f64().is_some_and(|f| {
            let text = n.to_string();
            !text.contains(['e', 'E']) && (f == 0.0 || (1e-4..1e15).contains(&f.abs()))
        }),
        Json::Number(n) => n.is_i64(),
        Json::Array(items) => items.iter().all(|item| printable(item, depth + 1)),
        Json::Object(fields) => fields.values().all(|v| printable(v, depth + 1)),
        _ => true,
    }
}

async fn retry(
    ai: &AiWrites,
    write: Write,
    payer: &Payer,
    id: i64,
    refusal: Refusal,
    trace: &Trace,
) -> Option<Response> {
    let user_id = payer.id;
    let pool = ai.db.primary();
    let Some(generation) = find(pool, user_id, id)
        .await
        .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
        .ok()?
    else {
        return missing(ai, write, user_id, &refusal).await;
    };
    // `require_saved_resume` halts before `refuse_when_ai_busy` reads the breaker.
    let busy = if generation.resume_id.is_some() {
        ai.busy("default", SystemTime::now(), SWITCH).await?
    } else {
        Busy::unread()
    };
    let Write {
        visit, base_url, ..
    } = write;
    let mut visit = match ai
        .gate(visit, &refusal, &THROTTLE, user_id, &busy, SWITCH)
        .await?
    {
        Ok(visit) => visit,
        Err(refused) => return Some(refused),
    };
    let locale = visit.locale;
    let show = format!("{base_url}/cv_generations/{id}");
    let Some(resume_id) = generation.resume_id else {
        // `require_saved_resume`.
        let error = ai
            .site
            .views
            .text(locale, "cv_generation.choose_resume")
            .ok()?;
        return match visit.format {
            Format::Json => ai.json(
                visit,
                &json!({ "success": false, "error": error }),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            _ => {
                visit.set_flash("alert", error);
                visit.redirect(&ai.site, &format!("{base_url}/cv_generations/new"))
            }
        };
    };
    let now = timestamp(SystemTime::now());
    let claimed = sqlx::query(
        "UPDATE \"cv_generations\" SET \"status\" = 'processing', \"updated_at\" = $1::timestamp \
         WHERE \"cv_generations\".\"id\" = $2 AND \"cv_generations\".\"status\" = 'failed'",
    )
    .bind(&now)
    .bind(id)
    .execute(pool)
    .await;
    let claimed = match claimed {
        Ok(done) => done.rows_affected() == 1,
        Err(why) => {
            eprintln!("front door: {SWITCH}: claiming {id}: {why}");
            return Some(html_error(ai, &visit));
        }
    };
    if !claimed {
        visit.set_flash("alert", "CV generation is not in failed status".into());
        return visit.redirect(&ai.site, &show);
    }
    // The service's block: `charge_generation("retry:<id>:<uuid>")`.
    let charge_key = format!("retry:{id}:{}", charge::uuid());
    let usage = Usage::JobBasedGeneration;
    let charged = charge::allow(pool, payer, usage, &charge_key, ai.signup_bonus).await;
    match &charged {
        Ok(Charge::Free | Charge::Credit { .. }) => {}
        Ok(Charge::Blocked) | Err(_) => {
            if let Err(why) = &charged {
                eprintln!("front door: {SWITCH}: charging {id}: {why}");
            }
            if let Err(why) = reset_to_failed(pool, id).await {
                eprintln!("front door: {SWITCH}: resetting {id}: {why}");
            }
            if charged.is_err() {
                return Some(html_error(ai, &visit));
            }
            let error = ai
                .site
                .views
                .text(locale, "ux_i18n2.cv_generations.job_credits_used")
                .ok()?;
            visit.set_flash("alert", error);
            return visit.redirect(&ai.site, &show);
        }
    }
    let credit = matches!(charged, Ok(Charge::Credit { .. }));
    // `metadata.except("overage_key").merge({ "overage_key" => overage_key }.compact)`, written
    // back (`update_columns`, no `updated_at`).
    let mut metadata = generation.metadata.unwrap_or_default();
    metadata.shift_remove("overage_key");
    if credit {
        metadata.insert("overage_key".into(), Json::String(charge_key.clone()));
    }
    let written = sqlx::query(
        "UPDATE \"cv_generations\" SET \"metadata\" = $1::json WHERE \"cv_generations\".\"id\" = $2",
    )
    .bind(json_column(&Json::Object(metadata.clone())))
    .bind(id)
    .execute(pool)
    .await;
    let mut options = Map::new();
    for key in OPTION_KEYS {
        if let Some(value) = metadata.get(key) {
            options.insert(key.into(), value.clone());
        }
    }
    options.insert("cv_generation_id".into(), json!(id));
    let args = vec![
        generation.job_description.map_or(Json::Null, Json::String),
        json!(user_id),
        json!(resume_id),
        Json::Object(options),
    ];
    let pushed = match written {
        Ok(_) => push(ai, args, trace).await,
        Err(why) => Err(why.to_string()),
    };
    if let Err(why) = pushed {
        eprintln!("front door: {SWITCH}: retrying {id}: {why}");
        if let Err(why) = reset_to_failed(pool, id).await {
            eprintln!("front door: {SWITCH}: resetting {id}: {why}");
        }
        // The action's `rescue`: `refund_generation(charge, charge_key)`.
        if credit && let Err(why) = charge::refund(pool, user_id, usage, &charge_key).await {
            eprintln!("front door: {SWITCH}: refunding {charge_key}: {why}");
        }
        return Some(html_error(ai, &visit));
    }
    visit.set_flash("notice", "CV generation job has been re-queued".into());
    visit.redirect(&ai.site, &show)
}

/// What `regenerate` does after the gate, decided from the row as `set_cv_generation` loads it.
#[derive(Debug, PartialEq, Eq)]
enum Regeneration {
    /// `redirect_to(@cv_generation)`: not completed.
    NotCompleted,
    /// No résumé: `choose_resume`.
    NoResume,
    /// `claim_regeneration!` false: another regenerate claimed it under the TTL.
    Claimed,
    /// Claimed, then `UsageGate.allow!` blocked (no free use left, no credit to pay with):
    /// released.
    Blocked,
    /// No Rails and no model Rust can ask (`ai.inline` failed to load, e.g. `AI_PROVIDER` is not
    /// bedrock): what Rails does when `CvGeneratorJob` raises before writing anything.
    Unreachable(String),
}

/// `set_cv_generation` finding none of the user's for `retry` or `regenerate`: the rate limit
/// counted the request first (it may refuse it), then `RecordNotFound`. With no Rails only.
async fn missing(ai: &AiWrites, write: Write, user_id: i64, refusal: &Refusal) -> Option<Response> {
    if !crate::units::not_found::no_original() {
        return None;
    }
    match ai
        .gate(
            write.visit,
            refusal,
            &THROTTLE,
            user_id,
            &Busy::unread(),
            SWITCH,
        )
        .await?
    {
        Ok(visit) => ai.record_not_found(&visit),
        Err(refused) => Some(refused),
    }
}

/// `claim_regeneration!`'s test on the row: completed, and `metadata&.dig("regenerating_at").to_i`
/// older than the TTL. `None` for a `regenerating_at` Rust would not read as `to_i` does.
fn claimable(status: &str, metadata: Option<&Map<String, Json>>, now: i64) -> Option<bool> {
    let claimed_at = match metadata.and_then(|m| m.get("regenerating_at")) {
        None | Some(Json::Null) => 0,
        Some(Json::Number(n)) => n.as_i64()?,
        // `String#to_i`, read so with no Rails behind the front door.
        Some(Json::String(text)) if crate::units::not_found::no_original() => {
            super::ruby_to_i(text)?
        }
        Some(_) => return None,
    };
    Some(status == "completed" && claimed_at < now - REGENERATE_CLAIM_TTL)
}

/// `Time.current.to_i`.
fn unix_now() -> i64 {
    let since = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
}

/// `regenerate` where it calls no AI: not completed, no résumé, already claimed, or no free use
/// left. A free use left runs `CvGeneratorJob` inline (the AI call in the request): Rails, decided
/// before the first write.
async fn regenerate(
    ai: &AiWrites,
    write: Write,
    payer: &Payer,
    id: i64,
    refusal: Refusal,
) -> Option<Response> {
    let user_id = payer.id;
    let pool = ai.db.primary();
    let log = |why: String| eprintln!("front door: {SWITCH}: {why}");
    let Some(generation) = find(pool, user_id, id).await.map_err(log).ok()? else {
        return missing(ai, write, user_id, &refusal).await;
    };
    let step = if generation.status != "completed" {
        Regeneration::NotCompleted
    } else if generation.resume_id.is_none() {
        Regeneration::NoResume
    } else if !claimable(&generation.status, generation.metadata.as_ref(), unix_now())? {
        Regeneration::Claimed
    } else if let (Err(why), true) = (&ai.inline, crate::units::not_found::no_original()) {
        log(format!(
            "regenerating {id}: the model is out of reach ({why})"
        ));
        Regeneration::Unreachable(why.clone())
    } else if charge::would_be_available(pool, payer, Usage::JobBasedGeneration, ai.signup_bonus)
        .await
        .map_err(log)
        .ok()?
    {
        // A free use left, or a credit to pay with: the job runs in the request (`inline`), or
        // Rails runs it.
        return inline::regenerate(ai, write, payer, id, refusal, generation).await;
    } else {
        Regeneration::Blocked
    };
    let busy = ai.busy("default", SystemTime::now(), SWITCH).await?;
    let Write {
        visit, base_url, ..
    } = write;
    let mut visit = match ai
        .gate(visit, &refusal, &THROTTLE, user_id, &busy, SWITCH)
        .await?
    {
        Ok(visit) => visit,
        Err(refused) => return Some(refused),
    };
    let locale = visit.locale;
    let show = format!("{base_url}/cv_generations/{id}");
    let alert = match step {
        Regeneration::NotCompleted => return visit.redirect(&ai.site, &show),
        Regeneration::NoResume => {
            let error = ai
                .site
                .views
                .text(locale, "cv_generation.choose_resume")
                .ok()?;
            visit.set_flash("alert", error);
            return visit.redirect(&ai.site, &format!("{base_url}/cv_generations/new"));
        }
        Regeneration::Claimed => "ux_i18n2.cv_generations.show.processing_title",
        Regeneration::Unreachable(why) => match claim(pool, id, unix_now()).await {
            Err(e) => {
                log(format!("claiming {id}: {e}"));
                return Some(html_error(ai, &visit));
            }
            Ok(false) => "ux_i18n2.cv_generations.show.processing_title",
            Ok(true) => {
                // `regenerate_pdf`: charged, the job raises, `refund_generation` gives a credit
                // back (a free use stays used), the claim is released and the error shown.
                let key = format!("regenerate:{id}:{}", charge::uuid());
                let usage = Usage::JobBasedGeneration;
                let charged = charge::allow(pool, payer, usage, &key, ai.signup_bonus).await;
                let back = match &charged {
                    Ok(Charge::Credit { .. }) => {
                        charge::refund(pool, user_id, usage, &key).await.map(|_| ())
                    }
                    _ => Ok(()),
                };
                let released = release(pool, id).await;
                match (charged, back, released) {
                    (Ok(Charge::Blocked), Ok(()), Ok(())) => {
                        "ux_i18n2.cv_generations.job_credits_used"
                    }
                    (Ok(_), Ok(()), Ok(())) => {
                        visit.set_flash("alert", format!("Failed to regenerate PDF: {why}"));
                        return visit.redirect(&ai.site, &show);
                    }
                    (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => {
                        log(format!("regenerating {id}: {e}"));
                        return Some(html_error(ai, &visit));
                    }
                }
            }
        },
        Regeneration::Blocked => match claim(pool, id, unix_now()).await {
            Err(why) => {
                log(format!("claiming {id}: {why}"));
                return Some(html_error(ai, &visit));
            }
            Ok(false) => "ux_i18n2.cv_generations.show.processing_title",
            Ok(true) => {
                // `regenerate_pdf`'s `charge_generation`: no free use and no credit to pay with,
                // as read before the gate.
                let key = format!("regenerate:{id}:{}", charge::uuid());
                let usage = Usage::JobBasedGeneration;
                let charged = charge::allow(pool, payer, usage, &key, ai.signup_bonus).await;
                // A use or a credit came since the first read (a completed generation deleted, a
                // purchase): given back, and Rails runs it, after one more count of the rate
                // limit.
                let back = match &charged {
                    Ok(Charge::Free) => inline::give_back(pool, user_id).await,
                    Ok(Charge::Credit { .. }) => {
                        charge::refund(pool, user_id, usage, &key).await.map(|_| ())
                    }
                    Ok(Charge::Blocked) | Err(_) => Ok(()),
                };
                let released = release(pool, id).await;
                match (charged, back, released) {
                    (Ok(Charge::Blocked), Ok(()), Ok(())) => {
                        "ux_i18n2.cv_generations.job_credits_used"
                    }
                    (Ok(_), Ok(()), Ok(())) => return None,
                    (Err(why), _, _) | (_, Err(why), _) | (_, _, Err(why)) => {
                        log(format!("regenerating {id}: {why}"));
                        return Some(html_error(ai, &visit));
                    }
                }
            }
        },
    };
    let error = ai.site.views.text(locale, alert).ok()?;
    visit.set_flash("alert", error);
    visit.redirect(&ai.site, &show)
}

/// `claim_regeneration!`: under the row lock (`with_lock` reloads it), the test again, then
/// `metadata.merge("regenerating_at" => now)` written back (`update_columns`, no `updated_at`).
async fn claim(pool: &sqlx::PgPool, id: i64, now: i64) -> Result<bool, String> {
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let (status, metadata) = lock(&mut tx, id).await?;
    if claimable(&status, metadata.as_ref(), now) != Some(true) {
        tx.rollback().await.map_err(|e| e.to_string())?;
        return Ok(false);
    }
    let mut metadata = metadata.unwrap_or_default();
    metadata.insert("regenerating_at".into(), json!(now));
    write_metadata(&mut tx, id, &metadata).await?;
    tx.commit().await.map_err(|e| e.to_string()).map(|()| true)
}

/// `release_regeneration!`: under the row lock, `metadata.except("regenerating_at")` written back
/// when the key is there.
async fn release(pool: &sqlx::PgPool, id: i64) -> Result<(), String> {
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let (_, metadata) = lock(&mut tx, id).await?;
    if let Some(mut metadata) = metadata
        && metadata.shift_remove("regenerating_at").is_some()
    {
        write_metadata(&mut tx, id, &metadata).await?;
    }
    tx.commit().await.map_err(|e| e.to_string())
}

/// `lock!`: the row again, `FOR UPDATE`.
async fn lock(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: i64,
) -> Result<(String, Option<Map<String, Json>>), String> {
    let (status, metadata): (String, Option<String>) = sqlx::query_as(
        "SELECT \"status\", \"metadata\"::text FROM \"cv_generations\" \
         WHERE \"cv_generations\".\"id\" = $1 LIMIT 1 FOR UPDATE",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .map_err(|e| e.to_string())?;
    Ok((status, read_metadata(id, metadata)?))
}

async fn write_metadata(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: i64,
    metadata: &Map<String, Json>,
) -> Result<(), String> {
    sqlx::query(
        "UPDATE \"cv_generations\" SET \"metadata\" = $1::json WHERE \"cv_generations\".\"id\" = $2",
    )
    .bind(json_column(&Json::Object(metadata.clone())))
    .bind(id)
    .execute(&mut **tx)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// An exception after the first write in an HTML action: Rails' 500 page.
pub(super) fn html_error(ai: &AiWrites, visit: &Visit) -> Response {
    crate::units::html::public_exception(
        StatusCode::INTERNAL_SERVER_ERROR,
        &ai.error_page,
        false,
        Some(visit.request_id()),
        visit.started(),
    )
}

async fn cancel(ai: &AiWrites, write: Write, user_id: i64, id: i64) -> Option<Response> {
    let pool = ai.db.primary();
    if find(pool, user_id, id)
        .await
        .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
        .ok()?
        .is_none()
    {
        // `set_cv_generation`'s `RecordNotFound` (no rate limit on `cancel`).
        return ai.record_not_found(&write.visit);
    }
    let Write {
        mut visit,
        base_url,
        ..
    } = write;
    let cancelled = sqlx::query(
        "UPDATE \"cv_generations\" SET \"status\" = 'cancelled', \"updated_at\" = $1::timestamp \
         WHERE \"cv_generations\".\"id\" = $2 AND \"cv_generations\".\"status\" = 'processing'",
    )
    .bind(timestamp(SystemTime::now()))
    .bind(id)
    .execute(pool)
    .await;
    let cancelled = match cancelled {
        Ok(done) => done.rows_affected() == 1,
        Err(why) => {
            eprintln!("front door: {SWITCH}: cancelling {id}: {why}");
            return Some(html_error(ai, &visit));
        }
    };
    // `cancel!`: `reload`, then `refund_overage` when this call cancelled it.
    if cancelled && let Err(why) = refund_overage(pool, user_id, id).await {
        eprintln!("front door: {SWITCH}: refunding {id}: {why}");
        return Some(html_error(ai, &visit));
    }
    if cancelled {
        visit.set_flash("notice", "CV generation has been cancelled".into());
    } else {
        visit.set_flash("alert", "CV generation cannot be cancelled".into());
    }
    visit.redirect(&ai.site, &format!("{base_url}/cv_generations/{id}"))
}

/// `CvGeneration#refund_overage` (`CvGeneratorJob.refund_overage(user_id, metadata)`) on the row
/// as it reads now: `metadata["overage_key"].presence`, then `UsageGate.refund!` of the
/// job-based generation charged under it. Nothing when no credit paid for the run.
pub(super) async fn refund_overage(
    pool: &sqlx::PgPool,
    user_id: i64,
    id: i64,
) -> Result<(), String> {
    let metadata: Option<Option<String>> = sqlx::query_scalar(
        "SELECT \"metadata\"::text FROM \"cv_generations\" WHERE \"cv_generations\".\"id\" = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    let metadata = metadata
        .flatten()
        .and_then(|text| serde_json::from_str::<Json>(&text).ok());
    let key = match metadata.as_ref().and_then(|m| m.get("overage_key")) {
        Some(key) if !is_blank_json(key) => match key {
            Json::String(key) => key.clone(),
            Json::Number(n) => n.to_string(),
            other => {
                return Err(format!(
                    "generation {id}: an overage_key Rust does not read: {other}"
                ));
            }
        },
        _ => return Ok(()),
    };
    charge::refund(pool, user_id, Usage::JobBasedGeneration, &key)
        .await
        .map(|_| ())
}

/// `value.presence` is nil: null, false, or blank text.
pub(super) fn is_blank_json(value: &Json) -> bool {
    match value {
        Json::Null | Json::Bool(false) => true,
        Json::String(text) => writes::blank(Some(text)),
        Json::Array(items) => items.is_empty(),
        Json::Object(fields) => fields.is_empty(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_the_three_writes() {
        assert_eq!(route("/cv_generations"), Some(Action::Create));
        assert_eq!(route("/cv_generations/12/retry"), Some(Action::Retry(12)));
        assert_eq!(route("/cv_generations/12/cancel"), Some(Action::Cancel(12)));
        assert_eq!(
            route("/cv_generations/12/regenerate"),
            Some(Action::Regenerate(12))
        );
        assert_eq!(route("/cv_generations/12/resume_draft"), None);
        assert_eq!(route("/cv_generations/012/cancel"), None);
    }

    #[test]
    fn claims_as_claim_regeneration() {
        let now = 1_800_000_000;
        let meta = |v: Json| json!({ "regenerating_at": v }).as_object().cloned();
        assert_eq!(claimable("completed", None, now), Some(true));
        assert_eq!(claimable("failed", None, now), Some(false));
        assert_eq!(
            claimable("completed", meta(Json::Null).as_ref(), now),
            Some(true)
        );
        assert_eq!(
            claimable("completed", meta(json!(now - 601)).as_ref(), now),
            Some(true)
        );
        assert_eq!(
            claimable("completed", meta(json!(now - 600)).as_ref(), now),
            Some(false)
        );
        assert_eq!(claimable("completed", meta(json!("1")).as_ref(), now), None);
        assert_eq!(claimable("completed", meta(json!(1.5)).as_ref(), now), None);
    }

    #[test]
    fn reads_the_catalog() {
        let templates = Templates::load().expect("the catalog");
        assert_eq!(templates.normalize(None), "original_classic");
        assert_eq!(templates.normalize(Some("nope")), "original_classic");
        let other = templates.0[1].clone();
        assert_eq!(templates.normalize(Some(&other)), other);
    }

    #[test]
    fn checks_job_descriptions_as_the_model() {
        assert_eq!(
            job_description_error(" \u{a0}"),
            Some("Job description can't be blank")
        );
        assert_eq!(
            job_description_error("short"),
            Some("Job description is too short (minimum is 10 characters)")
        );
        assert_eq!(job_description_error("مهندس برمجيات أول"), None);
        assert_eq!(
            job_description_error(&"x".repeat(5001)),
            Some("Job description is too long (maximum is 5000 characters)")
        );
    }

    #[test]
    fn plain_decimals_only() {
        assert_eq!(plain_decimal("0.7"), Some(0.7));
        assert_eq!(plain_decimal("1"), Some(1.0));
        assert_eq!(plain_decimal("0.00001"), None);
        assert_eq!(plain_decimal("1e-5"), None);
        assert_eq!(plain_decimal(".5"), None);
        assert!(printable(
            &json!({"temperature": 0.7, "max_tokens": 10000}),
            0
        ));
        assert!(!printable(&json!({"t": 1e-5}), 0));
        assert!(!printable(&json!({"t": 1e20}), 0));
    }
}
