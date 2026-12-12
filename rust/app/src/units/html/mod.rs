//! What the HTML page units (pages, SEO, home) share: who may be served, the session and CSRF
//! tokens, the locale, and the headers around the page, as ApplicationController and production's
//! middleware give them to a visitor who is not signed in.
//!
//! A visit is served in Rust only when Rails is sure to give the same answer: GET or HEAD with no
//! body, a browser `allow_browser` lets through, an HTML `Accept`, no XHR, only the query keys
//! below, no remember-me cookie, and either no session or one Rust can read that holds nothing but
//! `session_id` and `_csrf_token` (no signed-in user, no flash, no return path). Everything else
//! goes to Rails, which is also the answer whenever a template cannot render.
//!
//! The page carries CSRF tokens, so Rails keeps the session: it writes `_cvcraft_session` on every
//! page (the cookie store commits a session it loaded, and `expire_after` rewrites the cookie),
//! with a new `_csrf_token` and `session_id` the first time. Rust writes the same cookie with
//! `rails_session`, from the same `SECRET_KEY_BASE`.

pub mod i18n;
pub mod views;

use std::path::Path;
use std::time::{Instant, SystemTime};

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use minijinja::Value;
use serde_json::{Map, Value as Json};
use sha2::{Digest, Sha256};

use crate::headers::{self, Rails};
use crate::rails_session::{self, CSRF_SESSION_KEY, Keys, RealToken, SESSION_COOKIE};
use views::Views;

/// Query keys a page may carry that Rails reads nowhere on these pages (campaign tags), besides
/// `locale`. Any other key, `format` and the route's own names included, goes to Rails.
const HARMLESS_QUERY: [&str; 3] = ["gclid", "fbclid", "ref"];

/// What every page unit loads at start.
pub struct Site {
    pub views: Views,
    rails: Rails,
    keys: Keys,
}

impl Site {
    /// From the Rails root and the environment Rails reads too (`SECRET_KEY_BASE`, the CSP and
    /// PostHog variables). An `Err` keeps the unit off.
    pub fn load(root: &Path) -> Result<Self, String> {
        Ok(Self {
            views: Views::load(root, |name| std::env::var(name).ok())?,
            rails: Rails::from_env()?,
            keys: Keys::from_env()?,
        })
    }

    #[cfg(test)]
    pub fn for_tests(secret_key_base: &str) -> Self {
        Self {
            views: Views::with_stylesheet(
                Path::new(crate::original::ROOT),
                |_| None,
                "/assets/application-0123abcd.css".into(),
            )
            .expect("views"),
            rails: Rails::with_env(|_| None).expect("headers"),
            keys: Keys::derive(secret_key_base),
        }
    }

    pub fn keys(&self) -> &Keys {
        &self.keys
    }
}

/// A request Rust may answer, read as Rails reads it.
pub struct Visit {
    started: Instant,
    now: SystemTime,
    head: bool,
    pub path: String,
    /// `I18n.locale` for the request.
    pub locale: &'static str,
    /// The `locale` cookie `switch_locale` sets, if any.
    set_locale: Option<String>,
    session: Map<String, Json>,
    real_token: RealToken,
    request_id: HeaderValue,
    if_none_match: Option<HeaderValue>,
    /// Rails answers `Vary: Accept` when it read the format from `Accept`.
    vary_accept: bool,
    /// HomeController's `edge_cacheable?`: no query, no session cookie, no locale cookie (`None`
    /// when Rust cannot tell).
    pub first_visit: Option<bool>,
    /// `request.session_options[:skip]`: the session cookie is not written.
    skip_session: bool,
}

