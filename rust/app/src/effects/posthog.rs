//! Server-side PostHog: `PosthogTrackable#track_event` and `#identify_user`
//! (app/controllers/concerns/posthog_trackable.rb) as posthog-ruby 3.28.4 and posthog-rails 3.19.6
//! send them, set up as config/initializers/posthog.rb sets them up.
//!
//! - Who: only a visitor whose `analytics_consent` cookie is `granted`, signed in (`current_user`).
//! - The key: `POSTHOG_API_KEY` when set (blank or not), else `credentials.posthog.api_key`, else the
//!   initializer's built-in key; stripped, a blank one turns the client off (nothing is sent), as
//!   does `RAILS_ENV=test` (`test_mode`). Host `https://us.i.posthog.com`.
//! - A `capture`: `distinct_id` the user's id as text, the event, and the properties as
//!   posthog-rails' request context and `default_properties` merge them: `$request_method`,
//!   `$request_path`, `$user_agent`/`$raw_user_agent` (sanitized), `$ip`, `$session_id` from
//!   `X-POSTHOG-SESSION-ID`, then `$current_url` (`request.original_url`, query included),
//!   `$referrer`, `user_agent`, `ip` (`request.remote_ip`), `environment`, then the event's own,
//!   then `$lib` `posthog-ruby`, `$lib_version`, `$is_server` and `$release_id`
//!   (`POSTHOG_RELEASE_ID`); a `timestamp` (UTC, milliseconds) and a new `uuid`.
//! - An `identify`: `$identify` with `$set` and `properties` both `email`, `name`, `created_at`
//!   (`iso8601`), `resumes_count`, `translations_count`, read from the database.
//! - Sending, as posthog-ruby's `SendWorker` sends: in the background, never before the answer;
//!   messages queue (10 000 at most, then dropped with a warning) and leave in batches of up to 100
//!   (500 KB) at most 5 seconds after the first, a message over 32 KB dropped; `POST /batch/` with
//!   `{"api_key", "batch"}` gzipped, posthog-ruby's headers, 4 s to connect and 8 s to read, up to
//!   10 attempts on a 5xx, 408, 429 or lost connection (backoff from 100 ms, x1.5, jitter 0.5, at
//!   most 10 s; `Retry-After` in seconds wins). A batch that still fails is logged as the
//!   initializer's `on_error` logs it (`[PostHog] Error: ... (status: ...)`); the answer never
//!   knows. At shutdown the queue is flushed (posthog-rails' `at_exit`).
//!
//! What differs, and why it is equivalent: `$ip`/`ip` when Rust cannot read `X-Forwarded-For` as
//! ActionDispatch does is the peer's address (Rails would pick one of the listed ones), and the
//! client's `User-Agent` names posthog-ruby as Rails' does, so PostHog sees one library. The
//! backoff restarts with each batch (posthog-ruby's grows for the life of the process).

use std::io::Write as _;
use std::net::IpAddr;
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use axum::http::{HeaderMap, header};
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot};

use super::https::{native_roots, tls_config};

/// config/initializers/posthog.rb's `config.host`.
pub const HOST: &str = "https://us.i.posthog.com";
/// The initializer's last resort when neither the environment nor the credentials hold a key.
const BUILT_IN_KEY: &str = "phc_hbgIlm0QjZDuhGEO7YYg2tuAQcMnLDsafnm8A0Dw5S6";
/// posthog-ruby's `$lib` and `$lib_version` (Gemfile.lock).
const LIB: &str = "posthog-ruby";
const LIB_VERSION: &str = "3.28.4";
/// `Defaults::Queue::MAX_SIZE`, `MessageBatch::MAX_SIZE`/`MAX_BYTES`/`FLUSH_INTERVAL_SECONDS`,
/// `Message::MAX_BYTES`, `Request::RETRIES`.
const MAX_QUEUE: usize = 10_000;
const MAX_BATCH: usize = 100;
const MAX_BATCH_BYTES: usize = 512_000;
const MAX_MESSAGE_BYTES: usize = 32_768;
const FLUSH_INTERVAL: Duration = Duration::from_secs(5);
const ATTEMPTS: u32 = 10;
/// `TracingHeaders::MAX_HEADER_VALUE_LENGTH`.
const MAX_HEADER_VALUE: usize = 1000;

