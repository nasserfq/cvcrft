//! `GET /`: HomeController#index (app/views/home/index.html.erb, `layout false`) for a visitor who
//! is not signed in, with the session cookie, CSRF tokens, locale cookie and headers
//! ApplicationController and production add (`units::html`).
//!
//! A first visit (`edge_cacheable?`: no query, no `_cvcraft_session` cookie, no locale cookie) gets
//! what Rails gives it for Cloudflare's edge cache (PR #103): `Cache-Control: max-age=0, public,
//! s-maxage=60`, no `Set-Cookie` (the session is skipped), no `csrf_meta_tags`, and a plain link
//! for the language switch. Thruster, in front, may keep it too, as it does Rails'. Every other
//! visit gets the private page with the session and tokens, as `/privacy` does.
//!
//! What Rails reads besides the request, read the same way:
//! - `users_count`: `User.count` through `PgUsers` (read-only), kept 10 minutes as Rails keeps it
//!   in `Rails.cache`. Rails' copy and this one may be up to 10 minutes apart (the fragment cache
//!   adds 10 more on Rails' side); a failed query leaves the page to Rails.
//! - the ATS template previews: `cv_generation.ats` keys in config/locales/en.yml order with a
//!   `public/ats_previews/<key>-thumb.webp`, the SHA-256 versions of those files and
//!   `ATS_PREVIEW_CDN_HOST` (`CvGenerationHelper`), read at start.
//! - `Billing.enabled_for?(nil)` is false: the pricing table never shows to this visitor.
//!
//! The fragment caches (`landing_cached?`) leave the page as it renders. The view sets
//! `preload_links_header: false` on its stylesheet, so neither side sends its preload `Link`;
//! layouts/_sentry renders outside the caches, so with `SENTRY_DSN` every answer (the edge's
//! included) carries the monitoring entry and its `Link`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Request, State};
use axum::response::Response;
use minijinja::Value;
use sha2::{Digest, Sha256};
use yaml_rust2::{Yaml, YamlLoader};

use super::html::assets::Sentry;
use super::html::{Site, Visit};
use crate::original::{self, Original};
use crate::rails_session::PgUsers;

/// Kill switch: `RUST_ANYTHING_UNIT_HOME=original` leaves `/` to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_HOME";

pub const PATH: &str = "/";

/// Rails' default `Cache-Control` for a page that sets none.
const PRIVATE: &str = "max-age=0, private, must-revalidate";

/// `expires_in 0, public: true, "s-maxage": 60`.
const EDGE: &str = "max-age=0, public, s-maxage=60";

/// `Rails.cache.fetch("home/users_count", expires_in: 10.minutes)`.
const USERS_COUNT_FOR: Duration = Duration::from_secs(600);

/// After a failed count, Rails answers `/` this long before Rust asks the database again, so an
/// outage costs one wait, not one per visit.
const USERS_COUNT_RETRY: Duration = Duration::from_secs(60);

