//! The `trace_propagation_headers` sentry-sidekiq 7.1's client middleware adds to every job a Rails
//! request enqueues (`Sentry.get_trace_propagation_headers`, sentry-ruby 7.1), as
//! config/initializers/sentry.rb sets Sentry up, for a request with no incoming `sentry-trace`.
//!
//! Tracing is on when `SENTRY_DSN` is a valid DSN and the environment is `production`
//! (`enabled_environments`). Then Rails' `CaptureExceptions` starts a new transaction for the
//! request (`/auth/send_otp`, source `url`), and sentry-rails' `around_action` a child span
//! (`view.process_action.action_controller`), the scope's span when the job is enqueued:
//!
//! - `sentry-trace`: `<trace_id>-<child span_id>-<1|0>`: a new trace (`SecureRandom.uuid` without
//!   dashes), the child's span id (another one's first 16 characters), and whether the
//!   transaction is sampled.
//! - `baggage`, the transaction's head baggage: `sentry-trace_id`, `sentry-sample_rate` (the
//!   sampler's rate, `Float#to_s`; left out when the rate is invalid), `sentry-sample_rand`,
//!   `sentry-sampled`, `sentry-environment`, `sentry-release`, `sentry-public_key`,
//!   `sentry-org_id` (each when set, `CGI.escape`d), joined with `,`. No `sentry-transaction`:
//!   the transaction's source is `url`.
//!
//! The sampler (lib/sentry_traces_sampler.rb) gives `0.0` to a `User-Agent` starting with `oha/`,
//! else `SENTRY_TRACES_SAMPLE_RATE` (default `1.0`). The transaction is sampled when
//! `sample_rand` (`Random.new(trace_id[0, 16].to_i(16)).rand(1.0)`, cut to 6 decimals: Ruby's
//! MT19937 below) is under a rate in (0, 1]; never at `0.0` or an invalid rate.
//!
//! Tracing off (no DSN, or another environment): no transaction, and the headers come from the
//! request scope's propagation context: `<trace_id>-<span_id>` with no sampled flag, and a baggage
//! of `sentry-trace_id`, `sentry-sample_rand`, `sentry-environment`, `sentry-release`,
//! `sentry-public_key`, `sentry-org_id` (each when set).
//!
//! Rust never sends the request's transaction to Sentry (no Rust unit reports to Sentry): the job's
//! transaction names a parent span no event holds, as for a request whose transaction was lost.
//! `Sentry::from_env` refuses what it cannot read as Rails would (`SENTRY_SPOTLIGHT`, a DSN or
//! sample rate outside the shapes below, a release Sentry would detect from git or files), and
//! `Sentry::request` a request whose sampler input it cannot read (a second or non-ASCII
//! `User-Agent`); an incoming `sentry-trace` or `baggage` stays with Rails (`otp::Posted::read`),
//! but for CV import, which continues it as sentry-ruby does (`Sentry::continue_trace`).

use axum::http::{HeaderMap, header};
use serde_json::{Map, Value};

/// `config.enabled_environments`.
const ENABLED_ENVIRONMENT: &str = "production";

pub struct Sentry {
    environment: String,
    release: Option<String>,
    dsn: Option<Dsn>,
    /// `SENTRY_TRACES_SAMPLE_RATE` when tracing is on.
    traces_sample_rate: Option<f64>,
}

/// What the baggage and the transport take from `config.dsn` (`Sentry::DSN`).
#[derive(Debug, PartialEq)]
struct Dsn {
    /// The DSN as set.
    text: String,
    public_key: String,
    secret_key: Option<String>,
    /// `o<digits>.` at the start of the host.
    org_id: Option<String>,
    /// `envelope_endpoint` on `server`: `<scheme>://<host>[:<port>]<path>/api/<project>/envelope/`.
    envelope_url: String,
}

/// One request's trace, as Rails' Sentry middleware starts it: a new trace id, the transaction's
/// root span (`http.server`) and sentry-rails' controller span under it (with tracing off, the
/// propagation context's one span), made once per request.
pub struct RequestTrace<'a> {
    sentry: &'a Sentry,
    /// The sampler's rate, when tracing is on.
    sample_rate: Option<f64>,
    trace_id: String,
    root_span_id: String,
    span_id: String,
}

impl Sentry {
    /// As `Sentry.init` in config/initializers/sentry.rb configures it from the environment.
    pub fn from_env(env: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let present = |name: &str| env(name).filter(|v| !ruby_blank(v));
        if env("SENTRY_SPOTLIGHT").is_some() {
            return Err("SENTRY_SPOTLIGHT is set: Sentry would trace without a DSN".into());
        }
        let dsn = present("SENTRY_DSN")
            .map(|dsn| {
                Dsn::parse(&dsn).ok_or_else(|| format!("SENTRY_DSN {dsn:?}: not a DSN Rust reads"))
            })
            .transpose()?;
        // `environment_from_env`: the first one set, blank or not.
        let environment = [
            "SENTRY_CURRENT_ENV",
            "SENTRY_ENVIRONMENT",
            "RAILS_ENV",
            "RACK_ENV",
        ]
        .iter()
        .find_map(|name| env(name))
        .unwrap_or_else(|| "development".into());
        let tracing = dsn.is_some() && environment == ENABLED_ENVIRONMENT;
        let mut release = present("SENTRY_RELEASE").or_else(|| present("KAMAL_VERSION"));
        if release.is_none() && tracing {
            // `detect_release` (sending allowed): the variables again, blank or not, then git,
            // Capistrano and Heroku, which Rust does not look for.
            release = Some(
                env("SENTRY_RELEASE")
                    .or_else(|| env("KAMAL_VERSION"))
                    .ok_or("no SENTRY_RELEASE or KAMAL_VERSION: Sentry would detect a release")?,
            );
        }
        let traces_sample_rate = if tracing {
            let rate = env("SENTRY_TRACES_SAMPLE_RATE").unwrap_or_else(|| "1.0".into());
            Some(parse_rate(&rate).ok_or_else(|| {
                format!("SENTRY_TRACES_SAMPLE_RATE {rate:?}: not a rate Rust reads")
            })?)
        } else {
            None
        };
        Ok(Self {
            environment,
            release,
            dsn,
            traces_sample_rate,
        })
    }

