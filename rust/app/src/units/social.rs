//! What the social sign-ins share (Google, Apple, LinkedIn: `units::google`, `units::apple`,
//! `units::linkedin`): OmniAuth's request phase up to the provider's authorize URL, oauth2's
//! calls over Faraday and Net::HTTP (`call`, `parsed`, `OAuth2::Error`), OmniAuth's `fail!`, and
//! the callback action (packs/accounts/app/controllers/users/omniauth_callbacks_controller.rb
//! with SocialSignIn: the linked identity, else the verified email's user, else a new user, in
//! one transaction; consent; Devise's `sign_in`; the flash and the redirect).
//!
//! Each provider keeps what is its own: its endpoints and authorize parameters, how it turns a
//! code into the auth hash, and what it leaves to Rails before the code is sent.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use serde_json::{Map, Value as Json};

use super::buy::moyasar::{Rb, inflate, net_error, parse};
use super::html::{self, Site, Visit};
use super::otp::verify::{devise_password, safe_return_to};
use super::otp::{Posted, login_path, privacy_policy_version, ruby_blank, valid_email};
use crate::effects::https::{native_roots, tls_config};
use crate::effects::pg::{Databases, timestamp};
use crate::effects::posthog::Analytics;
use crate::effects::sentry::{RequestTrace, Sentry};
use crate::effects::sentry_report::{Reporter, RubyError, Scope};
use crate::rails_session::PgUsers;

/// What every social sign-in unit loads at start, besides its provider's settings.
pub struct Core {
    pub site: Arc<Site>,
    pub db: Databases,
    pub sentry: Sentry,
    pub reporter: Option<Reporter>,
    /// `Faraday v<version>`, Faraday's `User-Agent`.
    pub agent: String,
    pub privacy_policy_version: String,
    pub error_page: axum::body::Bytes,
    pub client: reqwest::Client,
    /// The users `switch_locale` finds for a callback on a signed-in session: only with no Rails
    /// behind the front door (`Visit::read_social_callback` refuses such a session otherwise),
    /// which also turns on the callback's own failures (`callback_checks`).
    pub users: Option<PgUsers>,
}

impl Core {
    /// The texts, Faraday's version, the privacy policy's version, the 500 page, Sentry and an
    /// HTTP client as Faraday's Net::HTTP adapter makes one (no timeouts but Net::HTTP's 60 s,
    /// no redirects followed, no proxy: `check_proxies` keeps the unit off when Faraday would use
    /// one).
    pub fn load(
        root: &std::path::Path,
        site: Arc<Site>,
        db: Databases,
        env: &impl Fn(&str) -> Option<String>,
    ) -> Result<Self, String> {
        for locale in ["ar", "en"] {
            for key in TEXTS {
                site.views.text(locale, key)?;
            }
        }
        let agent = crate::ported::text("faraday_agent")?;
        let privacy_policy_version = privacy_policy_version()?;
        let path = root.join("public/500.html");
        let error_page = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let sentry = Sentry::from_env(env)?;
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
        Ok(Self {
            site,
            db,
            sentry,
            reporter,
            agent,
            privacy_policy_version,
            error_page: axum::body::Bytes::from(error_page),
            client,
            users: super::not_found::no_original().then(PgUsers::from_env),
        })
    }

    pub fn text(&self, locale: &str, key: &str) -> String {
        self.site.views.text(locale, key).unwrap_or_default()
    }
}

/// Faraday takes the proxy for each URL's scheme from the environment (`find_proxy`): `Err`
/// (the unit stays off) when it would reach `who` through one.
pub fn check_proxies(
    env: &impl Fn(&str) -> Option<String>,
    endpoints: &[&Endpoint],
    who: &str,
) -> Result<(), String> {
    for endpoint in endpoints {
        let names: &[&str] = if endpoint.url.starts_with("https://") {
            &["https_proxy", "HTTPS_PROXY"]
        } else {
            &["http_proxy", "HTTP_PROXY"]
        };
        for name in names {
            if env(name).is_some_and(|v| !v.is_empty()) {
                return Err(format!(
                    "{name} is set: Faraday would reach {who} through it"
                ));
            }
        }
    }
    Ok(())
}

