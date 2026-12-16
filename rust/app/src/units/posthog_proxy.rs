//! PostHog's reverse proxy: `/ingest`, `/decide` and `/ph-static` (PosthogProxyController), which
//! the browser's PostHog script calls on our own domain so ad blockers let it through.
//!
//! As Rails answers it: the path Rails' router normalised (`Journey::Router::Utils.normalize_path`:
//! one slash at a time, none at the end), `/ingest` cut off and `/ph-static` turned into `/static`,
//! the query kept, sent to `VITE_PUBLIC_POSTHOG_HOST` (default `https://us.i.posthog.com`; the
//! static files to its `-assets` host) with the same method, the visitor's `Content-Type`,
//! `Accept`, `Accept-Encoding` and `User-Agent` (Net::HTTP's defaults where they are blank),
//! `X-Forwarded-For: <remote_ip>`, the body for a POST, 10 seconds to connect and 30 to read, through
//! the proxy the environment names (Net::HTTP's `:ENV`). The answer: the upstream status and body
//! (gzip and deflate decoded, as Net::HTTP does for a request it built), its `Content-Type` with
//! Rails' charset (`text/plain` when there is none), the CORS headers, the controller's security
//! headers, Rack::ETag's ETag and `Cache-Control`, `Vary: Accept` when Rails read the format from
//! `Accept`, the request id and runtime, no cookie. Anything failing: 502 with an empty body.
//!
//! Rails keeps: other methods than GET, POST and OPTIONS (Rails eats a PUT's form body), form and
//! multipart bodies (Rails parses them first), a JSON body or query that may name a `format`, a
//! chunked body or one over 10 MB, XHR, repeated headers, paths Rails' router would read
//! differently (escapes, `..`, empty static paths) and a visitor without a remote IP.

use std::io::Read;
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use sha2::{Digest, Sha256};

use crate::effects::https::{native_roots, tls_config};
use crate::headers::{self, Rails};
use crate::original::{self, Original};

/// Kill switch: `RUST_ANYTHING_UNIT_POSTHOG_PROXY=original` leaves the proxy to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_POSTHOG_PROXY";

/// The routes (config/routes.rb: `match ..., via: :all`).
pub const PATHS: [&str; 7] = [
    "/ingest",
    "/ingest/",
    "/ingest/{*path}",
    "/decide",
    "/decide/",
    "/decide/{*path}",
    "/ph-static/{*path}",
];

/// PosthogProxyController's default `POSTHOG_HOST`.
const DEFAULT_HOST: &str = "https://us.i.posthog.com";

/// The largest body Rust passes on; Rails takes the rest.
const MAX_BODY: usize = 10 * 1024 * 1024;

/// Net::HTTP's `Accept-Encoding` when the request names none.
const NET_HTTP_ACCEPT_ENCODING: &str = "gzip;q=1.0,deflate;q=0.6,identity;q=0.3";

pub struct Proxy {
    rails: Rails,
    /// `POSTHOG_HOST`, without a trailing slash.
    host: String,
    /// `POSTHOG_ASSETS_HOST`.
    assets_host: String,
    client: reqwest::Client,
}

impl Proxy {
    pub fn load(env: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let host = env("VITE_PUBLIC_POSTHOG_HOST").unwrap_or_else(|| DEFAULT_HOST.into());
        let (scheme, rest) = host
            .split_once("://")
            .ok_or_else(|| format!("VITE_PUBLIC_POSTHOG_HOST: not a URL: {host}"))?;
        // `URI.parse(host)` then `Net::HTTP.new(uri.host, uri.port)`: only the host and port count,
        // so a host with a path, query or credentials is Rails' to read.
        if !matches!(scheme, "http" | "https")
            || rest.is_empty()
            || rest.contains(['/', '?', '#', '@', '%'])
        {
            return Err(format!(
                "VITE_PUBLIC_POSTHOG_HOST: a URL Rust does not read: {host}"
            ));
        }
        let assets_host = host.replace(".i.posthog.com", "-assets.i.posthog.com");
        let client = reqwest::Client::builder()
            .use_preconfigured_tls(tls_config(native_roots()))
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .pool_max_idle_per_host(0)
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            rails: Rails::with_env(&env)?,
            host,
            assets_host,
            client,
        })
    }
}