    /// The trace Rails starts for a request with no incoming trace. `None` when Rust cannot tell
    /// what the sampler returns for it.
    pub fn request(&self, headers: &HeaderMap) -> Option<RequestTrace<'_>> {
        let sample_rate = match self.traces_sample_rate {
            None => None,
            Some(rate) => Some(sampler(headers, rate)?),
        };
        Some(RequestTrace {
            sentry: self,
            sample_rate,
            trace_id: uuid_hex(),
            root_span_id: span_hex(),
            span_id: span_hex(),
        })
    }

    /// The job's `trace_propagation_headers` for a request that may carry an incoming trace, as
    /// `Sentry.continue_trace` (sentry-ruby 7.1) reads it: with a `sentry-trace` it continues
    /// (and an org id that differs from the DSN's leaves alone), the job names the incoming trace
    /// id and a new span (with the transaction's sampling flag when tracing: the parent's
    /// decision, else the sampler's), and its `baggage` is the incoming one's `sentry-` items,
    /// frozen (none: no `baggage`); with none, the trace `request` starts. `None` (Rails answers)
    /// when Rust cannot read the headers as Rack and sentry-ruby would: a second `sentry-trace`
    /// or `baggage`, a `sentry-trace` other than `<32 hex>-<16 hex>[-0|-1]`, anything but
    /// printable ASCII, a `sentry-sample_rand` other than a plain decimal.
    pub fn continue_trace(&self, headers: &HeaderMap) -> Option<Map<String, Value>> {
        let incoming = Incoming::read(headers)?.filter(|incoming| {
            // `should_continue_trace?`: both org ids set and different start a new trace.
            match (
                self.dsn.as_ref().and_then(|dsn| dsn.org_id.as_ref()),
                incoming.item(b"org_id"),
            ) {
                (Some(ours), Some(theirs)) => ours.as_bytes() == theirs,
                _ => true,
            }
        });
        let Some(incoming) = incoming else {
            return Some(self.request(headers)?.trace_propagation_headers());
        };
        let sampled = match self.traces_sample_rate {
            None => None,
            // The sampler answers the parent's decision with 1.0 or 0.0, and `sample_rand` is
            // always under 1.0.
            Some(_) if incoming.parent_sampled.is_some() => incoming.parent_sampled,
            Some(rate) => Some(decide(sampler(headers, rate)?, incoming.sample_rand()?).1),
        };
        let span_id = span_hex();
        let sentry_trace = match sampled {
            None => format!("{}-{span_id}", incoming.trace_id),
            Some(sampled) => format!("{}-{span_id}-{}", incoming.trace_id, u8::from(sampled)),
        };
        let mut out = Map::new();
        out.insert("sentry-trace".into(), Value::String(sentry_trace));
        if !incoming.baggage.is_empty() {
            let baggage = incoming
                .baggage
                .iter()
                .map(|(key, value)| {
                    format!(
                        "sentry-{}={}",
                        cgi_escape_bytes(key),
                        cgi_escape_bytes(value)
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            out.insert("baggage".into(), Value::String(baggage));
        }
        Some(out)
    }

    /// Whether Sentry sends events: a DSN and the environment `production` (`enabled_environments`).
    pub fn sends(&self) -> bool {
        self.dsn.is_some() && self.environment == ENABLED_ENVIRONMENT
    }

    pub fn environment(&self) -> &str {
        &self.environment
    }

    pub fn release(&self) -> Option<&str> {
        self.release.as_deref()
    }

    /// The DSN as set, its envelope URL and the `X-Sentry-Auth` key and secret, when there is one.
    pub fn transport(&self) -> Option<(&str, &str, &str, Option<&str>)> {
        self.dsn.as_ref().map(|dsn| {
            (
                dsn.text.as_str(),
                dsn.envelope_url.as_str(),
                dsn.public_key.as_str(),
                dsn.secret_key.as_deref(),
            )
        })
    }

    /// The head baggage's items (without `sentry-`, unescaped) and the sampling decision (`None`
    /// with tracing off).
    fn baggage_items(
        &self,
        trace_id: &str,
        sample_rate: Option<f64>,
    ) -> (Vec<(&'static str, String)>, Option<bool>) {
        let sample_rand = sample_rand(trace_id);
        let mut items: Vec<(&str, String)> = vec![("trace_id", trace_id.to_string())];
        let decision = match sample_rate {
            None => {
                items.push(("sample_rand", format_sample_rand(sample_rand)));
                None
            }
            Some(rate) => {
                let (effective, sampled) = decide(rate, sample_rand);
                if let Some(rate) = effective {
                    items.push(("sample_rate", ruby_float_to_s(rate)));
                }
                items.push(("sample_rand", format_sample_rand(sample_rand)));
                items.push(("sampled", sampled.to_string()));
                Some(sampled)
            }
        };
        items.push(("environment", self.environment.clone()));
        if let Some(release) = &self.release {
            items.push(("release", release.clone()));
        }
        if let Some(dsn) = &self.dsn {
            items.push(("public_key", dsn.public_key.clone()));
            if let Some(org_id) = &dsn.org_id {
                items.push(("org_id", org_id.clone()));
            }
        }
        (items, decision)
    }

    fn headers_for(
        &self,
        trace_id: &str,
        span_id: &str,
        sample_rate: Option<f64>,
    ) -> Map<String, Value> {
        let (items, decision) = self.baggage_items(trace_id, sample_rate);
        let sentry_trace = match decision {
            None => format!("{trace_id}-{span_id}"),
            Some(sampled) => format!("{trace_id}-{span_id}-{}", u8::from(sampled)),
        };
        let baggage = items
            .iter()
            .map(|(key, value)| format!("sentry-{}={}", cgi_escape(key), cgi_escape(value)))
            .collect::<Vec<_>>()
            .join(",");
        let mut headers = Map::new();
        headers.insert("sentry-trace".into(), Value::String(sentry_trace));
        headers.insert("baggage".into(), Value::String(baggage));
        headers
    }
}

/// lib/sentry_traces_sampler.rb for a request with no parent decision: `0.0` for a `User-Agent`
/// starting with `oha/`, else the configured rate. `None` for a second or non-ASCII `User-Agent`.
fn sampler(headers: &HeaderMap, rate: f64) -> Option<f64> {
    // `env["HTTP_USER_AGENT"].to_s.match?(/\Aoha\//)`.
    let mut agents = headers.get_all(header::USER_AGENT).iter();
    let load_test = match (agents.next(), agents.next()) {
        (None, _) => false,
        (Some(agent), None) if agent.as_bytes().is_ascii() => agent.as_bytes().starts_with(b"oha/"),
        _ => return None,
    };
    Some(if load_test { 0.0 } else { rate })
}

/// `set_initial_sample_decision` for a sampler's rate: `effective_sample_rate` (`None` when the
/// rate is invalid) and `sampled`.
fn decide(rate: f64, sample_rand: f64) -> (Option<f64>, bool) {
    if !(0.0..=1.0).contains(&rate) {
        (None, false)
    } else if rate == 0.0 {
        (Some(rate), false)
    } else {
        (Some(rate), sample_rand < rate)
    }
}

/// An incoming trace sentry-ruby continues (`PropagationContext.new(scope, env)`).
#[derive(Debug, PartialEq)]
struct Incoming {
    trace_id: String,
    parent_sampled: Option<bool>,
    /// `Baggage.from_incoming_header`'s items: the `sentry-` ones, unescaped, in order.
    baggage: Vec<(Vec<u8>, Vec<u8>)>,
}

impl Incoming {
    /// `Some(None)` for no incoming trace (no `sentry-trace`, or a blank one); `None` for headers
    /// Rust does not read as Rack and sentry-ruby would.
    fn read(headers: &HeaderMap) -> Option<Option<Self>> {
        // Rack's env could also take it from a header spelled with `_`.
        if headers.contains_key("sentry_trace") {
            return None;
        }
        let one = |name: &str| -> Option<Option<&str>> {
            let mut values = headers.get_all(name).iter();
            match (values.next(), values.next()) {
                (None, _) => Some(None),
                (Some(value), None) => {
                    let text = value.to_str().ok()?;
                    text.bytes()
                        .all(|b| b == b'\t' || (b' '..=b'~').contains(&b))
                        .then_some(Some(text))
                }
                _ => None,
            }
        };
        let (sentry_trace, baggage) = (one("sentry-trace")?, one("baggage")?);
        // `extract_sentry_trace`: `to_s.strip`, blank is no trace.
        let Some(value) = sentry_trace.map(|v| v.trim_matches([' ', '\t'])) else {
            return Some(None);
        };
        if value.is_empty() {
            return Some(None);
        }
        let hex = |part: &str, len: usize| {
            part.len() == len && part.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        };
        let mut parts = value.split('-');
        let (trace_id, span_id) = (parts.next()?, parts.next()?);
        let parent_sampled = match parts.next() {
            None => None,
            Some("1") => Some(true),
            Some("0") => Some(false),
            Some(_) => return None,
        };
        if parts.next().is_some() || !hex(trace_id, 32) || !hex(span_id, 16) {
            return None;
        }
        Some(Some(Self {
            trace_id: trace_id.to_string(),
            parent_sampled,
            baggage: baggage.map(baggage_items).unwrap_or_default(),
        }))
    }

    fn item(&self, key: &[u8]) -> Option<&[u8]> {
        self.baggage
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_slice())
    }

    /// The transaction's `sample_rand`, for a parent with no decision: the baggage's (`Float()`,
    /// valid in [0, 1)), or the trace id's. `None` for a value Rust does not parse as `Float()`.
    fn sample_rand(&self) -> Option<f64> {
        let Some(text) = self.item(b"sample_rand") else {
            return Some(sample_rand(&self.trace_id));
        };
        let text = std::str::from_utf8(text).ok()?;
        let (whole, fraction) = text.split_once('.').unwrap_or((text, "0"));
        let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        if whole.len() != 1 || !digits(whole) || !digits(fraction) {
            return None;
        }
        let value: f64 = text.parse().ok()?;
        Some(if (0.0..1.0).contains(&value) {
            value
        } else {
            sample_rand(&self.trace_id)
        })
    }
}

/// `Baggage.from_incoming_header(header).items`: each `,` item stripped, `split("=")`, a key
/// starting `sentry-` and its second `-` part, both `CGI.unescape`d; a repeated key keeps its first
/// place and its last value.
fn baggage_items(header: &str) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut items: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    for item in header.split(',') {
        let fields = ruby_split(item.trim_matches([' ', '\t']), '=');
        let (Some(key), Some(value)) = (fields.first(), fields.get(1)) else {
            continue;
        };
        if !key.starts_with("sentry-") {
            continue;
        }
        let Some(name) = ruby_split(key, '-').get(1).copied() else {
            continue;
        };
        let (name, value) = (cgi_unescape(name), cgi_unescape(value));
        match items.iter_mut().find(|(k, _)| *k == name) {
            Some(entry) => entry.1 = value,
            None => items.push((name, value)),
        }
    }
    items
}

/// `String#split` with a one-character string: trailing empty fields dropped.
fn ruby_split(text: &str, separator: char) -> Vec<&str> {
    let mut fields: Vec<&str> = text.split(separator).collect();
    while fields.last() == Some(&"") {
        fields.pop();
    }
    fields
}

/// `CGI.unescape`: `+` as a space, each `%XX` (hex either case) as its byte, anything else as is.
fn cgi_unescape(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let hex = |b: u8| match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        _ => b - b'A' + 10,
    };
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len()
                && bytes[i + 1].is_ascii_hexdigit()
                && bytes[i + 2].is_ascii_hexdigit() =>
            {
                out.push(hex(bytes[i + 1]) << 4 | hex(bytes[i + 2]));
                i += 2;
            }
            b => out.push(b),
        }
        i += 1;
    }
    out
}

