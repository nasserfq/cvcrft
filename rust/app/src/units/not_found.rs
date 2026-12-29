//! The routes no unit claims get Rails' 404 (`main.rs`, `units::router_with`). The page is the
//! one Rails sent for an unknown route
//! (`ActionController::RoutingError` through lib/localized_public_exceptions.rb): public/404.html,
//! or public/404.en.html for `?locale=en` (else the `en` locale cookie), with its type and length,
//! HSTS, the request id and runtime, no cookie. A request whose format is JSON (`Accept:
//! application/json`, or a path ending in `.json`) gets PublicExceptions' JSON instead.
//!
//! A GET or HEAD for a file in public/ (the built assets, icons, previews) gets the file first, as
//! ActionDispatch::Static sends it (`units::public_files`); a missing one gets the 404.
//!
//! A request a unit routes but does not answer gets 503 (`original::proxy`). Both ask `sign_in`
//! first: a signed-out visit to a route behind `authenticate_user!` gets Rails' login redirect.

use std::sync::Arc;
use std::time::Instant;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;

use super::html::{self, NotFoundPages};
use crate::headers;
use crate::rails_session::request_cookie;

/// PublicExceptions' JSON for a 404 (`{ status:, error: }.to_json`).
const JSON_BODY: &str = r#"{"status":404,"error":"Not Found"}"#;

/// PublicExceptions' XML for a 404 (`{ status:, error: }.to_xml`).
const XML_BODY: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<hash>\n  <status type=\"integer\">404</status>\n  <error>Not Found</error>\n</hash>\n";

/// The 404 pages under the Rails root, read once, for the units that answer Rails' routing 404
/// themselves (a method their route does not take).
pub fn pages() -> Option<Arc<NotFoundPages>> {
    static PAGES: std::sync::OnceLock<Option<Arc<NotFoundPages>>> = std::sync::OnceLock::new();
    PAGES
        .get_or_init(|| {
            NotFoundPages::load(std::path::Path::new(crate::original::ROOT))
                .ok()
                .map(Arc::new)
        })
        .clone()
}

/// public/500.html (Rails' answer to an exception the action does not rescue) for an error a unit
/// cannot recover from, a database or Redis failure: never a decline, which would be a 503. The
/// details go to the log; Sentry gets `unit` and `what` (fixed words,
/// `original::report_error`). Without the page (public/ unreadable) it still answers 500.
pub fn server_error(
    unit: &'static str,
    what: &'static str,
    head: bool,
    request_id: Option<HeaderValue>,
    started: Instant,
) -> Response {
    static PAGE: std::sync::OnceLock<Option<axum::body::Bytes>> = std::sync::OnceLock::new();
    crate::original::report_error(unit, what);
    let page = PAGE.get_or_init(|| {
        std::fs::read(std::path::Path::new(crate::original::ROOT).join("public/500.html"))
            .ok()
            .map(axum::body::Bytes::from)
    });
    match page {
        Some(page) => html::public_exception(
            StatusCode::INTERNAL_SERVER_ERROR,
            page,
            head,
            request_id,
            started,
        ),
        None => {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
            response
        }
    }
}

/// public/400.html: Rails' `ActionController::BadRequest` for a query Rack cannot parse (a bad
/// `%`, text that is not UTF-8, `a=1&a[]=2`), raised by `process_action` before any filter.
pub fn bad_request(head: bool, request_id: Option<HeaderValue>, started: Instant) -> Response {
    static PAGE: std::sync::OnceLock<Option<axum::body::Bytes>> = std::sync::OnceLock::new();
    let page = PAGE.get_or_init(|| {
        std::fs::read(std::path::Path::new(crate::original::ROOT).join("public/400.html"))
            .ok()
            .map(axum::body::Bytes::from)
    });
    match page {
        Some(page) => {
            html::public_exception(StatusCode::BAD_REQUEST, page, head, request_id, started)
        }
        None => {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::BAD_REQUEST;
            response
        }
    }
}

