//! `Admin::EmailLoadTestController` (`/admin/email_load_test`): an `ApplicationController` (so
//! `allow_browser` and `switch_locale` run first) behind the admin panel's Basic auth, with its own
//! layout (`admin_email_load_test`).
//!
//! Rust answers the index page, `monitor` and `results` as JSON, and the three forms:
//! `start_test` (enqueues `EmailLoadTestJob` or `SimultaneousEmailLoadTestJob` as
//! `perform_later` does), `stop_test` (`Sidekiq::Queue.new("mailers").clear`) and `cleanup`
//! (`User.where("email LIKE ?", "%test%").destroy_all`). Rails keeps the rest: a signed-in
//! visitor's session, the HTML of `monitor` (a 500: its view calls a route helper that does not
//! exist) and of `results` (no view: 406), a query Rails reads (`locale`), a 401 that would write a
//! cookie, and any Redis or database error (Rails' rescue).

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::response::Response;
use redis::AsyncCommands;
use serde_json::{Map, Value as Json, json};

use super::Admin;
use crate::effects::sentry::Sentry;
use crate::effects::sidekiq::{Job, Redis};
use crate::original::{self, Original};
use crate::rails_session;
use crate::units::html::{self, Flash, Visit, assets, views};
use crate::units::writes;

/// The page as Rails renders it, with `%%NAME%%` where it varies.
const TEMPLATE: &str = include_str!("email_load_test.html");
const INDEX: &str = "/admin/email_load_test";
/// `total_users` above this gets the alert, not a job.
const MAX_USERS: i64 = 50_000;

pub struct Page {
    /// `stylesheet_link_tag "application"` and `javascript_importmap_tags`, as the layout prints them.
    assets: String,
    /// The stylesheet's preload `Link` header.
    link: String,
    redis: Redis,
    sentry: Sentry,
}

impl Page {
    pub fn load(
        root: &Path,
        manifest: &HashMap<String, String>,
        var: &impl Fn(&str) -> Option<String>,
    ) -> Result<Self, String> {
        let css = manifest
            .get("application.css")
            .map(|digested| format!("/assets/{digested}"))
            .ok_or("public/assets/.manifest.json has no application.css")?;
        let importmap = assets::importmap_tags(root, manifest)?;
        Ok(Self {
            assets: format!(
                "<link rel=\"stylesheet\" href=\"{css}\" data-turbo-track=\"reload\" />\n    {importmap}"
            ),
            link: format!("<{css}>; rel=preload; as=style; nopush"),
            redis: Redis::from_env(var)?,
            sentry: Sentry::from_env(var)?,
        })
    }
}

/// What a read needs from the request, taken before any await (its body is not `Sync`).
enum Ready {
    Done(Response),
    Index(Visit, Flash),
    Monitor(Visit),
}

pub async fn serve(
    admin: Arc<Admin>,
    action: &'static str,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let read = req.method() == Method::GET || req.method() == Method::HEAD;
    let started = Instant::now();
    let ready = match (action, read, req.method() == Method::POST) {
        ("", true, _) => Visit::read_flashed(&req, admin.site.keys(), &[]).and_then(
            |(visit, flash)| match auth(&admin, &req, started)? {
                Err(denied) => Some(Ready::Done(denied)),
                Ok(()) => Some(Ready::Index(visit, flash)),
            },
        ),
        ("monitor" | "monitor.json", true, _) => {
            Visit::read_anonymous_json(&req, admin.site.keys(), action.ends_with(".json"), &[])
                .and_then(|visit| match auth(&admin, &req, started)? {
                    Err(denied) => Some(Ready::Done(denied)),
                    Ok(()) => Some(Ready::Monitor(visit)),
                })
        }
        ("results" | "results.json", true, _) => Visit::read_anonymous_json(
            &req,
            admin.site.keys(),
            action.ends_with(".json"),
            &["job_id"],
        )
        .and_then(|visit| match auth(&admin, &req, started)? {
            Err(denied) => Some(denied),
            Ok(()) => results(&admin, visit),
        })
        .map(Ready::Done),
        ("start_test" | "stop_test" | "cleanup", _, true) => {
            return write(admin, action, State(original), req).await;
        }
        _ => None,
    };
    let answer = match ready {
        Some(Ready::Done(response)) => Some(response),
        Some(Ready::Index(visit, flash)) => index(&admin, visit, flash).await,
        Some(Ready::Monitor(visit)) => monitor(&admin, visit).await,
        None => None,
    };
    match answer {
        Some(response) => response,
        None => original::fallback("admin", "declined", State(original), req).await,
    }
}

