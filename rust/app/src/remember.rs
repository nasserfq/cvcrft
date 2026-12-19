//! Devise's Rememberable strategy for a visitor who comes back with only Devise's remember-me
//! cookie (`remember_user_token`), when no Rails is behind the front door (`SEERA_ORIGINAL=none`).
//!
//! Every controller asks Warden for `current_user` (`switch_locale`, `authenticate_user!`). Warden
//! takes the session's user first; with none (or one it cannot find), it runs the Rememberable
//! strategy:
//!
//! - `cookies.signed[:remember_user_token]` that does not verify (another secret, tampered,
//!   expired envelope): the strategy is not valid, the cookie is ignored and stays.
//! - A verified cookie whose `[[id], token, generated_at]` does not name a user `remember_me?`
//!   accepts (`generated_at` within `remember_for`, after `remember_created_at`, the token equal
//!   to the user's `rememberable_value` compared in constant time): `cookies.delete`, signed out.
//! - Otherwise `success!`: Warden stores `[[id], salt]` in the session and renews it (a new
//!   `session_id`), and `clean_up_csrf_token_on_authentication` drops the CSRF token. Devise does
//!   not extend the cookie (`extend_remember_period` is off) and the User model has no Trackable.
//!
//! This layer does that before any unit reads the request: the request goes on with the signed-in
//! session in its `_cvcraft_session` cookie (written with the same keys) and without the
//! remember-me cookie, so every unit serves it as it serves a signed-in visitor, and writes the new
//! session back as Rails would. A cookie Devise would delete gets the same `Set-Cookie` on the
//! answer. With Rails behind the front door this layer is not installed: Rails runs the strategy.
//!
//! Nothing here accepts a cookie Rails would refuse: the signature, the envelope's expiry and
//! purpose (`rails_session::Keys::read_signed`) and `remember_me?` all have to pass.

use std::sync::Arc;
use std::time::SystemTime;

use axum::extract::{Request, State};
use axum::http::{HeaderValue, header};
use axum::middleware::Next;
use axum::response::Response;
use serde_json::{Map, Value as Json};

use crate::rails_session::{
    self, CSRF_SESSION_KEY, EXPIRE_AFTER, Keys, PgUsers, REMEMBER_COOKIE, RememberToken,
    SESSION_COOKIE, WARDEN_USER_KEY, WardenUser, authenticatable_salt,
};

/// `cookies.delete(remember_key)`: ActionDispatch::SSL adds `secure`.
pub const DELETE_COOKIE: &str = "remember_user_token=; path=/; max-age=0; expires=Thu, 01 Jan 1970 00:00:00 GMT; secure; samesite=lax";

/// What the layer reads with: the cookie keys and the read-only users pool.
pub struct Remember {
    keys: Keys,
    db: PgUsers,
}

/// A request extension: the request carried a remember-me cookie, which this layer took out
/// (Devise's `sign_out` deletes it then: `units::logout`).
#[derive(Clone, Copy, Debug)]
pub struct Sent;

/// What the strategy makes of the cookie.
#[derive(Debug, PartialEq)]
enum Outcome {
    /// The session's own user stands, or the cookie does not verify: ignored, left as it is.
    Ignored,
    /// Verified, but names no user it may sign in: deleted.
    Refused,
    /// Signs this user in: `[[id], salt]`.
    SignsIn { id: i64, encrypted_password: String },
}

impl Remember {
    pub fn new(keys: Keys, db: PgUsers) -> Self {
        Self { keys, db }
    }

    /// Warden's `authenticate` for a request with a remember-me cookie: the session's user when
    /// Warden finds it, else the strategy. `Err` is the database not answering.
    async fn outcome(
        &self,
        session: &Map<String, Json>,
        raw: &str,
        now: SystemTime,
    ) -> Result<Outcome, sqlx::Error> {
        if let Some(user) = WardenUser::from_session(session)
            && self.db.session_user(&user).await?.is_some()
        {
            return Ok(Outcome::Ignored);
        }
        let Some(read) = self.keys.read_signed(REMEMBER_COOKIE, raw, now) else {
            return Ok(Outcome::Ignored);
        };
        let Some(token) = RememberToken::from_value(&read.value) else {
            return Ok(Outcome::Refused);
        };
        let row: Option<(String, Option<f64>)> = sqlx::query_as(
            "SELECT encrypted_password, EXTRACT(EPOCH FROM remember_created_at)::float8 \
             FROM users WHERE id = $1",
        )
        .bind(token.id)
        .fetch_optional(self.db.pool())
        .await?;
        Ok(match row {
            Some((password, created))
                if crate::units::html::public::remember_me(
                    &token,
                    authenticatable_salt(&password),
                    created,
                    now,
                ) =>
            {
                Outcome::SignsIn {
                    id: token.id,
                    encrypted_password: password,
                }
            }
            _ => Outcome::Refused,
        })
    }
}