/// The router's fallback: a file in public/ as ActionDispatch::Static sends
/// it (`public_files`), else the 404. Without the pages (public/ unreadable) it still answers 404,
/// with an empty body.
pub async fn serve(pages: Option<Arc<NotFoundPages>>, req: Request) -> Response {
    // ActionDispatch::Static runs before the routes (and so before `authenticate_user!`).
    if let Some(response) =
        super::public_files::serve(std::path::Path::new(crate::original::ROOT), &req)
    {
        return response;
    }
    // A route Rails has behind `authenticate_user!` but no unit claims: a signed-out visitor
    // still gets Rails' login redirect.
    if let Some(response) = crate::sign_in::answer(&req) {
        return response;
    }
    let started = Instant::now();
    let headers = req.headers();
    let request_id = headers::request_id(headers)
        .or_else(|| HeaderValue::from_str(&uuid::Uuid::new_v4().to_string()).ok());
    let head = req.method() == axum::http::Method::HEAD;
    if json_format(req.uri().path(), headers) {
        return json_not_found(head, request_id, started);
    }
    if xml_format(req.uri().path(), headers) {
        return xml_not_found(head, request_id, started);
    }
    let locale = locale(req.uri().query(), headers);
    match pages {
        Some(pages) => html::not_found(pages.for_locale(locale), head, request_id, started),
        None => {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::NOT_FOUND;
            response
        }
    }
}

/// PublicExceptions' JSON 404 (a `RecordNotFound` or `RoutingError` for a JSON request), as
/// ShowExceptions sends it: no session or locale cookie (the error skips their middleware), HSTS,
/// the request id and runtime.
pub fn json_not_found(head: bool, request_id: Option<HeaderValue>, started: Instant) -> Response {
    let mut response = Response::new(if head {
        Body::empty()
    } else {
        Body::from(JSON_BODY)
    });
    *response.status_mut() = StatusCode::NOT_FOUND;
    let out = response.headers_mut();
    out.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    out.insert(header::CONTENT_LENGTH, HeaderValue::from(JSON_BODY.len()));
    out.insert(header::STRICT_TRANSPORT_SECURITY, headers::HSTS);
    if let Some(id) = request_id {
        out.insert("x-request-id", id);
    }
    out.insert("x-runtime", headers::runtime(started));
    response
}

/// A format PublicExceptions answers in besides HTML.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExceptionFormat {
    Json,
    Xml,
    /// HTML for a status with no page in public/ (406): no body.
    Html,
}

/// PublicExceptions' answer to an exception with `status` (`{ status:, error: }` as JSON or XML,
/// `error` the status's reason phrase; for HTML with no public/<status>.html, an empty body), as
/// `json_not_found` sends the 404.
pub fn exception(
    status: StatusCode,
    format: ExceptionFormat,
    head: bool,
    request_id: Option<HeaderValue>,
    started: Instant,
) -> Response {
    let code = status.as_u16();
    let reason = status.canonical_reason().unwrap_or("Unknown");
    let (content_type, body) = match format {
        ExceptionFormat::Json => (
            "application/json; charset=UTF-8",
            format!(r#"{{"status":{code},"error":"{reason}"}}"#),
        ),
        ExceptionFormat::Xml => (
            "application/xml; charset=UTF-8",
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<hash>\n  <status type=\"integer\">{code}</status>\n  <error>{reason}</error>\n</hash>\n"
            ),
        ),
        ExceptionFormat::Html => ("text/html; charset=UTF-8", String::new()),
    };
    let length = body.len();
    let mut response = Response::new(if head {
        Body::empty()
    } else {
        Body::from(body)
    });
    *response.status_mut() = status;
    let out = response.headers_mut();
    out.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    out.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    out.insert(header::STRICT_TRANSPORT_SECURITY, headers::HSTS);
    if let Some(id) = request_id {
        out.insert("x-request-id", id);
    }
    out.insert("x-runtime", headers::runtime(started));
    response
}

/// PublicExceptions' XML 404, as `json_not_found` sends the JSON one.
fn xml_not_found(head: bool, request_id: Option<HeaderValue>, started: Instant) -> Response {
    let mut response = Response::new(if head {
        Body::empty()
    } else {
        Body::from(XML_BODY)
    });
    *response.status_mut() = StatusCode::NOT_FOUND;
    let out = response.headers_mut();
    out.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=UTF-8"),
    );
    out.insert(header::CONTENT_LENGTH, HeaderValue::from(XML_BODY.len()));
    out.insert(header::STRICT_TRANSPORT_SECURITY, headers::HSTS);
    if let Some(id) = request_id {
        out.insert("x-request-id", id);
    }
    out.insert("x-runtime", headers::runtime(started));
    response
}

