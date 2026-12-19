//! ResumesController#index in JSON (`GET /resumes.json`, or `/resumes` with `Accept:
//! application/json`) and #new (`GET /resumes/new`), for a signed-in user.
//!
//! Both first run `ResumeDraftDeduplicator.call(current_user)`, which deletes all but one of each
//! group of look-alike drafts. With Rails behind the front door, Rust serves only users with none
//! or one draft (nothing to group), and a user with two drafts or more goes to Rails. With no
//! Rails, `units::draft_dedup` runs it, and `new` looks for the starter draft as
//! `find_empty_starter_draft` does among all the drafts left.
//!
//! - index: `current_user.resumes.not_drafts.recent`, each `as_json(only: [...], methods:
//!   [:pdf_url])` merged with `is_cv_builder: true` (no `set_resume`: the summary as stored). The
//!   HTML page stays with Rails.
//! - new: the user's one draft, when it is an `empty_starter_draft?`, gets the redirect to the
//!   builder at its step (`flash.keep`: a flash, read only with no Rails behind the front door,
//!   stays in the session as it came).
//!   Otherwise a draft is created (`is_draft: true`, the email's local part as the name, the email,
//!   the columns' defaults, `created_at` = `updated_at`) and new.html.erb rendered for it, as the
//!   edit page renders (`units::resume_edit`), from the attributes in memory. The page is rendered
//!   before the insert is committed, so a page Rust cannot render leaves no row behind.
//!   GET only: Rails creates a draft for a HEAD too, and Rust leaves that to it.
//!
//! `empty_starter_draft?` is ported for the drafts Rust can read as Ruby does: `draft_data` none
//! or a JSON object, its `current_step` / `step` none, `false`, an integer or digits; the draft
//! collections parsed as `JSON.parse` would (Rails keeps text serde reads differently).

use std::path::Path;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::Method;
use axum::response::Response;
use serde_json::{Map, Value as Json};
use sqlx::PgPool;

use super::html::{self, Format, Site, Visit};
use super::resume_edit::{self, Page, ResumeEdit};
use super::resume_show::present;
use super::resumes::{self, Kind};
use super::writes::Stamp;
use crate::original::{self, Original};
use crate::rails_session::{self, PgUsers, WardenUser};

/// Kill switch: `RUST_ANYTHING_UNIT_RESUME_INDEX=original` leaves `/resumes` and `/resumes/new`
/// to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_RESUME_INDEX";

pub const PATHS: [&str; 3] = ["/resumes", "/resumes.json", "/resumes/new"];

/// The user's drafts (two are enough to know Rails must answer), with what
/// `empty_starter_draft?` reads.
const DRAFTS_SQL: &str = "SELECT r.\"id\", r.\"draft_data\"::text, r.\"professional_summary\", \
     r.\"professional_summary_english\", \
     EXISTS (SELECT 1 FROM \"work_experiences\" WHERE \"resume_id\" = r.\"id\") \
     OR EXISTS (SELECT 1 FROM \"educations\" WHERE \"resume_id\" = r.\"id\") \
     OR EXISTS (SELECT 1 FROM \"skills\" WHERE \"resume_id\" = r.\"id\") \
     OR EXISTS (SELECT 1 FROM \"certifications\" WHERE \"resume_id\" = r.\"id\") \
     OR EXISTS (SELECT 1 FROM \"languages\" WHERE \"resume_id\" = r.\"id\") \
     FROM \"resumes\" r WHERE r.\"user_id\" = $1 AND r.\"is_draft\" = TRUE LIMIT 2";

/// `current_user.resumes.drafts.order(updated_at: :desc)` (`find_empty_starter_draft`), after the
/// deduplicator ran (`units::draft_dedup`, with no Rails): `DRAFTS_SQL`'s columns and `updated_at`.
const ORDERED_DRAFTS_SQL: &str = "SELECT r.\"id\", r.\"draft_data\"::text, \
     r.\"professional_summary\", r.\"professional_summary_english\", \
     EXISTS (SELECT 1 FROM \"work_experiences\" WHERE \"resume_id\" = r.\"id\") \
     OR EXISTS (SELECT 1 FROM \"educations\" WHERE \"resume_id\" = r.\"id\") \
     OR EXISTS (SELECT 1 FROM \"skills\" WHERE \"resume_id\" = r.\"id\") \
     OR EXISTS (SELECT 1 FROM \"certifications\" WHERE \"resume_id\" = r.\"id\") \
     OR EXISTS (SELECT 1 FROM \"languages\" WHERE \"resume_id\" = r.\"id\"), \
     to_char(r.\"updated_at\", 'YYYY-MM-DD HH24:MI:SS.US') \
     FROM \"resumes\" r WHERE r.\"user_id\" = $1 AND r.\"is_draft\" = TRUE \
     ORDER BY r.\"updated_at\" DESC";