/// The Basic auth check, after `allow_browser` and `switch_locale` (the parent's callbacks):
/// `Some(Ok)` granted, `Some(Err(401))` as Rails sends it, `None` for Rails. `switch_locale` has
/// loaded the session when one came in, so its 401 writes it back: Rails sends those.
fn auth(admin: &Admin, req: &Request, started: Instant) -> Option<Result<(), Response>> {
    match admin.check_auth(req, started)? {
        Ok(()) => Some(Ok(())),
        Err(denied)
            if !req.headers().contains_key(header::COOKIE)
                && req.uri().query().is_none_or(str::is_empty) =>
        {
            Some(Err(denied))
        }
        Err(_) => None,
    }
}

/// `Sidekiq::Stats` and `Sidekiq::Queue.all` as the controller reads them (`get_queue_stats`).
struct QueueStats {
    processed: i64,
    failed: i64,
    enqueued: i64,
    retry: i64,
    dead: i64,
    queues: Vec<(String, i64)>,
}

async fn connection() -> Option<redis::aio::MultiplexedConnection> {
    let url = std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://localhost:6379/0".into());
    let client = redis::Client::open(url).ok()?;
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        client.get_multiplexed_async_connection(),
    )
    .await
    .ok()?
    .ok()
}

/// `None` on any Redis error (the controller's rescue answers zeros: Rails sends that).
async fn queue_stats() -> Option<QueueStats> {
    let mut con = connection().await?;
    let processed: Option<String> = con.get("stat:processed").await.ok()?;
    let failed: Option<String> = con.get("stat:failed").await.ok()?;
    let mut names: Vec<String> = con.smembers("queues").await.ok()?;
    names.sort();
    let mut queues = Vec::new();
    for name in names {
        let size: i64 = con.llen(format!("queue:{name}")).await.ok()?;
        queues.push((name, size));
    }
    let retry: i64 = con.zcard("retry").await.ok()?;
    let dead: i64 = con.zcard("dead").await.ok()?;
    Some(QueueStats {
        processed: ruby_to_i(processed.as_deref().unwrap_or("0"))?,
        failed: ruby_to_i(failed.as_deref().unwrap_or("0"))?,
        enqueued: queues.iter().map(|(_, size)| size).sum(),
        retry,
        dead,
        queues,
    })
}

/// `String#to_i` for what Rust reads the same way: an optional `-`, then digits (none: 0).
fn ruby_to_i(text: &str) -> Option<i64> {
    let digits = text.strip_prefix('-').unwrap_or(text);
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if digits.is_empty() {
        return Some(0);
    }
    text.parse().ok()
}

/// A queue name Rust prints as Rails does, in HTML and JSON alike.
fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
}

async fn index(admin: &Admin, mut visit: Visit, flash: Flash) -> Option<Response> {
    let page = admin.email_load_test.as_ref()?;
    visit.print_tokens()?;
    let csrf = visit.masked_token()?;
    let tokens = [
        visit.form_token(&format!("{INDEX}/start_test"), "post")?,
        visit.form_token(&format!("{INDEX}/stop_test"), "post")?,
        visit.form_token(&format!("{INDEX}/cleanup"), "post")?,
    ];
    let (total_users, test_users) = user_counts(admin).await?;
    let stats = queue_stats().await?;
    if !stats.queues.iter().all(|(name, _)| plain_name(name)) {
        return None;
    }
    let body = render(
        page,
        &csrf,
        &flash,
        total_users,
        test_users,
        &tokens,
        &stats,
    );
    visit.respond_with_links(&admin.site, body, page.link.clone())
}

