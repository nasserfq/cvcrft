//! What the front door answers when no unit does (`proxy`), and its fallback log. Rails is gone:
//! nothing is handed to another server, and such a request gets 503 (`front door: fallback ...
//! status=503` with `SEERA_LOG_FALLBACKS=on`), or the 404 page when no unit routes it at all
//! (`units::not_found`).

use std::io::Write;
use std::net::IpAddr;

use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};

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
    // `authenticate_user!`'s answer to a signed-out visitor, whichever unit declined the route.
    if let Some(response) = crate::sign_in::answer(&req) {
        return response;
    }
    // A write that fails the forgery check gets Rails' 422, and a browser `allow_browser` turns
    // away its 406, whichever unit declined.
    let req = match crate::sign_in::site() {
        Some(site) => match crate::units::writes::forgery_answer(req, site).await {
            Ok(Ok(response)) => return response,
            Ok(Err(req)) => req,
            Err(response) => return response,
        },
        None => req,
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
    use super::{Fallback, fallback_words, forwarded_for, route_for_log};
    use axum::http::{HeaderMap, HeaderValue};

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