/// One provider's names, as the callback action and OmniAuth print them.
pub struct Names {
    /// The strategy's name (`google_oauth2`, `apple`, `linkedin`): the identity's `provider`.
    pub provider: &'static str,
    /// `SocialAuth.short_name`: `login_method` in the analytics event.
    pub short: &'static str,
    /// The unit's kill switch, for the log.
    pub switch: &'static str,
    /// `Users::OmniauthCallbacksController#<provider>`, for Sentry.
    pub transaction: &'static str,
    /// The callback's path.
    pub callback_path: &'static str,
}

/// The login form's fields every request phase reads.
pub const FIELDS: [&str; 3] = ["authenticity_token", "privacy_consent", "return_to"];

/// OmniAuth's request phase up to the authorize URL: the forgery check (omniauth-rails_csrf_protection,
/// as `verified_request?`), `omniauth.params` `{}`, `before_request_phase` (`social_privacy_consent`,
/// `social_return_to`), `omniauth.origin` from `Referer` unless it ends with the path, and a new
/// `omniauth.state` (`SecureRandom.hex(24)`). The visit, the request's base URL and the state;
/// `None` sends the request to Rails.
pub fn request_phase(
    req: &Request,
    body: &[u8],
    request_path: &str,
    site: &Site,
) -> Option<(Visit, String, String)> {
    // `request.GET` becomes `omniauth.params`, and the authorize options may come from it.
    if req.uri().query().is_some() {
        return None;
    }
    let posted = Posted::read_with(
        req,
        body,
        request_path,
        &FIELDS,
        site,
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
            if !referer.ends_with(request_path) {
                visit.put("omniauth.origin", Json::String(referer.to_string()));
            }
        }
        (Some(_), Some(_)) => return None,
    }
    let state = random_hex(24)?;
    visit.put("omniauth.state", Json::String(state.clone()));
    Some((visit, base, state))
}

/// What the callback reads before the code is sent, as each provider checks it.
pub struct Plan<'a> {
    pub visit: Visit,
    pub code: String,
    pub base: String,
    pub trace: RequestTrace<'a>,
    pub analytics: Analytics,
    /// OmniAuth's `fail!` before the code is sent (`callback_checks`; only with no Rails behind
    /// the front door): the callback goes to `fail_callback` instead of the provider.
    pub failure: Option<Failure>,
}

/// What the provider adds to a callback it refuses (`error`, `error_reason`, `error_description`,
/// `error_uri`), read by omniauth-oauth2's `callback_phase`.
const ERROR_QUERY: [&str; 4] = ["error", "error_reason", "error_description", "error_uri"];

/// `OmniAuth::Strategies::OAuth2::CallbackError`.
const CALLBACK_ERROR: &str = "OmniAuth::Strategies::OAuth2::CallbackError";

/// omniauth-oauth2's `callback_phase` up to the code's exchange, with no Rails behind the front
/// door (Rails answers every one of these otherwise): the code, and the `fail!` the callback
/// ends in instead of the exchange:
/// - `params["state"].to_s.empty? || !secure_compare(params["state"], session.delete("omniauth.state"))`:
///   `csrf_detected` (the stored state is deleted only when the parameter is not empty; a session
///   with none raises `NoMethodError` in `secure_compare`, which `call!` turns into `fail!` too);
/// - `params["error_reason"] || params["error"]`: that key, with a `CallbackError` of `error`,
///   `error_description || error_reason` and `error_uri`;
/// - no code: Rust does not send an empty code; the provider would refuse it, and oauth2's error
///   is `fail!(:invalid_credentials)`.
fn callback_checks(visit: &mut Visit) -> (String, Option<Failure>) {
    let param = |name: &str| visit.param(name).flatten().map(str::to_string);
    let state = param("state").unwrap_or_default();
    let code = param("code").unwrap_or_default();
    let (error, error_reason) = (param("error"), param("error_reason"));
    let error_description = param("error_description");
    let error_uri = param("error_uri");
    if state.is_empty() {
        let failure = Failure::new(
            "csrf_detected",
            CALLBACK_ERROR,
            "csrf_detected | CSRF detected",
        );
        return (code, Some(failure));
    }
    match visit.take("omniauth.state") {
        Some(Json::String(stored)) if oauth2_secure_compare(&state, &stored) => {}
        Some(Json::String(_)) => {
            let failure = Failure::new(
                "csrf_detected",
                CALLBACK_ERROR,
                "csrf_detected | CSRF detected",
            );
            return (code, Some(failure));
        }
        _ => {
            let failure = Failure::raised("NoMethodError", "undefined method `bytesize' for nil");
            return (code, Some(failure));
        }
    }
    if let Some(key) = error_reason.clone().or_else(|| error.clone()) {
        let message = [error, error_description.or(error_reason), error_uri]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" | ");
        return (code, Some(Failure::new(&key, CALLBACK_ERROR, message)));
    }
    if code.is_empty() {
        let failure = Failure::new(
            "invalid_credentials",
            "OAuth2::Error",
            "the callback brought no code (not sent to the provider)",
        );
        return (code, Some(failure));
    }
    (code, None)
}

