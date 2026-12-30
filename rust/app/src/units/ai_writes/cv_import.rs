//! `POST /cv-import`: CvImportsController#create (packs/imports), as the CV builder's import
//! dialog posts it (`FormData` with `pdf_file`, `X-CSRF-Token`, a bare `fetch`'s `*/*`), for a user
//! `AiWrites` serves.
//!
//! In Rails' order: `rate_limit_per_user` `cv-import` (5 a minute), `refuse_when_ai_busy`, then
//! the action: the file (`application/pdf`, at most 10 MB) read by `CvPdfImportService` (Rust's
//! `pdf_reader`, the gem's text to the byte); an Arabic CV is refused (422); the `cv_imports` row
//! saved (`pending`, the text encrypted, the language, the file's name); `UsageGate.allow!` under
//! the import's `charge_key` (`charge::allow`: the ledger key, a free use, then credits while
//! billing is on), or blocked: the row destroyed and the limit answered (429, with
//! `credits_upsell`); `CvImportJob` pushed with the import's id (and the charge key when a credit
//! paid); the JSON.
//!
//! The action's own refusals (no `pdf_file`, another type, over 10 MB) and the service's
//! `CorruptedFileError` (no pages, no text, the gem's `MalformedPDFError`) are answered after the
//! gate, as 422 JSON.
//!
//! With no Rails behind the front door Rust answers every upload: a `pdf_file` sent as a plain
//! field is `pdf_only` (text has no `content_type`), and a PDF `pdf_reader` cannot read is
//! `corrupted_file` with the translated `malformed_file`. Rails keeps only what `AiWrites` and
//! `units::writes` leave to it.
//!
//! A write that fails after the row is saved is answered as the action's `rescue` does
//! (`CvImport.fail_active!` with Rust's error text and its refund, 500 JSON).

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value as Json, json};

use super::charge::{self, Charge};
use super::uploads::{MAX_PDF, Uploads, pdf_file};
use super::{AiWrites, Refusal, Throttle, Trace, Usage};
use crate::effects::pg::timestamp;
use crate::effects::sidekiq::NativeJob;
use crate::original::{self, Original};
use crate::pdf_reader::{self, ImportOutcome};
use crate::units::html::Visit;
use crate::units::multipart::Upload;
use crate::units::writes::{self, Csrf, Write};

/// The unit's name in the front door's log (`<name> off: <why>` when it cannot load).
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_CV_IMPORT";

pub const PATH: &str = "/cv-import";

/// The texts the action prints, checked at start.
pub(super) const TEXTS: [&str; 9] = [
    "ux_credits.get_credits",
    "ux_i18n.cv_analyses.malformed_file",
    "ux_i18n2.cv_imports.analyzing",
    "ux_i18n2.cv_imports.arabic_content",
    "ux_i18n2.cv_imports.file_too_large",
    "ux_i18n2.cv_imports.limit_reached",
    "ux_i18n2.cv_imports.pdf_only",
    "ux_i18n2.cv_imports.pdf_required",
    "ux_i18n2.cv_imports.unexpected_error",
];

const THROTTLE: Throttle = Throttle {
    controller_path: "cv_imports",
    name: "cv-import",
    to: 5,
    within: Duration::from_secs(60),
};

