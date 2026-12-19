//! `POST /auth/send_otp`: AuthController#send_otp for a visitor who is not signed in, as the login
//! page's email form and its "resend" form post it.
//!
//! In Rails' order: the forgery check (Rails answers a failure), `rate_limit` `otp-send-ip` (5 per
//! 10 minutes per `request.remote_ip`: past it, the "too many attempts" flash and `/login`), then
//! `otp-send-email` (3 per 10 minutes per stripped, downcased `params[:email]`: past it, "a code
//! was sent recently" and the code step for the email as typed), both counted in Solid Cache; then
//! the email's format and the PDPL consent flag (flash and back to `/login`), then
//! `OtpVerification.generate_for` (one transaction: the email's old codes deleted, a new random
//! 6-digit code expiring in 10 minutes inserted) and `SendOtpEmailJob.perform_later(id)` (the job
//! JSON in Redis), then the "code sent" flash and the code step. A failure writing the code or the
//! job gets Rails' `rescue`: the "could not send" flash. The code is never logged.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::extract::{Request, State};
use axum::response::Response;
use serde_json::{Map, Value};

use super::{
    Otp, Posted, RAILS_ENV, login_path, read_body, ruby_blank, strip_downcase, valid_email,
};
use crate::effects::pg::timestamp;
use crate::effects::sidekiq::Job;
use crate::effects::solid_cache::{self, namespaced};
use crate::original::{self, Original};

/// Kill switch: `RUST_ANYTHING_UNIT_SEND_OTP=original` leaves `/auth/send_otp` to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_SEND_OTP";

pub const PATH: &str = "/auth/send_otp";

const FIELDS: [&str; 4] = [
    "authenticity_token",
    "email",
    "return_to",
    "privacy_consent",
];

/// The rate limits' `within`.
const WITHIN: Duration = Duration::from_secs(600);
/// `otp-send-ip`'s and `otp-send-email`'s `to`.
const IP_LIMIT: i64 = 5;
const EMAIL_LIMIT: i64 = 3;
/// `OtpVerification.generate_for`'s `10.minutes.from_now`.
const CODE_LIFETIME: Duration = Duration::from_secs(600);

/// What the action needs, all read before the first write.
struct Plan {
    posted: Posted,
    /// The job's `trace_propagation_headers`, made when Rails' Sentry middleware would.
    trace: Map<String, Value>,
    ip_key: String,
    email_key: String,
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
    original::fallback("otp/send", "declined", State(original), req).await
}

fn plan(otp: &Otp, req: &Request, body: &[u8]) -> Option<Plan> {
    let posted = Posted::read(req, body, PATH, &FIELDS, &otp.site)?;
    let trace = otp
        .sentry
        .request(req.headers())?
        .trace_propagation_headers();
    // `by:` for each limit, and their keys (`rate-limit:<controller_path>:<name>:<by>`).
    let ip_key = namespaced(
        RAILS_ENV,
        &format!("rate-limit:auth:otp-send-ip:{}", posted.remote_ip),
    )?;
    let by_email = strip_downcase(posted.param("email"))?;
    let email_key = namespaced(
        RAILS_ENV,
        &format!("rate-limit:auth:otp-send-email:{by_email}"),
    )?;
    Some(Plan {
        posted,
        trace,
        ip_key,
        email_key,
    })
}

