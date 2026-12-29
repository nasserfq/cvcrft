//! `SomeJob.perform_later(*arguments)` as this app enqueues it: ActiveJob 8.1 through Sidekiq
//! 8.1's adapter (`Sidekiq::ActiveJob::Wrapper.set(wrapped:, queue:).perform_async(job.serialize)`),
//! sentry-sidekiq's client middleware, then `Sidekiq::Client#atomic_push`: `SADD queues <queue>`
//! and `LPUSH queue:<queue> <json>` in one pipeline, on the Redis at `REDIS_URL`.
//!
//! The JSON, keys in Rails' order:
//! `{"retry":true,"queue":Q,"wrapped":CLASS,"args":[JOB],"class":"Sidekiq::ActiveJob::Wrapper",
//! "jid":HEX24,"created_at":MS,"trace_propagation_headers":{...},"enqueued_at":MS}`, where JOB is
//! `{"job_class","job_id","provider_job_id":null,"queue_name","priority":null,"arguments",
//! "executions":0,"exception_executions":{},"locale","timezone":"UTC","enqueued_at":ISO8601(9),
//! "scheduled_at":null}`. Rails' worker runs it as if Rails had enqueued it.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

use crate::headers::civil_from_days;

/// `Time.zone.name` (no `config.time_zone`).
const TIME_ZONE: &str = "UTC";
/// How long a push may take before Rust gives up (and the unit answers as Rails' rescue does).
const TIMEOUT: Duration = Duration::from_secs(5);

/// Where Sidekiq's client connects: `REDIS_URL` (config/initializers/sidekiq.rb), plain
/// `redis://[user:password@]host[:port][/db]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redis {
    host: String,
    port: u16,
    db: u32,
    username: Option<String>,
    password: Option<String>,
}

impl Redis {
    /// `REDIS_URL`, default `redis://localhost:6379/0` as the initializer's. `Err` for what Rust
    /// does not speak (TLS, sockets, query options).
    pub fn from_env(env: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        Self::from_env_or(env, "redis://localhost:6379/0")
    }

    /// `ENV.fetch("REDIS_URL", default)`, for a client with another default than Sidekiq's
    /// (`CouponRedemptionStore`'s is database 1).
    pub fn from_env_or(
        env: impl Fn(&str) -> Option<String>,
        default: &str,
    ) -> Result<Self, String> {
        let url = env("REDIS_URL").unwrap_or_else(|| default.into());
        Self::parse(&url).ok_or_else(|| format!("REDIS_URL {url:?}: not a plain redis:// URL"))
    }

    fn parse(url: &str) -> Option<Self> {
        let rest = url.strip_prefix("redis://")?;
        if rest.contains(['?', '#']) {
            return None;
        }
        let (authority, path) = match rest.split_once('/') {
            Some((authority, path)) => (authority, path),
            None => (rest, ""),
        };
        let (credentials, host_port) = match authority.rsplit_once('@') {
            Some((credentials, host_port)) => (Some(credentials), host_port),
            None => (None, authority),
        };
        let (username, password) = match credentials {
            None => (None, None),
            Some(credentials) => {
                let decode = |text: &str| {
                    crate::headers::form_decode(&text.replace('+', "%2B"))
                        .and_then(|bytes| String::from_utf8(bytes).ok())
                };
                match credentials.split_once(':') {
                    Some((user, password)) => (
                        Some(decode(user)?).filter(|u| !u.is_empty()),
                        Some(decode(password)?),
                    ),
                    None => (Some(decode(credentials)?).filter(|u| !u.is_empty()), None),
                }
            }
        };
        if host_port.starts_with('[') {
            return None;
        }
        let (host, port) = match host_port.split_once(':') {
            Some((host, port)) => (host, port.parse().ok()?),
            None => (host_port, 6379),
        };
        if host.is_empty() {
            return None;
        }
        let db = if path.is_empty() {
            0
        } else {
            path.parse().ok()?
        };
        Some(Self {
            host: host.to_string(),
            port,
            db,
            username,
            password,
        })
    }

