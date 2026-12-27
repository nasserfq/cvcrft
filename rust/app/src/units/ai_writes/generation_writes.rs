//! CvGenerationsController's other writes on one generation (packs/ai_tools), for a user
//! `AiWrites` serves, each behind its own kill switch:
//!
//! - `RUST_ANYTHING_UNIT_CV_GENERATION_DRAFTS`:
//!   - `save_draft` (`POST /cv_generations/:id/save_draft`): `set_cv_generation`, the form's six
//!     fields and `saved_at` (`Time.current.iso8601`) as `draft_data`, then `CvGeneration#save_draft`
//!     under the row lock: a `processing` or `completed` row raises `RecordInvalid` (`Status is
//!     invalid`), otherwise `update!` (the model's validations, their full messages) of
//!     `is_draft`, `status`, `draft_data` and `updated_at`; the redirect to the list or the JSON,
//!     and the rescue's alert or 422.
//!   - `resume_draft` (`POST /cv_generations/:id/resume_draft`): `set_cv_generation`,
//!     `require_saved_resume`, `refuse_when_ai_busy` (no rate limit), the job description checked
//!     with the model's rule when the row `can_be_resumed?`, then
//!     `CvGenerationService#resume_draft`: the conditional `draft -> processing`, `update_columns`
//!     of the job description and `draft_options` as `metadata`, `UsageGate.allow!` under
//!     `draft:<id>:<uuid>` (a free use, or a credit whose key is merged into `metadata`; blocked:
//!     `reset_to_draft` and the `job_credits_used` refusal, with `credits_upsell` for JSON),
//!     `CvGeneratorJob` pushed with the metadata and `force_pdf_regeneration`,
//!     `cv_generation_id`; a failed push resets the row to its draft, refunds the credit and
//!     raises (Rails' 500). The four answers of the action, HTML and JSON.
//! - `RUST_ANYTHING_UNIT_CV_GENERATION_DESTROY`: `destroy` (`DELETE /cv_generations/:id`, or a
//!   form's `POST` with `_method=delete`): `cancel!` when the row is `processing` (the conditional
//!   flip, then `refund_overage` by `metadata["overage_key"]` when it flipped), the row
//!   deleted (the model has no dependents and no callbacks), the redirect to the résumés with
//!   `ux_i18n2.cv_generations.deleted`, or 204 for JSON.
//!
//! Rails keeps, decided before the first write: another user's generation or none (its 404,
//! which Rust answers with no Rails behind the front door), parameters that are not plain text, `draft_data` or `metadata` Rust would not read or print
//! back as Ruby does, and what `AiWrites` and
//! `units::writes` leave to it. A free use is never given back (docs/state-machines.md).
//!
//! Wired as a layer in front of the router (`wire`): it takes only these methods and paths, and
//! hands everything else, and what it declines, to the routes behind it.

use std::sync::Arc;
use std::time::SystemTime;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value as Json, json};

use super::charge::{self, Charge, Payer};
use super::generations::refund_overage;
use super::generations::{
    Generation, find, html_error, is_blank_json, job_description_error, json_column, plain_decimal,
    push, read_metadata, server_error,
};
use super::{AiWrites, Refusal, Usage, ruby_to_i};
use crate::effects::pg::timestamp;
use crate::original::Original;
use crate::units::html::{Format, Visit};
use crate::units::json_api;
use crate::units::writes::{self, Csrf, Stamp, Write};

/// Kill switch: `RUST_ANYTHING_UNIT_CV_GENERATION_DRAFTS=original` leaves `save_draft` and
/// `resume_draft` to Rails.
pub const DRAFTS_SWITCH: &str = "RUST_ANYTHING_UNIT_CV_GENERATION_DRAFTS";
/// Kill switch: `RUST_ANYTHING_UNIT_CV_GENERATION_DESTROY=original` leaves `destroy` to Rails.
pub const DESTROY_SWITCH: &str = "RUST_ANYTHING_UNIT_CV_GENERATION_DESTROY";

