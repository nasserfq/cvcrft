//! What the front door answers when no unit does (`proxy`), and its fallback log. Rails is gone:
//! nothing is handed to another server, and such a request gets 503 (`front door: fallback ...
//! status=503` with `SEERA_LOG_FALLBACKS=on`), or the 404 page when no unit routes it at all
//! (`units::not_found`). Every 503 also goes to Sentry (`report_decline`: unit, why and route,
//! no params), so a decline left in production shows up; `report_error` does the same for a 500
//! a unit answers (`units::not_found::server_error`).

use std::io::Write;
use std::net::IpAddr;

use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value};

use crate::effects::sentry::Sentry;
use crate::effects::sentry_report::Reporter;

/// The repository the front door reads its files from (`config/`, `public/`, `db/`, ...).
pub const ROOT: &str = match option_env!("RUST_ANYTHING_REPO") {
    Some(root) => root,
    None => concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
};
/// rust-anything's replay sets it to a file that counts the cases no unit answers (one
/// `METHOD /path?query` line each, appended, never rotated): for it only, never production.
const FALLBACK_LOG: &str = "RUST_ANYTHING_FALLBACK_LOG";
/// `on` prints one line to stdout for every request no unit answers (see `log_fallback`): what
/// production uses to see what is left.
pub const LOG_FALLBACKS: &str = "SEERA_LOG_FALLBACKS";

fn log() -> Option<std::fs::File> {
    let path = std::env::var_os(FALLBACK_LOG)?;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()
}

/// Tells `rust-anything app replay` this build counts its fallbacks, even when it makes none.
pub fn report_fallbacks() {
    let _ = log();
    if logging_fallbacks() {
        eprintln!("front door: {LOG_FALLBACKS} on: one line per request no unit answers");
    }
}

fn logging_fallbacks() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var(LOG_FALLBACKS).is_ok_and(|v| v == "on"))
}

/// Why no unit answered a request: the unit that declined it and its reason, both fixed words,
/// and for a decline, what the unit could not serve (`why`, e.g. `browser`, `session-signed-in`).
#[derive(Clone, Copy, Debug)]
struct Fallback {
    unit: &'static str,
    reason: &'static str,
    why: Option<&'static str>,
}

/// A unit does not answer the request: `proxy`, with the unit's name and its reason for the
/// fallback log (`SEERA_LOG_FALLBACKS`).
pub async fn fallback(
    unit: &'static str,
    reason: &'static str,
    original: State<Original>,
    mut req: Request,
) -> Response {
    req.extensions_mut().insert(Fallback {
        unit,
        reason,
        why: None,
    });
    proxy(original, req).await
}

/// A unit declines the request: `fallback(unit, "declined", ..)` with what it could not serve
/// (`why`, a fixed word), which the fallback log prints as `why=`.
pub async fn declined(
    unit: &'static str,
    why: &'static str,
    original: State<Original>,
    mut req: Request,
) -> Response {
    req.extensions_mut().insert(Fallback {
        unit,
        reason: "declined",
        why: Some(why),
    });
    proxy(original, req).await
}

/// The route for the fallback log: the matched route's pattern (`/resumes/{id}`) when a unit's
/// route matched, else the path with what could identify someone cut out: numbers as `:id`,
/// long or odd segments (tokens, emails, digests) as `:x`. Never the query.
fn route_for_log(req_path: &str, matched: Option<&str>) -> String {
    if let Some(matched) = matched {
        return matched.to_string();
    }
    let mut out = String::new();
    for (i, segment) in req_path.split('/').enumerate() {
        if i > 0 {
            out.push('/');
        }
        let plain = segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
        if !segment.is_empty() && segment.bytes().all(|b| b.is_ascii_digit()) {
            out.push_str(":id");
        } else if !plain
            || segment.len() > 32
            || (segment.len() >= 16 && segment.bytes().any(|b| b.is_ascii_digit()))
        {
            out.push_str(":x");
        } else {
            out.push_str(segment);
        }
        if out.len() > 200 {
            out.push_str("...");
            break;
        }
    }
    out
}

