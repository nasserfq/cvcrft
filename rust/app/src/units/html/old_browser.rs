//! With no Rails behind the front door (`SEERA_ORIGINAL=none`): ApplicationController's
//! `allow_browser` for a request no unit answered. The pages that port it themselves (home,
//! `/privacy`, `/terms`, SEO, `/login`) answer it before this; here is every other route of
//! config/routes.rb whose controller inherits it.
//!
//! `allow_browser` is a `before_action` of ApplicationController, after the forgery check
//! (`protect_from_forgery with: :exception`, from ActionController::Base) and before
//! `switch_locale`, `authenticate_user!` and the action, so the record a path names, the user
//! and the feature flags do not matter: a browser it surely turns away gets
//! `render file: public/406-unsupported-browser.html, status: :not_acceptable` as the file's
//! `text/html`, whatever the `Accept`. The controller's headers, `no-cache`, `Vary: Accept` when
//! the formats came from `Accept`, no body for `HEAD`.
//! The session the cookie store loaded is written back (`expire_after` forces it): a request
//! with a session cookie gets `Set-Cookie`, one without gets none.
//!
//! Left to Rails (and so the 503 without it): a `User-Agent` Rust is not sure of
//! (`allow_browser::refuses`), several `User-Agent` headers, a route not listed here, a path
//! with a format other than `/sitemap.xml`'s, a query or body Rails would refuse, a write whose
//! forgery check Rust cannot settle (`writes::forgery`), an `Accept` that is not a plain list of
//! media types, a session cookie that does not decrypt, an empty session or one with a flash.

use std::sync::OnceLock;
use std::time::{Instant, SystemTime};

use axum::body::{Body, Bytes};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use serde_json::Value as Json;

use super::Site;
use crate::headers;
use crate::rails_session::{self, SESSION_COOKIE};
use crate::units::writes::{self, Sent};

/// public/406-unsupported-browser.html, read once.
static PAGE: OnceLock<Option<Bytes>> = OnceLock::new();

/// The `GET` routes of config/routes.rb whose controllers inherit ApplicationController's
/// `allow_browser` (`:x` a dynamic segment), other than `/up` (`health_check`, exempt), the
/// PostHog proxy (ActionController::Base) and the admin dashboards (Administrate's controller).
const GET_ROUTES: &[&str] = &[
    "/",
    "/admin/email_load_test",
    "/admin/email_load_test/monitor",
    "/admin/email_load_test/results",
    "/api/export_pdf",
    "/api/translation_limit",
    "/api/translation_status/:x",
    "/auth/status",
    "/coach",
    "/coach/chats/:x",
    "/credits",
    "/credits/complete",
    "/cv-analysis",
    "/cv-analysis/:x",
    "/cv-analysis/:x/status",
    "/cv-import/:x",
    "/cv-import/:x/status",
    "/cv-templates",
    "/cv-templates/:x",
    "/cv-templates/:x/:x",
    "/cv_generations",
    "/cv_generations/:x",
    "/cv_generations/:x/download_pdf",
    "/cv_generations/:x/edit",
    "/cv_generations/:x/preview",
    "/cv_generations/:x/preview_resume",
    "/cv_generations/:x/status",
    "/cv_generations/:x/view_pdf",
    "/cv_generations/count",
    "/cv_generations/new",
    "/cv_generations/stats",
    "/jobs",
    "/jobs/:x",
    "/linkedin-import",
    "/linkedin-import/:x",
    "/linkedin-import/:x/edit",
    "/linkedin-import/:x/status",
    "/login",
    "/my-jobs",
    "/my-jobs/applications/:x/cv",
    "/my-jobs/applications/:x/proof",
    "/my-jobs/setup",
    "/privacy",
    "/profile",
    "/profile/export",
    "/resumes",
    "/resumes/:x",
    "/resumes/:x/certifications_section",
    "/resumes/:x/edit",
    "/resumes/:x/educations",
    "/resumes/:x/experiences",
    "/resumes/:x/generate_pdf",
    "/resumes/:x/languages_section",
    "/resumes/:x/skills_section",
    "/resumes/new",
    "/sitemap.xml",
    "/terms",
    "/test-login",
];

