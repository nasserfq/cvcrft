//! The public pages (home, `/privacy`, `/terms`, the SEO pages) when no Rails is behind the front
//! door (`SEERA_ORIGINAL=none`): the visits `Visit::read_page` leaves to Rails, answered as Rails
//! answers them. With Rails behind it the front door still hands those visits over
//! (`original::declined`), so this only runs where nothing else could answer.
//!
//! What Rails does with each, in the order it does it:
//!
//! - A query Rack cannot parse (a bad `%`, text that is not UTF-8, `a=1&a[]=2`): the
//!   `ActionController::BadRequest` that `process_action`'s log payload raises, public/400.html.
//! - A browser `allow_browser` turns away (`headers::browser_allowed`, its `User-Agent` headers
//!   joined as Puma joins them): public/406-unsupported-browser.html, rendered by the controller
//!   (`render file:, status: :not_acceptable`), before `switch_locale`, so no cookie.
//! - Query keys the page does not read, `X-Requested-With`, `Upgrade`, a body on a GET, several
//!   `If-None-Match` (Rack::ConditionalGet compares them joined, so never fresh), several `Cookie`
//!   or `X-Request-Id` headers (joined): read as Rails reads them, and the page rendered.
//! - A session cookie that does not decrypt: an empty session, written again. One in the legacy
//!   format: read, and written again in the current one. Any keys besides `session_id` and the
//!   CSRF token are kept as they are; a flash stays for the next page unless the page reads it
//!   (the landing page does, through `landing_cached?`, and drops it).
//! - A Warden user (`[[id], salt]` and a `session_id`): found as Warden finds it
//!   (`PgUsers::session_user`; gone or a stale salt drops the key) and shown the signed-in header
//!   (and the landing page's signed-in links and pricing), with `switch_locale` saving the locale
//!   on the user (`update_column`) when it differs and the feature flags read for them.
//! - No user and a `remember_user_token` cookie: Devise's Rememberable strategy. A cookie whose
//!   signature fails is ignored; one that does not name a user it may sign in (`remember_me?`) is
//!   deleted; one that does signs the user in (a new `session_id`, the CSRF token dropped).
//! - An `Accept` (or `format`) the page has no template for: `ActionController::UnknownFormat`,
//!   406 with PublicExceptions' JSON or XML for those formats, else an empty page (there is no
//!   public/406.html). `X-Requested-With` with no `Accept` asks for JS, which ActionView answers
//!   with the HTML template.
//! - A database error, or a CSRF token in the session that does not decode: public/500.html.

use std::path::Path;
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use minijinja::Value;
use serde_json::Value as Json;
use sqlx::PgPool;

use super::{
    Cookies, Format, NotFoundPages, Site, Visit, locale_for, public_exception, set_locale_cookie,
};
use crate::headers;
use crate::rails_session::{
    self, CSRF_SESSION_KEY, PgUsers, REMEMBER_COOKIE, REMEMBER_FOR, RealToken, RememberToken,
    SESSION_COOKIE, WARDEN_USER_KEY, WardenUser, authenticatable_salt,
};
use crate::units::billing::{self, Ledger};
use crate::units::resume_edit::Flag;

/// The front door's answers for public pages without Rails, loaded once at start.
pub struct Door {
    site: Arc<Site>,
    db: PgUsers,
    /// `update_column(:locale, ...)` for a signed-in visitor (`switch_locale`).
    writer: PgPool,
    /// The header's credit chip (`header_credit_balance`) and `Billing::SIGNUP_BONUS`.
    ledger: Option<Ledger>,
    coach: Flag,
    jobs: Flag,
    billing: Flag,
    /// `Coach::FREE_MESSAGES`.
    pub coach_free_messages: i64,
    not_found: NotFoundPages,
    bad_request: Bytes,
    server_error: Bytes,
    unsupported_browser: Bytes,
}

/// What Rails answers before the page: a response, or the visit to render.
pub enum Entry {
    Answer(Response),
    Visit(Box<Lenient>),
}

/// A visit read as Rails reads it, whatever it carries.
pub struct Lenient {
    pub visit: Visit,
    /// The session's Warden user, unchecked (`sign_in` checks it).
    user: Option<WardenUser>,
    /// The `remember_user_token` cookie as sent, when there is one.
    remember: Option<String>,
    /// `request.formats`, or `None` when `Accept` is not a MIME type (`InvalidType`).
    formats: Option<Vec<Mime>>,
    /// Every query parameter, decoded, in order (`params` reads the last of a key).
    pub query: Vec<(String, Option<String>)>,
}

/// The signed-in visitor the page shows the header for.
pub struct Viewer {
    pub email: String,
    /// `Coach.enabled_for?`, `JobApplications.enabled_for?`, `Billing.enabled_for?`.
    pub coach: bool,
    pub jobs: bool,
    pub billing: bool,
    /// `header_credit_balance` through `number_with_delimiter`, when billing is on.
    pub credit_balance: Option<String>,
}

/// A registered MIME type as `request.formats` lists it (only the ones the pages tell apart).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mime {
    Html,
    Js,
    Json,
    Xml,
    /// `*/*`.
    Any,
    /// Any other registered type (`text`, `css`, `png`, ...).
    Other,
}