/// The action from the first rate limit on. `None` (Rails answers) only while nothing is written:
/// the counters' transaction failed or found an entry Rust cannot read.
async fn answer(otp: &Otp, plan: Plan) -> Option<Response> {
    let now = SystemTime::now();
    let counts = count(otp, &plan, now)
        .await
        .map_err(|why| eprintln!("front door: {SWITCH}: rate limit: {why}"))
        .ok()??;
    let Plan { posted, trace, .. } = plan;
    let Posted {
        visit, form, base, ..
    } = posted;
    let param = |name| super::field(&form, name);
    let return_to = param("return_to");
    if counts.0 > IP_LIMIT {
        return otp.redirect(
            visit,
            &base,
            "alert",
            "ux_i18n.auth.too_many_attempts",
            "/login",
        );
    }
    if counts.1.is_some_and(|count| count > EMAIL_LIMIT) {
        let path = login_path(&[("otp_sent", Some("true")), ("email", param("email"))]);
        return otp.redirect(
            visit,
            &base,
            "alert",
            "ux_i18n.auth.code_recently_sent",
            &path,
        );
    }
    // `params[:email]&.strip&.downcase`: checked in `plan`.
    let email = strip_downcase(param("email")).unwrap_or_default();
    if ruby_blank(&email) || !valid_email(&email) {
        let path = login_path(&[("return_to", return_to)]);
        return otp.redirect(visit, &base, "alert", "ux_i18n.auth.invalid_email", &path);
    }
    if param("privacy_consent") != Some("1") {
        let path = login_path(&[("return_to", return_to)]);
        return otp.redirect(visit, &base, "alert", "pdpl_consent.required", &path);
    }
    match generate_and_enqueue(otp, &email, visit.locale, trace, now).await {
        Ok(()) => {
            let path = login_path(&[
                ("otp_sent", Some("true")),
                ("email", Some(&email)),
                ("return_to", return_to),
            ]);
            otp.redirect(visit, &base, "notice", "ux_i18n.auth.code_sent", &path)
        }
        Err(why) => {
            eprintln!("front door: {SWITCH}: OTP Send Error: {why}");
            let path = login_path(&[("return_to", return_to)]);
            otp.redirect(
                visit,
                &base,
                "alert",
                "ux_i18n.auth.code_send_failed",
                &path,
            )
        }
    }
}

/// Both `rate_limit` increments, in one transaction: the IP's count, and the email's unless the IP
/// is over its limit (Rails halts at the first limit hit). `Ok(None)` when an entry holds what Rust
/// cannot read (rolled back, nothing written).
async fn count(
    otp: &Otp,
    plan: &Plan,
    now: SystemTime,
) -> Result<Option<(i64, Option<i64>)>, sqlx::Error> {
    let mut tx = otp.db.cache().begin().await?;
    let Some(ip) = solid_cache::increment(&mut tx, &plan.ip_key, WITHIN, now).await? else {
        tx.rollback().await?;
        return Ok(None);
    };
    let email = if ip > IP_LIMIT {
        None
    } else {
        match solid_cache::increment(&mut tx, &plan.email_key, WITHIN, now).await? {
            Some(count) => Some(count),
            None => {
                tx.rollback().await?;
                return Ok(None);
            }
        }
    };
    tx.commit().await?;
    solid_cache::track_writes(otp.db.cache(), 1 + u64::from(email.is_some()));
    Ok(Some((ip, email)))
}

/// `OtpVerification.generate_for(email)` then `SendOtpEmailJob.perform_later(otp.id)`.
async fn generate_and_enqueue(
    otp: &Otp,
    email: &str,
    locale: &str,
    trace: Map<String, Value>,
    now: SystemTime,
) -> Result<(), String> {
    let code = random_code();
    let created = timestamp(now);
    let expires = timestamp(now + CODE_LIFETIME);
    let mut tx = otp.db.primary().begin().await.map_err(|e| e.to_string())?;
    sqlx::query("DELETE FROM \"otp_verifications\" WHERE \"otp_verifications\".\"email\" = $1")
        .bind(email)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO \"otp_verifications\" (\"email\", \"otp_code\", \"expires_at\", \"verified\", \
         \"created_at\", \"updated_at\", \"failed_attempts\") \
         VALUES ($1, $2, $3::timestamp, FALSE, $4::timestamp, $4::timestamp, 0) RETURNING \"id\"",
    )
    .bind(email)
    .bind(&code)
    .bind(&expires)
    .bind(&created)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())?;
    let job = Job {
        class: "SendOtpEmailJob",
        queue: "default",
        arguments: vec![Value::from(id)],
        locale,
    };
    let payload = job.payload(trace, SystemTime::now());
    otp.redis.push("default", &payload).await
}

/// `SecureRandom.random_number(1000000).to_s.rjust(6, "0")`: uniform over 000000..999999.
fn random_code() -> String {
    // The largest multiple of a million below 2**32: draws past it would favour low codes.
    const BOUND: u32 = 4_294_000_000;
    loop {
        let mut bytes = [0u8; 4];
        getrandom::fill(&mut bytes).expect("the system's random numbers");
        let draw = u32::from_le_bytes(bytes);
        if draw < BOUND {
            return format!("{:06}", draw % 1_000_000);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_six_digits() {
        for _ in 0..1000 {
            let code = random_code();
            assert_eq!(code.len(), 6);
            assert!(code.bytes().all(|b| b.is_ascii_digit()));
        }
    }
}