    /// `atomic_push` of one job: `SADD queues <queue>` then `LPUSH queue:<queue> <payload>`,
    /// pipelined (with `AUTH` and `SELECT` first, as the connection needs them).
    /// A job of a class the Rust worker owns goes to `rust_<queue>` instead
    /// (`worker::routing`, as Rails' `RustJobRouting::ClientMiddleware` routes it).
    pub async fn push(&self, queue: &str, payload: &str) -> Result<(), String> {
        let (queue, payload) = route(queue, payload, &|name| std::env::var(name).ok());
        tokio::time::timeout(TIMEOUT, self.push_now(&queue, &payload))
            .await
            .map_err(|_| "Redis did not answer in time".to_string())?
    }

    async fn push_now(&self, queue: &str, payload: &str) -> Result<(), String> {
        let stream = TcpStream::connect((self.host.as_str(), self.port))
            .await
            .map_err(|e| format!("Redis {}:{}: {e}", self.host, self.port))?;
        let mut stream = BufReader::new(stream);
        // The connection's setup first, answered before any data goes: a failed SELECT must not
        // leave the push on database 0.
        let db = self.db.to_string();
        let mut setup: Vec<Vec<&[u8]>> = Vec::new();
        match (&self.username, &self.password) {
            (Some(user), Some(password)) => {
                setup.push(vec![b"AUTH", user.as_bytes(), password.as_bytes()]);
            }
            (None, Some(password)) => setup.push(vec![b"AUTH", password.as_bytes()]),
            _ => {}
        }
        if self.db != 0 {
            setup.push(vec![b"SELECT", db.as_bytes()]);
        }
        if !setup.is_empty() {
            send(&mut stream, &setup).await?;
        }
        let list = format!("queue:{queue}");
        send(
            &mut stream,
            &[
                vec![b"SADD".as_slice(), b"queues", queue.as_bytes()],
                vec![b"LPUSH".as_slice(), list.as_bytes(), payload.as_bytes()],
            ],
        )
        .await
    }
}

impl Redis {
    /// `AiCircuit.queue_size(queue)`: `LLEN queue:<queue>` plus `LLEN queue:rust_<queue>` (the
    /// Rust worker's twin of the queue, `crate::worker::routing::PREFIX`), as Rails counts both.
    pub async fn queue_size(&self, queue: &str) -> Result<i64, String> {
        let list = format!("queue:{queue}");
        let twin = format!("queue:{}{queue}", crate::worker::routing::PREFIX);
        let replies = self
            .integers(&[
                vec![b"LLEN", list.as_bytes()],
                vec![b"LLEN", twin.as_bytes()],
            ])
            .await?;
        Ok(replies.iter().sum())
    }

    /// Runs `commands` one after another on one connection (after `AUTH` and `SELECT`), each
    /// answered before the next goes, and returns their integer replies (`SISMEMBER`, `SADD`).
    /// `Err` on a connection failure, an error reply, a reply that is not an integer, or no answer
    /// within the timeout.
    pub async fn integers(&self, commands: &[Vec<&[u8]>]) -> Result<Vec<i64>, String> {
        tokio::time::timeout(TIMEOUT, self.integers_now(commands))
            .await
            .map_err(|_| "Redis did not answer in time".to_string())?
    }

