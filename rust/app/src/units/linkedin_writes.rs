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
//!   (`{"success":true,"resume_id":ID,"redirect_url":"/resumes/ID"}`). Making the résumé stays in
//!   Rails (decided before any write).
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
use super::json_api;
use super::not_found::{self, no_original};
use super::writes::{self, Csrf, Write};
use crate::effects::pg::{Databases, timestamp};
use crate::original::{self, Original};
use crate::rails_session::{self, PgUsers};

/// Kill switch: `RUST_ANYTHING_UNIT_LINKEDIN_WRITES=original` leaves these writes to Rails.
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

fn route(path: &str) -> Option<Action> {
    let rest = path.strip_prefix("/linkedin-import/")?;
    match rest.split_once('/') {
        None => Some(Action::Member(json_api::plain_id(rest)?)),
        Some((id, "save-to-cv")) => Some(Action::SaveToCv(json_api::plain_id(id)?)),
        Some(_) => None,
    }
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
            Action::SaveToCv(_) => self.save_to_cv(visit, id, &import).await,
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
        let lenient = no_original();
        // `require`: present (a non-empty hash here; anything else raises in Rails).
        let given = match params.get("parsed_data") {
            Some(Json::Object(given)) if !given.is_empty() => given,
            // `ParameterMissing`: absent, nil, or blank.
            value if lenient && value.is_none_or(json_blank) => {
                return self.bad_request(visit);
            }
            _ => return None,
        };
        let invalid = writes::blank(import.original_filename.as_deref());
        if invalid && !lenient {
            return None;
        }
        let permitted = permit(given, &PARSED_DATA, lenient)?;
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
        if has_float(&permitted) || (has_float(&stored) && !lenient) {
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

    async fn save_to_cv(&self, visit: Visit, id: i64, import: &Import) -> Option<Response> {
        if import.status != "completed" {
            return self.json(
                visit,
                &json!({ "success": false, "error": "Import not completed" }),
                StatusCode::UNPROCESSABLE_ENTITY,
            );
        }
        // `with_lock` reloads the row; `@linkedin_import.resume`, else Rails makes one.
        let found = async {
            let mut tx = self.db.primary().begin().await?;
            let resume_id: Option<i64> = sqlx::query_scalar(
                "SELECT \"resume_id\" FROM \"linkedin_imports\" WHERE \"linkedin_imports\".\"id\" \
                 = $1 LIMIT 1 FOR UPDATE",
            )
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .flatten();
            let resume =
                match resume_id {
                    None => None,
                    Some(resume_id) => sqlx::query_scalar::<_, i64>(
                        "SELECT \"resumes\".\"id\" FROM \"resumes\" WHERE \"resumes\".\"id\" = $1 \
                         LIMIT 1",
                    )
                    .bind(resume_id)
                    .fetch_optional(&mut *tx)
                    .await?,
                };
            tx.commit().await?;
            Ok::<_, sqlx::Error>(resume)
        }
        .await
        .map_err(|why| eprintln!("front door: {SWITCH}: import {id}'s résumé: {why}"))
        .ok()?;
        let resume = found?;
        self.json(
            visit,
            &json!({
                "success": true,
                "resume_id": resume,
                "redirect_url": format!("/resumes/{resume}"),
            }),
            StatusCode::OK,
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
    if let Some(write) = write
        && let Some(response) = writes_unit.answer(write, action).await
    {
        return response;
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
#[cfg(test)]
fn permit_parsed_data(given: &Map<String, Json>) -> Option<Map<String, Json>> {
    permit(given, &PARSED_DATA, false)
}

/// `permit` (actionpack 8.1, `explicit_arrays: false`) for JSON parameters. `None` where Rust
/// would not filter as Rails does: a multiparameter key (`name(1i)`), or, unless `hashes`, a hash
/// where a list of hashes is declared (with `hashes`, as Rails filters it: its `fields_for` style
/// entries, or the hash itself).
fn permit(
    given: &Map<String, Json>,
    filters: &[(&str, Filter)],
    hashes: bool,
) -> Option<Map<String, Json>> {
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
                            kept.push(Json::Object(permit(fields, inner, hashes)?));
                        }
                    }
                    out.insert((*name).into(), Json::Array(kept));
                }
                Json::Object(fields) if hashes => {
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
                                kept.insert(
                                    key.clone(),
                                    Json::Object(permit(item, inner, hashes)?),
                                );
                            }
                        }
                        kept
                    } else {
                        // `permit_hash`: the hash itself.
                        permit(fields, inner, hashes)?
                    };
                    out.insert((*name).into(), Json::Object(kept));
                }
                Json::Object(_) => return None,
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
        assert_eq!(route("/linkedin-import/05"), None);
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
            Json::Object(permit_parsed_data(&given).expect("permitted")),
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
        assert!(permit_parsed_data(&object(json!({ "educations": { "0": {} } }))).is_none());
        assert!(permit_parsed_data(&object(json!({ "city(1i)": "x" }))).is_none());
        assert!(
            permit_parsed_data(&object(json!({ "skills": [{ "category(2)": "x" }] }))).is_none()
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
    fn permits_hashes_where_lists_are_declared_without_rails() {
        let nested = object(json!({ "educations": { "0": { "degree": "MSc", "x": 1 }, "a": 2 } }));
        assert_eq!(
            Json::Object(permit(&nested, &PARSED_DATA, true).expect("permitted")),
            json!({ "educations": { "0": { "degree": "MSc" } } })
        );
        let single = object(json!({ "educations": { "degree": "MSc", "x": 1 } }));
        assert_eq!(
            Json::Object(permit(&single, &PARSED_DATA, true).expect("permitted")),
            json!({ "educations": { "degree": "MSc" } })
        );
        assert!(json_blank(&json!(" ")) && json_blank(&json!({})) && json_blank(&json!([])));
        assert!(!json_blank(&json!(false)) && !json_blank(&json!({ "a": 1 })));
    }
}