/// The front door's client: one per process, as posthog-rails keeps one.
pub struct PostHog {
    state: State,
}

enum State {
    /// No key or `test_mode`: `capture` and `identify` send nothing (as posthog-ruby's).
    Off,
    /// Rust cannot tell which key Rails uses: consented requests stay with Rails.
    Unknown,
    On {
        queue: mpsc::Sender<Command>,
        release_id: Option<String>,
    },
}

enum Command {
    Message(Value),
    Flush(oneshot::Sender<()>),
}

static CLIENT: OnceLock<PostHog> = OnceLock::new();
static OFF: PostHog = PostHog { state: State::Off };

/// Sets the process's client up from the environment and the credentials (once; later calls keep
/// the first). Needs a Tokio runtime for the sender.
pub fn init(root: &Path, env: impl Fn(&str) -> Option<String>) {
    if CLIENT.get().is_some() {
        return;
    }
    let client = PostHog::from_env(root, &env);
    match &client.state {
        State::Off => eprintln!("front door: posthog: off (no key, or test mode)"),
        State::Unknown => {}
        State::On { .. } => eprintln!("front door: posthog: on ({HOST})"),
    }
    let _ = CLIENT.set(client);
}

/// The process's client (off until `init`).
pub fn client() -> &'static PostHog {
    CLIENT.get().unwrap_or(&OFF)
}

/// Sends what is queued, waiting at most `budget`.
pub async fn flush(budget: Duration) {
    if let State::On { queue, .. } = &client().state {
        let (done, wait) = oneshot::channel();
        if queue.try_send(Command::Flush(done)).is_ok() {
            let _ = tokio::time::timeout(budget, wait).await;
        }
    }
}

impl PostHog {
    fn from_env(root: &Path, env: &impl Fn(&str) -> Option<String>) -> Self {
        // `Rails.env`.
        let rails_env = env("RAILS_ENV")
            .filter(|v| !v.is_empty())
            .or_else(|| env("RACK_ENV").filter(|v| !v.is_empty()))
            .unwrap_or_else(|| "development".into());
        let key = match env("POSTHOG_API_KEY") {
            Some(key) => key,
            None => match crate::rails_session::credentials_string(
                root, &rails_env, env, "posthog", "api_key",
            ) {
                Ok(Some(key)) => key,
                Ok(None) => BUILT_IN_KEY.to_string(),
                Err(why) => {
                    eprintln!(
                        "front door: posthog: credentials.posthog.api_key: {why}; consented requests stay with Rails"
                    );
                    return Self {
                        state: State::Unknown,
                    };
                }
            },
        };
        let key = ruby_strip(&key).to_string();
        if key.is_empty() || rails_env == "test" {
            return Self { state: State::Off };
        }
        let release_id = env("POSTHOG_RELEASE_ID")
            .map(|v| ruby_strip(&v).to_string())
            .filter(|v| !v.is_empty());
        match Sender::new(HOST, key) {
            Ok(sender) => Self::start(sender, release_id),
            Err(why) => {
                eprintln!("front door: posthog: {why}; consented requests stay with Rails");
                Self {
                    state: State::Unknown,
                }
            }
        }
    }