    async fn integers_now(&self, commands: &[Vec<&[u8]>]) -> Result<Vec<i64>, String> {
        let stream = TcpStream::connect((self.host.as_str(), self.port))
            .await
            .map_err(|e| format!("Redis {}:{}: {e}", self.host, self.port))?;
        let mut stream = BufReader::new(stream);
        let db = self.db.to_string();
        let mut setup: Vec<Vec<&[u8]>> = Vec::new();
        match (&self.username, &self.password) {
            (Some(user), Some(password)) => {
                setup.push(vec![b"AUTH", user.as_bytes(), password.as_bytes()]);
            }
            (None, Some(password)) => setup.push(vec![b"AUTH", password.as_bytes()]),
            _ => {}
        }
        if self.db != 0 {
            setup.push(vec![b"SELECT", db.as_bytes()]);
        }
        if !setup.is_empty() {
            send(&mut stream, &setup).await?;
        }
        let mut replies = Vec::with_capacity(commands.len());
        for command in commands {
            write_commands(&mut stream, std::slice::from_ref(command)).await?;
            let mut line = String::new();
            stream
                .read_line(&mut line)
                .await
                .map_err(|e| format!("Redis: {e}"))?;
            let reply = line
                .strip_prefix(':')
                .and_then(|n| n.trim_end().parse::<i64>().ok())
                .ok_or_else(|| format!("Redis: unexpected reply {:?}", line.trim_end()))?;
            replies.push(reply);
        }
        Ok(replies)
    }
}

async fn write_commands(
    stream: &mut BufReader<TcpStream>,
    commands: &[Vec<&[u8]>],
) -> Result<(), String> {
    let mut out = Vec::new();
    for command in commands {
        out.extend_from_slice(format!("*{}\r\n", command.len()).as_bytes());
        for arg in command {
            out.extend_from_slice(format!("${}\r\n", arg.len()).as_bytes());
            out.extend_from_slice(arg);
            out.extend_from_slice(b"\r\n");
        }
    }
    stream
        .get_mut()
        .write_all(&out)
        .await
        .map_err(|e| format!("Redis: {e}"))
}

/// Writes `commands` in one go (a pipeline) and reads one reply each: `Err` on an error reply.
async fn send(stream: &mut BufReader<TcpStream>, commands: &[Vec<&[u8]>]) -> Result<(), String> {
    let mut out = Vec::new();
    for command in commands {
        out.extend_from_slice(format!("*{}\r\n", command.len()).as_bytes());
        for arg in command {
            out.extend_from_slice(format!("${}\r\n", arg.len()).as_bytes());
            out.extend_from_slice(arg);
            out.extend_from_slice(b"\r\n");
        }
    }
    stream
        .get_mut()
        .write_all(&out)
        .await
        .map_err(|e| format!("Redis: {e}"))?;
    let mut failure = None;
    for _ in commands {
        let mut line = String::new();
        stream
            .read_line(&mut line)
            .await
            .map_err(|e| format!("Redis: {e}"))?;
        match line.as_bytes().first() {
            Some(b'+' | b':') => {}
            Some(b'-') => failure = failure.or(Some(line.trim_end().to_string())),
            _ => return Err(format!("Redis: unexpected reply {line:?}")),
        }
    }
    match failure {
        Some(error) => Err(format!("Redis: {error}")),
        None => Ok(()),
    }
}

/// `RustJobRouting::ClientMiddleware`: the queue a payload goes to and the payload with its
/// `queue` set to it. Unchanged (the same bytes) unless the class is routed elsewhere.
fn route(queue: &str, payload: &str, env: &impl Fn(&str) -> Option<String>) -> (String, String) {
    let Ok(mut job) = serde_json::from_str::<Value>(payload) else {
        return (queue.to_string(), payload.to_string());
    };
    let Some(class) = crate::worker::routing::job_class(&job).map(str::to_string) else {
        return (queue.to_string(), payload.to_string());
    };
    let routed = crate::worker::routing::queue_for(&class, queue, env);
    if routed == queue {
        return (queue.to_string(), payload.to_string());
    }
    if let Some(item) = job.as_object_mut() {
        item.insert("queue".into(), Value::from(routed.as_str()));
    }
    (routed, job.to_string())
}