/// `current_user.resumes.not_drafts.recent`, with the columns the JSON prints, in `only` order.
const LIST_SQL: &str = "SELECT row_to_json(r)::text FROM (SELECT \"id\", \"complete_name\", \
     \"email\", \"phone_number\", \"city\", \"country\", \"professional_summary\", \
     \"professional_summary_english\", \"created_at\", \"updated_at\" FROM \"resumes\" \
     WHERE \"resumes\".\"user_id\" = $1 AND \"resumes\".\"is_draft\" = FALSE \
     ORDER BY \"resumes\".\"created_at\" DESC) r";

const LIST_COLUMNS: [(&str, Kind); 10] = [
    ("id", Kind::Integer),
    ("complete_name", Kind::Text),
    ("email", Kind::Text),
    ("phone_number", Kind::Text),
    ("city", Kind::Text),
    ("country", Kind::Text),
    ("professional_summary", Kind::Text),
    ("professional_summary_english", Kind::Text),
    ("created_at", Kind::Timestamp),
    ("updated_at", Kind::Timestamp),
];

/// `current_user.resumes.build(...)`, then `save(validate: false)`: every other column takes its
/// default (`draft_data` `{}`, `source` `manual`).
const INSERT_SQL: &str = "INSERT INTO \"resumes\" (\"user_id\", \"created_at\", \"updated_at\", \
     \"complete_name\", \"email\", \"is_draft\") VALUES ($1, $2::timestamp, $2::timestamp, $3, $4, \
     TRUE) RETURNING \"id\"";

/// `draft_data` columns `draft_data_has_meaningful_content?` reads.
const DRAFT_COLLECTIONS: [&str; 5] = [
    "education",
    "work_experience",
    "skills",
    "certifications",
    "languages",
];

/// `JSON.parse`'s default `max_nesting`.
const MAX_NESTING: usize = 100;

pub struct ResumeIndex {
    site: Arc<Site>,
    db: PgUsers,
    writer: PgPool,
    edit: ResumeEdit,
}

impl ResumeIndex {
    pub fn load(
        root: &Path,
        site: Arc<Site>,
        db: PgUsers,
        writer: PgPool,
        ledger: Option<super::billing::Ledger>,
        vars: &[(String, String)],
    ) -> Result<Self, String> {
        let edit = ResumeEdit::load(root, site.clone(), db.clone(), ledger, vars)?;
        Ok(Self {
            site,
            db,
            writer,
            edit,
        })
    }

    async fn answer(
        &self,
        mut visit: Visit,
        user: WardenUser,
        new: bool,
        flash_alert: Option<String>,
        base_url: String,
        fullpath: String,
    ) -> Option<Response> {
        let user = self
            .db
            .session_user(&user)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding the user: {why}"))
            .ok()??;
        let flags = if new {
            let flags = self.edit.flags_for(&user.email)?;
            // Billing's credit chip on the new page: Rails' while it is behind the front door.
            if flags[2] && !super::not_found::no_original() {
                return None;
            }
            Some(flags)
        } else {
            None
        };
        visit.sign_in_as(user.id, &user.locale).await?;
        let starter = if super::not_found::no_original() {
            super::draft_dedup::call(&self.writer, user.id, SWITCH).await?;
            if new {
                self.empty_starter(user.id).await?
            } else {
                None
            }
        } else {
            let drafts = sqlx::query_as::<_, Draft>(DRAFTS_SQL)
                .bind(user.id)
                .fetch_all(self.db.pool())
                .await
                .map_err(|why| eprintln!("front door: {SWITCH}: reading the drafts: {why}"))
                .ok()?;
            if drafts.len() > 1 {
                return None;
            }
            match drafts.first() {
                Some(draft) => empty_starter_step(draft)?.map(|step| (draft.0, step)),
                None => None,
            }
        };
        if !new {
            let rows = sqlx::query_scalar::<_, String>(LIST_SQL)
                .bind(user.id)
                .fetch_all(self.db.pool())
                .await
                .map_err(|why| eprintln!("front door: {SWITCH}: reading the résumés: {why}"))
                .ok()?;
            let body = list_as_json(&rows)
                .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
                .ok()?;
            return visit.respond_json(&self.site, body);
        }
        if let Some((id, step)) = starter {
            let location = format!("{base_url}/resumes/{id}/edit?step={step}");
            return visit.redirect(&self.site, &location);
        }
        let header = self.edit.header(flags?, user.id).await?;
        let page = (header, flash_alert);
        self.create(visit, user.id, user.email, page, base_url, fullpath)
            .await
    }

