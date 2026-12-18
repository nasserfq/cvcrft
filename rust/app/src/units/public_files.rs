//! ActionDispatch::Static for the front door without Rails (`SEERA_ORIGINAL=none`): the files in
//! `public/` (the built assets under `public/assets` and `public/vite`, the icons, the ATS
//! previews, the error pages) as Rails serves them before any route, through `units::not_found`.
//!
//! As actionpack 8.1.4's FileHandler and rack 3.2's Rack::Files do it: GET and HEAD only; the path
//! unescaped (`%XX`), refused when it is not UTF-8 or holds a NUL, `.` and `..` resolved; the file
//! itself, else (for a path whose extension Rack::Mime does not know) `path.html` and
//! `path/index.html`; for a compressible type (`text/*`, `application/javascript`,
//! `image/svg+xml`) a `.br` or `.gz` copy next to it when `Accept-Encoding` names it, with
//! `Vary: accept-encoding` whenever such a copy exists. The answer has `Last-Modified`, a bare 304
//! for exactly that `If-Modified-Since`, one byte range (206, or 416 when unsatisfiable),
//! `config.public_file_server.headers`' one-year `Cache-Control`, and ActionDispatch::SSL's HSTS.
//! Several ranges get the whole file (Rack sends `multipart/byteranges`). A file is read whole: the
//! public files are small.

use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;

use crate::headers::{self, HSTS};

/// `config.public_file_server.headers` in config/environments/production.rb: `1.year.to_i`.
const CACHE_CONTROL: HeaderValue = HeaderValue::from_static("public, max-age=31556952");

/// The file under `root/public` Rails would send for `req`, or `None` (the router goes on).
pub fn serve(root: &Path, req: &Request) -> Option<Response> {
    if req.method() != Method::GET && req.method() != Method::HEAD {
        return None;
    }
    let public = root.join("public");
    let path = clean_path(req.uri().path())?;
    let encodings = accept_encodings(req.headers());
    for (candidate, content_type) in candidates(&path) {
        if let Some(found) = try_files(&public, &candidate, content_type, &encodings) {
            return send(req, found);
        }
    }
    None
}

/// A file found, with the headers FileHandler adds (`Content-Type`, maybe `Content-Encoding` and
/// `Vary`).
struct Found {
    path: PathBuf,
    content_type: &'static str,
    encoding: Option<&'static str>,
    vary: bool,
}

/// FileHandler#clean_path: `unescape_path(path_info.chomp("/"))`, `valid_path?`,
/// `clean_path_info`.
fn clean_path(path_info: &str) -> Option<String> {
    let path = path_info.strip_suffix('/').unwrap_or(path_info);
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes
            .get(i + 1..i + 3)
            .filter(|_| bytes[i] == b'%')
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .filter(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match hex {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    let path = String::from_utf8(out).ok()?;
    if path.contains('\0') {
        return None;
    }
    let mut clean: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                clean.pop();
            }
            part => clean.push(part),
        }
    }
    Some(format!("/{}", clean.join("/")))
}

/// FileHandler#each_candidate_filepath: the path with its type (`text/plain` when Rack::Mime does
/// not know the extension), then `.html` and `/index.html` for such a path.
fn candidates(path: &str) -> Vec<(String, &'static str)> {
    let name = path.rsplit('/').next().unwrap_or("");
    // `File.extname`: from the last `.` that is not the first character.
    let ext = name
        .char_indices()
        .rev()
        .find(|&(i, c)| c == '.' && i > 0 && i + 1 < name.len())
        .map_or("", |(i, _)| &name[i..]);
    let known = mime_type(ext);
    let mut out = vec![(path.to_string(), known.unwrap_or("text/plain"))];
    if known.is_none() && ext != ".html" {
        out.push((format!("{path}.html"), "text/html"));
        out.push((format!("{path}/index.html"), "text/html"));
    }
    out
}

/// FileHandler#try_files: a compressible type looks for `.br`, then `.gz`, then the file itself.
fn try_files(
    public: &Path,
    path: &str,
    content_type: &'static str,
    encodings: &[String],
) -> Option<Found> {
    let file = public.join(path.trim_start_matches('/'));
    let compressible = content_type.starts_with("text/")
        || content_type.starts_with("application/javascript")
        || content_type.starts_with("image/svg+xml");
    let mut vary = false;
    if compressible {
        for (encoding, extension) in [("br", "br"), ("gzip", "gz")] {
            let mut copy = file.clone().into_os_string();
            copy.push(".");
            copy.push(extension);
            let copy = PathBuf::from(copy);
            if readable(&copy) {
                vary = true;
                if encodings.iter().any(|e| names_word(e, encoding)) {
                    return Some(Found {
                        path: copy,
                        content_type,
                        encoding: Some(encoding),
                        vary,
                    });
                }
            }
        }
    }
    readable(&file).then_some(Found {
        path: file,
        content_type,
        encoding: None,
        vary,
    })
}

