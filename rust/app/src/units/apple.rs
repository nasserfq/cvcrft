//! Apple sign-in: OmniAuth's `apple` strategy (omniauth-apple 1.4.0 on omniauth-oauth2 1.9.0,
//! oauth2 2.0.25 and json-jwt 1.17.2), `SocialAuthController#apple_form_post` and
//! `Users::OmniauthCallbacksController#apple`, as Google's unit answers Google's (`google.rs`, the
//! shared parts in `social.rs`).
//!
//! - `POST /users/auth/apple`: the request phase. `SocialAuth::APPLE_SETUP` makes the
//!   `redirect_uri` `<base>/auth/apple/form_post`; the authorize URL carries `client_id`, a
//!   `nonce` (`SecureRandom.urlsafe_base64(16)`, kept in `omniauth.nonce` after the state),
//!   `redirect_uri`, `response_mode=form_post`, `response_type=code`, `scope=email name` and the
//!   state.
//! - `POST /auth/apple/form_post`: Apple's cross-site answer, bounced with a 303 to
//!   `/users/auth/apple/callback?<code state id_token user error, to_query>`.
//! - `GET /users/auth/apple/callback`: the state; the code's grant (`auth_scheme: :request_body`:
//!   `client_id` and an ES256 `client_secret` JWT signed with `APPLE_PRIVATE_KEY`, kid
//!   `APPLE_KEY_ID`, iss `APPLE_TEAM_ID`, 60 s); the grant's `id_token` checked against Apple's
//!   JWKS (the key by `kid`, the signature, `iss`, `aud`, `iat`, `exp`, and the nonce when
//!   `nonce_supported`, which takes `omniauth.nonce` out of the session); the name from the `user`
//!   parameter; SocialSignIn (Apple's email always counts as verified).
//!
//! Rails answers a callback that carries `id_token` or `error`: with an `id_token` in the request
//! the strategy's `client_id` turns nil before the grant, and Rust does not copy that. A `user`
//! that is not a plain `{"name": {"firstName": ..., "lastName": ...}}` goes to Rails too.
//!
//! On only when Rails has Apple on (`APPLE_CLIENT_ID`, `APPLE_TEAM_ID`, `APPLE_KEY_ID` and
//! `APPLE_PRIVATE_KEY` set); otherwise none of the three paths has a route in Rails (the bounce
//! answers 404) and the unit registers none.

use std::ops::Deref;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use base64::Engine as _;
use ring::signature::{self, EcdsaKeyPair};
use serde_json::Value as Json;

use super::buy::moyasar::{Rb, parse};
use super::html::{self, Site, Visit};
use super::otp::{read_body, read_form, ruby_blank};
use super::social::{
    Auth, Core, Endpoint, Failure, Names, Plan, call, check_proxies, faraday_query,
    finish_callback, granted, info_name, ruby_strip, unix_now,
};
use super::writes::cgi_escape;
use crate::effects::pg::Databases;
use crate::effects::sentry::RequestTrace;
use crate::original::{self, Original};

/// Kill switch: `RUST_ANYTHING_UNIT_APPLE_SIGN_IN=original` leaves all three paths to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_APPLE_SIGN_IN";

pub const REQUEST_PATH: &str = "/users/auth/apple";
pub const CALLBACK_PATH: &str = "/users/auth/apple/callback";
pub const FORM_POST_PATH: &str = "/auth/apple/form_post";

const PROVIDER: &str = "apple";
const TRANSACTION: &str = "Users::OmniauthCallbacksController#apple";

/// `OmniAuth::Strategies::Apple::ISSUER`.
const ISSUER: &str = "https://appleid.apple.com";
const AUTHORIZE_URL: &str = "https://appleid.apple.com/auth/authorize";
const TOKEN_URL: &str = "https://appleid.apple.com/auth/token";
const KEYS_URL: &str = "https://appleid.apple.com/auth/keys";

/// `SocialAuthController::APPLE_PARAMS`: what the bounce passes on.
const APPLE_PARAMS: [&str; 5] = ["code", "state", "id_token", "user", "error"];

/// The callback keys Rust answers; `id_token` and `error` go to Rails.
const CALLBACK_QUERY: [&str; 3] = ["state", "code", "user"];

const NAMES: Names = Names {
    provider: PROVIDER,
    short: "apple",
    switch: SWITCH,
    transaction: TRANSACTION,
    callback_path: CALLBACK_PATH,
};

/// What the unit loads at start.
pub struct Apple {
    core: Core,
    client_id: String,
    team_id: String,
    key_id: String,
    key: EcdsaKeyPair,
    token: Endpoint,
    keys: Endpoint,
}

