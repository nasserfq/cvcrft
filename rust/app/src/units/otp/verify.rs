//! `POST /auth/verify_otp`: AuthController#verify_otp for a visitor who is not signed in, as the
//! login page's code form posts it (and the links already in mailboxes, which carry no consent
//! flag).
//!
//! In Rails' order: the forgery check (Rails answers a failure), `rate_limit` `otp-verify-ip` (20
//! per 10 minutes per `request.remote_ip`, in Solid Cache: past it, "too many attempts" and
//! `/login`), the return path (`params[:return_to]`, else the session's `user_return_to`, taken
//! out), the email and code (both needed), then the newest pending code for the email and
//! `OtpVerification#verify!`: one attempt reserved in the database before the compare (none left
//! after 5: the code is burned), a constant-time compare of SHA-256 digests as
//! `ActiveSupport::SecurityUtils.secure_compare`, and the code consumed with a conditional update,
//! so it signs in once. A wrong, expired, used or burned code: "incorrect or expired" and the code
//! step. A right one: `User.find_or_create_by!(email:)` (a new user gets a random BCrypt password
//! at Devise's cost and the email's name), the PDPL consent when the form carries it
//! (`record_privacy_consent!`), Devise's `sign_in` (new session id, the CSRF token kept as Rails keeps it, the
//! Warden user stored), the "signed in" flash and the return path or `/resumes/new`.
//!
//! With analytics consent, `identify_user` and `track_event` go through `effects::posthog`.
//! Rails keeps a return path Rails would refuse to put in a header (control or non-ASCII characters),
//! besides what `Posted::read` leaves to it. The code is never logged.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::extract::{Request, State};
use axum::response::Response;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use super::{Otp, Posted, RAILS_ENV, login_path, read_body, ruby_blank, strip_downcase};
use crate::effects::pg::timestamp;
use crate::effects::solid_cache::{self, namespaced};
use crate::original::{self, Original};

/// Kill switch: `RUST_ANYTHING_UNIT_VERIFY_OTP=original` leaves `/auth/verify_otp` to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_VERIFY_OTP";

pub const PATH: &str = "/auth/verify_otp";

const FIELDS: [&str; 5] = [
    "authenticity_token",
    "email",
    "otp_code",
    "return_to",
    "privacy_consent",
];

/// `otp-verify-ip`: 20 per 10 minutes.
const WITHIN: Duration = Duration::from_secs(600);
const IP_LIMIT: i64 = 20;
/// `OtpVerification::MAX_FAILED_ATTEMPTS`.
const MAX_FAILED_ATTEMPTS: i32 = 5;
/// config/initializers/devise.rb `stretches` outside tests.
const BCRYPT_COST: u32 = 12;
/// Where a signed-in user goes with no return path: `new_resume_path`.
const NEW_RESUME_PATH: &str = "/resumes/new";

struct Plan {
    posted: Posted,
    ip_key: String,
    /// `params[:email]&.strip&.downcase` (`""` for none).
    email: String,
    /// `params[:otp_code]&.strip`.
    code: String,
    /// The return path the action will use, and whether it comes from the session.
    return_to: Option<String>,
    from_session: bool,
}

pub async fn serve(otp: Arc<Otp>, State(original): State<Original>, req: Request) -> Response {
    let (req, body) = match read_body(req).await {
        Ok(read) => read,
        Err(response) => return response,
    };
    if let Some(body) = body {
        if let Some(plan) = plan(&otp, &req, &body)
            && let Some(response) = answer(&otp, plan).await
        {
            return response;
        }
        if let Some(response) = otp.page_expired(&req, &body, PATH, &FIELDS) {
            return response;
        }
    }
    original::fallback("otp/verify", "declined", State(original), req).await
}

