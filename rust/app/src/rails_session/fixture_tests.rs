//! Both directions against this app's Rails, frozen in committed files (CI runs no Rails):
//!
//! - Rails to Rust: `rust/fixtures/rails.json`, written with this app's Rails in
//!   production mode and a dummy `SECRET_KEY_BASE`, read here. Cookies are read at the time they
//!   were made, so the committed file never expires.
//! - Rust to Rails: `rust/fixtures/rust.json`, what Rust wrote and Rails accepted.
//!   `reads_what_rails_accepted` reads it back; `writes_what_rails_accepted` checks that what Rust
//!   writes now has its shape and the same token verdicts. With `RAILS_SESSION_FIXTURES_OUT` set,
//!   `writes_fixtures_for_rails` writes a new one in that shape.
//!
//! Rails is gone, so neither file can be written again: they are what Rails last wrote and accepted.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use axum::http::{HeaderMap, HeaderValue, header};
use serde_json::{Map, Value, json};

use super::message::{self, parse_iso8601};
use super::*;

fn fixtures() -> PathBuf {
    Path::new(crate::original::ROOT).join("rust/fixtures")
}

fn rails() -> Value {
    let path = fixtures().join("rails.json");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).expect("rails.json is JSON")
}

fn generated_at(rails: &Value) -> SystemTime {
    parse_iso8601(rails["generated_at"].as_str().expect("generated_at")).expect("a time")
}

fn keys(rails: &Value) -> Keys {
    Keys::derive(rails["secret_key_base"].as_str().expect("secret_key_base"))
}

fn cookie_header(pair: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::COOKIE,
        HeaderValue::from_str(pair).expect("a header"),
    );
    headers
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The envelope's `exp` of a session cookie Rails wrote.
fn envelope_expiry(keys: &Keys, raw: &str) -> SystemTime {
    let plain = message::gcm_decrypt(&keys.gcm, raw).expect("decrypts");
    let envelope: Value = serde_json::from_slice(&plain).expect("an envelope");
    parse_iso8601(envelope["_rails"]["exp"].as_str().expect("exp")).expect("a time")
}

#[test]
fn rails_settings_are_the_ones_ported() {
    let rails = rails();
    let config = &rails["config"];
    let keys = keys(&rails);
    let expected = json!({
        "key_generator_digest": match KeyDigest::APP {
            KeyDigest::Sha1 => "OpenSSL::Digest::SHA1",
            KeyDigest::Sha256 => "OpenSSL::Digest::SHA256",
        },
        "key_generator_hash_digest_class (configured)": "OpenSSL::Digest::SHA256",
        "key_generator_iterations": ITERATIONS,
        "derived_keys": {
            "authenticated encrypted cookie (32)": hex(&keys.gcm),
            "encrypted cookie (32)": hex(&keys.cbc),
            "signed encrypted cookie (64)": hex(&keys.cbc_sign),
            "signed cookie (64)": hex(&keys.signed),
        },
        "use_authenticated_cookie_encryption": true,
        "encrypted_cookie_cipher": null,
        "signed_cookie_digest": null,
        "cookies_digest": null,
        "cookies_serializer": "json",
        "use_cookies_with_metadata": true,
        "use_message_serializer_for_metadata": true,
        "cookies_rotations": {"encrypted": 0, "signed": 0},
        "session_store": "ActionDispatch::Session::CookieStore",
        "session_options": {
            "key": SESSION_COOKIE,
            "same_site": "lax",
            "secure": true,
            "expire_after": EXPIRE_AFTER.as_secs(),
        },
        "remember_for": REMEMBER_FOR.as_secs(),
        "allow_forgery_protection": true,
        "per_form_csrf_tokens": true,
        "forgery_protection_origin_check": true,
        "csrf_token_storage_strategy": "ActionController::RequestForgeryProtection::SessionStore",
    });
    assert_eq!(config, &expected);
}

