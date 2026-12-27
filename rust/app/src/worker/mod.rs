//! `seera worker`: a Sidekiq-compatible worker for the job classes ported to Rust (`jobs.rs`),
//! beside Rails' Sidekiq, never instead of it. See rust/README.md, Worker.
//!
//! - Handoff (`routing`): a job of a class Rust owns is pushed to `rust_<queue>` by Rails' client
//!   middleware and by the front door. This worker reads only those queues (`BRPOP`, as Sidekiq's
//!   basic fetch, 2 s at a time, `SIDEKIQ_CONCURRENCY` fetchers, default 5); Rails' Sidekiq never
//!   reads them. A job it pops but cannot run (its switch now `original`, a class not ported,
//!   arguments it does not read, SES settings it cannot read) goes back to its own queue, untouched
//!   but for `queue`, before anything is done, and Rails' Sidekiq runs it.
//! - Running: an ActiveJob payload (`Sidekiq::ActiveJob::Wrapper`) runs `wrapped` with
//!   `args[0]["arguments"]`. `stat:processed` (and `stat:failed` on an error) are counted as
//!   Sidekiq counts them, with the day's keys.
//! - Failure, as `Sidekiq::JobRetry#process_retry`: `error_message`, `error_class`, `failed_at`
//!   or `retried_at`, `retry_count`; under the limit (`retry: true` is config/sidekiq.yml's
//!   `max_retries`, 3; a number is that number) the job goes to the `retry` set at
//!   `now + count**4 + 15 + rand(10 * (count + 1))` with its `rust_` queue; past it, to the `dead`
//!   set (trimmed to 6 months and 10 000 jobs) and `DeadJobReporter` tells Sentry, as Rails' death
//!   handler does. `retry: false` drops it. Rails' poller moves a due retry or scheduled job back
//!   through its middleware (so the switch decides again); this worker moves due `rust_` jobs of
//!   the `retry` and `schedule` sets itself too, every 5 s, with the same pop-by-score.
//! - Stop (SIGTERM, SIGINT): no new jobs; a job still running 8 s later is pushed back to its queue
//!   (`RPUSH`, Sidekiq's `bulk_requeue`) and Rails' or this worker picks it up again.
//!
//! What differs from Sidekiq: no process heartbeat (the Sidekiq page lists no Rust process), no
//! Sentry transaction or error event for a failure that is retried (failures are logged; a job
//! that dies gets `DeadJobReporter`'s event, and `SloCheckJob` still counts it), and
//! `error_class` names the Rust failure as the Ruby exception it stands for
//! (`Aws::SES::Errors::<Code>`, `PG::Error`) without a backtrace.

pub mod routing;

mod analysis;
pub(crate) mod apply;
mod bedrock;
pub(crate) mod builder_pdf;
pub(crate) mod coach;
mod cron;
mod email;
pub(crate) mod generation;
mod imports;
mod jobs;
mod ses;
mod slo_check;
mod sweeper;
mod translation;

/// The prompts the jobs read from `crate::ported`, from the Ruby files under `root`.
#[cfg(test)]
pub fn ported_from_ruby(
    root: &std::path::Path,
) -> Result<Vec<(&'static str, serde_json::Value)>, String> {
    Ok(vec![
        (
            "cv_import_prompts",
            imports::Import::Cv.read_ruby(root)?.to_json(),
        ),
        (
            "linkedin_import_prompts",
            imports::Import::Linkedin.read_ruby(root)?.to_json(),
        ),
        (
            "translation_prompts",
            translation::TranslationPrompts::from_ruby(root)?.to_json(),
        ),
        (
            "analysis_prompts",
            analysis::AnalysisPrompts::from_ruby(root)?.to_json(),
        ),
        (
            "generation_prompts",
            generation::GenerationPrompts::from_ruby(root)?.to_json(),
        ),
    ])
}

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use redis::AsyncCommands;
use redis::aio::MultiplexedConnection;
use serde_json::Value;
use tokio::sync::watch;

