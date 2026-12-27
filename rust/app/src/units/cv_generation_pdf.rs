//! The stored PDFs of AI generations: CvGenerationsController#download_pdf, #view_pdf and
//! #preview (`GET /cv_generations/:id/...`) and #preview_resume, for a signed-in user.
//!
//! In Rails' order: the user (`authenticate_user!`, `switch_locale`), then `set_cv_generation`
//! (`current_user.cv_generations.find`: Rails' 404 page), then the action: `regenerate` present
//! redirects to the generation; a PDF drawn by an older layout is redrawn first
//! (`CvGenerationPdfRegenerator.refresh_if_stale`: a write, left to Rails); then the stored PDF
//! (`metadata["pdf_data"]`, `Base64.decode64`) is sent as it is, `attachment` with
//! `metadata["pdf_filename"] || "generated_cv.pdf"` (download_pdf), or `inline` as
//! `cv_preview_<id>.pdf` with `Accept-Ranges: bytes` (view_pdf, preview); without one, a redirect
//! to the generation with the alert "PDF not available for this CV generation".
//! `preview_resume` redirects to the résumé's own PDF (`current_user.resumes.find`, else 404).
//!
//! Nothing here is counted, charged or refunded (docs/state-machines.md, CV PDFs).
//!
//! A HEAD is answered as the GET, without the body.
//!
//! Rails answers: a stale PDF (the redraw writes the row; with no Rails, `SEERA_ORIGINAL=none`,
//! Rust sends the stored one as it is), metadata that is not a JSON object, `pdf_data` that is not strict Base64 once its line breaks are taken out (Ruby's
//! decoder reads more).

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::HeaderValue;
use axum::response::Response;
use base64::Engine;
use serde_json::Value;

use super::html::{self, Site, Visit};
use super::json_api;
use super::resume_pdf::content_disposition;
use crate::original::{self, Original};
use crate::rails_session::{PgUsers, WardenUser};

/// Kill switch: `RUST_ANYTHING_UNIT_CV_GENERATION_PDF=original` leaves these routes to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_CV_GENERATION_PDF";
pub const PATHS: [&str; 4] = [
    "/cv_generations/{id}/download_pdf",
    "/cv_generations/{id}/view_pdf",
    "/cv_generations/{id}/preview",
    "/cv_generations/{id}/preview_resume",
];

/// `CvGenerator::PdfRenderer::VERSION`: a PDF stored with another is redrawn when opened.
const PDF_VERSION: &str = "2.2";
const NOT_AVAILABLE: &str = "PDF not available for this CV generation";
const DEFAULT_FILENAME: &str = "generated_cv.pdf";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Download,
    /// view_pdf, and preview (which calls it).
    View,
    PreviewResume,
}

pub struct CvGenerationPdf {
    site: Arc<Site>,
    db: PgUsers,
    not_found: html::NotFoundPages,
}

/// What the action does with a generation's row.
#[derive(Debug, PartialEq)]
enum Stored {
    /// The PDF's bytes and, for download_pdf, the filename.
    Pdf(Vec<u8>, String),
    /// The redirect with the alert.
    Missing,
    /// Rails answers (with why).
    Rails(&'static str),
}

impl CvGenerationPdf {
    pub fn load(root: &std::path::Path, site: Arc<Site>, db: PgUsers) -> Result<Self, String> {
        let not_found = html::NotFoundPages::load(root)?;
        Ok(Self {
            site,
            db,
            not_found,
        })
    }

