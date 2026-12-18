//! The admin's email load test (`/admin/email_load_test`, packs/admin/app/jobs and
//! packs/admin/app/services/batch_email_service.rb), as Ruby runs it:
//!
//! - `EmailLoadTestJob#perform(total_users, batch_size, email_type)`: `create_test_users_if_needed`,
//!   then `User.limit(total_users).find_in_batches(batch_size:)`, one
//!   `BatchEmailService.perform_async(email_data, email_type)` per batch (half a second apart).
//! - `BatchEmailService#perform(user_emails, email_type = "otp", options = {})` (a plain
//!   `Sidekiq::Job` on `mailers`, `retry: 3`): each entry sent in chunks of `EMAIL_CHUNK_SIZE`
//!   (default 50), `EMAIL_CHUNK_DELAY` (default 0.1 s) apart. The entries come through Sidekiq's
//!   JSON, so their keys are strings and `email_data[:email]` is nil: every send fails before SES
//!   is asked (aws-sdk's parameter check for `otp` and `notification`, `nil.split` for
//!   `welcome`), is logged and counted. Nothing is sent, as in Rails.
//! - `SimultaneousEmailLoadTestJob#perform(total_users, email_type)`: `create_test_users_if_needed`,
//!   then `SeeraEmail.<type>` sent through SES to each of `User.limit(total_users)`, 50 at a time
//!   (`Parallel.map(in_threads: 50)`) in chunks of 1000, a tenth of a second apart; a failed send
//!   is logged (without the address) and counted.
//!
//! `create_test_users_if_needed` calls `User.create!(email:)` with neither a name nor a password
//! whenever fewer users than asked have `test` in their address: the first one fails validation
//! (`ActiveRecord::RecordInvalid`) and the job fails, as in Rails (Sidekiq retries it).
//!
//! What differs: the results each job writes with `Rails.cache.write` (`load_test_results_*`,
//! `simultaneous_load_test_results_*`, `batch_email_results_*`: Marshal'd hashes nothing reads;
//! the admin page reads another key) are not written; the logs carry the same counts.

use std::time::{Duration, Instant};

use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use serde_json::{Map, Value, json};

use super::super::email::{self, Email};
use super::super::ses::Ses;
use super::super::{Failure, Outcome, apply::Running, routing};
use super::Jobs;
use crate::effects::sidekiq::NativeJob;

/// `BatchEmailService`'s `sidekiq_options` over Sidekiq's defaults (`retry`, `queue`), in the
/// order `get_sidekiq_options` merges them.
const BATCH_CLASS: &str = "BatchEmailService";
const BATCH_QUEUE: &str = "mailers";

/// `SimultaneousEmailLoadTestJob`'s `chunk_size` and `in_threads:`.
const SIMULTANEOUS_CHUNK: usize = 1000;
const SIMULTANEOUS_THREADS: usize = 50;

/// What `create_test_users_if_needed` leaves: `Err` is the `User.create!` that fails.
async fn create_test_users_if_needed(jobs: &Jobs, total_users: i64) -> Result<(), Failure> {
    let (current,): (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM \"users\" WHERE (email LIKE '%test%')")
            .fetch_one(&jobs.db)
            .await
            .map_err(Failure::pg)?;
    if current >= total_users {
        return Ok(());
    }
    eprintln!("worker: Creating {} test users", total_users - current);
    // The first `User.create!(email: "test_user_<n>@example.com")`: Devise's `validatable`
    // (uniqueness, then the password), then the model's name checks.
    let address = format!("test_user_{}@example.com", current + 1);
    let (taken,): (bool,) =
        sqlx::query_as("SELECT EXISTS (SELECT 1 FROM \"users\" WHERE \"users\".\"email\" = $1)")
            .bind(&address)
            .fetch_one(&jobs.db)
            .await
            .map_err(Failure::pg)?;
    Err(Failure::new(
        "ActiveRecord::RecordInvalid",
        record_invalid(taken),
    ))
}

/// `ActiveRecord::RecordInvalid#message` for a user with only an email.
fn record_invalid(taken: bool) -> String {
    let mut errors = Vec::new();
    if taken {
        errors.push("Email has already been taken");
    }
    errors.extend([
        "Password can't be blank",
        "Name can't be blank",
        "Name is too short (minimum is 2 characters)",
    ]);
    format!("Validation failed: {}", errors.join(", "))
}

/// `rand(100000..999999).to_s`.
fn otp_code() -> String {
    let mut bytes = [0u8; 4];
    getrandom::fill(&mut bytes).expect("the system's random numbers");
    (100_000 + u32::from_le_bytes(bytes) % 900_000).to_string()
}

