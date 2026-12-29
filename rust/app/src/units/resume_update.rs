//! ResumesController's `update` (`PATCH`/`PUT /resumes/:id`, or a form's `POST` with
//! `_method=patch`) and `create` (`POST /resumes`), for a signed-in user, with the sections as
//! nested attributes (`resume_params`).
//!
//! - update, JSON (`finish_resume`, the builder's final submit): every stored section row is
//!   deleted (`mark_for_destruction`), `resume_params` assigned, `is_draft` set false, then the
//!   résumé's `as_json` with `updated_at` as `iso8601(6)` and the PDF links.
//! - update, HTML: `@resume.update(resume_params)` (the sections' rows are added to the stored
//!   ones), then `redirect_to @resume` with the notice.
//! - create: `current_user.resumes.build(resume_params)` and `save`: 201 with its `as_json` and
//!   the PDF links, or the redirect to it with the notice.
//!
//! Both run after `set_resume` (update): a `present?` English summary is put in the summary, and
//! saved with the rest when it differs. Rust serves a request only when Rails is sure to save:
//! every model validation is ported (`Resume`, and each new section row's); anything they refuse
//! (Rails answers 422 or renders the form; with no Rails, a JSON request gets Rails' 422 `{ errors:
//! }` from `units::resume_errors`, nothing written), a value Rust does not cast as Active Record
//! does (with no Rails, integers and booleans are cast as a string column casts them, and what
//! `permit` drops is dropped), or a
//! `track_event` Rust cannot send (PostHog credentials it cannot read, for create and a draft's
//! finish) goes to Rails, and nothing is written. Another user's résumé or none goes to Rails too
//! (without Rails, its 404).
//!
//! What `resume_params` permits, as Rust reads it: the résumé's seven text fields as text or nil;
//! each `*_attributes` as a list of hashes, or a hash of digit keys (`fields_for`), in order; in
//! each hash the permitted keys only (`id` and `_destroy` are not, so every row is new). Text
//! fields take text or nil; `is_current` true, false, nil, an integer or text (cast as
//! `ActiveModel::Type::Boolean`); `skill_names` a list of text (`serialize ..., coder: JSON`);
//! `responsibilities` a list of printable ASCII text, which the `text` column stores as Ruby's
//! `Array#to_s` prints it. `reject_if: :all_blank` drops an education, certification or language
//! row whose permitted values are all `blank?`.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value as Json};
use sqlx::PgPool;

use super::html::views::ruby_strip;
use super::html::{Format, Site};
use super::resume_drafts;
use super::resume_edit::{self, ResumeEdit};
use super::resume_errors::{Errors, resume_errors};
use super::resume_items::{self, Column};
use super::resume_show;
use super::resume_writes::ResumeWrites;
use super::resumes::{self, Kind};
use super::writes::{self, Csrf, Stamp, Write};
use crate::original::{self, Original};
use crate::rails_session::{self, PgUsers};

/// The unit's name in the front door's log (`<name> off: <why>` when it cannot load).
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_RESUME_UPDATE";

/// The résumé's own fields `resume_params` permits.
const RESUME_FIELDS: [&str; 7] = [
    "complete_name",
    "email",
    "phone_number",
    "city",
    "country",
    "professional_summary",
    "professional_summary_english",
];

/// The résumé row as `as_json` prints it (every column, in table order) and what the model
/// validates.
const ROW_SQL: &str = "SELECT row_to_json(r)::text FROM (SELECT * FROM \"resumes\" \
     WHERE \"resumes\".\"user_id\" = $1 AND \"resumes\".\"id\" = $2 LIMIT 1) r";

const LOCK_SQL: &str = "SELECT \"resumes\".\"id\" FROM \"resumes\" WHERE \"resumes\".\"user_id\" \
     = $1 AND \"resumes\".\"id\" = $2 LIMIT 1 FOR UPDATE";

/// How `as_json` types each column of `resumes` (db/schema.rb). A column not listed keeps the
/// unit's JSON with Rails.
const RESUME_KINDS: [(&str, Kind); 19] = [
    ("id", Kind::Integer),
    ("user_id", Kind::Integer),
    ("title", Kind::Text),
    ("target_position", Kind::Text),
    ("summary", Kind::Text),
    ("ats_score", Kind::Integer),
    ("ats_keywords", Kind::Json),
    ("created_at", Kind::Timestamp),
    ("updated_at", Kind::Timestamp),
    ("professional_summary", Kind::Text),
    ("complete_name", Kind::Text),
    ("email", Kind::Text),
    ("phone_number", Kind::Text),
    ("city", Kind::Text),
    ("country", Kind::Text),
    ("professional_summary_english", Kind::Text),
    ("is_draft", Kind::Boolean),
    ("draft_data", Kind::Json),
    ("source", Kind::Text),
];

/// A permitted key of a section row and how Active Record casts it into its column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cast {
    /// `string`/`text`: text or nil as given.
    Text,
    /// `boolean`.
    Boolean,
    /// `skill_names`: `serialize :skill_names, coder: JSON`.
    JsonList,
    /// `responsibilities: []` into a `text` column: `Array#to_s`.
    InspectList,
}

/// One section `accepts_nested_attributes_for` builds, in the model's order (the order Rails
/// saves them in).
struct Nested {
    key: &'static str,
    table: &'static str,
    fields: &'static [(&'static str, Cast)],
    all_blank: bool,
    /// `is_current`'s column default when the row does not assign it.
    current_default: Option<bool>,
}

const NESTED: [Nested; 5] = [
    Nested {
        key: "work_experiences_attributes",
        table: "work_experiences",
        fields: &[
            ("job_title", Cast::Text),
            ("company", Cast::Text),
            ("start_date", Cast::Text),
            ("end_date", Cast::Text),
            ("is_current", Cast::Boolean),
            ("responsibilities", Cast::InspectList),
        ],
        all_blank: false,
        current_default: Some(false),
    },
    Nested {
        key: "skills_attributes",
        table: "skills",
        fields: &[("category", Cast::Text), ("skill_names", Cast::JsonList)],
        all_blank: false,
        current_default: None,
    },
    Nested {
        key: "educations_attributes",
        table: "educations",
        fields: &[
            ("degree", Cast::Text),
            ("institution", Cast::Text),
            ("start_date", Cast::Text),
            ("end_date", Cast::Text),
            ("gpa", Cast::Text),
            ("is_current", Cast::Boolean),
        ],
        all_blank: true,
        current_default: None,
    },
    Nested {
        key: "certifications_attributes",
        table: "certifications",
        fields: &[
            ("name", Cast::Text),
            ("organization", Cast::Text),
            ("date", Cast::Text),
        ],
        all_blank: true,
        current_default: None,
    },
    Nested {
        key: "languages_attributes",
        table: "languages",
        fields: &[("language", Cast::Text), ("proficiency", Cast::Text)],
        all_blank: true,
        current_default: None,
    },
];

/// A cast value for a section row's column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Cell {
    Text(Option<String>),
    Boolean(Option<bool>),
}

/// A new section row: its table's index in `NESTED` and its columns (unassigned ones absent).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NewRow {
    pub(crate) section: usize,
    pub(crate) cells: Vec<(&'static str, Cell)>,
}

impl NewRow {
    pub(crate) fn text(&self, name: &str) -> Option<&str> {
        self.cells.iter().find_map(|(n, cell)| match cell {
            Cell::Text(text) if *n == name => text.as_deref(),
            _ => None,
        })
    }

    pub(crate) fn boolean(&self, name: &str) -> Option<Option<bool>> {
        self.cells.iter().find_map(|(n, cell)| match cell {
            Cell::Boolean(value) if *n == name => Some(*value),
            _ => None,
        })
    }
}