async fn user_counts(admin: &Admin) -> Option<(i64, i64)> {
    let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM \"users\"")
        .fetch_one(&admin.writer)
        .await
        .ok()?;
    let test: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM \"users\" WHERE (email LIKE $1)")
        .bind("%test%")
        .fetch_one(&admin.writer)
        .await
        .ok()?;
    Some((total, test))
}

fn render(
    page: &Page,
    csrf: &str,
    flash: &Flash,
    total_users: i64,
    test_users: i64,
    tokens: &[String; 3],
    stats: &QueueStats,
) -> String {
    let block = |kind: &str, text: &Option<String>| match text {
        Some(text) => format!(
            "        <div class=\"flash-messages\">\n          <div class=\"flash-message flash-{kind}\">{}</div>\n        </div>\n",
            views::html_escape(text)
        ),
        None => String::new(),
    };
    let flash = format!(
        "{}      \n{}\n",
        block("notice", &flash.notice),
        block("alert", &flash.alert)
    );
    let queues: String = stats
        .queues
        .iter()
        .map(|(name, size)| {
            format!(
                "          <div class=\"queue-item\">\n            <span class=\"queue-name\">{name}</span>\n            <span class=\"queue-size\">{size} jobs</span>\n          </div>\n"
            )
        })
        .collect();
    TEMPLATE
        .replacen("%%CSRF%%", csrf, 1)
        .replacen("%%ASSETS%%", &page.assets, 1)
        .replacen("%%FLASH%%", &flash, 1)
        .replacen("%%TOTAL_USERS%%", &total_users.to_string(), 1)
        .replacen("%%TEST_USERS%%", &test_users.to_string(), 1)
        .replacen("%%START%%", &tokens[0], 1)
        .replacen("%%STOP%%", &tokens[1], 1)
        .replacen("%%CLEANUP%%", &tokens[2], 1)
        .replacen("%%PROCESSED%%", &stats.processed.to_string(), 1)
        .replacen("%%FAILED%%", &stats.failed.to_string(), 1)
        .replacen("%%ENQUEUED%%", &stats.enqueued.to_string(), 1)
        .replacen("%%RETRY%%", &stats.retry.to_string(), 1)
        .replacen("%%QUEUES%%", &queues, 1)
}

/// `format.json { render json: @queue_stats }`.
async fn monitor(admin: &Admin, visit: Visit) -> Option<Response> {
    let stats = queue_stats().await?;
    if !stats.queues.iter().all(|(name, _)| plain_name(name)) {
        return None;
    }
    let queues: Vec<Json> = stats
        .queues
        .iter()
        .map(|(name, size)| json!({"name": name, "size": size}))
        .collect();
    // The hash's keys in its order (the map keeps insertion order).
    let mut body = Map::new();
    body.insert("processed".into(), json!(stats.processed));
    body.insert("failed".into(), json!(stats.failed));
    body.insert("enqueued".into(), json!(stats.enqueued));
    body.insert("retry".into(), json!(stats.retry));
    body.insert("dead".into(), json!(stats.dead));
    body.insert("queues".into(), Json::Array(queues));
    visit.respond_json(&admin.site, Json::Object(body).to_string())
}

/// `format.json { render json: @results }`: `Rails.cache.read("batch_email_results_#{job_id}")`,
/// a key nothing writes (the jobs write `load_test_results_*`), so always `null`.
fn results(admin: &Admin, visit: Visit) -> Option<Response> {
    visit.respond_json(&admin.site, "null".into())
}

