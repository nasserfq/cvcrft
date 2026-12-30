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
//! `preload_links_header: false` on its stylesheet, so neither side sends a preload `Link`.
//!
//! With no Rails behind the front door the visits Rails would take go to
//! `html::public::Door`: a signed-in visitor gets the signed-in links and header (and the pricing
//! table when `Billing.enabled_for?` them), `?signed_out=true` the same page (its `flash.now`
//! shows nowhere), and a flash left in the session is dropped once `landing_cached?` reads it.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Request, State};
use axum::response::Response;
use minijinja::Value;
use sha2::{Digest, Sha256};
use yaml_rust2::{Yaml, YamlLoader};

use super::ai_writes::Usage;
use super::billing;
use super::html::public::{Door, Entry, Viewer};
use super::html::{Site, Visit, Why};
use crate::original::{self, Original};
use crate::rails_session::PgUsers;

/// The unit's name in the front door's log (`<name> off: <why>` when it cannot load).
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_HOME";

pub const PATH: &str = "/";

/// Rails' default `Cache-Control` for a page that sets none.
const PRIVATE: &str = "max-age=0, private, must-revalidate";

/// `expires_in 0, public: true, "s-maxage": 60`.
const EDGE: &str = "max-age=0, public, s-maxage=60";

/// `Rails.cache.fetch("home/users_count", expires_in: 10.minutes)`.
const USERS_COUNT_FOR: Duration = Duration::from_secs(600);