/// `email.split("@").first`: Ruby's `split` drops trailing empty parts (`""` has none).
fn local_part(address: &str) -> Option<&str> {
    let parts: Vec<&str> = address.split('@').collect();
    let kept = parts.iter().rposition(|part| !part.is_empty())?;
    parts[..=kept].first().copied()
}

/// `Float#round(2).to_s`, as the logs print it.
fn round2(value: f64) -> String {
    if value.is_nan() {
        return "NaN".into();
    }
    if value.is_infinite() {
        return if value > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    format!("{:?}", (value * 100.0).round() / 100.0)
}

/// `String#to_f`: the leading decimal number (sign, digits, fraction, exponent), else 0.0.
fn ruby_to_f(text: &str) -> f64 {
    let bytes = text.trim_start().as_bytes();
    let digits = |from: usize| {
        from + bytes[from..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count()
    };
    let mut end = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
    let whole = digits(end);
    if whole == end {
        return 0.0;
    }
    end = whole;
    if bytes.get(end) == Some(&b'.') && digits(end + 1) > end + 1 {
        end = digits(end + 1);
    }
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(bytes.get(end + 1), Some(b'+' | b'-')));
        let exponent = digits(end + 1 + sign);
        if exponent > end + 1 + sign {
            end = exponent;
        }
    }
    std::str::from_utf8(&bytes[..end])
        .ok()
        .and_then(|number| number.parse().ok())
        .unwrap_or(0.0)
}

/// A whole number argument as Ruby would use it (`Integer`); `None` for anything else.
fn integer(value: &Value) -> Option<i64> {
    value.as_i64()
}

