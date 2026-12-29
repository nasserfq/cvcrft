//! The résumé builder's draft endpoints, for a signed-in user: ResumesController#save_draft
//! (`POST /resumes/:id/save_draft`, the builder's autosave) and #resume_draft
//! (`POST /resumes/:id/resume_draft`, which reopens a draft in the builder).
//!
//! Who Rust serves is who `units::writes` reads (session, user, locale, CSRF), and:
//! - `save_draft` for a résumé of the user's (with no Rails, `new` too: `find_or_create_draft_resume`
//!   finds the starter draft or makes one, written first, then saves it as any other): the draft fields
//!   as text, a list of text (not the summaries) or absent, `base_updated_at` absent, with no
//!   digit (`Time.iso8601` raises, `stale_draft?` rescues it) or as the builder writes it
//!   (`Time.iso8601` of `YYYY-MM-DDTHH:MM:SS[.frac](Z|+HH:MM)`). Under the row's lock (`with_lock`) it answers 409
//!   when the row is newer than `base_updated_at`, or runs `Resume#save_draft` (`update!`): the
//!   model's validations ported (`writes::resume_valid`; a résumé they refuse goes to Rails, which
//!   answers 422), then `draft_data` (only when its value changed) and `updated_at` written as
//!   Active Record writes them, in one transaction. With no Rails, Rust gives the `rescue`'s answer
//!   itself for a résumé the validations refuse (`RecordInvalid`'s full messages) and for one that
//!   is not the user's (`RecordNotFound`): 422 JSON with the exception's text, or the redirect to
//!   the list with the alert.
//! - `resume_draft`: no write; a draft's step from `draft_data` (text, a whole number, or none),
//!   the redirect to the builder or the JSON.
//!
//! Another user's résumé or none: Rails' 404 page, or PublicExceptions' JSON (`resume_draft`);
//! `save_draft` (its `rescue` answers 422 with the exception's text) goes to Rails when there is
//! one. HTML answers are
//! redirects with the flash in the session, as Rails leaves it for the next page.

use std::path::Path;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value as Json};
use sqlx::PgPool;

use super::html::{self, Format, Site};
use super::resume_errors::resume_errors;
use super::resume_show::plain_id;
use super::resumes::Kind;
use super::writes::{self, Csrf, Stamp, Write};
use crate::original::{self, Original};
use crate::rails_session::{self, PgUsers};

/// The unit's name in the front door's log (`<name> off: <why>` when it cannot load).
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_RESUME_DRAFTS";

/// The routes, as `config/routes.rb`'s `resources :resumes` member POSTs.
pub const PATHS: [&str; 2] = ["/resumes/{id}/save_draft", "/resumes/{id}/resume_draft"];

/// The draft fields `save_draft` stores, in the order of its hash, besides `professional_summary`
/// and `professional_summary_english` (each falls back on the other) and `saved_at`.
const DRAFT_FIELDS: [&str; 13] = [
    "complete_name",
    "email",
    "phone_number",
    "city",
    "country",
    "professional_summary",
    "professional_summary_english",
    "education",
    "work_experience",
    "skills",
    "certifications",
    "languages",
    "current_step",
];

/// The résumé's columns `save_draft` reads under the lock: what the model validates, the draft
/// and `updated_at`.
const LOCK_SQL: &str = "SELECT row_to_json(r)::text FROM (SELECT \"id\", \"user_id\", \"title\", \
     \"target_position\", \"summary\", \"ats_score\", \"professional_summary\", \"complete_name\", \
     \"email\", \"phone_number\", \"city\", \"country\", \"professional_summary_english\", \
     \"draft_data\", \"updated_at\" FROM \"resumes\" WHERE \"resumes\".\"user_id\" = $1 AND \
     \"resumes\".\"id\" = $2 LIMIT 1 FOR UPDATE) r";

pub struct ResumeDrafts {
    site: Arc<Site>,
    db: PgUsers,
    writer: PgPool,
    /// public/404.html, Rails' answer to `RecordNotFound`.
    not_found: html::NotFoundPages,
}

impl ResumeDrafts {
    pub fn load(root: &Path, site: Arc<Site>, db: PgUsers, writer: PgPool) -> Result<Self, String> {
        let not_found = html::NotFoundPages::load(root)?;
        Ok(Self {
            site,
            db,
            writer,
            not_found,
        })
    }

