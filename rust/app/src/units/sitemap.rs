//! `GET /sitemap.xml`: app/controllers/sitemaps_controller.rb and app/views/sitemaps/index.xml.erb,
//! with what ApplicationController and production add around it: the locale cookie
//! (`switch_locale`), Rack::ETag and Rack::ConditionalGet (`If-None-Match` -> 304), the security
//! headers and CSP, `X-Request-Id` and `X-Runtime`. Thruster, in front, gzips it and adds `Vary`
//! and `X-Cache` (the answer is `private`, so it never keeps it).
//!
//! The pages come from config/seo_data.yml, read once at start (Rails reads it per request; the
//! image never changes it). Rails answers what this cannot be sure of: other methods, a body, a
//! browser `allow_browser` might turn away, a cookie other than `locale`
//! or `analytics_consent` (a session or remember-me cookie signs a user in, and a signed-in user's
//! locale is saved), a query other than plain `key=value` pairs, and an `X-Request-Id` Rails
//! would empty.
//!
//! With no Rails behind the front door (`SEERA_ORIGINAL=none`), `html::public::Door` reads what
//! this declines as Rails reads it: a query Rack cannot parse (400), a browser `allow_browser`
//! turns away (406), a nested `locale` (`params[:locale]` an Array or Hash: present, never valid,
//! so `switch_locale` saves the cookie of the locale it falls back on), any cookie (a session that
//! does not decrypt is empty and not written again; a Warden user or a remember-me cookie signs
//! the user in, with the locale saved on the user when it changed, and the session written again).

use std::path::Path;
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use sha2::{Digest, Sha256};
use yaml_rust2::{Yaml, YamlLoader};

use super::html::public::{Door, Entry};
use crate::headers::{self, Rails};
use crate::original::{self, Original};

/// Kill switch: `RUST_ANYTHING_UNIT_SITEMAP=original` leaves `/sitemap.xml` to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_SITEMAP";

pub const PATH: &str = "/sitemap.xml";

/// `ApplicationHelper::SITE_URL`.
const SITE_URL: &str = "https://cvcrft.com";

/// What stands for `params[:locale].to_s` of a nested `locale`: not blank, not a locale.
const NESTED_LOCALE: &str = "[]";

/// `I18n.available_locales` (config/application.rb).
const LOCALES: [&str; 2] = ["ar", "en"];

pub struct Sitemap {
    body: Bytes,
    etag: HeaderValue,
    rails: Rails,
    door: Option<Arc<Door>>,
}

impl Sitemap {
    /// Builds the sitemap from config/seo_data.yml under the Rails root, with the CSP Rails builds
    /// from the environment. An `Err` keeps the unit off.
    pub fn load(root: &Path, rails: Rails) -> Result<Self, String> {
        let path = root.join("config/seo_data.yml");
        let yaml =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let docs =
            YamlLoader::load_from_str(&yaml).map_err(|e| format!("{}: {e}", path.display()))?;
        let doc = docs.first().ok_or("config/seo_data.yml is empty")?;
        let jobs = slugs(&doc["job_titles"], "job_titles")?;
        let cities = slugs(&doc["cities"], "cities")?;
        let body = render(&jobs, &cities);
        let digest = Sha256::digest(body.as_bytes());
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        let etag =
            HeaderValue::from_str(&format!("W/\"{}\"", &hex[..32])).map_err(|e| e.to_string())?;
        Ok(Self {
            body: Bytes::from(body),
            etag,
            rails,
            door: None,
        })
    }

    /// Answers what Rails would take when no Rails is behind the front door.
    pub fn with_door(mut self, door: Option<Arc<Door>>) -> Self {
        self.door = door;
        self
    }