/// A callback `callback_checks` failed: `callback_call` takes `omniauth.origin` and
/// `omniauth.params`, then OmniAuth's `fail!` and the failure action, as after the exchange.
pub async fn fail_callback(
    core: &Core,
    names: &Names,
    plan: Plan<'_>,
    headers: &HeaderMap,
) -> Response {
    let Plan {
        mut visit,
        base,
        trace,
        analytics,
        failure,
        ..
    } = plan;
    let request_id = visit.request_id();
    let request_id = request_id.to_str().unwrap_or_default();
    let scope = scope(names, &trace, &base, headers, request_id);
    visit.take("omniauth.origin");
    visit.take("omniauth.params");
    let failure = failure.unwrap_or_else(|| Failure::new("unknown", CALLBACK_ERROR, "unknown"));
    finish_callback(core, names, visit, &base, analytics, &scope, Err(failure)).await
}

/// The callback's checks every provider makes before the code is sent: the stored state
/// compared as omniauth-oauth2 compares it, a non-empty code, a return path Rails would write in
/// a header, the request's base URL, the trace and the analytics facts. `None` sends the request
/// to Rails.
pub fn callback_plan<'a>(
    core: &'a Core,
    req: &Request,
    callback_path: &str,
    allowed_query: &[&str],
) -> Option<Plan<'a>> {
    let headers = req.headers();
    if req.uri().path() != callback_path {
        return None;
    }
    let (visit, code, failure) = if core.users.is_some() {
        let query: Vec<&str> = allowed_query.iter().chain(&ERROR_QUERY).copied().collect();
        let mut visit = Visit::read_social_callback(req, core.site.keys(), &query)?;
        let (code, failure) = callback_checks(&mut visit);
        (visit, code, failure)
    } else {
        let visit = Visit::read_social_callback(req, core.site.keys(), allowed_query)?;
        let state = visit.param("state")??;
        let code = visit.param("code")??;
        let stored = visit.session_string("omniauth.state")?;
        if code.is_empty() || !oauth2_secure_compare(state, stored) {
            return None;
        }
        let code = code.to_string();
        (visit, code, None)
    };
    // `redirect_to safe_return_to(return_to)` must not raise once the provider has the code.
    if let Some(path) = visit.session_string("social_return_to")
        && safe_return_to(path).is_some()
        && !path.bytes().all(|b| (0x21..0x7f).contains(&b))
    {
        return None;
    }
    let base = html::base_url(headers)?;
    let trace = core.sentry.request(headers)?;
    let analytics = Analytics::read(&crate::effects::posthog::RequestFacts {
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
        code,
        visit,
        base,
        trace,
        analytics,
        failure,
    })
}

/// The Sentry scope of the callback request.
pub fn scope<'a>(
    names: &Names,
    trace: &'a RequestTrace<'a>,
    base: &str,
    headers: &'a HeaderMap,
    request_id: &'a str,
) -> Scope<'a> {
    Scope {
        trace,
        transaction: names.transaction,
        method: "GET",
        url: format!("{base}{}", names.callback_path),
        headers,
        request_id,
    }
}