    fn start(sender: Sender, release_id: Option<String>) -> Self {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return Self {
                state: State::Unknown,
            };
        };
        let (queue, commands) = mpsc::channel(MAX_QUEUE);
        runtime.spawn(sender.run(commands));
        Self {
            state: State::On { queue, release_id },
        }
    }

    /// Whether Rust sends what Rails would for a consented visitor.
    pub fn known(&self) -> bool {
        !matches!(self.state, State::Unknown)
    }

    fn sends(&self) -> bool {
        matches!(self.state, State::On { .. })
    }

    /// `enqueue`: the release id added, then onto the queue (dropped when it is full).
    fn enqueue(&self, mut message: Value) {
        let State::On { queue, release_id } = &self.state else {
            return;
        };
        if let (Some(release_id), Some(properties)) =
            (release_id, message["properties"].as_object_mut())
            && !properties.contains_key("$release_id")
        {
            properties.insert("$release_id".into(), Value::String(release_id.clone()));
        }
        if queue.try_send(Command::Message(message)).is_err() {
            eprintln!(
                "front door: posthog: Queue is full, dropping events. The :max_queue_size configuration parameter can be increased to prevent this from happening."
            );
        }
    }
}

/// What `track_event` and `identify_user` read from one request, for a consenting visitor.
#[derive(Clone, Debug)]
pub struct Tracker {
    /// posthog-rails' request context, then `default_properties`, merged.
    properties: Map<String, Value>,
}

/// `analytics_consent?` and what Rust can do about it.
#[derive(Clone, Debug)]
pub enum Analytics {
    /// No consent, or PostHog off: Rails sends nothing either.
    Off,
    /// Consent: the events go to PostHog.
    Track(Tracker),
    /// Consent, but Rust cannot tell which key Rails sends with: Rails answers.
    Unknown,
}

/// The request as `track_event` reads it.
pub struct RequestFacts<'a> {
    pub headers: &'a HeaderMap,
    /// `request.request_method` (after `_method`).
    pub method: &'a str,
    /// The path, and the query as it came.
    pub path: &'a str,
    pub query: Option<&'a str>,
    /// `request.base_url`.
    pub base_url: &'a str,
    pub peer: Option<IpAddr>,
}

impl Analytics {
    /// `cookies[:analytics_consent] == "granted"`, then what the event needs from the request.
    pub fn read(facts: &RequestFacts<'_>) -> Self {
        let consent = crate::rails_session::request_cookie(facts.headers, "analytics_consent")
            .is_some_and(|v| v == "granted");
        if !consent {
            return Self::Off;
        }
        let client = client();
        if !client.known() {
            return Self::Unknown;
        }
        if !client.sends() {
            return Self::Off;
        }
        Self::Track(Tracker::read(facts))
    }

    /// Whether Rails must answer (consent, and a key Rust cannot tell).
    pub fn unknown(&self) -> bool {
        matches!(self, Self::Unknown)
    }

    /// `track_event(event, properties)` for the signed-in user.
    pub fn track(&self, user_id: i64, event: &str, properties: Value) {
        if let Self::Track(tracker) = self {
            tracker.track(user_id, event, properties, client());
        }
    }

    /// `identify_user(user)` then `track_event(event, properties)`, as the sign-ins call them: the
    /// user's row and counts are read in the background, so the answer does not wait.
    pub fn identify_then_track(
        &self,
        pool: sqlx::PgPool,
        user_id: i64,
        event: &'static str,
        properties: Value,
    ) {
        let Self::Track(tracker) = self else {
            return;
        };
        let tracker = tracker.clone();
        let now = SystemTime::now();
        tokio::spawn(async move {
            let client = client();
            match identify_properties(&pool, user_id).await {
                Ok(Some(set)) => client.enqueue(identify_message(user_id, set, now)),
                Ok(None) => {}
                Err(why) => eprintln!("front door: [PostHog] Failed to identify user: {why}"),
            }
            client.enqueue(tracker.capture_message(user_id, event, properties, now));
        });
    }
}

