//! Port of `lib/trailing_slash_redirect.rb`, the first Rack middleware Rails runs: a GET or HEAD
//! whose path ends in `/` gets a 301 to the same path without the trailing slashes, query kept.
//! PostHog's proxy paths pass through, its API uses trailing slashes. Rails answers this before
//! SSL, cookies, logging or the request id, so the answer is only these two headers (Thruster, in
//! front, adds its `Vary` and `X-Cache` as it does to Rails' answer).

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderValue, Method, StatusCode, Uri, header};
use axum::middleware::Next;
use axum::response::Response;

/// Kill switch: `RUST_ANYTHING_UNIT_TRAILING_SLASH=original` leaves the redirect to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_TRAILING_SLASH";

const PASS_THROUGH: [&str; 3] = ["/ingest", "/decide", "/ph-static"];

pub async fn redirect(req: Request, next: Next) -> Response {
    let Some(location) = location(req.method(), req.uri()) else {
        return next.run(req).await;
    };
    let Ok(location) = HeaderValue::from_str(&location) else {
        return next.run(req).await;
    };
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::MOVED_PERMANENTLY;
    let headers = response.headers_mut();
    headers.insert(header::LOCATION, location);
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html"));
    response
}

/// Where Rails redirects this request, or `None` when it lets it through. The path and query are
/// Rack's `PATH_INFO` and `QUERY_STRING`: as received, still percent-encoded.
pub fn location(method: &Method, uri: &Uri) -> Option<String> {
    if method != Method::GET && method != Method::HEAD {
        return None;
    }
    let path = uri.path();
    if path.len() <= 1 || !path.ends_with('/') || passes_through(path) {
        return None;
    }
    let trimmed = path.trim_end_matches('/');
    let mut location = if trimmed.is_empty() {
        String::from("/")
    } else {
        trimmed.to_string()
    };
    if let Some(query) = uri.query().filter(|q| !q.is_empty()) {
        location.push('?');
        location.push_str(query);
    }
    Some(location)
}

/// With no Rails behind the front door: a request the redirect lets through (a write) whose path
/// ends in `/` is routed without its trailing slashes, as Rails' router reads the path
/// (`Journey::Router::Utils.normalize_path`), so `PATCH /locale/en/` reaches the unit of
/// `/locale/{locale}`. PostHog's proxy paths keep theirs: its routes take them as sent.
pub async fn route_without(mut req: Request, next: Next) -> Response {
    if let Some(uri) = routed_uri(req.method(), req.uri()) {
        *req.uri_mut() = uri;
    }
    next.run(req).await
}

/// The URI Rails routes a request by, when it is not the one received. `None` for a GET or HEAD
/// (the redirect's), a path without a trailing slash, or PostHog's proxy paths.
fn routed_uri(method: &Method, uri: &Uri) -> Option<Uri> {
    if method == Method::GET || method == Method::HEAD {
        return None;
    }
    let path = uri.path();
    if path.len() <= 1 || !path.ends_with('/') || passes_through(path) {
        return None;
    }
    let trimmed = path.trim_end_matches('/');
    let mut target = if trimmed.is_empty() {
        String::from("/")
    } else {
        trimmed.to_string()
    };
    if let Some(query) = uri.query() {
        target.push('?');
        target.push_str(query);
    }
    let mut parts = uri.clone().into_parts();
    parts.path_and_query = Some(target.parse().ok()?);
    Uri::from_parts(parts).ok()
}

/// `\A/(ingest|decide|ph-static)(/|\z)`
fn passes_through(path: &str) -> bool {
    PASS_THROUGH.iter().any(|prefix| {
        path.strip_prefix(prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(method: Method, target: &str) -> Option<String> {
        location(&method, &target.parse::<Uri>().expect("a request target"))
    }

    #[test]
    fn redirects_get_and_head_to_the_path_without_trailing_slashes() {
        assert_eq!(at(Method::GET, "/jobs/").as_deref(), Some("/jobs"));
        assert_eq!(at(Method::HEAD, "/privacy/").as_deref(), Some("/privacy"));
        assert_eq!(at(Method::GET, "/jobs///").as_deref(), Some("/jobs"));
        assert_eq!(at(Method::GET, "///").as_deref(), Some("/"));
        assert_eq!(at(Method::GET, "/a/b/").as_deref(), Some("/a/b"));
    }

    #[test]
    fn keeps_the_query_as_received() {
        assert_eq!(
            at(Method::GET, "/cv-templates/?locale=en").as_deref(),
            Some("/cv-templates?locale=en")
        );
        assert_eq!(
            at(Method::GET, "/jobs/?q=%D8%B1%D9%8A%D8%A7%D8%B6&x=1").as_deref(),
            Some("/jobs?q=%D8%B1%D9%8A%D8%A7%D8%B6&x=1")
        );
        assert_eq!(at(Method::GET, "/jobs/?").as_deref(), Some("/jobs"));
    }

    #[test]
    fn keeps_percent_encoded_paths_encoded() {
        assert_eq!(
            at(Method::GET, "/cv-templates/%D9%85%D9%87%D9%86%D8%AF%D8%B3/").as_deref(),
            Some("/cv-templates/%D9%85%D9%87%D9%86%D8%AF%D8%B3")
        );
    }

    #[test]
    fn lets_other_requests_through() {
        assert_eq!(at(Method::GET, "/"), None);
        assert_eq!(at(Method::GET, "/jobs"), None);
        assert_eq!(at(Method::GET, "/?locale=en"), None);
        assert_eq!(at(Method::POST, "/jobs/"), None);
        assert_eq!(at(Method::PATCH, "/locale/en/"), None);
        assert_eq!(at(Method::OPTIONS, "/jobs/"), None);
    }

    fn routed(method: Method, target: &str) -> Option<String> {
        routed_uri(&method, &target.parse::<Uri>().expect("a request target"))
            .map(|uri| uri.to_string())
    }

    #[test]
    fn routes_writes_without_trailing_slashes() {
        assert_eq!(
            routed(Method::PATCH, "/locale/en/").as_deref(),
            Some("/locale/en")
        );
        assert_eq!(
            routed(Method::POST, "/jobs//?a=1").as_deref(),
            Some("/jobs?a=1")
        );
        assert_eq!(routed(Method::DELETE, "///").as_deref(), Some("/"));
        assert_eq!(routed(Method::POST, "/jobs"), None);
        assert_eq!(routed(Method::POST, "/"), None);
        assert_eq!(routed(Method::GET, "/jobs/"), None);
        assert_eq!(routed(Method::HEAD, "/jobs/"), None);
        assert_eq!(routed(Method::POST, "/ingest/e/"), None);
        assert_eq!(routed(Method::POST, "/decide/"), None);
    }

    #[test]
    fn lets_posthog_proxy_paths_through() {
        assert_eq!(at(Method::GET, "/ingest/"), None);
        assert_eq!(at(Method::GET, "/ingest/e/"), None);
        assert_eq!(at(Method::GET, "/decide/"), None);
        assert_eq!(at(Method::GET, "/ph-static/array.js/"), None);
        assert_eq!(
            at(Method::GET, "/ingestion/").as_deref(),
            Some("/ingestion")
        );
        assert_eq!(at(Method::GET, "/x/ingest/").as_deref(), Some("/x/ingest"));
    }
}