impl Door {
    /// public/400.html, 404 pages, 500.html and 406-unsupported-browser.html under the Rails root,
    /// and the feature flags in `var`.
    pub fn load(
        root: &Path,
        site: Arc<Site>,
        db: PgUsers,
        writer: PgPool,
        ledger: Option<Ledger>,
        var: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, String> {
        let read = |name: &str| {
            let path = root.join(name);
            std::fs::read(&path)
                .map(Bytes::from)
                .map_err(|e| format!("{}: {e}", path.display()))
        };
        Ok(Self {
            site,
            db,
            writer,
            ledger,
            coach: Flag::load(&var, "COACH"),
            jobs: Flag::load(&var, "SEERA_APPLY"),
            billing: Flag::load(&var, "BILLING"),
            coach_free_messages: var("COACH_FREE_MESSAGES")
                .map_or(60, |v| crate::units::account::ruby_to_i(&v)),
            not_found: NotFoundPages::load(root)?,
            bad_request: read("public/400.html")?,
            server_error: read("public/500.html")?,
            unsupported_browser: read("public/406-unsupported-browser.html")?,
        })
    }

    /// A door on the repository's files whose database is never reached (no user in the tests'
    /// sessions). Needs a Tokio runtime (the pools).
    #[cfg(test)]
    pub fn for_tests(site: Arc<Site>) -> Self {
        let options = rails_session::connect_options(|_| None);
        Self::load(
            Path::new(crate::original::ROOT),
            site,
            PgUsers::with_options(options.clone()),
            PgUsers::writer_with_options(options),
            None,
            |_| None,
        )
        .expect("the door")
    }

    /// Rails' routing 404 for a request no route matches (another method, another path shape),
    /// as `units::not_found` answers it.
    pub async fn no_route(&self, req: Request) -> Response {
        crate::units::not_found::serve(Some(Arc::new(self.not_found.clone())), req).await
    }

    /// The templates, keys and headers the door answers with.
    pub fn site(&self) -> &Site {
        &self.site
    }

    /// `Billing::SIGNUP_BONUS`, when the ledger loaded.
    pub fn signup_bonus(&self) -> Option<i32> {
        self.ledger.as_ref().map(|ledger| ledger.signup_bonus)
    }

    /// The request as Rails reads it before the action: a 400 or the unsupported-browser page, or
    /// the visit. `harmless` are no longer needed: every key is read.
    pub fn read(&self, req: &Request) -> Entry {
        let started = Instant::now();
        let now = SystemTime::now();
        let headers = req.headers();
        let head = req.method() == Method::HEAD;
        let request_id = request_id(headers);
        let Some(query) = parse_query(req.uri().query()) else {
            return Entry::Answer(public_exception(
                StatusCode::BAD_REQUEST,
                &self.bad_request,
                head,
                Some(request_id),
                started,
            ));
        };
        if !browser_allowed(headers) {
            return Entry::Answer(self.unsupported_browser(head, request_id, started));
        }
        let cookie_line = joined(headers, header::COOKIE, "; ");
        let mut cookie_headers = HeaderMap::new();
        if let Some(line) = cookie_line {
            cookie_headers.insert(header::COOKIE, line);
        }
        let cookies = Cookies::read(&cookie_headers).unwrap_or(Cookies(Vec::new()));
        let has_session_cookie = cookies.get(SESSION_COOKIE).is_some();
        let session = cookies
            .get(SESSION_COOKIE)
            .and_then(|raw| raw.as_deref())
            .and_then(|raw| self.site.keys.read_encrypted(SESSION_COOKIE, raw, now))
            .and_then(|read| match read.value {
                Json::Object(data) => Some(data),
                _ => None,
            })
            .unwrap_or_default();
        // Rails finds nobody signed in in a session without its `session_id`.
        let user = if session.contains_key("session_id") {
            WardenUser::from_session(&session)
        } else {
            None
        };
        let remember = cookies
            .get(REMEMBER_COOKIE)
            .map(|raw| raw.clone().unwrap_or_default());
        let param = |name: &str| -> Option<String> {
            query
                .iter()
                .rev()
                .find(|(key, _)| key == name)
                .and_then(|(_, value)| value.clone())
        };
        let param_locale = param("locale");
        let cookie_locale = cookies.get("locale").cloned().flatten();
        let first_visit = query.is_empty()
            && !has_session_cookie
            && cookie_locale
                .as_deref()
                .is_none_or(|locale| locale.chars().all(char::is_whitespace));
        let locale = locale_for(param_locale.as_deref(), cookie_locale.as_deref(), None);
        let set_locale = set_locale_cookie(
            cookie_locale.as_deref(),
            param_locale.as_deref(),
            locale,
            false,
            now,
        );
        let xhr = headers.contains_key("x-requested-with");
        let (formats, vary_accept) = formats(param("format").as_deref(), headers, xhr);
        let visit = Visit {
            started,
            now,
            head,
            path: req.uri().path().to_string(),
            locale,
            param_locale,
            cookie_locale,
            set_locale,
            session,
            real_token: None,
            request_id,
            // Several are compared joined, which never equals one ETag.
            if_none_match: match headers.get_all(header::IF_NONE_MATCH).iter().count() {
                1 => headers.get(header::IF_NONE_MATCH).cloned(),
                _ => None,
            },
            vary_accept,
            first_visit: Some(first_visit),
            skip_session: false,
            format: Format::Html,
            write: false,
            flash: None,
            params: query.clone(),
            extra_cookies: Vec::new(),
        };
        Entry::Visit(Box::new(Lenient {
            visit,
            user,
            remember,
            formats,
            query,
        }))
    }

    /// `allow_browser`'s page: the controller renders the file with a 406, so its headers (no
    /// cookie: `switch_locale` has not run).
    fn unsupported_browser(
        &self,
        head: bool,
        request_id: HeaderValue,
        started: Instant,
    ) -> Response {
        let mut response = Response::new(if head {
            Body::empty()
        } else {
            Body::from(self.unsupported_browser.clone())
        });
        *response.status_mut() = StatusCode::NOT_ACCEPTABLE;
        let out = response.headers_mut();
        out.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
        out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        self.site
            .rails
            .controller_headers(StatusCode::NOT_ACCEPTABLE, out);
        out.insert("x-request-id", request_id);
        out.insert("x-runtime", headers::runtime(started));
        response
    }

    /// `switch_locale`'s `current_user` and the header's `user_signed_in?`: the session's user,
    /// else Devise's remember-me cookie, with the locale settled (and saved on the user when it
    /// changed) and the flags read. `Err` is the 500 page (the database did not answer).
    pub async fn sign_in(&self, lenient: &mut Lenient) -> Result<Option<Viewer>, Response> {
        let Some(user) = self.current_user(lenient).await? else {
            return Ok(None);
        };
        let visit = &lenient.visit;
        let billing = self.billing.on_for(&user.email);
        let credit_balance = if billing {
            let Some(ledger) = &self.ledger else {
                return Err(self.fail(visit, "billing is on but the ledger did not load"));
            };
            ledger
                .header_balance(user.id)
                .await
                .map_err(|why| self.fail(visit, &format!("the credit balance: {why}")))?
                .map(|balance| billing::delimit(i64::from(balance)))
        } else {
            None
        };
        Ok(Some(Viewer {
            coach: self.coach.on_for(&user.email),
            jobs: self.jobs.on_for(&user.email),
            billing,
            credit_balance,
            email: user.email,
        }))
    }

    /// `switch_locale`'s `current_user` alone, for an answer that prints no header (the sitemap):
    /// the session's user, else Devise's remember-me cookie, with the locale settled (and saved on
    /// the user when it changed). `Err` is the 500 page (the database did not answer).
    pub async fn current_user(
        &self,
        lenient: &mut Lenient,
    ) -> Result<Option<rails_session::SessionUser>, Response> {
        let visit = &mut lenient.visit;
        let mut found = None;
        if let Some(user) = lenient.user.take() {
            match self.db.session_user(&user).await {
                Ok(Some(user)) => found = Some(user),
                // Warden deletes the key of a user it cannot find.
                Ok(None) => {
                    visit.session.shift_remove(WARDEN_USER_KEY);
                }
                Err(why) => return Err(self.fail(visit, &format!("finding the user: {why}"))),
            }
        }
        if found.is_none()
            && let Some(raw) = lenient.remember.take()
        {
            found = self
                .remember(visit, &raw)
                .await
                .map_err(|why| self.fail(visit, &why))?;
        }
        let Some(user) = found else {
            return Ok(None);
        };
        let locale = locale_for(
            visit.param_locale.as_deref(),
            visit.cookie_locale.as_deref(),
            Some(&user.locale),
        );
        if user.locale != locale {
            // `update_column(:locale, locale)`: no `updated_at`, no callbacks.
            sqlx::query("UPDATE users SET locale = $1 WHERE id = $2")
                .bind(locale)
                .bind(user.id)
                .execute(&self.writer)
                .await
                .map_err(|why| self.fail(visit, &format!("saving the locale: {why}")))?;
        }
        visit.locale = locale;
        visit.set_locale = set_locale_cookie(
            visit.cookie_locale.as_deref(),
            visit.param_locale.as_deref(),
            locale,
            true,
            visit.now,
        );
        Ok(Some(user))
    }

    /// Devise's Rememberable strategy for `raw`: the user it signs in, or `None` (the cookie
    /// deleted when it was Devise's own but no longer valid).
    async fn remember(
        &self,
        visit: &mut Visit,
        raw: &str,
    ) -> Result<Option<rails_session::SessionUser>, String> {
        // `cookies.signed[...]`: a cookie that fails to verify is not Devise's, and is left alone.
        let Some(read) = self.site.keys.read_signed(REMEMBER_COOKIE, raw, visit.now) else {
            return Ok(None);
        };
        let token = RememberToken::from_value(&read.value);
        let mut row: Option<(String, String, String, Option<f64>)> = None;
        if let Some(token) = &token {
            row = sqlx::query_as(
                "SELECT encrypted_password, locale, email, \
                 EXTRACT(EPOCH FROM remember_created_at)::float8 FROM users WHERE id = $1",
            )
            .bind(token.id)
            .fetch_optional(self.db.pool())
            .await
            .map_err(|why| format!("finding the remembered user: {why}"))?;
            if let Some((password, _, _, created)) = &row
                && !remember_me(token, authenticatable_salt(password), *created, visit.now)
            {
                row = None;
            }
        }
        let (Some((password, locale, email, _)), Some(token)) = (row, token) else {
            // `cookies.delete(remember_key)`: ActionDispatch::SSL adds `secure`.
            visit.extra_cookies.push(format!(
                "{REMEMBER_COOKIE}=; path=/; max-age=0; expires=Thu, 01 Jan 1970 00:00:00 GMT; secure; samesite=lax"
            ));
            return Ok(None);
        };
        // `sign_in` through Warden: `[[id], salt]`, a new session id (`renew`), and
        // `clean_up_csrf_token_on_authentication` drops the token.
        visit.session.shift_remove(CSRF_SESSION_KEY);
        visit.session.insert(
            WARDEN_USER_KEY.into(),
            WardenUser::to_value(token.id, &password),
        );
        visit.session.insert(
            "session_id".into(),
            Json::String(rails_session::new_session_id()),
        );
        Ok(Some(rails_session::SessionUser {
            id: token.id,
            locale,
            email,
        }))
    }

    /// Whether the page renders its HTML template for these formats; else the 406 Rails answers
    /// (`ActionController::UnknownFormat`).
    pub fn not_acceptable(&self, lenient: &Lenient) -> Option<Response> {
        let renders = lenient.formats.as_ref().is_some_and(|formats| {
            formats.contains(&Mime::Html)
                || formats.contains(&Mime::Any)
                || formats.as_slice() == [Mime::Js]
        });
        if renders {
            return None;
        }
        let visit = &lenient.visit;
        let (content_type, body) = match lenient.first_format() {
            Some(Mime::Json) => (
                "application/json; charset=utf-8",
                r#"{"status":406,"error":"Not Acceptable"}"#,
            ),
            Some(Mime::Xml) => (
                "application/xml; charset=utf-8",
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<hash>\n  <status type=\"integer\">406</status>\n  <error>Not Acceptable</error>\n</hash>\n",
            ),
            // No public/406.html: ShowExceptions' empty page.
            _ => ("text/html; charset=utf-8", ""),
        };
        let body = if visit.head { "" } else { body };
        let mut response = Response::new(Body::from(body));
        *response.status_mut() = StatusCode::NOT_ACCEPTABLE;
        let out = response.headers_mut();
        out.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        out.insert(header::CONTENT_LENGTH, HeaderValue::from(body.len()));
        out.insert(header::STRICT_TRANSPORT_SECURITY, headers::HSTS);
        out.insert("x-request-id", visit.request_id.clone());
        out.insert("x-runtime", headers::runtime(visit.started));
        Some(response)
    }

    /// `ActionController::RoutingError` (or a record not found): PublicExceptions' 404 in the
    /// request's format.
    pub fn not_found(&self, lenient: &Lenient) -> Response {
        let visit = &lenient.visit;
        let json = match lenient.first_format() {
            Some(Mime::Json) => Some((
                "application/json; charset=utf-8",
                r#"{"status":404,"error":"Not Found"}"#,
            )),
            Some(Mime::Xml) => Some((
                "application/xml; charset=utf-8",
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<hash>\n  <status type=\"integer\">404</status>\n  <error>Not Found</error>\n</hash>\n",
            )),
            _ => None,
        };
        let Some((content_type, body)) = json else {
            return super::not_found(
                self.not_found.page(visit),
                visit.head,
                Some(visit.request_id.clone()),
                visit.started,
            );
        };
        let body = if visit.head { "" } else { body };
        let mut response = Response::new(Body::from(body));
        *response.status_mut() = StatusCode::NOT_FOUND;
        let out = response.headers_mut();
        out.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        out.insert(header::CONTENT_LENGTH, HeaderValue::from(body.len()));
        out.insert(header::STRICT_TRANSPORT_SECURITY, headers::HSTS);
        out.insert("x-request-id", visit.request_id.clone());
        out.insert("x-runtime", headers::runtime(visit.started));
        response
    }

    /// public/500.html, for an error Rails would raise (`why` goes to the log).
    pub fn fail(&self, visit: &Visit, why: &str) -> Response {
        eprintln!("front door: public page {}: {why}", visit.path);
        self.server_error(visit.head, visit.request_id.clone(), visit.started)
    }

    /// public/500.html for a request whose visit is gone (it was sent and failed).
    pub fn server_error(&self, head: bool, request_id: HeaderValue, started: Instant) -> Response {
        public_exception(
            StatusCode::INTERNAL_SERVER_ERROR,
            &self.server_error,
            head,
            Some(request_id),
            started,
        )
    }

    /// The page's CSRF tokens (`csrf_meta_tags` loads the session's, made when it has none):
    /// `Err` is the 500 Rails raises for a stored token that does not decode.
    pub fn print_tokens(&self, visit: &mut Visit) -> Result<(), Response> {
        match RealToken::from_session(&mut visit.session) {
            Some(token) => {
                visit.real_token = Some(token);
                Ok(())
            }
            None => Err(self.fail(visit, "the session's CSRF token does not decode")),
        }
    }

    /// The page as `Visit::respond` sends it, or the 500 page when it cannot be sent.
    pub fn respond(
        &self,
        visit: Visit,
        body: String,
        cache_control: &'static str,
        preload_link: bool,
    ) -> Response {
        let (head, request_id, started) = (visit.head, visit.request_id.clone(), visit.started);
        visit
            .respond(&self.site, body, cache_control, preload_link)
            .unwrap_or_else(|| {
                public_exception(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &self.server_error,
                    head,
                    Some(request_id),
                    started,
                )
            })
    }
}

impl Lenient {
    /// `params[name]` from the query: the last one, `None` for a key without `=`.
    pub fn param(&self, name: &str) -> Option<&str> {
        self.query
            .iter()
            .rev()
            .find(|(key, _)| key == name)
            .and_then(|(_, value)| value.as_deref())
    }

