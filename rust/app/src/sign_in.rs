//! `authenticate_user!` (ApplicationController's override of Devise's) for a visitor who is not
//! signed in, answered by the front door whatever unit, or none, has the route.
//!
//! Every controller that runs it first (`before_action :authenticate_user!`, after
//! `allow_browser` and `switch_locale`) gives a signed-out visitor the same answer:
//!
//! - JSON (`request.format.json?`: a `.json` path, or a JSON `Accept`): 401 with
//!   `{ error: t("auth.login_required"), authenticated: false }`.
//! - Anything else: `store_location_for_custom_auth` (`session[:user_return_to] =
//!   request.fullpath` for a GET), then `redirect_to login_path(return_to: request.fullpath),
//!   alert: t("auth.login_required")`: 302 to `/login?return_to=<fullpath>`, the alert in the
//!   session's flash for the login page.
//!
//! `ROUTES` lists the GET routes (config/routes.rb) whose controller does that before anything
//! else; HEAD is routed as GET (and stores no return path: `request.get?` is false). The
//! answer is made only when Rust reads the request as Rails would (`Visit`): no Warden user in
//! the session (a session cookie Rails could not read is an empty session, as in Rails), no
//! remember-me cookie, no XHR, a browser `allow_browser` lets through, and a session holding no
//! more than `Visit` takes. Anything else goes on to Rails (`original::proxy`), or with no Rails
//! to the 503 it answers.
//!
//! Kill switch: `RUST_ANYTHING_UNIT_SIGN_IN_REDIRECT=original` leaves these answers to Rails.

use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

use axum::extract::Request;
use axum::http::{Method, StatusCode, Uri, header};
use axum::response::Response;
use serde_json::{Value as Json, json};

use crate::rails_session::{self, SESSION_COOKIE, WARDEN_USER_KEY};
use crate::units::app_page::original_fullpath;
use crate::units::html::{self, Site, Visit};
use crate::units::writes::cgi_escape;

/// Kill switch: `original` leaves the signed-out answers to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_SIGN_IN_REDIRECT";

/// `t("auth.login_required")`.
const LOGIN_REQUIRED: &str = "auth.login_required";

/// The GET routes behind `authenticate_user!` (`:id` is any segment Rails' router takes as one:
/// no `/` or `.`). Each also takes `(.:format)`.
const ROUTES: &[&str] = &[
    // ProfilesController.
    "/profile",
    "/profile/export",
    // CreditsController (all but `moyasar_callback`, a POST).
    "/credits",
    "/credits/complete",
    // Coach::ChatsController.
    "/coach",
    "/coach/chats/:id",
    // JobApplications::BaseController.
    "/my-jobs",
    "/my-jobs/setup",
    "/my-jobs/applications/:id/cv",
    "/my-jobs/applications/:id/proof",
    // ResumesController.
    "/resumes",
    "/resumes/new",
    "/resumes/:id",
    "/resumes/:id/edit",
    "/resumes/:id/generate_pdf",
    "/resumes/:id/experiences",
    "/resumes/:id/skills_section",
    "/resumes/:id/educations",
    "/resumes/:id/certifications_section",
    "/resumes/:id/languages_section",
    // CvGenerationsController.
    "/cv_generations",
    "/cv_generations/new",
    "/cv_generations/stats",
    "/cv_generations/count",
    "/cv_generations/:id",
    "/cv_generations/:id/edit",
    "/cv_generations/:id/status",
    "/cv_generations/:id/download_pdf",
    "/cv_generations/:id/view_pdf",
    "/cv_generations/:id/preview",
    "/cv_generations/:id/preview_resume",
    // LinkedinImportsController.
    "/linkedin-import",
    "/linkedin-import/:id",
    "/linkedin-import/:id/edit",
    "/linkedin-import/:id/status",
    // CvImportsController.
    "/cv-import/:id",
    "/cv-import/:id/status",
    // CvAnalysesController.
    "/cv-analysis",
    "/cv-analysis/:id",
    "/cv-analysis/:id/status",
    // Api::TranslationsController.
    "/api/translation_status/:id",
    "/api/translation_limit",
    "/api/export_pdf",
];

