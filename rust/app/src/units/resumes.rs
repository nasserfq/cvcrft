//! The résumé builder's section endpoints, read-only, for a signed-in user: ResumesController's
//! `experiences`, `skills_section`, `educations`, `certifications_section` and
//! `languages_section` (`GET /resumes/:id/<section>`), which the builder (MultiStepResumeForm)
//! fetches in parallel when it opens a résumé. Each answers `render json:` of the section's rows
//! `as_json`, with the session cookie, locale cookie and headers ApplicationController and
//! production add (`units::html`).
//!
//! As Rails finds them:
//! - the user: Warden's user from the session (`Visit::read_signed_in`), found in `users` with its
//!   salt still matching (`PgUsers::session_user`). Anyone else (signed out, a stale session, a
//!   remember-me cookie, a flash) goes to Rails, which redirects to `/login` and stores the return
//!   path and flash, or answers 401 to JSON.
//! - the locale: `switch_locale` with the user's saved locale; when Rails would save another one on
//!   the user (`update_column`), Rails answers.
//! - the résumé: `current_user.resumes.find(params[:id])`, so another user's résumé or none at all
//!   is Rails' 404 page. An id that is not plain digits (Rails casts `12abc` to 12) goes to Rails.
//! - the rows: the same query as the association, read as `row_to_json` so the keys come in the
//!   table's column order, as `as_json` lists the attributes. Timestamps print as
//!   `xmlschema(3)`, `json` columns and the JSON-serialized `skills.skill_names` as Ruby decodes
//!   and encodes them; a float anywhere in them (Ruby and serde print some differently), an
//!   unknown column or type, or anything else unexpected leaves the request to Rails.
//!
//! With no Rails, the routes with `.json` too (`JSON_PATHS`): the same JSON, and PublicExceptions'
//! JSON 404 for a résumé that is not the user's.
//!
//! Rails keeps each section in `Rails.cache` for 10 minutes (Solid Cache in production) and
//! nothing clears it when the résumé changes, so for up to 10 minutes after an edit Rails may
//! answer an older copy where Rust answers what the database holds now.

use std::path::Path;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::response::Response;
use serde_json::{Map, Value as Json};

use super::html::{self, Site, Visit};
use crate::original::{self, Original};
use crate::rails_session::{self, PgUsers, WardenUser};

/// Kill switch: `RUST_ANYTHING_UNIT_RESUMES=original` leaves the section endpoints to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_RESUMES";

/// The routes, as `config/routes.rb`'s `resources :resumes` member GETs.
pub const PATHS: [&str; 5] = [
    "/resumes/{id}/experiences",
    "/resumes/{id}/skills_section",
    "/resumes/{id}/educations",
    "/resumes/{id}/certifications_section",
    "/resumes/{id}/languages_section",
];

/// The same routes with `.json` (the routes' `(.:format)`), which Rust serves only with no Rails
/// behind the front door: `render json:` answers whatever the format.
pub const JSON_PATHS: [&str; 5] = [
    "/resumes/{id}/experiences.json",
    "/resumes/{id}/skills_section.json",
    "/resumes/{id}/educations.json",
    "/resumes/{id}/certifications_section.json",
    "/resumes/{id}/languages_section.json",
];

/// `ActiveRecord::RecordNotFound` from `set_resume` (another user's résumé, or none), with no
/// Rails behind the front door: PublicExceptions' JSON 404, else public/404.html. No cookies (the
/// error skips the session middleware's write).
pub(super) fn record_not_found(visit: &Visit) -> Option<Response> {
    let request_id = Some(visit.request_id());
    Some(match visit.format {
        html::Format::Json => super::not_found::json_not_found(false, request_id, visit.started()),
        html::Format::Html | html::Format::Any => html::not_found(
            super::not_found::pages()?.page(visit),
            false,
            request_id,
            visit.started(),
        ),
    })
}

/// How a column's value reaches the JSON, as Active Record types it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    /// `bigint`, `integer`.
    Integer,
    /// `character varying`, `text`.
    Text,
    Boolean,
    /// `timestamp(6) without time zone`, read as UTC: `xmlschema(3)`.
    Timestamp,
    /// A `json` column: decoded, then encoded again.
    Json,
    /// A text column `serialize`d with `coder: JSON` (`ActiveRecord::Coders::JSON`): blank is nil,
    /// anything else decoded.
    SerializedJson,
}

