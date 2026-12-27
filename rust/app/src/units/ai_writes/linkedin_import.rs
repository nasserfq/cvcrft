//! `POST /linkedin-import`: LinkedinImportsController#create (packs/imports), as the upload page
//! posts it (`FormData` with `pdf_file` and the form's token, `X-CSRF-Token`,
//! `Accept: application/json`) or the form itself without JavaScript (HTML), for a user `AiWrites`
//! serves.
//!
//! In Rails' order: `rate_limit_per_user` `linkedin-import` (5 a minute), `refuse_when_ai_busy`,
//! then the action: no `pdf_file` is `Please upload a LinkedIn PDF file` (422 JSON, or the alert
//! and a redirect to the page); `UsageGate.available?(:document_ai)` (billing off: a free use
//! left, or billing on and the balance covers the cost), else the limit (429 JSON with
//! `credits_upsell`, or the redirect); the file read by `LinkedinPdfParserService` (Rust's
//! `pdf_reader`, the gem's text to the byte); the `linkedin_imports` row saved (`pending`, the
//! text encrypted, the file's name); `UsageGate.allow!` under the import's `charge_key`
//! (`charge::allow`: the ledger key, a free use, then credits while billing is on), or blocked: the
//! row destroyed and the limit answered; `LinkedinImportJob` pushed with the import's id (and the
//! charge key when a credit paid); the JSON, or a redirect to its status page.
//!
//! Over 10 MB is the action's `reject_upload` (422); a PDF the gem calls malformed is the
//! `LinkedinPdfParseError` rescue (`Failed to parse PDF: Invalid PDF file: <message>`, 422 JSON or
//! the alert and the redirect), after `available?`. A PDF with no text is saved as Ruby saves it
//! (its `US-ASCII` empty text with the `e` header).
//!
//! Rails also keeps: a PDF `pdf_reader` leaves to it (any construct it does not read as the gem
//! does, another error the gem raises), a blank file name (the model's validation), a `pdf_file`
//! that is not the body's file, and whatever `AiWrites` and `units::writes` leave to it.
//!
//! A write that fails after the row is saved is answered as the action's `rescue` does
//! (`LinkedinImport.fail_active!` with Rust's error text and its refund),
//! then the exception's 500 (public/500.html, or PublicExceptions' JSON).

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value as Json, json};

use super::charge::{self, Charge, Payer};
use super::uploads::{MAX_PDF, Uploads, pdf_file};
use super::{AiWrites, Refusal, Throttle, Trace, Usage};
use crate::effects::pg::timestamp;
use crate::effects::sidekiq::NativeJob;
use crate::headers;
use crate::original::{self, Original};
use crate::pdf_reader;
use crate::units::app_page;
use crate::units::html::{self, Format, Visit};
use crate::units::writes::{self, Csrf, Write};

/// Kill switch: `RUST_ANYTHING_UNIT_LINKEDIN_IMPORT=original` leaves LinkedIn PDF uploads to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_LINKEDIN_IMPORT";

pub const PATH: &str = "/linkedin-import";

/// The action's own texts (not translated).
const NO_FILE: &str = "Please upload a LinkedIn PDF file";
const TOO_LARGE: &str = "حجم الملف كبير جداً. الحد الأقصى 10 ميجابايت";
const LIMIT_REACHED: &str = "لقد وصلت إلى الحد الأقصى لتحليل واستيراد الملفات.";

const THROTTLE: Throttle = Throttle {
    controller_path: "linkedin_imports",
    name: "linkedin-import",
    to: 5,
    within: Duration::from_secs(60),
};

/// `LinkedinImportJob`'s `get_sidekiq_options`: Sidekiq's `retry` and `queue`, then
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
        return original::fallback(
            "ai_writes/linkedin_import",
            "other-route",
            State(original),
            req,
        )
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
        "ai_writes/linkedin_import",
        "declined",
        State(original),
        sent.into_request(),
    )
    .await
}

