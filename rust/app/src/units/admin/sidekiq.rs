//! `/sidekiq` (`RUST_ANYTHING_UNIT_ADMIN_SIDEKIQ`): the Sidekiq Web UI's place, as a small admin
//! page of Rust's own, behind the same Basic auth (`SidekiqWebAuth`: the admin credentials).
//!
//! `GET /sidekiq`: the processed and failed counters, every queue's size (the `queues` set, and
//! each queue's `rust_` twin the Rust worker reads), and the retry, dead and scheduled sets (their
//! sizes and the first 50 entries of each). A retry or dead entry has two actions, posted with
//! the page's CSRF token: `POST /sidekiq/<retry|dead>/<score>-<jid>/retry` puts the job back on
//! its queue as `SortedEntry#retry` does (`retry_count` one less, `enqueued_at` now, the queue
//! the Rust worker's routing picks), and `.../delete` removes it. Both redirect to `/sidekiq`.
//! Any other path under `/sidekiq` is Rails' 404 page.
//!
//! Without the right credentials: `Rack::Auth::Basic`'s 401 (`realm="Sidekiq"`, no body).

use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use redis::AsyncCommands;
use serde_json::{Map, Value as Json};

use super::{Admin, Auth, authorize, html};
use crate::headers;
use crate::original::{self, Original};
use crate::rails_session;
use crate::units::html::Visit;
use crate::units::html::views::html_escape;
use crate::units::writes;
use crate::worker::routing;

/// How many entries of each set the page lists.
const LISTED: isize = 50;

pub async fn serve(admin: Arc<Admin>, State(original): State<Original>, req: Request) -> Response {
    let started = Instant::now();
    match authorize(&admin.credentials, req.headers()) {
        Auth::Unsure => return original::fallback("admin", "declined", State(original), req).await,
        Auth::Denied => {
            if let Some(response) = denied(&admin, &req, started) {
                return response;
            }
            return original::fallback("admin", "declined", State(original), req).await;
        }
        Auth::Granted => {}
    }
    let path = req.uri().path().to_string();
    let answer = if req.method() == Method::GET || req.method() == Method::HEAD {
        if path == "/sidekiq" || path == "/sidekiq/" {
            match prepare(&admin, &req) {
                Some((visit, flash, root_url)) => page(&admin, visit, flash, root_url).await,
                None => None,
            }
        } else {
            Visit::read_admin_flashed(&req, admin.site.keys())
                .map(|(visit, _)| admin.not_found(&visit))
        }
    } else if req.method() == Method::POST {
        action(&admin, &path, req).await
    } else {
        None
    };
    match answer {
        Some(response) => response,
        None => {
            let mut response = Response::new(Body::from("Sidekiq page failed\n"));
            *response.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
            response
        }
    }
}

/// `Rack::Auth::Basic#unauthorized`: 401, `text/plain`, no body, with what Rails' middleware adds.
fn denied(admin: &Admin, req: &Request, started: Instant) -> Option<Response> {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::UNAUTHORIZED;
    let request_id = headers::request_id(req.headers())?;
    let out = response.headers_mut();
    out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    out.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
    out.insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
    out.insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static("Basic realm=\"Sidekiq\""),
    );
    admin.rails.middleware_headers(out);
    out.insert("x-request-id", request_id);
    out.insert("x-runtime", headers::runtime(started));
    Some(response)
}

async fn connection() -> Option<redis::aio::MultiplexedConnection> {
    let url = std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://localhost:6379/0".into());
    let client = redis::Client::open(url.as_str())
        .map_err(|e| eprintln!("front door: sidekiq page: {e}"))
        .ok()?;
    client
        .get_multiplexed_async_connection()
        .await
        .map_err(|e| eprintln!("front door: sidekiq page: {e}"))
        .ok()
}

/// One entry of a sorted set, as listed.
struct Entry {
    score: f64,
    job: Map<String, Json>,
}