/// One section: its table, the association's query (each row as `row_to_json`, columns in table
/// order), and the columns db/schema.rb gives it.
pub(super) struct Section {
    pub(super) table: &'static str,
    pub(super) sql: &'static str,
    pub(super) columns: &'static [(&'static str, Kind)],
}

const TIMESTAMPS: [(&str, Kind); 2] = [
    ("created_at", Kind::Timestamp),
    ("updated_at", Kind::Timestamp),
];

const WORK_EXPERIENCES: &[(&str, Kind)] = &[
    ("id", Kind::Integer),
    ("resume_id", Kind::Integer),
    ("company", Kind::Text),
    ("position", Kind::Text),
    ("start_date", Kind::Text),
    ("end_date", Kind::Text),
    ("arabic_description", Kind::Text),
    ("english_description", Kind::Text),
    ("ats_keywords", Kind::Json),
    TIMESTAMPS[0],
    TIMESTAMPS[1],
    ("job_title", Kind::Text),
    ("responsibilities", Kind::Text),
    ("is_current", Kind::Boolean),
];

const SKILLS: &[(&str, Kind)] = &[
    ("id", Kind::Integer),
    ("resume_id", Kind::Integer),
    ("name", Kind::Text),
    ("level", Kind::Text),
    ("category", Kind::Text),
    TIMESTAMPS[0],
    TIMESTAMPS[1],
    ("skill_names", Kind::SerializedJson),
];

const EDUCATIONS: &[(&str, Kind)] = &[
    ("id", Kind::Integer),
    ("resume_id", Kind::Integer),
    ("degree", Kind::Text),
    ("institution", Kind::Text),
    ("start_date", Kind::Text),
    ("end_date", Kind::Text),
    ("gpa", Kind::Text),
    ("is_current", Kind::Boolean),
    TIMESTAMPS[0],
    TIMESTAMPS[1],
];

const CERTIFICATIONS: &[(&str, Kind)] = &[
    ("id", Kind::Integer),
    ("resume_id", Kind::Integer),
    ("name", Kind::Text),
    ("organization", Kind::Text),
    ("date", Kind::Text),
    TIMESTAMPS[0],
    TIMESTAMPS[1],
];

const LANGUAGES: &[(&str, Kind)] = &[
    ("id", Kind::Integer),
    ("resume_id", Kind::Integer),
    ("language", Kind::Text),
    ("proficiency", Kind::Text),
    TIMESTAMPS[0],
    TIMESTAMPS[1],
];

/// `@resume.<association>` with no order, as the edit page loads it (`ASSOCIATIONS`) and the
/// section endpoints other than `experiences` render it.
fn plain(table: &str) -> Option<Section> {
    let (table, sql, columns) = match table {
        "work_experiences" => (
            "work_experiences",
            "SELECT row_to_json(\"work_experiences\")::text FROM \"work_experiences\" \
             WHERE \"work_experiences\".\"resume_id\" = $1",
            WORK_EXPERIENCES,
        ),
        "skills" => (
            "skills",
            "SELECT row_to_json(\"skills\")::text FROM \"skills\" \
             WHERE \"skills\".\"resume_id\" = $1",
            SKILLS,
        ),
        "educations" => (
            "educations",
            "SELECT row_to_json(\"educations\")::text FROM \"educations\" \
             WHERE \"educations\".\"resume_id\" = $1",
            EDUCATIONS,
        ),
        "certifications" => (
            "certifications",
            "SELECT row_to_json(\"certifications\")::text FROM \"certifications\" \
             WHERE \"certifications\".\"resume_id\" = $1",
            CERTIFICATIONS,
        ),
        "languages" => (
            "languages",
            "SELECT row_to_json(\"languages\")::text FROM \"languages\" \
             WHERE \"languages\".\"resume_id\" = $1",
            LANGUAGES,
        ),
        _ => return None,
    };
    Some(Section {
        table,
        sql,
        columns,
    })
}

/// The edit page's associations, in the order new.html.erb prints them: the table and the
/// `window.resumeData` key it fills.
pub(super) const ASSOCIATIONS: [(&str, &str); 5] = [
    ("work_experiences", "work_experience"),
    ("skills", "skills"),
    ("educations", "education"),
    ("certifications", "certifications"),
    ("languages", "languages"),
];