    /// `params[:format]` from the path (`.json` after a slug): it comes before `Accept`.
    pub fn set_path_format(&mut self, extension: &str) {
        self.formats = Some(by_extension(extension).into_iter().collect());
        self.visit.vary_accept = false;
    }

    /// `request.formats.first` for PublicExceptions (an invalid `Accept` falls back to HTML).
    fn first_format(&self) -> Option<Mime> {
        match &self.formats {
            Some(formats) => formats.first().copied(),
            None => Some(Mime::Html),
        }
    }
}

impl Viewer {
    /// What shared/_site_header reads for a signed-in user. `visit`'s tokens must be printed.
    pub fn context(viewer: Option<&Viewer>, visit: &Visit) -> Value {
        match viewer {
            None => minijinja::context! {},
            Some(viewer) => minijinja::context! {
                user_signed_in => true,
                user_email => viewer.email.clone(),
                coach_enabled => viewer.coach,
                jobs_enabled => viewer.jobs,
                credit_balance => viewer.credit_balance.clone(),
                logout_nav_token => visit.form_token("/auth/logout", "delete"),
                logout_menu_token => visit.form_token("/auth/logout", "delete"),
            },
        }
    }
}

/// Devise's `remember_me?(token, generated_at)` on the user's `rememberable_value` (its
/// `authenticatable_salt`) and `remember_created_at` (seconds since the epoch).
pub(crate) fn remember_me(
    token: &RememberToken,
    salt: &str,
    remember_created_at: Option<f64>,
    now: SystemTime,
) -> bool {
    // `time_from_json`: the float form Devise writes (`Time.parse` of anything else is not read).
    let plain = token.generated_at.split_once('.').is_some_and(|(a, b)| {
        !a.is_empty()
            && !b.is_empty()
            && a.bytes().all(|c| c.is_ascii_digit())
            && b.bytes().all(|c| c.is_ascii_digit())
    });
    let Some(generated_at) = plain
        .then(|| token.generated_at.parse::<f64>().ok())
        .flatten()
    else {
        return false;
    };
    let now = now
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64());
    let created = remember_created_at.unwrap_or(now);
    !salt.is_empty()
        && now - REMEMBER_FOR.as_secs_f64() < generated_at
        && generated_at > created
        && bool::from(subtle::ConstantTimeEq::ct_eq(
            salt.as_bytes(),
            token.remember_value.as_bytes(),
        ))
}