    async fn answer(&self, mut write: Write, path: &str) -> Option<Response> {
        if write.method != Method::POST {
            return None;
        }
        // `new` too: the starter draft found or made, then saved as any other.
        let new = new_draft(path);
        let (id, action) = match route(path) {
            Some(found) => found,
            None if new => (0, Action::SaveDraft),
            None => return None,
        };
        let user = self
            .db
            .session_user(&write.user)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding the user: {why}"))
            .ok()??;
        write.visit.sign_in_as(user.id, &user.locale).await?;
        match action {
            Action::ResumeDraft => self.resume_draft(write, user.id, id).await,
            Action::SaveDraft if new => self.save_draft(write, user.id, None, &user.email).await,
            Action::SaveDraft => self.save_draft(write, user.id, Some(id), &user.email).await,
        }
    }

    /// `find_or_create_draft_resume`: the newest `empty_starter_draft?` with `draft_resume_attributes`
    /// assigned (its changed columns and `updated_at` written), else a new draft with them
    /// (`save(validate: false)`: the other columns' defaults). Written before the lock, as Rails
    /// does. `None` when Rails should answer: a draft Rust cannot read as Ruby would, a value
    /// that is not text.
    async fn find_or_create(
        &self,
        user_id: i64,
        user_email: &str,
        params: &Map<String, Json>,
    ) -> Option<i64> {
        let text = |key: &str| -> Option<Option<String>> {
            match params.get(key) {
                None | Some(Json::Null) => Some(None),
                Some(Json::String(text)) => Some(Some(text.clone())),
                Some(_) => None,
            }
        };
        let presence = |value: Option<String>| value.filter(|text| !writes::blank(Some(text)));
        // `current_user.email&.split("@")&.first`.
        let local = user_email.split('@').next().unwrap_or_default().to_string();
        let english = text("professional_summary_english")?;
        let assigned: [(&str, Option<String>); 7] = [
            (
                "complete_name",
                Some(presence(text("complete_name")?).unwrap_or(local)),
            ),
            (
                "email",
                Some(presence(text("email")?).unwrap_or(user_email.to_string())),
            ),
            ("phone_number", text("phone_number")?),
            ("city", text("city")?),
            ("country", text("country")?),
            ("professional_summary", english.clone()),
            ("professional_summary_english", english),
        ];
        let now = Stamp::now();
        let pool = &self.writer;
        let fail = |why: sqlx::Error| eprintln!("front door: {SWITCH}: the draft for new: {why}");
        let Some((id, _)) = super::resume_index::empty_starter(pool, SWITCH, user_id).await? else {
            let id = sqlx::query_scalar::<_, i64>(
                "INSERT INTO \"resumes\" (\"user_id\", \"complete_name\", \"email\", \
                 \"phone_number\", \"city\", \"country\", \"professional_summary\", \
                 \"professional_summary_english\", \"is_draft\", \"created_at\", \"updated_at\") \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, TRUE, $9::timestamp, $9::timestamp) \
                 RETURNING \"id\"",
            )
            .bind(user_id)
            .bind(&assigned[0].1)
            .bind(&assigned[1].1)
            .bind(&assigned[2].1)
            .bind(&assigned[3].1)
            .bind(&assigned[4].1)
            .bind(&assigned[5].1)
            .bind(&assigned[6].1)
            .bind(now.column())
            .fetch_one(pool)
            .await
            .map_err(fail)
            .ok()?;
            return Some(id);
        };
        let stored: Vec<Option<String>> = sqlx::query_scalar(
            "SELECT ARRAY[\"complete_name\", \"email\", \"phone_number\", \"city\", \
             \"country\", \"professional_summary\", \"professional_summary_english\"]::text[] \
             FROM \"resumes\" WHERE \"resumes\".\"id\" = $1 LIMIT 1",
        )
        .bind(id)
        .fetch_one(pool)
        .await
        .map_err(fail)
        .ok()?;
        if stored.len() != assigned.len() {
            return None;
        }
        let changed: Vec<&(&str, Option<String>)> = assigned
            .iter()
            .zip(&stored)
            .filter(|((_, value), before)| value != *before)
            .map(|(assigned, _)| assigned)
            .collect();
        if changed.is_empty() {
            return Some(id);
        }
        let mut sets: Vec<String> = changed
            .iter()
            .enumerate()
            .map(|(i, (name, _))| format!("\"{name}\" = ${}", i + 1))
            .collect();
        sets.push(format!(
            "\"updated_at\" = ${}::timestamp",
            changed.len() + 1
        ));
        let sql = format!(
            "UPDATE \"resumes\" SET {} WHERE \"resumes\".\"id\" = ${}",
            sets.join(", "),
            changed.len() + 2
        );
        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
        for (_, value) in &changed {
            query = query.bind(value.clone());
        }
        query
            .bind(now.column())
            .bind(id)
            .execute(pool)
            .await
            .map_err(fail)
            .ok()?;
        Some(id)
    }