use crate::effects::pg::Databases;
use crate::headers::civil_from_days;
use jobs::{Jobs, RetryIn};

/// The queues of config/sidekiq.yml, heaviest weight first; the worker reads `rust_` + each.
pub const QUEUES: &[&str] = &[
    "apply_browser",
    "cv_builder",
    "pdf_generation",
    "coach",
    "ai_translations",
    "mailers",
    "default",
];
/// config/sidekiq.yml `:max_retries:`.
const MAX_RETRIES: i64 = 3;
/// Sidekiq's `dead_timeout_in_seconds` and `dead_max_jobs`.
const DEAD_TIMEOUT: f64 = 180.0 * 24.0 * 60.0 * 60.0;
const DEAD_MAX_JOBS: i64 = 10_000;
/// Sidekiq's `STATS_TTL`.
const STATS_TTL: i64 = 5 * 365 * 24 * 60 * 60;
/// How long running jobs have after SIGTERM (under `docker stop`'s 10 s).
const STOP_BUDGET: Duration = Duration::from_secs(8);
const FETCH_TIMEOUT_SECS: u64 = 2;
const POLL_EVERY: Duration = Duration::from_secs(5);

/// A job's outcome when it did not raise.
#[derive(Debug)]
pub enum Outcome {
    Done,
    /// Nothing done: the job goes back to its own queue for Rails, with why.
    Rails(String),
}

/// What a job raised: the Ruby exception class it stands for and its message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub class: String,
    pub message: String,
}

impl Failure {
    pub fn new(class: &str, message: impl Into<String>) -> Self {
        Self {
            class: class.to_string(),
            message: message.into(),
        }
    }

    pub fn pg(error: sqlx::Error) -> Self {
        Self::new("PG::Error", error.to_string())
    }
}

struct Worker {
    jobs: Jobs,
    redis: redis::Client,
}

