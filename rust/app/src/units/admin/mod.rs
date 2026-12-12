//! The admin panel's read pages (Administrate 1.0, `namespace :admin` in config/routes.rb), behind
//! the same HTTP Basic auth as Rails (`Admin::ApplicationController`'s
//! `http_basic_authenticate_with`, `ADMIN_USERNAME` and `ADMIN_PASSWORD`):
//!
//! - users (`RUST_ANYTHING_UNIT_ADMIN_USERS`): the dashboard `/admin` and `/admin/users` (the
//!   users list) and `/admin/users/:id`;
//! - résumés (`RUST_ANYTHING_UNIT_ADMIN_RESUMES`): `/admin/resumes` and `/admin/resumes/:id`;
//! - health (`RUST_ANYTHING_UNIT_ADMIN_HEALTH`): `/admin/health` (`health.rs`).
//!
//! A GET or HEAD without the right credentials gets Rails' 401 from Rust (`Bearer`, a wrong name
//! or password); credentials Rails might read differently (not strict Base64, no `:`, two
//! `Authorization` headers, other whitespace) go to Rails. With them, Rust renders the page as
//! Administrate does for the requests it is sure of: an HTML `Accept`, no body, a session Rust
//! can read with nothing but `session_id`, `_csrf_token`, a Warden user and a return path (no
//! flash), and on index pages only the query keys `_page` (a page number) and
//! `<resource>[order]` (a listed column) and `<resource>[direction]` (`asc` or `desc`). A search,
//! `per_page`, a show page's own table params, an id that is not plain digits, and every write go
//! to Rails, as do the other resources, the forms and the Sidekiq web UI.
//!
//! Rows are read with the queries Administrate runs, minus its N+1: the users list counts résumés
//! and CV generations for the whole page in one grouped query each (Rails runs two counts per
//! user), and the résumés list reads its users in one query.

pub mod health;
pub mod page;

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use base64::Engine;
use serde_json::Value as Json;
use sha2::{Digest, Sha256};
use sqlx::Row as _;
use subtle::ConstantTimeEq;

use super::html::{self, Site, Visit};
use crate::headers::{self, Rails};
use crate::original::{self, Original};
use crate::rails_session::PgUsers;
use page::{Column, Kind, Order, Row, Table, Value, column};

/// Kill switch: `RUST_ANYTHING_UNIT_ADMIN_USERS=original` leaves the users pages to Rails.
pub const USERS_SWITCH: &str = "RUST_ANYTHING_UNIT_ADMIN_USERS";
/// Kill switch: `RUST_ANYTHING_UNIT_ADMIN_RESUMES=original` leaves the résumés pages to Rails.
pub const RESUMES_SWITCH: &str = "RUST_ANYTHING_UNIT_ADMIN_RESUMES";
/// Kill switch: `RUST_ANYTHING_UNIT_ADMIN_HEALTH=original` leaves the Health page to Rails.
pub const HEALTH_SWITCH: &str = "RUST_ANYTHING_UNIT_ADMIN_HEALTH";

pub const USERS_PATHS: [&str; 3] = ["/admin", "/admin/users", "/admin/users/{id}"];
pub const RESUMES_PATHS: [&str; 2] = ["/admin/resumes", "/admin/resumes/{id}"];
pub const HEALTH_PATH: &str = "/admin/health";

/// `records_per_page` without `per_page`.
const PER_PAGE: u64 = 20;
/// `Field::HasMany::DEFAULT_LIMIT`: rows of an association on a show page.
const HAS_MANY_LIMIT: u64 = 5;

/// `I18n.localize(time.in_time_zone("UTC"), format: :default)` (`%a, %d %b %Y %H:%M:%S %z`), in
/// SQL: the columns are UTC `timestamp without time zone`, and `Dy` and `Mon` are English.
const TIME_FORMAT: &str = "'Dy, DD Mon YYYY HH24:MI:SS \"+0000\"'";

/// HTTP Basic credentials as `http_basic_authenticate_with` compares them: the SHA-256 of each,
/// compared in constant time (`ActiveSupport::SecurityUtils.secure_compare`), both always.
pub struct Credentials {
    name: [u8; 32],
    password: [u8; 32],
}

impl Credentials {
    /// `ADMIN_USERNAME` (default `admin`) and `ADMIN_PASSWORD`. Without a password Rails makes a
    /// random one for the process, so nobody gets in: the unit stays off and Rails answers.
    pub fn from_env(var: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let name = var("ADMIN_USERNAME").unwrap_or_else(|| "admin".into());
        let password = var("ADMIN_PASSWORD").ok_or("ADMIN_PASSWORD is not set")?;
        Ok(Self {
            name: Sha256::digest(name.as_bytes()).into(),
            password: Sha256::digest(password.as_bytes()).into(),
        })
    }

    fn matches(&self, name: &[u8], password: &[u8]) -> bool {
        let name: [u8; 32] = Sha256::digest(name).into();
        let password: [u8; 32] = Sha256::digest(password).into();
        let name_ok = self.name.ct_eq(&name);
        let password_ok = self.password.ct_eq(&password);
        bool::from(name_ok & password_ok)
    }
}

/// What the `Authorization` header says, as Rails reads it.
#[derive(Debug, PartialEq, Eq)]
enum Auth {
    /// Rails answers 401: no header, another scheme, or the wrong name or password.
    Denied,
    Granted,
    /// Rails might read it otherwise (or raise): Rails answers.
    Unsure,
}

fn authorize(credentials: &Credentials, headers: &HeaderMap) -> Auth {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let value = match (values.next(), values.next()) {
        (None, _) => return Auth::Denied,
        (Some(_), Some(_)) => return Auth::Unsure,
        (Some(value), None) => value.as_bytes(),
    };
    // `authorization.to_s.split(" ", 2)`: only one plain space between scheme and parameter.
    let Ok(value) = std::str::from_utf8(value) else {
        return Auth::Unsure;
    };
    if value.is_empty() || value.contains(['\t', '\n', '\r', '\x0b', '\x0c']) {
        return Auth::Unsure;
    }
    let Some((scheme, param)) = value.split_once(' ') else {
        return Auth::Unsure;
    };
    if scheme.is_empty() || param.is_empty() || param.contains(' ') {
        return Auth::Unsure;
    }
    if !scheme.eq_ignore_ascii_case("basic") {
        return Auth::Denied;
    }
    let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(param) else {
        return Auth::Unsure;
    };
    let Some(colon) = decoded.iter().position(|&b| b == b':') else {
        return Auth::Unsure;
    };
    if credentials.matches(&decoded[..colon], &decoded[colon + 1..]) {
        Auth::Granted
    } else {
        Auth::Denied
    }
}

