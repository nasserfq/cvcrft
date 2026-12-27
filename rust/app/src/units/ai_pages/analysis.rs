//! `GET /cv-analysis` (`CvAnalysesController#new`) and `GET /cv-analysis/:id` (`#show`), for a
//! signed-in user, in the app layout (`units::app_page`).
//!
//! - new: the upload form, its `form_tag` token for `POST /cv-analysis` (`units::ai_writes`
//!   answers the upload).
//! - show: the user's own analysis (`current_user.cv_analyses.find`); another's or none
//!   redirects to `/cv-analysis` with the `ux_i18n.cv_analyses.not_found` alert. Completed: the
//!   results page, its `analysis_results` printed for the React app
//!   (`entrypoints/cv_analysis_results.jsx`); otherwise the processing page, which polls the
//!   status (`units::ai_tools`).
//!
//! A session holding a flash stays with Rails; with no Rails (`SEERA_ORIGINAL=none`) Rust serves
//! it too (`Visit::read_signed_in_flashed`) and leaves the flash in the session, as these actions
//! never read it.
//!
//! `track_event` (`cv_analysis_page_viewed` on new, `cv_analysis_results_viewed` on a completed
//! show) for a visitor who consented to analytics goes through `effects::posthog` with no Rails;
//! with Rails, such a visit stays with it.
//!
//! Rails keeps: what `units::app_page` and `html::Visit` leave to it (signed out, other query
//! keys, browsers, Billing on), an id that is not plain digits (with no Rails, read as the integer
//! cast reads it: `12abc` is 12), a float in `analysis_results`
//! (`units::resumes::attribute`).

use axum::extract::Request;
use axum::http::Method;
use axum::middleware::Next;
use axum::response::Response;
use minijinja::Value;
use serde_json::Value as Json;

use super::super::app_page::{self, AppPage, Page};
use super::super::html::assets::ViteTag;
use super::super::html::{self, Visit};
use super::super::resumes::{self, Kind};
use crate::effects::posthog::{Analytics, RequestFacts};
use crate::rails_session::{self, WardenUser, request_cookie};

/// Kill switch: `RUST_ANYTHING_UNIT_CV_ANALYSIS_PAGES=original` leaves both pages to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_CV_ANALYSIS_PAGES";

const ANALYSIS_SQL: &str = "SELECT \"status\", \"language\", \"original_filename\", \
     \"analysis_results\"::text, \"target_job\", \"target_industry\", \"progress\", \
     \"error_message\" FROM \"cv_analyses\" \
     WHERE \"cv_analyses\".\"user_id\" = $1 AND \"cv_analyses\".\"id\" = $2 LIMIT 1";

type Row = (
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    i32,
    Option<String>,
);

pub struct Analysis {
    results: ViteTag,
}

struct Read {
    visit: Visit,
    analytics: Analytics,
    user: WardenUser,
    id: Option<i64>,
    base_url: String,
    fullpath: String,
}

impl Analysis {
    pub fn load(page: &AppPage) -> Result<Self, String> {
        Ok(Self {
            results: page.vite_tag("entrypoints/cv_analysis_results.jsx")?,
        })
    }

    /// The page, or Rails' answer when Rust leaves the request to it.
    pub async fn serve(&self, page: &AppPage, req: Request, next: Next) -> Response {
        if let Some(read) = read(page, &req)
            && let Some(response) = self.answer(page, read).await
        {
            return response;
        }
        next.run(req).await
    }