/// One stdout line for a request no unit answered (`SEERA_LOG_FALLBACKS=on`): the method, the
/// route (no query, no cookies, no ids), the unit, its reason and `why=` (`fallback_words`), and
/// the status it got (503).
fn log_fallback(method: &str, route: &str, fallback: Option<Fallback>, status: Option<u16>) {
    if !logging_fallbacks() {
        return;
    }
    let (unit, reason, why) = fallback_words(fallback);
    let method = if method.bytes().all(|b| b.is_ascii_uppercase()) {
        method
    } else {
        "OTHER"
    };
    let status = status.map_or_else(|| "none".to_string(), |s| s.to_string());
    println!(
        "front door: fallback method={method} route={route} unit={unit} reason={reason} why={why} status={status}"
    );
}

/// The unit, reason and `why` a fallback line prints: every line has a `why`, the decline's own
/// word, else the reason (`no-unit` for a path no unit routes).
fn fallback_words(fallback: Option<Fallback>) -> (&'static str, &'static str, &'static str) {
    match fallback {
        None => ("-", "no-unit", "no-unit"),
        Some(f) => (f.unit, f.reason, f.why.unwrap_or(f.reason)),
    }
}

/// The routers' state. Nothing since Rails left: no unit hands a request to another server, and
/// `proxy` answers what no unit serves itself.
#[derive(Clone, Copy, Debug, Default)]
pub struct Original;

/// `X-Forwarded-For` as a reverse proxy passes it on: the values received, joined with `, `,
/// then the address of the peer that sent the request. `effects::remote_ip` reads the visitor
/// from the right of that list, skipping trusted proxies (loopback and private ranges), as
/// Rails' `request.remote_ip` did.
pub fn forwarded_for(headers: &HeaderMap, peer: Option<IpAddr>) -> Option<HeaderValue> {
    let mut joined: Vec<u8> = Vec::new();
    for value in headers.get_all("x-forwarded-for") {
        if !joined.is_empty() {
            joined.extend_from_slice(b", ");
        }
        joined.extend_from_slice(value.as_bytes());
    }
    if let Some(peer) = peer {
        if !joined.is_empty() {
            joined.extend_from_slice(b", ");
        }
        joined.extend_from_slice(peer.to_canonical().to_string().as_bytes());
    }
    if joined.is_empty() {
        return None;
    }
    HeaderValue::from_bytes(&joined).ok()
}

/// What a request no unit answers gets, each call one fallback: the login redirect for a
/// signed-out visit behind `authenticate_user!`, Rails' 422 for a write that fails the forgery
/// check, the 406 `allow_browser` gives a browser it turns away, else 503 (no Rails behind the
/// front door), with one fallback log line.
pub async fn proxy(State(_): State<Original>, req: Request) -> Response {
    let req = match before_any_unit(req).await {
        Before::Answered(response) => return response,
        Before::Unanswered(req) => req,
    };
    // Still one log line, so what is left shows up.
    let fallback = req.extensions().get::<Fallback>().copied();
    let route = route_for_log(
        req.uri().path(),
        req.extensions()
            .get::<axum::extract::MatchedPath>()
            .map(|m| m.as_str()),
    );
    log_fallback(req.method().as_str(), &route, fallback, Some(503));
    // Nothing should reach this with Rails gone: each one is a bug to fix, so Sentry hears of it.
    report_decline(req.method().as_str(), &route, fallback);
    // Replay counts it as a fallback too: a case no unit answers fails the CI gate.
    if let Some(mut file) = log() {
        let target = req.uri().path_and_query().map_or("/", |p| p.as_str());
        let _ = writeln!(file, "{} {target}", req.method());
    }
    (
        StatusCode::SERVICE_UNAVAILABLE,
        "front door: no original to answer this (SEERA_ORIGINAL=none)",
    )
        .into_response()
}

/// What `before_any_unit` made of a request.
pub enum Before {
    Answered(Response),
    Unanswered(Request),
}