/// Everything the admin units load at start.
pub struct Admin {
    site: Arc<Site>,
    db: PgUsers,
    credentials: Credentials,
    rails: Rails,
    stylesheet: String,
    javascript: String,
    stylesheet_link: String,
    not_found: Bytes,
    pub(crate) redis: Option<health::RedisConfig>,
}

impl Admin {
    pub fn load(
        root: &Path,
        site: Arc<Site>,
        db: PgUsers,
        var: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, String> {
        let manifest = html::views::load_manifest(root)?;
        let asset = |logical: &str| {
            manifest
                .get(logical)
                .map(|digested| format!("/assets/{digested}"))
                .ok_or_else(|| format!("public/assets/.manifest.json has no {logical}"))
        };
        let stylesheet = asset("administrate/application.css")?;
        let javascript = asset("administrate/application.js")?;
        let not_found_path = root.join("public/404.html");
        let not_found = std::fs::read(&not_found_path)
            .map_err(|e| format!("{}: {e}", not_found_path.display()))?;
        Ok(Self {
            stylesheet_link: format!("<{stylesheet}>; rel=preload; as=style; nopush"),
            site,
            db,
            credentials: Credentials::from_env(&var)?,
            rails: Rails::with_env(&var)?,
            stylesheet,
            javascript,
            not_found: Bytes::from(not_found),
            redis: health::RedisConfig::from_env(&var),
        })
    }

    /// `request_http_basic_authentication`: 401, `WWW-Authenticate`, the fixed body, no session.
    fn denied(&self, req: &Request, started: Instant) -> Option<Response> {
        let mut response = Response::new(if req.method() == Method::HEAD {
            Body::empty()
        } else {
            Body::from("HTTP Basic: Access denied.\n")
        });
        *response.status_mut() = StatusCode::UNAUTHORIZED;
        let request_id = headers::request_id(req.headers())?;
        let out = response.headers_mut();
        out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        out.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
        out.insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Basic realm=\"Application\""),
        );
        self.rails.controller_headers(StatusCode::UNAUTHORIZED, out);
        out.insert("x-request-id", request_id);
        out.insert("x-runtime", headers::runtime(started));
        Some(response)
    }

    fn layout(
        &self,
        visit: &Visit,
        root_url: &str,
        active: &str,
        title: &str,
        main: &str,
    ) -> Option<String> {
        let token = visit.masked_token()?;
        Some(page::layout(
            &page::Layout {
                stylesheet: &self.stylesheet,
                javascript: &self.javascript,
                root_url,
                csrf_token: &token,
                active,
                title,
            },
            main,
        ))
    }

    fn respond(&self, visit: Visit, body: String) -> Option<Response> {
        visit.respond_with_links(&self.site, body, self.stylesheet_link.clone())
    }
}

/// The routes each switch covers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pages {
    Users,
    Resumes,
    Health,
}

/// Which page a path is: an index (`None`) or a record (`Some(id)`), `None` for an id Rails
/// reads otherwise (`12abc` is record 12 to `find`).
fn route(path: &str) -> Option<(Pages, Option<i64>)> {
    let (pages, rest) = if path == "/admin" || path == "/admin/users" {
        return Some((Pages::Users, None));
    } else if path == "/admin/resumes" {
        return Some((Pages::Resumes, None));
    } else if path == HEALTH_PATH {
        return Some((Pages::Health, None));
    } else if let Some(rest) = path.strip_prefix("/admin/users/") {
        (Pages::Users, rest)
    } else {
        (Pages::Resumes, path.strip_prefix("/admin/resumes/")?)
    };
    let plain = !rest.is_empty()
        && rest.len() <= 18
        && rest.bytes().all(|b| b.is_ascii_digit())
        && !rest.starts_with('0');
    if plain {
        Some((pages, Some(rest.parse().ok()?)))
    } else {
        None
    }
}

pub async fn serve(admin: Arc<Admin>, State(original): State<Original>, req: Request) -> Response {
    // The request (its body is not `Sync`) is not borrowed across the queries' `await`.
    match admin.read(&req) {
        Some(Read::Denied(response)) => return response,
        Some(Read::Page(page)) => {
            if let Some(response) = admin.answer(*page).await {
                return response;
            }
        }
        None => {}
    }
    original::proxy(State(original), req).await
}

/// A request Rust answers: Rails' 401, or a page to render.
enum Read {
    Denied(Response),
    Page(Box<PageRequest>),
}

struct PageRequest {
    visit: Visit,
    root_url: String,
    pages: Pages,
    id: Option<i64>,
    query: Vec<(String, String)>,
}

impl Admin {
    fn read(&self, req: &Request) -> Option<Read> {
        let started = Instant::now();
        if !(req.method() == Method::GET || req.method() == Method::HEAD)
            || headers::has_body(req.headers())
            || headers::upgrades(req.headers())
        {
            return None;
        }
        let (pages, id) = route(req.uri().path())?;
        match authorize(&self.credentials, req.headers()) {
            Auth::Unsure => return None,
            Auth::Denied => return self.denied(req, started).map(Read::Denied),
            Auth::Granted => {}
        }
        Some(Read::Page(Box::new(PageRequest {
            visit: Visit::read_admin(req, self.site.keys())?,
            root_url: format!("{}/", html::base_url(req.headers())?),
            pages,
            id,
            query: parse_query(req.uri().query())?,
        })))
    }

