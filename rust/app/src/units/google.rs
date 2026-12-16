//! Google sign-in: OmniAuth's two phases for `google_oauth2` (omniauth 2.1, omniauth-oauth2 1.9,
//! omniauth-google-oauth2 1.2, oauth2 2.0 over Faraday 2 and Net::HTTP) and the callback action
//! (packs/accounts/app/controllers/users/omniauth_callbacks_controller.rb with SocialSignIn), for a
//! visitor who is not signed in.
//!
//! `POST /users/auth/google_oauth2` (the request phase, a Rack middleware): the forgery check
//! (omniauth-rails_csrf_protection, as `verified_request?`), then what Rails stores in the session
//! (`omniauth.params` `{}`, `social_privacy_consent`, `social_return_to` from
//! `before_request_phase`, `omniauth.origin` from `Referer` unless it is this path, a new
//! `omniauth.state` of `SecureRandom.hex(24)`) and `Rack::Response#redirect` to Google's authorize
//! URL with Faraday's sorted, escaped query.
//!
//! `GET /users/auth/google_oauth2/callback`: the state compared in constant time (Rails answers a
//! mismatch, a missing code, an `error`, an unknown parameter, anything before Google is called),
//! then Google's three calls in Rails' order (the code's grant with the client's Basic
//! credentials, `tokeninfo`, `userinfo` with the Bearer token), the ID token's claims checked as
//! `JWT::Claims.verify_payload!` does (required `iss aud exp sub`, the issuers, the client id, 60 s
//! of leeway on `exp` and `nbf`; no signature, as the strategy), and SocialSignIn: the linked
//! identity, else the verified email's user (`LOWER(email)`), else a new user (BCrypt at Devise's
//! cost, the request's locale, the display name rule) and identity in one transaction; consent as
//! `finish` records or demands it. Then Devise's `sign_in` (new session id, Warden user), the
//! flash and the redirect; a refusal or an OmniAuth failure (`fail!`, logged at error level, so a
//! Sentry log with a DSN) goes to `/login` with the return path.
//!
//! Once the code is sent to Google Rust answers whatever happens: Google takes a code once.
//! Rails keeps everything decided before: a return path Rails would refuse in a header, any session or query Rust does not read.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use base64::Engine as _;
use serde_json::{Map, Value as Json};

use super::buy::moyasar::{Rb, inflate, net_error, parse};
use super::html::{self, Site, Visit};
use super::otp::verify::{devise_password, safe_return_to};
use super::otp::{Posted, login_path, privacy_policy_version, read_body, ruby_blank, valid_email};
use crate::effects::https::{native_roots, tls_config};
use crate::effects::pg::{Databases, timestamp};
use crate::effects::posthog::{Analytics, RequestFacts};
use crate::effects::sentry::{RequestTrace, Sentry};
use crate::effects::sentry_report::{Reporter, RubyError, Scope};
use crate::original::{self, Original};

/// Kill switch: `RUST_ANYTHING_UNIT_GOOGLE_SIGN_IN=original` leaves both paths to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_GOOGLE_SIGN_IN";

pub const REQUEST_PATH: &str = "/users/auth/google_oauth2";
pub const CALLBACK_PATH: &str = "/users/auth/google_oauth2/callback";

const PROVIDER: &str = "google_oauth2";
const TRANSACTION: &str = "Users::OmniauthCallbacksController#google_oauth2";

/// The login page's Google form.
const FIELDS: [&str; 3] = ["authenticity_token", "privacy_consent", "return_to"];

/// What Google adds to the callback besides `state` and `code`; OmniAuth reads none of them.
const CALLBACK_QUERY: [&str; 8] = [
    "state",
    "code",
    "scope",
    "authuser",
    "prompt",
    "hd",
    "iss",
    "session_state",
];

/// `ALLOWED_ISSUERS`, `REQUIRED_ID_TOKEN_CLAIMS` and `jwt_leeway`.
const ALLOWED_ISSUERS: [&str; 2] = ["accounts.google.com", "https://accounts.google.com"];
const REQUIRED_CLAIMS: [&str; 4] = ["iss", "aud", "exp", "sub"];
const JWT_LEEWAY: i64 = 60;

/// Net::HTTP's own `Accept-Encoding` (it inflates what it asked for).
const ACCEPT_ENCODING: &str = "gzip;q=1.0,deflate;q=0.6,identity;q=0.3";

/// Where a signed-in user goes with no return path: `new_resume_path`.
const NEW_RESUME_PATH: &str = "/resumes/new";

/// The flash texts, read at start for both locales.
const TEXTS: [&str; 7] = [
    "ux_i18n.auth.signed_in",
    "social_auth.failed",
    "pdpl_consent.required",
    "social_auth.errors.no_email",
    "social_auth.errors.email_unverified",
    "social_auth.errors.invalid",
    "social_auth.default_name",
];

/// One of Google's endpoints as Net::HTTP reaches it.
struct Endpoint {
    url: String,
    /// `Host` as Net::HTTP writes it: the port only when it is not the scheme's.
    host: String,
    /// Host and port as Net::HTTP names them in its errors.
    address: (String, u16),
}

impl Endpoint {
    fn read(url: &str) -> Result<Self, String> {
        let (rest, default_port) = if let Some(rest) = url.strip_prefix("https://") {
            (rest, 443)
        } else if let Some(rest) = url.strip_prefix("http://") {
            (rest, 80)
        } else {
            return Err(format!("{url:?}: not http:// or https://"));
        };
        let (authority, path) = match rest.find('/') {
            Some(at) => rest.split_at(at),
            None => (rest, ""),
        };
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => (host, port.parse::<u16>().map_err(|e| e.to_string())?),
            None => (authority, default_port),
        };
        let plain = |text: &str, extra: &[u8]| {
            text.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || extra.contains(&b))
        };
        if host.is_empty() || !plain(host, b"") || !plain(path, b"/_~") {
            return Err(format!("{url:?}: not a plain URL"));
        }
        Ok(Self {
            url: url.to_string(),
            host: if port == default_port {
                host.to_string()
            } else {
                format!("{host}:{port}")
            },
            address: (host.to_string(), port),
        })
    }
}

/// What the unit loads at start.
pub struct Google {
    site: Arc<Site>,
    db: Databases,
    sentry: Sentry,
    reporter: Option<Reporter>,
    client_id: String,
    /// `Authorization: Basic base64(id:secret)` for the code's grant.
    basic: String,
    authorize_url: String,
    token: Endpoint,
    tokeninfo: Endpoint,
    userinfo: Endpoint,
    /// `Faraday v<version>`, Faraday's `User-Agent`.
    agent: String,
    privacy_policy_version: String,
    error_page: axum::body::Bytes,
    client: reqwest::Client,
}