fn plan(otp: &Otp, req: &Request, body: &[u8]) -> Option<Plan> {
    let posted = Posted::read(req, body, PATH, &FIELDS, &otp.site)?;
    if posted.analytics.unknown() {
        return None;
    }
    let ip_key = namespaced(
        RAILS_ENV,
        &format!("rate-limit:auth:otp-verify-ip:{}", posted.remote_ip),
    )?;
    let email = strip_downcase(posted.param("email"))?;
    let code = posted.param("otp_code").unwrap_or("");
    if code.chars().any(char::is_control) {
        return None;
    }
    let code = code.trim_matches(' ').to_string();
    // `params[:return_to].presence || session.delete(:user_return_to)`.
    let (return_to, from_session) = match posted.param("return_to") {
        Some(param) if !ruby_blank(param) => (Some(param.to_string()), false),
        _ => (
            posted
                .visit
                .session_string("user_return_to")
                .map(str::to_string),
            true,
        ),
    };
    // `redirect_to safe_return_to(return_to)` must not raise once the user is signed in. With no
    // Rails behind the front door, the NUL, CR and LF `redirect_to` deletes are read too.
    if let Some(path) = return_to.as_deref().and_then(safe_return_to) {
        let path = if super::super::not_found::no_original() {
            redirect_path(path)
        } else {
            path.to_string()
        };
        if !path.bytes().all(|b| (0x21..0x7f).contains(&b)) {
            return None;
        }
    }
    Some(Plan {
        posted,
        ip_key,
        email,
        code,
        return_to,
        from_session,
    })
}

/// The action from the rate limit on. `None` (Rails answers) only while nothing is written.
async fn answer(otp: &Otp, plan: Plan) -> Option<Response> {
    let now = SystemTime::now();
    let count = count(otp, &plan.ip_key, now)
        .await
        .map_err(|why| eprintln!("front door: {SWITCH}: rate limit: {why}"))
        .ok()??;
    let Plan {
        posted,
        email,
        code,
        return_to,
        from_session,
        ..
    } = plan;
    let Posted {
        mut visit,
        form,
        base,
        analytics,
        ..
    } = posted;
    if count > IP_LIMIT {
        return otp.redirect(
            visit,
            &base,
            "alert",
            "ux_i18n.auth.too_many_attempts",
            "/login",
        );
    }
    if from_session {
        visit.take("user_return_to");
    }
    let return_to = return_to.as_deref();
    if ruby_blank(&email) || ruby_blank(&code) {
        let path = login_path(&[("return_to", return_to)]);
        return otp.redirect(
            visit,
            &base,
            "alert",
            "ux_i18n.auth.email_and_code_required",
            &path,
        );
    }
    let verified = match verify(otp, &email, &code, now).await {
        Ok(verified) => verified,
        Err(why) => {
            // Outside the action's `rescue`: Rails raises, and answers its 500 page.
            eprintln!("front door: {SWITCH}: verify: {why}");
            return Some(otp.server_error(&visit));
        }
    };
    if !verified {
        let path = login_path(&[
            ("otp_sent", Some("true")),
            ("email", Some(&email)),
            ("return_to", return_to),
        ]);
        return otp.redirect(visit, &base, "alert", "ux_i18n.auth.invalid_code", &path);
    }
    let consent = super::field(&form, "privacy_consent") == Some("1");
    match sign_up(otp, &email, visit.locale, consent).await {
        Ok((id, encrypted_password)) => {
            visit.sign_in_user(id, &encrypted_password);
            // `identify_user(user)` and `track_event("user_logged_in")`, in the background.
            analytics.identify_then_track(
                otp.db.primary().clone(),
                id,
                "user_logged_in",
                serde_json::json!({"login_method": "otp"}),
            );
            let path = return_to
                .and_then(safe_return_to)
                .map_or_else(|| NEW_RESUME_PATH.to_string(), redirect_path);
            otp.redirect(visit, &base, "notice", "ux_i18n.auth.signed_in", &path)
        }
        Err(why) => {
            eprintln!("front door: {SWITCH}: OTP Verification Error: {why}");
            let path = login_path(&[("return_to", return_to)]);
            otp.redirect(visit, &base, "alert", "ux_i18n.auth.sign_in_failed", &path)
        }
    }
}