impl Deref for Apple {
    type Target = Core;

    fn deref(&self) -> &Core {
        &self.core
    }
}

impl Apple {
    /// `Ok(None)` when Rails has no Apple sign-in (`SocialAuth.configured`: any of the four
    /// variables blank); `Err` (the unit stays off) for a private key Rust cannot sign with as
    /// `OpenSSL::PKey::EC` would, a proxy Faraday would use, or anything else Rust cannot read.
    pub fn load(
        root: &std::path::Path,
        site: Arc<Site>,
        db: Databases,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Self>, String> {
        let read = |name: &str| env(name).unwrap_or_default();
        let (client_id, team_id, key_id, pem) = (
            read("APPLE_CLIENT_ID"),
            read("APPLE_TEAM_ID"),
            read("APPLE_KEY_ID"),
            read("APPLE_PRIVATE_KEY"),
        );
        if [&client_id, &team_id, &key_id, &pem]
            .iter()
            .any(|value| ruby_blank(value))
        {
            return Ok(None);
        }
        let key = private_key(&pem)?;
        let token = Endpoint::read(TOKEN_URL)?;
        let keys = Endpoint::read(KEYS_URL)?;
        check_proxies(&env, &[&token, &keys], "Apple")?;
        let core = Core::load(root, site, db, &env)?;
        Ok(Some(Self {
            core,
            client_id,
            team_id,
            key_id,
            key,
            token,
            keys,
        }))
    }
}

/// `client_secret`: `JSON::JWT.new(iss: team_id, aud: ISSUER, sub: client_id, iat:, exp: iat +
/// 60)` with `kid` the key's id, signed ES256 (`typ`, `alg`, `kid` in the header, in that order).
fn client_secret(apple: &Apple, now: i64) -> Result<String, Failure> {
    sign_client_secret(
        &apple.key,
        &apple.team_id,
        &apple.client_id,
        &apple.key_id,
        now,
    )
}

fn sign_client_secret(
    key: &EcdsaKeyPair,
    team_id: &str,
    client_id: &str,
    key_id: &str,
    now: i64,
) -> Result<String, Failure> {
    let header = serde_json::json!({"typ": "JWT", "alg": "ES256", "kid": key_id});
    let claims = serde_json::json!({
        "iss": team_id,
        "aud": ISSUER,
        "sub": client_id,
        "iat": now,
        "exp": now + 60,
    });
    let b64 = |bytes: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    let input = format!(
        "{}.{}",
        b64(header.to_string().as_bytes()),
        b64(claims.to_string().as_bytes())
    );
    let rng = ring::rand::SystemRandom::new();
    let signed = key
        .sign(&rng, input.as_bytes())
        .map_err(|_| Failure::raised("OpenSSL::PKey::PKeyError", "signing failed"))?;
    Ok(format!("{input}.{}", b64(signed.as_ref())))
}

/// `SocialAuth.apple_private_key`: a PEM (`\n` written as two characters turned into newlines),
/// else Base64 of one; read as the PKCS#8 P-256 key Apple issues (`.p8`).
fn private_key(raw: &str) -> Result<EcdsaKeyPair, String> {
    let pem = if raw.contains("BEGIN") {
        raw.replace("\\n", "\n")
    } else {
        // `Base64.decode64`: anything outside the alphabet skipped.
        let clean: String = raw
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '+' || *c == '/')
            .collect();
        let bytes = base64::engine::general_purpose::STANDARD_NO_PAD
            .decode(clean.as_bytes())
            .map_err(|e| format!("APPLE_PRIVATE_KEY: not Base64 ({e})"))?;
        String::from_utf8(bytes).map_err(|_| "APPLE_PRIVATE_KEY: not a PEM".to_string())?
    };
    let body: String = pem
        .lines()
        .skip_while(|line| !line.starts_with("-----BEGIN PRIVATE KEY-----"))
        .skip(1)
        .take_while(|line| !line.starts_with("-----END"))
        .collect::<Vec<_>>()
        .concat();
    let der = base64::engine::general_purpose::STANDARD
        .decode(body.trim())
        .map_err(|_| "APPLE_PRIVATE_KEY: no PKCS#8 PEM (BEGIN PRIVATE KEY)".to_string())?;
    let rng = ring::rand::SystemRandom::new();
    let key = EcdsaKeyPair::from_pkcs8(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, &der, &rng)
        .map_err(|e| format!("APPLE_PRIVATE_KEY: not a P-256 PKCS#8 key ({e})"))?;
    Ok(key)
}

// The request phase

