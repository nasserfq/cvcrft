//! `/test-login`: TestLoginsController (packs/accounts/app/controllers/test_logins_controller.rb,
//! `TestLogin` in packs/accounts/app/services/test_login.rb): the one test account signs in with
//! the `TEST_LOGIN_TOKEN` secret instead of an emailed code.
//!
//! On only while `TestLogin.enabled?` (a `TEST_LOGIN_TOKEN` of 32+ characters and a
//! `TEST_USER_EMAIL`, read at start as the deploy sets them). Otherwise every request gets
//! `require_enabled`'s `head :not_found` (after `allow_browser` and `switch_locale`, as the
//! callbacks run): Rust answers it for a visitor `Visit::read` serves, with the cookies Rails
//! writes; other requests go to Rails, or, with no Rails (`SEERA_ORIGINAL=none`), get the same
//! empty 404. When on, for a visitor who is not signed in:
//!
//! - `GET /test-login` (`show`): the token form (`show.html.erb`, `layout false`), `no-store`.
//! - `POST /test-login` (`create`), after the forgery check (a failure is Rails'): `rate_limit`
//!   `test-login-ip` (5 per 10 minutes per `request.remote_ip`, in Solid Cache; past it the form
//!   again with "too many attempts", 429), then `TestLogin.valid_token?` (a constant-time compare
//!   of the SHA-256 digests, as `ActiveSupport::SecurityUtils.secure_compare` of the hex digests):
//!   a wrong token is the form with "that token didn't work", 401, and a warning in the log; the
//!   right one is `find_or_create_otp_user(TestLogin.email)`, `record_privacy_consent!` when the
//!   user has none, Devise's `sign_in` on the session and the redirect to `/resumes/new`. No
//!   analytics event: the page and the action track nothing, as in Rails.
//!
//! With no Rails (`SEERA_ORIGINAL=none`), a signed-in visitor (a flash in the session too, which
//! neither action reads) gets what the controller gives anyone, which never asks who is signed in:
//! `switch_locale` settles the locale from the session's user (`Visit::settle_session_user`), the
//! form, and on the right token Devise's `sign_in`, which does nothing more than
//! `expire_data_after_sign_in!` when the test user is the one signed in already, and otherwise
//! puts the test user in the session (a new session id).
//!
//! Rails keeps signed-in visitors, sessions with a flash or a return path on the page, other query
//! keys, an `Accept` the page would not answer as HTML, a body Rust does not read as Rack does, and
//! an email `TestLogin.email` would read otherwise (not ASCII, not an address `find_or_create_by!`
//! would save): the unit stays off then. Everything that could send a request to Rails is decided
//! before the rate limit's write. The token is never logged.
//!
//! With no Rails (`SEERA_ORIGINAL=none`), a post the forgery check refuses (a stale form, another
//! origin) gets what `ActionController::InvalidAuthenticityToken` gets, public/422.html. With no
//! Rails also: `show` for any visit `html::public::Door` reads (a flash, which the page never
//! reads and so stays, other query keys, a remember-me cookie) that asks for HTML; a post with
//! other plain fields (ignored, `otp::Posted`); and a post that asks for JSON or XML, whose form
//! (`render :show` after a wrong token or the rate limit) has no such template:
//! `ActionView::MissingTemplate`, PublicExceptions' 500, after the counter's write.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use super::html::public::{Door, Entry};
use super::html::{self, Site, Visit};
use super::not_found::ExceptionFormat;
use super::otp::verify::{devise_password, sign_up_name};
use super::otp::{Posted, privacy_policy_version, read_body, valid_email};
use crate::effects::pg::{Databases, timestamp};
use crate::effects::solid_cache::{self, namespaced};
use crate::original::{self, Original};
use crate::rails_session::{PgUsers, WardenUser};

/// Kill switch: `RUST_ANYTHING_UNIT_TEST_LOGIN=original` leaves `/test-login` to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_TEST_LOGIN";

pub const PATH: &str = "/test-login";