    /// `find_empty_starter_draft`: the most recently updated draft that is an
    /// `empty_starter_draft?`, with its step. `None` when Rails should answer (a draft Rust cannot
    /// read as Ruby would, or two updated at the same instant before the one found).
    async fn empty_starter(&self, user_id: i64) -> Option<Option<(i64, i64)>> {
        let rows = sqlx::query_as::<
            _,
            (
                i64,
                Option<String>,
                Option<String>,
                Option<String>,
                bool,
                String,
            ),
        >(ORDERED_DRAFTS_SQL)
        .bind(user_id)
        .fetch_all(&self.writer)
        .await
        .map_err(|why| eprintln!("front door: {SWITCH}: reading the drafts: {why}"))
        .ok()?;
        let mut seen: Vec<&str> = Vec::new();
        for (id, data, summary, english, has_rows, updated) in &rows {
            if seen.contains(&updated.as_str()) {
                return None;
            }
            seen.push(updated);
            let draft: Draft = (
                *id,
                data.clone(),
                summary.clone(),
                english.clone(),
                *has_rows,
            );
            if let Some(step) = empty_starter_step(&draft)? {
                // Another draft updated at this same instant would come first as often.
                if rows.iter().filter(|row| &row.5 == updated).count() > 1 {
                    return None;
                }
                return Some(Some((*id, step)));
            }
        }
        Some(None)
    }

    /// `new`'s draft, and the page for it.
    async fn create(
        &self,
        visit: Visit,
        user_id: i64,
        email: String,
        (header, flash_alert): (resume_edit::Header, Option<String>),
        base_url: String,
        fullpath: String,
    ) -> Option<Response> {
        // `current_user.email&.split("@")&.first || ""`: the text before the first `@`.
        let name = email.split('@').next().unwrap_or_default().to_string();
        let now = Stamp::now();
        let mut tx = self
            .writer
            .begin()
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .ok()?;
        let id = sqlx::query_scalar::<_, i64>(INSERT_SQL)
            .bind(user_id)
            .bind(now.column())
            .bind(&name)
            .bind(&email)
            .fetch_one(&mut *tx)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: creating the draft: {why}"))
            .ok()?;
        let page = Page {
            resume_json: new_resume_json(id, &name, &email),
            updated_at_json: rails_session::as_json_encode(&Json::String(now.iso8601(6))),
            associations: Vec::new(),
            header,
            flash_alert,
        };
        let response = self.edit.render(
            visit,
            email,
            page,
            base_url,
            fullpath,
            "ResumesController#new",
        );
        if response.is_none() {
            let _ = tx.rollback().await;
            return None;
        }
        match tx.commit().await {
            Ok(()) => response,
            Err(why) => {
                eprintln!("front door: {SWITCH}: creating the draft: {why}");
                None
            }
        }
    }
}

/// A draft: id, `draft_data` as stored, the two summaries, whether any section has a row.
pub(super) type Draft = (i64, Option<String>, Option<String>, Option<String>, bool);

