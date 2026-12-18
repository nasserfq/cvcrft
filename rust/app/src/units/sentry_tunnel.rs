//! Sentry's tunnel: `POST /api/e`, where the browser SDK (app/frontend/lib/sentry.js, `tunnel`)
//! posts its envelopes on our own domain so ad blockers let them through, as the PostHog proxy
//! does for PostHog. Rust only: Rails has no such route.
//!
//! The body (at most 1 MB, else 413) is a Sentry envelope; its first line is JSON naming the
//! `dsn`. Only a DSN with `SENTRY_DSN`'s host, port and project id is relayed (else 400), so the
//! route is never an open proxy. It goes to the DSN's `/api/<project>/envelope/` as
//! `application/x-sentry-envelope`, with 5 seconds in all, through the proxy the environment
//! names. The visitor's IP is not forwarded (`sendDefaultPii` stays off for PDPL), nor are their
//! cookies or headers. The answer: Sentry's status with its `X-Sentry-Rate-Limits` and
//! `Retry-After` (the SDK backs off on them), an empty body, `no-store`. Sentry unreachable: 502,
//! the body never logged. `SENTRY_DSN` unset: 404.
//!
//! The kill switch's `original` means no tunnel: `/api/e` then goes to Rails, which has no route
//! for it and answers 404, so browser events are lost until the switch is back on.

use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;

use crate::effects::https::{native_roots, tls_config};
use crate::original::Original;

/// Kill switch: `RUST_ANYTHING_UNIT_SENTRY_TUNNEL=original` turns the tunnel off (Rails 404s).
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_SENTRY_TUNNEL";

/// The route: neutral, so blockers' lists do not match it. sentry.js names it too.
pub const PATH: &str = "/api/e";

/// The largest envelope relayed.
const MAX_BODY: usize = 1024 * 1024;

/// The whole upstream request, connect to last byte.
const TIMEOUT: Duration = Duration::from_secs(5);

/// The Sentry response headers the SDK reads.
const PASSED_BACK: [&str; 2] = ["x-sentry-rate-limits", "retry-after"];

/// What a DSN names: where its envelopes go and what an envelope's DSN must match.
#[derive(Debug, PartialEq)]
struct Dsn {
    /// `https` or `http`.
    scheme: &'static str,
    /// Lowercased.
    host: String,
    /// The port named, `None` for the scheme's own.
    port: Option<u16>,
    /// The path before the project id, with its leading slash, or empty.
    prefix: String,
    project: String,
}

impl Dsn {
    /// `http[s]://KEY[:SECRET]@HOST[:PORT]/[PATH/]PROJECT`; `None` for anything else.
    fn parse(dsn: &str) -> Option<Self> {
        let dsn = dsn.trim();
        let (scheme, rest) = if let Some(rest) = dsn.strip_prefix("https://") {
            ("https", rest)
        } else {
            ("http", dsn.strip_prefix("http://")?)
        };
        let (userinfo, rest) = rest.split_once('@')?;
        let (authority, path) = rest.split_once('/')?;
        let word = |text: &str| {
            !text.is_empty()
                && text
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        };
        let key = userinfo.split_once(':').map_or(userinfo, |(key, _)| key);
        let (host, port) = match authority.split_once(':') {
            Some((host, port)) => (host, Some(port.parse::<u16>().ok()?)),
            None => (authority, None),
        };
        let default = if scheme == "https" { 443 } else { 80 };
        let port = port.filter(|port| *port != default);
        let path = path.trim_end_matches('/');
        if !word(key) || !word(host) || !path.split('/').all(word) {
            return None;
        }
        let (prefix, project) = match path.rsplit_once('/') {
            Some((prefix, project)) => (format!("/{prefix}"), project),
            None => (String::new(), path),
        };
        Some(Self {
            scheme,
            host: host.to_ascii_lowercase(),
            port,
            prefix,
            project: project.to_string(),
        })
    }

    /// The same Sentry project: host, port and project id.
    fn same_project(&self, other: &Dsn) -> bool {
        self.host == other.host && self.port == other.port && self.project == other.project
    }

    /// `<scheme>://<host>[:<port>][<prefix>]/api/<project>/envelope/`.
    fn envelope_url(&self) -> String {
        let port = self.port.map(|p| format!(":{p}")).unwrap_or_default();
        format!(
            "{}://{}{port}{}/api/{}/envelope/",
            self.scheme, self.host, self.prefix, self.project
        )
    }
}

/// Why an envelope is not relayed.
#[derive(Debug, PartialEq)]
enum Refused {
    /// No JSON header line, or no `dsn` in it, or one Rust does not read.
    Malformed,
    /// Another Sentry project's DSN.
    OtherProject,
}

