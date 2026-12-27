//! `Billing::MoyasarClient` (packs/billing/app/services/billing/moyasar_client.rb) as Net::HTTP
//! runs it, and what Ruby makes of Moyasar's answer:
//!
//! - the request: `POST <base>/invoices` (the JSON body) or `GET <base>/invoices/<url_encode(id)>`
//!   with Net::HTTP's headers (`Accept-Encoding`, `Accept: application/json`, `User-Agent: Ruby`,
//!   `Host`, Basic auth of `MOYASAR_SECRET_KEY` and an empty password, `Content-Type` with a body)
//!   and the `sentry-trace` and `baggage` sentry-ruby's Net::HTTP patch adds (`effects::sentry`: with
//!   a DSN, a new `http.client` span in the request's transaction; without, the propagation
//!   context, continuing an incoming trace as sentry-ruby does); 5 s to connect
//!   (TLS handshake included), 15 s to read, no redirects followed, no proxy; over HTTPS (the
//!   default base) with the peer verified against the system's CA store (`tls_config`);
//! - the answer: the body inflated as Net::HTTP inflates `gzip` and `deflate`, `presence || "{}"`,
//!   `JSON.parse` as json 2.18 parses (comments, big numbers, invalid UTF-8 in strings, nesting
//!   past 101 refused), a 2xx returned, anything else raised as `MoyasarClient::Error` once
//!   `data['message']` is read, which itself raises for a list or a number.
//!
//! [`Answer::Raised`] is an exception `MoyasarClient` does not wrap (a connection or timeout
//! error, `TypeError`, `NoMethodError`): the controllers do not rescue it, Rails answers 500 and
//! reports it to Sentry; it carries the class and message Ruby gives it (`net_error`,
//! `message_raise`).

use std::io::Read;
use std::time::Duration;

use axum::http::HeaderMap;
use base64::Engine;

use crate::effects::https::{native_roots, tls_config};
use crate::effects::sentry::{RequestTrace, Sentry};
use crate::effects::sentry_report::{Reporter, RubyError};

/// `MoyasarClient::BASE_URL`.
const BASE_URL: &str = "https://api.moyasar.com/v1";

/// What a call to Moyasar came to, as the caller sees it.
#[derive(Debug, Clone, PartialEq)]
pub enum Answer {
    /// A 2xx and its parsed body.
    Data(Rb),
    /// `MoyasarClient::Error` (a non-2xx, or a body that is not JSON) and its message: the actions
    /// rescue it and log the message.
    Error(String),
    /// Anything else Ruby raises on the way: Rails' 500.
    Raised(RubyError),
}

/// A Ruby value `JSON.parse` returns.
#[derive(Debug, Clone, PartialEq)]
pub enum Rb {
    Nil,
    True,
    False,
    /// An Integer, as its decimal text (`Integer#to_s`; big ones included).
    Int(String),
    Float(f64),
    /// A String's bytes (UTF-8, possibly invalid, as json keeps it).
    Str(Vec<u8>),
    Array(Vec<Rb>),
    /// A Hash, keys in insertion order (a repeated key keeps its place and takes the last value).
    Hash(Vec<(Vec<u8>, Rb)>),
}

/// Why Ruby raised: the exception's class, for the log.
pub type Raise = &'static str;

impl Rb {
    /// `value[key]` for a String `key`.
    pub fn index(&self, key: &str) -> Result<Option<Rb>, Raise> {
        match self {
            Rb::Hash(pairs) => Ok(pairs
                .iter()
                .find(|(k, _)| k == key.as_bytes())
                .map(|(_, v)| v.clone())),
            // `String#[](str)`: the argument when the string contains it.
            Rb::Str(text) => {
                if std::str::from_utf8(text).is_err() {
                    return Err("ArgumentError");
                }
                let found = text.windows(key.len()).any(|w| w == key.as_bytes());
                Ok(found.then(|| Rb::Str(key.as_bytes().to_vec())))
            }
            Rb::Array(_) | Rb::Int(_) => Err("TypeError"),
            Rb::Float(_) | Rb::Nil | Rb::True | Rb::False => Err("NoMethodError"),
        }
    }

    /// `value.fetch(key)` for a String `key`.
    pub fn fetch(&self, key: &str) -> Result<Rb, Raise> {
        match self {
            Rb::Hash(_) => self.index(key)?.ok_or("KeyError"),
            Rb::Array(_) => Err("TypeError"),
            _ => Err("NoMethodError"),
        }
    }

    /// `value == text` for a String `text`.
    pub fn is_str(value: Option<&Rb>, text: &str) -> bool {
        matches!(value, Some(Rb::Str(s)) if s == text.as_bytes())
    }

    /// `value.to_i`, as a number compared with an `i64` (`None`: an Integer past `i64`, which
    /// equals none of them).
    pub fn to_i(value: Option<&Rb>) -> Result<Option<i64>, Raise> {
        match value {
            None | Some(Rb::Nil) => Ok(Some(0)),
            Some(Rb::Int(text)) => Ok(text.parse().ok()),
            Some(Rb::Float(f)) => {
                if !f.is_finite() {
                    return Err("FloatDomainError");
                }
                let truncated = f.trunc();
                // Past i64 Ruby gives a Bignum, which equals no i64.
                Ok((truncated.abs() < 9.2e18).then_some(truncated as i64))
            }
            Some(Rb::Str(bytes)) => Ok(string_to_i(bytes)),
            Some(_) => Err("NoMethodError"),
        }
    }

    /// `value.to_s.upcase == text` for a non-empty ASCII upper-case `text`.
    pub fn upcase_is(value: Option<&Rb>, text: &str) -> Result<bool, Raise> {
        match value {
            Some(Rb::Str(bytes)) => match std::str::from_utf8(bytes) {
                Ok(s) => Ok(s.to_uppercase() == text),
                // `upcase` on a broken string.
                Err(_) => Err("ArgumentError"),
            },
            // `nil.to_s` is "", a number's or `true`'s text is no currency code, an Array's or
            // Hash's inspect starts with a bracket.
            _ => Ok(false),
        }
    }

    /// `to_s`, as string interpolation prints the value.
    pub fn to_s(&self) -> String {
        match self {
            Rb::Nil => String::new(),
            Rb::Str(bytes) => String::from_utf8_lossy(bytes).into_owned(),
            Rb::Array(_) | Rb::Hash(_) => self.inspect(),
            other => other.inspect(),
        }
    }

