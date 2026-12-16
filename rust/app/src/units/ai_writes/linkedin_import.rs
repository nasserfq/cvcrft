//! `POST /linkedin-import`: LinkedinImportsController#create (packs/imports), as the upload page
//! posts it (`FormData` with `pdf_file` and the form's token, `X-CSRF-Token`,
//! `Accept: application/json`) or the form itself without JavaScript (HTML), for a user `AiWrites`
//! serves.
//!
//! In Rails' order: `rate_limit_per_user` `linkedin-import` (5 a minute), `refuse_when_ai_busy`,
//! then the action: no `pdf_file` is `Please upload a LinkedIn PDF file` (422 JSON, or the alert
//! and a redirect to the page); `UsageGate.available?(:document_ai)` (billing off: a free use
//! left), else the limit (429 JSON, or the redirect); the file read by `LinkedinPdfParserService`
//! (Rust's `pdf_reader`, the gem's text to the byte); the `linkedin_imports` row saved
//! (`pending`, the text encrypted, the file's name); `UsageGate.allow!` under the import's
//! `charge_key` (no ledger entry for it, then `consume!(:document_ai)`: the user's row locked, the
//! counter up by one), or with no free use left the row destroyed and the limit answered;
//! `LinkedinImportJob` pushed with the import's id; the JSON, or a redirect to its status page.
//!
//! The paid path stays with Rails: a user Billing is on for (credits, `credits_upsell`, the
//! ledger) goes there before anything is written (`AiWrites::user`), as does a user with an
//! `overage:document_ai:<id>:linkedin_import:` ledger entry (a past credit charge). So past the
//! free allowance a LinkedIn import is still charged, by Rails (docs/state-machines.md).
//!
//! Rails also keeps: a PDF `pdf_reader` leaves to it (any construct it does not read as the gem
//! does, a file the gem refuses, whose message Rails prints), a PDF with no text (Ruby encrypts
//! the empty text with its encoding's header), a file over 10 MB, a blank file name (the model's
//! validation), a `pdf_file` that is not the body's file, and whatever `AiWrites` and
//! `units::writes` leave to it.
//!
//! A write that fails after the row is saved is answered as the action's `rescue` does
//! (`LinkedinImport.fail_active!` with Rust's error text, nothing to refund: the use was free),
//! then the exception's 500 (public/500.html, or PublicExceptions' JSON).

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value as Json, json};

use super::uploads::{MAX_PDF, Uploads, pdf_file};
use super::{AiWrites, Refusal, Throttle, Trace, Usage, consume, remaining, traced};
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
        return original::proxy(State(original), req).await;
    }
    let headers = req.headers().clone();
    let (write, sent) = match writes::read_upload(req, up.ai.site.keys(), Csrf::Always, false).await
    {
        Ok(read) => read,
        Err(why) => return (StatusCode::PAYLOAD_TOO_LARGE, why).into_response(),
    };
    if let Some(write) = write
        && !traced(&headers)
        && let Some(trace) = up.ai.trace(&headers)
        && let Some(response) = create(&up, write, &headers, &trace).await
    {
        return response;
    }
    original::proxy(State(original), sent.into_request()).await
}

/// What the request sent as `params[:pdf_file]`: the file and its text, or nothing.
struct Pdf {
    filename: String,
    text: String,
}

