//! What a visitor gets around an answer in production, for the units that answer in Rails' place.
//!
//! In the image a request goes front door -> Thruster -> Puma (Rails). A unit answers before
//! Thruster, so it adds what Rails' middleware and Thruster would have added:
//!
//! - Rails (config/environments/production.rb, config/initializers/content_security_policy.rb):
//!   HSTS from `force_ssl`, ActionDispatch's default security headers and the CSP on controller
//!   answers, `X-Request-Id` and `X-Runtime`, and cookie dates.
//! - Thruster 0.1.17 (`internal/cache_handler.go`, `compression_handler.go`): `Vary:
//!   Accept-Encoding`, `X-Cache` (`bypass`, `miss` or `hit`, from its in-memory cache), and gzip.
//!   Its gzip bytes (klauspost/compress level 6 plus a padding comment) cannot be reproduced, so a
//!   unit sends a request Thruster would gzip on to Rails ([`gzips`]).
//!
//! The recording (`bin/rust-record`, production mode) checks all of it against Rails behind
//! Thruster on every CI run, so a change on the Rails side fails replay instead of drifting.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};

// Rails

/// `config.force_ssl`: ActionDispatch::SSL's default `Strict-Transport-Security`, on every answer
/// that passes it (static files and controllers, not the trailing-slash redirect before it).
pub const HSTS: HeaderValue = HeaderValue::from_static("max-age=63072000; includeSubDomains");

/// `config.action_dispatch.default_headers` (Rails 8.1 defaults), on every controller answer.
const DEFAULT_HEADERS: [(HeaderName, &str); 5] = [
    (header::X_FRAME_OPTIONS, "SAMEORIGIN"),
    (header::X_XSS_PROTECTION, "0"),
    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    (
        HeaderName::from_static("x-permitted-cross-domain-policies"),
        "none",
    ),
    (header::REFERRER_POLICY, "strict-origin-when-cross-origin"),
];

/// The headers Rails puts on a controller's answer, built once at start.
#[derive(Clone)]
pub struct Rails {
    csp: HeaderValue,
}

impl Rails {
    /// From the environment Rails reads too (`VITE_PUBLIC_POSTHOG_HOST`, `SENTRY_DSN`).
    pub fn from_env() -> Result<Self, String> {
        Self::with_env(|name| std::env::var(name).ok())
    }

    pub fn with_env(env: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let csp = content_security_policy(env)?;
        let csp = HeaderValue::from_str(&csp).map_err(|_| format!("CSP not a header: {csp}"))?;
        Ok(Self { csp })
    }

    /// The default security headers, the CSP (Rails leaves it off a 304) and HSTS.
    pub fn controller_headers(&self, status: StatusCode, headers: &mut HeaderMap) {
        for (name, value) in DEFAULT_HEADERS {
            headers.insert(name, HeaderValue::from_static(value));
        }
        if status != StatusCode::NOT_MODIFIED {
            headers.insert(header::CONTENT_SECURITY_POLICY, self.csp.clone());
        }
        headers.insert(header::STRICT_TRANSPORT_SECURITY, HSTS);
    }
}

/// config/initializers/content_security_policy.rb as production builds it (no development
/// sources; the unpkg source is for cv_generations#new only).
pub fn content_security_policy(env: impl Fn(&str) -> Option<String>) -> Result<String, String> {
    let posthog_host =
        env("VITE_PUBLIC_POSTHOG_HOST").unwrap_or_else(|| String::from("https://us.i.posthog.com"));
    let mut posthog = Vec::new();
    if let Some(api) = origin_of(&posthog_host)? {
        let assets = api.replacen(".i.posthog.com", "-assets.i.posthog.com", 1);
        posthog.push(api);
        if !posthog.contains(&assets) {
            posthog.push(assets);
        }
    }
    let sentry = origin_of(&env("SENTRY_DSN").unwrap_or_default())?;
    let posthog = posthog.join(" ");
    let mut script = vec!["'self'", "'unsafe-inline'"];
    let mut connect = vec!["'self'"];
    if !posthog.is_empty() {
        script.push(&posthog);
        connect.push(&posthog);
    }
    script.push("https://static.cloudflareinsights.com");
    if let Some(sentry) = &sentry {
        connect.push(sentry);
    }
    connect.push("https://cloudflareinsights.com");
    let script = script.join(" ");
    let connect = connect.join(" ");
    Ok([
        "default-src 'self'",
        &format!("script-src {script}"),
        "style-src 'self' 'unsafe-inline' https://fonts.googleapis.com",
        "font-src 'self' data: https://fonts.gstatic.com",
        "img-src 'self' data: blob: https:",
        &format!("connect-src {connect}"),
        "worker-src 'self' blob:",
        "frame-src 'self' blob:",
        "object-src 'none'",
        "base-uri 'self'",
        "frame-ancestors 'self'",
        "form-action 'self' https://accounts.google.com https://appleid.apple.com \
         https://www.linkedin.com https://checkout.moyasar.com https://*.moyasar.com",
    ]
    .join("; "))
}

