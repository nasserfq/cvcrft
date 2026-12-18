//! What sentry-rails 7.1 reports for an action Rust answers in Rails' place, as
//! config/initializers/sentry.rb sets Sentry up (`send_default_pii` off, `:logger` patched, logs
//! from `Rails.logger` at warn and above), sent to the DSN's envelope endpoint as sentry-ruby's
//! HTTP transport sends it:
//!
//! - an exception the action does not rescue (Rails' 500): an `event` with the exception chain
//!   (cause first, each `<Class>` and `detailed_message(highlight: false)`, which ends in
//!   ` (<Class>)`, `mechanism` `rails`, not handled), level `error`, the transaction
//!   (`CreditsController#purchase`, source `view`), the request (method, URL without the query,
//!   headers and the `SERVER_NAME`/`SERVER_PORT`/`REMOTE_ADDR` env with `send_default_pii`'s
//!   filters, no cookies, no body), the `request_id` tag, an empty user, release, environment,
//!   `server_name`, and the trace (the transaction's root `http.server` span); the envelope
//!   header carries the transaction's dynamic sampling context;
//! - a `Rails.logger.error` line: a `log` item (level `error`, the line, the trace and the
//!   controller span, the attributes sentry-ruby's std-lib logger patch gives it).
//!
//! What Rails' events hold and these do not, and why (rust/README.md, Buying with Sentry): the
//! Ruby backtrace and its source context, the breadcrumbs (SQL, the request), the loaded gems, the
//! threads, the OS and runtime contexts. Sentry groups Rails' events by their backtrace, so Rust's
//! (`platform` `other`, `sdk` the front door) group by exception type and message, as their own
//! issues. The request's transaction and its per-request structured log are not sent (no Rust
//! unit sends them).
//!
//! Sending happens in the background, as sentry-ruby's worker sends, so it never delays the answer.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::http::HeaderMap;
use serde_json::{Map, Value, json};

use super::https::{native_roots, tls_config};
use super::sentry::{RequestTrace, Sentry, uuid_hex};

/// The SDK Rust's envelopes name: not sentry-ruby's, so they can be told apart.
const SDK_NAME: &str = "seera.front-door";
const SDK_VERSION: &str = env!("CARGO_PKG_VERSION");

/// `PII_HEADER_SNIPPETS` and `KeyValueCollection::SENSITIVE_DENY_LIST` (sentry-ruby 7.1): a
/// header whose formatted name (`X-Forwarded-For`), down-cased, contains one is sent as
/// `[Filtered]`.
const FILTERED_SNIPPETS: [&str; 26] = [
    "forwarded",
    "-ip",
    "_ip",
    "remote",
    "via",
    "_user",
    "-user",
    "auth",
    "token",
    "secret",
    "session",
    "password",
    "passwd",
    "pwd",
    "key",
    "jwt",
    "bearer",
    "sso",
    "saml",
    "csrf",
    "xsrf",
    "credentials",
    "sid",
    "identity",
    "cookie",
    "set-cookie",
];
const FILTERED: &str = "[Filtered]";

/// An exception as Ruby raised it: the cause chain, innermost first, each `(class, message)`
/// (`detailed_message(highlight: false)` without the class suffix).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RubyError {
    pub chain: Vec<(String, String)>,
}

impl RubyError {
    pub fn new(class: &str, message: impl Into<String>) -> Self {
        Self {
            chain: vec![(class.to_string(), message.into())],
        }
    }

    /// This error raised while rescuing `cause` (Ruby sets `cause`): `cause` comes first.
    pub fn caused_by(mut self, cause: RubyError) -> Self {
        let mut chain = cause.chain;
        chain.append(&mut self.chain);
        Self { chain }
    }

    /// The outermost exception's class.
    pub fn class(&self) -> &str {
        self.chain.last().map_or("", |(class, _)| class.as_str())
    }
}

impl std::fmt::Display for RubyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = self.chain.last().map_or("", |(_, m)| m.as_str());
        write!(f, "{}: {message}", self.class())
    }
}

/// Sends events while Sentry would: a DSN and the environment `production`.
pub struct Reporter {
    client: reqwest::Client,
    envelope_url: String,
    dsn: String,
    auth_key: String,
    auth_secret: Option<String>,
    environment: String,
    release: Option<String>,
    /// `server_name`: `Socket.gethostname`.
    server_name: String,
}