    /// `resume_draft`: the builder's step for a draft, or "can't be resumed".
    async fn resume_draft(&self, write: Write, user_id: i64, id: i64) -> Option<Response> {
        let row: Option<(bool, Option<String>)> = sqlx::query_as(
            "SELECT \"is_draft\", \"draft_data\"::text FROM \"resumes\" \
             WHERE \"resumes\".\"user_id\" = $1 AND \"resumes\".\"id\" = $2 LIMIT 1",
        )
        .bind(user_id)
        .bind(id)
        .fetch_optional(self.db.pool())
        .await
        .map_err(|why| eprintln!("front door: {SWITCH}: finding the résumé: {why}"))
        .ok()?;
        let Write {
            mut visit,
            base_url,
            ..
        } = write;
        let Some((is_draft, draft_data)) = row else {
            return Some(match visit.format {
                Format::Json => super::not_found::exception(
                    StatusCode::NOT_FOUND,
                    super::not_found::ExceptionFormat::Json,
                    false,
                    Some(visit.request_id()),
                    visit.started(),
                ),
                Format::Html | Format::Any => html::not_found(
                    self.not_found.page(&visit),
                    false,
                    Some(visit.request_id()),
                    visit.started(),
                ),
            });
        };
        let views = &self.site.views;
        let locale = visit.locale;
        if !is_draft {
            return match visit.format {
                Format::Html | Format::Any => {
                    let text = views
                        .text(locale, "ux_i18n.resumes.draft_not_resumable_flash")
                        .ok()?;
                    visit.set_flash("alert", text);
                    visit.redirect(&self.site, &format!("{base_url}/resumes"))
                }
                Format::Json => {
                    let error = views
                        .text(locale, "ux_i18n.resumes.draft_not_resumable")
                        .ok()?;
                    let body = rails_session::as_json_encode(&serde_json::json!({
                        "success": false,
                        "error": error,
                    }));
                    visit.respond_json_status(&self.site, body, StatusCode::UNPROCESSABLE_ENTITY)
                }
            };
        }
        let step = draft_step(draft_data.as_deref())?;
        let step_text = match &step {
            Json::String(text) => text.clone(),
            other => other.to_string(),
        };
        let edit_path = format!("/resumes/{id}/edit?step={}", writes::cgi_escape(&step_text));
        match visit.format {
            Format::Html | Format::Any => {
                let text = views
                    .text_with(
                        locale,
                        "ux_i18n.resumes.draft_resumed_flash",
                        &[("step", step_text)],
                    )
                    .ok()?;
                visit.set_flash("notice", text);
                visit.redirect(&self.site, &format!("{base_url}{edit_path}"))
            }
            Format::Json => {
                let message = views.text(locale, "ux_i18n.resumes.draft_resumed").ok()?;
                let body = rails_session::as_json_encode(&serde_json::json!({
                    "success": true,
                    "message": message,
                    "resume_id": id,
                    "step_number": step,
                    "redirect_url": edit_path,
                }));
                visit.respond_json(&self.site, body)
            }
        }
    }