pub async fn serve_request(
    apple: Arc<Apple>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let (req, body) = match read_body(req).await {
        Ok(read) => read,
        Err(response) => return response,
    };
    if let Some(body) = body
        && let Some(response) = request_phase(&apple, &req, &body)
    {
        return response;
    }
    original::fallback("apple", "declined", State(original), req).await
}

fn request_phase(apple: &Apple, req: &Request, body: &[u8]) -> Option<Response> {
    let (mut visit, base, state) =
        super::social::request_phase(req, body, REQUEST_PATH, &apple.site)?;
    let nonce = urlsafe_nonce()?;
    visit.put("omniauth.nonce", Json::String(nonce.clone()));
    let location = authorize_location(&apple.client_id, &base, &state, &nonce);
    let body = format!("Redirecting to {location}...");
    visit.middleware_redirect(&apple.site, &location, body)
}

/// `SecureRandom.urlsafe_base64(16)`: 16 random bytes, URL-safe Base64 without padding.
fn urlsafe_nonce() -> Option<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).ok()?;
    Some(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

fn authorize_location(client_id: &str, base: &str, state: &str, nonce: &str) -> String {
    let redirect_uri = format!("{base}{FORM_POST_PATH}");
    let params = [
        ("client_id", client_id),
        ("nonce", nonce),
        ("redirect_uri", redirect_uri.as_str()),
        ("response_mode", "form_post"),
        ("response_type", "code"),
        ("scope", "email name"),
        ("state", state),
    ];
    format!("{AUTHORIZE_URL}?{}", faraday_query(&params))
}

// The bounce

pub async fn serve_form_post(
    apple: Arc<Apple>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let (req, body) = match read_body(req).await {
        Ok(read) => read,
        Err(response) => return response,
    };
    if let Some(body) = body
        && let Some(response) = form_post(&apple, &req, &body)
    {
        return response;
    }
    original::fallback("apple", "declined", State(original), req).await
}

/// `apple_form_post` (no forgery check): the posted `APPLE_PARAMS` as `to_query` writes them
/// (`CGI.escape`d `key=value` pairs, sorted), a 303 to the callback. A body of other keys, or
/// not a plain form, goes to Rails.
fn form_post(apple: &Apple, req: &Request, body: &[u8]) -> Option<Response> {
    let headers = req.headers();
    if req.uri().path() != FORM_POST_PATH || headers.contains_key("x-http-method-override") {
        return None;
    }
    let form = read_form(headers, body, &APPLE_PARAMS)?;
    let visit = Visit::read_anonymous_form(req, apple.site.keys())?;
    let base = html::base_url(headers)?;
    let location = format!("{base}{}", bounce_path(&form));
    visit.redirect_status(&apple.site, &location, StatusCode::SEE_OTHER)
}

fn bounce_path(form: &[(&str, String)]) -> String {
    let mut pairs: Vec<String> = form
        .iter()
        .map(|(key, value)| format!("{}={}", cgi_escape(key), cgi_escape(value)))
        .collect();
    pairs.sort();
    format!("{CALLBACK_PATH}?{}", pairs.join("&"))
}

// The callback

pub async fn serve_callback(
    apple: Arc<Apple>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    if let Some(plan) = super::social::callback_plan(&apple, &req, CALLBACK_PATH, &CALLBACK_QUERY) {
        // OmniAuth's `fail!` before the exchange reads no `user`.
        if plan.failure.is_some() {
            return super::social::fail_callback(&apple, &NAMES, plan, req.headers()).await;
        }
        if let Some(names) = user_names(plan.visit.param("user").flatten()) {
            return callback(&apple, plan, names, req.headers()).await;
        }
    }
    original::fallback("apple", "declined", State(original), req).await
}

/// The first and last name from the `user` parameter, as `user_info.dig('name', ...)` reads
/// them once `extra`'s `prune!` dropped the empty ones. `None` (Rails answers) for anything but no
/// `user`, or a JSON object whose `name` is absent, null or an object of string or null names.
fn user_names(user: Option<&str>) -> Option<(Option<String>, Option<String>)> {
    let Some(user) = user else {
        return Some((None, None));
    };
    let user = parse(user.as_bytes())?;
    if !matches!(user, Rb::Hash(_)) {
        return None;
    }
    let name = user.index("name").ok()?;
    let name = match name {
        None | Some(Rb::Nil) => return Some((None, None)),
        Some(name @ Rb::Hash(_)) => name,
        Some(_) => return None,
    };
    let part = |key: &str| match name.index(key).ok()? {
        None | Some(Rb::Nil) => Some(None),
        Some(Rb::Str(text)) => {
            let text = String::from_utf8(text).ok()?;
            Some((!text.is_empty()).then_some(text))
        }
        Some(_) => None,
    };
    Some((part("firstName")?, part("lastName")?))
}

async fn callback(
    apple: &Apple,
    plan: Plan<'_>,
    names: (Option<String>, Option<String>),
    headers: &HeaderMap,
) -> Response {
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
    let stored_nonce = visit.session_string("omniauth.nonce").map(str::to_string);
    let mut nonce_taken = false;
    let auth = exchange(
        apple,
        &code,
        &base,
        &trace,
        stored_nonce.as_deref(),
        &mut nonce_taken,
        names,
    )
    .await;
    if nonce_taken {
        visit.take("omniauth.nonce");
    }
    finish_callback(apple, &NAMES, visit, &base, analytics, &scope, auth).await
}

/// `callback_phase` from the code's grant to the auth hash: `Err` is OmniAuth's `fail!`.
async fn exchange(
    apple: &Apple,
    code: &str,
    base: &str,
    trace: &RequestTrace<'_>,
    stored_nonce: Option<&str>,
    nonce_taken: &mut bool,
    (first, last): (Option<String>, Option<String>),
) -> Result<Auth, Failure> {
    let now = unix_now();
    let secret = client_secret(apple, now)?;
    let body = token_body(&apple.client_id, &secret, code, base);
    let reply = call(
        apple,
        &apple.token,
        &[("Content-Type", "application/x-www-form-urlencoded")],
        Some(body),
        trace,
    )
    .await?;
    let (token_hash, _) = granted(&reply)?;
    // `id_info`: the grant's `id_token`; none leaves `uid`'s `id_info[:sub]` raising.
    let id_token = match token_hash.iter().find(|(key, _)| key == b"id_token") {
        Some((_, Rb::Str(text))) => String::from_utf8_lossy(text).into_owned(),
        Some(_) => {
            return Err(Failure::raised(
                "NoMethodError",
                "undefined method `count' for the id_token",
            ));
        }
        None => {
            return Err(Failure::raised(
                "NoMethodError",
                "undefined method `[]' for nil",
            ));
        }
    };
    let token = Jws::decode(&id_token)?;
    let jwk = fetch_jwk(apple, &token, trace).await?;
    token.verify(&jwk)?;
    let claims = verify_claims(
        &token.claims,
        &apple.client_id,
        unix_now(),
        stored_nonce,
        nonce_taken,
    )?;
    Ok(auth_from(&claims, first, last))
}

/// The grant's form: `client_id` and `client_secret` (`request_body`), `code`, `grant_type` and
/// the `redirect_uri` the request phase sent, sorted as Faraday sorts a form.
fn token_body(client_id: &str, secret: &str, code: &str, base: &str) -> String {
    faraday_query(&[
        ("client_id", client_id),
        ("client_secret", secret),
        ("code", code),
        ("grant_type", "authorization_code"),
        ("redirect_uri", &format!("{base}{FORM_POST_PATH}")),
    ])
}

/// An ID token as `JSON::JWT.decode(token, :skip_verification)` reads it.
struct Jws {
    header: Rb,
    claims: Rb,
    signature: Vec<u8>,
    /// The first two segments as sent: what was signed.
    signed: String,
}

/// `Base64.urlsafe_decode64`: padding added when missing, then strict.
fn urlsafe_decode64(segment: &str) -> Result<Vec<u8>, Failure> {
    base64::engine::general_purpose::GeneralPurpose::new(
        &base64::alphabet::URL_SAFE,
        base64::engine::GeneralPurposeConfig::new()
            .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent),
    )
    .decode(segment)
    .map_err(|_| Failure::raised("ArgumentError", "invalid base64"))
}