/// After the provider answered: OmniAuth's `fail!` and the failure action, or SocialSignIn and
/// the callback action (`omniauth.origin`, `omniauth.params` and `omniauth.state` already taken).
pub async fn finish_callback(
    core: &Core,
    names: &Names,
    mut visit: Visit,
    base: &str,
    analytics: Analytics,
    scope: &Scope<'_>,
    auth: Result<Auth, Failure>,
) -> Response {
    let switch = names.switch;
    let provider = names.provider;
    // `switch_locale` around the action, for a session naming a user (only with no Rails).
    if let Some(users) = &core.users
        && let Err(why) = visit.settle_session_user(users, core.db.primary()).await
    {
        eprintln!("front door: {switch}: finding the signed-in user: {why}");
        return html::public_exception(
            StatusCode::INTERNAL_SERVER_ERROR,
            &core.error_page,
            false,
            Some(visit.request_id()),
            visit.started(),
        );
    }
    let auth = match auth {
        Ok(auth) => auth,
        Err(failure) => {
            let line = failure.line(provider);
            eprintln!("front door: {switch}: {line}");
            if let Some(reporter) = &core.reporter {
                reporter.log_error(scope, &line);
            }
            // Users::OmniauthCallbacksController#failure.
            let return_to = take_string(&mut visit, "social_return_to");
            let path = login_path(&[("return_to", return_to.as_deref())]);
            return redirect(core, visit, base, "alert", "social_auth.failed", &path);
        }
    };
    let consent = visit.take("social_privacy_consent") == Some(Json::Bool(true));
    let return_to = take_string(&mut visit, "social_return_to");
    match sign_in(core, provider, &auth, consent, visit.locale).await {
        SignIn::User(id, encrypted_password, created) => {
            eprintln!("front door: {switch}: User {id} signed in with {provider}");
            // Devise's `sign_in`: only `expire_data_after_sign_in!` for the user already in.
            match visit.warden_user() {
                Some(signed_in) if signed_in.id == id => visit.expire_data_after_sign_in(),
                _ => visit.sign_in_user(id, &encrypted_password),
            }
            // `identify_user` and `track_event("user_logged_in")`, in the background.
            analytics.identify_then_track(
                core.db.primary().clone(),
                id,
                "user_logged_in",
                serde_json::json!({"login_method": names.short, "new_user": created}),
            );
            let path = return_to
                .as_deref()
                .and_then(safe_return_to)
                .unwrap_or(NEW_RESUME_PATH);
            redirect(core, visit, base, "notice", "ux_i18n.auth.signed_in", path)
        }
        SignIn::Refused(error) => {
            eprintln!("front door: {switch}: Social sign-in refused: {provider} {error}");
            let key = if error == "consent_required" {
                "pdpl_consent.required".to_string()
            } else {
                format!("social_auth.errors.{error}")
            };
            let path = login_path(&[("return_to", return_to.as_deref())]);
            redirect(core, visit, base, "alert", &key, &path)
        }
        SignIn::Raised(error) => {
            eprintln!("front door: {switch}: {error}");
            if let Some(reporter) = &core.reporter {
                reporter.exception(scope, &error);
            }
            html::public_exception(
                StatusCode::INTERNAL_SERVER_ERROR,
                &core.error_page,
                false,
                Some(visit.request_id()),
                visit.started(),
            )
        }
    }
}

/// A parsed Hash's pairs, in order.
pub type Pairs = Vec<(Vec<u8>, Rb)>;

/// The code's grant as oauth2 reads it: the parsed answer (a non-empty Hash), its
/// `access_token`, and `expired?` (a negative `expires_in`) as the refresh that has no token.
pub fn granted(reply: &Reply) -> Result<(Pairs, String), Failure> {
    let token = parsed(reply).map_err(|f| Failure::raised(&f.0, f.1))?;
    oauth2_status(reply, &token)?;
    let token_hash = match &token {
        Rb::Hash(pairs) if !pairs.is_empty() => pairs.clone(),
        _ => return Err(oauth2_error(reply, &token)),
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
    Ok((token_hash, access_token))
}

/// OmniAuth's `InfoHash#name`: `name` when truthy, else `"#{first_name} #{last_name}".strip` when
/// either is truthy, else the email when truthy, else nil (`""`).
pub fn info_name(
    name: Option<&Rb>,
    first: Option<&Rb>,
    last: Option<&Rb>,
    email: Option<&Rb>,
) -> String {
    let truthy = |value: Option<&Rb>| !matches!(value, None | Some(Rb::Nil) | Some(Rb::False));
    let text = |value: Option<&Rb>| match value {
        None | Some(Rb::Nil) => String::new(),
        Some(value) => value.to_s(),
    };
    if truthy(name) {
        text(name)
    } else if truthy(first) || truthy(last) {
        ruby_strip(&format!("{} {}", text(first), text(last))).to_string()
    } else if truthy(email) {
        text(email)
    } else {
        String::new()
    }
}

/// `SystemTime::now()` in whole seconds since the epoch (`Time.now.to_i`).
pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}
/// Net::HTTP's own `Accept-Encoding` (it inflates what it asked for).
pub const ACCEPT_ENCODING: &str = "gzip;q=1.0,deflate;q=0.6,identity;q=0.3";

