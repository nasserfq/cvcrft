//! The email code's recording state (rust/README.md, Sign-in; was rust/fixtures/otp_state.rb):
//! what POST /auth/send_otp and /auth/verify_otp read and write (codes, users, consent, rate
//! limits, jobs). Touches only users and codes under @otp.rust.test (the test login's account
//! too), the cache's `production:rate-limit:auth:` and `production:rate-limit:test_logins:`
//! entries and SendOtpEmailJob jobs in the `default` queue.

use std::collections::HashMap;

use serde_json::Value;

use super::{
    Key, PASSWORD, Redis, Result, active_job_fixed, cache_database, cache_insert, checks, database,
    dig, indented, interpolate, iso_ok, jid_ok, job_id_ok, keys, lines, now_nanos, parse_job,
    parse_job_strict, psql, rate_limits, split_fields, stamp, times_ok, to_f, trace_check,
};

const DOMAIN: &str = "otp.rust.test";
/// Clear of the ids seed.rb, seed_ai.rb and seed_coach.rb use.
const EXISTING_USER_ID: i64 = 3_000_000_701;
/// A visitor who used up the verify limit (20 in 10 minutes) in a window that has ended.
const VERIFY_LIMITED_IP: &str = "198.51.100.30";
/// The test login's visitor at its limit (5), also in an ended window (seed.rb's TEST_LOGIN_LIMITED_IP).
const TEST_LOGIN_LIMITED_IP: &str = "198.51.100.70";
/// The rate-limit entries the email code and the test login write.
pub(super) const RATE_LIMITS: &str = "(key LIKE 'production:rate-limit:auth:%'::bytea OR key LIKE 'production:rate-limit:test_logins:%'::bytea)";

#[derive(Clone, Copy, PartialEq)]
enum State {
    Pending,
    Expired,
    Verified,
}

/// Codes the verify cases post, by email (`<name>@otp.rust.test`): code, failed attempts, state.
const CODES: [(&str, &str, i64, State); 14] = [
    ("new", "123456", 0, State::Pending),
    ("existing", "234567", 0, State::Pending),
    ("session-return", "345678", 0, State::Pending),
    ("unsafe-return", "456789", 0, State::Pending),
    ("wrong", "567890", 0, State::Pending),
    ("burned", "678901", 4, State::Pending),
    ("expired", "789012", 0, State::Expired),
    ("used", "890123", 0, State::Verified),
    ("twice", "901234", 0, State::Pending),
    ("x", "012345", 0, State::Pending),
    ("english", "112233", 0, State::Pending),
    ("spaces", "223344", 0, State::Pending),
    ("analytics", "334455", 0, State::Pending),
    ("control-return", "445566", 0, State::Pending),
];

const SECOND: i128 = 1_000_000_000;

pub fn reset() -> Result<()> {
    let now = now_nanos();
    let mut sql = String::from("BEGIN;\n");
    sql += &format!("DELETE FROM otp_verifications WHERE email LIKE '%@{DOMAIN}';\n");
    sql += &format!("DELETE FROM users WHERE email LIKE '%@{DOMAIN}';\n");
    sql += &format!(
        "INSERT INTO users (id, email, name, encrypted_password, locale, created_at, updated_at) VALUES \
         ({EXISTING_USER_ID}, 'existing@{DOMAIN}', 'Existing OTP', '{PASSWORD}', 'ar', '2026-11-01 09:30:15', '2026-11-01 09:30:15');\n"
    );
    for (name, code, failed, state) in CODES {
        let expires = if state == State::Expired {
            now - 60 * SECOND
        } else {
            now + 3600 * SECOND
        };
        let sent = stamp(now - 120 * SECOND);
        sql += &format!(
            "INSERT INTO otp_verifications (email, otp_code, expires_at, verified, failed_attempts, created_at, updated_at) VALUES \
             ('{name}@{DOMAIN}', '{code}', '{}', {}, {failed}, '{sent}', '{sent}');\n",
            stamp(expires),
            state == State::Verified
        );
    }
    sql += "COMMIT;\n";
    psql(&database()?, &sql)?;

    // A visitor at each limit, the code check's 20 and the test login's 5 (seed.rb's test-login
    // cases), in a window that has already ended. Rails seeded them live for 10 minutes, but its
    // recording reached their only cases (verify-otp-ip-limit, write-90-test-login-06-limited,
    // the 1056th and 1187th) after that, so it answered both as a new window: signed in, count 1.
    // Seeded live, a replay faster than the recording reaches them in time and is limited, and
    // every later case differs. Seeded ended, every replay answers as the recording did, at any
    // speed, and the dump still shows the 20 and the 5 until those cases.
    let expires_at = to_f(now) - 60.0;
    let mut cache = format!("BEGIN;\nDELETE FROM solid_cache_entries WHERE {RATE_LIMITS};\n");
    cache += &cache_insert(
        &format!("production:rate-limit:auth:otp-verify-ip:{VERIFY_LIMITED_IP}"),
        20,
        expires_at,
    )?;
    cache += &cache_insert(
        &format!("production:rate-limit:test_logins:test-login-ip:{TEST_LOGIN_LIMITED_IP}"),
        5,
        expires_at,
    )?;
    cache += "COMMIT;\n";
    psql(&cache_database()?, &cache)?;

    Redis::open()?.remove_jobs("default", |raw| {
        parse_job(raw).is_some_and(|job| {
            dig(&job, &[Key::Name("wrapped")]).as_str() == Some("SendOtpEmailJob")
        })
    })
}