/// What the request sent as `params[:pdf_file]`, as the action goes on with it.
enum Pdf {
    /// No `pdf_file`.
    Missing,
    /// Over 10 MB.
    TooLarge,
    /// The text, and whether Ruby holds it as `US-ASCII` (`pdf_reader::Analysis`).
    Read {
        filename: String,
        text: String,
        us_ascii: bool,
    },
    /// `LinkedinPdfParseError` for the gem's `MalformedPDFError`: `Invalid PDF file: <message>`.
    Malformed(&'static str),
}

/// `None` (Rails) for a file Rust does not read as Rails does.
fn read_pdf(write: &Write) -> Option<Pdf> {
    let Some(file) = pdf_file(write) else {
        return (!write.params.contains_key("pdf_file")).then_some(Pdf::Missing);
    };
    if file.data.len() > MAX_PDF {
        return Some(Pdf::TooLarge);
    }
    if app_page::blank(&file.filename) || file.filename.contains('\0') {
        return None;
    }
    match pdf_reader::analysis(&file.data) {
        Ok(analysis) => Some(Pdf::Read {
            filename: file.filename.clone(),
            text: analysis.text,
            us_ascii: analysis.us_ascii,
        }),
        Err(why) => pdf_reader::malformed_message(why).map(Pdf::Malformed),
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
    let pdf = read_pdf(&write)?;
    let user = ai.user(&mut write, SWITCH).await?;
    let refusal = Refusal::read(&write.visit, headers, &write.base_url)?;
    let pool = ai.db.primary();
    let busy = ai.busy("default", SystemTime::now(), SWITCH).await?;
    let page = format!("{}{PATH}", write.base_url);
    let base_url = write.base_url.clone();
    let visit = match ai
        .gate(write.visit, &refusal, &THROTTLE, user.id, &busy, SWITCH)
        .await?
    {
        Ok(visit) => visit,
        Err(refused) => return Some(refused),
    };
    // From here Rust answers whatever happens: the counter is written.
    let unprocessable = StatusCode::UNPROCESSABLE_ENTITY;
    match pdf {
        Pdf::Missing => return reject(ai, visit, &page, NO_FILE, unprocessable),
        Pdf::TooLarge => return reject(ai, visit, &page, TOO_LARGE, unprocessable),
        Pdf::Read { .. } | Pdf::Malformed(_) => {}
    }
    match charge::available(pool, &user.payer, Usage::DocumentAi, ai.signup_bonus).await {
        Ok(true) => {}
        Ok(false) => return limit_reached(ai, visit, &page, &user.payer),
        // Raised before the row: nothing to fail.
        Err(why) => return Some(server_error(ai, &visit, &why)),
    }
    let (filename, text, us_ascii) = match pdf {
        Pdf::Read {
            filename,
            text,
            us_ascii,
        } => (filename, text, us_ascii),
        // `rescue LinkedinPdfParserService::LinkedinPdfParseError`.
        Pdf::Malformed(message) => {
            let error = format!("Failed to parse PDF: Invalid PDF file: {message}");
            return reject(ai, visit, &page, &error, unprocessable);
        }
        Pdf::Missing | Pdf::TooLarge => return None,
    };
    let stored = up
        .encryption
        .encrypt_encoded(&text, us_ascii.then_some("US-ASCII"));
    let id = match insert(ai, user.id, &filename, &stored).await {
        Ok(id) => id,
        Err(why) => return Some(server_error(ai, &visit, &why)),
    };
    let charge_key = format!("linkedin_import:{id}");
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
                return Some(failed(ai, &visit, user.id, id, &why).await);
            }
            return limit_reached(ai, visit, &page, &user.payer);
        }
        Err(why) => return Some(failed(ai, &visit, user.id, id, &why).await),
    };
    let options = sidekiq_options();
    let job = NativeJob {
        class: "LinkedinImportJob",
        options: &options,
        args,
    };
    if let Err(why) = ai
        .redis
        .push(job.queue(), &job.payload(trace.clone(), SystemTime::now()))
        .await
    {
        return Some(failed(ai, &visit, user.id, id, &why).await);
    }
    match visit.format {
        Format::Json => ai.json(
            visit,
            &json!({
                "success": true,
                "id": id,
                "status_url": format!("{PATH}/{id}/status.json"),
            }),
            StatusCode::OK,
        ),
        Format::Html | Format::Any => {
            visit.redirect(&ai.site, &format!("{base_url}{PATH}/{id}/status"))
        }
    }
}

/// `reject_upload(message, status, **extra)` (and the same `respond_to` for no file): JSON with the
/// status, or the alert and a redirect to the page.
fn reject_with(
    ai: &AiWrites,
    mut visit: Visit,
    page: &str,
    message: &str,
    status: StatusCode,
    extra: Map<String, Json>,
) -> Option<Response> {
    match visit.format {
        Format::Json => {
            let mut body = Map::new();
            body.insert("success".into(), json!(false));
            body.insert("error".into(), json!(message));
            body.extend(extra);
            ai.json(visit, &Json::Object(body), status)
        }
        Format::Html | Format::Any => {
            visit.set_flash("alert", message.to_string());
            visit.redirect(&ai.site, page)
        }
    }
}