/// `TestLogin::MIN_TOKEN_LENGTH`.
const MIN_TOKEN_LENGTH: usize = 32;
/// `rate_limit to: 5, within: 10.minutes, name: "test-login-ip"`.
const LIMIT: i64 = 5;
const WITHIN: Duration = Duration::from_secs(600);
/// `Rails.env`, the cache's namespace (config/cache.yml).
const RAILS_ENV: &str = "production";
/// `no_store`.
const NO_STORE: &str = "no-store";
/// `new_resume_path`.
const NEW_RESUME_PATH: &str = "/resumes/new";
/// The form's fields.
const FIELDS: [&str; 2] = ["authenticity_token", "token"];
/// The texts the page prints, checked at start for both locales.
const TEXTS: [&str; 7] = [
    "ux_i18n.test_login.title",
    "ux_i18n.test_login.token",
    "ux_i18n.test_login.invalid",
    "ux_i18n.auth.too_many_attempts",
    "auth.login_title",
    "site.name",
    "social_auth.default_name",
];

/// A `create` Rust answers, as read before the first write.
struct Plan {
    visit: Visit,
    base: String,
    remote_ip: String,
    /// `params[:token].to_s`.
    given: String,
    /// The `test-login-ip` counter's key.
    key: String,
    /// The format of a request that does not ask for HTML (no Rails behind the front door):
    /// `render :show` raises `ActionView::MissingTemplate` for it.
    no_template: Option<ExceptionFormat>,
}

pub struct TestLogin {
    site: Arc<Site>,
    db: Databases,
    /// `Digest::SHA256.digest(TestLogin.token)`: only the digest is kept.
    token_digest: [u8; 32],
    /// `TestLogin.email`.
    email: String,
    /// `PrivacyPolicy::VERSION`.
    privacy_policy_version: String,
    /// public/500.html, what Rails sends when the action raises.
    error_page: Bytes,
    /// public/422.html, what Rails sends when the forgery check fails.
    forgery_page: Bytes,
    /// `TestLogin.enabled?`: when false every request is `head :not_found`.
    enabled: bool,
    /// The users `switch_locale` finds for a signed-in visitor: only with no Rails behind the
    /// front door (Rails answers signed-in visitors otherwise).
    users: Option<PgUsers>,
    /// With no Rails behind the front door: the visits `show` reads as public pages do.
    door: Option<Arc<Door>>,
}

/// Why the test login is off (`TestLogin.enabled?` false): not a port problem. `load` then gives
/// the unit that answers `head :not_found`, and says so in the log (never with an `off:`).
pub const NOT_SET_UP: &str = "the test login is not set up (TEST_LOGIN_TOKEN, TEST_USER_EMAIL)";