    /// `inspect` (Ruby 3.3): `nil`, `[1, "a"]`, `{"a"=>1}`, strings quoted with Ruby's escapes.
    pub fn inspect(&self) -> String {
        match self {
            Rb::Nil => "nil".into(),
            Rb::True => "true".into(),
            Rb::False => "false".into(),
            Rb::Int(text) => text.clone(),
            Rb::Float(f) => ruby_float(*f),
            Rb::Str(bytes) => inspect_str(bytes),
            Rb::Array(items) => format!(
                "[{}]",
                items.iter().map(Rb::inspect).collect::<Vec<_>>().join(", ")
            ),
            Rb::Hash(pairs) => format!(
                "{{{}}}",
                pairs
                    .iter()
                    .map(|(k, v)| format!("{}=>{}", inspect_str(k), v.inspect()))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }

    /// What `ActiveModel::Type::String` stores for the value (`update!` of a string column):
    /// `Ok(None)` for nil. `Err` for a value whose Ruby printout Rust does not reproduce (a Float,
    /// an Array, a Hash) or text Postgres refuses (not UTF-8, a NUL: Rails' write fails too).
    pub fn to_column(&self) -> Result<Option<String>, Unstored> {
        match self {
            Rb::Nil => Ok(None),
            Rb::True => Ok(Some("t".into())),
            Rb::False => Ok(Some("f".into())),
            Rb::Int(text) => Ok(Some(text.clone())),
            Rb::Str(bytes) => match String::from_utf8(bytes.clone()) {
                Ok(text) if !text.contains('\0') => Ok(Some(text)),
                _ => Err(Unstored::Refused),
            },
            Rb::Float(_) | Rb::Array(_) | Rb::Hash(_) => Err(Unstored::Unported),
        }
    }
}

/// Why a value cannot go into a string column as Rails would put it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unstored {
    /// Postgres refuses it (Rails raises on the write too).
    Refused,
    /// Rails stores Ruby's printout of it, which Rust does not make.
    Unported,
}

/// `Float#to_s`: `1.5`, `2.0`, `1.0e+20` from 1e16 up, `1.0e-05` under 1e-4, `Infinity`, `NaN`.
fn ruby_float(f: f64) -> String {
    if f.is_nan() {
        return "NaN".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    let abs = f.abs();
    if abs != 0.0 && !(1e-4..1e16).contains(&abs) {
        let text = format!("{f:e}");
        let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
        let mantissa = if mantissa.contains('.') {
            mantissa.to_string()
        } else {
            format!("{mantissa}.0")
        };
        let (sign, digits) = match exponent.strip_prefix('-') {
            Some(digits) => ('-', digits),
            None => ('+', exponent),
        };
        return format!("{mantissa}e{sign}{digits:0>2}");
    }
    let text = f.to_string();
    if text.contains('.') {
        text
    } else {
        format!("{text}.0")
    }
}

/// `String#inspect` for a UTF-8 string (bytes that are not UTF-8 as `\xFF`).
fn inspect_str(bytes: &[u8]) -> String {
    let mut out = String::from("\"");
    let mut rest = bytes;
    while !rest.is_empty() {
        let (valid, bad) = match std::str::from_utf8(rest) {
            Ok(text) => (text, &[][..]),
            Err(e) => {
                let (good, bad) = rest.split_at(e.valid_up_to());
                let len = e.error_len().unwrap_or(bad.len());
                (std::str::from_utf8(good).unwrap_or_default(), &bad[..len])
            }
        };
        let mut chars = valid.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\t' => out.push_str("\\t"),
                '\r' => out.push_str("\\r"),
                '\x0c' => out.push_str("\\f"),
                '\x0b' => out.push_str("\\v"),
                '\x07' => out.push_str("\\a"),
                '\x08' => out.push_str("\\b"),
                '\x1b' => out.push_str("\\e"),
                '#' if matches!(chars.peek(), Some('{' | '$' | '@')) => out.push_str("\\#"),
                c if (c as u32) < 0x20 || c == '\x7f' => {
                    out.push_str(&format!("\\u{:04X}", c as u32));
                }
                c => out.push(c),
            }
        }
        for b in bad {
            out.push_str(&format!("\\x{b:02X}"));
        }
        rest = &rest[valid.len() + bad.len()..];
    }
    out.push('"');
    out
}

/// `String#to_i`: leading whitespace, a sign, digits with single `_` between them.
fn string_to_i(bytes: &[u8]) -> Option<i64> {
    let mut i = 0;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r') {
        i += 1;
    }
    let negative = match bytes.get(i) {
        Some(b'-') => {
            i += 1;
            true
        }
        Some(b'+') => {
            i += 1;
            false
        }
        _ => false,
    };
    let mut value: i128 = 0;
    let mut big = false;
    let mut last_digit = false;
    while i < bytes.len() {
        match bytes[i] {
            b @ b'0'..=b'9' => {
                if !big {
                    value = value * 10 + i128::from(b - b'0');
                    big = value > i128::from(i64::MAX) + 1;
                }
                last_digit = true;
            }
            b'_' if last_digit && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) => {
                last_digit = false;
            }
            _ => break,
        }
        i += 1;
    }
    if big {
        return None;
    }
    let value = if negative { -value } else { value };
    i64::try_from(value).ok()
}

/// `JSON.parse(text)` (json 2.18, default options): `None` for `JSON::ParserError`.
pub fn parse(text: &[u8]) -> Option<Rb> {
    let mut parser = Parser { text, at: 0 };
    parser.space()?;
    let value = parser.value(0)?;
    parser.space()?;
    (parser.at == text.len()).then_some(value)
}

/// json 2.18 nests 101 deep and refuses the 102nd (`max_nesting: 100`).
const MAX_DEPTH: usize = 101;

struct Parser<'a> {
    text: &'a [u8],
    at: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.get(self.at).copied()
    }

    /// Whitespace and comments (`/* */`, `//` to the end of the line).
    fn space(&mut self) -> Option<()> {
        loop {
            match self.peek() {
                Some(b' ' | b'\t' | b'\r' | b'\n') => self.at += 1,
                Some(b'/') => match self.text.get(self.at + 1) {
                    Some(b'*') => {
                        let rest = &self.text[self.at + 2..];
                        let end = rest.windows(2).position(|w| w == b"*/")?;
                        self.at += 2 + end + 2;
                    }
                    Some(b'/') => {
                        let rest = &self.text[self.at + 2..];
                        self.at += 2 + rest.iter().position(|&b| b == b'\n').unwrap_or(rest.len());
                    }
                    _ => return None,
                },
                _ => return Some(()),
            }
        }
    }

    fn value(&mut self, depth: usize) -> Option<Rb> {
        match self.peek()? {
            b'{' => self.object(depth + 1),
            b'[' => self.array(depth + 1),
            b'"' => self.string().map(Rb::Str),
            b'-' | b'0'..=b'9' => self.number(),
            _ => {
                for (word, value) in [("true", Rb::True), ("false", Rb::False), ("null", Rb::Nil)] {
                    if self.text[self.at..].starts_with(word.as_bytes()) {
                        self.at += word.len();
                        return Some(value);
                    }
                }
                None
            }
        }
    }

    fn array(&mut self, depth: usize) -> Option<Rb> {
        if depth > MAX_DEPTH {
            return None;
        }
        self.at += 1;
        let mut items = Vec::new();
        self.space()?;
        if self.peek()? == b']' {
            self.at += 1;
            return Some(Rb::Array(items));
        }
        loop {
            self.space()?;
            items.push(self.value(depth)?);
            self.space()?;
            match self.peek()? {
                b',' => self.at += 1,
                b']' => {
                    self.at += 1;
                    return Some(Rb::Array(items));
                }
                _ => return None,
            }
        }
    }

    fn object(&mut self, depth: usize) -> Option<Rb> {
        if depth > MAX_DEPTH {
            return None;
        }
        self.at += 1;
        let mut pairs: Vec<(Vec<u8>, Rb)> = Vec::new();
        self.space()?;
        if self.peek()? == b'}' {
            self.at += 1;
            return Some(Rb::Hash(pairs));
        }
        loop {
            self.space()?;
            if self.peek()? != b'"' {
                return None;
            }
            let key = self.string()?;
            self.space()?;
            if self.peek()? != b':' {
                return None;
            }
            self.at += 1;
            self.space()?;
            let value = self.value(depth)?;
            match pairs.iter_mut().find(|(k, _)| *k == key) {
                Some(pair) => pair.1 = value,
                None => pairs.push((key, value)),
            }
            self.space()?;
            match self.peek()? {
                b',' => self.at += 1,
                b'}' => {
                    self.at += 1;
                    return Some(Rb::Hash(pairs));
                }
                _ => return None,
            }
        }
    }

    fn hex4(&mut self) -> Option<u32> {
        let digits = self.text.get(self.at..self.at + 4)?;
        if !digits.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        self.at += 4;
        u32::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
    }

    fn string(&mut self) -> Option<Vec<u8>> {
        self.at += 1;
        let mut out = Vec::new();
        loop {
            let b = self.peek()?;
            self.at += 1;
            match b {
                b'"' => return Some(out),
                0x00..=0x1f => return None,
                b'\\' => {
                    let escape = self.peek()?;
                    self.at += 1;
                    match escape {
                        b'"' | b'\\' | b'/' => out.push(escape),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0c),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            let unit = self.hex4()?;
                            let code = if (0xd800..0xdc00).contains(&unit) {
                                // A high surrogate needs its low one right after.
                                if self.text.get(self.at..self.at + 2)? != b"\\u" {
                                    return None;
                                }
                                self.at += 2;
                                let low = self.hex4()?;
                                if !(0xdc00..0xe000).contains(&low) {
                                    return None;
                                }
                                0x10000 + ((unit - 0xd800) << 10) + (low - 0xdc00)
                            } else {
                                unit
                            };
                            encode_utf8(code, &mut out);
                        }
                        _ => return None,
                    }
                }
                _ => out.push(b),
            }
        }
    }

    fn number(&mut self) -> Option<Rb> {
        let start = self.at;
        if self.peek() == Some(b'-') {
            self.at += 1;
        }
        match self.peek()? {
            b'0' => self.at += 1,
            b'1'..=b'9' => self.digits(),
            _ => return None,
        }
        let mut float = false;
        if self.peek() == Some(b'.') {
            float = true;
            self.at += 1;
            if !self.peek()?.is_ascii_digit() {
                return None;
            }
            self.digits();
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            float = true;
            self.at += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.at += 1;
            }
            if !self.peek()?.is_ascii_digit() {
                return None;
            }
            self.digits();
        }
        // A number runs into the next token only through whitespace or punctuation.
        if self
            .peek()
            .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
        {
            return None;
        }
        let text = std::str::from_utf8(&self.text[start..self.at]).ok()?;
        if float {
            return text.parse::<f64>().ok().map(Rb::Float);
        }
        // `Integer#to_s`: "-0" is 0.
        if text == "-0" {
            return Some(Rb::Int("0".into()));
        }
        Some(Rb::Int(text.to_string()))
    }

    fn digits(&mut self) {
        while self.peek().is_some_and(|b| b.is_ascii_digit()) {
            self.at += 1;
        }
    }
}

