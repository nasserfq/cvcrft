//! CSRF as `ActionController::RequestForgeryProtection` does it in this app
//! (actionpack-8.1.4/lib/action_controller/metal/request_forgery_protection.rb), with what the
//! 8.0 defaults set: `allow_forgery_protection`, `per_form_csrf_tokens` and
//! `forgery_protection_origin_check` all on, tokens kept in the session (`SessionStore`).
//!
//! The session holds the real token under `_csrf_token`: 32 random bytes, URL-safe Base64. Pages
//! get it masked (`form_authenticity_token`): a fresh 32-byte one-time pad, then the pad XOR the
//! HMAC-SHA256 of the real token with `!real_csrf_token` (global) or `<path>#<method>` (per form),
//! URL-safe Base64 without padding, so every page carries a different token.

use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Map, Value};
use sha2::Sha256;
use subtle::ConstantTimeEq;

use super::message::{urlsafe_decode, urlsafe_encode};

/// `SessionStore`: the session key of the real token.
pub const SESSION_KEY: &str = "_csrf_token";
/// `AUTHENTICITY_TOKEN_LENGTH`.
const TOKEN_LENGTH: usize = 32;
/// `GLOBAL_CSRF_TOKEN_IDENTIFIER`.
const GLOBAL: &str = "!real_csrf_token";
/// `per_form_csrf_tokens` (5.0 defaults, kept by `load_defaults 8.0`).
const PER_FORM_CSRF_TOKENS: bool = true;

/// `generate_csrf_token`: `SecureRandom.urlsafe_base64(32)`, 43 characters.
pub fn generate_csrf_token() -> String {
    let mut bytes = [0u8; TOKEN_LENGTH];
    getrandom::fill(&mut bytes).expect("the system's random numbers");
    urlsafe_encode(&bytes)
}

/// The session's real token, decoded (`real_csrf_token`).
#[derive(Clone)]
pub struct RealToken(Vec<u8>);

impl RealToken {
    /// From the session, generating and storing one when it has none, as `real_csrf_token` and
    /// `commit_csrf_token` do (the session then changes and must be written). `None` when the
    /// stored token is not URL-safe Base64: Rails raises there.
    pub fn from_session(session: &mut Map<String, Value>) -> Option<Self> {
        if let Some(stored) = session.get(SESSION_KEY) {
            return Self::decode(stored.as_str()?);
        }
        let token = generate_csrf_token();
        session.insert(SESSION_KEY.into(), Value::String(token.clone()));
        Self::decode(&token)
    }

    /// From the session's `_csrf_token` string.
    pub fn decode(stored: &str) -> Option<Self> {
        urlsafe_decode(stored).map(Self)
    }

    /// `global_csrf_token`.
    fn global(&self) -> Vec<u8> {
        self.hmac(GLOBAL)
    }

    /// `per_form_csrf_token`: for the normalized action path and the method, lower case.
    fn per_form(&self, action_path: &str, method: &str) -> Vec<u8> {
        self.hmac(&format!("{action_path}#{}", method.to_lowercase()))
    }

    fn hmac(&self, identifier: &str) -> Vec<u8> {
        let mut mac =
            <Hmac<Sha256> as KeyInit>::new_from_slice(&self.0).expect("HMAC takes any key");
        mac.update(identifier.as_bytes());
        mac.finalize().into_bytes().to_vec()
    }

    /// `form_authenticity_token`: the masked global token, for `csrf_meta_tags` and forms
    /// without an action.
    pub fn form_authenticity_token(&self) -> String {
        mask(&self.global())
    }

    /// `form_authenticity_token(form_options: { action:, method: })`: a token valid only for that
    /// form's action and method. `request_path` resolves a relative action.
    pub fn form_authenticity_token_for(
        &self,
        action: &str,
        method: &str,
        request_path: &str,
    ) -> String {
        if !PER_FORM_CSRF_TOKENS {
            return self.form_authenticity_token();
        }
        mask(&self.per_form(&normalize_action_path(action, request_path), method))
    }

    /// `valid_authenticity_token?` for a request to `request_path` (`request.path`) with
    /// `request_method` (`request.request_method`).
    pub fn valid_authenticity_token(
        &self,
        token: &str,
        request_path: &str,
        request_method: &str,
    ) -> bool {
        if token.is_empty() {
            return false;
        }
        let Some(masked) = urlsafe_decode(token) else {
            return false;
        };
        if masked.len() == TOKEN_LENGTH {
            return fixed_length_eq(&masked, &self.0);
        }
        if masked.len() != TOKEN_LENGTH * 2 {
            return false;
        }
        let (pad, encrypted) = masked.split_at(TOKEN_LENGTH);
        let token: Vec<u8> = pad.iter().zip(encrypted).map(|(a, b)| a ^ b).collect();
        fixed_length_eq(&token, &self.global())
            || fixed_length_eq(&token, &self.0)
            || (PER_FORM_CSRF_TOKENS
                && fixed_length_eq(
                    &token,
                    &self.per_form(chomp_slash(request_path), request_method),
                ))
    }
}

/// `mask_token`.
fn mask(raw: &[u8]) -> String {
    let mut pad = [0u8; TOKEN_LENGTH];
    getrandom::fill(&mut pad).expect("the system's random numbers");
    let mut masked = pad.to_vec();
    masked.extend(pad.iter().zip(raw).map(|(a, b)| a ^ b));
    urlsafe_encode(&masked)
}

/// `ActiveSupport::SecurityUtils.fixed_length_secure_compare`. Rails raises when the lengths
/// differ (only for a session token that is not 32 bytes); that refuses the request too.
fn fixed_length_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

