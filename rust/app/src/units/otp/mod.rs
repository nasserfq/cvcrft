//! The email code's two POSTs, AuthController#send_otp and #verify_otp
//! (packs/accounts/app/controllers/auth_controller.rb), for a visitor who is not signed in, with
//! every effect Rails has: the `rate_limit` counters in Solid Cache (`effects::solid_cache`), the
//! code's row (`otp_verifications`), `SendOtpEmailJob` in Sidekiq (`effects::sidekiq`, so Rails'
//! worker sends the bilingual mail), the user and their consent (`users`), Devise's sign-in on
//! the session, the flash and the redirect.
//!
//! What both share: who Rust serves (`Visit::read_anonymous_form`: a POST of the login page's
//! forms, not signed in, no flash, no remember-me cookie, a browser `allow_browser` lets through),
//! the form body as Rack reads it, the forgery check (`verified_request?`, which Rails runs first
//! and whose failure Rails answers itself), `request.remote_ip`, Ruby's `strip`/`downcase` on the
//! email, `URI::MailTo::EMAIL_REGEXP`, `login_path(...)`'s query and the flash texts.
//!
//! Everything that sends a request to Rails is decided before the first write; once a counter is
//! written, Rust answers, as Rails' own `rescue` would for a failure after it.

pub mod send;
pub mod verify;

use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Request};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;

use super::html::{self, Site, Visit};
use crate::effects::pg::Databases;
use crate::effects::posthog::{Analytics, RequestFacts};
use crate::effects::sentry::{Sentry, cgi_escape};
use crate::effects::sidekiq::Redis;
use crate::rails_session::{Keys, verified_request};

/// The largest body Rust reads, as `writes::read` does: the login forms post well under 1 KB,
/// but a pasted novel in a field is still read and answered as the action answers it.
const MAX_BODY: usize = crate::units::writes::MAX_BODY;

/// `Rails.env`, the cache's namespace (config/cache.yml) and Sentry's environment.
const RAILS_ENV: &str = "production";

/// The flash texts the two actions set, read at start for both locales.
const TEXTS: [&str; 11] = [
    "ux_i18n.auth.too_many_attempts",
    "ux_i18n.auth.page_expired",
    "ux_i18n.auth.code_recently_sent",
    "ux_i18n.auth.invalid_email",
    "pdpl_consent.required",
    "ux_i18n.auth.code_sent",
    "ux_i18n.auth.code_send_failed",
    "ux_i18n.auth.email_and_code_required",
    "ux_i18n.auth.invalid_code",
    "ux_i18n.auth.signed_in",
    "ux_i18n.auth.sign_in_failed",
];

/// What both units load at start.
pub struct Otp {
    site: Arc<Site>,
    db: Databases,
    redis: Redis,
    sentry: Sentry,
    /// `PrivacyPolicy::VERSION` (app/models/privacy_policy.rb).
    privacy_policy_version: String,
    /// public/500.html, what Rails sends when the action raises.
    error_page: Bytes,
}

impl Otp {
    /// `Err` (the units stay off) when Rails would not run as this port assumes: another
    /// `RAILS_ENV` (another cache store), a Redis URL Rust does not speak, a Sentry setup Rust
    /// does not read as `Sentry.init` does (`effects::sentry`), a missing text or policy version.
    pub fn load(
        root: &Path,
        site: Arc<Site>,
        db: Databases,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, String> {
        let rails_env = env("RAILS_ENV").unwrap_or_default();
        if rails_env != RAILS_ENV {
            return Err(format!(
                "RAILS_ENV is {rails_env:?}: the rate limits count in production's Solid Cache"
            ));
        }
        let redis = Redis::from_env(&env)?;
        let sentry = Sentry::from_env(&env)?;
        for locale in ["ar", "en"] {
            for key in TEXTS.iter().chain(&["social_auth.default_name"]) {
                site.views.text(locale, key)?;
            }
        }
        let privacy_policy_version = privacy_policy_version()?;
        let path = root.join("public/500.html");
        let error_page = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Self {
            site,
            db,
            redis,
            sentry,
            privacy_policy_version,
            error_page: Bytes::from(error_page),
        })
    }

