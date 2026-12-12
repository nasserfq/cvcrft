//! `GET /robots.txt`: `public/robots.txt` as visitors get it today, from Thruster's cache.
//!
//! In production ActionDispatch::Static serves the file (Rack::Files: `Last-Modified` from the
//! file, 304 when `If-Modified-Since` is exactly that, the one-year `Cache-Control` of
//! `config.public_file_server.headers`, HSTS), and Thruster keeps that answer a year per method,
//! path, query and host: `X-Cache: miss` the first time, then `hit`, a hit ignoring
//! `If-Modified-Since`. Rust answers the hits, built from the same file; the first request for a
//! key goes on to Rails, so Thruster's cache fills as before, and Rust learns the key from the
//! answer coming back (only when that answer is the one Rust would build).
//!
//! Rails also answers other methods, `Range`, upgrades, and a GET that accepts gzip (Thruster's
//! gzip bytes cannot be made here).

use std::path::Path;
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;

use crate::headers::{self, Cache, HSTS};
use crate::original::{self, Original};

/// Kill switch: `RUST_ANYTHING_UNIT_ROBOTS=original` leaves `/robots.txt` to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_ROBOTS";

pub const PATH: &str = "/robots.txt";

/// `config.public_file_server.headers` in config/environments/production.rb: `1.year.to_i`.
const CACHE_CONTROL: HeaderValue = HeaderValue::from_static("public, max-age=31556952");
const CONTENT_TYPE: HeaderValue = HeaderValue::from_static("text/plain");

pub struct Robots {
    body: Bytes,
    last_modified: HeaderValue,
    cache: Cache,
}

impl Robots {
    /// Reads `public/robots.txt` under the Rails root once. An `Err` keeps the unit off: Rails
    /// serves a `.gz` or `.br` copy next to it with a `Vary` of its own.
    pub fn load(root: &Path) -> Result<Self, String> {
        let path = root.join("public/robots.txt");
        for copy in ["robots.txt.gz", "robots.txt.br"] {
            if root.join("public").join(copy).exists() {
                return Err(format!("public/{copy} exists"));
            }
        }
        let body = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let modified = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let last_modified =
            HeaderValue::from_str(&headers::http_date(modified)).map_err(|e| e.to_string())?;
        Ok(Self {
            body: Bytes::from(body),
            last_modified,
            cache: Cache::new(32_768),
        })
    }

    /// Thruster's cache key for a request Rust may answer, or `None` when Rails answers it.
    fn key(&self, req: &Request) -> Option<String> {
        let (method, headers) = (req.method(), req.headers());
        let answerable = (method == Method::GET || method == Method::HEAD)
            && !headers::bypasses_cache(method, headers)
            && !headers::upgrades(headers)
            && !headers::gzips(method, headers);
        answerable.then(|| headers::cache_key(method, PATH, req.uri().query(), headers))
    }

    /// Thruster's copy of the answer, when it holds one for this request.
    pub fn answer(&self, req: &Request) -> Option<Response> {
        let key = self.key(req)?;
        if !self.cache.holds(&key) {
            return None;
        }
        let body = if req.method() == Method::HEAD {
            Body::empty()
        } else {
            Body::from(self.body.clone())
        };
        let mut response = Response::new(body);
        let headers = response.headers_mut();
        headers.insert(header::CACHE_CONTROL, CACHE_CONTROL);
        headers.insert(header::CONTENT_TYPE, CONTENT_TYPE);
        headers.insert(header::LAST_MODIFIED, self.last_modified.clone());
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(self.body.len()));
        headers.insert(header::STRICT_TRANSPORT_SECURITY, HSTS);
        headers::thruster(headers, "hit");
        Some(response)
    }

    /// Notes that Thruster now holds the answer Rails gave for `key`, when Thruster says it kept
    /// it and it is the answer [`Robots::answer`] builds (gzipped or not).
    fn learn(&self, key: String, status: StatusCode, headers: &HeaderMap) {
        let kept = headers
            .get("x-cache")
            .is_some_and(|x| x == "miss" || x == "hit");
        let length = HeaderValue::from(self.body.len());
        let same = status == StatusCode::OK
            && headers.get(header::CACHE_CONTROL) == Some(&CACHE_CONTROL)
            && headers.get(header::CONTENT_TYPE) == Some(&CONTENT_TYPE)
            && headers.get(header::LAST_MODIFIED) == Some(&self.last_modified)
            && (headers.contains_key(header::CONTENT_ENCODING)
                || headers.get(header::CONTENT_LENGTH) == Some(&length));
        if let (true, true, Some(lifetime)) = (kept, same, headers::cache_lifetime(status, headers))
        {
            self.cache.store(key, lifetime);
        }
    }
}

