//! LinkedIn sign-in: OmniAuth's `linkedin` strategy (omniauth-linkedin-openid 1.0.2 on
//! omniauth-oauth2 1.9.0 and oauth2 2.0.25) and `Users::OmniauthCallbacksController#linkedin`, as
//! Google's unit answers Google's (`google.rs`, the shared parts in `social.rs`).
//!
//! - `POST /users/auth/linkedin`: the request phase, `Rack::Response#redirect` to
//!   `https://www.linkedin.com/oauth/v2/authorization` with `client_id`, `redirect_uri`,
//!   `response_type=code`, `scope=openid profile email` and the state.
//! - `GET /users/auth/linkedin/callback`: the state, the code's grant (`post_with_query_string`:
//!   a POST whose query carries `client_secret`, `code`, `grant_type` and `redirect_uri`, with
//!   Basic credentials and no body), `GET https://api.linkedin.com/v2/userinfo` with the Bearer
//!   token, then SocialSignIn as for Google: `email_verified` read from the profile.
//!
//! On only when Rails has LinkedIn on (`LINKEDIN_CLIENT_ID` and `LINKEDIN_CLIENT_SECRET` set);
//! otherwise neither path has a route in Rails and the unit registers none.

use std::ops::Deref;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::HeaderMap;
use axum::response::Response;
use base64::Engine as _;

use super::buy::moyasar::Rb;
use super::html::Site;
use super::otp::{read_body, ruby_blank};
use super::social::{
    Auth, Core, Endpoint, Failure, Names, Plan, call, call_as, check_proxies, faraday_query,
    finish_callback, granted, index_failure, info_name, oauth2_status, parsed, ruby_strip,
};
use crate::effects::pg::Databases;
use crate::effects::sentry::RequestTrace;
use crate::original::{self, Original};

/// Kill switch: `RUST_ANYTHING_UNIT_LINKEDIN_SIGN_IN=original` leaves both paths to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_LINKEDIN_SIGN_IN";

pub const REQUEST_PATH: &str = "/users/auth/linkedin";
pub const CALLBACK_PATH: &str = "/users/auth/linkedin/callback";

const PROVIDER: &str = "linkedin";
const TRANSACTION: &str = "Users::OmniauthCallbacksController#linkedin";

const AUTHORIZE_URL: &str = "https://www.linkedin.com/oauth/v2/authorization";
const TOKEN_URL: &str = "https://www.linkedin.com/oauth/v2/accessToken";
const USERINFO_URL: &str = "https://api.linkedin.com/v2/userinfo";

/// What LinkedIn adds to the callback: the state and the code only.
const CALLBACK_QUERY: [&str; 2] = ["state", "code"];

const NAMES: Names = Names {
    provider: PROVIDER,
    short: "linkedin",
    switch: SWITCH,
    transaction: TRANSACTION,
    callback_path: CALLBACK_PATH,
};

/// What the unit loads at start.
pub struct Linkedin {
    core: Core,
    client_id: String,
    secret: String,
    /// `Authorization: Basic base64(id:secret)` (oauth2's default `basic_auth`).
    basic: String,
    token: Endpoint,
    userinfo: Endpoint,
}

impl Deref for Linkedin {
    type Target = Core;

    fn deref(&self) -> &Core {
        &self.core
    }
}