/// A code point as Ruby's json writes it: UTF-8, lone low surrogates included (3 bytes).
fn encode_utf8(code: u32, out: &mut Vec<u8>) {
    let byte = |v: u32| u8::try_from(v & 0xff).unwrap_or_default();
    match code {
        0..=0x7f => out.push(byte(code)),
        0x80..=0x7ff => out.extend([byte(0xc0 | (code >> 6)), byte(0x80 | (code & 0x3f))]),
        0x800..=0xffff => out.extend([
            byte(0xe0 | (code >> 12)),
            byte(0x80 | ((code >> 6) & 0x3f)),
            byte(0x80 | (code & 0x3f)),
        ]),
        _ => out.extend([
            byte(0xf0 | (code >> 18)),
            byte(0x80 | ((code >> 12) & 0x3f)),
            byte(0x80 | ((code >> 6) & 0x3f)),
            byte(0x80 | (code & 0x3f)),
        ]),
    }
}

/// `ERB::Util.url_encode`: every byte but `a-zA-Z0-9_.~-` as `%XX`.
pub fn url_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'~' | b'-') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The client, as `MoyasarClient.new` reads its settings.
pub struct Moyasar {
    /// `MOYASAR_API_URL`: `http[s]://host[:port][/path]`, the port always written.
    base: String,
    /// `Host` as Net::HTTP writes it: the port only when it is not the scheme's (80, 443).
    host: String,
    /// The host and port as Net::HTTP names them in its errors.
    address: (String, u16),
    authorization: String,
    sentry: Sentry,
    reporter: Option<Reporter>,
    client: reqwest::Client,
    /// `http_proxy` and the client that goes through it, for the calls `NetProxy::applies` to.
    proxy: Option<(NetProxy, reqwest::Client)>,
}

impl Moyasar {
    /// `Err` (the units stay off) for a blank `MOYASAR_SECRET_KEY` (`MoyasarClient.new` raises,
    /// which the actions answer before any write Rust could share), a base Ruby's `URI` might
    /// read otherwise, an `http_proxy` Rust reads otherwise (`NetProxy::from_env`), or a Sentry
    /// setup Rust reads otherwise (`Sentry::from_env`).
    pub fn from_env(env: &impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        Self::with_roots(env, native_roots)
    }

    /// `from_env` trusting the CAs `roots` gives (read only once the rest is settled).
    fn with_roots(
        env: &impl Fn(&str) -> Option<String>,
        roots: impl FnOnce() -> rustls::RootCertStore,
    ) -> Result<Self, String> {
        let key = env("MOYASAR_SECRET_KEY").unwrap_or_default();
        if key.chars().all(char::is_whitespace) {
            return Err("MOYASAR_SECRET_KEY is not set".into());
        }
        let base = env("MOYASAR_API_URL").unwrap_or_else(|| BASE_URL.into());
        let (scheme, rest, default_port) = if let Some(rest) = base.strip_prefix("https://") {
            ("https", rest, 443)
        } else if let Some(rest) = base.strip_prefix("http://") {
            ("http", rest, 80)
        } else {
            return Err(format!("MOYASAR_API_URL {base:?}: not http:// or https://"));
        };
        let (authority, path) = match rest.find('/') {
            Some(at) => rest.split_at(at),
            None => (rest, ""),
        };
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => (host, port.parse::<u16>().map_err(|e| e.to_string())?),
            None => (authority, default_port),
        };
        let plain = |text: &str, extra: &[u8]| {
            text.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || extra.contains(&b))
        };
        if host.is_empty() || !plain(host, b"") || !plain(path, b"/_~") || path.ends_with('/') {
            return Err(format!("MOYASAR_API_URL {base:?}: not a plain URL"));
        }
        // `Net::HTTP#proxy_uri` reads `http_proxy` (then `HTTP_PROXY`) for both schemes
        // (`NetProxy`); with neither set Rust connects directly, as Net::HTTP does.
        let proxy = NetProxy::from_env(env)?;
        let sentry = Sentry::from_env(env)?;
        let reporter = Reporter::from_sentry(&sentry)?;
        let credentials = base64::engine::general_purpose::STANDARD.encode(format!("{key}:"));
        let roots = roots();
        let builder = || {
            reqwest::Client::builder()
                .use_preconfigured_tls(tls_config(roots.clone()))
                .no_proxy()
                .connect_timeout(Duration::from_secs(5))
                .read_timeout(Duration::from_secs(15))
                .redirect(reqwest::redirect::Policy::none())
                .pool_max_idle_per_host(0)
        };
        let client = builder().build().map_err(|e| e.to_string())?;
        let proxy = match proxy {
            None => None,
            Some(proxy) => {
                let through = reqwest::Proxy::all(&proxy.url).map_err(|e| e.to_string())?;
                let client = builder()
                    .proxy(through)
                    .build()
                    .map_err(|e| e.to_string())?;
                Some((proxy, client))
            }
        };
        Ok(Self {
            host: if port == default_port {
                host.to_string()
            } else {
                format!("{host}:{port}")
            },
            base: format!("{scheme}://{host}:{port}{path}"),
            address: (host.to_string(), port),
            authorization: format!("Basic {credentials}"),
            sentry,
            reporter,
            client,
            proxy,
        })
    }

    /// The trace Rails' Sentry middleware starts for the request (`None`: Rust cannot tell what
    /// the sampler returns for it, so Rails answers).
    pub fn trace(&self, headers: &HeaderMap) -> Option<RequestTrace<'_>> {
        self.sentry.request(headers)
    }

    /// Where the actions report what they log and raise: `None` while Sentry sends nothing.
    pub fn reporter(&self) -> Option<&Reporter> {
        self.reporter.as_ref()
    }

    /// `create_invoice(...)`: `body` is the request's JSON.
    pub async fn create_invoice(&self, body: String, trace: &RequestTrace<'_>) -> Answer {
        self.request(reqwest::Method::POST, "/invoices", Some(body), trace)
            .await
    }

    /// `fetch_invoice(id)`.
    pub async fn fetch_invoice(&self, id: &str, trace: &RequestTrace<'_>) -> Answer {
        let path = format!("/invoices/{}", url_encode(id));
        self.request(reqwest::Method::GET, &path, None, trace).await
    }

    async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<String>,
        trace: &RequestTrace<'_>,
    ) -> Answer {
        // The Net::HTTP patch: an `http.client` span's headers (tracing), else the request's
        // propagation context.
        let trace = trace.http_client_headers();
        let header = |name: &str| {
            trace
                .get(name)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string()
        };
        // Through `http_proxy` when Net::HTTP would be: it then connects to the proxy, and its
        // errors name the proxy's address.
        let (client, (host, port)) = match &self.proxy {
            Some((proxy, client)) if proxy.applies(&self.address.0, self.address.1).await => {
                (client, (&proxy.address.0, proxy.address.1))
            }
            _ => (&self.client, (&self.address.0, self.address.1)),
        };
        // `transport_request` retries an idempotent request (GET) once, on a new connection, after
        // an EOF, a reset, a broken pipe or a read timeout; never a POST.
        let attempts = if method == reqwest::Method::GET { 2 } else { 1 };
        let mut attempt = 0;
        let (status, encoding, raw) = loop {
            attempt += 1;
            let mut request = client
                .request(method.clone(), format!("{}{path}", self.base))
                .header("Accept-Encoding", "gzip;q=1.0,deflate;q=0.6,identity;q=0.3")
                .header("Accept", "application/json")
                .header("User-Agent", "Ruby")
                .header("Host", &self.host)
                .header("Authorization", &self.authorization);
            if let Some(body) = &body {
                request = request
                    .header("Content-Type", "application/json")
                    .body(body.clone());
            }
            request = request.header("Sentry-Trace", header("sentry-trace"));
            // A continued trace with an empty incoming baggage sends none (as sentry-ruby).
            if trace.contains_key("baggage") {
                request = request.header("Baggage", header("baggage"));
            }
            let result = match request.send().await {
                Ok(response) => {
                    let status = response.status().as_u16();
                    let encoding = response
                        .headers()
                        .get(reqwest::header::CONTENT_ENCODING)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_ascii_lowercase);
                    response.bytes().await.map(|raw| (status, encoding, raw))
                }
                Err(why) => Err(why),
            };
            match result {
                Ok(done) => break done,
                Err(why) => {
                    let error = net_error(&why, host, port);
                    let retried = matches!(
                        error.class(),
                        "EOFError" | "Errno::ECONNRESET" | "Errno::EPIPE" | "Net::ReadTimeout"
                    ) && !why.is_connect();
                    if attempt < attempts && retried {
                        continue;
                    }
                    return Answer::Raised(error);
                }
            }
        };
        match inflate(encoding.as_deref(), &raw) {
            Some(body) => answer(status, &body),
            None => Answer::Raised(RubyError::new("Zlib::DataError", "incorrect header check")),
        }
    }
}

