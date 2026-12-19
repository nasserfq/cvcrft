//! `GET /api/export_pdf`: `Api::TranslationsController#export_pdf` for a signed-in user, the CV
//! builder's "download PDF": `CvBuilderPdfJob#perform` run inline and `send_file` of what it drew.
//!
//! The whole action is Rust's once it counts: `rate_limit_per_user` `pdf` (10 a minute per user,
//! `rate-limit:api/translations:pdf:<id>` in Solid Cache) is a before_action, so every choice that
//! could send the request to Rails is made before the counter moves. In Rails' order then:
//! the refusal past the limit (`render_rate_limited`: `redirect_back` with `ux_i18n.rate_limited`),
//! `track_event("pdf_exported")`, a blank `resume_id` (400 JSON), the job (the résumé by id, which
//! must be the user's, else "Resume not found"; `ProfessionalSummaryText.normalize` of the summary
//! written back with `update_column`; `skill_names.join`; the pages drawn by `crate::cv_pdf` as
//! `AtsTemplatePdfService` draws them; the file under `tmp/pdfs/generated`), and `send_file` with
//! `"<parameterized name>_resume.pdf"` as an attachment; any failure is the 500 JSON
//! `PDF generation failed`.
//!
//! Rails answers, before the count: a HEAD, JSON or XHR requests (another refusal), a `Referer`
//! the refusal could not follow as Rails does, a `resume_id` that is not plain digits (Active
//! Record casts `12abc` to 12), a name `parameterize` transliterates, text the PDF port does not
//! draw as Prawn, `skill_names` Rust does not decode as Rails.
//!
//! What differs from Rails by design: the PDF's bytes (and so `Content-Length`), as for the
//! builder's other PDF (rust/README.md, CV PDFs).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use serde_json::{Value as Json, json};
use sqlx::PgPool;

use super::html::{self, Site, Visit};
use super::resume_pdf::content_disposition;
use crate::cv_pdf::Fonts;
use crate::effects::pg::Databases;
use crate::effects::posthog::{Analytics, RequestFacts};
use crate::effects::solid_cache::{self, namespaced};
use crate::original::{self, Original};
use crate::rails_session::{self, PgUsers};
use crate::worker::builder_pdf::{Built, build};
use crate::worker::generation::{pdf_filename, saved_resume, write_pdf};

/// Kill switch: `RUST_ANYTHING_UNIT_EXPORT_PDF=original` leaves `/api/export_pdf` to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_EXPORT_PDF";
pub const PATH: &str = "/api/export_pdf";

/// `rate_limit_per_user to: 10, within: 1.minute, only: :export_pdf, name: "pdf"`.
const LIMIT: i64 = 10;
const WITHIN: Duration = Duration::from_secs(60);
const RAILS_ENV: &str = "production";
const RATE_LIMITED: &str = "ux_i18n.rate_limited";

pub struct ExportPdf {
    root: PathBuf,
    site: Arc<Site>,
    db: PgUsers,
    writer: PgPool,
    cache: PgPool,
    fonts: Arc<Fonts>,
}

impl ExportPdf {
    /// `Err` (the unit stays off) for another `RAILS_ENV` (the rate limit would count in another
    /// cache), or a font or text that cannot be read.
    pub fn load(
        root: &Path,
        site: Arc<Site>,
        db: PgUsers,
        writer: PgPool,
        databases: &Databases,
        env: &impl Fn(&str) -> Option<String>,
    ) -> Result<Self, String> {
        let rails_env = env("RAILS_ENV").unwrap_or_default();
        if rails_env != RAILS_ENV {
            return Err(format!(
                "RAILS_ENV is {rails_env:?}: the rate limit counts in production's Solid Cache"
            ));
        }
        for locale in ["ar", "en"] {
            site.views.text(locale, RATE_LIMITED)?;
        }
        Ok(Self {
            root: root.to_path_buf(),
            fonts: Arc::new(Fonts::load(root)?),
            site,
            db,
            writer,
            cache: databases.cache().clone(),
        })
    }