/// `request.formats.first` is XML: the path's `.xml` with no `Accept` or a browser's (which
/// Rails does not read), or exactly `application/xml` asked for.
fn xml_format(path: &str, headers: &HeaderMap) -> bool {
    let mut accepts = headers.get_all(header::ACCEPT).iter();
    match (accepts.next(), accepts.next()) {
        (None, _) => path.ends_with(".xml"),
        (Some(accept), None) => {
            let accept = accept.to_str().unwrap_or_default();
            // `BROWSER_LIKE_ACCEPTS`: /,\s*\*\/\*|\*\/\*\s*,/
            let browser_like = accept
                .split(',')
                .skip(1)
                .any(|part| part.trim_start_matches([' ', '\t']).starts_with("*/*"))
                || accept
                    .split(',')
                    .rev()
                    .skip(1)
                    .any(|part| part.trim_end_matches([' ', '\t']).ends_with("*/*"));
            accept == "application/xml"
                || ((accept.is_empty() || browser_like) && path.ends_with(".xml"))
        }
        _ => false,
    }
}

/// `request.formats.first` is JSON: the path's `.json`, or exactly `application/json` asked for.
fn json_format(path: &str, headers: &HeaderMap) -> bool {
    path.ends_with(".json")
        || headers
            .get_all(header::ACCEPT)
            .iter()
            .any(|accept| accept.as_bytes() == b"application/json")
}

/// LocalizedPublicExceptions#locale_for: `?locale=` (the last one, as Rack keeps it), else the
/// `locale` cookie, whichever is `ar` or `en` first; else Arabic.
fn locale(query: Option<&str>, headers: &HeaderMap) -> &'static str {
    let param = query.and_then(|query| {
        query
            .split('&')
            .filter_map(|pair| pair.split_once('=').or(Some((pair, ""))))
            .rfind(|(key, _)| *key == "locale")
            .and_then(|(_, value)| headers::form_decode(value))
            .and_then(|value| String::from_utf8(value).ok())
    });
    let cookie = request_cookie(headers, "locale");
    for candidate in [param, cookie].into_iter().flatten() {
        match candidate.as_str() {
            "en" => return "en",
            "ar" => return "ar",
            _ => {}
        }
    }
    "ar"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut out = HeaderMap::new();
        for (name, value) in pairs {
            out.append(
                header::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        out
    }

    #[test]
    fn picks_the_language_as_localized_public_exceptions() {
        assert_eq!(locale(None, &headers(&[])), "ar");
        assert_eq!(locale(Some("locale=en"), &headers(&[])), "en");
        assert_eq!(locale(Some("locale=ar&locale=en"), &headers(&[])), "en");
        assert_eq!(
            locale(Some("locale=fr"), &headers(&[("cookie", "locale=en")])),
            "en"
        );
        assert_eq!(
            locale(Some("locale=ar"), &headers(&[("cookie", "locale=en")])),
            "ar"
        );
        assert_eq!(locale(None, &headers(&[("cookie", "locale=xx")])), "ar");
    }

    #[test]
    fn xml_for_xml_requests() {
        assert!(xml_format("/sitemap.xml", &headers(&[])));
        assert!(xml_format(
            "/sitemap.xml",
            &headers(&[("accept", "text/html,*/*;q=0.8")])
        ));
        assert!(xml_format("/x", &headers(&[("accept", "application/xml")])));
        assert!(!xml_format("/sitemap.xml", &headers(&[("accept", "*/*")])));
        assert!(!xml_format("/robots.txt", &headers(&[])));
    }

    #[test]
    fn json_for_json_requests() {
        assert!(json_format("/nope.json", &headers(&[])));
        assert!(json_format(
            "/nope",
            &headers(&[("accept", "application/json")])
        ));
        assert!(!json_format("/nope", &headers(&[("accept", "text/html")])));
    }

    #[tokio::test]
    async fn answers_rails_404_page() {
        let root = std::path::Path::new(crate::original::ROOT);
        let pages = Arc::new(NotFoundPages::load(root).expect("public/404 pages"));
        let req = axum::http::Request::builder()
            .uri("/no-such-page?locale=en")
            .body(Body::empty())
            .unwrap();
        let response = serve(Some(pages.clone()), req).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(response.headers().get(header::SET_COOKIE).is_none());
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(&body, pages.for_locale("en"));
    }
}