/// Where the envelope goes when its header names our project.
fn upstream(ours: &Dsn, envelope: &[u8]) -> Result<String, Refused> {
    let first = envelope.split(|b| *b == b'\n').next().unwrap_or_default();
    let header: serde_json::Value =
        serde_json::from_slice(first).map_err(|_| Refused::Malformed)?;
    let theirs = header
        .get("dsn")
        .and_then(serde_json::Value::as_str)
        .and_then(Dsn::parse)
        .ok_or(Refused::Malformed)?;
    if !ours.same_project(&theirs) {
        return Err(Refused::OtherProject);
    }
    Ok(ours.envelope_url())
}

pub struct Tunnel {
    /// `SENTRY_DSN`; `None` when unset or blank (the route then 404s).
    dsn: Option<Dsn>,
    client: reqwest::Client,
}

impl Tunnel {
    pub fn load(env: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .use_preconfigured_tls(tls_config(native_roots()))
            .timeout(TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| e.to_string())?;
        Self::with_client(env("SENTRY_DSN").as_deref(), client)
    }

    fn with_client(dsn: Option<&str>, client: reqwest::Client) -> Result<Self, String> {
        let dsn = match dsn.filter(|dsn| !dsn.trim().is_empty()) {
            Some(text) => {
                Some(Dsn::parse(text).ok_or("SENTRY_DSN: not a DSN Rust reads".to_string())?)
            }
            None => None,
        };
        Ok(Self { dsn, client })
    }
}

/// Adds the tunnel's route to `router` when its switch is on.
pub fn wire(router: axum::Router<Original>, on: &impl Fn(&str) -> bool) -> axum::Router<Original> {
    if !on(SWITCH) {
        return router;
    }
    match Tunnel::load(|name| std::env::var(name).ok()) {
        Ok(tunnel) => {
            let tunnel = std::sync::Arc::new(tunnel);
            router.route(
                PATH,
                axum::routing::post(move |req: Request| serve(tunnel.clone(), req)),
            )
        }
        Err(why) => {
            eprintln!("front door: {SWITCH} off: {why}");
            router
        }
    }
}

pub async fn serve(tunnel: std::sync::Arc<Tunnel>, req: Request) -> Response {
    let Some(ours) = &tunnel.dsn else {
        return status(StatusCode::NOT_FOUND);
    };
    let declared = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|length| length > MAX_BODY as u64) {
        return status(StatusCode::PAYLOAD_TOO_LARGE);
    }
    // Over the cap, or the visitor gone mid-body: nothing to relay either way.
    let Ok(body) = axum::body::to_bytes(req.into_body(), MAX_BODY).await else {
        return status(StatusCode::PAYLOAD_TOO_LARGE);
    };
    let url = match upstream(ours, &body) {
        Ok(url) => url,
        Err(_) => return status(StatusCode::BAD_REQUEST),
    };
    match forward(&tunnel.client, &url, body).await {
        Ok((code, headers)) => {
            let mut response = status(code);
            for name in PASSED_BACK {
                if let Some(value) = headers.get(name) {
                    response.headers_mut().insert(name, value.clone());
                }
            }
            response
        }
        Err(why) => {
            eprintln!("front door: {SWITCH}: Sentry unreachable: {why}");
            status(StatusCode::BAD_GATEWAY)
        }
    }
}

/// The envelope sent on as it came, with nothing of the visitor's.
async fn forward(
    client: &reqwest::Client,
    url: &str,
    body: Bytes,
) -> Result<(StatusCode, HeaderMap), String> {
    let response = client
        .post(url)
        .header(header::CONTENT_TYPE, "application/x-sentry-envelope")
        .body(body)
        .send()
        .await
        .map_err(|e| e.without_url().to_string())?;
    Ok((response.status(), response.headers().clone()))
}