/// The `otp-verify-ip` increment. `Ok(None)` when its entry holds what Rust cannot read.
async fn count(otp: &Otp, key: &str, now: SystemTime) -> Result<Option<i64>, sqlx::Error> {
    let mut tx = otp.db.cache().begin().await?;
    match solid_cache::increment(&mut tx, key, WITHIN, now).await? {
        Some(count) => {
            tx.commit().await?;
            solid_cache::track_writes(otp.db.cache(), 1);
            Ok(Some(count))
        }
        None => {
            tx.rollback().await?;
            Ok(None)
        }
    }
}

/// `OtpVerification.valid.where(email:).order(created_at: :desc).first&.verify!(code)`.
async fn verify(otp: &Otp, email: &str, code: &str, now: SystemTime) -> Result<bool, sqlx::Error> {
    let db = otp.db.primary();
    let current = timestamp(now);
    let row: Option<(i64, String)> = sqlx::query_as(
        "SELECT \"otp_verifications\".\"id\", \"otp_verifications\".\"otp_code\" \
         FROM \"otp_verifications\" WHERE (expires_at > $1::timestamp) \
         AND \"otp_verifications\".\"verified\" = FALSE AND (failed_attempts < $2) \
         AND \"otp_verifications\".\"email\" = $3 \
         ORDER BY \"otp_verifications\".\"created_at\" DESC LIMIT 1",
    )
    .bind(&current)
    .bind(MAX_FAILED_ATTEMPTS)
    .bind(email)
    .fetch_optional(db)
    .await?;
    let Some((id, stored)) = row else {
        return Ok(false);
    };
    // Every guess takes an attempt before the compare.
    let reserved = sqlx::query(
        "UPDATE \"otp_verifications\" SET failed_attempts = failed_attempts + 1 \
         WHERE \"otp_verifications\".\"id\" = $1 AND (failed_attempts < $2)",
    )
    .bind(id)
    .bind(MAX_FAILED_ATTEMPTS)
    .execute(db)
    .await?
    .rows_affected();
    if reserved == 0 || !secure_compare(&stored, code) {
        return Ok(false);
    }
    let consumed = sqlx::query(
        "UPDATE \"otp_verifications\" SET \"verified\" = TRUE, \"updated_at\" = $1::timestamp \
         WHERE \"otp_verifications\".\"id\" = $2 AND \"otp_verifications\".\"verified\" = FALSE",
    )
    .bind(timestamp(SystemTime::now()))
    .bind(id)
    .execute(db)
    .await?
    .rows_affected();
    Ok(consumed == 1)
}

/// `ActiveSupport::SecurityUtils.secure_compare`: the SHA-256 digests compared in constant time,
/// then the strings.
fn secure_compare(a: &str, b: &str) -> bool {
    let (da, db) = (Sha256::digest(a.as_bytes()), Sha256::digest(b.as_bytes()));
    bool::from(da.as_slice().ct_eq(db.as_slice())) && a == b
}

/// `find_or_create_otp_user(email)` and, with consent, `record_privacy_consent!`: the user's id and
/// `encrypted_password` (Warden's salt comes from it).
async fn sign_up(
    otp: &Otp,
    email: &str,
    locale: &str,
    consent: bool,
) -> Result<(i64, String), String> {
    let db = otp.db.primary();
    let user = match find_user(otp, email).await? {
        Some(user) => user,
        None => {
            let name = sign_up_name(email)
                .map(str::to_string)
                .unwrap_or_else(|| otp.text(locale, "social_auth.default_name"));
            let encrypted_password = tokio::task::spawn_blocking(devise_password)
                .await
                .map_err(|e| e.to_string())??;
            let now = timestamp(SystemTime::now());
            let created: Option<i64> = sqlx::query_scalar(
                "INSERT INTO \"users\" (\"email\", \"name\", \"created_at\", \"updated_at\", \
                 \"encrypted_password\") VALUES ($1, $2, $3::timestamp, $3::timestamp, $4) \
                 ON CONFLICT (\"email\") DO NOTHING RETURNING \"id\"",
            )
            .bind(email)
            .bind(&name)
            .bind(&now)
            .bind(&encrypted_password)
            .fetch_optional(db)
            .await
            .map_err(|e| e.to_string())?;
            match created {
                Some(id) => (id, encrypted_password),
                // Another sign-in created the account at the same moment.
                None => find_user(otp, email)
                    .await?
                    .ok_or_else(|| "the new user is gone".to_string())?,
            }
        }
    };
    if consent {
        sqlx::query(
            "UPDATE \"users\" SET \"privacy_accepted_at\" = $1::timestamp, \
             \"privacy_policy_version\" = $2 WHERE \"users\".\"id\" = $3",
        )
        .bind(timestamp(SystemTime::now()))
        .bind(&otp.privacy_policy_version)
        .bind(user.0)
        .execute(db)
        .await
        .map_err(|e| e.to_string())?;
    }
    Ok(user)
}