/// `http_proxy` as Net::HTTP reads it for a request (`Net::HTTP#proxy_uri`, which asks
/// `URI::Generic#find_proxy` of an `http://` URI to the target, whatever the target's scheme):
/// `http_proxy`, else `HTTP_PROXY`; none for a target whose address is a loopback one
/// (`/\A127\.|\A::1\z/`) or that `no_proxy` (else `NO_PROXY`) names (`URI::Generic.use_proxy?`).
/// Through it a plain HTTP call is sent whole to the proxy and an HTTPS one tunnels with
/// `CONNECT`, as reqwest does too.
#[derive(Debug, Clone, PartialEq, Eq)]
struct NetProxy {
    /// `http://host:port`.
    url: String,
    /// The proxy's host and port, as Net::HTTP names them in its errors.
    address: (String, u16),
    no_proxy: Option<String>,
}

impl NetProxy {
    /// `Ok(None)` with no proxy set; `Err` (the units stay off) for a setting Rust does not read
    /// as Ruby does: a CGI environment (`REQUEST_METHOD`, where Ruby reads `CGI_HTTP_PROXY`), a
    /// proxy that is not a plain `http://host[:port][/]` (credentials included), or a `no_proxy`
    /// entry with a mask `IPAddr` reads and Rust does not.
    fn from_env(env: &impl Fn(&str) -> Option<String>) -> Result<Option<Self>, String> {
        let set = |name: &str| env(name).filter(|v| !v.is_empty());
        let Some((name, value)) = ["http_proxy", "HTTP_PROXY"]
            .into_iter()
            .find_map(|name| env(name).map(|value| (name, value)))
        else {
            return Ok(None);
        };
        if value.is_empty() {
            return Ok(None);
        }
        if env("REQUEST_METHOD").is_some() {
            return Err("REQUEST_METHOD is set: Ruby reads the proxy as CGI does".into());
        }
        let refused = || format!("{name} {value:?}: not a plain http://host[:port] proxy");
        let rest = value.strip_prefix("http://").ok_or_else(refused)?;
        let authority = rest.strip_suffix('/').unwrap_or(rest);
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => (host, port.parse::<u16>().map_err(|_| refused())?),
            None => (authority, 80),
        };
        let plain = !host.is_empty()
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
        if !plain {
            return Err(refused());
        }
        let no_proxy = set("no_proxy").or_else(|| set("NO_PROXY"));
        if let Some(list) = &no_proxy {
            for (entry, _) in no_proxy_entries(list) {
                if let Some((_, mask)) = entry.split_once('/')
                    && (mask.is_empty() || !mask.bytes().all(|b| b.is_ascii_digit()))
                {
                    return Err(format!(
                        "no_proxy entry {entry:?}: a mask Rust does not read"
                    ));
                }
            }
        }
        Ok(Some(Self {
            url: format!("http://{host}:{port}"),
            address: (host.to_string(), port),
            no_proxy,
        }))
    }

    /// Whether a call to `host:port` goes through the proxy (`find_proxy` returns it).
    async fn applies(&self, host: &str, port: u16) -> bool {
        // `IPSocket.getaddress(hostname)`: the first address, `nil` when it does not resolve.
        let addr = tokio::net::lookup_host((host, port))
            .await
            .ok()
            .and_then(|mut addrs| addrs.next())
            .map(|addr| addr.ip());
        self.applies_to(host, addr, port)
    }

    fn applies_to(&self, host: &str, addr: Option<std::net::IpAddr>, port: u16) -> bool {
        if let Some(addr) = addr {
            let text = addr.to_string();
            if text.starts_with("127.") || text == "::1" {
                return false;
            }
        }
        match &self.no_proxy {
            Some(list) => use_proxy(host, addr, port, list),
            None => true,
        }
    }
}

/// `no_proxy.scan(/([^:,\s]+)(?::(\d+))?/)`: each host and its port, if any.
fn no_proxy_entries(list: &str) -> Vec<(&str, Option<&str>)> {
    let separator = |c: char| c == ':' || c == ',' || c.is_whitespace();
    let mut out = Vec::new();
    let mut rest = list;
    loop {
        let Some(start) = rest.find(|c: char| !separator(c)) else {
            return out;
        };
        rest = &rest[start..];
        let end = rest.find(separator).unwrap_or(rest.len());
        let host = &rest[..end];
        rest = &rest[end..];
        let mut port = None;
        if let Some(after) = rest.strip_prefix(':') {
            let digits = after
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(after.len());
            if digits > 0 {
                port = Some(&after[..digits]);
                rest = &after[digits..];
            }
        }
        out.push((host, port));
    }
}

/// `URI::Generic.use_proxy?(hostname, addr, port, no_proxy)`.
fn use_proxy(host: &str, addr: Option<std::net::IpAddr>, port: u16, list: &str) -> bool {
    let host = host.to_lowercase();
    let dothost = format!(".{host}");
    for (p_host, p_port) in no_proxy_entries(list) {
        // `p_port.to_i`: the digits as a number (a large one matches no port).
        if p_port.is_some_and(|p| p.parse::<u32>().ok() != Some(u32::from(port))) {
            continue;
        }
        let p_lower = p_host.to_lowercase();
        if p_lower.starts_with('.') {
            if host.ends_with(&p_lower) {
                return false;
            }
        } else if dothost.ends_with(&format!(".{p_lower}")) {
            return false;
        }
        if let (Some(addr), Some(range)) = (addr, ip_range(p_host))
            && range.contains(addr)
        {
            return false;
        }
    }
    true
}