/// The draft's step when it is an `empty_starter_draft?`, `Some(None)` when it is not, `None`
/// when Rust cannot tell as Ruby would.
pub(super) fn empty_starter_step(draft: &Draft) -> Option<Option<i64>> {
    let (_, data, summary, english, has_rows) = draft;
    // A `json` column: `ActiveSupport::JSON.decode` of its text (nil when absent).
    let data = match data {
        None => Json::Null,
        Some(text) => serde_json::from_str::<Json>(text).ok()?,
    };
    let step = current_draft_step(&data)?;
    if step > 1 {
        return Some(None);
    }
    if *has_rows || present(english.as_deref()).is_some() || present(summary.as_deref()).is_some() {
        return Some(None);
    }
    let meaningful = match &data {
        Json::Object(fields) => {
            let mut any = false;
            for field in DRAFT_COLLECTIONS {
                if let Some(value) = fields.get(field) {
                    any |= collection_has_content(value)?;
                }
            }
            any
        }
        _ => false,
    };
    Some((!meaningful).then_some(step))
}

/// `Resume#current_draft_step`: `(draft_data&.dig("current_step") || draft_data&.dig("step") ||
/// 1).to_i`. `None` for a value Rust does not convert as Ruby would (or Ruby raises on).
pub(super) fn current_draft_step(data: &Json) -> Option<i64> {
    let fields = match data {
        Json::Null => return Some(1),
        Json::Object(fields) => fields,
        _ => return None,
    };
    let truthy = |key: &str| {
        fields
            .get(key)
            .filter(|v| !matches!(v, Json::Null | Json::Bool(false)))
    };
    match truthy("current_step").or_else(|| truthy("step")) {
        None => Some(1),
        Some(Json::Number(n)) => n.as_i64(),
        Some(Json::String(text)) if text.is_empty() => Some(0),
        Some(Json::String(text))
            if text.len() <= 18 && text.bytes().all(|b| b.is_ascii_digit()) =>
        {
            text.parse().ok()
        }
        Some(_) => None,
    }
}

/// `draft_collection_has_content?`: the value, parsed when it is text, `present?`, holding a hash
/// with a field that has content. `None` when Rust cannot tell as Ruby would.
fn collection_has_content(value: &Json) -> Option<bool> {
    let parsed = match value {
        Json::String(text) => {
            // `JSON.parse` raises on empty text: the rescue answers false.
            if text.trim_matches([' ', '\t', '\n', '\r']).is_empty() {
                return Some(false);
            }
            let parsed = serde_json::from_str::<Json>(text).ok()?;
            if depth(&parsed) > MAX_NESTING {
                return None;
            }
            parsed
        }
        other => other.clone(),
    };
    let blank = match &parsed {
        Json::Null | Json::Bool(false) => true,
        Json::String(text) => text.chars().all(char::is_whitespace),
        Json::Array(items) => items.is_empty(),
        Json::Object(fields) => fields.is_empty(),
        Json::Bool(true) | Json::Number(_) => false,
    };
    if blank {
        return Some(false);
    }
    // `Array(parsed)`: a hash becomes its pairs and anything else a one-item list, so only the
    // items of a list can be hashes.
    let Json::Array(items) = parsed else {
        return Some(false);
    };
    Some(items.iter().any(|item| match item {
        Json::Object(fields) => fields.values().any(field_has_content),
        _ => false,
    }))
}

/// `draft_field_has_content?`.
fn field_has_content(entry: &Json) -> bool {
    match entry {
        Json::Array(items) => items.iter().any(field_has_content),
        Json::Bool(_) | Json::Null => false,
        Json::Number(_) => true,
        Json::Object(fields) => !fields.is_empty(),
        // `present?` (no Unicode space only) and `to_s.strip.present?` (`strip` also drops NUL).
        Json::String(text) => {
            !text.chars().all(char::is_whitespace)
                && !text
                    .chars()
                    .all(|c| matches!(c, '\0' | '\t' | '\n' | '\x0b' | '\x0c' | '\r' | ' '))
        }
    }
}

/// How deeply lists and hashes nest, as `max_nesting` counts.
fn depth(value: &Json) -> usize {
    match value {
        Json::Array(items) => 1 + items.iter().map(depth).max().unwrap_or(0),
        Json::Object(fields) => 1 + fields.values().map(depth).max().unwrap_or(0),
        _ => 0,
    }
}

