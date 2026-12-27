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
    signed_out(
        site,
        headers,
        &read,
        &fullpath,
        method == Method::GET,
        json_path,
    )
}

/// `authenticate_user!`'s answer once Rust has read the visitor as signed out: `read` is the
/// request `Visit` reads (`rebuilt`), `fullpath` the request's own, `store` whether
/// `store_location_for_custom_auth` keeps it (a GET that is not XHR), `json` a JSON path (or an
/// XHR, which also gets the JSON answer).
fn signed_out(
    site: &Site,
    headers: &axum::http::HeaderMap,
    read: &Request,
    fullpath: &str,
    store: bool,
    json_path: bool,
) -> Option<Response> {
    let json_visit = if json_path {
        Some(Visit::read_anonymous_json(read, site.keys(), true, &[])?)
    } else {
        Visit::read_anonymous_json(read, site.keys(), false, &[])
    };
    if let Some(visit) = json_visit {
        let text = site.views.text(visit.locale, LOGIN_REQUIRED).ok()?;
        let body = rails_session::as_json_encode(&json!({
            "error": text,
            "authenticated": false,
        }));
        return visit.respond_json_status(site, body, StatusCode::UNAUTHORIZED);
    }
    let (mut visit, _flash) = Visit::read_flashed(read, site.keys(), &[])?;
    let text = site.views.text(visit.locale, LOGIN_REQUIRED).ok()?;
    if store {
        visit.put("user_return_to", Json::String(fullpath.to_string()));
    }
    visit.set_flash("alert", text);
    let base_url = html::base_url(headers)?;
    let location = format!("{base_url}/login?return_to={}", cgi_escape(fullpath));
    visit.redirect(site, &location)
}

/// The routes `WRITE_ROUTES` lists whose controller does not run `authenticate_user!` first
/// (`AuthController` but `logout`, `LocalesController`, `TestLoginsController`).
const OPEN_WRITES: &[&str] = &["/auth/send_otp", "/auth/verify_otp", "/test-login"];

/// With no Rails behind the front door (`SEERA_ORIGINAL=none`), what `answer` leaves to Rails on
/// a route behind `authenticate_user!`, answered as Rails does:
///
/// - a session naming a user Warden cannot find (gone, or a stale salt): `SessionSerializer#fetch`
///   deletes the key, and the visit goes on signed out;
/// - an XHR (`request.xhr?`): the JSON 401, and no return path stored;
/// - a write (`forgery_passed`: a route of `writes::WRITE_ROUTES` whose forgery check passed, or
///   the sign-out, which skips it), with the method Rack::MethodOverride gives it: no return path
///   stored (`request.get?` is false), and the `locale` parameter read from the body too.
///
/// `None` when the session's user is found (the units answer a signed-in visitor), a
/// remember-me cookie may sign someone in, or the request is not one Rust reads as Rails would.
pub async fn answer_without_rails(
    sent: &crate::units::writes::Sent,
    forgery_passed: bool,
) -> Option<Response> {
    if !crate::units::not_found::no_original() {
        return None;
    }
    let site = SITE.get()?.as_ref()?;
    let parts = &sent.parts;
    let headers = &parts.headers;
    let path = parts.uri.path();
    let xhr = headers.contains_key("x-requested-with");
    let (route_path, json_path) = route(path)?;
    let mut locale = None;
    let get = if parts.method == Method::GET || parts.method == Method::HEAD {
        if !ROUTES.iter().any(|pattern| matches(pattern, route_path)) {
            return None;
        }
        parts.method == Method::GET
    } else {
        let (method, params) = crate::units::writes::read_params(sent)?;
        let logout = method == Method::DELETE && route_path == crate::units::logout::PATH;
        if !(logout || forgery_passed && !OPEN_WRITES.contains(&route_path)) {
            return None;
        }
        locale = match params.get("locale") {
            None => None,
            Some(Json::String(locale)) => Some(locale.clone()),
            Some(_) => return None,
        };
        false
    };
    if has_cookie(headers, "remember_user_token") {
        return None;
    }
    // The session as the cookie store loads it: one that does not decrypt is an empty one.
    let now = SystemTime::now();
    let mut session = match rails_session::request_cookie(headers, SESSION_COOKIE) {
        None => None,
        Some(raw) => match site.keys().read_encrypted(SESSION_COOKIE, &raw, now) {
            None => Some(serde_json::Map::new()),
            Some(read) => Some(match read.value {
                Json::Object(session) => session,
                _ => return None,
            }),
        },
    };
    // A session with no `session_id` is one the cookie store does not load (`session_exists?`
    // is false): an empty session, whatever it holds.
    let had_user = session
        .as_ref()
        .is_some_and(|data| data.contains_key(WARDEN_USER_KEY));
    if let Some(data) = session.as_mut()
        && !data.contains_key("session_id")
    {
        data.clear();
    }
    if let Some(data) = session.as_mut()
        && data.contains_key(WARDEN_USER_KEY)
    {
        let warden = rails_session::WardenUser::from_session(data)?;
        match users().session_user(&warden).await {
            Ok(None) => {
                data.shift_remove(WARDEN_USER_KEY);
            }
            Ok(Some(_)) => return None,
            Err(why) => {
                eprintln!("front door: {SWITCH}: finding the session's user: {why}");
                return None;
            }
        }
    } else if get && !xhr && !had_user {
        // `answer` serves a signed-out GET already; what it declined stays declined.
        return None;
    }
    let read = rebuilt_as(parts, session.as_ref(), locale.as_deref(), site, now)?;
    let fullpath = original_fullpath(&parts.uri);
    signed_out(
        site,
        headers,
        &read,
        &fullpath,
        get && !xhr,
        json_path || xhr,
    )
}