/// `Billing::UsageGate::COSTS` for the kinds the pricing table lists.
const COST_SUMMARY_TRANSLATION: i64 = 1;
const COST_JOB_BASED_GENERATION: i64 = 3;
const COST_DOCUMENT_AI: i64 = 2;
const COST_COACH_MESSAGE: i64 = 1;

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
    /// What answers the visits Rails would take, when there is no Rails.
    door: Option<Arc<Door>>,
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
            site,
            previews: previews(root, env_var("ATS_PREVIEW_CDN_HOST").as_deref())?,
            users: Some(users),
            users_count: Mutex::new(None),
            door: None,
        })
    }

    /// Answers what Rails would take when no Rails is behind the front door.
    pub fn with_door(mut self, door: Option<Arc<Door>>) -> Self {
        self.door = door;
        self
    }

    /// The page for a visit `Visit::read` let through, or why Rails should answer.
    pub async fn answer(&self, mut visit: Visit) -> Result<Response, Why> {
        let edge = visit.first_visit.ok_or("locale-cookie")?;
        let users_count = self.users_count().await.ok_or("users-count")?;
        let body = self
            .render(&visit, edge, users_count, minijinja::context! {})
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .map_err(|()| "render")?;
        if edge {
            visit.skip_session();
        }
        visit
            .respond(&self.site, body, if edge { EDGE } else { PRIVATE }, false)
            .ok_or("render")
    }

    /// index.html.erb for `visit`, with `extra` (the signed-in header and pricing) on top.
    fn render(
        &self,
        visit: &Visit,
        edge: bool,
        users_count: String,
        extra: Value,
    ) -> Result<String, String> {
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
            .collect::<Result<_, String>>()?;
        let icons: HashMap<&str, Value> = ICONS
            .iter()
            .map(|(name, path)| (*name, Value::from_safe_string((*path).to_string())))
            .collect();
        let context = visit.context(minijinja::value::merge_maps([
            extra,
            minijinja::context! {
                edge => edge,
                users_count => users_count,
                templates => templates,
                icons => icons,
                free => minijinja::context! {
                    job => Usage::JobBasedGeneration.base(),
                    translations => translations(),
                    document => Usage::DocumentAi.base(),
                },
            },
        ]));
        views.render("home/index.html", context)
    }

    /// The landing page as Rails renders it whatever the request (`html::public`), with no Rails
    /// behind the front door.
    async fn lenient(&self, door: &Door, req: Request) -> Response {
        let get =
            req.method() == axum::http::Method::GET || req.method() == axum::http::Method::HEAD;
        if !get {
            return door.no_route(req).await;
        }
        let mut lenient = match door.read(&req) {
            Entry::Answer(response) => return response,
            Entry::Visit(lenient) => *lenient,
        };
        drop(req);
        let viewer = match door.sign_in(&mut lenient).await {
            Ok(viewer) => viewer,
            Err(response) => return response,
        };
        // `landing_cached?` (`!user_signed_in? && flash.empty?`) or `flash.now` reads the flash,
        // which is then swept from the session; a signed-in visitor's stays for the next page.
        if viewer.is_none() || lenient.param("signed_out") == Some("true") {
            lenient.visit.take("flash");
        }
        let Some(users_count) = self.users_count().await else {
            return door.fail(&lenient.visit, "counting users");
        };
        if let Some(response) = door.not_acceptable(&lenient) {
            return response;
        }
        let mut visit = lenient.visit;
        let edge = visit.first_visit.unwrap_or(false);
        if let Err(response) = door.print_tokens(&mut visit) {
            return response;
        }
        let pricing = match &viewer {
            Some(viewer) if viewer.billing => match door.signup_bonus() {
                Some(bonus) => Some(self.pricing(visit.locale, door, bonus)),
                None => return door.fail(&visit, "billing is on but the ledger did not load"),
            },
            _ => None,
        };
        let pricing = match pricing.transpose() {
            Ok(pricing) => pricing,
            Err(why) => return door.fail(&visit, &why),
        };
        let extra = minijinja::value::merge_maps([
            Viewer::context(viewer.as_ref(), &visit),
            minijinja::context! { pricing => pricing },
        ]);
        let body = match self.render(&visit, edge, users_count, extra) {
            Ok(body) => body,
            Err(why) => return door.fail(&visit, &why),
        };
        if edge {
            visit.skip_session();
        }
        door.respond(visit, body, if edge { EDGE } else { PRIVATE }, false)
    }

    /// The pricing table `Billing.enabled_for?(current_user)` shows: `Billing::PACKS`, what each
    /// buys of every feature (`credits / Billing::UsageGate.cost(kind)`), the free allowances
    /// (`ai_writes::Usage::base`, `Coach::FREE_MESSAGES`) and `Billing::SIGNUP_BONUS`.
    fn pricing(&self, locale: &str, door: &Door, bonus: i32) -> Result<Value, String> {
        let unlimited = self
            .site
            .views
            .text(locale, "home_landing.pricing.unlimited")?;
        let features: [(&str, String, Option<i64>); 5] = [
            ("builder", unlimited, None),
            (
                "translations",
                translations().to_string(),
                Some(COST_SUMMARY_TRANSLATION),
            ),
            (
                "job",
                Usage::JobBasedGeneration.base().to_string(),
                Some(COST_JOB_BASED_GENERATION),
            ),
            (
                "import",
                Usage::DocumentAi.base().to_string(),
                Some(COST_DOCUMENT_AI),
            ),
            (
                "coach",
                door.coach_free_messages.to_string(),
                Some(COST_COACH_MESSAGE),
            ),
        ];
        let rows: Vec<Value> = features
            .into_iter()
            .map(|(key, free, cost)| {
                let cells: Vec<String> = billing::PACKS
                    .iter()
                    .map(|(_, credits, _)| match cost {
                        Some(cost) => (i64::from(*credits) / cost).to_string(),
                        None => free.clone(),
                    })
                    .collect();
                minijinja::context! { key => key, free => free, cells => cells }
            })
            .collect();
        let packs: Vec<Value> = billing::PACKS
            .iter()
            .map(|(_, credits, halalas)| {
                minijinja::context! {
                    // `number_with_precision(halalas / 100.0, precision: 0)`
                    price => format!("{:.0}", f64::from(*halalas) / 100.0),
                    credits => billing::delimit(i64::from(*credits)),
                }
            })
            .collect();
        Ok(minijinja::context! { rows => rows, packs => packs, bonus => bonus })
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
    let visit = Visit::read_page(&req, home.site.keys());
    let why = match visit {
        Ok(visit) => match home.answer(visit).await {
            Ok(response) => return response,
            Err(why) => why,
        },
        Err(why) => why,
    };
    match &home.door {
        Some(door) => home.lenient(door, req).await,
        None => original::declined("home", why, State(original), req).await,
    }
}

