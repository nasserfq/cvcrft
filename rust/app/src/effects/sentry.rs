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
//! `User-Agent`); an incoming `sentry-trace` or `baggage` stays with Rails (`otp::Posted::read`).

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
            Some(rate) => {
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
        Some(RequestTrace {
            sentry: self,
            sample_rate,
            trace_id: uuid_hex(),
            root_span_id: span_hex(),
            span_id: span_hex(),
        })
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
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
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