impl RequestTrace<'_> {
    /// The job's `trace_propagation_headers`: `{"sentry-trace" => ..., "baggage" => ...}`: the
    /// request's new trace, with the propagation context's span, or the controller's span when
    /// tracing.
    pub fn trace_propagation_headers(&self) -> Map<String, Value> {
        self.sentry
            .headers_for(&self.trace_id, &self.span_id, self.sample_rate)
    }

    /// What sentry-ruby's Net::HTTP patch sends with an outgoing request: with tracing on, a new
    /// `http.client` span under the controller's span, in the transaction's trace and with its
    /// head baggage; with tracing off, the propagation context's headers.
    pub fn http_client_headers(&self) -> Map<String, Value> {
        if self.sample_rate.is_none() {
            return self.trace_propagation_headers();
        }
        self.sentry
            .headers_for(&self.trace_id, &span_hex(), self.sample_rate)
    }

    /// The envelope header's `trace` (the transaction's dynamic sampling context): the head
    /// baggage's items as a JSON object.
    pub fn dynamic_sampling_context(&self) -> Map<String, Value> {
        let (items, _) = self.sentry.baggage_items(&self.trace_id, self.sample_rate);
        items
            .into_iter()
            .map(|(key, value)| (key.to_string(), Value::String(value)))
            .collect()
    }

    pub fn trace_id(&self) -> &str {
        &self.trace_id
    }

    /// The transaction's root span (`http.server`), which error events name.
    pub fn root_span_id(&self) -> &str {
        &self.root_span_id
    }

    /// The scope's span while the action runs (the controller span), which logs name.
    pub fn span_id(&self) -> &str {
        &self.span_id
    }
}