impl Tracker {
    fn read(facts: &RequestFacts<'_>) -> Self {
        let headers = facts.headers;
        // Rack's env joins a repeated header with ", ".
        let joined = |name: &str| -> Option<String> {
            let values: Vec<String> = headers
                .get_all(name)
                .iter()
                .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
                .collect();
            (!values.is_empty()).then(|| values.join(", "))
        };
        let ip = super::remote_ip::remote_ip(headers, facts.peer)
            .or_else(|| facts.peer.map(|peer| peer.to_string()))
            .unwrap_or_default();
        let user_agent = joined(header::USER_AGENT.as_str());
        let mut properties = Map::new();
        // posthog-rails' `RequestMetadata.extract` (its `$current_url` is replaced below).
        properties.insert("$request_method".into(), json!(facts.method));
        properties.insert("$request_path".into(), json!(facts.path));
        if let Some(agent) = user_agent.as_deref().and_then(sanitize_header) {
            properties.insert("$user_agent".into(), json!(agent));
            properties.insert("$raw_user_agent".into(), json!(agent));
        }
        if !ip.is_empty() {
            properties.insert("$ip".into(), json!(ip));
        }
        if let Some(session) = joined("x-posthog-session-id")
            .as_deref()
            .and_then(sanitize_header)
        {
            properties.insert("$session_id".into(), json!(session));
        }
        // `default_properties`.
        let original_url = match facts.query {
            Some(query) if !query.is_empty() => {
                format!("{}{}?{query}", facts.base_url, facts.path)
            }
            _ => format!("{}{}", facts.base_url, facts.path),
        };
        properties.insert("$current_url".into(), json!(original_url));
        properties.insert("$referrer".into(), json!(joined(header::REFERER.as_str())));
        properties.insert("user_agent".into(), json!(user_agent));
        properties.insert("ip".into(), json!(ip));
        properties.insert("environment".into(), json!(rails_env()));
        Self { properties }
    }

    fn track(&self, user_id: i64, event: &str, properties: Value, client: &PostHog) {
        client.enqueue(self.capture_message(user_id, event, properties, SystemTime::now()));
    }

    /// `FieldParser.parse_for_capture` of `{distinct_id:, event:, properties:}`.
    fn capture_message(&self, user_id: i64, event: &str, extra: Value, now: SystemTime) -> Value {
        let mut properties = self.properties.clone();
        if let Value::Object(extra) = extra {
            for (key, value) in extra {
                properties.shift_remove(&key);
                properties.insert(key, value);
            }
        }
        lib_properties(&mut properties);
        json!({
            "timestamp": timestamp(now),
            "distinct_id": user_id.to_string(),
            "properties": properties,
            "uuid": uuid::Uuid::new_v4().to_string(),
            "type": "capture",
            "event": event,
        })
    }
}

/// `FieldParser.parse_for_identify` of `{distinct_id:, properties:}`.
fn identify_message(user_id: i64, set: Map<String, Value>, now: SystemTime) -> Value {
    let mut properties = set.clone();
    lib_properties(&mut properties);
    json!({
        "timestamp": timestamp(now),
        "distinct_id": user_id.to_string(),
        "properties": properties,
        "uuid": uuid::Uuid::new_v4().to_string(),
        "type": "identify",
        "event": "$identify",
        "$set": set,
    })
}

/// `parse_common_fields`' own properties, merged last.
fn lib_properties(properties: &mut Map<String, Value>) {
    for (key, value) in [
        ("$lib", json!(LIB)),
        ("$lib_version", json!(LIB_VERSION)),
        ("$is_server", json!(true)),
    ] {
        properties.shift_remove(key);
        properties.insert(key.into(), value);
    }
}

/// `email`, `name`, `created_at` (`iso8601`), the résumé and translation counts.
type IdentifyRow = (String, Option<String>, Option<String>, i64, i64);