/// An address or `address/prefix` as `IPAddr.new` reads it; `None` where it raises
/// (`InvalidAddressError`: a host name).
struct IpRange {
    base: std::net::IpAddr,
    prefix: u32,
}

fn ip_range(text: &str) -> Option<IpRange> {
    let (addr, prefix) = match text.split_once('/') {
        Some((addr, prefix)) => (addr, Some(prefix.parse::<u32>().ok()?)),
        None => (text, None),
    };
    let addr = addr
        .strip_prefix('[')
        .and_then(|a| a.strip_suffix(']'))
        .unwrap_or(addr);
    let base: std::net::IpAddr = addr.parse().ok()?;
    let bits = if base.is_ipv4() { 32 } else { 128 };
    let prefix = prefix.unwrap_or(bits);
    (prefix <= bits).then_some(IpRange { base, prefix })
}

impl IpRange {
    /// `IPAddr#include?`: same family, same leading `prefix` bits.
    fn contains(&self, addr: std::net::IpAddr) -> bool {
        let masked = |bits: u128, width: u32| {
            if self.prefix == 0 {
                0
            } else {
                bits >> (width - self.prefix)
            }
        };
        match (self.base, addr) {
            (std::net::IpAddr::V4(a), std::net::IpAddr::V4(b)) => {
                masked(u128::from(u32::from(a)), 32) == masked(u128::from(u32::from(b)), 32)
            }
            (std::net::IpAddr::V6(a), std::net::IpAddr::V6(b)) => {
                masked(u128::from(a), 128) == masked(u128::from(b), 128)
            }
            _ => false,
        }
    }
}

/// Net::HTTP's `inflater`: `gzip`, `x-gzip` and `deflate` through zlib (gzip or zlib headers
/// both read), anything else as it came. `None` when zlib fails.
pub(crate) fn inflate(encoding: Option<&str>, raw: &[u8]) -> Option<Vec<u8>> {
    match encoding {
        Some("gzip" | "x-gzip" | "deflate") if !raw.is_empty() => {
            let mut out = Vec::new();
            if raw.starts_with(&[0x1f, 0x8b]) {
                flate2::read::MultiGzDecoder::new(raw)
                    .read_to_end(&mut out)
                    .ok()?;
            } else {
                flate2::read::ZlibDecoder::new(raw)
                    .read_to_end(&mut out)
                    .ok()?;
            }
            Some(out)
        }
        _ => Some(raw.to_vec()),
    }
}