/// The free translations: the summary's and the job duties' allowances together.
const fn translations() -> i64 {
    Usage::SummaryTranslation.base() + Usage::JobsTranslation.base()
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
        let root = Path::new(original::ROOT);
        Home {
            site: Arc::new(Site::for_tests(SECRET)),
            previews: previews(root, None).expect("previews"),
            users: None,
            users_count: Mutex::new(Some((
                Instant::now() + Duration::from_secs(3600),
                Some("1,234".into()),
            ))),
            door: None,
        }
    }

    async fn answer(home: &Home, req: Request) -> Option<Response> {
        let visit = Visit::read(&req, home.site.keys())?;
        home.answer(visit).await.ok()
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
        assert!(body.contains("seera-pending-jd"));
        assert!(body.contains("<textarea name=\"job_title\""));
        assert!(!body.contains("maxlength=\"120\""));
    }

    /// The page outside `<script>` and `<style>`, lowercased: what a visitor reads.
    fn visible(body: &str) -> String {
        let mut out = String::new();
        let mut rest = body;
        while let Some(at) = rest.find('<') {
            out.push_str(&rest[..at]);
            rest = &rest[at..];
            let close = ["script", "style"].into_iter().find_map(|tag| {
                rest.starts_with(&format!("<{tag}"))
                    .then(|| format!("</{tag}>"))
            });
            match close.and_then(|close| rest.find(&close).map(|end| end + close.len())) {
                Some(end) => rest = &rest[end..],
                None => {
                    out.push('<');
                    rest = &rest[1..];
                }
            }
        }
        out.push_str(rest);
        out.to_lowercase()
    }

    fn anonymous(home: &Home, target: &str) -> String {
        let req = request(target, &[]);
        let mut visit = Visit::read(&req, home.site.keys()).expect("a visit");
        visit.print_tokens().expect("tokens");
        home.render(&visit, false, "1,234".into(), minijinja::context! {})
            .expect("the page")
    }

    #[test]
    fn the_arabic_landing_says_the_same() {
        let body = anonymous(&home(), "/?locale=ar");
        assert!(body.starts_with("<!DOCTYPE html>\n<html lang=\"ar\""));
        assert!(body.contains("مجاني وبلا حدود"));
        assert!(body.contains("20 سيرة حسب الوظيفة"));
        assert!(body.contains("يعيد كتابة ملخصك المهني فقط"));
        assert!(!body.contains("التجربة") && !body.contains("بطاقة"));
    }

    /// With `HOME_RENDER_DIR` set, writes the landing as each kind of visitor gets it (`ar-edge`,
    /// `ar`, `en`, `ar-signed-in`, `en-signed-in`) there, to bring the replay bodies up to date.
    #[tokio::test]
    async fn renders_the_landing_to_disk() {
        let Ok(dir) = std::env::var("HOME_RENDER_DIR") else {
            return;
        };
        let dir = Path::new(&dir);
        std::fs::create_dir_all(dir).expect("the directory");
        let home = home();
        let response = answer(&home, request("/", &[])).await.expect("an answer");
        std::fs::write(dir.join("ar-edge.html"), page(response).await).expect("ar-edge");
        for locale in ["ar", "en"] {
            let target = format!("/?locale={locale}");
            std::fs::write(
                dir.join(format!("{locale}.html")),
                anonymous(&home, &target),
            )
            .expect("the page");
            let req = request(&target, &[]);
            let mut visit = Visit::read(&req, home.site.keys()).expect("a visit");
            visit.print_tokens().expect("tokens");
            let viewer = crate::units::html::public::Viewer {
                email: "user@example.com".into(),
                coach: false,
                jobs: false,
                billing: false,
                credit_balance: None,
            };
            let body = home
                .render(
                    &visit,
                    false,
                    "1,234".into(),
                    Viewer::context(Some(&viewer), &visit),
                )
                .expect("the page");
            std::fs::write(dir.join(format!("{locale}-signed-in.html")), body).expect("the page");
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
    async fn without_rails_answers_what_rails_would() {
        let mut home = home();
        let door = Arc::new(Door::for_tests(home.site.clone()));
        home.door = Some(door);
        let home = Arc::new(home);
        let get = |target: &str, pairs: &[(&str, &str)]| {
            let mut builder = axum::http::Request::builder().uri(target);
            for (name, value) in pairs {
                builder = builder.header(*name, *value);
            }
            builder.body(Body::empty()).expect("a request")
        };
        let serve = |req| serve(home.clone(), State(Original), req);
        // `?signed_out=true`: the same page, its `flash.now` shown nowhere.
        let response = serve(get("/?signed_out=true", &[])).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["cache-control"], PRIVATE);
        // An XHR on a first visit: the edge page (no `Accept`: JS, answered with the HTML).
        let response = serve(get("/", &[("x-requested-with", "XMLHttpRequest")])).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["cache-control"], EDGE);
        assert!(!response.headers().contains_key("set-cookie"));
        let response = serve(get("/", &[("accept", "application/json")])).await;
        assert_eq!(response.status(), StatusCode::NOT_ACCEPTABLE);
        let response = serve(
            axum::http::Request::builder()
                .method(Method::POST)
                .uri("/")
                .body(Body::empty())
                .expect("a request"),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn the_signed_in_landing_with_its_pricing() {
        let home = home();
        let door = Door::for_tests(home.site.clone());
        let req = request("/?locale=en", &[]);
        let mut visit = Visit::read(&req, home.site.keys()).expect("a visit");
        visit.print_tokens().expect("tokens");
        let viewer = crate::units::html::public::Viewer {
            email: "user@example.com".into(),
            coach: false,
            jobs: false,
            billing: true,
            credit_balance: Some("12".into()),
        };
        let extra = minijinja::value::merge_maps([
            Viewer::context(Some(&viewer), &visit),
            minijinja::context! {
                pricing => home.pricing("en", &door, 10).expect("the pricing"),
            },
        ]);
        let body = home
            .render(&visit, false, "1,234".into(), extra)
            .expect("the page");
        assert!(body.contains("action=\"/cv_generations/new\""));
        assert!(!body.contains("name=\"return_to\""));
        assert!(body.contains("href=\"/cv-analysis\""));
        assert!(body.contains("href=\"/resumes/new\""));
        assert!(body.contains("data-testid=\"pricing-table\""));
        // 100 and 300 credits: 33 and 100 job-tailored CVs at 3 credits each.
        assert!(body.contains("<td>33</td>") && body.contains("<td>100</td>"));
        assert!(body.contains("19 SAR") && body.contains("49 SAR"));
        assert!(body.contains("New accounts also get 10 free credits."));
        assert!(body.contains("title=\"user@example.com\""));
        // Anonymous, the same template keeps the login links and no pricing.
        let anonymous = home
            .render(&visit, false, "1,234".into(), minijinja::context! {})
            .expect("the page");
        assert!(anonymous.contains("name=\"return_to\""));
        assert!(!anonymous.contains("pricing-table"));
        let hero = &anonymous[anonymous.find("id=\"top\"").expect("the hero")
            ..anonymous.find("id=\"features\"").expect("the features")];
        assert_eq!(hero.matches("sr-primary").count(), 1, "{hero}");
        assert!(hero.contains(
            "class=\"sr-btn sr-primary lp-go sr-fade\" style=\"--sr-fd: 1s\" data-lp-go>"
        ));
        assert!(!hero.contains("Resume Builder"));
        assert!(anonymous.contains(&format!(
            "{} job CVs, {} translations, {} CV analyses",
            Usage::JobBasedGeneration.base(),
            Usage::SummaryTranslation.base() + Usage::JobsTranslation.base(),
            Usage::DocumentAi.base()
        )));
        let seen = visible(&anonymous);
        for word in ["trial", "top up", "completely free", "credit", "sar"] {
            assert!(!seen.contains(word), "{word}");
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