impl Dsn {
    /// `Sentry::DSN.new` on a DSN of the shape `http[s]://KEY[:SECRET]@HOST[:PORT]/[PATH/]PROJECT`
    /// (letters, digits and `_.-`), where `URI.parse` and Rust read the same parts. `None` for
    /// any other shape, and for what Sentry would find invalid.
    fn parse(dsn: &str) -> Option<Self> {
        let rest = dsn
            .strip_prefix("https://")
            .or_else(|| dsn.strip_prefix("http://"))?;
        let (userinfo, rest) = rest.split_once('@')?;
        let (authority, path) = rest.split_once('/')?;
        let word = |text: &str| {
            !text.is_empty()
                && text
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        };
        let (public_key, secret_key) = match userinfo.split_once(':') {
            Some((user, secret)) => (
                (secret.is_empty() || word(secret)).then_some(user)?,
                Some(secret),
            ),
            None => (userinfo, None),
        };
        let (host, port) = match authority.split_once(':') {
            Some((host, port)) => (
                (!port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())).then_some(host)?,
                Some(port),
            ),
            None => (authority, None),
        };
        if !word(public_key) || !word(host) || !path.split('/').all(word) {
            return None;
        }
        // `ORG_ID_REGEX`: `\Ao(\d+)\.`.
        let org_id = host
            .strip_prefix('o')
            .and_then(|rest| rest.split_once('.'))
            .map(|(digits, _)| digits)
            .filter(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
            .map(str::to_string);
        // `server`: the port only when not the scheme's; `envelope_endpoint`: the path before
        // the project id, then `/api/<project>/envelope/`.
        let scheme = if dsn.starts_with("https://") {
            "https"
        } else {
            "http"
        };
        let port = port
            .and_then(|port| port.parse::<u32>().ok())
            .filter(|port| *port != if scheme == "https" { 443 } else { 80 })
            .map(|port| format!(":{port}"))
            .unwrap_or_default();
        let (prefix, project) = match path.rsplit_once('/') {
            Some((prefix, project)) => (format!("/{prefix}"), project),
            None => (String::new(), path),
        };
        Some(Self {
            text: dsn.to_string(),
            public_key: public_key.to_string(),
            secret_key: secret_key.map(str::to_string),
            org_id,
            envelope_url: format!("{scheme}://{host}{port}{prefix}/api/{project}/envelope/"),
        })
    }
}

/// `String#to_f` for the plain decimals Rust reads the same (`1`, `0.25`); `None` for anything
/// else, and for a rate in (0, 0.0001), which `Float#to_s` prints in exponent form.
fn parse_rate(text: &str) -> Option<f64> {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, "0"));
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    if !digits(whole) || !digits(fraction) {
        return None;
    }
    let rate: f64 = text.parse().ok()?;
    (rate == 0.0 || rate >= 0.0001).then_some(rate)
}

/// `Float#to_s` for a finite rate of at least 0.0001 and under 1e16: the shortest digits that
/// read back, in fixed form, with `.0` when whole.
fn ruby_float_to_s(value: f64) -> String {
    let text = value.to_string();
    if text.contains('.') {
        text
    } else {
        format!("{text}.0")
    }
}

/// `SecureRandom.uuid.delete("-")`.
pub fn uuid_hex() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// A span id: a new uuid's first 16 hex digits.
fn span_hex() -> String {
    uuid_hex()[..16].to_string()
}

/// `SampleRand#generate_from_trace_id`: the trace's random number floored to 6 decimals.
fn sample_rand(trace_id: &str) -> f64 {
    let seed = u64::from_str_radix(&trace_id[..16], 16).unwrap_or(0);
    (MersenneTwister::seeded(seed).rand_float() * 1_000_000.0).floor() / 1_000_000.0
}