pub fn dump() -> Result<Vec<String>> {
    let now = to_f(now_nanos());
    let db = database()?;
    let mut out = vec!["users:".to_string()];
    indented(
        &mut out,
        &psql(
            &db,
            &format!(
                "SELECT email, name, locale, privacy_policy_version,
                 privacy_accepted_at IS NOT NULL, created_at = updated_at,
                 CASE WHEN encrypted_password = '{PASSWORD}' THEN 'fixture'
                      WHEN encrypted_password ~ '^\\$2a\\$12\\$[./A-Za-z0-9]{{53}}$' THEN 'bcrypt-12' ELSE encrypted_password END,
                 remember_created_at IS NULL, credit_balance
          FROM users WHERE email LIKE '%@{DOMAIN}' ORDER BY email\n"
            ),
        )?,
    );
    out.push("codes:".into());
    // The code's lifetime, not `expires_at > now()`: a slow replay outlives a 10-minute code.
    let codes = psql(
        &db,
        &format!(
            "SELECT email, otp_code, failed_attempts, verified,
                    round(extract(epoch FROM expires_at - created_at)), created_at = updated_at
             FROM otp_verifications WHERE email LIKE '%@{DOMAIN}' ORDER BY email, created_at\n"
        ),
    )?;
    for line in lines(&codes) {
        let mut fields: Vec<String> = split_fields(line).into_iter().map(String::from).collect();
        if let Some(code) = fields.get_mut(1) {
            let known = CODES.iter().any(|(_, fixture, _, _)| fixture == code);
            if !known {
                *code = if code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit()) {
                    "new-6-digit".into()
                } else {
                    format!("bad:{code}")
                };
            }
        }
        out.push(format!("  {}", fields.join("|")));
    }
    out.push("rate limits:".into());
    // No "live": an entry lives 10 minutes, and a slow replay reaches the later cases after that.
    for limit in rate_limits(RATE_LIMITS)? {
        out.push(limit.line(&limit.ttl_within(now, 600)));
    }
    out.push("jobs:".into());
    let emails: HashMap<i64, String> = lines(&psql(
        &db,
        &format!("SELECT id, email FROM otp_verifications WHERE email LIKE '%@{DOMAIN}'"),
    )?)
    .filter_map(|line| {
        let (id, email) = line.split_once('|')?;
        Some((id.parse().ok()?, email.to_string()))
    })
    .collect();
    let mut redis = Redis::open()?;
    for raw in redis.lrange("queue:default")? {
        let job = parse_job_strict(&raw)?;
        if dig(&job, &[Key::Name("wrapped")]).as_str() != Some("SendOtpEmailJob") {
            continue;
        }
        let argument = dig(
            &job,
            &[
                Key::Name("args"),
                Key::Index(0),
                Key::Name("arguments"),
                Key::Index(0),
            ],
        );
        if super::as_integer(argument).is_some_and(|id| emails.contains_key(&id)) {
            out.push(format!("  {}", describe(&job, &emails)));
        }
    }
    let queues = redis.smembers("queues")?;
    out.push(format!(
        "  queues: {}",
        queues.iter().any(|q| q == "default")
    ));
    Ok(out)
}

/// A job as Rails' worker reads it, minus what is random (ids, times, trace ids), with checks
/// on those.
fn describe(job: &Value, emails: &HashMap<i64, String>) -> String {
    let data = dig(job, &[Key::Name("args"), Key::Index(0)]);
    let arguments = dig(data, &[Key::Name("arguments")]);
    let email = super::as_integer(dig(arguments, &[Key::Index(0)]))
        .and_then(|id| emails.get(&id).cloned())
        .unwrap_or_default();
    checks(&[
        ("keys", keys(job)),
        ("job_keys", keys(data)),
        ("email", email),
        (
            "arguments",
            arguments.as_array().map_or(0, Vec::len).to_string(),
        ),
        ("locale", interpolate(dig(data, &[Key::Name("locale")]))),
        ("fixed", active_job_fixed(job, data)),
        ("jid", jid_ok(job).to_string()),
        (
            "job_id",
            job_id_ok(dig(data, &[Key::Name("job_id")])).to_string(),
        ),
        ("times", times_ok(job).to_string()),
        ("iso", iso_ok(data, job).to_string()),
        ("trace", trace_check(job)),
    ])
}