#[test]
fn reads_what_rails_reads() {
    let rails = rails();
    let keys = keys(&rails);
    let now = generated_at(&rails) + Duration::from_secs(1);
    let cookies = rails["cookies"].as_object().expect("cookies");
    assert!(cookies.len() >= 10);
    for (case, cookie) in cookies {
        let raw = cookie["value"].as_str().expect("value");
        let read = if case == "remember_user_token" {
            keys.read_signed(REMEMBER_COOKIE, raw, now)
        } else {
            keys.read_encrypted(SESSION_COOKIE, raw, now)
        };
        let expected = &cookie["rails_reads"];
        assert_eq!(
            read.as_ref().map(|r| &r.value),
            (!expected.is_null()).then_some(expected),
            "{case}"
        );
        assert_eq!(
            read.is_some_and(|r| r.rotated),
            case == "legacy_cbc",
            "{case}: rotated"
        );
    }
    let read = |case: &str| cookies[case]["rails_reads"].clone();
    assert!(read("expired").is_null() && read("wrong_purpose").is_null());
    assert!(read("tampered").is_null() && !read("valid").is_null());
    let flash = &read("flash")["flash"]["flashes"]["alert"];
    assert!(
        flash.as_str().is_some_and(|s| !s.is_ascii()),
        "an Arabic flash"
    );
}

#[test]
fn writes_set_cookie_as_rails() {
    let rails = rails();
    let keys = keys(&rails);
    let made = generated_at(&rails);
    for case in ["anonymous", "flash", "signed_in"] {
        let cookie = &rails["cookies"][case];
        let line = cookie["set_cookie"].as_str().expect("set_cookie");
        let pair = line.split(';').next().expect("a pair");
        let raw = request_cookie(&cookie_header(pair), SESSION_COOKIE).expect("the cookie");
        assert_eq!(
            raw,
            cookie["value"].as_str().expect("value"),
            "{case}: unescaped"
        );
        let expires = envelope_expiry(&keys, &raw);
        let lifetime = expires.duration_since(made).expect("after");
        assert!(
            lifetime <= EXPIRE_AFTER && lifetime > EXPIRE_AFTER - Duration::from_secs(60),
            "{case}: expire_after"
        );
        assert_eq!(
            set_cookie(SESSION_COOKIE, &raw, expires, true),
            line,
            "{case}"
        );
        let session = keys
            .read_session(&cookie_header(pair), made)
            .expect("a session");
        assert_eq!(Value::Object(session.data), cookie["rails_reads"], "{case}");
    }

    // The cookie jar's output, before ActionDispatch::SSL appends `secure` in production.
    let cookie = &rails["cookies"]["remember_user_token"];
    let line = cookie["set_cookie"].as_str().expect("set_cookie");
    let raw = cookie["value"].as_str().expect("value");
    let plain = message::verify(&keys.signed, raw).expect("signed");
    let envelope: Value = serde_json::from_slice(&plain).expect("an envelope");
    let expires = parse_iso8601(envelope["_rails"]["exp"].as_str().expect("exp")).expect("time");
    let ours = set_cookie(REMEMBER_COOKIE, raw, expires, false);
    assert_eq!(ours.strip_suffix("; secure"), Some(line));
    let token = RememberToken::from_value(&cookie["rails_reads"]).expect("Devise's shape");
    assert_eq!(token.id, rails["user"]["id"].as_i64().expect("id"));
}

#[tokio::test]
async fn finds_the_signed_in_user() {
    let rails = rails();
    let keys = keys(&rails);
    let now = generated_at(&rails);
    let id = rails["user"]["id"].as_i64().expect("id");
    let password = rails["user"]["encrypted_password"]
        .as_str()
        .expect("password")
        .to_string();
    let pair = rails["cookies"]["signed_in"]["set_cookie"]
        .as_str()
        .expect("set_cookie")
        .split(';')
        .next()
        .expect("pair")
        .to_string();
    let session = keys
        .read_session(&cookie_header(&pair), now)
        .expect("a session");
    assert_eq!(
        WardenUser::from_session(&session.data),
        Some(WardenUser {
            id,
            salt: authenticatable_salt(&password).into()
        })
    );
    let users = |found: i64| (found == id).then(|| password.clone());
    assert_eq!(current_user_id(&session.data, &users).await, Ok(Some(id)));
    let anonymous = rails["cookies"]["anonymous"]["rails_reads"]
        .as_object()
        .expect("a session")
        .clone();
    assert_eq!(current_user_id(&anonymous, &users).await, Ok(None));
}