fn status(code: StatusCode) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = code;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    const OURS: &str = "https://abc123@o4507.ingest.us.sentry.io/4508";

    fn envelope(dsn: &str) -> Vec<u8> {
        format!(
            "{{\"event_id\":\"9ec79c33ec9942ab8353589fcb2e04dc\",\"dsn\":\"{dsn}\"}}\n{{\"type\":\"event\"}}\n{{}}"
        )
        .into_bytes()
    }

    fn ours() -> Dsn {
        Dsn::parse(OURS).unwrap()
    }

    #[test]
    fn relays_our_project_to_its_envelope_endpoint() {
        assert_eq!(
            upstream(&ours(), &envelope(OURS)),
            Ok("https://o4507.ingest.us.sentry.io/api/4508/envelope/".into())
        );
        // Another key, a secret, the scheme's port or the host's case: the same project.
        assert!(
            upstream(
                &ours(),
                &envelope("https://other:s@O4507.ingest.us.sentry.io:443/4508")
            )
            .is_ok()
        );
    }

    #[test]
    fn refuses_other_projects() {
        for dsn in [
            "https://abc123@o4507.ingest.us.sentry.io/4509",
            "https://abc123@o1.ingest.us.sentry.io/4508",
            "https://abc123@attacker.example/4508",
            "https://abc123@o4507.ingest.us.sentry.io:8443/4508",
        ] {
            assert_eq!(
                upstream(&ours(), &envelope(dsn)),
                Err(Refused::OtherProject),
                "{dsn}"
            );
        }
    }

    #[test]
    fn refuses_malformed_headers() {
        for body in [
            &b""[..],
            b"not json\n{}",
            b"{\"event_id\":\"x\"}\n{}",
            b"{\"dsn\":42}\n{}",
            b"{\"dsn\":\"https://o4507.ingest.us.sentry.io/4508\"}\n{}",
            b"[\"https://abc123@o4507.ingest.us.sentry.io/4508\"]",
        ] {
            assert_eq!(
                upstream(&ours(), body),
                Err(Refused::Malformed),
                "{}",
                String::from_utf8_lossy(body)
            );
        }
    }

    #[test]
    fn builds_the_envelope_url() {
        let url = |dsn: &str| Dsn::parse(dsn).map(|d| d.envelope_url());
        assert_eq!(
            url("https://k@o1.ingest.de.sentry.io:443/sub/42"),
            Some("https://o1.ingest.de.sentry.io/sub/api/42/envelope/".into())
        );
        assert_eq!(
            url("http://k@127.0.0.1:9000/7"),
            Some("http://127.0.0.1:9000/api/7/envelope/".into())
        );
        assert_eq!(url("ftp://k@host/1"), None);
        assert_eq!(url("https://host/1"), None);
        assert_eq!(url("https://k@host"), None);
        assert_eq!(url("https://k@host:x/1"), None);
    }

    fn tunnel(dsn: Option<&str>) -> Arc<Tunnel> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(TIMEOUT)
            .build()
            .unwrap();
        Arc::new(Tunnel::with_client(dsn, client).unwrap())
    }

    fn post(body: Vec<u8>) -> Request {
        Request::post(PATH)
            .header(header::CONTENT_TYPE, "text/plain;charset=UTF-8")
            .header(header::COOKIE, "_session=secret")
            .header("x-forwarded-for", "203.0.113.9")
            .body(Body::from(body))
            .unwrap()
    }

    #[tokio::test]
    async fn answers_without_relaying() {
        let status = |r: Response| r.status();
        assert_eq!(
            status(serve(tunnel(None), post(envelope(OURS))).await),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            status(serve(tunnel(Some(OURS)), post(vec![b'x'; MAX_BODY + 1])).await),
            StatusCode::PAYLOAD_TOO_LARGE
        );
        let mut declared = post(envelope(OURS));
        declared
            .headers_mut()
            .insert(header::CONTENT_LENGTH, HeaderValue::from_static("2000000"));
        assert_eq!(
            status(serve(tunnel(Some(OURS)), declared).await),
            StatusCode::PAYLOAD_TOO_LARGE
        );
        assert_eq!(
            status(
                serve(
                    tunnel(Some(OURS)),
                    post(envelope("https://k@evil.example/4508"))
                )
                .await
            ),
            StatusCode::BAD_REQUEST
        );
        assert!(Tunnel::with_client(Some("nope"), reqwest::Client::new()).is_err());
    }

    /// One request to a local Sentry: what it was sent, and Sentry's answer passed back.
    #[tokio::test]
    async fn relays_to_sentry_without_the_visitor() {
        type Seen = Arc<Mutex<Option<(String, HeaderMap, Bytes)>>>;
        let seen: Seen = Arc::default();
        let app = {
            let seen = seen.clone();
            axum::Router::new().fallback(move |req: Request| {
                let seen = seen.clone();
                async move {
                    let path = req.uri().path().to_string();
                    let headers = req.headers().clone();
                    let body = axum::body::to_bytes(req.into_body(), MAX_BODY)
                        .await
                        .unwrap();
                    *seen.lock().unwrap() = Some((path, headers, body));
                    Response::builder()
                        .status(StatusCode::TOO_MANY_REQUESTS)
                        .header("retry-after", "60")
                        .header("x-sentry-rate-limits", "60:error:organization")
                        .body(Body::from("{}"))
                        .unwrap()
                }
            })
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let dsn = format!("http://k@127.0.0.1:{port}/7");
        let body = envelope(&dsn);
        let response = serve(tunnel(Some(&dsn)), post(body.clone())).await;
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(response.headers()["retry-after"], "60");
        assert_eq!(
            response.headers()["x-sentry-rate-limits"],
            "60:error:organization"
        );

        let (path, headers, sent) = seen.lock().unwrap().take().unwrap();
        assert_eq!(path, "/api/7/envelope/");
        assert_eq!(
            headers[header::CONTENT_TYPE],
            "application/x-sentry-envelope"
        );
        assert!(!headers.contains_key("x-forwarded-for"));
        assert!(!headers.contains_key(header::COOKIE));
        assert_eq!(sent, Bytes::from(body));

        // Sentry gone: 502.
        let gone = "http://k@127.0.0.1:1/7";
        let response = serve(tunnel(Some(gone)), post(envelope(gone))).await;
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    }
}