fn readable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file()) && std::fs::File::open(path).is_ok()
}

/// `/\b#{encoding}\b/i` on an `Accept-Encoding` entry.
fn names_word(entry: &str, word: &str) -> bool {
    entry
        .to_ascii_lowercase()
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .any(|part| part == word)
}

/// `request.accept_encoding`: each entry's coding, whatever its `q`.
fn accept_encodings(headers: &HeaderMap) -> Vec<String> {
    headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|entry| entry.split(';').next().unwrap_or("").trim().to_string())
        .filter(|entry| !entry.is_empty())
        .collect()
}

/// Rack::Files#serving with FileHandler's headers.
fn send(req: &Request, found: Found) -> Option<Response> {
    let modified = std::fs::metadata(&found.path)
        .and_then(|m| m.modified())
        .ok()?;
    let last_modified = headers::http_date(modified);
    let since = req
        .headers()
        .get_all(header::IF_MODIFIED_SINCE)
        .iter()
        .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
        .collect::<Vec<_>>()
        .join(", ");
    if since == last_modified {
        let mut response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::NOT_MODIFIED;
        response
            .headers_mut()
            .insert(header::STRICT_TRANSPORT_SECURITY, HSTS);
        return Some(response);
    }
    let bytes = std::fs::read(&found.path).ok()?;
    let size = bytes.len() as u64;
    let range = req
        .headers()
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| byte_ranges(v, size));
    let mut response = Response::new(Body::empty());
    let out = response.headers_mut();
    out.insert(
        header::LAST_MODIFIED,
        HeaderValue::from_str(&last_modified).ok()?,
    );
    out.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(found.content_type),
    );
    out.insert(header::CACHE_CONTROL, CACHE_CONTROL);
    if let Some(encoding) = found.encoding {
        out.insert(header::CONTENT_ENCODING, HeaderValue::from_static(encoding));
    }
    if found.vary {
        out.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    }
    out.insert(header::STRICT_TRANSPORT_SECURITY, HSTS);
    let head = req.method() == Method::HEAD;
    let (status, body) = match range.as_deref() {
        None => (StatusCode::OK, bytes),
        Some([]) => {
            // Rack::Files#fail: a text body, with the file's type from FileHandler.
            let text = b"Byte range unsatisfiable\n".to_vec();
            out.insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes */{size}")).ok()?,
            );
            out.insert("x-cascade", HeaderValue::from_static("pass"));
            out.remove(header::LAST_MODIFIED);
            out.remove(header::CACHE_CONTROL);
            (StatusCode::RANGE_NOT_SATISFIABLE, text)
        }
        Some([(start, end)]) => {
            out.insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes {start}-{end}/{size}")).ok()?,
            );
            let part = bytes
                .get(usize::try_from(*start).ok()?..=usize::try_from(*end).ok()?)?
                .to_vec();
            (StatusCode::PARTIAL_CONTENT, part)
        }
        Some(_) => (StatusCode::OK, bytes),
    };
    out.insert(header::CONTENT_LENGTH, HeaderValue::from(body.len()));
    *response.status_mut() = status;
    if !head {
        *response.body_mut() = Body::from(body);
    }
    Some(response)
}

/// `Rack::Utils.get_byte_ranges`: `None` to send the whole file, an empty list when
/// unsatisfiable, else inclusive ranges.
fn byte_ranges(http_range: &str, size: u64) -> Option<Vec<(u64, u64)>> {
    if size == 0 {
        return None;
    }
    let specs = http_range.split_once("bytes=")?.1;
    let specs = specs.split(';').next().unwrap_or("");
    if specs.is_empty() {
        return None;
    }
    let mut ranges = Vec::new();
    for spec in specs.split(',').map(|s| s.trim_start_matches([' ', '\t'])) {
        if !spec.contains('-') {
            return None;
        }
        let mut parts = spec.split('-');
        let (r0, r1) = (parts.next().unwrap_or(""), parts.next());
        let r1 = r1.filter(|r| !r.is_empty());
        let (start, end) = if r0.is_empty() {
            let suffix = ruby_to_u(r1?);
            (size.saturating_sub(suffix), size - 1)
        } else {
            let start = ruby_to_u(r0);
            match r1 {
                None => (start, size - 1),
                Some(r1) => {
                    let end = ruby_to_u(r1);
                    if end < start {
                        return None;
                    }
                    (start, end.min(size - 1))
                }
            }
        };
        if start <= end {
            ranges.push((start, end));
        }
    }
    let total: u64 = ranges.iter().map(|(a, b)| b - a + 1).sum();
    if total > size {
        return Some(Vec::new());
    }
    Some(ranges)
}

/// Ruby's `to_i` for a range bound: the leading digits, 0 for none.
fn ruby_to_u(text: &str) -> u64 {
    let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().unwrap_or(0)
}