/// The three forms: the token first (`protect_from_forgery`), then `allow_browser` and
/// `switch_locale` (the visit), then the credentials; a 401 here writes the session back, so Rails
/// sends it.
async fn write(
    admin: Arc<Admin>,
    action: &'static str,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let visit = Visit::read_flashed_form(&req, admin.site.keys());
    let base_url = html::base_url(req.headers());
    let started = Instant::now();
    let granted = matches!(admin.check_auth(&req, started), Some(Ok(())));
    let trace = admin
        .email_load_test
        .as_ref()
        .and_then(|page| page.sentry.request(req.headers()))
        .map(|trace| trace.trace_propagation_headers());
    let (parts, body) = req.into_parts();
    let Ok(body) = axum::body::to_bytes(body, writes::MAX_BODY).await else {
        let mut response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::PAYLOAD_TOO_LARGE;
        return response;
    };
    let form = match (visit, base_url, granted) {
        (Some(visit), Some(base_url), true) => checked(&parts, &body, visit, base_url),
        _ => None,
    };
    let answer = match form {
        Some((visit, params, base_url)) => match action {
            "start_test" => start_test(&admin, visit, &params, &base_url, trace).await,
            "stop_test" => stop_test(&admin, visit, &base_url).await,
            _ => cleanup(&admin, visit, &base_url).await,
        },
        None => None,
    };
    match answer {
        Some(response) => response,
        None => {
            let req = Request::from_parts(parts, Body::from(body));
            original::fallback("admin", "declined", State(original), req).await
        }
    }
}

/// The form's params, after the CSRF check Rails makes (`verified_request?`).
fn checked(
    parts: &axum::http::request::Parts,
    body: &[u8],
    visit: Visit,
    base_url: String,
) -> Option<(Visit, Map<String, Json>, String)> {
    let headers = &parts.headers;
    if headers.contains_key("x-http-method-override") || parts.uri.query().is_some() {
        return None;
    }
    let params = match writes::content_type(headers)?.as_deref() {
        None if body.is_empty() => Map::new(),
        Some("application/x-www-form-urlencoded") => {
            writes::parse_nested(std::str::from_utf8(body).ok()?)?
        }
        _ => return None,
    };
    if ["locale", "format", "_method"]
        .iter()
        .any(|key| params.contains_key(*key))
    {
        return None;
    }
    let origin = match writes::one(headers, header::ORIGIN)? {
        Some(origin) => Some(origin.to_str().ok()?.to_string()),
        None => None,
    };
    let csrf_header = match writes::one(headers, header::HeaderName::from_static("x-csrf-token"))? {
        Some(token) => Some(token.to_str().ok()?.to_string()),
        None => None,
    };
    let param_token = params.get("authenticity_token").and_then(Json::as_str);
    let verified = rails_session::verified_request(
        "POST",
        parts.uri.path(),
        origin.as_deref(),
        &base_url,
        &[param_token, csrf_header.as_deref()],
        visit.real_token(),
    );
    (verified == Ok(true)).then_some((visit, params, base_url))
}

/// `flash[kind] = text; redirect_to admin_email_load_test_index_path`.
fn back(
    admin: &Admin,
    mut visit: Visit,
    base_url: &str,
    kind: &'static str,
    text: String,
) -> Option<Response> {
    visit.set_flash(kind, text);
    visit.redirect(&admin.site, &format!("{base_url}{INDEX}"))
}

/// `params[name]&.to_i || default`, for a text param or none.
fn int_param(params: &Map<String, Json>, name: &str, default: i64) -> Option<i64> {
    match params.get(name) {
        None => Some(default),
        Some(Json::String(text)) => ruby_to_i(text),
        Some(_) => None,
    }
}