/// The layer: see the module's comment.
pub async fn layer(
    State(remember): State<Arc<Remember>>,
    mut req: Request,
    next: Next,
) -> Response {
    let headers = req.headers();
    let Some(raw) = rails_session::request_cookie(headers, REMEMBER_COOKIE) else {
        return next.run(req).await;
    };
    // lib/trailing_slash_redirect.rb answers before the cookies are read.
    if crate::units::trailing_slash_redirects(req.method(), req.uri()) {
        return next.run(req).await;
    }
    let now = SystemTime::now();
    // A session cookie Rails cannot read is an empty session.
    let session = rails_session::request_cookie(headers, SESSION_COOKIE)
        .and_then(|raw| remember.keys.read_encrypted(SESSION_COOKIE, &raw, now))
        .and_then(|read| match read.value {
            Json::Object(data) => Some(data),
            _ => None,
        });
    let outcome = match remember
        .outcome(session.as_ref().unwrap_or(&Map::new()), &raw, now)
        .await
    {
        Ok(outcome) => outcome,
        Err(why) => {
            // Rails' 500 is the units' to give: the request goes on as it came, and the first
            // unit that reads it leaves it to Rails (the fallback log names it).
            eprintln!("front door: remember-me: the database: {why}");
            return next.run(req).await;
        }
    };
    let new_session = match &outcome {
        Outcome::SignsIn {
            id,
            encrypted_password,
        } => {
            let mut session = session.unwrap_or_default();
            session.shift_remove(CSRF_SESSION_KEY);
            session.insert(
                WARDEN_USER_KEY.into(),
                WardenUser::to_value(*id, encrypted_password),
            );
            session.insert(
                "session_id".into(),
                Json::String(rails_session::new_session_id()),
            );
            let value = remember.keys.write_encrypted(
                SESSION_COOKIE,
                &Json::Object(session),
                Some(now + EXPIRE_AFTER),
            );
            Some(rails_session::escape(&value))
        }
        _ => None,
    };
    let Some(cookie) = rewritten_cookies(req.headers(), new_session.as_deref()) else {
        return next.run(req).await;
    };
    let headers = req.headers_mut();
    headers.remove(header::COOKIE);
    if !cookie.is_empty() {
        headers.insert(header::COOKIE, cookie);
    }
    req.extensions_mut().insert(Sent);
    let health_check = req.uri().path() == "/up";
    let mut response = next.run(req).await;
    // Only on an answer a controller gave (ActionDispatch::RequestId's `X-Request-Id`): a file
    // from public/ or a middleware's answer never reaches Devise, nor does the health check,
    // which skips `switch_locale`.
    if outcome == Outcome::Refused
        && !health_check
        && response.headers().contains_key("x-request-id")
    {
        response
            .headers_mut()
            .append(header::SET_COOKIE, HeaderValue::from_static(DELETE_COOKIE));
    }
    response
}