/// The lambda `icons` of the view, for its `svg` macro.
const ICONS: [(&str, &str); 12] = [
    (
        "spark",
        r#"<path d="M12 3l1.9 5.1L19 10l-5.1 1.9L12 17l-1.9-5.1L5 10l5.1-1.9z"/><path d="M19 15l.8 2.2L22 18l-2.2.8L19 21l-.8-2.2L16 18l2.2-.8z"/>"#,
    ),
    (
        "brief",
        r#"<rect x="3" y="7" width="18" height="13" rx="2"/><path d="M8 7V5a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2"/>"#,
    ),
    (
        "globe",
        r#"<circle cx="12" cy="12" r="9"/><path d="M3 12h18M12 3a14 14 0 0 1 0 18M12 3a14 14 0 0 0 0 18"/>"#,
    ),
    (
        "import",
        r#"<path d="M12 3v12M7 10l5 5 5-5"/><path d="M5 21h14"/>"#,
    ),
    ("chart", r#"<path d="M4 19V9M10 19V5M16 19v-7M22 19H2"/>"#),
    (
        "doc",
        r#"<path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z"/><path d="M14 3v5h5M9 13h6M9 17h4"/>"#,
    ),
    (
        "pen",
        r#"<path d="M4 20h4L19 9l-4-4L4 16z"/><path d="M13.5 6.5l4 4"/>"#,
    ),
    ("download", r#"<path d="M12 3v12M7 10l5 5 5-5M4 21h16"/>"#),
    ("check", r#"<path d="M5 12.5l4.5 4.5L19 7.5"/>"#),
    ("down", r#"<path d="M12 5v14M6 13l6 6 6-6"/>"#),
    ("fwd", r#"<path d="M5 12h14M13 6l6 6-6 6"/>"#),
    ("x", r#"<path d="M6 6l12 12M18 6L6 18"/>"#),
];

/// One ATS layout shown in the templates strip.
struct Preview {
    key: String,
    thumb: String,
    thumb2x: String,
    full: String,
}

pub struct Home {
    site: Arc<Site>,
    previews: Vec<Preview>,
    users: Option<PgUsers>,
    /// `number_with_delimiter(User.count)` (`None` after a failed count) and when it expires.
    users_count: Mutex<Option<(Instant, Option<String>)>>,
    /// layouts/_sentry, printed at the end of the head.
    sentry: Option<Sentry>,
}

impl Home {
    /// Reads the previews under the Rails root and `ATS_PREVIEW_CDN_HOST`; counts users through
    /// `users` when asked.
    pub fn load(
        root: &Path,
        site: Arc<Site>,
        users: PgUsers,
        env_var: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, String> {
        Ok(Self {
            sentry: site.sentry()?,
            site,
            previews: previews(root, env_var("ATS_PREVIEW_CDN_HOST").as_deref())?,
            users: Some(users),
            users_count: Mutex::new(None),
        })
    }

    /// The page for a visit `Visit::read` let through, or `None` when Rails should answer.
    pub async fn answer(&self, mut visit: Visit) -> Option<Response> {
        let edge = visit.first_visit?;
        let users_count = self.users_count().await?;
        let views = &self.site.views;
        let templates: Vec<Value> = self
            .previews
            .iter()
            .map(|preview| {
                let name = views.text(
                    visit.locale,
                    &format!("cv_generation.ats.{}.name", preview.key),
                )?;
                Ok(minijinja::context! {
                    name => name,
                    thumb => &preview.thumb,
                    thumb2x => &preview.thumb2x,
                    full => &preview.full,
                })
            })
            .collect::<Result<_, String>>()
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .ok()?;
        let icons: HashMap<&str, Value> = ICONS
            .iter()
            .map(|(name, path)| (*name, Value::from_safe_string((*path).to_string())))
            .collect();
        let context = visit.context(minijinja::context! {
            edge => edge,
            users_count => users_count,
            templates => templates,
            icons => icons,
            sentry => self.sentry.as_ref().map(|sentry| sentry.context("HomeController#index")),
        });
        let body = views
            .render("home/index.html", context)
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .ok()?;
        if edge {
            visit.skip_session();
        }
        let link = self.site.page_link(false, self.sentry.as_ref());
        visit.respond(&self.site, body, if edge { EDGE } else { PRIVATE }, link)
    }

    /// `number_with_delimiter(users_count)`, counted again every 10 minutes. `None` when the
    /// database did not answer (asked again a minute later).
    async fn users_count(&self) -> Option<String> {
        let cached = self.users_count.lock().ok()?.clone();
        if let Some((until, count)) = cached
            && Instant::now() < until
        {
            return count;
        }
        let count = match self.users.as_ref()?.count().await {
            Ok(count) => Some(with_delimiter(count)),
            Err(why) => {
                eprintln!("front door: {SWITCH}: counting users: {why}");
                None
            }
        };
        let keep = if count.is_some() {
            USERS_COUNT_FOR
        } else {
            USERS_COUNT_RETRY
        };
        *self.users_count.lock().ok()? = Some((Instant::now() + keep, count.clone()));
        count
    }
}

pub async fn serve(home: Arc<Home>, State(original): State<Original>, req: Request) -> Response {
    // The request (its body is not `Sync`) is not borrowed across the count's `await`.
    let visit = Visit::read(&req, home.site.keys());
    if let Some(visit) = visit
        && let Some(response) = home.answer(visit).await
    {
        return response;
    }
    original::fallback("home", "declined", State(original), req).await
}

/// `number_with_delimiter`: groups of three digits joined with `,` (`number.format.delimiter`,
/// which no app locale changes).
fn with_delimiter(count: i64) -> String {
    let digits = count.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    if count < 0 {
        out.push('-');
    }
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// The view's `templates`: `I18n.t('cv_generation.ats', locale: :en).keys` that have a
/// `<key>-thumb.webp` in public/ats_previews, `original_classic` last, with
/// `CvGenerationHelper.ats_preview_url` for each file.
fn previews(root: &Path, cdn_host: Option<&str>) -> Result<Vec<Preview>, String> {
    let dir = root.join("public/ats_previews");
    let mut versions = HashMap::new();
    for entry in std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let path = entry.map_err(|e| e.to_string())?.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.ends_with(".webp") || name.starts_with('.') {
            continue;
        }
        let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let hex: String = Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        versions.insert(name.to_string(), hex[..8].to_string());
    }
    let host = cdn_host.map_or("", |host| {
        let host = host.trim_matches(|c: char| c.is_ascii_whitespace() || c == '\0');
        host.strip_suffix('/').unwrap_or(host)
    });
    let url = |file: String| match versions.get(&file) {
        Some(version) => format!("{host}/ats_previews/{file}?v={version}"),
        None => format!("{host}/ats_previews/{file}"),
    };
    let keys = ats_keys(root)?;
    let (legacy, mut keys): (Vec<String>, Vec<String>) = keys
        .into_iter()
        .filter(|key| versions.contains_key(&format!("{key}-thumb.webp")))
        .partition(|key| key == "original_classic");
    keys.extend(legacy);
    Ok(keys
        .into_iter()
        .map(|key| Preview {
            thumb: url(format!("{key}-thumb.webp")),
            thumb2x: url(format!("{key}-thumb@2x.webp")),
            full: url(format!("{key}.webp")),
            key,
        })
        .collect())
}

/// The keys of `en.cv_generation.ats`, in file order. Only one locale file may define it (the
/// i18n gem's merge of several would decide the order).
fn ats_keys(root: &Path) -> Result<Vec<String>, String> {
    let dir = root.join("config/locales");
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "yml"))
        .collect();
    files.sort();
    let mut found = Vec::new();
    for path in files {
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let docs =
            YamlLoader::load_from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        for doc in docs {
            let ats = &doc["en"]["cv_generation"]["ats"];
            if let Yaml::Hash(entries) = ats {
                let keys = entries
                    .keys()
                    .map(|key| match key {
                        Yaml::String(key)
                            if super::html::i18n::yaml11_differs(key) || key == "<<" =>
                        {
                            Err(format!("{}: ats key {key:?}", path.display()))
                        }
                        Yaml::String(key) => Ok(key.clone()),
                        other => Err(format!("{}: ats key {other:?}", path.display())),
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                found.push(keys);
            } else if !ats.is_badvalue() {
                return Err(format!(
                    "{}: en.cv_generation.ats is not a map",
                    path.display()
                ));
            }
        }
    }
    match found.len() {
        1 => Ok(found.remove(0)),
        n => Err(format!(
            "config/locales: {n} files define en.cv_generation.ats"
        )),
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Method, StatusCode};

    use super::*;

    const SECRET: &str = "home-test-not-a-secret";

    fn home() -> Home {
        home_with(None)
    }

    fn home_with(sentry: Option<Sentry>) -> Home {
        let root = Path::new(original::ROOT);
        Home {
            sentry,
            site: Arc::new(Site::for_tests(SECRET)),
            previews: previews(root, None).expect("previews"),
            users: None,
            users_count: Mutex::new(Some((
                Instant::now() + Duration::from_secs(3600),
                Some("1,234".into()),
            ))),
        }
    }

    async fn answer(home: &Home, req: Request) -> Option<Response> {
        let visit = Visit::read(&req, home.site.keys())?;
        home.answer(visit).await
    }

    fn request(target: &str, headers: &[(&str, &str)]) -> Request {
        let mut builder = axum::http::Request::builder()
            .method(Method::GET)
            .uri(target);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder.body(Body::empty()).expect("a request")
    }

    async fn page(response: Response) -> String {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("the body");
        String::from_utf8(bytes.to_vec()).expect("UTF-8")
    }

    #[test]
    fn delimits_as_rails_does() {
        assert_eq!(with_delimiter(0), "0");
        assert_eq!(with_delimiter(999), "999");
        assert_eq!(with_delimiter(1234), "1,234");
        assert_eq!(with_delimiter(1_234_567), "1,234,567");
    }

    #[test]
    fn previews_in_locale_order_with_the_legacy_one_last() {
        let previews =
            previews(Path::new(original::ROOT), Some(" https://cdn.example/ ")).expect("previews");
        assert!(!previews.is_empty());
        let first = &previews[0];
        assert!(first.thumb.starts_with("https://cdn.example/ats_previews/"));
        assert!(first.thumb.contains("-thumb.webp?v="), "{}", first.thumb);
        if let Some(at) = previews.iter().position(|p| p.key == "original_classic") {
            assert_eq!(at, previews.len() - 1);
        }
    }

    #[tokio::test]
    async fn a_first_visit_is_the_edge_cached_page() {
        let response = answer(&home(), request("/", &[])).await.expect("an answer");
        assert_eq!(response.status(), StatusCode::OK);
        let h = response.headers();
        assert_eq!(h["cache-control"], EDGE);
        assert!(!h.contains_key("set-cookie") && !h.contains_key("link"));
        let body = page(response).await;
        assert!(body.starts_with("<!DOCTYPE html>\n<html lang=\"ar\" dir=\"rtl\""));
        assert!(!body.contains("csrf-token"));
        assert!(body.contains("href=\"/?locale=en\""));
        assert!(body.contains("1,234+"));
    }

    #[tokio::test]
    async fn sentry_on_every_answer_the_edge_cached_one_too() {
        for (target, cache_control) in [("/", EDGE), ("/?locale=en", PRIVATE)] {
            let response = answer(&home_with(Some(Sentry::for_tests())), request(target, &[]))
                .await
                .expect("an answer");
            let h = response.headers();
            assert_eq!(h["cache-control"], cache_control);
            assert_eq!(h["link"], Sentry::for_tests().monitoring.link.as_str());
            let body = page(response).await;
            let block = Sentry::block_for_tests("HomeController#index");
            assert!(
                body.contains(&format!("</noscript>\n{block}  </head>\n")),
                "{body}"
            );
        }
    }

    #[tokio::test]
    async fn other_visits_get_the_private_page() {
        for (target, cookie) in [
            ("/?locale=en", ""),
            ("/", "locale=en"),
            ("/?utm_source=x", ""),
        ] {
            let response = answer(&home(), request(target, &[("cookie", cookie)]))
                .await
                .expect("an answer");
            let h = response.headers();
            assert_eq!(h["cache-control"], PRIVATE, "{target} {cookie}");
            assert!(
                h.get_all("set-cookie")
                    .iter()
                    .any(|c| c.to_str().is_ok_and(|c| c.starts_with("_cvcraft_session=")))
            );
            let body = page(response).await;
            assert!(body.contains("name=\"csrf-token\""));
            assert!(body.contains("name=\"authenticity_token\""));
        }
    }

    #[tokio::test]
    async fn leaves_the_rest_to_rails() {
        let home = home();
        for (target, name, value) in [
            ("/?signed_out=true", "x-test", "1"),
            ("/", "cookie", "remember_user_token=x"),
            ("/", "cookie", "locale=\u{a0}"),
            (
                "/",
                "user-agent",
                "Mozilla/5.0 (Windows NT 10.0) Chrome/110.0.0.0 Safari/537.36",
            ),
            ("/", "accept", "application/json"),
        ] {
            let req = axum::http::Request::builder()
                .uri(target)
                .header(
                    name,
                    axum::http::HeaderValue::from_bytes(value.as_bytes()).expect("a value"),
                )
                .body(Body::empty())
                .expect("a request");
            assert!(
                answer(&home, req).await.is_none(),
                "{target} {name}: {value}"
            );
        }
    }
}