impl Visit {
    /// The visit, or `None` when Rails should answer it.
    pub fn read(req: &Request, keys: &Keys) -> Option<Self> {
        let started = Instant::now();
        let now = SystemTime::now();
        let (method, headers) = (req.method(), req.headers());
        if !(method == Method::GET || method == Method::HEAD)
            || headers::has_body(headers)
            || headers::upgrades(headers)
            || !headers::browser_allowed(headers)
            || headers.contains_key("x-requested-with")
        {
            return None;
        }
        let vary_accept = html_accept(headers)?;
        let query = Query::read(req.uri().query())?;
        let cookies = Cookies::read(headers)?;
        if cookies.get("remember_user_token").is_some() {
            return None;
        }
        let mut session = match cookies.get(SESSION_COOKIE) {
            None => Map::new(),
            Some(raw) => {
                let raw = raw.as_deref()?;
                let read = keys.read_encrypted(SESSION_COOKIE, raw, now)?;
                match read.value {
                    Json::Object(data) if !read.rotated && anonymous(&data) => data,
                    _ => return None,
                }
            }
        };
        let real_token = RealToken::from_session(&mut session)?;
        let cookie_locale = cookies.get("locale").cloned().flatten();
        // `blank?` also counts Unicode spaces: a non-ASCII cookie leaves the question open.
        let first_visit = match cookie_locale.as_deref() {
            Some(locale) if !locale.is_ascii() => None,
            locale => Some(
                query.empty && cookies.get(SESSION_COOKIE).is_none() && locale.is_none_or(is_blank),
            ),
        };
        let locale = locale_for(query.locale.as_deref(), cookie_locale.as_deref());
        let set_locale = set_locale_cookie(
            cookie_locale.as_deref(),
            query.locale.as_deref(),
            locale,
            now,
        );
        let mut none_match = headers.get_all(header::IF_NONE_MATCH).iter();
        let if_none_match = match (none_match.next(), none_match.next()) {
            (Some(_), Some(_)) => return None,
            (tag, _) => tag.cloned(),
        };
        Some(Self {
            started,
            now,
            head: method == Method::HEAD,
            path: req.uri().path().to_string(),
            locale,
            set_locale,
            session,
            real_token,
            request_id: headers::request_id(headers)?,
            if_none_match,
            vary_accept,
            first_visit,
            skip_session: false,
        })
    }

    /// `request.session_options[:skip] = true`: the answer carries no session cookie.
    pub fn skip_session(&mut self) {
        self.skip_session = true;
    }

    /// What every template gets: the locale and direction, the CSRF tokens (the masked global one
    /// for `csrf_meta_tags` and the header's language switch form), the year and the path,
    /// merged with the page's own values.
    pub fn context(&self, page: Value) -> Value {
        let target = if self.locale == "ar" { "en" } else { "ar" };
        let year = headers::civil_from_days(headers::unix_seconds(self.now).div_euclid(86_400)).0;
        minijinja::context! {
            locale => self.locale,
            ar => self.locale == "ar",
            dir => if self.locale == "ar" { "rtl" } else { "ltr" },
            target_locale => target,
            csrf_token => self.real_token.form_authenticity_token(),
            locale_form_token => self.real_token.form_authenticity_token_for(
                &format!("/locale/{target}"),
                "patch",
                &self.path,
            ),
            year => year,
            request_path => self.path.clone(),
            ..page
        }
    }