/// Adds the proxy's routes to `router` when its switch is on.
pub fn wire(
    mut router: axum::Router<Original>,
    on: &impl Fn(&str) -> bool,
) -> axum::Router<Original> {
    if !on(SWITCH) {
        return router;
    }
    match Proxy::load(|name| std::env::var(name).ok()) {
        Ok(proxy) => {
            let proxy = std::sync::Arc::new(proxy);
            for path in PATHS {
                let proxy = proxy.clone();
                router = router.route(
                    path,
                    axum::routing::any(move |state, req| serve(proxy.clone(), state, req)),
                );
            }
        }
        Err(why) => eprintln!("front door: {SWITCH} off: {why}"),
    }
    router
}

/// `Journey::Router::Utils.normalize_path`: one leading slash, no repeated or trailing slash.
/// `None` for a path with escapes (Rails upcases them; Rust leaves those to Rails) or dot
/// segments.
fn normalize_path(path: &str) -> Option<String> {
    if path.contains('%') || path.split('/').any(|s| s == "." || s == "..") {
        return None;
    }
    let mut out = String::with_capacity(path.len() + 1);
    for c in format!("/{path}").chars() {
        if c == '/' && out.ends_with('/') {
            continue;
        }
        out.push(c);
    }
    if out.len() > 1 && out.ends_with('/') {
        out.pop();
    }
    Some(out)
}

/// Where Rails sends the request: (static files?, path and query upstream), and whether the
/// path names a format (`.ext` at its end). `None` for a path Rails would route elsewhere.
fn upstream_path(path: &str, query: Option<&str>) -> Option<(bool, String, bool)> {
    let path = normalize_path(path)?;
    if !path
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"/-_.~".contains(&b))
    {
        return None;
    }
    let (assets, rest) = if let Some(rest) = path.strip_prefix("/ph-static/") {
        (true, format!("/static/{rest}"))
    } else if path == "/ingest" {
        (false, "/".to_string())
    } else if let Some(rest) = path.strip_prefix("/ingest/") {
        (false, format!("/{rest}"))
    } else if path == "/decide" || path.starts_with("/decide/") {
        (false, path.clone())
    } else {
        return None;
    };
    // `/ingest(.:format)` and `/decide(.:format)` are other routes' business when a format
    // follows the bare prefix (`/ingest.json`): those never reach here (the router's paths).
    let last = path.rsplit('/').next().unwrap_or("");
    let format = last
        .rsplit_once('.')
        .is_some_and(|(_, ext)| !ext.is_empty());
    let full = match query {
        Some(query) => format!("{rest}?{query}"),
        None => rest,
    };
    Some((assets, full, format))
}

/// A query Rust reads as Rails would: no `format` parameter, no nested keys, valid escapes.
fn plain_query(query: &str) -> bool {
    let bytes = query.as_bytes();
    let escapes_ok = bytes.iter().enumerate().all(|(i, b)| {
        *b != b'%'
            || (bytes.get(i + 1).is_some_and(u8::is_ascii_hexdigit)
                && bytes.get(i + 2).is_some_and(u8::is_ascii_hexdigit))
    });
    escapes_ok
        && !query.to_ascii_lowercase().contains("format")
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~=&%+,:*".contains(b))
}

/// One value of a header, `Ok(None)` when absent, `Err` when repeated or not text.
fn single(headers: &HeaderMap, name: header::HeaderName) -> Result<Option<&str>, ()> {
    let mut values = headers.get_all(name).iter();
    match (values.next(), values.next()) {
        (None, _) => Ok(None),
        (Some(_), Some(_)) => Err(()),
        (Some(value), None) => value.to_str().map(Some).map_err(|_| ()),
    }
}

/// The request as Rust will send it, when Rails would send the same.
struct Outgoing {
    method: Method,
    assets: bool,
    path: String,
    vary: bool,
    content_type: Option<String>,
    accept: Option<String>,
    accept_encoding: Option<String>,
    user_agent: Option<String>,
    remote_ip: String,
}

