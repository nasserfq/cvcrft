//! The programmatic SEO pages: SeoController (app/views/seo, `layout false`) for a visitor who is
//! not signed in, with the session cookie, CSRF tokens, locale cookie and headers
//! ApplicationController and production add (`units::html`). Thruster, in front, gzips them and
//! adds `Vary` and `X-Cache` (the answer is `private`, so it never keeps it).
//!
//! | Path | Action |
//! | --- | --- |
//! | `/cv-templates` | `cv_templates_index` |
//! | `/cv-templates/:slug` | `cv_template` |
//! | `/cv-templates/:city_slug/:job_slug` | `cv_template_location` |
//! | `/jobs` | `cities_index` |
//! | `/jobs/:city_slug` | `city_jobs` |
//!
//! The pages come from config/seo_data.yml, read once at start (Rails reads it per request; the
//! image never changes it). A slug that is plain (`[a-z0-9-]`) but not in it gets what Rails gives
//! for its `ActionController::RoutingError`: public/404.html from ActionDispatch::PublicExceptions,
//! with no cookie and none of the controller's headers (the exception skips them). Any other
//! segment (a `.`, which Rails reads as a format, a `%`, upper case, Arabic) goes to Rails, as does
//! whatever `units::html::Visit` leaves to it and any page that fails to render.
//!
//! With no Rails behind the front door (`SEERA_ORIGINAL=none`) those go to `html::public::Door`
//! instead, and the unit reads the path as Rails' router does: `slug.ext` is the slug and
//! `params[:format]`, the slug is unescaped, any other method or shape is a routing 404, and
//! `?job_slug=` names the job on `/cv-templates/:slug` (`params[:job_slug] || params[:slug]`).

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use axum::extract::{Request, State};
use axum::http::Method;
use axum::response::Response;
use minijinja::Value;
use serde_json::{Map, Value as Json};
use yaml_rust2::{Yaml, YamlLoader};

use super::html::i18n::yaml11_differs;
use super::html::public::{Door, Entry, Viewer};
use super::html::views::ruby_strip;
use super::html::{Site, Visit, Why};
use crate::original::{self, Original};

/// Kill switch: `RUST_ANYTHING_UNIT_SEO=original` leaves the SEO pages to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_SEO";

/// The routes, as Axum writes them. `answer` reads the path itself.
pub const PATHS: [&str; 5] = [
    "/cv-templates",
    "/cv-templates/{slug}",
    "/cv-templates/{city_slug}/{job_slug}",
    "/jobs",
    "/jobs/{city_slug}",
];

/// Rails' default `Cache-Control` for a page that sets none.
const CACHE_CONTROL: &str = "max-age=0, private, must-revalidate";

pub struct Seo {
    site: Arc<Site>,
    categories: Vec<Json>,
    cities: Vec<Json>,
    job_titles: Vec<Json>,
    /// public/404.html, as PublicExceptions sends it.
    not_found: super::html::NotFoundPages,
    /// What answers the visits Rails would take, when there is no Rails (`SEERA_ORIGINAL=none`).
    door: Option<Arc<Door>>,
}