fn reject(
    ai: &AiWrites,
    visit: Visit,
    page: &str,
    message: &str,
    status: StatusCode,
) -> Option<Response> {
    reject_with(ai, visit, page, message, status, Map::new())
}

/// `reject_limit`: `limit_reached` and `credits_upsell` (empty while billing is off).
fn limit_reached(ai: &AiWrites, visit: Visit, page: &str, payer: &Payer) -> Option<Response> {
    let mut extra = Map::new();
    extra.insert("limit_reached".into(), json!(true));
    let locale = visit.locale;
    extra.extend(payer.upsell(|| ai.site.views.text(locale, "ux_credits.get_credits").ok())?);
    reject_with(
        ai,
        visit,
        page,
        LIMIT_REACHED,
        StatusCode::TOO_MANY_REQUESTS,
        extra,
    )
}

/// `LinkedinImport.new(...).save`: the row as the model makes it (`parsed_data` defaults to `{}`).
async fn insert(
    ai: &AiWrites,
    user_id: i64,
    filename: &str,
    extracted_text: &str,
) -> Result<i64, String> {
    let now = timestamp(SystemTime::now());
    sqlx::query_scalar(
        "INSERT INTO \"linkedin_imports\" (\"user_id\", \"status\", \"original_filename\", \
         \"extracted_text\", \"parsed_data\", \"created_at\", \"updated_at\") \
         VALUES ($1, 'pending', $2, $3, '{}'::jsonb, $4::timestamp, $4::timestamp) \
         RETURNING \"id\"",
    )
    .bind(user_id)
    .bind(filename)
    .bind(extracted_text)
    .bind(&now)
    .fetch_one(ai.db.primary())
    .await
    .map_err(|e| e.to_string())
}

/// `@linkedin_import.destroy`.
async fn destroy(pool: &sqlx::PgPool, id: i64) -> Result<(), String> {
    sqlx::query("DELETE FROM \"linkedin_imports\" WHERE \"linkedin_imports\".\"id\" = $1")
        .bind(id)
        .execute(pool)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// The action's last `rescue` once the row is saved: `LinkedinImport.fail_active!(id, message)`
/// (then `refund_charge!`: the credit charged under `linkedin_import:<id>`, if any, given back), then
/// the exception re-raised.
async fn failed(ai: &AiWrites, visit: &Visit, user_id: i64, id: i64, why: &str) -> Response {
    let pool = ai.db.primary();
    let result = sqlx::query(
        "UPDATE \"linkedin_imports\" SET \"status\" = 'failed', \"error_message\" = $1, \
         \"updated_at\" = $2::timestamp WHERE \"linkedin_imports\".\"id\" = $3 \
         AND \"linkedin_imports\".\"status\" IN ('pending', 'processing')",
    )
    .bind(why)
    .bind(timestamp(SystemTime::now()))
    .bind(id)
    .execute(pool)
    .await;
    match result {
        Err(failed) => eprintln!("front door: {SWITCH}: failing import {id}: {failed}"),
        // `fail_active!` changed the row: `refund_charge!`.
        Ok(done) if done.rows_affected() == 1 => {
            let key = format!("linkedin_import:{id}");
            if let Err(failed) = charge::refund(pool, user_id, Usage::DocumentAi, &key).await {
                eprintln!("front door: {SWITCH}: refunding import {id}: {failed}");
            }
        }
        Ok(_) => {}
    }
    server_error(ai, visit, why)
}

/// An exception the action does not rescue: PublicExceptions' 500 (public/500.html, or its JSON
/// for a JSON request).
fn server_error(ai: &AiWrites, visit: &Visit, why: &str) -> Response {
    eprintln!("front door: {SWITCH}: {why}");
    match visit.format {
        Format::Json => {
            let body = r#"{"status":500,"error":"Internal Server Error"}"#;
            let mut response = Response::new(Body::from(body));
            *response.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
            let out = response.headers_mut();
            out.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json; charset=UTF-8"),
            );
            out.insert(header::CONTENT_LENGTH, HeaderValue::from(body.len()));
            out.insert(header::STRICT_TRANSPORT_SECURITY, headers::HSTS);
            out.insert("x-request-id", visit.request_id());
            out.insert("x-runtime", headers::runtime(visit.started()));
            response
        }
        Format::Html | Format::Any => html::public_exception(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ai.error_page,
            false,
            Some(visit.request_id()),
            visit.started(),
        ),
    }
}

#[cfg(test)]
mod tests {}