pub async fn serve(
    robots: Arc<Robots>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    if let Some(response) = robots.answer(&req) {
        return response;
    }
    let method = req.method().clone();
    let key = (method == Method::GET || method == Method::HEAD)
        .then(|| headers::cache_key(&method, PATH, req.uri().query(), req.headers()));
    let response = original::proxy(State(original), req).await;
    if let Some(key) = key {
        robots.learn(key, response.status(), response.headers());
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn robots() -> Robots {
        Robots::load(Path::new(original::ROOT)).expect("public/robots.txt")
    }

    fn request(method: Method, target: &str, headers: &[(&str, &str)]) -> Request {
        let mut builder = axum::http::Request::builder()
            .method(method)
            .uri(target)
            .header("host", "cvcrft.com");
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder.body(Body::empty()).expect("a request")
    }

    /// What Rails sends back through Thruster for the file.
    fn rails_answer(robots: &Robots, x_cache: &'static str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::CACHE_CONTROL, CACHE_CONTROL);
        headers.insert(header::CONTENT_TYPE, CONTENT_TYPE);
        headers.insert(header::LAST_MODIFIED, robots.last_modified.clone());
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(robots.body.len()));
        headers.insert("x-cache", HeaderValue::from_static(x_cache));
        headers
    }

    async fn body(response: Response) -> Bytes {
        axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("a body")
    }

    #[tokio::test]
    async fn answers_once_thruster_holds_the_file() {
        let robots = robots();
        let get = request(Method::GET, "/robots.txt?b=2&a=1", &[]);
        assert!(
            robots.answer(&get).is_none(),
            "the first request goes to Rails"
        );
        robots.learn(
            robots.key(&get).expect("a key"),
            StatusCode::OK,
            &rails_answer(&robots, "miss"),
        );
        let hit = robots
            .answer(&request(Method::GET, "/robots.txt?a=1&b=2", &[]))
            .expect("an answer");
        assert_eq!(hit.status(), StatusCode::OK);
        let h = hit.headers();
        assert_eq!(h["cache-control"], "public, max-age=31556952");
        assert_eq!(h["content-type"], "text/plain");
        assert_eq!(h["content-length"], robots.body.len().to_string().as_str());
        assert_eq!(
            h["strict-transport-security"],
            "max-age=63072000; includeSubDomains"
        );
        assert_eq!(h["vary"], "Accept-Encoding");
        assert_eq!(h["x-cache"], "hit");
        assert!(h["last-modified"].to_str().expect("text").ends_with(" GMT"));
        assert_eq!(h.len(), 7);
        let file =
            std::fs::read(Path::new(original::ROOT).join("public/robots.txt")).expect("file");
        assert_eq!(body(hit).await, file);
        let since = [("if-modified-since", "Thu, 01 Jan 2015 00:00:00 GMT")];
        let ims = request(Method::GET, "/robots.txt?a=1&b=2", &since);
        assert_eq!(
            robots.answer(&ims).expect("a hit").status(),
            StatusCode::OK,
            "a hit ignores If-Modified-Since"
        );
        let head = request(Method::HEAD, "/robots.txt?a=1&b=2", &[]);
        assert!(robots.answer(&head).is_none(), "HEAD has a key of its own");
        robots.learn(
            robots.key(&head).expect("a key"),
            StatusCode::OK,
            &rails_answer(&robots, "miss"),
        );
        let head = robots.answer(&head).expect("a hit");
        assert_eq!(
            head.headers()["content-length"],
            robots.body.len().to_string().as_str()
        );
        assert!(body(head).await.is_empty());
    }

    #[test]
    fn learns_only_answers_thruster_kept_and_rust_would_build() {
        let robots = robots();
        let get = request(Method::GET, "/robots.txt", &[]);
        let key = || robots.key(&get).expect("a key");
        robots.learn(
            key(),
            StatusCode::NOT_MODIFIED,
            &rails_answer(&robots, "miss"),
        );
        robots.learn(
            key(),
            StatusCode::PARTIAL_CONTENT,
            &rails_answer(&robots, "bypass"),
        );
        robots.learn(key(), StatusCode::OK, &rails_answer(&robots, "bypass"));
        let mut changed = rails_answer(&robots, "miss");
        changed.insert(header::LAST_MODIFIED, HeaderValue::from_static("x"));
        robots.learn(key(), StatusCode::OK, &changed);
        assert!(robots.answer(&get).is_none());
        let mut gzipped = rails_answer(&robots, "hit");
        gzipped.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        gzipped.insert(header::CONTENT_LENGTH, HeaderValue::from_static("448"));
        robots.learn(key(), StatusCode::OK, &gzipped);
        assert!(robots.answer(&get).is_some());
    }

    #[test]
    fn leaves_what_it_cannot_match_to_rails() {
        let robots = robots();
        let key = |method: Method, headers: &[(&str, &str)]| {
            robots.key(&request(method, "/robots.txt", headers))
        };
        assert!(key(Method::POST, &[]).is_none());
        assert!(key(Method::GET, &[("accept-encoding", "gzip")]).is_none());
        assert!(key(Method::GET, &[("range", "bytes=0-9")]).is_none());
        assert!(key(Method::GET, &[("upgrade", "websocket")]).is_none());
        assert!(key(Method::HEAD, &[("accept-encoding", "gzip")]).is_some());
        assert!(key(Method::GET, &[("accept-encoding", "br")]).is_some());
    }
}