/// One request as an event describes it.
pub struct Scope<'a> {
    pub trace: &'a RequestTrace<'a>,
    /// `<Controller>#<action>`.
    pub transaction: &'static str,
    pub method: &'a str,
    /// `request.url` without the query: the request's base URL and path.
    pub url: String,
    pub headers: &'a HeaderMap,
    /// ActionDispatch's request id (`X-Request-Id`, the `request_id` tag).
    pub request_id: &'a str,
}

impl Reporter {
    /// `Ok(None)` when Sentry sends nothing (no DSN, or another environment).
    pub fn from_sentry(sentry: &Sentry) -> Result<Option<Self>, String> {
        let Some((dsn, envelope_url, key, secret)) = sentry.transport() else {
            return Ok(None);
        };
        if !sentry.sends() {
            return Ok(None);
        }
        // sentry-ruby's transport: `open_timeout` 1 s, `timeout` 2 s.
        let client = reqwest::Client::builder()
            .use_preconfigured_tls(tls_config(native_roots()))
            .connect_timeout(Duration::from_secs(1))
            .timeout(Duration::from_secs(2))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Some(Self {
            client,
            envelope_url: envelope_url.to_string(),
            dsn: dsn.to_string(),
            auth_key: key.to_string(),
            auth_secret: secret.map(str::to_string),
            environment: sentry.environment().to_string(),
            release: sentry.release().map(str::to_string),
            server_name: hostname(),
        }))
    }

    /// The error event sentry-rails' `CaptureExceptions` sends for an exception the action does
    /// not rescue.
    pub fn exception(&self, scope: &Scope<'_>, error: &RubyError) {
        let event_id = uuid_hex();
        let event = self.event(scope, error, &event_id, SystemTime::now());
        let header = json!({
            "event_id": event_id,
            "dsn": self.dsn,
            "sdk": {"name": SDK_NAME, "version": SDK_VERSION},
            "sent_at": iso8601(SystemTime::now()),
            "trace": scope.trace.dynamic_sampling_context(),
        });
        let item = json!({"type": "event", "content_type": "application/json"});
        self.send(format!("{header}\n{item}\n{event}\n"));
    }

    /// The log item sentry-ruby's std-lib logger patch sends for `Rails.logger.error(body)`.
    pub fn log_error(&self, scope: &Scope<'_>, body: &str) {
        let log = self.log(scope, body, SystemTime::now());
        let header = json!({"sent_at": iso8601(SystemTime::now())});
        let item = json!({
            "type": "log",
            "item_count": 1,
            "content_type": "application/vnd.sentry.items.log+json",
        });
        let payload = json!({"items": [log]});
        self.send(format!("{header}\n{item}\n{payload}\n"));
    }

    /// `Sentry.capture_message(message, level:, tags:, extra:, fingerprint:)` outside a request
    /// (a job: `transaction` is sentry-sidekiq's `Sidekiq/<Class>`).
    pub fn message(
        &self,
        level: &str,
        message: &str,
        tags: &Map<String, Value>,
        extra: &Map<String, Value>,
        fingerprint: &[String],
        transaction: &str,
    ) {
        let event_id = uuid_hex();
        let event = self.message_event(
            &event_id,
            level,
            message,
            tags,
            extra,
            fingerprint,
            transaction,
            SystemTime::now(),
        );
        let header = json!({
            "event_id": event_id,
            "dsn": self.dsn,
            "sdk": {"name": SDK_NAME, "version": SDK_VERSION},
            "sent_at": iso8601(SystemTime::now()),
        });
        let item = json!({"type": "event", "content_type": "application/json"});
        self.send(format!("{header}\n{item}\n{event}\n"));
    }

    /// `Sentry.capture_exception(error, tags:)` from a job (sentry-sidekiq's transaction
    /// `Sidekiq/<Class>`): the exception as `exception` describes it, handled, with the tags.
    pub fn job_exception(&self, error: &RubyError, tags: &Map<String, Value>, transaction: &str) {
        let event_id = uuid_hex();
        let mut event = self.message_event(
            &event_id,
            "error",
            "",
            tags,
            &Map::new(),
            &[],
            transaction,
            SystemTime::now(),
        );
        let values: Vec<Value> = error
            .chain
            .iter()
            .map(|(class, message)| {
                let module = class.rsplit_once("::").map_or("", |(module, _)| module);
                json!({
                    "type": class,
                    "value": format!("{message} ({class})"),
                    "module": module,
                    "mechanism": {"type": "generic", "handled": true},
                })
            })
            .collect();
        event["exception"] = json!({"values": values});
        let header = json!({
            "event_id": event_id,
            "dsn": self.dsn,
            "sdk": {"name": SDK_NAME, "version": SDK_VERSION},
            "sent_at": iso8601(SystemTime::now()),
        });
        let item = json!({"type": "event", "content_type": "application/json"});
        self.send(format!("{header}\n{item}\n{event}\n"));
    }

    #[allow(clippy::too_many_arguments)]
    fn message_event(
        &self,
        event_id: &str,
        level: &str,
        message: &str,
        tags: &Map<String, Value>,
        extra: &Map<String, Value>,
        fingerprint: &[String],
        transaction: &str,
        now: SystemTime,
    ) -> Value {
        let mut event = json!({
            "event_id": event_id,
            "level": level,
            "timestamp": iso8601(now),
            "environment": self.environment,
            "server_name": self.server_name,
            "message": message,
            "user": {},
            "tags": tags,
            "contexts": {},
            "extra": extra,
            "fingerprint": fingerprint,
            "transaction": transaction,
            "platform": "other",
            "sdk": {"name": SDK_NAME, "version": SDK_VERSION},
            "type": "event",
        });
        if let Some(release) = &self.release {
            event["release"] = Value::String(release.clone());
        }
        if transaction.is_empty()
            && let Some(map) = event.as_object_mut()
        {
            map.remove("transaction");
        }
        event
    }

    fn event(
        &self,
        scope: &Scope<'_>,
        error: &RubyError,
        event_id: &str,
        now: SystemTime,
    ) -> Value {
        let values: Vec<Value> = error
            .chain
            .iter()
            .map(|(class, message)| {
                let module = class.rsplit_once("::").map_or("", |(module, _)| module);
                // `detailed_message`: the class after the first line (error_highlight's snippet
                // follows it).
                let value = match message.split_once('\n') {
                    Some((first, rest)) => format!("{first} ({class})\n{rest}"),
                    None => format!("{message} ({class})"),
                };
                json!({
                    "type": class,
                    "value": value,
                    "module": module,
                    "mechanism": {"type": "rails", "handled": false},
                })
            })
            .collect();
        let mut tags = Map::new();
        tags.insert("request_id".into(), Value::String(scope.request_id.into()));
        let mut event = json!({
            "event_id": event_id,
            "level": "error",
            "timestamp": iso8601(now),
            "environment": self.environment,
            "server_name": self.server_name,
            "message": "",
            "user": {},
            "tags": tags,
            "contexts": {"trace": {
                "trace_id": scope.trace.trace_id(),
                "span_id": scope.trace.root_span_id(),
                "parent_span_id": scope.trace.parent_span_id(),
                "description": null,
                "op": "http.server",
                "status": null,
                "origin": "auto.http.rails",
                "data": {"http.response.status_code": 500},
            }},
            "extra": {},
            "fingerprint": [],
            "transaction": scope.transaction,
            "transaction_info": {"source": "view"},
            "platform": "other",
            "sdk": {"name": SDK_NAME, "version": SDK_VERSION},
            "type": "event",
            "request": request_interface(scope),
            "exception": {"values": values},
        });
        if let Some(release) = &self.release {
            event["release"] = Value::String(release.clone());
        }
        event
    }

    fn log(&self, scope: &Scope<'_>, body: &str, now: SystemTime) -> Value {
        let string = |value: &str| json!({"value": value, "type": "string"});
        let mut attributes = Map::new();
        attributes.insert("parameters".into(), string("[]"));
        attributes.insert("sentry.sdk.name".into(), string(SDK_NAME));
        attributes.insert("sentry.sdk.version".into(), string(SDK_VERSION));
        attributes.insert("sentry.environment".into(), string(&self.environment));
        if let Some(release) = &self.release {
            attributes.insert("sentry.release".into(), string(release));
        }
        attributes.insert("server.address".into(), string(&self.server_name));
        attributes.insert("sentry.origin".into(), string("auto.log.ruby.std_logger"));
        let since = now.duration_since(UNIX_EPOCH).unwrap_or_default();
        json!({
            "level": "error",
            "timestamp": since.as_secs_f64(),
            "trace_id": scope.trace.trace_id(),
            "span_id": scope.trace.span_id(),
            "body": body,
            "attributes": attributes,
        })
    }

    /// POST the envelope in the background; a failure is logged, never answered.
    fn send(&self, envelope: String) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let mut auth = format!(
            "Sentry sentry_version=7, sentry_client={SDK_NAME}/{SDK_VERSION}, sentry_timestamp={now}, sentry_key={}",
            self.auth_key
        );
        if let Some(secret) = &self.auth_secret {
            auth.push_str(&format!(", sentry_secret={secret}"));
        }
        let request = self
            .client
            .post(&self.envelope_url)
            .header("Content-Type", "application/x-sentry-envelope")
            .header("X-Sentry-Auth", auth)
            .header("User-Agent", format!("{SDK_NAME}/{SDK_VERSION}"))
            .body(envelope);
        tokio::spawn(async move {
            match request.send().await {
                Ok(response) if response.status().is_success() => {}
                Ok(response) => eprintln!("front door: sentry: {}", response.status()),
                Err(why) => eprintln!("front door: sentry: {why}"),
            }
        });
    }
}