/// AuthController's `logout` (`DELETE /auth/logout`) skips the forgery check, so
/// `allow_browser` is its first callback.
const SKIPS_FORGERY: &[(&str, &str)] = &[("DELETE", "/auth/logout")];

/// Rails' 406 for a browser `allow_browser` turns away, or `None` to leave the request as it is.
/// `forgery_passes` is true when the request is a write whose forgery check Rust settled as
/// passing (`writes::forgery`).
pub(crate) fn answer(sent: &Sent, site: &Site, forgery_passes: bool) -> Option<Response> {
    if !crate::units::not_found::no_original() {
        return None;
    }
    let parts = &sent.parts;
    let headers = &parts.headers;
    let mut agents = headers.get_all(header::USER_AGENT).iter();
    let (Some(agent), None) = (agents.next(), agents.next()) else {
        return None;
    };
    if !crate::allow_browser::refuses(agent.as_bytes()) {
        return None;
    }
    let (method, _params) = writes::read_params(sent)?;
    let path = parts.uri.path();
    let routed = if method == Method::GET || method == Method::HEAD {
        GET_ROUTES.iter().any(|route| matches(route, path))
    } else {
        forgery_passes
            || SKIPS_FORGERY
                .iter()
                .any(|(m, route)| *m == method.as_str() && matches(route, path))
    };
    if !routed || !plain_accept(headers) {
        return None;
    }
    // `render file:` reads `request.formats`: `Vary: Accept` when they came from `Accept`
    // (`should_apply_vary_header?`), for an XHR whatever it accepts. Not for `/sitemap.xml`.
    let xhr = headers
        .get("x-requested-with")
        .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"XMLHttpRequest"));
    let accept_present = headers
        .get(header::ACCEPT)
        .and_then(|accept| accept.to_str().ok())
        .is_some_and(|accept| !accept.trim().is_empty());
    let vary =
        !path.contains('.') && accept_present && (xhr || crate::units::up::vary_accept(headers)?);
    let keys = site.keys();
    let set_cookie = match rails_session::request_cookie(headers, SESSION_COOKIE) {
        None => None,
        Some(_) => {
            let now = SystemTime::now();
            let mut session = keys.read_session(headers, now)?.data;
            if session.is_empty() || session.contains_key("flash") {
                return None;
            }
            if !session.get("session_id").is_some_and(Json::is_string) {
                session.insert(
                    "session_id".into(),
                    Json::String(rails_session::new_session_id()),
                );
            }
            Some(HeaderValue::from_str(&keys.session_set_cookie(&session, now)).ok()?)
        }
    };
    let request_id = headers::request_id(headers)?;
    let page = PAGE
        .get_or_init(|| {
            std::fs::read(
                std::path::Path::new(crate::original::ROOT)
                    .join("public/406-unsupported-browser.html"),
            )
            .ok()
            .map(Bytes::from)
        })
        .as_ref()?;
    let started = Instant::now();
    let mut response = Response::new(if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(page.clone())
    });
    *response.status_mut() = StatusCode::NOT_ACCEPTABLE;
    let out = response.headers_mut();
    out.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    site.rails
        .controller_headers(StatusCode::NOT_ACCEPTABLE, out);
    if let Some(cookie) = set_cookie {
        out.insert(header::SET_COOKIE, cookie);
    }
    if vary {
        out.insert(header::VARY, HeaderValue::from_static("Accept"));
    }
    out.insert("x-request-id", request_id);
    out.insert("x-runtime", headers::runtime(started));
    Some(response)
}

/// The routes config/routes.rb has besides `GET_ROUTES` and `writes::WRITE_ROUTES` on the paths
/// those name: the sign-out, Moyasar's callback, the 307 to the admin's PDF regeneration and
/// Apple's form post.
const OTHER_ROUTES: &[(&str, &str)] = &[
    ("DELETE", "/auth/logout"),
    ("POST", "/auth/apple/form_post"),
    ("POST", "/credits/moyasar/callback"),
    ("POST", "/cv_generations/regenerate_all_pdfs"),
];

