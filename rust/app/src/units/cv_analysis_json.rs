//! `GET /cv-analysis/:id.json`: one of the signed-in user's CV analyses with its results, for the
//! iOS app (plans/2026-12-16-ios-app.md). Rails routes the path to `CvAnalysesController#show`,
//! which has no JSON template: with the switch set to `original`, Rails answers as before.
//!
//! Only GET and HEAD of the `.json` form are answered here; the HTML page (`/cv-analysis/7`) and
//! every other method go to Rails unchanged. Who is signed in is read as `units::api_me` reads
//! it: a request the reader refuses gets 401. Another user's analysis, or none, gets 404.
//! `results` is `analysis_results` as stored (floats included: there is no Rails twin to match),
//! and `null` until the status is `completed`. `extracted_text`, the one encrypted column, is not
//! read.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::response::Response;
use serde_json::{Map, Value as Json};

use super::api_me::error;
use super::html::{Site, Visit};
use super::json_api::{self, object};
use crate::original::{self, Original};
use crate::rails_session::{self, PgUsers};

/// Kill switch: `RUST_ANYTHING_UNIT_CV_ANALYSIS_JSON=original` leaves the path to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_CV_ANALYSIS_JSON";

pub const PATH: &str = "/cv-analysis/{id}";

/// The analysis id when the path is `/cv-analysis/<id>.json` with a plain id.
fn route(path: &str) -> Option<i64> {
    let segment = path.strip_prefix("/cv-analysis/")?;
    match json_api::record_id(segment)? {
        (id, true) => Some(id),
        (_, false) => None,
    }
}

pub struct CvAnalysisJson {
    site: Arc<Site>,
    db: PgUsers,
}

impl CvAnalysisJson {
    pub fn new(site: Arc<Site>, db: PgUsers) -> Self {
        Self { site, db }
    }

    async fn answer(&self, read: Option<(Visit, rails_session::WardenUser)>, id: i64) -> Response {
        let Some((mut visit, user)) = read else {
            return error(StatusCode::UNAUTHORIZED, "unauthorized");
        };
        let user = match self.db.session_user(&user).await {
            Ok(Some(user)) => user,
            Ok(None) => return error(StatusCode::UNAUTHORIZED, "unauthorized"),
            Err(why) => {
                eprintln!("front door: {SWITCH}: finding the user: {why}");
                return error(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
            }
        };
        // As in `api_me`: the JSON prints no text, so a locale Rails would write back is ignored.
        let _ = visit.sign_in(&user.locale);
        let row = sqlx::query_scalar::<_, String>(
            "SELECT row_to_json(t)::text FROM (SELECT id, status, language, target_job, \
             analysis_results FROM cv_analyses WHERE id = $1 AND user_id = $2 LIMIT 1) t",
        )
        .bind(id)
        .bind(user.id)
        .fetch_optional(self.db.pool())
        .await
        .map_err(|e| e.to_string())
        .and_then(|row| row.as_deref().map(object).transpose());
        let body = match row.and_then(|row| row.as_ref().map(analysis_json).transpose()) {
            Ok(Some(body)) => body,
            Ok(None) => return error(StatusCode::NOT_FOUND, "not_found"),
            Err(why) => {
                eprintln!("front door: {SWITCH}: analysis {id}: {why}");
                return error(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
            }
        };
        visit
            .respond_json(&self.site, rails_session::as_json_encode(&body))
            .unwrap_or_else(|| error(StatusCode::SERVICE_UNAVAILABLE, "unavailable"))
    }
}

/// The 200 body for a found row.
fn analysis_json(row: &Map<String, Json>) -> Result<Json, String> {
    let status = json_api::text_or_null(row, "status")?;
    let results = if status.as_str() == Some("completed") {
        json_api::field(row, "analysis_results")?.clone()
    } else {
        Json::Null
    };
    let mut out = Map::new();
    out.insert("id".into(), json_api::integer_or_null(row, "id")?);
    out.insert("status".into(), status);
    out.insert("language".into(), json_api::text_or_null(row, "language")?);
    out.insert(
        "target_job".into(),
        json_api::text_or_null(row, "target_job")?,
    );
    out.insert("results".into(), results);
    Ok(Json::Object(out))
}

pub async fn serve(
    analyses: Arc<CvAnalysisJson>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let read = matches!(*req.method(), Method::GET | Method::HEAD);
    match route(req.uri().path()).filter(|_| read) {
        Some(id) => {
            // The request (its body is not `Sync`) is not borrowed across the query's `await`.
            let visit = Visit::read_signed_in_json(&req, analyses.site.keys(), true);
            analyses.answer(visit, id).await
        }
        None => original::proxy(State(original), req).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_only_the_json_form() {
        assert_eq!(route("/cv-analysis/7.json"), Some(7));
        for path in [
            "/cv-analysis/7",
            "/cv-analysis/07.json",
            "/cv-analysis/7.xml",
            "/cv-analysis/7abc.json",
            "/cv-analysis/.json",
            "/cv-analysis/7/status.json",
        ] {
            assert_eq!(route(path), None, "{path}");
        }
    }

    fn row(status: &str) -> Map<String, Json> {
        object(&format!(
            r#"{{"id":7,"status":"{status}","language":"en","target_job":null,"analysis_results":{{"overall_score":7.5,"sections":[{{"name":"skills","score":8}}]}}}}"#
        ))
        .expect("row")
    }

    #[test]
    fn results_pass_through_when_completed() {
        assert_eq!(
            analysis_json(&row("completed")).map(|j| rails_session::as_json_encode(&j)),
            Ok(r#"{"id":7,"status":"completed","language":"en","target_job":null,"results":{"overall_score":7.5,"sections":[{"name":"skills","score":8}]}}"#.to_string())
        );
    }

    #[test]
    fn results_are_null_until_completed() {
        for status in ["pending", "processing", "failed"] {
            assert_eq!(
                analysis_json(&row(status)).map(|j| j["results"].clone()),
                Ok(Json::Null),
                "{status}"
            );
        }
    }
}