/// One `perform_later`: the job class, its queue, its arguments and `I18n.locale` when enqueued.
pub struct Job<'a> {
    pub class: &'a str,
    pub queue: &'a str,
    pub arguments: Vec<Value>,
    pub locale: &'a str,
}

impl Job<'_> {
    /// The JSON Sidekiq pushes, at `now`, with sentry-sidekiq's `trace_propagation_headers`
    /// (`effects::sentry`).
    pub fn payload(
        &self,
        trace_propagation_headers: Map<String, Value>,
        now: SystemTime,
    ) -> String {
        self.payload_with_retry(Value::Bool(true), trace_propagation_headers, now)
    }

    /// `payload` for a job class whose `sidekiq_options` set `retry` (`normalize_item` merges the
    /// wrapped class's `get_sidekiq_options` over the wrapper's, so only the value changes).
    pub fn payload_with_retry(
        &self,
        retry: Value,
        trace_propagation_headers: Map<String, Value>,
        now: SystemTime,
    ) -> String {
        let job_id = uuid::Uuid::new_v4().hyphenated().to_string();
        self.payload_for(&job_id, retry, trace_propagation_headers, now)
    }

    /// `payload` for a job whose ActiveJob `job_id` the caller made (and shows, as `job.job_id`).
    pub fn payload_with_job_id(
        &self,
        job_id: &str,
        trace_propagation_headers: Map<String, Value>,
        now: SystemTime,
    ) -> String {
        self.payload_for(job_id, Value::Bool(true), trace_propagation_headers, now)
    }

    fn payload_for(
        &self,
        job_id: &str,
        retry: Value,
        trace_propagation_headers: Map<String, Value>,
        now: SystemTime,
    ) -> String {
        let since = now.duration_since(UNIX_EPOCH).unwrap_or_default();
        let millis = u64::try_from(since.as_millis()).unwrap_or(u64::MAX);
        let mut jid = [0u8; 12];
        getrandom::fill(&mut jid).expect("the system's random numbers");
        let jid: String = jid.iter().map(|b| format!("{b:02x}")).collect();
        let active_job = json!({
            "job_class": self.class,
            "job_id": job_id,
            "provider_job_id": null,
            "queue_name": self.queue,
            "priority": null,
            "arguments": self.arguments,
            "executions": 0,
            "exception_executions": {},
            "locale": self.locale,
            "timezone": TIME_ZONE,
            "enqueued_at": iso8601_nanos(since),
            "scheduled_at": null,
        });
        let mut item = Map::new();
        item.insert("retry".into(), retry);
        item.insert("queue".into(), Value::from(self.queue));
        item.insert("wrapped".into(), Value::from(self.class));
        item.insert("args".into(), Value::Array(vec![active_job]));
        item.insert("class".into(), Value::from("Sidekiq::ActiveJob::Wrapper"));
        item.insert("jid".into(), Value::String(jid));
        item.insert("created_at".into(), Value::from(millis));
        item.insert(
            "trace_propagation_headers".into(),
            Value::Object(trace_propagation_headers),
        );
        item.insert("enqueued_at".into(), Value::from(millis));
        // `Sidekiq.dump_json` is `JSON.generate`: floats as the JSON gem spells them, which serde
        // spells alike but for the small ones (`0.00001`).
        let item = Value::Object(item);
        crate::effects::as_json::json_gem_generate(&item).unwrap_or_else(|| item.to_string())
    }
}

/// `SomeJob.perform_async(*args)` for a plain `Sidekiq::Job` (no ActiveJob): Sidekiq 8.1's
/// `normalize_item` merges the class's `get_sidekiq_options` (Sidekiq's defaults `retry` and
/// `queue`, then the keys `sidekiq_options` added, in that order) with `args` and `class`, adds
/// `jid` and `created_at`; sentry-sidekiq adds `trace_propagation_headers` and `atomic_push`
/// `enqueued_at`.
pub struct NativeJob<'a> {
    pub class: &'a str,
    /// `get_sidekiq_options` as the class sets them, in their order (`queue` among them).
    pub options: &'a [(&'a str, Value)],
    pub args: Vec<Value>,
}