impl TestLogin {
    /// The unit, answering `head :not_found` when the test login is off (`TestLogin.enabled?`
    /// false). `Err` (the unit stays off, Rails answers) when it is set up in a way this port
    /// does not read as Rails does.
    pub fn load(
        root: &Path,
        site: Arc<Site>,
        db: Databases,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, String> {
        let token = env("TEST_LOGIN_TOKEN").unwrap_or_default();
        // `ENV.fetch("TEST_USER_EMAIL", "").strip.downcase`, for ASCII only.
        let raw_email = env("TEST_USER_EMAIL").unwrap_or_default();
        if !raw_email.is_ascii() || raw_email.contains('\0') {
            return Err("TEST_USER_EMAIL is not plain ASCII".into());
        }
        let email = raw_email
            .trim_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r'])
            .to_ascii_lowercase();
        if token.chars().count() < MIN_TOKEN_LENGTH || email.is_empty() {
            eprintln!("front door: {SWITCH}: {NOT_SET_UP}; Rust answers its 404");
            return Ok(Self {
                site,
                db,
                token_digest: [0; 32],
                email: String::new(),
                privacy_policy_version: String::new(),
                error_page: Bytes::new(),
                forgery_page: Bytes::new(),
                enabled: false,
                users: None,
                door: None,
            });
        }
        if !valid_email(&email) {
            return Err("TEST_USER_EMAIL is not an address User would save".into());
        }
        if env("RAILS_ENV").as_deref() != Some(RAILS_ENV) {
            return Err("RAILS_ENV is not production: the rate limit counts elsewhere".into());
        }
        for locale in ["ar", "en"] {
            for key in TEXTS {
                site.views.text(locale, key)?;
            }
        }
        let read = |name: &str| {
            let path = root.join(name);
            std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))
        };
        let error_page = read("public/500.html")?;
        let forgery_page = read("public/422.html")?;
        Ok(Self {
            site,
            db,
            token_digest: Sha256::digest(token.as_bytes()).into(),
            email,
            privacy_policy_version: privacy_policy_version()?,
            error_page: Bytes::from(error_page),
            forgery_page: Bytes::from(forgery_page),
            enabled: true,
            users: super::not_found::no_original().then(PgUsers::from_env),
            door: None,
        })
    }

    /// Answers what Rails would take when no Rails is behind the front door.
    pub fn with_door(mut self, door: Option<Arc<Door>>) -> Self {
        self.door = door;
        self
    }

    /// `show` for a visit only `Door` reads, with no Rails behind the front door. `None` for a
    /// visit that does not ask for HTML (Rails' answer is not ported).
    async fn show_lenient(&self, door: &Door, req: Request) -> Option<Response> {
        let mut lenient = match door.read(&req) {
            Entry::Answer(response) => return Some(response),
            Entry::Visit(lenient) => lenient,
        };
        drop(req);
        if door.not_acceptable(&lenient).is_some() {
            return None;
        }
        if let Err(response) = door.current_user(&mut lenient).await {
            return Some(response);
        }
        let mut visit = lenient.visit;
        if let Err(response) = door.print_tokens(&mut visit) {
            return Some(response);
        }
        self.form(visit, None, StatusCode::OK)
    }

    /// `TestLogin.valid_token?(given)`: the digests compared in constant time.
    fn valid_token(&self, given: &str) -> bool {
        let given: [u8; 32] = Sha256::digest(given.as_bytes()).into();
        bool::from(given.ct_eq(&self.token_digest))
    }

    /// `render :show, locals: { error: }, status:`.
    fn form(&self, visit: Visit, error: Option<String>, status: StatusCode) -> Option<Response> {
        let form_token = visit.form_token(PATH, "post")?;
        let context = visit.context(minijinja::context! {
            error => error,
            form_token => form_token,
        });
        let body = self
            .site
            .views
            .render("test_logins/show.html", context)
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .ok()?;
        visit.respond_page_status(&self.site, body, NO_STORE, status)
    }

    /// `ActionController::InvalidAuthenticityToken`, not rescued here, with no Rails behind the
    /// front door: ShowExceptions' public/422.html for an HTML request (no cookies: the error
    /// skips the session and the locale). `None` for a post that passes the check, or one Rust
    /// does not read.
    fn forgery(&self, req: &Request, body: &[u8]) -> Option<Response> {
        if !super::not_found::no_original() {
            return None;
        }
        let (mut visit, _) = Posted::forgery(
            req,
            body,
            PATH,
            &FIELDS,
            &self.site,
            Visit::read_anonymous_form,
        )
        .or_else(|| {
            Posted::forgery(
                req,
                body,
                PATH,
                &FIELDS,
                &self.site,
                Visit::read_signed_in_form_flashed,
            )
        })?;
        visit.render_html_from_form(req.headers())?;
        Some(html::public_exception(
            StatusCode::UNPROCESSABLE_ENTITY,
            &self.forgery_page,
            false,
            Some(visit.request_id()),
            visit.started(),
        ))
    }

    fn server_error(&self, visit: &Visit) -> Response {
        html::public_exception(
            StatusCode::INTERNAL_SERVER_ERROR,
            &self.error_page,
            false,
            Some(visit.request_id()),
            visit.started(),
        )
    }

    /// `require_enabled`'s `head :not_found` while the test login is off: no body, `no-cache`,
    /// `text/html`, the locale and session cookies `switch_locale` and the session store write.
    fn not_found(&self, req: &Request) -> Option<Response> {
        let visit = Visit::read(req, self.site.keys())?;
        visit.head_status(&self.site, StatusCode::NOT_FOUND)
    }

    /// The visit `show` answers: one `Visit::read` serves, or with no Rails a signed-in one
    /// (read before any `await`: the request's body is not `Sync`).
    fn read_show(&self, req: &Request) -> Option<Visit> {
        Visit::read(req, self.site.keys())
            .or_else(|| self.read_signed_in(req).map(|(visit, ..)| visit))
    }

    /// `show`: the form.
    async fn show(&self, mut visit: Visit) -> Option<Response> {
        if visit.warden_user().is_some() {
            if let Err(response) = self.settle(&mut visit).await {
                return Some(response);
            }
            visit.print_tokens()?;
        }
        self.form(visit, None, StatusCode::OK)
    }

    /// A signed-in visitor's page (a flash in the session too), only with no Rails behind the
    /// front door.
    fn read_signed_in(&self, req: &Request) -> Option<(Visit, WardenUser, html::Flash)> {
        self.users.as_ref()?;
        Visit::read_signed_in_flashed(req, self.site.keys(), &[])
    }

    /// `switch_locale` for a session naming a user (`Visit::settle_session_user`): `Err` is the
    /// 500 page a database failure gives.
    async fn settle(&self, visit: &mut Visit) -> Result<(), Response> {
        let Some(users) = &self.users else {
            return Ok(());
        };
        visit
            .settle_session_user(users, self.db.primary())
            .await
            .map_err(|why| {
                eprintln!("front door: {SWITCH}: finding the signed-in user: {why}");
                self.server_error(visit)
            })
    }

    /// What `create` needs, read before anything is written. `None`: Rails answers.
    fn plan(&self, req: &Request, body: &[u8]) -> Option<Plan> {
        let read = |reader| Posted::read_with(req, body, PATH, &FIELDS, &self.site, reader);
        let posted = read(Visit::read_anonymous_form).or_else(|| {
            self.users.as_ref()?;
            read(Visit::read_signed_in_form_flashed)
        })?;
        let given = posted.param("token").unwrap_or("").to_string();
        let key = namespaced(
            RAILS_ENV,
            &format!("rate-limit:test_logins:test-login-ip:{}", posted.remote_ip),
        )?;
        let Posted {
            mut visit,
            base,
            remote_ip,
            ..
        } = posted;
        // The form a failure renders prints the request's `Vary`: decided before any write.
        let no_template = match visit.render_html_from_form(req.headers()) {
            Some(()) => None,
            None if super::not_found::no_original() => Some(template_less(req.headers())?),
            None => return None,
        };
        Some(Plan {
            visit,
            base,
            remote_ip,
            given,
            key,
            no_template,
        })
    }

    /// `create`, from the rate limit on. `None` (Rails answers) only while nothing is written.
    async fn create(&self, plan: Plan) -> Option<Response> {
        let Plan {
            mut visit,
            base,
            remote_ip,
            given,
            key,
            no_template,
        } = plan;
        // `switch_locale` runs around the action, before the rate limit.
        if let Err(response) = self.settle(&mut visit).await {
            return Some(response);
        }
        let count = self
            .count(&key)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: rate limit: {why}"))
            .ok()??;
        let refused = count > LIMIT || !self.valid_token(&given);
        if let (true, Some(format)) = (refused, no_template) {
            if count <= LIMIT {
                eprintln!("front door: {SWITCH}: [test-login] rejected token from ip={remote_ip}");
            }
            // `render :show` finds no template for the format.
            return Some(super::not_found::exception(
                StatusCode::INTERNAL_SERVER_ERROR,
                format,
                false,
                Some(visit.request_id()),
                visit.started(),
            ));
        }
        if count > LIMIT {
            let text = self.text(visit.locale, "ux_i18n.auth.too_many_attempts");
            return self.form(visit, Some(text), StatusCode::TOO_MANY_REQUESTS);
        }
        if !self.valid_token(&given) {
            eprintln!("front door: {SWITCH}: [test-login] rejected token from ip={remote_ip}");
            let text = self.text(visit.locale, "ux_i18n.test_login.invalid");
            return self.form(visit, Some(text), StatusCode::UNAUTHORIZED);
        }
        match self.sign_up(visit.locale).await {
            Ok((id, encrypted_password)) => {
                // `sign_in`: nothing but `expire_data_after_sign_in!` for the user already in.
                match visit.warden_user() {
                    Some(signed_in) if signed_in.id == id => visit.expire_data_after_sign_in(),
                    _ => visit.sign_in_user(id, &encrypted_password),
                }
                eprintln!("front door: {SWITCH}: [test-login] signed in test user id={id}");
                let mut response =
                    visit.redirect(&self.site, &format!("{base}{NEW_RESUME_PATH}"))?;
                response
                    .headers_mut()
                    .insert(header::CACHE_CONTROL, HeaderValue::from_static(NO_STORE));
                Some(response)
            }
            Err(why) => {
                // Not rescued in the action: Rails' 500 page.
                eprintln!("front door: {SWITCH}: signing in the test user: {why}");
                Some(self.server_error(&visit))
            }
        }
    }

    fn text(&self, locale: &str, key: &str) -> String {
        self.site.views.text(locale, key).unwrap_or_default()
    }

    /// The `test-login-ip` increment. `Ok(None)` when its entry holds what Rust cannot read.
    async fn count(&self, key: &str) -> Result<Option<i64>, sqlx::Error> {
        let mut tx = self.db.cache().begin().await?;
        match solid_cache::increment(&mut tx, key, WITHIN, SystemTime::now()).await? {
            Some(count) => {
                tx.commit().await?;
                solid_cache::track_writes(self.db.cache(), 1);
                Ok(Some(count))
            }
            None => {
                tx.rollback().await?;
                Ok(None)
            }
        }
    }

    /// `find_or_create_otp_user(TestLogin.email)`, then `record_privacy_consent!` unless the user
    /// accepted the policy already: the user's id and `encrypted_password` (Warden's salt).
    async fn sign_up(&self, locale: &str) -> Result<(i64, String), String> {
        let db = self.db.primary();
        let (id, encrypted_password, accepted) = match self.find_user().await? {
            Some(user) => user,
            None => {
                let name = sign_up_name(&self.email)
                    .map(str::to_string)
                    .unwrap_or_else(|| self.text(locale, "social_auth.default_name"));
                let encrypted_password = tokio::task::spawn_blocking(devise_password)
                    .await
                    .map_err(|e| e.to_string())??;
                let now = timestamp(SystemTime::now());
                let created: Option<i64> = sqlx::query_scalar(
                    "INSERT INTO \"users\" (\"email\", \"name\", \"created_at\", \"updated_at\", \
                     \"encrypted_password\") VALUES ($1, $2, $3::timestamp, $3::timestamp, $4) \
                     ON CONFLICT (\"email\") DO NOTHING RETURNING \"id\"",
                )
                .bind(&self.email)
                .bind(&name)
                .bind(&now)
                .bind(&encrypted_password)
                .fetch_optional(db)
                .await
                .map_err(|e| e.to_string())?;
                match created {
                    Some(id) => (id, encrypted_password, false),
                    // Another sign-in created the account at the same moment.
                    None => self
                        .find_user()
                        .await?
                        .ok_or_else(|| "the new user is gone".to_string())?,
                }
            }
        };
        if !accepted {
            sqlx::query(
                "UPDATE \"users\" SET \"privacy_accepted_at\" = $1::timestamp, \
                 \"privacy_policy_version\" = $2 WHERE \"users\".\"id\" = $3",
            )
            .bind(timestamp(SystemTime::now()))
            .bind(&self.privacy_policy_version)
            .bind(id)
            .execute(db)
            .await
            .map_err(|e| e.to_string())?;
        }
        Ok((id, encrypted_password))
    }

    /// The user, its `encrypted_password` and whether `privacy_accepted_at` is set.
    async fn find_user(&self) -> Result<Option<(i64, String, bool)>, String> {
        sqlx::query_as(
            "SELECT \"users\".\"id\", \"users\".\"encrypted_password\", \
             \"users\".\"privacy_accepted_at\" IS NOT NULL FROM \"users\" \
             WHERE \"users\".\"email\" = $1 LIMIT 1",
        )
        .bind(&self.email)
        .fetch_optional(self.db.primary())
        .await
        .map_err(|e| e.to_string())
    }
}