#[test]
fn judges_csrf_tokens_as_rails() {
    let rails = rails();
    let csrf = &rails["csrf"];
    let real = RealToken::decode(csrf["session_token"].as_str().expect("token")).expect("decodes");
    let cases = csrf["cases"].as_array().expect("cases");
    assert!(cases.len() >= 50);
    for case in cases {
        let (token, path, method) = (
            case["token"].as_str().expect("token"),
            case["path"].as_str().expect("path"),
            case["method"].as_str().expect("method"),
        );
        assert_eq!(
            real.valid_authenticity_token(token, path, method),
            case["valid"].as_bool().expect("valid"),
            "{} on {method} {path}",
            case["kind"]
        );
    }

    // No _csrf_token in the session: Rails makes a new one, which the token cannot match.
    let case = &csrf["no_session"];
    let mut empty = Map::new();
    let fresh = RealToken::from_session(&mut empty).expect("a new token");
    assert!(empty.contains_key(CSRF_SESSION_KEY));
    assert_eq!(
        fresh.valid_authenticity_token(
            case["token"].as_str().expect("token"),
            "/locale/en",
            "PATCH"
        ),
        case["valid"].as_bool().expect("valid")
    );

    let base_url = csrf["base_url"].as_str().expect("base_url");
    for case in csrf["origins"].as_array().expect("origins") {
        let ours = match valid_request_origin(case["origin"].as_str(), base_url) {
            Ok(valid) => json!(valid),
            Err(NullOrigin) => json!("raises"),
        };
        assert_eq!(ours, case["valid"], "Origin {}", case["origin"]);
    }
}

/// Rust to Rails: what Rails checked when rust/fixtures/rust.json was made. Writes only with
/// `RAILS_SESSION_FIXTURES_OUT` set.
#[test]
fn writes_fixtures_for_rails() {
    let Ok(out) = std::env::var("RAILS_SESSION_FIXTURES_OUT") else {
        eprintln!("RAILS_SESSION_FIXTURES_OUT not set: nothing written");
        return;
    };
    let fixtures = for_rails(SystemTime::now());
    let text = serde_json::to_string_pretty(&fixtures).expect("JSON") + "\n";
    std::fs::write(&out, text).unwrap_or_else(|e| panic!("{out}: {e}"));
}

/// rust/fixtures/rust.json as Rails last checked it (verify.rb).
fn accepted_by_rails() -> Value {
    let path = fixtures().join("rust.json");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).expect("rust.json is JSON")
}

/// `value` with what changes from one run to the next (session ids, tokens, encrypted cookie
/// values, times) replaced by their kind, so two runs compare equal exactly when they write the
/// same cookies, attributes, flags and verdicts.
fn shape(value: &Value) -> Value {
    static VARIES: std::sync::OnceLock<[(regex::Regex, &str); 3]> = std::sync::OnceLock::new();
    let varies = VARIES.get_or_init(|| {
        [
            (
                regex::Regex::new(
                    r"[A-Z][a-z]{2}, \d{2} [A-Z][a-z]{2} \d{4} \d{2}:\d{2}:\d{2} GMT",
                )
                .expect("a regex"),
                "<date>",
            ),
            (
                regex::Regex::new(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d+)?Z")
                    .expect("a regex"),
                "<time>",
            ),
            (
                regex::Regex::new(r"[A-Za-z0-9+/=%_-]{16,}").expect("a regex"),
                "<data>",
            ),
        ]
    });
    match value {
        Value::String(text) => {
            let mut text = text.clone();
            for (regex, kind) in varies {
                text = regex.replace_all(&text, *kind).into_owned();
            }
            Value::String(text)
        }
        Value::Array(items) => Value::Array(items.iter().map(shape).collect()),
        Value::Object(map) => {
            Value::Object(map.iter().map(|(k, v)| (k.clone(), shape(v))).collect())
        }
        other => other.clone(),
    }
}

