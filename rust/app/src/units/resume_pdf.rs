//! `GET /resumes/:id/generate_pdf`: ResumesController#generate_pdf for a signed-in user, the CV
//! builder's PDF (download, or `preview=true` inline in the builder), drawn by `cv_pdf` as
//! `ResumePdfService` and Prawn draw it.
//!
//! In Rails' order: the user (`authenticate_user!`, `switch_locale`), `set_resume`
//! (`current_user.resumes.find`: Rails' 404 page; the English summary, when present, replaces the
//! stored one), then `rate_limit_per_user` `pdf` (10 a minute per user in Solid Cache, past it a
//! plain-text 429 in the user's language), then the PDF: `template` (`presence`, else
//! `harvard_classic`; an unknown key is the catalog's first style), `send_data` with
//! `attachment`, or `inline` for `preview=true`, and the filename
//! `"#{complete_name || title || 'resume'}_CV.pdf"`.
//!
//! Rails answers, before anything is counted: a preview of a résumé with draft data (Rails saves
//! the draft into the résumé first, `ResumeDraftSync`), a HEAD, a filename that is not ASCII
//! (`I18n.transliterate`), and anything `cv_pdf` does not draw as Prawn would (text
//! `PdfText.sanitize` changes, dates only `Date.parse` reads, ...).
//!
//! What differs from Rails by design: the PDF's bytes (and so `ETag` and `Content-Length`); its
//! pages, text, positions, font and colours are Prawn's (rust/fixtures/pdf-render-cross-check).

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use sqlx::PgPool;

use super::html::{self, Site, Visit};
use crate::cv_pdf::{self, Fonts, load};
use crate::effects::pg::Databases;
use crate::effects::solid_cache::{self, namespaced};
use crate::original::{self, Original};
use crate::rails_session::PgUsers;

/// Kill switch: `RUST_ANYTHING_UNIT_RESUME_PDF=original` leaves the builder's PDF to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_RESUME_PDF";
pub const PATH: &str = "/resumes/{id}/generate_pdf";

/// `rate_limit_per_user to: 10, within: 1.minute, only: :generate_pdf, name: "pdf"`.
const LIMIT: i64 = 10;
const WITHIN: Duration = Duration::from_secs(60);
/// `ResumesController::ATS_TEMPLATE_FALLBACK`.
const TEMPLATE_FALLBACK: &str = "harvard_classic";
const RATE_LIMITED: &str = "ux_i18n.resumes.pdf_rate_limited";
const RAILS_ENV: &str = "production";

pub struct ResumePdf {
    site: Arc<Site>,
    db: PgUsers,
    cache: PgPool,
    fonts: Arc<Fonts>,
    not_found: Bytes,
}

impl ResumePdf {
    /// `Err` (the unit stays off) for another `RAILS_ENV` (the rate limit would count in another
    /// cache), or a font, text or page that cannot be read.
    pub fn load(
        root: &Path,
        site: Arc<Site>,
        db: PgUsers,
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
        let path = root.join("public/404.html");
        let not_found = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Self {
            fonts: Arc::new(Fonts::load(root)?),
            site,
            db,
            cache: databases.cache().clone(),
            not_found: Bytes::from(not_found),
        })
    }

    async fn answer(
        &self,
        mut visit: Visit,
        user: crate::rails_session::WardenUser,
        path: &str,
    ) -> Option<Response> {
        if visit.head() {
            return None;
        }
        let id = route(path)?;
        let user = self
            .db
            .session_user(&user)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding the user: {why}"))
            .ok()??;
        visit.sign_in(&user.locale)?;
        let mut saved = match load::saved_resume(self.db.pool(), user.id, id).await {
            Ok(saved) => saved,
            Err(load::LoadError::NotFound) => {
                return Some(html::not_found(
                    &self.not_found,
                    visit.head(),
                    Some(visit.request_id()),
                    visit.started(),
                ));
            }
            Err(load::LoadError::Unsupported(why)) => {
                eprintln!("front door: {SWITCH}: résumé {id} left to Rails: {}", why.0);
                return None;
            }
            Err(load::LoadError::Database(why)) => {
                eprintln!("front door: {SWITCH}: reading résumé {id}: {why}");
                return None;
            }
        };
        // `set_resume`: the English summary, when present, is the one drawn.
        if let Some(english) =
            cv_pdf::text::presence(saved.resume.professional_summary_english.as_deref())
        {
            let english = english.to_string();
            saved.resume.professional_summary = Some(english.clone());
            saved.data.professional_summary = Some(english);
        }
        let preview = visit.param("preview") == Some(Some("true"));
        if preview && saved.has_draft_data {
            return None;
        }
        let key = match visit.param("template") {
            Some(Some(key)) if !cv_pdf::text::blank(key) => key.to_string(),
            _ => TEMPLATE_FALLBACK.to_string(),
        };
        let filename = format!(
            "{}_CV.pdf",
            saved
                .resume
                .complete_name
                .as_deref()
                .or(saved.title.as_deref())
                .unwrap_or("resume")
        );
        let disposition =
            content_disposition(if preview { "inline" } else { "attachment" }, &filename)?;

        let fonts = self.fonts.clone();
        let drawn = tokio::task::spawn_blocking(move || {
            cv_pdf::render(&fonts, &key, &saved.resume, &saved.data)
        })
        .await
        .ok()?;
        let pdf = match drawn {
            Ok(pdf) => pdf,
            Err(why) => {
                eprintln!("front door: {SWITCH}: résumé {id} left to Rails: {}", why.0);
                return None;
            }
        };

        let key = namespaced(RAILS_ENV, &format!("rate-limit:resumes:pdf:{}", user.id))?;
        let count = self
            .count(&key, SystemTime::now())
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: rate limit: {why}"))
            .ok()??;
        if count > LIMIT {
            let text = self.site.views.text(visit.locale, RATE_LIMITED).ok()?;
            return visit.render_plain_status(&self.site, text, StatusCode::TOO_MANY_REQUESTS);
        }
        visit.send_data(&self.site, pdf, "application/pdf", &disposition)
    }

    /// One `rate_limit` increment, in its own transaction. `Ok(None)` when the entry holds what
    /// Rust cannot read (nothing written).
    async fn count(&self, key: &str, now: SystemTime) -> Result<Option<i64>, sqlx::Error> {
        let mut tx = self.cache.begin().await?;
        match solid_cache::increment(&mut tx, key, WITHIN, now).await? {
            Some(count) => {
                tx.commit().await?;
                Ok(Some(count))
            }
            None => {
                tx.rollback().await?;
                Ok(None)
            }
        }
    }
}

