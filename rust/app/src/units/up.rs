//! `GET /up`: ApplicationController#health_check, the deep health check kamal-proxy polls during
//! deploys and UptimeRobot polls all the time.
//!
//! As Rails answers it: `HealthProbe.call` (Postgres `SELECT 1`; Redis `PING` on `REDIS_URL` with
//! half a second per step and no retry, `admin::health::redis_ok`), then `render json:` with
//! `status` (`ok` or `error`), `checks` (each part `ok` or `error`), `failing` (the parts that
//! failed) and `timestamp` (`Time.current`, milliseconds), 200 when both answered and 503
//! otherwise, `Cache-Control: no-store`. No `allow_browser`, no `switch_locale`: any user agent,
//! any `locale`, no cookie written. Rack::ETag's weak ETag, the controller's security headers,
//! the request id and runtime, and `Vary: Accept` when Rails read the format from `Accept`.
//!
//! Rails keeps: a session or remember-me cookie (Rails writes the session back), other methods
//! than GET and HEAD, a body, a query with escapes, `If-None-Match` (the body holds the time, so it
//! never matches, but Rack::ConditionalGet is Rails' to apply), XHR and repeated `Accept`.
//!
//! The front door's own readiness probe (`original::READY`) asks Rails' `/up` on Rails' port, not
//! this route, so the front door still listens only once Rails answers.

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use serde_json::{Map, Value as Json};
use sha2::{Digest, Sha256};

use super::admin::health::{self, RedisConfig};
use crate::headers::{self, Rails};
use crate::original::{self, Original};
use crate::rails_session::{PgUsers, SESSION_COOKIE};

/// Kill switch: `RUST_ANYTHING_UNIT_UP=original` leaves `/up` to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_UP";

pub const PATH: &str = "/up";

/// How long the database check may take: ActiveRecord's pool waits up to `checkout_timeout` (5
/// seconds) for a connection, and the query itself is one round trip.
const DATABASE_TIMEOUT: Duration = Duration::from_secs(5);

pub struct Up {
    rails: Rails,
    db: PgUsers,
    /// `None` for a `REDIS_URL` Rust does not read (the unit then stays off).
    redis: RedisConfig,
}

impl Up {
    pub fn load(db: PgUsers, env: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let redis = RedisConfig::from_env(&env).ok_or("REDIS_URL: a URL Rust does not read")?;
        Ok(Self {
            rails: Rails::with_env(env)?,
            db,
            redis,
        })
    }

    async fn database_ok(&self) -> bool {
        let query = sqlx::query_scalar::<_, i32>("SELECT 1").fetch_one(self.db.pool());
        matches!(
            tokio::time::timeout(DATABASE_TIMEOUT, query).await,
            Ok(Ok(1))
        )
    }
}

/// What Rails would read from the request: `Some(vary)` when Rust may answer.
fn readable(req: &Request) -> Option<bool> {
    let headers = req.headers();
    if req.uri().path() != PATH
        || !matches!(*req.method(), Method::GET | Method::HEAD)
        || headers::has_body(headers)
        || headers::upgrades(headers)
        || headers.contains_key("x-requested-with")
        || headers.contains_key(header::IF_NONE_MATCH)
        || cookie_named(headers, SESSION_COOKIE)
        || cookie_named(headers, "remember_user_token")
    {
        return None;
    }
    if let Some(query) = req.uri().query()
        && !query
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.=&".contains(&b))
    {
        return None;
    }
    vary_accept(headers)
}

/// Whether a `Cookie` header names `name` (any value).
fn cookie_named(headers: &HeaderMap, name: &str) -> bool {
    headers.get_all(header::COOKIE).iter().any(|value| {
        value.as_bytes().split(|b| *b == b';').any(|pair| {
            let pair = pair.trim_ascii_start();
            pair.strip_prefix(name.as_bytes())
                .is_some_and(|rest| rest.first() == Some(&b'='))
        })
    })
}