/// Where a signed-in user goes with no return path: `new_resume_path`.
pub const NEW_RESUME_PATH: &str = "/resumes/new";

/// The flash texts, read at start for both locales.
pub const TEXTS: [&str; 7] = [
    "ux_i18n.auth.signed_in",
    "social_auth.failed",
    "pdpl_consent.required",
    "social_auth.errors.no_email",
    "social_auth.errors.email_unverified",
    "social_auth.errors.invalid",
    "social_auth.default_name",
];

/// One of Google's endpoints as Net::HTTP reaches it.
pub struct Endpoint {
    pub url: String,
    /// `Host` as Net::HTTP writes it: the port only when it is not the scheme's.
    pub host: String,
    /// Host and port as Net::HTTP names them in its errors.
    pub address: (String, u16),
}

impl Endpoint {
    pub fn read(url: &str) -> Result<Self, String> {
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

/// `Faraday v<version>` from Gemfile.lock under the Rails root, for `crate::ported`.
#[cfg(test)]
pub fn faraday_agent_from_ruby(root: &std::path::Path) -> Result<String, String> {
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

/// Faraday's `NestedParamsEncoder` for flat pairs: sorted by key, `Faraday::Utils.escape`d.
pub fn faraday_query(params: &[(&str, &str)]) -> String {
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
pub fn faraday_escape(text: &str) -> String {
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
pub fn random_hex(n: usize) -> Option<String> {
    let mut bytes = vec![0u8; n];
    getrandom::fill(&mut bytes).ok()?;
    Some(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// omniauth-oauth2's `secure_compare`: both present and of one length, compared byte by byte
/// without stopping early.
pub fn oauth2_secure_compare(a: &str, b: &str) -> bool {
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
pub struct Failure {
    pub key: String,
    pub class: String,
    pub message: String,
}

impl Failure {
    pub fn new(key: &str, class: &str, message: impl Into<String>) -> Self {
        Self {
            key: key.to_string(),
            class: class.to_string(),
            message: message.into(),
        }
    }

    /// An exception OmniAuth's `call!` rescues: its message is the key.
    pub fn raised(class: &str, message: impl Into<String>) -> Self {
        let message = message.into();
        Self::new(&message.clone(), class, message)
    }

    pub fn line(&self, provider: &str) -> String {
        format!(
            "({provider}) Authentication failure! {}: {}, {}",
            self.key, self.class, self.message
        )
    }
}

/// What the auth hash gives SocialSignIn.
#[derive(Debug, Clone, PartialEq)]
pub struct Auth {
    /// `auth.uid.to_s`.
    pub uid: String,
    /// `String(auth.info&.email).strip.downcase`.
    pub email: String,
    /// `[true, "true"].include?(raw_info.email_verified)`.
    pub email_verified: bool,
    /// `info.name`, `info.first_name`, `info.last_name`, `to_s` each (`""` for none).
    pub name: String,
    pub first_name: String,
    pub last_name: String,
}

/// Where SocialSignIn and the action end.
pub enum SignIn {
    /// The user's id, `encrypted_password` and whether the user was made here.
    User(i64, String, bool),
    /// `result.error`.
    Refused(&'static str),
    /// An exception the action does not rescue: Rails' 500.
    Raised(RubyError),
}

pub fn take_string(visit: &mut Visit, key: &str) -> Option<String> {
    match visit.take(key) {
        Some(Json::String(text)) => Some(text),
        _ => None,
    }
}

/// `redirect_to path, kind => t(key)` on the request's host. A redirect Rust cannot write (it
/// checked the path before calling Google) is Rails' 500.
pub fn redirect(
    core: &Core,
    mut visit: Visit,
    base: &str,
    kind: &'static str,
    key: &str,
    path: &str,
) -> Response {
    let text = core.text(visit.locale, key);
    visit.set_flash(kind, text);
    let (request_id, started) = (visit.request_id(), visit.started());
    visit
        .redirect(&core.site, &format!("{base}{path}"))
        .unwrap_or_else(|| {
            html::public_exception(
                StatusCode::INTERNAL_SERVER_ERROR,
                &core.error_page,
                false,
                Some(request_id),
                started,
            )
        })
}

/// What a call to Google answered.
pub struct Reply {
    pub status: u16,
    pub content_type: Option<String>,
    pub body: Vec<u8>,
}

/// What `value[key]` raises on a parsed answer that is no Hash.
pub fn index_failure(class: &str, value: &Rb) -> Failure {
    let message = match class {
        "TypeError" => "no implicit conversion of String into Integer".to_string(),
        "ArgumentError" => "invalid byte sequence in UTF-8".to_string(),
        _ => format!("undefined method `[]' for {}", ruby_receiver(value)),
    };
    Failure::raised(class, message)
}

/// How Ruby 3.3 names a receiver in a NoMethodError.
pub fn ruby_receiver(value: &Rb) -> String {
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
pub fn oauth2_status(reply: &Reply, parsed: &Rb) -> Result<(), Failure> {
    if (200..300).contains(&reply.status) {
        Ok(())
    } else {
        Err(oauth2_error(reply, parsed))
    }
}

/// `OAuth2::Error.new(response)` and its message: `<error>: <error_description>` when the parsed
/// body is a Hash with either, then the body.
pub fn oauth2_error(reply: &Reply, parsed: &Rb) -> Failure {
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
pub fn snaky_to_s(value: &Rb) -> String {
    match value {
        Rb::Hash(_) => snaky_inspect(value),
        other => other.to_s(),
    }
}

pub fn snaky_inspect(value: &Rb) -> String {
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
pub fn parsed(reply: &Reply) -> Result<Rb, (String, String)> {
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
pub fn parse_query(body: &[u8]) -> Rb {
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
pub async fn call(
    core: &Core,
    endpoint: &Endpoint,
    headers: &[(&str, &str)],
    body: Option<String>,
    trace: &RequestTrace<'_>,
) -> Result<Reply, Failure> {
    let method = if body.is_some() {
        reqwest::Method::POST
    } else {
        reqwest::Method::GET
    };
    call_as(core, endpoint, method, None, headers, body, trace).await
}

/// `call` with the method given and a query after the endpoint's path (oauth2's
/// `post_with_query_string`: a POST with no body).
pub async fn call_as(
    core: &Core,
    endpoint: &Endpoint,
    method: reqwest::Method,
    query: Option<&str>,
    headers: &[(&str, &str)],
    body: Option<String>,
    trace: &RequestTrace<'_>,
) -> Result<Reply, Failure> {
    let url = match query {
        Some(query) => format!("{}?{query}", endpoint.url),
        None => endpoint.url.clone(),
    };
    let sentry = trace.http_client_headers();
    let sentry_header = |name: &str| {
        sentry
            .get(name)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string()
    };
    let attempts = if method == reqwest::Method::GET { 2 } else { 1 };
    let (host, port) = (&endpoint.address.0, endpoint.address.1);
    let mut attempt = 0;
    loop {
        attempt += 1;
        let mut request = core
            .client
            .request(method.clone(), &url)
            .header("User-Agent", &core.agent);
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
pub fn transport_failure(error: &RubyError) -> Failure {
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

/// `SocialSignIn.call(auth, consent:)` and the action's `sign_in`.
pub async fn sign_in(
    core: &Core,
    provider: &str,
    auth: &Auth,
    consent: bool,
    locale: &'static str,
) -> SignIn {
    match social_sign_in(core, provider, auth, consent, locale).await {
        Ok(Ok((user, created))) => SignIn::User(user.id, user.encrypted_password, created),
        Ok(Err(error)) => SignIn::Refused(error),
        Err(raised) => SignIn::Raised(raised),
    }
}

pub struct User {
    pub id: i64,
    pub encrypted_password: String,
    pub consented: bool,
}

pub type Decided = Result<Result<User, &'static str>, RubyError>;

pub async fn social_sign_in(
    core: &Core,
    provider: &str,
    auth: &Auth,
    consent: bool,
    locale: &'static str,
) -> Result<Result<(User, bool), &'static str>, RubyError> {
    // `Result#created`: a user made here (none had the email).
    let made = |decided: Decided, created: bool| decided.map(|r| r.map(|user| (user, created)));
    if auth.uid.contains('\0') {
        return Err(null_byte());
    }
    if let Some(user) = find_identity(core, provider, &auth.uid).await? {
        return made(finish(core, user, consent).await, false);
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
    let user = find_by_email(core, &auth.email).await?;
    if !consent && !user.as_ref().is_some_and(|u| u.consented) {
        return Ok(Err("consent_required"));
    }
    let new = user.is_none();
    let created = create(core, provider, auth, user, locale).await?;
    match created {
        Created::User(user) => made(finish(core, user, consent).await, new),
        Created::Invalid => Ok(Err("invalid")),
        // `RecordNotUnique`: a double-clicked callback linked it first.
        Created::Taken => match find_identity(core, provider, &auth.uid).await? {
            Some(user) => made(finish(core, user, consent).await, false),
            None => Ok(Err("invalid")),
        },
    }
}

/// What `pg` raises for a NUL in a query's text.
pub fn null_byte() -> RubyError {
    RubyError::new("ArgumentError", "string contains null byte")
}

pub fn db_error(why: &sqlx::Error) -> RubyError {
    RubyError::new(
        "ActiveRecord::StatementInvalid",
        format!("PG::Error: {why}"),
    )
}

/// `UserIdentity.find_by(provider:, uid:)&.user`.
pub async fn find_identity(
    core: &Core,
    provider: &str,
    uid: &str,
) -> Result<Option<User>, RubyError> {
    let row: Option<(i64, String, bool)> = sqlx::query_as(
        "SELECT \"users\".\"id\", \"users\".\"encrypted_password\", \
         \"users\".\"privacy_accepted_at\" IS NOT NULL FROM \"user_identities\" \
         INNER JOIN \"users\" ON \"users\".\"id\" = \"user_identities\".\"user_id\" \
         WHERE \"user_identities\".\"provider\" = $1 AND \"user_identities\".\"uid\" = $2 LIMIT 1",
    )
    .bind(provider)
    .bind(uid)
    .fetch_optional(core.db.primary())
    .await
    .map_err(|e| db_error(&e))?;
    Ok(row.map(|(id, encrypted_password, consented)| User {
        id,
        encrypted_password,
        consented,
    }))
}

/// `User.find_by("LOWER(email) = ?", email)`.
pub async fn find_by_email(core: &Core, email: &str) -> Result<Option<User>, RubyError> {
    let row: Option<(i64, String, bool)> = sqlx::query_as(
        "SELECT \"users\".\"id\", \"users\".\"encrypted_password\", \
         \"users\".\"privacy_accepted_at\" IS NOT NULL FROM \"users\" \
         WHERE (LOWER(email) = $1) LIMIT 1",
    )
    .bind(email)
    .fetch_optional(core.db.primary())
    .await
    .map_err(|e| db_error(&e))?;
    Ok(row.map(|(id, encrypted_password, consented)| User {
        id,
        encrypted_password,
        consented,
    }))
}

pub enum Created {
    User(User),
    /// `ActiveRecord::RecordInvalid`.
    Invalid,
    /// `ActiveRecord::RecordNotUnique`.
    Taken,
}

/// The transaction: `User.create!` when there is no user, then `user.identities.create!`, with
/// the validations Rails runs (rolled back together when either fails).
pub async fn create(
    core: &Core,
    provider: &str,
    auth: &Auth,
    user: Option<User>,
    locale: &'static str,
) -> Result<Created, RubyError> {
    let new_user = match &user {
        Some(_) => None,
        None => {
            let name =
                display_name(auth).unwrap_or_else(|| core.text(locale, "social_auth.default_name"));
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
    let mut tx = core.db.primary().begin().await.map_err(|e| db_error(&e))?;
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
    .bind(provider)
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
    .bind(provider)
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

pub fn unique_violation(why: &sqlx::Error) -> bool {
    matches!(why, sqlx::Error::Database(db) if db.code().as_deref() == Some("23505"))
}

/// `finish`: with consent, `record_privacy_consent!`; without, a user who never consented is
/// refused.
pub async fn finish(core: &Core, user: User, consent: bool) -> Decided {
    if consent {
        sqlx::query(
            "UPDATE \"users\" SET \"privacy_accepted_at\" = $1::timestamp, \
             \"privacy_policy_version\" = $2 WHERE \"users\".\"id\" = $3",
        )
        .bind(timestamp(SystemTime::now()))
        .bind(&core.privacy_policy_version)
        .bind(user.id)
        .execute(core.db.primary())
        .await
        .map_err(|e| db_error(&e))?;
    } else if !user.consented {
        return Ok(Err("consent_required"));
    }
    Ok(Ok(user))
}

/// `display_name`: the first of the name, `"first last"` and the email's local part with at least
/// 2 characters once stripped, cut to 100 and stripped again; `None` for the default name.
pub fn display_name(auth: &Auth) -> Option<String> {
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
pub fn ruby_strip(text: &str) -> &str {
    text.trim_matches(|c| matches!(c, '\0' | '\t' | '\n' | '\x0b' | '\x0c' | '\r' | ' '))
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::Method;

    use super::*;
    use crate::rails_session::{Keys, SESSION_COOKIE};

    const SECRET: &str = "social-test-not-a-secret";

    /// The visit of a callback to `target` on a social sign-in's session holding `state`.
    fn visit(target: &str, state: Option<&str>) -> Visit {
        let mut session = Map::new();
        session.insert("session_id".into(), Json::String("abc123".into()));
        session.insert("omniauth.params".into(), Json::Object(Map::new()));
        if let Some(state) = state {
            session.insert("omniauth.state".into(), Json::String(state.into()));
        }
        let keys = Keys::derive(SECRET);
        let raw = keys.write_encrypted(SESSION_COOKIE, &Json::Object(session), None);
        let req = axum::http::Request::builder()
            .method(Method::GET)
            .uri(target)
            .header(
                header::COOKIE,
                format!("{SESSION_COOKIE}={}", crate::rails_session::escape(&raw)),
            )
            .body(Body::empty())
            .expect("a request");
        let query: Vec<&str> = ["state", "code"]
            .iter()
            .chain(&ERROR_QUERY)
            .copied()
            .collect();
        Visit::read_social_callback(&req, &keys, &query).expect("a callback")
    }

    fn checked(target: &str, state: Option<&str>) -> (String, Option<(String, String)>, Visit) {
        let mut visit = visit(target, state);
        let (code, failure) = callback_checks(&mut visit);
        let failure = failure.map(|f| (f.key.clone(), f.line("google_oauth2")));
        (code, failure, visit)
    }

    /// omniauth-oauth2's `callback_phase` before the exchange, as Rust answers it with no Rails.
    #[test]
    fn fails_callbacks_as_omniauth_oauth2() {
        let path = "/users/auth/google_oauth2/callback";
        // The right state and a code: the exchange, the stored state taken.
        let (code, failure, visit) = checked(&format!("{path}?state=s1&code=c1"), Some("s1"));
        assert_eq!((code.as_str(), failure), ("c1", None));
        assert_eq!(visit.session_string("omniauth.state"), None);
        // No state parameter: csrf_detected, the stored state left where it is.
        let (_, failure, visit) = checked(&format!("{path}?code=c1"), Some("s1"));
        assert_eq!(
            failure.map(|f| f.1).as_deref(),
            Some(
                "(google_oauth2) Authentication failure! csrf_detected: \
                 OmniAuth::Strategies::OAuth2::CallbackError, csrf_detected | CSRF detected"
            )
        );
        assert_eq!(visit.session_string("omniauth.state"), Some("s1"));
        // Another state: csrf_detected, the stored one deleted.
        let (_, failure, visit) = checked(&format!("{path}?state=s2&code=c1"), Some("s1"));
        assert_eq!(failure.map(|f| f.0).as_deref(), Some("csrf_detected"));
        assert_eq!(visit.session_string("omniauth.state"), None);
        // No stored state (a session that lost it): `secure_compare` raises, `call!` fails.
        let (_, failure, _) = checked(&format!("{path}?state=s1&code=c1"), None);
        assert_eq!(
            failure.map(|f| f.0).as_deref(),
            Some("undefined method `bytesize' for nil")
        );
        // The visitor said no at the provider.
        let target = format!(
            "{path}?state=s1&error=access_denied&error_description=The+user+denied&error_uri=https%3A%2F%2Fx"
        );
        let (_, failure, _) = checked(&target, Some("s1"));
        assert_eq!(
            failure.map(|f| f.1).as_deref(),
            Some(
                "(google_oauth2) Authentication failure! access_denied: \
                 OmniAuth::Strategies::OAuth2::CallbackError, access_denied | The user denied | https://x"
            )
        );
        // `error_reason` names the failure and stands in for a missing description.
        let target = format!("{path}?state=s1&error=e&error_reason=user_denied");
        let (_, failure, _) = checked(&target, Some("s1"));
        let (key, line) = failure.expect("a failure");
        assert_eq!(key, "user_denied");
        assert!(line.ends_with("CallbackError, e | user_denied"), "{line}");
        // No code: never sent to the provider.
        let (_, failure, _) = checked(&format!("{path}?state=s1&code="), Some("s1"));
        assert_eq!(failure.map(|f| f.0).as_deref(), Some("invalid_credentials"));
    }
}