    async fn answer(&self, request: PageRequest) -> Option<Response> {
        let PageRequest {
            visit,
            root_url,
            pages,
            id,
            query,
        } = request;
        let body = match (pages, id) {
            (Pages::Health, _) => {
                if !query.is_empty() {
                    return None;
                }
                let main = health::page(self, visit.now()).await?;
                self.layout(&visit, &root_url, "health", "Health", &main)?
            }
            (_, Some(id)) => {
                if !query.is_empty() {
                    return None;
                }
                let main = match pages {
                    Pages::Users => self.user_show(&visit, id).await,
                    _ => self.resume_show(&visit, id).await,
                };
                let main = match main {
                    Ok(main) => main?,
                    Err(NotFound) => {
                        return Some(html::not_found(
                            &self.not_found,
                            visit.head(),
                            Some(visit.request_id()),
                            visit.started(),
                        ));
                    }
                };
                let (active, title) = match pages {
                    Pages::Users => ("users", format!("Show User #{id}")),
                    _ => ("resumes", format!("Show Resume #{id}")),
                };
                self.layout(&visit, &root_url, active, &title, &main)?
            }
            (_, None) => {
                let dashboard = match pages {
                    Pages::Users => &USERS,
                    _ => &RESUMES,
                };
                let index = IndexParams::read(&query, dashboard)?;
                let main = self.index(&visit, dashboard, &index).await?;
                let title = format!("  {}\n", dashboard.plural);
                self.layout(&visit, &root_url, dashboard.index_path_name, &title, &main)?
            }
        };
        self.respond(visit, body)
    }
}

/// `find` raised `ActiveRecord::RecordNotFound`.
struct NotFound;

/// The query as `parse_nested_query` reads it, for the keys Rust takes: `(name, value)` pairs,
/// decoded. `None` when Rails might read it otherwise (a bad `%`, not UTF-8, `;`).
fn parse_query(query: Option<&str>) -> Option<Vec<(String, String)>> {
    let Some(query) = query else {
        return Some(Vec::new());
    };
    if query.contains([';', '#', ' ']) {
        return None;
    }
    let mut pairs = Vec::new();
    for part in query.split('&').filter(|part| !part.is_empty()) {
        let (key, value) = part.split_once('=')?;
        let key = String::from_utf8(headers::form_decode(key)?).ok()?;
        let value = String::from_utf8(headers::form_decode(value)?).ok()?;
        pairs.push((key, value));
    }
    Some(pairs)
}

/// An index page's params: `_page`, `<resource>[order]` and `<resource>[direction]`, each at most
/// once, kept as given for the links that carry them on.
struct IndexParams {
    page: u64,
    /// The params as given, for kaminari's links (all of them) and the order links (`_page`).
    page_param: Option<String>,
    order_param: Option<String>,
    direction_param: Option<String>,
    order: Order,
}

impl IndexParams {
    fn read(pairs: &[(String, String)], dashboard: &Dashboard) -> Option<Self> {
        let order_key = format!("{}[order]", dashboard.resource);
        let direction_key = format!("{}[direction]", dashboard.resource);
        let (mut page_param, mut order_param, mut direction_param) = (None, None, None);
        for (key, value) in pairs {
            let slot = if key == "_page" {
                let plain = !value.is_empty()
                    && value.len() <= 6
                    && value.bytes().all(|b| b.is_ascii_digit())
                    && !value.starts_with('0');
                plain.then_some(&mut page_param)?
            } else if *key == order_key {
                dashboard.sortable(value).then_some(&mut order_param)?
            } else if *key == direction_key {
                (value == "asc" || value == "desc").then_some(&mut direction_param)?
            } else {
                return None;
            };
            if slot.is_some() {
                return None;
            }
            *slot = Some(value.clone());
        }
        Some(Self {
            page: page_param.as_deref().map_or(Some(1), |p| p.parse().ok())?,
            order: Order {
                attribute: order_param.clone(),
                descending: direction_param.as_deref() == Some("desc"),
            },
            page_param,
            order_param,
            direction_param,
        })
    }

    /// The table's own order params, as given.
    fn order_pairs(&self, resource: &str) -> Vec<(String, String)> {
        let mut pairs = Vec::new();
        if let Some(order) = &self.order_param {
            pairs.push((format!("{resource}[order]"), order.clone()));
        }
        if let Some(direction) = &self.direction_param {
            pairs.push((format!("{resource}[direction]"), direction.clone()));
        }
        pairs
    }
}

/// How a column is read from its row.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Source {
    Integer,
    Text,
    /// A `json` column shown through `Field::String`: its Ruby `inspect`.
    Json,
    Time,
    /// `user_id`, for `UserDetailField`.
    User,
    /// `resume_id`, for `Field::BelongsTo`.
    Resume,
    /// A count Rust adds (`resume_count`, `cv_generation_count`).
    Count,
}

/// A dashboard's index columns and how to read them.
struct Dashboard {
    table: &'static str,
    /// `resource_name` (`user`).
    resource: &'static str,
    /// `display_resource_name` (`Users`).
    plural: &'static str,
    /// The navigation key of the resource's index (`users`).
    index_path_name: &'static str,
    /// The index route (`/admin` for users: the namespace root is `users#index`).
    index_path: &'static str,
    /// The records' path prefix (`/admin/users`).
    path: &'static str,
    /// `display_resource` before the id (`User`).
    class: &'static str,
    columns: &'static [Column],
    sources: &'static [Source],
}

impl Dashboard {
    /// An attribute Rust orders by: a column of the table (`reorder`) or one `Order#apply`
    /// leaves alone (a method, no association); `user` on résumés orders by `user_id`.
    fn sortable(&self, name: &str) -> bool {
        self.columns.iter().any(|c| c.name == name)
    }

    fn order_sql(&self, order: &Order) -> String {
        let Some(name) = order.attribute.as_deref() else {
            return String::new();
        };
        let (index, _) = self
            .columns
            .iter()
            .enumerate()
            .find(|(_, c)| c.name == name)
            .expect("a sortable column");
        let column = match self.sources[index] {
            Source::Count => return String::new(),
            Source::User => "user_id",
            Source::Resume => "resume_id",
            _ => name,
        };
        let direction = if order.descending { "DESC" } else { "ASC" };
        format!(" ORDER BY \"{}\".\"{column}\" {direction}", self.table)
    }

    /// The select list: the id, then each column read as text.
    fn select(&self) -> String {
        let t = self.table;
        let mut list = vec![format!("\"{t}\".\"id\"::text")];
        for (column, source) in self.columns.iter().zip(self.sources) {
            let name = column.name;
            list.push(match source {
                Source::Integer | Source::Json => format!("\"{t}\".\"{name}\"::text"),
                Source::Text => format!("\"{t}\".\"{name}\"::text"),
                Source::Time => format!("to_char(\"{t}\".\"{name}\", {TIME_FORMAT})"),
                Source::User => format!("\"{t}\".\"user_id\"::text"),
                Source::Resume => format!("\"{t}\".\"resume_id\"::text"),
                Source::Count => "NULL::text".into(),
            });
        }
        list.join(", ")
    }
}