/// An association of the edit page (`ASSOCIATIONS`).
pub(super) fn association(table: &str) -> Option<Section> {
    plain(table)
}

/// The section an endpoint renders: `@resume.work_experiences.order(start_date: :asc)` for
/// `experiences`, the plain association (no order) for the others.
pub(super) fn section(endpoint: &str) -> Option<Section> {
    match endpoint {
        "experiences" => Some(Section {
            table: "work_experiences",
            sql: "SELECT row_to_json(\"work_experiences\")::text FROM \"work_experiences\" \
                  WHERE \"work_experiences\".\"resume_id\" = $1 \
                  ORDER BY \"work_experiences\".\"start_date\" ASC",
            columns: WORK_EXPERIENCES,
        }),
        "skills_section" => plain("skills"),
        "educations" => plain("educations"),
        "certifications_section" => plain("certifications"),
        "languages_section" => plain("languages"),
        _ => None,
    }
}

/// A section's rows, each as `row_to_json` writes it.
pub(super) async fn rows(
    db: &PgUsers,
    section: &Section,
    resume_id: i64,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(section.sql)
        .bind(resume_id)
        .fetch_all(db.pool())
        .await
}

pub struct Resumes {
    site: Arc<Site>,
    db: PgUsers,
    /// public/404.html, Rails' answer to `RecordNotFound`.
    not_found: html::NotFoundPages,
}

impl Resumes {
    /// Reads public/404.html under the Rails root.
    pub fn load(root: &Path, site: Arc<Site>, db: PgUsers) -> Result<Self, String> {
        let not_found = html::NotFoundPages::load(root)?;
        Ok(Self {
            site,
            db,
            not_found,
        })
    }

    /// The section, Rails' 404, or `None` when Rails should answer.
    async fn answer(&self, mut visit: Visit, user: WardenUser, path: &str) -> Option<Response> {
        let (id, section) = route(path)?;
        let user = self
            .db
            .session_user(&user)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding the user: {why}"))
            .ok()??;
        visit.sign_in_as(user.id, &user.locale).await?;
        let owned = self
            .owns(user.id, id)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding the résumé: {why}"))
            .ok()?;
        if !owned && visit.format == html::Format::Json {
            return Some(super::not_found::json_not_found(
                visit.head(),
                Some(visit.request_id()),
                visit.started(),
            ));
        }
        if !owned {
            return Some(html::not_found(
                self.not_found.page(&visit),
                visit.head(),
                Some(visit.request_id()),
                visit.started(),
            ));
        }
        let rows = rows(&self.db, &section, id)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: reading {}: {why}", section.table))
            .ok()?;
        let body = rows_as_json(&rows, section.columns)
            .map_err(|why| {
                eprintln!(
                    "front door: {SWITCH}: {} of résumé {id}: {why}",
                    section.table
                );
            })
            .ok()?;
        visit.respond_json(&self.site, body)
    }

    /// `current_user.resumes.find(id)` finds a row.
    async fn owns(&self, user_id: i64, id: i64) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar::<_, i32>(
            "SELECT 1 FROM \"resumes\" WHERE \"resumes\".\"user_id\" = $1 AND \"resumes\".\"id\" = $2 LIMIT 1",
        )
        .bind(user_id)
        .bind(id)
        .fetch_optional(self.db.pool())
        .await
        .map(|row| row.is_some())
    }
}

pub async fn serve(
    resumes: Arc<Resumes>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    // With no Rails behind the front door: any plain query key, and an XHR, read as Rails reads
    // them (the sections render JSON whatever the request asks for).
    let no_original = super::not_found::no_original();
    let lenient = (no_original && req.headers().contains_key("x-requested-with"))
        .then(|| html::without_header(&req, "x-requested-with"))
        .flatten();
    let harmless: &[&str] = if no_original {
        &[html::ANY_QUERY_KEY]
    } else {
        &[]
    };
    // The request (its body is not `Sync`) is not borrowed across the queries' `await`.
    let json_path = no_original && req.uri().path().ends_with(".json");
    let read = if json_path {
        Visit::read_signed_in_json_flashed_with(
            lenient.as_ref().unwrap_or(&req),
            resumes.site.keys(),
            true,
            harmless,
        )
        .map(|(visit, user, _)| (visit, user))
    } else {
        Visit::read_signed_in_with(
            lenient.as_ref().unwrap_or(&req),
            resumes.site.keys(),
            harmless,
        )
    };
    if let Some((visit, user)) = read {
        let path = req.uri().path().to_string();
        if let Some(response) = resumes.answer(visit, user, &path).await {
            return response;
        }
    }
    original::fallback("resumes", "declined", State(original), req).await
}