/// True when the router has a route for this path but none for this method (`HEAD` is
/// routed as `GET`): Rails' `RoutingError`, the 404 page. False for a path with a format or
/// one no route names here (the admin panel, the PostHog proxy, Devise's OmniAuth paths,
/// mounted apps, Rails' own), which this table does not cover.
pub(crate) fn unrouted(method: &Method, path: &str) -> bool {
    if !crate::units::not_found::no_original() || path.contains('.') {
        return false;
    }
    let method = if *method == Method::HEAD {
        "GET"
    } else {
        method.as_str()
    };
    let routes = GET_ROUTES
        .iter()
        .map(|route| ("GET", *route))
        .chain(
            writes::WRITE_ROUTES
                .iter()
                .map(|(m, route, _)| (*m, *route)),
        )
        .chain(OTHER_ROUTES.iter().copied());
    let mut named = false;
    for (m, route) in routes {
        if matches(route, path) {
            if m == method {
                return false;
            }
            named = true;
        }
    }
    named
}

/// The router's match for a route with no format: each segment as written, a dynamic one
/// non-empty and without a `.`. `/sitemap.xml` is a route of its own.
fn matches(route: &str, path: &str) -> bool {
    if route == "/" {
        return path == "/";
    }
    let pattern: Vec<&str> = route[1..].split('/').collect();
    let Some(rest) = path.strip_prefix('/') else {
        return false;
    };
    let segments: Vec<&str> = rest.split('/').collect();
    pattern.len() == segments.len()
        && pattern.iter().zip(&segments).all(|(p, s)| {
            if *p == ":x" {
                !s.is_empty() && !s.contains('.') && plain_segment(s)
            } else {
                p == s
            }
        })
}

/// A path segment Rust reads as the router does: no escapes, nothing but unreserved
/// characters.
fn plain_segment(segment: &str) -> bool {
    segment
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'~'))
}

/// No `Accept`, or one that is a plain list of `type/subtype` with parameters, so reading the
/// format for the log raises nothing.
fn plain_accept(headers: &axum::http::HeaderMap) -> bool {
    let mut accepts = headers.get_all(header::ACCEPT).iter();
    match (accepts.next(), accepts.next()) {
        (None, _) => true,
        (Some(_), Some(_)) => false,
        (Some(accept), None) => accept.to_str().is_ok_and(|accept| {
            accept.split(',').all(|item| {
                let media = item.split(';').next().unwrap_or_default().trim();
                media.split_once('/').is_some_and(|(kind, sub)| {
                    token(kind) && token(sub) && (kind != "*" || sub == "*")
                })
            })
        }),
    }
}