/// The initializer's `origin_of`: `scheme://host[:port]` of a URL, `None` for no URL. Only the
/// URLs this can be sure Ruby's `URI.parse` reads the same way are taken (http or https, a
/// lowercase DNS host, an optional port); anything else is an `Err`, and the units that need the
/// CSP stay with Rails.
fn origin_of(url: &str) -> Result<Option<String>, String> {
    if url.is_empty() {
        return Ok(None);
    }
    let unsure = || format!("cannot read {url:?} as Rails does");
    let (scheme, rest) = url.split_once("://").ok_or_else(unsure)?;
    let default_port = match scheme {
        "https" => "443",
        "http" => "80",
        _ => return Err(unsure()),
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let (host, port) = match host_port.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (host_port, None),
    };
    let dns = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-';
    if host.is_empty() || !host.chars().all(dns) {
        return Err(unsure());
    }
    match port {
        None => Ok(Some(format!("{scheme}://{host}"))),
        Some(port) if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) => Err(unsure()),
        Some(port) if port.trim_start_matches('0') == default_port => {
            Ok(Some(format!("{scheme}://{host}")))
        }
        Some(port) => {
            let port: u16 = port.parse().map_err(|_| unsure())?;
            Ok(Some(format!("{scheme}://{host}:{port}")))
        }
    }
}

/// ActionDispatch::RequestId: the client's `X-Request-Id` with all but `[A-Za-z0-9_\-@]` taken out
/// (at most 255 characters), or a new UUID when it sent none. `None` when Rails would answer with
/// an empty one, or the header is not plain text: the unit leaves that request to Rails.
pub fn request_id(headers: &HeaderMap) -> Option<HeaderValue> {
    let mut sent = headers.get_all("x-request-id").iter();
    let (Some(first), None) = (sent.next(), sent.next()) else {
        if headers.contains_key("x-request-id") {
            return None;
        }
        return HeaderValue::from_str(&uuid::Uuid::new_v4().to_string()).ok();
    };
    let first = first.to_str().ok()?;
    if first.bytes().all(|b| b" \t\n\x0b\x0c\r".contains(&b)) {
        return HeaderValue::from_str(&uuid::Uuid::new_v4().to_string()).ok();
    }
    let kept: String = first
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '@'))
        .take(255)
        .collect();
    if kept.is_empty() {
        return None;
    }
    HeaderValue::from_str(&kept).ok()
}

/// Rack::Runtime's `X-Runtime`: seconds since the request came in, six decimals.
pub fn runtime(started: Instant) -> HeaderValue {
    HeaderValue::from_str(&format!("{:.6}", started.elapsed().as_secs_f64()))
        .unwrap_or(HeaderValue::from_static("0.000000"))
}

/// Ruby's `Time#httpdate`: `Sun, 06 Nov 1994 08:49:37 GMT`.
pub fn http_date(time: SystemTime) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let secs = unix_seconds(time);
    let days = secs.div_euclid(86_400);
    let of_day = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{}, {day:02} {} {year:04} {:02}:{:02}:{:02} GMT",
        DAYS[days.rem_euclid(7) as usize],
        MONTHS[(month - 1) as usize],
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60,
    )
}