/// The texts the actions print, checked at start for both locales.
pub(super) const TEXTS: [&str; 10] = [
    "ux_i18n2.cv_generations.deleted",
    "ux_i18n2.cv_generations.draft_saved_flash",
    "ux_i18n2.cv_generations.draft_saved",
    "ux_i18n2.cv_generations.draft_save_failed_flash",
    "ux_i18n2.cv_generations.draft_save_failed",
    "ux_i18n2.cv_generations.draft_resumed_flash",
    "ux_i18n2.cv_generations.draft_resumed",
    "ux_i18n2.cv_generations.draft_not_resumable_flash",
    "ux_i18n2.cv_generations.draft_not_resumable",
    "ux_i18n2.cv_generations.show.processing_title",
];

/// The three actions, from the path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    SaveDraft(i64),
    ResumeDraft(i64),
    Destroy(i64),
}

fn route(method: &Method, path: &str) -> Option<Action> {
    let rest = path.strip_prefix("/cv_generations/")?;
    match rest.split_once('/') {
        None if method == Method::DELETE || method == Method::POST => {
            Some(Action::Destroy(json_api::plain_id(rest)?))
        }
        Some((id, "save_draft")) if method == Method::POST => {
            Some(Action::SaveDraft(json_api::plain_id(id)?))
        }
        Some((id, "resume_draft")) if method == Method::POST => {
            Some(Action::ResumeDraft(json_api::plain_id(id)?))
        }
        _ => None,
    }
}

/// What the layer holds: the AI writes' state and which actions are on.
pub struct GenerationWrites {
    ai: Arc<AiWrites>,
    drafts: bool,
    destroy: bool,
}

/// The layer, when either switch is on and the AI writes loaded.
pub fn wire(
    router: Router<Original>,
    ai: Option<Arc<AiWrites>>,
    drafts: bool,
    destroy: bool,
) -> Router<Original> {
    if !drafts && !destroy {
        return router;
    }
    let Some(ai) = ai else {
        // `AiWrites::load` said why it is off (for its own switches); say it for these too.
        for (switch, on) in [(DRAFTS_SWITCH, drafts), (DESTROY_SWITCH, destroy)] {
            if on {
                eprintln!("front door: {switch} off: the AI writes did not load");
            }
        }
        return router;
    };
    for locale in ["ar", "en"] {
        for key in TEXTS {
            if let Err(why) = ai
                .site
                .views
                .text_with(locale, key, &[("error", "x".into())])
            {
                for (switch, on) in [(DRAFTS_SWITCH, drafts), (DESTROY_SWITCH, destroy)] {
                    if on {
                        eprintln!("front door: {switch} off: {why}");
                    }
                }
                return router;
            }
        }
    }
    let state = Arc::new(GenerationWrites {
        ai,
        drafts,
        destroy,
    });
    router.layer(axum::middleware::from_fn_with_state(state, answer))
}

async fn answer(State(unit): State<Arc<GenerationWrites>>, req: Request, next: Next) -> Response {
    let action = match route(req.method(), req.uri().path()) {
        Some(action @ (Action::SaveDraft(_) | Action::ResumeDraft(_))) if unit.drafts => action,
        Some(action @ Action::Destroy(_)) if unit.destroy => action,
        _ => return next.run(req).await,
    };
    let headers = req.headers().clone();
    let (write, sent) = match writes::read(req, unit.ai.site.keys(), Csrf::Always).await {
        Ok(read) => read,
        Err(why) => return (StatusCode::PAYLOAD_TOO_LARGE, why).into_response(),
    };
    if let Some(mut write) = write {
        let switch = match action {
            Action::Destroy(_) => DESTROY_SWITCH,
            _ => DRAFTS_SWITCH,
        };
        let method_fits = match action {
            Action::Destroy(_) => write.method == Method::DELETE,
            _ => write.method == Method::POST,
        };
        if method_fits && let Some(user) = unit.ai.user(&mut write, switch).await {
            let ai = &unit.ai;
            let answer = match action {
                Action::SaveDraft(id) => save_draft(ai, write, user.id, id).await,
                Action::ResumeDraft(id) => resume_draft(ai, write, &headers, &user.payer, id).await,
                Action::Destroy(id) => destroy(ai, write, user.id, id).await,
            };
            if let Some(response) = answer {
                return response;
            }
        }
    }
    next.run(sent.into_request()).await
}

fn log(switch: &str, why: impl std::fmt::Display) {
    eprintln!("front door: {switch}: {why}");
}

/// `t(key)` in the visit's language.
fn text(ai: &AiWrites, visit: &Visit, key: &str) -> Option<String> {
    ai.site.views.text(visit.locale, key).ok()
}

