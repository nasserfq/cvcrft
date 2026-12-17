//! `PATCH /locale/:locale`: LocalesController#update, the header's language switch
//! (`button_to locale_path(target), method: :patch`: a POST with `_method=patch` and the form's
//! `authenticity_token`), for anyone.
//!
//! In Rails' order: the forgery check (Rails answers a failure), `allow_browser`, `switch_locale`
//! with the route's `params[:locale]` (`persist_locale_preference`: the cookie, and for a signed-in
//! user whose saved locale differs, `update_column(:locale)`, which leaves `updated_at` alone), the
//! action (the cookie set again, whether or not it changed, and `current_user.update(locale:)`,
//! which then has nothing to save), and `redirect_back(fallback_location: root_path)`: the
//! `Referer` when it is on the request's host, else `/`. The session cookie is written back.
//!
//! Rails keeps: a locale other than `ar` and `en` (the cookie and user's then decide), any query,
//! any body key but `_method` and `authenticity_token`, a direct PATCH, bodies over 4 KB or of
//! unknown length, `X-HTTP-Method-Override`, a session Rust cannot read, a stale user, a flash,
//! remember-me, a `Referer` Rust does not read as Ruby's `URI` does, browsers `allow_browser`
//! refuses.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, header};
use axum::response::Response;

use super::Account;
use crate::headers;
use crate::original::{self, Original};
use crate::rails_session::{self, WardenUser};
use crate::units::buy::back_location;
use crate::units::html::{self, Visit};

/// Kill switch: `RUST_ANYTHING_UNIT_LOCALE=original` leaves `/locale/:locale` to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_LOCALE";

pub const PATH: &str = "/locale/{locale}";

/// `LocalesController::AVAILABLE_LOCALES`.
const LOCALES: [&str; 2] = ["ar", "en"];

/// The largest form body Rust reads; the switch's is under 140 bytes.
const MAX_BODY: usize = 4096;

pub async fn serve(
    account: Arc<Account>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let length = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok());
    let readable = req.method() == Method::POST
        && !req.headers().contains_key(header::TRANSFER_ENCODING)
        && req.headers().get_all(header::CONTENT_LENGTH).iter().count() == 1
        && length.is_some_and(|n| n <= MAX_BODY);
    if !readable {
        return original::proxy(State(original), req).await;
    }
    let (parts, body) = req.into_parts();
    let Ok(body) = axum::body::to_bytes(body, MAX_BODY).await else {
        let mut response = Response::new(Body::empty());
        *response.status_mut() = axum::http::StatusCode::BAD_REQUEST;
        return response;
    };
    let req = Request::from_parts(parts, Body::from(body.clone()));
    let prepared = prepare(&account, &req, &body);
    if let Some((locale, visit, warden, location)) = prepared
        && let Some(response) = write(&account, locale, visit, warden, location).await
    {
        return response;
    }
    original::proxy(State(original), req).await
}

/// The locale the path names, when it is one Rails switches to.
fn route_locale(path: &str) -> Option<&'static str> {
    let locale = path.strip_prefix("/locale/")?;
    LOCALES.into_iter().find(|l| *l == locale)
}

/// What the request asks, read before anything is written: the locale, the visit, the session's
/// user and where `redirect_back` goes. `None` when Rails may answer otherwise.
fn prepare(
    account: &Account,
    req: &Request,
    body: &[u8],
) -> Option<(&'static str, Visit, Option<WardenUser>, String)> {
    let locale = route_locale(req.uri().path())?;
    if req.uri().query().is_some() {
        return None;
    }
    let token = form_token(req.headers(), body)?;
    let keys = account.site.keys();
    let (visit, warden): (Visit, Option<WardenUser>) = match Visit::read_signed_in_form(req, keys) {
        Some((visit, warden)) => (visit, Some(warden)),
        None => (Visit::read_anonymous_form(req, keys)?, None),
    };
    let base_url = html::base_url(req.headers())?;
    let origin = match one(req.headers(), header::ORIGIN)? {
        Some(origin) => Some(origin.to_str().ok()?.to_string()),
        None => None,
    };
    let csrf_header = match one(
        req.headers(),
        header::HeaderName::from_static("x-csrf-token"),
    )? {
        Some(token) => Some(token.to_str().ok()?.to_string()),
        None => None,
    };
    let verified = rails_session::verified_request(
        "PATCH",
        req.uri().path(),
        origin.as_deref(),
        &base_url,
        &[token.as_deref(), csrf_header.as_deref()],
        visit.real_token(),
    );
    if verified != Ok(true) {
        return None;
    }
    // Decided before the write: where `redirect_back` goes.
    let location = back_location(req.headers(), &base_url)?;
    Some((locale, visit, warden, location))
}