/// `RequestInterface` with `send_default_pii` off: no cookies, no body, no query; the headers as
/// Rack names them (`HTTP_X_FOO` as `X-Foo`, `Content-Type` and `Content-Length`), each one whose
/// name holds a filtered snippet as `[Filtered]`, `X-Request-Id` the request's id, the two
/// `config.assume_ssl` adds; the env's
/// `SERVER_NAME`, `SERVER_PORT` (from `Host`, as Puma sets them) and `REMOTE_ADDR` (filtered).
fn request_interface(scope: &Scope<'_>) -> Value {
    let mut headers = Map::new();
    for name in scope.headers.keys() {
        let rack = name.as_str().to_ascii_uppercase().replace('-', "_");
        if rack == "X_REQUEST_ID" {
            continue;
        }
        let display = capitalize(&rack);
        // The filters read the formatted name, down-cased.
        let key = display.to_ascii_lowercase();
        let value = if FILTERED_SNIPPETS.iter().any(|s| key.contains(s)) {
            FILTERED.to_string()
        } else {
            scope
                .headers
                .get_all(name)
                .iter()
                .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
                .collect::<Vec<_>>()
                .join(", ")
        };
        headers.insert(display, Value::String(value));
    }
    // `config.assume_ssl` (ActionDispatch::AssumeSSL) sets both before Sentry reads the env;
    // their names are filtered.
    for name in ["X-Forwarded-Port", "X-Forwarded-Proto"] {
        headers.insert(name.into(), Value::String(FILTERED.into()));
    }
    headers.insert(
        "X-Request-Id".into(),
        Value::String(scope.request_id.into()),
    );
    let host = scope
        .headers
        .get("host")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let (server_name, server_port) = match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            (name, port)
        }
        _ => (host, "80"),
    };
    json!({
        "method": scope.method,
        "url": scope.url,
        "cookies": {},
        "headers": headers,
        "env": {
            "SERVER_NAME": server_name,
            "SERVER_PORT": server_port,
            "REMOTE_ADDR": FILTERED,
        },
    })
}