fn read(req: &Request) -> Option<Outgoing> {
    let method = req.method().clone();
    if !matches!(method, Method::GET | Method::POST | Method::OPTIONS) {
        return None;
    }
    let headers = req.headers();
    if headers.contains_key("x-requested-with")
        || headers::upgrades(headers)
        || headers.contains_key(header::TRANSFER_ENCODING)
    {
        return None;
    }
    let query = req.uri().query();
    if query.is_some_and(|q| !plain_query(q)) {
        return None;
    }
    let (assets, path, format) = upstream_path(req.uri().path(), query)?;
    let content_type = single(headers, header::CONTENT_TYPE).ok()?;
    if method == Method::POST {
        let length: usize = single(headers, header::CONTENT_LENGTH)
            .ok()?
            .map_or(Some(0), |l| l.parse().ok())?;
        if length > MAX_BODY {
            return None;
        }
        // Rails parses these bodies itself before the controller reads them.
        if content_type.is_some_and(|t| {
            let t = t.to_ascii_lowercase();
            t.starts_with("application/x-www-form-urlencoded") || t.starts_with("multipart/")
        }) {
            return None;
        }
    } else if headers::has_body(headers) {
        return None;
    }
    let accept = single(headers, header::ACCEPT).ok()?;
    let accept_encoding = single(headers, header::ACCEPT_ENCODING).ok()?;
    let user_agent = single(headers, header::USER_AGENT).ok()?;
    let mut vary_headers = HeaderMap::new();
    if let Some(accept) = accept {
        vary_headers.insert(header::ACCEPT, HeaderValue::from_str(accept).ok()?);
    }
    let vary = !format && vary_accept(&vary_headers)?;
    let peer: Option<IpAddr> = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0.ip());
    let remote_ip = crate::effects::remote_ip::remote_ip(headers, peer)?;
    // `value if value.present?`: blank values are not sent.
    let present = |v: Option<&str>| v.filter(|v| !v.trim().is_empty()).map(str::to_string);
    Some(Outgoing {
        method,
        assets,
        path,
        vary,
        content_type: present(content_type),
        accept: present(accept),
        accept_encoding: present(accept_encoding),
        user_agent: present(user_agent),
        remote_ip,
    })
}

/// `should_apply_vary_header?` for a request without a format parameter (as `/up` reads it).
fn vary_accept(headers: &HeaderMap) -> Option<bool> {
    super::up::vary_accept(headers)
}

/// A JSON body (`application/json` and its synonyms) Rails parses into parameters: one that may
/// name `format` changes `Vary`, so Rails keeps it.
fn json_body_names_format(content_type: Option<&str>, body: &[u8]) -> bool {
    let Some(content_type) = content_type else {
        return false;
    };
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    matches!(
        mime.as_str(),
        "application/json" | "text/x-json" | "application/jsonrequest"
    ) && body.windows(6).any(|w| w.eq_ignore_ascii_case(b"format"))
}

pub async fn serve(
    proxy: std::sync::Arc<Proxy>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let started = Instant::now();
    let (Some(out), Some(request_id)) = (read(&req), headers::request_id(req.headers())) else {
        return original::proxy(State(original), req).await;
    };
    let body = if out.method == Method::POST {
        let (parts, body) = req.into_parts();
        let bytes = match axum::body::to_bytes(body, MAX_BODY).await {
            Ok(bytes) => bytes,
            Err(_) => return bad_gateway(&proxy.rails, request_id, started),
        };
        if json_body_names_format(out.content_type.as_deref(), &bytes) {
            // Not yet sent anywhere: Rails gets the request as it came.
            let req = Request::from_parts(parts, Body::from(bytes));
            return original::proxy(State(original), req).await;
        }
        Some(bytes)
    } else {
        None
    };
    match forward(&proxy, &out, body).await {
        Ok((status, content_type, body)) => respond(
            &proxy.rails,
            status,
            content_type,
            body,
            out.vary,
            request_id,
            started,
        ),
        Err(why) => {
            eprintln!("front door: {SWITCH}: [PostHog Proxy] Error: {why}");
            bad_gateway(&proxy.rails, request_id, started)
        }
    }
}

/// Net::HTTP's request and the answer, decoded.
async fn forward(
    proxy: &Proxy,
    out: &Outgoing,
    body: Option<Bytes>,
) -> Result<(StatusCode, Option<String>, Bytes), String> {
    let host = if out.assets {
        &proxy.assets_host
    } else {
        &proxy.host
    };
    let url = format!("{host}{}", out.path);
    let mut request = proxy
        .client
        .request(out.method.clone(), &url)
        .header(
            header::ACCEPT_ENCODING,
            out.accept_encoding
                .as_deref()
                .unwrap_or(NET_HTTP_ACCEPT_ENCODING),
        )
        .header(header::ACCEPT, out.accept.as_deref().unwrap_or("*/*"))
        .header(
            header::USER_AGENT,
            out.user_agent.as_deref().unwrap_or("Ruby"),
        )
        .header("x-forwarded-for", &out.remote_ip)
        .header(header::CONNECTION, "close");
    if let Some(content_type) = &out.content_type {
        request = request.header(header::CONTENT_TYPE, content_type);
    }
    if let Some(body) = body {
        request = request.body(body);
    }
    let response = request.send().await.map_err(|e| e.to_string())?;
    let status = response.status();
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned());
    let encoding = response.headers().get(header::CONTENT_ENCODING).map(|v| {
        String::from_utf8_lossy(v.as_bytes())
            .trim()
            .to_ascii_lowercase()
    });
    let raw = response.bytes().await.map_err(|e| e.to_string())?;
    let body = decode(encoding.as_deref(), raw)?;
    Ok((status, content_type, body))
}