/// `SampleRand.format`: floored to 6 decimals again, printed with 6.
fn format_sample_rand(value: f64) -> String {
    format!("{:.6}", (value * 1_000_000.0).floor() / 1_000_000.0)
}

/// `CGI.escape` (Ruby 3.3): `a-zA-Z0-9_.-~` kept, a space as `+`, every other byte `%XX`.
pub fn cgi_escape(text: &str) -> String {
    cgi_escape_bytes(text.as_bytes())
}

/// `CGI.escape` on a string's bytes, whatever its encoding.
fn cgi_escape_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                out.push(char::from(b));
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn ruby_blank(text: &str) -> bool {
    text.chars().all(char::is_whitespace)
}

/// Ruby's `Random` (MT19937, random.c): `Random.new(seed)` and `rand(1.0)`.
struct MersenneTwister {
    state: [u32; 624],
    index: usize,
}

impl MersenneTwister {
    /// `rand_init`: the seed as 32-bit words, least significant first; one word seeds with
    /// `init_genrand`, more with `init_by_array`, after dropping a top word that is exactly 1
    /// (random.c's "leading-zero-guard").
    fn seeded(seed: u64) -> Self {
        let low = (seed & 0xffff_ffff) as u32;
        let high = (seed >> 32) as u32;
        match high {
            0 => Self::init_genrand(low),
            1 => Self::init_by_array(&[low]),
            _ => Self::init_by_array(&[low, high]),
        }
    }

    fn init_genrand(seed: u32) -> Self {
        let mut state = [0u32; 624];
        state[0] = seed;
        for i in 1..624 {
            let prev = state[i - 1];
            state[i] = 1_812_433_253u32
                .wrapping_mul(prev ^ (prev >> 30))
                .wrapping_add(i as u32);
        }
        Self { state, index: 624 }
    }

    fn init_by_array(key: &[u32]) -> Self {
        let mut mt = Self::init_genrand(19_650_218);
        let s = &mut mt.state;
        let (mut i, mut j) = (1usize, 0usize);
        for _ in 0..624.max(key.len()) {
            let prev = s[i - 1];
            s[i] = (s[i] ^ (prev ^ (prev >> 30)).wrapping_mul(1_664_525))
                .wrapping_add(key[j])
                .wrapping_add(j as u32);
            i += 1;
            j += 1;
            if i >= 624 {
                s[0] = s[623];
                i = 1;
            }
            if j >= key.len() {
                j = 0;
            }
        }
        for _ in 0..623 {
            let prev = s[i - 1];
            s[i] =
                (s[i] ^ (prev ^ (prev >> 30)).wrapping_mul(1_566_083_941)).wrapping_sub(i as u32);
            i += 1;
            if i >= 624 {
                s[0] = s[623];
                i = 1;
            }
        }
        s[0] = 0x8000_0000;
        mt
    }

    fn next_u32(&mut self) -> u32 {
        if self.index >= 624 {
            for k in 0..624 {
                let y = (self.state[k] & 0x8000_0000) | (self.state[(k + 1) % 624] & 0x7fff_ffff);
                let mut next = self.state[(k + 397) % 624] ^ (y >> 1);
                if y & 1 != 0 {
                    next ^= 0x9908_b0df;
                }
                self.state[k] = next;
            }
            self.index = 0;
        }
        let mut y = self.state[self.index];
        self.index += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^ (y >> 18)
    }