const fn number(name: &'static str, title: &'static str) -> Column {
    column(name, Kind::Number, title, title)
}

const ID: Column = number("id", "Id");
const CREATED_AT: Column = column("created_at", Kind::DateTime, "Created At", "Created at");

static USERS: Dashboard = Dashboard {
    table: "users",
    resource: "user",
    plural: "Users",
    index_path_name: "users",
    index_path: "/admin",
    path: "/admin/users",
    class: "User",
    columns: &[
        ID,
        column("name", Kind::String, "Name", "Name"),
        column("email", Kind::String, "Email", "Email"),
        column("resume_count", Kind::Number, "Resume Count", "Resume count"),
        column(
            "cv_generation_count",
            Kind::Number,
            "Cv Generation Count",
            "Cv generation count",
        ),
    ],
    sources: &[
        Source::Integer,
        Source::Text,
        Source::Text,
        Source::Count,
        Source::Count,
    ],
};

const USER: Column = column("user", Kind::UserDetail, "User", "User");

static RESUMES: Dashboard = Dashboard {
    table: "resumes",
    resource: "resume",
    plural: "Resumes",
    index_path_name: "resumes",
    index_path: "/admin/resumes",
    path: "/admin/resumes",
    class: "Resume",
    columns: &[
        ID,
        USER,
        column(
            "complete_name",
            Kind::String,
            "Complete Name",
            "Complete name",
        ),
        column("email", Kind::String, "Email", "Email"),
        column("title", Kind::String, "Title", "Title"),
        number("ats_score", "Ats Score"),
        CREATED_AT,
    ],
    sources: &[
        Source::Integer,
        Source::User,
        Source::Text,
        Source::Text,
        Source::Text,
        Source::Integer,
        Source::Time,
    ],
};

static CV_GENERATIONS: Dashboard = Dashboard {
    table: "cv_generations",
    resource: "cv_generation",
    plural: "Cv Generations",
    index_path_name: "cv_generations",
    index_path: "/admin/cv_generations",
    path: "/admin/cv_generations",
    class: "CvGeneration",
    columns: &[
        ID,
        USER,
        column("status", Kind::Select, "Status", "Status"),
        column("ai_model", Kind::String, "Ai Model", "Ai model"),
        number("tokens_used", "Tokens Used"),
        CREATED_AT,
    ],
    sources: &[
        Source::Integer,
        Source::User,
        Source::Text,
        Source::Text,
        Source::Integer,
        Source::Time,
    ],
};

static AI_TRANSLATIONS: Dashboard = Dashboard {
    table: "ai_translations",
    resource: "ai_translation",
    plural: "Ai Translations",
    index_path_name: "ai_translations",
    index_path: "/admin/ai_translations",
    path: "/admin/ai_translations",
    class: "AiTranslation",
    columns: &[
        ID,
        column("ai_model", Kind::String, "Ai Model", "Ai model"),
        column("arabic_text", Kind::Text, "Arabic Text", "Arabic text"),
        column("english_text", Kind::Text, "English Text", "English text"),
    ],
    sources: &[Source::Integer, Source::Text, Source::Text, Source::Text],
};

static SKILLS: Dashboard = Dashboard {
    table: "skills",
    resource: "skill",
    plural: "Skills",
    index_path_name: "skills",
    index_path: "/admin/skills",
    path: "/admin/skills",
    class: "Skill",
    columns: &[
        ID,
        column("category", Kind::String, "Category", "Category"),
        column("level", Kind::String, "Level", "Level"),
        column("name", Kind::String, "Name", "Name"),
    ],
    sources: &[Source::Integer, Source::Text, Source::Text, Source::Text],
};

static WORK_EXPERIENCES: Dashboard = Dashboard {
    table: "work_experiences",
    resource: "work_experience",
    plural: "Work Experiences",
    index_path_name: "work_experiences",
    index_path: "/admin/work_experiences",
    path: "/admin/work_experiences",
    class: "WorkExperience",
    columns: &[
        ID,
        column(
            "arabic_description",
            Kind::Text,
            "Arabic Description",
            "Arabic description",
        ),
        column("ats_keywords", Kind::String, "Ats Keywords", "Ats keywords"),
    ],
    sources: &[Source::Integer, Source::Text, Source::Json],
};

static CERTIFICATIONS: Dashboard = Dashboard {
    table: "certifications",
    resource: "certification",
    plural: "Certifications",
    index_path_name: "certifications",
    index_path: "/admin/certifications",
    path: "/admin/certifications",
    class: "Certification",
    columns: &[
        ID,
        column("date", Kind::Text, "Date", "Date"),
        column("name", Kind::String, "Name", "Name"),
        column("organization", Kind::String, "Organization", "Organization"),
    ],
    sources: &[Source::Integer, Source::Text, Source::Text, Source::Text],
};

static EDUCATIONS: Dashboard = Dashboard {
    table: "educations",
    resource: "education",
    plural: "Educations",
    index_path_name: "educations",
    index_path: "/admin/educations",
    path: "/admin/educations",
    class: "Education",
    columns: &[
        ID,
        column("degree", Kind::String, "Degree", "Degree"),
        column("end_date", Kind::Text, "End Date", "End date"),
        column("gpa", Kind::String, "Gpa", "Gpa"),
    ],
    sources: &[Source::Integer, Source::Text, Source::Text, Source::Text],
};

static LANGUAGES: Dashboard = Dashboard {
    table: "languages",
    resource: "language",
    plural: "Languages",
    index_path_name: "languages",
    index_path: "/admin/languages",
    path: "/admin/languages",
    class: "Language",
    columns: &[
        ID,
        column("language", Kind::String, "Language", "Language"),
        column("proficiency", Kind::String, "Proficiency", "Proficiency"),
        column("resume", Kind::BelongsTo, "Resume", "Resume"),
    ],
    sources: &[Source::Integer, Source::Text, Source::Text, Source::Resume],
};

