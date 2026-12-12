//! The `trace_propagation_headers` sentry-sidekiq 7.1's client middleware adds to every job a Rails
//! request enqueues, while Sentry has no DSN (no transaction, no span): the request scope's
//! propagation context (sentry-ruby 7.1 `PropagationContext`) as `sentry-trace` and `baggage`.
//!
//! - `sentry-trace`: `<trace_id>-<span_id>`, two `SecureRandom.uuid`s without dashes, the span
//!   id the first 16 characters of its own; no sampled flag.
//! - `baggage`: `sentry-trace_id`, `sentry-sample_rand`, `sentry-environment`, `sentry-release`
//!   (each when set, `CGI.escape`d), joined with `,`. `sample_rand` is
//!   `Random.new(trace_id[0, 16].to_i(16)).rand(1.0)`, cut to 6 decimals: Ruby's MT19937 below.
//!
//! With a DSN, Rails' request has a transaction and the job's headers name its span: Rust cannot
//! give that, so `Sentry::from_env` refuses and the unit stays with Rails.

use serde_json::{Map, Value};

pub struct Sentry {
    environment: String,
    release: Option<String>,
}

impl Sentry {
    /// As `Sentry.init` in config/initializers/sentry.rb configures it from the environment.
    /// `Err` when `SENTRY_DSN` is set.
    pub fn from_env(env: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let present = |name: &str| env(name).filter(|v| !ruby_blank(v));
        if present("SENTRY_DSN").is_some() {
            return Err("SENTRY_DSN is set: jobs would carry the Rails request's trace".into());
        }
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
        let release = present("SENTRY_RELEASE").or_else(|| present("KAMAL_VERSION"));
        Ok(Self {
            environment,
            release,
        })
    }

    /// A new request's headers: `{"sentry-trace" => ..., "baggage" => ...}`.
    pub fn trace_propagation_headers(&self) -> Map<String, Value> {
        let trace_id = uuid_hex();
        let span_id = uuid_hex()[..16].to_string();
        self.headers_for(&trace_id, &span_id)
    }

    fn headers_for(&self, trace_id: &str, span_id: &str) -> Map<String, Value> {
        let seed = u64::from_str_radix(&trace_id[..16], 16).unwrap_or(0);
        let sample_rand = format_sample_rand(MersenneTwister::seeded(seed).rand_float());
        let mut items = vec![
            ("trace_id", trace_id.to_string()),
            ("sample_rand", sample_rand),
            ("environment", self.environment.clone()),
        ];
        if let Some(release) = &self.release {
            items.push(("release", release.clone()));
        }
        let baggage = items
            .iter()
            .map(|(key, value)| format!("sentry-{}={}", cgi_escape(key), cgi_escape(value)))
            .collect::<Vec<_>>()
            .join(",");
        let mut headers = Map::new();
        headers.insert(
            "sentry-trace".into(),
            Value::String(format!("{trace_id}-{span_id}")),
        );
        headers.insert("baggage".into(), Value::String(baggage));
        headers
    }
}

/// `SecureRandom.uuid.delete("-")`.
fn uuid_hex() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// `SampleRand#generate_from_trace_id` then `SampleRand.format`: floored to 6 decimals, printed
/// with 6.
fn format_sample_rand(random: f64) -> String {
    let truncated = (random * 1_000_000.0).floor() / 1_000_000.0;
    format!("{:.6}", (truncated * 1_000_000.0).floor() / 1_000_000.0)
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
    fn headers_as_sentry_sidekiq_adds_them() {
        let sentry = Sentry::from_env(|name| (name == "RAILS_ENV").then(|| "production".into()))
            .expect("no DSN");
        // A job Rails enqueued in the recording's environment.
        let headers = sentry.headers_for("197b88c351f94268ba5213c971fae098", "eb4a1ff0c81743df");
        assert_eq!(
            serde_json::to_string(&headers).expect("json"),
            r#"{"sentry-trace":"197b88c351f94268ba5213c971fae098-eb4a1ff0c81743df","baggage":"sentry-trace_id=197b88c351f94268ba5213c971fae098,sentry-sample_rand=0.992615,sentry-environment=production"}"#
        );
        let released = Sentry::from_env(|name| match name {
            "RAILS_ENV" => Some("production".into()),
            "KAMAL_VERSION" => Some("abc 1/2".into()),
            _ => None,
        })
        .expect("no DSN");
        let baggage = released.headers_for(&"0".repeat(32), "0000000000000000")["baggage"].clone();
        assert_eq!(
            baggage,
            "sentry-trace_id=00000000000000000000000000000000,sentry-sample_rand=0.548813,sentry-environment=production,sentry-release=abc+1%2F2"
        );
        assert!(
            Sentry::from_env(|name| (name == "SENTRY_DSN").then(|| "https://k@x/1".into()))
                .is_err()
        );
        assert!(Sentry::from_env(|name| (name == "SENTRY_DSN").then(|| " ".into())).is_ok());
    }

    #[test]
    fn escapes_as_cgi_does() {
        assert_eq!(cgi_escape("a b*~-._/é"), "a+b%2A~-._%2F%C3%A9");
    }
}
