//! LinkedinImportsController's writes that read no PDF, for a signed-in user (packs/imports):
//! `update` (`PATCH /linkedin-import/:id`, the editor's autosave), `save_to_cv`
//! (`POST /linkedin-import/:id/save-to-cv`) when the import already made its résumé, and
//! `destroy` (`DELETE /linkedin-import/:id`).
//!
//! As Rails answers them:
//! - who: a write `units::writes` reads (session, CSRF token, a JSON or form body), the session's
//!   user as Devise finds it. None of the actions calls `track_event` or the billing code.
//! - the row: `set_linkedin_import` (`current_user.linkedin_imports.find(params[:id])`); none is a
//!   redirect to `/linkedin-import` with the `Import not found` alert, whatever the format.
//! - `update`: `Import not completed` (422 JSON) unless completed; else
//!   `params.require(:parsed_data).permit(...)` (`permit`), and `update` writes `parsed_data`
//!   (`jsonb`) and `updated_at` only when the permitted hash differs from the stored one (Ruby's
//!   `==`, which for JSON with no floats is `jsonb` equality); `{"success":true,...}`. Without
//!   Rails: a missing or blank `parsed_data` is public/400.html (or PublicExceptions' JSON), a
//!   blank `original_filename` the 422 with `errors`, a hash where a list is declared filtered
//!   as Rails does, and a stored float compared as Ruby does. Otherwise Rails answers what Rust
//!   would not read as it does: a missing or blank `parsed_data`, a key such as
//!   `name(1i)` (multiparameter attributes), a hash where a list is declared, a stored value with a
//!   float, a NUL in a string (`jsonb` refuses it), a blank `original_filename` (the validation).
//! - `save_to_cv`: `Import not completed` (422 JSON) unless completed; under the row lock
//!   (`with_lock` reloads), an existing résumé is the answer
//!   (`{"success":true,"resume_id":ID,"redirect_url":"/resumes/ID"}`), else
//!   `create_resume_from_import` makes one from `parsed_data` in the same transaction (the résumé
//!   with `source: "linkedin"`, then each section row with its model's validations) and stores
//!   its id on the import, so a second click returns the same résumé. A record the validations
//!   refuse rolls it all back: `{"success":false,"error":"Validation failed: ..."}` (422), as the
//!   action's `rescue => e` answers.
//! - `destroy`: the row deleted (no callbacks, no dependents), a redirect to `/linkedin-import`
//!   with the `Import deleted` notice.
//!
//! The encrypted `extracted_text` is never read or written: Rails does not write it here either
//! (`update` saves only changed attributes).

use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use axum::body::Bytes;

use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value as Json, json};

use super::html::{self, Format, Site, Visit};
use super::not_found;
use super::resume_errors::resume_errors;
use super::resume_update::{Cell, NewRow};
use super::writes::{self, Csrf, Write};
use crate::effects::pg::{Databases, timestamp};
use crate::original::{self, Original};
use crate::rails_session::{self, PgUsers};

/// The unit's name in the front door's log (`<name> off: <why>` when it cannot load).
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_LINKEDIN_WRITES";

/// `update` and `destroy`; `save-to-cv` shares `/linkedin-import/{id}/{action}` with
/// `units::imports` (its GETs), which `units::router_with` splits by method.
pub const PATHS: [&str; 2] = ["/linkedin-import/{id}", "/linkedin-import/{id}/{action}"];

pub struct LinkedinWrites {
    site: Arc<Site>,
    users: PgUsers,
    db: Databases,
    /// public/400.html (`with_pages`).
    bad_request: Option<Bytes>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    /// `/linkedin-import/:id`: `update` (PATCH) or `destroy` (DELETE), after the method override.
    Member(i64),
    SaveToCv(i64),
}

/// The route Rails matches after Journey squeezes repeated slashes (`//save-to-cv` is
/// `/save-to-cv`, an id), with the id `find` casts it to (`abc` is 0, no row). `None` for a format
/// (`5.json`) or another action.
fn route(path: &str) -> Option<Action> {
    let mut squeezed = String::with_capacity(path.len());
    for c in path.chars() {
        if !(c == '/' && squeezed.ends_with('/')) {
            squeezed.push(c);
        }
    }
    let rest = squeezed.strip_prefix("/linkedin-import/")?;
    let id = |id: &str| {
        (!id.contains('.'))
            .then(|| super::resume_show::record_id(id))
            .flatten()
    };
    match rest.split_once('/') {
        None => Some(Action::Member(id(rest)?)),
        Some((rest, "save-to-cv")) => Some(Action::SaveToCv(id(rest)?)),
        Some(_) => None,
    }
}

/// Whether Rails has the route for the method (after Rack::MethodOverride): a `POST` to the
/// member, say, is its routing 404.
fn routed(action: Action, method: &Method) -> bool {
    matches!(
        (action, method),
        (Action::Member(_), &Method::PATCH | &Method::DELETE)
            | (Action::SaveToCv(_), &Method::POST)
    )
}

/// The columns the actions read.
struct Import {
    status: String,
    original_filename: Option<String>,
    parsed_data: Option<String>,
}

impl LinkedinWrites {
    pub fn new(site: Arc<Site>, users: PgUsers, db: Databases) -> Self {
        Self {
            site,
            users,
            db,
            bad_request: None,
        }
    }

    /// public/400.html under the Rails root, the answer to `ParameterMissing` without Rails.
    pub fn with_pages(mut self, root: &Path) -> Result<Self, String> {
        let path = root.join("public/400.html");
        let page = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        self.bad_request = Some(Bytes::from(page));
        Ok(self)
    }