impl NativeJob<'_> {
    /// The queue `options` name.
    pub fn queue(&self) -> &str {
        self.options
            .iter()
            .find(|(key, _)| *key == "queue")
            .and_then(|(_, queue)| queue.as_str())
            .unwrap_or("default")
    }

    /// The JSON Sidekiq pushes, at `now`, with sentry-sidekiq's `trace_propagation_headers`
    /// (`effects::sentry`).
    pub fn payload(
        &self,
        trace_propagation_headers: Map<String, Value>,
        now: SystemTime,
    ) -> String {
        let since = now.duration_since(UNIX_EPOCH).unwrap_or_default();
        let millis = u64::try_from(since.as_millis()).unwrap_or(u64::MAX);
        let mut jid = [0u8; 12];
        getrandom::fill(&mut jid).expect("the system's random numbers");
        let jid: String = jid.iter().map(|b| format!("{b:02x}")).collect();
        let mut item = Map::new();
        for (key, value) in self.options {
            item.insert((*key).into(), value.clone());
        }
        item.insert("args".into(), Value::Array(self.args.clone()));
        item.insert("class".into(), Value::from(self.class));
        item.insert("jid".into(), Value::String(jid));
        item.insert("created_at".into(), Value::from(millis));
        item.insert(
            "trace_propagation_headers".into(),
            Value::Object(trace_propagation_headers),
        );
        item.insert("enqueued_at".into(), Value::from(millis));
        // `Sidekiq.dump_json` is `JSON.generate`: floats as the JSON gem spells them, which serde
        // spells alike but for the small ones (`0.00001`).
        let item = Value::Object(item);
        crate::effects::as_json::json_gem_generate(&item).unwrap_or_else(|| item.to_string())
    }
}