    /// `genrand_res53`: 53 random bits in [0, 1).
    fn rand_float(&mut self) -> f64 {
        let a = f64::from(self.next_u32() >> 5);
        let b = f64::from(self.next_u32() >> 6);
        (a * 67_108_864.0 + b) * (1.0 / 9_007_199_254_740_992.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.to_string())
        }
    }

    const TRACE: &str = "197b88c351f94268ba5213c971fae098";
    const SPAN: &str = "eb4a1ff0c81743df";
    const DSN: &str = "https://ab12cd@o4507.ingest.de.sentry.io/4508";

    #[test]
    fn random_as_ruby_seeds_it() {
        // `Random.new(seed).rand(1.0)` in Ruby 3.3.
        for (seed, ruby) in [
            (0u64, 0.5488135039273248),
            (1, 0.417022004702574),
            (2_147_483_647, 0.3933911315501387),
            (4_294_967_295, 0.0976320289940138),
            (4_294_967_296, 0.8444218515250481),
            (4_294_967_297, 0.13436424411240122),
            (8_589_934_592, 0.011451121320907864),
            (1_836_211_645_558_899_304, 0.9926157680937805),
            (18_446_744_073_709_551_615, 0.021825695401270107),
        ] {
            assert_eq!(MersenneTwister::seeded(seed).rand_float(), ruby, "{seed}");
        }
    }

    #[test]
    fn headers_without_a_dsn() {
        let sentry = Sentry::from_env(env(&[("RAILS_ENV", "production")])).expect("loads");
        let trace = sentry.request(&HeaderMap::new()).expect("a trace");
        assert_eq!(trace.sample_rate, None);
        // A job Rails enqueued in the recording's environment.
        let headers = sentry.headers_for(TRACE, SPAN, None);
        assert_eq!(
            serde_json::to_string(&headers).expect("json"),
            r#"{"sentry-trace":"197b88c351f94268ba5213c971fae098-eb4a1ff0c81743df","baggage":"sentry-trace_id=197b88c351f94268ba5213c971fae098,sentry-sample_rand=0.992615,sentry-environment=production"}"#
        );
        let released = Sentry::from_env(env(&[
            ("RAILS_ENV", "production"),
            ("KAMAL_VERSION", "abc 1/2"),
        ]))
        .expect("loads");
        let baggage =
            released.headers_for(&"0".repeat(32), "0000000000000000", None)["baggage"].clone();
        assert_eq!(
            baggage,
            "sentry-trace_id=00000000000000000000000000000000,sentry-sample_rand=0.548813,sentry-environment=production,sentry-release=abc+1%2F2"
        );
        assert!(Sentry::from_env(env(&[("SENTRY_DSN", " ")])).is_ok_and(|s| s.dsn.is_none()));
        assert!(Sentry::from_env(env(&[("SENTRY_SPOTLIGHT", "true")])).is_err());
    }

    /// What sentry-ruby 7.1 gives for this trace and child span (a `Sentry::Transaction` started
    /// as `CaptureExceptions` starts it, with the DSN, environment, release and rate below).
    #[test]
    fn headers_with_tracing_as_sentry_ruby_gives_them() {
        let tail = "sentry-environment=production,sentry-release=abc+1%2F2,sentry-public_key=ab12cd,sentry-org_id=4507";
        for (rate, sampled, baggage) in [
            (
                "1.0",
                "1",
                "sentry-sample_rate=1.0,sentry-sample_rand=0.992615,sentry-sampled=true",
            ),
            (
                "0.5",
                "0",
                "sentry-sample_rate=0.5,sentry-sample_rand=0.992615,sentry-sampled=false",
            ),
            (
                "0.0",
                "0",
                "sentry-sample_rate=0.0,sentry-sample_rand=0.992615,sentry-sampled=false",
            ),
            (
                "2.0",
                "0",
                "sentry-sample_rand=0.992615,sentry-sampled=false",
            ),
            (
                "0.9927",
                "1",
                "sentry-sample_rate=0.9927,sentry-sample_rand=0.992615,sentry-sampled=true",
            ),
            (
                "0.9926",
                "0",
                "sentry-sample_rate=0.9926,sentry-sample_rand=0.992615,sentry-sampled=false",
            ),
            (
                "0.0001",
                "0",
                "sentry-sample_rate=0.0001,sentry-sample_rand=0.992615,sentry-sampled=false",
            ),
        ] {
            let sentry = Sentry::from_env(env(&[
                ("SENTRY_DSN", DSN),
                ("RAILS_ENV", "production"),
                ("KAMAL_VERSION", "abc 1/2"),
                ("SENTRY_TRACES_SAMPLE_RATE", rate),
            ]))
            .expect("loads");
            let trace = sentry.request(&HeaderMap::new()).expect("a trace");
            let headers = sentry.headers_for(TRACE, SPAN, trace.sample_rate);
            assert_eq!(
                headers["sentry-trace"],
                format!("{TRACE}-{SPAN}-{sampled}"),
                "{rate}"
            );
            assert_eq!(
                headers["baggage"],
                format!("sentry-trace_id={TRACE},{baggage},{tail}"),
                "{rate}"
            );
        }
        // The default rate, Sentry's own release detection skipped, a local DSN.
        let sentry = Sentry::from_env(env(&[
            ("SENTRY_DSN", "http://rustrecord@127.0.0.1:9/1"),
            ("RAILS_ENV", "production"),
            ("SENTRY_RELEASE", "rust-record"),
        ]))
        .expect("loads");
        let trace = sentry.request(&HeaderMap::new()).expect("a trace");
        assert_eq!(trace.sample_rate, Some(1.0));
        let headers = sentry.headers_for(&"0".repeat(32), &"1".repeat(16), trace.sample_rate);
        assert_eq!(
            headers["sentry-trace"],
            "00000000000000000000000000000000-1111111111111111-1"
        );
        assert_eq!(
            headers["baggage"],
            "sentry-trace_id=00000000000000000000000000000000,sentry-sample_rate=1.0,sentry-sample_rand=0.548813,sentry-sampled=true,sentry-environment=production,sentry-release=rust-record,sentry-public_key=rustrecord"
        );
        let live = trace.trace_propagation_headers();
        let sentry_trace = live["sentry-trace"].as_str().expect("a string");
        assert_eq!(sentry_trace.len(), 32 + 1 + 16 + 2);
        assert!(sentry_trace.ends_with("-1"));
    }

    #[test]
    fn samples_load_tests_out() {
        let sentry = Sentry::from_env(env(&[
            ("SENTRY_DSN", DSN),
            ("RAILS_ENV", "production"),
            ("KAMAL_VERSION", "v1"),
        ]))
        .expect("loads");
        let with_agents = |agents: &[&[u8]]| {
            let mut headers = HeaderMap::new();
            for agent in agents {
                headers.append(
                    header::USER_AGENT,
                    axum::http::HeaderValue::from_bytes(agent).expect("a header"),
                );
            }
            sentry.request(&headers).map(|trace| trace.sample_rate)
        };
        assert_eq!(with_agents(&[b"oha/1.4.5"]), Some(Some(0.0)));
        assert_eq!(with_agents(&[b"Mozilla/5.0 oha/1"]), Some(Some(1.0)));
        assert_eq!(with_agents(&[b"OHA/1"]), Some(Some(1.0)));
        assert_eq!(with_agents(&[]), Some(Some(1.0)));
        assert_eq!(with_agents(&[b"oha/1", b"x"]), None);
        assert_eq!(with_agents(&[b"oha/\xff"]), None);
    }

    /// The job's headers for a request with these headers, the new span id replaced by `SPAN`.
    fn continued(sentry: &Sentry, pairs: &[(&str, &str)]) -> Option<Map<String, Value>> {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.append(
                axum::http::HeaderName::from_bytes(name.as_bytes()).expect("a name"),
                value.parse().expect("a value"),
            );
        }
        let mut out = sentry.continue_trace(&headers)?;
        let trace = out["sentry-trace"].as_str().expect("a string").to_string();
        let span = trace.split('-').nth(1).expect("a span");
        assert!(
            span.len() == 16 && span.bytes().all(|b| b.is_ascii_hexdigit()),
            "{trace}"
        );
        out["sentry-trace"] = Value::String(trace.replacen(span, SPAN, 1));
        Some(out)
    }

    #[test]
    fn continues_an_incoming_trace_as_sentry_ruby_does() {
        // Expected: sentry-ruby 7.1's `continue_trace`, `start_transaction` and a child span,
        // `Sentry.get_trace_propagation_headers`, with this setup (and no DSN for `off`).
        const IN: &str = "771a43a4192642f0b136d5159a501700";
        let tracing = Sentry::from_env(env(&[
            ("RAILS_ENV", "production"),
            ("SENTRY_DSN", DSN),
            ("KAMAL_VERSION", "rel"),
            ("SENTRY_TRACES_SAMPLE_RATE", "0.5"),
        ]))
        .expect("loads");
        let off = Sentry::from_env(env(&[
            ("RAILS_ENV", "production"),
            ("KAMAL_VERSION", "rel"),
        ]))
        .expect("loads");
        let json = |sentry: &Sentry, pairs: &[(&str, &str)]| {
            serde_json::to_string(&continued(sentry, pairs).expect("continued")).expect("json")
        };
        let parent = format!("{IN}-1234567890abcdef");
        let sampled = format!("{parent}-1");
        let unsampled = format!("{parent}-0");
        let browser = format!(
            "other=x, sentry-trace_id={IN} ,sentry-sample_rate=0.25,sentry-sampled=true,\
             sentry-sample_rand=0.1,sentry-public_key=k%2By+z,sentry-environment=prod,\
             sentry-transaction=%2Fbuilder%20x,sentry-a-b=1=2,sentry-=x,sentry-empty=,\
             sentry--odd=v,sentry-environment=again"
        );
        let kept = format!(
            "sentry-trace_id={IN},sentry-sample_rate=0.25,sentry-sampled=true,sentry-sample_rand=0.1,\
             sentry-public_key=k%2By+z,sentry-environment=again,sentry-transaction=%2Fbuilder+x,\
             sentry-a=1,sentry-=v"
        );
        for (sentry, flag) in [(&tracing, "-1"), (&off, "")] {
            assert_eq!(
                json(sentry, &[("sentry-trace", &sampled), ("baggage", &browser)]),
                format!(r#"{{"sentry-trace":"{IN}-{SPAN}{flag}","baggage":"{kept}"}}"#)
            );
        }
        let (zero, none) = ("-0", "");
        for (sentry, pairs, flag, baggage) in [
            // The parent's decision, whatever the baggage says.
            (
                &tracing,
                vec![
                    ("sentry-trace", unsampled.as_str()),
                    ("baggage", "sentry-sample_rand=0.000001"),
                ],
                zero,
                Some("sentry-sample_rand=0.000001"),
            ),
            (&off, vec![("sentry-trace", unsampled.as_str())], none, None),
            // A baggage with no Sentry item: none.
            (
                &tracing,
                vec![("sentry-trace", parent.as_str()), ("baggage", "other=1")],
                zero,
                None,
            ),
            // No decision: the sampler's rate against the trace id's 0.902363.
            (
                &tracing,
                vec![("sentry-trace", parent.as_str())],
                zero,
                None,
            ),
            (&off, vec![("sentry-trace", parent.as_str())], none, None),
            // ... or the baggage's `sample_rand`; `oha/` sampled out.
            (
                &tracing,
                vec![
                    ("sentry-trace", parent.as_str()),
                    ("baggage", "sentry-sample_rand=0.999999"),
                ],
                zero,
                Some("sentry-sample_rand=0.999999"),
            ),
            (
                &tracing,
                vec![
                    ("sentry-trace", parent.as_str()),
                    ("baggage", "sentry-sample_rand=0.000001"),
                ],
                "-1",
                Some("sentry-sample_rand=0.000001"),
            ),
            (
                &tracing,
                vec![
                    ("sentry-trace", parent.as_str()),
                    ("baggage", "sentry-sample_rand=0.000001"),
                    ("user-agent", "oha/1.4.5"),
                ],
                zero,
                Some("sentry-sample_rand=0.000001"),
            ),
            // An invalid `sample_rand`: the trace id's.
            (
                &tracing,
                vec![
                    ("sentry-trace", parent.as_str()),
                    ("baggage", "sentry-sample_rand=1.5"),
                ],
                zero,
                Some("sentry-sample_rand=1.5"),
            ),
            // The DSN's org id.
            (
                &tracing,
                vec![
                    ("sentry-trace", sampled.as_str()),
                    ("baggage", "sentry-org_id=4507"),
                ],
                "-1",
                Some("sentry-org_id=4507"),
            ),
            (
                &off,
                vec![
                    ("sentry-trace", sampled.as_str()),
                    ("baggage", "sentry-org_id=999"),
                ],
                none,
                Some("sentry-org_id=999"),
            ),
        ] {
            let mut expected = Map::new();
            expected.insert(
                "sentry-trace".into(),
                Value::String(format!("{IN}-{SPAN}{flag}")),
            );
            if let Some(baggage) = baggage {
                expected.insert("baggage".into(), Value::String(baggage.into()));
            }
            assert_eq!(continued(sentry, &pairs), Some(expected), "{pairs:?}");
        }

        // A new trace: an org id other than the DSN's, a baggage alone, a blank `sentry-trace`.
        for pairs in [
            vec![
                ("sentry-trace", sampled.as_str()),
                ("baggage", "sentry-org_id=999"),
            ],
            vec![(
                "baggage",
                "sentry-trace_id=771a43a4192642f0b136d5159a501700",
            )],
            vec![("sentry-trace", " ")],
        ] {
            let out = continued(&tracing, &pairs).expect("a new trace");
            let trace = out["sentry-trace"].as_str().expect("a string");
            assert!(!trace.starts_with(IN), "{pairs:?}");
            let new = &trace[..32];
            assert!(
                out["baggage"]
                    .as_str()
                    .expect("a string")
                    .starts_with(&format!("sentry-trace_id={new},sentry-sample_rate=0.5,"))
            );
        }

        // Rails answers what Rust does not read as Rack and sentry-ruby.
        for pairs in [
            vec![
                ("sentry-trace", sampled.as_str()),
                ("sentry-trace", sampled.as_str()),
            ],
            vec![
                ("sentry-trace", sampled.as_str()),
                ("baggage", "a=1"),
                ("baggage", "b=2"),
            ],
            vec![("sentry_trace", sampled.as_str())],
            vec![("sentry-trace", &format!("{parent}-"))],
            vec![("sentry-trace", &format!("{parent}-2"))],
            vec![(
                "sentry-trace",
                &format!("{}-1234567890abcdef", IN.to_uppercase()),
            )],
            vec![("sentry-trace", "1234567890abcdef")],
            vec![("sentry-trace", "garbage")],
            vec![
                ("sentry-trace", parent.as_str()),
                ("baggage", "sentry-sample_rand=.5"),
            ],
            vec![
                ("sentry-trace", parent.as_str()),
                ("baggage", "sentry-sample_rand=1e-3"),
            ],
        ] {
            assert_eq!(continued(&tracing, &pairs), None, "{pairs:?}");
        }
    }

    #[test]
    fn unescapes_as_cgi_does() {
        assert_eq!(cgi_unescape("a+b%2Fc%2f%zz%4"), b"a b/c/%zz%4");
        assert_eq!(cgi_escape_bytes(&[0xff, b' ', b'~']), "%FF+~");
        assert_eq!(ruby_split("a==b=", '='), ["a", "", "b"]);
        assert_eq!(ruby_split("sentry-", '-'), ["sentry"]);
    }

    #[test]
    fn reads_the_environment_as_sentry_init_does() {
        let load = |vars: &[(&str, &str)]| Sentry::from_env(env(vars));
        let base = [("SENTRY_DSN", DSN), ("RAILS_ENV", "production")];
        // Sending allowed and no release set: Sentry would look in git and files.
        assert!(load(&base).is_err());
        // Set but blank: `detect_release` takes it as it is.
        let blank = load(&[base[0], base[1], ("SENTRY_RELEASE", "")]).expect("loads");
        assert_eq!(blank.release.as_deref(), Some(""));
        // Another environment: no tracing, no release detection, the DSN's key in the baggage.
        let staging = load(&[base[0], base[1], ("SENTRY_ENVIRONMENT", "staging")]).expect("loads");
        assert_eq!(staging.traces_sample_rate, None);
        assert_eq!(
            staging.headers_for(TRACE, SPAN, None)["baggage"],
            "sentry-trace_id=197b88c351f94268ba5213c971fae098,sentry-sample_rand=0.992615,sentry-environment=staging,sentry-public_key=ab12cd,sentry-org_id=4507"
        );
        for rate in ["", "1e-5", "0.00001", " 1", "1.", ".5", "1_0", "-1", "abc"] {
            assert!(
                load(&[
                    base[0],
                    base[1],
                    ("KAMAL_VERSION", "v"),
                    ("SENTRY_TRACES_SAMPLE_RATE", rate)
                ])
                .is_err(),
                "{rate:?}"
            );
        }
        for dsn in [
            "https://ab12cd@o4507.ingest.de.sentry.io",
            "https://o4507.ingest.de.sentry.io/1",
            "https://ab12cd@o4507.ingest.de.sentry.io/1/",
            "ftp://k@h/1",
            "https://k@[::1]/1",
            "https://k@h:x/1",
            " https://k@h/1",
            "https://k%41@h/1",
        ] {
            assert!(
                load(&[("SENTRY_DSN", dsn), base[1], ("KAMAL_VERSION", "v")]).is_err(),
                "{dsn:?}"
            );
        }
    }

    #[test]
    fn reads_dsns_as_sentry_does() {
        assert_eq!(
            Dsn::parse("https://ab12cd:secret@o4507.ingest.de.sentry.io:443/sub/4508"),
            Some(Dsn {
                text: "https://ab12cd:secret@o4507.ingest.de.sentry.io:443/sub/4508".into(),
                public_key: "ab12cd".into(),
                secret_key: Some("secret".into()),
                org_id: Some("4507".into()),
                envelope_url: "https://o4507.ingest.de.sentry.io/sub/api/4508/envelope/".into(),
            })
        );
        // `Sentry::DSN#server` and `#envelope_endpoint`, as sentry-ruby 7.1 builds them.
        assert_eq!(
            Dsn::parse("http://cafe1234@127.0.0.1:44269/42").map(|d| d.envelope_url),
            Some("http://127.0.0.1:44269/api/42/envelope/".into())
        );
        assert_eq!(
            Dsn::parse("http://k@sentry.test:80/a/b/7").map(|d| d.envelope_url),
            Some("http://sentry.test/a/b/api/7/envelope/".into())
        );
        assert_eq!(
            Dsn::parse("http://key@sentry.example.test/1").map(|d| d.org_id),
            Some(None)
        );
        assert_eq!(
            Dsn::parse("http://key@o.example/1").map(|d| d.org_id),
            Some(None)
        );
        assert_eq!(
            Dsn::parse("http://key@o12x.example/1").map(|d| d.org_id),
            Some(None)
        );
    }

    #[test]
    fn prints_rates_as_ruby_does() {
        for (rate, ruby) in [
            (1.0, "1.0"),
            (0.0, "0.0"),
            (0.5, "0.5"),
            (0.1, "0.1"),
            (0.0001, "0.0001"),
            (0.123456789, "0.123456789"),
        ] {
            assert_eq!(ruby_float_to_s(rate), ruby);
        }
        assert_eq!(parse_rate("1"), Some(1.0));
        assert_eq!(parse_rate("0.25"), Some(0.25));
        assert_eq!(parse_rate("0.00009"), None);
    }

    #[test]
    fn escapes_as_cgi_does() {
        assert_eq!(cgi_escape("a b*~-._/é"), "a+b%2A~-._%2F%C3%A9");
    }
}