/// `MoyasarClient#request` from the status and the body on.
pub fn answer(status: u16, body: &[u8]) -> Answer {
    // `res.body.presence || "{}"` (the body is binary: ASCII whitespace only).
    let blank = body
        .iter()
        .all(|b| matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r'));
    let data = if blank {
        Rb::Hash(Vec::new())
    } else {
        match parse(body) {
            Some(data) => data,
            None => return Answer::Error(format!("Moyasar {status}: response was not JSON")),
        }
    };
    if (200..300).contains(&status) {
        return Answer::Data(data);
    }
    // `"Moyasar #{res.code}: #{data['message'] || res.body.to_s.truncate(200)}"`.
    match data.index("message") {
        Ok(Some(message)) if !matches!(message, Rb::Nil | Rb::False) => {
            Answer::Error(format!("Moyasar {status}: {}", message.to_s()))
        }
        Ok(_) => Answer::Error(format!("Moyasar {status}: {}", truncate(body, 200))),
        Err(raise) => Answer::Raised(message_raise(raise, &data)),
    }
}

/// `String#truncate(limit)` on the body Net::HTTP returns (binary: counted in bytes), shown as
/// UTF-8 (sentry-ruby's `encode_to_utf_8` replaces what is not).
fn truncate(body: &[u8], limit: usize) -> String {
    if body.len() <= limit {
        return String::from_utf8_lossy(body).into_owned();
    }
    format!("{}...", String::from_utf8_lossy(&body[..limit - 3]))
}

/// The line of moyasar_client.rb error_highlight quotes for `data['message']` (checked against
/// the source in `purchase::tests::copies_what_rails_declares`).
const MESSAGE_LINE: &str = "      raise Error, \"Moyasar #{res.code}: #{data['message'] || res.body.to_s.truncate(200)}\" unless res.is_a?(Net::HTTPSuccess)";

/// What `data['message']` raises for a body that is not a Hash or String, as Ruby 3.3 words it
/// with error_highlight's snippet (`detailed_message(highlight: false)`).
fn message_raise(raise: &str, data: &Rb) -> RubyError {
    let snippet = |column: usize, width: usize| {
        format!(
            "\n\n{MESSAGE_LINE}\n{}{}",
            " ".repeat(column),
            "^".repeat(width)
        )
    };
    let receiver = match data {
        Rb::Nil => "nil",
        Rb::True => "true",
        Rb::False => "false",
        _ => "an instance of Float",
    };
    match raise {
        "TypeError" => RubyError::new(
            "TypeError",
            format!(
                "no implicit conversion of String into Integer{}",
                snippet(48, 9)
            ),
        ),
        "NoMethodError" => RubyError::new(
            "NoMethodError",
            format!("undefined method `[]' for {receiver}{}", snippet(47, 11)),
        ),
        other => RubyError::new(other, "invalid byte sequence in UTF-8"),
    }
}

/// The exception Net::HTTP raises for a failed call, as Ruby 3.3 words it: a refused connection
/// (`Errno::ECONNREFUSED`, wrapped by "Failed to open TCP connection"), an unknown host
/// (`Socket::ResolutionError`, wrapped the same), the open and read timeouts, a connection closed
/// before the answer (`EOFError`) or reset, a TLS failure (`OpenSSL::SSL::SSLError`, with rustls'
/// reason in place of OpenSSL's).
pub fn net_error(why: &reqwest::Error, host: &str, port: u16) -> RubyError {
    let opening = |class: &str, message: String| {
        RubyError::new(
            class,
            format!("Failed to open TCP connection to {host}:{port} ({message})"),
        )
        .caused_by(RubyError::new(class, message))
    };
    let mut io_kind = None;
    let mut tls = None;
    let mut incomplete = false;
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(why);
    while let Some(error) = source {
        // An io::Error's `source` skips the error it wraps (often another io::Error).
        let mut io = error.downcast_ref::<std::io::Error>();
        while let Some(inner) = io {
            if inner.kind() != std::io::ErrorKind::Other {
                io_kind.get_or_insert(inner.kind());
            }
            let wrapped = inner.get_ref();
            if let Some(rustls) = wrapped.and_then(|e| e.downcast_ref::<rustls::Error>()) {
                tls.get_or_insert_with(|| rustls.to_string());
            }
            io = wrapped.and_then(|e| e.downcast_ref::<std::io::Error>());
        }
        if let Some(rustls) = error.downcast_ref::<rustls::Error>() {
            tls.get_or_insert_with(|| rustls.to_string());
        }
        if let Some(hyper) = error.downcast_ref::<hyper::Error>() {
            incomplete |= hyper.is_incomplete_message();
        }
        source = error.source();
    }
    let text = format!("{why:?}");
    if let Some(reason) = tls {
        return RubyError::new(
            "OpenSSL::SSL::SSLError",
            format!("SSL_connect returned=1 errno=0 state=error: {reason}"),
        );
    }
    if why.is_timeout() {
        if why.is_connect() {
            return opening("Net::OpenTimeout", "execution expired".into());
        }
        return RubyError::new(
            "Net::ReadTimeout",
            "Net::ReadTimeout with #<TCPSocket:(closed)>",
        );
    }
    match io_kind {
        Some(std::io::ErrorKind::ConnectionRefused) => {
            return opening(
                "Errno::ECONNREFUSED",
                format!("Connection refused - connect(2) for \"{host}\" port {port}"),
            );
        }
        Some(std::io::ErrorKind::ConnectionReset) => {
            return RubyError::new("Errno::ECONNRESET", "Connection reset by peer");
        }
        Some(std::io::ErrorKind::UnexpectedEof) => {
            return RubyError::new("EOFError", "end of file reached");
        }
        _ => {}
    }
    if incomplete || text.contains("IncompleteMessage") {
        return RubyError::new("EOFError", "end of file reached");
    }
    if why.is_connect() && text.contains("dns error") {
        return opening(
            "Socket::ResolutionError",
            "getaddrinfo: Name or service not known".into(),
        );
    }
    RubyError::new("SocketError", why.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(text: &str) -> Rb {
        Rb::Str(text.as_bytes().to_vec())
    }

    fn hash(pairs: &[(&str, Rb)]) -> Rb {
        Rb::Hash(
            pairs
                .iter()
                .map(|(k, v)| (k.as_bytes().to_vec(), v.clone()))
                .collect(),
        )
    }

    #[test]
    fn reports_with_a_dsn() {
        let env = |dsn: &'static str| {
            move |name: &str| match name {
                "MOYASAR_SECRET_KEY" => Some("sk_test".to_string()),
                "MOYASAR_API_URL" => Some("http://127.0.0.1:4010/v1".to_string()),
                "SENTRY_DSN" => Some(dsn.to_string()),
                "RAILS_ENV" => Some("production".to_string()),
                "SENTRY_RELEASE" => Some("r1".to_string()),
                _ => None,
            }
        };
        let off = Moyasar::from_env(&env("")).expect("loads");
        assert!(off.reporter().is_none());
        assert!(Moyasar::from_env(&env("  ")).is_ok());
        // With a DSN the units run and report what Rails would report.
        let on = Moyasar::from_env(&env("https://key@o1.ingest.sentry.io/2")).expect("loads");
        assert!(on.reporter().is_some());
    }

    #[test]
    fn reads_the_base_as_net_http_does() {
        let env = |base: Option<&'static str>, proxy: Option<&'static str>| {
            move |name: &str| match name {
                "MOYASAR_SECRET_KEY" => Some("sk_test".to_string()),
                "MOYASAR_API_URL" => base.map(str::to_string),
                "http_proxy" => proxy.map(str::to_string),
                "RAILS_ENV" => Some("production".to_string()),
                _ => None,
            }
        };
        let read = |base, proxy| {
            Moyasar::from_env(&env(base, proxy)).map(|m| (m.base.clone(), m.host.clone()))
        };
        // Production: no MOYASAR_API_URL, `BASE_URL` over HTTPS.
        assert_eq!(
            read(None, None),
            Ok((
                "https://api.moyasar.com:443/v1".to_string(),
                "api.moyasar.com".to_string()
            ))
        );
        assert_eq!(
            read(Some("https://localhost:8443/v1"), None),
            Ok((
                "https://localhost:8443/v1".to_string(),
                "localhost:8443".to_string()
            ))
        );
        // The port Net::HTTP leaves out of `Host` is the scheme's.
        assert_eq!(
            read(Some("https://h.test:80"), None).map(|(_, host)| host),
            Ok("h.test:80".to_string())
        );
        assert_eq!(
            read(Some("http://127.0.0.1:4010/v1"), None),
            Ok((
                "http://127.0.0.1:4010/v1".to_string(),
                "127.0.0.1:4010".to_string()
            ))
        );
        assert_eq!(
            read(Some("http://h.test"), None).map(|(_, host)| host),
            Ok("h.test".to_string())
        );
        for refused in [
            "ftp://h.test/v1",
            "HTTPS://h.test/v1",
            "https://u@h.test/v1",
            "https://h.test/v1/",
            "https://h.test:x/v1",
            "https://[::1]/v1",
            "https://h.test/v1?a",
        ] {
            assert!(read(Some(refused), None).is_err(), "{refused}");
        }
        assert!(read(None, Some("")).is_ok());
        // A proxy Net::HTTP would go through: the same base, reached through it.
        assert!(read(None, Some("http://proxy.test:3128")).is_ok());
        for refused in [
            "proxy.test:3128",
            "https://proxy.test:3128",
            "http://u:p@proxy.test:3128",
            "http://proxy.test:x",
        ] {
            assert!(
                read(None, Some(refused)).is_err_and(|why| why.contains("http_proxy")),
                "{refused}"
            );
        }
    }

    #[test]
    fn reads_the_proxy_as_find_proxy_does() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| v.to_string())
            }
        };
        let read = |pairs| NetProxy::from_env(&env(pairs));
        assert_eq!(read(&[]), Ok(None));
        assert_eq!(read(&[("http_proxy", "")]), Ok(None));
        // `https_proxy` is not read: Net::HTTP asks for an http:// URI's proxy.
        assert_eq!(read(&[("https_proxy", "http://p.test:1")]), Ok(None));
        let proxy = read(&[("HTTP_PROXY", "http://p.test:3128/")])
            .expect("reads")
            .expect("a proxy");
        assert_eq!(proxy.url, "http://p.test:3128");
        assert_eq!(proxy.address, ("p.test".to_string(), 3128));
        let proxy = read(&[
            ("http_proxy", "http://p.test"),
            ("HTTP_PROXY", "http://q.test"),
        ])
        .expect("reads")
        .expect("a proxy");
        assert_eq!(proxy.address, ("p.test".to_string(), 80));
        assert!(read(&[("http_proxy", "http://p.test"), ("REQUEST_METHOD", "GET")]).is_err());
        assert!(
            read(&[
                ("http_proxy", "http://p.test"),
                ("no_proxy", "10.0.0.0/255.0.0.0")
            ])
            .is_err()
        );

        let with = |no_proxy: &str| NetProxy {
            url: "http://p.test:3128".into(),
            address: ("p.test".into(), 3128),
            no_proxy: Some(no_proxy.to_string()),
        };
        let ip = |text: &str| Some(text.parse::<std::net::IpAddr>().expect("an address"));
        let all = NetProxy {
            no_proxy: None,
            ..with("")
        };
        assert!(all.applies_to("sink", None, 80));
        assert!(!all.applies_to("localhost", ip("127.0.0.1"), 80));
        assert!(!all.applies_to("localhost", ip("::1"), 80));
        let list = with(
            "localhost,127.0.0.0/8,::1,.svc.cluster.local,api.moyasar.com:8443,10.0.0.0/8 Example.TEST",
        );
        assert!(list.applies_to("sink", None, 80));
        assert!(!list.applies_to("LOCALHOST", None, 80));
        assert!(!list.applies_to("a.svc.cluster.local", None, 443));
        assert!(list.applies_to("svc.cluster.local", None, 443));
        assert!(!list.applies_to("api.moyasar.com", None, 8443));
        assert!(list.applies_to("api.moyasar.com", ip("93.184.216.34"), 443));
        assert!(!list.applies_to("www.example.test", None, 443));
        assert!(list.applies_to("myexample.test", None, 443));
        assert!(!list.applies_to("internal", ip("10.1.2.3"), 443));
        assert!(list.applies_to("internal", ip("11.1.2.3"), 443));
        assert_eq!(
            no_proxy_entries("a:80, ::1 ,b:x"),
            vec![("a", Some("80")), ("1", None), ("b", None), ("x", None)]
        );
    }

    /// A Moyasar over TLS on 127.0.0.1 for `localhost`, its certificate from a CA made here: the
    /// CA, and one request's bytes as the server read them once it has answered `answer`.
    async fn tls_moyasar(
        answer: &'static str,
    ) -> (
        u16,
        rustls::pki_types::CertificateDer<'static>,
        tokio::task::JoinHandle<Vec<u8>>,
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let ca_key = rcgen::KeyPair::generate().expect("a key");
        let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).expect("params");
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let ca = rcgen::CertifiedIssuer::self_signed(ca_params, ca_key).expect("a CA");
        let key = rcgen::KeyPair::generate().expect("a key");
        let cert = rcgen::CertificateParams::new(vec!["localhost".to_string()])
            .expect("params")
            .signed_by(&key, &ca)
            .expect("a certificate");
        #[allow(deprecated)]
        let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
        let server = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("versions")
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.der().clone()],
                rustls::pki_types::PrivateKeyDer::Pkcs8(key.serialize_der().into()),
            )
            .expect("a server config");
        let acceptor = tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(server));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bound");
        let port = listener.local_addr().expect("an address").port();
        let task = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.expect("a connection");
            let Ok(mut tls) = acceptor.accept(tcp).await else {
                return Vec::new();
            };
            let mut seen = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = tls.read(&mut chunk).await.expect("read");
                seen.extend_from_slice(&chunk[..n]);
                let Some(end) = seen.windows(4).position(|w| w == b"\r\n\r\n") else {
                    continue;
                };
                let head = String::from_utf8_lossy(&seen[..end]).to_ascii_lowercase();
                let length = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length: "))
                    .map_or(0, |n| n.parse::<usize>().expect("a length"));
                if seen.len() >= end + 4 + length || n == 0 {
                    break;
                }
            }
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{answer}",
                answer.len()
            );
            tls.write_all(reply.as_bytes()).await.expect("written");
            tls.shutdown().await.ok();
            seen
        });
        (port, ca.der().clone(), task)
    }

    fn tls_env(port: u16) -> impl Fn(&str) -> Option<String> {
        move |name: &str| match name {
            "MOYASAR_SECRET_KEY" => Some("sk_test_tls".to_string()),
            "MOYASAR_API_URL" => Some(format!("https://localhost:{port}/v1")),
            "RAILS_ENV" => Some("production".to_string()),
            _ => None,
        }
    }

    #[tokio::test]
    async fn speaks_tls_as_net_http_does() {
        let (port, ca, server) = tls_moyasar(r#"{"id":"inv_tls","url":"u"}"#).await;
        let mut roots = rustls::RootCertStore::empty();
        roots.add(ca).expect("the CA");
        let moyasar = Moyasar::with_roots(&tls_env(port), || roots).expect("loads");
        let trace = moyasar.trace(&HeaderMap::new()).expect("a trace");
        let answer = moyasar
            .create_invoice(r#"{"amount":1900}"#.to_string(), &trace)
            .await;
        assert_eq!(
            answer,
            Answer::Data(hash(&[("id", s("inv_tls")), ("url", s("u"))]))
        );
        let seen = String::from_utf8(server.await.expect("served")).expect("text");
        let (head, body) = seen.split_once("\r\n\r\n").expect("a head");
        assert_eq!(body, r#"{"amount":1900}"#);
        let mut lines = head.split("\r\n");
        assert_eq!(lines.next(), Some("POST /v1/invoices HTTP/1.1"));
        // Net::HTTP's headers in its order (case aside, which HTTP ignores), then the body's length.
        let auth = base64::engine::general_purpose::STANDARD.encode("sk_test_tls:");
        let expected = [
            "accept-encoding: gzip;q=1.0,deflate;q=0.6,identity;q=0.3".to_string(),
            "accept: application/json".to_string(),
            "user-agent: Ruby".to_string(),
            format!("host: localhost:{port}"),
            format!("authorization: Basic {auth}"),
            "content-type: application/json".to_string(),
        ];
        let lines: Vec<String> = lines.map(str::to_string).collect();
        assert_eq!(&lines[..expected.len()], &expected[..], "{head}");
        let rest: Vec<&str> = lines[expected.len()..]
            .iter()
            .map(|l| l.split_once(": ").map_or(l.as_str(), |(name, _)| name))
            .collect();
        assert_eq!(
            rest,
            ["sentry-trace", "baggage", "content-length"],
            "{head}"
        );
    }

    fn plain_env(port: u16) -> impl Fn(&str) -> Option<String> {
        move |name: &str| match name {
            "MOYASAR_SECRET_KEY" => Some("sk_test".to_string()),
            "MOYASAR_API_URL" => Some(format!("http://127.0.0.1:{port}/v1")),
            "RAILS_ENV" => Some("production".to_string()),
            _ => None,
        }
    }

    /// The exceptions Ruby 3.3's Net::HTTP raised for the same failures (printed by Ruby), and its
    /// one retry of a GET after an EOF.
    #[tokio::test]
    async fn raises_what_net_http_raises() {
        use tokio::io::AsyncReadExt;
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bound");
        let port = closed.local_addr().expect("addr").port();
        drop(closed);
        let moyasar = Moyasar::from_env(&plain_env(port)).expect("loads");
        let trace = moyasar.trace(&HeaderMap::new()).expect("a trace");
        let Answer::Raised(refused) = moyasar.fetch_invoice("x", &trace).await else {
            panic!("not raised");
        };
        let inner = format!("Connection refused - connect(2) for \"127.0.0.1\" port {port}");
        assert_eq!(
            refused.chain,
            [
                ("Errno::ECONNREFUSED".to_string(), inner.clone()),
                (
                    "Errno::ECONNREFUSED".to_string(),
                    format!("Failed to open TCP connection to 127.0.0.1:{port} ({inner})")
                ),
            ]
        );

        // A server that reads each request and hangs up without answering.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bound");
        let port = listener.local_addr().expect("addr").port();
        let server = tokio::spawn(async move {
            let mut seen = 0;
            while let Ok(Ok((mut socket, _))) =
                tokio::time::timeout(Duration::from_millis(500), listener.accept()).await
            {
                let mut buf = [0u8; 4096];
                let _ = socket.read(&mut buf).await;
                seen += 1;
            }
            seen
        });
        let moyasar = Moyasar::from_env(&plain_env(port)).expect("loads");
        let trace = moyasar.trace(&HeaderMap::new()).expect("a trace");
        let get = moyasar.fetch_invoice("x", &trace).await;
        let post = moyasar.create_invoice("{}".into(), &trace).await;
        let eof = Answer::Raised(RubyError::new("EOFError", "end of file reached"));
        assert_eq!(get, eof);
        assert_eq!(post, eof);
        // The GET twice, the POST once.
        assert_eq!(server.await.expect("served"), 3);
    }

    #[tokio::test]
    async fn refuses_a_peer_it_does_not_trust() {
        let (port, _, server) = tls_moyasar("{}").await;
        let moyasar =
            Moyasar::with_roots(&tls_env(port), rustls::RootCertStore::empty).expect("loads");
        let trace = moyasar.trace(&HeaderMap::new()).expect("a trace");
        let answer = moyasar.fetch_invoice("inv_tls", &trace).await;
        assert!(
            matches!(&answer, Answer::Raised(e) if e.class() == "OpenSSL::SSL::SSLError"),
            "{answer:?}"
        );
        assert!(server.await.expect("served").is_empty());
    }

    #[test]
    fn parses_as_ruby_json_does() {
        // What json 2.18's JSON.parse returned for each, checked in Ruby.
        let one = Rb::Int("1".into());
        assert_eq!(
            parse(br#"{"a":1 /* c */}"#),
            Some(hash(&[("a", one.clone())]))
        );
        assert_eq!(
            parse(b"{\"a\":1 // c\n}"),
            Some(hash(&[("a", one.clone())]))
        );
        assert_eq!(parse(br#"{"a" /*x*/ : 1}"#), Some(hash(&[("a", one)])));
        assert_eq!(parse(b"{}//x"), Some(Rb::Hash(vec![])));
        assert_eq!(
            parse(br#"{"a":1e400}"#),
            Some(hash(&[("a", Rb::Float(f64::INFINITY))]))
        );
        assert_eq!(
            parse(b"123456789012345678901234567890"),
            Some(Rb::Int("123456789012345678901234567890".into()))
        );
        assert_eq!(parse(br#""x""#), Some(s("x")));
        assert_eq!(parse(b"null"), Some(Rb::Nil));
        assert_eq!(
            parse(br#"{"a":1,"b":2,"a":3}"#),
            Some(hash(&[
                ("a", Rb::Int("3".into())),
                ("b", Rb::Int("2".into()))
            ]))
        );
        assert_eq!(parse(b"-0"), Some(Rb::Int("0".into())));
        assert_eq!(parse(b"1E2"), Some(Rb::Float(100.0)));
        assert_eq!(parse(b"\"\xff\""), Some(Rb::Str(vec![0xff])));
        assert_eq!(parse(br#""\udc00""#), Some(Rb::Str(vec![0xed, 0xb0, 0x80])));
        assert_eq!(parse(br#""\ud83d\ude00""#), Some(s("\u{1F600}")));
        assert_eq!(parse(br#""a\u0000b""#), Some(s("a\0b")));
        assert_eq!(parse(b" \t{}\r\n"), Some(Rb::Hash(vec![])));
        let deep = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
        assert!(parse(deep(101).as_bytes()).is_some());
        assert!(parse(deep(102).as_bytes()).is_none());
        for refused in [
            "[1,]",
            "NaN",
            "{\"a\":\"\x01\"}",
            "\"\\ud800\"",
            "\"\\ud800\\u0041\"",
            "{\"a\":01}",
            "{\"a\":1.}",
            "{\"a\":.5}",
            "{\"a\":+1}",
            "{\"a\":-}",
            "{\"a\":1}\x0c",
            "\x0b{}",
            "\"\\x\"",
            "tru",
            "true x",
            "{} /* x",
            "{}\0",
            "{\"a\":1,}",
            "",
            "1x",
        ] {
            assert_eq!(parse(refused.as_bytes()), None, "{refused:?}");
        }
        assert_eq!(parse(b"\xef\xbb\xbf{}"), None);
    }

    #[test]
    fn reads_values_as_ruby() {
        assert_eq!(s("x status y").index("status"), Ok(Some(s("status"))));
        assert_eq!(s("xx").index("status"), Ok(None));
        assert_eq!(Rb::Int("5".into()).index("status"), Err("TypeError"));
        assert_eq!(Rb::Nil.index("status"), Err("NoMethodError"));
        assert_eq!(Rb::Hash(vec![]).fetch("id"), Err("KeyError"));
        let to_i = |v: Rb| Rb::to_i(Some(&v));
        assert_eq!(to_i(s("  12abc")), Ok(Some(12)));
        assert_eq!(to_i(s("1_000")), Ok(Some(1000)));
        assert_eq!(to_i(s("1__0")), Ok(Some(1)));
        assert_eq!(to_i(s("_1")), Ok(Some(0)));
        assert_eq!(to_i(s(" -5")), Ok(Some(-5)));
        assert_eq!(to_i(s("+5")), Ok(Some(5)));
        assert_eq!(to_i(s("\x0b7")), Ok(Some(7)));
        assert_eq!(to_i(s("0x1A")), Ok(Some(0)));
        assert_eq!(to_i(s("12_")), Ok(Some(12)));
        assert_eq!(to_i(s("99999999999999999999")), Ok(None));
        assert_eq!(to_i(Rb::Float(1900.9)), Ok(Some(1900)));
        assert_eq!(to_i(Rb::Float(f64::INFINITY)), Err("FloatDomainError"));
        assert_eq!(to_i(Rb::True), Err("NoMethodError"));
        assert_eq!(Rb::to_i(None), Ok(Some(0)));
        assert_eq!(Rb::upcase_is(Some(&s("sar")), "SAR"), Ok(true));
        assert_eq!(Rb::upcase_is(Some(&s("\u{17f}ar")), "SAR"), Ok(true));
        assert_eq!(
            Rb::upcase_is(Some(&Rb::Str(vec![0xff])), "SAR"),
            Err("ArgumentError")
        );
        assert_eq!(Rb::upcase_is(Some(&Rb::Int("5".into())), "SAR"), Ok(false));
        assert_eq!(Rb::True.to_column(), Ok(Some("t".into())));
        assert_eq!(Rb::Int("12".into()).to_column(), Ok(Some("12".into())));
        assert_eq!(Rb::Float(1.5).to_column(), Err(Unstored::Unported));
        assert_eq!(Rb::Str(vec![0xff]).to_column(), Err(Unstored::Refused));
    }

    #[test]
    fn answers_as_moyasar_client() {
        assert_eq!(answer(200, b"  "), Answer::Data(Rb::Hash(vec![])));
        assert!(matches!(answer(200, b"<html>"), Answer::Error(_)));
        // The messages MoyasarClient raises, as Ruby 3.3 printed them for these bodies.
        let error = |status, body: &[u8]| match answer(status, body) {
            Answer::Error(message) => message,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            error(503, br#"{"message":"Service unavailable"}"#),
            "Moyasar 503: Service unavailable"
        );
        assert_eq!(error(200, b"<html>"), "Moyasar 200: response was not JSON");
        assert_eq!(error(422, br#""oops""#), "Moyasar 422: \"oops\"");
        assert_eq!(error(500, br#""str""#), "Moyasar 500: \"str\"");
        assert_eq!(error(500, br#"{"message":5}"#), "Moyasar 500: 5");
        assert_eq!(
            error(500, br#"{"message":[1,"a"]}"#),
            "Moyasar 500: [1, \"a\"]"
        );
        assert_eq!(error(500, br#"{"message":1.5}"#), "Moyasar 500: 1.5");
        assert_eq!(
            error(500, br#"{"message":{"a":1}}"#),
            "Moyasar 500: {\"a\"=>1}"
        );
        assert_eq!(error(500, br#"{"message":true}"#), "Moyasar 500: true");
        assert_eq!(
            error(500, br#"{"message":false}"#),
            "Moyasar 500: {\"message\":false}"
        );
        assert_eq!(error(500, b"{}"), "Moyasar 500: {}");
        assert_eq!(error(302, b""), "Moyasar 302: ");
        let long = format!("\"{}\"", "x".repeat(300));
        assert_eq!(
            error(500, long.as_bytes()),
            format!("Moyasar 500: \"{}...", "x".repeat(196))
        );
        let raised = |body: &[u8]| match answer(500, body) {
            Answer::Raised(error) => error.chain,
            other => panic!("{other:?}"),
        };
        let line = format!("\n\n{MESSAGE_LINE}\n");
        assert_eq!(
            raised(b"[1]"),
            [(
                "TypeError".to_string(),
                format!(
                    "no implicit conversion of String into Integer{line}{}{}",
                    " ".repeat(48),
                    "^".repeat(9)
                )
            )]
        );
        assert_eq!(raised(b"5")[0].0, "TypeError");
        for (body, receiver) in [
            (&b"null"[..], "nil"),
            (b"true", "true"),
            (b"false", "false"),
            (b"1.5", "an instance of Float"),
        ] {
            assert_eq!(
                raised(body),
                [(
                    "NoMethodError".to_string(),
                    format!(
                        "undefined method `[]' for {receiver}{line}{}{}",
                        " ".repeat(47),
                        "^".repeat(11)
                    )
                )]
            );
        }
        assert_eq!(url_encode("inv 1/é"), "inv%201%2F%C3%A9");
    }

    #[test]
    fn inflates_as_net_http() {
        use std::io::Write;
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(b"{}").expect("written");
        let gz = gz.finish().expect("finished");
        assert_eq!(inflate(Some("gzip"), &gz).as_deref(), Some(&b"{}"[..]));
        assert_eq!(inflate(Some("deflate"), &gz).as_deref(), Some(&b"{}"[..]));
        assert_eq!(inflate(Some("br"), b"x").as_deref(), Some(&b"x"[..]));
        assert_eq!(inflate(Some("gzip"), b"junk"), None);
    }
}