static SITE: OnceLock<Option<Arc<Site>>> = OnceLock::new();

/// At start: on unless the kill switch says `original`, with the page units' `Site` (keys,
/// texts). Off, and says why, when it cannot load.
pub fn init(root: &Path) {
    let on = std::env::var(SWITCH).map_or(true, |value| value != "original");
    eprintln!(
        "front door: {SWITCH} {}",
        if on { "on (Rust)" } else { "original (Rails)" }
    );
    let site = on
        .then(|| {
            Site::load(root)
                .and_then(|site| {
                    for locale in ["ar", "en"] {
                        site.views.text(locale, LOGIN_REQUIRED)?;
                    }
                    Ok(site)
                })
                .map_err(|why| eprintln!("front door: {SWITCH} off: {why}"))
                .ok()
                .map(Arc::new)
        })
        .flatten();
    let _ = SITE.set(site);
}

/// Rails' answer to a signed-out visit of a route behind `authenticate_user!`, when Rust reads
/// the request as Rails would; `None` otherwise (Rails, or the caller, answers).
/// The site the answers read (keys, views), once the router has loaded it.
pub fn site() -> Option<&'static Arc<Site>> {
    SITE.get()?.as_ref()
}

pub fn answer(req: &Request) -> Option<Response> {
    let site = SITE.get()?.as_ref()?;
    answer_with(site, req)
}

fn answer_with(site: &Site, req: &Request) -> Option<Response> {
    let method = req.method();
    if method != Method::GET && method != Method::HEAD {
        return None;
    }
    let (route_path, json_path) = route(req.uri().path())?;
    if !ROUTES.iter().any(|pattern| matches(pattern, route_path)) {
        return None;
    }
    let headers = req.headers();
    if headers.contains_key("x-requested-with") || has_cookie(headers, "remember_user_token") {
        return None;
    }
    // A session Rails cannot read (expired, another key) is an empty one to Rails: read without
    // it. A readable one with a Warden user is a signed-in visitor's: the units decide.
    let now = SystemTime::now();
    let unreadable = match rails_session::request_cookie(headers, SESSION_COOKIE) {
        None => false,
        Some(raw) => match site.keys().read_encrypted(SESSION_COOKIE, &raw, now) {
            None => true,
            Some(read) => {
                if read.rotated
                    || read
                        .value
                        .as_object()
                        .is_none_or(|session| session.contains_key(WARDEN_USER_KEY))
                {
                    return None;
                }
                false
            }
        },
    };
    let read = rebuilt(req, unreadable)?;
    let fullpath = original_fullpath(req.uri());
    let json_visit = if json_path {
        Some(Visit::read_anonymous_json(&read, site.keys(), true, &[])?)
    } else {
        Visit::read_anonymous_json(&read, site.keys(), false, &[])
    };
    if let Some(visit) = json_visit {
        let text = site.views.text(visit.locale, LOGIN_REQUIRED).ok()?;
        let body = rails_session::as_json_encode(&json!({
            "error": text,
            "authenticated": false,
        }));
        return visit.respond_json_status(site, body, StatusCode::UNAUTHORIZED);
    }
    let (mut visit, _flash) = Visit::read_flashed(&read, site.keys(), &[])?;
    let text = site.views.text(visit.locale, LOGIN_REQUIRED).ok()?;
    if method == Method::GET {
        visit.put("user_return_to", Json::String(fullpath.clone()));
    }
    visit.set_flash("alert", text);
    let base_url = html::base_url(headers)?;
    let location = format!("{base_url}/login?return_to={}", cgi_escape(&fullpath));
    visit.redirect(site, &location)
}