/// `resume_params`, as Rust reads it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Params {
    fields: Vec<(&'static str, Option<String>)>,
    rows: Vec<NewRow>,
    /// The responsibilities caps a work experience passes (`RESPONSIBILITY_MAX`,
    /// `RESPONSIBILITIES_MAX`): each as its `{ errors: }` attribute and message.
    caps: Vec<(&'static str, String)>,
}

/// The longest one responsibility may be, in characters. Rails had no cap; the builder's autosave
/// (`units::resume_drafts`) and the final save both refuse more.
pub(crate) const RESPONSIBILITY_MAX: usize = 1000;
/// The most responsibilities one work experience may hold.
pub(crate) const RESPONSIBILITIES_MAX: usize = 30;

/// The caps' messages, in ActiveModel's words.
pub(crate) fn too_long(max: usize) -> String {
    format!("is too long (maximum is {max} characters)")
}

pub(crate) fn too_many(max: usize) -> String {
    format!("is too long (maximum is {max} items)")
}

/// The caps one work experience's responsibilities break: none, the count, an item's length.
pub(crate) fn responsibility_caps(items: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    if items.len() > RESPONSIBILITIES_MAX {
        out.push(too_many(RESPONSIBILITIES_MAX));
    }
    if items
        .iter()
        .any(|item| item.chars().count() > RESPONSIBILITY_MAX)
    {
        out.push(too_long(RESPONSIBILITY_MAX));
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Create,
    Update(i64),
}

pub struct ResumeUpdate {
    site: Arc<Site>,
    db: PgUsers,
    writer: PgPool,
    /// The builder's page (`units::resume_edit`), for `render :edit` with no Rails.
    edit: Option<Arc<ResumeEdit>>,
}

impl ResumeUpdate {
    pub fn load(site: Arc<Site>, db: PgUsers, writer: PgPool) -> Self {
        Self {
            site,
            db,
            writer,
            edit: None,
        }
    }

    /// An HTML update the model refuses renders the edit page again (422) with this unit's page.
    pub fn with_edit_page(mut self, edit: Option<Arc<ResumeEdit>>) -> Self {
        self.edit = edit;
        self
    }

    pub(super) fn site(&self) -> &Site {
        &self.site
    }

    async fn answer(&self, mut write: Write, action: Action, fullpath: String) -> Option<Response> {
        let finish = matches!(action, Action::Update(_)) && write.visit.format == Format::Json;
        if write.analytics.unknown() && (finish || action == Action::Create) {
            return None;
        }
        let params = resume_params(&write.params)?;
        let user = self
            .db
            .session_user(&write.user)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding the user: {why}"))
            .ok()??;
        write.visit.sign_in_as(user.id, &user.locale).await?;
        let now = Stamp::now();
        let mut tx = self
            .writer
            .begin()
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .ok()?;
        let json = write.visit.format == Format::Json;
        let form = self.edit.is_some();
        let base = resume_drafts::base_updated_at(&write.params);
        let saved = save(
            &mut tx, user.id, action, json, form, finish, base, &params, now,
        )
        .await;
        let Saved {
            id,
            row,
            leading,
            created,
        } = match saved {
            Ok(Outcome::Saved(saved)) => saved,
            Ok(Outcome::Rails) => {
                let _ = tx.rollback().await;
                return None;
            }
            Ok(Outcome::Form(attributes)) => {
                let _ = tx.rollback().await;
                let Action::Update(id) = action else {
                    return None;
                };
                return self
                    .refused_form(write, &user, id, &attributes, &params, fullpath)
                    .await;
            }
            Ok(Outcome::NotFound) => {
                let _ = tx.rollback().await;
                return resumes::record_not_found(&write.visit);
            }
            Ok(Outcome::Stale {
                updated_at,
                saved_at,
            }) => {
                let _ = tx.rollback().await;
                let body = resume_drafts::stale_body(updated_at, saved_at);
                return write
                    .visit
                    .respond_json_status(&self.site, body, StatusCode::CONFLICT);
            }
            Ok(Outcome::Invalid(errors)) => {
                let _ = tx.rollback().await;
                let body = rails_session::as_json_encode(&errors);
                return write.visit.respond_json_status(
                    &self.site,
                    body,
                    StatusCode::UNPROCESSABLE_ENTITY,
                );
            }
            Err(why) => {
                eprintln!("front door: {SWITCH}: saving a résumé: {why}");
                let _ = tx.rollback().await;
                return None;
            }
        };
        let body = match write.visit.format {
            Format::Json => Some(
                created_json(&row, id, finish, &leading)
                    .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
                    .ok()?,
            ),
            Format::Html | Format::Any => None,
        };
        if let Err(why) = tx.commit().await {
            eprintln!("front door: {SWITCH}: saving résumé {id}: {why}");
            return None;
        }
        let Write {
            mut visit,
            base_url,
            analytics,
            ..
        } = write;
        // `track_event("resume_created")`: a create, or a draft's finish.
        if created {
            analytics.track(
                user.id,
                "resume_created",
                serde_json::json!({ "resume_id": id }),
            );
        }
        match body {
            Some(body) => {
                let status = match action {
                    Action::Create => StatusCode::CREATED,
                    Action::Update(_) => StatusCode::OK,
                };
                visit.respond_json_status(&self.site, body, status)
            }
            None => {
                let key = match action {
                    Action::Create => "ux_i18n.resumes.created",
                    Action::Update(_) => "ux_i18n.resumes.updated",
                };
                let text = self.site.views.text(visit.locale, key).ok()?;
                visit.set_flash("notice", text);
                visit.redirect(&self.site, &format!("{base_url}/resumes/{id}"))
            }
        }
    }
}

impl ResumeUpdate {
    /// `render :edit, status: :unprocessable_entity` for a form `update` refused, with no Rails:
    /// the builder's page with the résumé as assigned (`to_json(only: ...)`) and each
    /// association as `load_target` has it, the stored rows then the new ones (no id or
    /// timestamps). Nothing was written.
    async fn refused_form(
        &self,
        write: Write,
        user: &rails_session::SessionUser,
        id: i64,
        attributes: &Map<String, Json>,
        params: &Params,
        fullpath: String,
    ) -> Option<Response> {
        let edit = self.edit.as_ref()?;
        let flags = edit.flags_for(&user.email)?;
        let mut only = Map::new();
        for (name, _) in resume_edit::RESUME_COLUMNS {
            only.insert(name.into(), attributes.get(name)?.clone());
        }
        let (resume_json, updated_at_json) =
            resume_edit::resume_as_json(&Json::Object(only).to_string())
                .map_err(|why| eprintln!("front door: {SWITCH}: résumé {id}: {why}"))
                .ok()?;
        let mut associations = Vec::new();
        for (table, key) in resumes::ASSOCIATIONS {
            let section = resumes::association(table)?;
            let mut rows = resumes::rows(&self.db, &section, id)
                .await
                .map_err(|why| eprintln!("front door: {SWITCH}: reading {table}: {why}"))
                .ok()?;
            for row in params
                .rows
                .iter()
                .filter(|row| NESTED[row.section].table == table)
            {
                rows.push(new_row_json(&section, id, row)?);
            }
            if rows.is_empty() {
                continue;
            }
            let json = resumes::rows_as_json(&rows, section.columns)
                .map_err(|why| eprintln!("front door: {SWITCH}: {table} of résumé {id}: {why}"))
                .ok()?;
            associations.push(minijinja::Value::from(vec![
                minijinja::Value::from(key),
                minijinja::Value::from_safe_string(json),
            ]));
        }
        let header = edit.header(flags, user.id).await?;
        let Write {
            visit, base_url, ..
        } = write;
        let page = resume_edit::Page {
            resume_json,
            updated_at_json,
            associations,
            header,
            flash_alert: None,
        };
        let mut response = edit.render(
            visit,
            user.email.clone(),
            page,
            base_url,
            fullpath,
            "ResumesController#update",
        )?;
        // Rack::ETag digests a 200 only; the rest are `no-cache`.
        *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
        let headers = response.headers_mut();
        headers.remove(header::ETAG);
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        Some(response)
    }
}

/// A new section row as `row_to_json` would print it, before it is saved: every column in the
/// table's order, no id or timestamps, the assigned cells, the column default for the rest.
fn new_row_json(section: &resumes::Section, resume_id: i64, row: &NewRow) -> Option<String> {
    let nested = &NESTED[row.section];
    let mut out = Map::new();
    for (name, _) in section.columns {
        let value = match *name {
            "resume_id" => Json::from(resume_id),
            "id" | "created_at" | "updated_at" => Json::Null,
            _ => match row.cells.iter().find(|(cell, _)| cell == name) {
                Some((_, Cell::Text(text))) => text.clone().map_or(Json::Null, Json::String),
                Some((_, Cell::Boolean(value))) => value.map_or(Json::Null, Json::Bool),
                None if *name == "is_current" => {
                    nested.current_default.map_or(Json::Null, Json::Bool)
                }
                None => Json::Null,
            },
        };
        out.insert((*name).into(), value);
    }
    // A cell the table does not have: Rust would print it otherwise.
    if row
        .cells
        .iter()
        .any(|(cell, _)| !section.columns.iter().any(|(name, _)| name == cell))
    {
        return None;
    }
    Some(Json::Object(out).to_string())
}

/// What `save` did.
enum Outcome {
    Saved(Saved),
    /// Rails should answer (the caller rolls back).
    Rails,
    /// `save` returned false: `{ errors: }`, nothing written (the caller rolls back).
    Invalid(Json),
    /// `finish_resume` based on an older résumé (another tab saved since): `save_draft`'s 409,
    /// nothing written.
    Stale {
        updated_at: Stamp,
        saved_at: Json,
    },
    /// `set_resume` found no résumé of the user's, with no Rails behind the front door.
    NotFound,
    /// An HTML update the model refuses, with no Rails: the attributes as assigned, nothing
    /// written (the caller rolls back and renders the form).
    Form(Map<String, Json>),
}

/// The model's errors and the caps' (`None`: a column Rust does not type), for a JSON answer
/// (`{ errors: }`, 422); otherwise, or with no error at all, `Outcome::Rails`, which no unit
/// answers.
fn refused(errors: Option<Errors>, caps: &[(&str, String)], json: bool) -> Outcome {
    let mut body = match errors {
        Some(errors) if !errors.is_empty() => errors.as_json(),
        _ if !caps.is_empty() => serde_json::json!({ "errors": {} }),
        _ => return Outcome::Rails,
    };
    if let Some(Json::Object(hash)) = body.get_mut("errors") {
        for (attribute, message) in caps {
            if let Json::Array(list) = hash
                .entry((*attribute).to_string())
                .or_insert_with(|| Json::Array(Vec::new()))
            {
                list.push(Json::String(message.clone()));
            }
        }
    }
    if json {
        Outcome::Invalid(body)
    } else {
        Outcome::Rails
    }
}

/// The save, in the caller's transaction. Returns the résumé's id and its row as saved.
#[allow(clippy::too_many_arguments)]
async fn save(
    tx: &mut sqlx::PgConnection,
    user_id: i64,
    action: Action,
    json: bool,
    form: bool,
    finish: bool,
    base: Option<Stamp>,
    params: &Params,
    now: Stamp,
) -> Result<Outcome, String> {
    let this_month = &now.iso8601(0)[..7];
    let rows_valid =
        params.caps.is_empty() && params.rows.iter().all(|row| row_valid(row, this_month));
    let mut leading = Vec::new();
    let mut created = action == Action::Create;
    let id = match action {
        Action::Update(id) => {
            let locked = sqlx::query_scalar::<_, i64>(LOCK_SQL)
                .bind(user_id)
                .bind(id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
            if locked.is_none() {
                return Ok(Outcome::NotFound);
            }
            let row = read_row(tx, user_id, id).await?.ok_or("the locked row")?;
            if finish
                && let Some(base) = base
                && let Some(stale) = stale(&row, base)?
            {
                return Ok(stale);
            }
            let Some((assigned, attributes, english_before)) = assign(&row, params, finish) else {
                return Ok(Outcome::Rails);
            };
            let valid = writes::resume_valid(&attributes) == Some(true)
                && !arabic(&assigned.fields, english_before.as_deref());
            if !valid || !rows_valid {
                // The form again (`form` says the page is there), unless the
                // summaries were assigned (`to_json` would print them otherwise than Rust).
                let summaries = params.fields.iter().any(|(name, _)| {
                    matches!(
                        *name,
                        "professional_summary" | "professional_summary_english"
                    )
                });
                if form && !json && !summaries {
                    return Ok(Outcome::Form(attributes));
                }
                let english_changed = assigned.fields[6].1 != english_before;
                let errors = resume_errors(&attributes, english_changed, &params.rows, this_month);
                return Ok(refused(errors, &params.caps, json));
            }
            if assigned.changed {
                update_row(tx, id, &assigned, now).await?;
            }
            leading = leading_keys(params, assigned.from_english, finish);
            created = finish && assigned.was_draft;
            if finish {
                for section in &NESTED {
                    let sql = format!(
                        "DELETE FROM \"{0}\" WHERE \"{0}\".\"resume_id\" = $1",
                        section.table
                    );
                    sqlx::query(sqlx::AssertSqlSafe(sql))
                        .bind(id)
                        .execute(&mut *tx)
                        .await
                        .map_err(|e| e.to_string())?;
                }
            }
            id
        }
        Action::Create => {
            let mut row = Map::new();
            row.insert("user_id".into(), Json::from(user_id));
            for (name, value) in &params.fields {
                row.insert(
                    (*name).into(),
                    value.clone().map_or(Json::Null, Json::String),
                );
            }
            if writes::resume_valid(&row) != Some(true)
                || arabic(&params.fields, None)
                || !rows_valid
            {
                let english_changed = params.fields.iter().any(|(name, value)| {
                    *name == "professional_summary_english" && value.is_some()
                });
                let errors = resume_errors(&row, english_changed, &params.rows, this_month);
                return Ok(refused(errors, &params.caps, json));
            }
            insert_resume(tx, user_id, &params.fields, now).await?
        }
    };
    for row in &params.rows {
        insert_row(tx, id, row, now).await?;
    }
    let row = read_row(tx, user_id, id).await?.ok_or("the saved row")?;
    Ok(Outcome::Saved(Saved {
        id,
        row,
        leading,
        created,
    }))
}

/// `stale_draft?` for the final save: the locked row (`row_to_json`) newer than the builder's
/// `base_updated_at`, as `save_draft` answers it.
fn stale(row: &str, base: Stamp) -> Result<Option<Outcome>, String> {
    let Json::Object(row) = serde_json::from_str::<Json>(row).map_err(|e| e.to_string())? else {
        return Err("a row that is not an object".into());
    };
    let updated_at = row
        .get("updated_at")
        .and_then(Json::as_str)
        .and_then(Stamp::from_row)
        .ok_or("updated_at")?;
    if updated_at.floor_micros() <= base {
        return Ok(None);
    }
    let saved_at = resume_drafts::saved_at(row.get("draft_data"));
    Ok(Some(Outcome::Stale {
        updated_at,
        saved_at,
    }))
}

/// What `save` leaves: the résumé's id, its row, and the attributes `as_json` prints first.
struct Saved {
    id: i64,
    row: String,
    leading: Vec<&'static str>,
    /// `resume_created` is tracked: a create, or a draft's finish.
    created: bool,
}

/// The attributes a found record's `as_json` prints before the rest (in column order): Active
/// Record keeps a loaded row's attributes in the order they were first written or checked, and
/// adds the others when it serializes them. `find` through `current_user.resumes` sets `user_id`;
/// `set_resume` writes the summary; `assign_attributes` the permitted fields in the order given;
/// `finish_resume` `is_draft`; the Arabic check reads `professional_summary_english_changed?`;
/// then `save` reads `id`.
fn leading_keys(params: &Params, from_english: bool, finish: bool) -> Vec<&'static str> {
    let mut keys = vec!["user_id"];
    if from_english {
        keys.push("professional_summary");
    }
    let push = |keys: &mut Vec<&'static str>, key: &'static str| {
        if !keys.contains(&key) {
            keys.push(key);
        }
    };
    for (name, _) in &params.fields {
        push(&mut keys, name);
    }
    if finish {
        push(&mut keys, "is_draft");
    }
    push(&mut keys, "professional_summary_english");
    push(&mut keys, "id");
    keys
}

async fn read_row(
    tx: &mut sqlx::PgConnection,
    user_id: i64,
    id: i64,
) -> Result<Option<String>, String> {
    sqlx::query_scalar::<_, String>(ROW_SQL)
        .bind(user_id)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| e.to_string())
}

/// The résumé's fields after `set_resume` and the assignment, and whether any changed.
struct Assigned {
    fields: Vec<(&'static str, Option<String>)>,
    is_draft: bool,
    was_draft: bool,
    changed: bool,
    /// `set_resume` wrote the English summary into the summary.
    from_english: bool,
}

/// `set_resume`, then `assign_attributes(resume_params)` (and `is_draft = false` for
/// `finish_resume`) on the stored row: the assignment, the attributes the model validates, and
/// the stored English summary. `None` when Rust cannot read the row.
fn assign(
    row: &str,
    params: &Params,
    finish: bool,
) -> Option<(Assigned, Map<String, Json>, Option<String>)> {
    let Json::Object(mut stored) = serde_json::from_str::<Json>(row).ok()? else {
        return None;
    };
    let text = |row: &Map<String, Json>, name: &str| -> Option<Option<String>> {
        match row.get(name) {
            None | Some(Json::Null) => Some(None),
            Some(Json::String(text)) => Some(Some(text.clone())),
            Some(_) => None,
        }
    };
    let mut before = Vec::with_capacity(RESUME_FIELDS.len());
    for name in RESUME_FIELDS {
        before.push((name, text(&stored, name)?));
    }
    let was_draft = match stored.get("is_draft") {
        Some(Json::Bool(draft)) => *draft,
        _ => return None,
    };
    let mut after = before.clone();
    // `set_resume`: the English summary, when `present?`, in place of the summary.
    let english = after[6].1.clone();
    let from_english = resume_show::present(english.as_deref()).is_some();
    if from_english {
        after[5].1 = english;
    }
    for (name, value) in &params.fields {
        if let Some(slot) = after.iter_mut().find(|(n, _)| n == name) {
            slot.1 = value.clone();
        }
    }
    let is_draft = if finish { false } else { was_draft };
    let changed = after != before || is_draft != was_draft;
    for (name, value) in &after {
        stored.insert(
            (*name).into(),
            value.clone().map_or(Json::Null, Json::String),
        );
    }
    let english_before = before[6].1.clone();
    let assigned = Assigned {
        fields: after,
        is_draft,
        was_draft,
        changed,
        from_english,
    };
    Some((assigned, stored, english_before))
}

/// The English summary's `format: { without: ArabicText::PATTERN }`, checked when it changed.
fn arabic(fields: &[(&str, Option<String>)], stored: Option<&str>) -> bool {
    fields.iter().any(|(name, value)| {
        *name == "professional_summary_english"
            && value.as_deref() != stored
            && value.as_deref().is_some_and(has_arabic)
    })
}

/// `ArabicText::PATTERN`: `/[؀-ۿݐ-ݿࢠ-ࣿﭐ-﷿ﹰ-﻿]/`.
pub(crate) fn has_arabic(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(c,
            '\u{0600}'..='\u{06FF}'
            | '\u{0750}'..='\u{077F}'
            | '\u{08A0}'..='\u{08FF}'
            | '\u{FB50}'..='\u{FDFF}'
            | '\u{FE70}'..='\u{FEFF}')
    })
}