    /// What Rails answers a GET or HEAD `answer` leaves to it, when there is no Rails.
    async fn lenient(&self, door: &Door, req: Request) -> Response {
        let mut lenient = match door.read(&req) {
            Entry::Answer(response) => return response,
            Entry::Visit(lenient) => lenient,
        };
        // `locale[]=en` or `locale[k]=v`: `params[:locale].to_s` is never a locale, but the
        // parameter is present (Rack refuses a mix of plain and nested `locale`: the 400 above).
        if lenient
            .query
            .iter()
            .any(|(key, _)| key.starts_with("locale["))
        {
            lenient.visit.take_param_locale(NESTED_LOCALE.to_string());
        }
        lenient.set_path_format("xml");
        if let Err(response) = door.current_user(&mut lenient).await {
            return response;
        }
        let mut visit = lenient.visit;
        if visit.session_empty() {
            visit.skip_session();
        }
        let (head, request_id, started) = (visit.head(), visit.request_id(), visit.started());
        visit
            .respond_xml(
                door.site(),
                String::from_utf8_lossy(&self.body).into_owned(),
            )
            .unwrap_or_else(|| door.server_error(head, request_id, started))
    }

    /// The answer a visitor gets today, or `None` when Rails should give it.
    pub fn answer(&self, req: &Request) -> Option<Response> {
        let started = Instant::now();
        let (method, headers) = (req.method(), req.headers());
        if !(method == Method::GET || method == Method::HEAD)
            || headers::has_body(headers)
            || headers::upgrades(headers)
            || !headers::browser_allowed(headers)
        {
            return None;
        }
        let cookie = locale_cookie(headers)?;
        let param = locale_param(req.uri().query())?;
        let request_id = headers::request_id(headers)?;
        let mut none_match = headers.get_all(header::IF_NONE_MATCH).iter();
        let fresh = match (none_match.next(), none_match.next()) {
            (Some(_), Some(_)) => return None,
            (Some(tag), None) => tag.as_bytes() == self.etag.as_bytes(),
            (None, _) => false,
        };

        let status = if fresh {
            StatusCode::NOT_MODIFIED
        } else {
            StatusCode::OK
        };
        let body = if fresh || method == Method::HEAD {
            Body::empty()
        } else {
            Body::from(self.body.clone())
        };
        let mut response = Response::new(body);
        *response.status_mut() = status;
        let out = response.headers_mut();
        out.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("max-age=0, private, must-revalidate"),
        );
        out.insert(header::ETAG, self.etag.clone());
        if !fresh {
            out.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/xml; charset=utf-8"),
            );
            let length = if method == Method::HEAD {
                0
            } else {
                self.body.len()
            };
            out.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
        }
        if let Some(cookie) =
            set_locale_cookie(cookie.as_deref(), param.as_deref(), SystemTime::now())
        {
            out.insert(header::SET_COOKIE, HeaderValue::from_str(&cookie).ok()?);
        }
        self.rails.controller_headers(status, out);
        out.insert("x-request-id", request_id);
        out.insert("x-runtime", headers::runtime(started));
        Some(response)
    }
}

pub async fn serve(
    sitemap: Arc<Sitemap>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    if let Some(response) = sitemap.answer(&req) {
        return response;
    }
    let read = req.method() == Method::GET || req.method() == Method::HEAD;
    match &sitemap.door {
        Some(door) if read => sitemap.lenient(door, req).await,
        // The route takes GET (and HEAD) only: with no Rails, the routing 404 for the others.
        _ if !read && super::not_found::no_original() => {
            super::not_found::serve(super::not_found::pages(), req).await
        }
        _ => original::fallback("sitemap", "declined", State(original), req).await,
    }
}