impl Jws {
    fn decode(token: &str) -> Result<Self, Failure> {
        let segments: Vec<&str> = token.splitn(3, '.').collect();
        if token.matches('.').count() != 2 {
            return Err(Failure::raised(
                "JSON::JWT::InvalidFormat",
                "Invalid JWT Format. JWT should include 3 or 5 segments.",
            ));
        }
        let hash = |segment: &str| -> Result<Rb, Failure> {
            let raw = urlsafe_decode64(segment)?;
            match parse(&raw) {
                Some(value @ Rb::Hash(_)) => Ok(value),
                Some(_) => Err(Failure::raised(
                    "NoMethodError",
                    "undefined method `with_indifferent_access'",
                )),
                None => Err(Failure::raised("JSON::ParserError", "unexpected token")),
            }
        };
        let header = hash(segments[0])?;
        let claims = hash(segments[1])?;
        let signature = urlsafe_decode64(segments[2])?;
        Ok(Self {
            header,
            claims,
            signature,
            signed: format!("{}.{}", segments[0], segments[1]),
        })
    }

    /// `id_token.verify!(jwk)` with no algorithms given: `none` refused, any other `alg` checked
    /// with the key it names. RSA (`RS*`, `PS*`) and P-256/P-384 (`ES256`, `ES384`) keys.
    fn verify(&self, jwk: &Rb) -> Result<(), Failure> {
        let invalid = || {
            Failure::new(
                "invalid_credentials",
                "OmniAuth::Strategies::OAuth2::CallbackError",
                "id_token_signature_invalid | JSON::JWS::VerificationFailed",
            )
        };
        let alg = match self.header.index("alg").ok().flatten() {
            Some(Rb::Str(alg)) => String::from_utf8(alg).map_err(|_| invalid())?,
            _ => return Err(invalid()),
        };
        let field = |key: &str| -> Result<Vec<u8>, Failure> {
            match jwk.index(key).ok().flatten() {
                Some(Rb::Str(text)) => urlsafe_decode64(&String::from_utf8_lossy(&text)),
                _ => Err(invalid()),
            }
        };
        let kty = jwk.index("kty").ok().flatten();
        let message = self.signed.as_bytes();
        let ok = match alg.as_str() {
            "RS256" | "RS384" | "RS512" | "PS256" | "PS384" | "PS512" => {
                if !Rb::is_str(kty.as_ref(), "RSA") {
                    return Err(invalid());
                }
                let params: &signature::RsaParameters = match alg.as_str() {
                    "RS256" => &signature::RSA_PKCS1_2048_8192_SHA256,
                    "RS384" => &signature::RSA_PKCS1_2048_8192_SHA384,
                    "RS512" => &signature::RSA_PKCS1_2048_8192_SHA512,
                    "PS256" => &signature::RSA_PSS_2048_8192_SHA256,
                    "PS384" => &signature::RSA_PSS_2048_8192_SHA384,
                    _ => &signature::RSA_PSS_2048_8192_SHA512,
                };
                let key = signature::RsaPublicKeyComponents {
                    n: field("n")?,
                    e: field("e")?,
                };
                key.verify(params, message, &self.signature).is_ok()
            }
            "ES256" | "ES384" => {
                let (curve, size, params) = if alg == "ES256" {
                    ("P-256", 32, &signature::ECDSA_P256_SHA256_FIXED)
                } else {
                    ("P-384", 48, &signature::ECDSA_P384_SHA384_FIXED)
                };
                if !Rb::is_str(kty.as_ref(), "EC")
                    || !Rb::is_str(jwk.index("crv").ok().flatten().as_ref(), curve)
                {
                    return Err(invalid());
                }
                let (x, y) = (field("x")?, field("y")?);
                if x.len() != size || y.len() != size {
                    return Err(invalid());
                }
                let mut point = vec![4u8];
                point.extend_from_slice(&x);
                point.extend_from_slice(&y);
                signature::UnparsedPublicKey::new(params, point)
                    .verify(message, &self.signature)
                    .is_ok()
            }
            _ => false,
        };
        if ok { Ok(()) } else { Err(invalid()) }
    }
}

