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
//! `User-Agent`).
//!
//! An incoming `sentry-trace` (the browser's SDK sends one with every same-origin fetch) is
//! continued as sentry-ruby's `PropagationContext` and `Hub#continue_trace` continue it: its trace
//! id and parent span, its sampled flag (the sampler's `parent_sampled`), and the incoming
//! `baggage`'s `sentry-` items, frozen (passed on as they came, never the head baggage above; an
//! empty one is left out). A baggage `org_id` other than the DSN's starts a new trace instead.
//! `Sentry::request` refuses (Rails answers) only what Rust would read otherwise: a second
//! `sentry-trace` or `baggage` header, or one that is not plain ASCII; with tracing on and no
//! sampled flag, a baggage `sample_rand` that is not a plain decimal.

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
    /// The incoming trace this request continues, if any.
    continued: Option<Continued>,
}

/// What a continued trace carries on: the incoming parent span, the incoming baggage (frozen) and,
/// with tracing on, the transaction's sampling decision.
struct Continued {
    parent_span_id: Option<String>,
    baggage: Vec<(Vec<u8>, Vec<u8>)>,
    sampled: Option<bool>,
}

/// An incoming `sentry-trace` as `PropagationContext.extract_sentry_trace` reads it, with the
/// incoming baggage (`Baggage.from_incoming_header`).
#[derive(Debug, PartialEq)]
struct Incoming {
    trace_id: Option<String>,
    parent_span_id: Option<String>,
    parent_sampled: Option<bool>,
    /// The `sentry-` items, unescaped, in the order first seen (a repeated key keeps its place and
    /// takes the last value, as a Ruby Hash).
    baggage: Vec<(Vec<u8>, Vec<u8>)>,
}

/// `PropagationContext::SENTRY_TRACE_REGEXP`.
static SENTRY_TRACE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r"\A([0-9a-f]{32})?-?([0-9a-f]{16})?-?([01])?\z").expect("a regex")
});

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

    /// The trace Rails' Sentry middleware starts for a request, or the incoming one it continues.
    /// `None` when Rust cannot tell what Sentry would make of the request.
    pub fn request(&self, headers: &HeaderMap) -> Option<RequestTrace<'_>> {
        let incoming = self.incoming(headers)?;
        let parent_sampled = incoming.as_ref().and_then(|i| i.parent_sampled);
        let sample_rate = match (self.traces_sample_rate, parent_sampled) {
            (None, _) => None,
            // `SentryTracesSampler`: the parent's decision first.
            (Some(_), Some(parent)) => Some(if parent { 1.0 } else { 0.0 }),
            (Some(rate), None) => {
                // `env["HTTP_USER_AGENT"].to_s.match?(/\Aoha\//)`.
                let mut agents = headers.get_all(header::USER_AGENT).iter();
                let load_test = match (agents.next(), agents.next()) {
                    (None, _) => false,
                    (Some(agent), None) if agent.as_bytes().is_ascii() => {
                        agent.as_bytes().starts_with(b"oha/")
                    }
                    _ => return None,
                };
                Some(if load_test { 0.0 } else { rate })
            }
        };
        let (trace_id, continued) = match incoming {
            None => (uuid_hex(), None),
            Some(incoming) => {
                let trace_id = incoming.trace_id.clone().unwrap_or_else(uuid_hex);
                // `set_initial_sample_decision` on the continued transaction.
                let sampled = match (sample_rate, parent_sampled) {
                    (None, _) => None,
                    (Some(_), Some(parent)) => Some(parent),
                    (Some(rate), None) => {
                        let rand = incoming.sample_rand(&trace_id)?;
                        Some((0.0..=1.0).contains(&rate) && rate != 0.0 && rand < rate)
                    }
                };
                let continued = Continued {
                    parent_span_id: incoming.parent_span_id,
                    baggage: incoming.baggage,
                    sampled,
                };
                (trace_id, Some(continued))
            }
        };
        Some(RequestTrace {
            sentry: self,
            sample_rate,
            trace_id,
            root_span_id: span_hex(),
            span_id: span_hex(),
            continued,
        })
    }

    /// The incoming trace sentry-ruby would continue: `Some(None)` for none (no `sentry-trace`,
    /// one it cannot read, or a baggage `org_id` other than the DSN's), `None` when Rust would
    /// read the headers otherwise than Rack (a repeated header, bytes outside ASCII).
    fn incoming(&self, headers: &HeaderMap) -> Option<Option<Incoming>> {
        let one = |name: &str| -> Option<Option<&str>> {
            let mut values = headers.get_all(name).iter();
            match (values.next(), values.next()) {
                (None, _) => Some(None),
                (Some(value), None) => Some(Some(value.to_str().ok()?)),
                _ => None,
            }
        };
        let (sentry_trace, baggage) = (one("sentry-trace")?, one("baggage")?);
        let Some(sentry_trace) = sentry_trace else {
            return Some(None);
        };
        // `sentry_trace.to_s.strip`, then the regexp.
        let value = sentry_trace
            .trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace() || c == '\x0b');
        let Some(parts) = SENTRY_TRACE.captures(value).filter(|_| !value.is_empty()) else {
            return Some(None);
        };
        let part = |i: usize| parts.get(i).map(|m| m.as_str().to_string());
        let baggage = baggage
            .filter(|b| !b.is_empty())
            .map(incoming_baggage)
            .unwrap_or_default();
        // `should_continue_trace?`: an `org_id` other than the DSN's starts a new trace
        // (`strict_trace_continuation` is off).
        let org_id = self.dsn.as_ref().and_then(|dsn| dsn.org_id.as_deref());
        let incoming_org = baggage.iter().find(|(k, _)| k == b"org_id").map(|(_, v)| v);
        if let (Some(ours), Some(theirs)) = (org_id, incoming_org)
            && ours.as_bytes() != theirs.as_slice()
        {
            return Some(None);
        }
        Some(Some(Incoming {
            trace_id: part(1),
            parent_span_id: part(2),
            parent_sampled: part(3).map(|flag| flag != "0"),
            baggage,
        }))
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
                // `set_initial_sample_decision`: `effective_sample_rate` and `sampled`.
                let (effective, sampled) = if !(0.0..=1.0).contains(&rate) {
                    (None, false)
                } else if rate == 0.0 {
                    (Some(rate), false)
                } else {
                    (Some(rate), sample_rand < rate)
                };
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