/// Net::HTTPResponse#inflater: gzip and deflate (zlib or gzip headers), anything else as it came.
fn decode(encoding: Option<&str>, raw: Bytes) -> Result<Bytes, String> {
    let mut out = Vec::new();
    match encoding {
        Some("gzip" | "x-gzip") => {
            flate2::read::GzDecoder::new(&raw[..])
                .read_to_end(&mut out)
                .map_err(|e| e.to_string())?;
        }
        Some("deflate") => {
            flate2::read::ZlibDecoder::new(&raw[..])
                .read_to_end(&mut out)
                .map_err(|e| e.to_string())?;
        }
        _ => return Ok(raw),
    }
    Ok(Bytes::from(out))
}

/// ActionDispatch::Response's `Content-Type`: the type and its other parameters as they came,
/// the charset named (or `utf-8`); `text/plain` when the upstream named none.
fn rails_content_type(upstream: Option<&str>) -> String {
    let Some(upstream) = upstream.filter(|t| !t.trim().is_empty()) else {
        return "text/plain; charset=utf-8".into();
    };
    let mut mime = Vec::new();
    let mut charset = None;
    for (i, part) in upstream.split(';').enumerate() {
        let part = part.trim();
        if i > 0
            && let Some(value) = part
                .strip_prefix("charset=")
                .or_else(|| part.strip_prefix("Charset="))
        {
            charset = Some(value.trim_matches('"').to_string());
        } else if !part.is_empty() {
            mime.push(part.to_string());
        }
    }
    format!(
        "{}; charset={}",
        mime.join("; "),
        charset.unwrap_or_else(|| "utf-8".into())
    )
}

fn cors(out: &mut HeaderMap) {
    out.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    out.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, OPTIONS"),
    );
    out.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("Content-Type, Authorization, X-Requested-With"),
    );
    out.insert(
        header::ACCESS_CONTROL_MAX_AGE,
        HeaderValue::from_static("86400"),
    );
}

/// `render body:, status:, content_type:` through Rack::ETag.
fn respond(
    rails: &Rails,
    status: StatusCode,
    content_type: Option<String>,
    body: Bytes,
    vary: bool,
    request_id: HeaderValue,
    started: Instant,
) -> Response {
    let bodiless = status.is_informational()
        || status == StatusCode::NO_CONTENT
        || status == StatusCode::NOT_MODIFIED;
    let etag =
        (matches!(status, StatusCode::OK | StatusCode::CREATED) && !body.is_empty()).then(|| {
            let digest = Sha256::digest(&body);
            let hex: String = digest.iter().take(16).map(|b| format!("{b:02x}")).collect();
            HeaderValue::from_str(&format!("W/\"{hex}\"")).expect("hex")
        });
    let content_type = rails_content_type(content_type.as_deref());
    let mut response = Response::new(if bodiless {
        Body::empty()
    } else {
        Body::from(body)
    });
    *response.status_mut() = status;
    let out = response.headers_mut();
    rails.controller_headers(status, out);
    cors(out);
    if !bodiless && let Ok(value) = HeaderValue::from_str(&content_type) {
        out.insert(header::CONTENT_TYPE, value);
    }
    if vary {
        out.insert(header::VARY, HeaderValue::from_static("Accept"));
    }
    match etag {
        Some(etag) => {
            out.insert(header::ETAG, etag);
            out.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("max-age=0, private, must-revalidate"),
            );
        }
        None => {
            out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        }
    }
    out.insert("x-request-id", request_id);
    out.insert("x-runtime", headers::runtime(started));
    response
}