    /// `t(key)` in the request's locale (checked at start).
    fn text(&self, locale: &str, key: &str) -> String {
        self.site.views.text(locale, key).unwrap_or_default()
    }

    /// An exception the action does not rescue (a database error while checking the code):
    /// Rails' 500 page, no cookie, as ShowExceptions sends it.
    fn server_error(&self, visit: &Visit) -> Response {
        html::public_exception(
            StatusCode::INTERNAL_SERVER_ERROR,
            &self.error_page,
            false,
            Some(visit.request_id()),
            visit.started(),
        )
    }

    /// AuthController's `rescue_from ActionController::InvalidAuthenticityToken` (a login page
    /// left open, its form token stale), with no Rails behind the front door: the "page expired"
    /// alert and `/login`, in `extract_locale`'s language, no locale cookie (`switch_locale` has
    /// not run), for a visitor signed in or not. `None` for a post that passes the check or that Rust does not read.
    pub(crate) fn page_expired(
        &self,
        req: &Request,
        body: &[u8],
        path: &str,
        fields: &[&'static str],
    ) -> Option<Response> {
        // A signed-in visitor's stale form too: the rescue runs before anything reads the user.
        let (mut visit, base) = Posted::forgery(
            req,
            body,
            path,
            fields,
            &self.site,
            Visit::read_anonymous_form,
        )
        .or_else(|| {
            Posted::forgery(
                req,
                body,
                path,
                fields,
                &self.site,
                Visit::read_signed_in_form_flashed,
            )
        })?;
        visit.without_locale_cookie();
        self.redirect(visit, &base, "alert", "ux_i18n.auth.page_expired", "/login")
    }

    /// `flash[kind] = t(key)`, then `redirect_to` `path` on the request's host.
    fn redirect(
        &self,
        mut visit: Visit,
        base: &str,
        kind: &'static str,
        key: &str,
        path: &str,
    ) -> Option<Response> {
        let text = self.text(visit.locale, key);
        visit.set_flash(kind, text);
        visit.redirect(&self.site, &format!("{base}{path}"))
    }
}

/// A login form post Rust does not read as Rails does (a body that is not the plain form, a
/// session or visitor address it cannot read) that `original::before_any_unit` does not answer
/// either (an old browser's 406, a forgery's 422): back to the login page,
/// never a decline, and Sentry hears of it (`unit`, no params).
pub(crate) async fn unread(unit: &'static str, req: Request) -> Response {
    let req = match crate::original::before_any_unit(req).await {
        crate::original::Before::Answered(response) => return response,
        crate::original::Before::Unanswered(req) => req,
    };
    crate::original::report_error(unit, "unread-form");
    let base = html::base_url(req.headers()).unwrap_or_default();
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::FOUND;
    if let Ok(location) = header::HeaderValue::from_str(&format!("{base}/login")) {
        response.headers_mut().insert(header::LOCATION, location);
    }
    response
}

/// `PrivacyPolicy::VERSION`, which `record_privacy_consent!` stores, as ported (`crate::ported`).
pub(crate) fn privacy_policy_version() -> Result<String, String> {
    crate::ported::text("privacy_policy_version")
}

/// Why `Posted::read_checked` does not read a post: the forgery check refuses it (the visit and
/// `request.base_url`), or `None`, Rust does not read it as Rails does.
type Refused = Option<Box<(Visit, String)>>;

/// A POST of one of the login forms as Rails reads it, checked as far as Rails would before the
/// action: the visit, the form's fields, the request's base URL and `request.remote_ip`.
pub(crate) struct Posted {
    pub(crate) visit: Visit,
    pub(crate) form: Vec<(&'static str, String)>,
    pub(crate) base: String,
    pub(crate) remote_ip: String,
    /// `analytics_consent?` and what `track_event` sends (`verify_otp` signs in and tracks).
    pub(crate) analytics: Analytics,
}

impl Posted {
    /// `None` when Rails should answer: anything `Visit::read_anonymous_form` refuses, a body
    /// that is not a plain form of the `fields` (each at most once), a failed forgery check, a
    /// visitor address Rust cannot read.
    fn read(
        req: &Request,
        body: &[u8],
        path: &str,
        fields: &[&'static str],
        site: &Site,
    ) -> Option<Self> {
        // Every answer of the email code's actions sets a flash, which replaces one the session
        // holds: such a session is read too.
        Self::read_with(req, body, path, fields, site, Visit::read_flashed_form)
    }

    /// `read` with another reader of the visit (`Visit::read_social_form`).
    pub(crate) fn read_with(
        req: &Request,
        body: &[u8],
        path: &str,
        fields: &[&'static str],
        site: &Site,
        read_visit: fn(&Request, &Keys) -> Option<Visit>,
    ) -> Option<Self> {
        Self::read_checked(req, body, path, fields, site, read_visit).ok()
    }

    /// A post the forgery check refuses (`ActionController::InvalidAuthenticityToken`), as far as
    /// Rust reads it as Rails does: the visit, its CSRF token made and stored when the session has
    /// none (`real_csrf_token`, as the check does), and `request.base_url`. `None` for a post that
    /// passes the check, or one Rust does not read.
    pub(crate) fn forgery(
        req: &Request,
        body: &[u8],
        path: &str,
        fields: &[&'static str],
        site: &Site,
        read_visit: fn(&Request, &Keys) -> Option<Visit>,
    ) -> Option<(Visit, String)> {
        let (mut visit, base) = *Self::read_checked(req, body, path, fields, site, read_visit)
            .err()
            .flatten()?;
        visit.print_tokens()?;
        Some((visit, base))
    }

    /// `read_with`, telling a forgery (`Err(Some(..))`: the visit and base URL) from a post Rust
    /// does not read (`Err(None)`).
    fn read_checked(
        req: &Request,
        body: &[u8],
        path: &str,
        fields: &[&'static str],
        site: &Site,
        read_visit: fn(&Request, &Keys) -> Option<Visit>,
    ) -> Result<Self, Refused> {
        Self::read_steps(req, body, path, fields, site, read_visit).unwrap_or(Err(None))
    }

    fn read_steps(
        req: &Request,
        body: &[u8],
        path: &str,
        fields: &[&'static str],
        site: &Site,
        read_visit: fn(&Request, &Keys) -> Option<Visit>,
    ) -> Option<Result<Self, Refused>> {
        let headers = req.headers();
        if req.uri().path() != path || headers.contains_key("x-http-method-override") {
            return None;
        }
        // Other plain keys are ignored as Rails ignores them.
        let form = read_form_with(headers, body, fields, true)?;
        let visit = read_visit(req, site.keys())?;
        let base = html::base_url(headers)?;
        let mut origins = headers.get_all(header::ORIGIN).iter();
        let origin = match (origins.next(), origins.next()) {
            (None, _) => None,
            (Some(origin), None) => Some(origin.to_str().ok()?),
            (Some(_), Some(_)) => return None,
        };
        let mut header_tokens = headers.get_all("x-csrf-token").iter();
        let header_token = match (header_tokens.next(), header_tokens.next()) {
            (None, _) => None,
            (Some(token), None) => Some(token.to_str().ok()?),
            (Some(_), Some(_)) => return None,
        };
        let body_token = field(&form, "authenticity_token");
        let verified = verified_request(
            "POST",
            path,
            origin,
            &base,
            &[body_token, header_token],
            visit.real_token(),
        )
        .ok()?;
        if !verified {
            return Some(Err(Some(Box::new((visit, base)))));
        }
        let peer = req
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|info| info.0.ip());
        let remote_ip = remote_ip(headers, peer)?;
        let analytics = Analytics::read(&RequestFacts {
            headers,
            method: req.method().as_str(),
            path: req.uri().path(),
            query: req.uri().query(),
            base_url: &base,
            peer,
        });
        Some(Ok(Self {
            visit,
            form,
            base,
            remote_ip,
            analytics,
        }))
    }

    /// `params[name]`: `None` when the form has no such field.
    pub(crate) fn param(&self, name: &str) -> Option<&str> {
        field(&self.form, name)
    }
}

fn remote_ip(headers: &HeaderMap, peer: Option<IpAddr>) -> Option<String> {
    crate::effects::remote_ip::remote_ip(headers, peer)
}

fn field<'a>(form: &'a [(&'static str, String)], name: &str) -> Option<&'a str> {
    form.iter()
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value.as_str())
}

/// The body as Rack's form parser reads it, for a form of `fields` only: a POST of
/// `application/x-www-form-urlencoded` (any parameters, `writes::media_type`), `key=value` pairs joined with `&`,
/// each key one of `fields` written plainly and at most once, each value valid UTF-8 once
/// decoded. `None` for anything else (Rails reads more shapes, or answers 400).
pub(crate) fn read_form(
    headers: &HeaderMap,
    body: &[u8],
    fields: &[&'static str],
) -> Option<Vec<(&'static str, String)>> {
    read_form_with(headers, body, fields, false)
}

/// `read_form`, and with `others` any other plain key the action never reads (`commit=Send`, a
/// submit button's name) skipped, as Rails ignores it: a key not written plainly (`%`, brackets),
/// or one Rails reads before the action (`_method`, `format`, `locale`), is still `None`.
fn read_form_with(
    headers: &HeaderMap,
    body: &[u8],
    fields: &[&'static str],
    others: bool,
) -> Option<Vec<(&'static str, String)>> {
    if crate::units::writes::media_type(headers).as_deref()
        != Some("application/x-www-form-urlencoded")
    {
        return None;
    }
    let text = std::str::from_utf8(body).ok()?;
    if text.contains([';', ' ', '#']) {
        return None;
    }
    let mut form: Vec<(&'static str, String)> = Vec::new();
    for part in text.split('&').filter(|part| !part.is_empty()) {
        let (key, value) = part.split_once('=')?;
        let Some(key) = fields.iter().find(|field| **field == key).copied() else {
            let plain = !key.is_empty()
                && key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
            if others && plain && !matches!(key, "_method" | "format" | "locale") {
                crate::headers::form_decode(value)?;
                continue;
            }
            return None;
        };
        if form.iter().any(|(seen, _)| *seen == key) {
            return None;
        }
        let value = String::from_utf8(crate::headers::form_decode(value)?).ok()?;
        form.push((key, value));
    }
    Some(form)
}

/// `value.to_s.strip.downcase` (and `&.strip&.downcase`) for an email: `None` for a control
/// character. Ruby's `downcase` is Unicode's full lower-case mapping, as Rust's `to_lowercase`,
/// but for the final sigma, which Rust maps by context and Ruby never does (`None`).
fn strip_downcase(value: Option<&str>) -> Option<String> {
    let value = value.unwrap_or("");
    let plain = |c: char| (' '..='~').contains(&c);
    if !value
        .chars()
        .all(|c| plain(c) || (!c.is_ascii() && !c.is_control()))
    {
        return None;
    }
    if value.contains('\u{3a3}') {
        return None;
    }
    Some(value.trim_matches(' ').to_lowercase())
}

/// `URI::MailTo::EMAIL_REGEXP` (Ruby 3.3):
/// `\A[a-zA-Z0-9.!\#$%&'*+\/=?^_`{|}~-]+@[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?
/// (?:\.[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?)*\z`.
pub(crate) fn valid_email(email: &str) -> bool {
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    let local_ok = !local.is_empty()
        && local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".!#$%&'*+/=?^_`{|}~-".contains(&b));
    let label_ok = |label: &str| {
        let bytes = label.as_bytes();
        !bytes.is_empty()
            && bytes.len() <= 63
            && bytes[0].is_ascii_alphanumeric()
            && bytes[bytes.len() - 1].is_ascii_alphanumeric()
            && bytes
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
    };
    local_ok && domain.split('.').all(label_ok)
}

/// `login_path(params)`: nil values dropped, the rest as `Hash#to_query` writes them
/// (`CGI.escape`d `key=value`, sorted).
pub(crate) fn login_path(params: &[(&str, Option<&str>)]) -> String {
    let mut pairs: Vec<String> = params
        .iter()
        .filter_map(|(key, value)| Some(format!("{}={}", cgi_escape(key), cgi_escape((*value)?))))
        .collect();
    if pairs.is_empty() {
        return "/login".into();
    }
    pairs.sort();
    format!("/login?{}", pairs.join("&"))
}

/// `String#blank?` (`/\A[[:space:]]*\z/`).
pub(crate) fn ruby_blank(text: &str) -> bool {
    text.chars().all(char::is_whitespace)
}

/// The request's body, read whole up to `MAX_BODY` (`writes::read`'s limit), with or without a
/// `Content-Length`; the request is rebuilt around it. Past the limit, or when the client went
/// away mid-body, the body is read as empty: the action then answers as it answers a form with
/// nothing in it (the forgery check's "page expired", or its invalid-input flash), never a
/// decline.
pub(crate) async fn read_whole(req: Request) -> (Request, Bytes) {
    let (mut parts, body) = req.into_parts();
    let body = axum::body::to_bytes(body, MAX_BODY)
        .await
        .unwrap_or_default();
    if body.is_empty() {
        parts.headers.remove(header::TRANSFER_ENCODING);
        parts
            .headers
            .insert(header::CONTENT_LENGTH, header::HeaderValue::from(0));
    }
    (Request::from_parts(parts, Body::from(body.clone())), body)
}

/// `read_whole` for the units that still take its older shape: the body is always read.
pub(crate) async fn read_body(req: Request) -> Result<(Request, Option<Bytes>), Response> {
    let (req, body) = read_whole(req).await;
    Ok((req, Some(body)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(body: &str) -> Option<Vec<(&'static str, String)>> {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            "application/x-www-form-urlencoded"
                .parse()
                .expect("a value"),
        );
        read_form(
            &headers,
            body.as_bytes(),
            &["email", "authenticity_token", "return_to"],
        )
    }

    #[test]
    fn reads_the_form_as_rack_does_or_leaves_it() {
        assert_eq!(
            form("authenticity_token=a%2Bb&email=A+B%40x.com&return_to="),
            Some(vec![
                ("authenticity_token", "a+b".into()),
                ("email", "A B@x.com".into()),
                ("return_to", String::new())
            ])
        );
        assert_eq!(form(""), Some(vec![]));
        assert_eq!(form("email=a&email=b"), None);
        assert_eq!(form("email[]=a"), None);
        assert_eq!(form("other=a"), None);
        assert_eq!(form("email"), None);
        assert_eq!(form("email=%zz"), None);
        assert_eq!(form("email=%ff"), None);
        assert_eq!(form("email=a;b=c"), None);
        assert_eq!(form("%65mail=a"), None);
        assert_eq!(read_form(&HeaderMap::new(), b"email=a", &["email"]), None);
        // `;charset=UTF-8` with no space, or in another case, is still the form.
        for charset in [
            "application/x-www-form-urlencoded;charset=UTF-8",
            "application/x-www-form-urlencoded; charset=utf-8",
            "Application/X-WWW-Form-URLEncoded;charset=utf-8",
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, charset.parse().expect("a value"));
            assert_eq!(
                read_form(&headers, b"email=a", &["email"]),
                Some(vec![("email", "a".into())]),
                "{charset}"
            );
        }
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            "application/x-www-form-urlencoded"
                .parse()
                .expect("a value"),
        );
        let others = |body: &str| read_form_with(&headers, body.as_bytes(), &["email"], true);
        assert_eq!(
            others("email=a&commit=Send&commit=x"),
            Some(vec![("email", "a".into())])
        );
        for refused in [
            "email=a&_method=delete",
            "email=a&locale=en",
            "format=json",
            "a[b]=c",
            "%65mail=b",
            "x=%zz",
        ] {
            assert_eq!(others(refused), None, "{refused}");
        }
    }

    #[tokio::test]
    async fn reads_a_long_or_unsized_body_whole() {
        // A 5 KB form (a pasted novel in the email field): read, so the action answers it with
        // its invalid-email flash instead of a decline.
        let email = "a".repeat(5 * 1024);
        let body = format!("authenticity_token=t&email={email}");
        let req = Request::builder()
            .method("POST")
            .uri("/auth/send_otp")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(header::CONTENT_LENGTH, body.len())
            .body(Body::from(body.clone()))
            .expect("a request");
        let (req, read) = read_whole(req).await;
        assert_eq!(read, body.as_bytes());
        let form =
            read_form(req.headers(), &read, &["authenticity_token", "email"]).expect("the form");
        let email = strip_downcase(field(&form, "email")).expect("an email");
        assert!(!valid_email(&email));
        // No `Content-Length` (chunked): read as well.
        let req = Request::builder()
            .method("POST")
            .uri("/auth/verify_otp")
            .header(header::TRANSFER_ENCODING, "chunked")
            .body(Body::from("email=a%40b.c&otp_code=1"))
            .expect("a request");
        let (req, read) = read_whole(req).await;
        assert_eq!(&read[..], b"email=a%40b.c&otp_code=1");
        let rebuilt = axum::body::to_bytes(req.into_body(), MAX_BODY)
            .await
            .expect("the body again");
        assert_eq!(rebuilt, read);
    }

    #[test]
    fn emails_as_ruby_reads_them() {
        assert_eq!(
            strip_downcase(Some("  Ab@X.com ")).as_deref(),
            Some("ab@x.com")
        );
        assert_eq!(strip_downcase(None).as_deref(), Some(""));
        assert_eq!(strip_downcase(Some("\tab@x.com")), None);
        assert_eq!(strip_downcase(Some("é@x.com")).as_deref(), Some("é@x.com"));
        assert_eq!(strip_downcase(Some(" É@X.com")).as_deref(), Some("é@x.com"));
        assert_eq!(strip_downcase(Some("ΑΣ@x")), None);
        assert_eq!(strip_downcase(Some("\u{85}@x")), None);
        for good in [
            "a@b",
            "a.b+c@example.com",
            "x!#$%&'*+/=?^_`{|}~-@a-b.c0",
            "a@b.c.d",
        ] {
            assert!(valid_email(good), "{good}");
        }
        for bad in [
            "", "a", "@b", "a@", "a@-b", "a@b-", "a@b..c", "a@b.", "a b@c", "a@b@c", "a@b_c",
        ] {
            assert!(!valid_email(bad), "{bad}");
        }
        assert!(valid_email(&format!("a@{}", "b".repeat(63))));
        assert!(!valid_email(&format!("a@{}", "b".repeat(64))));
    }

    #[test]
    fn login_paths_as_rails_writes_them() {
        // `login_path(...)` in this app, as Rails printed them.
        assert_eq!(login_path(&[]), "/login");
        assert_eq!(login_path(&[("return_to", None)]), "/login");
        assert_eq!(login_path(&[("return_to", Some(""))]), "/login?return_to=");
        assert_eq!(
            login_path(&[("return_to", Some("/x?a=1&b=\"><b>' ~*-._+%/:"))]),
            "/login?return_to=%2Fx%3Fa%3D1%26b%3D%22%3E%3Cb%3E%27+~%2A-._%2B%25%2F%3A"
        );
        assert_eq!(
            login_path(&[
                ("otp_sent", Some("true")),
                ("email", Some("a.b+c@example.com")),
                ("return_to", None)
            ]),
            "/login?email=a.b%2Bc%40example.com&otp_sent=true"
        );
        assert_eq!(
            login_path(&[
                ("otp_sent", Some("true")),
                ("email", Some("a b@x")),
                ("return_to", Some("/r"))
            ]),
            "/login?email=a+b%40x&otp_sent=true&return_to=%2Fr"
        );
        assert_eq!(
            login_path(&[("otp_sent", Some("true")), ("email", Some(""))]),
            "/login?email=&otp_sent=true"
        );
        assert_eq!(
            login_path(&[("otp_sent", Some("true")), ("email", Some("é@x"))]),
            "/login?email=%C3%A9%40x&otp_sent=true"
        );
    }
}