async fn write(
    account: &Account,
    locale: &'static str,
    mut visit: Visit,
    warden: Option<WardenUser>,
    location: String,
) -> Option<Response> {
    if let Some(warden) = warden {
        let user = account
            .db
            .session_user(&warden)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding the user: {why}"))
            .ok()??;
        if user.locale != locale {
            // `update_column(:locale, locale)`: no `updated_at`, no callbacks.
            let updated = sqlx::query("UPDATE users SET locale = $1 WHERE id = $2")
                .bind(locale)
                .bind(user.id)
                .execute(&account.writer)
                .await;
            if let Err(why) = updated {
                eprintln!(
                    "front door: {SWITCH}: saving user {}'s locale: {why}",
                    user.id
                );
                return None;
            }
        }
    }
    visit.choose_locale(locale);
    visit.redirect(&account.site, &location)
}

/// The switch's form as Rails reads it: `application/x-www-form-urlencoded` holding `_method`
/// (PATCH in any case) once and at most one `authenticity_token`, which is returned. `None` for
/// anything else.
fn form_token(headers: &HeaderMap, body: &[u8]) -> Option<Option<String>> {
    if headers.contains_key("x-http-method-override") {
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
    let (mut method, mut token) = (0, None);
    for part in text.split('&').filter(|part| !part.is_empty()) {
        let (key, value) = part.split_once('=')?;
        let value = String::from_utf8(headers::form_decode(value)?).ok()?;
        match key {
            "_method" if value.eq_ignore_ascii_case("patch") => method += 1,
            "authenticity_token" if token.is_none() => token = Some(value),
            _ => return None,
        }
    }
    (method == 1).then_some(token)
}

/// A header sent at most once: `Some(None)` when absent, `None` when repeated.
fn one(headers: &HeaderMap, name: header::HeaderName) -> Option<Option<&header::HeaderValue>> {
    let mut values = headers.get_all(name).iter();
    match (values.next(), values.next()) {
        (Some(_), Some(_)) => None,
        (value, _) => Some(value),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn form() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        headers
    }

    #[test]
    fn reads_the_switch_form() {
        assert_eq!(
            form_token(&form(), b"_method=patch&authenticity_token=a%2Bb"),
            Some(Some("a+b".into()))
        );
        assert_eq!(form_token(&form(), b"_method=PATCH"), Some(None));
        assert_eq!(form_token(&form(), b"authenticity_token=x"), None);
        assert_eq!(form_token(&form(), b"_method=patch&locale=en"), None);
        assert_eq!(form_token(&form(), b"_method=delete"), None);
        assert_eq!(form_token(&HeaderMap::new(), b"_method=patch"), None);
        assert_eq!(route_locale("/locale/en"), Some("en"));
        assert_eq!(route_locale("/locale/fr"), None);
        assert_eq!(route_locale("/locale/en.json"), None);
    }

    /// The Rails lines this unit copies: change them together.
    #[test]
    fn copies_what_rails_declares() {
        let root = std::path::Path::new(crate::original::ROOT);
        let read = |path: &str| std::fs::read_to_string(root.join(path)).expect("the Rails source");
        let controller = read("app/controllers/locales_controller.rb");
        for line in [
            "AVAILABLE_LOCALES = %w[ar en].freeze",
            "current_user.update(locale: locale)",
            "redirect_back(fallback_location: root_path)",
            "expires: 1.year.from_now,",
        ] {
            assert!(controller.contains(line), "locales_controller.rb: {line}");
        }
        let application = read("app/controllers/application_controller.rb");
        assert!(application.contains("current_user.update_column(:locale, locale)"));
        let routes = read("config/routes.rb");
        assert!(routes.contains("patch \"/locale/:locale\", to: \"locales#update\", as: :locale"));
    }
}
