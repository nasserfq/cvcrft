//! `POST /cv-import`: CvImportsController#create (packs/imports), as the CV builder's import
//! dialog posts it (`FormData` with `pdf_file`, `X-CSRF-Token`, a bare `fetch`'s `*/*`), for a user
//! `AiWrites` serves.
//!
//! In Rails' order: `rate_limit_per_user` `cv-import` (5 a minute), `refuse_when_ai_busy`, then
//! the action: the file (`application/pdf`, at most 10 MB) read by `CvPdfImportService` (Rust's
//! `pdf_reader`, the gem's text to the byte); an Arabic CV is refused (422); the `cv_imports` row
//! saved (`pending`, the text encrypted, the language, the file's name); `UsageGate.allow!` under
//! the import's `charge_key` (no ledger entry for it, then `consume!(:document_ai)`: the user's row
//! locked, the counter up by one), or with no free use left (billing off) the row destroyed and the
//! limit answered (429); `CvImportJob` pushed with the import's id; the JSON.
//!
//! The browser's Sentry SDK adds `sentry-trace` and `baggage` to every upload: the job's
//! `trace_propagation_headers` continue that trace as sentry-ruby does (`Sentry::continue_trace`:
//! the incoming trace id, a new span, the parent's sampling flag, the incoming `sentry-` baggage).
//!
//! Rails keeps: a PDF `pdf_reader` leaves to it (any construct it does not read as the gem does,
//! a file the service calls corrupted), a file of another type, over 10 MB or not sent as
//! `multipart::parse` reads it, a user with an `overage:document_ai:<id>:cv_import:` ledger entry
//! (a past credit charge: the key of a new import can then only be new, so `allow!` never finds
//! one and never refunds), an incoming trace Rust does not read as sentry-ruby
//! (`Sentry::continue_trace`), and whatever else `AiWrites` and `units::writes` leave to it.
//!
//! A write that fails after the row is saved is answered as the action's `rescue` does
//! (`CvImport.fail_active!` with Rust's error text, 500 JSON).

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value as Json, json};

use super::uploads::{MAX_PDF, Uploads, pdf_file};
use super::{AiWrites, Refusal, Throttle, Trace, Usage, consume};
use crate::effects::pg::timestamp;
use crate::effects::sidekiq::NativeJob;
use crate::original::{self, Original};
use crate::pdf_reader;
use crate::units::html::Visit;
use crate::units::writes::{self, Csrf, Write};

/// Kill switch: `RUST_ANYTHING_UNIT_CV_IMPORT=original` leaves CV uploads to the builder to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_CV_IMPORT";

pub const PATH: &str = "/cv-import";

/// The texts the action prints, checked at start.
pub(super) const TEXTS: [&str; 4] = [
    "ux_i18n2.cv_imports.analyzing",
    "ux_i18n2.cv_imports.arabic_content",
    "ux_i18n2.cv_imports.limit_reached",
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
        return original::proxy(State(original), req).await;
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
    original::proxy(State(original), sent.into_request()).await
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
    let file = pdf_file(&write)?;
    if file.content_type.as_deref() != Some("application/pdf") || file.data.len() > MAX_PDF {
        return None;
    }
    let parsed = pdf_reader::import_text(&file.data).ok()??;
    let filename = file.filename.clone();
    let user = ai.user(&mut write, SWITCH).await?;
    let refusal = Refusal::read(&write.visit, headers, &write.base_url)?;
    let pool = ai.db.primary();
    let charged_before: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM \"credit_ledger_entries\" WHERE \"user_id\" = $1 \
         AND starts_with(\"idempotency_key\", $2) LIMIT 1",
    )
    .bind(user.id)
    .bind(format!("overage:document_ai:{}:cv_import:", user.id))
    .fetch_optional(pool)
    .await
    .map_err(|why| eprintln!("front door: {SWITCH}: reading the ledger: {why}"))
    .ok()?;
    if charged_before.is_some() {
        return None;
    }
    let busy = ai.busy("default", SystemTime::now(), SWITCH).await?;
    let visit = match ai
        .gate(write.visit, &refusal, &THROTTLE, user.id, &busy, SWITCH)
        .await?
    {
        Ok(visit) => visit,
        Err(refused) => return Some(refused),
    };
    // From here Rust answers whatever happens: the counter is written.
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
    let args = match allow(pool, user.id, &charge_key).await {
        Ok(Charge::Free) => vec![json!(id)],
        // Unreachable: no `cv_import` charge for the user, checked before the row existed.
        Ok(Charge::Credit) => vec![json!(id), json!(charge_key)],
        Ok(Charge::Blocked) => {
            if let Err(why) = destroy(pool, id).await {
                return failed(ai, visit, id, &why).await;
            }
            let error = ai
                .site
                .views
                .text(visit.locale, "ux_i18n2.cv_imports.limit_reached")
                .ok()?;
            // `credits_upsell` is empty while billing is off.
            return ai.json(
                visit,
                &json!({ "success": false, "error": error, "limit_reached": true }),
                StatusCode::TOO_MANY_REQUESTS,
            );
        }
        Err(why) => return failed(ai, visit, id, &why).await,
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
        return failed(ai, visit, id, &why).await;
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

/// What `UsageGate.allow!` returned, for a user with billing off.
enum Charge {
    Free,
    Credit,
    Blocked,
}

/// `Billing::UsageGate.allow!(user, :document_ai, key:)` with billing off: the ledger entry for
/// the key (`:credit`; none can exist: the import is new and the user has no `cv_import` charge,
/// checked before), then a free use or `:blocked`.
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

/// The action's last `rescue` once the row is saved: `CvImport.fail_active!(id, message)` (no
/// charge to refund: the use was free or not taken), then the 500 JSON.
async fn failed(ai: &AiWrites, visit: Visit, id: i64, why: &str) -> Option<Response> {
    let result = sqlx::query(
        "UPDATE \"cv_imports\" SET \"status\" = 'failed', \"error_message\" = $1, \
         \"updated_at\" = $2::timestamp WHERE \"cv_imports\".\"id\" = $3 \
         AND \"cv_imports\".\"status\" IN ('pending', 'processing')",
    )
    .bind(why)
    .bind(timestamp(SystemTime::now()))
    .bind(id)
    .execute(ai.db.primary())
    .await;
    if let Err(failed) = result {
        eprintln!("front door: {SWITCH}: failing import {id}: {failed}");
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