/// new.html.erb's `@resume.to_json(only: [...])` for the draft `new` builds.
fn new_resume_json(id: i64, name: &str, email: &str) -> String {
    let mut out = Map::new();
    out.insert("id".into(), Json::from(id));
    out.insert("complete_name".into(), Json::from(name));
    out.insert("email".into(), Json::from(email));
    for column in [
        "phone_number",
        "city",
        "country",
        "professional_summary",
        "professional_summary_english",
    ] {
        out.insert(column.into(), Json::Null);
    }
    out.insert("is_draft".into(), Json::Bool(true));
    out.insert("draft_data".into(), Json::Object(Map::new()));
    rails_session::as_json_encode(&Json::Object(out))
}

/// The index's JSON from `LIST_SQL`'s rows.
fn list_as_json(rows: &[String]) -> Result<String, String> {
    let mut list = Vec::with_capacity(rows.len());
    for row in rows {
        let Json::Object(fields) =
            serde_json::from_str::<Json>(row).map_err(|e| format!("row: {e}"))?
        else {
            return Err("a row that is not an object".into());
        };
        let names: Vec<&str> = fields.keys().map(String::as_str).collect();
        let expected: Vec<&str> = LIST_COLUMNS.iter().map(|(name, _)| *name).collect();
        if names != expected {
            return Err(format!("columns {names:?}"));
        }
        let mut out = Map::with_capacity(fields.len() + 2);
        let mut id = None;
        for ((name, kind), (_, value)) in LIST_COLUMNS.iter().zip(fields) {
            let value = resumes::attribute(*kind, value).map_err(|why| format!("{name}: {why}"))?;
            if *name == "id" {
                id = value.as_i64();
            }
            out.insert((*name).to_string(), value);
        }
        let id = id.ok_or("a row with no id")?;
        out.insert(
            "pdf_url".into(),
            Json::String(format!("/resumes/{id}/generate_pdf")),
        );
        out.insert("is_cv_builder".into(), Json::Bool(true));
        list.push(Json::Object(out));
    }
    Ok(rails_session::as_json_encode(&Json::Array(list)))
}