    /// The page as Rails sends it: `Cache-Control`, a weak ETag of the body (Rack::ETag) and a 304
    /// for exactly that `If-None-Match` (Rack::ConditionalGet), the stylesheet's preload `Link`,
    /// the locale cookie then the session cookie, the controller's security headers, request id
    /// and runtime. HEAD gets the headers alone.
    pub fn respond(
        self,
        site: &Site,
        body: String,
        cache_control: &'static str,
        preload_link: bool,
    ) -> Option<Response> {
        let digest = Sha256::digest(body.as_bytes());
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        let etag = HeaderValue::from_str(&format!("W/\"{}\"", &hex[..32])).ok()?;
        let fresh = self
            .if_none_match
            .as_ref()
            .is_some_and(|tag| tag.as_bytes() == etag.as_bytes());
        let status = if fresh {
            StatusCode::NOT_MODIFIED
        } else {
            StatusCode::OK
        };
        let mut response = Response::new(if fresh || self.head {
            Body::empty()
        } else {
            Body::from(body)
        });
        *response.status_mut() = status;
        let out = response.headers_mut();
        if !fresh {
            out.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            );
        }
        out.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(cache_control),
        );
        out.insert(header::ETAG, etag);
        if self.vary_accept {
            out.insert(header::VARY, HeaderValue::from_static("Accept"));
        }
        if preload_link {
            out.insert(
                header::LINK,
                HeaderValue::from_str(&site.views.preload_link).ok()?,
            );
        }
        if let Some(cookie) = &self.set_locale {
            out.append(header::SET_COOKIE, HeaderValue::from_str(cookie).ok()?);
        }
        if let Some(session) = self.session_to_write().filter(|_| !self.skip_session) {
            let cookie = site.keys.session_set_cookie(&session, self.now);
            out.append(header::SET_COOKIE, HeaderValue::from_str(&cookie).ok()?);
        }
        site.rails.controller_headers(status, out);
        out.insert("x-request-id", self.request_id);
        out.insert("x-runtime", headers::runtime(self.started));
        Some(response)
    }

    /// The session as the cookie store writes it: with its `session_id`, a new one the first
    /// time (added last, as `write_session` does).
    fn session_to_write(&self) -> Option<Map<String, Json>> {
        let mut session = self.session.clone();
        if !session.contains_key("session_id") {
            session.insert(
                "session_id".into(),
                Json::String(rails_session::new_session_id()),
            );
        }
        Some(session)
    }
}

/// A session Rust may serve: nothing in it but the cookie store's `session_id` and a CSRF token,
/// so no Warden user, no flash and nothing a controller left for later.
fn anonymous(session: &Map<String, Json>) -> bool {
    session.iter().all(|(key, value)| match key.as_str() {
        "session_id" => value.as_str().is_some_and(|id| !id.is_empty()),
        CSRF_SESSION_KEY => value
            .as_str()
            .is_some_and(|t| RealToken::decode(t).is_some()),
        _ => false,
    })
}

/// `request.format` is HTML: `Some(vary)` when it is, `vary` true when Rails read it from
/// `Accept` (`should_apply_vary_header?`: exactly `text/html` or `*/*`), false for no `Accept` or
/// a browser's (`BROWSER_LIKE_ACCEPTS`, which Rails reads as HTML without a `Vary`). `None` for
/// any other `Accept`.
fn html_accept(headers: &HeaderMap) -> Option<bool> {
    let mut accepts = headers.get_all(header::ACCEPT).iter();
    let accept = match (accepts.next(), accepts.next()) {
        (None, _) => return Some(false),
        (Some(_), Some(_)) => return None,
        (Some(accept), None) => accept.to_str().ok()?,
    };
    if accept.is_empty() {
        return Some(false);
    }
    let browser_like = accept
        .split(',')
        .skip(1)
        .any(|part| part.trim_start_matches(' ').starts_with("*/*"))
        || accept
            .split(',')
            .rev()
            .skip(1)
            .any(|part| part.trim_end_matches(' ') == "*/*");
    if browser_like {
        Some(false)
    } else if accept == "text/html" || accept == "*/*" {
        Some(true)
    } else {
        None
    }
}

/// The query as ActionDispatch reads the parts the pages use.
struct Query {
    /// `params[:locale]`: the last one wins; `locale` without `=` is nil.
    locale: Option<String>,
    /// `request.query_parameters.empty?`.
    empty: bool,
}

