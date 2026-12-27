//! `GET /privacy` and `GET /terms`: PagesController (app/views/pages, `layout false`) for a visitor
//! who is not signed in, with the session cookie, CSRF tokens, locale cookie and headers
//! ApplicationController and production add (`units::html`). Thruster, in front, gzips them and
//! adds `Vary` and `X-Cache` (the answer is `private`, so it never keeps it).
//!
//! Rails answers whatever `units::html::Visit` leaves to it (a signed-in or unreadable session, a
//! flash, other query keys, other methods, browsers `allow_browser` refuses) and any page that
//! fails to render. With no Rails behind the front door (`SEERA_ORIGINAL=none`),
//! `html::public::Door` answers those as Rails would: other methods get the routing 404.

#[cfg(test)]
use std::path::Path;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::response::Response;

use super::html::public::{Door, Entry, Viewer};
use super::html::{Site, Visit, Why};
use crate::original::{self, Original};

/// Kill switch: `RUST_ANYTHING_UNIT_PAGES=original` leaves `/privacy` and `/terms` to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_PAGES";

pub const PATHS: [&str; 2] = ["/privacy", "/terms"];

/// Rails' default `Cache-Control` for a page that sets none.
const CACHE_CONTROL: &str = "max-age=0, private, must-revalidate";

pub struct Pages {
    site: Arc<Site>,
    /// `PrivacyPolicy::VERSION`.
    policy_version: String,
    /// `PrivacyPolicy.last_updated.strftime("%d/%m/%Y")`.
    last_updated: String,
    /// What answers the visits Rails would take, when there is no Rails (`SEERA_ORIGINAL=none`).
    door: Option<Arc<Door>>,
}

impl Pages {
    /// `PrivacyPolicy::VERSION` as ported (`crate::ported`).
    pub fn load(site: Arc<Site>) -> Result<Self, String> {
        let policy_version = crate::ported::text("privacy_policy_version")?;
        policy_version_date(&policy_version)
            .ok_or_else(|| format!("privacy_policy_version {policy_version:?} is not a date"))?;
        let (year, rest) = policy_version.split_at(4);
        let (month, day) = (&rest[1..3], &rest[4..6]);
        let last_updated = format!("{day}/{month}/{year}");
        Ok(Self {
            site,
            policy_version,
            last_updated,
            door: None,
        })
    }

    /// Answers what Rails would take when no Rails is behind the front door.
    pub fn with_door(mut self, door: Option<Arc<Door>>) -> Self {
        self.door = door;
        self
    }

    fn template(path: &str) -> Option<&'static str> {
        match path {
            "/privacy" => Some("pages/privacy.html"),
            "/terms" => Some("pages/terms.html"),
            _ => None,
        }
    }

    fn page(&self) -> minijinja::Value {
        minijinja::context! {
            privacy_version => &self.policy_version,
            privacy_last_updated => &self.last_updated,
        }
    }

    /// The page, or `None` when Rails should answer.
    #[cfg(test)]
    pub fn answer(&self, req: &Request) -> Option<Response> {
        self.answer_why(req).ok()
    }

    /// The page, or why Rails should answer.
    fn answer_why(&self, req: &Request) -> Result<Response, Why> {
        let template = Self::template(req.uri().path()).ok_or("route")?;
        let visit = Visit::read_page(req, self.site.keys())?;
        let context = visit.context(self.page());
        let body = self
            .site
            .views
            .render(template, context)
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .map_err(|()| "render")?;
        visit
            .respond(&self.site, body, CACHE_CONTROL, true)
            .ok_or("render")
    }

    /// The page as Rails renders it whatever the request (`html::public`), with no Rails behind
    /// the front door.
    async fn lenient(&self, door: &Door, req: Request) -> Response {
        let get =
            req.method() == axum::http::Method::GET || req.method() == axum::http::Method::HEAD;
        let Some(template) = Self::template(req.uri().path()).filter(|_| get) else {
            return door.no_route(req).await;
        };
        let mut lenient = match door.read(&req) {
            Entry::Answer(response) => return response,
            Entry::Visit(lenient) => *lenient,
        };
        drop(req);
        let viewer = match door.sign_in(&mut lenient).await {
            Ok(viewer) => viewer,
            Err(response) => return response,
        };
        if let Some(response) = door.not_acceptable(&lenient) {
            return response;
        }
        let mut visit = lenient.visit;
        if let Err(response) = door.print_tokens(&mut visit) {
            return response;
        }
        let page =
            minijinja::value::merge_maps([Viewer::context(viewer.as_ref(), &visit), self.page()]);
        match self.site.views.render(template, visit.context(page)) {
            Ok(body) => door.respond(visit, body, CACHE_CONTROL, true),
            Err(why) => door.fail(&visit, &why),
        }
    }
}