/// ActiveSupport's `1.year.from_now` in UTC: the same day and time a year later, 29 February
/// becoming 28 February.
pub fn a_year_after(time: SystemTime) -> SystemTime {
    let secs = unix_seconds(time);
    let (year, month, mut day) = civil_from_days(secs.div_euclid(86_400));
    let next = year + 1;
    let leap = next % 4 == 0 && (next % 100 != 0 || next % 400 == 0);
    if month == 2 && day == 29 && !leap {
        day = 28;
    }
    let later = days_from_civil(next, month, day) * 86_400 + secs.rem_euclid(86_400);
    let nanos = time
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    UNIX_EPOCH + Duration::new(u64::try_from(later).unwrap_or(0), nanos)
}

fn unix_seconds(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_secs()).unwrap_or(i64::MAX),
        Err(before) => -i64::try_from(before.duration().as_secs()).unwrap_or(i64::MAX),
    }
}

/// Howard Hinnant's `civil_from_days`: days since 1970-01-01 to (year, month, day).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

// Thruster

/// Whether Thruster would gzip this answer (it does when the client accepts gzip, the method is
/// not HEAD and the body is 1024 bytes or more, which every unit's body above is). Any `gzip` in
/// `Accept-Encoding` counts, even `gzip;q=0`: the unit then sends the request on to Rails, which is
/// always right.
pub fn gzips(method: &Method, headers: &HeaderMap) -> bool {
    method != Method::HEAD
        && headers.get_all(header::ACCEPT_ENCODING).iter().any(|v| {
            v.as_bytes()
                .to_ascii_lowercase()
                .windows(4)
                .any(|w| w == b"gzip")
        })
}

/// Thruster's `shouldCacheRequest` negated: it skips its cache (`X-Cache: bypass`) for any method
/// but GET and HEAD, an upgrade, or a `Range`.
pub fn bypasses_cache(method: &Method, headers: &HeaderMap) -> bool {
    let first = |name: HeaderName| headers.get(name).map(HeaderValue::as_bytes);
    !(method == Method::GET || method == Method::HEAD)
        || first(header::CONNECTION) == Some(b"Upgrade")
        || first(header::UPGRADE) == Some(b"websocket")
        || first(header::RANGE).is_some_and(|range| !range.is_empty())
}

/// A request that asks to switch protocols: the units leave it to Rails.
pub fn upgrades(headers: &HeaderMap) -> bool {
    headers.contains_key(header::UPGRADE)
}

/// What Thruster adds on the way out: `Vary: Accept-Encoding` unless Rails sent a `Vary` of its
/// own (which replaces it), and `X-Cache`.
pub fn thruster(headers: &mut HeaderMap, x_cache: &'static str) {
    if !headers.contains_key(header::VARY) {
        headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    }
    headers.insert("x-cache", HeaderValue::from_static(x_cache));
}

/// Thruster's `CacheStatus`: how long it keeps an answer, or `None` when it keeps none (a status
/// outside 200..=399 or 304, `Vary: *`, no `public`, `no-cache`, or no positive max-age).
pub fn cache_lifetime(status: StatusCode, headers: &HeaderMap) -> Option<Duration> {
    let status = status.as_u16();
    if !(200..=399).contains(&status) || status == 304 {
        return None;
    }
    let first = |name: HeaderName| {
        headers
            .get(name)
            .map_or("", |v| std::str::from_utf8(v.as_bytes()).unwrap_or(""))
    };
    if first(header::VARY).contains('*') {
        return None;
    }
    let cc = first(header::CACHE_CONTROL);
    if !has_word(cc, "public") || has_word(cc, "no-cache") {
        return None;
    }
    let seconds = number_after(cc, "s-max-age=").or_else(|| number_after(cc, "max-age="))?;
    (seconds > 0).then(|| Duration::from_secs(seconds))
}

/// Go's `\bword\b` on ASCII.
fn has_word(text: &str, word: &str) -> bool {
    let word_char = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    text.match_indices(word).any(|(at, _)| {
        let before = text.as_bytes().get(at.wrapping_sub(1)).copied();
        let after = text.as_bytes().get(at + word.len()).copied();
        !before.is_some_and(word_char) && !after.is_some_and(word_char)
    })
}