/// `Some(None)` for no `pdf_file`; `None` (Rails) for one Rust does not read as Rails does.
fn read_pdf(write: &Write) -> Option<Option<Pdf>> {
    let Some(file) = pdf_file(write) else {
        return (!write.params.contains_key("pdf_file")).then_some(None);
    };
    if file.data.len() > MAX_PDF || app_page::blank(&file.filename) || file.filename.contains('\0')
    {
        return None;
    }
    let text = pdf_reader::analysis_text(&file.data).ok()?;
    if text.is_empty() {
        return None;
    }
    Some(Some(Pdf {
        filename: file.filename.clone(),
        text,
    }))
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
    let charged_before: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM \"credit_ledger_entries\" WHERE \"user_id\" = $1 \
         AND starts_with(\"idempotency_key\", $2) LIMIT 1",
    )
    .bind(user.id)
    .bind(format!("overage:document_ai:{}:linkedin_import:", user.id))
    .fetch_optional(pool)
    .await
    .map_err(|why| eprintln!("front door: {SWITCH}: reading the ledger: {why}"))
    .ok()?;
    if charged_before.is_some() {
        return None;
    }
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
    let Some(pdf) = pdf else {
        return reject(ai, visit, &page, NO_FILE, StatusCode::UNPROCESSABLE_ENTITY);
    };
    match remaining(pool, user.id, Usage::DocumentAi).await {
        Ok(left) if left > 0 => {}
        Ok(_) => return limit_reached(ai, visit, &page),
        // Raised before the row: nothing to fail.
        Err(why) => return Some(server_error(ai, &visit, &why)),
    }
    let stored = up.encryption.encrypt(&pdf.text);
    let id = match insert(ai, user.id, &pdf.filename, &stored).await {
        Ok(id) => id,
        Err(why) => return Some(server_error(ai, &visit, &why)),
    };
    let charge_key = format!("linkedin_import:{id}");
    let args = match allow(pool, user.id, &charge_key).await {
        Ok(Charge::Free) => vec![json!(id)],
        // Unreachable: no `linkedin_import` charge for the user, checked before the row existed.
        Ok(Charge::Credit) => vec![json!(id), json!(charge_key)],
        Ok(Charge::Blocked) => {
            if let Err(why) = destroy(pool, id).await {
                return Some(failed(ai, &visit, id, &why).await);
            }
            return limit_reached(ai, visit, &page);
        }
        Err(why) => return Some(failed(ai, &visit, id, &why).await),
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
        return Some(failed(ai, &visit, id, &why).await);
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

/// `reject_limit`: `credits_upsell` is empty while billing is off.
fn limit_reached(ai: &AiWrites, visit: Visit, page: &str) -> Option<Response> {
    let mut extra = Map::new();
    extra.insert("limit_reached".into(), json!(true));
    reject_with(
        ai,
        visit,
        page,
        LIMIT_REACHED,
        StatusCode::TOO_MANY_REQUESTS,
        extra,
    )
}

/// What `UsageGate.allow!` returned, for a user with billing off.
enum Charge {
    Free,
    Credit,
    Blocked,
}

/// `Billing::UsageGate.allow!(user, :document_ai, key:)` with billing off: the ledger entry for
/// the key (`:credit`; none can exist: the import is new and the user has no `linkedin_import`
/// charge, checked before), then a free use or `:blocked`.
async fn allow(pool: &sqlx::PgPool, user_id: i64, key: &str) -> Result<Charge, String> {
    let ledger_key = format!("overage:document_ai:{user_id}:{key}");
    let charged: Option<i32> = sqlx::query_scalar(
        "SELECT 1 AS one FROM \"credit_ledger_entries\" \
         WHERE \"credit_ledger_entries\".\"idempotency_key\" = $1 LIMIT 1",
    )
    .bind(&ledger_key)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    if charged.is_some() {
        return Ok(Charge::Credit);
    }
    Ok(if consume(pool, user_id, Usage::DocumentAi).await? {
        Charge::Free
    } else {
        Charge::Blocked
    })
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
/// (its `refund_charge!` finds no ledger entry: the use was free), then the exception re-raised.
async fn failed(ai: &AiWrites, visit: &Visit, id: i64, why: &str) -> Response {
    let result = sqlx::query(
        "UPDATE \"linkedin_imports\" SET \"status\" = 'failed', \"error_message\" = $1, \
         \"updated_at\" = $2::timestamp WHERE \"linkedin_imports\".\"id\" = $3 \
         AND \"linkedin_imports\".\"status\" IN ('pending', 'processing')",
    )
    .bind(why)
    .bind(timestamp(SystemTime::now()))
    .bind(id)
    .execute(ai.db.primary())
    .await;
    if let Err(failed) = result {
        eprintln!("front door: {SWITCH}: failing import {id}: {failed}");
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
mod tests {
    #[test]
    fn copies_what_rails_declares() {
        let root = std::path::Path::new(crate::original::ROOT);
        let controller = std::fs::read_to_string(
            root.join("packs/imports/app/controllers/linkedin_imports_controller.rb"),
        )
        .unwrap();
        for line in [
            "rate_limit_per_user to: 5, within: 1.minute, only: :create, name: \"linkedin-import\"",
            "refuse_when_ai_busy only: :create",
            "render json: { success: false, error: \"Please upload a LinkedIn PDF file\" }, status: :unprocessable_entity",
            "if params[:pdf_file].size > 10.megabytes",
            "return reject_limit unless Billing::UsageGate.available?(current_user, :document_ai)",
            "parser = LinkedinPdfParserService.new(pdf_file.path)",
            "charge = Billing::UsageGate.allow!(current_user, :document_ai, key: @linkedin_import.charge_key)",
            "LinkedinImportJob.perform_async(@linkedin_import.id, *(@linkedin_import.charge_key if charge == :credit))",
            "format.html { redirect_to linkedin_import_status_path(@linkedin_import) }",
            "format.json { render json: { success: true, id: @linkedin_import.id, status_url: linkedin_import_status_path(@linkedin_import, format: :json) } }",
            "LinkedinImport.fail_active!(@linkedin_import.id, e.message) if @linkedin_import&.persisted?",
            "reject_upload(\"لقد وصلت إلى الحد الأقصى لتحليل واستيراد الملفات.\", :too_many_requests,",
        ] {
            assert!(controller.contains(line), "{line}");
        }
        let job =
            std::fs::read_to_string(root.join("packs/imports/app/jobs/linkedin_import_job.rb"))
                .unwrap();
        assert!(job.contains("sidekiq_options retry: 3, backtrace: true"));
        let model =
            std::fs::read_to_string(root.join("packs/imports/app/models/linkedin_import.rb"))
                .unwrap();
        for line in [
            "validates :original_filename, presence: true",
            "\"linkedin_import:#{id}\"",
            "where(id: id, status: ACTIVE_STATUSES)",
        ] {
            assert!(model.contains(line), "{line}");
        }
    }
}
