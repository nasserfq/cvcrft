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

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use axum::extract::{Request, State};
use axum::http::Method;
use axum::response::Response;
use minijinja::Value;
use serde_json::{Map, Value as Json};
use yaml_rust2::{Yaml, YamlLoader};

use super::html::assets::Sentry;
use super::html::i18n::yaml11_differs;
use super::html::views::ruby_strip;
use super::html::{Site, Visit};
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
    /// layouts/_sentry, printed after the stylesheet.
    sentry: Option<Sentry>,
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

impl Route<'_> {
    /// `ControllerClass#action`, for Sentry's meta tag.
    fn action(&self) -> &'static str {
        match self {
            Route::CvTemplatesIndex => "SeoController#cv_templates_index",
            Route::CvTemplate(_) => "SeoController#cv_template",
            Route::CvTemplateLocation { .. } => "SeoController#cv_template_location",
            Route::CitiesIndex => "SeoController#cities_index",
            Route::CityJobs(_) => "SeoController#city_jobs",
        }
    }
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
            sentry: site.sentry()?,
            site,
            categories: list("categories")?,
            cities: list("cities")?,
            job_titles: list("job_titles")?,
            not_found,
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

    /// The page or Rails' 404, or `None` when Rails should answer.
    pub fn answer(&self, req: &Request) -> Option<Response> {
        let route = route(req.uri().path())?;
        let visit = Visit::read(req, self.site.keys())?;
        let sentry = self
            .sentry
            .as_ref()
            .map(|sentry| sentry.context(route.action()));
        let page = match route {
            Route::CvTemplatesIndex => Some(self.cv_templates_index()),
            Route::CvTemplate(slug) => self.cv_template(slug, visit.locale),
            Route::CvTemplateLocation { city, job } => {
                self.cv_template_location(city, job, visit.locale)
            }
            Route::CitiesIndex => Some(self.cities_index(visit.locale)),
            Route::CityJobs(slug) => self.city_jobs(slug, visit.locale),
        };
        let Some((template, page)) = page else {
            return Some(self.not_found(req.method() == Method::HEAD, req, &visit));
        };
        let body = self
            .site
            .views
            .render(
                template,
                visit.context(minijinja::context! { sentry, ..page }),
            )
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .ok()?;
        let link = self.site.page_link(true, self.sentry.as_ref());
        visit.respond(&self.site, body, CACHE_CONTROL, link)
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
    match seo.answer(&req) {
        Some(response) => response,
        None => original::fallback("seo", "declined", State(original), req).await,
    }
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

    #[test]
    fn sentry_after_the_stylesheet_and_in_the_link_header() {
        let site = Arc::new(Site::for_tests_with_sentry(SECRET, Sentry::for_tests()));
        let seo = Seo::load(Path::new(original::ROOT), site.clone()).expect("seo");
        let link = format!(
            "{},{}",
            site.views.preload_link,
            Sentry::for_tests().monitoring.link
        );
        for (target, route) in [
            ("/cv-templates", "SeoController#cv_templates_index"),
            (
                "/cv-templates/software-engineer",
                "SeoController#cv_template",
            ),
            (
                "/cv-templates/riyadh/software-engineer",
                "SeoController#cv_template_location",
            ),
            ("/jobs", "SeoController#cities_index"),
            ("/jobs/riyadh", "SeoController#city_jobs"),
        ] {
            let response = seo
                .answer(&request(Method::GET, target, &[]))
                .expect("an answer");
            assert_eq!(response.status(), StatusCode::OK, "{target}");
            assert_eq!(response.headers()["link"], link.as_str(), "{target}");
            let block = Sentry::block_for_tests(route);
            let page = body(response);
            assert!(
                page.contains(&format!("data-turbo-track=\"reload\" />\n{block}")),
                "{target}: {page}"
            );
        }
    }
}
