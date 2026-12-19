//! `GET /auth/status`: AuthController#status, which the React components ask whether anyone is
//! signed in.
//!
//! As Rails answers it: `{"authenticated":false}` for nobody, `{"authenticated":true,"user":{"id",
//! "email","created_at"}}` for the session's user (`created_at` as `as_json` prints it, ActiveSupport's
//! HTML-safe escaping), JSON whatever the format, Rack::ETag and a 304 for exactly that
//! `If-None-Match`, `Vary: Accept` when Rails read the format from `Accept`, the locale cookie
//! `switch_locale` sets, the session cookie written back only when the request brought one (a
//! visitor without one gets none: Warden reads no session then).
//!
//! Rails keeps: a session Rust cannot read or whose user Warden would not find (stale, salt
//! changed: Rails clears it), a flash, remember-me, a locale Rails would save on the user, XHR,
//! other formats, browsers `allow_browser` refuses.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::response::Response;
use serde_json::{Map, Value as Json};

use super::Account;
use crate::original::{self, Original};
use crate::rails_session::{self, SESSION_COOKIE, request_cookie};
use crate::units::html::Visit;
use crate::units::resumes;

/// Kill switch: `RUST_ANYTHING_UNIT_AUTH_STATUS=original` leaves `/auth/status` to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_AUTH_STATUS";

pub const PATH: &str = "/auth/status";

pub async fn serve(
    account: Arc<Account>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    if req.uri().path() == PATH
        && let Some((visit, warden)) = Visit::read_any_json(&req, account.site.keys())
        && let Some(response) = answer(
            &account,
            visit,
            warden,
            request_cookie(req.headers(), SESSION_COOKIE).is_some(),
        )
        .await
    {
        return response;
    }
    original::proxy(State(original), req).await
}

async fn answer(
    account: &Account,
    mut visit: Visit,
    warden: Option<rails_session::WardenUser>,
    session_cookie: bool,
) -> Option<Response> {
    let body = match warden {
        None => {
            // No session cookie: Warden never loads the session, so Rails writes none.
            if !session_cookie {
                visit.skip_session();
            } else if visit.session_string("session_id").is_none() {
                return None;
            }
            let mut out = Map::new();
            out.insert("authenticated".into(), Json::Bool(false));
            out
        }
        Some(warden) => {
            let user = account
                .db
                .session_user(&warden)
                .await
                .map_err(|why| eprintln!("front door: {SWITCH}: finding the user: {why}"))
                .ok()??;
            visit.sign_in_as(user.id, &user.locale).await?;
            let created_at: String =
                sqlx::query_scalar("SELECT to_json(created_at) #>> '{}' FROM users WHERE id = $1")
                    .bind(user.id)
                    .fetch_optional(account.db.pool())
                    .await
                    .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
                    .ok()??;
            let mut fields = Map::new();
            fields.insert("id".into(), Json::from(user.id));
            fields.insert("email".into(), Json::String(user.email));
            fields.insert(
                "created_at".into(),
                Json::String(resumes::xmlschema(&created_at, 3)?),
            );
            let mut out = Map::new();
            out.insert("authenticated".into(), Json::Bool(true));
            out.insert("user".into(), Json::Object(fields));
            out
        }
    };
    let body = rails_session::as_json_encode(&Json::Object(body));
    visit.respond_json(&account.site, body)
}

#[cfg(test)]
mod tests {
    /// The Rails lines this unit copies: change them together.
    #[test]
    fn copies_what_rails_declares() {
        let root = std::path::Path::new(crate::original::ROOT);
        let controller =
            std::fs::read_to_string(root.join("packs/accounts/app/controllers/auth_controller.rb"))
                .expect("the Rails source");
        for line in [
            "authenticated: true,",
            "id: current_user.id,",
            "email: current_user.email,",
            "created_at: current_user.created_at",
            "render json: { authenticated: false }",
        ] {
            assert!(controller.contains(line), "auth_controller.rb: {line}");
        }
    }
}