async fn update_row(
    tx: &mut sqlx::PgConnection,
    id: i64,
    assigned: &Assigned,
    now: Stamp,
) -> Result<(), String> {
    let fields = &assigned.fields;
    let sets: Vec<String> = fields
        .iter()
        .enumerate()
        .map(|(i, (name, _))| format!("\"{name}\" = ${}", i + 1))
        .collect();
    let n = fields.len();
    let sql = format!(
        "UPDATE \"resumes\" SET {}, \"is_draft\" = ${}, \"updated_at\" = ${}::timestamp \
         WHERE \"resumes\".\"id\" = ${}",
        sets.join(", "),
        n + 1,
        n + 2,
        n + 3
    );
    let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
    for (_, value) in fields {
        query = query.bind(value.clone());
    }
    query
        .bind(assigned.is_draft)
        .bind(now.column())
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

async fn insert_resume(
    tx: &mut sqlx::PgConnection,
    user_id: i64,
    fields: &[(&'static str, Option<String>)],
    now: Stamp,
) -> Result<i64, String> {
    let names: Vec<String> = fields
        .iter()
        .map(|(name, _)| format!("\"{name}\""))
        .collect();
    let n = fields.len();
    let binds: Vec<String> = (1..=n).map(|i| format!("${i}")).collect();
    let (columns, values) = if n == 0 {
        (String::new(), String::new())
    } else {
        (
            format!(", {}", names.join(", ")),
            format!(", {}", binds.join(", ")),
        )
    };
    let sql = format!(
        "INSERT INTO \"resumes\" (\"user_id\", \"created_at\", \"updated_at\"{columns}) \
         VALUES (${}, ${}::timestamp, ${}::timestamp{values}) RETURNING \"id\"",
        n + 1,
        n + 2,
        n + 2
    );
    let mut query = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql));
    for (_, value) in fields {
        query = query.bind(value.clone());
    }
    query
        .bind(user_id)
        .bind(now.column())
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| e.to_string())
}