impl Google {
    /// `Err` (the unit stays off) when Rails has no Google sign-in (`GOOGLE_CLIENT_ID` or
    /// `GOOGLE_CLIENT_SECRET` blank: no route), when Faraday would go through a proxy, or for
    /// anything the unit cannot read as Rails does. `GOOGLE_OAUTH_URL` points both at a local
    /// fake Google (rust/fixtures/google-cross-check); unset, Google's own endpoints.
    pub fn load(
        root: &std::path::Path,
        site: Arc<Site>,
        db: Databases,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, String> {
        let client_id = env("GOOGLE_CLIENT_ID").unwrap_or_default();
        let secret = env("GOOGLE_CLIENT_SECRET").unwrap_or_default();
        if ruby_blank(&client_id) || ruby_blank(&secret) {
            return Err(
                "GOOGLE_CLIENT_ID or GOOGLE_CLIENT_SECRET is blank: no Google sign-in".into(),
            );
        }
        let (authorize_url, token, tokeninfo, userinfo) =
            match env("GOOGLE_OAUTH_URL").filter(|base| !ruby_blank(base)) {
                Some(base) => (
                    format!("{base}/o/oauth2/auth"),
                    format!("{base}/token"),
                    format!("{base}/oauth2/v3/tokeninfo"),
                    format!("{base}/oauth2/v3/userinfo"),
                ),
                None => (
                    "https://accounts.google.com/o/oauth2/auth".into(),
                    "https://oauth2.googleapis.com/token".into(),
                    "https://www.googleapis.com/oauth2/v3/tokeninfo".into(),
                    "https://www.googleapis.com/oauth2/v3/userinfo".into(),
                ),
            };
        let token = Endpoint::read(&token)?;
        let tokeninfo = Endpoint::read(&tokeninfo)?;
        let userinfo = Endpoint::read(&userinfo)?;
        Endpoint::read(&authorize_url)?;
        // Faraday takes the proxy for each URL's scheme from the environment (`find_proxy`).
        for endpoint in [&token, &tokeninfo, &userinfo] {
            let names: &[&str] = if endpoint.url.starts_with("https://") {
                &["https_proxy", "HTTPS_PROXY"]
            } else {
                &["http_proxy", "HTTP_PROXY"]
            };
            for name in names {
                if env(name).is_some_and(|v| !v.is_empty()) {
                    return Err(format!(
                        "{name} is set: Faraday would reach Google through it"
                    ));
                }
            }
        }
        for locale in ["ar", "en"] {
            for key in TEXTS {
                site.views.text(locale, key)?;
            }
        }
        let agent = faraday_agent(root)?;
        let privacy_policy_version = privacy_policy_version(root)?;
        let path = root.join("public/500.html");
        let error_page = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let sentry = Sentry::from_env(&env)?;
        let reporter = Reporter::from_sentry(&sentry)?;
        // Faraday sets no timeouts: Net::HTTP's 60 s open and read.
        let client = reqwest::Client::builder()
            .use_preconfigured_tls(tls_config(native_roots()))
            .no_proxy()
            .connect_timeout(Duration::from_secs(60))
            .read_timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
            .pool_max_idle_per_host(0)
            .build()
            .map_err(|e| e.to_string())?;
        let basic =
            base64::engine::general_purpose::STANDARD.encode(format!("{client_id}:{secret}"));
        Ok(Self {
            site,
            db,
            sentry,
            reporter,
            client_id,
            basic: format!("Basic {basic}"),
            authorize_url,
            token,
            tokeninfo,
            userinfo,
            agent,
            privacy_policy_version,
            error_page: axum::body::Bytes::from(error_page),
            client,
        })
    }

    fn text(&self, locale: &str, key: &str) -> String {
        self.site.views.text(locale, key).unwrap_or_default()
    }
}

/// `Faraday v<version>` from Gemfile.lock.
fn faraday_agent(root: &std::path::Path) -> Result<String, String> {
    let path = root.join("Gemfile.lock");
    let lock = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    lock.lines()
        .find_map(|line| {
            let version = line.strip_prefix("    faraday (")?.strip_suffix(')')?;
            version
                .bytes()
                .all(|b| b.is_ascii_digit() || b == b'.')
                .then(|| format!("Faraday v{version}"))
        })
        .ok_or_else(|| format!("{}: no faraday version", path.display()))
}

// The request phase

pub async fn serve_request(
    google: Arc<Google>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let (req, body) = match read_body(req).await {
        Ok(read) => read,
        Err(response) => return response,
    };
    if let Some(body) = body
        && let Some(response) = request_phase(&google, &req, &body)
    {
        return response;
    }
    original::fallback("google", "declined", State(original), req).await
}

fn request_phase(google: &Google, req: &Request, body: &[u8]) -> Option<Response> {
    // `request.GET` becomes `omniauth.params`, and the authorize options may come from it.
    if req.uri().query().is_some() {
        return None;
    }
    let posted = Posted::read_with(
        req,
        body,
        REQUEST_PATH,
        &FIELDS,
        &google.site,
        Visit::read_social_form,
    )?;
    // `before_request_phase` (config/initializers/omniauth.rb), after `omniauth.params`.
    let consent = posted.param("privacy_consent") == Some("1");
    let return_to = posted
        .param("return_to")
        .filter(|value| !ruby_blank(value))
        .map(str::to_string);
    let Posted {
        mut visit, base, ..
    } = posted;
    visit.put("omniauth.params", Json::Object(Map::new()));
    visit.put("social_privacy_consent", Json::Bool(consent));
    match return_to {
        Some(path) => visit.put("social_return_to", Json::String(path)),
        None => {
            visit.take("social_return_to");
        }
    }
    // `omniauth.origin`: the `Referer`, unless it ends with the request path (`/#{path}$/`).
    let mut referers = req.headers().get_all(header::REFERER).iter();
    match (referers.next(), referers.next()) {
        (None, _) => {}
        (Some(referer), None) => {
            let referer = referer.to_str().ok()?;
            if !referer.ends_with(REQUEST_PATH) {
                visit.put("omniauth.origin", Json::String(referer.to_string()));
            }
        }
        (Some(_), Some(_)) => return None,
    }
    let state = random_hex(24)?;
    visit.put("omniauth.state", Json::String(state.clone()));
    let redirect_uri = format!("{base}{CALLBACK_PATH}");
    let params = [
        ("access_type", "offline"),
        ("client_id", google.client_id.as_str()),
        ("prompt", "select_account"),
        ("redirect_uri", redirect_uri.as_str()),
        ("response_type", "code"),
        ("scope", "email profile"),
        ("state", state.as_str()),
    ];
    let location = format!("{}?{}", google.authorize_url, faraday_query(&params));
    let body = format!("Redirecting to {location}...");
    visit.middleware_redirect(&google.site, &location, body)
}

/// Faraday's `NestedParamsEncoder` for flat pairs: sorted by key, `Faraday::Utils.escape`d.
fn faraday_query(params: &[(&str, &str)]) -> String {
    let mut pairs: Vec<(&str, &str)> = params.to_vec();
    pairs.sort_by(|a, b| a.0.cmp(b.0));
    pairs
        .iter()
        .map(|(key, value)| format!("{}={}", faraday_escape(key), faraday_escape(value)))
        .collect::<Vec<_>>()
        .join("&")
}

/// `Faraday::Utils.escape`: every byte but `a-zA-Z0-9 .~_-` as `%XX`, then spaces as
/// `default_space_encoding`, which oauth2 sets to `%20` for the whole app when it loads.
fn faraday_escape(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        match b {
            b' ' => out.push_str("%20"),
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'.' | b'~' | b'_' | b'-' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// `SecureRandom.hex(n)`.
fn random_hex(n: usize) -> Option<String> {
    let mut bytes = vec![0u8; n];
    getrandom::fill(&mut bytes).ok()?;
    Some(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

// The callback

pub async fn serve_callback(
    google: Arc<Google>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    if let Some(plan) = callback_plan(&google, &req) {
        return callback(&google, plan, req.headers()).await;
    }
    original::fallback("google", "declined", State(original), req).await
}

struct Plan<'a> {
    visit: Visit,
    code: String,
    base: String,
    trace: RequestTrace<'a>,
    analytics: Analytics,
}

/// Everything that sends the callback to Rails, decided before Google is called.
fn callback_plan<'a>(google: &'a Google, req: &Request) -> Option<Plan<'a>> {
    let headers = req.headers();
    if req.uri().path() != CALLBACK_PATH {
        return None;
    }
    let visit = Visit::read_social_callback(req, google.site.keys(), &CALLBACK_QUERY)?;
    let state = visit.param("state")??;
    let code = visit.param("code")??;
    let stored = visit.session_string("omniauth.state")?;
    if code.is_empty() || !oauth2_secure_compare(state, stored) {
        return None;
    }
    // `redirect_to safe_return_to(return_to)` must not raise once Google has the code.
    if let Some(path) = visit.session_string("social_return_to")
        && safe_return_to(path).is_some()
        && !path.bytes().all(|b| (0x21..0x7f).contains(&b))
    {
        return None;
    }
    let base = html::base_url(headers)?;
    let trace = google.sentry.request(headers)?;
    let analytics = Analytics::read(&RequestFacts {
        headers,
        method: req.method().as_str(),
        path: req.uri().path(),
        query: req.uri().query(),
        base_url: &base,
        peer: req
            .extensions()
            .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
            .map(|info| info.0.ip()),
    });
    if analytics.unknown() {
        return None;
    }
    Some(Plan {
        code: code.to_string(),
        visit,
        base,
        trace,
        analytics,
    })
}

/// omniauth-oauth2's `secure_compare`: both present and of one length, compared byte by byte
/// without stopping early.
fn oauth2_secure_compare(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() || a.len() != b.len() {
        return false;
    }
    a.bytes()
        .zip(b.bytes())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

/// Why OmniAuth called `fail!`: the key, the exception's class and message, as it logs them.
#[derive(Debug, Clone, PartialEq)]
struct Failure {
    key: String,
    class: String,
    message: String,
}

impl Failure {
    fn new(key: &str, class: &str, message: impl Into<String>) -> Self {
        Self {
            key: key.to_string(),
            class: class.to_string(),
            message: message.into(),
        }
    }

    /// An exception OmniAuth's `call!` rescues: its message is the key.
    fn raised(class: &str, message: impl Into<String>) -> Self {
        let message = message.into();
        Self::new(&message.clone(), class, message)
    }

    fn line(&self) -> String {
        format!(
            "({PROVIDER}) Authentication failure! {}: {}, {}",
            self.key, self.class, self.message
        )
    }
}

/// What the auth hash gives SocialSignIn.
#[derive(Debug, Clone, PartialEq)]
struct Auth {
    /// `auth.uid.to_s`.
    uid: String,
    /// `String(auth.info&.email).strip.downcase`.
    email: String,
    /// `[true, "true"].include?(raw_info.email_verified)`.
    email_verified: bool,
    /// `info.name`, `info.first_name`, `info.last_name`, `to_s` each (`""` for none).
    name: String,
    first_name: String,
    last_name: String,
}

/// Where SocialSignIn and the action end.
enum SignIn {
    /// The user's id, `encrypted_password` and whether the user was made here.
    User(i64, String, bool),
    /// `result.error`.
    Refused(&'static str),
    /// An exception the action does not rescue: Rails' 500.
    Raised(RubyError),
}

async fn callback(google: &Google, plan: Plan<'_>, headers: &HeaderMap) -> Response {
    let Plan {
        mut visit,
        code,
        base,
        trace,
        analytics,
    } = plan;
    let request_id = visit.request_id();
    let scope = Scope {
        trace: &trace,
        transaction: TRANSACTION,
        method: "GET",
        url: format!("{base}{CALLBACK_PATH}"),
        headers,
        request_id: request_id.to_str().unwrap_or_default(),
    };
    // `callback_call` and the state check.
    visit.take("omniauth.origin");
    visit.take("omniauth.params");
    visit.take("omniauth.state");
    let auth = match exchange(google, &code, &base, &trace).await {
        Ok(auth) => auth,
        Err(failure) => {
            let line = failure.line();
            eprintln!("front door: {SWITCH}: {line}");
            if let Some(reporter) = &google.reporter {
                reporter.log_error(&scope, &line);
            }
            // Users::OmniauthCallbacksController#failure.
            let return_to = take_string(&mut visit, "social_return_to");
            let path = login_path(&[("return_to", return_to.as_deref())]);
            return redirect(google, visit, &base, "alert", "social_auth.failed", &path);
        }
    };
    let consent = visit.take("social_privacy_consent") == Some(Json::Bool(true));
    let return_to = take_string(&mut visit, "social_return_to");
    match sign_in(google, &auth, consent, visit.locale).await {
        SignIn::User(id, encrypted_password, created) => {
            eprintln!("front door: {SWITCH}: User {id} signed in with {PROVIDER}");
            visit.sign_in_user(id, &encrypted_password);
            // `identify_user` and `track_event("user_logged_in")`, in the background.
            analytics.identify_then_track(
                google.db.primary().clone(),
                id,
                "user_logged_in",
                serde_json::json!({"login_method": "google", "new_user": created}),
            );
            let path = return_to
                .as_deref()
                .and_then(safe_return_to)
                .unwrap_or(NEW_RESUME_PATH);
            redirect(
                google,
                visit,
                &base,
                "notice",
                "ux_i18n.auth.signed_in",
                path,
            )
        }
        SignIn::Refused(error) => {
            eprintln!("front door: {SWITCH}: Social sign-in refused: {PROVIDER} {error}");
            let key = if error == "consent_required" {
                "pdpl_consent.required".to_string()
            } else {
                format!("social_auth.errors.{error}")
            };
            let path = login_path(&[("return_to", return_to.as_deref())]);
            redirect(google, visit, &base, "alert", &key, &path)
        }
        SignIn::Raised(error) => {
            eprintln!("front door: {SWITCH}: {error}");
            if let Some(reporter) = &google.reporter {
                reporter.exception(&scope, &error);
            }
            html::public_exception(
                StatusCode::INTERNAL_SERVER_ERROR,
                &google.error_page,
                false,
                Some(visit.request_id()),
                visit.started(),
            )
        }
    }
}

fn take_string(visit: &mut Visit, key: &str) -> Option<String> {
    match visit.take(key) {
        Some(Json::String(text)) => Some(text),
        _ => None,
    }
}

/// `redirect_to path, kind => t(key)` on the request's host. A redirect Rust cannot write (it
/// checked the path before calling Google) is Rails' 500.
fn redirect(
    google: &Google,
    mut visit: Visit,
    base: &str,
    kind: &'static str,
    key: &str,
    path: &str,
) -> Response {
    let text = google.text(visit.locale, key);
    visit.set_flash(kind, text);
    let (request_id, started) = (visit.request_id(), visit.started());
    visit
        .redirect(&google.site, &format!("{base}{path}"))
        .unwrap_or_else(|| {
            html::public_exception(
                StatusCode::INTERNAL_SERVER_ERROR,
                &google.error_page,
                false,
                Some(request_id),
                started,
            )
        })
}

// Google's three calls

/// What a call to Google answered.
struct Reply {
    status: u16,
    content_type: Option<String>,
    body: Vec<u8>,
}

/// `callback_phase` from the code's grant to the auth hash: `Err` is OmniAuth's `fail!`.
async fn exchange(
    google: &Google,
    code: &str,
    base: &str,
    trace: &RequestTrace<'_>,
) -> Result<Auth, Failure> {
    // `client.auth_code.get_token(code, redirect_uri: callback_url)`.
    let body = faraday_query(&[
        ("code", code),
        ("grant_type", "authorization_code"),
        ("redirect_uri", &format!("{base}{CALLBACK_PATH}")),
    ]);
    let reply = call(
        google,
        &google.token,
        &[
            ("Content-Type", "application/x-www-form-urlencoded"),
            ("Authorization", &google.basic),
        ],
        Some(body),
        trace,
    )
    .await?;
    let token = parsed(&reply).map_err(|f| Failure::raised(&f.0, f.1))?;
    oauth2_status(&reply, &token)?;
    let token_hash = match &token {
        Rb::Hash(pairs) if !pairs.is_empty() => pairs,
        _ => return Err(oauth2_error(&reply, &token)),
    };
    let field = |name: &str| {
        token_hash
            .iter()
            .find(|(key, _)| key == name.as_bytes())
            .map(|(_, value)| value)
    };
    let access_token = match field("access_token") {
        Some(value) if !matches!(value, Rb::Nil) && !value.to_s().is_empty() => value.to_s(),
        _ => {
            return Err(Failure::new(
                "invalid_credentials",
                "OAuth2::Error",
                "OAuth2::AccessToken has no token",
            ));
        }
    };
    // `access_token.expired?` would refresh: no refresh token comes with this grant.
    if let Some(expires_in) = field("expires_in") {
        let seconds = Rb::to_i(Some(expires_in)).map_err(|class| {
            Failure::raised(class, "undefined method `to_i' for the token's expires_in")
        })?;
        if seconds.is_some_and(|s| s < 0) {
            return Err(Failure::new(
                "invalid_credentials",
                "OAuth2::Error",
                "A refresh_token is not available",
            ));
        }
    }
    // `credentials`: the token's scope from `tokeninfo`.
    let body = format!("access_token={}", faraday_escape(&access_token));
    let reply = call(
        google,
        &google.tokeninfo,
        &[("Content-Type", "application/x-www-form-urlencoded")],
        Some(body),
        trace,
    )
    .await?;
    let info = parsed(&reply).map_err(|f| Failure::raised(&f.0, f.1))?;
    oauth2_status(&reply, &info)?;
    info.index("scope")
        .map_err(|class| index_failure(class, &info))?;
    // `extra`: the ID token's claims, then `raw_info`.
    if let Some(id_token) = field("id_token")
        && !matches!(id_token, Rb::Nil)
        && !matches!(id_token, Rb::Str(text) if text.is_empty())
    {
        let Rb::Str(id_token) = id_token else {
            return Err(Failure::raised(
                "NoMethodError",
                "undefined method `split' for the ID token",
            ));
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or_default();
        id_token_claims(&String::from_utf8_lossy(id_token), &google.client_id, now)?;
    }
    let bearer = format!("Bearer {access_token}");
    let reply = call(
        google,
        &google.userinfo,
        &[("Authorization", &bearer)],
        None,
        trace,
    )
    .await?;
    let raw_info = parsed(&reply).map_err(|f| Failure::raised(&f.0, f.1))?;
    oauth2_status(&reply, &raw_info)?;
    auth_from(&raw_info)
}

/// The auth hash's `uid` and `info` from `raw_info`, read as Ruby reads them.
fn auth_from(raw_info: &Rb) -> Result<Auth, Failure> {
    let get = |key: &str| {
        raw_info
            .index(key)
            .map_err(|class| index_failure(class, raw_info))
    };
    let uid = get("sub")?.map(|v| v.to_s()).unwrap_or_default();
    let verified = get("email_verified")?;
    let truthy = |value: &Option<Rb>| !matches!(value, None | Some(Rb::Nil) | Some(Rb::False));
    // `verified_email`: the email only when `email_verified` is truthy.
    let email = if truthy(&verified) {
        get("email")?
    } else {
        None
    };
    let name = get("name")?;
    let first_name = get("given_name")?;
    let last_name = get("family_name")?;
    if let Some(picture) = get("picture")?.filter(|p| truthy(&Some(p.clone()))) {
        image_url(&picture)?;
    }
    let text = |value: Option<Rb>| value.map(|v| v.to_s()).unwrap_or_default();
    let email = ruby_strip(&text(email)).to_lowercase();
    Ok(Auth {
        uid,
        email,
        email_verified: matches!(verified, Some(Rb::True)) || Rb::is_str(verified.as_ref(), "true"),
        name: text(name),
        first_name: text(first_name),
        last_name: text(last_name),
    })
}

/// `image_url`'s `URI.parse(raw_info['picture'])`: `Err` where it raises.
fn image_url(picture: &Rb) -> Result<(), Failure> {
    let Rb::Str(bytes) = picture else {
        return Err(Failure::raised(
            "URI::InvalidURIError",
            format!("bad URI (is not URI?): {}", picture.inspect()),
        ));
    };
    let mut i = 0;
    let mut ok = std::str::from_utf8(bytes).is_ok();
    while ok && i < bytes.len() {
        let b = bytes[i];
        if b == b'%' {
            ok = bytes.len() > i + 2
                && bytes[i + 1].is_ascii_hexdigit()
                && bytes[i + 2].is_ascii_hexdigit();
            i += 3;
            continue;
        }
        ok = b.is_ascii_alphanumeric() || b"-._~:/?#[]@!$&'()*+,;=".contains(&b);
        i += 1;
    }
    if ok {
        Ok(())
    } else {
        Err(Failure::raised(
            "URI::InvalidURIError",
            format!("bad URI (is not URI?): {}", picture.inspect()),
        ))
    }
}

/// What `value[key]` raises on a parsed answer that is no Hash.
fn index_failure(class: &str, value: &Rb) -> Failure {
    let message = match class {
        "TypeError" => "no implicit conversion of String into Integer".to_string(),
        "ArgumentError" => "invalid byte sequence in UTF-8".to_string(),
        _ => format!("undefined method `[]' for {}", ruby_receiver(value)),
    };
    Failure::raised(class, message)
}

/// How Ruby 3.3 names a receiver in a NoMethodError.
fn ruby_receiver(value: &Rb) -> String {
    match value {
        Rb::Nil => "nil".into(),
        Rb::True => "true".into(),
        Rb::False => "false".into(),
        Rb::Float(_) => "an instance of Float".into(),
        Rb::Int(_) => "an instance of Integer".into(),
        Rb::Str(_) => "an instance of String".into(),
        Rb::Array(_) => "an instance of Array".into(),
        Rb::Hash(_) => "an instance of SnakyHash::StringKeyed".into(),
    }
}

/// `OAuth2::Client#request`: 400 to 599 raise `OAuth2::Error` (rescued: `invalid_credentials`).
/// Rust treats every status outside 2xx so; Rails follows a redirect (Google sends none).
fn oauth2_status(reply: &Reply, parsed: &Rb) -> Result<(), Failure> {
    if (200..300).contains(&reply.status) {
        Ok(())
    } else {
        Err(oauth2_error(reply, parsed))
    }
}

/// `OAuth2::Error.new(response)` and its message: `<error>: <error_description>` when the parsed
/// body is a Hash with either, then the body.
fn oauth2_error(reply: &Reply, parsed: &Rb) -> Failure {
    let mut lines = Vec::new();
    if let Rb::Hash(_) = parsed {
        let code = parsed
            .index("error")
            .ok()
            .flatten()
            .filter(|v| *v != Rb::Nil);
        let description = parsed
            .index("error_description")
            .ok()
            .flatten()
            .filter(|v| *v != Rb::Nil);
        if code.is_some() || description.is_some() {
            let mut line = String::new();
            if let Some(code) = &code {
                line.push_str(&snaky_to_s(code));
                line.push_str(": ");
            }
            if let Some(description) = &description {
                line.push_str(&snaky_to_s(description));
            }
            lines.push(line);
        }
    }
    lines.push(String::from_utf8_lossy(&reply.body).into_owned());
    Failure::new("invalid_credentials", "OAuth2::Error", lines.join("\n"))
}

/// `to_s` of a value inside oauth2's parsed answer: its Hashes are `SnakyHash::StringKeyed`
/// (Hashie's `#<Class key=value ...>`).
fn snaky_to_s(value: &Rb) -> String {
    match value {
        Rb::Hash(_) => snaky_inspect(value),
        other => other.to_s(),
    }
}

fn snaky_inspect(value: &Rb) -> String {
    match value {
        Rb::Hash(pairs) => {
            let mut out = String::from("#<SnakyHash::StringKeyed");
            for (key, value) in pairs {
                out.push_str(&format!(
                    " {}={}",
                    String::from_utf8_lossy(key),
                    snaky_inspect(value)
                ));
            }
            out.push('>');
            out
        }
        Rb::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(snaky_inspect)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        other => other.inspect(),
    }
}

/// `OAuth2::Response#parsed` by content type: the JSON types through `JSON.parse` (an empty body
/// stays `""`), a form or `text/plain` through `Rack::Utils.parse_query`, anything else `nil`.
/// `Err` holds the class and message of what the parser raised.
fn parsed(reply: &Reply) -> Result<Rb, (String, String)> {
    let content_type = reply
        .content_type
        .as_deref()
        .and_then(|v| v.split(';').next())
        .map(|v| v.trim().to_ascii_lowercase())
        .unwrap_or_default();
    match content_type.as_str() {
        "application/json"
        | "text/javascript"
        | "application/hal+json"
        | "application/vnd.collection+json"
        | "application/vnd.api+json"
        | "application/problem+json" => {
            if reply.body.is_empty() {
                return Ok(Rb::Str(Vec::new()));
            }
            parse(&reply.body).ok_or_else(|| {
                (
                    "JSON::ParserError".to_string(),
                    format!(
                        "unexpected token at '{}'",
                        String::from_utf8_lossy(&reply.body)
                    ),
                )
            })
        }
        "application/x-www-form-urlencoded" | "text/plain" => Ok(parse_query(&reply.body)),
        _ => Ok(Rb::Nil),
    }
}

/// `Rack::Utils.parse_query`: `&`-separated, form-decoded, a repeated key collects its values.
fn parse_query(body: &[u8]) -> Rb {
    let text = String::from_utf8_lossy(body);
    let mut pairs: Vec<(Vec<u8>, Rb)> = Vec::new();
    for part in text.split('&').filter(|part| !part.is_empty()) {
        let (key, value) = match part.split_once('=') {
            Some((key, value)) => (key, Some(value)),
            None => (part, None),
        };
        let decode = |text: &str| {
            crate::headers::form_decode(text).unwrap_or_else(|| text.as_bytes().to_vec())
        };
        let key = decode(key);
        let value = value.map_or(Rb::Nil, |value| Rb::Str(decode(value)));
        match pairs.iter_mut().find(|(k, _)| *k == key) {
            Some((_, Rb::Array(values))) => values.push(value),
            Some((_, first)) => *first = Rb::Array(vec![first.clone(), value]),
            None => pairs.push((key, value)),
        }
    }
    Rb::Hash(pairs)
}

/// One request as Faraday's Net::HTTP adapter sends it: `headers` (Faraday's, in order), then
/// Net::HTTP's `Accept-Encoding` and `Accept`, the Sentry patch's two, `Host`. A GET is tried
/// again once after an EOF, a reset or a read timeout, as Net::HTTP does.
async fn call(
    google: &Google,
    endpoint: &Endpoint,
    headers: &[(&str, &str)],
    body: Option<String>,
    trace: &RequestTrace<'_>,
) -> Result<Reply, Failure> {
    let sentry = trace.http_client_headers();
    let sentry_header = |name: &str| {
        sentry
            .get(name)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string()
    };
    let method = if body.is_some() {
        reqwest::Method::POST
    } else {
        reqwest::Method::GET
    };
    let attempts = if body.is_none() { 2 } else { 1 };
    let (host, port) = (&endpoint.address.0, endpoint.address.1);
    let mut attempt = 0;
    loop {
        attempt += 1;
        let mut request = google
            .client
            .request(method.clone(), &endpoint.url)
            .header("User-Agent", &google.agent);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        request = request
            .header("Accept-Encoding", ACCEPT_ENCODING)
            .header("Accept", "*/*")
            .header("Sentry-Trace", sentry_header("sentry-trace"));
        // A continued trace with an empty incoming baggage sends none (sentry-ruby leaves it out).
        if sentry.contains_key("baggage") {
            request = request.header("Baggage", sentry_header("baggage"));
        }
        request = request.header("Host", &endpoint.host);
        if let Some(body) = &body {
            request = request.body(body.clone());
        }
        let result = match request.send().await {
            Ok(response) => {
                let status = response.status().as_u16();
                let header = |name| {
                    response
                        .headers()
                        .get(name)
                        .and_then(|v: &reqwest::header::HeaderValue| v.to_str().ok())
                        .map(str::to_string)
                };
                let encoding =
                    header(reqwest::header::CONTENT_ENCODING).map(|v| v.to_ascii_lowercase());
                let content_type = header(reqwest::header::CONTENT_TYPE);
                response
                    .bytes()
                    .await
                    .map(|raw| (status, encoding, content_type, raw))
            }
            Err(why) => Err(why),
        };
        match result {
            Ok((status, encoding, content_type, raw)) => {
                let body = inflate(encoding.as_deref(), &raw)
                    .ok_or_else(|| Failure::raised("Zlib::DataError", "incorrect header check"))?;
                return Ok(Reply {
                    status,
                    content_type,
                    body,
                });
            }
            Err(why) => {
                let error = net_error(&why, host, port);
                let retried = matches!(
                    error.class(),
                    "EOFError" | "Errno::ECONNRESET" | "Errno::EPIPE" | "Net::ReadTimeout"
                ) && !why.is_connect();
                if attempt < attempts && retried {
                    continue;
                }
                return Err(transport_failure(&error));
            }
        }
    }
}

/// What oauth2 makes of Faraday's errors: a timeout `OAuth2::TimeoutError`, any other connection
/// failure `OAuth2::ConnectionError` (both `fail!(:timeout)`); a TLS failure is Faraday's
/// `SSLError`, which OmniAuth's `call!` rescues with its message as the key.
fn transport_failure(error: &RubyError) -> Failure {
    let message = error
        .chain
        .last()
        .map(|(_, m)| m.clone())
        .unwrap_or_default();
    match error.class() {
        "OpenSSL::SSL::SSLError" => Failure::raised("Faraday::SSLError", message),
        "Net::OpenTimeout" | "Net::ReadTimeout" => {
            Failure::new("timeout", "OAuth2::TimeoutError", message)
        }
        _ => Failure::new("timeout", "OAuth2::ConnectionError", message),
    }
}

/// `id_token_claims`: `JWT.decode(token, nil, false)` and `JWT::Claims.verify_payload!` as the
/// strategy calls it (jwt 3.x messages).
fn id_token_claims(token: &str, client_id: &str, now: i64) -> Result<(), Failure> {
    // `token.split('.')`: Ruby drops trailing empty parts.
    let mut segments: Vec<&str> = token.split('.').collect();
    while segments.last().is_some_and(|s| s.is_empty()) {
        segments.pop();
    }
    if !(2..=3).contains(&segments.len()) {
        return Err(Failure::raised(
            "JWT::DecodeError",
            "Not enough or too many segments",
        ));
    }
    let decode = |segment: &str| -> Result<Rb, Failure> {
        let raw = base64::engine::general_purpose::GeneralPurpose::new(
            &base64::alphabet::URL_SAFE,
            base64::engine::GeneralPurposeConfig::new()
                .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent),
        )
        .decode(segment)
        .map_err(|_| Failure::raised("JWT::Base64DecodeError", "Invalid base64 encoding"))?;
        parse(&raw).ok_or_else(|| Failure::raised("JWT::DecodeError", "Invalid segment encoding"))
    };
    decode(segments[0])?;
    let payload = decode(segments[1])?;
    let Rb::Hash(claims) = &payload else {
        return Err(Failure::raised(
            "NoMethodError",
            format!("undefined method `key?' for {}", ruby_receiver(&payload)),
        ));
    };
    let claim = |name: &str| {
        claims
            .iter()
            .find(|(key, _)| key == name.as_bytes())
            .map(|(_, value)| value.clone())
    };
    for name in REQUIRED_CLAIMS {
        if claim(name).is_none() {
            return Err(Failure::raised(
                "JWT::MissingRequiredClaim",
                format!("Missing required claim {name}"),
            ));
        }
    }
    let received = |value: &Option<Rb>| match value {
        None | Some(Rb::Nil) | Some(Rb::False) => "<none>".to_string(),
        Some(value) => value.to_s(),
    };
    let iss = claim("iss");
    if !ALLOWED_ISSUERS
        .iter()
        .any(|allowed| Rb::is_str(iss.as_ref(), allowed))
    {
        return Err(Failure::raised(
            "JWT::InvalidIssuerError",
            format!(
                "Invalid issuer. Expected [\"{}\", \"{}\"], received {}",
                ALLOWED_ISSUERS[0],
                ALLOWED_ISSUERS[1],
                received(&iss)
            ),
        ));
    }
    let aud = claim("aud");
    let audiences: Vec<Rb> = match &aud {
        None | Some(Rb::Nil) => Vec::new(),
        Some(Rb::Array(items)) => items.clone(),
        Some(other) => vec![other.clone()],
    };
    if !audiences.iter().any(|a| Rb::is_str(Some(a), client_id)) {
        return Err(Failure::raised(
            "JWT::InvalidAudError",
            format!(
                "Invalid audience. Expected [{}], received {}",
                Rb::Str(client_id.as_bytes().to_vec()).inspect(),
                received(&aud)
            ),
        ));
    }
    let to_i = |name: &str| {
        Rb::to_i(claim(name).as_ref()).map_err(|class| {
            Failure::raised(
                class,
                format!("undefined method `to_i' for the {name} claim"),
            )
        })
    };
    // A number past i64 is far in the future (or the past): Ruby's Bignum compares as such.
    let exp = to_i("exp")?;
    let expired = match exp {
        Some(exp) => exp <= now - JWT_LEEWAY,
        None => matches!(claim("exp"), Some(Rb::Int(text)) if text.starts_with('-')),
    };
    if expired {
        return Err(Failure::raised(
            "JWT::ExpiredSignature",
            "Signature has expired",
        ));
    }
    if claim("nbf").is_some() {
        let nbf = to_i("nbf")?;
        let immature = match nbf {
            Some(nbf) => nbf > now + JWT_LEEWAY,
            None => matches!(claim("nbf"), Some(Rb::Int(text)) if !text.starts_with('-')),
        };
        if immature {
            return Err(Failure::raised(
                "JWT::ImmatureSignature",
                "Signature nbf has not been reached",
            ));
        }
    }
    Ok(())
}

// SocialSignIn

/// `SocialSignIn.call(auth, consent:)` and the action's `sign_in`.
async fn sign_in(google: &Google, auth: &Auth, consent: bool, locale: &'static str) -> SignIn {
    match social_sign_in(google, auth, consent, locale).await {
        Ok(Ok((user, created))) => SignIn::User(user.id, user.encrypted_password, created),
        Ok(Err(error)) => SignIn::Refused(error),
        Err(raised) => SignIn::Raised(raised),
    }
}

struct User {
    id: i64,
    encrypted_password: String,
    consented: bool,
}

type Decided = Result<Result<User, &'static str>, RubyError>;

async fn social_sign_in(
    google: &Google,
    auth: &Auth,
    consent: bool,
    locale: &'static str,
) -> Result<Result<(User, bool), &'static str>, RubyError> {
    // `Result#created`: a user made here (none had the email).
    let made = |decided: Decided, created: bool| decided.map(|r| r.map(|user| (user, created)));
    if auth.uid.contains('\0') {
        return Err(null_byte());
    }
    if let Some(user) = find_identity(google, &auth.uid).await? {
        return made(finish(google, user, consent).await, false);
    }
    if ruby_blank(&auth.email) {
        return Ok(Err("no_email"));
    }
    // An unverified email never creates or links an account.
    if !auth.email_verified {
        return Ok(Err("email_unverified"));
    }
    if auth.email.contains('\0') {
        return Err(null_byte());
    }
    let user = find_by_email(google, &auth.email).await?;
    if !consent && !user.as_ref().is_some_and(|u| u.consented) {
        return Ok(Err("consent_required"));
    }
    let new = user.is_none();
    let created = create(google, auth, user, locale).await?;
    match created {
        Created::User(user) => made(finish(google, user, consent).await, new),
        Created::Invalid => Ok(Err("invalid")),
        // `RecordNotUnique`: a double-clicked callback linked it first.
        Created::Taken => match find_identity(google, &auth.uid).await? {
            Some(user) => made(finish(google, user, consent).await, false),
            None => Ok(Err("invalid")),
        },
    }
}

/// What `pg` raises for a NUL in a query's text.
fn null_byte() -> RubyError {
    RubyError::new("ArgumentError", "string contains null byte")
}

fn db_error(why: &sqlx::Error) -> RubyError {
    RubyError::new(
        "ActiveRecord::StatementInvalid",
        format!("PG::Error: {why}"),
    )
}

/// `UserIdentity.find_by(provider:, uid:)&.user`.
async fn find_identity(google: &Google, uid: &str) -> Result<Option<User>, RubyError> {
    let row: Option<(i64, String, bool)> = sqlx::query_as(
        "SELECT \"users\".\"id\", \"users\".\"encrypted_password\", \
         \"users\".\"privacy_accepted_at\" IS NOT NULL FROM \"user_identities\" \
         INNER JOIN \"users\" ON \"users\".\"id\" = \"user_identities\".\"user_id\" \
         WHERE \"user_identities\".\"provider\" = $1 AND \"user_identities\".\"uid\" = $2 LIMIT 1",
    )
    .bind(PROVIDER)
    .bind(uid)
    .fetch_optional(google.db.primary())
    .await
    .map_err(|e| db_error(&e))?;
    Ok(row.map(|(id, encrypted_password, consented)| User {
        id,
        encrypted_password,
        consented,
    }))
}

/// `User.find_by("LOWER(email) = ?", email)`.
async fn find_by_email(google: &Google, email: &str) -> Result<Option<User>, RubyError> {
    let row: Option<(i64, String, bool)> = sqlx::query_as(
        "SELECT \"users\".\"id\", \"users\".\"encrypted_password\", \
         \"users\".\"privacy_accepted_at\" IS NOT NULL FROM \"users\" \
         WHERE (LOWER(email) = $1) LIMIT 1",
    )
    .bind(email)
    .fetch_optional(google.db.primary())
    .await
    .map_err(|e| db_error(&e))?;
    Ok(row.map(|(id, encrypted_password, consented)| User {
        id,
        encrypted_password,
        consented,
    }))
}

enum Created {
    User(User),
    /// `ActiveRecord::RecordInvalid`.
    Invalid,
    /// `ActiveRecord::RecordNotUnique`.
    Taken,
}

/// The transaction: `User.create!` when there is no user, then `user.identities.create!`, with
/// the validations Rails runs (rolled back together when either fails).
async fn create(
    google: &Google,
    auth: &Auth,
    user: Option<User>,
    locale: &'static str,
) -> Result<Created, RubyError> {
    let new_user = match &user {
        Some(_) => None,
        None => {
            let name = display_name(auth)
                .unwrap_or_else(|| google.text(locale, "social_auth.default_name"));
            if name.contains('\0') {
                return Err(null_byte());
            }
            let encrypted_password = tokio::task::spawn_blocking(devise_password)
                .await
                .map_err(|e| RubyError::new("RuntimeError", e.to_string()))?
                .map_err(|e| RubyError::new("RuntimeError", e))?;
            Some((name, encrypted_password))
        }
    };
    let mut tx = google
        .db
        .primary()
        .begin()
        .await
        .map_err(|e| db_error(&e))?;
    let now = timestamp(SystemTime::now());
    let user = match (user, new_user) {
        (Some(user), _) => user,
        (None, Some((name, encrypted_password))) => {
            // Validations: the email's format and uniqueness, the name's presence and length.
            let length = name.chars().count();
            let taken: Option<i32> = sqlx::query_scalar(
                "SELECT 1 AS one FROM \"users\" WHERE \"users\".\"email\" = $1 LIMIT 1",
            )
            .bind(&auth.email)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| db_error(&e))?;
            if !valid_email(&auth.email)
                || taken.is_some()
                || ruby_blank(&name)
                || !(2..=100).contains(&length)
            {
                let _ = tx.rollback().await;
                return Ok(Created::Invalid);
            }
            let inserted = sqlx::query_scalar(
                "INSERT INTO \"users\" (\"email\", \"name\", \"created_at\", \"updated_at\", \
                 \"encrypted_password\", \"locale\") \
                 VALUES ($1, $2, $3::timestamp, $3::timestamp, $4, $5) RETURNING \"id\"",
            )
            .bind(&auth.email)
            .bind(&name)
            .bind(&now)
            .bind(&encrypted_password)
            .bind(locale)
            .fetch_one(&mut *tx)
            .await;
            let id: i64 = match inserted {
                Ok(id) => id,
                Err(why) if unique_violation(&why) => {
                    let _ = tx.rollback().await;
                    return Ok(Created::Taken);
                }
                Err(why) => return Err(db_error(&why)),
            };
            User {
                id,
                encrypted_password,
                consented: false,
            }
        }
        (None, None) => unreachable!("a new user is made when there is none"),
    };
    // `UserIdentity`: the uid present and unique for the provider.
    let taken: Option<i32> = sqlx::query_scalar(
        "SELECT 1 AS one FROM \"user_identities\" WHERE \"user_identities\".\"uid\" = $1 \
         AND \"user_identities\".\"provider\" = $2 LIMIT 1",
    )
    .bind(&auth.uid)
    .bind(PROVIDER)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| db_error(&e))?;
    if ruby_blank(&auth.uid) || taken.is_some() {
        let _ = tx.rollback().await;
        return Ok(Created::Invalid);
    }
    let inserted = sqlx::query(
        "INSERT INTO \"user_identities\" (\"user_id\", \"provider\", \"uid\", \"email\", \
         \"created_at\", \"updated_at\") VALUES ($1, $2, $3, $4, $5::timestamp, $5::timestamp)",
    )
    .bind(user.id)
    .bind(PROVIDER)
    .bind(&auth.uid)
    .bind(&auth.email)
    .bind(&now)
    .execute(&mut *tx)
    .await;
    match inserted {
        Ok(_) => {}
        Err(why) if unique_violation(&why) => {
            let _ = tx.rollback().await;
            return Ok(Created::Taken);
        }
        Err(why) => return Err(db_error(&why)),
    }
    tx.commit().await.map_err(|e| db_error(&e))?;
    Ok(Created::User(user))
}

fn unique_violation(why: &sqlx::Error) -> bool {
    matches!(why, sqlx::Error::Database(db) if db.code().as_deref() == Some("23505"))
}

/// `finish`: with consent, `record_privacy_consent!`; without, a user who never consented is
/// refused.
async fn finish(google: &Google, user: User, consent: bool) -> Decided {
    if consent {
        sqlx::query(
            "UPDATE \"users\" SET \"privacy_accepted_at\" = $1::timestamp, \
             \"privacy_policy_version\" = $2 WHERE \"users\".\"id\" = $3",
        )
        .bind(timestamp(SystemTime::now()))
        .bind(&google.privacy_policy_version)
        .bind(user.id)
        .execute(google.db.primary())
        .await
        .map_err(|e| db_error(&e))?;
    } else if !user.consented {
        return Ok(Err("consent_required"));
    }
    Ok(Ok(user))
}

/// `display_name`: the first of the name, `"first last"` and the email's local part with at least
/// 2 characters once stripped, cut to 100 and stripped again; `None` for the default name.
fn display_name(auth: &Auth) -> Option<String> {
    let full = format!("{} {}", auth.first_name, auth.last_name);
    let local = auth.email.split('@').next().unwrap_or("");
    [auth.name.as_str(), full.as_str(), local]
        .iter()
        .map(|candidate| ruby_strip(candidate))
        .find(|candidate| candidate.chars().count() >= 2)
        .map(|name| {
            let cut: String = name.chars().take(100).collect();
            ruby_strip(&cut).to_string()
        })
}

/// `String#strip`: ASCII whitespace and NUL at both ends.
fn ruby_strip(text: &str) -> &str {
    text.trim_matches(|c| matches!(c, '\0' | '\t' | '\n' | '\x0b' | '\x0c' | '\r' | ' '))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b64(json: &str) -> String {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json)
    }