/// Ruby's `chomp("/")`: one trailing slash off.
fn chomp_slash(path: &str) -> &str {
    path.strip_suffix('/').unwrap_or(path)
}

/// `normalize_action_path`: the path of an absolute action (a URL or `/path`), or a relative one
/// appended to the request's path, `/./` collapsed; the trailing slash chomped.
fn normalize_action_path(action: &str, request_path: &str) -> String {
    let (has_scheme, path) = uri_path(action);
    if !has_scheme && !action.starts_with('/') {
        let joined = format!("{}/{}", uri_path(request_path).1, path).replace("/./", "/");
        chomp_slash(&joined).to_string()
    } else {
        chomp_slash(path).to_string()
    }
}

/// `URI.parse(text).path`, and whether it has a scheme (is not `relative?`).
fn uri_path(text: &str) -> (bool, &str) {
    let scheme = text.find(':').filter(|&i| {
        let s = &text[..i];
        s.starts_with(|c: char| c.is_ascii_alphabetic())
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
    });
    let mut rest = scheme.map_or(text, |i| &text[i + 1..]);
    if let Some(authority) = rest.strip_prefix("//") {
        rest = authority
            .find(['/', '?', '#'])
            .map_or("", |i| &authority[i..]);
    }
    let end = rest.find(['?', '#']).unwrap_or(rest.len());
    (scheme.is_some(), &rest[..end])
}

/// `ActionController::InvalidAuthenticityToken` for `Origin: null`: Rails answers it as an invalid
/// token (422 in production), whatever the token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NullOrigin;

/// `valid_request_origin?`: no `Origin`, or one equal to `request.base_url`
/// (`https://host[:port]`).
pub fn valid_request_origin(origin: Option<&str>, base_url: &str) -> Result<bool, NullOrigin> {
    match origin {
        Some("null") => Err(NullOrigin),
        None => Ok(true),
        Some(origin) => Ok(origin == base_url),
    }
}

/// `verified_request?`: GET and HEAD always; otherwise a valid origin and one valid token among
/// `params[:authenticity_token]` and `X-CSRF-Token`. `real` is the session's token, `None` when
/// the session has none (Rails then makes a new one, which no token can match).
pub fn verified_request(
    method: &str,
    path: &str,
    origin: Option<&str>,
    base_url: &str,
    tokens: &[Option<&str>],
    real: Option<&RealToken>,
) -> Result<bool, NullOrigin> {
    if method == "GET" || method == "HEAD" {
        return Ok(true);
    }
    if !valid_request_origin(origin, base_url)? {
        return Ok(false);
    }
    Ok(real.is_some_and(|real| {
        tokens
            .iter()
            .flatten()
            .any(|token| real.valid_authenticity_token(token, path, method))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_paths_as_rails_normalizes_them() {
        assert_eq!(normalize_action_path("/locale/en/", "/x"), "/locale/en");
        assert_eq!(
            normalize_action_path("https://h.test/a/b?c=1", "/x"),
            "/a/b"
        );
        assert_eq!(normalize_action_path("//h.test/a", "/x"), "/a");
        assert_eq!(normalize_action_path("en/", "/locale"), "/locale/en");
        assert_eq!(normalize_action_path("./en", "/locale"), "/locale/en");
        assert_eq!(normalize_action_path("en?x=1", "/locale/"), "/locale//en");
    }

    #[test]
    fn tokens_round_trip() {
        let mut session = Map::new();
        let real = RealToken::from_session(&mut session).expect("a new token");
        let stored = session[SESSION_KEY].as_str().expect("a string").to_string();
        assert_eq!(stored.len(), 43);
        let again = RealToken::from_session(&mut session).expect("the same token");
        assert_eq!(again.0, real.0);

        let global = real.form_authenticity_token();
        assert_ne!(
            global,
            real.form_authenticity_token(),
            "masked afresh each time"
        );
        assert!(real.valid_authenticity_token(&global, "/anything", "POST"));
        let form = real.form_authenticity_token_for("/locale/en", "patch", "/");
        assert!(real.valid_authenticity_token(&form, "/locale/en/", "PATCH"));
        assert!(!real.valid_authenticity_token(&form, "/locale/ar", "PATCH"));
        assert!(!real.valid_authenticity_token(&form, "/locale/en", "POST"));
        assert!(real.valid_authenticity_token(&stored, "/", "POST"));

        let other = RealToken::decode(&generate_csrf_token()).expect("a token");
        assert!(!other.valid_authenticity_token(&global, "/", "POST"));
    }

    #[test]
    fn requests() {
        let real = RealToken::decode(&generate_csrf_token()).expect("a token");
        let token = real.form_authenticity_token();
        let base = "https://example.test";
        let check = |method, origin, tokens: &[Option<&str>], real| {
            verified_request(method, "/locale/en", origin, base, tokens, real)
        };
        assert_eq!(check("GET", None, &[], None), Ok(true));
        assert_eq!(
            check("POST", None, &[None, Some(&token)], Some(&real)),
            Ok(true)
        );
        assert_eq!(
            check("POST", Some(base), &[Some(&token)], Some(&real)),
            Ok(true)
        );
        assert_eq!(
            check(
                "POST",
                Some("https://evil.test"),
                &[Some(&token)],
                Some(&real)
            ),
            Ok(false)
        );
        assert_eq!(
            check("POST", Some("null"), &[Some(&token)], Some(&real)),
            Err(NullOrigin)
        );
        assert_eq!(check("POST", None, &[Some(&token)], None), Ok(false));
        assert_eq!(check("PATCH", None, &[Some("x")], Some(&real)), Ok(false));
    }
}
