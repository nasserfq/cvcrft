//! `DELETE /auth/logout`: AuthController#logout for a signed-in user, as the header's `button_to`
//! sends it (a POST with `_method=delete`, which Rack::MethodOverride turns into a DELETE) or as a
//! plain DELETE. Rails skips the forgery check for this action, so the token is not read.
//!
//! What Rails does, and Rust with it: `authenticate_user!` finds the session's user (salt checked
//! against `users`, `PgUsers` read-only), `switch_locale` sets the locale cookie, `track_event` sends
//! `user_logged_out` with analytics consent (`effects::posthog`), `sign_out(current_user)` runs Warden's `logout(:user)` (the
//! session loses `warden.user.user.key` and keeps its id, CSRF token and the rest; Devise's
//! `forget_me!` writes nothing while `remember_created_at` is nil), then `redirect_to
//! root_path(signed_out: "true")`.
//!
//! With no Rails (`SEERA_ORIGINAL=none`): a session signed in by the remember-me cookie
//! (`crate::remember`), a user with `remember_created_at` set (`forget_me!`: the column cleared
//! with `updated_at`, and the cookie deleted when the request sent it), a flash, and a locale
//! saved on the user (`Visit::sign_in_as`).
//!
//! Rails keeps, while it is behind the front door: signed-out, stale, flashed or remember-me
//! sessions (`authenticate_user!`'s redirect, Devise's cookie), a user with `remember_created_at`
//! set, a locale Rails would save on the user, any body key but
//! `_method` and `authenticity_token`, other content types, bodies over 4 KB or of unknown
//! length, `X-HTTP-Method-Override`, XHR and browsers `allow_browser` refuses.

use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, header};
use axum::response::Response;

use super::html::{self, Site, Visit};
use crate::effects::posthog::{Analytics, RequestFacts};
use crate::headers;
use crate::original::{self, Original};
use crate::rails_session::{PgUsers, WardenUser, authenticatable_salt};

/// Kill switch: `RUST_ANYTHING_UNIT_LOGOUT=original` leaves `/auth/logout` to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_LOGOUT";

pub const PATH: &str = "/auth/logout";

/// The largest form body Rust reads; the logout form's is under 120 bytes.
const MAX_BODY: usize = 4096;

pub struct Logout {
    site: Arc<Site>,
    db: PgUsers,
}

/// The signed-in user as `logout` needs it.
struct User {
    locale: String,
    /// `remember_created_at IS NULL`: Devise's `forget_me!` then saves nothing.
    forgotten: bool,
}

impl Logout {
    pub fn new(site: Arc<Site>, db: PgUsers) -> Self {
        Self { site, db }
    }

    /// What `answer` needs from the request, read without borrowing it across an `await` (its
    /// body is not `Sync`): the visit, the session's user and where to redirect. `None` when Rails
    /// should answer. `body` is the request's whole body.
    fn read(&self, req: &Request, body: &[u8]) -> Option<(Visit, WardenUser, String, Analytics)> {
        if req.uri().path() != PATH {
            return None;
        }
        let no_original = super::not_found::no_original();
        let body_locale = form_locale(req.method(), req.headers(), body, no_original)?;
        let (mut visit, warden) = Visit::read_signed_in_form(req, self.site.keys())?;
        if let Some(locale) = body_locale {
            visit.take_param_locale(locale);
        }
        let base_url = html::base_url(req.headers())?;
        // `track_event("user_logged_out")` for a visitor who consented to analytics.
        let analytics = Analytics::read(&RequestFacts {
            headers: req.headers(),
            method: req.method().as_str(),
            path: req.uri().path(),
            query: req.uri().query(),
            base_url: &base_url,
            peer: req
                .extensions()
                .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
                .map(|info| info.0.ip()),
        });
        if analytics.unknown() {
            return None;
        }
        let location = format!("{base_url}/?signed_out=true");
        Some((visit, warden, location, analytics))
    }

    /// The redirect once the user is checked, or `None` when Rails should answer.
    async fn answer(
        &self,
        mut visit: Visit,
        warden: WardenUser,
        location: &str,
        analytics: &Analytics,
        remember_cookie_sent: bool,
    ) -> Option<Response> {
        let user = self
            .user(warden.id, &warden.salt)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .ok()??;
        // `forget_me!` saves the user when `remember_created_at` is set (with no Rails, here).
        if !user.forgotten && !super::not_found::no_original() {
            return None;
        }
        visit.sign_in_as(warden.id, &user.locale).await?;
        analytics.track(warden.id, "user_logged_out", serde_json::json!({}));
        if !user.forgotten {
            // `remember_created_at = nil` (`expire_all_remember_me_on_sign_out`), then
            // `save(validate: false)`: no callbacks on User, `updated_at` touched.
            sqlx::query(
                "UPDATE \"users\" SET \"remember_created_at\" = NULL, \"updated_at\" = $1::timestamp \
                 WHERE \"users\".\"id\" = $2",
            )
            .bind(super::writes::Stamp::now().column())
            .bind(warden.id)
            .execute(html::writer())
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: forget_me!: {why}"))
            .ok()?;
        }
        visit.sign_out();
        if remember_cookie_sent {
            // Devise's `forget_cookies`: `cookies.delete(remember_key)`.
            visit.forget_remember_cookie();
        }
        visit.redirect(&self.site, location)
    }