/// `allow_browser` on the `User-Agent` Puma passes on: several headers joined with `, `.
fn browser_allowed(headers: &HeaderMap) -> bool {
    match joined(headers, header::USER_AGENT, ", ") {
        None => true,
        Some(agent) => crate::allow_browser::allows(agent.as_bytes()),
    }
}

/// A header's values joined as a server joins repeated headers, `None` when absent.
fn joined(headers: &HeaderMap, name: header::HeaderName, with: &str) -> Option<HeaderValue> {
    let values: Vec<&[u8]> = headers
        .get_all(name)
        .iter()
        .map(HeaderValue::as_bytes)
        .collect();
    if values.is_empty() {
        return None;
    }
    HeaderValue::from_bytes(&values.join(with.as_bytes())).ok()
}

/// ActionDispatch::RequestId on the joined `X-Request-Id`: what is left after `[^\w\-@]` is
/// taken out (possibly nothing), the first 255 characters; a new UUID when none was sent.
fn request_id(headers: &HeaderMap) -> HeaderValue {
    let sent: Vec<&[u8]> = headers
        .get_all("x-request-id")
        .iter()
        .map(HeaderValue::as_bytes)
        .collect();
    let joined = sent.join(&b", "[..]);
    if joined.iter().all(|b| b" \t\n\x0b\x0c\r".contains(b)) {
        return HeaderValue::from_str(&uuid::Uuid::new_v4().to_string())
            .unwrap_or(HeaderValue::from_static(""));
    }
    let kept: String = String::from_utf8_lossy(&joined)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '@'))
        .take(255)
        .collect();
    HeaderValue::from_str(&kept).unwrap_or(HeaderValue::from_static(""))
}