/// What Rails answers before any action, whichever unit could not: the 400 page for a query Rack
/// cannot parse, `authenticate_user!`'s login
/// redirect for a signed-out visitor, the forgery check's 422 for a write, `allow_browser`'s 406,
/// then (as the render raises it, after every filter) the empty 406 of `UnknownFormat` for a GET
/// in a format no page renders.
/// `Unanswered(req)` when none applies: `proxy` answers 503 then, a unit with a better answer (a login
/// form it cannot read: `units::otp::unread`) gives that.
pub async fn before_any_unit(req: Request) -> Before {
    // A query Rack cannot parse: `process_action` raises `BadRequest` before any filter.
    if crate::units::html::public::parse_query(req.uri().query()).is_none() {
        return Before::Answered(crate::units::not_found::bad_request(
            req.method() == axum::http::Method::HEAD,
            crate::headers::request_id(req.headers()),
            std::time::Instant::now(),
        ));
    }
    if let Some(response) = crate::sign_in::answer(&req) {
        return Before::Answered(response);
    }
    let req = match crate::sign_in::site() {
        Some(site) => match crate::units::writes::forgery_answer(req, site).await {
            Ok(Ok(response)) => return Before::Answered(response),
            Ok(Err(req)) => req,
            Err(response) => return Before::Answered(response),
        },
        None => req,
    };
    // A page asked for in a format it has no template for: `UnknownFormat`, the empty 406.
    let read = req.method() == axum::http::Method::GET || req.method() == axum::http::Method::HEAD;
    if read && crate::units::html::unknown_format(req.headers()) {
        return Before::Answered(crate::units::not_found::exception(
            StatusCode::NOT_ACCEPTABLE,
            crate::units::not_found::ExceptionFormat::Html,
            req.method() == axum::http::Method::HEAD,
            crate::headers::request_id(req.headers()),
            std::time::Instant::now(),
        ));
    }
    Before::Unanswered(req)
}

/// Sentry as the environment sets it up (`SENTRY_DSN`, `RAILS_ENV=production`), built once:
/// `None` when it sends nothing.
fn reporter() -> Option<&'static Reporter> {
    static REPORTER: std::sync::OnceLock<Option<Reporter>> = std::sync::OnceLock::new();
    REPORTER
        .get_or_init(|| {
            let env = |name: &str| std::env::var(name).ok();
            Sentry::from_env(env)
                .and_then(|sentry| Reporter::from_sentry(&sentry))
                .unwrap_or_else(|why| {
                    eprintln!("front door: Sentry off for declines: {why}");
                    None
                })
        })
        .as_ref()
}

/// One Sentry message: what `report_decline` and `report_error` send. Its words are fixed (unit,
/// reason, route pattern), never params, ids or error text, so no personal data leaves.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Report {
    level: &'static str,
    message: String,
    tags: Map<String, Value>,
    fingerprint: Vec<String>,
}

/// The message for a request `proxy` answers 503: grouped by unit, why and route.
fn decline_report(method: &str, route: &str, fallback: Option<Fallback>) -> Report {
    let (unit, reason, why) = fallback_words(fallback);
    let method = if method.bytes().all(|b| b.is_ascii_uppercase()) {
        method
    } else {
        "OTHER"
    };
    let mut tags = Map::new();
    for (name, value) in [
        ("unit", unit),
        ("reason", reason),
        ("why", why),
        ("method", method),
        ("route", route),
    ] {
        tags.insert(name.into(), Value::from(value));
    }
    Report {
        level: "warning",
        message: format!("front door: {method} {route} declined by {unit} ({why}): 503"),
        tags,
        fingerprint: vec![
            "front-door-decline".into(),
            unit.into(),
            why.into(),
            route.into(),
        ],
    }
}

/// The message for an error a unit answers without a decline (Rails' 500 page for a database or
/// Redis failure, a form it does not read): `what` is a fixed word, the details stay in the log.
fn error_report(unit: &'static str, what: &'static str) -> Report {
    let mut tags = Map::new();
    tags.insert("unit".into(), Value::from(unit));
    tags.insert("what".into(), Value::from(what));
    Report {
        level: "error",
        message: format!("front door: {unit}: {what}"),
        tags,
        fingerprint: vec!["front-door-error".into(), unit.into(), what.into()],
    }
}

fn send(report: Report) {
    #[cfg(test)]
    SENT.with(|sent| sent.borrow_mut().push(report.clone()));
    if let Some(reporter) = reporter() {
        reporter.message(
            report.level,
            &report.message,
            &report.tags,
            &Map::new(),
            &report.fingerprint,
            "",
        );
    }
}