/// `fixtures` (rust.json's shape) with every session cookie replaced by the session it holds, so
/// the comparison sees what each one carries (the signed-in user, the flash, the CSRF token).
fn opened(fixtures: &Value) -> Value {
    let keys = keys(fixtures);
    let at = parse_iso8601(fixtures["written_at"].as_str().expect("written_at")).expect("a time");
    fn open(value: &Value, keys: &Keys, at: SystemTime) -> Value {
        match value {
            Value::String(line) if line.starts_with(&format!("{SESSION_COOKIE}=")) => {
                let pair = line.split(';').next().expect("a pair");
                let session = keys
                    .read_session(&cookie_header(pair), at)
                    .unwrap_or_else(|| panic!("reads {pair}"));
                let attributes = line.split_once(';').map_or("", |(_, rest)| rest);
                json!({"session": Value::Object(session.data), "attributes": attributes})
            }
            Value::Array(items) => Value::Array(items.iter().map(|v| open(v, keys, at)).collect()),
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(k, v)| (k.clone(), open(v, keys, at)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }
    open(fixtures, &keys, at)
}

/// What Rust writes now has the shape of what Rails accepted (rust.json): the same cookies with
/// the same attributes, the same session keys and the same verdict for every CSRF token, so Rails'
/// own check of it (verify.rb) still holds without Rails.
#[test]
fn writes_what_rails_accepted() {
    let accepted = accepted_by_rails();
    let fresh = for_rails(SystemTime::now());
    assert_eq!(
        shape(&opened(&fresh)),
        shape(&opened(&accepted)),
        "what Rust writes changed shape from what Rails accepted (rust/fixtures/rust.json)"
    );
}

/// The cookies Rails accepted from Rust (rust.json) still read as the sessions they hold, the
/// remember-me cookie as its user, and every CSRF token gets the verdict Rails agreed with.
#[test]
fn reads_what_rails_accepted() {
    let accepted = accepted_by_rails();
    let keys = keys(&accepted);
    let written =
        parse_iso8601(accepted["written_at"].as_str().expect("written_at")).expect("a time");
    let sessions = accepted["sessions"].as_array().expect("sessions");
    assert_eq!(sessions.len(), 4);
    for case in sessions {
        let pair = case["set_cookie"]
            .as_str()
            .expect("set_cookie")
            .split(';')
            .next()
            .expect("a pair");
        let session = keys
            .read_session(&cookie_header(pair), written)
            .unwrap_or_else(|| panic!("{}: reads", case["name"]));
        assert_eq!(
            Value::Object(session.data),
            case["session"],
            "{}",
            case["name"]
        );
    }

    let remember = &accepted["remember_user_token"];
    let pair = remember["set_cookie"]
        .as_str()
        .expect("set_cookie")
        .split(';')
        .next()
        .expect("a pair");
    let raw = request_cookie(&cookie_header(pair), REMEMBER_COOKIE).expect("the cookie");
    let read = keys
        .read_signed(REMEMBER_COOKIE, &raw, written)
        .expect("reads");
    let token = RememberToken::from_value(&read.value).expect("Devise's shape");
    assert_eq!(Value::from(token.id), remember["user_id"]);

    let csrf = &accepted["csrf"];
    let real = RealToken::decode(csrf["session_token"].as_str().expect("token")).expect("decodes");
    let cases = csrf["cases"].as_array().expect("cases");
    assert!(cases.len() >= 20);
    for case in cases {
        let (token, path, method) = (
            case["token"].as_str().expect("token"),
            case["path"].as_str().expect("path"),
            case["method"].as_str().expect("method"),
        );
        assert_eq!(
            real.valid_authenticity_token(token, path, method),
            case["rust_valid"].as_bool().expect("rust_valid"),
            "{} on {method} {path}",
            case["kind"]
        );
    }

    for (name, request) in accepted["requests"].as_object().expect("requests") {
        let line = request
            .get("set_cookie")
            .and_then(Value::as_str)
            .or_else(|| request.as_str().filter(|s| s.starts_with(SESSION_COOKIE)));
        let Some(line) = line else { continue };
        let pair = line.split(';').next().expect("a pair");
        assert!(
            keys.read_session(&cookie_header(pair), written).is_some(),
            "{name}: reads"
        );
    }
}

/// Everything `verify.rb` checks with Rails, written at `now`.
fn for_rails(now: SystemTime) -> Value {
    let rails = rails();
    let keys = keys(&rails);
    let id = rails["user"]["id"].as_i64().expect("id");
    let password = rails["user"]["encrypted_password"]
        .as_str()
        .expect("password");

    let mut signed_in = Map::new();
    signed_in.insert("session_id".into(), json!(new_session_id()));
    signed_in.insert(WARDEN_USER_KEY.into(), WardenUser::to_value(id, password));
    let real = RealToken::from_session(&mut signed_in).expect("a new token");
    let session_token = signed_in[CSRF_SESSION_KEY].clone();

    let mut anonymous = Map::new();
    anonymous.insert("session_id".into(), json!(new_session_id()));
    let anonymous_real = RealToken::from_session(&mut anonymous).expect("a new token");

    let sessions: Vec<(&str, Map<String, Value>)> = vec![
        ("anonymous", anonymous.clone()),
        ("signed_in", signed_in.clone()),
        (
            "flash",
            json!({
                "session_id": new_session_id(),
                "user_return_to": "/profile?a=1&b=<2>",
                "flash": {"discard": [], "flashes": {"notice": "تم الحفظ <b>&</b>\u{2028} 🎉"}},
            })
            .as_object()
            .expect("an object")
            .clone(),
        ),
        (
            "types",
            json!({
                "session_id": new_session_id(),
                "int": 1, "negative": -3, "big": 9_007_199_254_740_993_i64, "float": 1.5,
                "true": true, "false": false, "nil": null,
                "nested": {"a": [1, {"b": "c"}], "empty": {}},
                "escapes": "quote\" backslash\\ newline\n tab\t control\u{1} slash/",
            })
            .as_object()
            .expect("an object")
            .clone(),
        ),
    ];
    let sessions: Vec<Value> = sessions
        .into_iter()
        .map(|(name, session)| {
            json!({
                "name": name,
                "set_cookie": keys.session_set_cookie(&session, now),
                "session": session,
            })
        })
        .collect();

    let remember = keys.remember_set_cookie(id, authenticatable_salt(password), now);

    let combos = [
        ("/locale/en", "PATCH"),
        ("/locale/en/", "PATCH"),
        ("/locale/ar", "PATCH"),
        ("/locale/en", "POST"),
    ];
    let tokens = [
        ("global", real.form_authenticity_token()),
        (
            "per-form",
            real.form_authenticity_token_for("/locale/en", "patch", "/profile"),
        ),
        (
            "per-form, relative action",
            real.form_authenticity_token_for("en", "PATCH", "/locale"),
        ),
        (
            "real token",
            session_token.as_str().expect("a string").into(),
        ),
        (
            "another session's global",
            anonymous_real.form_authenticity_token(),
        ),
    ];
    let real = &real;
    let cases: Vec<Value> = tokens
        .iter()
        .flat_map(|(kind, token)| {
            combos.iter().map(move |(path, method)| {
                json!({
                    "kind": kind, "token": token, "path": path, "method": method,
                    "rust_valid": real.valid_authenticity_token(token, path, method),
                })
            })
        })
        .collect();

    // A whole page the pages unit renders for a new visitor: Rails must take its session
    // cookie and both tokens it carries (the meta tag's and the language switch form's).
    let secret = rails["secret_key_base"].as_str().expect("secret_key_base");
    let (page_cookies, page) = crate::units::pages::render_for_fixtures(secret, "/privacy");
    let page_session = page_cookies
        .iter()
        .find(|line| line.starts_with(SESSION_COOKIE))
        .expect("the page writes the session")
        .clone();

    // The login page for a visitor Rails left a flash and a return path for: Rails must read
    // the session without the flash and take the forms' tokens. Then logout: Rails must find the
    // session signed out, with its CSRF token still good.
    let flashed = {
        let mut session = anonymous.clone();
        session.insert("user_return_to".into(), json!("/resumes"));
        session.insert(
            "flash".into(),
            json!({"discard": [], "flashes": {"alert": "Rust fixture alert"}}),
        );
        let raw = keys.write_encrypted(SESSION_COOKIE, &Value::Object(session), None);
        format!("{SESSION_COOKIE}={}", super::escape(&raw))
    };
    let (login_cookies, login_page) = crate::units::login::render_for_fixtures(
        secret,
        "/login?otp_sent=true&email=rust-fixture%40example.test",
        &flashed,
    );
    let login_session = login_cookies
        .iter()
        .find(|line| line.starts_with(SESSION_COOKIE))
        .expect("the login page writes the session")
        .clone();
    let email_form = &login_page[login_page
        .find("id=\"email-form\"")
        .expect("the email form")..];
    let otp_form = &login_page[login_page
        .find("action=\"/auth/verify_otp\"")
        .expect("the code form")..];
    let signed_in_cookie = {
        let raw = keys.write_encrypted(SESSION_COOKIE, &Value::Object(signed_in.clone()), None);
        format!("{SESSION_COOKIE}={}", super::escape(&raw))
    };
    let (logout_location, logout_cookies) =
        crate::units::logout::sign_out_for_fixtures(secret, &signed_in_cookie, "ar");
    let logout_session = logout_cookies
        .iter()
        .find(|line| line.starts_with(SESSION_COOKIE))
        .expect("logout writes the session")
        .clone();

    // A redirect a write unit answers, with a flash in the session it writes (units::writes):
    // Rails must show the alert on the next page.
    let flash_text = "تعذّر الحفظ <b>&</b> \"x\"";
    let flash_cookies =
        crate::units::writes::redirect_for_fixtures(secret, &signed_in_cookie, "alert", flash_text);
    let flash_session = flash_cookies
        .iter()
        .find(|line| line.starts_with(SESSION_COOKIE))
        .expect("the redirect writes the session")
        .clone();

    let fixtures = json!({
        "written_at": message::iso8601_ms(now),
        "secret_key_base": rails["secret_key_base"],
        "user": rails["user"],
        "sessions": sessions,
        "remember_user_token": {"set_cookie": remember, "user_id": id},
        "csrf": {"session_token": session_token, "cases": cases},
        "requests": {
            "signed_in": signed_in_cookie,
            "signed_in_token": real.form_authenticity_token(),
            "anonymous": keys.session_set_cookie(&anonymous, now),
            "anonymous_token": anonymous_real.form_authenticity_token_for("/locale/en", "patch", "/"),
            "flash": {"set_cookie": flash_session, "alert": flash_text},
            "page": {
                "path": "/privacy",
                "set_cookie": page_session,
                "meta_token": crate::units::pages::attribute_after(&page, "name=\"csrf-token\" content=\""),
                "form_token": crate::units::pages::attribute_after(&page, "name=\"authenticity_token\" value=\""),
            },
            "login": {
                "set_cookie": login_session,
                "email_form_token": crate::units::pages::attribute_after(email_form, "name=\"authenticity_token\" id=\"authenticity_token\" value=\""),
                "otp_form_token": crate::units::pages::attribute_after(otp_form, "name=\"authenticity_token\" id=\"authenticity_token\" value=\""),
                "shows_flash": login_page.contains("Rust fixture alert"),
            },
            "logout": {
                "location": logout_location,
                "set_cookie": logout_session,
                "token": real.form_authenticity_token_for("/locale/en", "patch", "/"),
            },
        },
    });
    fixtures
}