impl RequestTrace<'_> {
    /// `sentry-trace` and `baggage` for `span_id`: the head baggage of a new trace, or a continued
    /// trace's incoming baggage as it came (left out when empty, as `get_trace_propagation_headers`
    /// leaves it).
    fn headers(&self, span_id: &str) -> Map<String, Value> {
        let Some(continued) = &self.continued else {
            return self
                .sentry
                .headers_for(&self.trace_id, span_id, self.sample_rate);
        };
        let sentry_trace = match continued.sampled {
            None => format!("{}-{span_id}", self.trace_id),
            Some(sampled) => format!("{}-{span_id}-{}", self.trace_id, u8::from(sampled)),
        };
        let mut headers = Map::new();
        headers.insert("sentry-trace".into(), Value::String(sentry_trace));
        let baggage = continued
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
        if !baggage.is_empty() {
            headers.insert("baggage".into(), Value::String(baggage));
        }
        headers
    }

    /// The job's `trace_propagation_headers`: `{"sentry-trace" => ..., "baggage" => ...}`: the
    /// request's trace, with the propagation context's span, or the controller's span when
    /// tracing.
    pub fn trace_propagation_headers(&self) -> Map<String, Value> {
        self.headers(&self.span_id)
    }

    /// What sentry-ruby's Net::HTTP patch sends with an outgoing request: with tracing on, a new
    /// `http.client` span under the controller's span, in the transaction's trace and with its
    /// baggage; with tracing off, the propagation context's headers.
    pub fn http_client_headers(&self) -> Map<String, Value> {
        if self.sample_rate.is_none() {
            return self.trace_propagation_headers();
        }
        self.headers(&span_hex())
    }

    /// The envelope header's `trace` (the transaction's dynamic sampling context): the baggage's
    /// items as a JSON object.
    pub fn dynamic_sampling_context(&self) -> Map<String, Value> {
        if let Some(continued) = &self.continued {
            return continued
                .baggage
                .iter()
                .map(|(key, value)| {
                    (
                        String::from_utf8_lossy(key).into_owned(),
                        Value::String(String::from_utf8_lossy(value).into_owned()),
                    )
                })
                .collect();
        }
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

    /// The incoming span a continued trace's transaction names as its parent.
    pub fn parent_span_id(&self) -> Option<&str> {
        self.continued.as_ref()?.parent_span_id.as_deref()
    }

    /// The scope's span while the action runs (the controller span), which logs name.
    pub fn span_id(&self) -> &str {
        &self.span_id
    }
}

impl Incoming {
    /// The continued transaction's `sample_rand` with no sampled flag: the baggage's when it is a
    /// valid one (`generate_from_value`), else the trace id's. `None` for a value Rust does not
    /// read as Ruby's `Float()` does.
    fn sample_rand(&self, trace_id: &str) -> Option<f64> {
        let Some((_, text)) = self.baggage.iter().find(|(k, _)| k == b"sample_rand") else {
            return Some(sample_rand(trace_id));
        };
        let text = std::str::from_utf8(text).ok()?;
        let unsigned = text.strip_prefix(['-', '+']).unwrap_or(text);
        let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, "0"));
        let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        if !digits(whole) || !digits(fraction) {
            return None;
        }
        let value: f64 = text.parse().ok()?;
        if (0.0..1.0).contains(&value) {
            return Some(value);
        }
        // `fallback_generation`: the incoming trace id's, or a random one without.
        Some(match &self.trace_id {
            Some(trace_id) => sample_rand(trace_id),
            None => {
                let bits = uuid::Uuid::new_v4().as_u64_pair().0 >> 11;
                (bits as f64 / 9_007_199_254_740_992.0 * 1_000_000.0).floor() / 1_000_000.0
            }
        })
    }
}