#[cfg(test)]
thread_local! {
    static SENT: std::cell::RefCell<Vec<Report>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Tells Sentry a request got `proxy`'s 503.
fn report_decline(method: &str, route: &str, fallback: Option<Fallback>) {
    send(decline_report(method, route, fallback));
}

/// Tells Sentry `unit` answered an error for `what` (a fixed word: `database`, `redis`, ...).
pub fn report_error(unit: &'static str, what: &'static str) {
    send(error_report(unit, what));
}

/// Ctrl-C or SIGTERM: stop taking requests and finish the open ones.
pub async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("a SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Fallback, Original, SENT, decline_report, error_report, fallback, fallback_words,
        forwarded_for, route_for_log,
    };
    use axum::extract::State;
    use axum::http::{HeaderMap, HeaderValue};

    #[test]
    fn a_decline_reports_its_unit_why_and_route_and_nothing_else() {
        let decline = Fallback {
            unit: "resume_pdf",
            reason: "declined",
            why: Some("declined"),
        };
        let report = decline_report("GET", "/resumes/{id}/generate_pdf", Some(decline));
        assert_eq!(report.level, "warning");
        assert_eq!(
            report.message,
            "front door: GET /resumes/{id}/generate_pdf declined by resume_pdf (declined): 503"
        );
        assert_eq!(report.tags["unit"], "resume_pdf");
        assert_eq!(report.tags["route"], "/resumes/{id}/generate_pdf");
        assert_eq!(
            report.fingerprint,
            [
                "front-door-decline",
                "resume_pdf",
                "declined",
                "/resumes/{id}/generate_pdf"
            ]
        );
        let odd = decline_report("get\n", "/", None);
        assert_eq!(odd.tags["method"], "OTHER");
        assert_eq!(odd.tags["unit"], "-");
        let error = error_report("resume_pdf", "database");
        assert_eq!(error.level, "error");
        assert_eq!(error.message, "front door: resume_pdf: database");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn every_503_goes_to_sentry() {
        SENT.with(|sent| sent.borrow_mut().clear());
        let req = axum::http::Request::builder()
            .uri("/resumes/12/generate_pdf?token=secret")
            .body(axum::body::Body::empty())
            .unwrap();
        let response = fallback("resume_pdf", "declined", State(Original), req).await;
        assert_eq!(response.status(), 503);
        let sent = SENT.with(|sent| sent.borrow().clone());
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].tags["unit"], "resume_pdf");
        assert_eq!(sent[0].tags["route"], "/resumes/:id/generate_pdf");
        assert!(!sent[0].message.contains("secret"));
    }

    #[test]
    fn every_fallback_line_has_a_why() {
        assert_eq!(fallback_words(None), ("-", "no-unit", "no-unit"));
        let decline = Fallback {
            unit: "login",
            reason: "declined",
            why: Some("query"),
        };
        assert_eq!(
            fallback_words(Some(decline)),
            ("login", "declined", "query")
        );
        let other = Fallback {
            unit: "cable",
            reason: "no-user",
            why: None,
        };
        assert_eq!(fallback_words(Some(other)), ("cable", "no-user", "no-user"));
    }

    #[test]
    fn logs_routes_without_ids_or_tokens() {
        assert_eq!(
            route_for_log("/resumes/12", Some("/resumes/{id}")),
            "/resumes/{id}"
        );
        assert_eq!(route_for_log("/resumes/12/edit", None), "/resumes/:id/edit");
        assert_eq!(route_for_log("/", None), "/");
        assert_eq!(route_for_log("/ingest/e/", None), "/ingest/e/");
        assert_eq!(
            route_for_log("/r/0f3a9c1e2b7d4e8f9a0b", None),
            "/r/:x",
            "a digest"
        );
        assert_eq!(route_for_log("/u/someone@example.com", None), "/u/:x");
        assert_eq!(route_for_log("/a%20b/c", None), "/:x/c");
        assert!(route_for_log(&"/abc".repeat(100), None).ends_with("..."));
    }

    #[test]
    fn joins_x_forwarded_for_lines_and_appends_the_peer() {
        let peer = Some("127.0.0.1".parse().unwrap());
        let mut headers = HeaderMap::new();
        assert_eq!(forwarded_for(&headers, None), None);
        assert_eq!(
            forwarded_for(&headers, peer).unwrap(),
            HeaderValue::from_static("127.0.0.1")
        );
        headers.append("x-forwarded-for", HeaderValue::from_static("203.0.113.7"));
        headers.append(
            "x-forwarded-for",
            HeaderValue::from_static("172.18.0.2, 10.0.0.1"),
        );
        assert_eq!(
            forwarded_for(&headers, peer).unwrap(),
            HeaderValue::from_static("203.0.113.7, 172.18.0.2, 10.0.0.1, 127.0.0.1")
        );
        let mapped = Some("::ffff:10.1.2.3".parse().unwrap());
        assert_eq!(
            forwarded_for(&HeaderMap::new(), mapped).unwrap(),
            HeaderValue::from_static("10.1.2.3")
        );
    }
}