/// `identify_user`'s properties: `None` when the user is gone.
async fn identify_properties(
    pool: &sqlx::PgPool,
    user_id: i64,
) -> Result<Option<Map<String, Value>>, String> {
    let row: Option<IdentifyRow> = sqlx::query_as(
        "SELECT \"email\", \"name\", \
         to_char(\"created_at\", 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'), \
         (SELECT COUNT(*) FROM \"resumes\" WHERE \"resumes\".\"user_id\" = \"users\".\"id\"), \
         (SELECT COUNT(*) FROM \"ai_translations\" WHERE \"ai_translations\".\"user_id\" = \"users\".\"id\") \
         FROM \"users\" WHERE \"users\".\"id\" = $1 LIMIT 1",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(row.map(|(email, name, created_at, resumes, translations)| {
        let mut set = Map::new();
        set.insert("email".into(), json!(email));
        set.insert("name".into(), json!(name));
        set.insert("created_at".into(), json!(created_at));
        set.insert("resumes_count".into(), json!(resumes));
        set.insert("translations_count".into(), json!(translations));
        set
    }))
}

fn rails_env() -> String {
    std::env::var("RAILS_ENV")
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var("RACK_ENV").ok().filter(|v| !v.is_empty()))
        .unwrap_or_else(|| "development".into())
}

/// `TracingHeaders.sanitize_header_value`: stripped, control characters removed, stripped again,
/// at most 1000 characters; `None` when nothing is left.
fn sanitize_header(value: &str) -> Option<String> {
    let cleaned: String = ruby_strip(value)
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    let cleaned = ruby_strip(&cleaned);
    (!cleaned.is_empty()).then(|| cleaned.chars().take(MAX_HEADER_VALUE).collect())
}

/// Ruby's `String#strip`: white space and NUL at both ends.
fn ruby_strip(text: &str) -> &str {
    text.trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace() || c == '\x0b')
}

/// `time_in_iso8601(time.getutc)`: `YYYY-MM-DDTHH:MM:SS.mmmZ`.
fn timestamp(time: SystemTime) -> String {
    let stamp = super::pg::timestamp(time);
    format!("{}Z", stamp[..23].replace(' ', "T"))
}

/// posthog-ruby's `SendWorker` and `Transport`.
struct Sender {
    client: reqwest::Client,
    url: String,
    api_key: String,
}

/// One attempt's outcome: the status (-1 for an exception) and `Response#error`.
struct Outcome {
    status: i32,
    error: Option<String>,
    retry: bool,
    retry_after: Option<Duration>,
}

impl Sender {
    fn new(host: &str, api_key: String) -> Result<Self, String> {
        let mut builder = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(4))
            .read_timeout(Duration::from_secs(8))
            .redirect(reqwest::redirect::Policy::none());
        if host.starts_with("https://") {
            builder = builder.use_preconfigured_tls(tls_config(native_roots()));
        }
        let client = builder.build().map_err(|e| e.to_string())?;
        Ok(Self {
            client,
            url: format!("{}/batch/", host.trim_end_matches('/')),
            api_key,
        })
    }

    async fn run(self, mut commands: mpsc::Receiver<Command>) {
        while let Some(first) = commands.recv().await {
            let mut batch = Batch::default();
            // A flush sends what is queued now; otherwise the batch waits to fill.
            let mut flushing = batch.take(first);
            let deadline = tokio::time::Instant::now() + FLUSH_INTERVAL;
            while flushing.is_empty() && !batch.full() {
                match tokio::time::timeout_at(deadline, commands.recv()).await {
                    Ok(Some(command)) => flushing = batch.take(command),
                    Ok(None) | Err(_) => break,
                }
            }
            if !batch.messages.is_empty() {
                self.send(&batch.messages).await;
            }
            for done in flushing {
                let _ = done.send(());
            }
        }
    }

    /// `Transport#send` with its retries; a batch that fails in the end goes to `on_error`.
    async fn send(&self, batch: &[Value]) {
        let payload = json!({"api_key": self.api_key, "batch": batch}).to_string();
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let body = match gzip
            .write_all(payload.as_bytes())
            .and_then(|()| gzip.finish())
        {
            Ok(body) => Some(body),
            Err(why) => {
                eprintln!(
                    "front door: posthog: gzip compression failed; sending uncompressed - {why}"
                );
                None
            }
        };
        let mut backoff = Backoff::default();
        let mut attempt = 0;
        let outcome = loop {
            attempt += 1;
            let outcome = self.attempt(body.as_deref(), &payload).await;
            if !outcome.retry || attempt >= ATTEMPTS {
                break outcome;
            }
            let wait = outcome.retry_after.unwrap_or_else(|| backoff.next());
            tokio::time::sleep(wait).await;
        };
        if !(200..300).contains(&outcome.status) {
            eprintln!(
                "front door: [PostHog] Error: {} (status: {})",
                outcome.error.unwrap_or_default(),
                outcome.status
            );
        }
    }

    async fn attempt(&self, gzipped: Option<&[u8]>, payload: &str) -> Outcome {
        let mut request = self
            .client
            .post(&self.url)
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .header("User-Agent", format!("{LIB}/{LIB_VERSION}"));
        request = match gzipped {
            Some(body) => request
                .header("Content-Encoding", "gzip")
                .body(body.to_vec()),
            None => request.body(payload.to_string()),
        };
        match request.send().await {
            Ok(response) => {
                let status = i32::from(response.status().as_u16());
                let retry_after = response
                    .headers()
                    .get(header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.trim().parse::<f64>().ok())
                    .filter(|s| s.is_finite() && *s >= 0.0)
                    .map(Duration::from_secs_f64);
                let body = response.text().await.unwrap_or_default();
                // `JSON.parse(body)['error']`, or the body when it is not JSON.
                let error = match serde_json::from_str::<Value>(&body) {
                    Ok(Value::Object(map)) => map.get("error").map(|e| match e {
                        Value::String(text) => text.clone(),
                        other => other.to_string(),
                    }),
                    Ok(_) => None,
                    Err(_) => Some(body),
                };
                Outcome {
                    status,
                    retry: status >= 500 || status == 408 || status == 429,
                    error,
                    retry_after,
                }
            }
            Err(why) => Outcome {
                status: -1,
                error: Some(why.to_string()),
                retry: true,
                retry_after: None,
            },
        }
    }
}

