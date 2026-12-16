//! `GET /api/me`: the signed-in user's id, email, credits and coach access, for the iOS app
//! (plans/2026-12-16-ios-app.md). A route Rails does not have, so nothing falls through: with the
//! switch set to `original` the route is not mounted and Rails answers its 404.
//!
//! Who is signed in is read as the AI tools' JSON polls read it (`Visit::read_signed_in_json`).
//! A request the reader refuses (signed out, a flash in the session, a query, a browser
//! `allow_browser` refuses) gets 401, as does a session whose user is gone. Read-only: the
//! signup bonus the web grants on first view is not granted here.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::Response;

use super::html::{Site, Visit};
use super::resume_edit::Flag;
use crate::original::Original;
use crate::rails_session::{self, PgUsers};

/// Kill switch: `RUST_ANYTHING_UNIT_API_ME=original` unmounts the route (Rails' 404).
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_API_ME";

pub const PATH: &str = "/api/me";

pub struct ApiMe {
    site: Arc<Site>,
    db: PgUsers,
    coach: Flag,
    billing: Flag,
}

impl ApiMe {
    pub fn load(site: Arc<Site>, db: PgUsers, var: impl Fn(&str) -> Option<String>) -> Self {
        Self {
            site,
            db,
            coach: Flag::load(&var, "COACH"),
            billing: Flag::load(&var, "BILLING"),
        }
    }

    async fn answer(&self, read: Option<(Visit, rails_session::WardenUser)>) -> Response {
        let Some((mut visit, user)) = read else {
            return error(StatusCode::UNAUTHORIZED, "unauthorized");
        };
        let user = match self.db.session_user(&user).await {
            Ok(Some(user)) => user,
            Ok(None) => return error(StatusCode::UNAUTHORIZED, "unauthorized"),
            Err(why) => {
                eprintln!("front door: {SWITCH}: finding the user: {why}");
                return error(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
            }
        };
        // A saved locale other than the request's is one Rails would write back; the JSON prints
        // no text, so the request's locale serves.
        let _ = visit.sign_in(&user.locale);
        let credits = if self.billing.off_for(&user.email) == Some(false) {
            let balance =
                sqlx::query_scalar::<_, i32>("SELECT credit_balance FROM users WHERE id = $1")
                    .bind(user.id)
                    .fetch_one(self.db.pool())
                    .await;
            match balance {
                Ok(balance) => Some(balance),
                Err(why) => {
                    eprintln!("front door: {SWITCH}: credit_balance: {why}");
                    return error(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
                }
            }
        } else {
            None
        };
        let coach = self.coach.off_for(&user.email) == Some(false);
        let body = body(user.id, &user.email, credits, coach);
        visit
            .respond_json(&self.site, body)
            .unwrap_or_else(|| error(StatusCode::SERVICE_UNAVAILABLE, "unavailable"))
    }
}

/// The 200 body: `credits` is null while billing is off for the user.
fn body(id: i64, email: &str, credits: Option<i32>, coach: bool) -> String {
    rails_session::as_json_encode(&serde_json::json!({
        "id": id,
        "email": email,
        "credits": credits,
        "coach": coach,
    }))
}

/// A JSON error built here (no Rails twin): `{"error":"<code>"}`, never cached.
pub(super) fn error(status: StatusCode, code: &str) -> Response {
    let mut response = Response::new(Body::from(rails_session::as_json_encode(
        &serde_json::json!({ "error": code }),
    )));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub async fn serve(me: Arc<ApiMe>, _original: State<Original>, req: Request) -> Response {
    if !matches!(*req.method(), Method::GET | Method::HEAD) {
        return error(StatusCode::NOT_FOUND, "not_found");
    }
    // JSON whatever the `Accept`: the path has no `.json`, and the answer has no other format.
    let read = Visit::read_signed_in_json(&req, me.site.keys(), true);
    me.answer(read).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_in_order_with_null_credits() {
        assert_eq!(
            body(1, "a@b.c", Some(12), true),
            r#"{"id":1,"email":"a@b.c","credits":12,"coach":true}"#
        );
        assert_eq!(
            body(2, "x@y.z", None, false),
            r#"{"id":2,"email":"x@y.z","credits":null,"coach":false}"#
        );
    }

    #[tokio::test]
    async fn unauthorized_is_json_and_never_cached() {
        let response = error(StatusCode::UNAUTHORIZED, "unauthorized");
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/json; charset=utf-8"
        );
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        assert_eq!(&bytes[..], br#"{"error":"unauthorized"}"#);
    }
}