async fn start_test(
    admin: &Admin,
    visit: Visit,
    params: &Map<String, Json>,
    base_url: &str,
    trace: Option<Map<String, Json>>,
) -> Option<Response> {
    let page = admin.email_load_test.as_ref()?;
    let total_users = int_param(params, "total_users", 10_000)?;
    let batch_size = int_param(params, "batch_size", 100)?;
    let email_type = match params.get("email_type") {
        None => "otp".to_string(),
        Some(Json::String(text)) => text.clone(),
        Some(_) => return None,
    };
    let simultaneous = match params.get("simultaneous") {
        None => false,
        Some(Json::String(text)) => text == "true",
        Some(_) => return None,
    };
    if total_users > MAX_USERS {
        return back(
            admin,
            visit,
            base_url,
            "alert",
            "Maximum 50,000 users allowed for load testing".into(),
        );
    }
    let (class, arguments) = if simultaneous {
        (
            "SimultaneousEmailLoadTestJob",
            vec![json!(total_users), json!(email_type)],
        )
    } else {
        (
            "EmailLoadTestJob",
            vec![json!(total_users), json!(batch_size), json!(email_type)],
        )
    };
    let job = Job {
        class,
        queue: "default",
        arguments,
        locale: visit.locale,
    };
    let job_id = uuid::Uuid::new_v4().hyphenated().to_string();
    let payload = job.payload_with_job_id(&job_id, trace?, SystemTime::now());
    if let Err(why) = page.redis.push("default", &payload).await {
        // `perform_later` would raise: Rails answers the retry.
        eprintln!("front door: admin email load test: enqueuing: {why}");
        return None;
    }
    let notice = if simultaneous {
        format!(
            "SIMULTANEOUS load test started! Job ID: {job_id}. All {total_users} emails will be sent at once. Monitor progress below."
        )
    } else {
        format!("Batch load test started! Job ID: {job_id}. Monitor progress below.")
    };
    back(admin, visit, base_url, "notice", notice)
}

/// `Sidekiq::Queue.new("mailers").clear`: `UNLINK queue:mailers` and `SREM queues mailers`, in
/// one `MULTI`.
async fn stop_test(admin: &Admin, visit: Visit, base_url: &str) -> Option<Response> {
    let mut con = connection().await?;
    redis::pipe()
        .atomic()
        .unlink("queue:mailers")
        .ignore()
        .srem("queues", "mailers")
        .ignore()
        .query_async::<()>(&mut con)
        .await
        .ok()?;
    back(
        admin,
        visit,
        base_url,
        "notice",
        "Load test stopped. All pending email jobs have been cleared.".into(),
    )
}

/// `test_users.count`, then `destroy_all`: each user with its dependents (as the users
/// dashboard's destroy), in one transaction.
async fn cleanup(admin: &Admin, visit: Visit, base_url: &str) -> Option<Response> {
    let users = super::crud::by_route("users")?;
    let mut tx = admin.writer.begin().await.ok()?;
    let ids: Vec<i64> =
        sqlx::query_scalar("SELECT \"users\".\"id\" FROM \"users\" WHERE (email LIKE $1)")
            .bind("%test%")
            .fetch_all(&mut *tx)
            .await
            .ok()?;
    if ids.is_empty() {
        let _ = tx.rollback().await;
        return back(
            admin,
            visit,
            base_url,
            "alert",
            "No test users found to clean up".into(),
        );
    }
    let delete = "DELETE FROM \"users\" WHERE \"users\".\"id\" = $1".to_string();
    for id in &ids {
        for sql in super::crud::dependents(users)
            .into_iter()
            .chain(std::iter::once(delete.clone()))
        {
            if let Err(e) = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(id)
                .execute(&mut *tx)
                .await
            {
                eprintln!("front door: admin email load test: cleaning up user {id}: {e}");
                let _ = tx.rollback().await;
                return None;
            }
        }
    }
    tx.commit().await.ok()?;
    back(
        admin,
        visit,
        base_url,
        "notice",
        format!("Cleaned up {} test users", ids.len()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_integers_as_ruby_does() {
        assert_eq!(ruby_to_i("10"), Some(10));
        assert_eq!(ruby_to_i("-3"), Some(-3));
        assert_eq!(ruby_to_i(""), Some(0));
        assert_eq!(ruby_to_i("1_000"), None);
        assert_eq!(ruby_to_i(" 5"), None);
        assert_eq!(ruby_to_i("99999999999999999999"), None);
    }

    #[test]
    fn the_template_has_each_mark_once() {
        for mark in [
            "CSRF",
            "ASSETS",
            "FLASH",
            "TOTAL_USERS",
            "TEST_USERS",
            "START",
            "STOP",
            "CLEANUP",
            "PROCESSED",
            "FAILED",
            "ENQUEUED",
            "RETRY",
            "QUEUES",
        ] {
            assert_eq!(
                TEMPLATE.matches(&format!("%%{mark}%%")).count(),
                1,
                "{mark}"
            );
        }
    }
}