pub async fn serve(
    unit: Arc<TestLogin>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    if req.uri().path() != PATH {
        return original::fallback("test_login", "declined", State(original), req).await;
    }
    if !unit.enabled {
        if let Some(response) = unit.not_found(&req) {
            return response;
        }
        if super::not_found::no_original() {
            // No Rails to read the rest (a POST, a signed-in visitor, other query keys): the
            // same empty 404, with what every answer carries.
            return bare_not_found(&req);
        }
        return original::fallback("test_login", "off", State(original), req).await;
    }
    if req.method() == axum::http::Method::POST {
        let (req, body) = match read_body(req).await {
            Ok(read) => read,
            Err(response) => return response,
        };
        if let Some(body) = body {
            if let Some(plan) = unit.plan(&req, &body)
                && let Some(response) = unit.create(plan).await
            {
                return response;
            }
            if let Some(response) = unit.forgery(&req, &body) {
                return response;
            }
        }
        return original::fallback("test_login", "declined", State(original), req).await;
    }
    if let Some(visit) = unit.read_show(&req) {
        if let Some(response) = unit.show(visit).await {
            return response;
        }
    } else if let Some(door) = &unit.door
        && req.method() == axum::http::Method::GET
    {
        let (parts, body) = req.into_parts();
        let copy = Request::from_parts(parts.clone(), axum::body::Body::empty());
        if let Some(response) = unit.show_lenient(door, copy).await {
            return response;
        }
        return original::fallback(
            "test_login",
            "declined",
            State(original),
            Request::from_parts(parts, body),
        )
        .await;
    }
    original::fallback("test_login", "declined", State(original), req).await
}