/// The `slug` of each entry of a list in config/seo_data.yml. Only slugs that YAML 1.1 (Psych)
/// and YAML 1.2 (this parser) both read as the same string are taken.
fn slugs(list: &Yaml, name: &str) -> Result<Vec<String>, String> {
    let entries = list
        .as_vec()
        .ok_or_else(|| format!("config/seo_data.yml: {name} is not a list"))?;
    entries
        .iter()
        .map(|entry| {
            let slug = entry["slug"]
                .as_str()
                .ok_or_else(|| format!("config/seo_data.yml: a {name} slug is not a string"))?;
            let plain = !slug.is_empty()
                && slug
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                && slug.bytes().any(|b| b.is_ascii_lowercase())
                && !matches!(
                    slug,
                    "y" | "n" | "yes" | "no" | "on" | "off" | "true" | "false" | "null"
                );
            if plain {
                Ok(slug.to_string())
            } else {
                Err(format!(
                    "config/seo_data.yml: {name} slug {slug:?} is not plain"
                ))
            }
        })
        .collect()
}

/// app/views/sitemaps/index.xml.erb over the controller's pages. Slugs are plain (see [`slugs`]),
/// so `<%= %>` escapes nothing.
fn render(jobs: &[String], cities: &[String]) -> String {
    let mut pages: Vec<(String, &str, &str)> = vec![
        ("/".into(), "weekly", "1.0"),
        ("/cv-templates".into(), "weekly", "0.9"),
        ("/jobs".into(), "weekly", "0.9"),
        ("/privacy".into(), "monthly", "0.3"),
        ("/terms".into(), "monthly", "0.3"),
    ];
    pages.extend(
        jobs.iter()
            .map(|job| (format!("/cv-templates/{job}"), "monthly", "0.8")),
    );
    pages.extend(
        cities
            .iter()
            .map(|city| (format!("/jobs/{city}"), "monthly", "0.8")),
    );
    for city in cities {
        pages.extend(
            jobs.iter()
                .map(|job| (format!("/cv-templates/{city}/{job}"), "monthly", "0.7")),
        );
    }
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\"\n        \
         xmlns:xhtml=\"http://www.w3.org/1999/xhtml\">\n",
    );
    for (path, changefreq, priority) in &pages {
        let ar = format!("{SITE_URL}{path}");
        let en = format!("{SITE_URL}{path}?locale=en");
        for loc in [&ar, &en] {
            xml.push_str(&format!(
                "  <url>\n    <loc>{loc}</loc>\n    <changefreq>{changefreq}</changefreq>\n    \
                 <priority>{priority}</priority>\n    \
                 <xhtml:link rel=\"alternate\" hreflang=\"ar\" href=\"{ar}\" />\n    \
                 <xhtml:link rel=\"alternate\" hreflang=\"en\" href=\"{en}\" />\n    \
                 <xhtml:link rel=\"alternate\" hreflang=\"x-default\" href=\"{ar}\" />\n  \
                 </url>\n"
            ));
        }
    }
    xml.push_str("</urlset>\n");
    xml
}

/// `cookies[:locale]`, when every cookie sent is one the sitemap's controller reads without
/// signing anyone in (`locale`, `analytics_consent`), each once, with a plain value. Rack splits
/// on `;` and spaces after it.
fn locale_cookie(headers: &HeaderMap) -> Option<Option<String>> {
    let mut lines = headers.get_all(header::COOKIE).iter();
    let line = match (lines.next(), lines.next()) {
        (None, _) => return Some(None),
        (Some(_), Some(_)) => return None,
        (Some(line), None) => line.to_str().ok()?,
    };
    let mut locale = None;
    let mut seen = Vec::new();
    for (i, part) in line.split(';').enumerate() {
        let part = if i == 0 {
            part
        } else {
            part.trim_start_matches(' ')
        };
        if part.is_empty() {
            continue;
        }
        let (name, value) = part.split_once('=')?;
        let plain = value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !matches!(name, "locale" | "analytics_consent") || !plain || seen.contains(&name) {
            return None;
        }
        seen.push(name);
        if name == "locale" {
            locale = Some(value.to_string());
        }
    }
    Some(locale)
}