/// `Baggage.from_incoming_header`: each `,`-separated item stripped, split at `=` (the second part
/// is the value), kept when its key starts with `sentry-`, under the key's second `-` part, both
/// `CGI.unescape`d. Ruby's `split` drops trailing empty parts.
fn incoming_baggage(header: &str) -> Vec<(Vec<u8>, Vec<u8>)> {
    fn ruby_split(text: &str, separator: char) -> Vec<&str> {
        let mut parts: Vec<&str> = text.split(separator).collect();
        while parts.last().is_some_and(|p| p.is_empty()) {
            parts.pop();
        }
        parts
    }
    let mut items: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    for item in ruby_split(header, ',') {
        let item = item.trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace() || c == '\x0b');
        let parts = ruby_split(item, '=');
        let (Some(key), Some(value)) = (parts.first(), parts.get(1)) else {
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
            Some(slot) => slot.1 = value,
            None => items.push((name, value)),
        }
    }
    items
}

/// `CGI.unescape` (Ruby 3.3): `+` as a space, each `%` and two hex digits as that byte.
fn cgi_unescape(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let hex = |b: u8| char::from(b).to_digit(16);
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' => match (
                bytes.get(i + 1).copied().and_then(hex),
                bytes.get(i + 2).copied().and_then(hex),
            ) {
                (Some(high), Some(low)) => {
                    out.push((high * 16 + low) as u8);
                    i += 2;
                }
                _ => out.push(b'%'),
            },
            b => out.push(b),
        }
        i += 1;
    }
    out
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
pub(crate) fn sample_rand(trace_id: &str) -> f64 {
    let seed = u64::from_str_radix(&trace_id[..16], 16).unwrap_or(0);
    (MersenneTwister::seeded(seed).rand_float() * 1_000_000.0).floor() / 1_000_000.0
}

/// `SampleRand.format`: floored to 6 decimals again, printed with 6.
pub(crate) fn format_sample_rand(value: f64) -> String {
    format!("{:.6}", (value * 1_000_000.0).floor() / 1_000_000.0)
}

/// `CGI.escape` (Ruby 3.3): `a-zA-Z0-9_.-~` kept, a space as `+`, every other byte `%XX`.
pub fn cgi_escape(text: &str) -> String {
    cgi_escape_bytes(text.as_bytes())
}