fn token(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$&^_.+-*".contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Request;

    const OLD_SAFARI: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/15.6 Safari/605.1.15";
    const NEW_SAFARI: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.2 Safari/605.1.15";

    fn sent(method: &str, path: &str, agent: &str, cookie: Option<String>, body: &str) -> Sent {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "seera.test")
            .header(header::USER_AGENT, agent)
            .header(header::ACCEPT, "text/html,application/xhtml+xml,*/*;q=0.8");
        if let Some(cookie) = cookie {
            builder = builder.header(header::COOKIE, cookie);
        }
        if !body.is_empty() {
            builder = builder.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        }
        let (parts, _) = builder.body(()).expect("request").into_parts();
        Sent {
            parts,
            body: Bytes::from(body.to_string()),
        }
    }

    fn session_cookie(site: &Site, session: serde_json::Value) -> String {
        let raw = site.keys().write_encrypted(SESSION_COOKIE, &session, None);
        format!("{SESSION_COOKIE}={}", rails_session::escape(&raw))
    }

    #[test]
    fn turns_away_old_browsers_as_allow_browser() {
        crate::units::not_found::without_original_on_this_thread();
        let site = Site::for_tests("old-browser-secret");
        let page = sent("GET", "/coach", OLD_SAFARI, None, "");
        let response = answer(&page, &site, false).expect("a 406");
        assert_eq!(response.status(), StatusCode::NOT_ACCEPTABLE);
        let out = response.headers();
        assert_eq!(out[header::CONTENT_TYPE], "text/html; charset=utf-8");
        assert_eq!(out[header::CACHE_CONTROL], "no-cache");
        assert!(out.contains_key(header::CONTENT_SECURITY_POLICY));
        assert!(out.get(header::SET_COOKIE).is_none());
        assert!(out.get(header::VARY).is_none(), "a browser's Accept");

        let mut any = sent("GET", "/coach", OLD_SAFARI, None, "");
        any.parts
            .headers
            .insert(header::ACCEPT, HeaderValue::from_static("*/*"));
        let response = answer(&any, &site, false).expect("a 406");
        assert_eq!(response.headers()[header::VARY], "Accept");

        let cookie = session_cookie(
            &site,
            serde_json::json!({"warden.user.user.key": [[1], "salt"]}),
        );
        let signed_in = sent(
            "GET",
            "/resumes/12/experiences",
            OLD_SAFARI,
            Some(cookie),
            "",
        );
        let response = answer(&signed_in, &site, false).expect("a 406");
        let written = response.headers()[header::SET_COOKIE]
            .to_str()
            .expect("text");
        assert!(written.starts_with("_cvcraft_session="), "{written}");
        assert!(
            written.ends_with("; secure; httponly; samesite=lax"),
            "{written}"
        );

        let head = sent("HEAD", "/sitemap.xml", OLD_SAFARI, None, "");
        assert!(answer(&head, &site, false).is_some());
        let logout = sent("POST", "/auth/logout", OLD_SAFARI, None, "_method=delete");
        assert!(answer(&logout, &site, false).is_some());
        let write = sent("POST", "/auth/send_otp", OLD_SAFARI, None, "email=a");
        assert!(answer(&write, &site, true).is_some());
        assert!(answer(&write, &site, false).is_none());

        for left in [
            sent("GET", "/coach", NEW_SAFARI, None, ""),
            sent("GET", "/admin/users", OLD_SAFARI, None, ""),
            sent("GET", "/up", OLD_SAFARI, None, ""),
            sent("GET", "/coach.json", OLD_SAFARI, None, ""),
            sent("GET", "/resumes/1.2", OLD_SAFARI, None, ""),
            sent("GET", "/nowhere", OLD_SAFARI, None, ""),
            sent(
                "GET",
                "/coach",
                "facebookexternalhit/1.1 Version/15.6 Safari/605.1.15",
                None,
                "",
            ),
            sent("GET", "/coach?format=json", OLD_SAFARI, None, ""),
            sent(
                "GET",
                "/coach",
                OLD_SAFARI,
                Some(format!("{SESSION_COOKIE}=garbage")),
                "",
            ),
            sent(
                "GET",
                "/coach",
                OLD_SAFARI,
                Some(session_cookie(&site, serde_json::json!({}))),
                "",
            ),
        ] {
            assert!(answer(&left, &site, false).is_none(), "{}", left.parts.uri);
        }
    }

    #[test]
    fn finds_methods_the_router_has_no_route_for() {
        crate::units::not_found::without_original_on_this_thread();
        assert!(unrouted(&Method::GET, "/auth/logout"));
        assert!(!unrouted(&Method::DELETE, "/auth/logout"));
        assert!(unrouted(&Method::POST, "/resumes/12/experiences"));
        assert!(!unrouted(&Method::HEAD, "/resumes/12/experiences"));
        assert!(!unrouted(&Method::POST, "/resumes/12/save_draft"));
        assert!(!unrouted(
            &Method::POST,
            "/cv_generations/regenerate_all_pdfs"
        ));
        assert!(unrouted(&Method::POST, "/cv_generations/12"));
        assert!(!unrouted(&Method::PATCH, "/cv_generations/12"));
        assert!(!unrouted(&Method::POST, "/admin/users/12"));
        assert!(!unrouted(&Method::POST, "/resumes/12.json"));
        assert!(!unrouted(&Method::POST, "/nowhere"));
    }

    #[test]
    fn matches_routes_as_the_router() {
        assert!(matches("/", "/"));
        assert!(matches("/resumes/:x/edit", "/resumes/12/edit"));
        assert!(!matches("/resumes/:x/edit", "/resumes//edit"));
        assert!(!matches("/resumes/:x", "/resumes/12/"));
        assert!(matches("/sitemap.xml", "/sitemap.xml"));
        assert!(!matches("/coach", "/coach.html"));
        assert!(plain_accept(&axum::http::HeaderMap::new()));
    }
}