    async fn answer(&self, mut write: Write, action: Action) -> Option<Response> {
        let (id, update) = match (action, &write.method) {
            (Action::Member(id), &Method::PATCH) => (id, true),
            (Action::Member(id), &Method::DELETE) => (id, false),
            (Action::SaveToCv(id), &Method::POST) => (id, false),
            _ => return None,
        };
        let user = self
            .users
            .session_user(&write.user)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding the user: {why}"))
            .ok()??;
        write.visit.sign_in_as(user.id, &user.locale).await?;
        let pool = self.db.primary();
        let row: Option<(String, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT \"status\", \"original_filename\", \"parsed_data\"::text FROM \
             \"linkedin_imports\" WHERE \"linkedin_imports\".\"user_id\" = $1 AND \
             \"linkedin_imports\".\"id\" = $2 LIMIT 1",
        )
        .bind(user.id)
        .bind(id)
        .fetch_optional(pool)
        .await
        .map_err(|why| eprintln!("front door: {SWITCH}: finding import {id}: {why}"))
        .ok()?;
        let Write {
            mut visit,
            params,
            base_url,
            ..
        } = write;
        let Some((status, original_filename, parsed_data)) = row else {
            visit.set_flash("alert", "Import not found".into());
            return visit.redirect(&self.site, &format!("{base_url}/linkedin-import"));
        };
        let import = Import {
            status,
            original_filename,
            parsed_data,
        };
        match action {
            Action::Member(_) if update => self.update(visit, id, &import, &params).await,
            Action::Member(_) => self.destroy(visit, id, &base_url).await,
            Action::SaveToCv(_) => self.save_to_cv(visit, id, user.id, &import).await,
        }
    }

    async fn update(
        &self,
        visit: Visit,
        id: i64,
        import: &Import,
        params: &Map<String, Json>,
    ) -> Option<Response> {
        if import.status != "completed" {
            return self.json(
                visit,
                &json!({ "success": false, "error": "Import not completed" }),
                StatusCode::UNPROCESSABLE_ENTITY,
            );
        }
        // `require`: present (a non-empty hash here; anything else raises in Rails).
        let given = match params.get("parsed_data") {
            Some(Json::Object(given)) if !given.is_empty() => given,
            // `ParameterMissing`: absent, nil, or blank.
            value if value.is_none_or(json_blank) => {
                return self.bad_request(visit);
            }
            _ => return None,
        };
        let invalid = writes::blank(import.original_filename.as_deref());
        let permitted = permit(given, &PARSED_DATA)?;
        if invalid {
            // The validation, before anything is written.
            return self.json(
                visit,
                &json!({ "success": false, "errors": ["Original filename can't be blank"] }),
                StatusCode::UNPROCESSABLE_ENTITY,
            );
        }
        if has_nul(&permitted) {
            return None;
        }
        let stored = match &import.parsed_data {
            None => Json::Null,
            Some(text) => serde_json::from_str::<Json>(text).ok()?,
        };
        let permitted = Json::Object(permitted);
        // A float the request sends would be written as Ruby prints it.
        if has_float(&permitted) {
            return None;
        }
        if !ruby_eq(&stored, &permitted)? {
            let written = sqlx::query(
                "UPDATE \"linkedin_imports\" SET \"parsed_data\" = $1::jsonb, \"updated_at\" = \
                 $2::timestamp WHERE \"linkedin_imports\".\"id\" = $3",
            )
            .bind(permitted.to_string())
            .bind(timestamp(SystemTime::now()))
            .bind(id)
            .execute(self.db.primary())
            .await;
            if let Err(why) = written {
                // Nothing written: Rails answers (and raises the same).
                eprintln!("front door: {SWITCH}: updating import {id}: {why}");
                return None;
            }
        }
        self.json(
            visit,
            &json!({ "success": true, "message": "CV updated successfully" }),
            StatusCode::OK,
        )
    }

    async fn save_to_cv(
        &self,
        visit: Visit,
        id: i64,
        user_id: i64,
        import: &Import,
    ) -> Option<Response> {
        if import.status != "completed" {
            return self.json(
                visit,
                &json!({ "success": false, "error": "Import not completed" }),
                StatusCode::UNPROCESSABLE_ENTITY,
            );
        }
        let error = match save_resume(self.db.primary(), user_id, id, &this_month()).await {
            Ok(Ok(resume)) => {
                return self.json(
                    visit,
                    &json!({
                        "success": true,
                        "resume_id": resume,
                        "redirect_url": format!("/resumes/{resume}"),
                    }),
                    StatusCode::OK,
                );
            }
            Ok(Err(invalid)) => invalid,
            Err(why) => {
                eprintln!("front door: {SWITCH}: import {id}'s résumé: {why}");
                "The CV could not be created".to_string()
            }
        };
        // `rescue => e`: the message, 422.
        self.json(
            visit,
            &json!({ "success": false, "error": error }),
            StatusCode::UNPROCESSABLE_ENTITY,
        )
    }

    async fn destroy(&self, mut visit: Visit, id: i64, base_url: &str) -> Option<Response> {
        let deleted =
            sqlx::query("DELETE FROM \"linkedin_imports\" WHERE \"linkedin_imports\".\"id\" = $1")
                .bind(id)
                .execute(self.db.primary())
                .await;
        if let Err(why) = deleted {
            eprintln!("front door: {SWITCH}: deleting import {id}: {why}");
            return None;
        }
        visit.set_flash("notice", "Import deleted".into());
        visit.redirect(&self.site, &format!("{base_url}/linkedin-import"))
    }