impl Entry {
    fn jid(&self) -> &str {
        self.job.get("jid").and_then(Json::as_str).unwrap_or("")
    }

    fn class(&self) -> String {
        routing::job_class(&Json::Object(self.job.clone()))
            .unwrap_or("")
            .to_string()
    }
}

async fn entries(
    con: &mut redis::aio::MultiplexedConnection,
    set: &str,
    newest_first: bool,
) -> Option<(i64, Vec<Entry>)> {
    let size: i64 = con.zcard(set).await.ok()?;
    let raw: Vec<(String, f64)> = if newest_first {
        con.zrevrange_withscores(set, 0, LISTED - 1).await.ok()?
    } else {
        con.zrange_withscores(set, 0, LISTED - 1).await.ok()?
    };
    let list = raw
        .into_iter()
        .map(|(payload, score)| Entry {
            score,
            job: match serde_json::from_str(&payload) {
                Ok(Json::Object(job)) => job,
                _ => Map::new(),
            },
        })
        .collect();
    Some((size, list))
}

/// A Unix time (seconds) as `YYYY-MM-DD HH:MM:SS UTC`.
fn time(seconds: f64) -> String {
    let secs = seconds.floor() as i64;
    let (y, m, d) = headers::civil_from_days(secs.div_euclid(86_400));
    let rest = secs.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

fn truncate(text: &str, n: usize) -> String {
    if text.chars().count() <= n {
        text.to_string()
    } else {
        let cut: String = text.chars().take(n).collect();
        format!("{cut}…")
    }
}

/// The visit, the flash it shows and the root URL.
type Prepared = (Visit, Vec<(String, String)>, String);

/// What the page needs from the request, read before any await (its body is not `Sync`).
fn prepare(admin: &Admin, req: &Request) -> Option<Prepared> {
    if !req.uri().query().is_none_or(str::is_empty) {
        return None;
    }
    let (visit, flash) = Visit::read_admin_flashed(req, admin.site.keys())?;
    let root_url = format!("{}/", html::base_url(req.headers())?);
    Some((visit, flash, root_url))
}

async fn page(
    admin: &Admin,
    visit: Visit,
    flash: Vec<(String, String)>,
    root_url: String,
) -> Option<Response> {
    let mut con = connection().await?;
    let processed: Option<i64> = con.get("stat:processed").await.ok()?;
    let failed: Option<i64> = con.get("stat:failed").await.ok()?;
    let mut names: Vec<String> = con.smembers("queues").await.ok()?;
    for name in names.clone() {
        if !name.starts_with(routing::PREFIX) {
            let twin = format!("{}{name}", routing::PREFIX);
            if !names.contains(&twin) {
                names.push(twin);
            }
        }
    }
    names.sort();
    let mut queues = Vec::new();
    for name in names {
        let size: i64 = con.llen(format!("queue:{name}")).await.ok()?;
        queues.push((name, size));
    }
    let (retry_size, retries) = entries(&mut con, "retry", false).await?;
    let (dead_size, dead) = entries(&mut con, "dead", true).await?;
    let (scheduled_size, scheduled) = entries(&mut con, "schedule", false).await?;

    let mut main = String::from(
        "\n\n<header class=\"main-content__header\">\n  <h1 class=\"main-content__page-title\">\n    Sidekiq\n  </h1>\n</header>\n\n<section class=\"main-content__body\">\n",
    );
    main.push_str(&format!(
        "  <dl>\n    <dt class=\"attribute-label\">Processed</dt>\n    <dd class=\"attribute-data\">{}</dd>\n    <dt class=\"attribute-label\">Failed</dt>\n    <dd class=\"attribute-data\">{}</dd>\n  </dl>\n",
        processed.unwrap_or(0),
        failed.unwrap_or(0)
    ));
    main.push_str("  <h2>Queues</h2>\n  <table aria-label=\"Queues\">\n    <thead><tr><th class=\"cell-label\" scope=\"col\">Queue</th><th class=\"cell-label\" scope=\"col\">Size</th></tr></thead>\n    <tbody>\n");
    for (name, size) in &queues {
        main.push_str(&format!(
            "      <tr><td class=\"cell-data\">{}</td><td class=\"cell-data\">{size}</td></tr>\n",
            html_escape(name)
        ));
    }
    main.push_str("    </tbody>\n  </table>\n");
    let sets = [
        ("retry", "Retries", retry_size, &retries, true),
        ("dead", "Dead", dead_size, &dead, true),
        ("schedule", "Scheduled", scheduled_size, &scheduled, false),
    ];
    for (set, title, size, list, actions) in sets {
        main.push_str(&format!(
            "  <h2>{title} ({size})</h2>\n  <table aria-label=\"{title}\">\n    <thead><tr><th class=\"cell-label\" scope=\"col\">When</th><th class=\"cell-label\" scope=\"col\">Queue</th><th class=\"cell-label\" scope=\"col\">Job</th><th class=\"cell-label\" scope=\"col\">Arguments</th><th class=\"cell-label\" scope=\"col\">Error</th>{}</tr></thead>\n    <tbody>\n",
            if actions {
                "<th scope=\"col\"></th><th scope=\"col\"></th>"
            } else {
                ""
            }
        ));
        for entry in list.iter() {
            let queue = entry.job.get("queue").and_then(Json::as_str).unwrap_or("");
            let args = entry
                .job
                .get("args")
                .map(Json::to_string)
                .unwrap_or_default();
            let error = match (
                entry.job.get("error_class").and_then(Json::as_str),
                entry.job.get("error_message").and_then(Json::as_str),
            ) {
                (Some(class), Some(message)) => format!("{class}: {message}"),
                (Some(class), None) => class.to_string(),
                (None, Some(message)) => message.to_string(),
                (None, None) => String::new(),
            };
            main.push_str(&format!(
                "      <tr><td class=\"cell-data\">{}</td><td class=\"cell-data\">{}</td><td class=\"cell-data\">{}<br><small>{}</small></td><td class=\"cell-data\">{}</td><td class=\"cell-data\">{}</td>",
                time(entry.score),
                html_escape(queue),
                html_escape(&entry.class()),
                html_escape(entry.jid()),
                html_escape(&truncate(&args, 120)),
                html_escape(&truncate(&error, 200)),
            ));
            if actions {
                let key = format!("{}-{}", entry.score, entry.jid());
                for (verb, class) in [("retry", "button"), ("delete", "button button--danger")] {
                    let action = format!("/sidekiq/{set}/{key}/{verb}");
                    let token = visit.form_token(&action, "post")?;
                    main.push_str(&format!(
                        "<td class=\"cell-label--action-button\"><form class=\"button_to\" method=\"post\" action=\"{}\"><button class=\"{class}\" type=\"submit\">{}</button><input type=\"hidden\" name=\"authenticity_token\" value=\"{}\" autocomplete=\"off\" /></form></td>",
                        html_escape(&action),
                        if verb == "retry" { "Retry" } else { "Delete" },
                        html_escape(&token)
                    ));
                }
            }
            main.push_str("</tr>\n");
        }
        main.push_str("    </tbody>\n  </table>\n");
    }
    main.push_str("</section>\n");
    let body = admin.layout(&visit, &root_url, "sidekiq", "Sidekiq", &flash, &main)?;
    admin.respond(visit, body)
}

/// `POST /sidekiq/<retry|dead>/<score>-<jid>/<retry|delete>`.
async fn action(admin: &Admin, path: &str, req: Request) -> Option<Response> {
    // The notice set below replaces a flash left in the session, as Rails' `commit_flash` does.
    let (visit, _) = Visit::read_admin_write(&req, admin.site.keys())?;
    let base_url = html::base_url(req.headers())?;
    let (parts, body) = req.into_parts();
    let rest = path.strip_prefix("/sidekiq/")?;
    let mut segments = rest.split('/');
    let (set, key, verb) = (segments.next()?, segments.next()?, segments.next()?);
    if segments.next().is_some()
        || !matches!(set, "retry" | "dead")
        || !matches!(verb, "retry" | "delete")
    {
        return Some(admin.not_found(&visit));
    }
    let (score, jid) = key.split_once('-')?;
    let score: f64 = score.parse().ok()?;
    let body = axum::body::to_bytes(body, 64 * 1024).await.ok()?;
    let params = match writes::content_type(&parts.headers)?.as_deref() {
        Some("application/x-www-form-urlencoded") => {
            writes::parse_nested(std::str::from_utf8(&body).ok()?)?
        }
        None if body.is_empty() => Map::new(),
        _ => return None,
    };
    let origin = match writes::one(&parts.headers, header::ORIGIN)? {
        Some(origin) => Some(origin.to_str().ok()?.to_string()),
        None => None,
    };
    let token = params.get("authenticity_token").and_then(Json::as_str);
    let verified = rails_session::verified_request(
        "POST",
        path,
        origin.as_deref(),
        &base_url,
        &[token],
        visit.real_token(),
    );
    if verified != Ok(true) {
        let mut response = Response::new(Body::from("Invalid authenticity token\n"));
        *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
        return Some(response);
    }
    let mut con = connection().await?;
    let members: Vec<String> = con
        .zrangebyscore(set, score.to_string(), score.to_string())
        .await
        .ok()?;
    let found = members.into_iter().find(|member| {
        serde_json::from_str::<Json>(member)
            .ok()
            .and_then(|job| job.get("jid").and_then(Json::as_str).map(|j| j == jid))
            .unwrap_or(false)
    });
    let mut visit = visit;
    let notice = match found {
        None => "Job not found.",
        Some(member) => {
            let removed: i64 = con.zrem(set, &member).await.ok()?;
            if removed == 1 && verb == "retry" {
                let Ok(Json::Object(mut job)) = serde_json::from_str::<Json>(&member) else {
                    return None;
                };
                if let Some(count) = job.get("retry_count").and_then(Json::as_i64) {
                    job.insert("retry_count".into(), Json::from(count - 1));
                }
                let class = routing::job_class(&Json::Object(job.clone()))
                    .unwrap_or("")
                    .to_string();
                let queue = job
                    .get("queue")
                    .and_then(Json::as_str)
                    .unwrap_or("default")
                    .to_string();
                let env = |name: &str| std::env::var(name).ok();
                let queue = routing::queue_for(&class, &queue, &env);
                job.insert("queue".into(), Json::from(queue.as_str()));
                let millis = u64::try_from(
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis(),
                )
                .unwrap_or(u64::MAX);
                job.insert("enqueued_at".into(), Json::from(millis));
                redis::pipe()
                    .sadd("queues", &queue)
                    .ignore()
                    .lpush(format!("queue:{queue}"), Json::Object(job).to_string())
                    .ignore()
                    .query_async::<()>(&mut con)
                    .await
                    .ok()?;
                "Job queued again."
            } else if removed == 1 {
                "Job deleted."
            } else {
                "Job not found."
            }
        }
    };
    visit.set_flash("notice", notice.to_string());
    visit.redirect_status(
        &admin.site,
        &format!("{base_url}/sidekiq"),
        StatusCode::SEE_OTHER,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prints_times_in_utc() {
        assert_eq!(time(0.0), "1970-01-01 00:00:00 UTC");
        assert_eq!(time(1_797_466_901.5), "2026-12-17 00:21:41 UTC");
    }

    #[test]
    fn truncates_long_text() {
        assert_eq!(truncate("abc", 5), "abc");
        assert_eq!(truncate("abcdef", 3), "abc…");
    }
}