/// The résumé id and section a path names. `None` for an id that is not plain digits, which Rails
/// reads its own way (`12abc` is 12, `abc` none), or one past `bigint`.
fn route(path: &str) -> Option<(i64, Section)> {
    let rest = path.strip_prefix("/resumes/")?;
    let (id, endpoint) = rest.split_once('/')?;
    if id.contains('.') {
        return None;
    }
    // With no Rails, the `.json` routes (`JSON_PATHS`).
    let endpoint = match endpoint.strip_suffix(".json") {
        Some(plain) if super::not_found::no_original() => plain,
        _ => endpoint,
    };
    Some((super::resume_show::record_id(id)?, section(endpoint)?))
}

/// `render json: rows.as_json`: the rows in order, each as Active Record serializes it, encoded as
/// `ActiveSupport::JSON.encode` does.
pub(super) fn rows_as_json(rows: &[String], columns: &[(&str, Kind)]) -> Result<String, String> {
    let rows = rows
        .iter()
        .map(|row| row_as_json(row, columns))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rails_session::as_json_encode(&Json::Array(rows)))
}

/// One record's `as_json`, from its `row_to_json`.
pub(super) fn row_as_json(row: &str, columns: &[(&str, Kind)]) -> Result<Json, String> {
    let Json::Object(fields) =
        serde_json::from_str::<Json>(row).map_err(|e| format!("row: {e}"))?
    else {
        return Err("a row that is not an object".into());
    };
    let mut out = Map::with_capacity(fields.len());
    for (name, value) in fields {
        let kind = columns
            .iter()
            .find(|(column, _)| *column == name)
            .map(|(_, kind)| *kind)
            .ok_or_else(|| format!("unknown column {name}"))?;
        let value = attribute(kind, value).map_err(|why| format!("{name}: {why}"))?;
        out.insert(name, value);
    }
    Ok(Json::Object(out))
}

/// A column's value as `as_json` prints it, from `row_to_json`'s.
pub(super) fn attribute(kind: Kind, value: Json) -> Result<Json, String> {
    match (kind, value) {
        (_, Json::Null) => Ok(Json::Null),
        (Kind::Integer, value @ Json::Number(_)) if value.is_i64() => Ok(value),
        (Kind::Text, value @ Json::String(_)) | (Kind::Boolean, value @ Json::Bool(_)) => Ok(value),
        (Kind::Timestamp, Json::String(text)) => xmlschema_ms(&text)
            .map(Json::String)
            .ok_or_else(|| format!("timestamp {text}")),
        (Kind::Json, value) => without_floats(value),
        (Kind::SerializedJson, Json::String(text)) => {
            if text.chars().all(char::is_whitespace) {
                return Ok(Json::Null);
            }
            let value = serde_json::from_str(&text).map_err(|e| format!("JSON text: {e}"))?;
            without_floats(value)
        }
        (kind, value) => Err(format!("{value} for a {kind:?} column")),
    }
}

/// The decoded value, when Ruby reads it as serde does: a float is Ruby's `Float` too, printed
/// as `Float#to_s` spells it (`as_json_encode`), but serde reads integers past `u64` as floats,
/// which Ruby keeps as `Integer` (so a float that large goes to Rails).
fn without_floats(value: Json) -> Result<Json, String> {
    fn check(value: &Json) -> bool {
        match value {
            Json::Number(n) => {
                n.is_i64() || n.is_u64() || n.as_f64().is_some_and(|f| f.abs() < 1e19)
            }
            Json::Array(items) => items.iter().all(check),
            Json::Object(fields) => fields.values().all(check),
            _ => true,
        }
    }
    if check(&value) {
        Ok(value)
    } else {
        Err("a float".into())
    }
}