    /// Warden's `user(:user)` for the session's id and salt, with what logout reads.
    async fn user(&self, id: i64, salt: &str) -> Result<Option<User>, sqlx::Error> {
        let row: Option<(String, String, bool)> = sqlx::query_as(
            "SELECT encrypted_password, locale, remember_created_at IS NULL FROM users WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(self.db.pool())
        .await?;
        Ok(row
            .filter(|(password, _, _)| authenticatable_salt(password) == salt)
            .map(|(_, locale, forgotten)| User { locale, forgotten }))
    }
}

pub async fn serve(
    logout: Arc<Logout>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let length = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok());
    let readable = !req.headers().contains_key(header::TRANSFER_ENCODING)
        && req.headers().get_all(header::CONTENT_LENGTH).iter().count() <= 1
        && length.is_none_or(|n| n <= MAX_BODY);
    if !readable {
        return original::fallback("logout", "body", State(original), req).await;
    }
    let (parts, body) = req.into_parts();
    let body = match axum::body::to_bytes(body, MAX_BODY).await {
        Ok(body) => body,
        Err(_) => return cut_off(),
    };
    let req = Request::from_parts(parts, Body::from(body.clone()));
    if let Some((visit, warden, location, analytics)) = logout.read(&req, &body)
        && let Some(response) = logout
            .answer(
                visit,
                warden,
                &location,
                &analytics,
                req.extensions().get::<crate::remember::Sent>().is_some(),
            )
            .await
    {
        return response;
    }
    original::fallback("logout", "declined", State(original), req).await
}

/// The body was cut off while Rust read it (the client went away): nothing is left to forward.
fn cut_off() -> Response {
    let mut response = Response::new(Body::from(Bytes::new()));
    *response.status_mut() = axum::http::StatusCode::BAD_REQUEST;
    response
}

/// The request is the logout form as Rails reads it: a POST whose form body holds `_method`
/// (DELETE in any case) and at most an `authenticity_token`, each once, or a DELETE with no body.
#[cfg(test)]
fn form_ok(method: &Method, headers: &HeaderMap, body: &[u8]) -> bool {
    form_locale(method, headers, body, false).is_some()
}

/// `form_ok`, and the body's `locale` (`params[:locale]`, which `switch_locale` reads). With no
/// Rails behind the front door (`any_keys`), other plain keys are taken too: the action reads
/// none of them.
fn form_locale(
    method: &Method,
    headers: &HeaderMap,
    body: &[u8],
    any_keys: bool,
) -> Option<Option<String>> {
    if headers.contains_key("x-http-method-override") {
        return None;
    }
    if method == Method::DELETE {
        return (body.is_empty()
            && !headers.contains_key(header::CONTENT_TYPE)
            && !headers::has_body(headers))
        .then_some(None);
    }
    if method != Method::POST {
        return None;
    }
    let mut types = headers.get_all(header::CONTENT_TYPE).iter();
    let form_type = match (types.next(), types.next()) {
        (Some(value), None) => value.to_str().is_ok_and(|v| {
            let v = v.to_ascii_lowercase();
            v == "application/x-www-form-urlencoded"
                || v == "application/x-www-form-urlencoded; charset=utf-8"
        }),
        _ => false,
    };
    if !form_type {
        return None;
    }
    let text = std::str::from_utf8(body).ok()?;
    if text.contains([';', ' ', '#']) {
        return None;
    }
    let (mut method_override, mut token, mut locale) = (0, 0, None);
    for part in text.split('&').filter(|part| !part.is_empty()) {
        let (key, value) = part.split_once('=')?;
        let value = headers::form_decode(value).and_then(|v| String::from_utf8(v).ok())?;
        match key {
            "_method" if value.eq_ignore_ascii_case("delete") => method_override += 1,
            "authenticity_token" => token += 1,
            "locale" if any_keys => locale = Some(value),
            _ if any_keys
                && !key.is_empty()
                && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                && key != "_method"
                && key != "format" => {}
            _ => return None,
        }
    }
    (method_override == 1 && token <= 1).then_some(locale)
}