pub async fn serve(pages: Arc<Pages>, State(original): State<Original>, req: Request) -> Response {
    match pages.answer_why(&req) {
        Ok(response) => response,
        Err(why) => match &pages.door {
            Some(door) => pages.lenient(door, req).await,
            None => original::declined("pages", why, State(original), req).await,
        },
    }
}

/// `PrivacyPolicy::VERSION` from app/models/privacy_policy.rb under the Rails root, for
/// `crate::ported`.
#[cfg(test)]
pub fn policy_version_from_ruby(root: &Path) -> Result<String, String> {
    let path = root.join("app/models/privacy_policy.rb");
    let source = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    policy_version(&source)
        .ok_or_else(|| format!("{}: no VERSION = \"YYYY-MM-DD\"", path.display()))
}

/// `VERSION = "YYYY-MM-DD"` (an ISO date, as `Date.iso8601` reads it).
#[cfg(test)]
fn policy_version(source: &str) -> Option<String> {
    let line = source
        .lines()
        .find_map(|line| line.trim().strip_prefix("VERSION = \""))?;
    policy_version_date(line.strip_suffix('"')?)
}

/// `version` when it is an ISO date (`YYYY-MM-DD`).
fn policy_version_date(version: &str) -> Option<String> {
    let b = version.as_bytes();
    let date = b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit());
    date.then(|| version.to_string())
}

/// A page Rust rendered, for `rust/fixtures`: its `Set-Cookie` lines and body.
#[cfg(test)]
pub fn render_for_fixtures(secret_key_base: &str, target: &str) -> (Vec<String>, String) {
    let pages = Pages::load(Arc::new(Site::for_tests(secret_key_base))).expect("the pages");
    let req = axum::http::Request::builder()
        .uri(target)
        .body(axum::body::Body::empty())
        .expect("a request");
    let response = pages.answer(&req).expect("an answer");
    let cookies = response
        .headers()
        .get_all(axum::http::header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().expect("text").to_string())
        .collect();
    let body = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("a runtime")
        .block_on(axum::body::to_bytes(response.into_body(), usize::MAX))
        .expect("the body");
    (cookies, String::from_utf8(body.to_vec()).expect("UTF-8"))
}