/// `fetch_jwk!`: `JSON::JWK::Set::Fetcher.fetch("#{ISSUER}/auth/keys", kid:)`, the first key whose
/// `kid` is the token's. Any failure is `jwks_fetching_failed`.
async fn fetch_jwk(apple: &Apple, token: &Jws, trace: &RequestTrace<'_>) -> Result<Rb, Failure> {
    let failed = |why: &str| {
        Failure::new(
            "invalid_credentials",
            "OmniAuth::Strategies::OAuth2::CallbackError",
            format!("jwks_fetching_failed | {why}"),
        )
    };
    let reply = call(apple, &apple.keys, &[], None, trace)
        .await
        .map_err(|f| failed(&f.message))?;
    if !(200..300).contains(&reply.status) {
        return Err(failed(&format!(
            "the server responded with status {}",
            reply.status
        )));
    }
    let kid = token.header.index("kid").ok().flatten();
    pick_jwk(&reply.body, kid.as_ref()).ok_or_else(|| failed("JSON::JWK::Set::KidNotFound"))
}

fn pick_jwk(body: &[u8], kid: Option<&Rb>) -> Option<Rb> {
    let set = parse(body)?;
    let Some(Rb::Array(keys)) = set.index("keys").ok()? else {
        return None;
    };
    if keys.iter().any(|key| !matches!(key, Rb::Hash(_))) {
        return None;
    }
    keys.into_iter().find(|key| {
        let own = key.index("kid").ok().flatten();
        !matches!(own, None | Some(Rb::Nil) | Some(Rb::False)) && own.as_ref() == kid
    })
}