/// `CvImportJob`'s `get_sidekiq_options`: Sidekiq's `retry` and `queue`, then
/// `sidekiq_options retry: 3, backtrace: true`.
fn sidekiq_options() -> [(&'static str, Json); 3] {
    [
        ("retry", json!(3)),
        ("queue", json!("default")),
        ("backtrace", json!(true)),
    ]
}

pub async fn serve(up: Arc<Uploads>, State(original): State<Original>, req: Request) -> Response {
    if req.uri().path() != PATH || req.method() != Method::POST {
        return original::fallback("ai_writes/cv_import", "other-route", State(original), req)
            .await;
    }
    let headers = req.headers().clone();
    let (write, sent) = match writes::read_upload(req, up.ai.site.keys(), Csrf::Always, false).await
    {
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
        "ai_writes/cv_import",
        "declined",
        State(original),
        sent.into_request(),
    )
    .await
}

/// What the action's checks of the file end with, read before the gate writes anything.
enum Checked {
    Parsed(pdf_reader::Import, String),
    /// One of the action's own refusals: the text's key, 422 JSON.
    Refused(&'static str),
    /// `CorruptedFileError`'s message, 422 JSON with `error_type`.
    Corrupted(String),
    /// A PDF Rust's reader cannot read (encryption, a filter it does not port, damage it does
    /// not name as pdf-reader does): `corrupted_file` with the translated `malformed_file`.
    Unreadable,
}

/// `params[:pdf_file]` as the action checks and parses it. A plain field that is not blank is
/// text, not a file (`content_type` would raise): `pdf_only`.
fn check(file: Option<&Upload>, field: Option<&Json>) -> Checked {
    let Some(file) = file else {
        return match field {
            Some(Json::String(text)) if !writes::blank(Some(text)) => {
                Checked::Refused("ux_i18n2.cv_imports.pdf_only")
            }
            None | Some(Json::Null | Json::String(_)) => {
                Checked::Refused("ux_i18n2.cv_imports.pdf_required")
            }
            Some(_) => Checked::Refused("ux_i18n2.cv_imports.pdf_only"),
        };
    };
    if file.content_type.as_deref() != Some("application/pdf") {
        return Checked::Refused("ux_i18n2.cv_imports.pdf_only");
    }
    if file.data.len() > MAX_PDF {
        return Checked::Refused("ux_i18n2.cv_imports.file_too_large");
    }
    match pdf_reader::import_outcome(&file.data) {
        Ok(ImportOutcome::Parsed(parsed)) => Checked::Parsed(parsed, file.filename.clone()),
        Ok(ImportOutcome::NoPages) => Checked::Corrupted("الملف فارغ أو تالف".into()),
        Ok(ImportOutcome::NoText) => Checked::Corrupted(
            "لم نتمكن من استخراج النص من الملف. قد يكون الملف عبارة عن صورة أو محمي".into(),
        ),
        Ok(ImportOutcome::Malformed(message)) => {
            Checked::Corrupted(format!("الملف تالف أو محمي: {message}"))
        }
        Err(why) => {
            eprintln!("front door: {SWITCH}: a PDF Rust cannot read: {}", why.0);
            Checked::Unreadable
        }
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
    let checked = check(pdf_file(&write), write.params.get("pdf_file"));
    let user = ai.user(&mut write, SWITCH).await?;
    let refusal = Refusal::read(&write.visit, headers, &write.base_url)?;
    let pool = ai.db.primary();
    let busy = ai.busy("default", SystemTime::now(), SWITCH).await?;
    let visit = match ai
        .gate(write.visit, &refusal, &THROTTLE, user.id, &busy, SWITCH)
        .await?
    {
        Ok(visit) => visit,
        Err(refused) => return Some(refused),
    };
    // From here Rust answers whatever happens: the counter is written.
    let (parsed, filename) = match checked {
        Checked::Parsed(parsed, filename) => (parsed, filename),
        Checked::Refused(key) => {
            let error = ai.site.views.text(visit.locale, key).ok()?;
            return ai.json(
                visit,
                &json!({ "success": false, "error": error }),
                StatusCode::UNPROCESSABLE_ENTITY,
            );
        }
        Checked::Unreadable => {
            let error = ai
                .site
                .views
                .text(visit.locale, "ux_i18n.cv_analyses.malformed_file")
                .ok()?;
            return ai.json(
                visit,
                &json!({ "success": false, "error": error, "error_type": "corrupted_file" }),
                StatusCode::UNPROCESSABLE_ENTITY,
            );
        }
        // `rescue CvPdfImportService::CorruptedFileError`.
        Checked::Corrupted(error) => {
            return ai.json(
                visit,
                &json!({ "success": false, "error": error, "error_type": "corrupted_file" }),
                StatusCode::UNPROCESSABLE_ENTITY,
            );
        }
    };
    if parsed.language == "ar" {
        let error = ai
            .site
            .views
            .text(visit.locale, "ux_i18n2.cv_imports.arabic_content")
            .ok()?;
        return ai.json(
            visit,
            &json!({ "success": false, "error": error, "error_type": "arabic_content" }),
            StatusCode::UNPROCESSABLE_ENTITY,
        );
    }
    let stored = up.encryption.encrypt(&parsed.text);
    let id = match insert(ai, user.id, &filename, &stored, parsed.language).await {
        Ok(id) => id,
        // `@cv_import.save` raised: nothing persisted, nothing to fail.
        Err(why) => return unexpected(ai, visit, &why),
    };
    let charge_key = format!("cv_import:{id}");
    let args = match charge::allow(
        pool,
        &user.payer,
        Usage::DocumentAi,
        &charge_key,
        ai.signup_bonus,
    )
    .await
    {
        Ok(Charge::Free) => vec![json!(id)],
        Ok(Charge::Credit { .. }) => vec![json!(id), json!(charge_key)],
        Ok(Charge::Blocked) => {
            if let Err(why) = destroy(pool, id).await {
                return failed(ai, visit, user.id, id, &why).await;
            }
            let error = ai
                .site
                .views
                .text(visit.locale, "ux_i18n2.cv_imports.limit_reached")
                .ok()?;
            let mut body = Map::new();
            body.insert("success".into(), json!(false));
            body.insert("error".into(), Json::String(error));
            body.insert("limit_reached".into(), json!(true));
            let locale = visit.locale;
            body.extend(
                user.payer
                    .upsell(|| ai.site.views.text(locale, "ux_credits.get_credits").ok())?,
            );
            return ai.json(visit, &Json::Object(body), StatusCode::TOO_MANY_REQUESTS);
        }
        Err(why) => return failed(ai, visit, user.id, id, &why).await,
    };
    let options = sidekiq_options();
    let job = NativeJob {
        class: "CvImportJob",
        options: &options,
        args,
    };
    if let Err(why) = ai
        .redis
        .push(job.queue(), &job.payload(trace.clone(), SystemTime::now()))
        .await
    {
        return failed(ai, visit, user.id, id, &why).await;
    }
    let message = ai
        .site
        .views
        .text(visit.locale, "ux_i18n2.cv_imports.analyzing")
        .ok()?;
    ai.json(
        visit,
        &json!({
            "success": true,
            "id": id,
            "status_url": format!("/cv-import/{id}/status.json"),
            "message": message,
        }),
        StatusCode::OK,
    )
}

/// `CvImport.new(...).save`: the row as the model makes it.
async fn insert(
    ai: &AiWrites,
    user_id: i64,
    filename: &str,
    extracted_text: &str,
    language: &str,
) -> Result<i64, String> {
    let now = timestamp(SystemTime::now());
    sqlx::query_scalar(
        "INSERT INTO \"cv_imports\" (\"user_id\", \"status\", \"original_filename\", \
         \"extracted_text\", \"parsed_data\", \"detected_language\", \"created_at\", \"updated_at\") \
         VALUES ($1, 'pending', $2, $3, '{}'::jsonb, $4, $5::timestamp, $5::timestamp) RETURNING \"id\"",
    )
    .bind(user_id)
    .bind(filename)
    .bind(extracted_text)
    .bind(language)
    .bind(&now)
    .fetch_one(ai.db.primary())
    .await
    .map_err(|e| e.to_string())
}

/// `@cv_import.destroy`.
async fn destroy(pool: &sqlx::PgPool, id: i64) -> Result<(), String> {
    sqlx::query("DELETE FROM \"cv_imports\" WHERE \"cv_imports\".\"id\" = $1")
        .bind(id)
        .execute(pool)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// The action's last `rescue` once the row is saved: `CvImport.fail_active!(id, message)` (the
/// conditional `update_all`, then `refund_charge!` when it changed the row: the credit charged
/// under `cv_import:<id>`, if any, given back), then the 500 JSON.
async fn failed(ai: &AiWrites, visit: Visit, user_id: i64, id: i64, why: &str) -> Option<Response> {
    let pool = ai.db.primary();
    let result = sqlx::query(
        "UPDATE \"cv_imports\" SET \"status\" = 'failed', \"error_message\" = $1, \
         \"updated_at\" = $2::timestamp WHERE \"cv_imports\".\"id\" = $3 \
         AND \"cv_imports\".\"status\" IN ('pending', 'processing')",
    )
    .bind(why)
    .bind(timestamp(SystemTime::now()))
    .bind(id)
    .execute(pool)
    .await;
    match result {
        Err(failed) => eprintln!("front door: {SWITCH}: failing import {id}: {failed}"),
        Ok(done) if done.rows_affected() == 1 => {
            let key = format!("cv_import:{id}");
            if let Err(failed) = charge::refund(pool, user_id, Usage::DocumentAi, &key).await {
                eprintln!("front door: {SWITCH}: refunding import {id}: {failed}");
            }
        }
        Ok(_) => {}
    }
    unexpected(ai, visit, why)
}

/// `t("ux_i18n2.cv_imports.unexpected_error")`, 500 JSON.
fn unexpected(ai: &AiWrites, visit: Visit, why: &str) -> Option<Response> {
    eprintln!("front door: {SWITCH}: [CvImport] Unexpected error: {why}");
    let error = ai
        .site
        .views
        .text(visit.locale, "ux_i18n2.cv_imports.unexpected_error")
        .ok()?;
    ai.json(
        visit,
        &json!({ "success": false, "error": error, "error_type": "unknown" }),
        StatusCode::INTERNAL_SERVER_ERROR,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::units::multipart;

    fn upload(content_type: &str, data: Vec<u8>) -> Upload {
        Upload {
            name: "pdf_file".into(),
            filename: "cv.pdf".into(),
            content_type: Some(content_type.into()),
            data,
        }
    }

    fn refused(checked: Checked) -> Option<&'static str> {
        match checked {
            Checked::Refused(key) => Some(key),
            _ => None,
        }
    }

    /// Every upload gets the action's own answer, none is left for Rails.
    #[test]
    fn answers_every_upload() {
        assert_eq!(
            refused(check(None, None)),
            Some("ux_i18n2.cv_imports.pdf_required")
        );
        assert_eq!(
            refused(check(None, Some(&json!("x")))),
            Some("ux_i18n2.cv_imports.pdf_only")
        );
        assert_eq!(
            refused(check(Some(&upload("text/plain", b"hi".to_vec())), None)),
            Some("ux_i18n2.cv_imports.pdf_only")
        );
        let big = upload("application/pdf", vec![b'%'; MAX_PDF + 1]);
        assert_eq!(
            refused(check(Some(&big), None)),
            Some("ux_i18n2.cv_imports.file_too_large")
        );
        for bad in [
            Vec::new(),
            b"hello, not a PDF".to_vec(),
            b"%PDF-1.4\nnot a pdf\nstartxref\n0\n%%EOF\n".to_vec(),
        ] {
            let checked = check(Some(&upload("application/pdf", bad.clone())), None);
            assert!(
                matches!(checked, Checked::Unreadable | Checked::Corrupted(_)),
                "{bad:?}"
            );
        }
    }

    /// A browser's body, from its bytes to the action's answer.
    #[test]
    fn accepts_a_percent_in_the_filename() {
        let pdf = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../fixtures/pdf_text/files/chrome-cv_en.pdf"
        ))
        .unwrap();
        let sent = |filename: &str| {
            let head = format!(
                "--b\r\nContent-Disposition: form-data; name=\"pdf_file\"; filename=\"{filename}\"\r\nContent-Type: application/pdf\r\n\r\n"
            );
            let body = [head.as_bytes(), &pdf, b"\r\n--b--\r\n"].concat();
            let form = multipart::parse("multipart/form-data; boundary=b", &body).unwrap();
            check(form.upload.as_ref(), form.fields.get("pdf_file"))
        };
        assert!(
            matches!(sent("CV%20final.pdf"), Checked::Parsed(_, name) if name == "CV%20final.pdf")
        );
        assert_eq!(refused(sent("")), Some("ux_i18n2.cv_imports.pdf_required"));
    }
}