/// The `value` of `<... name="name" content|value="...">` in a page.
#[cfg(test)]
pub fn attribute_after(body: &str, marker: &str) -> String {
    let at = body.find(marker).unwrap_or_else(|| panic!("no {marker}")) + marker.len();
    body[at..].split('"').next().expect("a value").to_string()
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use axum::body::Body;
    use axum::http::{Method, StatusCode, header};
    use serde_json::Value as Json;

    use super::*;
    use crate::rails_session::{CSRF_SESSION_KEY, Keys, RealToken};

    const SECRET: &str = "pages-test-not-a-secret";

    fn pages() -> Pages {
        Pages::load(Arc::new(Site::for_tests(SECRET))).expect("pages")
    }

    fn request(method: Method, target: &str, headers: &[(&str, &str)]) -> Request {
        let mut builder = axum::http::Request::builder().method(method).uri(target);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder.body(Body::empty()).expect("a request")
    }

    #[tokio::test]
    async fn without_rails_answers_what_rails_would() {
        let site = Arc::new(Site::for_tests(SECRET));
        let door = Arc::new(crate::units::html::public::Door::for_tests(site.clone()));
        let pages = Arc::new(Pages::load(site).expect("pages").with_door(Some(door)));
        let answer = |method: Method, target: &str, headers: &[(&str, &str)]| {
            serve(
                pages.clone(),
                State(Original::none()),
                request(method, target, headers),
            )
        };
        // A rotated (legacy) session or an unreadable one is read or replaced, never handed over.
        let response = answer(
            Method::GET,
            "/terms?ref=x&page=1",
            &[
                ("x-requested-with", "XMLHttpRequest"),
                ("cookie", "_cvcraft_session=x"),
            ],
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let cookie = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|c| c.to_str().ok())
            .find(|c| c.starts_with("_cvcraft_session="))
            .expect("a new session")
            .to_string();
        assert!(session_of(&cookie).contains_key("session_id"));
        let response = answer(Method::DELETE, "/privacy", &[]).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let response = answer(Method::GET, "/privacy", &[("accept", "application/xml")]).await;
        assert_eq!(response.status(), StatusCode::NOT_ACCEPTABLE);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/xml; charset=utf-8"
        );
    }

    fn session_of(set_cookie: &str) -> serde_json::Map<String, Json> {
        let pair = set_cookie.split(';').next().expect("a pair");
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(header::COOKIE, pair.parse().expect("a header"));
        Keys::derive(SECRET)
            .read_session(&headers, SystemTime::now())
            .expect("a session Rails can read")
            .data
    }

    #[test]
    fn reads_the_policy_version() {
        assert_eq!(
            policy_version("module PrivacyPolicy\n  VERSION = \"2026-10-19\"\nend\n").as_deref(),
            Some("2026-10-19")
        );
        assert_eq!(policy_version("VERSION = \"soon\""), None);
        assert_eq!(pages().last_updated.len(), 10);
    }

    #[test]
    fn renders_privacy_with_a_new_session_and_tokens_it_accepts() {
        let (cookies, body) = render_for_fixtures(SECRET, "/privacy");
        assert!(
            body.starts_with("<!DOCTYPE html>\n<html lang=\"ar\" dir=\"rtl\">"),
            "{body}"
        );
        assert_eq!(cookies.len(), 1, "the session only: {cookies:?}");
        assert!(cookies[0].ends_with("; secure; httponly; samesite=lax"));
        let session = session_of(&cookies[0]);
        assert_eq!(session.len(), 2, "{session:?}");
        assert_eq!(session["session_id"].as_str().expect("an id").len(), 32);
        let real = RealToken::decode(session[CSRF_SESSION_KEY].as_str().expect("a token"))
            .expect("32 bytes");
        let meta = attribute_after(&body, "name=\"csrf-token\" content=\"");
        let form = attribute_after(&body, "name=\"authenticity_token\" value=\"");
        assert!(real.valid_authenticity_token(&meta, "/locale/en", "PATCH"));
        assert!(real.valid_authenticity_token(&form, "/locale/en", "PATCH"));
        assert!(!real.valid_authenticity_token(&form, "/locale/ar", "PATCH"));
        assert!(body.contains("<link rel=\"stylesheet\" href=\"/assets/application-0123abcd.css\" data-turbo-track=\"reload\" />"));
    }

    #[test]
    fn renders_terms_in_the_visitors_language() {
        let (_, ar) = render_for_fixtures(SECRET, "/terms");
        assert!(
            ar.starts_with("<!DOCTYPE html>\n<html lang=\"ar\" dir=\"rtl\">"),
            "{ar}"
        );
        assert!(ar.contains("<title>الشروط والأحكام — سيرة</title>"));
        assert!(ar.contains("<link rel=\"canonical\" href=\"https://cvcrft.com/terms\" />"));
        assert!(ar.contains("مسؤوليات المستخدم"));
        let (_, en) = render_for_fixtures(SECRET, "/terms?locale=en");
        assert!(
            en.starts_with("<!DOCTYPE html>\n<html lang=\"en\" dir=\"ltr\">"),
            "{en}"
        );
        assert!(en.contains("<title>Terms and Conditions — Seera AI</title>"));
        assert!(
            en.contains("<link rel=\"canonical\" href=\"https://cvcrft.com/terms?locale=en\" />")
        );
        assert!(en.contains("Limitation of liability"));
        assert!(en.contains(">Privacy Policy</a>"));
        assert!(!en.contains("مسؤوليات المستخدم"));
    }

    #[test]
    fn headers_as_rails_sends_them() {
        let response = pages()
            .answer(&request(Method::GET, "/terms?locale=en", &[]))
            .expect("an answer");
        assert_eq!(response.status(), StatusCode::OK);
        let h = response.headers();
        assert_eq!(h["content-type"], "text/html; charset=utf-8");
        assert_eq!(h["cache-control"], "max-age=0, private, must-revalidate");
        assert_eq!(
            h["link"],
            "</assets/application-0123abcd.css>; rel=preload; as=style; nopush"
        );
        assert!(h["etag"].to_str().expect("text").starts_with("W/\""));
        assert!(h.contains_key("content-security-policy") && h.contains_key("x-request-id"));
        let cookies: Vec<_> = h.get_all("set-cookie").iter().collect();
        assert_eq!(cookies.len(), 2);
        assert!(
            cookies[0]
                .to_str()
                .expect("text")
                .starts_with("locale=en; path=/; expires=")
        );
        assert!(
            cookies[1]
                .to_str()
                .expect("text")
                .starts_with("_cvcraft_session=")
        );
        let head = pages()
            .answer(&request(Method::HEAD, "/privacy", &[]))
            .expect("an answer");
        assert!(head.headers().contains_key("etag"));
    }

    #[test]
    fn keeps_an_anonymous_session() {
        let (cookies, _) = render_for_fixtures(SECRET, "/privacy");
        let pair = cookies[0].split(';').next().expect("a pair").to_string();
        let first = session_of(&cookies[0]);
        let again = pages()
            .answer(&request(
                Method::GET,
                "/privacy",
                &[("cookie", &format!("{pair}; locale=en"))],
            ))
            .expect("an answer");
        let line = again.headers()["set-cookie"]
            .to_str()
            .expect("text")
            .to_string();
        assert_eq!(session_of(&line), first, "same id and token, written again");
    }

    #[test]
    fn leaves_what_it_cannot_match_to_rails() {
        let pages = pages();
        let keys = Keys::derive(SECRET);
        let session = |data: Json| {
            let raw = keys.write_encrypted("_cvcraft_session", &data, None);
            format!("_cvcraft_session={}", crate::rails_session::escape(&raw))
        };
        let signed_in =
            session(serde_json::json!({"session_id": "a", "warden.user.user.key": [[1], "salt"]}));
        let flash = session(
            serde_json::json!({"session_id": "a", "flash": {"discard": [], "flashes": {"notice": "x"}}}),
        );
        let rails = |method: Method, target: &str, headers: &[(&str, &str)]| {
            pages.answer(&request(method, target, headers)).is_none()
        };
        assert!(rails(Method::POST, "/privacy", &[]));
        assert!(rails(Method::GET, "/privacy", &[("cookie", &signed_in)]));
        assert!(rails(Method::GET, "/privacy", &[("cookie", &flash)]));
        assert!(rails(
            Method::GET,
            "/privacy",
            &[("cookie", "_cvcraft_session=x")]
        ));
        assert!(rails(
            Method::GET,
            "/privacy",
            &[("cookie", "remember_user_token=x")]
        ));
        assert!(rails(Method::GET, "/privacy?format=json", &[]));
        assert!(rails(
            Method::GET,
            "/privacy",
            &[("accept", "application/json")]
        ));
        assert!(rails(
            Method::GET,
            "/privacy",
            &[("x-requested-with", "XMLHttpRequest")]
        ));
        assert!(rails(
            Method::GET,
            "/privacy",
            &[(
                "user-agent",
                "Mozilla/5.0 (Windows NT 10.0) Chrome/110.0.0.0 Safari/537.36"
            )]
        ));
        assert!(!rails(
            Method::GET,
            "/privacy",
            &[(
                "user-agent",
                "Mozilla/5.0 (Windows NT 10.0) Chrome/131.0.0.0 Safari/537.36"
            )]
        ));
        assert!(!rails(
            Method::GET,
            "/privacy?utm_source=x",
            &[("cookie", "_ga=1; locale=en")]
        ));
    }
}