/// The redirect Rust gives a signed-in session, for `rust/fixtures`: the `Set-Cookie` lines
/// after `logout` with `cookie`, the user's row taken as given.
#[cfg(test)]
pub fn sign_out_for_fixtures(
    secret_key_base: &str,
    cookie: &str,
    user_locale: &str,
) -> (String, Vec<String>) {
    let site = Site::for_tests(secret_key_base);
    let req = axum::http::Request::builder()
        .method(Method::POST)
        .uri(PATH)
        .header(header::HOST, "example.test")
        .header(header::COOKIE, cookie)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::empty())
        .expect("a request");
    assert!(form_ok(
        req.method(),
        req.headers(),
        b"_method=delete&authenticity_token=x"
    ));
    let (mut visit, _) = Visit::read_signed_in_form(&req, site.keys()).expect("signed in");
    visit.sign_in(user_locale).expect("the user's locale");
    visit.sign_out();
    let response = visit
        .redirect(&site, "https://example.test/?signed_out=true")
        .expect("a redirect");
    let location = response.headers()[header::LOCATION]
        .to_str()
        .expect("text")
        .to_string();
    let cookies = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().expect("text").to_string())
        .collect();
    (location, cookies)
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use axum::http::StatusCode;
    use serde_json::{Value as Json, json};

    use super::*;
    use crate::rails_session::Keys;

    const SECRET: &str = "logout-test-not-a-secret";

    fn form_headers(content_type: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, content_type.parse().expect("a value"));
        headers
    }

    #[test]
    fn reads_the_form_as_rack_does_or_leaves_it() {
        let form = form_headers("application/x-www-form-urlencoded");
        let ok = |body: &str| form_ok(&Method::POST, &form, body.as_bytes());
        assert!(ok("_method=delete&authenticity_token=abc%2B"));
        assert!(ok("_method=DELETE"));
        assert!(ok("authenticity_token=x&_method=Delete"));
        assert!(!ok("_method=patch"));
        assert!(!ok("authenticity_token=x"));
        assert!(!ok("_method=delete&_method=delete"));
        assert!(!ok("_method=delete&locale=en"));
        assert!(!ok("_method=delete&user[email]=a"));
        assert!(!ok("_method"));
        assert!(!ok("_method=delete&authenticity_token=%zz"));
        assert!(form_ok(
            &Method::POST,
            &form_headers("application/x-www-form-urlencoded; charset=UTF-8"),
            b"_method=delete"
        ));
        assert!(!form_ok(
            &Method::POST,
            &form_headers("multipart/form-data; boundary=x"),
            b"_method=delete"
        ));
        assert!(!form_ok(
            &Method::POST,
            &HeaderMap::new(),
            b"_method=delete"
        ));
        let mut overridden = form.clone();
        overridden.insert("x-http-method-override", "DELETE".parse().expect("a value"));
        assert!(!form_ok(&Method::POST, &overridden, b"_method=delete"));
        assert!(form_ok(&Method::DELETE, &HeaderMap::new(), b""));
        assert!(!form_ok(&Method::DELETE, &form, b""));
        assert!(!form_ok(&Method::GET, &HeaderMap::new(), b""));
    }

    #[test]
    fn signs_out_keeping_the_rest_of_the_session() {
        let keys = Keys::derive(SECRET);
        let data = json!({
            "session_id": "abc",
            "warden.user.user.key": [[7], "$2a$04$abcdefghijklmnopqrstuv"],
            "_csrf_token": crate::rails_session::generate_csrf_token(),
            "user_return_to": "/resumes",
        });
        let raw = keys.write_encrypted("_cvcraft_session", &data, None);
        let cookie = format!(
            "_cvcraft_session={}; locale=en",
            crate::rails_session::escape(&raw)
        );
        let (location, cookies) = sign_out_for_fixtures(SECRET, &cookie, "en");
        assert_eq!(location, "https://example.test/?signed_out=true");
        assert_eq!(
            cookies.len(),
            1,
            "the locale cookie is already en: {cookies:?}"
        );
        let pair = cookies[0].split(';').next().expect("a pair");
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, pair.parse().expect("a header"));
        let session = keys
            .read_session(&headers, SystemTime::now())
            .expect("a session")
            .data;
        let keys: Vec<&String> = session.keys().collect();
        assert_eq!(keys, ["session_id", "_csrf_token", "user_return_to"]);
        assert_eq!(session["session_id"], Json::from("abc"));
    }

    #[test]
    fn redirect_headers_as_rails_sends_them() {
        let keys = Keys::derive(SECRET);
        let raw = keys.write_encrypted(
            "_cvcraft_session",
            &json!({"session_id": "abc", "warden.user.user.key": [[7], "$2a$04$abcdefghijklmnopqrstuv"]}),
            None,
        );
        let cookie = format!("_cvcraft_session={}", crate::rails_session::escape(&raw));
        let site = Site::for_tests(SECRET);
        let req = axum::http::Request::builder()
            .method(Method::DELETE)
            .uri(PATH)
            .header(header::COOKIE, cookie)
            .body(Body::empty())
            .expect("a request");
        let (mut visit, _) = Visit::read_signed_in_form(&req, site.keys()).expect("signed in");
        visit.sign_in("ar").expect("ar");
        visit.sign_out();
        let response = visit
            .redirect(&site, "https://example.test/?signed_out=true")
            .expect("a redirect");
        assert_eq!(response.status(), StatusCode::FOUND);
        let h = response.headers();
        assert_eq!(h["cache-control"], "no-cache");
        assert_eq!(h["content-type"], "text/html; charset=utf-8");
        assert!(!h.contains_key("etag") && !h.contains_key("vary"));
        let cookies: Vec<_> = h.get_all("set-cookie").iter().collect();
        assert_eq!(cookies.len(), 2, "locale=ar, then the session");
        assert!(cookies[0].to_str().expect("text").starts_with("locale=ar;"));
    }
}