pub(crate) async fn insert_row(
    tx: &mut sqlx::PgConnection,
    resume_id: i64,
    row: &NewRow,
    now: Stamp,
) -> Result<(), String> {
    let section = &NESTED[row.section];
    let mut cells: Vec<(&str, Cell)> = row.cells.clone();
    if let Some(default) = section.current_default
        && row.boolean("is_current").is_none()
    {
        cells.push(("is_current", Cell::Boolean(Some(default))));
    }
    let mut columns = vec!["\"resume_id\"".to_string()];
    let mut values = vec!["$1".to_string()];
    for (i, (name, _)) in cells.iter().enumerate() {
        columns.push(format!("\"{name}\""));
        values.push(format!("${}", i + 2));
    }
    let stamp = format!("${}::timestamp", cells.len() + 2);
    let sql = format!(
        "INSERT INTO \"{}\" ({}, \"created_at\", \"updated_at\") VALUES ({}, {stamp}, {stamp})",
        section.table,
        columns.join(", "),
        values.join(", "),
    );
    let mut query = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(resume_id);
    for (_, cell) in &cells {
        query = match cell {
            Cell::Text(text) => query.bind(text.clone()),
            Cell::Boolean(value) => query.bind(*value),
        };
    }
    query
        .bind(now.column())
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// A new section row's model validations.
fn row_valid(row: &NewRow, this_month: &str) -> bool {
    let present = |name: &str| !writes::blank(row.text(name));
    match NESTED[row.section].table {
        "work_experiences" => {
            let columns: Vec<(&str, Column)> = ["company", "job_title", "start_date", "end_date"]
                .into_iter()
                .map(|name| {
                    (
                        name,
                        Column {
                            stored: None,
                            assigned: row.text(name).map(str::to_string),
                        },
                    )
                })
                .collect();
            resume_items::experience_valid(&columns, this_month)
                && !row.text("responsibilities").is_some_and(has_arabic)
        }
        "skills" => {
            // `presence: true` on the decoded list: none or empty is blank.
            let names = row.text("skill_names").is_some_and(|names| names != "[]");
            present("category") && names
        }
        "educations" => present("degree") && present("institution") && present("start_date"),
        "certifications" => present("name") && present("organization"),
        "languages" => present("language") && present("proficiency"),
        _ => false,
    }
}

/// `params.require(:resume).permit(...)`, as Rust reads it: `None` when Rails answers otherwise
/// (no `resume` hash, a JSON body ParamsWrapper wraps) or Rust leaves it.
fn resume_params(params: &Map<String, Json>) -> Option<Params> {
    // A JSON body without `resume` is wrapped by ParamsWrapper (with no Rails, by
    // `wrap_parameters`); a form without it is a 400.
    let Some(Json::Object(given)) = params.get("resume") else {
        return None;
    };
    if given.is_empty() {
        return None;
    }
    let mut out = Params::default();
    for (key, value) in given {
        if let Some(name) = RESUME_FIELDS.iter().find(|name| **name == key) {
            if let Some(value) = permitted_text(value)? {
                out.fields.push((name, value));
            }
        } else if let Some(section) = NESTED.iter().position(|n| n.key == key) {
            for item in collection(value)? {
                if let Some(row) = permit_row(section, item)? {
                    if NESTED[section].table == "work_experiences"
                        && let Some(Json::Array(_)) = item.get("responsibilities")
                    {
                        let items = text_list(&item["responsibilities"])?;
                        for message in responsibility_caps(&items) {
                            out.caps
                                .push(("work_experiences.responsibilities", message));
                        }
                    }
                    out.rows.push(row);
                }
            }
        }
    }
    // Rails saves the sections in the model's order, each in the order given.
    out.rows.sort_by_key(|row| row.section);
    Some(out)
}

/// ParamsWrapper for a JSON body with no `resume` key (and no query, whose keys it would not
/// wrap): the body's keys `Resume` has as attributes or nested attributes, under `resume` (the
/// columns `resume_params` does not permit are left out: it drops them).
fn wrap_parameters(params: &mut Map<String, Json>) {
    if params.contains_key("resume") {
        return;
    }
    let wrapped: Map<String, Json> = params
        .iter()
        .filter(|(key, _)| {
            RESUME_FIELDS.contains(&key.as_str()) || NESTED.iter().any(|n| n.key == *key)
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    params.insert("resume".into(), Json::Object(wrapped));
}

/// A scalar key's value as `permit` keeps it and a `string`/`text` column casts it: `Some(None)`
/// when `permit` drops it (a list or a hash). Text or nil (what `text_value` takes), an integer
/// (`to_s`) and `true`/`false` (`"t"`, `"f"`, as `ActiveModel::Type::String` casts them). `None`
/// for a float.
fn permitted_text(value: &Json) -> Option<Option<Option<String>>> {
    match value {
        Json::Array(_) | Json::Object(_) => Some(None),
        Json::Number(n) if n.is_i64() || n.is_u64() => Some(Some(Some(n.to_string()))),
        Json::Number(_) => None,
        Json::Bool(true) => Some(Some(Some("t".into()))),
        Json::Bool(false) => Some(Some(Some("f".into()))),
        other => text_value(other).map(Some),
    }
}

/// A permitted text value: text without NUL (Postgres refuses it), or nil.
fn text_value(value: &Json) -> Option<Option<String>> {
    match value {
        Json::Null => Some(None),
        Json::String(text) if !text.contains('\0') => Some(Some(text.clone())),
        _ => None,
    }
}

/// The rows a `*_attributes` value holds, in order: a list of hashes, or a hash of digit keys
/// (`fields_for`), whose `values` Rails takes in order.
fn collection(value: &Json) -> Option<Vec<&Map<String, Json>>> {
    match value {
        Json::Array(items) => items
            .iter()
            .map(|item| match item {
                Json::Object(fields) => Some(fields),
                _ => None,
            })
            .collect(),
        Json::Object(fields) if !fields.is_empty() => fields
            .iter()
            .map(|(key, item)| match item {
                Json::Object(row)
                    if !key.is_empty()
                        && key.len() <= 18
                        && key.bytes().all(|b| b.is_ascii_digit()) =>
                {
                    Some(row)
                }
                _ => None,
            })
            .collect(),
        _ => None,
    }
}

/// One row's permitted values, cast; `Ok(None)` when `reject_if: :all_blank` drops it.
fn permit_row(section: usize, given: &Map<String, Json>) -> Option<Option<NewRow>> {
    let nested = &NESTED[section];
    let mut cells = Vec::new();
    let mut all_blank = true;
    for (key, value) in given {
        let Some((name, cast)) = nested.fields.iter().find(|(name, _)| *name == key) else {
            continue;
        };
        // What `permit` drops: a list or hash for a scalar key, a scalar for a `key: []`.
        let dropped = match cast {
            Cast::Text | Cast::Boolean => matches!(value, Json::Array(_) | Json::Object(_)),
            Cast::JsonList | Cast::InspectList => !value.is_array(),
        };
        if dropped {
            continue;
        }
        all_blank &= ruby_blank(value);
        let cell = match cast {
            Cast::Text => Cell::Text(permitted_text(value)??),
            Cast::Boolean => Cell::Boolean(boolean(value)?),
            Cast::JsonList => Cell::Text(Some(serde_json::to_string(&text_list(value)?).ok()?)),
            Cast::InspectList => Cell::Text(Some(inspect(&text_list(value)?)?)),
        };
        cells.push((*name, cell));
    }
    if nested.all_blank && all_blank {
        return Some(None);
    }
    Some(Some(NewRow { section, cells }))
}

/// A list of text, as `key: []` permits it.
fn text_list(value: &Json) -> Option<Vec<String>> {
    let Json::Array(items) = value else {
        return None;
    };
    items
        .iter()
        .map(|item| match item {
            Json::String(text) if !text.contains('\0') => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// `ActiveModel::Type::Boolean#cast`: `""` is nil, `FALSE_VALUES` false, anything else true.
pub(crate) fn boolean(value: &Json) -> Option<Option<bool>> {
    const FALSE_VALUES: [&str; 8] = ["0", "f", "F", "false", "FALSE", "off", "OFF", ""];
    match value {
        Json::Null => Some(None),
        Json::Bool(value) => Some(Some(*value)),
        Json::Number(n) => Some(Some(n.as_i64()? != 0)),
        Json::String(text) if text.is_empty() => Some(None),
        Json::String(text) => Some(Some(!FALSE_VALUES.contains(&text.as_str()))),
        _ => None,
    }
}

/// Ruby's `blank?` on a permitted value.
fn ruby_blank(value: &Json) -> bool {
    match value {
        Json::Null | Json::Bool(false) => true,
        Json::Bool(true) | Json::Number(_) => false,
        Json::String(text) => writes::blank(Some(text)),
        Json::Array(items) => items.is_empty(),
        Json::Object(fields) => fields.is_empty(),
    }
}

/// `Array#to_s` (`inspect`) of a list of UTF-8 text, as Ruby 3.3 prints it with UTF-8 as the
/// default external encoding (Rails sets it): items joined with `", "`, each as `String#inspect`
/// prints it. Always `Some` (the callers' `?` predates it).
pub(crate) fn inspect(items: &[String]) -> Option<String> {
    let mut out = String::from("[");
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        push_inspected(&mut out, item);
    }
    out.push(']');
    Some(out)
}

/// `String#inspect` of UTF-8 text: `"` and `\` escaped, `#` before `{`, `$` or `@` escaped, the
/// C escapes (`\n \r \t \f \v \b \a \e`), a character Onigmo does not call printable as
/// `\uXXXX` (`\u{X}` past the BMP), everything else as it is.
pub(crate) fn push_inspected(out: &mut String, text: &str) {
    out.push('"');
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{0c}' => out.push_str("\\f"),
            '\u{0b}' => out.push_str("\\v"),
            '\u{08}' => out.push_str("\\b"),
            '\u{07}' => out.push_str("\\a"),
            '\u{1b}' => out.push_str("\\e"),
            '#' if matches!(chars.peek(), Some('{' | '$' | '@')) => out.push_str("\\#"),
            c if printable(c) => out.push(c),
            c if u32::from(c) < 0x10000 => out.push_str(&format!("\\u{:04X}", u32::from(c))),
            c => out.push_str(&format!("\\u{{{:X}}}", u32::from(c))),
        }
    }
    out.push('"');
}

/// Onigmo's `[[:print:]]` for Unicode 15.0 (Ruby 3.3): every character but controls (Cc),
/// unassigned ones and noncharacters (Cn), and the line and paragraph separators (Zl, Zp).
/// Format characters (Cf: ZWJ, U+200F, the soft hyphen, the BOM) and private use print as they are.
fn printable(c: char) -> bool {
    static NOT_PRINTABLE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^[\p{Cc}\p{Cn}\p{Zl}\p{Zp}]$").expect("a valid class")
    });
    if c.is_ascii() {
        return (' '..='~').contains(&c);
    }
    let code = u32::from(c);
    if UNICODE_16
        .binary_search_by(|(from, to)| {
            if *to < code {
                std::cmp::Ordering::Less
            } else if *from > code {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
    {
        return false;
    }
    let mut buf = [0; 4];
    !NOT_PRINTABLE.is_match(c.encode_utf8(&mut buf))
}

/// The characters Unicode 16.0 assigned (the `regex` crate's tables): unassigned in Ruby 3.3's
/// Unicode 15.0, so `inspect` escapes them.
const UNICODE_16: [(u32, u32); 50] = [
    (0x897, 0x897),
    (0x1B4E, 0x1B4F),
    (0x1B7F, 0x1B7F),
    (0x1C89, 0x1C8A),
    (0x2427, 0x2429),
    (0x2FFC, 0x2FFF),
    (0x31E4, 0x31E5),
    (0x31EF, 0x31EF),
    (0xA7CB, 0xA7CD),
    (0xA7DA, 0xA7DC),
    (0x105C0, 0x105F3),
    (0x10D40, 0x10D65),
    (0x10D69, 0x10D85),
    (0x10D8E, 0x10D8F),
    (0x10EC2, 0x10EC4),
    (0x10EFC, 0x10EFC),
    (0x11380, 0x11389),
    (0x1138B, 0x1138B),
    (0x1138E, 0x1138E),
    (0x11390, 0x113B5),
    (0x113B7, 0x113C0),
    (0x113C2, 0x113C2),
    (0x113C5, 0x113C5),
    (0x113C7, 0x113CA),
    (0x113CC, 0x113D5),
    (0x113D7, 0x113D8),
    (0x113E1, 0x113E2),
    (0x116D0, 0x116E3),
    (0x11BC0, 0x11BE1),
    (0x11BF0, 0x11BF9),
    (0x11F5A, 0x11F5A),
    (0x13460, 0x143FA),
    (0x16100, 0x16139),
    (0x16D40, 0x16D79),
    (0x18CFF, 0x18CFF),
    (0x1CC00, 0x1CCF9),
    (0x1CD00, 0x1CEB3),
    (0x1E5D0, 0x1E5FA),
    (0x1E5FF, 0x1E5FF),
    (0x1F8B2, 0x1F8BB),
    (0x1F8C0, 0x1F8C1),
    (0x1FA89, 0x1FA89),
    (0x1FA8F, 0x1FA8F),
    (0x1FABE, 0x1FABE),
    (0x1FAC6, 0x1FAC6),
    (0x1FADC, 0x1FADC),
    (0x1FADF, 0x1FADF),
    (0x1FAE9, 0x1FAE9),
    (0x1FBCB, 0x1FBEF),
    (0x2EBF0, 0x2EE5D),
];

/// `ResumeDraftSync.sync!`'s reading of a draft (`draft_data`), without its writes: the header
/// `pick`ed, and the section rows it would `create!` (in `sync!`'s order, each list as given),
/// cast as their columns cast them. A draft that is not a hash syncs nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DraftSync {
    /// `complete_name`, `email`, `phone_number`, `city`, `country`, the two summaries.
    pub(crate) header: [Option<String>; 7],
    pub(crate) rows: Vec<NewRow>,
}

pub(crate) fn draft_sync(draft: &Json) -> DraftSync {
    let Json::Object(data) = draft else {
        return DraftSync::default();
    };
    // `pick`: the first `present?` value, as its string column casts it.
    let pick = |keys: &[&str]| -> Option<String> {
        keys.iter()
            .filter_map(|key| data.get(*key))
            .find(|value| !ruby_blank(value))
            .and_then(string_cast)
    };
    let header = [
        pick(&["complete_name"]),
        pick(&["email"]),
        pick(&["phone_number"]),
        pick(&["city"]),
        pick(&["country"]),
        pick(&["professional_summary", "professional_summary_english"]),
        pick(&["professional_summary_english", "professional_summary"]),
    ];
    // `sync!`'s order: work experiences, educations, skills, certifications, languages; each
    // with `NESTED`'s index and the keys `meaningful_entry?` requires.
    let sections: [(&str, usize, &[&str]); 5] = [
        (
            "work_experience",
            0,
            &["job_title", "company", "start_date"],
        ),
        ("education", 2, &["degree", "institution", "start_date"]),
        ("skills", 1, &[]),
        ("certifications", 3, &["name", "organization"]),
        ("languages", 4, &["language", "proficiency"]),
    ];
    let mut rows = Vec::new();
    for (key, section, required) in sections {
        for item in draft_collection(data.get(key)) {
            let Json::Object(item) = item else {
                continue;
            };
            let read = |name: &str| item.get(name).unwrap_or(&Json::Null);
            let text = |name: &'static str| (name, Cell::Text(string_cast(read(name))));
            let is_current = || {
                let value = boolean(read("is_current")).unwrap_or(Some(true));
                ("is_current", Cell::Boolean(value))
            };
            // `Array(value).map(&:to_s).map(&:strip).reject(&:blank?)`.
            let list = |name: &str| -> Vec<String> {
                ruby_array(read(name))
                    .iter()
                    .map(|item| ruby_strip(&ruby_to_s(item)).to_string())
                    .filter(|item| !writes::blank(Some(item)))
                    .collect()
            };
            if key == "skills" {
                let category = ruby_strip(&ruby_to_s(read("category"))).to_string();
                let names = list("skill_names");
                if writes::blank(Some(&category)) || names.is_empty() {
                    continue;
                }
                let names = serde_json::to_string(&names).unwrap_or_else(|_| "[]".into());
                rows.push(NewRow {
                    section,
                    cells: vec![
                        ("category", Cell::Text(Some(category))),
                        ("skill_names", Cell::Text(Some(names))),
                    ],
                });
                continue;
            }
            // `meaningful_entry?`: every required key's `to_s.strip` present.
            if !required
                .iter()
                .all(|name| !writes::blank(Some(ruby_strip(&ruby_to_s(read(name))))))
            {
                continue;
            }
            let cells = match section {
                0 => vec![
                    text("job_title"),
                    text("company"),
                    text("start_date"),
                    text("end_date"),
                    is_current(),
                    (
                        "responsibilities",
                        Cell::Text(inspect(&list("responsibilities"))),
                    ),
                ],
                2 => vec![
                    text("degree"),
                    text("institution"),
                    text("start_date"),
                    text("end_date"),
                    text("gpa"),
                    is_current(),
                ],
                3 => vec![text("name"), text("organization"), text("date")],
                _ => vec![text("language"), text("proficiency")],
            };
            rows.push(NewRow { section, cells });
        }
    }
    DraftSync { header, rows }
}

/// `parse_collection`: text through `JSON.parse` (a parse error is none), then `Array(...)`.
pub(crate) fn draft_collection(value: Option<&Json>) -> Vec<Json> {
    match value {
        Some(Json::String(text)) => match serde_json::from_str::<Json>(text) {
            Ok(parsed) => ruby_array(&parsed),
            Err(_) => Vec::new(),
        },
        Some(other) => ruby_array(other),
        None => Vec::new(),
    }
}

/// `Kernel#Array`: nil is none, a list itself, a hash its pairs, anything else one item.
fn ruby_array(value: &Json) -> Vec<Json> {
    match value {
        Json::Null => Vec::new(),
        Json::Array(items) => items.clone(),
        Json::Object(fields) => fields
            .iter()
            .map(|(k, v)| Json::Array(vec![Json::String(k.clone()), v.clone()]))
            .collect(),
        other => vec![other.clone()],
    }
}

/// `ActiveModel::Type::String#cast` of a decoded JSON value: nil, `"t"`/`"f"`, else `to_s`.
fn string_cast(value: &Json) -> Option<String> {
    match value {
        Json::Null => None,
        Json::Bool(true) => Some("t".into()),
        Json::Bool(false) => Some("f".into()),
        other => Some(ruby_to_s(other)),
    }
}

/// Ruby 3.3's `to_s` of a decoded JSON value (`inspect` for a list or a hash).
pub(crate) fn ruby_to_s(value: &Json) -> String {
    match value {
        Json::String(text) => text.clone(),
        Json::Null => String::new(),
        other => ruby_inspect(other),
    }
}

/// Ruby 3.3's `inspect` of a decoded JSON value.
fn ruby_inspect(value: &Json) -> String {
    match value {
        Json::Null => "nil".into(),
        Json::Bool(flag) => flag.to_string(),
        Json::Number(n) => n.to_string(),
        Json::String(text) => {
            let mut out = String::new();
            push_inspected(&mut out, text);
            out
        }
        Json::Array(items) => {
            let items: Vec<String> = items.iter().map(ruby_inspect).collect();
            format!("[{}]", items.join(", "))
        }
        Json::Object(fields) => {
            let pairs: Vec<String> = fields
                .iter()
                .map(|(k, v)| {
                    let mut key = String::new();
                    push_inspected(&mut key, k);
                    format!("{key}=>{}", ruby_inspect(v))
                })
                .collect();
            format!("{{{}}}", pairs.join(", "))
        }
    }
}

/// `@resume.as_json.merge(...)`: every column, `updated_at` as `iso8601(6)` for `finish_resume`
/// (create keeps `as_json`'s), then the PDF links; the `leading` attributes first.
fn created_json(row: &str, id: i64, finish: bool, leading: &[&str]) -> Result<String, String> {
    let Json::Object(mut row) =
        serde_json::from_str::<Json>(row).map_err(|e| format!("row: {e}"))?
    else {
        return Err("a row that is not an object".into());
    };
    let mut fields = Map::with_capacity(row.len());
    for key in leading {
        let value = row
            .shift_remove(*key)
            .ok_or_else(|| format!("no column {key}"))?;
        fields.insert((*key).to_string(), value);
    }
    fields.extend(row);
    let mut out = Map::with_capacity(fields.len() + 3);
    for (name, value) in fields {
        let kind = RESUME_KINDS
            .iter()
            .find(|(column, _)| *column == name)
            .map(|(_, kind)| *kind)
            .ok_or_else(|| format!("unknown column {name}"))?;
        let value = if finish && name == "updated_at" {
            let text = value.as_str().ok_or("updated_at")?;
            Json::String(Stamp::from_row(text).ok_or("updated_at")?.iso8601(6))
        } else {
            resumes::attribute(kind, value).map_err(|why| format!("{name}: {why}"))?
        };
        out.insert(name, value);
    }
    out.insert(
        "download_url".into(),
        Json::String(format!("/api/export_pdf?resume_id={id}")),
    );
    out.insert(
        "view_url".into(),
        Json::String(format!(
            "/api/export_pdf?resume_id={id}&view_in_browser=true"
        )),
    );
    out.insert("pdf_available".into(), Json::Bool(true));
    Ok(rails_session::as_json_encode(&Json::Object(out)))
}

/// A write to `/resumes/:id` (DELETE to `units::resume_writes`, PATCH and PUT here) or to
/// `/resumes` (POST: create), read once. Either unit may be off (`None`): its requests go to
/// Rails.
pub async fn serve(
    update: Option<Arc<ResumeUpdate>>,
    destroy: Option<Arc<ResumeWrites>>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let path = req.uri().path().to_string();
    let query = req.uri().query().is_some();
    let fullpath = resume_edit::original_fullpath(req.uri());
    let site = match (&update, &destroy) {
        (Some(update), _) => update.site(),
        (None, Some(destroy)) => destroy.site(),
        (None, None) => {
            return original::fallback("resume_update", "unit-off", State(original), req).await;
        }
    };
    let (write, sent) = match writes::read(req, site.keys(), Csrf::SkippedForJson).await {
        Ok(read) => read,
        Err(why) => return (StatusCode::PAYLOAD_TOO_LARGE, why).into_response(),
    };
    if let Some(mut write) = write {
        // ParamsWrapper as Rails runs it, for a body Rust reads apart.
        if write.json_body && !query {
            wrap_parameters(&mut write.params);
        }
        let answer = if path == "/resumes" {
            match (&update, &write.method) {
                (Some(update), &Method::POST) => {
                    update.answer(write, Action::Create, fullpath).await
                }
                _ => None,
            }
        } else {
            match (&write.method, &update, &destroy) {
                (&Method::DELETE, _, Some(destroy)) => destroy.answer(write, &path).await,
                (&Method::PATCH | &Method::PUT, Some(update), _) => match resume_show::route(&path)
                {
                    Some((id, false)) => update.answer(write, Action::Update(id), fullpath).await,
                    _ => None,
                },
                _ => None,
            }
        };
        if let Some(response) = answer {
            return response;
        }
    }
    original::fallback(
        "resume_update",
        "declined",
        State(original),
        sent.into_request(),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::Path;

    fn params(value: Json) -> Option<Params> {
        let Json::Object(map) = json!({ "resume": value }) else {
            unreachable!()
        };
        resume_params(&map)
    }

    #[test]
    fn wraps_a_json_body_as_params_wrapper() {
        let mut given = json!({ "city": "Dammam", "skills_attributes": [], "x": 1 })
            .as_object()
            .cloned()
            .expect("an object");
        wrap_parameters(&mut given);
        assert_eq!(
            given.get("resume"),
            Some(&json!({ "city": "Dammam", "skills_attributes": [] }))
        );
        let mut wrapped = json!({ "resume": { "city": "A" }, "city": "B" })
            .as_object()
            .cloned()
            .expect("an object");
        wrap_parameters(&mut wrapped);
        assert_eq!(wrapped.get("resume"), Some(&json!({ "city": "A" })));
    }

    #[test]
    fn prints_lists_as_array_to_s_does() {
        let list =
            |items: &[&str]| inspect(&items.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(list(&[]), Some("[]".into()));
        assert_eq!(
            list(&["a\"b\\c", "#x", "#{y", "#$a", "#@a", "#"]),
            Some(r##"["a\"b\\c", "#x", "\#{y", "\#$a", "\#@a", "#"]"##.into())
        );
        assert_eq!(
            list(&["", " ", "~`!@$%^&*()_+-=[]{}|;:',.<>/?"]),
            Some(r#"["", " ", "~`!@$%^&*()_+-=[]{}|;:',.<>/?"]"#.into())
        );
        assert_eq!(list(&["caf\u{e9}"]), Some("[\"caf\u{e9}\"]".into()));
        assert_eq!(
            list(&["caf\u{e9}", "أ"]),
            Some("[\"caf\u{e9}\", \"أ\"]".into())
        );
    }

    /// Each character as Ruby 3.3 (`LANG=C.UTF-8 ruby -e 'puts [c].to_s'`) prints it.
    #[test]
    fn inspects_every_character_as_ruby() {
        let cases: [(&str, &str); 26] = [
            ("a\nb", r#""a\nb""#),
            ("\t\r", r#""\t\r""#),
            ("\u{0c}\u{0b}\u{08}\u{07}", r#""\f\v\b\a""#),
            ("\u{1b}", r#""\e""#),
            ("\0", r#""\u0000""#),
            ("\u{01}", r#""\u0001""#),
            ("\u{7f}", r#""\u007F""#),
            ("\u{85}", r#""\u0085""#),
            ("\u{2028}", r#""\u2028""#),
            ("\u{2029}", r#""\u2029""#),
            ("\u{378}", r#""\u0378""#),
            ("\u{d7ff}", r#""\uD7FF""#),
            ("\u{10ffff}", r#""\u{10FFFF}""#),
            ("\u{897}", r#""\u0897""#),
            // Format characters, spaces, private use and emoji print as they are.
            ("\u{200f}", "\"\u{200f}\""),
            ("\u{ad}", "\"\u{ad}\""),
            ("\u{feff}", "\"\u{feff}\""),
            ("a\u{200d}b", "\"a\u{200d}b\""),
            ("\u{a0}\u{3000}", "\"\u{a0}\u{3000}\""),
            ("\u{e000}", "\"\u{e000}\""),
            ("\u{1f600}", "\"\u{1f600}\""),
            ("\u{e0001}", "\"\u{e0001}\""),
            ("a\u{301}", "\"a\u{301}\""),
            ("#{x} #$ #@ #", r#""\#{x} \#$ \#@ #""#),
            ("\"\\", r#""\"\\""#),
            (
                "\u{1f468}\u{200d}\u{1f469}",
                "\"\u{1f468}\u{200d}\u{1f469}\"",
            ),
        ];
        for (given, printed) in cases {
            assert_eq!(
                inspect(&[given.to_string()]),
                Some(format!("[{printed}]")),
                "{given:?}"
            );
        }
    }

    #[test]
    fn reads_a_draft_as_resume_draft_sync() {
        let draft = json!({
            "complete_name": "Sara",
            "city": "  ",
            "phone_number": 5,
            "professional_summary_english": "English",
            "work_experience": "[{\"job_title\": \"Dev\", \"company\": \"Co\", \"start_date\": \"2020-01\", \"is_current\": \"1\", \"responsibilities\": [\" Led \", \"\", \"a\\nb\"]}, {\"job_title\": \"\", \"company\": \"X\", \"start_date\": \"2021\"}]",
            "education": [
                { "degree": "BSc", "institution": "Uni", "start_date": "2010" },
                { "qualification": "Diploma", "school": "Old School" },
                "not a hash"
            ],
            "skills": "[{\"category\": \" Tools \", \"skill_names\": [\" Go\", \" \"]}, {\"category\": \"Empty\", \"skill_names\": [\" \"]}]",
            "certifications": "{bad",
            "languages": { "language": "Arabic" }
        });
        let synced = draft_sync(&draft);
        assert_eq!(
            synced.header,
            [
                Some("Sara".into()),
                None,
                Some("5".into()),
                None,
                None,
                Some("English".into()),
                Some("English".into())
            ]
        );
        let tables: Vec<&str> = synced
            .rows
            .iter()
            .map(|r| NESTED[r.section].table)
            .collect();
        assert_eq!(tables, ["work_experiences", "educations", "skills"]);
        let work = &synced.rows[0];
        assert_eq!(work.text("job_title"), Some("Dev"));
        assert_eq!(work.boolean("is_current"), Some(Some(true)));
        assert_eq!(work.text("responsibilities"), Some(r#"["Led", "a\nb"]"#));
        assert_eq!(synced.rows[1].text("degree"), Some("BSc"));
        assert_eq!(synced.rows[2].text("category"), Some("Tools"));
        assert_eq!(synced.rows[2].text("skill_names"), Some(r#"["Go"]"#));
        assert_eq!(draft_sync(&json!([1])), DraftSync::default());
        assert_eq!(ruby_to_s(&Json::Null), "");
        assert_eq!(
            ruby_to_s(&json!([null, "a\"", {"k": 1}, true])),
            r#"[nil, "a\"", {"k"=>1}, true]"#
        );
    }

    #[test]
    fn caps_responsibilities_in_the_final_save() {
        let long = "x".repeat(RESPONSIBILITY_MAX + 1);
        let read = params(json!({"work_experiences_attributes": [
            {"job_title": "Dev", "company": "Co", "start_date": "2020-01",
             "responsibilities": [long]}
        ]}))
        .expect("read");
        assert_eq!(
            read.caps,
            [(
                "work_experiences.responsibilities",
                "is too long (maximum is 1000 characters)".to_string()
            )]
        );
        let many = vec!["x"; RESPONSIBILITIES_MAX + 1];
        let read = params(json!({"work_experiences_attributes": [
            {"job_title": "Dev", "company": "Co", "start_date": "2020-01",
             "responsibilities": many}
        ]}))
        .expect("read");
        assert_eq!(read.caps[0].1, "is too long (maximum is 30 items)");
        let Outcome::Invalid(body) = refused(None, &read.caps, true) else {
            panic!("a 422");
        };
        assert_eq!(
            body,
            json!({"errors": {"work_experiences.responsibilities": [
                "is too long (maximum is 30 items)"
            ]}})
        );
        assert!(matches!(refused(None, &[], true), Outcome::Rails));
        let fine = params(json!({"work_experiences_attributes": [
            {"job_title": "Dev", "company": "Co", "start_date": "2020-01",
             "responsibilities": vec!["x"; RESPONSIBILITIES_MAX]}
        ]}))
        .expect("read");
        assert!(fine.caps.is_empty());
    }

    /// Against the seeded database, when `RAILS_SESSION_TEST_DATABASE_URL` names one: the final
    /// save based on an older `updated_at` answers 409 and writes nothing; a current one saves.
    #[tokio::test]
    async fn the_final_save_refuses_a_stale_tab() {
        let Ok(url) = std::env::var("RAILS_SESSION_TEST_DATABASE_URL") else {
            eprintln!("RAILS_SESSION_TEST_DATABASE_URL not set: skipped");
            return;
        };
        let pool = PgPool::connect(&url).await.expect("the test database");
        let mut tx = pool.begin().await.expect("a transaction");
        let user: i64 = sqlx::query_scalar(
            "INSERT INTO users (email, created_at, updated_at) \
             VALUES ('stale-tab-' || gen_random_uuid() || '@example.com', now(), now()) RETURNING id",
        )
        .fetch_one(&mut *tx)
        .await
        .expect("a user");
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO resumes (user_id, complete_name, email, is_draft, draft_data, \
             created_at, updated_at) VALUES ($1, 'Sara', 's@example.com', TRUE, \
             '{\"saved_at\": \"2026-12-29T10:00:00Z\"}', now(), '2026-12-29 10:00:05.123456') \
             RETURNING id",
        )
        .bind(user)
        .fetch_one(&mut *tx)
        .await
        .expect("a résumé");
        let given =
            params(json!({"complete_name": "Other", "email": "s@example.com"})).expect("read");
        let now = Stamp::now();
        let old = Stamp::parse_iso8601("2026-12-29T10:00:00.000000Z");
        let outcome = save(
            &mut tx,
            user,
            Action::Update(id),
            true,
            false,
            true,
            old,
            &given,
            now,
        )
        .await
        .expect("saved");
        let Outcome::Stale {
            updated_at,
            saved_at,
        } = outcome
        else {
            panic!("a 409");
        };
        assert_eq!(updated_at.iso8601(6), "2026-12-29T10:00:05.123456Z");
        assert_eq!(saved_at, json!("2026-12-29T10:00:00Z"));
        let name: String = sqlx::query_scalar("SELECT complete_name FROM resumes WHERE id = $1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .expect("the row");
        assert_eq!(name, "Sara");
        let current = Stamp::parse_iso8601("2026-12-29T10:00:05.123456Z");
        let outcome = save(
            &mut tx,
            user,
            Action::Update(id),
            true,
            false,
            true,
            current,
            &given,
            now,
        )
        .await
        .expect("saved");
        assert!(matches!(outcome, Outcome::Saved(_)));
        tx.rollback().await.expect("rolled back");
    }

    #[test]
    fn casts_booleans_as_active_model_does() {
        assert_eq!(boolean(&json!("")), Some(None));
        assert_eq!(boolean(&json!(null)), Some(None));
        for f in ["0", "f", "F", "false", "FALSE", "off", "OFF"] {
            assert_eq!(boolean(&json!(f)), Some(Some(false)), "{f}");
        }
        for t in ["1", "true", "no", " ", "False"] {
            assert_eq!(boolean(&json!(t)), Some(Some(true)), "{t}");
        }
        assert_eq!(boolean(&json!(0)), Some(Some(false)));
        assert_eq!(boolean(&json!(2)), Some(Some(true)));
        assert_eq!(boolean(&json!([])), None);
    }

    #[test]
    fn permits_as_resume_params_does() {
        let read = params(json!({
            "complete_name": "Sara",
            "title": "dropped",
            "work_experiences_attributes": [
                {"job_title": "Dev", "company": "Co", "start_date": "2020-01", "is_current": false,
                 "responsibilities": ["Led \"x\""], "id": 5, "_destroy": "1"}
            ],
            "educations_attributes": [
                {"degree": "", "institution": " ", "start_date": "", "is_current": false},
                {"degree": "BSc", "institution": "U", "start_date": "2010"}
            ],
            "skills_attributes": {"1": {"category": "Tech", "skill_names": ["Go", "Rust"]}},
        }))
        .expect("read");
        assert_eq!(read.fields, vec![("complete_name", Some("Sara".into()))]);
        let tables: Vec<&str> = read.rows.iter().map(|r| NESTED[r.section].table).collect();
        assert_eq!(tables, ["work_experiences", "skills", "educations"]);
        assert_eq!(
            read.rows[0].text("responsibilities"),
            Some(r#"["Led \"x\""]"#)
        );
        assert_eq!(read.rows[0].boolean("is_current"), Some(Some(false)));
        assert_eq!(read.rows[1].text("skill_names"), Some(r#"["Go","Rust"]"#));
        assert_eq!(read.rows[2].text("degree"), Some("BSc"));
        // Not read: no hash, an empty one, a mixed hash. A list for a text field is dropped, as
        // `permit` drops it.
        assert_eq!(params(json!("x")), None);
        assert_eq!(params(json!({})), None);
        assert_eq!(
            params(json!({"city": ["x"]})),
            Some(Params {
                fields: vec![],
                rows: vec![],
                caps: vec![]
            })
        );
        assert_eq!(params(json!({"languages_attributes": {"a": {}}})), None);
        assert_eq!(params(json!({"languages_attributes": [1]})), None);
    }

    #[test]
    fn validates_new_rows_as_the_models_do() {
        let row = |value: Json| {
            params(value)
                .expect("read")
                .rows
                .into_iter()
                .next()
                .expect("a row")
        };
        let valid = |value: Json| row_valid(&row(value), "2026-12");
        assert!(valid(json!({"work_experiences_attributes": [
            {"job_title": "Dev", "company": "Co", "start_date": "2020-01"}]})));
        assert!(!valid(json!({"work_experiences_attributes": [
            {"job_title": "Dev", "company": "Co", "start_date": "2027-01"}]})));
        assert!(!valid(json!({"work_experiences_attributes": [
            {"job_title": "D", "company": "Co", "start_date": "2020-01"}]})));
        assert!(valid(
            json!({"skills_attributes": [{"category": "T", "skill_names": [""]}]})
        ));
        assert!(!valid(
            json!({"skills_attributes": [{"category": "T", "skill_names": []}]})
        ));
        assert!(!valid(
            json!({"skills_attributes": [{"category": " ", "skill_names": ["Go"]}]})
        ));
        assert!(!valid(
            json!({"educations_attributes": [{"degree": "BSc"}]})
        ));
        assert!(valid(
            json!({"certifications_attributes": [{"name": "A", "organization": "B"}]})
        ));
        assert!(!valid(
            json!({"languages_attributes": [{"language": "Arabic"}]})
        ));
    }

    #[test]
    fn assigns_after_set_resume() {
        let row = json!({
            "id": 1, "user_id": 2, "title": null, "target_position": null, "summary": null,
            "ats_score": null, "complete_name": "Sara", "email": "s@x.test", "phone_number": null,
            "city": null, "country": null, "professional_summary": "ملخص",
            "professional_summary_english": "Summary", "is_draft": true,
        })
        .to_string();
        let none = Params::default();
        let (kept, _, _) = assign(&row, &none, false).expect("valid");
        assert!(
            kept.changed,
            "set_resume puts the English summary in the summary"
        );
        assert_eq!(kept.fields[5].1.as_deref(), Some("Summary"));
        assert!(kept.is_draft);
        let (finished, _, _) = assign(&row, &none, true).expect("valid");
        assert!(!finished.is_draft);
        // What the model refuses: its errors, as `{ errors: }` prints them.
        let arabic = params(json!({"professional_summary_english": "ملخص"})).expect("read");
        let (assigned, attributes, before) = assign(&row, &arabic, false).expect("read");
        let changed = assigned.fields[6].1 != before;
        let errors = resume_errors(&attributes, changed, &[], "2026-12").expect("typed");
        assert_eq!(
            errors.as_json(),
            json!({"errors": {"professional_summary_english": [
                "must be translated to English with AI"
            ]}})
        );
        let bad = params(json!({"email": "nope"})).expect("read");
        let (_, attributes, _) = assign(&row, &bad, false).expect("read");
        let errors = resume_errors(&attributes, false, &[], "2026-12").expect("typed");
        assert_eq!(
            errors.as_json(),
            json!({"errors": {"email": ["is invalid"]}})
        );
    }

    #[test]
    fn orders_a_found_record_as_active_record_does() {
        // Recorded from Rails: a PUT with only `city`, after `set_resume` wrote the summary.
        let put = params(json!({"city": null})).expect("read");
        assert_eq!(
            leading_keys(&put, true, true),
            [
                "user_id",
                "professional_summary",
                "city",
                "is_draft",
                "professional_summary_english",
                "id"
            ]
        );
        let full = params(json!({"complete_name": "A", "professional_summary": "B",
                                 "professional_summary_english": "C"}))
        .expect("read");
        assert_eq!(
            leading_keys(&full, false, true),
            [
                "user_id",
                "complete_name",
                "professional_summary",
                "professional_summary_english",
                "is_draft",
                "id"
            ]
        );
    }

    /// The columns of `resumes`, in order, as the schema's baseline creates them.
    #[test]
    fn the_kinds_follow_the_schema() {
        let schema = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../db/rust_migrate/baseline/primary.sql"),
        )
        .expect("the primary baseline");
        let table = schema
            .split("CREATE TABLE public.resumes (\n")
            .nth(1)
            .and_then(|rest| rest.split("\n);").next())
            .expect("the resumes table");
        let expected: Vec<&str> = table
            .lines()
            .filter_map(|line| line.split_whitespace().next())
            .collect();
        let kinds: Vec<&str> = RESUME_KINDS.iter().map(|(name, _)| *name).collect();
        assert_eq!(kinds, expected);
    }
}