/// `CGI.escape` of any bytes (a string Ruby holds that is not valid UTF-8 escapes the same way).
fn cgi_escape_bytes(text: &[u8]) -> String {
    let mut out = String::with_capacity(text.len());
    for &b in text {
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

    /// What sentry-ruby 7.1 gives for an incoming trace (`Sentry.continue_trace`, then the
    /// transaction and a child span as sentry-rails starts them), checked in Ruby with the same
    /// headers: tracing off (no DSN), then on (the DSN, rate 0.5 for no sampled flag).
    #[test]
    fn continues_an_incoming_trace_as_sentry_ruby_does() {
        const IN: &str = "0123456789abcdef0123456789abcdef";
        let request = |sentry: &Sentry, pairs: &[(&str, &str)]| {
            let mut headers = HeaderMap::new();
            for (name, value) in pairs {
                headers.append(
                    axum::http::HeaderName::from_bytes(name.as_bytes()).expect("a name"),
                    value.parse().expect("a value"),
                );
            }
            let trace = sentry.request(&headers)?;
            let parent = trace.parent_span_id().map(str::to_string);
            let headers = trace.trace_propagation_headers();
            let text = |name: &str| {
                headers
                    .get(name)
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            };
            Some((
                trace.trace_id().to_string(),
                text("sentry-trace"),
                text("baggage"),
                parent,
            ))
        };
        let incoming = "sentry-trace_id=0123456789abcdef0123456789abcdef, sentry-sample_rand=0.9,other=1,sentry-public_key=k%2Bx+y,sentry-a-b=c=d,sentry-=z,sentry-sample_rand=0.1";
        let kept = "sentry-trace_id=0123456789abcdef0123456789abcdef,sentry-sample_rand=0.1,sentry-public_key=k%2Bx+y,sentry-a=c";
        let off = Sentry::from_env(env(&[
            ("RAILS_ENV", "production"),
            ("SENTRY_RELEASE", "r1"),
        ]))
        .expect("loads");
        let on = Sentry::from_env(env(&[
            ("SENTRY_DSN", DSN),
            ("RAILS_ENV", "production"),
            ("SENTRY_RELEASE", "r1"),
            ("SENTRY_TRACES_SAMPLE_RATE", "0.5"),
        ]))
        .expect("loads");
        let traced = format!("{IN}-0123456789abcdef");
        for (sentry, flag) in [(&off, ""), (&on, "-1")] {
            let (trace, sentry_trace, baggage, parent) =
                request(sentry, &[("sentry-trace", &format!("{traced}-1"))]).expect("a trace");
            assert_eq!(trace, IN);
            let sentry_trace = sentry_trace.expect("sentry-trace");
            assert!(sentry_trace.starts_with(&format!("{IN}-")) && sentry_trace.ends_with(flag));
            assert_eq!(sentry_trace.len(), 49 + flag.len());
            assert_eq!(baggage, None);
            assert_eq!(parent.as_deref(), Some("0123456789abcdef"));
            let (_, sentry_trace, baggage, _) =
                request(sentry, &[("sentry-trace", &traced), ("baggage", incoming)])
                    .expect("a trace");
            assert!(sentry_trace.expect("sentry-trace").ends_with(flag));
            assert_eq!(baggage.as_deref(), Some(kept));
        }
        // No sampled flag: the baggage's sample_rand against the rate.
        let (_, sentry_trace, baggage, _) = request(
            &on,
            &[
                ("sentry-trace", &traced),
                ("baggage", "sentry-sample_rand=0.9"),
            ],
        )
        .expect("a trace");
        assert!(sentry_trace.expect("sentry-trace").ends_with("-0"));
        assert_eq!(baggage.as_deref(), Some("sentry-sample_rand=0.9"));
        // The parent's decision wins.
        let (_, sentry_trace, _, _) =
            request(&on, &[("sentry-trace", &format!("{traced}-0"))]).expect("a trace");
        assert!(sentry_trace.expect("sentry-trace").ends_with("-0"));
        // Another organisation's trace: a new one with the head baggage (no DSN: continued).
        let other = [
            ("sentry-trace", traced.as_str()),
            ("baggage", "sentry-org_id=999"),
        ];
        let (trace, _, baggage, parent) = request(&on, &other).expect("a trace");
        assert_ne!(trace, IN);
        assert!(baggage.expect("baggage").contains("sentry-org_id=4507"));
        assert_eq!(parent, None);
        let (trace, _, baggage, _) = request(&off, &other).expect("a trace");
        assert_eq!(
            (trace.as_str(), baggage.as_deref()),
            (IN, Some("sentry-org_id=999"))
        );
        // Not a sentry-trace: a new trace. No trace id: a new one, the parent span kept.
        let (trace, _, baggage, _) = request(&off, &[("sentry-trace", "xyz")]).expect("a trace");
        assert_ne!(trace, IN);
        assert!(
            baggage
                .expect("baggage")
                .starts_with(&format!("sentry-trace_id={trace},"))
        );
        let (trace, sentry_trace, baggage, parent) =
            request(&on, &[("sentry-trace", " -0123456789abcdef-1 ")]).expect("a trace");
        assert_eq!(trace.len(), 32);
        assert!(sentry_trace.expect("sentry-trace").ends_with("-1"));
        assert_eq!(
            (baggage, parent.as_deref()),
            (None, Some("0123456789abcdef"))
        );
        // What Rust would read otherwise than Rack: Rails answers.
        assert!(
            request(
                &off,
                &[("sentry-trace", &traced), ("sentry-trace", &traced)]
            )
            .is_none()
        );
        assert!(
            request(
                &off,
                &[
                    ("sentry-trace", &traced),
                    ("baggage", "a"),
                    ("baggage", "b")
                ]
            )
            .is_none()
        );
        assert!(
            request(
                &on,
                &[
                    ("sentry-trace", &traced),
                    ("baggage", "sentry-sample_rand=1e-3")
                ]
            )
            .is_none()
        );
        // With a flag, the odd sample_rand does not matter.
        assert!(
            request(
                &on,
                &[
                    ("sentry-trace", &format!("{traced}-1")),
                    ("baggage", "sentry-sample_rand=1e-3")
                ]
            )
            .is_some()
        );
    }

    #[test]
    fn unescapes_as_cgi_does() {
        assert_eq!(cgi_unescape("a+b%2Bc%zz%4"), b"a b+c%zz%4".to_vec());
        assert_eq!(cgi_unescape("%C3%A9"), "\u{e9}".as_bytes().to_vec());
        assert_eq!(cgi_escape_bytes(b"\xff a"), "%FF+a");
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