impl Jobs {
    /// `EmailLoadTestJob#perform(total_users, batch_size, email_type)`.
    pub(super) async fn email_load_test(
        &self,
        arguments: &[Value],
        running: &Running,
    ) -> Result<Outcome, Failure> {
        let [total, batch, email_type] = arguments else {
            return Ok(Outcome::Rails("arguments Rust does not read".into()));
        };
        let (Some(total_users), Some(batch_size), Some(email_type)) =
            (integer(total), integer(batch), email_type.as_str())
        else {
            return Ok(Outcome::Rails("arguments Rust does not read".into()));
        };
        if total_users < 0 || batch_size <= 0 {
            return Ok(Outcome::Rails("a limit or batch size Ruby rejects".into()));
        }
        eprintln!(
            "worker: Starting email load test: {total_users} users, batch size: {batch_size}, type: {email_type}"
        );
        let started = Instant::now();
        create_test_users_if_needed(self, total_users).await?;
        // `find_in_batches` with the relation's limit: by id, `batch_size` at a time.
        let users: Vec<(String,)> = sqlx::query_as(
            "SELECT \"users\".\"email\" FROM \"users\" ORDER BY \"users\".\"id\" ASC LIMIT $1",
        )
        .bind(total_users)
        .fetch_all(&self.db)
        .await
        .map_err(Failure::pg)?;
        let size = usize::try_from(batch_size).unwrap_or(usize::MAX);
        let batches = total_users / batch_size;
        let (mut successful, mut failed) = (0i64, 0i64);
        for (index, batch) in users.chunks(size).enumerate() {
            let index = i64::try_from(index).unwrap_or(i64::MAX);
            let batch_started = Instant::now();
            let count = i64::try_from(batch.len()).unwrap_or(i64::MAX);
            eprintln!(
                "worker: Processing batch {}/{batches} ({count} users)",
                index + 1
            );
            let email_data: Vec<Value> = batch
                .iter()
                .map(|(address,)| {
                    json!({
                        "email": address,
                        "name": local_part(address),
                        "otp_code": otp_code(),
                    })
                })
                .collect();
            let options = [
                ("retry", Value::from(3)),
                ("queue", Value::from(BATCH_QUEUE)),
                ("backtrace", Value::Bool(true)),
            ];
            let job = NativeJob {
                class: BATCH_CLASS,
                options: &options,
                args: vec![Value::Array(email_data), Value::from(email_type)],
            };
            let env = |name: &str| std::env::var(name).ok();
            let queue = routing::queue_for(BATCH_CLASS, job.queue(), &env);
            let payload = job.payload(Map::new(), std::time::SystemTime::now());
            match self.push(&queue, payload, None).await {
                Ok(()) => {
                    successful += count;
                    eprintln!("worker: Enqueued batch {} for processing", index + 1);
                }
                Err(failure) => {
                    eprintln!(
                        "worker: Failed to enqueue batch {}: {}",
                        index + 1,
                        failure.message
                    );
                    failed += count;
                }
            }
            eprintln!(
                "worker: Batch {} processed in {}s",
                index + 1,
                round2(batch_started.elapsed().as_secs_f64())
            );
            if index != batches - 1 {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
        let duration = started.elapsed().as_secs_f64();
        eprintln!(
            "worker: Load test completed (job {}): {}s, {successful} enqueued, {failed} failed, success rate {}%",
            running
                .active_job
                .get("job_id")
                .and_then(Value::as_str)
                .unwrap_or(""),
            round2(duration),
            round2(successful as f64 / total_users as f64 * 100.0)
        );
        Ok(Outcome::Done)
    }

    /// `BatchEmailService#perform(user_emails, email_type = "otp", options = {})`.
    pub(super) async fn batch_email_service(
        &self,
        arguments: &[Value],
        running: &Running,
    ) -> Result<Outcome, Failure> {
        let (entries, email_type) = match arguments {
            [Value::Array(entries)] => (entries, "otp"),
            [Value::Array(entries), Value::String(kind)]
            | [Value::Array(entries), Value::String(kind), Value::Object(_)] => {
                (entries, kind.as_str())
            }
            _ => return Ok(Outcome::Rails("arguments Rust does not read".into())),
        };
        let env = |name: &str| std::env::var(name).ok();
        let chunk_size =
            env("EMAIL_CHUNK_SIZE").map_or(50, |v| super::super::bedrock::ruby_to_i(&v));
        let delay = env("EMAIL_CHUNK_DELAY").map_or(0.1, |v| ruby_to_f(&v));
        eprintln!(
            "worker: Starting batch email processing for {} users",
            entries.len()
        );
        if chunk_size <= 0 {
            // `each_slice(0)`.
            return Err(Failure::new("ArgumentError", "invalid slice size"));
        }
        let started = Instant::now();
        // `send_single_email` never succeeds here (see the module's notes).
        let (successful, mut failed) = (0usize, 0usize);
        for chunk in entries.chunks(usize::try_from(chunk_size).unwrap_or(usize::MAX)) {
            let chunk_started = Instant::now();
            for entry in chunk {
                let (class, message) = batch_failure(entry, email_type);
                eprintln!("worker: Failed to send {email_type} email: {class}: {message}");
                failed += 1;
            }
            eprintln!(
                "worker: Processed chunk of {} emails in {}s",
                chunk.len(),
                round2(chunk_started.elapsed().as_secs_f64())
            );
            if delay > 0.0 && delay.is_finite() {
                tokio::time::sleep(Duration::from_secs_f64(delay)).await;
            }
        }
        eprintln!(
            "worker: Batch email processing completed (JID-{}): {}s, {successful} successful, {failed} failed, success rate {}%",
            running.jid,
            round2(started.elapsed().as_secs_f64()),
            round2(successful as f64 / entries.len() as f64 * 100.0)
        );
        Ok(Outcome::Done)
    }

    /// `SimultaneousEmailLoadTestJob#perform(total_users, email_type)`.
    pub(super) async fn simultaneous_email_load_test(
        &self,
        arguments: &[Value],
        running: &Running,
    ) -> Result<Outcome, Failure> {
        let Ok(ses) = &self.ses else {
            return Ok(Outcome::Rails("no SES settings".into()));
        };
        let [total, email_type] = arguments else {
            return Ok(Outcome::Rails("arguments Rust does not read".into()));
        };
        let (Some(total_users), Some(email_type)) = (integer(total), email_type.as_str()) else {
            return Ok(Outcome::Rails("arguments Rust does not read".into()));
        };
        if total_users < 0 {
            return Ok(Outcome::Rails("a limit Ruby rejects".into()));
        }
        eprintln!(
            "worker: Starting SIMULTANEOUS email load test: {total_users} users, type: {email_type}"
        );
        let started = Instant::now();
        create_test_users_if_needed(self, total_users).await?;
        let users: Vec<(String,)> =
            sqlx::query_as("SELECT \"users\".\"email\" FROM \"users\" LIMIT $1")
                .bind(total_users)
                .fetch_all(&self.db)
                .await
                .map_err(Failure::pg)?;
        eprintln!("worker: Processing {} users simultaneously", users.len());
        let (mut successful, mut failed) = (0usize, 0usize);
        for chunk in users.chunks(SIMULTANEOUS_CHUNK) {
            // `Parallel.map(chunk, in_threads: 50)`: at most 50 sends at once.
            let mut addresses = chunk.iter();
            let mut running_sends = FuturesUnordered::new();
            for (address,) in addresses.by_ref().take(SIMULTANEOUS_THREADS) {
                running_sends.push(send_one(ses, address, email_type));
            }
            while let Some(sent) = running_sends.next().await {
                if sent {
                    successful += 1;
                } else {
                    failed += 1;
                }
                if let Some((address,)) = addresses.next() {
                    running_sends.push(send_one(ses, address, email_type));
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let duration = started.elapsed().as_secs_f64();
        eprintln!(
            "worker: SIMULTANEOUS load test completed (job {}): {}s, {successful} sent, {failed} failed, success rate {}%, {} emails per second",
            running
                .active_job
                .get("job_id")
                .and_then(Value::as_str)
                .unwrap_or(""),
            round2(duration),
            round2(successful as f64 / total_users as f64 * 100.0),
            round2(total_users as f64 / duration)
        );
        Ok(Outcome::Done)
    }
}

/// `send_single_email_immediately`: `SeeraEmail.<kind>(...).deliver_to(address)`, `true` when
/// sent. A failure is logged, without the address (Ruby logs it; the worker never logs one).
async fn send_one(ses: &Ses, address: &str, email_type: &str) -> bool {
    let email: Email = match email_type {
        "otp" => email::otp(&otp_code()),
        "welcome" => email::welcome(local_part(address).unwrap_or_default()),
        "notification" => email::notification(),
        _ => {
            eprintln!("worker: Failed to send email: Unknown email type: {email_type}");
            return false;
        }
    };
    match ses.send_email(address, &email).await {
        Ok(_) => true,
        Err(failure) => {
            eprintln!("worker: Failed to send email: {}", failure.message);
            false
        }
    }
}

/// What `send_single_email` raises for one entry of `BatchEmailService`'s JSON arguments: the
/// type is checked first (`ArgumentError`), then `email_data[:...]` reads nil from a hash with
/// string keys, so the address handed to aws-sdk is nil (its parameter check raises) or `nil.split`
/// raises for `welcome`. Entries that are not hashes fail on `[]` itself.
fn batch_failure(entry: &Value, email_type: &str) -> (&'static str, String) {
    if !matches!(email_type, "otp" | "welcome" | "notification") {
        return ("ArgumentError", format!("Unknown email type: {email_type}"));
    }
    match entry {
        Value::Object(_) if email_type == "welcome" => {
            ("NoMethodError", "undefined method `split' for nil".into())
        }
        Value::Object(_) => (
            "ArgumentError",
            "parameter validator found 1 error:\n  - expected params[:destination][:to_addresses][0] to be a String, got value nil (class: NilClass) instead.".into(),
        ),
        Value::Array(_) | Value::String(_) | Value::Number(_) => (
            "TypeError",
            "no implicit conversion of Symbol into Integer".into(),
        ),
        Value::Null => ("NoMethodError", "undefined method `[]' for nil".into()),
        Value::Bool(value) => (
            "NoMethodError",
            format!("undefined method `[]' for {value}"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_validation_errors_as_rails_does() {
        assert_eq!(
            record_invalid(false),
            "Validation failed: Password can't be blank, Name can't be blank, Name is too short (minimum is 2 characters)"
        );
        assert_eq!(
            record_invalid(true),
            "Validation failed: Email has already been taken, Password can't be blank, Name can't be blank, Name is too short (minimum is 2 characters)"
        );
    }

    #[test]
    fn splits_addresses_as_ruby_does() {
        assert_eq!(local_part("someone@example.com"), Some("someone"));
        assert_eq!(local_part("@example.com"), Some(""));
        assert_eq!(local_part("plain"), Some("plain"));
        assert_eq!(local_part(""), None);
    }

    #[test]
    fn rounds_and_reads_numbers_as_ruby_does() {
        assert_eq!(round2(12.3456), "12.35");
        assert_eq!(round2(3.0), "3.0");
        assert_eq!(round2(f64::NAN), "NaN");
        assert_eq!(round2(f64::INFINITY), "Infinity");
        assert_eq!(ruby_to_f("0.25"), 0.25);
        assert_eq!(ruby_to_f(" 2s"), 2.0);
        assert_eq!(ruby_to_f("x"), 0.0);
    }

    #[test]
    fn makes_six_digit_codes() {
        for _ in 0..100 {
            let code = otp_code();
            assert_eq!(code.len(), 6);
            assert!(
                code.parse::<u32>()
                    .is_ok_and(|n| (100_000..=999_999).contains(&n))
            );
        }
    }

    #[test]
    fn every_batch_entry_fails_before_ses() {
        let entry = json!({"email": "a@b.c", "name": "a", "otp_code": "123456"});
        assert_eq!(batch_failure(&entry, "otp").0, "ArgumentError");
        assert_eq!(batch_failure(&entry, "notification").0, "ArgumentError");
        assert_eq!(batch_failure(&entry, "welcome").0, "NoMethodError");
        assert_eq!(
            batch_failure(&entry, "sms"),
            ("ArgumentError", "Unknown email type: sms".to_string())
        );
        assert_eq!(batch_failure(&json!("x"), "otp").0, "TypeError");
    }
}