    async fn answer(
        &self,
        mut visit: Visit,
        user: WardenUser,
        path: &str,
        base_url: Option<String>,
    ) -> Option<Response> {
        let (id, action) = route(path)?;
        let base_url = base_url?;
        let user = self
            .db
            .session_user(&user)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding the user: {why}"))
            .ok()??;
        visit.sign_in_as(user.id, &user.locale).await?;

        if action == Action::PreviewResume {
            let found: Option<(i64,)> = sqlx::query_as(
                "SELECT resumes.id FROM resumes WHERE resumes.user_id = $1 AND resumes.id = $2 LIMIT 1",
            )
            .bind(user.id)
            .bind(id)
            .fetch_optional(self.db.pool())
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: reading résumé {id}: {why}"))
            .ok()?;
            if found.is_none() {
                return Some(self.not_found(&visit));
            }
            let location = format!("{base_url}/resumes/{id}/generate_pdf?preview=true");
            return visit.redirect(&self.site, &location);
        }

        let row: Option<(Option<String>, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT status, ai_model, metadata::text FROM cv_generations \
             WHERE cv_generations.user_id = $1 AND cv_generations.id = $2 LIMIT 1",
        )
        .bind(user.id)
        .bind(id)
        .fetch_optional(self.db.pool())
        .await
        .map_err(|why| eprintln!("front door: {SWITCH}: reading generation {id}: {why}"))
        .ok()?;
        let Some((status, ai_model, metadata)) = row else {
            return Some(self.not_found(&visit));
        };
        let generation = format!("{base_url}/cv_generations/{id}");
        // `params[:regenerate].present?`: old regenerate links.
        if let Some(Some(regenerate)) = visit.param("regenerate")
            && !crate::cv_pdf::text::blank(regenerate)
        {
            return visit.redirect(&self.site, &generation);
        }
        match stored(status.as_deref(), ai_model.as_deref(), metadata.as_deref()) {
            Stored::Rails(why) => {
                eprintln!("front door: {SWITCH}: generation {id} left to Rails: {why}");
                None
            }
            Stored::Missing => {
                visit.set_flash("alert", NOT_AVAILABLE.to_string());
                visit.redirect(&self.site, &generation)
            }
            Stored::Pdf(pdf, filename) => {
                let (disposition, filename) = match action {
                    Action::Download => ("attachment", filename),
                    _ => ("inline", format!("cv_preview_{id}.pdf")),
                };
                let Some(disposition) = content_disposition(disposition, &filename) else {
                    eprintln!("front door: {SWITCH}: generation {id} left to Rails: filename");
                    return None;
                };
                let mut response =
                    visit.send_data(&self.site, pdf, "application/pdf", &disposition)?;
                if action == Action::View {
                    response
                        .headers_mut()
                        .insert("accept-ranges", HeaderValue::from_static("bytes"));
                }
                Some(response)
            }
        }
    }

    fn not_found(&self, visit: &Visit) -> Response {
        html::not_found(
            self.not_found.page(visit),
            visit.head(),
            Some(visit.request_id()),
            visit.started(),
        )
    }
}

pub async fn serve(
    pdf: Arc<CvGenerationPdf>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let read = Visit::read_signed_in_with(&req, pdf.site.keys(), &["regenerate"]);
    if let Some((visit, user)) = read {
        let path = req.uri().path().to_string();
        let base_url = html::base_url(req.headers());
        if let Some(response) = pdf.answer(visit, user, &path, base_url).await {
            return response;
        }
    }
    original::fallback("cv_generation_pdf", "declined", State(original), req).await
}

/// The id and action of `/cv_generations/<id>/<action>`, plain ids only (Rails reads `12abc` as
/// 12).
fn route(path: &str) -> Option<(i64, Action)> {
    let (id, action) = path.strip_prefix("/cv_generations/")?.split_once('/')?;
    let action = match action {
        "download_pdf" => Action::Download,
        "view_pdf" | "preview" => Action::View,
        "preview_resume" => Action::PreviewResume,
        _ => return None,
    };
    Some((json_api::plain_id(id)?, action))
}

/// Ruby truthiness of a metadata value (`nil`, `false` and a missing key are falsy).
fn truthy(value: Option<&Value>) -> bool {
    !matches!(value, None | Some(Value::Null) | Some(Value::Bool(false)))
}

/// What download_pdf and view_pdf do with the row, after `regenerate`.
fn stored(status: Option<&str>, ai_model: Option<&str>, metadata: Option<&str>) -> Stored {
    let metadata = match metadata.map(serde_json::from_str::<Value>) {
        None | Some(Ok(Value::Null)) => return Stored::Missing,
        Some(Ok(Value::Object(map))) => map,
        Some(Ok(_)) => return Stored::Rails("metadata is not a JSON object"),
        Some(Err(_)) => return Stored::Rails("metadata Rust cannot read"),
    };
    // CvGenerationPdfRegenerator#stale?
    let generated = metadata.get("pdf_generated");
    let generated_true = matches!(generated, Some(Value::Bool(true)))
        || matches!(generated, Some(Value::String(s)) if s == "true");
    let current = matches!(metadata.get("pdf_version"), Some(Value::String(v)) if v == PDF_VERSION);
    if status == Some("completed")
        && ai_model != Some("cv_builder")
        && generated_true
        && !current
        && !super::not_found::no_original()
    {
        return Stored::Rails("stale PDF (redrawn by refresh_if_stale)");
    }
    if !truthy(generated) || !truthy(metadata.get("pdf_data")) {
        return Stored::Missing;
    }
    let Some(Value::String(data)) = metadata.get("pdf_data") else {
        return Stored::Rails("pdf_data is not a string");
    };
    let filename = match metadata.get("pdf_filename") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => DEFAULT_FILENAME.to_string(),
        Some(Value::String(name)) => name.clone(),
        Some(_) => return Stored::Rails("pdf_filename is not a string"),
    };
    match decode64(data) {
        Some(pdf) => Stored::Pdf(pdf, filename),
        None => Stored::Rails("pdf_data is not strict Base64"),
    }
}