/// `Time#xmlschema(3)` of a UTC time from `row_to_json`'s `timestamp` text
/// (`2026-11-01T09:30:15.123456`, the fraction trimmed of zeros or absent): milliseconds,
/// truncated, and `Z`. `None` for anything else (`infinity`, a year past 9999).
fn xmlschema_ms(text: &str) -> Option<String> {
    xmlschema(text, 3)
}

/// `Time#xmlschema(digits)` (`iso8601`) of a UTC time from `row_to_json`'s `timestamp` text: the
/// fraction to `places` digits, truncated, and `Z`.
pub(super) fn xmlschema(text: &str, places: usize) -> Option<String> {
    let b = text.as_bytes();
    let digits = |range: std::ops::Range<usize>| {
        b.get(range)
            .is_some_and(|d| d.iter().all(u8::is_ascii_digit))
    };
    let shape = b.len() >= 19
        && digits(0..4)
        && b[4] == b'-'
        && digits(5..7)
        && b[7] == b'-'
        && digits(8..10)
        && b[10] == b'T'
        && digits(11..13)
        && b[13] == b':'
        && digits(14..16)
        && b[16] == b':'
        && digits(17..19);
    if !shape {
        return None;
    }
    let fraction = match &text[19..] {
        "" => "",
        rest => {
            let digits = rest.strip_prefix('.')?;
            if digits.is_empty() || digits.len() > 6 || !digits.bytes().all(|d| d.is_ascii_digit())
            {
                return None;
            }
            digits
        }
    };
    let fraction: String = fraction
        .chars()
        .chain(std::iter::repeat('0'))
        .take(places)
        .collect();
    Some(format!("{}.{fraction}Z", &text[..19]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_plain_ids_only() {
        assert_eq!(
            route("/resumes/12/experiences").map(|(id, s)| (id, s.table)),
            Some((12, "work_experiences"))
        );
        assert_eq!(
            route("/resumes/3000000101/languages_section").map(|(id, s)| (id, s.table)),
            Some((3_000_000_101, "languages"))
        );
        for path in [
            "/resumes/12abc/experiences",
            "/resumes/abc/experiences",
            "/resumes/012/experiences",
            "/resumes//experiences",
            "/resumes/9999999999999999999/experiences",
            "/resumes/12/experiences.json",
            "/resumes/12/edit",
        ] {
            assert!(route(path).is_none(), "{path}");
        }
    }

    #[test]
    fn routes_json_paths_with_no_rails() {
        crate::units::not_found::without_original_on_this_thread();
        assert_eq!(
            route("/resumes/12/experiences.json").map(|(id, s)| (id, s.table)),
            Some((12, "work_experiences"))
        );
        assert!(route("/resumes/12/experiences.xml").is_none());
        assert!(route("/resumes/12.json/experiences").is_none());
    }

    #[test]
    fn timestamps_as_xmlschema_3() {
        assert_eq!(
            xmlschema_ms("2026-11-01T09:30:15.123456").as_deref(),
            Some("2026-11-01T09:30:15.123Z")
        );
        assert_eq!(
            xmlschema_ms("2026-11-01T09:30:15.1").as_deref(),
            Some("2026-11-01T09:30:15.100Z")
        );
        assert_eq!(
            xmlschema_ms("2026-11-01T09:30:15.999999").as_deref(),
            Some("2026-11-01T09:30:15.999Z")
        );
        assert_eq!(
            xmlschema_ms("2026-11-01T09:30:15").as_deref(),
            Some("2026-11-01T09:30:15.000Z")
        );
        for bad in [
            "infinity",
            "-infinity",
            "12026-11-01T09:30:15",
            "2026-11-01T09:30:15+03:00",
            "2026-11-01T09:30:15.",
        ] {
            assert_eq!(xmlschema_ms(bad), None, "{bad}");
        }
    }

    #[test]
    fn rows_as_active_record_serializes_them() {
        let row = r#"{"id":1,"resume_id":2,"name":null,"level":"expert","category":"<Soft> & co","created_at":"2026-11-01T09:51:15.123456","updated_at":"2026-11-01T09:51:15","skill_names":"[\"روبي\", \"a\\u2028b\"]"}"#;
        assert_eq!(
            rows_as_json(&[row.to_string()], SKILLS).as_deref(),
            Ok(
                r#"[{"id":1,"resume_id":2,"name":null,"level":"expert","category":"\u003cSoft\u003e \u0026 co","created_at":"2026-11-01T09:51:15.123Z","updated_at":"2026-11-01T09:51:15.000Z","skill_names":["روبي","a\u2028b"]}]"#
            )
        );
        assert_eq!(rows_as_json(&[], SKILLS).as_deref(), Ok("[]"));
        // Blank serialized text is nil, as Coders::JSON reads it.
        let blank = r#"{"id":1,"skill_names":" \u00a0"}"#;
        assert_eq!(
            rows_as_json(&[blank.to_string()], SKILLS).as_deref(),
            Ok(r#"[{"id":1,"skill_names":null}]"#)
        );
    }

    #[test]
    fn json_columns_keep_order_and_the_last_repeated_key() {
        let row = r#"{"id":1,"ats_keywords":[ "rails",  {"z": 1, "a": null, "z": [2, true]}, "\u00e9\/" ]}"#;
        assert_eq!(
            rows_as_json(&[row.to_string()], WORK_EXPERIENCES).as_deref(),
            Ok(r#"[{"id":1,"ats_keywords":["rails",{"z":[2,true],"a":null},"é/"]}]"#)
        );
    }

    #[test]
    fn floats_as_ruby_prints_them() {
        let row = r#"{"id":1,"ats_keywords":{"score":0.5,"n":[1e2,1.0,2.5e-7]}}"#;
        assert_eq!(
            rows_as_json(&[row.to_string()], WORK_EXPERIENCES).as_deref(),
            Ok(r#"[{"id":1,"ats_keywords":{"score":0.5,"n":[100.0,1.0,2.5e-07]}}]"#)
        );
    }

    #[test]
    fn refuses_what_rails_might_print_otherwise() {
        for row in [
            r#"{"id":1,"ats_keywords":[123456789012345678901234567890]}"#,
            r#"{"id":1,"unknown":"x"}"#,
            r#"{"id":"1"}"#,
            r#"{"id":1,"created_at":"infinity"}"#,
            r#"[1]"#,
        ] {
            assert!(
                rows_as_json(&[row.to_string()], WORK_EXPERIENCES).is_err(),
                "{row}"
            );
        }
        assert!(rows_as_json(&[r#"{"skill_names":"not json"}"#.to_string()], SKILLS).is_err());
        assert!(
            rows_as_json(
                &[r#"{"skill_names":"[123456789012345678901234567890]"}"#.to_string()],
                SKILLS
            )
            .is_err()
        );
    }

    /// Against the seeded recording database, when `RAILS_SESSION_TEST_DATABASE_URL` names it
    /// (CI's `rust` job sets it after rust/fixtures/db-reset.sh loads rust/fixtures/seed.sql): every
    /// section of every seeded résumé is byte for byte what Rails rendered into
    /// rust/fixtures/resumes.json.
    #[tokio::test]
    async fn sections_match_rails() {
        let Ok(url) = std::env::var("RAILS_SESSION_TEST_DATABASE_URL") else {
            eprintln!("RAILS_SESSION_TEST_DATABASE_URL not set: skipped");
            return;
        };
        let fixtures: Json = serde_json::from_str(
            &std::fs::read_to_string(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../fixtures/resumes.json"
            ))
            .expect("rust/fixtures/resumes.json"),
        )
        .expect("JSON");
        let options: sqlx::postgres::PgConnectOptions = url.parse().expect("a Postgres URL");
        let resumes = Resumes {
            site: Arc::new(Site::for_tests("resumes-test-not-a-secret")),
            db: PgUsers::with_options(options),
            not_found: html::NotFoundPages::default(),
        };
        let mut compared = 0;
        for (name, resume) in fixtures.as_object().expect("résumés") {
            let id = resume["id"].as_i64().expect("an id");
            for (endpoint, expected) in resume["sections"].as_object().expect("sections") {
                let section = section(endpoint).expect("a section");
                let rows = rows(&resumes.db, &section, id).await.expect("rows");
                let body = rows_as_json(&rows, section.columns).expect("JSON");
                assert_eq!(
                    body,
                    expected["body"].as_str().expect("a body"),
                    "{name} {endpoint}"
                );
                compared += 1;
            }
        }
        assert!(compared >= 20, "{compared} sections compared");
    }
}