    async fn answer(
        &self,
        mut visit: Visit,
        user: rails_session::WardenUser,
        headers: &HeaderMap,
        analytics: Analytics,
    ) -> Option<Response> {
        if visit.head() || analytics.unknown() {
            return None;
        }
        let user = self
            .db
            .session_user(&user)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding the user: {why}"))
            .ok()??;
        visit.sign_in_as(user.id, &user.locale).await?;
        let base_url = html::base_url(headers)?;
        let back = redirect_back(headers, &base_url)?;
        // `params[:resume_id]`: the last one, nil for a key with no value.
        let raw_id: Option<String> = visit.param("resume_id").flatten().map(str::to_string);
        let template = visit
            .param("template")
            .flatten()
            .unwrap_or_default()
            .to_string();
        let plan = match raw_id.as_deref() {
            None => Plan::Blank,
            Some(id) if id.chars().all(char::is_whitespace) => Plan::Blank,
            Some(id) => {
                let id = plain_id(id)?;
                self.plan(id, user.id, &template).await?
            }
        };

        // From here on the action is Rust's: `rate_limit` counts first.
        let key = namespaced(
            RAILS_ENV,
            &format!("rate-limit:api/translations:pdf:{}", user.id),
        )?;
        let count = self
            .count(&key, SystemTime::now())
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: rate limit: {why}"))
            .ok()??;
        if count > LIMIT {
            let text = self.site.views.text(visit.locale, RATE_LIMITED).ok()?;
            visit.set_flash("alert", text);
            return visit.redirect(&self.site, &back);
        }
        analytics.track(
            user.id,
            "pdf_exported",
            json!({ "resume_id": raw_id.map_or(Json::Null, Json::String) }),
        );
        match plan {
            Plan::Blank => {
                eprintln!("front door: {SWITCH}: Invalid parameters for PDF export");
                json_error(
                    &self.site,
                    visit,
                    "Invalid parameters",
                    StatusCode::BAD_REQUEST,
                )
            }
            Plan::NotFound => failed(&self.site, visit, "Resume not found"),
            Plan::Draw {
                resume_id,
                summary,
                pdf,
                filename,
            } => {
                // `update_column(:professional_summary_english, summary_to_use)`.
                if let Some(summary) = summary.filter(|s| !crate::cv_pdf::text::blank(s)) {
                    let written = sqlx::query(
                        "UPDATE \"resumes\" SET \"professional_summary_english\" = $1 \
                         WHERE \"resumes\".\"id\" = $2",
                    )
                    .bind(&summary)
                    .bind(resume_id)
                    .execute(&self.writer)
                    .await;
                    if let Err(why) = written {
                        return failed(&self.site, visit, &format!("PG::Error: {why}"));
                    }
                }
                let Some(pdf) = pdf else {
                    return failed(
                        &self.site,
                        visit,
                        "undefined method `join' for a skill without skill_names",
                    );
                };
                if let Err(failure) = write_pdf(&self.root, &pdf) {
                    return failed(&self.site, visit, &failure.message);
                }
                let disposition = content_disposition("attachment", &filename)?;
                visit.send_file(&self.site, pdf, "application/pdf", &disposition)
            }
        }
    }

    /// The job's work up to its first write: the résumé, the summary and the pages. `None` sends
    /// the request to Rails (nothing counted yet).
    async fn plan(&self, resume_id: i64, user_id: i64, template: &str) -> Option<Plan> {
        let saved = saved_resume(self.db.pool(), resume_id, None)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: {}", why.message))
            .ok()?;
        let Some(saved) = saved.filter(|s| s.user_id == Some(user_id)) else {
            return Some(Plan::NotFound);
        };
        let filename = pdf_filename(saved.resume.complete_name.as_deref())?;
        // The controller normalizes the key, then `AtsTemplatePdfService` reads it again.
        let template = crate::cv_pdf::template(template).key;
        let fonts = self.fonts.clone();
        let built = tokio::task::spawn_blocking(move || build(&fonts, &saved, template))
            .await
            .ok()?;
        match built {
            Built::Rails(why) => {
                eprintln!("front door: {SWITCH}: résumé {resume_id} left to Rails: {why}");
                None
            }
            Built::Drawn { summary, pdf } => Some(Plan::Draw {
                resume_id,
                summary,
                pdf,
                filename,
            }),
        }
    }