    /// `save_draft` for an existing résumé (`None`: `new`'s, found or made first), in one
    /// transaction under the row's lock.
    async fn save_draft(
        &self,
        write: Write,
        user_id: i64,
        id: Option<i64>,
        user_email: &str,
    ) -> Option<Response> {
        let now = Stamp::now();
        let draft = draft_data(&write.params, now)?;
        let caps = draft_caps(&draft);
        if !caps.is_empty() {
            if write.visit.format != Format::Json {
                return self.failed(write, "");
            }
            let body = rails_session::as_json_encode(&caps_json(&caps));
            let Write { visit, .. } = write;
            return visit.respond_json_status(&self.site, body, StatusCode::UNPROCESSABLE_ENTITY);
        }
        let base = base_updated_at(&write.params);
        let id = match id {
            Some(id) => id,
            None => {
                self.find_or_create(user_id, user_email, &write.params)
                    .await?
            }
        };
        let mut tx = self
            .writer
            .begin()
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .ok()?;
        let outcome = save_locked(&mut tx, user_id, id, base, &draft, now).await;
        let outcome = match outcome {
            Ok(Some(SaveDraft::Failed(error))) => {
                let _ = tx.rollback().await;
                return self.failed(write, &error);
            }
            Ok(Some(outcome)) => outcome,
            Ok(None) => {
                let _ = tx.rollback().await;
                return None;
            }
            Err(why) => {
                eprintln!("front door: {SWITCH}: saving résumé {id}: {why}");
                let _ = tx.rollback().await;
                return None;
            }
        };
        if let Err(why) = tx.commit().await {
            eprintln!("front door: {SWITCH}: saving résumé {id}: {why}");
            return None;
        }
        let Write {
            mut visit,
            base_url,
            ..
        } = write;
        let views = &self.site.views;
        match outcome {
            SaveDraft::Stale {
                updated_at,
                saved_at,
            } => {
                let body = stale_body(updated_at, saved_at);
                visit.respond_json_status(&self.site, body, StatusCode::CONFLICT)
            }
            SaveDraft::Failed(_) => None,
            SaveDraft::Saved => match visit.format {
                Format::Html | Format::Any => {
                    let text = views
                        .text(visit.locale, "ux_i18n.resumes.draft_saved_flash")
                        .ok()?;
                    visit.set_flash("notice", text);
                    visit.redirect(&self.site, &format!("{base_url}/resumes"))
                }
                Format::Json => {
                    let message = views
                        .text(visit.locale, "ux_i18n.resumes.draft_saved")
                        .ok()?;
                    let mut body = Map::new();
                    body.insert("success".into(), Json::Bool(true));
                    body.insert("message".into(), Json::String(message));
                    body.insert("resume_id".into(), Json::from(id));
                    body.insert("updated_at".into(), Json::String(now.iso8601(6)));
                    body.insert("draft_data".into(), Json::Object(draft));
                    let body = rails_session::as_json_encode(&Json::Object(body));
                    visit.respond_json(&self.site, body)
                }
            },
        }
    }

    /// `save_draft`'s `rescue => e`, when there is no Rails: 422 JSON with the exception's text,
    /// or a redirect to the list with the alert.
    fn failed(&self, write: Write, error: &str) -> Option<Response> {
        let Write {
            mut visit,
            base_url,
            ..
        } = write;
        let views = &self.site.views;
        match visit.format {
            Format::Html | Format::Any => {
                let text = views
                    .text(visit.locale, "ux_i18n.resumes.draft_save_failed_flash")
                    .ok()?;
                visit.set_flash("alert", text);
                visit.redirect(&self.site, &format!("{base_url}/resumes"))
            }
            Format::Json => {
                let error = views
                    .text_with(
                        visit.locale,
                        "ux_i18n.resumes.draft_save_failed",
                        &[("error", error.to_string())],
                    )
                    .ok()?;
                let body = rails_session::as_json_encode(&serde_json::json!({
                    "success": false,
                    "error": error,
                }));
                visit.respond_json_status(&self.site, body, StatusCode::UNPROCESSABLE_ENTITY)
            }
        }
    }
}

impl ResumeDrafts {
    /// A draft body past `MAX_DRAFT_BODY`: 413 with `{ error: }` (JSON), or the redirect to the
    /// list with the alert.
    fn too_large(&self, write: Write) -> Option<Response> {
        let Write {
            mut visit,
            base_url,
            ..
        } = write;
        let text = self.site.views.text(visit.locale, TOO_LARGE).ok()?;
        match visit.format {
            Format::Html | Format::Any => {
                visit.set_flash("alert", text);
                visit.redirect(&self.site, &format!("{base_url}/resumes"))
            }
            Format::Json => {
                let body = rails_session::as_json_encode(&serde_json::json!({ "error": text }));
                visit.respond_json_status(&self.site, body, StatusCode::PAYLOAD_TOO_LARGE)
            }
        }
    }
}

/// The largest autosave body: a draft within the caps (`draft_caps`) is far below it.
pub(crate) const MAX_DRAFT_BODY: usize = 256 * 1024;
const TOO_LARGE: &str = "break_test_u3.resumes.draft_too_large";