impl Query {
    /// `None` when Rails might read it differently or read a key the page cares about: a key
    /// other than `locale`, `utm_*` and [`HARMLESS_QUERY`], a bracketed or empty key, a bad `%`,
    /// text that is not UTF-8, a `;`, a non-ASCII `locale`.
    fn read(query: Option<&str>) -> Option<Self> {
        let Some(query) = query else {
            return Some(Self {
                locale: None,
                empty: true,
            });
        };
        if query.contains([' ', ';', '#']) {
            return None;
        }
        let mut locale = None;
        let mut empty = true;
        for part in query.split('&').filter(|part| !part.is_empty()) {
            let (key, value) = match part.split_once('=') {
                Some((key, value)) => (key, Some(value)),
                None => (part, None),
            };
            let key = String::from_utf8(headers::form_decode(key)?).ok()?;
            let value = match value {
                Some(value) => Some(String::from_utf8(headers::form_decode(value)?).ok()?),
                None => None,
            };
            let harmless = HARMLESS_QUERY.contains(&key.as_str())
                || key.strip_prefix("utm_").is_some_and(|rest| {
                    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_lowercase())
                });
            if key == "locale" {
                if value.as_ref().is_some_and(|v| !v.is_ascii()) {
                    return None;
                }
                locale = Some(value);
            } else if !harmless {
                return None;
            }
            empty = false;
        }
        Some(Self {
            locale: locale.flatten(),
            empty,
        })
    }
}

/// The request's cookies as Rack parses them (`parse_cookies_header`: split on `;` and the
/// spaces after it, the first of a name wins, values form-decoded or kept as sent, a name with
/// no `=` has no value).
struct Cookies(Vec<(String, Option<String>)>);

impl Cookies {
    /// `None` for more than one `Cookie` header, which servers join in ways Rack may not split.
    fn read(headers: &HeaderMap) -> Option<Self> {
        let mut lines = headers.get_all(header::COOKIE).iter();
        let line = match (lines.next(), lines.next()) {
            (None, _) => return Some(Self(Vec::new())),
            (Some(_), Some(_)) => return None,
            (Some(line), None) => line.to_str().ok()?,
        };
        let mut cookies: Vec<(String, Option<String>)> = Vec::new();
        for (i, part) in line.split(';').enumerate() {
            let part = if i == 0 {
                part
            } else {
                part.trim_start_matches(' ')
            };
            if part.is_empty() {
                continue;
            }
            let (name, value) = match part.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (part, None),
            };
            if cookies.iter().any(|(n, _)| n == name) {
                continue;
            }
            let value = value.map(|value| {
                headers::form_decode(value)
                    .and_then(|bytes| String::from_utf8(bytes).ok())
                    .unwrap_or_else(|| value.to_string())
            });
            cookies.push((name.to_string(), value));
        }
        Some(Self(cookies))
    }

    fn get(&self, name: &str) -> Option<&Option<String>> {
        self.0.iter().find(|(n, _)| n == name).map(|(_, v)| v)
    }
}

fn is_blank(text: &str) -> bool {
    text.bytes().all(|b| b" \t\n\x0b\x0c\r".contains(&b))
}

/// `extract_locale` without a user: a valid parameter, else a valid cookie, else Arabic.
fn locale_for(param: Option<&str>, cookie: Option<&str>) -> &'static str {
    let valid = |locale: Option<&str>| i18n::LOCALES.into_iter().find(|l| Some(*l) == locale);
    valid(param).or(valid(cookie)).unwrap_or("ar")
}