/// `key.split("_").map(&:capitalize).join("-")`.
fn capitalize(rack: &str) -> String {
    rack.split('_')
        .map(|part| {
            let lower = part.to_ascii_lowercase();
            let mut chars = lower.chars();
            match chars.next() {
                Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join("-")
}

/// `Time#utc.iso8601`: `YYYY-MM-DDTHH:MM:SSZ`.
fn iso8601(time: SystemTime) -> String {
    let stamp = super::pg::timestamp(time);
    format!("{}Z", stamp[..19].replace(' ', "T"))
}

fn hostname() -> String {
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        // SAFETY: the buffer is valid for its length; gethostname NUL-terminates within it or
        // fills it, and only the bytes before the first NUL are read.
        let done = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
        if done == 0 {
            let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
            return String::from_utf8_lossy(&buf[..end]).into_owned();
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sentry() -> Sentry {
        Sentry::from_env(|name| {
            [
                ("SENTRY_DSN", "http://cafe1234@127.0.0.1:9/42"),
                ("RAILS_ENV", "production"),
                ("SENTRY_RELEASE", "abc"),
            ]
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.to_string())
        })
        .expect("loads")
    }

    #[test]
    fn filters_headers_as_sentry_ruby() {
        let sentry = sentry();
        let mut headers = HeaderMap::new();
        for (name, value) in [
            ("host", "seera.test:8443"),
            ("user-agent", "Mozilla/5.0"),
            ("cookie", "_cvcraft_session=x"),
            ("x-forwarded-for", "10.0.0.1"),
            ("x-forwarded-proto", "https"),
            ("x-request-start", "t=1"),
            ("content-type", "application/x-www-form-urlencoded"),
            ("x-csrf-token", "abc"),
            ("x-request-id", "client"),
            ("accept", "text/html"),
        ] {
            headers.append(name, value.parse().unwrap());
        }
        headers.append("accept", "*/*".parse().unwrap());
        let trace = sentry.request(&headers).expect("a trace");
        let scope = Scope {
            trace: &trace,
            transaction: "CreditsController#purchase",
            method: "POST",
            url: "https://seera.test:8443/credits/purchase".into(),
            headers: &headers,
            request_id: "3516fe47-a4b6-4f2b-99a0-da3fa2275270",
        };
        let request = request_interface(&scope);
        assert_eq!(
            request["headers"],
            json!({
                "Host": "seera.test:8443",
                "User-Agent": "Mozilla/5.0",
                "Cookie": "[Filtered]",
                "X-Forwarded-For": "[Filtered]",
                "X-Forwarded-Proto": "[Filtered]",
                "X-Request-Start": "t=1",
                "X-Forwarded-Port": "[Filtered]",
                "Content-Type": "application/x-www-form-urlencoded",
                "X-Csrf-Token": "[Filtered]",
                "Accept": "text/html, */*",
                "X-Request-Id": "3516fe47-a4b6-4f2b-99a0-da3fa2275270",
            })
        );
        assert_eq!(
            request["env"],
            json!({"SERVER_NAME": "seera.test", "SERVER_PORT": "8443", "REMOTE_ADDR": "[Filtered]"})
        );
    }

    #[test]
    fn builds_the_event_rails_sends() {
        let sentry = sentry();
        let reporter = Reporter::from_sentry(&sentry)
            .expect("builds")
            .expect("sends");
        let headers = HeaderMap::new();
        let trace = sentry.request(&headers).expect("a trace");
        let scope = Scope {
            trace: &trace,
            transaction: "CreditsController#complete",
            method: "GET",
            url: "https://seera.test/credits/complete".into(),
            headers: &headers,
            request_id: "id",
        };
        let error = RubyError::new(
            "Errno::ECONNREFUSED",
            "Connection refused - connect(2) for \"localhost\" port 1",
        )
        .caused_by(RubyError::new("X", "y"));
        assert_eq!(error.class(), "Errno::ECONNREFUSED");
        let event = reporter.event(&scope, &error, "e", UNIX_EPOCH);
        assert_eq!(event["timestamp"], "1970-01-01T00:00:00Z");
        assert_eq!(
            event["exception"]["values"][1],
            json!({
                "type": "Errno::ECONNREFUSED",
                "value": "Connection refused - connect(2) for \"localhost\" port 1 (Errno::ECONNREFUSED)",
                "module": "Errno",
                "mechanism": {"type": "rails", "handled": false},
            })
        );
        assert_eq!(event["exception"]["values"][0]["type"], "X");
        assert_eq!(event["release"], "abc");
        assert_eq!(event["tags"], json!({"request_id": "id"}));
        assert_eq!(event["contexts"]["trace"]["trace_id"], trace.trace_id());
        assert_eq!(event["contexts"]["trace"]["span_id"], trace.root_span_id());
        let log = reporter.log(&scope, "[billing] x", UNIX_EPOCH);
        assert_eq!(log["span_id"], trace.span_id());
        assert_eq!(log["attributes"]["sentry.release"]["value"], "abc");
        let mut tags = Map::new();
        tags.insert("slo".into(), json!("dead_jobs"));
        let warning = reporter.message_event(
            "e",
            "warning",
            "Sidekiq dead jobs grew from 2 to 5",
            &tags,
            &Map::new(),
            &["slo-dead-jobs".to_string(), "2026-12-16".to_string()],
            "Sidekiq/SloCheckJob",
            UNIX_EPOCH,
        );
        assert_eq!(warning["level"], "warning");
        assert_eq!(warning["message"], "Sidekiq dead jobs grew from 2 to 5");
        assert_eq!(warning["tags"], json!({"slo": "dead_jobs"}));
        assert_eq!(
            warning["fingerprint"],
            json!(["slo-dead-jobs", "2026-12-16"])
        );
        assert_eq!(warning["release"], "abc");
        assert_eq!(warning["environment"], "production");
        // Another environment: Sentry is off.
        let staging = Sentry::from_env(|name| {
            (name == "SENTRY_DSN").then(|| "http://k@127.0.0.1:9/1".to_string())
        })
        .expect("loads");
        assert!(Reporter::from_sentry(&staging).expect("builds").is_none());
    }
}