/// The request's cookies without the remember-me cookie, and with `session` (escaped) in place of
/// the session cookie when given. `None` when a `Cookie` header is not text (left as it is).
fn rewritten_cookies(
    headers: &axum::http::HeaderMap,
    session: Option<&str>,
) -> Option<HeaderValue> {
    let mut pairs = Vec::new();
    for value in headers.get_all(header::COOKIE) {
        for pair in value.to_str().ok()?.split(';') {
            let pair = pair.trim_start_matches(' ');
            let name = pair.split_once('=').map_or(pair, |(name, _)| name);
            if pair.is_empty()
                || name == REMEMBER_COOKIE
                || (session.is_some() && name == SESSION_COOKIE)
            {
                continue;
            }
            pairs.push(pair.to_string());
        }
    }
    if let Some(session) = session {
        pairs.push(format!("{SESSION_COOKIE}={session}"));
    }
    HeaderValue::from_str(&pairs.join("; ")).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    use axum::Router;
    use axum::body::Body;
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::get;
    use sqlx::postgres::PgConnectOptions;

    fn keys() -> Keys {
        Keys::derive("remember-not-a-secret")
    }

    fn headers(cookie: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, HeaderValue::from_str(cookie).unwrap());
        headers
    }

    #[test]
    fn rewrites_the_cookie_header() {
        let out = rewritten_cookies(
            &headers("locale=en; remember_user_token=abc; _cvcraft_session=old; x=1"),
            Some("new%3D"),
        )
        .unwrap();
        assert_eq!(out, "locale=en; x=1; _cvcraft_session=new%3D");
        let out = rewritten_cookies(&headers("remember_user_token=abc; locale=en"), None).unwrap();
        assert_eq!(out, "locale=en");
        let out = rewritten_cookies(&headers("remember_user_token=abc"), None).unwrap();
        assert_eq!(out, "");
    }

    /// A pool that fails at once: the layer must not reach the database for these requests.
    fn no_database() -> PgUsers {
        PgUsers::with_options(
            PgConnectOptions::new()
                .host("127.0.0.1")
                .port(1)
                .username("nobody"),
        )
    }

    fn app(remember: Remember) -> Router {
        Router::new()
            .route(
                "/",
                get(|req: Request| async move {
                    let cookie = req
                        .headers()
                        .get(header::COOKIE)
                        .map(|v| v.to_str().unwrap().to_string())
                        .unwrap_or_default();
                    let sent = req.extensions().get::<Sent>().is_some();
                    Response::builder()
                        .header("x-request-id", "req-1")
                        .header(header::SET_COOKIE, "locale=ar; path=/")
                        .body(Body::from(format!("{sent} {cookie}")))
                        .unwrap()
                }),
            )
            .layer(axum::middleware::from_fn_with_state(
                Arc::new(remember),
                layer,
            ))
    }

    async fn call(app: Router, cookie: &str) -> (String, Vec<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        let response = reqwest::Client::new()
            .get(format!("http://{address}/"))
            .header(header::COOKIE, cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let set: Vec<String> = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|v| v.to_str().unwrap().to_string())
            .collect();
        (response.text().await.unwrap(), set)
    }

    #[tokio::test]
    async fn a_cookie_that_does_not_verify_is_ignored() {
        // Signed with another secret: Devise's strategy is not valid, nothing is deleted.
        let other = Keys::derive("another-secret").remember_set_cookie(
            7,
            "$2a$04$abcdefghijklmnopqrstuv",
            SystemTime::now(),
        );
        let value = other
            .split(';')
            .next()
            .unwrap()
            .trim_start_matches("remember_user_token=")
            .to_string();
        let (body, set) = call(
            app(Remember::new(keys(), no_database())),
            &format!("locale=en; remember_user_token={value}"),
        )
        .await;
        assert_eq!(body, "true locale=en");
        assert_eq!(set, ["locale=ar; path=/"]);
        // Unsigned text: the same.
        let (body, set) = call(
            app(Remember::new(keys(), no_database())),
            "remember_user_token=[[7],\"x\",\"1.0\"]",
        )
        .await;
        assert_eq!(body, "true ");
        assert_eq!(set, ["locale=ar; path=/"]);
    }

    #[tokio::test]
    async fn a_verified_cookie_of_the_wrong_shape_is_deleted() {
        // Signed with the app's keys, but not `[[id], token, generated_at]`: no user, deleted.
        let raw = keys().write_signed(REMEMBER_COOKIE, &serde_json::json!(["x"]), None);
        let (body, set) = call(
            app(Remember::new(keys(), no_database())),
            &format!("remember_user_token={}", rails_session::escape(&raw)),
        )
        .await;
        assert_eq!(body, "true ");
        assert_eq!(set, ["locale=ar; path=/", DELETE_COOKIE]);
    }

    #[tokio::test]
    async fn without_the_cookie_nothing_changes() {
        let (body, set) = call(
            app(Remember::new(keys(), no_database())),
            "locale=en; _cvcraft_session=abc",
        )
        .await;
        assert_eq!(body, "false locale=en; _cvcraft_session=abc");
        assert_eq!(set, ["locale=ar; path=/"]);
    }
}