/// A row read as text: the id, then each column (`Dashboard::select`).
type TextRow = Vec<Option<String>>;

impl Admin {
    async fn rows(&self, sql: &str, binds: &[i64]) -> Option<Vec<TextRow>> {
        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql.to_string()));
        for bind in binds {
            query = query.bind(*bind);
        }
        let rows = match query.fetch_all(self.db.pool()).await {
            Ok(rows) => rows,
            Err(e) => {
                eprintln!("front door: admin: {e}");
                return None;
            }
        };
        rows.iter()
            .map(|row| {
                (0..row.len())
                    .map(|i| row.try_get::<Option<String>, _>(i).ok())
                    .collect::<Option<TextRow>>()
            })
            .collect()
    }

    async fn scalar(&self, sql: &str, binds: &[i64]) -> Option<i64> {
        let mut query = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql.to_string()));
        for bind in binds {
            query = query.bind(*bind);
        }
        match query.fetch_one(self.db.pool()).await {
            Ok(n) => Some(n),
            Err(e) => {
                eprintln!("front door: admin: {e}");
                None
            }
        }
    }

    /// `COUNT(*)` of `user_id`s in `table` for each user, in one grouped query.
    async fn counts(&self, table: &str, ids: &[i64]) -> Option<HashMap<i64, i64>> {
        let sql = format!(
            "SELECT \"{table}\".\"user_id\", COUNT(*) FROM \"{table}\" \
             WHERE \"{table}\".\"user_id\" = ANY($1) GROUP BY \"{table}\".\"user_id\""
        );
        match sqlx::query_as::<_, (i64, i64)>(sqlx::AssertSqlSafe(sql))
            .bind(ids)
            .fetch_all(self.db.pool())
            .await
        {
            Ok(rows) => Some(rows.into_iter().collect()),
            Err(e) => {
                eprintln!("front door: admin: {e}");
                None
            }
        }
    }

    /// The users the rows' `user_id`s name: id, name and email.
    async fn users(&self, ids: &[i64]) -> Option<HashMap<i64, (Option<String>, String)>> {
        if ids.is_empty() {
            return Some(HashMap::new());
        }
        match sqlx::query_as::<_, (i64, Option<String>, String)>(
            "SELECT \"users\".\"id\", \"users\".\"name\", \"users\".\"email\" FROM \"users\" \
             WHERE \"users\".\"id\" = ANY($1)",
        )
        .bind(ids)
        .fetch_all(self.db.pool())
        .await
        {
            Ok(rows) => Some(
                rows.into_iter()
                    .map(|(id, name, email)| (id, (name, email)))
                    .collect(),
            ),
            Err(e) => {
                eprintln!("front door: admin: {e}");
                None
            }
        }
    }

    /// Text rows as the table's rows: the counts and users looked up, JSON inspected.
    async fn table_rows(&self, dashboard: &Dashboard, rows: Vec<TextRow>) -> Option<Vec<Row>> {
        let ids: Vec<i64> = rows
            .iter()
            .map(|row| row[0].as_deref()?.parse().ok())
            .collect::<Option<_>>()?;
        let mut user_ids = Vec::new();
        for row in &rows {
            for (source, value) in dashboard.sources.iter().zip(&row[1..]) {
                if *source == Source::User
                    && let Some(id) = value
                {
                    user_ids.push(id.parse::<i64>().ok()?);
                }
            }
        }
        let users = self.users(&user_ids).await?;
        let mut counts = Vec::new();
        for (column, source) in dashboard.columns.iter().zip(dashboard.sources) {
            if *source == Source::Count {
                let table = match column.name {
                    "resume_count" => "resumes",
                    _ => "cv_generations",
                };
                counts.push(self.counts(table, &ids).await?);
            }
        }
        let mut out = Vec::with_capacity(rows.len());
        for (id, row) in ids.into_iter().zip(rows) {
            let mut values = Vec::with_capacity(dashboard.columns.len());
            let mut count_index = 0;
            let columns = dashboard.columns.iter().zip(dashboard.sources);
            for ((column, source), value) in columns.zip(row.into_iter().skip(1)) {
                values.push(match source {
                    Source::Text if column.kind == Kind::Select => Value::Plain(value),
                    Source::Integer => Value::Integer(match value {
                        Some(text) => Some(integer(&text)?),
                        None => None,
                    }),
                    Source::Text => Value::Text(value),
                    Source::Json => Value::Text(match value {
                        Some(text) => Some(ruby_inspect_json(&text)?),
                        None => None,
                    }),
                    Source::Time => Value::DateTime(value),
                    Source::User => Value::User(match value {
                        Some(text) => {
                            let user_id: i64 = text.parse().ok()?;
                            users
                                .get(&user_id)
                                .map(|(name, email)| (user_id, name.clone(), email.clone()))
                        }
                        None => None,
                    }),
                    Source::Resume => Value::BelongsTo(match value {
                        Some(text) => {
                            let resume_id: i64 = text.parse().ok()?;
                            Some((
                                format!("/admin/resumes/{resume_id}"),
                                format!("Resume #{resume_id}"),
                            ))
                        }
                        None => None,
                    }),
                    Source::Count => {
                        let n = counts[count_index].get(&id).copied().unwrap_or(0);
                        count_index += 1;
                        Value::Integer(Some(n))
                    }
                });
            }
            out.push(Row {
                path: format!("{}/{id}", dashboard.path),
                values,
            });
        }
        Some(out)
    }

    /// `index`: the page of records in the order asked, with the header and kaminari's links.
    async fn index(
        &self,
        visit: &Visit,
        dashboard: &Dashboard,
        params: &IndexParams,
    ) -> Option<String> {
        let t = dashboard.table;
        let offset = (params.page - 1) * PER_PAGE;
        let sql = format!(
            "SELECT {} FROM \"{t}\"{} LIMIT {PER_PAGE} OFFSET {offset}",
            dashboard.select(),
            dashboard.order_sql(&params.order)
        );
        let rows = self.rows(&sql, &[]).await?;
        let rows = self.table_rows(dashboard, rows).await?;
        let total = self
            .scalar(&format!("SELECT COUNT(*) FROM \"{t}\""), &[])
            .await?;
        let total_pages = u64::try_from(total).ok()?.div_ceil(PER_PAGE);
        let resource = dashboard.resource;
        // `sanitized_order_params`: `_page` and the table's params, which the link replaces.
        let link_params: Vec<(String, String)> = params
            .page_param
            .iter()
            .map(|page| ("_page".to_string(), page.clone()))
            .collect();
        let table = Table {
            resource,
            field_name: resource,
            title: "page-title",
            columns: dashboard.columns,
            order: &params.order,
            link_path: dashboard.index_path,
            link_params: &link_params,
            rows: &rows,
        }
        .render(&|path| visit.form_token(path, "delete"))?;
        let order_pairs = params.order_pairs(resource);
        let pagination = page::paginate(params.page, total_pages, &|n| {
            let mut pairs = order_pairs.clone();
            if n > 1 {
                pairs.push(("_page".into(), n.to_string()));
            }
            page::url(dashboard.index_path, &pairs)
        });
        let pagination = if pagination.is_empty() {
            String::new()
        } else {
            pagination
        };
        let header = page::index_header(
            dashboard.plural,
            &dashboard.class.to_ascii_lowercase(),
            &format!("{}/new", dashboard.path),
            &page::url(dashboard.index_path, &order_pairs),
        );
        Some(page::index_main(&header, &table, &pagination))
    }

    /// A `Field::HasMany` on `owner`'s show page: its first page (5 rows, no order) from `from`
    /// (the association's `FROM ... WHERE`, `$1` the owner's id), with kaminari's links past 5.
    async fn has_many(
        &self,
        visit: &Visit,
        owner_path: &str,
        owner_id: i64,
        field: &str,
        dashboard: &Dashboard,
        from: &str,
    ) -> Option<String> {
        let total = self
            .scalar(&format!("SELECT COUNT(*) {from}"), &[owner_id])
            .await?;
        if total == 0 {
            return Some(page::has_many_show(None, None));
        }
        let sql = format!(
            "SELECT {} {from} LIMIT {HAS_MANY_LIMIT} OFFSET 0",
            dashboard.select()
        );
        let rows = self.rows(&sql, &[owner_id]).await?;
        let rows = self.table_rows(dashboard, rows).await?;
        let link_params = vec![("id".to_string(), owner_id.to_string())];
        let order = Order::default();
        let table = Table {
            resource: dashboard.resource,
            field_name: field,
            title: field,
            columns: dashboard.columns,
            order: &order,
            link_path: owner_path,
            link_params: &link_params,
            rows: &rows,
        }
        .render(&|path| visit.form_token(path, "delete"))?;
        let total = u64::try_from(total).ok()?;
        let pagination = (total > HAS_MANY_LIMIT).then(|| {
            page::paginate(1, total.div_ceil(HAS_MANY_LIMIT), &|n| {
                // kaminari sets `<field>[page]` to nil for page 1, which `to_query` keeps.
                let value = if n > 1 { n.to_string() } else { String::new() };
                page::url(owner_path, &[(format!("{field}[page]"), value)])
            })
        });
        Some(page::has_many_show(Some(&table), pagination.as_deref()))
    }

    /// `/admin/users/:id`.
    async fn user_show(&self, visit: &Visit, id: i64) -> Result<Option<String>, NotFound> {
        let sql = format!(
            "SELECT \"users\".\"name\"::text, \"users\".\"email\"::text, \
             to_char(\"users\".\"created_at\", {TIME_FORMAT}), to_char(\"users\".\"updated_at\", {TIME_FORMAT}) \
             FROM \"users\" WHERE \"users\".\"id\" = $1 LIMIT 1"
        );
        let Some(rows) = self.rows(&sql, &[id]).await else {
            return Ok(None);
        };
        let Some(row) = rows.into_iter().next() else {
            return Err(NotFound);
        };
        Ok(self.user_show_page(visit, id, row).await)
    }

    async fn user_show_page(&self, visit: &Visit, id: i64, row: TextRow) -> Option<String> {
        let path = format!("/admin/users/{id}");
        let mut row = row.into_iter();
        let (name, email, created_at, updated_at) =
            (row.next()?, row.next()?, row.next()?, row.next()?);
        let mut attributes = String::new();
        let simple = [
            (ID, Value::Integer(Some(id))),
            (
                column("name", Kind::String, "Name", "Name"),
                Value::Text(name),
            ),
            (
                column("email", Kind::String, "Email", "Email"),
                Value::Text(email),
            ),
            (CREATED_AT, Value::DateTime(created_at)),
            (
                column("updated_at", Kind::DateTime, "Updated At", "Updated at"),
                Value::DateTime(updated_at),
            ),
        ];
        for (column, value) in &simple {
            attributes.push_str(&page::show_attribute(
                column,
                &page::show_field(column.kind, value),
            ));
        }
        let through = |table: &str| {
            format!(
                "FROM \"{table}\" INNER JOIN \"resumes\" ON \"{table}\".\"resume_id\" = \"resumes\".\"id\" \
                 WHERE \"resumes\".\"user_id\" = $1"
            )
        };
        let own = |table: &str| format!("FROM \"{table}\" WHERE \"{table}\".\"user_id\" = $1");
        let associations: [(&str, &str, &Dashboard, String); 5] = [
            ("resumes", "Resumes", &RESUMES, own("resumes")),
            (
                "cv_generations",
                "Cv generations",
                &CV_GENERATIONS,
                own("cv_generations"),
            ),
            (
                "ai_translations",
                "Ai translations",
                &AI_TRANSLATIONS,
                own("ai_translations"),
            ),
            ("skills", "Skills", &SKILLS, through("skills")),
            (
                "work_experiences",
                "Work experiences",
                &WORK_EXPERIENCES,
                through("work_experiences"),
            ),
        ];
        for (field, label, dashboard, from) in &associations {
            let shown = self
                .has_many(visit, &path, id, field, dashboard, from)
                .await?;
            let column = Column {
                name: field,
                kind: Kind::HasMany,
                title: label,
                label,
            };
            attributes.push_str(&page::show_attribute(&column, &shown));
        }
        let destroy = page::destroy_button(&path, "button button--danger", &|path| {
            visit.form_token(path, "delete")
        })?;
        Some(page::show_main(
            &format!("Show User #{id}"),
            &path,
            &destroy,
            &attributes,
        ))
    }

    /// `/admin/resumes/:id`.
    async fn resume_show(&self, visit: &Visit, id: i64) -> Result<Option<String>, NotFound> {
        let text = [
            "ats_keywords",
            "ats_score",
            "city",
            "complete_name",
            "country",
            "email",
            "phone_number",
            "professional_summary",
            "professional_summary_english",
            "summary",
            "target_position",
            "title",
            "user_id",
        ];
        let mut list: Vec<String> = text
            .iter()
            .map(|name| format!("\"resumes\".\"{name}\"::text"))
            .collect();
        list.push(format!(
            "to_char(\"resumes\".\"created_at\", {TIME_FORMAT})"
        ));
        list.push(format!(
            "to_char(\"resumes\".\"updated_at\", {TIME_FORMAT})"
        ));
        let sql = format!(
            "SELECT {} FROM \"resumes\" WHERE \"resumes\".\"id\" = $1 LIMIT 1",
            list.join(", ")
        );
        let Some(rows) = self.rows(&sql, &[id]).await else {
            return Ok(None);
        };
        let Some(row) = rows.into_iter().next() else {
            return Err(NotFound);
        };
        Ok(self.resume_show_page(visit, id, row).await)
    }

    async fn resume_show_page(&self, visit: &Visit, id: i64, row: TextRow) -> Option<String> {
        let path = format!("/admin/resumes/{id}");
        let get = |i: usize| row.get(i).cloned().flatten();
        let ats_keywords = match get(0) {
            Some(text) => Some(ruby_inspect_json(&text)?),
            None => None,
        };
        let ats_score = match get(1) {
            Some(text) => Some(integer(&text)?),
            None => None,
        };
        let user = match get(12) {
            Some(text) => {
                let user_id: i64 = text.parse().ok()?;
                let users = self.users(&[user_id]).await?;
                users
                    .get(&user_id)
                    .map(|(name, email)| (user_id, name.clone(), email.clone()))
            }
            None => None,
        };
        let own = |table: &str| format!("FROM \"{table}\" WHERE \"{table}\".\"resume_id\" = $1");
        let string =
            |name: &'static str, label: &'static str| column(name, Kind::String, label, label);
        let text = |name: &'static str, label: &'static str| column(name, Kind::Text, label, label);
        enum Attr {
            Plain(Column, Value),
            Many(&'static str, &'static str, &'static Dashboard),
        }
        let attrs = [
            Attr::Plain(ID, Value::Integer(Some(id))),
            Attr::Many("ai_translations", "Ai translations", &AI_TRANSLATIONS),
            Attr::Plain(
                string("ats_keywords", "Ats keywords"),
                Value::Text(ats_keywords),
            ),
            Attr::Plain(number("ats_score", "Ats score"), Value::Integer(ats_score)),
            Attr::Many("certifications", "Certifications", &CERTIFICATIONS),
            Attr::Plain(string("city", "City"), Value::Text(get(2))),
            Attr::Plain(
                string("complete_name", "Complete name"),
                Value::Text(get(3)),
            ),
            Attr::Plain(string("country", "Country"), Value::Text(get(4))),
            Attr::Many("cv_generations", "Cv generations", &CV_GENERATIONS),
            Attr::Many("educations", "Educations", &EDUCATIONS),
            Attr::Plain(string("email", "Email"), Value::Text(get(5))),
            Attr::Many("languages", "Languages", &LANGUAGES),
            Attr::Plain(string("phone_number", "Phone number"), Value::Text(get(6))),
            Attr::Plain(
                text("professional_summary", "Professional summary"),
                Value::Text(get(7)),
            ),
            Attr::Plain(
                text(
                    "professional_summary_english",
                    "Professional summary english",
                ),
                Value::Text(get(8)),
            ),
            Attr::Many("skills", "Skills", &SKILLS),
            Attr::Plain(text("summary", "Summary"), Value::Text(get(9))),
            Attr::Plain(
                string("target_position", "Target position"),
                Value::Text(get(10)),
            ),
            Attr::Plain(string("title", "Title"), Value::Text(get(11))),
            Attr::Plain(USER, Value::User(user)),
            Attr::Many("work_experiences", "Work experiences", &WORK_EXPERIENCES),
            Attr::Plain(CREATED_AT, Value::DateTime(get(13))),
            Attr::Plain(
                column("updated_at", Kind::DateTime, "Updated At", "Updated at"),
                Value::DateTime(get(14)),
            ),
        ];
        let mut attributes = String::new();
        for attr in attrs {
            match attr {
                Attr::Plain(column, value) => attributes.push_str(&page::show_attribute(
                    &column,
                    &page::show_field(column.kind, &value),
                )),
                Attr::Many(field, label, dashboard) => {
                    let shown = self
                        .has_many(visit, &path, id, field, dashboard, &own(dashboard.table))
                        .await?;
                    let column = Column {
                        name: field,
                        kind: Kind::HasMany,
                        title: label,
                        label,
                    };
                    attributes.push_str(&page::show_attribute(&column, &shown));
                }
            }
        }
        let destroy = page::destroy_button(&path, "button button--danger", &|path| {
            visit.form_token(path, "delete")
        })?;
        Some(page::show_main(
            &format!("Show Resume #{id}"),
            &path,
            &destroy,
            &attributes,
        ))
    }
}