/// `request.query_parameters` as Rack parses them: each `key=value` decoded (`+` a space), or
/// `None` where Rails raises `ActionController::BadRequest`: a bad `%`, text that is not UTF-8,
/// or a name used both plain and with brackets (`a=1&a[]=2`).
fn parse_query(query: Option<&str>) -> Option<Vec<(String, Option<String>)>> {
    let mut out: Vec<(String, Option<String>)> = Vec::new();
    // The kind each top-level name was first used as: plain, `[]` or `[key]`.
    let mut kinds: Vec<(String, u8)> = Vec::new();
    for part in query
        .unwrap_or("")
        .split('&')
        .filter(|part| !part.is_empty())
    {
        let (key, value) = match part.split_once('=') {
            Some((key, value)) => (key, Some(value)),
            None => (part, None),
        };
        let key = String::from_utf8(headers::form_decode(key)?).ok()?;
        let value = match value {
            Some(value) => Some(String::from_utf8(headers::form_decode(value)?).ok()?),
            None => None,
        };
        if key.is_empty() {
            continue;
        }
        let (name, kind) = match key.find('[') {
            Some(0) | None => (key.as_str(), 0),
            Some(at) if key[at..].starts_with("[]") => (&key[..at], 1),
            Some(at) => (&key[..at], 2),
        };
        match kinds.iter().find(|(n, _)| n == name) {
            Some((_, seen)) if *seen != kind => return None,
            Some(_) => {}
            None => kinds.push((name.to_string(), kind)),
        }
        out.push((key, value));
    }
    Some(out)
}