/// `MessageBatch`: the messages and their JSON size.
#[derive(Default)]
struct Batch {
    messages: Vec<Value>,
    bytes: usize,
}

impl Batch {
    /// Adds a message (one over 32 KB is dropped); a flush comes back to be answered.
    fn take(&mut self, command: Command) -> Vec<oneshot::Sender<()>> {
        match command {
            Command::Message(message) => {
                let size = message.to_string().len();
                if size > MAX_MESSAGE_BYTES {
                    eprintln!("front door: posthog: a message exceeded the maximum allowed size");
                } else {
                    self.messages.push(message);
                    self.bytes += size + 1;
                }
                Vec::new()
            }
            Command::Flush(done) => vec![done],
        }
    }

    fn full(&self) -> bool {
        self.messages.len() >= MAX_BATCH || self.bytes >= MAX_BATCH_BYTES - MAX_MESSAGE_BYTES
    }
}

/// `BackoffPolicy`: 100 ms x 1.5^n with +/-50% jitter, between 100 ms and 10 s.
#[derive(Default)]
struct Backoff {
    attempts: i32,
}

impl Backoff {
    fn next(&mut self) -> Duration {
        let base = 100.0 * 1.5f64.powi(self.attempts);
        let random = (uuid::Uuid::new_v4().as_u64_pair().0 >> 11) as f64 / 9_007_199_254_740_992.0;
        let deviation = random * base * 0.5;
        let interval = if random < 0.5 {
            base - deviation
        } else {
            base + deviation
        };
        self.attempts += 1;
        Duration::from_secs_f64(interval.clamp(100.0, 10_000.0) / 1000.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read as _;
    use std::time::UNIX_EPOCH;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn facts_headers() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::USER_AGENT,
            " Mozilla/5.0\t".parse().expect("a value"),
        );
        headers.insert(
            header::REFERER,
            "https://seera.test/resumes".parse().expect("a value"),
        );
        headers.insert("x-forwarded-for", "203.0.113.9".parse().expect("a value"));
        headers.insert("x-posthog-session-id", "s-1".parse().expect("a value"));
        headers.insert(
            header::COOKIE,
            "locale=ar; analytics_consent=granted"
                .parse()
                .expect("a value"),
        );
        headers
    }