/// The path without its `(.:format)`, and whether that format is JSON. `None` for a path the
/// router would not split so (more than one `.` in the last segment, an empty format).
fn route(path: &str) -> Option<(&str, bool)> {
    let last = path.rsplit('/').next().unwrap_or("");
    match last.split_once('.') {
        None => Some((path, false)),
        Some((name, format)) => {
            if name.is_empty() || format.is_empty() || format.contains('.') {
                return None;
            }
            let route_path = &path[..path.len() - format.len() - 1];
            Some((route_path, format == "json"))
        }
    }
}

/// Whether `path` is `pattern`'s, `:id` standing for one non-empty segment.
fn matches(pattern: &str, path: &str) -> bool {
    let mut want = pattern.split('/');
    let mut have = path.split('/');
    loop {
        match (want.next(), have.next()) {
            (None, None) => return true,
            (Some(":id"), Some(segment)) => {
                if segment.is_empty() || segment.contains('.') {
                    return false;
                }
            }
            (Some(want), Some(have)) if want == have => {}
            _ => return false,
        }
    }
}

fn has_cookie(headers: &axum::http::HeaderMap, name: &str) -> bool {
    rails_session::request_cookie(headers, name).is_some()
}

/// The request `Visit` reads: the same method and headers (without an unreadable session
/// cookie), and of the query only `locale`, which `switch_locale` reads (the other keys are the
/// return path's, which `fullpath` keeps).
fn rebuilt(req: &Request, drop_session: bool) -> Option<Request> {
    let locale: Vec<&str> = req
        .uri()
        .query()
        .unwrap_or("")
        .split(['&', ';'])
        .filter(|pair| pair.split('=').next() == Some("locale"))
        .collect();
    let target = if locale.is_empty() {
        req.uri().path().to_string()
    } else {
        format!("{}?{}", req.uri().path(), locale.join("&"))
    };
    let mut builder = Request::builder()
        .method(req.method().clone())
        .uri(target.parse::<Uri>().ok()?);
    for (name, value) in req.headers() {
        if drop_session && name == header::COOKIE {
            continue;
        }
        builder = builder.header(name, value);
    }
    if drop_session {
        let kept: Vec<String> = req
            .headers()
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(';'))
            .map(str::trim)
            .filter(|pair| !pair.is_empty() && pair.split('=').next() != Some(SESSION_COOKIE))
            .map(str::to_string)
            .collect();
        if !kept.is_empty() {
            builder = builder.header(header::COOKIE, kept.join("; "));
        }
    }
    builder.body(axum::body::Body::empty()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    use axum::http::HeaderValue;

    fn site() -> Site {
        Site::for_tests("sign-in-not-a-secret")
    }

    fn get(uri: &str, headers: &[(&str, &str)]) -> Request {
        let mut builder = Request::builder()
            .method(Method::GET)
            .uri(uri)
            .header(header::HOST, "example.test")
            .header("x-request-id", "req-1")
            .header(
                header::USER_AGENT,
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
            );
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder.body(axum::body::Body::empty()).expect("request")
    }

    fn session(site: &Site, response: &Response) -> serde_json::Map<String, Json> {
        let cookie = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find(|v| v.starts_with(SESSION_COOKIE))
            .expect("a session cookie");
        let raw = cookie
            .split(';')
            .next()
            .and_then(|pair| pair.split_once('='))
            .map(|(_, value)| value)
            .expect("a value");
        let raw =
            String::from_utf8(crate::headers::form_decode(raw).expect("escaped")).expect("utf-8");
        let read = site
            .keys()
            .read_encrypted(SESSION_COOKIE, &raw, SystemTime::now())
            .expect("readable");
        read.value.as_object().cloned().expect("a hash")
    }

    #[test]
    fn matches_the_routes_as_rails_router_does() {
        assert_eq!(route("/resumes"), Some(("/resumes", false)));
        assert_eq!(route("/resumes.json"), Some(("/resumes", true)));
        assert_eq!(route("/resumes/5.pdf"), Some(("/resumes/5", false)));
        assert_eq!(route("/resumes/5.a.b"), None);
        assert!(matches("/resumes/:id/edit", "/resumes/12/edit"));
        assert!(!matches("/resumes/:id/edit", "/resumes//edit"));
        assert!(!matches("/resumes/:id", "/resumes/12/edit"));
        assert!(!matches("/resumes", "/resumes/"));
        assert!(ROUTES.iter().any(|p| matches(p, "/coach/chats/3")));
        assert!(!ROUTES.iter().any(|p| matches(p, "/login")));
        assert!(
            !ROUTES
                .iter()
                .any(|p| matches(p, "/credits/moyasar/callback"))
        );
    }

    #[test]
    fn redirects_a_signed_out_page_visit_to_the_login_page() {
        let site = site();
        let response = answer_with(&site, &get("/resumes/7/edit?tab=skills&locale=en", &[]))
            .expect("answered");
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            response.headers().get(header::LOCATION),
            Some(&HeaderValue::from_static(
                "https://example.test/login?return_to=%2Fresumes%2F7%2Fedit%3Ftab%3Dskills%26locale%3Den"
            ))
        );
        let session = session(&site, &response);
        assert_eq!(
            session.get("user_return_to"),
            Some(&Json::from("/resumes/7/edit?tab=skills&locale=en"))
        );
        assert_eq!(
            session.get("flash"),
            Some(
                &json!({"discard": [], "flashes": {"alert": site.views.text("en", LOGIN_REQUIRED).expect("text")}})
            )
        );
        // `?locale=en` is a choice: `switch_locale` saves it.
        assert!(
            response
                .headers()
                .get_all(header::SET_COOKIE)
                .iter()
                .any(|v| v.to_str().is_ok_and(|v| v.starts_with("locale=en")))
        );
    }

    #[test]
    fn a_head_stores_no_return_path() {
        let site = site();
        let mut req = get("/credits", &[]);
        *req.method_mut() = Method::HEAD;
        let response = answer_with(&site, &req).expect("answered");
        assert_eq!(response.status(), StatusCode::FOUND);
        assert!(!session(&site, &response).contains_key("user_return_to"));
    }

    #[test]
    fn answers_json_with_a_401() {
        let site = site();
        for req in [
            get("/api/translation_limit", &[("accept", "application/json")]),
            get("/cv_generations/count.json", &[]),
        ] {
            let response = answer_with(&site, &req).expect("answered");
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(
                response.headers().get(header::CONTENT_TYPE),
                Some(&HeaderValue::from_static("application/json; charset=utf-8"))
            );
        }
    }

    #[test]
    fn leaves_the_rest_to_rails() {
        let site = site();
        // Not behind `authenticate_user!`, not a GET, XHR, remember-me.
        assert!(answer_with(&site, &get("/login", &[])).is_none());
        assert!(answer_with(&site, &get("/", &[])).is_none());
        let mut post = get("/resumes", &[]);
        *post.method_mut() = Method::POST;
        assert!(answer_with(&site, &post).is_none());
        assert!(
            answer_with(
                &site,
                &get("/resumes", &[("x-requested-with", "XMLHttpRequest")])
            )
            .is_none()
        );
        assert!(
            answer_with(
                &site,
                &get("/resumes", &[("cookie", "remember_user_token=x")])
            )
            .is_none()
        );
        // A signed-in session is the units'.
        let mut signed_in = serde_json::Map::new();
        signed_in.insert("session_id".into(), Json::from("abc"));
        signed_in.insert(WARDEN_USER_KEY.into(), json!([[1], "salt"]));
        let cookie = site
            .keys()
            .session_set_cookie(&signed_in, SystemTime::now());
        let pair = cookie.split(';').next().expect("pair").to_string();
        assert!(answer_with(&site, &get("/resumes", &[("cookie", &pair)])).is_none());
    }

    #[test]
    fn an_unreadable_session_is_an_empty_one() {
        let site = site();
        let response = answer_with(
            &site,
            &get(
                "/coach",
                &[("cookie", &format!("{SESSION_COOKIE}=garbage; locale=ar"))],
            ),
        )
        .expect("answered");
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            session(&site, &response).get("user_return_to"),
            Some(&Json::from("/coach"))
        );
    }
}
