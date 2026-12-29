//! `POST /cv-analysis` and `POST /cv-analysis.json`: CvAnalysesController#create (packs/ai_tools),
//! as the analysis page posts its form (`FormData` with `pdf_file`, `target_job`,
//! `target_industry`, `language` and the form's token, `X-CSRF-Token`, `Accept: application/json`
//! to the `.json` path) or the form itself without JavaScript (HTML), for a user `AiWrites` serves.
//!
//! In Rails' order: `rate_limit_per_user` `cv-analysis` (5 a minute), `refuse_when_ai_busy`, then
//! the action: the file (at most 10 MB) read by `LinkedinPdfParserService` (Rust's `pdf_reader`,
//! the gem's text to the byte); no text is `text_extraction_failed` (422 JSON, or a redirect to the
//! page with the alert); `usage_limits.consume!(:document_ai)` (the user's row locked, unlimited or a
//! use left with the coupons, the counter up by one; no credits), none left is `limit_reached` (429 JSON, or the redirect); the `cv_analyses` row
//! (`pending`, the text encrypted, the targets, the language); `CvAnalysisJob` pushed with its id;
//! the JSON, or a redirect to the analysis.
//!
//! With no Rails behind the front door Rust answers every upload: no file is `pdf_required` and
//! over 10 MB `file_too_large` (422, the alert); a PDF `pdf_reader` cannot read is the parser's
//! `LinkedinPdfParseError`, which only the last `rescue` takes: `processing_error`, before any
//! use is spent. A target or language the row would refuse (not text, a NUL) is `create!`'s raise
//! after the counter: `processing_error`, as a language other than `ar` or `en` is. Rails keeps
//! only what `AiWrites` and `units::writes` leave to it.
//!
//! A write that fails after the counter is answered as the action's `rescue` does
//! (`processing_error`; a saved row failed with `fail_unfinished!` and Rust's error text).

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value as Json, json};

use super::charge::consume;
use super::uploads::{MAX_PDF, Uploads, pdf_file};
use super::{AiWrites, Refusal, Throttle, Trace, Usage};
use crate::effects::pg::timestamp;
use crate::effects::sidekiq::NativeJob;
use crate::original::{self, Original};
use crate::pdf_reader;
use crate::units::html::{Format, Visit};
use crate::units::multipart::Upload;
use crate::units::writes::{self, Csrf, Write};

/// The unit's name in the front door's log (`<name> off: <why>` when it cannot load).
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_CV_ANALYSIS";

pub const PATHS: [&str; 2] = ["/cv-analysis", "/cv-analysis.json"];

/// The texts the action prints, checked at start.
pub(super) const TEXTS: [&str; 5] = [
    "ux_i18n.cv_analyses.pdf_required",
    "ux_i18n.cv_analyses.file_too_large",
    "ux_i18n.cv_analyses.text_extraction_failed",
    "ux_i18n.cv_analyses.limit_reached",
    "ux_i18n.cv_analyses.processing_error",
];

const THROTTLE: Throttle = Throttle {
    controller_path: "cv_analyses",
    name: "cv-analysis",
    to: 5,
    within: Duration::from_secs(60),
};