/// `redirect_to path, kind => t(key)` (no flash for `None`).
fn redirect(
    ai: &AiWrites,
    mut visit: Visit,
    location: &str,
    flash: Option<(&'static str, String)>,
) -> Option<Response> {
    if let Some((kind, text)) = flash {
        visit.set_flash(kind, text);
    }
    visit.redirect(&ai.site, location)
}

/// An exception the action does not rescue: the 500 page, or PublicExceptions' JSON.
fn raised(ai: &AiWrites, visit: Visit, switch: &str, why: &str) -> Option<Response> {
    match visit.format {
        // `server_error` logs it.
        Format::Json => server_error(ai, visit, why),
        _ => {
            log(switch, why);
            Some(html_error(ai, &visit))
        }
    }
}

// destroy

async fn destroy(ai: &AiWrites, write: Write, user_id: i64, id: i64) -> Option<Response> {
    let pool = ai.db.primary();
    let Some(generation) = find(pool, user_id, id)
        .await
        .map_err(|why| log(DESTROY_SWITCH, why))
        .ok()?
    else {
        // `set_cv_generation`'s `RecordNotFound`: Rust answers it with no Rails.
        return ai.record_not_found(&write.visit);
    };
    let Write {
        visit, base_url, ..
    } = write;
    let deleted = async {
        if generation.status == "processing" {
            // `cancel!`: the conditional flip, then `reload` and `refund_overage` when it flipped.
            let cancelled = sqlx::query(
                "UPDATE \"cv_generations\" SET \"status\" = 'cancelled', \"updated_at\" = $1::timestamp \
                 WHERE \"cv_generations\".\"id\" = $2 AND \"cv_generations\".\"status\" = 'processing'",
            )
            .bind(timestamp(SystemTime::now()))
            .bind(id)
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
            if cancelled.rows_affected() == 1 {
                refund_overage(pool, user_id, id).await?;
            }
        }
        // `destroy`: its own transaction, no dependents, no callbacks.
        let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
        sqlx::query("DELETE FROM \"cv_generations\" WHERE \"cv_generations\".\"id\" = $1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
        tx.commit().await.map_err(|e| e.to_string())
    }
    .await;
    if let Err(why) = deleted {
        return raised(
            ai,
            visit,
            DESTROY_SWITCH,
            &format!("destroying {id}: {why}"),
        );
    }
    match visit.format {
        Format::Json => visit.no_content(&ai.site),
        Format::Html | Format::Any => {
            let notice = text(ai, &visit, "ux_i18n2.cv_generations.deleted")?;
            redirect(
                ai,
                visit,
                &format!("{base_url}/resumes"),
                Some(("notice", notice)),
            )
        }
    }
}

// save_draft

/// The row as `with_lock` reloads it, for `save_draft`'s checks and `update!`'s validations.
struct Locked {
    status: Option<String>,
    job_description: Option<String>,
    ai_model: Option<String>,
    tokens_used: Option<i64>,
    user_exists: bool,
}

/// A form field `params[name]` as `draft_data` stores it: absent or a key with no value is nil,
/// text and JSON integers and booleans are kept; `None` for anything Rust does not store as Rails
/// would (lists, hashes).
fn field(params: &Map<String, Json>, name: &str) -> Option<Json> {
    match params.get(name) {
        None | Some(Json::Null) => Some(Json::Null),
        Some(Json::String(text)) => Some(Json::String(text.clone())),
        Some(Json::Number(n)) if n.is_i64() => Some(Json::Number(n.clone())),
        Some(Json::Bool(b)) => Some(Json::Bool(*b)),
        Some(_) => None,
    }
}

/// The model's validations as `update!` runs them on a draft (`status` is `draft` then), their
/// full messages in order: `job_description` presence and length, `ai_model` presence,
/// `tokens_used`. `belongs_to :user` holds (the session's user).
fn draft_errors(row: &Locked) -> Vec<&'static str> {
    let mut errors = Vec::new();
    let text = row.job_description.as_deref();
    if writes::blank(text) {
        errors.push("Job description can't be blank");
    }
    match text.unwrap_or_default().chars().count() {
        0..=9 => errors.push("Job description is too short (minimum is 10 characters)"),
        5001.. => errors.push("Job description is too long (maximum is 5000 characters)"),
        _ => {}
    }
    if writes::blank(row.ai_model.as_deref()) {
        errors.push("Ai model can't be blank");
    }
    if row.tokens_used.is_some_and(|t| t < 0) {
        errors.push("Tokens used must be greater than or equal to 0");
    }
    if !row.user_exists {
        errors.push("User must exist");
    }
    errors
}

async fn save_draft(ai: &AiWrites, write: Write, user_id: i64, id: i64) -> Option<Response> {
    let pool = ai.db.primary();
    let owned: Option<i64> = sqlx::query_scalar(
        "SELECT \"cv_generations\".\"id\" FROM \"cv_generations\" WHERE \"cv_generations\".\"user_id\" = $1 \
         AND \"cv_generations\".\"id\" = $2 LIMIT 1",
    )
    .bind(user_id)
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(|why| log(DRAFTS_SWITCH, why))
    .ok()?;
    owned?;
    let params = &write.params;
    let mut draft = Map::new();
    for name in [
        "job_description",
        "resume_id",
        "complete_name",
        "email",
        "temperature",
        "max_tokens",
    ] {
        draft.insert(name.into(), field(params, name)?);
    }
    draft.insert("saved_at".into(), Json::String(Stamp::now().iso8601(0)));
    let draft = Json::Object(draft);
    let Write {
        visit, base_url, ..
    } = write;
    let list = format!("{base_url}/cv_generations");
    let saved = async {
        let mut tx = pool.begin().await?;
        let row: (Option<String>, Option<String>, Option<String>, Option<i64>, bool) =
            sqlx::query_as(
                "SELECT g.\"status\", g.\"job_description\", g.\"ai_model\", \
                 g.\"tokens_used\"::bigint, EXISTS (SELECT 1 FROM \"users\" WHERE \"users\".\"id\" = g.\"user_id\") \
                 FROM \"cv_generations\" g WHERE g.\"id\" = $1 LIMIT 1 FOR UPDATE",
            )
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
        let locked = Locked {
            status: row.0,
            job_description: row.1,
            ai_model: row.2,
            tokens_used: row.3,
            user_exists: row.4,
        };
        let running = matches!(locked.status.as_deref(), Some("processing" | "completed"));
        let errors = if running {
            vec!["Status is invalid"]
        } else {
            draft_errors(&locked)
        };
        if !errors.is_empty() {
            tx.rollback().await?;
            return Ok(Err(format!("Validation failed: {}", errors.join(", "))));
        }
        sqlx::query(
            "UPDATE \"cv_generations\" SET \"is_draft\" = TRUE, \"status\" = 'draft', \
             \"draft_data\" = $1::json, \"updated_at\" = $2::timestamp \
             WHERE \"cv_generations\".\"id\" = $3",
        )
        .bind(json_column(&draft))
        .bind(timestamp(SystemTime::now()))
        .bind(id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok::<_, sqlx::Error>(Ok(()))
    }
    .await;
    // The action rescues everything: a database error is a failed save too.
    let failed = match saved {
        Ok(Ok(())) => None,
        Ok(Err(message)) => Some(message),
        // `rescue => e`: the failed save's answers, with the error's message.
        Err(why) => {
            log(DRAFTS_SWITCH, format!("saving draft {id}: {why}"));
            Some(format!("PG::Error: {why}"))
        }
    };
    match (failed, visit.format) {
        (None, Format::Json) => {
            let message = text(ai, &visit, "ux_i18n2.cv_generations.draft_saved")?;
            ai.json(
                visit,
                &json!({
                    "success": true,
                    "message": message,
                    "cv_generation_id": id,
                    "draft_data": draft,
                }),
                StatusCode::OK,
            )
        }
        (None, _) => {
            let notice = text(ai, &visit, "ux_i18n2.cv_generations.draft_saved_flash")?;
            redirect(ai, visit, &list, Some(("notice", notice)))
        }
        (Some(message), Format::Json) => {
            let error = ai
                .site
                .views
                .text_with(
                    visit.locale,
                    "ux_i18n2.cv_generations.draft_save_failed",
                    &[("error", message)],
                )
                .ok()?;
            ai.json(
                visit,
                &json!({ "success": false, "error": error }),
                StatusCode::UNPROCESSABLE_ENTITY,
            )
        }
        (Some(_), _) => {
            let alert = text(
                ai,
                &visit,
                "ux_i18n2.cv_generations.draft_save_failed_flash",
            )?;
            redirect(ai, visit, &list, Some(("alert", alert)))
        }
    }
}

// resume_draft

/// The generation as `set_cv_generation` loads it, with what `resume_draft` reads.
struct Draft {
    id: i64,
    generation: Generation,
    is_draft: bool,
    /// `resume_data`: `draft_data || {}`.
    data: Map<String, Json>,
}

async fn find_draft(pool: &sqlx::PgPool, user_id: i64, id: i64) -> Result<Option<Draft>, String> {
    let Some(generation) = find(pool, user_id, id).await? else {
        return Ok(None);
    };
    let (is_draft, data): (bool, Option<String>) = sqlx::query_as(
        "SELECT \"is_draft\", \"draft_data\"::text FROM \"cv_generations\" \
         WHERE \"cv_generations\".\"id\" = $1 LIMIT 1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .map_err(|e| e.to_string())?;
    let data = read_metadata(id, data)?.unwrap_or_default();
    Ok(Some(Draft {
        id,
        generation,
        is_draft,
        data,
    }))
}

/// `draft_options(draft)`, decided before the first write: `None` when Ruby's `to_f`/`to_i` would
/// read a value Rust does not (anything but plain decimals and integers).
fn draft_options(draft: &Map<String, Json>) -> Option<Map<String, Json>> {
    let present = |name: &str| draft.get(name).filter(|v| !is_blank_json(v));
    // `(draft["temperature"].presence || 0.7).to_f.clamp(0.0, 1.0)`.
    let temperature = match present("temperature") {
        None => 0.7,
        Some(Json::String(text)) => plain_decimal(text)?.clamp(0.0, 1.0),
        Some(Json::Number(n)) if n.is_i64() => (n.as_i64()? as f64).clamp(0.0, 1.0),
        Some(_) => return None,
    };
    // `(draft["max_tokens"].presence || 10000).to_i.clamp(1000, 10000)`.
    let max_tokens = match present("max_tokens") {
        None => 10000,
        Some(Json::String(text)) => ruby_to_i(text)?.clamp(1000, 10000),
        Some(Json::Number(n)) if n.is_i64() => n.as_i64()?.clamp(1000, 10000),
        Some(_) => return None,
    };
    let mut options = Map::new();
    for name in ["complete_name", "email"] {
        match draft.get(name) {
            None | Some(Json::Null) => {}
            Some(value @ (Json::String(_) | Json::Number(_) | Json::Bool(_))) => {
                if matches!(value, Json::Number(n) if !n.is_i64()) {
                    return None;
                }
                options.insert(name.into(), value.clone());
            }
            Some(_) => return None,
        }
    }
    options.insert("temperature".into(), json!(temperature));
    options.insert("max_tokens".into(), json!(max_tokens));
    options.insert("source".into(), json!("job_description"));
    Some(options)
}

/// What `draft["job_description"].presence` gives: `Ok(None)` for none, `Err` for a value that
/// is not text (Ruby would cast it its own way).
fn draft_job_description(draft: &Map<String, Json>) -> Result<Option<String>, ()> {
    match draft.get("job_description") {
        None | Some(Json::Null) => Ok(None),
        Some(Json::String(text)) if writes::blank(Some(text)) => Ok(None),
        Some(Json::String(text)) => Ok(Some(text.clone())),
        Some(Json::Bool(false)) => Ok(None),
        Some(_) => Err(()),
    }
}

/// How `resume_draft` ends.
enum Resumed {
    /// `charge == :blocked`.
    Blocked,
    /// `result[:already_running]`.
    AlreadyRunning,
    /// `result[:error]`: not a draft.
    NotDraft,
    /// Queued.
    Queued,
}

async fn resume_draft(
    ai: &AiWrites,
    write: Write,
    headers: &HeaderMap,
    payer: &Payer,
    id: i64,
) -> Option<Response> {
    let user_id = payer.id;
    let pool = ai.db.primary();
    let found = find_draft(pool, user_id, id)
        .await
        .map_err(|why| log(DRAFTS_SWITCH, why))
        .ok()??;
    let refusal = Refusal::read(&write.visit, headers, &write.base_url)?;
    let trace = ai.trace(headers)?;
    let options = draft_options(&found.data)?;
    let draft_text = draft_job_description(&found.data).ok()?;
    let generation = &found.generation;
    let resumable =
        (found.is_draft || generation.status == "draft") && generation.status != "processing";
    let job_description = draft_text
        .clone()
        .or_else(|| generation.job_description.clone());
    // The job's arguments must print as Ruby's (`metadata.merge(...)` of the stored options).
    let Write {
        mut visit,
        base_url,
        ..
    } = write;
    let show = format!("{base_url}/cv_generations/{id}");
    let Some(resume_id) = generation.resume_id else {
        // `require_saved_resume`, before `refuse_when_ai_busy` reads the breaker.
        let error = text(ai, &visit, "cv_generation.choose_resume")?;
        return match visit.format {
            Format::Json => ai.json(
                visit,
                &json!({ "success": false, "error": error }),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            _ => redirect(
                ai,
                visit,
                &format!("{base_url}/cv_generations/new"),
                Some(("alert", error)),
            ),
        };
    };
    // `refuse_when_ai_busy` (no rate limit on this action).
    let busy = ai.busy("default", SystemTime::now(), DRAFTS_SWITCH).await?;
    if let Some(expired) = &busy.expired
        && let Err(why) = crate::effects::solid_cache::delete(ai.db.cache(), expired).await
    {
        log(
            DRAFTS_SWITCH,
            format!("AiCircuit: deleting the expired entry: {why}"),
        );
    }
    if busy.busy {
        return ai.refuse(visit, &refusal, "ux_i18n.ai_busy", true);
    }
    if resumable
        && let Some(error) = job_description_error(job_description.as_deref().unwrap_or(""))
    {
        return match visit.format {
            Format::Json => ai.json(
                visit,
                &json!({ "success": false, "error": error }),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            _ => redirect(ai, visit, &show, Some(("alert", error.to_string()))),
        };
    }
    let resumed = match service_resume_draft(
        ai,
        &found,
        payer,
        resume_id,
        job_description,
        options,
        &trace,
    )
    .await
    {
        Ok(resumed) => resumed,
        Err(why) => return raised(ai, visit, DRAFTS_SWITCH, &why),
    };
    match (resumed, visit.format) {
        (Resumed::Blocked, Format::Json) => {
            let error = text(ai, &visit, "ux_i18n2.cv_generations.job_credits_used")?;
            let mut body = Map::new();
            body.insert("success".into(), json!(false));
            body.insert("error".into(), Json::String(error));
            body.insert("limit_reached".into(), json!(true));
            body.extend(payer.upsell(|| text(ai, &visit, "ux_credits.get_credits"))?);
            ai.json(visit, &Json::Object(body), StatusCode::TOO_MANY_REQUESTS)
        }
        (Resumed::Blocked, _) => {
            let alert = text(ai, &visit, "ux_i18n2.cv_generations.job_credits_used")?;
            redirect(
                ai,
                visit,
                &format!("{base_url}/cv_generations"),
                Some(("alert", alert)),
            )
        }
        (Resumed::AlreadyRunning, Format::Json) => {
            let error = text(ai, &visit, "ux_i18n2.cv_generations.show.processing_title")?;
            ai.json(
                visit,
                &json!({
                    "success": false,
                    "already_running": true,
                    "error": error,
                    "cv_generation_id": id,
                    "redirect_url": format!("/cv_generations/{id}"),
                }),
                StatusCode::CONFLICT,
            )
        }
        (Resumed::AlreadyRunning, _) => redirect(ai, visit, &show, None),
        (Resumed::NotDraft, Format::Json) => {
            let error = text(ai, &visit, "ux_i18n2.cv_generations.draft_not_resumable")?;
            ai.json(
                visit,
                &json!({ "success": false, "error": error }),
                StatusCode::UNPROCESSABLE_ENTITY,
            )
        }
        (Resumed::NotDraft, _) => {
            let alert = text(
                ai,
                &visit,
                "ux_i18n2.cv_generations.draft_not_resumable_flash",
            )?;
            redirect(
                ai,
                visit,
                &format!("{base_url}/cv_generations"),
                Some(("alert", alert)),
            )
        }
        (Resumed::Queued, Format::Json) => {
            let message = text(ai, &visit, "ux_i18n2.cv_generations.draft_resumed")?;
            ai.json(
                visit,
                &json!({
                    "success": true,
                    "message": message,
                    "cv_generation_id": id,
                    "redirect_url": format!("/cv_generations/{id}"),
                }),
                StatusCode::OK,
            )
        }
        (Resumed::Queued, _) => {
            let notice = text(ai, &visit, "ux_i18n2.cv_generations.draft_resumed_flash")?;
            visit.set_flash("notice", notice);
            visit.redirect(&ai.site, &show)
        }
    }
}

/// `CvGenerationService#resume_draft` with the controller's block. `Err` is an exception after
/// the claim (the row is back to its draft): Rails' 500.
async fn service_resume_draft(
    ai: &AiWrites,
    found: &Draft,
    payer: &Payer,
    resume_id: i64,
    job_description: Option<String>,
    options: Map<String, Json>,
    trace: &super::Trace,
) -> Result<Resumed, String> {
    let pool = ai.db.primary();
    let user_id = payer.id;
    let id = found.id;
    let claimed = sqlx::query(
        "UPDATE \"cv_generations\" SET \"status\" = 'processing', \"is_draft\" = FALSE, \
         \"updated_at\" = $1::timestamp WHERE \"cv_generations\".\"id\" = $2 \
         AND \"cv_generations\".\"status\" != 'processing' \
         AND (\"cv_generations\".\"is_draft\" = TRUE OR \"cv_generations\".\"status\" = 'draft')",
    )
    .bind(timestamp(SystemTime::now()))
    .bind(id)
    .execute(pool)
    .await
    .map_err(|e| format!("claiming {id}: {e}"))?;
    if claimed.rows_affected() != 1 {
        // `generation.reload.processing?`.
        let status: Option<Option<String>> = sqlx::query_scalar(
            "SELECT \"status\" FROM \"cv_generations\" WHERE \"cv_generations\".\"id\" = $1 LIMIT 1",
        )
        .bind(id)
        .fetch_optional(pool)
        .await
        .map_err(|e| format!("reloading {id}: {e}"))?;
        return match status {
            Some(Some(status)) if status == "processing" => Ok(Resumed::AlreadyRunning),
            Some(_) => Ok(Resumed::NotDraft),
            // Deleted meanwhile: `reload` raises RecordNotFound.
            None => Err(format!("generation {id} is gone")),
        };
    }
    let original = &found.generation;
    let reset = || reset_to_draft(pool, id, original);
    let written = sqlx::query(
        "UPDATE \"cv_generations\" SET \"job_description\" = $1, \"metadata\" = $2::json \
         WHERE \"cv_generations\".\"id\" = $3",
    )
    .bind(&job_description)
    .bind(json_column(&Json::Object(options.clone())))
    .bind(id)
    .execute(pool)
    .await;
    if let Err(why) = written {
        reset().await;
        return Err(format!("resuming {id}: {why}"));
    }
    // The controller's block: `charge_generation("draft:<id>:<uuid>")`, and a credit's key merged
    // into `metadata` (`update_columns`) so a final failure refunds it.
    let usage = Usage::JobBasedGeneration;
    let charge_key = format!("draft:{id}:{}", charge::uuid());
    let mut metadata = options;
    let credit = match charge::allow(pool, payer, usage, &charge_key, ai.signup_bonus).await {
        Ok(Charge::Free) => false,
        Ok(Charge::Credit { .. }) => true,
        Ok(Charge::Blocked) => {
            reset().await;
            return Ok(Resumed::Blocked);
        }
        Err(why) => {
            reset().await;
            return Err(format!("charging {id}: {why}"));
        }
    };
    // The action's `rescue`: `refund_generation(charge, charge_key)` after `reset_to_draft`.
    let refund = || async {
        if credit && let Err(why) = charge::refund(pool, user_id, usage, &charge_key).await {
            log(DRAFTS_SWITCH, format!("refunding {charge_key}: {why}"));
        }
    };
    if credit {
        metadata.insert("overage_key".into(), Json::String(charge_key.clone()));
        let written = sqlx::query(
            "UPDATE \"cv_generations\" SET \"metadata\" = $1::json WHERE \"cv_generations\".\"id\" = $2",
        )
        .bind(json_column(&Json::Object(metadata.clone())))
        .bind(id)
        .execute(pool)
        .await;
        if let Err(why) = written {
            reset().await;
            refund().await;
            return Err(format!("resuming {id}: {why}"));
        }
    }
    metadata.insert("force_pdf_regeneration".into(), Json::Bool(true));
    metadata.insert("cv_generation_id".into(), json!(id));
    let args = vec![
        job_description.map_or(Json::Null, Json::String),
        json!(user_id),
        json!(resume_id),
        Json::Object(metadata),
    ];
    if let Err(why) = push(ai, args, trace).await {
        reset().await;
        refund().await;
        return Err(format!("pushing {id}: {why}"));
    }
    Ok(Resumed::Queued)
}

/// `reset_to_draft`: the job description and metadata as loaded, back to a draft, only while the
/// row is still `processing`.
async fn reset_to_draft(pool: &sqlx::PgPool, id: i64, original: &Generation) {
    let metadata = original
        .metadata
        .as_ref()
        .map(|m| json_column(&Json::Object(m.clone())));
    let reset = sqlx::query(
        "UPDATE \"cv_generations\" SET \"job_description\" = $1, \"metadata\" = $2::json, \
         \"status\" = 'draft', \"is_draft\" = TRUE, \"updated_at\" = $3::timestamp \
         WHERE \"cv_generations\".\"id\" = $4 AND \"cv_generations\".\"status\" = 'processing'",
    )
    .bind(&original.job_description)
    .bind(metadata)
    .bind(timestamp(SystemTime::now()))
    .bind(id)
    .execute(pool)
    .await;
    if let Err(why) = reset {
        log(DRAFTS_SWITCH, format!("resetting {id} to its draft: {why}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_the_three_actions() {
        assert_eq!(
            route(&Method::POST, "/cv_generations/7/save_draft"),
            Some(Action::SaveDraft(7))
        );
        assert_eq!(
            route(&Method::POST, "/cv_generations/7/resume_draft"),
            Some(Action::ResumeDraft(7))
        );
        assert_eq!(
            route(&Method::DELETE, "/cv_generations/7"),
            Some(Action::Destroy(7))
        );
        assert_eq!(
            route(&Method::POST, "/cv_generations/7"),
            Some(Action::Destroy(7))
        );
        assert_eq!(route(&Method::GET, "/cv_generations/7"), None);
        assert_eq!(route(&Method::GET, "/cv_generations/7/save_draft"), None);
        assert_eq!(route(&Method::POST, "/cv_generations/7/retry"), None);
        assert_eq!(route(&Method::DELETE, "/cv_generations/7.json"), None);
        assert_eq!(route(&Method::POST, "/cv_generations/new"), None);
    }

    #[test]
    fn draft_options_as_the_service() {
        let draft = |v: Json| v.as_object().cloned().expect("an object");
        assert_eq!(
            Json::Object(draft_options(&draft(json!({}))).expect("read")),
            json!({"temperature": 0.7, "max_tokens": 10000, "source": "job_description"})
        );
        assert_eq!(
            Json::Object(
                draft_options(&draft(json!({
                    "complete_name": "", "email": null, "temperature": "1.5", "max_tokens": "200"
                })))
                .expect("read")
            ),
            json!({"complete_name": "", "temperature": 1.0, "max_tokens": 1000, "source": "job_description"})
        );
        assert_eq!(
            Json::Object(
                draft_options(&draft(json!({"temperature": " ", "max_tokens": "12000x"})))
                    .expect("read")
            ),
            json!({"temperature": 0.7, "max_tokens": 10000, "source": "job_description"})
        );
        assert!(draft_options(&draft(json!({"temperature": "1e-3"}))).is_none());
        assert!(draft_options(&draft(json!({"email": ["a"]}))).is_none());
    }

    #[test]
    fn validates_a_draft_as_update() {
        let row = |jd: Option<&str>, model: Option<&str>, tokens: Option<i64>| Locked {
            status: Some("failed".into()),
            job_description: jd.map(str::to_string),
            ai_model: model.map(str::to_string),
            tokens_used: tokens,
            user_exists: true,
        };
        assert!(draft_errors(&row(Some("A long enough job"), Some("m"), Some(3))).is_empty());
        assert_eq!(
            draft_errors(&row(None, Some("m"), None)),
            vec![
                "Job description can't be blank",
                "Job description is too short (minimum is 10 characters)"
            ]
        );
        assert_eq!(
            draft_errors(&row(Some("short"), Some(" "), Some(-1))),
            vec![
                "Job description is too short (minimum is 10 characters)",
                "Ai model can't be blank",
                "Tokens used must be greater than or equal to 0"
            ]
        );
    }
}