    #[test]
    fn builds_capture_as_posthog_ruby_does() {
        let headers = facts_headers();
        let tracker = Tracker::read(&RequestFacts {
            headers: &headers,
            method: "DELETE",
            path: "/resumes/7",
            query: Some("a=1"),
            base_url: "https://seera.test",
            peer: Some("127.0.0.1".parse().expect("an address")),
        });
        let now = UNIX_EPOCH + Duration::from_millis(1_797_000_000_123);
        let message = tracker.capture_message(7, "resume_deleted", json!({"resume_id": 9}), now);
        assert_eq!(message["timestamp"], "2026-12-11T14:40:00.123Z");
        assert_eq!(message["distinct_id"], "7");
        assert_eq!(message["type"], "capture");
        assert_eq!(message["event"], "resume_deleted");
        assert_eq!(message["uuid"].as_str().expect("a uuid").len(), 36);
        let properties = message["properties"].as_object().expect("properties");
        let keys: Vec<&str> = properties.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "$request_method",
                "$request_path",
                "$user_agent",
                "$raw_user_agent",
                "$ip",
                "$session_id",
                "$current_url",
                "$referrer",
                "user_agent",
                "ip",
                "environment",
                "resume_id",
                "$lib",
                "$lib_version",
                "$is_server",
            ]
        );
        assert_eq!(properties["$request_method"], "DELETE");
        assert_eq!(properties["$user_agent"], "Mozilla/5.0");
        assert_eq!(properties["user_agent"], " Mozilla/5.0\t");
        assert_eq!(
            properties["$current_url"],
            "https://seera.test/resumes/7?a=1"
        );
        assert_eq!(properties["$referrer"], "https://seera.test/resumes");
        assert_eq!(properties["ip"], "203.0.113.9");
        assert_eq!(properties["$session_id"], "s-1");
        assert_eq!(properties["$lib_version"], LIB_VERSION);
        assert_eq!(properties["$is_server"], true);
        // No referrer or agent: `nil` in `default_properties`, left out of the context's.
        let bare = HeaderMap::new();
        let tracker = Tracker::read(&RequestFacts {
            headers: &bare,
            method: "POST",
            path: "/auth/logout",
            query: Some(""),
            base_url: "https://seera.test",
            peer: None,
        });
        let message = tracker.capture_message(1, "user_logged_out", json!({}), now);
        let properties = &message["properties"];
        assert_eq!(properties["$referrer"], Value::Null);
        assert_eq!(properties["user_agent"], Value::Null);
        assert_eq!(properties["$current_url"], "https://seera.test/auth/logout");
        assert!(properties.get("$user_agent").is_none());
    }

    #[test]
    fn builds_identify_as_posthog_ruby_does() {
        let mut set = Map::new();
        set.insert("email".into(), json!("a@b.test"));
        set.insert("resumes_count".into(), json!(2));
        let message = identify_message(5, set, UNIX_EPOCH);
        assert_eq!(message["event"], "$identify");
        assert_eq!(message["type"], "identify");
        assert_eq!(
            message["$set"],
            json!({"email": "a@b.test", "resumes_count": 2})
        );
        assert_eq!(message["properties"]["email"], "a@b.test");
        assert_eq!(message["properties"]["$lib"], "posthog-ruby");
        assert_eq!(message["timestamp"], "1970-01-01T00:00:00.000Z");
    }

    #[test]
    fn sanitizes_headers_as_posthog_rails_does() {
        assert_eq!(sanitize_header("  a\u{1}b \n"), Some("ab".into()));
        assert_eq!(sanitize_header(" \t "), None);
        assert_eq!(
            sanitize_header(&"x".repeat(1200)).map(|v| v.len()),
            Some(1000)
        );
    }

    #[tokio::test]
    async fn reads_the_key_as_the_initializer_does() {
        let root = Path::new("/nonexistent-seera-root");
        let env = |vars: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                vars.iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| v.to_string())
            }
        };
        let on = |client: PostHog| matches!(client.state, State::On { .. });
        let off = |client: PostHog| matches!(client.state, State::Off);
        assert!(off(PostHog::from_env(
            root,
            &env(&[("POSTHOG_API_KEY", " ")])
        )));
        assert!(off(PostHog::from_env(
            root,
            &env(&[("POSTHOG_API_KEY", "phc_x"), ("RAILS_ENV", "test")])
        )));
        assert!(on(PostHog::from_env(
            root,
            &env(&[("POSTHOG_API_KEY", "phc_x")])
        )));
        // No variable and no credentials: the built-in key.
        assert!(on(PostHog::from_env(
            root,
            &env(&[("RAILS_ENV", "production")])
        )));
        let released = PostHog::from_env(
            root,
            &env(&[("POSTHOG_API_KEY", "k"), ("POSTHOG_RELEASE_ID", " r1 ")]),
        );
        assert!(matches!(&released.state, State::On { release_id: Some(r), .. } if r == "r1"));
    }

    /// One HTTP/1.1 request off the socket: its head and its body.
    async fn read_request(socket: &mut tokio::net::TcpStream) -> (String, Vec<u8>) {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let n = socket.read(&mut chunk).await.expect("read");
            buf.extend_from_slice(&chunk[..n]);
            if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..end]).to_string();
                let length: usize = head
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse().expect("a length"))
                    })
                    .unwrap_or(0);
                let mut body = buf[end + 4..].to_vec();
                while body.len() < length {
                    let n = socket.read(&mut chunk).await.expect("read");
                    body.extend_from_slice(&chunk[..n]);
                }
                return (head, body);
            }
            assert!(n > 0, "closed early");
        }
    }

    #[tokio::test]
    async fn sends_batches_with_retries() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let port = listener.local_addr().expect("an address").port();
        let server = tokio::spawn(async move {
            let mut seen = Vec::new();
            for status in ["503 Service Unavailable", "200 OK"] {
                let (mut socket, _) = listener.accept().await.expect("accept");
                let (head, body) = read_request(&mut socket).await;
                let reply = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
                );
                socket.write_all(reply.as_bytes()).await.expect("write");
                seen.push((head, body));
            }
            seen
        });
        let sender =
            Sender::new(&format!("http://127.0.0.1:{port}"), "phc_test".into()).expect("a client");
        let (queue, commands) = mpsc::channel(MAX_QUEUE);
        tokio::spawn(sender.run(commands));
        let client = PostHog {
            state: State::On {
                queue: queue.clone(),
                release_id: Some("r9".into()),
            },
        };
        client.enqueue(json!({"event": "a", "properties": {}}));
        client.enqueue(json!({"event": "b", "properties": {"$release_id": "own"}}));
        let (done, wait) = oneshot::channel();
        queue.try_send(Command::Flush(done)).expect("queued");
        tokio::time::timeout(Duration::from_secs(10), wait)
            .await
            .expect("flushed")
            .expect("answered");
        let seen = server.await.expect("served");
        assert_eq!(seen.len(), 2, "one retry after the 503");
        for (head, body) in &seen {
            let head = head.to_ascii_lowercase();
            assert!(head.starts_with("post /batch/ http/1.1"), "{head}");
            assert!(head.contains("content-encoding: gzip"));
            assert!(head.contains("user-agent: posthog-ruby/3.28.4"));
            let mut json = String::new();
            flate2::read::GzDecoder::new(body.as_slice())
                .read_to_string(&mut json)
                .expect("gzip");
            let payload: Value = serde_json::from_str(&json).expect("json");
            assert_eq!(payload["api_key"], "phc_test");
            assert_eq!(payload["batch"][0]["properties"]["$release_id"], "r9");
            assert_eq!(payload["batch"][1]["properties"]["$release_id"], "own");
        }
    }
}