/// The format of a post whose `Accept` is exactly JSON or XML, which `render :show` has no
/// template for (`None`: any other, not ported).
fn template_less(headers: &axum::http::HeaderMap) -> Option<ExceptionFormat> {
    let mut accepts = headers.get_all(header::ACCEPT).iter();
    match (accepts.next()?.to_str().ok()?, accepts.next()) {
        ("application/json", None) => Some(ExceptionFormat::Json),
        ("application/xml" | "text/xml", None) => Some(ExceptionFormat::Xml),
        _ => None,
    }
}

/// `head :not_found` for a request `Visit::read` does not read, with no Rails behind the front
/// door: no body, `no-cache`, HSTS, the request id and runtime.
fn bare_not_found(req: &Request) -> Response {
    let started = std::time::Instant::now();
    let mut response = Response::new(axum::body::Body::empty());
    *response.status_mut() = StatusCode::NOT_FOUND;
    let out = response.headers_mut();
    out.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html"));
    out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    out.insert(header::STRICT_TRANSPORT_SECURITY, crate::headers::HSTS);
    let id = crate::headers::request_id(req.headers())
        .or_else(|| HeaderValue::from_str(&uuid::Uuid::new_v4().to_string()).ok());
    if let Some(id) = id {
        out.insert("x-request-id", id);
    }
    out.insert("x-runtime", crate::headers::runtime(started));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(token: &str, email: &str) -> Result<TestLogin, String> {
        let env = [
            ("TEST_LOGIN_TOKEN", token.to_string()),
            ("TEST_USER_EMAIL", email.to_string()),
            ("RAILS_ENV", "production".to_string()),
        ];
        TestLogin::load(
            Path::new(original::ROOT),
            Arc::new(Site::for_tests("test-login-not-a-secret")),
            Databases::from_env(),
            |name| env.iter().find(|(k, _)| *k == name).map(|(_, v)| v.clone()),
        )
    }

    #[tokio::test]
    async fn off_unless_rails_would_turn_it_on() {
        let long = "x".repeat(32);
        let off = |unit: Result<TestLogin, String>| unit.is_ok_and(|unit| !unit.enabled);
        assert!(off(unit(&"x".repeat(31), "tester@example.com")));
        assert!(off(unit(&long, "")));
        assert!(off(unit(&long, "   ")));
        assert!(unit(&long, "not an email").is_err());
        assert!(unit(&long, "té@example.com").is_err());
        let on = unit(&long, "  Tester@Example.COM ").expect("on");
        assert!(on.enabled);
        assert_eq!(on.email, "tester@example.com");
        // Characters, not bytes: 32 Arabic letters are enough.
        assert!(unit(&"س".repeat(32), "tester@example.com").is_ok());
    }

    #[tokio::test]
    async fn compares_tokens_as_test_login_does() {
        let token = "0123456789abcdef0123456789abcdef";
        let on = unit(token, "tester@example.com").expect("on");
        assert!(on.valid_token(token));
        assert!(!on.valid_token(""));
        assert!(!on.valid_token(&token[..31]));
        assert!(!on.valid_token(&format!("{token} ")));
        assert!(!on.valid_token("0123456789ABCDEF0123456789abcdef"));
    }

    /// A signed-in visitor (a flash too): Rails' while it is there; with no Rails the form, and a
    /// stale form's post gets public/422.html as for anyone.
    #[tokio::test]
    async fn serves_signed_in_visitors_without_rails() {
        let secret = "test-login-not-a-secret";
        let keys = crate::rails_session::Keys::derive(secret);
        let session = serde_json::json!({
            "session_id": "abc123",
            "_csrf_token": crate::rails_session::generate_csrf_token(),
            "warden.user.user.key": [[7], "$2a$12$abcdefghijklmnopqrstuu"],
            "flash": {"discard": [], "flashes": {"notice": "Signed in"}},
        });
        let raw = keys.write_encrypted("_cvcraft_session", &session, None);
        let cookie = format!("_cvcraft_session={}", crate::rails_session::escape(&raw));
        let request = |method: axum::http::Method| {
            let post = method == axum::http::Method::POST;
            let mut builder = axum::http::Request::builder()
                .method(method)
                .uri(PATH)
                .header(header::COOKIE, cookie.as_str())
                .header(header::HOST, "localhost")
                .header(header::ACCEPT, "text/html");
            if post {
                builder = builder
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .header(header::ORIGIN, "http://localhost");
            }
            builder.body(axum::body::Body::empty()).expect("a request")
        };
        let body = b"authenticity_token=stale&token=x";
        let with_rails = unit(&"x".repeat(32), "tester@example.com").expect("on");
        assert!(
            with_rails
                .read_show(&request(axum::http::Method::GET))
                .is_none()
        );
        assert!(
            with_rails
                .forgery(&request(axum::http::Method::POST), body)
                .is_none()
        );

        super::super::not_found::without_original_on_this_thread();
        let unit = unit(&"x".repeat(32), "tester@example.com").expect("on");
        let visit = unit
            .read_show(&request(axum::http::Method::GET))
            .expect("the form for a signed-in visitor");
        assert_eq!(visit.warden_user().map(|user| user.id), Some(7));
        let response = unit
            .forgery(&request(axum::http::Method::POST), body)
            .expect("the forgery check's page");
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert!(response.headers().get(header::SET_COOKIE).is_none());
    }

    #[tokio::test]
    async fn shows_the_form_to_what_the_door_reads_without_rails() {
        super::super::not_found::without_original_on_this_thread();
        let site = Arc::new(Site::for_tests("test-login-not-a-secret"));
        let door = Arc::new(Door::for_tests(site));
        let unit = Arc::new(
            unit(&"x".repeat(32), "tester@example.com")
                .expect("on")
                .with_door(Some(door)),
        );
        let keys = crate::rails_session::Keys::derive("test-login-not-a-secret");
        let session = serde_json::json!({
            "session_id": "abc123",
            "flash": {"discard": [], "flashes": {"alert": "Kept"}},
        });
        let raw = keys.write_encrypted("_cvcraft_session", &session, None);
        let cookie = format!("_cvcraft_session={}", crate::rails_session::escape(&raw));
        let get = |target: &str, accept: &str| {
            axum::http::Request::builder()
                .uri(target)
                .header(header::COOKIE, cookie.as_str())
                .header(header::HOST, "localhost")
                .header(header::ACCEPT, accept)
                .body(axum::body::Body::empty())
                .expect("a request")
        };
        let browser = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";
        for target in [PATH, "/test-login?token=x"] {
            let response = serve(unit.clone(), State(Original::none()), get(target, browser)).await;
            assert_eq!(response.status(), StatusCode::OK, "{target}");
            assert_eq!(response.headers()[header::CACHE_CONTROL], NO_STORE);
            // The page never reads the flash: the session written again still holds it.
            let written = response
                .headers()
                .get_all(header::SET_COOKIE)
                .iter()
                .filter_map(|c| c.to_str().ok())
                .find(|c| c.starts_with("_cvcraft_session="))
                .and_then(|c| c.split(';').next())
                .expect("the session")
                .to_string();
            let mut sent = axum::http::HeaderMap::new();
            sent.insert(header::COOKIE, written.parse().expect("a header"));
            let read = keys
                .read_session(&sent, std::time::SystemTime::now())
                .expect("a session Rails can read");
            assert_eq!(read.data["flash"]["flashes"]["alert"], "Kept");
        }
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(header::ACCEPT, HeaderValue::from_static("application/json"));
        assert!(matches!(
            template_less(&headers),
            Some(ExceptionFormat::Json)
        ));
        headers.insert(header::ACCEPT, HeaderValue::from_static("text/plain"));
        assert!(template_less(&headers).is_none());
    }
}
