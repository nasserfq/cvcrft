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
//! Rails keeps: what `units::app_page` and `html::Visit` leave to it (signed out, a flash, other
//! query keys, browsers, Billing on), `track_event` that would reach PostHog (an
//! `analytics_consent=granted` cookie), an id that is not plain digits, a float in
//! `analysis_results` (`units::resumes::attribute`).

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

/// What the answer needs from the request, read without holding it across an `await`.
fn read(page: &AppPage, req: &Request) -> Option<Read> {
    if req.method() != Method::GET && req.method() != Method::HEAD {
        return None;
    }
    if request_cookie(req.headers(), "analytics_consent").is_some_and(|v| v == "granted") {
        return None;
    }
    let path = req.uri().path();
    let id = match path.strip_prefix("/cv-analysis") {
        Some("") => None,
        Some(rest) => Some(app_page::plain_id(rest.strip_prefix('/')?)?),
        None => return None,
    };
    let (visit, user) = Visit::read_signed_in(req, page.site.keys())?;
    Some(Read {
        visit,
        user,
        id,
        base_url: html::base_url(req.headers())?,
        fullpath: app_page::original_fullpath(req.uri()),
    })
}