/// `should_apply_vary_header?` for a path without a format: an `Accept` that is there and not a
/// browser's (`BROWSER_LIKE_ACCEPTS`, `*/*` after or before another type). `None` for one Rust
/// cannot read (repeated, not text).
pub(super) fn vary_accept(headers: &HeaderMap) -> Option<bool> {
    let mut accepts = headers.get_all(header::ACCEPT).iter();
    let accept = match (accepts.next(), accepts.next()) {
        (None, _) => return Some(false),
        (Some(_), Some(_)) => return None,
        (Some(accept), None) => accept.to_str().ok()?,
    };
    if accept.trim().is_empty() {
        return Some(false);
    }
    // `/,\s*\*\/\*|\*\/\*\s*,/`
    let space = |b: &u8| b" \t\n\x0b\x0c\r".contains(b);
    let bytes = accept.as_bytes();
    let browser_like = bytes.iter().enumerate().any(|(i, b)| {
        *b == b','
            && bytes[i + 1..]
                .iter()
                .skip_while(|b| space(b))
                .take(3)
                .eq(b"*/*".iter())
    }) || bytes
        .windows(3)
        .enumerate()
        .any(|(i, w)| w == b"*/*" && bytes[i + 3..].iter().find(|b| !space(b)) == Some(&b','));
    Some(!browser_like)
}

/// The body Rails renders for these checks at `now`.
pub fn body(database: bool, redis: bool, now: SystemTime) -> String {
    let parts = [("database", database), ("redis", redis)];
    let failing: Vec<Json> = parts
        .iter()
        .filter(|(_, ok)| !ok)
        .map(|(part, _)| Json::String((*part).into()))
        .collect();
    let mut checks = Map::new();
    for (part, ok) in parts {
        checks.insert(
            part.into(),
            Json::String(if ok { "ok" } else { "error" }.into()),
        );
    }
    let mut out = Map::new();
    out.insert(
        "status".into(),
        Json::String(if failing.is_empty() { "ok" } else { "error" }.into()),
    );
    out.insert("checks".into(), Json::Object(checks));
    out.insert("failing".into(), Json::Array(failing));
    out.insert("timestamp".into(), Json::String(milliseconds_utc(now)));
    crate::rails_session::as_json_encode(&Json::Object(out))
}

/// `Time.current.as_json` in UTC: `2026-12-16T20:57:43.383Z`.
pub fn milliseconds_utc(now: SystemTime) -> String {
    let since = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let seconds = i64::try_from(since.as_secs()).unwrap_or(i64::MAX);
    let (year, month, day) = headers::civil_from_days(seconds.div_euclid(86_400));
    let of_day = seconds.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60,
        since.subsec_millis()
    )
}

/// Adds `/up` to `router` when its switch is on and `REDIS_URL` can be read.
pub fn wire(
    router: axum::Router<Original>,
    on: &impl Fn(&str) -> bool,
    db: &PgUsers,
) -> axum::Router<Original> {
    if !on(SWITCH) {
        return router;
    }
    match Up::load(db.clone(), |name| std::env::var(name).ok()) {
        Ok(up) => {
            let up = Arc::new(up);
            router.route(
                PATH,
                axum::routing::any(move |state, req| serve(up.clone(), state, req)),
            )
        }
        Err(why) => {
            eprintln!("front door: {SWITCH} off: {why}");
            router
        }
    }
}