/// An integer column as `Field::Number` prints it (`format("%.0f", n)`): exact up to 2**53.
fn integer(text: &str) -> Option<i64> {
    let n: i64 = text.parse().ok()?;
    (n.unsigned_abs() <= 1 << 53).then_some(n)
}

/// A `json` column's value as ERB prints it (`to_s`): `JSON.parse` of its text, then Ruby 3.3's
/// `inspect` for an array or hash, the string itself, `to_s` of a number. `None` for what Rust
/// might print otherwise: a float Ruby would print in exponent form, a string with characters
/// `inspect` escapes in ways not ported (control characters other than `\n\t\r`, non-ASCII that
/// is not a letter, digit or mark).
pub fn ruby_inspect_json(text: &str) -> Option<String> {
    let value: Json = serde_json::from_str(text).ok()?;
    match &value {
        Json::String(s) => Some(s.clone()),
        Json::Null => Some(String::new()),
        _ => inspect(&value),
    }
}

fn inspect(value: &Json) -> Option<String> {
    Some(match value {
        Json::Null => "nil".into(),
        Json::Bool(b) => b.to_string(),
        Json::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else {
                ruby_float(n.as_f64()?)?
            }
        }
        Json::String(s) => inspect_string(s)?,
        Json::Array(items) => {
            let parts: Option<Vec<String>> = items.iter().map(inspect).collect();
            format!("[{}]", parts?.join(", "))
        }
        Json::Object(map) => {
            let parts: Option<Vec<String>> = map
                .iter()
                .map(|(k, v)| Some(format!("{}=>{}", inspect_string(k)?, inspect(v)?)))
                .collect();
            format!("{{{}}}", parts?.join(", "))
        }
    })
}