impl Linkedin {
    /// `Ok(None)` when Rails has no LinkedIn sign-in (`SocialAuth.configured`: either variable
    /// blank), so no route on either side; `Err` (the unit stays off) when Faraday would go
    /// through a proxy, or for anything the unit cannot read as Rails does.
    pub fn load(
        root: &std::path::Path,
        site: Arc<Site>,
        db: Databases,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Self>, String> {
        let client_id = env("LINKEDIN_CLIENT_ID").unwrap_or_default();
        let secret = env("LINKEDIN_CLIENT_SECRET").unwrap_or_default();
        if ruby_blank(&client_id) || ruby_blank(&secret) {
            return Ok(None);
        }
        let token = Endpoint::read(TOKEN_URL)?;
        let userinfo = Endpoint::read(USERINFO_URL)?;
        check_proxies(&env, &[&token, &userinfo], "LinkedIn")?;
        let core = Core::load(root, site, db, &env)?;
        let basic =
            base64::engine::general_purpose::STANDARD.encode(format!("{client_id}:{secret}"));
        Ok(Some(Self {
            core,
            client_id,
            secret,
            basic: format!("Basic {basic}"),
            token,
            userinfo,
        }))
    }
}

// The request phase

pub async fn serve_request(
    linkedin: Arc<Linkedin>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let (req, body) = match read_body(req).await {
        Ok(read) => read,
        Err(response) => return response,
    };
    if let Some(body) = body
        && let Some(response) = request_phase(&linkedin, &req, &body)
    {
        return response;
    }
    original::fallback("linkedin", "declined", State(original), req).await
}

fn request_phase(linkedin: &Linkedin, req: &Request, body: &[u8]) -> Option<Response> {
    let (visit, base, state) =
        super::social::request_phase(req, body, REQUEST_PATH, &linkedin.site)?;
    let location = authorize_location(&linkedin.client_id, &base, &state);
    let body = format!("Redirecting to {location}...");
    visit.middleware_redirect(&linkedin.site, &location, body)
}

/// `client.auth_code.authorize_url`: the authorize URL's own `response_type=code` merged with
/// the strategy's parameters, sorted and escaped as Faraday.
fn authorize_location(client_id: &str, base: &str, state: &str) -> String {
    let redirect_uri = format!("{base}{CALLBACK_PATH}");
    let params = [
        ("client_id", client_id),
        ("redirect_uri", redirect_uri.as_str()),
        ("response_type", "code"),
        ("scope", "openid profile email"),
        ("state", state),
    ];
    format!("{AUTHORIZE_URL}?{}", faraday_query(&params))
}

// The callback

pub async fn serve_callback(
    linkedin: Arc<Linkedin>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    if let Some(plan) =
        super::social::callback_plan(&linkedin, &req, CALLBACK_PATH, &CALLBACK_QUERY)
    {
        if plan.failure.is_some() {
            return super::social::fail_callback(&linkedin, &NAMES, plan, req.headers()).await;
        }
        return callback(&linkedin, plan, req.headers()).await;
    }
    original::fallback("linkedin", "declined", State(original), req).await
}

async fn callback(linkedin: &Linkedin, plan: Plan<'_>, headers: &HeaderMap) -> Response {
    let Plan {
        mut visit,
        code,
        base,
        trace,
        analytics,
        ..
    } = plan;
    let request_id = visit.request_id();
    let request_id = request_id.to_str().unwrap_or_default();
    let scope = super::social::scope(&NAMES, &trace, &base, headers, request_id);
    visit.take("omniauth.origin");
    visit.take("omniauth.params");
    visit.take("omniauth.state");
    let auth = exchange(linkedin, &code, &base, &trace).await;
    finish_callback(linkedin, &NAMES, visit, &base, analytics, &scope, auth).await
}

/// The grant's query: oauth2's `grant_type` and `code`, the `redirect_uri`, the strategy's
/// `client_secret`, sorted as Faraday sorts a query.
fn token_query(linkedin_secret: &str, code: &str, base: &str) -> String {
    faraday_query(&[
        ("client_secret", linkedin_secret),
        ("code", code),
        ("grant_type", "authorization_code"),
        ("redirect_uri", &format!("{base}{CALLBACK_PATH}")),
    ])
}

/// `callback_phase` from the code's grant to the auth hash: `Err` is OmniAuth's `fail!`.
async fn exchange(
    linkedin: &Linkedin,
    code: &str,
    base: &str,
    trace: &RequestTrace<'_>,
) -> Result<Auth, Failure> {
    let query = token_query(&linkedin.secret, code, base);
    let reply = call_as(
        linkedin,
        &linkedin.token,
        reqwest::Method::POST,
        Some(&query),
        &[("Authorization", &linkedin.basic)],
        None,
        trace,
    )
    .await?;
    let (_, access_token) = granted(&reply)?;
    let bearer = format!("Bearer {access_token}");
    let reply = call(
        linkedin,
        &linkedin.userinfo,
        &[("Authorization", &bearer)],
        None,
        trace,
    )
    .await?;
    let raw_info = parsed(&reply).map_err(|f| Failure::raised(&f.0, f.1))?;
    oauth2_status(&reply, &raw_info)?;
    auth_from(&raw_info)
}

/// The auth hash from `raw_info`: `uid` its `sub`; `info` its `email`, `given_name` and
/// `family_name` (no `name`, so `InfoHash#name` falls back); `email_verified` from it, as
/// SocialSignIn reads it for LinkedIn.
fn auth_from(raw_info: &Rb) -> Result<Auth, Failure> {
    if !matches!(raw_info, Rb::Hash(_)) {
        // `extra.raw_info.email_verified` on anything but a Hash raises.
        return Err(Failure::raised(
            "NoMethodError",
            "undefined method `[]' for the LinkedIn profile",
        ));
    }
    let get = |key: &str| {
        raw_info
            .index(key)
            .map_err(|class| index_failure(class, raw_info))
    };
    let uid = get("sub")?.map(|v| v.to_s()).unwrap_or_default();
    let email = get("email")?;
    let first_name = get("given_name")?;
    let last_name = get("family_name")?;
    let verified = get("email_verified")?;
    let text = |value: &Option<Rb>| match value {
        None | Some(Rb::Nil) => String::new(),
        Some(value) => value.to_s(),
    };
    let name = info_name(
        None,
        first_name.as_ref(),
        last_name.as_ref(),
        email.as_ref(),
    );
    Ok(Auth {
        uid,
        email: ruby_strip(&text(&email)).to_lowercase(),
        email_verified: matches!(verified, Some(Rb::True)) || Rb::is_str(verified.as_ref(), "true"),
        name,
        first_name: text(&first_name),
        last_name: text(&last_name),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::units::buy::moyasar::parse;

    #[test]
    fn authorize_url_as_faraday_writes_it() {
        assert_eq!(
            authorize_location("abc", "https://seera.test", "s1"),
            "https://www.linkedin.com/oauth/v2/authorization?client_id=abc\
             &redirect_uri=https%3A%2F%2Fseera.test%2Fusers%2Fauth%2Flinkedin%2Fcallback\
             &response_type=code&scope=openid%20profile%20email&state=s1"
        );
        assert_eq!(
            token_query("s e", "c/1", "http://x"),
            "client_secret=s%20e&code=c%2F1&grant_type=authorization_code\
             &redirect_uri=http%3A%2F%2Fx%2Fusers%2Fauth%2Flinkedin%2Fcallback"
        );
    }

    #[test]
    fn reads_the_profile_as_the_strategy() {
        let profile = parse(
            br#"{"sub":"abc","email":" Sara@Example.COM ","given_name":"Sara","family_name":"Ali","email_verified":true}"#,
        )
        .unwrap();
        let auth = auth_from(&profile).unwrap();
        assert_eq!(auth.uid, "abc");
        assert_eq!(auth.email, "sara@example.com");
        assert!(auth.email_verified);
        assert_eq!(auth.name, "Sara Ali");
        // No names: `InfoHash#name` is the email as LinkedIn sent it.
        let profile = parse(br#"{"sub":1,"email":"A@b.co","email_verified":"true"}"#).unwrap();
        let auth = auth_from(&profile).unwrap();
        assert_eq!((auth.uid.as_str(), auth.name.as_str()), ("1", "A@b.co"));
        assert!(auth.email_verified);
        // Nothing verified unless LinkedIn says so.
        let profile = parse(br#"{"sub":"x","email":"a@b.co","email_verified":"yes"}"#).unwrap();
        assert!(!auth_from(&profile).unwrap().email_verified);
        assert!(auth_from(&parse(br#""text""#).unwrap()).is_err());
    }
}