    /// `ParameterMissing`: public/400.html, or PublicExceptions' JSON.
    fn bad_request(&self, visit: Visit) -> Option<Response> {
        Some(match visit.format {
            Format::Json => not_found::exception(
                StatusCode::BAD_REQUEST,
                not_found::ExceptionFormat::Json,
                false,
                Some(visit.request_id()),
                visit.started(),
            ),
            Format::Html | Format::Any => html::public_exception(
                StatusCode::BAD_REQUEST,
                self.bad_request.as_ref()?,
                false,
                Some(visit.request_id()),
                visit.started(),
            ),
        })
    }

    /// `render json: body, status:` (with the ETag of a 200).
    fn json(&self, visit: Visit, body: &Json, status: StatusCode) -> Option<Response> {
        let body = rails_session::as_json_encode(body);
        if status == StatusCode::OK {
            visit.respond_json(&self.site, body)
        } else {
            visit.respond_json_status(&self.site, body, status)
        }
    }
}

pub async fn serve(
    writes_unit: Arc<LinkedinWrites>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let Some(action) = route(req.uri().path()) else {
        return original::fallback("linkedin_writes", "other-route", State(original), req).await;
    };
    if req.method() == Method::GET || req.method() == Method::HEAD {
        return original::fallback("linkedin_writes", "method", State(original), req).await;
    }
    let (write, sent) = match writes::read(req, writes_unit.site.keys(), Csrf::Always).await {
        Ok(read) => read,
        Err(why) => return (StatusCode::PAYLOAD_TOO_LARGE, why).into_response(),
    };
    if let Some(write) = write {
        if !routed(action, &write.method) {
            return not_found::serve(not_found::pages(), sent.into_request()).await;
        }
        if let Some(response) = writes_unit.answer(write, action).await {
            return response;
        }
    }
    original::fallback(
        "linkedin_writes",
        "declined",
        State(original),
        sent.into_request(),
    )
    .await
}

/// A declared key's filter in `parsed_data_params`.
enum Filter {
    /// `:name`: a permitted scalar.
    Scalar,
    /// `name: []`: a list of permitted scalars.
    Scalars,
    /// `name: [ ... ]`: a list of hashes, each permitted with the inner filters.
    Hashes(&'static [(&'static str, Filter)]),
}

const WORK_EXPERIENCE: [(&str, Filter); 6] = [
    ("job_title", Filter::Scalar),
    ("company", Filter::Scalar),
    ("start_date", Filter::Scalar),
    ("end_date", Filter::Scalar),
    ("is_current", Filter::Scalar),
    ("responsibilities", Filter::Scalars),
];
const EDUCATION: [(&str, Filter); 6] = [
    ("degree", Filter::Scalar),
    ("institution", Filter::Scalar),
    ("start_date", Filter::Scalar),
    ("end_date", Filter::Scalar),
    ("gpa", Filter::Scalar),
    ("is_current", Filter::Scalar),
];
const SKILL: [(&str, Filter); 2] = [
    ("category", Filter::Scalar),
    ("skill_names", Filter::Scalars),
];
const CERTIFICATION: [(&str, Filter); 3] = [
    ("name", Filter::Scalar),
    ("organization", Filter::Scalar),
    ("date", Filter::Scalar),
];
const LANGUAGE: [(&str, Filter); 2] = [
    ("language", Filter::Scalar),
    ("proficiency", Filter::Scalar),
];

/// `parsed_data_params`' filters, in its order.
const PARSED_DATA: [(&str, Filter); 11] = [
    ("complete_name", Filter::Scalar),
    ("email", Filter::Scalar),
    ("phone_number", Filter::Scalar),
    ("city", Filter::Scalar),
    ("country", Filter::Scalar),
    ("professional_summary", Filter::Scalar),
    ("work_experiences", Filter::Hashes(&WORK_EXPERIENCE)),
    ("educations", Filter::Hashes(&EDUCATION)),
    ("skills", Filter::Hashes(&SKILL)),
    ("certifications", Filter::Hashes(&CERTIFICATION)),
    ("languages", Filter::Hashes(&LANGUAGE)),
];