pub async fn serve(
    index: Arc<ResumeIndex>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let path = req.uri().path();
    let keys = index.site.keys();
    // The request (its body is not `Sync`) is not borrowed across the queries' `await`.
    let read = match path {
        "/resumes/new" if req.method() == Method::GET => {
            Visit::read_signed_in_flashed(&req, keys, &[])
                .map(|(visit, user, flash)| (true, (visit, user), flash.alert))
        }
        "/resumes" => Visit::read_signed_in_json(&req, keys, false).map(|read| (false, read, None)),
        "/resumes.json" => {
            Visit::read_signed_in_json(&req, keys, true).map(|read| (false, read, None))
        }
        _ => return original::fallback("resume_index", "other-route", State(original), req).await,
    };
    // `respond_to` lists `format.html` first: `*/*` is the HTML list, which Rails answers.
    let read = read.map(|(new, (mut visit, user), flash_alert)| {
        visit.html_first();
        (new, (visit, user), flash_alert)
    });
    let base_url = html::base_url(req.headers());
    if let (Some((new, (visit, user), flash_alert)), Some(base_url)) = (read, base_url)
        && (new || visit.format == Format::Json)
    {
        let fullpath = resume_edit::original_fullpath(req.uri());
        if let Some(response) = index
            .answer(visit, user, new, flash_alert, base_url, fullpath)
            .await
        {
            return response;
        }
    }
    original::fallback("resume_index", "declined", State(original), req).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn draft(data: Option<&str>) -> Draft {
        (7, data.map(Into::into), None, None, false)
    }

    #[test]
    fn reads_the_step_as_current_draft_step_does() {
        let step = |v: Json| current_draft_step(&v);
        assert_eq!(step(Json::Null), Some(1));
        assert_eq!(step(json!({})), Some(1));
        assert_eq!(step(json!({"current_step": 3, "step": 2})), Some(3));
        assert_eq!(step(json!({"current_step": null, "step": 2})), Some(2));
        assert_eq!(step(json!({"current_step": false, "step": "4"})), Some(4));
        assert_eq!(step(json!({"step": ""})), Some(0));
        assert_eq!(step(json!({"step": -1})), Some(-1));
        for refused in [
            json!([]),
            json!("x"),
            json!({"step": true}),
            json!({"step": 2.0}),
            json!({"step": "2a"}),
            json!({"step": " 2"}),
            json!({"step": [2]}),
        ] {
            assert_eq!(step(refused.clone()), None, "{refused}");
        }
    }

    #[test]
    fn finds_an_empty_starter_draft_as_the_model_does() {
        assert_eq!(empty_starter_step(&draft(None)), Some(Some(1)));
        assert_eq!(empty_starter_step(&draft(Some("{}"))), Some(Some(1)));
        assert_eq!(
            empty_starter_step(&draft(Some(r#"{"step":0,"complete_name":"Sara"}"#))),
            Some(Some(0))
        );
        assert_eq!(
            empty_starter_step(&draft(Some(r#"{"step":2}"#))),
            Some(None)
        );
        assert_eq!(
            empty_starter_step(&draft(Some(
                r#"{"education":"[]","skills":[],"languages":""}"#
            ))),
            Some(Some(1))
        );
        assert_eq!(
            empty_starter_step(&draft(Some(
                r#"{"education":"[{\"degree\":\"\",\"current\":true}]"}"#
            ))),
            Some(Some(1))
        );
        assert_eq!(
            empty_starter_step(&draft(Some(r#"{"education":"[{\"degree\":\"BSc\"}]"}"#))),
            Some(None)
        );
        assert_eq!(
            empty_starter_step(&draft(Some(r#"{"skills":[{"skill_names":["", "Go"]}]}"#))),
            Some(None)
        );
        assert_eq!(empty_starter_step(&draft(Some("not json"))), None);
        assert_eq!(
            empty_starter_step(&draft(Some(r#"{"education":"[oops"}"#))),
            None
        );
        let with = |summary: Option<&str>, rows: bool| {
            empty_starter_step(&(7, None, summary.map(Into::into), None, rows))
        };
        assert_eq!(with(Some(" \u{3000}"), false), Some(Some(1)));
        assert_eq!(with(Some("Hi"), false), Some(None));
        assert_eq!(with(None, true), Some(None));
    }

    #[test]
    fn field_content_as_present_and_strip_read_it() {
        assert!(!field_has_content(&json!("  \u{a0}")));
        assert!(!field_has_content(&json!("\u{0}\n")));
        assert!(field_has_content(&json!("x")));
        assert!(field_has_content(&json!(0)));
        assert!(!field_has_content(&json!(true)));
        assert!(!field_has_content(&json!({})));
        assert!(field_has_content(&json!({"a": null})));
        assert!(!field_has_content(&json!(["", null, [false]])));
        assert!(field_has_content(&json!(["", ["x"]])));
        // `Array(hash)` gives pairs, not hashes; a scalar is no hash.
        assert_eq!(collection_has_content(&json!({"a": "x"})), Some(false));
        assert_eq!(collection_has_content(&json!("5")), Some(false));
        assert_eq!(collection_has_content(&json!(" ")), Some(false));
        let deep = format!("{}{}", "[".repeat(101), "]".repeat(101));
        assert_eq!(collection_has_content(&Json::String(deep)), None);
    }

    #[test]
    fn prints_the_new_draft_as_to_json_does() {
        assert_eq!(
            new_resume_json(9, "sara<1>", "sara<1>@x.test"),
            r#"{"id":9,"complete_name":"sara\u003c1\u003e","email":"sara\u003c1\u003e@x.test","phone_number":null,"city":null,"country":null,"professional_summary":null,"professional_summary_english":null,"is_draft":true,"draft_data":{}}"#
        );
    }

    #[test]
    fn lists_the_resumes_as_the_index_json_does() {
        let row = r#"{"id":7,"complete_name":"Sara","email":null,"phone_number":null,"city":null,"country":null,"professional_summary":"ملخص","professional_summary_english":"Sum","created_at":"2026-11-01T09:31:15.1239","updated_at":"2026-11-01T09:32:15"}"#;
        assert_eq!(
            list_as_json(&[row.to_string()]),
            Ok(r#"[{"id":7,"complete_name":"Sara","email":null,"phone_number":null,"city":null,"country":null,"professional_summary":"ملخص","professional_summary_english":"Sum","created_at":"2026-11-01T09:31:15.123Z","updated_at":"2026-11-01T09:32:15.000Z","pdf_url":"/resumes/7/generate_pdf","is_cv_builder":true}]"#.to_string())
        );
        assert_eq!(list_as_json(&[]), Ok("[]".to_string()));
        assert!(list_as_json(&[r#"{"id":7}"#.to_string()]).is_err());
    }
}
