//! The imports pack's polling endpoints, read-only, for a signed-in user (packs/imports):
//! CvImportsController's `status` and `show` (`GET /cv-import/:id/status`, `GET /cv-import/:id`),
//! which CvImportModal polls, and LinkedinImportsController's `status` as JSON
//! (`GET /linkedin-import/:id/status.json`), which the LinkedIn page polls.
//!
//! As Rails answers them:
//! - who: a signed-in user as for the résumé sections (`Visit::read_signed_in_json`,
//!   `PgUsers::session_user`, the locale as `switch_locale` picks it); anyone else goes to Rails.
//! - the format: CvImportsController renders JSON whatever the format, so a `.json` path, no
//!   `Accept`, a browser's, `application/json`, `*/*` or `text/html` all get it (with
//!   `Vary: Accept` when Rails read `Accept`); LinkedIn's `status` renders JSON only for the JSON
//!   format (`.json` or `application/json`), its HTML page stays in Rails.
//! - the row: `current_user.<imports>.find(id)` (a CV import's id cast as Active Record casts it,
//!   with no Rails). A CV import that is not the user's is Rails' JSON 404
//!   (`{"success":false,"error":"Import not found"}`); a LinkedIn one redirects to the page with
//!   the alert.
//! - `parsed_data` (`jsonb`) as Ruby decodes and encodes it (`json_api::plain`); what it might read
//!   otherwise leaves the request to Rails.
//!
//! The uploads (`POST /cv-import`, `POST /linkedin-import`) are `ai_writes::cv_import` and
//! `ai_writes::linkedin_import`; `units::linkedin_pages::routes` routes the LinkedIn paths.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde_json::{Map, Value as Json};

use super::html::{Format, Site, Visit};
use super::json_api::{self, object};
use crate::original::{self, Original};
use crate::rails_session::{self, PgUsers};

/// Kill switch: `RUST_ANYTHING_UNIT_IMPORTS=original` leaves these endpoints to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_IMPORTS";

/// The routes (config/routes.rb's `cv-import` and `linkedin-import` paths); the handler picks
/// the actions it answers and sends the rest to Rails.
pub const PATHS: [&str; 3] = [
    "/cv-import/{id}",
    "/cv-import/{id}/{action}",
    "/linkedin-import/{id}/{action}",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Endpoint {
    CvImportStatus,
    CvImportShow,
    LinkedinStatus,
}

impl Endpoint {
    fn table(self) -> &'static str {
        match self {
            Endpoint::CvImportStatus | Endpoint::CvImportShow => "cv_imports",
            Endpoint::LinkedinStatus => "linkedin_imports",
        }
    }
}

pub struct Imports {
    site: Arc<Site>,
    db: PgUsers,
}

impl Imports {
    pub fn new(site: Arc<Site>, db: PgUsers) -> Self {
        Self { site, db }
    }

    async fn answer(
        &self,
        req_visit: (Visit, rails_session::WardenUser),
        endpoint: Endpoint,
        id: i64,
        base_url: Option<String>,
    ) -> Option<Response> {
        let (mut visit, user) = req_visit;
        // LinkedinImportsController#status: `respond_to` renders JSON for the JSON format only.
        if endpoint == Endpoint::LinkedinStatus && visit.format != Format::Json {
            return None;
        }
        let user = self
            .db
            .session_user(&user)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding the user: {why}"))
            .ok()??;
        visit.sign_in_as(user.id, &user.locale).await?;
        let row = self
            .find(endpoint, user.id, id)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding the import: {why}"))
            .ok()?;
        let Some(row) = row else {
            // `set_cv_import`'s JSON 404; `set_linkedin_import`'s redirect with the alert.
            return match endpoint {
                Endpoint::LinkedinStatus => {
                    visit.set_flash("alert", "Import not found".to_string());
                    visit.redirect(&self.site, &format!("{}/linkedin-import", base_url?))
                }
                _ => visit.respond_json_status(
                    &self.site,
                    rails_session::as_json_encode(&serde_json::json!({
                        "success": false,
                        "error": "Import not found",
                    })),
                    StatusCode::NOT_FOUND,
                ),
            };
        };
        let (status, body) = render(endpoint, &row)
            .map_err(|why| eprintln!("front door: {SWITCH}: {} {id}: {why}", endpoint.table()))
            .ok()?;
        let body = rails_session::as_json_encode(&body);
        if status == StatusCode::OK {
            visit.respond_json(&self.site, body)
        } else {
            visit.respond_json_status(&self.site, body, status)
        }
    }

    /// `current_user.<imports>.find(id)`: the columns the actions read.
    async fn find(
        &self,
        endpoint: Endpoint,
        user_id: i64,
        id: i64,
    ) -> Result<Option<Map<String, Json>>, String> {
        let sql = match endpoint.table() {
            "cv_imports" => {
                "SELECT row_to_json(t)::text FROM (SELECT status, error_message, parsed_data \
                 FROM cv_imports WHERE user_id = $1 AND id = $2 LIMIT 1) t"
            }
            _ => {
                "SELECT row_to_json(t)::text FROM (SELECT status, error_message, parsed_data \
                 FROM linkedin_imports WHERE user_id = $1 AND id = $2 LIMIT 1) t"
            }
        };
        let row = sqlx::query_scalar::<_, String>(sql)
            .bind(user_id)
            .bind(id)
            .fetch_optional(self.db.pool())
            .await
            .map_err(|e| e.to_string())?;
        row.as_deref().map(object).transpose()
    }
}