/// `parsed_data_params`' filters as Rust reads them with Rails behind the door.
/// `permit` (actionpack 8.1, `explicit_arrays: false`) for JSON parameters. `None` where Rust
/// would not filter as Rails does: a multiparameter key (`name(1i)`). A hash where a list of
/// hashes is declared is filtered as Rails filters it: its `fields_for` style entries, or the
/// hash itself.
fn permit(given: &Map<String, Json>, filters: &[(&str, Filter)]) -> Option<Map<String, Json>> {
    if given.keys().any(|key| multiparameter(key)) {
        return None;
    }
    let mut out = Map::new();
    for (name, filter) in filters {
        let Some(value) = given.get(*name) else {
            continue;
        };
        match filter {
            // `permitted_scalar_filter`: nil, text, numbers, booleans.
            Filter::Scalar => {
                if scalar(value) {
                    out.insert((*name).into(), value.clone());
                }
            }
            // `hash_filter`: `next unless value` skips nil and false.
            _ if matches!(value, Json::Null | Json::Bool(false)) => {}
            // `permit_array_of_scalars`: kept only when every element is one.
            Filter::Scalars => {
                if let Json::Array(items) = value
                    && items.iter().all(scalar)
                {
                    out.insert((*name).into(), value.clone());
                }
            }
            Filter::Hashes(inner) => match value {
                // `each_array_element`: the hashes, each permitted; other elements dropped.
                Json::Array(items) => {
                    let mut kept = Vec::new();
                    for item in items {
                        if let Json::Object(fields) = item {
                            kept.push(Json::Object(permit(fields, inner)?));
                        }
                    }
                    out.insert((*name).into(), Json::Array(kept));
                }
                Json::Object(fields) => {
                    let nested = |(key, value): (&String, &Json)| {
                        numeric_key(key) && matches!(value, Json::Object(_))
                    };
                    let kept = if fields.iter().any(nested) {
                        // `each_nested_attribute`: the numbered hashes, each permitted.
                        let mut kept = Map::new();
                        for (key, value) in fields {
                            if let Json::Object(item) = value
                                && numeric_key(key)
                            {
                                kept.insert(key.clone(), Json::Object(permit(item, inner)?));
                            }
                        }
                        kept
                    } else {
                        // `permit_hash`: the hash itself.
                        permit(fields, inner)?
                    };
                    out.insert((*name).into(), Json::Object(kept));
                }
                // A scalar is not `non_scalar?`: dropped.
                _ => {}
            },
        }
    }
    Some(out)
}

/// `/\A-?\d+\z/`, a `fields_for` style key.
fn numeric_key(key: &str) -> bool {
    let digits = key.strip_prefix('-').unwrap_or(key);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

/// `blank?` for a parameter: nil, a blank string, an empty hash or list.
fn json_blank(value: &Json) -> bool {
    match value {
        Json::Null => true,
        Json::String(text) => writes::blank(Some(text)),
        Json::Array(items) => items.is_empty(),
        Json::Object(fields) => fields.is_empty(),
        _ => false,
    }
}

/// Ruby's `==` on the parsed JSON: `1 == 1.0`. `None` for an integer too large to compare with
/// a float through `f64`.
fn ruby_eq(a: &Json, b: &Json) -> Option<bool> {
    Some(match (a, b) {
        (Json::Number(x), Json::Number(y)) => match (x.as_i64(), y.as_i64()) {
            (Some(x), Some(y)) => x == y,
            _ if x.is_f64() || y.is_f64() => {
                const EXACT: f64 = 9_007_199_254_740_992.0;
                let (x, y) = (x.as_f64()?, y.as_f64()?);
                if x.fract() == 0.0 && y.fract() == 0.0 && (x.abs() > EXACT || y.abs() > EXACT) {
                    return None;
                }
                x == y
            }
            _ => x == y,
        },
        (Json::Array(x), Json::Array(y)) => {
            if x.len() != y.len() {
                return Some(false);
            }
            for (x, y) in x.iter().zip(y) {
                if !ruby_eq(x, y)? {
                    return Some(false);
                }
            }
            true
        }
        (Json::Object(x), Json::Object(y)) => {
            if x.len() != y.len() {
                return Some(false);
            }
            for (key, x) in x {
                let Some(y) = y.get(key) else {
                    return Some(false);
                };
                if !ruby_eq(x, y)? {
                    return Some(false);
                }
            }
            true
        }
        _ => a == b,
    })
}

fn scalar(value: &Json) -> bool {
    !matches!(value, Json::Array(_) | Json::Object(_))
}

/// `/\(\d+[if]?\)\z/`.
fn multiparameter(key: &str) -> bool {
    let Some(rest) = key.strip_suffix(')') else {
        return false;
    };
    let rest = rest.strip_suffix(['i', 'f']).unwrap_or(rest);
    let digits = rest.len() - rest.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    digits > 0 && rest[..rest.len() - digits].ends_with('(')
}

fn has_nul(fields: &Map<String, Json>) -> bool {
    fn any(value: &Json) -> bool {
        match value {
            Json::String(text) => text.contains('\0'),
            Json::Array(items) => items.iter().any(any),
            Json::Object(fields) => fields.iter().any(|(k, v)| k.contains('\0') || any(v)),
            _ => false,
        }
    }
    fields.iter().any(|(k, v)| k.contains('\0') || any(v))
}

fn has_float(value: &Json) -> bool {
    match value {
        Json::Number(n) => !n.is_i64() && !n.is_u64(),
        Json::Array(items) => items.iter().any(has_float),
        Json::Object(fields) => fields.values().any(has_float),
        _ => false,
    }
}

/// `Date.current.strftime("%Y-%m")` (UTC), what `start_date_not_in_future` compares with.
fn this_month() -> String {
    timestamp(SystemTime::now())[..7].to_string()
}

/// What `create_resume_from_import` writes: the résumé's columns and each section row, in order.
#[derive(Debug, PartialEq, Eq)]
struct ResumePlan {
    header: [Option<String>; 6],
    rows: Vec<NewRow>,
}

/// The résumé's columns `Resume.create!` takes from `parsed_data`, in its order.
const HEADER: [&str; 6] = [
    "complete_name",
    "email",
    "phone_number",
    "city",
    "country",
    "professional_summary",
];

/// The tables of `NewRow::section`, in `resume_errors`' order.
const TABLES: [&str; 5] = [
    "work_experiences",
    "skills",
    "educations",
    "certifications",
    "languages",
];

/// A value as a `string`/`text` column casts it (`ImmutableString#cast_value`): text, a number's
/// `to_s`, `true`/`false` as `t`/`f`. `Err` for a list or hash (or a NUL, which Postgres refuses).
fn cast_text(value: Option<&Json>, attribute: &str) -> Result<Option<String>, String> {
    let text = match value {
        None | Some(Json::Null) => return Ok(None),
        Some(Json::String(text)) => text.clone(),
        Some(Json::Number(n)) => n.to_string(),
        Some(Json::Bool(on)) => if *on { "t" } else { "f" }.to_string(),
        Some(_) => {
            return Err(format!(
                "Validation failed: {} is invalid",
                humanize(attribute)
            ));
        }
    };
    if text.contains('\0') {
        return Err(format!(
            "Validation failed: {} is invalid",
            humanize(attribute)
        ));
    }
    Ok(Some(text))
}

/// Ruby's truthiness: everything but nil and false.
fn truthy(value: Option<&Json>) -> bool {
    !matches!(value, None | Some(Json::Null | Json::Bool(false)))
}

/// ActiveSupport's `humanize` of an attribute: `_` as spaces, the first letter capitalized.
fn humanize(attribute: &str) -> String {
    let name = attribute.replace('_', " ");
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The list `(data[key] || [])` iterates, its hashes only (anything else has no fields to read).
fn entries<'a>(data: &'a Map<String, Json>, key: &str) -> Vec<&'a Map<String, Json>> {
    match data.get(key) {
        Some(Json::Array(items)) => items.iter().filter_map(Json::as_object).collect(),
        _ => Vec::new(),
    }
}