/// `stale_draft?`'s `base_updated_at`: `None` (no check) when absent, blank, not text, or text
/// `Time.iso8601` raises on (`stale_draft?` rescues the `ArgumentError`).
pub(crate) fn base_updated_at(params: &Map<String, Json>) -> Option<Stamp> {
    match params.get("base_updated_at") {
        Some(Json::String(text)) if !writes::blank(Some(text)) => Stamp::parse_iso8601(text),
        _ => None,
    }
}

/// The stored draft's `saved_at` (`draft_data.to_h.with_indifferent_access[:saved_at]`), from
/// `row_to_json`'s `draft_data`; nil for no draft or one that is not a hash.
pub(crate) fn saved_at(draft_data: Option<&Json>) -> Json {
    let stored = match draft_data {
        None | Some(Json::Null) => return Json::Null,
        Some(value) => super::resumes::attribute(Kind::Json, value.clone()),
    };
    match stored {
        Ok(Json::Object(fields)) => fields.get("saved_at").cloned().unwrap_or(Json::Null),
        _ => Json::Null,
    }
}

/// The 409 a save based on an older résumé gets: `{ error: "stale", updated_at:, saved_at: }`.
pub(crate) fn stale_body(updated_at: Stamp, saved_at: Json) -> String {
    rails_session::as_json_encode(&serde_json::json!({
        "error": "stale",
        "updated_at": updated_at.iso8601(6),
        "saved_at": saved_at,
    }))
}

/// The final save's length validations (`Resume`'s, `WorkExperience`'s) and the responsibilities
/// caps, on the draft as `draft_data` builds it: each break as its draft key (a section's as
/// `<key>.<attribute>`) and ActiveModel's message, in order. Autosave refuses a draft that could
/// never be submitted.
fn draft_caps(draft: &Map<String, Json>) -> Vec<(String, String)> {
    use super::resume_update::{draft_collection, responsibility_caps, ruby_to_s, too_long};
    let mut out = Vec::new();
    let length = |out: &mut Vec<(String, String)>, key: &str, value: Option<&Json>, max: usize| {
        if let Some(Json::String(text)) = value
            && text.chars().count() > max
        {
            out.push((key.to_string(), too_long(max)));
        }
    };
    for (key, max) in [
        ("complete_name", 100),
        ("phone_number", 50),
        ("city", 100),
        ("country", 100),
        ("professional_summary", 1000),
        ("professional_summary_english", 1000),
    ] {
        length(&mut out, key, draft.get(key), max);
    }
    for item in draft_collection(draft.get("work_experience")) {
        let Json::Object(item) = item else {
            continue;
        };
        for (name, max) in [
            ("company", 100),
            ("job_title", 100),
            ("english_description", 2000),
            ("arabic_description", 2000),
        ] {
            length(
                &mut out,
                &format!("work_experience.{name}"),
                item.get(name),
                max,
            );
        }
        let items: Vec<String> = match item.get("responsibilities") {
            Some(Json::Array(items)) => items.iter().map(ruby_to_s).collect(),
            Some(Json::String(text)) => vec![text.clone()],
            _ => Vec::new(),
        };
        for message in responsibility_caps(&items) {
            out.push(("work_experience.responsibilities".into(), message));
        }
    }
    // Each attribute's messages once.
    out.dedup();
    out
}

/// `{ errors: { attribute: [messages] } }`, each attribute once, in order.
fn caps_json(caps: &[(String, String)]) -> Json {
    let mut hash = Map::new();
    for (attribute, message) in caps {
        if let Json::Array(list) = hash
            .entry(attribute.clone())
            .or_insert_with(|| Json::Array(Vec::new()))
            && !list.contains(&Json::String(message.clone()))
        {
            list.push(Json::String(message.clone()));
        }
    }
    serde_json::json!({ "errors": hash })
}

enum SaveDraft {
    /// 409: the row's `updated_at` and the stored draft's `saved_at`.
    Stale {
        updated_at: Stamp,
        saved_at: Json,
    },
    Saved,
    /// No Rails: the exception `save_draft` rescues, as its `message`.
    Failed(String),
}