/// `head :bad_gateway`.
fn bad_gateway(rails: &Rails, request_id: HeaderValue, started: Instant) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::BAD_GATEWAY;
    let out = response.headers_mut();
    rails.controller_headers(StatusCode::BAD_GATEWAY, out);
    cors(out);
    out.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html"));
    out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    out.insert("x-request-id", request_id);
    out.insert("x-runtime", headers::runtime(started));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sends_the_path_rails_sends() {
        let at = |path: &str, query: Option<&str>| upstream_path(path, query);
        assert_eq!(at("/ingest", None), Some((false, "/".into(), false)));
        assert_eq!(at("/ingest/", None), Some((false, "/".into(), false)));
        assert_eq!(
            at("/ingest/e/", Some("ip=1&_=2")),
            Some((false, "/e?ip=1&_=2".into(), false))
        );
        assert_eq!(
            at("/decide/", Some("v=3")),
            Some((false, "/decide?v=3".into(), false))
        );
        assert_eq!(
            at("/decide/x/y", None),
            Some((false, "/decide/x/y".into(), false))
        );
        assert_eq!(
            at("/ph-static/array.js", None),
            Some((true, "/static/array.js".into(), true))
        );
        assert_eq!(
            at("/ingest//x.json", None),
            Some((false, "/x.json".into(), true))
        );
        assert_eq!(at("/ph-static/", None), None);
        assert_eq!(at("/ingest/%2e", None), None);
        assert_eq!(at("/ingest/../x", None), None);
    }

    #[test]
    fn reads_queries_rails_reads_the_same() {
        assert!(plain_query(
            "ip=1&_=1700000000000&ver=1.2.3&compression=gzip-js"
        ));
        assert!(plain_query("a=%2F"));
        assert!(!plain_query("format=json"));
        assert!(!plain_query("a[b]=1"));
        assert!(!plain_query("a=%zz"));
    }

    #[test]
    fn content_type_as_rails_sets_it() {
        assert_eq!(rails_content_type(None), "text/plain; charset=utf-8");
        assert_eq!(
            rails_content_type(Some("application/json")),
            "application/json; charset=utf-8"
        );
        assert_eq!(
            rails_content_type(Some("application/json; charset=utf-8")),
            "application/json; charset=utf-8"
        );
        assert_eq!(
            rails_content_type(Some("text/html; charset=iso-8859-1")),
            "text/html; charset=iso-8859-1"
        );
    }

    #[test]
    fn decodes_as_net_http() {
        use std::io::Write;
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(b"{\"featureFlags\":{}}").unwrap();
        let raw = Bytes::from(gz.finish().unwrap());
        assert_eq!(
            decode(Some("gzip"), raw).unwrap(),
            Bytes::from_static(b"{\"featureFlags\":{}}")
        );
        assert_eq!(
            decode(Some("br"), Bytes::from_static(b"x")).unwrap(),
            Bytes::from_static(b"x")
        );
        assert!(decode(Some("gzip"), Bytes::from_static(b"nope")).is_err());
    }

    #[test]
    fn leaves_parsed_bodies_to_rails() {
        assert!(json_body_names_format(
            Some("application/json"),
            br#"{"format":"json"}"#
        ));
        assert!(!json_body_names_format(Some("application/json"), b"[1]"));
        assert!(!json_body_names_format(Some("text/plain"), b"format"));
    }

    /// The Rails lines this unit copies: change them together.
    #[test]
    fn copies_what_rails_declares() {
        let root = std::path::Path::new(crate::original::ROOT);
        let controller =
            std::fs::read_to_string(root.join("app/controllers/posthog_proxy_controller.rb"))
                .expect("the controller");
        for line in [
            r#"POSTHOG_HOST = ENV.fetch("VITE_PUBLIC_POSTHOG_HOST", "https://us.i.posthog.com")"#,
            r#"POSTHOG_ASSETS_HOST = POSTHOG_HOST.gsub(".i.posthog.com", "-assets.i.posthog.com")"#,
            r#"response.headers["Access-Control-Allow-Methods"] = "GET, POST, OPTIONS""#,
            r#"response.headers["Access-Control-Allow-Headers"] = "Content-Type, Authorization, X-Requested-With""#,
            r#"response.headers["Access-Control-Max-Age"] = "86400""#,
            "http.read_timeout = 30",
            "http.open_timeout = 10",
            r#"path = path.sub(%r{^/ingest}, "")"#,
            r#"path = path.sub(%r{^/ph-static}, "/static")"#,
            "%w[Content-Type Accept Accept-Encoding User-Agent].each do |header|",
            r#"posthog_request["X-Forwarded-For"] = request.remote_ip"#,
            "head :bad_gateway",
        ] {
            assert!(
                controller.contains(line),
                "posthog_proxy_controller.rb: {line}"
            );
        }
    }
}