/// The read-only pool `answer_without_rails` finds the session's user with.
fn users() -> &'static rails_session::PgUsers {
    static USERS: OnceLock<rails_session::PgUsers> = OnceLock::new();
    USERS.get_or_init(rails_session::PgUsers::from_env)
}

/// The request `Visit` reads for `answer_without_rails`: a GET (HEAD stays HEAD) of the path with
/// only the `locale` parameter (the query's, else `body_locale`), no body, no XHR, and the
/// session cookie written again from `session` (left out for none).
fn rebuilt_as(
    parts: &axum::http::request::Parts,
    session: Option<&serde_json::Map<String, Json>>,
    body_locale: Option<&str>,
    site: &Site,
    now: SystemTime,
) -> Option<Request> {
    let mut locale: Vec<String> = parts
        .uri
        .query()
        .unwrap_or("")
        .split(['&', ';'])
        .filter(|pair| pair.split('=').next() == Some("locale"))
        .map(str::to_string)
        .collect();
    if locale.is_empty()
        && let Some(body_locale) = body_locale
    {
        locale.push(format!(
            "locale={}",
            crate::units::writes::cgi_escape(body_locale)
        ));
    }
    let target = if locale.is_empty() {
        parts.uri.path().to_string()
    } else {
        format!("{}?{}", parts.uri.path(), locale.join("&"))
    };
    let method = if parts.method == Method::HEAD {
        Method::HEAD
    } else {
        Method::GET
    };
    let mut builder = Request::builder()
        .method(method)
        .uri(target.parse::<Uri>().ok()?);
    for (name, value) in &parts.headers {
        if name == header::COOKIE
            || name == header::CONTENT_TYPE
            || name == header::CONTENT_LENGTH
            || name == header::TRANSFER_ENCODING
            || name.as_str() == "x-requested-with"
        {
            continue;
        }
        builder = builder.header(name, value);
    }
    let mut cookies: Vec<String> = parts
        .headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .map(str::trim)
        .filter(|pair| !pair.is_empty() && pair.split('=').next() != Some(SESSION_COOKIE))
        .map(str::to_string)
        .collect();
    if let Some(session) = session
        && !session.is_empty()
    {
        let raw = site.keys().write_encrypted(
            SESSION_COOKIE,
            &Json::Object(session.clone()),
            Some(now + std::time::Duration::from_secs(3600)),
        );
        cookies.push(format!("{SESSION_COOKIE}={}", rails_session::escape(&raw)));
    }
    if !cookies.is_empty() {
        builder = builder.header(header::COOKIE, cookies.join("; "));
    }
    builder.body(axum::body::Body::empty()).ok()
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