/// Under the row's lock: the staleness check, the validations, the write. `Ok(None)` when Rails
/// should answer (the transaction is rolled back).
async fn save_locked(
    tx: &mut sqlx::PgConnection,
    user_id: i64,
    id: i64,
    base: Option<Stamp>,
    draft: &Map<String, Json>,
    now: Stamp,
) -> Result<Option<SaveDraft>, String> {
    let row = sqlx::query_scalar::<_, String>(LOCK_SQL)
        .bind(user_id)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
    let Some(row) = row else {
        // `current_user.resumes.find(params[:id])`'s `RecordNotFound`.
        return Ok(Some(SaveDraft::Failed(format!(
            "Couldn't find Resume with 'id'={id} [WHERE \"resumes\".\"user_id\" = $1]"
        ))));
    };
    let Json::Object(row) = serde_json::from_str::<Json>(&row).map_err(|e| e.to_string())? else {
        return Err("a row that is not an object".into());
    };
    let updated_at = row
        .get("updated_at")
        .and_then(Json::as_str)
        .and_then(Stamp::from_row)
        .ok_or("updated_at")?;
    let stored = match row.get("draft_data") {
        None | Some(Json::Null) => None,
        Some(value) => Some(
            super::resumes::attribute(Kind::Json, value.clone())
                .map_err(|why| format!("draft_data: {why}"))?,
        ),
    };
    if let Some(base) = base
        && updated_at.floor_micros() > base
    {
        // `draft_data.to_h.with_indifferent_access[:saved_at]`.
        let saved_at = saved_at(row.get("draft_data"));
        return Ok(Some(SaveDraft::Stale {
            updated_at,
            saved_at,
        }));
    }
    match writes::resume_valid(&row) {
        Some(true) => {}
        // `update!`'s `RecordInvalid`: only the résumé's own validations run (no section is
        // loaded, so autosave validates none).
        Some(false) => {
            let messages = resume_errors(&row, false, &[], "")
                .and_then(|errors| errors.full_messages())
                .filter(|messages| !messages.is_empty());
            return Ok(messages.map(|messages| {
                SaveDraft::Failed(format!("Validation failed: {}", messages.join(", ")))
            }));
        }
        None => return Ok(None),
    }
    let new = Json::Object(draft.clone());
    let changed = stored.as_ref() != Some(&new);
    let result = if changed {
        sqlx::query(
            "UPDATE \"resumes\" SET \"draft_data\" = $1::json, \"updated_at\" = $2::timestamp \
             WHERE \"resumes\".\"id\" = $3",
        )
        .bind(serde_json::to_string(&new).map_err(|e| e.to_string())?)
        .bind(now.column())
        .bind(id)
        .execute(&mut *tx)
        .await
    } else {
        sqlx::query(
            "UPDATE \"resumes\" SET \"updated_at\" = $1::timestamp WHERE \"resumes\".\"id\" = $2",
        )
        .bind(now.column())
        .bind(id)
        .execute(&mut *tx)
        .await
    };
    result.map_err(|e| e.to_string())?;
    Ok(Some(SaveDraft::Saved))
}

/// `save_draft`'s hash, as `draft_data` holds it once cast: each field's text or nil, the two
/// summaries each falling back on the other (`presence`), and `saved_at` (`presence`, else
/// `Time.current.iso8601`). `None` for a field that is not text.
fn draft_data(params: &Map<String, Json>, now: Stamp) -> Option<Map<String, Json>> {
    let field = |name: &str| -> Option<Option<&str>> {
        match params.get(name) {
            None | Some(Json::Null) => Some(None),
            Some(Json::String(text)) => Some(Some(text.as_str())),
            Some(_) => None,
        }
    };
    let text = |value: Option<&str>| value.map_or(Json::Null, |t| Json::String(t.to_string()));
    let summary = field("professional_summary")?;
    let english = field("professional_summary_english")?;
    let mut out = Map::new();
    for name in DRAFT_FIELDS {
        let value = match name {
            "professional_summary" => text(presence(summary).or(english)),
            "professional_summary_english" => text(presence(english).or(summary)),
            // `skills[]=...`: the list of text, stored as it came.
            _ => match params.get(name) {
                Some(Json::Array(items)) if items.iter().all(Json::is_string) => {
                    Json::Array(items.clone())
                }
                _ => text(field(name)?),
            },
        };
        out.insert(name.to_string(), value);
    }
    let saved_at = match presence(field("saved_at")?) {
        Some(saved_at) => saved_at.to_string(),
        None => now.iso8601(0),
    };
    out.insert("saved_at".into(), Json::String(saved_at));
    Some(out)
}