/// The digits of the first `\bprefix(\d+)\b`.
fn number_after(text: &str, prefix: &str) -> Option<u64> {
    let word_char = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    text.match_indices(prefix).find_map(|(at, _)| {
        if at > 0 && word_char(text.as_bytes()[at - 1]) {
            return None;
        }
        let rest = &text[at + prefix.len()..];
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let after = rest.as_bytes().get(digits).copied();
        if digits == 0 || after.is_some_and(word_char) {
            return None;
        }
        Some(rest[..digits].parse().unwrap_or(u64::MAX))
    })
}

/// Thruster's cache key (`Variant.CacheKey` with no `Vary` from Rails): method, path, the query
/// as Go's `URL.Query().Encode()` reads it (pairs with a `;` or a bad `%` dropped, keys sorted,
/// each key's values in order) and `Host`.
pub fn cache_key(method: &Method, path: &str, query: Option<&str>, headers: &HeaderMap) -> String {
    let mut pairs: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
    for part in query.unwrap_or("").split('&') {
        if part.is_empty() || part.contains(';') {
            continue;
        }
        let (key, value) = part.split_once('=').unwrap_or((part, ""));
        if let (Some(key), Some(value)) = (form_decode(key), form_decode(value)) {
            pairs.entry(key).or_default().push(value);
        }
    }
    let host = headers
        .get(header::HOST)
        .map_or(&b""[..], HeaderValue::as_bytes);
    format!(
        "{method} {path} {pairs:?} {}",
        String::from_utf8_lossy(host)
    )
}

/// `+` as a space and `%XX` as its byte; `None` for a `%` not followed by two hex digits.
pub fn form_decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' => {
                let hex = bytes.get(i + 1..i + 3)?;
                let hex = std::str::from_utf8(hex).ok()?;
                out.push(
                    u8::from_str_radix(hex, 16)
                        .ok()
                        .filter(|_| hex.bytes().all(|b| b.is_ascii_hexdigit()))?,
                );
                i += 2;
            }
            b => out.push(b),
        }
        i += 1;
    }
    Some(out)
}

/// Which of a unit's answers Thruster holds in its in-memory cache, and until when, learnt from the
/// answers it passes on (`X-Cache: miss` or `hit` on an answer it keeps). A unit answers a key
/// Thruster holds itself, as Thruster would from its copy (`X-Cache: hit`), and sends the rest on,
/// so Thruster's cache fills as it always has. At most `capacity` keys, the oldest dropped first.
pub struct Cache {
    capacity: usize,
    held: Mutex<(HashMap<String, Instant>, VecDeque<String>)>,
}