/// `create!`'s `RecordInvalid` message for one row: `Validation failed: <full messages>`.
fn row_invalid(row: &NewRow, this_month: &str) -> Option<String> {
    // The row's own validations, as `resume_errors` runs them for a new row of a valid résumé.
    let mut valid = Map::new();
    valid.insert("user_id".into(), json!(1));
    valid.insert("complete_name".into(), json!("Valid name"));
    valid.insert("email".into(), json!("valid@example.com"));
    let errors = resume_errors(&valid, false, std::slice::from_ref(row), this_month)?;
    let mut messages = Vec::new();
    if let Json::Object(hash) = errors.as_json()
        && let Some(Json::Object(hash)) = hash.get("errors")
    {
        for (attribute, list) in hash {
            let name = attribute.rsplit('.').next().unwrap_or(attribute);
            for message in list.as_array().into_iter().flatten() {
                messages.push(format!("{} {}", humanize(name), message.as_str()?));
            }
        }
    }
    // `Skill`'s legacy `name` length (`allow_blank`), on `skill_names.first`.
    if row.section == 1
        && let Some((_, Cell::Text(Some(name)))) = row.cells.iter().find(|(n, _)| *n == "name")
        && !writes::blank(Some(name))
    {
        let count = name.chars().count();
        if count < 2 {
            messages.push("Name is too short (minimum is 2 characters)".into());
        }
        if count > 50 {
            messages.push("Name is too long (maximum is 50 characters)".into());
        }
    }
    (!messages.is_empty()).then(|| format!("Validation failed: {}", messages.join(", ")))
}

/// `create_resume_from_import(linkedin_import)` checked before anything is written: the plan, or
/// the message of the first `create!` that would raise.
fn plan_resume(data: &Json, this_month: &str) -> Result<ResumePlan, String> {
    let Json::Object(data) = data else {
        return Err("The import has no CV data".into());
    };
    let mut header: [Option<String>; 6] = Default::default();
    for (i, key) in HEADER.iter().enumerate() {
        header[i] = cast_text(data.get(*key), key)?;
    }
    let mut row = Map::new();
    row.insert("user_id".into(), json!(1));
    for (key, value) in HEADER.iter().zip(&header) {
        row.insert(
            (*key).into(),
            value.clone().map_or(Json::Null, Json::String),
        );
    }
    let errors = resume_errors(&row, false, &[], this_month)
        .ok_or_else(|| "The import's CV data could not be read".to_string())?;
    if !errors.is_empty() {
        let messages = errors.full_messages().unwrap_or_default();
        return Err(format!("Validation failed: {}", messages.join(", ")));
    }
    let text = |item: &Map<String, Json>, name: &'static str| {
        cast_text(item.get(name), name).map(|value| (name, Cell::Text(value)))
    };
    let boolean = |item: &Map<String, Json>| -> Result<(&'static str, Cell), String> {
        let value = match item.get("is_current") {
            None => None,
            Some(value) => super::resume_update::boolean(value)
                .ok_or_else(|| "Validation failed: Is current is invalid".to_string())?,
        };
        Ok(("is_current", Cell::Boolean(value)))
    };
    let mut rows = Vec::new();
    for exp in entries(data, "work_experiences") {
        // `Array(exp["responsibilities"]).join("\n")`.
        let lines = match exp.get("responsibilities") {
            None | Some(Json::Null) => Vec::new(),
            Some(Json::Array(items)) => items.clone(),
            Some(other) => vec![other.clone()],
        };
        let mut joined = Vec::with_capacity(lines.len());
        for line in &lines {
            joined.push(cast_text(Some(line), "responsibilities")?.unwrap_or_default());
        }
        let current = truthy(exp.get("is_current"));
        let end = if current {
            ("end_date", Cell::Text(None))
        } else {
            text(exp, "end_date")?
        };
        rows.push(NewRow {
            section: 0,
            cells: vec![
                text(exp, "job_title")?,
                text(exp, "company")?,
                text(exp, "start_date")?,
                end,
                ("responsibilities", Cell::Text(Some(joined.join("\n")))),
                boolean(exp)?,
            ],
        });
    }
    for edu in entries(data, "educations") {
        let current = truthy(edu.get("is_current"));
        let end = if current {
            ("end_date", Cell::Text(None))
        } else {
            text(edu, "end_date")?
        };
        rows.push(NewRow {
            section: 2,
            cells: vec![
                text(edu, "degree")?,
                text(edu, "institution")?,
                text(edu, "start_date")?,
                end,
                text(edu, "gpa")?,
                boolean(edu)?,
            ],
        });
    }
    for group in entries(data, "skills") {
        let names = match group.get("skill_names") {
            None | Some(Json::Null) => Vec::new(),
            Some(Json::Array(items)) => items.clone(),
            Some(_) => return Err("Validation failed: Skill names is invalid".into()),
        };
        // `next if skill_names.empty?`.
        if names.is_empty() {
            continue;
        }
        let mut kept = Vec::with_capacity(names.len());
        for name in &names {
            match name {
                Json::String(text) if !text.contains('\0') => kept.push(text.clone()),
                _ => return Err("Validation failed: Skill names is invalid".into()),
            }
        }
        let stored = serde_json::to_string(&kept).map_err(|e| e.to_string())?;
        rows.push(NewRow {
            section: 1,
            cells: vec![
                text(group, "category")?,
                ("skill_names", Cell::Text(Some(stored))),
                ("name", Cell::Text(kept.first().cloned())),
            ],
        });
    }
    for cert in entries(data, "certifications") {
        rows.push(NewRow {
            section: 3,
            cells: vec![
                text(cert, "name")?,
                text(cert, "organization")?,
                text(cert, "date")?,
            ],
        });
    }
    for lang in entries(data, "languages") {
        rows.push(NewRow {
            section: 4,
            cells: vec![text(lang, "language")?, text(lang, "proficiency")?],
        });
    }
    for row in &rows {
        if let Some(invalid) = row_invalid(row, this_month) {
            return Err(invalid);
        }
    }
    Ok(ResumePlan { header, rows })
}