/// `Rack::Mime.mime_type(ext, nil)` for the extensions a public file of this app has, or might
/// (rack 3.2.4's table); `None` for one it does not know.
fn mime_type(ext: &str) -> Option<&'static str> {
    Some(match ext.to_ascii_lowercase().as_str() {
        ".css" => "text/css",
        ".csv" => "text/csv",
        ".eot" => "application/vnd.ms-fontobject",
        ".gif" => "image/gif",
        ".gz" => "application/x-gzip",
        ".htm" | ".html" => "text/html",
        ".ico" => "image/vnd.microsoft.icon",
        ".jpeg" | ".jpg" => "image/jpeg",
        ".js" | ".mjs" => "text/javascript",
        ".json" => "application/json",
        ".log" | ".txt" => "text/plain",
        ".mp3" => "audio/mpeg",
        ".mp4" => "video/mp4",
        ".otf" => "font/otf",
        ".pdf" => "application/pdf",
        ".png" => "image/png",
        ".svg" => "image/svg+xml",
        ".ttf" => "font/ttf",
        ".wasm" => "application/wasm",
        ".webm" => "video/webm",
        ".webp" => "image/webp",
        ".woff" => "font/woff",
        ".woff2" => "font/woff2",
        ".xml" => "application/xml",
        ".yaml" | ".yml" => "text/yaml",
        ".zip" => "application/zip",
        ".avif" => "image/avif",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(target: &str, headers: &[(&str, &str)]) -> Request {
        let mut builder = axum::http::Request::builder().uri(target);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder.body(Body::empty()).expect("a request")
    }

    fn root() -> &'static Path {
        Path::new(crate::original::ROOT)
    }

    #[test]
    fn cleans_paths_as_rack_does() {
        assert_eq!(clean_path("/a/./b/../c/").as_deref(), Some("/a/c"));
        assert_eq!(
            clean_path("/../../etc/passwd").as_deref(),
            Some("/etc/passwd")
        );
        assert_eq!(clean_path("/%2e%2e/x").as_deref(), Some("/x"));
        assert_eq!(clean_path("/a%00b"), None);
        assert_eq!(clean_path("/a%ff"), None);
    }

    #[test]
    fn candidates_as_file_handler_lists_them() {
        assert_eq!(
            candidates("/robots.txt"),
            vec![("/robots.txt".into(), "text/plain")]
        );
        assert_eq!(
            candidates("/404"),
            vec![
                ("/404".into(), "text/plain"),
                ("/404.html".into(), "text/html"),
                ("/404/index.html".into(), "text/html"),
            ]
        );
        assert_eq!(candidates("/a.map").len(), 3);
    }

    #[test]
    fn serves_public_files_and_nothing_else() {
        let response = serve(root(), &get("/icon.png", &[])).expect("the icon");
        assert_eq!(response.status(), StatusCode::OK);
        let h = response.headers();
        assert_eq!(h["content-type"], "image/png");
        assert_eq!(h["cache-control"], "public, max-age=31556952");
        assert!(h.contains_key("last-modified") && h.contains_key("strict-transport-security"));
        let since = h["last-modified"].to_str().expect("a date").to_string();
        let fresh =
            serve(root(), &get("/icon.png", &[("if-modified-since", &since)])).expect("a 304");
        assert_eq!(fresh.status(), StatusCode::NOT_MODIFIED);
        // `/404` is public/404.html, served with a 200 as Rails does.
        let page = serve(root(), &get("/404", &[])).expect("the page");
        assert_eq!(page.headers()["content-type"], "text/html");
        let partial = serve(root(), &get("/icon.png", &[("range", "bytes=0-9")])).expect("206");
        assert_eq!(partial.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(partial.headers()["content-length"], "10");
        for missing in [
            "/vite/assets/application-00000000.js",
            "/.env",
            "/../Gemfile",
            "/config/database.yml",
        ] {
            assert!(serve(root(), &get(missing, &[])).is_none(), "{missing}");
        }
        let post = axum::http::Request::builder()
            .method(Method::POST)
            .uri("/icon.png")
            .body(Body::empty())
            .expect("a request");
        assert!(serve(root(), &post).is_none());
    }

    #[test]
    fn byte_ranges_as_rack_reads_them() {
        assert_eq!(byte_ranges("bytes=0-9", 100), Some(vec![(0, 9)]));
        assert_eq!(byte_ranges("bytes=-10", 100), Some(vec![(90, 99)]));
        assert_eq!(byte_ranges("bytes=90-", 100), Some(vec![(90, 99)]));
        assert_eq!(byte_ranges("bytes=9-0", 100), None);
        assert_eq!(byte_ranges("bytes=200-300", 100), Some(vec![]));
        assert_eq!(byte_ranges("bytes=0-99,0-99", 100), Some(vec![]));
        assert_eq!(byte_ranges("items=0-9", 100), None);
    }
}