/// `CvAnalysisJob`'s `get_sidekiq_options`: Sidekiq's `retry` and `queue`, merged with
/// `sidekiq_options queue: :default, retry: 3` (the queue a string once pushed).
fn sidekiq_options() -> [(&'static str, Json); 2] {
    [("retry", json!(3)), ("queue", json!("default"))]
}

/// `CvAnalysis::LANGUAGES`.
const LANGUAGES: [&str; 2] = ["ar", "en"];

pub async fn serve(up: Arc<Uploads>, State(original): State<Original>, req: Request) -> Response {
    let json_path = match req.uri().path() {
        "/cv-analysis" => false,
        "/cv-analysis.json" => true,
        _ => {
            return original::fallback(
                "ai_writes/cv_analysis",
                "other-route",
                State(original),
                req,
            )
            .await;
        }
    };
    if req.method() != Method::POST {
        return original::fallback("ai_writes/cv_analysis", "method", State(original), req).await;
    }
    let headers = req.headers().clone();
    let (write, sent) =
        match writes::read_upload(req, up.ai.site.keys(), Csrf::Always, json_path).await {
            Ok(read) => read,
            Err(why) => return (StatusCode::PAYLOAD_TOO_LARGE, why).into_response(),
        };
    if let Some(write) = write
        && let Some(trace) = up.ai.trace(&headers)
        && let Some(response) = create(&up, write, &headers, &trace).await
    {
        return response;
    }
    original::fallback(
        "ai_writes/cv_analysis",
        "declined",
        State(original),
        sent.into_request(),
    )
    .await
}

/// The row's fields from the parameters: `params[name].presence`.
struct Fields {
    target_job: Option<String>,
    target_industry: Option<String>,
    /// `None` for one the model's `inclusion` refuses: `create!` raises after the counter.
    language: Option<&'static str>,
}

/// `None` when the row would store or refuse them otherwise: a value that is not text (a list or
/// hash from a query), a NUL (Postgres refuses it).
fn fields(params: &Map<String, Json>) -> Option<Fields> {
    let text = |name: &str| -> Option<Option<String>> {
        match params.get(name) {
            None => Some(None),
            Some(Json::String(text)) if text.contains('\0') => None,
            Some(Json::String(text)) if writes::blank(Some(text)) => Some(None),
            Some(Json::String(text)) => Some(Some(text.clone())),
            Some(_) => None,
        }
    };
    let language = match text("language")? {
        None => Some("ar"),
        Some(language) => LANGUAGES.into_iter().find(|l| *l == language),
    };
    Some(Fields {
        target_job: text("target_job")?,
        target_industry: text("target_industry")?,
        language,
    })
}

/// What the action's checks of `params[:pdf_file]` end with, read before the gate writes
/// anything and answered after it, in Rails' order.
#[derive(Debug, PartialEq, Eq)]
enum Pdf {
    /// `params[:pdf_file].present?` is false: `pdf_required` (422).
    Missing,
    /// Over 10 MB: `file_too_large` (422).
    TooLarge,
    /// `LinkedinPdfParserService` raised (`LinkedinPdfParseError`, or a plain field's `path`):
    /// the last `rescue`, `processing_error` (422), before any use is spent.
    Unreadable(String),
    /// The text and the file's name.
    Read { text: String, filename: String },
}

/// `params[:pdf_file]` as the action checks and parses it.
fn read_pdf(file: Option<&Upload>, field: Option<&Json>) -> Pdf {
    let Some(file) = file else {
        // A plain field: blank is not `present?`; text is, and `pdf_file.path` then raises.
        return match field {
            None | Some(Json::Null) => Pdf::Missing,
            Some(Json::String(text)) if writes::blank(Some(text)) => Pdf::Missing,
            Some(_) => Pdf::Unreadable("undefined method `path' for an instance of String".into()),
        };
    };
    if file.data.len() > MAX_PDF {
        return Pdf::TooLarge;
    }
    match pdf_reader::analysis_text(&file.data) {
        Ok(text) => Pdf::Read {
            text,
            filename: file.filename.clone(),
        },
        Err(why) => Pdf::Unreadable(format!("Failed to read PDF: {}", why.0)),
    }
}

async fn create(
    up: &Uploads,
    mut write: Write,
    headers: &HeaderMap,
    trace: &Trace,
) -> Option<Response> {
    let ai = &up.ai;
    if write.method != Method::POST {
        return None;
    }
    let pdf = read_pdf(pdf_file(&write), write.params.get("pdf_file"));
    let fields = fields(&write.params);
    let user = ai.user(&mut write, SWITCH).await?;
    let refusal = Refusal::read(&write.visit, headers, &write.base_url)?;
    let busy = ai.busy("default", SystemTime::now(), SWITCH).await?;
    let base_url = write.base_url.clone();
    let analytics = write.analytics.clone();
    let visit = match ai
        .gate(write.visit, &refusal, &THROTTLE, user.id, &busy, SWITCH)
        .await?
    {
        Ok(visit) => visit,
        Err(refused) => return Some(refused),
    };
    // From here Rust answers whatever happens: the counter is written.
    analytics.track(user.id, "cv_analysis_upload_started", json!({}));
    let page = format!("{base_url}/cv-analysis");
    let unprocessable = StatusCode::UNPROCESSABLE_ENTITY;
    let (text, filename) = match pdf {
        Pdf::Missing => {
            let key = "ux_i18n.cv_analyses.pdf_required";
            return reject(ai, visit, &page, key, unprocessable);
        }
        Pdf::TooLarge => {
            let key = "ux_i18n.cv_analyses.file_too_large";
            return reject(ai, visit, &page, key, unprocessable);
        }
        Pdf::Unreadable(why) => return processing_error(ai, visit, &page, &why),
        Pdf::Read { text, filename } => (text, filename),
    };
    if writes::blank(Some(&text)) {
        return reject(
            ai,
            visit,
            &page,
            "ux_i18n.cv_analyses.text_extraction_failed",
            StatusCode::UNPROCESSABLE_ENTITY,
        );
    }
    let pool = ai.db.primary();
    match consume(pool, &user.payer, Usage::DocumentAi).await {
        Ok(true) => {}
        Ok(false) => {
            return reject(
                ai,
                visit,
                &page,
                "ux_i18n.cv_analyses.limit_reached",
                StatusCode::TOO_MANY_REQUESTS,
            );
        }
        Err(why) => return processing_error(ai, visit, &page, &why),
    }
    // A target or language the row cannot store (a list, a NUL): `create!` raises after the
    // counter, the last `rescue`.
    let Some(fields) = fields else {
        return processing_error(ai, visit, &page, "a target or the language is not text");
    };
    let has_target_job = fields.target_job.is_some();
    let has_target_industry = fields.target_industry.is_some();
    let Some(language) = fields.language else {
        // `create!`'s `ActiveRecord::RecordInvalid`, rescued: the use stays spent.
        return processing_error(
            ai,
            visit,
            &page,
            "Validation failed: Language is not included in the list",
        );
    };
    let stored = up.encryption.encrypt(&text);
    let id = match insert(ai, user.id, &filename, &stored, &fields, language).await {
        Ok(id) => id,
        Err(why) => return processing_error(ai, visit, &page, &why),
    };
    let options = sidekiq_options();
    let job = NativeJob {
        class: "CvAnalysisJob",
        options: &options,
        args: vec![json!(id)],
    };
    if let Err(why) = ai
        .redis
        .push(job.queue(), &job.payload(trace.clone(), SystemTime::now()))
        .await
    {
        if let Err(failed) = fail_unfinished(pool, id, &why).await {
            eprintln!("front door: {SWITCH}: failing analysis {id}: {failed}");
        }
        return processing_error(ai, visit, &page, &why);
    }
    analytics.track(
        user.id,
        "cv_analysis_upload_success",
        json!({
            "analysis_id": id,
            "language": language,
            "has_target_job": has_target_job,
            "has_target_industry": has_target_industry,
        }),
    );
    match visit.format {
        Format::Json => ai.json(
            visit,
            &json!({
                "success": true,
                "analysis_id": id,
                "status_url": format!("/cv-analysis/{id}/status.json"),
            }),
            StatusCode::OK,
        ),
        _ => visit.redirect(&ai.site, &format!("{base_url}/cv-analysis/{id}")),
    }
}

/// `reject_upload(message, status)` (and the same `respond_to` for no text): JSON with the status,
/// or the alert and a redirect to the page.
fn reject(
    ai: &AiWrites,
    mut visit: Visit,
    page: &str,
    key: &str,
    status: StatusCode,
) -> Option<Response> {
    let message = ai.site.views.text(visit.locale, key).ok()?;
    match visit.format {
        Format::Json => ai.json(
            visit,
            &json!({ "success": false, "error": message }),
            status,
        ),
        _ => {
            visit.set_flash("alert", message);
            visit.redirect(&ai.site, page)
        }
    }
}

/// The action's last `rescue`: `processing_error`, as JSON (422) or the redirect.
fn processing_error(ai: &AiWrites, visit: Visit, page: &str, why: &str) -> Option<Response> {
    eprintln!("front door: {SWITCH}: CV Analysis creation error: {why}");
    reject(
        ai,
        visit,
        page,
        "ux_i18n.cv_analyses.processing_error",
        StatusCode::UNPROCESSABLE_ENTITY,
    )
}

/// `current_user.cv_analyses.create!(...)`: the row as the model makes it (`set_defaults`).
async fn insert(
    ai: &AiWrites,
    user_id: i64,
    filename: &str,
    extracted_text: &str,
    fields: &Fields,
    language: &str,
) -> Result<i64, String> {
    let now = timestamp(SystemTime::now());
    sqlx::query_scalar(
        "INSERT INTO \"cv_analyses\" (\"user_id\", \"status\", \"original_filename\", \
         \"extracted_text\", \"analysis_results\", \"target_job\", \"target_industry\", \
         \"language\", \"metadata\", \"created_at\", \"updated_at\", \"progress\") \
         VALUES ($1, 'pending', $2, $3, '{}'::jsonb, $4, $5, $6, '{}'::jsonb, $7::timestamp, \
         $7::timestamp, 0) RETURNING \"id\"",
    )
    .bind(user_id)
    .bind(filename)
    .bind(extracted_text)
    .bind(&fields.target_job)
    .bind(&fields.target_industry)
    .bind(language)
    .bind(&now)
    .fetch_one(ai.db.primary())
    .await
    .map_err(|e| e.to_string())
}

/// `CvAnalysis#fail_unfinished!(message)`: under the row's lock, `pending` or `processing` to
/// `failed` with the message.
async fn fail_unfinished(pool: &sqlx::PgPool, id: i64, message: &str) -> Result<(), String> {
    let result = async {
        let mut tx = pool.begin().await?;
        let status: Option<String> = sqlx::query_scalar(
            "SELECT \"status\" FROM \"cv_analyses\" WHERE \"cv_analyses\".\"id\" = $1 \
             LIMIT 1 FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        if matches!(status.as_deref(), Some("pending" | "processing")) {
            sqlx::query(
                "UPDATE \"cv_analyses\" SET \"status\" = 'failed', \"error_message\" = $1, \
                 \"updated_at\" = $2::timestamp WHERE \"cv_analyses\".\"id\" = $3",
            )
            .bind(message)
            .bind(timestamp(SystemTime::now()))
            .bind(id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok::<_, sqlx::Error>(())
    }
    .await;
    result.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(pairs: &[(&str, Json)]) -> Map<String, Json> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), v.clone()))
            .collect()
    }

    fn upload(data: Vec<u8>) -> Upload {
        Upload {
            name: "pdf_file".into(),
            filename: "cv.pdf".into(),
            content_type: Some("application/pdf".into()),
            data,
        }
    }

    fn fixture(name: &str) -> Vec<u8> {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        std::fs::read(root.join("rust/fixtures/pdf_text/files").join(name)).unwrap()
    }

    /// Every upload gets the action's own answer, none is left for Rails: no file, a blank or
    /// text field, over 10 MB, empty, not a PDF, damaged, and a PDF that reads.
    #[test]
    fn answers_every_upload() {
        assert_eq!(read_pdf(None, None), Pdf::Missing);
        assert_eq!(read_pdf(None, Some(&json!(" "))), Pdf::Missing);
        assert!(matches!(
            read_pdf(None, Some(&json!("x"))),
            Pdf::Unreadable(_)
        ));
        assert_eq!(
            read_pdf(Some(&upload(vec![b'%'; MAX_PDF + 1])), None),
            Pdf::TooLarge
        );
        for bad in [
            Vec::new(),
            b"hello, not a PDF".to_vec(),
            b"%PDF-1.4\nnot a pdf\nstartxref\n0\n%%EOF\n".to_vec(),
        ] {
            assert!(
                matches!(
                    read_pdf(Some(&upload(bad.clone())), None),
                    Pdf::Unreadable(_)
                ),
                "{bad:?}"
            );
        }
        let Pdf::Read { text, filename } =
            read_pdf(Some(&upload(fixture("chrome-cv_en.pdf"))), None)
        else {
            panic!("the fixture reads");
        };
        assert!(!text.is_empty());
        assert_eq!(filename, "cv.pdf");
    }

    #[test]
    fn reads_the_fields_as_the_action() {
        let f = fields(&params(&[])).unwrap();
        assert_eq!(
            (f.target_job, f.target_industry, f.language),
            (None, None, Some("ar"))
        );
        let f = fields(&params(&[
            ("target_job", json!("  ")),
            ("target_industry", json!("Tech")),
            ("language", json!("en")),
        ]))
        .unwrap();
        assert_eq!(
            (f.target_job, f.target_industry.as_deref(), f.language),
            (None, Some("Tech"), Some("en"))
        );
        assert_eq!(
            fields(&params(&[("language", json!(" "))]))
                .unwrap()
                .language,
            Some("ar")
        );
        assert_eq!(
            fields(&params(&[("language", json!("fr"))]))
                .unwrap()
                .language,
            None
        );
        for bad in [
            ("language", json!(["en"])),
            ("target_job", json!("a\0b")),
            ("target_job", json!({"a": "b"})),
        ] {
            assert!(
                fields(&params(std::slice::from_ref(&bad))).is_none(),
                "{bad:?}"
            );
        }
    }
}
