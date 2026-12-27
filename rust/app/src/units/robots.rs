//! `GET /robots.txt`: `public/robots.txt` as ActionDispatch::Static serves it in production.
//!
//! Rack::Files gives `Last-Modified` from the file and a bare 304 when `If-Modified-Since` is
//! exactly that date; `config.public_file_server.headers` adds the one-year `Cache-Control`, and
//! ActionDispatch::SSL adds HSTS to both. Thruster, in front, keeps the answer a year, gzips it and
//! adds `Vary` and `X-Cache`, as it does to Rails' answer.
//!
//! Rails answers other methods, `Range` (byte ranges and 416), upgrades, and more than one
//! `If-Modified-Since`.

use std::path::Path;
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::Response;

use crate::headers::{self, HSTS};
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
        })
    }

    /// Rails' answer, or `None` when Rails should give it.
    pub fn answer(&self, req: &Request) -> Option<Response> {
        let (method, headers) = (req.method(), req.headers());
        if !(method == Method::GET || method == Method::HEAD)
            || headers.contains_key(header::RANGE)
            || headers::upgrades(headers)
        {
            return None;
        }
        let mut since = headers.get_all(header::IF_MODIFIED_SINCE).iter();
        let fresh = match (since.next(), since.next()) {
            (Some(_), Some(_)) => return None,
            (Some(date), None) => date.as_bytes() == self.last_modified.as_bytes(),
            (None, _) => false,
        };
        if fresh {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::NOT_MODIFIED;
            response
                .headers_mut()
                .insert(header::STRICT_TRANSPORT_SECURITY, HSTS);
            return Some(response);
        }
        let body = if method == Method::HEAD {
            Body::empty()
        } else {
            Body::from(self.body.clone())
        };
        let mut response = Response::new(body);
        let out = response.headers_mut();
        out.insert(header::LAST_MODIFIED, self.last_modified.clone());
        out.insert(header::CONTENT_TYPE, CONTENT_TYPE);
        out.insert(header::CACHE_CONTROL, CACHE_CONTROL);
        out.insert(header::CONTENT_LENGTH, HeaderValue::from(self.body.len()));
        out.insert(header::STRICT_TRANSPORT_SECURITY, HSTS);
        Some(response)
    }
}

pub async fn serve(
    robots: Arc<Robots>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    match robots.answer(&req) {
        Some(response) => response,
        // No route has the file: with no Rails, ActionDispatch::Static, else the routing 404.
        None if super::not_found::no_original() => {
            super::not_found::serve(super::not_found::pages(), req).await
        }
        None => original::fallback("robots", "declined", State(original), req).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn robots() -> Robots {
        Robots::load(Path::new(original::ROOT)).expect("public/robots.txt")
    }

    fn request(method: Method, headers: &[(&str, &str)]) -> Request {
        let mut builder = axum::http::Request::builder()
            .method(method)
            .uri("/robots.txt?a=1")
            .header("host", "cvcrft.com");
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder.body(Body::empty()).expect("a request")
    }

    async fn body(response: Response) -> Bytes {
        axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("a body")
    }

    #[tokio::test]
    async fn answers_the_file_as_rack_files_does() {
        let robots = robots();
        let ok = robots
            .answer(&request(Method::GET, &[("accept-encoding", "gzip")]))
            .expect("an answer");
        assert_eq!(ok.status(), StatusCode::OK);
        let h = ok.headers();
        assert_eq!(h["cache-control"], "public, max-age=31556952");
        assert_eq!(h["content-type"], "text/plain");
        assert_eq!(h["content-length"], robots.body.len().to_string().as_str());
        assert_eq!(
            h["strict-transport-security"],
            "max-age=63072000; includeSubDomains"
        );
        assert!(h["last-modified"].to_str().expect("text").ends_with(" GMT"));
        assert_eq!(h.len(), 5, "Thruster adds Vary and X-Cache");
        let file =
            std::fs::read(Path::new(original::ROOT).join("public/robots.txt")).expect("file");
        assert_eq!(body(ok).await, file);

        let head = robots
            .answer(&request(Method::HEAD, &[]))
            .expect("an answer");
        assert_eq!(
            head.headers()["content-length"],
            robots.body.len().to_string().as_str()
        );
        assert!(body(head).await.is_empty());
    }

    #[tokio::test]
    async fn answers_304_only_for_the_exact_last_modified() {
        let robots = robots();
        let date = robots.last_modified.to_str().expect("text").to_string();
        let not_modified = robots
            .answer(&request(Method::GET, &[("if-modified-since", &date)]))
            .expect("an answer");
        assert_eq!(not_modified.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(not_modified.headers().len(), 1, "HSTS only");
        assert!(body(not_modified).await.is_empty());
        let old = [("if-modified-since", "Thu, 01 Jan 2015 00:00:00 GMT")];
        let ok = robots
            .answer(&request(Method::GET, &old))
            .expect("an answer");
        assert_eq!(ok.status(), StatusCode::OK);
    }

    #[test]
    fn leaves_what_it_cannot_match_to_rails() {
        let robots = robots();
        let rails = |method: Method, headers: &[(&str, &str)]| {
            robots.answer(&request(method, headers)).is_none()
        };
        assert!(rails(Method::POST, &[]));
        assert!(rails(Method::OPTIONS, &[]));
        assert!(rails(Method::GET, &[("range", "bytes=0-9")]));
        assert!(rails(Method::GET, &[("upgrade", "websocket")]));
        let date = robots.last_modified.to_str().expect("text").to_string();
        assert!(rails(
            Method::GET,
            &[("if-modified-since", &date), ("if-modified-since", &date)]
        ));
        assert!(!rails(Method::HEAD, &[("accept-encoding", "gzip")]));
    }
}