async fn find_user(otp: &Otp, email: &str) -> Result<Option<(i64, String)>, String> {
    sqlx::query_as(
        "SELECT \"users\".\"id\", \"users\".\"encrypted_password\" FROM \"users\" \
         WHERE \"users\".\"email\" = $1 LIMIT 1",
    )
    .bind(email)
    .fetch_optional(otp.db.primary())
    .await
    .map_err(|e| e.to_string())
}

/// `otp_sign_up_name`: the email's part before `@` when it has at least 2 characters (cut to
/// 100), else `None` for `t("social_auth.default_name")`. The email is ASCII here.
pub(crate) fn sign_up_name(email: &str) -> Option<&str> {
    let prefix = email.split('@').next().unwrap_or("").trim_matches(' ');
    (prefix.len() >= 2).then(|| &prefix[..prefix.len().min(100)])
}

/// Devise's `password = SecureRandom.hex(16)`: BCrypt at the app's cost, `$2a$` as the bcrypt gem
/// writes it (no pepper).
pub(crate) fn devise_password() -> Result<String, String> {
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|e| e.to_string())?;
    let password: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).map_err(|e| e.to_string())?;
    bcrypt::hash_with_salt(password, BCRYPT_COST, salt)
        .map(|parts| parts.format_for_version(bcrypt::Version::TwoA))
        .map_err(|e| e.to_string())
}

/// The location `redirect_to path` sends: `_compute_redirect_to_location(...).delete("\0\r\n")`.
fn redirect_path(path: &str) -> String {
    path.chars()
        .filter(|c| !matches!(c, '\0' | '\r' | '\n'))
        .collect()
}

/// LoginRedirect#safe_return_to: a same-site path (`/x`, not `//host` or `/\host`).
pub(crate) fn safe_return_to(path: &str) -> Option<&str> {
    let mut bytes = path.bytes();
    (bytes.next() == Some(b'/') && !matches!(bytes.next(), Some(b'/' | b'\\'))).then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_codes_as_rails_does() {
        assert!(secure_compare("012345", "012345"));
        assert!(!secure_compare("012345", "012346"));
        assert!(!secure_compare("012345", "12345"));
        assert!(!secure_compare("012345", ""));
    }

    #[test]
    fn return_paths_as_login_redirect_reads_them() {
        assert_eq!(safe_return_to("/resumes"), Some("/resumes"));
        assert_eq!(
            safe_return_to("/a\nb").map(redirect_path).as_deref(),
            Some("/ab")
        );
        assert_eq!(redirect_path("/a\0b\r\n"), "/ab");
        assert_eq!(safe_return_to("/"), Some("/"));
        assert_eq!(safe_return_to("//evil.test"), None);
        assert_eq!(safe_return_to("/\\evil.test"), None);
        assert_eq!(safe_return_to("https://evil.test"), None);
        assert_eq!(safe_return_to(""), None);
    }

    #[test]
    fn names_new_users_as_rails_does() {
        assert_eq!(sign_up_name("sara@example.com"), Some("sara"));
        assert_eq!(sign_up_name("a@example.com"), None);
        let long = format!("{}@x.com", "a".repeat(120));
        assert_eq!(sign_up_name(&long).map(str::len), Some(100));
    }

    #[test]
    fn passwords_are_devise_bcrypt() {
        let hash = devise_password().expect("a hash");
        assert!(hash.starts_with("$2a$12$"), "{hash}");
        assert_eq!(hash.len(), 60);
    }
}