    fn token(claims: &str) -> String {
        format!("{}.{}.c2ln", b64(r#"{"alg":"RS256"}"#), b64(claims))
    }

    fn claims_error(claims: &str) -> Option<String> {
        id_token_claims(&token(claims), "cid", 1_000_000)
            .err()
            .map(|f| format!("{}: {}", f.class, f.message))
    }

    /// The jwt gem's answers (jwt 3.3, printed by Ruby for the same claims).
    #[test]
    fn checks_claims_as_the_jwt_gem() {
        let ok = r#"{"iss":"https://accounts.google.com","aud":"cid","exp":1000100,"sub":"x"}"#;
        assert_eq!(claims_error(ok), None);
        assert_eq!(
            claims_error(r#"{"aud":"cid","exp":1000100,"sub":"x"}"#).as_deref(),
            Some("JWT::MissingRequiredClaim: Missing required claim iss")
        );
        assert_eq!(
            claims_error(r#"{"iss":"evil","aud":"cid","exp":1000100,"sub":"x"}"#).as_deref(),
            Some(
                "JWT::InvalidIssuerError: Invalid issuer. Expected [\"accounts.google.com\", \
                 \"https://accounts.google.com\"], received evil"
            )
        );
        assert_eq!(
            claims_error(r#"{"iss":null,"aud":"cid","exp":1000100,"sub":"x"}"#).as_deref(),
            Some(
                "JWT::InvalidIssuerError: Invalid issuer. Expected [\"accounts.google.com\", \
                 \"https://accounts.google.com\"], received <none>"
            )
        );
        assert_eq!(
            claims_error(r#"{"iss":"accounts.google.com","aud":"other","exp":1000100,"sub":"x"}"#)
                .as_deref(),
            Some("JWT::InvalidAudError: Invalid audience. Expected [\"cid\"], received other")
        );
        assert_eq!(
            claims_error(
                r#"{"iss":"accounts.google.com","aud":["other","cid"],"exp":1000100,"sub":"x"}"#
            ),
            None
        );
        assert_eq!(
            claims_error(
                r#"{"iss":"accounts.google.com","aud":["a","b"],"exp":1000100,"sub":"x"}"#
            )
            .as_deref(),
            Some(
                "JWT::InvalidAudError: Invalid audience. Expected [\"cid\"], received [\"a\", \"b\"]"
            )
        );
        let exp = |exp: &str| {
            claims_error(&format!(
                r#"{{"iss":"accounts.google.com","aud":"cid","exp":{exp},"sub":"x"}}"#
            ))
        };
        let expired = Some("JWT::ExpiredSignature: Signature has expired".to_string());
        assert_eq!(exp("999939"), expired);
        assert_eq!(exp("999941"), None);
        assert_eq!(exp("\"abc\""), expired);
        assert_eq!(exp("null"), expired);
        assert_eq!(exp("15000000000.0"), None);
        assert_eq!(
            claims_error(
                r#"{"iss":"accounts.google.com","aud":"cid","exp":1000100,"sub":"x","nbf":1000061}"#
            )
            .as_deref(),
            Some("JWT::ImmatureSignature: Signature nbf has not been reached")
        );
        assert_eq!(
            claims_error(
                r#"{"iss":"accounts.google.com","aud":"cid","exp":1000100,"sub":"x","nbf":1000060}"#
            ),
            None
        );
    }

    #[test]
    fn decodes_tokens_as_the_jwt_gem() {
        let decode = |t: &str| {
            id_token_claims(t, "cid", 0)
                .err()
                .map(|f| format!("{}: {}", f.class, f.message))
        };
        assert_eq!(
            decode("abc").as_deref(),
            Some("JWT::DecodeError: Not enough or too many segments")
        );
        assert_eq!(
            decode("a.b").as_deref(),
            Some("JWT::Base64DecodeError: Invalid base64 encoding")
        );
        assert_eq!(
            decode("e30.e30.").as_deref(),
            Some("JWT::MissingRequiredClaim: Missing required claim iss")
        );
        assert_eq!(
            decode("e30.bm90IGpzb24").as_deref(),
            Some("JWT::DecodeError: Invalid segment encoding")
        );
    }

    #[test]
    fn writes_the_authorize_url_as_faraday() {
        assert_eq!(faraday_escape("email profile"), "email%20profile");
        assert_eq!(
            faraday_escape("https://a.test:1/users/auth/google_oauth2/callback"),
            "https%3A%2F%2Fa.test%3A1%2Fusers%2Fauth%2Fgoogle_oauth2%2Fcallback"
        );
        assert_eq!(faraday_escape("a~b.c_d-e+é"), "a~b.c_d-e%2B%C3%A9");
        assert_eq!(
            faraday_query(&[
                ("state", "s"),
                ("access_type", "offline"),
                ("client_id", "c")
            ]),
            "access_type=offline&client_id=c&state=s"
        );
    }

    #[test]
    fn compares_states_as_omniauth_oauth2() {
        assert!(oauth2_secure_compare("abc", "abc"));
        assert!(!oauth2_secure_compare("abc", "abd"));
        assert!(!oauth2_secure_compare("abc", "ab"));
        assert!(!oauth2_secure_compare("", ""));
    }

    fn rb(json: &str) -> Rb {
        parse(json.as_bytes()).expect("JSON")
    }

    #[test]
    fn reads_the_profile_as_the_strategy() {
        let auth = auth_from(&rb(
            r#"{"sub":"g-1","name":"Sara A","given_name":"Sara","family_name":"A",
                "email":" Sara@X.test ","email_verified":true,"picture":"https://lh3.test/a/x=s96-c"}"#,
        ))
        .expect("an auth");
        assert_eq!(auth.uid, "g-1");
        assert_eq!(auth.email, "sara@x.test");
        assert!(auth.email_verified);
        assert_eq!(display_name(&auth).as_deref(), Some("Sara A"));
        // Unverified: no email at all, so SocialSignIn says `no_email`.
        let auth = auth_from(&rb(
            r#"{"sub":"g-1","email":"a@x.test","email_verified":false}"#,
        ))
        .expect("an auth");
        assert_eq!(auth.email, "");
        // `"false"` is truthy: the email is kept, but it is not verified.
        let auth = auth_from(&rb(
            r#"{"sub":"g-1","email":"a@x.test","email_verified":"false"}"#,
        ))
        .expect("an auth");
        assert_eq!(
            (auth.email.as_str(), auth.email_verified),
            ("a@x.test", false)
        );
        let auth = auth_from(&rb(
            r#"{"sub":5,"email":"a@x.test","email_verified":"true"}"#,
        ))
        .expect("an auth");
        assert_eq!((auth.uid.as_str(), auth.email_verified), ("5", true));
        let failure = auth_from(&rb("[1]")).expect_err("an Array");
        assert_eq!(failure.class, "TypeError");
        let failure = auth_from(&Rb::Nil).expect_err("nil");
        assert_eq!(
            failure.line(),
            "(google_oauth2) Authentication failure! undefined method `[]' for nil: NoMethodError, undefined method `[]' for nil"
        );
        assert_eq!(
            auth_from(&rb(r#"{"sub":"g","picture":"a b"}"#))
                .expect_err("a space")
                .class,
            "URI::InvalidURIError"
        );
    }

    #[test]
    fn names_users_as_social_sign_in() {
        let auth = |name: &str, first: &str, last: &str, email: &str| Auth {
            uid: "g".into(),
            email: email.into(),
            email_verified: true,
            name: name.into(),
            first_name: first.into(),
            last_name: last.into(),
        };
        assert_eq!(
            display_name(&auth("A", "", "", "short-name@x.test")).as_deref(),
            Some("short-name")
        );
        assert_eq!(
            display_name(&auth("", "Sara", "Ali", "s@x")).as_deref(),
            Some("Sara Ali")
        );
        assert_eq!(display_name(&auth(" ", "", "", "a@x")), None);
        let long = "n".repeat(120);
        assert_eq!(
            display_name(&auth(&long, "", "", "a@x")).map(|n| n.len()),
            Some(100)
        );
        assert_eq!(ruby_strip("\0 a \0"), "a");
    }

    #[test]
    fn writes_oauth2_errors_as_the_gem() {
        let reply = |body: &str| Reply {
            status: 400,
            content_type: Some("application/json; charset=utf-8".into()),
            body: body.as_bytes().to_vec(),
        };
        // The messages Rails logged against rust/fixtures/fake_google.rb.
        let body = r#"{"error":"invalid_grant","error_description":"Bad Request"}"#;
        let failure = oauth2_error(&reply(body), &rb(body));
        assert_eq!(
            failure.message,
            format!("invalid_grant: Bad Request\n{body}")
        );
        let body = r#"{"error":"internal_failure"}"#;
        assert_eq!(
            oauth2_error(&reply(body), &rb(body)).message,
            format!("internal_failure: \n{body}")
        );
        let body = r#"{"error":{"code":500,"message":"Internal error"}}"#;
        assert_eq!(
            oauth2_error(&reply(body), &rb(body)).message,
            format!("#<SnakyHash::StringKeyed code=500 message=\"Internal error\">: \n{body}")
        );
        assert_eq!(oauth2_error(&reply("down"), &Rb::Nil).message, "down");
    }

    #[test]
    fn parses_answers_as_oauth2_response() {
        let reply = |content_type: Option<&str>, body: &str| Reply {
            status: 200,
            content_type: content_type.map(str::to_string),
            body: body.as_bytes().to_vec(),
        };
        assert_eq!(
            parsed(&reply(Some("application/json"), "{\"a\":1}")),
            Ok(rb("{\"a\":1}"))
        );
        assert_eq!(
            parsed(&reply(Some("application/json"), "")),
            Ok(Rb::Str(Vec::new()))
        );
        assert_eq!(parsed(&reply(Some("text/html"), "<p>")), Ok(Rb::Nil));
        assert_eq!(parsed(&reply(None, "{}")), Ok(Rb::Nil));
        assert_eq!(
            parsed(&reply(Some("text/plain"), "a=1&a=2&b")),
            Ok(Rb::Hash(vec![
                (
                    b"a".to_vec(),
                    Rb::Array(vec![Rb::Str(b"1".to_vec()), Rb::Str(b"2".to_vec())])
                ),
                (b"b".to_vec(), Rb::Nil),
            ]))
        );
        assert!(parsed(&reply(Some("application/json"), "{")).is_err());
    }

    #[test]
    fn reads_endpoints_as_net_http() {
        let endpoint = Endpoint::read("https://oauth2.googleapis.com/token").expect("an endpoint");
        assert_eq!(endpoint.host, "oauth2.googleapis.com");
        assert_eq!(endpoint.address, ("oauth2.googleapis.com".into(), 443));
        let endpoint = Endpoint::read("http://127.0.0.1:4000/oauth2/v3/userinfo").expect("one");
        assert_eq!(endpoint.host, "127.0.0.1:4000");
        assert!(Endpoint::read("ftp://x/token").is_err());
        assert!(Endpoint::read("https://x y/token").is_err());
    }

    /// The Rails lines the unit copies: change them together.
    #[test]
    fn copies_what_rails_declares() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
        let read = |path: &str| {
            std::fs::read_to_string(format!("{root}/{path}")).expect("the Rails source")
        };
        let controller =
            read("packs/accounts/app/controllers/users/omniauth_callbacks_controller.rb");
        for line in [
            "consent = session.delete(\"social_privacy_consent\") == true",
            "return_to = session.delete(\"social_return_to\")",
            "redirect_to login_path(return_to: session.delete(\"social_return_to\")), alert: t(\"social_auth.failed\")",
            "return redirect_to(login_path(return_to:), alert: error_message(result.error))",
            "redirect_to safe_return_to(return_to) || new_resume_path, notice: t(\"ux_i18n.auth.signed_in\")",
            "error == :consent_required ? t(\"pdpl_consent.required\") : t(\"social_auth.errors.#{error}\")",
        ] {
            assert!(
                controller.contains(line),
                "omniauth_callbacks_controller.rb: {line}"
            );
        }
        let service = read("packs/accounts/app/services/social_sign_in.rb");
        for line in [
            "return error(:no_email) if email.blank?",
            "return error(:email_unverified) unless email_verified?",
            "user = User.find_by(\"LOWER(email) = ?\", email)",
            "return error(:consent_required) unless consent || user&.privacy_accepted_at",
            "[ true, \"true\" ].include?(auth.extra&.raw_info&.email_verified)",
            "candidates = [ info&.name, [ info&.first_name, info&.last_name ].join(\" \"), email.split(\"@\").first ]",
            "name ? name.truncate(100, omission: \"\").strip : I18n.t(\"social_auth.default_name\", locale: locale_string)",
        ] {
            assert!(service.contains(line), "social_sign_in.rb: {line}");
        }
        let social = read("packs/accounts/lib/social_auth.rb");
        assert!(social.contains(
            "{ scope: \"email,profile\", prompt: \"select_account\", **google_endpoints(env) }"
        ));
        let initializer = read("config/initializers/omniauth.rb");
        for line in [
            "session[\"social_privacy_consent\"] = request.params[\"privacy_consent\"] == \"1\"",
            "session[\"social_return_to\"] = request.params[\"return_to\"].presence",
        ] {
            assert!(initializer.contains(line), "omniauth.rb: {line}");
        }
        let lock = read("Gemfile.lock");
        for gem in [
            "    omniauth (2.1.",
            "    omniauth-oauth2 (1.9.",
            "    omniauth-google-oauth2 (1.2.",
            "    oauth2 (2.0.",
            "    jwt (3.",
        ] {
            assert!(lock.contains(gem), "Gemfile.lock: {gem}");
        }
    }
}