/// The action's JSON and status for a found row.
fn render(endpoint: Endpoint, row: &Map<String, Json>) -> Result<(StatusCode, Json), String> {
    let status = json_api::text_or_null(row, "status")?;
    let is = |name: &str| status.as_str() == Some(name);
    let completed = is("completed");
    let parsed_data = || json_api::json_column(row, "parsed_data");
    match endpoint {
        Endpoint::CvImportStatus | Endpoint::LinkedinStatus => {
            let mut out = Map::new();
            out.insert("status".into(), status.clone());
            out.insert(
                "error_message".into(),
                json_api::text_or_null(row, "error_message")?,
            );
            out.insert("completed".into(), Json::Bool(completed));
            out.insert("failed".into(), Json::Bool(is("failed")));
            out.insert("processing".into(), Json::Bool(is("processing")));
            out.insert(
                "parsed_data".into(),
                if completed {
                    parsed_data()?
                } else {
                    Json::Null
                },
            );
            Ok((StatusCode::OK, Json::Object(out)))
        }
        Endpoint::CvImportShow if completed => {
            let mut out = Map::new();
            out.insert("success".into(), Json::Bool(true));
            out.insert("parsed_data".into(), parsed_data()?);
            Ok((StatusCode::OK, Json::Object(out)))
        }
        Endpoint::CvImportShow => {
            let mut out = Map::new();
            out.insert("success".into(), Json::Bool(false));
            out.insert(
                "error".into(),
                Json::String("Import not yet completed".into()),
            );
            out.insert("status".into(), status);
            Ok((StatusCode::UNPROCESSABLE_ENTITY, Json::Object(out)))
        }
    }
}

/// The endpoint, record id and whether the path named `.json`. `None` for any other path.
fn route(path: &str) -> Option<(Endpoint, i64, bool)> {
    if let Some(rest) = path.strip_prefix("/cv-import/") {
        return match rest.split_once('/') {
            None => {
                let (id, json) = json_api::record_id(rest)?;
                Some((Endpoint::CvImportShow, id, json))
            }
            Some((id, action)) => {
                // `find` casts the id as Active Record does (`12abc` is 12); `status` renders
                // JSON whatever the format, so `.xml` is as `.json`.
                let id = super::resume_show::record_id(id)?;
                let json = match action {
                    "status.xml" => true,
                    action => json_api::action(action, "status")?,
                };
                Some((Endpoint::CvImportStatus, id, json))
            }
        };
    }
    let rest = path.strip_prefix("/linkedin-import/")?;
    let (id, action) = rest.split_once('/')?;
    let id = json_api::plain_id(id)?;
    Some((
        Endpoint::LinkedinStatus,
        id,
        json_api::action(action, "status")?,
    ))
}

pub async fn serve(
    imports: Arc<Imports>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    if let Some((endpoint, id, json)) = route(req.uri().path()) {
        // The request (its body is not `Sync`) is not borrowed across the queries' `await`.
        let base_url = super::html::base_url(req.headers());
        if let Some(read) = Visit::read_signed_in_json(&req, imports.site.keys(), json)
            && let Some(response) = imports.answer(read, endpoint, id, base_url).await
        {
            return response;
        }
    }
    original::fallback("imports", "declined", State(original), req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes() {
        assert_eq!(
            route("/cv-import/5/status"),
            Some((Endpoint::CvImportStatus, 5, false))
        );
        assert_eq!(
            route("/cv-import/5/status.json"),
            Some((Endpoint::CvImportStatus, 5, true))
        );
        assert_eq!(
            route("/cv-import/5"),
            Some((Endpoint::CvImportShow, 5, false))
        );
        assert_eq!(
            route("/cv-import/5.json"),
            Some((Endpoint::CvImportShow, 5, true))
        );
        assert_eq!(
            route("/linkedin-import/5/status.json"),
            Some((Endpoint::LinkedinStatus, 5, true))
        );
        assert_eq!(
            route("/cv-import/5/status.xml"),
            Some((Endpoint::CvImportStatus, 5, true))
        );
        for path in [
            "/cv-import/5/edit",
            "/linkedin-import/5",
            "/linkedin-import/5/save-to-cv",
            "/linkedin-import/5/status/x",
        ] {
            assert_eq!(route(path), None, "{path}");
        }
    }

    #[test]
    fn renders_as_the_controller() {
        let row = object(
            r#"{"status":"completed","error_message":null,"parsed_data":{"b":1,"a":"<x>"}}"#,
        )
        .expect("row");
        let (status, body) = render(Endpoint::CvImportStatus, &row).expect("body");
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            rails_session::as_json_encode(&body),
            r#"{"status":"completed","error_message":null,"completed":true,"failed":false,"processing":false,"parsed_data":{"b":1,"a":"\u003cx\u003e"}}"#
        );
        let pending =
            object(r#"{"status":"pending","error_message":null,"parsed_data":{"x":0.5}}"#)
                .expect("row");
        let (status, body) = render(Endpoint::CvImportShow, &pending).expect("body");
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            rails_session::as_json_encode(&body),
            r#"{"success":false,"error":"Import not yet completed","status":"pending"}"#
        );
        // parsed_data is only read once completed.
        assert!(render(Endpoint::CvImportStatus, &pending).is_ok());
        let float =
            object(r#"{"status":"completed","error_message":null,"parsed_data":{"x":0.5}}"#)
                .expect("row");
        let (_, body) = render(Endpoint::CvImportShow, &float).expect("body");
        assert_eq!(
            rails_session::as_json_encode(&body),
            r#"{"success":true,"parsed_data":{"x":0.5}}"#
        );
        let big = object(
            r#"{"status":"completed","error_message":null,"parsed_data":{"x":100000000000000000000}}"#,
        )
        .expect("row");
        assert!(render(Endpoint::CvImportShow, &big).is_err());
    }
}