impl Cache {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            held: Mutex::new((HashMap::new(), VecDeque::new())),
        }
    }

    /// Whether Thruster holds an unexpired answer for `key`.
    pub fn holds(&self, key: &str) -> bool {
        let Ok(mut held) = self.held.lock() else {
            return false;
        };
        match held.0.get(key) {
            Some(until) if *until > Instant::now() => true,
            Some(_) => {
                held.0.remove(key);
                false
            }
            None => false,
        }
    }

    /// Thruster has just stored an answer for `key`, kept `lifetime`.
    pub fn store(&self, key: String, lifetime: Duration) {
        let Ok(mut held) = self.held.lock() else {
            return;
        };
        let (map, order) = &mut *held;
        let until = Instant::now()
            .checked_add(lifetime)
            .unwrap_or_else(Instant::now);
        if map.insert(key.clone(), until).is_none() {
            order.push_back(key);
        }
        while map.len() > self.capacity {
            let Some(oldest) = order.pop_front() else {
                break;
            };
            map.remove(&oldest);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            vars.iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| (*v).to_string())
        }
    }

    const PRODUCTION_CSP: &str = "default-src 'self'; script-src 'self' 'unsafe-inline' https://us.i.posthog.com https://us-assets.i.posthog.com https://static.cloudflareinsights.com; style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; font-src 'self' data: https://fonts.gstatic.com; img-src 'self' data: blob: https:; connect-src 'self' https://us.i.posthog.com https://us-assets.i.posthog.com https://cloudflareinsights.com; worker-src 'self' blob:; frame-src 'self' blob:; object-src 'none'; base-uri 'self'; frame-ancestors 'self'; form-action 'self' https://accounts.google.com https://appleid.apple.com https://www.linkedin.com https://checkout.moyasar.com https://*.moyasar.com";

    #[test]
    fn csp_matches_what_rails_sends_in_production() {
        assert_eq!(
            content_security_policy(env(&[])).as_deref(),
            Ok(PRODUCTION_CSP)
        );
        assert_eq!(
            content_security_policy(env(&[(
                "VITE_PUBLIC_POSTHOG_HOST",
                "https://us.i.posthog.com"
            )]))
            .as_deref(),
            Ok(PRODUCTION_CSP)
        );
    }

    #[test]
    fn csp_takes_posthog_and_sentry_origins_from_the_environment() {
        let csp = content_security_policy(env(&[
            ("VITE_PUBLIC_POSTHOG_HOST", "https://eu.i.posthog.com:443/"),
            ("SENTRY_DSN", "https://key@o1.ingest.sentry.io:8443/42"),
        ]))
        .expect("a CSP");
        assert!(csp.contains(
            "connect-src 'self' https://eu.i.posthog.com https://eu-assets.i.posthog.com https://o1.ingest.sentry.io:8443 https://cloudflareinsights.com;"
        ), "{csp}");
        assert!(csp.contains(
            "script-src 'self' 'unsafe-inline' https://eu.i.posthog.com https://eu-assets.i.posthog.com https://static.cloudflareinsights.com;"
        ), "{csp}");
        let own =
            content_security_policy(env(&[("VITE_PUBLIC_POSTHOG_HOST", "https://ph.example")]))
                .expect("a CSP");
        assert!(
            own.contains("connect-src 'self' https://ph.example https://cloudflareinsights.com;"),
            "{own}"
        );
        assert!(
            content_security_policy(env(&[("VITE_PUBLIC_POSTHOG_HOST", "")]))
                .expect("a CSP")
                .contains("connect-src 'self' https://cloudflareinsights.com;")
        );
    }

    #[test]
    fn csp_refuses_origins_it_cannot_read_as_ruby_does() {
        for url in [
            "ftp://x.example",
            "https://X.example",
            "https://[::1]",
            "https://",
            "x",
        ] {
            assert!(
                content_security_policy(env(&[("SENTRY_DSN", url)])).is_err(),
                "{url}"
            );
        }
    }

    #[test]
    fn controller_headers_leave_the_csp_off_a_304() {
        let rails = Rails::with_env(env(&[])).expect("headers");
        let mut ok = HeaderMap::new();
        rails.controller_headers(StatusCode::OK, &mut ok);
        assert_eq!(ok.len(), 7);
        assert_eq!(ok["x-frame-options"], "SAMEORIGIN");
        assert_eq!(ok["x-xss-protection"], "0");
        assert_eq!(ok["x-content-type-options"], "nosniff");
        assert_eq!(ok["x-permitted-cross-domain-policies"], "none");
        assert_eq!(ok["referrer-policy"], "strict-origin-when-cross-origin");
        assert_eq!(
            ok["strict-transport-security"],
            "max-age=63072000; includeSubDomains"
        );
        assert_eq!(ok["content-security-policy"], PRODUCTION_CSP);
        let mut not_modified = HeaderMap::new();
        rails.controller_headers(StatusCode::NOT_MODIFIED, &mut not_modified);
        assert_eq!(not_modified.len(), 6);
        assert!(!not_modified.contains_key("content-security-policy"));
    }

    #[test]
    fn request_id_is_the_clients_cleaned_or_a_new_uuid() {
        let mut headers = HeaderMap::new();
        let new = request_id(&headers).expect("a new id");
        assert_eq!(new.len(), 36);
        assert_eq!(new.to_str().expect("text").matches('-').count(), 4);
        headers.insert("x-request-id", HeaderValue::from_static("crawler/42!"));
        assert_eq!(request_id(&headers).expect("kept"), "crawler42");
        headers.insert("x-request-id", HeaderValue::from_static("a_b-c@d"));
        assert_eq!(request_id(&headers).expect("kept"), "a_b-c@d");
        headers.insert("x-request-id", HeaderValue::from_static("!!!"));
        assert_eq!(request_id(&headers), None, "Rails would send an empty id");
        headers.insert(
            "x-request-id",
            HeaderValue::from_str(&"a".repeat(300)).expect("a header"),
        );
        assert_eq!(request_id(&headers).expect("cut").len(), 255);
        headers.append("x-request-id", HeaderValue::from_static("b"));
        assert_eq!(request_id(&headers), None, "two ids");
    }

    #[test]
    fn http_dates_are_rubys_httpdate() {
        assert_eq!(http_date(UNIX_EPOCH), "Thu, 01 Jan 1970 00:00:00 GMT");
        let t = UNIX_EPOCH + Duration::from_secs(1_797_093_531);
        assert_eq!(http_date(t), "Sat, 12 Dec 2026 16:38:51 GMT");
        let leap = UNIX_EPOCH + Duration::from_secs(1_835_395_200);
        assert_eq!(http_date(leap), "Tue, 29 Feb 2028 00:00:00 GMT");
    }

    #[test]
    fn a_year_after_is_activesupports_calendar_year() {
        let t = UNIX_EPOCH + Duration::from_secs(1_797_093_531);
        assert_eq!(http_date(a_year_after(t)), "Sun, 12 Dec 2027 16:38:51 GMT");
        let leap = UNIX_EPOCH + Duration::from_secs(1_835_395_200 + 3661);
        assert_eq!(
            http_date(a_year_after(leap)),
            "Wed, 28 Feb 2029 01:01:01 GMT"
        );
        let before_leap = UNIX_EPOCH + Duration::from_secs(1_803_859_200);
        assert_eq!(http_date(before_leap), "Mon, 01 Mar 2027 00:00:00 GMT");
        assert_eq!(
            http_date(a_year_after(before_leap)),
            "Wed, 01 Mar 2028 00:00:00 GMT"
        );
    }

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(*name, HeaderValue::from_static(value));
        }
        map
    }

    #[test]
    fn gzips_when_get_accepts_gzip() {
        assert!(gzips(
            &Method::GET,
            &headers(&[("accept-encoding", "gzip, deflate, br")])
        ));
        assert!(gzips(
            &Method::GET,
            &headers(&[("accept-encoding", "GZIP")])
        ));
        assert!(gzips(
            &Method::GET,
            &headers(&[("accept-encoding", "br"), ("accept-encoding", "gzip")])
        ));
        assert!(!gzips(
            &Method::HEAD,
            &headers(&[("accept-encoding", "gzip")])
        ));
        assert!(!gzips(
            &Method::GET,
            &headers(&[("accept-encoding", "identity")])
        ));
        assert!(!gzips(
            &Method::GET,
            &headers(&[("accept-encoding", "br, deflate")])
        ));
        assert!(!gzips(&Method::GET, &headers(&[])));
    }

    #[test]
    fn bypasses_the_cache_as_thruster_does() {
        assert!(!bypasses_cache(&Method::GET, &headers(&[])));
        assert!(!bypasses_cache(&Method::HEAD, &headers(&[])));
        assert!(bypasses_cache(&Method::POST, &headers(&[])));
        assert!(bypasses_cache(
            &Method::GET,
            &headers(&[("range", "bytes=0-9")])
        ));
        assert!(bypasses_cache(
            &Method::GET,
            &headers(&[("connection", "Upgrade")])
        ));
        assert!(!bypasses_cache(
            &Method::GET,
            &headers(&[("connection", "upgrade")])
        ));
        assert!(bypasses_cache(
            &Method::GET,
            &headers(&[("upgrade", "websocket")])
        ));
    }

    #[test]
    fn thruster_adds_vary_unless_rails_sent_one_and_x_cache() {
        let mut plain = HeaderMap::new();
        thruster(&mut plain, "miss");
        assert_eq!(plain["vary"], "Accept-Encoding");
        assert_eq!(plain["x-cache"], "miss");
        let mut own = headers(&[("vary", "Accept")]);
        thruster(&mut own, "hit");
        assert_eq!(own["vary"], "Accept");
        assert_eq!(own["x-cache"], "hit");
    }

    #[test]
    fn cache_lifetime_is_thrusters_cache_status() {
        let year = Some(Duration::from_secs(31_556_952));
        let public = headers(&[("cache-control", "public, max-age=31556952")]);
        assert_eq!(cache_lifetime(StatusCode::OK, &public), year);
        assert_eq!(cache_lifetime(StatusCode::MOVED_PERMANENTLY, &public), year);
        assert_eq!(cache_lifetime(StatusCode::NOT_MODIFIED, &public), None);
        assert_eq!(cache_lifetime(StatusCode::NOT_FOUND, &public), None);
        let private = headers(&[("cache-control", "max-age=0, private, must-revalidate")]);
        assert_eq!(cache_lifetime(StatusCode::OK, &private), None);
        let zero = headers(&[("cache-control", "max-age=0, public, s-maxage=60")]);
        assert_eq!(
            cache_lifetime(StatusCode::OK, &zero),
            None,
            "Thruster reads s-max-age only"
        );
        let no_cache = headers(&[("cache-control", "public, no-cache, max-age=60")]);
        assert_eq!(cache_lifetime(StatusCode::OK, &no_cache), None);
        let vary_all = headers(&[("cache-control", "public, max-age=60"), ("vary", "*")]);
        assert_eq!(cache_lifetime(StatusCode::OK, &vary_all), None);
        let s_max = headers(&[("cache-control", "public, s-max-age=5, max-age=60")]);
        assert_eq!(
            cache_lifetime(StatusCode::OK, &s_max),
            Some(Duration::from_secs(5))
        );
        assert_eq!(cache_lifetime(StatusCode::OK, &headers(&[])), None);
    }

    #[test]
    fn cache_keys_sort_the_query_and_include_method_and_host() {
        let host = headers(&[("host", "cvcrft.com")]);
        let key = |method: Method, query: Option<&str>, headers: &HeaderMap| {
            cache_key(&method, "/robots.txt", query, headers)
        };
        assert_eq!(
            key(Method::GET, Some("b=2&a=1"), &host),
            key(Method::GET, Some("a=1&b=2"), &host)
        );
        assert_eq!(
            key(Method::GET, Some("a"), &host),
            key(Method::GET, Some("a="), &host)
        );
        assert_eq!(
            key(Method::GET, Some("a=%20"), &host),
            key(Method::GET, Some("a=+"), &host)
        );
        assert_eq!(
            key(Method::GET, None, &host),
            key(Method::GET, Some("&"), &host)
        );
        assert_ne!(
            key(Method::GET, Some("a=1&a=2"), &host),
            key(Method::GET, Some("a=2&a=1"), &host)
        );
        assert_ne!(
            key(Method::GET, None, &host),
            key(Method::HEAD, None, &host)
        );
        assert_ne!(
            key(Method::GET, None, &host),
            key(Method::GET, None, &headers(&[("host", "x")]))
        );
        assert_eq!(
            key(Method::GET, Some("a=%zz"), &host),
            key(Method::GET, None, &host)
        );
        assert_eq!(
            key(Method::GET, Some("a=1;b=2&c=3"), &host),
            key(Method::GET, Some("c=3"), &host)
        );
    }

    #[test]
    fn form_decode_is_strict_about_percent() {
        assert_eq!(form_decode("a+b%2Fc").as_deref(), Some(&b"a b/c"[..]));
        assert_eq!(form_decode("%D8%A7").as_deref(), Some(&[0xD8, 0xA7][..]));
        assert_eq!(form_decode("%"), None);
        assert_eq!(form_decode("%z1"), None);
        assert_eq!(form_decode("%+1"), None);
        assert_eq!(form_decode("%1"), None);
    }

    #[test]
    fn cache_holds_keys_until_they_expire_or_make_room() {
        let cache = Cache::new(2);
        assert!(!cache.holds("a"));
        cache.store("a".into(), Duration::from_secs(60));
        assert!(cache.holds("a"));
        cache.store("b".into(), Duration::from_secs(60));
        cache.store("c".into(), Duration::from_secs(60));
        assert!(!cache.holds("a"), "the oldest made room");
        assert!(cache.holds("b") && cache.holds("c"));
        cache.store("d".into(), Duration::ZERO);
        assert!(!cache.holds("d"), "expired");
    }
}