/// `verify_claims!` in its order (`iss`, `aud`, `iat`, `exp`, then the nonce when
/// `nonce_supported`), then `extra`'s `prune!`: the claims without nil or empty values.
fn verify_claims(
    claims: &Rb,
    client_id: &str,
    now: i64,
    stored_nonce: Option<&str>,
    nonce_taken: &mut bool,
) -> Result<Rb, Failure> {
    let claim = |name: &str| claims.index(name).ok().flatten();
    let invalid = |name: &str| {
        Failure::new(
            "invalid_credentials",
            "OmniAuth::Strategies::OAuth2::CallbackError",
            format!("id_token_claims_invalid | {name} invalid"),
        )
    };
    if !Rb::is_str(claim("iss").as_ref(), ISSUER) {
        return Err(invalid("iss"));
    }
    if !Rb::is_str(claim("aud").as_ref(), client_id) {
        return Err(invalid("aud"));
    }
    if !compare(claim("iat").as_ref(), now, std::cmp::Ordering::is_le)? {
        return Err(invalid("iat"));
    }
    if !compare(claim("exp").as_ref(), now, std::cmp::Ordering::is_ge)? {
        return Err(invalid("exp"));
    }
    if !matches!(
        claim("nonce_supported"),
        None | Some(Rb::Nil) | Some(Rb::False)
    ) {
        let nonce = claim("nonce");
        let matched = match nonce {
            None | Some(Rb::Nil) | Some(Rb::False) => false,
            Some(nonce) => {
                // `stored_nonce` is `session.delete`: read only once the token has a nonce.
                *nonce_taken = true;
                stored_nonce.is_some_and(|stored| Rb::is_str(Some(&nonce), stored))
            }
        };
        if !matched {
            return Err(invalid("nonce"));
        }
    }
    Ok(prune(claims.clone()))
}

/// `claim <= now` or `claim >= now` as Ruby compares: an Integer or a Float (NaN never passes);
/// nil or anything else raises.
fn compare(
    value: Option<&Rb>,
    now: i64,
    passes: fn(std::cmp::Ordering) -> bool,
) -> Result<bool, Failure> {
    let ordering = match value {
        Some(Rb::Int(text)) => match text.parse::<i128>() {
            Ok(time) => Some(time.cmp(&i128::from(now))),
            // Past i128: far in the future or the past.
            Err(_) if text.starts_with('-') => Some(std::cmp::Ordering::Less),
            Err(_) => Some(std::cmp::Ordering::Greater),
        },
        Some(Rb::Float(time)) => time.partial_cmp(&(now as f64)),
        None | Some(Rb::Nil) => {
            return Err(Failure::raised(
                "NoMethodError",
                "undefined method `<=' for nil",
            ));
        }
        Some(_) => {
            return Err(Failure::raised(
                "ArgumentError",
                "comparison of the claim with Integer failed",
            ));
        }
    };
    Ok(ordering.is_some_and(passes))
}

/// omniauth-apple's `prune!`: nil and empty values dropped, nested hashes first.
fn prune(value: Rb) -> Rb {
    match value {
        Rb::Hash(pairs) => Rb::Hash(
            pairs
                .into_iter()
                .map(|(key, value)| (key, prune(value)))
                .filter(|(_, value)| !empty(value))
                .collect(),
        ),
        other => other,
    }
}

fn empty(value: &Rb) -> bool {
    match value {
        Rb::Nil => true,
        Rb::Str(text) => text.is_empty(),
        Rb::Array(items) => items.is_empty(),
        Rb::Hash(pairs) => pairs.is_empty(),
        _ => false,
    }
}