/// `request.formats` and whether Rails answers `Vary: Accept` (`should_apply_vary_header?`):
/// `params[:format]` first, then a valid `Accept` (one an XHR sent, or one that is not a
/// browser's), then JS for an XHR, else HTML. `None` for an `Accept` that is not a MIME type.
fn formats(param: Option<&str>, headers: &HeaderMap, xhr: bool) -> (Option<Vec<Mime>>, bool) {
    if let Some(format) = param {
        return (Some(by_extension(format).into_iter().collect()), false);
    }
    let accept = joined_accept(headers);
    let present = accept.as_deref().is_some_and(|a| !a.trim().is_empty());
    let browser_like = accept.as_deref().is_some_and(|accept| {
        accept
            .split(',')
            .skip(1)
            .any(|part| part.trim_start().starts_with("*/*"))
            || accept
                .split(',')
                .rev()
                .skip(1)
                .any(|part| part.trim_end() == "*/*")
    });
    let valid = (xhr && present) || (present && !browser_like);
    if valid {
        return (accepts(accept.as_deref().unwrap_or("")), true);
    }
    if xhr {
        return (Some(vec![Mime::Js]), false);
    }
    (Some(vec![Mime::Html]), false)
}

fn joined_accept(headers: &HeaderMap) -> Option<String> {
    let values: Vec<&str> = headers
        .get_all(header::ACCEPT)
        .iter()
        .map(|v| v.to_str().unwrap_or(""))
        .collect();
    (!values.is_empty()).then(|| values.join(", "))
}

/// `Mime::Type.parse(accept)` with `select! { symbol || */* }`: registered types in `q` order,
/// `text/*` and `application/*` spread over the types they cover. `None` for a type that is not a
/// MIME type (`InvalidType`).
fn accepts(accept: &str) -> Option<Vec<Mime>> {
    if !accept.contains(',') {
        let accept = match q_separator(accept) {
            Some(at) => accept[..at].trim(),
            None => accept,
        };
        if accept.trim().is_empty() {
            return Some(Vec::new());
        }
        return lookup(accept);
    }
    // (q, index, type)
    let mut items: Vec<(i64, usize, &str)> = Vec::new();
    for (index, item) in accept.split(',').enumerate() {
        let item = item.trim_start();
        let (params, q) = match q_separator(item) {
            Some(at) => {
                let rest = &item[at..];
                let value = rest
                    .trim_start_matches(';')
                    .trim_start()
                    .trim_start_matches('q')
                    .trim_start_matches('=')
                    .trim_start_matches('"');
                (&item[..at], ruby_to_f(value))
            }
            None => (item, 1.0),
        };
        let params = params.trim();
        if params.is_empty() {
            continue;
        }
        // `(q.to_f * 100).to_i`
        items.push(((q * 100.0) as i64, index, params));
    }
    items.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut out = Vec::new();
    for (_, _, item) in items {
        for mime in lookup(item)? {
            if !out.contains(&mime) || mime == Mime::Other {
                out.push(mime);
            }
        }
    }
    Some(out)
}

/// Where `/;\s*q="?/` starts in an `Accept` entry.
fn q_separator(item: &str) -> Option<usize> {
    item.match_indices(';').map(|(at, _)| at).find(|&at| {
        item[at + 1..]
            .trim_start()
            .strip_prefix('q')
            .is_some_and(|rest| rest.starts_with('='))
    })
}

/// Ruby's `String#to_f` for a `q` value: the leading decimal number, 0 for none.
fn ruby_to_f(text: &str) -> f64 {
    let end = text
        .char_indices()
        .find(|&(i, c)| !(c.is_ascii_digit() || (c == '.' && i > 0) || (i == 0 && c == '-')))
        .map_or(text.len(), |(i, _)| i);
    text[..end].parse().unwrap_or(0.0)
}

/// `Mime::Type.lookup` (after `parse_trailing_star`) for one type: what it is registered as,
/// nothing for a valid type nobody registered, `None` for an invalid one.
fn lookup(item: &str) -> Option<Vec<Mime>> {
    let item = item.split(';').next().unwrap_or("").trim_end();
    if item == "text/*" || item == "application/*" {
        // Both lists start with HTML (`text/html`, and `application/xhtml+xml`'s synonym).
        return Some(vec![
            Mime::Html,
            Mime::Js,
            Mime::Xml,
            Mime::Json,
            Mime::Other,
        ]);
    }
    let mime = match item {
        "*/*" => Some(Mime::Any),
        "text/html" | "application/xhtml+xml" => Some(Mime::Html),
        "text/javascript" | "application/javascript" | "application/x-javascript" => Some(Mime::Js),
        "application/json"
        | "application/jsonrequest"
        | "application/problem+json"
        | "text/x-json" => Some(Mime::Json),
        "application/xml" | "text/xml" | "application/x-xml" => Some(Mime::Xml),
        "application/atom+xml"
        | "application/gzip"
        | "application/pdf"
        | "application/rss+xml"
        | "application/x-gzip"
        | "application/x-www-form-urlencoded"
        | "application/x-yaml"
        | "application/zip"
        | "audio/aac"
        | "audio/mp4"
        | "audio/mpeg"
        | "audio/ogg"
        | "font/otf"
        | "font/ttf"
        | "font/woff"
        | "font/woff2"
        | "image/bmp"
        | "image/gif"
        | "image/jpeg"
        | "image/png"
        | "image/svg+xml"
        | "image/tiff"
        | "image/webp"
        | "multipart/form-data"
        | "text/calendar"
        | "text/css"
        | "text/csv"
        | "text/markdown"
        | "text/plain"
        | "text/vcard"
        | "text/vtt"
        | "text/yaml"
        | "video/mp4"
        | "video/mpeg"
        | "video/webm" => Some(Mime::Other),
        _ => None,
    };
    match mime {
        Some(mime) => Some(vec![mime]),
        None if valid_mime(item) => Some(Vec::new()),
        None => None,
    }
}