/// What a path asks for.
#[derive(Debug, PartialEq)]
enum Route<'a> {
    CvTemplatesIndex,
    CvTemplate(&'a str),
    CvTemplateLocation { city: &'a str, job: &'a str },
    CitiesIndex,
    CityJobs(&'a str),
}

impl Seo {
    /// Reads config/seo_data.yml and public/404.html under the Rails root. Every value in the
    /// data must be a string or a list of strings both YAML 1.1 (Psych) and this parser read the
    /// same, and every slug plain; anything else keeps the unit off.
    pub fn load(root: &Path, site: Arc<Site>) -> Result<Self, String> {
        let path = root.join("config/seo_data.yml");
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let docs =
            YamlLoader::load_from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        let doc = docs.first().ok_or("config/seo_data.yml is empty")?;
        let list = |name: &str| -> Result<Vec<Json>, String> {
            let entries = doc[name]
                .as_vec()
                .ok_or_else(|| format!("config/seo_data.yml: {name} is not a list"))?;
            let entries = entries
                .iter()
                .map(|entry| {
                    json(entry).map_err(|why| format!("config/seo_data.yml: {name}: {why}"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            for entry in &entries {
                let slug = entry["slug"].as_str().unwrap_or_default();
                if !plain_slug(slug) {
                    return Err(format!(
                        "config/seo_data.yml: {name} slug {slug:?} is not plain"
                    ));
                }
            }
            Ok(entries)
        };
        let not_found = super::html::NotFoundPages::load(root)?;
        let seo = Self {
            site,
            categories: list("categories")?,
            cities: list("cities")?,
            job_titles: list("job_titles")?,
            not_found,
            door: None,
        };
        for job in &seo.job_titles {
            for key in ["title_ar", "title_en", "description_ar", "description_en"] {
                if !job[key].is_string() {
                    return Err(format!("config/seo_data.yml: a job has no {key}"));
                }
            }
            if !job["skills"].is_array() {
                return Err("config/seo_data.yml: a job has no skills".into());
            }
        }
        for city in &seo.cities {
            for key in ["name_ar", "name_en", "country_ar", "country_en"] {
                if !city[key].is_string() {
                    return Err(format!("config/seo_data.yml: a city has no {key}"));
                }
            }
        }
        Ok(seo)
    }

    /// Answers what Rails would take when no Rails is behind the front door.
    pub fn with_door(mut self, door: Option<Arc<Door>>) -> Self {
        self.door = door;
        self
    }

    /// The page or Rails' 404, or `None` when Rails should answer.
    #[cfg(test)]
    pub fn answer(&self, req: &Request) -> Option<Response> {
        self.answer_why(req).ok()
    }

    /// The page or Rails' 404, or why Rails should answer.
    fn answer_why(&self, req: &Request) -> Result<Response, Why> {
        let route = route(req.uri().path()).ok_or("route")?;
        let visit = Visit::read_page(req, self.site.keys())?;
        let Some((template, page)) = self.page(&route, visit.locale) else {
            return Ok(self.not_found(req.method() == Method::HEAD, req, &visit));
        };
        let body = self
            .site
            .views
            .render(template, visit.context(page))
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .map_err(|()| "render")?;
        visit
            .respond(&self.site, body, CACHE_CONTROL, true)
            .ok_or("render")
    }

    /// The template and its values for `route`, `None` for a slug not in the data (Rails' 404).
    fn page(&self, route: &Route<'_>, locale: &str) -> Option<(&'static str, Value)> {
        match route {
            Route::CvTemplatesIndex => Some(self.cv_templates_index()),
            Route::CvTemplate(slug) => self.cv_template(slug, locale),
            Route::CvTemplateLocation { city, job } => self.cv_template_location(city, job, locale),
            Route::CitiesIndex => Some(self.cities_index(locale)),
            Route::CityJobs(slug) => self.city_jobs(slug, locale),
        }
    }

    /// The page as Rails renders it whatever the request (`html::public`), with no Rails behind
    /// the front door.
    async fn lenient(&self, door: &Door, req: Request) -> Response {
        let Some(path) = RouterPath::read(req.method(), req.uri().path()) else {
            return door.no_route(req).await;
        };
        let mut lenient = match door.read(&req) {
            Entry::Answer(response) => return response,
            Entry::Visit(lenient) => *lenient,
        };
        drop(req);
        if let Some(extension) = &path.format {
            lenient.set_path_format(extension);
        }
        let viewer = match door.sign_in(&mut lenient).await {
            Ok(viewer) => viewer,
            Err(response) => return response,
        };
        // `params[:job_slug] || params[:slug]`: the query's `job_slug` comes first on
        // `/cv-templates/:slug`; brackets make it a list, which no job's slug equals.
        let query_job = match path.segments.as_slice() {
            [_] if path.kind == Kind::CvTemplate => {
                if lenient
                    .query
                    .iter()
                    .any(|(key, _)| key.starts_with("job_slug["))
                {
                    Some(None)
                } else {
                    lenient.param("job_slug").map(|job| Some(job.to_string()))
                }
            }
            _ => None,
        };
        let route = match (path.kind, path.segments.as_slice(), &query_job) {
            (Kind::CvTemplatesIndex, _, _) => Some(Route::CvTemplatesIndex),
            (Kind::CitiesIndex, _, _) => Some(Route::CitiesIndex),
            (Kind::CvTemplate, _, Some(Some(job))) => Some(Route::CvTemplate(job)),
            (Kind::CvTemplate, _, Some(None)) => None,
            (Kind::CvTemplate, [slug], None) => Some(Route::CvTemplate(slug)),
            (Kind::CvTemplateLocation, [city, job], _) => {
                Some(Route::CvTemplateLocation { city, job })
            }
            (Kind::CityJobs, [city], _) => Some(Route::CityJobs(city)),
            _ => None,
        };
        let page = route.and_then(|route| self.page(&route, lenient.visit.locale));
        let Some((template, page)) = page else {
            return door.not_found(&lenient);
        };
        if let Some(response) = door.not_acceptable(&lenient) {
            return response;
        }
        let mut visit = lenient.visit;
        if let Err(response) = door.print_tokens(&mut visit) {
            return response;
        }
        let page = minijinja::value::merge_maps([Viewer::context(viewer.as_ref(), &visit), page]);
        match self.site.views.render(template, visit.context(page)) {
            Ok(body) => door.respond(visit, body, CACHE_CONTROL, true),
            Err(why) => door.fail(&visit, &why),
        }
    }

    fn job(&self, slug: &str) -> Option<&Json> {
        self.job_titles.iter().find(|job| job["slug"] == slug)
    }

    fn city(&self, slug: &str) -> Option<&Json> {
        self.cities.iter().find(|city| city["slug"] == slug)
    }

    fn category_of(&self, job: &Json) -> Option<&Json> {
        self.categories
            .iter()
            .find(|category| category["slug"] == job["category"])
    }

    /// `@seo_data["job_titles"]` in the job's category, other than the job, the first four.
    fn related_jobs(&self, job: &Json) -> Vec<&Json> {
        self.job_titles
            .iter()
            .filter(|other| other["category"] == job["category"] && other["slug"] != job["slug"])
            .take(4)
            .collect()
    }

    fn cv_templates_index(&self) -> (&'static str, Value) {
        (
            "seo/cv_templates_index.html",
            minijinja::context! {
                job_titles => Value::from_serialize(&self.job_titles),
                categories => Value::from_serialize(&self.categories),
            },
        )
    }

    fn cv_template(&self, slug: &str, locale: &str) -> Option<(&'static str, Value)> {
        let job = self.job(slug)?;
        let ar = locale == "ar";
        let page_title = if ar {
            format!("قالب سيرة ذاتية {} | سيرة", text(job, "title_ar"))
        } else {
            format!("{} Resume Template | Seera AI", text(job, "title_en"))
        };
        let description = text(
            job,
            if ar {
                "description_ar"
            } else {
                "description_en"
            },
        );
        Some((
            "seo/cv_template.html",
            minijinja::context! {
                job => Value::from_serialize(job),
                job_category => Value::from_serialize(self.category_of(job)),
                categories => Value::from_serialize(&self.categories),
                page_title => page_title,
                meta_description => ruby_strip(description),
                related_jobs => Value::from_serialize(self.related_jobs(job)),
            },
        ))
    }

    /// `find_job_title` runs before `find_city`; either missing is the same 404.
    fn cv_template_location(
        &self,
        city_slug: &str,
        job_slug: &str,
        locale: &str,
    ) -> Option<(&'static str, Value)> {
        let job = self.job(job_slug)?;
        let city = self.city(city_slug)?;
        let ar = locale == "ar";
        let pick = |entry: &'_ Json, key: &str| -> String {
            text(entry, &format!("{key}_{}", if ar { "ar" } else { "en" })).to_string()
        };
        let (city_name, job_title, country) = (
            pick(city, "name"),
            pick(job, "title"),
            pick(city, "country"),
        );
        let (page_title, meta_description) = if ar {
            (
                format!("قالب سيرة ذاتية {job_title} في {city_name} | سيرة"),
                format!(
                    "احصل على قالب سيرة ذاتية احترافي لوظيفة {job_title} في {city_name}، {country}. قوالب مُحسّنة لأنظمة ATS وجاهزة للتحميل."
                ),
            )
        } else {
            (
                format!("{job_title} Resume Template in {city_name} | Seera AI"),
                format!(
                    "Get a professional {job_title} resume template for jobs in {city_name}, {country}. ATS-optimized templates ready to download."
                ),
            )
        };
        let other_cities: Vec<&Json> = self
            .cities
            .iter()
            .filter(|other| other["slug"] != city["slug"])
            .take(5)
            .collect();
        Some((
            "seo/cv_template_location.html",
            minijinja::context! {
                job => Value::from_serialize(job),
                city => Value::from_serialize(city),
                job_category => Value::from_serialize(self.category_of(job)),
                categories => Value::from_serialize(&self.categories),
                cities => Value::from_serialize(&self.cities),
                page_title => page_title,
                meta_description => meta_description,
                related_jobs => Value::from_serialize(self.related_jobs(job)),
                other_cities => Value::from_serialize(other_cities),
            },
        ))
    }

    fn city_jobs(&self, slug: &str, locale: &str) -> Option<(&'static str, Value)> {
        let city = self.city(slug)?;
        let ar = locale == "ar";
        let (page_title, meta_description) = if ar {
            let (name, country) = (text(city, "name_ar"), text(city, "country_ar"));
            (
                format!("قوالب السيرة الذاتية في {name} | سيرة"),
                format!(
                    "قوالب سيرة ذاتية احترافية لجميع المهن في {name}، {country}. أكثر من 50 قالب مُحسّن لأنظمة ATS."
                ),
            )
        } else {
            let (name, country) = (text(city, "name_en"), text(city, "country_en"));
            (
                format!("Resume Templates in {name} | Seera AI"),
                format!(
                    "Professional resume templates for all professions in {name}, {country}. 50+ ATS-optimized templates."
                ),
            )
        };
        Some((
            "seo/city_jobs.html",
            minijinja::context! {
                city => Value::from_serialize(city),
                categories => Value::from_serialize(&self.categories),
                job_titles => Value::from_serialize(&self.job_titles),
                page_title => page_title,
                meta_description => meta_description,
            },
        ))
    }

    fn cities_index(&self, locale: &str) -> (&'static str, Value) {
        let (page_title, meta_description) = if locale == "ar" {
            (
                "قوالب السيرة الذاتية حسب المدينة | سيرة",
                "اختر مدينتك واحصل على قوالب سيرة ذاتية مُحسّنة لسوق العمل المحلي.",
            )
        } else {
            (
                "Resume Templates by City | Seera AI",
                "Choose your city and get resume templates optimized for the local job market.",
            )
        };
        (
            "seo/cities_index.html",
            minijinja::context! {
                cities => Value::from_serialize(&self.cities),
                job_count => self.job_titles.len(),
                page_title => page_title,
                meta_description => meta_description,
            },
        )
    }

    /// `ActionController::RoutingError` in production: Rails' 404 page (`html::not_found`).
    fn not_found(&self, head: bool, req: &Request, visit: &Visit) -> Response {
        super::html::not_found(
            self.not_found.page(visit),
            head,
            crate::headers::request_id(req.headers()),
            Instant::now(),
        )
    }
}

pub async fn serve(seo: Arc<Seo>, State(original): State<Original>, req: Request) -> Response {
    match seo.answer_why(&req) {
        Ok(response) => response,
        Err(why) => match &seo.door {
            Some(door) => seo.lenient(door, req).await,
            None => original::declined("seo", why, State(original), req).await,
        },
    }
}

/// Which action a path routes to, as `config/routes.rb` has them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    CvTemplatesIndex,
    CvTemplate,
    CvTemplateLocation,
    CitiesIndex,
    CityJobs,
}

/// A path as Rails' router reads it: GET or HEAD (`get` routes), each segment `[^/.?]+`
/// unescaped, the last one optionally followed by `.format`.
#[derive(Debug, PartialEq)]
struct RouterPath {
    kind: Kind,
    segments: Vec<String>,
    format: Option<String>,
}

impl RouterPath {
    /// `None` when no route matches (Rails' routing 404).
    fn read(method: &Method, path: &str) -> Option<Self> {
        if method != Method::GET && method != Method::HEAD {
            return None;
        }
        let raw: Vec<&str> = path.strip_prefix('/')?.split('/').collect();
        let (kind, rest) = match raw.as_slice() {
            ["cv-templates", rest @ ..] => match rest.len() {
                0 => (Kind::CvTemplatesIndex, rest),
                1 => (Kind::CvTemplate, rest),
                2 => (Kind::CvTemplateLocation, rest),
                _ => return None,
            },
            ["jobs", rest @ ..] => match rest.len() {
                0 => (Kind::CitiesIndex, rest),
                1 => (Kind::CityJobs, rest),
                _ => return None,
            },
            _ => return None,
        };
        let mut segments = Vec::new();
        let mut format = None;
        for (i, segment) in rest.iter().enumerate() {
            let mut parts = segment.split('.');
            let name = parts.next().unwrap_or_default();
            let ext = parts.next();
            if name.is_empty() || parts.next().is_some() || ext.is_some_and(str::is_empty) {
                return None;
            }
            if ext.is_some() && i + 1 < rest.len() {
                return None;
            }
            format = ext.map(unescape);
            segments.push(unescape(name));
        }
        Some(Self {
            kind,
            segments,
            format,
        })
    }
}

/// `Journey::Router::Utils.unescape_uri`: each `%XX` as its byte (`+` stays), the rest as sent;
/// text that is not UTF-8 matches no slug.
fn unescape(segment: &str) -> String {
    let bytes = segment.as_bytes();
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
    String::from_utf8(out).unwrap_or_else(|_| "\u{fffd}".to_string())
}

/// The action a path names, or `None` when Rails should read it (a segment that is not a plain
/// slug: Rails would take a `.` as a format, unescape `%`, and so on).
fn route(path: &str) -> Option<Route<'_>> {
    let segments: Vec<&str> = path.strip_prefix('/')?.split('/').collect();
    let route = match segments.as_slice() {
        ["cv-templates"] => Route::CvTemplatesIndex,
        ["cv-templates", slug] => Route::CvTemplate(slug),
        ["cv-templates", city, job] => Route::CvTemplateLocation { city, job },
        ["jobs"] => Route::CitiesIndex,
        ["jobs", city] => Route::CityJobs(city),
        _ => return None,
    };
    let plain = match &route {
        Route::CvTemplate(slug) | Route::CityJobs(slug) => plain_slug(slug),
        Route::CvTemplateLocation { city, job } => plain_slug(city) && plain_slug(job),
        Route::CvTemplatesIndex | Route::CitiesIndex => true,
    };
    plain.then_some(route)
}

/// A slug Rails reads as written: lowercase ASCII letters, digits and `-`.
fn plain_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// A string field of an entry (checked at load).
fn text<'a>(entry: &'a Json, key: &str) -> &'a str {
    entry[key].as_str().unwrap_or_default()
}