/// `Time.now.utc.iso8601(9)`: `2026-12-12T21:52:21.250978834Z`.
fn iso8601_nanos(since: Duration) -> String {
    let secs = i64::try_from(since.as_secs()).unwrap_or(i64::MAX);
    let (year, month, day) = civil_from_days(secs.div_euclid(86_400));
    let of_day = secs.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:09}Z",
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60,
        since.subsec_nanos()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_redis_urls() {
        let parse = |url| Redis::parse(url);
        assert_eq!(
            parse("redis://cvcraft-redis:6379/1"),
            Some(Redis {
                host: "cvcraft-redis".into(),
                port: 6379,
                db: 1,
                username: None,
                password: None
            })
        );
        assert_eq!(
            parse("redis://localhost").map(|r| (r.port, r.db)),
            Some((6379, 0))
        );
        assert_eq!(
            parse("redis://:p%40ss@h:1/2").map(|r| (r.username, r.password)),
            Some((None, Some("p@ss".into())))
        );
        assert_eq!(
            parse("redis://u:p@h/0").map(|r| (r.username, r.password)),
            Some((Some("u".into()), Some("p".into())))
        );
        assert_eq!(parse("rediss://h:6380/0"), None);
        assert_eq!(parse("redis://h:6379/0?timeout=1"), None);
        assert_eq!(parse("redis://[::1]:6379/0"), None);
        assert_eq!(parse("unix:///tmp/redis.sock"), None);
    }

    #[test]
    fn routes_owned_classes_to_the_rust_worker() {
        let payload = r#"{"retry":true,"queue":"default","wrapped":"SendOtpEmailJob","args":[],"class":"Sidekiq::ActiveJob::Wrapper"}"#;
        let off = |_: &str| None;
        assert_eq!(
            route("default", payload, &off),
            ("default".into(), payload.into())
        );
        let on = |name: &str| (name == "SEERA_RUST_WORKER").then(|| "on".to_string());
        let (queue, routed) = route("default", payload, &on);
        assert_eq!(queue, "rust_default");
        assert_eq!(
            routed,
            payload.replace(r#""queue":"default""#, r#""queue":"rust_default""#)
        );
        // No Rails reads `default`: an unported class goes to the Rust worker too, which fails
        // it terminally (dead set and a Sentry report) instead of leaving it unread.
        let other = payload.replace("SendOtpEmailJob", "RailsOnlyJob");
        assert_eq!(
            route("default", &other, &on),
            (
                "rust_default".into(),
                other.replace(r#""queue":"default""#, r#""queue":"rust_default""#)
            )
        );
    }

    #[test]
    fn payload_as_sidekiq_pushes_it() {
        let sentry = crate::effects::sentry::Sentry::from_env(|name| {
            (name == "RAILS_ENV").then(|| "production".into())
        })
        .expect("no DSN");
        let trace = sentry
            .request(&axum::http::HeaderMap::new())
            .expect("a trace");
        let job = Job {
            class: "SendOtpEmailJob",
            queue: "default",
            arguments: vec![Value::from(424_242)],
            locale: "en",
        };
        let now = UNIX_EPOCH + Duration::new(1_797_112_341, 250_978_834);
        let payload: Value =
            serde_json::from_str(&job.payload(trace.trace_propagation_headers(), now))
                .expect("json");
        let keys: Vec<&String> = payload.as_object().expect("an object").keys().collect();
        assert_eq!(
            keys,
            [
                "retry",
                "queue",
                "wrapped",
                "args",
                "class",
                "jid",
                "created_at",
                "trace_propagation_headers",
                "enqueued_at"
            ]
        );
        let args = &payload["args"][0];
        let arg_keys: Vec<&String> = args.as_object().expect("an object").keys().collect();
        assert_eq!(
            arg_keys,
            [
                "job_class",
                "job_id",
                "provider_job_id",
                "queue_name",
                "priority",
                "arguments",
                "executions",
                "exception_executions",
                "locale",
                "timezone",
                "enqueued_at",
                "scheduled_at"
            ]
        );
        assert_eq!(args["enqueued_at"], "2026-12-12T21:52:21.250978834Z");
        assert_eq!(args["arguments"], json!([424242]));
        assert_eq!(payload["created_at"], json!(1_797_112_341_250u64));
        assert_eq!(payload["jid"].as_str().map(str::len), Some(24));
        assert_eq!(args["job_id"].as_str().map(str::len), Some(36));
    }

    #[test]
    fn native_payload_as_sidekiq_pushes_it() {
        let sentry = crate::effects::sentry::Sentry::from_env(|name| {
            (name == "RAILS_ENV").then(|| "production".into())
        })
        .expect("no DSN");
        let options = [
            ("retry", json!(3)),
            ("queue", json!("default")),
            ("backtrace", json!(true)),
        ];
        let job = NativeJob {
            class: "AiTranslationJob",
            options: &options,
            args: vec![
                json!("نص"),
                json!(7),
                Value::Null,
                json!({"temperature": 0.7}),
            ],
        };
        assert_eq!(job.queue(), "default");
        let now = UNIX_EPOCH + Duration::new(1_797_112_341, 250_978_834);
        let trace = sentry
            .request(&axum::http::HeaderMap::new())
            .expect("a trace");
        let payload: Value =
            serde_json::from_str(&job.payload(trace.trace_propagation_headers(), now))
                .expect("json");
        let keys: Vec<&String> = payload.as_object().expect("an object").keys().collect();
        assert_eq!(
            keys,
            [
                "retry",
                "queue",
                "backtrace",
                "args",
                "class",
                "jid",
                "created_at",
                "trace_propagation_headers",
                "enqueued_at"
            ]
        );
        assert_eq!(payload["args"][3]["temperature"], json!(0.7));
        assert_eq!(payload["created_at"], payload["enqueued_at"]);
    }
}