/// `presence` of a text parameter.
fn presence(text: Option<&str>) -> Option<&str> {
    text.filter(|t| !writes::blank(Some(t)))
}

/// `@resume.draft_data&.dig("current_step") || 1`, for a draft whose data is a map or nil and
/// whose step is text or a whole number (`false` and nil are 1). `None` for anything else.
fn draft_step(draft_data: Option<&str>) -> Option<Json> {
    let data = match draft_data {
        None => return Some(Json::from(1)),
        Some(text) => {
            super::resumes::attribute(Kind::Json, serde_json::from_str::<Json>(text).ok()?).ok()?
        }
    };
    match data {
        Json::Null => Some(Json::from(1)),
        Json::Object(fields) => match fields.get("current_step") {
            None | Some(Json::Null) | Some(Json::Bool(false)) => Some(Json::from(1)),
            Some(Json::String(text)) if !text.contains(['\n', '\r']) => {
                Some(Json::String(text.clone()))
            }
            Some(n @ Json::Number(_)) if n.is_i64() => Some(n.clone()),
            Some(_) => None,
        },
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Action {
    SaveDraft,
    ResumeDraft,
}

/// The résumé id and the action a path names: plain digits only (`new` goes to Rails).
fn route(path: &str) -> Option<(i64, Action)> {
    let rest = path.strip_prefix("/resumes/")?;
    let (id, action) = rest.split_once('/')?;
    let action = match action {
        "save_draft" => Action::SaveDraft,
        "resume_draft" => Action::ResumeDraft,
        _ => return None,
    };
    Some((plain_id(id)?, action))
}

/// `POST /resumes/new/save_draft`, which `find_or_create_draft_resume` answers.
fn new_draft(path: &str) -> bool {
    path == "/resumes/new/save_draft"
}

pub async fn serve(
    drafts: Arc<ResumeDrafts>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let path = req.uri().path().to_string();
    let (write, sent) = match writes::read(req, drafts.site.keys(), Csrf::SkippedForJson).await {
        Ok(read) => read,
        Err(why) => return (StatusCode::PAYLOAD_TOO_LARGE, why).into_response(),
    };
    if let Some(write) = write {
        let answer = if sent.body.len() > MAX_DRAFT_BODY && path.ends_with("/save_draft") {
            drafts.too_large(write)
        } else {
            drafts.answer(write, &path).await
        };
        if let Some(response) = answer {
            return response;
        }
    }
    original::fallback(
        "resume_drafts",
        "declined",
        State(original),
        sent.into_request(),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_plain_ids_only() {
        assert!(new_draft("/resumes/new/save_draft"));
        assert!(!new_draft("/resumes/new/resume_draft"));
        assert!(!new_draft("/resumes/new/save_draft.json"));
        assert_eq!(
            route("/resumes/12/save_draft"),
            Some((12, Action::SaveDraft))
        );
        assert_eq!(
            route("/resumes/12/resume_draft"),
            Some((12, Action::ResumeDraft))
        );
        for path in [
            "/resumes/new/save_draft",
            "/resumes/12abc/save_draft",
            "/resumes/12/save_draft.json",
            "/resumes/12/edit",
        ] {
            assert_eq!(route(path), None, "{path}");
        }
    }

    #[test]
    fn the_draft_as_save_draft_builds_it() {
        let now = Stamp::from_row("2026-12-12T10:00:00.5").expect("a stamp");
        let params = serde_json::json!({
            "complete_name": "Sara", "professional_summary": " ", "professional_summary_english": "Builds.",
            "education": "[]", "current_step": "2", "authenticity_token": "x",
        });
        let draft = draft_data(params.as_object().expect("a map"), now).expect("a draft");
        assert_eq!(
            rails_session::as_json_encode(&Json::Object(draft)),
            r#"{"complete_name":"Sara","email":null,"phone_number":null,"city":null,"country":null,"professional_summary":"Builds.","professional_summary_english":"Builds.","education":"[]","work_experience":null,"skills":null,"certifications":null,"languages":null,"current_step":"2","saved_at":"2026-12-12T10:00:00Z"}"#
        );
        let params = serde_json::json!({"professional_summary": "ملخص", "saved_at": "2026-12-12T09:00:00.000Z"});
        let draft = draft_data(params.as_object().expect("a map"), now).expect("a draft");
        assert_eq!(draft["professional_summary_english"], "ملخص");
        assert_eq!(draft["saved_at"], "2026-12-12T09:00:00.000Z");
        let params = serde_json::json!({"skills": ["a"]});
        let draft = draft_data(params.as_object().expect("a map"), now).expect("a draft");
        assert_eq!(draft["skills"], serde_json::json!(["a"]));
        for refused in [
            serde_json::json!({"skills": [1]}),
            serde_json::json!({"skills": {"a": "b"}}),
            serde_json::json!({"professional_summary": ["a"]}),
        ] {
            assert!(
                draft_data(refused.as_object().expect("a map"), now).is_none(),
                "{refused}"
            );
        }
    }

    /// Autosave refuses what the final save never could: the résumé's lengths, a work
    /// experience's, the responsibilities caps.
    #[test]
    fn refuses_a_draft_past_the_final_validations() {
        let now = Stamp::from_row("2026-12-12T10:00:00.5").expect("a stamp");
        let draft =
            |params: Json| draft_data(params.as_object().expect("a map"), now).expect("a draft");
        let summary = draft(serde_json::json!({ "professional_summary": "x".repeat(1001) }));
        assert_eq!(
            caps_json(&draft_caps(&summary)),
            serde_json::json!({"errors": {
                "professional_summary": ["is too long (maximum is 1000 characters)"],
                "professional_summary_english": ["is too long (maximum is 1000 characters)"]
            }})
        );
        let work = serde_json::json!([{
            "job_title": "Dev", "company": "c".repeat(101), "start_date": "2020-01",
            "responsibilities": ["r".repeat(2 * 1024 * 1024)]
        }]);
        let long = draft(serde_json::json!({ "work_experience": work.to_string() }));
        assert_eq!(
            caps_json(&draft_caps(&long)),
            serde_json::json!({"errors": {
                "work_experience.company": ["is too long (maximum is 100 characters)"],
                "work_experience.responsibilities": ["is too long (maximum is 1000 characters)"]
            }})
        );
        let many = serde_json::json!([{ "responsibilities": vec!["x"; 31] }]);
        let many = draft(serde_json::json!({ "work_experience": many.to_string() }));
        assert_eq!(
            draft_caps(&many),
            [(
                "work_experience.responsibilities".to_string(),
                "is too long (maximum is 30 items)".to_string()
            )]
        );
        let fine = draft(serde_json::json!({
            "complete_name": "Sara", "phone_number": "5".repeat(50),
            "work_experience": "[{\"company\": \"Co\", \"responsibilities\": [\"Led\"]}]",
            "education": "{bad"
        }));
        assert!(draft_caps(&fine).is_empty());
    }

    #[test]
    fn reads_base_updated_at_as_stale_draft() {
        let base = |value: Json| {
            let params = serde_json::json!({ "base_updated_at": value });
            base_updated_at(params.as_object().expect("a map")).map(|stamp| stamp.iso8601(6))
        };
        assert_eq!(
            base(Json::from("2026-12-29T10:00:05.123456Z")),
            Some("2026-12-29T10:00:05.123456Z".into())
        );
        // What `Time.iso8601` raises on, which `stale_draft?` rescues: no check.
        assert_eq!(base(Json::from("yesterday")), None);
        assert_eq!(base(Json::from("2026-13-99 nope")), None);
        assert_eq!(base(Json::from(" ")), None);
        assert_eq!(base(Json::from(12)), None);
        assert_eq!(
            saved_at(Some(&serde_json::json!({"saved_at": "x"}))),
            Json::from("x")
        );
        assert_eq!(saved_at(Some(&serde_json::json!([1]))), Json::Null);
        assert_eq!(saved_at(None), Json::Null);
    }

    #[test]
    fn the_step_as_resume_draft_reads_it() {
        assert_eq!(draft_step(None), Some(Json::from(1)));
        assert_eq!(draft_step(Some("{}")), Some(Json::from(1)));
        assert_eq!(
            draft_step(Some(r#"{"current_step":"3"}"#)),
            Some(Json::from("3"))
        );
        assert_eq!(
            draft_step(Some(r#"{"current_step":4}"#)),
            Some(Json::from(4))
        );
        assert_eq!(
            draft_step(Some(r#"{"current_step":false}"#)),
            Some(Json::from(1))
        );
        assert_eq!(draft_step(Some(r#"{"current_step":[1]}"#)), None);
        assert_eq!(draft_step(Some("[1]")), None);
    }
}