/// An entry of config/seo_data.yml as Psych reads it: maps of strings and lists of strings. A
/// value YAML 1.1 might read as something else is an error.
fn json(yaml: &Yaml) -> Result<Json, String> {
    match yaml {
        Yaml::String(text) if !yaml11_differs(text) => Ok(Json::String(text.clone())),
        Yaml::Array(items) => items
            .iter()
            .map(json)
            .collect::<Result<_, _>>()
            .map(Json::Array),
        Yaml::Hash(entries) => {
            let mut map = Map::new();
            for (key, value) in entries {
                match key {
                    Yaml::String(key) if key != "<<" && !yaml11_differs(key) => {
                        map.insert(key.clone(), json(value)?);
                    }
                    other => return Err(format!("key {other:?}")),
                }
            }
            Ok(Json::Object(map))
        }
        other => Err(format!("value {other:?} Psych may read differently")),
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Method, StatusCode};

    use super::*;

    const SECRET: &str = "seo-test-not-a-secret";

    fn seo() -> Seo {
        Seo::load(Path::new(original::ROOT), Arc::new(Site::for_tests(SECRET))).expect("seo")
    }

    fn request(method: Method, target: &str, headers: &[(&str, &str)]) -> Request {
        let mut builder = axum::http::Request::builder().method(method).uri(target);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder.body(Body::empty()).expect("a request")
    }

    fn body(response: Response) -> String {
        let bytes = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a runtime")
            .block_on(axum::body::to_bytes(response.into_body(), usize::MAX))
            .expect("the body");
        String::from_utf8(bytes.to_vec()).expect("UTF-8")
    }

    #[test]
    fn routes_plain_slugs_only() {
        assert_eq!(route("/cv-templates"), Some(Route::CvTemplatesIndex));
        assert_eq!(route("/jobs"), Some(Route::CitiesIndex));
        assert_eq!(route("/jobs/riyadh"), Some(Route::CityJobs("riyadh")));
        assert_eq!(
            route("/cv-templates/riyadh/software-engineer"),
            Some(Route::CvTemplateLocation {
                city: "riyadh",
                job: "software-engineer"
            })
        );
        assert_eq!(route("/cv-templates/software-engineer.json"), None);
        assert_eq!(route("/cv-templates/%73oftware-engineer"), None);
        assert_eq!(route("/cv-templates/Software-Engineer"), None);
        assert_eq!(route("/jobs/riyadh/x/y"), None);
        assert_eq!(route("/jobs/"), None);
    }

    #[test]
    fn renders_every_page_in_both_locales() {
        let seo = seo();
        for target in [
            "/cv-templates",
            "/cv-templates/software-engineer",
            "/cv-templates/riyadh/software-engineer",
            "/jobs",
            "/jobs/riyadh",
        ] {
            for query in ["", "?locale=en"] {
                let response = seo
                    .answer(&request(Method::GET, &format!("{target}{query}"), &[]))
                    .unwrap_or_else(|| panic!("{target}{query} went to Rails"));
                assert_eq!(response.status(), StatusCode::OK, "{target}{query}");
                let page = body(response);
                let lang = if query.is_empty() { "ar" } else { "en" };
                assert!(
                    page.starts_with(&format!("<!DOCTYPE html>\n<html lang=\"{lang}\"")),
                    "{target}{query}"
                );
            }
        }
        let page = body(
            seo.answer(&request(
                Method::GET,
                "/cv-templates/dubai/devops-engineer?locale=en",
                &[],
            ))
            .expect("a page"),
        );
        assert!(
            page.contains("<title>DevOps Engineer Resume Template in Dubai | Seera AI</title>")
        );
    }

    #[test]
    fn unknown_slugs_get_rails_404() {
        let seo = seo();
        for target in [
            "/cv-templates/no-such-job",
            "/cv-templates/atlantis/software-engineer",
            "/cv-templates/riyadh/no-such-job",
            "/jobs/atlantis",
        ] {
            let response = seo
                .answer(&request(Method::GET, target, &[]))
                .expect("a 404");
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            let h = response.headers();
            assert_eq!(h["content-type"], "text/html; charset=UTF-8");
            assert!(!h.contains_key("set-cookie") && !h.contains_key("content-security-policy"));
            assert!(body(response).contains("<html"));
        }
        let head = seo
            .answer(&request(Method::HEAD, "/jobs/atlantis", &[]))
            .expect("a 404");
        assert_eq!(
            head.headers()["content-length"],
            seo.not_found.for_locale("ar").len().to_string()
        );
        assert!(body(head).is_empty());
    }

    #[test]
    fn the_404_comes_in_the_visitors_language() {
        let seo = seo();
        let lang = |target: &str, headers: &[(&str, &str)]| {
            let response = seo
                .answer(&request(Method::GET, target, headers))
                .expect("a 404");
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            let page = body(response);
            page[page.find("<html lang=\"").expect("<html") + 12..][..2].to_string()
        };
        assert_eq!(lang("/jobs/atlantis", &[]), "ar");
        assert_eq!(lang("/jobs/atlantis?locale=en", &[]), "en");
        assert_eq!(lang("/jobs/atlantis", &[("cookie", "locale=en")]), "en");
        assert_eq!(
            lang("/jobs/atlantis?locale=ar", &[("cookie", "locale=en")]),
            "ar"
        );
        assert_eq!(
            lang("/jobs/atlantis?locale=fr", &[("cookie", "locale=en")]),
            "en"
        );
        assert_eq!(lang("/jobs/atlantis", &[("cookie", "locale=ar")]), "ar");
    }

    #[test]
    fn leaves_what_it_cannot_match_to_rails() {
        let seo = seo();
        let rails = |method: Method, target: &str, headers: &[(&str, &str)]| {
            seo.answer(&request(method, target, headers)).is_none()
        };
        assert!(rails(Method::POST, "/jobs", &[]));
        assert!(rails(Method::GET, "/jobs?page=2", &[]));
        assert!(rails(
            Method::GET,
            "/jobs/atlantis",
            &[("cookie", "remember_user_token=x")]
        ));
        assert!(rails(Method::GET, "/cv-templates/x.json", &[]));
        assert!(rails(
            Method::GET,
            "/cv-templates",
            &[(
                "user-agent",
                "Mozilla/5.0 (Windows NT 10.0) Chrome/110.0.0.0 Safari/537.36"
            )]
        ));
    }

    /// What the unit answers with no Rails behind the front door (`serve` with a door).
    async fn without_rails(method: Method, target: &str, headers: &[(&str, &str)]) -> Response {
        let site = Arc::new(Site::for_tests(SECRET));
        let door = Arc::new(Door::for_tests(site.clone()));
        let seo = Arc::new(
            Seo::load(Path::new(original::ROOT), site)
                .expect("seo")
                .with_door(Some(door)),
        );
        serve(
            seo,
            State(Original::none()),
            request(method, target, headers),
        )
        .await
    }

    async fn text(response: Response) -> String {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("the body");
        String::from_utf8(bytes.to_vec()).expect("UTF-8")
    }

    #[test]
    fn reads_paths_as_rails_router_does() {
        let read = |path: &str| RouterPath::read(&Method::GET, path);
        assert_eq!(
            read("/cv-templates/software-engineer.json"),
            Some(RouterPath {
                kind: Kind::CvTemplate,
                segments: vec!["software-engineer".into()],
                format: Some("json".into()),
            })
        );
        assert_eq!(
            read("/cv-templates/%73oftware-engineer").map(|p| p.segments),
            Some(vec!["software-engineer".to_string()])
        );
        assert_eq!(read("/cv-templates/a.b.json"), None);
        assert_eq!(read("/cv-templates/riyadh.json/x"), None);
        assert_eq!(read("/cv-templates/x."), None);
        assert_eq!(read("/jobs/riyadh/x"), None);
        assert_eq!(RouterPath::read(&Method::POST, "/jobs"), None);
    }

    #[tokio::test]
    async fn without_rails_answers_what_rails_would() {
        let ok = |response: &Response| response.status() == StatusCode::OK;
        // Query keys the page does not read, XHR, an upgrade, two If-None-Match: the page.
        for (target, headers) in [
            ("/jobs?page=2", &[][..]),
            (
                "/cv-templates/riyadh/software-engineer",
                &[("x-requested-with", "XMLHttpRequest")][..],
            ),
            ("/jobs", &[("upgrade", "websocket")][..]),
            (
                "/jobs",
                &[("if-none-match", "W/\"a\""), ("if-none-match", "W/\"b\"")][..],
            ),
            ("/jobs", &[("cookie", "remember_user_token=not-signed")][..]),
            ("/jobs", &[("cookie", "_cvcraft_session=garbage")][..]),
            ("/cv-templates/%73oftware-engineer", &[][..]),
            ("/jobs", &[("accept", "text/javascript")][..]),
        ] {
            let response = without_rails(Method::GET, target, headers).await;
            assert!(ok(&response), "{target} {headers:?}: {}", response.status());
            let cookies: Vec<_> = response.headers().get_all("set-cookie").iter().collect();
            assert!(
                cookies
                    .iter()
                    .any(|c| c.to_str().is_ok_and(|c| c.starts_with("_cvcraft_session="))),
                "{target}"
            );
            assert!(!cookies.iter().any(|c| {
                c.to_str()
                    .is_ok_and(|c| c.starts_with("remember_user_token="))
            }));
            assert!(text(response).await.contains("<html"));
        }
        // `params[:job_slug] || params[:slug]`.
        let page = text(
            without_rails(
                Method::GET,
                "/cv-templates/software-engineer?job_slug=devops-engineer&locale=en",
                &[],
            )
            .await,
        )
        .await;
        assert!(
            page.contains("DevOps Engineer Resume Template"),
            "the query's job"
        );
        // Formats the page has no template for: UnknownFormat's 406, after the 404 of a slug.
        let json = without_rails(
            Method::GET,
            "/jobs/riyadh",
            &[("accept", "application/json")],
        )
        .await;
        assert_eq!(json.status(), StatusCode::NOT_ACCEPTABLE);
        assert_eq!(
            text(json).await,
            r#"{"status":406,"error":"Not Acceptable"}"#
        );
        let path = without_rails(Method::GET, "/cv-templates/software-engineer.json", &[]).await;
        assert_eq!(path.status(), StatusCode::NOT_ACCEPTABLE);
        let missing = without_rails(Method::GET, "/cv-templates/no-such-job.json", &[]).await;
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        assert_eq!(text(missing).await, r#"{"status":404,"error":"Not Found"}"#);
        let plain = without_rails(Method::GET, "/jobs", &[("accept", "text/plain")]).await;
        assert_eq!(plain.status(), StatusCode::NOT_ACCEPTABLE);
        assert!(text(plain).await.is_empty());
        // Before the action: the routing 404, a bad query, an old browser.
        let post = without_rails(Method::POST, "/jobs", &[]).await;
        assert_eq!(post.status(), StatusCode::NOT_FOUND);
        let bad = without_rails(Method::GET, "/jobs?a=%zz", &[]).await;
        assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
        let old = without_rails(
            Method::GET,
            "/cv-templates/riyadh/software-engineer",
            &[(
                "user-agent",
                "Mozilla/5.0 (Windows NT 10.0) Chrome/110.0.0.0 Safari/537.36",
            )],
        )
        .await;
        assert_eq!(old.status(), StatusCode::NOT_ACCEPTABLE);
        assert!(text(old).await.contains("<html"));
    }

    #[tokio::test]
    async fn without_rails_keeps_a_flash_the_page_never_reads() {
        let keys = crate::rails_session::Keys::derive(SECRET);
        let session = serde_json::json!({
            "session_id": "abc",
            "flash": {"discard": [], "flashes": {"notice": "saved"}},
            "user_return_to": "/resumes",
        });
        let raw = keys.write_encrypted(crate::rails_session::SESSION_COOKIE, &session, None);
        let cookie = format!("_cvcraft_session={}", crate::rails_session::escape(&raw));
        let response = without_rails(Method::GET, "/jobs", &[("cookie", &cookie)]).await;
        assert_eq!(response.status(), StatusCode::OK);
        let set = response
            .headers()
            .get_all("set-cookie")
            .iter()
            .filter_map(|c| c.to_str().ok())
            .find_map(|c| c.strip_prefix("_cvcraft_session="))
            .and_then(|c| c.split(';').next())
            .expect("the session cookie")
            .to_string();
        let set = crate::headers::form_decode(&set)
            .map(|b| String::from_utf8(b).expect("text"))
            .expect("escaped");
        let read = keys
            .read_encrypted(
                crate::rails_session::SESSION_COOKIE,
                &set,
                std::time::SystemTime::now(),
            )
            .expect("Rust's cookie");
        assert_eq!(read.value["flash"], session["flash"]);
        assert_eq!(read.value["user_return_to"], "/resumes");
        assert!(read.value["_csrf_token"].is_string());
    }

    #[test]
    fn reads_yaml_as_psych_would_or_not_at_all() {
        let doc = |text: &str| json(&YamlLoader::load_from_str(text).expect("YAML")[0]);
        assert_eq!(
            doc("a: b\nc: [d, e]").expect("strings"),
            serde_json::json!({"a": "b", "c": ["d", "e"]})
        );
        assert!(doc("a: yes").is_err());
        assert!(doc("a: 10").is_err());
        assert!(doc("a: 2026-01-01").is_err());
    }
}