/// `seera worker`: runs until SIGTERM or SIGINT. Exit status 1 when it cannot start.
pub async fn run() -> std::process::ExitCode {
    let env = |name: &str| std::env::var(name).ok();
    if !routing::enabled(&env) {
        eprintln!("worker: SEERA_RUST_WORKER is not on; nothing is routed here, exiting");
        return std::process::ExitCode::from(1);
    }
    let root = env("SEERA_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(crate::original::ROOT));
    let url = env("REDIS_URL").unwrap_or_else(|| "redis://localhost:6379/0".into());
    let redis = match redis::Client::open(url.as_str()) {
        Ok(client) => client,
        Err(e) => {
            eprintln!("worker: REDIS_URL: {e}");
            return std::process::ExitCode::from(1);
        }
    };
    let databases = Databases::from_env();
    let jobs = Jobs::load(
        &root,
        databases.primary().clone(),
        databases.cache().clone(),
        databases.cable().clone(),
        redis.clone(),
        &env,
    );
    for class in routing::CLASSES {
        let switch = routing::switch(class);
        let state = if !routing::rust_owns(class, &env) {
            "original (Rails)".to_string()
        } else {
            match jobs.ready(class) {
                Ok(()) => "on (Rust)".to_string(),
                Err(why) => format!("off: {why}; its jobs go back to Rails"),
            }
        };
        eprintln!("worker: {switch} {state}");
    }
    let worker = Arc::new(Worker { jobs, redis });
    let concurrency: usize = env("SIDEKIQ_CONCURRENCY")
        .and_then(|n| n.parse().ok())
        .filter(|n| *n > 0)
        .unwrap_or(5);
    let (stop_tx, stop_rx) = watch::channel(false);
    let mut tasks = Vec::new();
    for _ in 0..concurrency {
        tasks.push(tokio::spawn(fetcher(worker.clone(), stop_rx.clone())));
    }
    tasks.push(tokio::spawn(poller(worker.clone(), stop_rx.clone())));
    if cron::enabled(&env) {
        tasks.push(tokio::spawn(cron::scheduler(
            worker.redis.clone(),
            stop_rx.clone(),
        )));
        eprintln!("worker: SEERA_RUST_CRON on: this worker schedules config/schedule.yml's jobs");
    } else {
        eprintln!("worker: SEERA_RUST_CRON off: sidekiq-cron in Rails schedules");
    }
    eprintln!(
        "worker: reading {} with {concurrency} fetchers",
        QUEUES
            .iter()
            .map(|q| format!("{}{q}", routing::PREFIX))
            .collect::<Vec<_>>()
            .join(", ")
    );
    crate::original::shutdown_signal().await;
    eprintln!("worker: stopping");
    let _ = stop_tx.send(true);
    for task in tasks {
        let _ = task.await;
    }
    std::process::ExitCode::SUCCESS
}

/// The class each `rust_` queue key stands for, in BRPOP order.
fn queue_keys() -> Vec<String> {
    QUEUES
        .iter()
        .map(|q| format!("queue:{}{q}", routing::PREFIX))
        .collect()
}

async fn connect(client: &redis::Client) -> Option<MultiplexedConnection> {
    let config = redis::AsyncConnectionConfig::new()
        .set_connection_timeout(Duration::from_secs(5))
        .set_response_timeout(Duration::from_secs(FETCH_TIMEOUT_SECS + 8));
    match client
        .get_multiplexed_async_connection_with_config(&config)
        .await
    {
        Ok(con) => Some(con),
        Err(e) => {
            eprintln!("worker: Redis: {e}");
            None
        }
    }
}

async fn fetcher(worker: Arc<Worker>, stop: watch::Receiver<bool>) {
    let keys = queue_keys();
    let mut con = None;
    while !*stop.borrow() {
        if con.is_none() {
            con = connect(&worker.redis).await;
            if con.is_none() {
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        }
        let connection = con.as_mut().expect("connected");
        let popped: Result<Option<(String, String)>, _> = redis::cmd("BRPOP")
            .arg(&keys)
            .arg(FETCH_TIMEOUT_SECS)
            .query_async(connection)
            .await;
        let (key, payload) = match popped {
            Ok(Some(popped)) => popped,
            Ok(None) => continue,
            Err(e) => {
                eprintln!("worker: Redis: {e}");
                con = None;
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        let queue = key.strip_prefix("queue:").unwrap_or(&key).to_string();
        let mut stopping = stop.clone();
        let deadline = async move {
            let _ = stopping.wait_for(|stop| *stop).await;
            tokio::time::sleep(STOP_BUDGET).await;
        };
        tokio::select! {
            () = worker.process(connection, &queue, &payload) => {}
            () = deadline => {
                // Sidekiq's `bulk_requeue`: the unfinished job goes back to the front of its queue.
                let pushed: Result<i64, _> = connection.rpush(&key, &payload).await;
                eprintln!("worker: stopped with a job running; pushed it back to {queue} ({pushed:?})");
                return;
            }
        }
    }
}

impl Worker {
    /// One popped job, start to end. Errors talking to Redis after the job ran are logged (the
    /// job ran; Sidekiq loses its retry the same way).
    async fn process(&self, con: &mut MultiplexedConnection, queue: &str, payload: &str) {
        let Ok(Value::Object(mut job)) = serde_json::from_str::<Value>(payload) else {
            eprintln!("worker: {queue}: a job that is not JSON; dropped as Sidekiq drops it");
            return;
        };
        let job_value = Value::Object(job.clone());
        let class = routing::job_class(&job_value).unwrap_or("").to_string();
        let jid = job
            .get("jid")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let env = |name: &str| std::env::var(name).ok();
        let arguments = job_arguments(&job, &class);
        let handback = if !routing::rust_owns(&class, &env) {
            Some("its class is not Rust's".to_string())
        } else if let Err(why) = self.jobs.ready(&class) {
            Some(why)
        } else if arguments.is_none() {
            Some("not a payload Rust reads".to_string())
        } else {
            None
        };
        if let Some(why) = handback {
            self.hand_back(con, &mut job, queue, &class, &jid, &why)
                .await;
            return;
        }
        let started = std::time::Instant::now();
        eprintln!("worker: {class} JID-{jid} start");
        let result = self
            .jobs
            .perform(
                &class,
                arguments.as_deref().unwrap_or_default(),
                &apply::Running::from_payload(&job),
            )
            .await;
        match result {
            Ok(Outcome::Done) => {
                eprintln!(
                    "worker: {class} JID-{jid} done: {:.3} sec",
                    started.elapsed().as_secs_f64()
                );
                count_stats(con, false).await;
            }
            Ok(Outcome::Rails(why)) => {
                self.hand_back(con, &mut job, queue, &class, &jid, &why)
                    .await;
            }
            Err(failure) => {
                eprintln!(
                    "worker: {class} JID-{jid} fail: {:.3} sec: {}: {}",
                    started.elapsed().as_secs_f64(),
                    failure.class,
                    failure.message
                );
                count_stats(con, true).await;
                let now = SystemTime::now();
                let mut jitter = [0u8; 4];
                getrandom::fill(&mut jitter).expect("the system's random numbers");
                let mut rand = [0u8; 4];
                getrandom::fill(&mut rand).expect("the system's random numbers");
                let rand = u32::from_le_bytes(rand);
                let decision = retry_decision(
                    &mut job,
                    queue,
                    &failure,
                    now,
                    u32::from_le_bytes(jitter),
                    |count| self.jobs.retry_in(&class, count, &failure, rand),
                );
                if decision == Decision::Dead {
                    let arguments = arguments.as_deref().unwrap_or_default();
                    self.jobs
                        .retries_exhausted(&class, arguments, &failure)
                        .await;
                    self.jobs.dead_job(&job, &failure);
                }
                let payload = Value::Object(job).to_string();
                let written: Result<(), redis::RedisError> = match decision {
                    Decision::Retry(at) => con.zadd("retry", payload, at.to_string()).await,
                    Decision::Dead => {
                        eprintln!("worker: Adding dead {class} job {jid}");
                        let now = unix_seconds(now);
                        redis::pipe()
                            .atomic()
                            .zadd("dead", payload, now.to_string())
                            .ignore()
                            .zrembyscore("dead", "-inf", now - DEAD_TIMEOUT)
                            .ignore()
                            .zremrangebyrank("dead", 0, (-DEAD_MAX_JOBS) as isize)
                            .ignore()
                            .query_async(con)
                            .await
                    }
                    Decision::Drop => Ok(()),
                };
                if let Err(e) = written {
                    eprintln!("worker: {class} JID-{jid}: Redis lost the failed job: {e}");
                }
            }
        }
    }

    /// The job back to its own queue for Rails' Sidekiq, as it came but for `queue`.
    async fn hand_back(
        &self,
        con: &mut MultiplexedConnection,
        job: &mut serde_json::Map<String, Value>,
        queue: &str,
        class: &str,
        jid: &str,
        why: &str,
    ) {
        let base = queue
            .strip_prefix(routing::PREFIX)
            .unwrap_or(queue)
            .to_string();
        job.insert("queue".into(), Value::from(base.as_str()));
        let payload = Value::Object(job.clone()).to_string();
        let pushed: Result<(), redis::RedisError> = redis::pipe()
            .sadd("queues", &base)
            .ignore()
            .lpush(format!("queue:{base}"), payload)
            .ignore()
            .query_async(con)
            .await;
        match pushed {
            Ok(()) => eprintln!("worker: {class} JID-{jid} back to {base} for Rails: {why}"),
            Err(e) => eprintln!("worker: {class} JID-{jid}: could not hand it back: {e}"),
        }
    }
}

/// The arguments `perform` gets: an ActiveJob wrapper's `args[0]["arguments"]`, or the `args` of
/// a plain `Sidekiq::Job` class Rust runs (`routing::NATIVE`).
fn job_arguments(job: &serde_json::Map<String, Value>, class: &str) -> Option<Vec<Value>> {
    if routing::NATIVE.contains(&class) && job.get("class").and_then(Value::as_str) == Some(class) {
        return job.get("args")?.as_array().cloned();
    }
    active_job_arguments(job)
}

/// `args[0]["arguments"]` of an ActiveJob wrapper payload.
fn active_job_arguments(job: &serde_json::Map<String, Value>) -> Option<Vec<Value>> {
    if job.get("class").and_then(Value::as_str) != Some("Sidekiq::ActiveJob::Wrapper") {
        return None;
    }
    let args = job.get("args")?.as_array()?;
    let [active_job] = args.as_slice() else {
        return None;
    };
    active_job.get("arguments")?.as_array().cloned()
}

#[derive(Debug, PartialEq)]
enum Decision {
    /// To the `retry` set at this time (seconds since the epoch).
    Retry(f64),
    Dead,
    Drop,
}

/// `Sidekiq::JobRetry#process_retry` on the job: its fields updated, and where it goes. `jitter`
/// is a random number (`rand(10 * (count + 1))` is `jitter % (10 * (count + 1))`); `retry_in`
/// is the class's `sidekiq_retry_in` for the count (`Default`, or not positive: `count**4 + 15`;
/// `Kill`: the dead set at once, as past the last retry).
fn retry_decision(
    job: &mut serde_json::Map<String, Value>,
    queue: &str,
    failure: &Failure,
    now: SystemTime,
    jitter: u32,
    retry_in: impl FnOnce(i64) -> RetryIn,
) -> Decision {
    let max = match job.get("retry") {
        Some(Value::Bool(false)) => return Decision::Drop,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(MAX_RETRIES),
        _ => MAX_RETRIES,
    };
    let queue = job
        .get("retry_queue")
        .and_then(Value::as_str)
        .unwrap_or(queue)
        .to_string();
    job.insert("queue".into(), Value::from(queue));
    job.insert(
        "error_message".into(),
        Value::from(failure.message.as_str()),
    );
    job.insert("error_class".into(), Value::from(failure.class.as_str()));
    let now_ms = u64::try_from(
        now.duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX);
    let count = match job.get("retry_count").and_then(Value::as_i64) {
        Some(previous) => {
            job.insert("retried_at".into(), Value::from(now_ms));
            previous + 1
        }
        None => {
            job.insert("failed_at".into(), Value::from(now_ms));
            0
        }
    };
    job.insert("retry_count".into(), Value::from(count));
    if count >= max {
        return Decision::Dead;
    }
    let delay = match retry_in(count) {
        RetryIn::Kill => return Decision::Dead,
        RetryIn::Seconds(delay) if delay > 0 => delay,
        _ => count.pow(4) + 15,
    };
    let spread = u32::try_from(10 * (count + 1)).unwrap_or(u32::MAX);
    let jitter = i64::from(jitter % spread);
    Decision::Retry(unix_seconds(now) + (delay + jitter) as f64)
}

fn unix_seconds(time: SystemTime) -> f64 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

/// Sidekiq's `stat:processed` (every job) and `stat:failed` (a raised one), with the day's keys.
async fn count_stats(con: &mut MultiplexedConnection, failed: bool) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let (year, month, day) = civil_from_days(secs.div_euclid(86_400));
    let date = format!("{year:04}-{month:02}-{day:02}");
    let mut pipe = redis::pipe();
    let mut names = vec!["processed"];
    if failed {
        names.push("failed");
    }
    for name in names {
        pipe.incr(format!("stat:{name}"), 1).ignore();
        pipe.incr(format!("stat:{name}:{date}"), 1).ignore();
        pipe.expire(format!("stat:{name}:{date}"), STATS_TTL)
            .ignore();
    }
    let counted: Result<(), redis::RedisError> = pipe.query_async(con).await;
    if let Err(e) = counted {
        eprintln!("worker: Redis stats: {e}");
    }
}

/// Moves due `rust_` jobs from the `retry` and `schedule` sets back to their queue, as Sidekiq's
/// poller does (`zpopbyscore` one at a time, then the push), every `POLL_EVERY`. Rails' poller
/// does the same for every job; `ZREM` decides which of the two moves one.
async fn poller(worker: Arc<Worker>, mut stop: watch::Receiver<bool>) {
    let mut con = None;
    loop {
        tokio::select! {
            () = tokio::time::sleep(POLL_EVERY) => {}
            _ = stop.wait_for(|stop| *stop) => return,
        }
        if con.is_none() {
            con = connect(&worker.redis).await;
        }
        let Some(connection) = con.as_mut() else {
            continue;
        };
        for set in ["retry", "schedule"] {
            if let Err(e) = move_due(connection, set).await {
                eprintln!("worker: {set} poller: {e}");
                con = None;
                break;
            }
        }
    }
}

async fn move_due(con: &mut MultiplexedConnection, set: &str) -> Result<(), redis::RedisError> {
    let now = unix_seconds(SystemTime::now()).to_string();
    let due: Vec<String> = redis::cmd("ZRANGE")
        .arg(set)
        .arg("-inf")
        .arg(&now)
        .arg("BYSCORE")
        .arg("LIMIT")
        .arg(0)
        .arg(100)
        .query_async(con)
        .await?;
    let env = |name: &str| std::env::var(name).ok();
    for payload in due {
        let Ok(Value::Object(mut job)) = serde_json::from_str::<Value>(&payload) else {
            continue;
        };
        let Some(queue) = job.get("queue").and_then(Value::as_str).map(str::to_string) else {
            continue;
        };
        if !queue.starts_with(routing::PREFIX) {
            continue;
        }
        let removed: i64 = con.zrem(set, &payload).await?;
        if removed != 1 {
            continue;
        }
        let class = routing::job_class(&Value::Object(job.clone()))
            .unwrap_or("")
            .to_string();
        let queue = routing::queue_for(&class, &queue, &env);
        job.insert("queue".into(), Value::from(queue.as_str()));
        let millis = u64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
        )
        .unwrap_or(u64::MAX);
        job.insert("enqueued_at".into(), Value::from(millis));
        redis::pipe()
            .sadd("queues", &queue)
            .ignore()
            .lpush(format!("queue:{queue}"), Value::Object(job).to_string())
            .ignore()
            .query_async::<()>(con)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job() -> serde_json::Map<String, Value> {
        serde_json::from_str(
            r#"{"retry":true,"queue":"rust_default","wrapped":"SendOtpEmailJob","args":[{"job_class":"SendOtpEmailJob","arguments":[7]}],"class":"Sidekiq::ActiveJob::Wrapper","jid":"abc"}"#,
        )
        .unwrap()
    }

    #[test]
    fn retries_in_the_class_delay() {
        let now = UNIX_EPOCH + Duration::from_secs(1_000_000);
        let failure = Failure::new("RuntimeError", "x");
        let mut job = job();
        let first = retry_decision(&mut job, "rust_default", &failure, now, 3, |count| {
            RetryIn::Seconds(10 * (count + 1))
        });
        assert_eq!(first, Decision::Retry(1_000_000.0 + 10.0 + 3.0));
        let second = retry_decision(&mut job, "rust_default", &failure, now, 3, |_| {
            RetryIn::Seconds(0)
        });
        assert_eq!(second, Decision::Retry(1_000_000.0 + 16.0 + 3.0));
    }

    #[test]
    fn reads_plain_sidekiq_arguments_of_native_classes() {
        let native: serde_json::Map<String, Value> = serde_json::from_str(
            r#"{"class":"CvImportJob","args":[7,"key"],"queue":"rust_default","jid":"j"}"#,
        )
        .unwrap();
        assert_eq!(
            job_arguments(&native, "CvImportJob"),
            Some(vec![Value::from(7), Value::from("key")])
        );
        assert_eq!(job_arguments(&native, "SendOtpEmailJob"), None);
    }

    #[test]
    fn reads_active_job_arguments() {
        assert_eq!(active_job_arguments(&job()), Some(vec![Value::from(7)]));
        let mut native = job();
        native.insert("class".into(), Value::from("CvAnalysisJob"));
        assert_eq!(active_job_arguments(&native), None);
    }

    #[test]
    fn retries_as_sidekiq_does() {
        let now = UNIX_EPOCH + Duration::from_secs(1_000_000);
        let failure = Failure::new("Aws::SES::Errors::Throttling", "slow down");
        let mut job = job();
        // First failure: retry_count 0, failed_at, 15 s + rand(10).
        let first = retry_decision(&mut job, "rust_default", &failure, now, 13, |_| {
            RetryIn::Default
        });
        assert_eq!(first, Decision::Retry(1_000_000.0 + 15.0 + 3.0));
        assert_eq!(job["retry_count"], 0);
        assert_eq!(job["failed_at"], 1_000_000_000u64);
        assert_eq!(job["error_class"], "Aws::SES::Errors::Throttling");
        assert_eq!(job["error_message"], "slow down");
        assert_eq!(job["queue"], "rust_default");
        // Then 1**4 + 15 + rand(20), 2**4 + 15 + rand(30), then dead (max_retries 3).
        let second = retry_decision(&mut job, "rust_default", &failure, now, 25, |_| {
            RetryIn::Default
        });
        assert_eq!(second, Decision::Retry(1_000_000.0 + 16.0 + 5.0));
        assert_eq!(job["retry_count"], 1);
        assert_eq!(job["retried_at"], 1_000_000_000u64);
        let third = retry_decision(&mut job, "rust_default", &failure, now, 0, |_| {
            RetryIn::Default
        });
        assert_eq!(third, Decision::Retry(1_000_000.0 + 31.0));
        assert_eq!(
            retry_decision(&mut job, "rust_default", &failure, now, 0, |_| {
                RetryIn::Default
            }),
            Decision::Dead
        );
        assert_eq!(job["retry_count"], 3);
        let mut once = self::job();
        once.insert("retry".into(), Value::from(0));
        assert_eq!(
            retry_decision(&mut once, "rust_default", &failure, now, 0, |_| {
                RetryIn::Default
            }),
            Decision::Dead
        );
        // `:kill` (CvGeneratorJob's non-retryable errors): dead at the first failure.
        let mut killed = self::job();
        assert_eq!(
            retry_decision(&mut killed, "rust_default", &failure, now, 0, |_| {
                RetryIn::Kill
            }),
            Decision::Dead
        );
        assert_eq!(killed["retry_count"], 0);
        let mut never = self::job();
        never.insert("retry".into(), Value::from(false));
        assert_eq!(
            retry_decision(&mut never, "rust_default", &failure, now, 0, |_| {
                RetryIn::Default
            }),
            Decision::Drop
        );
    }

    /// config/sidekiq.yml's queues and `max_retries`, as the constants say.
    #[test]
    fn reads_sidekiq_yml_as_the_constants_say() {
        let yml = include_str!("../../../../config/sidekiq.yml");
        let mut queues: Vec<(i64, &str)> = yml
            .lines()
            .filter_map(|line| {
                let item = line.trim().strip_prefix("- [")?.strip_suffix(']')?;
                let (name, weight) = item.split_once(',')?;
                Some((weight.trim().parse().ok()?, name.trim()))
            })
            .collect();
        queues.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
        let mut ours: Vec<&str> = QUEUES.to_vec();
        ours.sort();
        let mut theirs: Vec<&str> = queues.iter().map(|(_, name)| *name).collect();
        theirs.sort();
        assert_eq!(ours, theirs);
        assert!(yml.contains(&format!(":max_retries: {MAX_RETRIES}\n")));
    }
}