/// The auth hash: `uid` the token's `sub`, `info` its `email`, the names from `user` and
/// `name` their join (`InfoHash#name` falls back on the email).
fn auth_from(claims: &Rb, first: Option<String>, last: Option<String>) -> Auth {
    let claim = |name: &str| claims.index(name).ok().flatten();
    let text = |value: Option<Rb>| value.map(|v| v.to_s()).unwrap_or_default();
    let email = claim("email");
    let joined = [first.as_deref(), last.as_deref()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
    let joined = (!joined.is_empty()).then(|| Rb::Str(joined.into_bytes()));
    let name = info_name(joined.as_ref(), None, None, email.as_ref());
    Auth {
        uid: text(claim("sub")),
        email: ruby_strip(&text(email)).to_lowercase(),
        // SocialSignIn trusts Apple's email.
        email_verified: true,
        name,
        first_name: first.unwrap_or_default(),
        last_name: last.unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::KeyPair as _;

    const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::URL_SAFE_NO_PAD;

    #[test]
    fn authorize_url_and_grant_as_faraday_write_them() {
        assert_eq!(
            authorize_location("com.seera.web", "https://seera.test", "st", "n-1_x"),
            "https://appleid.apple.com/auth/authorize?client_id=com.seera.web&nonce=n-1_x\
             &redirect_uri=https%3A%2F%2Fseera.test%2Fauth%2Fapple%2Fform_post\
             &response_mode=form_post&response_type=code&scope=email%20name&state=st"
        );
        assert_eq!(
            token_body("id", "a.b.c", "c1", "http://x"),
            "client_id=id&client_secret=a.b.c&code=c1&grant_type=authorization_code\
             &redirect_uri=http%3A%2F%2Fx%2Fauth%2Fapple%2Fform_post"
        );
        assert_eq!(urlsafe_nonce().unwrap().len(), 22);
    }

    #[test]
    fn bounces_as_to_query() {
        let form = [
            ("state", "s 1".to_string()),
            ("user", r#"{"name":{"firstName":"Sara"}}"#.to_string()),
            ("code", "c/1~".to_string()),
        ];
        assert_eq!(
            bounce_path(&form),
            "/users/auth/apple/callback?code=c%2F1~&state=s+1\
             &user=%7B%22name%22%3A%7B%22firstName%22%3A%22Sara%22%7D%7D"
        );
        assert_eq!(bounce_path(&[]), "/users/auth/apple/callback?");
    }

    #[test]
    fn reads_the_user_as_the_strategy() {
        assert_eq!(user_names(None), Some((None, None)));
        assert_eq!(
            user_names(Some(
                r#"{"name":{"firstName":"Sara","lastName":""},"email":"x"}"#
            )),
            Some((Some("Sara".into()), None))
        );
        assert_eq!(user_names(Some(r#"{"name":null}"#)), Some((None, None)));
        assert_eq!(user_names(Some("not json")), None);
        assert_eq!(user_names(Some("[1]")), None);
        assert_eq!(user_names(Some(r#"{"name":"Sara"}"#)), None);
        assert_eq!(user_names(Some(r#"{"name":{"firstName":5}}"#)), None);
    }

    fn signed_token(claims: &str, kid: &str) -> (String, Rb) {
        // A P-256 key standing in for Apple's (the strategy takes whatever key the JWKS names).
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
            .unwrap();
        let key = EcdsaKeyPair::from_pkcs8(
            &signature::ECDSA_P256_SHA256_FIXED_SIGNING,
            pkcs8.as_ref(),
            &rng,
        )
        .unwrap();
        let header = format!(r#"{{"alg":"ES256","kid":"{kid}"}}"#);
        let input = format!("{}.{}", B64.encode(header), B64.encode(claims));
        let signed = key.sign(&rng, input.as_bytes()).unwrap();
        let point = key.public_key().as_ref();
        let jwk = format!(
            r#"{{"keys":[{{"kty":"RSA","kid":"other","n":"AQAB","e":"AQAB"}},{{"kty":"EC","crv":"P-256","kid":"{kid}","x":"{}","y":"{}"}}]}}"#,
            B64.encode(&point[1..33]),
            B64.encode(&point[33..]),
        );
        (
            format!("{input}.{}", B64.encode(signed.as_ref())),
            parse(jwk.as_bytes()).unwrap(),
        )
    }

    #[test]
    fn checks_the_signature_with_the_named_key() {
        let (token, set) = signed_token(r#"{"sub":"1"}"#, "k1");
        let jws = Jws::decode(&token).unwrap();
        let body = serde_json::to_vec(&rb_json(&set)).unwrap();
        let jwk = pick_jwk(&body, jws.header.index("kid").unwrap().as_ref()).unwrap();
        assert!(jws.verify(&jwk).is_ok());
        assert!(pick_jwk(&body, Some(&Rb::Str(b"k9".to_vec()))).is_none());
        let mut tampered = token.clone();
        tampered.insert(tampered.find('.').unwrap() + 2, 'A');
        assert!(
            Jws::decode(&tampered)
                .map(|jws| jws.verify(&jwk).is_err())
                .unwrap_or(true)
        );
        assert!(Jws::decode("a.b").is_err());
        assert!(Jws::decode("a.b.c.d").is_err());
        // `alg: none` is refused whatever the key.
        let none = format!(
            "{}.{}.",
            B64.encode(r#"{"alg":"none"}"#),
            B64.encode(r#"{"sub":"1"}"#)
        );
        assert!(Jws::decode(&none).unwrap().verify(&jwk).is_err());
    }

    fn rb_json(value: &Rb) -> Json {
        match value {
            Rb::Nil => Json::Null,
            Rb::True => Json::Bool(true),
            Rb::False => Json::Bool(false),
            Rb::Int(text) => serde_json::from_str(text).unwrap(),
            Rb::Float(f) => serde_json::json!(f),
            Rb::Str(text) => Json::String(String::from_utf8(text.clone()).unwrap()),
            Rb::Array(items) => Json::Array(items.iter().map(rb_json).collect()),
            Rb::Hash(pairs) => Json::Object(
                pairs
                    .iter()
                    .map(|(k, v)| (String::from_utf8(k.clone()).unwrap(), rb_json(v)))
                    .collect(),
            ),
        }
    }

    #[test]
    fn checks_the_claims_in_order() {
        let now = 1_700_000_000;
        let claims = |json: &str| parse(json.as_bytes()).unwrap();
        let ok = r#"{"iss":"https://appleid.apple.com","aud":"cid","iat":1700000000,"exp":1700000300,"sub":"001","email":"A@B.co","nonce_supported":true,"nonce":"n1","email_verified":""}"#;
        let mut taken = false;
        let pruned = verify_claims(&claims(ok), "cid", now, Some("n1"), &mut taken).unwrap();
        assert!(taken);
        assert_eq!(pruned.index("email_verified").unwrap(), None);
        let message = |json: &str, nonce: Option<&str>| {
            let mut taken = false;
            verify_claims(&claims(json), "cid", now, nonce, &mut taken)
                .err()
                .map(|f| f.message)
        };
        assert_eq!(
            message(ok, Some("n2")).unwrap(),
            "id_token_claims_invalid | nonce invalid"
        );
        assert_eq!(
            message(&ok.replace("cid", "other"), Some("n1")).unwrap(),
            "id_token_claims_invalid | aud invalid"
        );
        assert_eq!(
            message(&ok.replace("1700000300", "1699999999"), Some("n1")).unwrap(),
            "id_token_claims_invalid | exp invalid"
        );
        assert_eq!(
            message(
                &ok.replace("\"iat\":1700000000", "\"iat\":1700000001"),
                Some("n1")
            )
            .unwrap(),
            "id_token_claims_invalid | iat invalid"
        );
        assert!(
            message(
                &ok.replace("\"iat\":1700000000", "\"iat\":\"1\""),
                Some("n1")
            )
            .unwrap()
            .starts_with("comparison")
        );
        // No `nonce_supported`: the nonce is neither read nor taken.
        let mut taken = false;
        let plain = ok.replace("\"nonce_supported\":true", "\"nonce_supported\":false");
        assert!(verify_claims(&claims(&plain), "cid", now, None, &mut taken).is_ok());
        assert!(!taken);
        let auth = auth_from(&pruned, Some("Sara".into()), None);
        assert_eq!(
            (auth.uid.as_str(), auth.email.as_str(), auth.name.as_str()),
            ("001", "a@b.co", "Sara")
        );
        assert!(auth.email_verified);
        assert_eq!(auth_from(&pruned, None, None).name, "A@B.co");
    }

    #[test]
    fn signs_the_client_secret_es256() {
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
            .unwrap();
        let pem = format!(
            "-----BEGIN PRIVATE KEY-----\\n{}\\n-----END PRIVATE KEY-----",
            base64::engine::general_purpose::STANDARD.encode(pkcs8.as_ref())
        );
        let key = private_key(&pem).unwrap();
        let point = key.public_key().as_ref().to_vec();
        // Base64 of the PEM reads the same key.
        let encoded = base64::engine::general_purpose::STANDARD.encode(pem.replace("\\n", "\n"));
        assert_eq!(
            private_key(&encoded).unwrap().public_key().as_ref(),
            &point[..]
        );
        assert!(private_key("-----BEGIN EC PRIVATE KEY-----\\nAAAA\\n-----END").is_err());
        let secret =
            sign_client_secret(&key, "TEAM", "com.seera.web", "K1", 1_700_000_000).unwrap();
        let jws = Jws::decode(&secret).unwrap();
        assert_eq!(
            rb_json(&jws.header).to_string(),
            r#"{"typ":"JWT","alg":"ES256","kid":"K1"}"#
        );
        assert_eq!(
            rb_json(&jws.claims).to_string(),
            r#"{"iss":"TEAM","aud":"https://appleid.apple.com","sub":"com.seera.web","iat":1700000000,"exp":1700000060}"#
        );
        let jwk = format!(
            r#"{{"kty":"EC","crv":"P-256","x":"{}","y":"{}"}}"#,
            B64.encode(&point[1..33]),
            B64.encode(&point[33..])
        );
        assert!(jws.verify(&parse(jwk.as_bytes()).unwrap()).is_ok());
    }
}