/// `String#inspect` of a UTF-8 string, for the characters Rust is sure of.
fn inspect_string(s: &str) -> Option<String> {
    let mut out = String::from("\"");
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '#' => {
                if matches!(chars.peek(), Some('{' | '$' | '@')) {
                    out.push_str("\\#");
                } else {
                    out.push('#');
                }
            }
            c if c.is_ascii_graphic() || c == ' ' => out.push(c),
            c if !c.is_ascii() && c.is_alphanumeric() => out.push(c),
            _ => return None,
        }
    }
    out.push('"');
    Some(out)
}

/// `Float#to_s`: the shortest round-trip digits, `.0` when whole; `None` where Ruby switches to
/// exponent form (below 1e-4 or from 1e16) and for what is not finite.
pub fn ruby_float(x: f64) -> Option<String> {
    if !x.is_finite() {
        return None;
    }
    let magnitude = x.abs();
    if magnitude != 0.0 && !(1e-4..1e16).contains(&magnitude) {
        return None;
    }
    let text = format!("{x}");
    Some(if text.contains('.') {
        text
    } else {
        format!("{text}.0")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credentials() -> Credentials {
        Credentials::from_env(|name| match name {
            "ADMIN_USERNAME" => Some("rust-admin".into()),
            "ADMIN_PASSWORD" => Some("rust-record-admin".into()),
            _ => None,
        })
        .expect("credentials")
    }

    fn auth(value: &str) -> Auth {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(value).expect("a value"),
        );
        authorize(&credentials(), &headers)
    }

    fn basic(text: &str) -> String {
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(text)
        )
    }

    #[test]
    fn checks_basic_auth_as_rails_does() {
        assert_eq!(authorize(&credentials(), &HeaderMap::new()), Auth::Denied);
        assert_eq!(auth(&basic("rust-admin:rust-record-admin")), Auth::Granted);
        assert_eq!(
            auth(&basic("rust-admin:rust-record-admin").replace("Basic", "bAsIc")),
            Auth::Granted
        );
        assert_eq!(auth(&basic("rust-admin:wrong")), Auth::Denied);
        assert_eq!(auth(&basic("admin:rust-record-admin")), Auth::Denied);
        assert_eq!(auth(&basic("rust-admin:rust-record-admin:")), Auth::Denied);
        assert_eq!(auth("Bearer rust-record-admin"), Auth::Denied);
        assert_eq!(auth(&basic("rust-admin")), Auth::Unsure);
        assert_eq!(auth("Basic"), Auth::Unsure);
        assert_eq!(auth("Basic  abc"), Auth::Unsure);
        assert_eq!(auth("Basic not*base64"), Auth::Unsure);
        assert!(Credentials::from_env(|_| None).is_err());
    }

    #[test]
    fn routes_plain_ids_only() {
        assert_eq!(route("/admin"), Some((Pages::Users, None)));
        assert_eq!(route("/admin/users/12"), Some((Pages::Users, Some(12))));
        assert_eq!(route("/admin/resumes/7"), Some((Pages::Resumes, Some(7))));
        assert_eq!(route("/admin/users/12abc"), None);
        assert_eq!(route("/admin/users/new"), None);
        assert_eq!(route("/admin/users/012"), None);
        assert_eq!(route("/admin/health"), Some((Pages::Health, None)));
    }

    #[test]
    fn reads_index_params_or_leaves_them_to_rails() {
        let read =
            |query: &str| IndexParams::read(&parse_query(Some(query)).expect("a query"), &USERS);
        let params = read("_page=2&user%5Border%5D=name&user[direction]=desc").expect("params");
        assert_eq!(params.page, 2);
        assert!(params.order.descending);
        assert_eq!(
            USERS.order_sql(&params.order),
            " ORDER BY \"users\".\"name\" DESC"
        );
        assert_eq!(
            USERS.order_sql(&read("user%5Border%5D=resume_count").expect("params").order),
            ""
        );
        assert!(read("search=x").is_none());
        assert!(read("per_page=5").is_none());
        assert!(read("_page=0").is_none());
        assert!(read("_page=two").is_none());
        assert!(read("_page=1&_page=2").is_none());
        assert!(read("user%5Border%5D=created_at").is_none());
        assert!(read("user%5Bdirection%5D=up").is_none());
        assert_eq!(
            RESUMES.order_sql(&Order {
                attribute: Some("user".into()),
                descending: false
            }),
            " ORDER BY \"resumes\".\"user_id\" ASC"
        );
    }

    #[test]
    fn inspects_json_as_ruby() {
        assert_eq!(
            ruby_inspect_json(
                r#"[ "rails",  "<rust> & co", {"z": 1, "a": null, "z": [2, true]}, "é\/" ]"#
            )
            .as_deref(),
            Some(r#"["rails", "<rust> & co", {"z"=>[2, true], "a"=>nil}, "é/"]"#)
        );
        assert_eq!(
            ruby_inspect_json(r#"{"score": 0.5}"#).as_deref(),
            Some(r#"{"score"=>0.5}"#)
        );
        assert_eq!(
            ruby_inspect_json(r#"{"n": 1.0}"#).as_deref(),
            Some(r#"{"n"=>1.0}"#)
        );
        assert_eq!(
            ruby_inspect_json(r##"["#{x}"]"##).as_deref(),
            Some(r##"["\#{x}"]"##)
        );
        assert_eq!(ruby_inspect_json(r#""plain""#).as_deref(), Some("plain"));
        assert_eq!(ruby_inspect_json("null").as_deref(), Some(""));
        assert_eq!(ruby_inspect_json(r#"[1e20]"#), None);
        assert_eq!(ruby_inspect_json(r#"["\u0001"]"#), None);
    }
}