/// `persist_locale_preference` without a user: the cookie is saved when a `locale` parameter was
/// given (not blank) and the cookie differs.
fn set_locale_cookie(
    cookie: Option<&str>,
    param: Option<&str>,
    locale: &str,
    now: SystemTime,
) -> Option<String> {
    if !param.is_some_and(|p| !is_blank(p)) || cookie == Some(locale) {
        return None;
    }
    let expires = headers::http_date(headers::a_year_after(now));
    Some(format!(
        "locale={locale}; path=/; expires={expires}; httponly; samesite=lax; secure"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.append(
                axum::http::HeaderName::from_bytes(name.as_bytes()).expect("a name"),
                HeaderValue::from_str(value).expect("a value"),
            );
        }
        headers
    }

    #[test]
    fn html_accept_headers() {
        let vary = |accept: &str| html_accept(&headers(&[("accept", accept)]));
        assert_eq!(html_accept(&HeaderMap::new()), Some(false));
        assert_eq!(
            vary("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"),
            Some(false)
        );
        assert_eq!(vary("*/*"), Some(true));
        assert_eq!(vary("text/html"), Some(true));
        assert_eq!(vary("application/json"), None);
        assert_eq!(vary("application/json, text/html"), None);
        assert_eq!(vary("text/plain"), None);
    }

    #[test]
    fn reads_the_query_as_rails_would_or_not_at_all() {
        let locale = |q: &str| Query::read(Some(q)).map(|q| q.locale);
        assert_eq!(locale("locale=en"), Some(Some("en".into())));
        assert_eq!(locale("locale=en&locale=ar"), Some(Some("ar".into())));
        assert_eq!(locale("utm_source=x&locale=en"), Some(Some("en".into())));
        assert_eq!(locale("gclid=1"), Some(None));
        assert_eq!(locale("job_slug=x"), None);
        assert_eq!(locale("format=json"), None);
        assert_eq!(locale("signed_out=true"), None);
        assert_eq!(locale("locale[]=en"), None);
        assert_eq!(locale("locale=%zz"), None);
        assert!(Query::read(None).expect("no query").empty);
        assert!(Query::read(Some("")).expect("empty").empty);
        assert!(!Query::read(Some("utm_source=x")).expect("a key").empty);
    }

    #[test]
    fn reads_cookies_as_rack_does() {
        let jar = Cookies::read(&headers(&[(
            "cookie",
            "_ga=1; locale=en;locale=ar; analytics_consent=granted; x",
        )]))
        .expect("one line");
        assert_eq!(jar.get("locale"), Some(&Some("en".into())));
        assert_eq!(jar.get("x"), Some(&None));
        assert_eq!(jar.get("_cvcraft_session"), None);
        assert!(Cookies::read(&headers(&[("cookie", "a=1"), ("cookie", "b=2")])).is_none());
    }

    #[test]
    fn locale_and_its_cookie_as_switch_locale_does() {
        let now = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_797_093_531);
        assert_eq!(locale_for(None, None), "ar");
        assert_eq!(locale_for(Some("fr"), Some("en")), "en");
        assert_eq!(locale_for(Some("ar"), Some("en")), "ar");
        let set = |cookie, param| {
            let locale = locale_for(param, cookie);
            set_locale_cookie(cookie, param, locale, now)
        };
        assert_eq!(
            set(None, Some("en")).as_deref(),
            Some(
                "locale=en; path=/; expires=Sun, 12 Dec 2027 16:38:51 GMT; httponly; samesite=lax; secure"
            )
        );
        assert_eq!(set(Some("en"), Some("en")), None);
        assert_eq!(set(Some("en"), None), None);
        assert_eq!(set(None, Some(" ")), None);
        assert!(set(Some("en"), Some("fr")).is_none());
        assert!(set(Some("fr"), Some("fr")).is_some());
    }

    #[test]
    fn only_anonymous_sessions() {
        let token = rails_session::generate_csrf_token();
        let ok = serde_json::json!({"session_id": "abc", "_csrf_token": token});
        assert!(anonymous(ok.as_object().expect("a map")));
        for bad in [
            serde_json::json!({"session_id": "abc", "warden.user.user.key": [[1], "salt"]}),
            serde_json::json!({"session_id": "abc", "flash": {"discard": [], "flashes": {"notice": "x"}}}),
            serde_json::json!({"session_id": "abc", "user_return_to": "/resumes"}),
            serde_json::json!({"_csrf_token": "not base64!"}),
        ] {
            assert!(!anonymous(bad.as_object().expect("a map")), "{bad}");
        }
    }
}