/// `save_to_cv`'s `with_lock` block: the import's row locked and reloaded, its résumé when it
/// still has one, else the one `create_resume_from_import` makes, stored on the import
/// (`update!(resume:)`, whose `original_filename` validation can still refuse it). `Ok(Err)` is
/// the message the action's rescue answers; nothing is written then.
async fn save_resume(
    pool: &sqlx::PgPool,
    user_id: i64,
    import_id: i64,
    this_month: &str,
) -> Result<Result<i64, String>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let row: Option<(Option<i64>, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT \"resume_id\", \"parsed_data\"::text, \"original_filename\" FROM \
         \"linkedin_imports\" WHERE \"linkedin_imports\".\"id\" = $1 LIMIT 1 FOR UPDATE",
    )
    .bind(import_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((resume_id, parsed_data, original_filename)) = row else {
        return Ok(Err("Import not found".into()));
    };
    if let Some(resume_id) = resume_id {
        let found: Option<i64> = sqlx::query_scalar(
            "SELECT \"resumes\".\"id\" FROM \"resumes\" WHERE \"resumes\".\"id\" = $1 LIMIT 1",
        )
        .bind(resume_id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(found) = found {
            tx.commit().await?;
            return Ok(Ok(found));
        }
    }
    let data = match parsed_data.as_deref().map(serde_json::from_str::<Json>) {
        Some(Ok(data)) => data,
        _ => Json::Null,
    };
    let plan = match plan_resume(&data, this_month) {
        Ok(plan) => plan,
        Err(invalid) => return Ok(Err(invalid)),
    };
    let now = timestamp(SystemTime::now());
    let [name, email, phone, city, country, summary] = &plan.header;
    let resume: i64 = sqlx::query_scalar(
        "INSERT INTO \"resumes\" (\"user_id\", \"complete_name\", \"email\", \"phone_number\", \
         \"city\", \"country\", \"professional_summary\", \"source\", \"created_at\", \
         \"updated_at\") VALUES ($1, $2, $3, $4, $5, $6, $7, 'linkedin', $8::timestamp, \
         $8::timestamp) RETURNING \"id\"",
    )
    .bind(user_id)
    .bind(name)
    .bind(email)
    .bind(phone)
    .bind(city)
    .bind(country)
    .bind(summary)
    .bind(&now)
    .fetch_one(&mut *tx)
    .await?;
    for row in &plan.rows {
        let columns: Vec<String> = row
            .cells
            .iter()
            .map(|(name, _)| format!(", \"{name}\""))
            .collect();
        let values: Vec<String> = (0..row.cells.len())
            .map(|i| format!(", ${}", i + 3))
            .collect();
        let sql = format!(
            "INSERT INTO \"{}\" (\"resume_id\", \"created_at\", \"updated_at\"{}) \
             VALUES ($1, $2::timestamp, $2::timestamp{})",
            TABLES[row.section],
            columns.concat(),
            values.concat(),
        );
        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(resume)
            .bind(&now);
        for (_, cell) in &row.cells {
            query = match cell {
                Cell::Text(text) => query.bind(text.clone()),
                Cell::Boolean(on) => query.bind(*on),
            };
        }
        query.execute(&mut *tx).await?;
    }
    // `@linkedin_import.update!(resume: created)`: the model's validations first.
    if writes::blank(original_filename.as_deref()) {
        tx.rollback().await?;
        return Ok(Err(
            "Validation failed: Original filename can't be blank".into()
        ));
    }
    sqlx::query(
        "UPDATE \"linkedin_imports\" SET \"resume_id\" = $1, \"updated_at\" = $2::timestamp \
         WHERE \"linkedin_imports\".\"id\" = $3",
    )
    .bind(resume)
    .bind(&now)
    .bind(import_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Ok(resume))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(value: Json) -> Map<String, Json> {
        value.as_object().cloned().expect("an object")
    }

    #[test]
    fn routes_the_writes() {
        assert_eq!(route("/linkedin-import/5"), Some(Action::Member(5)));
        assert_eq!(
            route("/linkedin-import/5/save-to-cv"),
            Some(Action::SaveToCv(5))
        );
        assert_eq!(route("/linkedin-import/5/status"), None);
        assert_eq!(route("/linkedin-import/5.json"), None);
        assert_eq!(route("/linkedin-import/05"), Some(Action::Member(5)));
        // Journey squeezes `//`: the empty id is the member `save-to-cv`, whose POST is a 404.
        let empty = route("/linkedin-import//save-to-cv").expect("a route");
        assert_eq!(empty, Action::Member(0));
        assert!(!routed(empty, &Method::POST));
        assert!(routed(empty, &Method::PATCH));
        assert!(routed(Action::SaveToCv(5), &Method::POST));
        assert!(!routed(Action::SaveToCv(5), &Method::PATCH));
    }

    #[test]
    fn permits_as_strong_parameters() {
        let given = object(json!({
            "complete_name": "Sara",
            "email": null,
            "phone_number": ["x"],
            "id": 7,
            "work_experiences": [
                { "job_title": "Dev", "responsibilities": ["a", "b"], "extra": 1 },
                "dropped",
                { "company": "Co", "responsibilities": ["a", ["nested"]] }
            ],
            "educations": "scalar",
            "skills": null,
            "certifications": false,
            "languages": []
        }));
        assert_eq!(
            Json::Object(permit(&given, &PARSED_DATA).expect("permitted")),
            json!({
                "complete_name": "Sara",
                "email": null,
                "work_experiences": [
                    { "job_title": "Dev", "responsibilities": ["a", "b"] },
                    { "company": "Co" }
                ],
                "languages": []
            })
        );
        assert_eq!(
            Json::Object(
                permit(&object(json!({ "educations": { "0": {} } })), &PARSED_DATA)
                    .expect("permitted")
            ),
            json!({ "educations": { "0": {} } })
        );
        assert!(permit(&object(json!({ "city(1i)": "x" })), &PARSED_DATA).is_none());
        assert!(
            permit(
                &object(json!({ "skills": [{ "category(2)": "x" }] })),
                &PARSED_DATA
            )
            .is_none()
        );
    }

    #[test]
    fn multiparameter_keys() {
        assert!(multiparameter("date(1i)"));
        assert!(multiparameter("date(12)"));
        assert!(multiparameter("(3f)"));
        assert!(!multiparameter("date()"));
        assert!(!multiparameter("date(1x)"));
        assert!(!multiparameter("date"));
    }

    #[test]
    fn compares_as_ruby() {
        let stored: Json =
            serde_json::from_str(r#"{"b": [1, {"y": 2, "x": "t"}], "a": null}"#).expect("json");
        let given = json!({ "a": null, "b": [1, { "x": "t", "y": 2 }] });
        assert_eq!(stored, given);
        assert!(has_float(&json!({ "gpa": 3.5 })));
        assert!(!has_float(&json!({ "gpa": 3 })));
        assert_eq!(
            ruby_eq(&json!({ "score": 3.0 }), &json!({ "score": 3 })),
            Some(true)
        );
        assert_eq!(ruby_eq(&json!([3.5]), &json!([3.5])), Some(true));
        assert_eq!(ruby_eq(&json!({ "score": 3.5 }), &json!({})), Some(false));
        assert_eq!(ruby_eq(&json!(1e300), &json!(1e300)), None);
    }

    #[test]
    fn permits_hashes_where_lists_are_declared() {
        let nested = object(json!({ "educations": { "0": { "degree": "MSc", "x": 1 }, "a": 2 } }));
        assert_eq!(
            Json::Object(permit(&nested, &PARSED_DATA).expect("permitted")),
            json!({ "educations": { "0": { "degree": "MSc" } } })
        );
        let single = object(json!({ "educations": { "degree": "MSc", "x": 1 } }));
        assert_eq!(
            Json::Object(permit(&single, &PARSED_DATA).expect("permitted")),
            json!({ "educations": { "degree": "MSc" } })
        );
        assert!(json_blank(&json!(" ")) && json_blank(&json!({})) && json_blank(&json!([])));
        assert!(!json_blank(&json!(false)) && !json_blank(&json!({ "a": 1 })));
    }

    fn parsed() -> Json {
        json!({
            "complete_name": "Sara Ali",
            "email": "sara@example.com",
            "phone_number": "+966500000000",
            "professional_summary": "Builds things.",
            "work_experiences": [
                {"job_title": "Developer", "company": "Acme", "start_date": "2020-01",
                 "end_date": "2022-01", "is_current": true, "responsibilities": ["Ship", "Fix"]},
                "not a hash"
            ],
            "educations": [{"degree": "BSc", "institution": "KSU", "start_date": "2014", "gpa": 4}],
            "skills": [{"category": "Tech", "skill_names": ["Rust", "Go"]},
                       {"category": "Empty", "skill_names": []}],
            "certifications": [{"name": "AWS", "organization": "Amazon"}],
            "languages": [{"language": "Arabic", "proficiency": "Native"}]
        })
    }

    #[test]
    fn plans_the_resume_as_create_resume_from_import() {
        let plan = plan_resume(&parsed(), "2026-12").expect("a plan");
        assert_eq!(plan.header[0].as_deref(), Some("Sara Ali"));
        let sections: Vec<usize> = plan.rows.iter().map(|r| r.section).collect();
        assert_eq!(sections, vec![0, 2, 1, 3, 4]);
        let work = &plan.rows[0].cells;
        assert!(work.contains(&("end_date", Cell::Text(None))));
        assert!(work.contains(&("responsibilities", Cell::Text(Some("Ship\nFix".into())))));
        assert!(work.contains(&("is_current", Cell::Boolean(Some(true)))));
        assert!(
            plan.rows[1]
                .cells
                .contains(&("gpa", Cell::Text(Some("4".into()))))
        );
        assert!(
            plan.rows[2]
                .cells
                .contains(&("skill_names", Cell::Text(Some("[\"Rust\",\"Go\"]".into()))))
        );
    }

    #[test]
    fn refuses_as_the_validations_do() {
        let mut no_name = parsed();
        no_name["complete_name"] = json!("");
        assert_eq!(
            plan_resume(&no_name, "2026-12"),
            Err(
                "Validation failed: Complete name can't be blank, Complete name is too short \
                 (minimum is 2 characters)"
                    .into()
            )
        );
        let mut no_company = parsed();
        no_company["work_experiences"][0]["company"] = json!(null);
        assert_eq!(
            plan_resume(&no_company, "2026-12"),
            Err(
                "Validation failed: Company can't be blank, Company is too short (minimum is 2 \
                 characters)"
                    .into()
            )
        );
        let mut odd = parsed();
        odd["city"] = json!(["Riyadh"]);
        assert_eq!(
            plan_resume(&odd, "2026-12"),
            Err("Validation failed: City is invalid".into())
        );
        assert!(plan_resume(&json!(null), "2026-12").is_err());
    }

    /// Against a database with the app's schema, when `RAILS_SESSION_TEST_DATABASE_URL` names one:
    /// an import with no résumé makes one, and a second click returns the same.
    #[tokio::test]
    async fn save_to_cv_makes_the_resume_once() {
        let Ok(url) = std::env::var("RAILS_SESSION_TEST_DATABASE_URL") else {
            eprintln!("RAILS_SESSION_TEST_DATABASE_URL not set: skipped");
            return;
        };
        let pool = sqlx::PgPool::connect(&url)
            .await
            .expect("the test database");
        let email = format!("save-to-cv-{}@example.com", uuid::Uuid::new_v4());
        let user_id: i64 = sqlx::query_scalar(
            "INSERT INTO users (email, created_at, updated_at) VALUES ($1, now(), now()) \
             RETURNING id",
        )
        .bind(&email)
        .fetch_one(&pool)
        .await
        .expect("a user");
        let import_id: i64 = sqlx::query_scalar(
            "INSERT INTO linkedin_imports (user_id, status, original_filename, parsed_data, \
             created_at, updated_at) VALUES ($1, 'completed', 'cv.pdf', $2::jsonb, now(), now()) \
             RETURNING id",
        )
        .bind(user_id)
        .bind(parsed().to_string())
        .fetch_one(&pool)
        .await
        .expect("an import");
        let (a, b) = tokio::join!(
            save_resume(&pool, user_id, import_id, "2026-12"),
            save_resume(&pool, user_id, import_id, "2026-12")
        );
        let first = a.expect("saved").expect("valid");
        assert_eq!(b.expect("saved").expect("valid"), first);
        let again = save_resume(&pool, user_id, import_id, "2026-12").await;
        assert_eq!(again.expect("saved"), Ok(first));
        let (resumes, stored, rows): (i64, Option<i64>, i64) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM resumes WHERE user_id = $1), \
             (SELECT resume_id FROM linkedin_imports WHERE id = $2), \
             (SELECT COUNT(*) FROM work_experiences WHERE resume_id = $3) + \
             (SELECT COUNT(*) FROM skills WHERE resume_id = $3) + \
             (SELECT COUNT(*) FROM educations WHERE resume_id = $3) + \
             (SELECT COUNT(*) FROM certifications WHERE resume_id = $3) + \
             (SELECT COUNT(*) FROM languages WHERE resume_id = $3)",
        )
        .bind(user_id)
        .bind(import_id)
        .bind(first)
        .fetch_one(&pool)
        .await
        .expect("counts");
        assert_eq!((resumes, stored, rows), (1, Some(first), 5));

        for sql in [
            "DELETE FROM linkedin_imports WHERE user_id = $1",
            "DELETE FROM work_experiences WHERE resume_id IN (SELECT id FROM resumes WHERE user_id = $1)",
            "DELETE FROM skills WHERE resume_id IN (SELECT id FROM resumes WHERE user_id = $1)",
            "DELETE FROM educations WHERE resume_id IN (SELECT id FROM resumes WHERE user_id = $1)",
            "DELETE FROM certifications WHERE resume_id IN (SELECT id FROM resumes WHERE user_id = $1)",
            "DELETE FROM languages WHERE resume_id IN (SELECT id FROM resumes WHERE user_id = $1)",
            "DELETE FROM resumes WHERE user_id = $1",
            "DELETE FROM users WHERE id = $1",
        ] {
            sqlx::query(sql)
                .bind(user_id)
                .execute(&pool)
                .await
                .expect("cleanup");
        }
    }
}