/// `Base64.decode64` for what `encode64` and `strict_encode64` write: the alphabet in lines,
/// canonical padding. `None` for anything else (Ruby's decoder skips and stops where this one
/// cannot follow it).
fn decode64(data: &str) -> Option<Vec<u8>> {
    let joined: String = data.split('\n').collect();
    base64::engine::general_purpose::STANDARD
        .decode(joined)
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PDF: &str = "JVBERi0xLjQK";

    fn meta(json: &str) -> Stored {
        stored(Some("completed"), Some("gpt-4o-mini"), Some(json))
    }

    #[test]
    fn routes() {
        assert_eq!(
            route("/cv_generations/9/download_pdf"),
            Some((9, Action::Download))
        );
        assert_eq!(route("/cv_generations/9/view_pdf"), Some((9, Action::View)));
        assert_eq!(route("/cv_generations/9/preview"), Some((9, Action::View)));
        assert_eq!(
            route("/cv_generations/9/preview_resume"),
            Some((9, Action::PreviewResume))
        );
        assert_eq!(route("/cv_generations/9abc/download_pdf"), None);
        assert_eq!(route("/cv_generations/09/download_pdf"), None);
        assert_eq!(route("/cv_generations/9/status"), None);
        assert_eq!(route("/cv_generations/9/download_pdf.pdf"), None);
    }

    #[test]
    fn sends_current_pdfs() {
        let pdf = b"%PDF-1.4\n".to_vec();
        assert_eq!(
            meta(&format!(
                r#"{{"pdf_generated":true,"pdf_data":"{PDF}\n","pdf_filename":"A_CV.pdf","pdf_version":"2.2"}}"#
            )),
            Stored::Pdf(pdf.clone(), "A_CV.pdf".into())
        );
        // Not stale: the CV builder's, or not completed.
        let old = format!(r#"{{"pdf_generated":"true","pdf_data":"{PDF}"}}"#);
        assert_eq!(
            stored(Some("completed"), Some("cv_builder"), Some(&old)),
            Stored::Pdf(pdf.clone(), DEFAULT_FILENAME.into())
        );
        assert_eq!(
            stored(Some("failed"), None, Some(&old)),
            Stored::Pdf(pdf.clone(), DEFAULT_FILENAME.into())
        );
        // A truthy pdf_generated that `to_s` is not "true" is not stale either.
        assert_eq!(
            meta(&format!(
                r#"{{"pdf_generated":1,"pdf_data":"{PDF}","pdf_filename":false}}"#
            )),
            Stored::Pdf(pdf, DEFAULT_FILENAME.into())
        );
    }

    #[test]
    fn leaves_stale_and_odd_rows_to_rails() {
        assert!(matches!(
            meta(&format!(
                r#"{{"pdf_generated":true,"pdf_data":"{PDF}","pdf_version":"2.1"}}"#
            )),
            Stored::Rails(_)
        ));
        assert!(matches!(
            meta(&format!(
                r#"{{"pdf_generated":true,"pdf_data":"{PDF}","pdf_version":2.2}}"#
            )),
            Stored::Rails(_)
        ));
        assert!(matches!(meta("[]"), Stored::Rails(_)));
        assert!(matches!(meta(r#""x""#), Stored::Rails(_)));
        let odd = |extra: &str| {
            meta(&format!(
                r#"{{"pdf_generated":true,"pdf_version":"2.2",{extra}}}"#
            ))
        };
        assert!(matches!(odd(r#""pdf_data":5"#), Stored::Rails(_)));
        assert!(matches!(odd(r#""pdf_data":"JVBER i0""#), Stored::Rails(_)));
        assert!(matches!(odd(r#""pdf_data":"JVBERi0""#), Stored::Rails(_)));
        assert!(matches!(
            odd(&format!(r#""pdf_data":"{PDF}","pdf_filename":7"#)),
            Stored::Rails(_)
        ));
    }

    #[test]
    fn redirects_without_a_pdf() {
        assert_eq!(stored(Some("completed"), None, None), Stored::Missing);
        assert_eq!(meta("null"), Stored::Missing);
        assert_eq!(meta("{}"), Stored::Missing);
        assert_eq!(
            meta(r#"{"pdf_generated":false,"pdf_data":"x"}"#),
            Stored::Missing
        );
        assert_eq!(
            meta(r#"{"pdf_generated":true,"pdf_data":null,"pdf_version":"2.2"}"#),
            Stored::Missing
        );
        assert_eq!(
            stored(
                Some("processing"),
                None,
                Some(r#"{"pdf_data":"JVBERi0xLjQK"}"#)
            ),
            Stored::Missing
        );
    }
}