/// `Mime::Type::MIME_REGEXP` for a type without parameters.
fn valid_mime(item: &str) -> bool {
    let name = |text: &str| {
        let mut bytes = text.bytes();
        bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
            && text.len() <= 127
            && bytes.all(|b| b.is_ascii_alphanumeric() || b"!#$&-^_.+".contains(&b))
    };
    match item.split_once('/') {
        Some((kind, sub)) => name(kind) && (sub == "*" || name(sub)),
        None => false,
    }
}

/// `Mime[extension]`: the format a path's `.ext` or `format=` names (none for an unknown one).
fn by_extension(extension: &str) -> Option<Mime> {
    match extension {
        "html" | "xhtml" => Some(Mime::Html),
        "js" => Some(Mime::Js),
        "json" => Some(Mime::Json),
        "xml" => Some(Mime::Xml),
        "aac" | "atom" | "bmp" | "css" | "csv" | "gif" | "gz" | "gzip" | "ics" | "jpe" | "jpeg"
        | "jpg" | "m4a" | "m4v" | "markdown" | "md" | "mp1" | "mp2" | "mp3" | "mp4" | "mpe"
        | "mpeg" | "mpg" | "mpg4" | "multipart_form" | "oga" | "ogg" | "opus" | "otf" | "pdf"
        | "pjpeg" | "png" | "rss" | "spx" | "svg" | "text" | "tif" | "tiff" | "ttf" | "txt"
        | "url_encoded_form" | "vcf" | "vtt" | "webm" | "webp" | "woff" | "woff2" | "yaml"
        | "yml" | "zip" => Some(Mime::Other),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut out = HeaderMap::new();
        for (name, value) in pairs {
            out.append(
                header::HeaderName::from_bytes(name.as_bytes()).expect("a name"),
                HeaderValue::from_str(value).expect("a value"),
            );
        }
        out
    }

    /// Checked against actionpack 8.1.4's `request.formats` and `should_apply_vary_header?`.
    #[test]
    fn formats_as_rails_negotiates_them() {
        use Mime::*;
        let f = |accept: Option<&str>, xhr: bool| {
            let mut pairs = Vec::new();
            if let Some(accept) = accept {
                pairs.push(("accept", accept));
            }
            formats(None, &headers(&pairs), xhr)
        };
        assert_eq!(f(None, false), (Some(vec![Html]), false));
        assert_eq!(f(None, true), (Some(vec![Js]), false));
        assert_eq!(f(Some(""), false), (Some(vec![Html]), false));
        assert_eq!(f(Some("application/json"), false), (Some(vec![Json]), true));
        assert_eq!(f(Some("text/javascript"), false), (Some(vec![Js]), true));
        assert_eq!(
            f(Some("text/javascript, */*; q=0.01"), true),
            (Some(vec![Js, Any]), true)
        );
        let browser = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";
        assert_eq!(f(Some(browser), false), (Some(vec![Html]), false));
        assert_eq!(f(Some(browser), true), (Some(vec![Html, Xml, Any]), true));
        assert_eq!(f(Some("image/webp,*/*"), false), (Some(vec![Html]), false));
        assert_eq!(f(Some("foo/bar"), false), (Some(vec![]), true));
        assert_eq!(f(Some("Text/HTML"), false), (Some(vec![]), true));
        assert_eq!(
            f(Some("application/json, text/html"), false),
            (Some(vec![Json, Html]), true)
        );
        assert_eq!(
            f(Some("application/json;q=0.5, text/html"), false),
            (Some(vec![Html, Json]), true)
        );
        assert_eq!(
            f(Some("text/html;level=1"), false),
            (Some(vec![Html]), true)
        );
        assert_eq!(f(Some("text/plain"), false), (Some(vec![Other]), true));
        assert_eq!(f(Some("garbage"), false), (None, true));
        assert_eq!(f(Some("application/json, foo bar"), false), (None, true));
        assert_eq!(f(Some("text/*"), false).0.expect("types")[0], Html);
        assert_eq!(f(Some("application/*"), false).0.expect("types")[0], Html);
        assert_eq!(
            formats(Some("json"), &headers(&[("accept", "text/html")]), false),
            (Some(vec![Json]), false)
        );
        assert_eq!(
            formats(Some("nope"), &headers(&[]), false),
            (Some(vec![]), false)
        );
    }

    #[test]
    fn parses_the_query_or_answers_bad_request() {
        let q = |text: &str| parse_query(Some(text));
        assert_eq!(
            q("a=1&b&c=%20+x").expect("parsed"),
            vec![
                ("a".to_string(), Some("1".to_string())),
                ("b".to_string(), None),
                ("c".to_string(), Some("  x".to_string())),
            ]
        );
        assert!(q("a=%zz").is_none());
        assert!(q("a=%ff").is_none());
        assert!(q("a=1&a[]=2").is_none());
        assert!(q("a[x]=1&a[]=2").is_none());
        assert!(q("a[]=1&a[]=2&utm_source=x").is_some());
        assert!(parse_query(None).expect("none").is_empty());
    }

    #[test]
    fn request_ids_as_rails_keeps_them() {
        assert_eq!(
            request_id(&headers(&[("x-request-id", "a b"), ("x-request-id", "c")])),
            "abc"
        );
        assert_eq!(request_id(&headers(&[("x-request-id", "!!")])), "");
        assert_eq!(request_id(&headers(&[])).len(), 36);
    }

    fn get(target: &str, pairs: &[(&str, &str)]) -> Request {
        let mut builder = axum::http::Request::builder().uri(target);
        for (name, value) in pairs {
            builder = builder.header(*name, *value);
        }
        builder.body(Body::empty()).expect("a request")
    }

    async fn body(response: Response) -> String {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("the body");
        String::from_utf8(bytes.to_vec()).expect("UTF-8")
    }

    #[tokio::test]
    async fn answers_before_the_action_as_rails_does() {
        let door = Door::for_tests(Arc::new(Site::for_tests("public-test-not-a-secret")));
        let old = "Mozilla/5.0 (Windows NT 10.0) Chrome/110.0.0.0 Safari/537.36";
        let Entry::Answer(response) = door.read(&get("/privacy", &[("user-agent", old)])) else {
            panic!("an old Chrome gets allow_browser's page");
        };
        assert_eq!(response.status(), StatusCode::NOT_ACCEPTABLE);
        let h = response.headers();
        assert_eq!(h["content-type"], "text/html; charset=utf-8");
        assert_eq!(h["cache-control"], "no-cache");
        assert!(h.contains_key("content-security-policy") && !h.contains_key("set-cookie"));
        assert_eq!(
            body(response).await.as_bytes(),
            &door.unsupported_browser[..]
        );
        let Entry::Answer(response) = door.read(&get("/privacy?a=%zz", &[])) else {
            panic!("a query Rack cannot parse is a 400");
        };
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(matches!(
            door.read(&get(
                "/privacy?page=2&x[]=1",
                &[("x-requested-with", "XMLHttpRequest")]
            )),
            Entry::Visit(_)
        ));
    }

    #[tokio::test]
    async fn a_signed_in_header_on_a_public_page() {
        let site = Arc::new(Site::for_tests("public-test-not-a-secret"));
        let door = Door::for_tests(site.clone());
        let Entry::Visit(lenient) = door.read(&get("/privacy?locale=en", &[])) else {
            panic!("a visit");
        };
        let mut visit = lenient.visit;
        door.print_tokens(&mut visit).expect("tokens");
        let viewer = Viewer {
            email: "user@example.com".into(),
            coach: true,
            jobs: false,
            billing: true,
            credit_balance: Some("1,250".into()),
        };
        for template in ["pages/privacy.html", "seo/cities_index.html"] {
            let page = minijinja::value::merge_maps([
                Viewer::context(Some(&viewer), &visit),
                minijinja::context! {
                    privacy_version => "2026-01-01",
                    privacy_last_updated => "01/01/2026",
                    cities => Vec::<Value>::new(),
                    job_count => 0,
                    page_title => "t",
                    meta_description => "d",
                },
            ]);
            let html = site
                .views
                .render(template, visit.context(page))
                .expect("the page");
            assert!(html.contains("title=\"user@example.com\""), "{template}");
            assert!(html.contains("action=\"/auth/logout\""), "{template}");
            assert!(html.contains("href=\"/coach\""), "{template}");
            assert!(!html.contains("href=\"/my-jobs\""), "{template}");
            assert!(
                html.contains("data-testid=\"header-credit-chip\""),
                "{template}"
            );
            assert!(
                !html.contains(">Log in<") && !html.contains("href=\"/login\""),
                "{template}"
            );
        }
    }

    #[test]
    fn remember_me_as_devise_checks_it() {
        let now = std::time::UNIX_EPOCH + std::time::Duration::from_secs(2_000_000_000);
        let token = |generated_at: &str, value: &str| RememberToken {
            id: 1,
            remember_value: value.into(),
            generated_at: generated_at.into(),
        };
        let salt = "$2a$12$abcdefghijklmnopqrstuv";
        // `remember_created_at` is nil for everyone this app signs in: never remembered.
        assert!(!remember_me(&token("1999999000.5", salt), salt, None, now));
        assert!(remember_me(
            &token("1999999000.5", salt),
            salt,
            Some(1_999_998_000.0),
            now
        ));
        assert!(!remember_me(
            &token("1999999000.5", "other"),
            salt,
            Some(1_999_998_000.0),
            now
        ));
        // Older than `remember_for`, or a form `time_from_json` would hand to `Time.parse`.
        assert!(!remember_me(
            &token("1000000000.5", salt),
            salt,
            Some(900_000_000.0),
            now
        ));
        assert!(!remember_me(
            &token("2033-05-18", salt),
            salt,
            Some(1_999_998_000.0),
            now
        ));
    }
}
