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

use std::ops::Deref;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Request, State};
use axum::http::HeaderMap;
use axum::response::Response;
use base64::Engine as _;

use super::buy::moyasar::{Rb, parse};
use super::html::Site;
use super::otp::{read_body, ruby_blank};
use super::social::{
    Auth, Core, Endpoint, Failure, Names, Plan, call, check_proxies, faraday_escape, faraday_query,
    finish_callback, index_failure, oauth2_status, parsed, ruby_receiver, ruby_strip,
};
use crate::effects::pg::Databases;
use crate::effects::sentry::RequestTrace;
use crate::original::{self, Original};

/// Kill switch: `RUST_ANYTHING_UNIT_GOOGLE_SIGN_IN=original` leaves both paths to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_GOOGLE_SIGN_IN";

pub const REQUEST_PATH: &str = "/users/auth/google_oauth2";
pub const CALLBACK_PATH: &str = "/users/auth/google_oauth2/callback";

const PROVIDER: &str = "google_oauth2";
const TRANSACTION: &str = "Users::OmniauthCallbacksController#google_oauth2";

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

/// What the unit loads at start.
pub struct Google {
    core: Core,
    client_id: String,
    /// `Authorization: Basic base64(id:secret)` for the code's grant.
    basic: String,
    authorize_url: String,
    token: Endpoint,
    tokeninfo: Endpoint,
    userinfo: Endpoint,
}

impl Deref for Google {
    type Target = Core;

    fn deref(&self) -> &Core {
        &self.core
    }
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
        check_proxies(&env, &[&token, &tokeninfo, &userinfo], "Google")?;
        let core = Core::load(root, site, db, &env)?;
        let basic =
            base64::engine::general_purpose::STANDARD.encode(format!("{client_id}:{secret}"));
        Ok(Self {
            core,
            client_id,
            basic: format!("Basic {basic}"),
            authorize_url,
            token,
            tokeninfo,
            userinfo,
        })
    }
}

/// The names the callback prints.
const NAMES: Names = Names {
    provider: PROVIDER,
    short: "google",
    switch: SWITCH,
    transaction: TRANSACTION,
    callback_path: CALLBACK_PATH,
};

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
    let (visit, base, state) = super::social::request_phase(req, body, REQUEST_PATH, &google.site)?;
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

// The callback

pub async fn serve_callback(
    google: Arc<Google>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    if let Some(plan) = callback_plan(&google, &req) {
        if plan.failure.is_some() {
            return super::social::fail_callback(&google, &NAMES, plan, req.headers()).await;
        }
        return callback(&google, plan, req.headers()).await;
    }
    original::fallback("google", "declined", State(original), req).await
}

/// Everything that sends the callback to Rails, decided before Google is called.
fn callback_plan<'a>(google: &'a Google, req: &Request) -> Option<Plan<'a>> {
    super::social::callback_plan(google, req, CALLBACK_PATH, &CALLBACK_QUERY)
}

async fn callback(google: &Google, plan: Plan<'_>, headers: &HeaderMap) -> Response {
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
    // `callback_call` and the state check.
    visit.take("omniauth.origin");
    visit.take("omniauth.params");
    visit.take("omniauth.state");
    let auth = exchange(google, &code, &base, &trace).await;
    finish_callback(google, &NAMES, visit, &base, analytics, &scope, auth).await
}

// Google's three calls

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
    // `access_token.expired?` would refresh: no refresh token comes with this grant.
    let (token_hash, access_token) = super::social::granted(&reply)?;
    let field = |name: &str| {
        token_hash
            .iter()
            .find(|(key, _)| key == name.as_bytes())
            .map(|(_, value)| value)
    };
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::units::social::*;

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
            failure.line(PROVIDER),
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