pub async fn serve(
    pdf: Arc<ResumePdf>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let read = Visit::read_signed_in_with(&req, pdf.site.keys(), &["preview", "template"]);
    if let Some((visit, user)) = read {
        let path = req.uri().path().to_string();
        if let Some(response) = pdf.answer(visit, user, &path).await {
            return response;
        }
    }
    original::proxy(State(original), req).await
}

/// The résumé id of `/resumes/<id>/generate_pdf`. `None` for an id that is not plain digits,
/// which Rails reads its own way (`12abc` is 12), or one past `bigint`.
fn route(path: &str) -> Option<i64> {
    let id = path
        .strip_prefix("/resumes/")?
        .strip_suffix("/generate_pdf")?;
    let plain = !id.is_empty()
        && id.len() <= 18
        && id.bytes().all(|b| b.is_ascii_digit())
        && !id.starts_with('0');
    plain.then(|| id.parse().ok()).flatten()
}

/// `ActionDispatch::Http::ContentDisposition.format(disposition:, filename:)` for an ASCII
/// filename (Rails transliterates any other with I18n's tables: left to Rails).
pub fn content_disposition(disposition: &str, filename: &str) -> Option<String> {
    if !filename.is_ascii() {
        return None;
    }
    let escape = |text: &str, keep: &dyn Fn(u8) -> bool| -> String {
        text.bytes()
            .map(|b| {
                if keep(b) {
                    char::from(b).to_string()
                } else {
                    format!("%{b:02X}")
                }
            })
            .collect()
    };
    let token = |b: u8| b.is_ascii_alphanumeric() || b"!#$+.^_`|~-".contains(&b);
    // TRADITIONAL_ESCAPED_CHAR keeps spaces; RFC_5987_ESCAPED_CHAR keeps `&`.
    let ascii = escape(filename, &|b| b == b' ' || token(b));
    let utf8 = escape(filename, &|b| b == b'&' || token(b));
    Some(format!(
        "{disposition}; filename=\"{ascii}\"; filename*=UTF-8''{utf8}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_content_disposition_as_rails() {
        assert_eq!(
            content_disposition("attachment", "Sara Al-Ahmad_CV.pdf").unwrap(),
            "attachment; filename=\"Sara Al-Ahmad_CV.pdf\"; filename*=UTF-8''Sara%20Al-Ahmad_CV.pdf"
        );
        assert_eq!(
            content_disposition("inline", "A&B \"q\"/x_CV.pdf").unwrap(),
            "inline; filename=\"A%26B %22q%22%2Fx_CV.pdf\"; filename*=UTF-8''A&B%20%22q%22%2Fx_CV.pdf"
        );
        assert_eq!(content_disposition("inline", "José_CV.pdf"), None);
    }

    #[test]
    fn reads_the_route() {
        assert_eq!(
            route("/resumes/3000008101/generate_pdf"),
            Some(3_000_008_101)
        );
        assert_eq!(route("/resumes/012/generate_pdf"), None);
        assert_eq!(route("/resumes/12abc/generate_pdf"), None);
    }
}