    /// One `rate_limit` increment, in its own transaction. `Ok(None)` when the entry holds what
    /// Rust cannot read (nothing written).
    async fn count(&self, key: &str, now: SystemTime) -> Result<Option<i64>, sqlx::Error> {
        let mut tx = self.cache.begin().await?;
        match solid_cache::increment(&mut tx, key, WITHIN, now).await? {
            Some(count) => {
                tx.commit().await?;
                solid_cache::track_writes(&self.cache, 1);
                Ok(Some(count))
            }
            None => {
                tx.rollback().await?;
                Ok(None)
            }
        }
    }
}

/// What the action does once counted.
enum Plan {
    /// `params[:resume_id].blank?`: 400.
    Blank,
    /// "Resume not found": the job's error, the 500 JSON.
    NotFound,
    /// The job's summary write, then the file (`None`: `skill_names.join` raised).
    Draw {
        resume_id: i64,
        summary: Option<String>,
        pdf: Option<Vec<u8>>,
        filename: String,
    },
}

/// `render json: { error: }, status:`.
fn json_error(site: &Site, visit: Visit, error: &str, status: StatusCode) -> Option<Response> {
    let body = rails_session::as_json_encode(&json!({ "error": error }));
    visit.respond_json_status(site, body, status)
}

/// The job's `{ status: "error" }` (or a rescued exception): logged, then the 500 JSON.
fn failed(site: &Site, visit: Visit, message: &str) -> Option<Response> {
    eprintln!("front door: {SWITCH}: PDF generation failed: {message}");
    json_error(
        site,
        visit,
        "PDF generation failed",
        StatusCode::INTERNAL_SERVER_ERROR,
    )
}

/// `redirect_back(fallback_location: root_path)`: no `Referer` is `/`, one on the request's own
/// base URL with a plain path is itself; `None` for any other (Rails decides).
fn redirect_back(headers: &HeaderMap, base_url: &str) -> Option<String> {
    let mut referers = headers.get_all(header::REFERER).iter();
    match (referers.next(), referers.next()) {
        (None, _) => Some(format!("{base_url}/")),
        (Some(referer), None) => {
            let referer = referer.to_str().ok()?;
            let path = referer.strip_prefix(base_url)?;
            let plain = path.starts_with('/')
                && !path.starts_with("//")
                && path
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"/-._~?=&%+:@!$'()*,;".contains(&b));
            plain.then(|| referer.to_string())
        }
        _ => None,
    }
}

/// A `resume_id` Rails and Rust read alike: plain digits within `bigint`.
fn plain_id(id: &str) -> Option<i64> {
    let plain = !id.is_empty()
        && id.len() <= 18
        && id.bytes().all(|b| b.is_ascii_digit())
        && !id.starts_with('0');
    plain.then(|| id.parse().ok()).flatten()
}

pub async fn serve(
    unit: Arc<ExportPdf>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let read = Visit::read_signed_in_with(
        &req,
        unit.site.keys(),
        &["resume_id", "view_in_browser", "template"],
    );
    if let Some((visit, user)) = read {
        let headers = req.headers();
        let analytics = match html::base_url(headers) {
            Some(base_url) => Analytics::read(&RequestFacts {
                headers,
                method: req.method().as_str(),
                path: req.uri().path(),
                query: req.uri().query(),
                base_url: &base_url,
                peer: req
                    .extensions()
                    .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
                    .map(|info| info.0.ip()),
            }),
            None => {
                return original::fallback("export_pdf", "declined", State(original), req).await;
            }
        };
        if let Some(response) = unit.answer(visit, user, headers, analytics).await {
            return response;
        }
    }
    original::fallback("export_pdf", "declined", State(original), req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_plain_ids_only() {
        assert_eq!(plain_id("3000000101"), Some(3_000_000_101));
        assert_eq!(plain_id("12abc"), None);
        assert_eq!(plain_id("012"), None);
        assert_eq!(plain_id(""), None);
    }

    #[test]
    fn goes_back_as_rails() {
        let mut headers = HeaderMap::new();
        assert_eq!(
            redirect_back(&headers, "https://seera.test").as_deref(),
            Some("https://seera.test/")
        );
        headers.insert(
            header::REFERER,
            "https://seera.test/resumes/1/edit?step=2".parse().unwrap(),
        );
        assert_eq!(
            redirect_back(&headers, "https://seera.test").as_deref(),
            Some("https://seera.test/resumes/1/edit?step=2")
        );
        headers.insert(header::REFERER, "https://evil.test/".parse().unwrap());
        assert_eq!(redirect_back(&headers, "https://seera.test"), None);
    }
}