pub async fn serve(up: Arc<Up>, State(original): State<Original>, req: Request) -> Response {
    let started = Instant::now();
    let (Some(vary), Some(request_id)) = (readable(&req), headers::request_id(req.headers()))
    else {
        return original::proxy(State(original), req).await;
    };
    let head = req.method() == Method::HEAD;
    let (database, redis) = tokio::join!(up.database_ok(), health::redis_ok(&up.redis));
    let body = body(database, redis, SystemTime::now());
    let status = if database && redis {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    respond(&up.rails, body, status, vary, head, request_id, started)
}

/// The answer as Rails sends it: Rack::ETag's weak ETag of the body for a 200 (none for 503,
/// which gets no ETag), `Cache-Control: no-store` either way.
fn respond(
    rails: &Rails,
    body: String,
    status: StatusCode,
    vary: bool,
    head: bool,
    request_id: HeaderValue,
    started: Instant,
) -> Response {
    let etag = (status == StatusCode::OK).then(|| {
        let digest = Sha256::digest(body.as_bytes());
        let hex: String = digest.iter().take(16).map(|b| format!("{b:02x}")).collect();
        HeaderValue::from_str(&format!("W/\"{hex}\"")).expect("hex")
    });
    let mut response = Response::new(if head {
        Body::empty()
    } else {
        Body::from(body)
    });
    *response.status_mut() = status;
    let out = response.headers_mut();
    out.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if vary {
        out.insert(header::VARY, HeaderValue::from_static("Accept"));
    }
    if let Some(etag) = etag {
        out.insert(header::ETAG, etag);
    }
    rails.controller_headers(status, out);
    out.insert("x-request-id", request_id);
    out.insert("x-runtime", headers::runtime(started));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_as_health_check_renders_it() {
        let at = SystemTime::UNIX_EPOCH + Duration::from_millis(1_797_454_663_383);
        assert_eq!(
            body(true, true, at),
            r#"{"status":"ok","checks":{"database":"ok","redis":"ok"},"failing":[],"timestamp":"2026-12-16T20:57:43.383Z"}"#
        );
        assert_eq!(
            body(true, false, at),
            r#"{"status":"error","checks":{"database":"ok","redis":"error"},"failing":["redis"],"timestamp":"2026-12-16T20:57:43.383Z"}"#
        );
        assert_eq!(
            body(false, false, at),
            r#"{"status":"error","checks":{"database":"error","redis":"error"},"failing":["database","redis"],"timestamp":"2026-12-16T20:57:43.383Z"}"#
        );
    }

    #[test]
    fn reads_vary_as_rails() {
        let with = |accept: Option<&str>| {
            let mut headers = HeaderMap::new();
            if let Some(accept) = accept {
                headers.insert(header::ACCEPT, HeaderValue::from_str(accept).unwrap());
            }
            vary_accept(&headers)
        };
        assert_eq!(with(None), Some(false));
        assert_eq!(with(Some("")), Some(false));
        assert_eq!(with(Some("*/*")), Some(true));
        assert_eq!(with(Some("application/json")), Some(true));
        assert_eq!(with(Some("text/html")), Some(true));
        assert_eq!(
            with(Some(
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"
            )),
            Some(false)
        );
        assert_eq!(with(Some("*/*, text/html")), Some(false));
    }

    #[test]
    fn leaves_sessions_and_odd_requests_to_rails() {
        let req = |method: &str, uri: &str, headers: &[(&str, &str)]| {
            let mut builder = axum::http::Request::builder().method(method).uri(uri);
            for (name, value) in headers {
                builder = builder.header(*name, *value);
            }
            builder.body(Body::empty()).unwrap()
        };
        assert_eq!(readable(&req("GET", "/up", &[])), Some(false));
        assert_eq!(readable(&req("HEAD", "/up?locale=en", &[])), Some(false));
        assert_eq!(
            readable(&req("GET", "/up", &[("cookie", "locale=en")])),
            Some(false)
        );
        for (method, uri, headers) in [
            ("POST", "/up", &[][..]),
            ("GET", "/up?x=%41", &[]),
            ("GET", "/up", &[("cookie", "a=1; _cvcraft_session=abc")][..]),
            ("GET", "/up", &[("cookie", "remember_user_token=x")][..]),
            ("GET", "/up", &[("if-none-match", "W/\"x\"")][..]),
            ("GET", "/up", &[("x-requested-with", "XMLHttpRequest")][..]),
        ] {
            assert_eq!(readable(&req(method, uri, headers)), None, "{method} {uri}");
        }
    }

    /// The Rails lines this unit copies: change them together.
    #[test]
    fn copies_what_rails_declares() {
        let root = std::path::Path::new(crate::original::ROOT);
        let read = |path: &str| std::fs::read_to_string(root.join(path)).expect("the Rails source");
        let controller = read("app/controllers/application_controller.rb");
        for line in [
            "response.headers[\"Cache-Control\"] = \"no-store\"",
            "status: failing.empty? ? \"ok\" : \"error\",",
            "checks: checks.transform_values { |ok| ok ? \"ok\" : \"error\" },",
            "failing: failing,",
            "timestamp: Time.current",
            "}, status: failing.empty? ? :ok : :service_unavailable",
        ] {
            assert!(
                controller.contains(line),
                "application_controller.rb: {line}"
            );
        }
        let probe = read("app/services/health_probe.rb");
        assert!(probe.contains("PARTS = %i[database redis].freeze"));
        assert!(probe.contains("TIMEOUT = 0.5"));
        assert!(probe.contains("connection.select_value(\"SELECT 1\")"));
        assert!(probe.contains("connection.call(\"PING\") } == \"PONG\""));
    }
}