/// `params[:locale]` from the query as ActionDispatch::QueryParser reads it (the last `locale`
/// wins; `locale` with no `=` is nil). `None` when this cannot be sure: a bracketed or empty key
/// (nested params), a bad `%`, text that is not UTF-8, a space, or a non-ASCII value.
fn locale_param(query: Option<&str>) -> Option<Option<String>> {
    let Some(query) = query else {
        return Some(None);
    };
    if query.contains([' ', ';']) {
        return None;
    }
    let mut locale = None;
    for part in query.split('&') {
        if part.is_empty() {
            continue;
        }
        let (key, value) = match part.split_once('=') {
            Some((key, value)) => (key, Some(value)),
            None => (part, None),
        };
        let key = String::from_utf8(headers::form_decode(key)?).ok()?;
        if key.is_empty() || key.contains(['[', ']']) {
            return None;
        }
        let value = match value {
            Some(value) => Some(String::from_utf8(headers::form_decode(value)?).ok()?),
            None => None,
        };
        if key == "locale" {
            if value.as_ref().is_some_and(|v| !v.is_ascii()) {
                return None;
            }
            locale = Some(value);
        }
    }
    Some(locale.flatten())
}

/// ApplicationController#switch_locale for a visitor who is not signed in: the `Set-Cookie`
/// Rails sends, if any. The locale is the parameter's if valid, else the cookie's if valid, else
/// `ar`; Rails saves it in the cookie when a `locale` parameter was given (not blank) and the
/// cookie differs.
fn set_locale_cookie(cookie: Option<&str>, param: Option<&str>, now: SystemTime) -> Option<String> {
    let valid = |locale: &str| LOCALES.contains(&locale);
    let locale = param
        .filter(|p| valid(p))
        .or(cookie.filter(|c| valid(c)))
        .unwrap_or("ar");
    let present = param.is_some_and(|p| !p.bytes().all(|b| b" \t\n\x0b\x0c\r".contains(&b)));
    if !present || cookie == Some(locale) {
        return None;
    }
    let expires = headers::http_date(headers::a_year_after(now));
    Some(format!(
        "locale={locale}; path=/; expires={expires}; httponly; samesite=lax; secure"
    ))
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;

    fn sitemap() -> Sitemap {
        let rails = Rails::with_env(|_| None).expect("headers");
        Sitemap::load(Path::new(original::ROOT), rails).expect("config/seo_data.yml")
    }

    fn request(method: Method, target: &str, headers: &[(&str, &str)]) -> Request {
        let mut builder = axum::http::Request::builder().method(method).uri(target);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder.body(Body::empty()).expect("a request")
    }

    #[test]
    fn renders_every_page_in_both_locales() {
        let xml = render(&["a-job".into()], &["city".into()]);
        assert!(xml.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\"\n        xmlns:xhtml=\"http://www.w3.org/1999/xhtml\">\n  <url>\n    <loc>https://cvcrft.com/</loc>\n"), "{xml}");
        assert!(xml.contains("  <url>\n    <loc>https://cvcrft.com/terms</loc>\n    <changefreq>monthly</changefreq>\n    <priority>0.3</priority>\n    <xhtml:link rel=\"alternate\" hreflang=\"ar\" href=\"https://cvcrft.com/terms\" />\n"));
        assert!(xml.contains("  <url>\n    <loc>https://cvcrft.com/terms?locale=en</loc>\n    <changefreq>monthly</changefreq>\n    <priority>0.3</priority>\n    <xhtml:link rel=\"alternate\" hreflang=\"ar\" href=\"https://cvcrft.com/terms\" />\n    <xhtml:link rel=\"alternate\" hreflang=\"en\" href=\"https://cvcrft.com/terms?locale=en\" />\n"));
        assert!(xml.contains("    <loc>https://cvcrft.com/cv-templates/city/a-job?locale=en</loc>\n    <changefreq>monthly</changefreq>\n    <priority>0.7</priority>\n    <xhtml:link rel=\"alternate\" hreflang=\"ar\" href=\"https://cvcrft.com/cv-templates/city/a-job\" />\n    <xhtml:link rel=\"alternate\" hreflang=\"en\" href=\"https://cvcrft.com/cv-templates/city/a-job?locale=en\" />\n    <xhtml:link rel=\"alternate\" hreflang=\"x-default\" href=\"https://cvcrft.com/cv-templates/city/a-job\" />\n  </url>\n</urlset>\n"));
        assert_eq!(xml.matches("<url>").count(), 2 * 8);
    }

    #[test]
    fn slugs_must_read_the_same_in_ruby() {
        let docs = YamlLoader::load_from_str("a:\n  - slug: ok-1\n  - slug: no\n").expect("yaml");
        assert!(slugs(&docs[0]["a"], "a").is_err());
        let docs = YamlLoader::load_from_str("a:\n  - slug: ok-1\n  - slug: 42\n").expect("yaml");
        assert!(slugs(&docs[0]["a"], "a").is_err());
        let docs = YamlLoader::load_from_str("a:\n  - slug: ok-1\n  - slug: b\n").expect("yaml");
        assert_eq!(
            slugs(&docs[0]["a"], "a"),
            Ok(vec!["ok-1".into(), "b".into()])
        );
    }

    #[test]
    fn answers_with_etag_and_304() {
        let sitemap = sitemap();
        let ok = sitemap
            .answer(&request(Method::GET, "/sitemap.xml", &[]))
            .expect("an answer");
        assert_eq!(ok.status(), StatusCode::OK);
        let h = ok.headers();
        assert_eq!(h["cache-control"], "max-age=0, private, must-revalidate");
        assert_eq!(h["content-type"], "application/xml; charset=utf-8");
        assert!(!h.contains_key("vary") && !h.contains_key("x-cache"));
        assert!(h.contains_key("content-security-policy"));
        assert!(!h.contains_key("set-cookie"));
        let etag = h["etag"].to_str().expect("text").to_string();
        assert!(etag.starts_with("W/\"") && etag.len() == 36, "{etag}");
        let not_modified = sitemap
            .answer(&request(
                Method::GET,
                "/sitemap.xml",
                &[("if-none-match", &etag)],
            ))
            .expect("an answer");
        assert_eq!(not_modified.status(), StatusCode::NOT_MODIFIED);
        let h = not_modified.headers();
        assert!(!h.contains_key("content-type") && !h.contains_key("content-security-policy"));
        assert_eq!(h["etag"], etag.as_str());
        let other = sitemap
            .answer(&request(
                Method::GET,
                "/sitemap.xml",
                &[("if-none-match", "W/\"0\"")],
            ))
            .expect("an answer");
        assert_eq!(other.status(), StatusCode::OK);
        let head = sitemap
            .answer(&request(Method::HEAD, "/sitemap.xml", &[]))
            .expect("an answer");
        assert_eq!(head.headers()["content-length"], "0");
        let range = sitemap
            .answer(&request(
                Method::GET,
                "/sitemap.xml",
                &[("range", "bytes=0-1")],
            ))
            .expect("an answer");
        assert_eq!(range.status(), StatusCode::OK, "Rails ignores Range here");
    }

    #[test]
    fn leaves_what_it_cannot_match_to_rails() {
        let sitemap = sitemap();
        let rails = |method: Method, target: &str, headers: &[(&str, &str)]| {
            sitemap.answer(&request(method, target, headers)).is_none()
        };
        assert!(rails(Method::POST, "/sitemap.xml", &[]));
        assert!(rails(
            Method::GET,
            "/sitemap.xml",
            &[("content-length", "3")]
        ));
        assert!(rails(
            Method::GET,
            "/sitemap.xml",
            &[("cookie", "_cvcraft_session=x")]
        ));
        assert!(rails(
            Method::GET,
            "/sitemap.xml",
            &[("cookie", "locale=en; remember_user_token=x")]
        ));
        assert!(rails(Method::GET, "/sitemap.xml?locale=%zz", &[]));
        assert!(rails(Method::GET, "/sitemap.xml?locale[]=en", &[]));
        assert!(rails(
            Method::GET,
            "/sitemap.xml",
            &[("x-request-id", "!!")]
        ));
        assert!(!rails(
            Method::GET,
            "/sitemap.xml",
            &[("accept-encoding", "gzip")]
        ));
        assert!(!rails(
            Method::GET,
            "/sitemap.xml?utm_source=x&locale=en",
            &[]
        ));
        assert!(!rails(
            Method::GET,
            "/sitemap.xml",
            &[("cookie", "locale=en; analytics_consent=granted")]
        ));
    }

    #[test]
    fn allow_browser_decides_as_rails_does() {
        let allowed = |agent: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(
                header::USER_AGENT,
                HeaderValue::from_str(agent).expect("a header"),
            );
            headers::browser_allowed(&headers)
        };
        assert!(headers::browser_allowed(&HeaderMap::new()));
        assert!(allowed(""));
        assert!(allowed(
            "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)"
        ));
        assert!(allowed(
            "Mozilla/5.0 (compatible; bingbot/2.0; +http://www.bing.com/bingbot.htm)"
        ));
        assert!(allowed("curl/8.5.0"));
        assert!(allowed(
            "Mozilla/5.0 AppleWebKit/537.36 Chrome/80.0 Safari/537.36 facebookexternalhit/1.1"
        ));
        let chrome = "Mozilla/5.0 (Windows NT 10.0) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
        assert!(allowed(chrome));
        assert!(!allowed(
            "Mozilla/5.0 (Windows NT 10.0) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/110.0.0.0 Safari/537.36"
        ));
        assert!(!allowed(
            "Mozilla/5.0 (Windows NT 10.0; rv:120.0) Gecko/20100101 Firefox/120.0"
        ));
        assert!(!allowed("Opera/9.80"));
        assert!(!allowed("Mozilla/4.0 (compatible; MSIE 6.0)"));
        assert!(!allowed("IE/11"));
        let mut two = HeaderMap::new();
        two.append(header::USER_AGENT, HeaderValue::from_static(chrome));
        two.append(header::USER_AGENT, HeaderValue::from_static("curl/8.5.0"));
        assert!(
            !headers::browser_allowed(&two),
            "Puma joins them: left to Rails"
        );
    }

    #[test]
    fn reads_cookies_as_rack_does() {
        let cookie = |line: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(
                header::COOKIE,
                HeaderValue::from_str(line).expect("a header"),
            );
            locale_cookie(&headers)
        };
        assert_eq!(locale_cookie(&HeaderMap::new()), Some(None));
        assert_eq!(cookie("locale=en"), Some(Some("en".into())));
        assert_eq!(
            cookie("analytics_consent=granted;  locale=ar;"),
            Some(Some("ar".into()))
        );
        assert_eq!(
            cookie(" locale=en"),
            None,
            "Rack keeps the leading space in the name"
        );
        assert_eq!(cookie("locale=en; locale=ar"), None);
        assert_eq!(cookie("locale=e%6E"), None);
        assert_eq!(cookie("locale"), None);
        assert_eq!(cookie("_ga=1"), None);
    }

    #[test]
    fn reads_the_locale_parameter_as_rails_does() {
        assert_eq!(locale_param(None), Some(None));
        assert_eq!(locale_param(Some("")), Some(None));
        assert_eq!(locale_param(Some("locale=en")), Some(Some("en".into())));
        assert_eq!(
            locale_param(Some("locale=en&locale=ar")),
            Some(Some("ar".into()))
        );
        assert_eq!(locale_param(Some("locale=en&locale")), Some(None));
        assert_eq!(locale_param(Some("locale=+")), Some(Some(" ".into())));
        assert_eq!(locale_param(Some("lo%63ale=en")), Some(Some("en".into())));
        assert_eq!(
            locale_param(Some("x=1&&locale=en")),
            Some(Some("en".into()))
        );
        assert_eq!(locale_param(Some("locale=%zz")), None);
        assert_eq!(locale_param(Some("locale%5B%5D=en")), None);
        assert_eq!(locale_param(Some("=en")), None);
        assert_eq!(locale_param(Some("locale=%D8%B9")), None);
        assert_eq!(locale_param(Some("locale=en;x=1")), None);
    }

    #[test]
    fn sets_the_locale_cookie_as_switch_locale_does() {
        let now = UNIX_EPOCH + Duration::from_secs(1_797_093_531);
        let set = |cookie, param| set_locale_cookie(cookie, param, now);
        let en = "locale=en; path=/; expires=Sun, 12 Dec 2027 16:38:51 GMT; httponly; samesite=lax; secure";
        let ar = "locale=ar; path=/; expires=Sun, 12 Dec 2027 16:38:51 GMT; httponly; samesite=lax; secure";
        assert_eq!(set(None, None), None);
        assert_eq!(set(Some("en"), None), None);
        assert_eq!(set(None, Some("en")).as_deref(), Some(en));
        assert_eq!(set(Some("en"), Some("en")), None);
        assert_eq!(set(Some("en"), Some("ar")).as_deref(), Some(ar));
        assert_eq!(set(None, Some("fr")).as_deref(), Some(ar));
        assert_eq!(
            set(Some("en"), Some("fr")),
            None,
            "the cookie's locale, already saved"
        );
        assert_eq!(set(Some("fr"), Some("fr")).as_deref(), Some(ar));
        assert_eq!(set(None, Some(" ")), None, "a blank parameter");
        assert_eq!(set(None, Some("")), None);
    }

    #[tokio::test]
    async fn without_rails_reads_what_it_declines() {
        let site = Arc::new(super::super::html::Site::for_tests(
            "sitemap-test-not-a-secret",
        ));
        let door = Arc::new(Door::for_tests(site));
        let sitemap = Arc::new(sitemap().with_door(Some(door)));
        let answer = |target: &str, headers: &[(&str, &str)]| {
            serve(
                sitemap.clone(),
                State(Original::none()),
                request(Method::GET, target, headers),
            )
        };
        let cookies = |response: &Response| -> Vec<String> {
            response
                .headers()
                .get_all(header::SET_COOKIE)
                .iter()
                .filter_map(|c| c.to_str().ok().map(str::to_string))
                .collect()
        };
        // `params[:locale]` is `["en"]`: present but no locale, so the default's cookie.
        let nested = answer("/sitemap.xml?locale[]=en", &[]).await;
        assert_eq!(nested.status(), StatusCode::OK);
        assert_eq!(
            nested.headers()["content-type"],
            "application/xml; charset=utf-8"
        );
        assert!(!nested.headers().contains_key("vary"));
        let set = cookies(&nested);
        assert_eq!(set.len(), 1, "{set:?}");
        assert!(set[0].starts_with("locale=ar; path=/; expires="), "{set:?}");
        // A session that does not decrypt is empty, and the cookie store writes none.
        let unreadable = answer(
            "/sitemap.xml",
            &[("cookie", "_cvcraft_session=not-a-session")],
        )
        .await;
        assert_eq!(unreadable.status(), StatusCode::OK);
        assert!(cookies(&unreadable).is_empty());
        let etag = unreadable.headers()["etag"].clone();
        assert_eq!(etag, sitemap.etag);
        let fresh = answer(
            "/sitemap.xml",
            &[
                ("cookie", "_cvcraft_session=x"),
                ("if-none-match", etag.to_str().expect("text")),
            ],
        )
        .await;
        assert_eq!(fresh.status(), StatusCode::NOT_MODIFIED);
        // Rack refuses a bad `%`: public/400.html.
        let bad = answer("/sitemap.xml?locale=%zz&x[]=1", &[]).await;
        assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    }
}