    async fn answer(&self, page: &AppPage, read: Read) -> Option<Response> {
        let Read {
            mut visit,
            analytics,
            user,
            id,
            base_url,
            fullpath,
        } = read;
        let viewer = page.viewer(SWITCH, &mut visit, &user).await?;
        visit.print_tokens()?;
        let views = &page.site.views;
        let Some(id) = id else {
            let content = views
                .render(
                    "cv_analyses/new.html",
                    visit.context(minijinja::context! {
                        upload_token => visit.form_token("/cv-analysis", "post"),
                    }),
                )
                .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
                .ok()?;
            let title = views.text(visit.locale, "cv_analysis.page_title").ok()?;
            analytics.track(
                viewer.user.id,
                "cv_analysis_page_viewed",
                serde_json::json!({}),
            );
            let page_parts = Page {
                route: "CvAnalysesController#new",
                title,
                content,
                base_url,
                fullpath,
                view_links: &[],
            };
            return page.respond(visit, viewer, page_parts);
        };
        let row: Option<Row> = sqlx::query_as(ANALYSIS_SQL)
            .bind(viewer.user.id)
            .bind(id)
            .fetch_optional(page.db.pool())
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding analysis {id}: {why}"))
            .ok()?;
        let Some((status, language, filename, results, job, industry, progress, error)) = row
        else {
            let alert = views
                .text(visit.locale, "ux_i18n.cv_analyses.not_found")
                .ok()?;
            visit.set_flash("alert", alert);
            return visit.redirect(&page.site, &format!("{base_url}/cv-analysis"));
        };
        let en = language.as_deref() == Some("en");
        let filename = filename.filter(|name| !app_page::blank(name));
        let show_path = format!("/cv-analysis/{id}");
        let results_link = [self.results.link.as_str()];
        let (template, route, title, links): (_, _, _, &[&str]) = if status == "completed" {
            let results = match results {
                Some(text) => serde_json::from_str::<Json>(&text).ok()?,
                None => Json::Null,
            };
            let results = resumes::attribute(Kind::Json, results).ok()?;
            // `analysis_results&.dig("overall_score") || 0`.
            let overall_score = match results.get("overall_score") {
                None | Some(Json::Null | Json::Bool(false)) => Json::from(0),
                Some(score) => score.clone(),
            };
            let tracked = serde_json::json!({
                "analysis_id": id,
                "overall_score": overall_score,
            });
            let text = |value: Option<String>| Json::String(value.unwrap_or_default());
            let language = language.filter(|l| !app_page::blank(l));
            let analysis = minijinja::context! {
                en,
                filename,
                results_json => rails_session::as_json_encode(&results),
                language_json => rails_session::as_json_encode(
                    &Json::String(language.unwrap_or_else(|| "ar".into()))
                ),
                target_job_json => rails_session::as_json_encode(&text(job)),
                target_industry_json => rails_session::as_json_encode(&text(industry)),
            };
            let content = views
                .render(
                    "cv_analyses/show.html",
                    visit.context(minijinja::context! {
                        analysis,
                        coach_enabled => viewer.coach,
                        results_tag => Value::from_safe_string(self.results.html.clone()),
                    }),
                )
                .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
                .ok()?;
            let title = if en {
                "Your CV analysis"
            } else {
                "تحليل سيرتك الذاتية"
            };
            analytics.track(viewer.user.id, "cv_analysis_results_viewed", tracked);
            (
                content,
                "CvAnalysesController#show",
                title,
                &results_link[..],
            )
        } else {
            let analysis = minijinja::context! {
                en,
                filename,
                failed => status == "failed",
                progress,
                error_message => error.filter(|e| !app_page::blank(e)),
                show_path_json => rails_session::as_json_encode(&Json::String(show_path.clone())),
                status_path_json => rails_session::as_json_encode(
                    &Json::String(format!("{show_path}/status.json"))
                ),
            };
            let content = views
                .render(
                    "cv_analyses/processing.html",
                    visit.context(minijinja::context! { analysis }),
                )
                .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
                .ok()?;
            let title = if en {
                "Analyzing your CV"
            } else {
                "جاري تحليل سيرتك الذاتية"
            };
            (content, "CvAnalysesController#show", title, &[][..])
        };
        let parts = Page {
            route,
            title: title.into(),
            content: template,
            base_url,
            fullpath,
            view_links: links,
        };
        page.respond(visit, viewer, parts)
    }
}

/// The id `show` finds: plain digits, and with no Rails what the integer cast makes of any other
/// one segment without a format (`12abc` is 12, `resume_show::record_id`).
fn show_id(segment: &str) -> Option<i64> {
    if segment.contains(['/', '.']) {
        return None;
    }
    app_page::plain_id(segment).or_else(|| super::super::resume_show::record_id(segment))
}

/// What the answer needs from the request, read without holding it across an `await`.
fn read(page: &AppPage, req: &Request) -> Option<Read> {
    if req.method() != Method::GET && req.method() != Method::HEAD {
        return None;
    }
    let consent =
        request_cookie(req.headers(), "analytics_consent").is_some_and(|v| v == "granted");
    if consent && !super::super::not_found::no_original() {
        return None;
    }
    let path = req.uri().path();
    let id = match path.strip_prefix("/cv-analysis") {
        Some("") => None,
        Some(rest) => Some(show_id(rest.strip_prefix('/')?)?),
        None => return None,
    };
    // With no Rails, also a session holding a flash (`verify_otp`'s, or `not_found`'s redirect
    // here): neither view reads `flash`, so it stays in the session for the next page.
    let (visit, user, _flash) = Visit::read_signed_in_flashed(req, page.site.keys(), &[])?;
    let base_url = html::base_url(req.headers())?;
    let analytics = Analytics::read(&RequestFacts {
        headers: req.headers(),
        method: req.method().as_str(),
        path: req.uri().path(),
        query: req.uri().query(),
        base_url: &base_url,
        peer: req
            .extensions()
            .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
            .map(|info| info.0.ip()),
    });
    if analytics.unknown() {
        return None;
    }
    Some(Read {
        visit,
        analytics,
        user,
        id,
        base_url,
        fullpath: app_page::original_fullpath(req.uri()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_show_ids_as_rails_casts_them_with_no_rails() {
        assert_eq!(show_id("3000080001"), Some(3_000_080_001));
        assert_eq!(show_id("3000080001abc"), None);
        crate::units::not_found::without_original_on_this_thread();
        assert_eq!(show_id("3000080001abc"), Some(3_000_080_001));
        assert_eq!(show_id("abc"), Some(0));
        for left in ["12/status", "12.json", "-1", "", "99999999999999999999"] {
            assert_eq!(show_id(left), None, "{left}");
        }
    }
}
