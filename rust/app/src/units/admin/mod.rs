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
//! With no Rails behind the front door Rust also answers what Rails would
//! for: credentials with no `:` (the whole text is the name, the password `""`), an index's
//! `per_page`, the users' `search`, a `_page` that is not a number (kaminari's `to_i`), an order by
//! a column the index does not list, a JSON index (PublicExceptions' 500: no JSON template), and a
//! user's page at an id `find` casts (`12abc`) or with its tables' `<field>[page]`.
//!
//! With no Rails at all, every `/admin` path checks Basic auth first (401 for any credentials Rust
//! does not grant, also on a path no route takes), then an unknown route, `POST /admin`, a write
//! to a read-only page or a format is Rails' 404 page; any query is read as Rack, Administrate
//! and kaminari read it (`_page=-1` is the first page, an unknown key ignored), and a page Rust
//! cannot render is the 500 page.
//!
//! Rows are read with the queries Administrate runs, minus its N+1: the users list counts résumés
//! and CV generations for the whole page in one grouped query each (Rails runs two counts per
//! user), and the résumés list reads its users in one query.

pub mod crud;
pub mod email_load_test;
pub mod health;
pub mod page;
pub mod regenerate_pdfs;
pub mod sidekiq;
pub mod write;

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use axum::body::Body;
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

/// The unit's name in the front door's log (`<name> off: <why>` when it cannot load).
pub const USERS_SWITCH: &str = "RUST_ANYTHING_UNIT_ADMIN_USERS";
/// The unit's name in the front door's log (`<name> off: <why>` when it cannot load).
pub const RESUMES_SWITCH: &str = "RUST_ANYTHING_UNIT_ADMIN_RESUMES";
/// The unit's name in the front door's log (`<name> off: <why>` when it cannot load).
pub const HEALTH_SWITCH: &str = "RUST_ANYTHING_UNIT_ADMIN_HEALTH";
/// The names of the other resources' read pages and forms (index, show, new, edit).
pub const CV_GENERATIONS_SWITCH: &str = "RUST_ANYTHING_UNIT_ADMIN_CV_GENERATIONS";
pub const AI_TRANSLATIONS_SWITCH: &str = "RUST_ANYTHING_UNIT_ADMIN_AI_TRANSLATIONS";
pub const SKILLS_SWITCH: &str = "RUST_ANYTHING_UNIT_ADMIN_SKILLS";
pub const WORK_EXPERIENCES_SWITCH: &str = "RUST_ANYTHING_UNIT_ADMIN_WORK_EXPERIENCES";
pub const CERTIFICATIONS_SWITCH: &str = "RUST_ANYTHING_UNIT_ADMIN_CERTIFICATIONS";
pub const EDUCATIONS_SWITCH: &str = "RUST_ANYTHING_UNIT_ADMIN_EDUCATIONS";
pub const LANGUAGES_SWITCH: &str = "RUST_ANYTHING_UNIT_ADMIN_LANGUAGES";
/// The unit's name in the front door's log (`<name> off: <why>` when it cannot load).
pub const WRITES_SWITCH: &str = "RUST_ANYTHING_UNIT_ADMIN_WRITES";
/// The unit's name in the front door's log (`<name> off: <why>` when it cannot load).
pub const EMAIL_LOAD_TEST_SWITCH: &str = "RUST_ANYTHING_UNIT_ADMIN_EMAIL_LOAD_TEST";
/// The unit's name in the front door's log (`<name> off: <why>` when it cannot load).
pub const SIDEKIQ_SWITCH: &str = "RUST_ANYTHING_UNIT_ADMIN_SIDEKIQ";
/// `POST /admin/cv_generations/regenerate_all_pdfs`: every completed generation's PDF redrawn.
pub const REGENERATE_PDFS_SWITCH: &str = "RUST_ANYTHING_UNIT_ADMIN_REGENERATE_PDFS";

/// Every admin part, each named as its own unit.
pub const SWITCHES: [&str; 14] = [
    USERS_SWITCH,
    RESUMES_SWITCH,
    HEALTH_SWITCH,
    CV_GENERATIONS_SWITCH,
    AI_TRANSLATIONS_SWITCH,
    SKILLS_SWITCH,
    WORK_EXPERIENCES_SWITCH,
    CERTIFICATIONS_SWITCH,
    EDUCATIONS_SWITCH,
    LANGUAGES_SWITCH,
    WRITES_SWITCH,
    EMAIL_LOAD_TEST_SWITCH,
    SIDEKIQ_SWITCH,
    REGENERATE_PDFS_SWITCH,
];

/// The paths the admin units take; `serve` sorts them out and sends the rest to Rails.
pub const PATHS: [&str; 4] = ["/admin", "/admin/{*rest}", "/sidekiq", "/sidekiq/{*rest}"];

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
    // `split(":", 2)`: with no colon the whole text is the name and the password is nil, which
    // `to_s` compares as "".
    let (name, password) = match decoded.iter().position(|&b| b == b':') {
        Some(colon) => (&decoded[..colon], &decoded[colon + 1..]),
        None => (&decoded[..], &b""[..]),
    };
    if credentials.matches(name, password) {
        Auth::Granted
    } else {
        Auth::Denied
    }
}

/// Everything the admin units load at start.
pub struct Admin {
    site: Arc<Site>,
    db: PgUsers,
    writer: sqlx::PgPool,
    credentials: Credentials,
    rails: Rails,
    stylesheet: String,
    javascript: String,
    stylesheet_link: String,
    not_found: html::NotFoundPages,
    pub(crate) redis: Option<health::RedisConfig>,
    /// The parts on (Rust answers their routes): all of them (`SWITCHES`).
    on: Vec<&'static str>,
    pub(crate) email_load_test: Option<email_load_test::Page>,
    redraw: Option<regenerate_pdfs::Redraw>,
}

impl Admin {
    pub fn load(
        root: &Path,
        site: Arc<Site>,
        db: PgUsers,
        writer: sqlx::PgPool,
        on: Vec<&'static str>,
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
        let not_found = html::NotFoundPages::load(root)?;
        let email_load_test = if on.contains(&EMAIL_LOAD_TEST_SWITCH) {
            match email_load_test::Page::load(&manifest, &var) {
                Ok(page) => Some(page),
                Err(why) => {
                    eprintln!("front door: {EMAIL_LOAD_TEST_SWITCH} off: {why}");
                    None
                }
            }
        } else {
            None
        };
        let redraw = if on.contains(&REGENERATE_PDFS_SWITCH) {
            match regenerate_pdfs::Redraw::load(root, &site) {
                Ok(redraw) => Some(redraw),
                Err(why) => {
                    eprintln!("front door: {REGENERATE_PDFS_SWITCH} off: {why}");
                    None
                }
            }
        } else {
            None
        };
        Ok(Self {
            stylesheet_link: format!("<{stylesheet}>; rel=preload; as=style; nopush"),
            site,
            db,
            writer,
            credentials: Credentials::from_env(&var)?,
            rails: Rails::with_env(&var)?,
            stylesheet,
            javascript,
            not_found,
            redis: health::RedisConfig::from_env(&var),
            on,
            email_load_test,
            redraw,
        })
    }

    fn is_on(&self, switch: &str) -> bool {
        self.on.contains(&switch)
            && match switch {
                EMAIL_LOAD_TEST_SWITCH => self.email_load_test.is_some(),
                REGENERATE_PDFS_SWITCH => self.redraw.is_some(),
                _ => true,
            }
    }

    /// `request_http_basic_authentication`: 401, `WWW-Authenticate`, the fixed body, no session.
    fn denied(&self, req: &Request, started: Instant) -> Response {
        let mut response = Response::new(if req.method() == Method::HEAD {
            Body::empty()
        } else {
            Body::from("HTTP Basic: Access denied.\n")
        });
        *response.status_mut() = StatusCode::UNAUTHORIZED;
        let request_id = headers::request_id(req.headers())
            .or_else(|| HeaderValue::from_str(&uuid::Uuid::new_v4().to_string()).ok())
            .unwrap_or(HeaderValue::from_static("-"));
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
        response
    }

    fn layout(
        &self,
        visit: &Visit,
        root_url: &str,
        active: &str,
        title: &str,
        flash: &[(String, String)],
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
                flash,
            },
            main,
        ))
    }

    fn respond(&self, visit: Visit, body: String) -> Option<Response> {
        visit.respond_with_links(&self.site, body, self.stylesheet_link.clone())
    }
}

/// `name` under the Rails root, read once into `cell` (`None` when it cannot be read).
fn public_file(
    cell: &'static std::sync::OnceLock<Option<axum::body::Bytes>>,
    name: &str,
) -> Option<&'static axum::body::Bytes> {
    cell.get_or_init(|| {
        std::fs::read(Path::new(crate::original::ROOT).join(name))
            .map_err(|e| eprintln!("front door: admin: {name}: {e}"))
            .ok()
            .map(axum::body::Bytes::from)
    })
    .as_ref()
}

/// An admin route.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Route {
    Health,
    Index(&'static crud::Resource),
    New(&'static crud::Resource),
    Show(&'static crud::Resource, i64),
    Edit(&'static crud::Resource, i64),
    /// `/admin/email_load_test` and its actions (`""` for the index).
    EmailLoadTest(&'static str),
    Sidekiq,
    /// `POST /admin/cv_generations/regenerate_all_pdfs` (a GET is `show` with that id: Rails).
    RegeneratePdfs,
}

impl PartialEq for crud::Resource {
    fn eq(&self, other: &Self) -> bool {
        self.route == other.route
    }
}
impl Eq for crud::Resource {}
impl std::fmt::Debug for crud::Resource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.route)
    }
}

/// A plain id: digits, no leading zero (`12abc` is record 12 to `find`: Rails answers it).
fn plain_id(text: &str) -> Option<i64> {
    let plain = !text.is_empty()
        && text.len() <= 18
        && text.bytes().all(|b| b.is_ascii_digit())
        && !text.starts_with('0');
    if plain { text.parse().ok() } else { None }
}

/// A show page's id: `plain_id`, and for a user also what `find` casts any other segment to
/// (`12abc` is user 12).
fn show_id(resource: &crud::Resource, segment: &str) -> Option<i64> {
    if resource.route == "users" {
        crate::units::resume_show::record_id(segment)
    } else {
        plain_id(segment)
    }
}

/// The has-many tables of a user's show page, in its order.
const USER_HAS_MANY: [&str; 5] = [
    "resumes",
    "cv_generations",
    "ai_translations",
    "skills",
    "work_experiences",
];

/// Which route a path is; `None` for one Rails reads otherwise (an id like `12abc`, a format).
pub fn route(path: &str) -> Option<Route> {
    if path == "/admin" {
        return Some(Route::Index(&crud::USERS));
    }
    if path == "/sidekiq" || path.starts_with("/sidekiq/") {
        return Some(Route::Sidekiq);
    }
    let rest = path.strip_prefix("/admin/")?;
    if rest == "health" {
        return Some(Route::Health);
    }
    if rest == "cv_generations/regenerate_all_pdfs" {
        return Some(Route::RegeneratePdfs);
    }
    if let Some(action) = rest.strip_prefix("email_load_test") {
        return match action {
            "" => Some(Route::EmailLoadTest("")),
            "/start_test" => Some(Route::EmailLoadTest("start_test")),
            "/stop_test" => Some(Route::EmailLoadTest("stop_test")),
            "/cleanup" => Some(Route::EmailLoadTest("cleanup")),
            "/monitor" => Some(Route::EmailLoadTest("monitor")),
            "/monitor.json" => Some(Route::EmailLoadTest("monitor.json")),
            "/results" => Some(Route::EmailLoadTest("results")),
            "/results.json" => Some(Route::EmailLoadTest("results.json")),
            _ => None,
        };
    }
    // A format (`/admin/users/12.json`): Administrate renders HTML only.
    if rest.contains('.') {
        return None;
    }
    let mut parts = rest.split('/');
    let resource = crud::by_route(parts.next()?)?;
    let route = match (parts.next(), parts.next()) {
        (None, _) => Route::Index(resource),
        (Some("new"), None) => Route::New(resource),
        (Some(id), None) => Route::Show(resource, show_id(resource, id)?),
        (Some(id), Some("edit")) => Route::Edit(resource, plain_id(id)?),
        _ => return None,
    };
    if parts.next().is_some() {
        return None;
    }
    Some(route)
}

/// The switch a request to `route` falls under.
fn switch_for(route: Route, read: bool) -> &'static str {
    let resource = match route {
        Route::Health => return HEALTH_SWITCH,
        Route::EmailLoadTest(_) => return EMAIL_LOAD_TEST_SWITCH,
        Route::Sidekiq => return SIDEKIQ_SWITCH,
        Route::RegeneratePdfs => return REGENERATE_PDFS_SWITCH,
        Route::Index(r) | Route::Show(r, _) if !read => {
            let _ = r;
            return WRITES_SWITCH;
        }
        Route::Index(r) | Route::New(r) | Route::Show(r, _) | Route::Edit(r, _) => r,
    };
    match resource.route {
        "users" => USERS_SWITCH,
        "resumes" => RESUMES_SWITCH,
        "cv_generations" => CV_GENERATIONS_SWITCH,
        "ai_translations" => AI_TRANSLATIONS_SWITCH,
        "skills" => SKILLS_SWITCH,
        "work_experiences" => WORK_EXPERIENCES_SWITCH,
        "certifications" => CERTIFICATIONS_SWITCH,
        "educations" => EDUCATIONS_SWITCH,
        _ => LANGUAGES_SWITCH,
    }
}

/// Where an admin request goes before any unit reads it.
#[derive(Debug, PartialEq, Eq)]
enum Door {
    /// Rails' 401: no credentials Rust grants.
    Denied,
    /// Rails' routing 404.
    NotFound,
    Open(Route),
}

/// `http_basic_authenticate_with` runs before anything else under `/admin`, also for a path no
/// route takes (Administrate's routes sit inside the authenticated namespace). Credentials Rust is
/// not sure Rails would read are refused too: with no Rails, 401 is the safe answer. Then an
/// unknown route (an unknown resource, a format such as `.json`, an id `find` would not take),
/// `POST /admin` (the root takes GET only) or a write to a page that only reads is the 404.
/// `/sidekiq` checks its own credentials.
fn door(credentials: &Credentials, headers: &HeaderMap, path: &str, method: &Method) -> Door {
    let sidekiq = path == "/sidekiq" || path.starts_with("/sidekiq/");
    if !sidekiq && authorize(credentials, headers) != Auth::Granted {
        return Door::Denied;
    }
    match routed(path, method) {
        Some(route) => Door::Open(route),
        None => Door::NotFound,
    }
}

/// The route Rails has for `method` on `path`: `None` for its routing 404.
fn routed(path: &str, method: &Method) -> Option<Route> {
    let route = route(path)?;
    let read = *method == Method::GET || *method == Method::HEAD;
    match route {
        Route::Sidekiq | Route::RegeneratePdfs | Route::EmailLoadTest(_) => Some(route),
        _ if read => Some(route),
        Route::Index(_) if path == "/admin" => None,
        Route::Index(_) | Route::Show(..) => Some(route),
        _ => None,
    }
}

/// A write to a route Rails has, refused for its credentials: the CSRF check ran first and
/// loaded the session, so the 401 writes it back (and a token that fails is the 422).
fn denied_write(req: &Request) -> bool {
    let read = *req.method() == Method::GET || *req.method() == Method::HEAD;
    let path = req.uri().path();
    !read
        && path != "/sidekiq"
        && !path.starts_with("/sidekiq/")
        && routed(path, req.method()).is_some()
}

pub async fn serve(admin: Arc<Admin>, State(original): State<Original>, req: Request) -> Response {
    let route = match door(
        &admin.credentials,
        req.headers(),
        req.uri().path(),
        req.method(),
    ) {
        Door::Denied if denied_write(&req) => return write::denied(&admin, req).await,
        Door::Denied => return admin.denied(&req, Instant::now()),
        Door::NotFound => return not_found_page(req).await,
        Door::Open(route) => route,
    };
    let read = req.method() == Method::GET || req.method() == Method::HEAD;
    if !admin.is_on(switch_for(route, read)) {
        return original::fallback("admin", "unit-off", State(original), req).await;
    }
    match route {
        Route::Sidekiq => return sidekiq::serve(admin, State(original), req).await,
        Route::RegeneratePdfs => {
            return regenerate_pdfs::serve(admin, State(original), req).await;
        }
        Route::EmailLoadTest(action) => {
            return email_load_test::serve(admin, action, State(original), req).await;
        }
        Route::Index(resource) | Route::Show(resource, _) if !read => {
            let id = match route {
                Route::Show(_, id) => Some(id),
                _ => None,
            };
            return write::serve(admin, resource, id, State(original), req).await;
        }
        _ => {}
    }
    // The request (its body is not `Sync`) is not borrowed across the queries' `await`.
    match admin.read(&req, route) {
        Some(Read::Denied(response)) => return response,
        Some(Read::Page(page)) => {
            let (head, request_id, started) = (
                page.visit.head(),
                page.visit.request_id(),
                page.visit.started(),
            );
            return match admin.answer(*page).await {
                Some(response) => response,
                // A query or row Rust could not render: Rails' 500 page, never a decline.
                None => server_error(head, request_id, started),
            };
        }
        None => {}
    }
    // Granted, but a session or `Accept` Rust does not read as Rails: Rails' 500, never a decline.
    super::not_found::server_error(
        "admin",
        "session",
        req.method() == Method::HEAD,
        headers::request_id(req.headers()),
        Instant::now(),
    )
}

/// Rails' routing 404 (public/404.html in the visit's language, or the JSON 404).
async fn not_found_page(req: Request) -> Response {
    super::not_found::serve(super::not_found::pages(), req).await
}

/// An exception the page does not rescue: public/500.html.
fn server_error(head: bool, request_id: HeaderValue, started: Instant) -> Response {
    static PAGE: std::sync::OnceLock<Option<axum::body::Bytes>> = std::sync::OnceLock::new();
    let page = public_file(&PAGE, "public/500.html")
        .cloned()
        .unwrap_or_default();
    html::public_exception(
        StatusCode::INTERNAL_SERVER_ERROR,
        &page,
        head,
        Some(request_id),
        started,
    )
}

/// A request Rust answers: Rails' 401, or a page to render.
enum Read {
    /// Rails' 401, or an answer made before the page (a JSON 500).
    Denied(Response),
    Page(Box<PageRequest>),
}

struct PageRequest {
    visit: Visit,
    flash: Vec<(String, String)>,
    root_url: String,
    route: Route,
    query: Vec<(String, String)>,
    /// The path's last segment (a show page's id as given).
    segment: String,
}

impl Admin {
    /// The Basic auth check every admin request starts with: `Some(Err(401))`, `Some(Ok(()))`
    /// granted, `None` when Rails might read the header otherwise.
    fn check_auth(&self, req: &Request, started: Instant) -> Option<Result<(), Response>> {
        match authorize(&self.credentials, req.headers()) {
            Auth::Unsure => None,
            Auth::Denied => Some(Err(self.denied(req, started))),
            Auth::Granted => Some(Ok(())),
        }
    }

    fn read(&self, req: &Request, route: Route) -> Option<Read> {
        let started = Instant::now();
        if !(req.method() == Method::GET || req.method() == Method::HEAD) {
            return None;
        }
        if let Err(denied) = self.check_auth(req, started)? {
            return Some(Read::Denied(denied));
        }
        if let Route::Index(_) = route
            && json_accept(req.headers())
        {
            // `render` finds no JSON template: PublicExceptions' JSON 500, no cookie.
            return Some(Read::Denied(super::not_found::exception(
                StatusCode::INTERNAL_SERVER_ERROR,
                super::not_found::ExceptionFormat::Json,
                req.method() == Method::HEAD,
                headers::request_id(req.headers()),
                started,
            )));
        }
        let (visit, flash) = Visit::read_admin_flashed(req, self.site.keys())?;
        Some(Read::Page(Box::new(PageRequest {
            visit,
            flash,
            root_url: format!("{}/", html::base_url(req.headers())?),
            route,
            query: parse_query(req.uri().query())
                .unwrap_or_else(|| parse_query_lenient(req.uri().query())),
            segment: req.uri().path().rsplit('/').next()?.to_string(),
        })))
    }

    async fn answer(&self, request: PageRequest) -> Option<Response> {
        let PageRequest {
            visit,
            flash,
            root_url,
            route,
            query,
            segment,
        } = request;
        let body = match route {
            // The page reads no query: any is ignored.
            Route::Health => {
                let main = health::page(self, visit.now()).await?;
                self.layout(&visit, &root_url, "health", "Health", &flash, &main)?
            }
            Route::Show(resource, id) => {
                // The users page also takes its tables' page params.
                let users = resource.route == "users";
                let main = match resource.route {
                    "users" => {
                        let links = if users {
                            ShowLinks::read("users", &segment, &query, &USER_HAS_MANY)
                                .unwrap_or_else(|| {
                                    ShowLinks::lenient("users", &segment, &query, &USER_HAS_MANY)
                                })
                        } else {
                            ShowLinks::plain(&format!("/admin/users/{id}"), id)
                        };
                        self.user_show(&visit, id, &links).await
                    }
                    "resumes" => self.resume_show(&visit, id).await,
                    _ => match self.record(resource, id).await {
                        Err(()) => Ok(None),
                        Ok(None) => Err(NotFound),
                        Ok(Some(record)) => {
                            Ok(self.generic_show(&visit, resource, id, &record).await)
                        }
                    },
                };
                let main = match main {
                    Ok(main) => main?,
                    Err(NotFound) => return Some(self.not_found(&visit)),
                };
                let title = format!("Show {} #{id}", resource.class);
                self.layout(&visit, &root_url, resource.route, &title, &flash, &main)?
            }
            // The forms read no query: any is ignored.
            Route::New(resource) | Route::Edit(resource, _) => {
                let id = match route {
                    Route::Edit(_, id) => Some(id),
                    _ => None,
                };
                let record = match id {
                    Some(id) => match self.record(resource, id).await {
                        Err(()) => return None,
                        Ok(None) => return Some(self.not_found(&visit)),
                        Ok(Some(record)) => Some(record),
                    },
                    None => None,
                };
                let state = self.stored_state(resource, id, record.as_ref()).await?;
                let choices = self.choices(resource).await?;
                let action = match id {
                    Some(id) => format!("{}/{id}", resource.path()),
                    None => resource.path(),
                };
                let method = if id.is_some() { "patch" } else { "post" };
                let token = visit.form_token(&action, method)?;
                let form = crud::form(resource, id, &state, &choices, &token)?;
                let (title, main) = crud::form_page(resource, id, &form);
                self.layout(&visit, &root_url, resource.route, &title, &flash, &main)?
            }
            Route::Index(resource) => {
                let dashboard = resource.index;
                let index = IndexParams::read(&query, dashboard).or_else(|| {
                    IndexParams::read(&IndexParams::clean(&query, dashboard), dashboard)
                })?;
                let main = self.index(&visit, dashboard, &index).await?;
                let title = format!("  {}\n", dashboard.plural);
                self.layout(
                    &visit,
                    &root_url,
                    dashboard.index_path_name,
                    &title,
                    &flash,
                    &main,
                )?
            }
            _ => return None,
        };
        self.respond(visit, body)
    }

    /// Rails' 404 page for a record `find` did not find.
    fn not_found(&self, visit: &Visit) -> Response {
        html::not_found(
            self.not_found.page(visit),
            visit.head(),
            Some(visit.request_id()),
            visit.started(),
        )
    }
}

/// `find` raised `ActiveRecord::RecordNotFound`.
struct NotFound;

/// One `Accept` header, exactly `application/json` (`request.format` is JSON).
fn json_accept(headers: &HeaderMap) -> bool {
    let mut accepts = headers.get_all(header::ACCEPT).iter();
    matches!(
        (accepts.next(), accepts.next()),
        (Some(accept), None) if accept.as_bytes() == b"application/json"
    )
}

/// What a show page's has-many tables link with: the path and `params[:id]` as the request gave
/// them (`/admin/users/12abc` shows user 12 and links to `12abc`), and the `<field>[page]` params
/// taken (each table's page; the others' carry on in its links).
struct ShowLinks {
    path: String,
    id: String,
    pages: Vec<(String, u64)>,
}

impl ShowLinks {
    /// A show page with no query, at its plain path.
    fn plain(path: &str, id: i64) -> Self {
        Self {
            path: path.to_string(),
            id: id.to_string(),
            pages: Vec::new(),
        }
    }

    /// The links of `/admin/<resource>/<segment>`, with the query's `<field>[page]` keys for the
    /// `fields` listed: a plain page number each, at most once. `None` for any other key or value.
    fn read(
        resource: &str,
        segment: &str,
        query: &[(String, String)],
        fields: &[&str],
    ) -> Option<Self> {
        let mut pages: Vec<(String, u64)> = Vec::new();
        for (key, value) in query {
            let field = key.strip_suffix("[page]")?;
            let plain = !value.is_empty()
                && value.len() <= 6
                && value.bytes().all(|b| b.is_ascii_digit())
                && !value.starts_with('0');
            if !plain || !fields.contains(&field) || pages.iter().any(|(f, _)| f == field) {
                return None;
            }
            pages.push((field.to_string(), value.parse().ok()?));
        }
        Some(Self {
            path: format!("/admin/{resource}/{segment}"),
            id: segment.to_string(),
            pages,
        })
    }

    /// The links with no Rails behind the front door: each listed table's `<field>[page]` as
    /// kaminari reads it (`to_i`, below 1 the first; the last one given wins), every other key
    /// ignored.
    fn lenient(resource: &str, segment: &str, query: &[(String, String)], fields: &[&str]) -> Self {
        let mut pages: Vec<(String, u64)> = Vec::new();
        for (key, value) in query {
            let Some(field) = key.strip_suffix("[page]").filter(|f| fields.contains(f)) else {
                continue;
            };
            pages.retain(|(f, _)| f != field);
            pages.push((field.to_string(), ruby_page(value)));
        }
        Self {
            path: format!("/admin/{resource}/{segment}"),
            id: segment.to_string(),
            pages,
        }
    }

    /// The page asked for `field`'s table (1 when none).
    fn page(&self, field: &str) -> u64 {
        self.pages
            .iter()
            .find(|(f, _)| f == field)
            .map_or(1, |(_, page)| *page)
    }

    /// The other tables' page params, as the query gave them.
    fn other_pages(&self, field: &str) -> Vec<(String, String)> {
        self.pages
            .iter()
            .filter(|(f, _)| f != field)
            .map(|(f, page)| (format!("{f}[page]"), page.to_string()))
            .collect()
    }
}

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

/// The query as Rack reads it with no Rails behind the front door: the pairs split on `&`, each
/// decoded, and a pair Rust cannot decode (a bad `%`, not UTF-8) dropped. A key with no `=` has
/// an empty value.
fn parse_query_lenient(query: Option<&str>) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    for part in query
        .unwrap_or_default()
        .split('&')
        .filter(|p| !p.is_empty())
    {
        let (key, value) = part.split_once('=').unwrap_or((part, ""));
        let decode = |text: &str| String::from_utf8(headers::form_decode(text)?).ok();
        if let (Some(key), Some(value)) = (decode(key), decode(value)) {
            pairs.push((key, value));
        }
    }
    pairs
}

/// The page kaminari shows for any `page` text: Ruby's `to_i` (leading whitespace, a sign,
/// digits with single `_` between them), below 1 the first, past six digits the last page Rust
/// counts to.
fn ruby_page(value: &str) -> u64 {
    let text = value.trim_start_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r']);
    let (negative, text) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    let mut page: u64 = 0;
    let mut after_digit = false;
    for c in text.chars() {
        match c.to_digit(10) {
            Some(digit) => {
                page = page.saturating_mul(10).saturating_add(u64::from(digit));
                after_digit = true;
            }
            None if c == '_' && after_digit => after_digit = false,
            None => break,
        }
    }
    if negative || page == 0 {
        1
    } else {
        page.min(999_999)
    }
}

/// An index page's params: `_page`, `<resource>[order]` and `<resource>[direction]`, each at most
/// once, kept as given for the links that carry them on. With no Rails behind the front door
/// also `per_page`, the users' `search`, a `_page` that is not a plain
/// number (kaminari's `to_i`) and an order by a column the table does not list.
struct IndexParams {
    page: u64,
    /// `records_per_page`.
    per_page: u64,
    /// The params as given, for kaminari's links (all of them) and the order links (`_page`).
    page_param: Option<String>,
    order_param: Option<String>,
    direction_param: Option<String>,
    per_page_param: Option<String>,
    search_param: Option<String>,
    order: Order,
}

impl IndexParams {
    fn read(pairs: &[(String, String)], dashboard: &Dashboard) -> Option<Self> {
        let order_key = format!("{}[order]", dashboard.resource);
        let direction_key = format!("{}[direction]", dashboard.resource);
        let (mut page_param, mut order_param, mut direction_param) = (None, None, None);
        let (mut per_page_param, mut search_param) = (None, None);
        for (key, value) in pairs {
            let slot = if key == "_page" {
                (plain_number(value) || kaminari_page(value).is_some())
                    .then_some(&mut page_param)?
            } else if *key == order_key {
                (dashboard.sortable(value) || column_name(value)).then_some(&mut order_param)?
            } else if *key == direction_key {
                (value == "asc" || value == "desc").then_some(&mut direction_param)?
            } else if key == "per_page" {
                plain_number(value).then_some(&mut per_page_param)?
            } else if key == "search" {
                // Ruby's `strip` and `split` take ASCII whitespace and NUL; Rust reads no other.
                let odd = value
                    .chars()
                    .any(|c| matches!(c, '\0' | '\x0b') || (c.is_whitespace() && !c.is_ascii()));
                (!odd)
                    .then(|| dashboard.search_columns().map(|_| &mut search_param))
                    .flatten()?
            } else {
                return None;
            };
            if slot.is_some() {
                return None;
            }
            *slot = Some(value.clone());
        }
        Some(Self {
            page: page_param.as_deref().map_or(Some(1), kaminari_page)?,
            per_page: per_page_param
                .as_deref()
                .map_or(Some(PER_PAGE), |p| p.parse().ok())?,
            order: Order {
                attribute: order_param.clone(),
                descending: direction_param.as_deref() == Some("desc"),
            },
            page_param,
            order_param,
            direction_param,
            per_page_param,
            search_param,
        })
    }

    /// With no Rails behind the front door: the params `read` takes, made from any query as
    /// Administrate and kaminari read it. The last of a repeated key wins; `_page` is `to_i`
    /// (below 1 the first); an order by no column, a direction other than `asc`/`desc`, a
    /// `per_page` that is not a plain number and any other key are ignored; a search keeps its
    /// words (characters Rust does not split as Ruby does read as spaces).
    fn clean(pairs: &[(String, String)], dashboard: &Dashboard) -> Vec<(String, String)> {
        let order_key = format!("{}[order]", dashboard.resource);
        let direction_key = format!("{}[direction]", dashboard.resource);
        let mut clean: Vec<(String, String)> = Vec::new();
        for (key, value) in pairs {
            let kept = if key == "_page" {
                Some(ruby_page(value).to_string())
            } else if *key == order_key {
                (dashboard.sortable(value) || column_name(value)).then(|| value.clone())
            } else if *key == direction_key {
                (value == "asc" || value == "desc").then(|| value.clone())
            } else if key == "per_page" {
                plain_number(value).then(|| value.clone())
            } else if key == "search" && dashboard.search_columns().is_some() {
                let words = value
                    .chars()
                    .map(|c| {
                        if matches!(c, '\0' | '\x0b') || c.is_whitespace() {
                            ' '
                        } else {
                            c
                        }
                    })
                    .collect();
                Some(words)
            } else {
                None
            };
            if let Some(value) = kept {
                clean.retain(|(k, _)| k != key);
                clean.push((key.clone(), value));
            }
        }
        clean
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

    /// `per_page` and `search` as given, for the links that carry them on.
    fn kept_pairs(&self, search: bool) -> Vec<(String, String)> {
        let mut pairs = Vec::new();
        if let Some(per_page) = &self.per_page_param {
            pairs.push(("per_page".to_string(), per_page.clone()));
        }
        if let Some(term) = self.search_param.as_ref().filter(|_| search) {
            pairs.push(("search".to_string(), term.clone()));
        }
        pairs
    }

    /// `Search::Query#terms`: the words of `params[:search]`, one space apart (`""` for none).
    fn search_terms(&self) -> String {
        self.search_param.as_deref().map_or(String::new(), |term| {
            term.split_ascii_whitespace().collect::<Vec<_>>().join(" ")
        })
    }
}

/// Digits with no leading zero, at most six.
fn plain_number(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 6
        && value.bytes().all(|b| b.is_ascii_digit())
        && !value.starts_with('0')
}

/// The page kaminari's `page(num)` shows: `num.to_i`, below 1 the first. `None` for what Rust
/// does not read as `to_i` does (a sign, whitespace, `_` after the digits, more than six digits).
fn kaminari_page(value: &str) -> Option<u64> {
    let digits = value.bytes().take_while(u8::is_ascii_digit).count();
    let rest = &value[digits..];
    if value.starts_with(char::is_whitespace)
        || value.starts_with(['+', '-'])
        || rest.starts_with('_')
    {
        return None;
    }
    let digits = value[..digits].trim_start_matches('0');
    if digits.len() > 6 {
        return None;
    }
    Some(digits.parse::<u64>().unwrap_or(0).max(1))
}

/// A name that can be a column (`Order#apply` orders by a column of the table it is not listed
/// for; `index` checks that it is one).
fn column_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 63
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        && !value.starts_with(|c: char| c.is_ascii_digit())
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
pub struct Dashboard {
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
    columns: &'static [Column],
    sources: &'static [Source],
}

impl Dashboard {
    /// An attribute Rust orders by: a column of the table (`reorder`) or one `Order#apply`
    /// leaves alone (a method, no association); `user` on résumés orders by `user_id`.
    fn sortable(&self, name: &str) -> bool {
        self.columns.iter().any(|c| c.name == name)
    }

    /// `search_attributes`: the dashboard's searchable fields (`Field::String`, in
    /// `ATTRIBUTE_TYPES` order). Only the users' are here: Rails searches the others.
    fn search_columns(&self) -> Option<&'static [&'static str]> {
        match self.table {
            "users" => Some(&[
                "email",
                "encrypted_password",
                "name",
                "reset_password_token",
            ]),
            _ => None,
        }
    }

    /// `Search#search_results`' `WHERE` for `terms` (none when blank), `$1` the pattern.
    fn search_sql(&self, terms: &str) -> String {
        let Some(columns) = self.search_columns().filter(|_| !terms.is_empty()) else {
            return String::new();
        };
        let t = self.table;
        let tests: Vec<String> = columns
            .iter()
            .map(|c| format!("LOWER(CAST(\"{t}\".\"{c}\" AS CHAR(256))) LIKE $1"))
            .collect();
        format!(" WHERE ({})", tests.join(" OR "))
    }

    fn order_sql(&self, order: &Order) -> String {
        let Some(name) = order.attribute.as_deref() else {
            return String::new();
        };
        // A column the table does not list orders as itself (`IndexParams` checked its name).
        let source = self
            .columns
            .iter()
            .position(|c| c.name == name)
            .map(|index| self.sources[index]);
        let column = match source {
            Some(Source::Count) => return String::new(),
            Some(Source::User) => "user_id",
            Some(Source::Resume) => "resume_id",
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

    /// `rows` with text binds.
    async fn text_rows(&self, sql: &str, binds: &[&str]) -> Option<Vec<TextRow>> {
        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql.to_string()));
        for bind in binds {
            query = query.bind(*bind);
        }
        let rows = query
            .fetch_all(self.db.pool())
            .await
            .map_err(|e| eprintln!("front door: admin: {e}"))
            .ok()?;
        rows.iter()
            .map(|row| {
                (0..row.len())
                    .map(|i| row.try_get::<Option<String>, _>(i).ok())
                    .collect::<Option<TextRow>>()
            })
            .collect()
    }

    /// `scalar` with text binds.
    async fn text_scalar(&self, sql: &str, binds: &[&str]) -> Option<i64> {
        let mut query = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql.to_string()));
        for bind in binds {
            query = query.bind(*bind);
        }
        query
            .fetch_one(self.db.pool())
            .await
            .map_err(|e| eprintln!("front door: admin: {e}"))
            .ok()
    }

    /// Whether `table` has the column `name` (`columns_hash`).
    async fn has_column(&self, table: &str, name: &str) -> Option<bool> {
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM information_schema.columns \
             WHERE table_schema = current_schema() AND table_name = $1 AND column_name = $2)",
        )
        .bind(table)
        .bind(name)
        .fetch_one(self.db.pool())
        .await
        .map_err(|e| eprintln!("front door: admin: {e}"))
        .ok()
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
        if let Some(name) = params.order.attribute.as_deref()
            && !dashboard.sortable(name)
            && !self.has_column(t, name).await?
        {
            // Not a column: an association (ordered by its count) or nothing. Rails answers.
            return None;
        }
        let per_page = params.per_page;
        let offset = (params.page - 1) * per_page;
        let terms = params.search_terms();
        let filter = dashboard.search_sql(&terms);
        let pattern = format!("%{}%", terms.to_lowercase());
        let binds: Vec<&str> = if filter.is_empty() {
            Vec::new()
        } else {
            vec![pattern.as_str()]
        };
        let sql = format!(
            "SELECT {} FROM \"{t}\"{filter}{} LIMIT {per_page} OFFSET {offset}",
            dashboard.select(),
            dashboard.order_sql(&params.order)
        );
        let rows = self.text_rows(&sql, &binds).await?;
        let rows = self.table_rows(dashboard, rows).await?;
        let total = self
            .text_scalar(&format!("SELECT COUNT(*) FROM \"{t}\"{filter}"), &binds)
            .await?;
        let total_pages = u64::try_from(total).ok()?.div_ceil(per_page);
        let resource = dashboard.resource;
        // `sanitized_order_params`: `search`, `_page`, `per_page` and the table's params, which
        // the link replaces.
        let mut link_params: Vec<(String, String)> = params
            .page_param
            .iter()
            .map(|page| ("_page".to_string(), page.clone()))
            .collect();
        link_params.extend(params.kept_pairs(true));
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
        // kaminari's links: every param, `_page` set (dropped for the first page).
        let mut page_pairs = order_pairs.clone();
        page_pairs.extend(params.kept_pairs(true));
        let pagination = page::paginate(params.page, total_pages, &|n| {
            let mut pairs = page_pairs.clone();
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
        // `clear_search_params`: `per_page` and the table's order.
        let mut clear_pairs = order_pairs.clone();
        clear_pairs.extend(params.kept_pairs(false));
        let header = page::index_header(
            dashboard.plural,
            &dashboard.resource.replace('_', " "),
            &format!("{}/new", dashboard.path),
            &page::url(dashboard.index_path, &clear_pairs),
            params.search_param.as_deref().map_or("", |term| {
                term.trim_matches(|c: char| c.is_ascii_whitespace())
            }),
        );
        Some(page::index_main(&header, &table, &pagination))
    }

    /// A `Field::HasMany` on `owner`'s show page: its page (5 rows, no order; the first unless
    /// `links` names another) from `from` (the association's `FROM ... WHERE`, `$1` the owner's
    /// id), with kaminari's links past 5. `None` for a page past the last (Rails answers).
    async fn has_many(
        &self,
        visit: &Visit,
        links: &ShowLinks,
        owner_id: i64,
        field: &str,
        dashboard: &Dashboard,
        from: &str,
    ) -> Option<String> {
        let owner_path = links.path.as_str();
        let current = links.page(field);
        let total = self
            .scalar(&format!("SELECT COUNT(*) {from}"), &[owner_id])
            .await?;
        let total = u64::try_from(total).ok()?;
        let total_pages = total.div_ceil(HAS_MANY_LIMIT);
        if current > total_pages.max(1) {
            return None;
        }
        if total == 0 {
            return Some(page::has_many_show(None, None));
        }
        let sql = format!(
            "SELECT {} {from} LIMIT {HAS_MANY_LIMIT} OFFSET {}",
            dashboard.select(),
            (current - 1) * HAS_MANY_LIMIT
        );
        let rows = self.rows(&sql, &[owner_id]).await?;
        let rows = self.table_rows(dashboard, rows).await?;
        // The order links keep the other tables' params and `id`, and replace this table's.
        let others = links.other_pages(field);
        let mut link_params = others.clone();
        link_params.push(("id".to_string(), links.id.clone()));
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
        let pagination = (total > HAS_MANY_LIMIT).then(|| {
            page::paginate(current, total_pages, &|n| {
                // kaminari merges `<field>[page]` into the params, nil for page 1, which
                // `to_query` writes as the key alone.
                let mut pairs: Vec<(String, Option<String>)> = others
                    .iter()
                    .map(|(key, value)| (key.clone(), Some(value.clone())))
                    .collect();
                pairs.push((format!("{field}[page]"), (n > 1).then(|| n.to_string())));
                page::url_with_nil(owner_path, &pairs)
            })
        });
        Some(page::has_many_show(Some(&table), pagination.as_deref()))
    }

    /// `/admin/users/:id`.
    async fn user_show(
        &self,
        visit: &Visit,
        id: i64,
        links: &ShowLinks,
    ) -> Result<Option<String>, NotFound> {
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
        Ok(self.user_show_page(visit, id, links, row).await)
    }

    async fn user_show_page(
        &self,
        visit: &Visit,
        id: i64,
        links: &ShowLinks,
        row: TextRow,
    ) -> Option<String> {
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
                .has_many(visit, links, id, field, dashboard, from)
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
                        .has_many(
                            visit,
                            &ShowLinks::plain(&path, id),
                            id,
                            field,
                            dashboard,
                            &own(dashboard.table),
                        )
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
        assert_eq!(auth("Basic"), Auth::Unsure);
        assert_eq!(auth("Basic  abc"), Auth::Unsure);
        assert_eq!(auth("Basic not*base64"), Auth::Unsure);
        assert!(Credentials::from_env(|_| None).is_err());
    }

    #[test]
    fn reads_a_name_without_a_colon() {
        assert_eq!(auth(&basic("rust-admin")), Auth::Denied);
        let empty = Credentials::from_env(|name| match name {
            "ADMIN_USERNAME" => Some("rust-admin".into()),
            "ADMIN_PASSWORD" => Some(String::new()),
            _ => None,
        })
        .expect("credentials");
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&basic("rust-admin")).expect("a value"),
        );
        assert_eq!(authorize(&empty, &headers), Auth::Granted);
    }

    #[test]
    fn routes_plain_ids_only() {
        let (users, resumes) = (&crud::USERS, &crud::RESUMES);
        assert_eq!(route("/admin"), Some(Route::Index(users)));
        assert_eq!(route("/admin/users/12"), Some(Route::Show(users, 12)));
        assert_eq!(route("/admin/resumes/7"), Some(Route::Show(resumes, 7)));
        assert_eq!(route("/admin/users/12/edit"), Some(Route::Edit(users, 12)));
        assert_eq!(route("/admin/users/new"), Some(Route::New(users)));
        // `find` casts a user's id (`12abc` is 12); other resources take plain ids only.
        assert_eq!(route("/admin/users/12abc"), Some(Route::Show(users, 12)));
        assert_eq!(route("/admin/resumes/12abc"), None);
        assert_eq!(route("/admin/resumes/012"), None);
        // A format is Rails' 404 (Administrate renders HTML only), not the user's page.
        assert_eq!(route("/admin/users/12.json"), None);
        assert_eq!(route("/admin/users.json"), None);
        assert_eq!(route("/admin/health"), Some(Route::Health));
        assert_eq!(
            route("/admin/cv_generations/regenerate_all_pdfs"),
            Some(Route::RegeneratePdfs)
        );
        assert_eq!(
            route("/admin/email_load_test/monitor.json"),
            Some(Route::EmailLoadTest("monitor.json"))
        );
        assert_eq!(route("/sidekiq/retry/1.5-abc/retry"), Some(Route::Sidekiq));
    }

    #[test]
    fn reads_index_params() {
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
        assert!(read("_page=1&_page=2").is_none());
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
    fn reads_more_index_params() {
        let read =
            |query: &str| IndexParams::read(&parse_query(Some(query)).expect("a query"), &USERS);
        let params = read("_page=two&per_page=5&search=+Rust++CV+").expect("params");
        assert_eq!((params.page, params.per_page), (1, 5));
        assert_eq!(params.search_terms(), "Rust CV");
        assert_eq!(
            params.kept_pairs(true),
            [
                ("per_page".to_string(), "5".to_string()),
                ("search".to_string(), " Rust  CV ".to_string())
            ]
        );
        assert_eq!(params.kept_pairs(false).len(), 1);
        assert_eq!(read("_page=3x").expect("params").page, 3);
        assert_eq!(read("_page=0").expect("params").page, 1);
        assert!(read("_page=-1").is_none());
        assert!(read("_page=1_0").is_none());
        assert!(read("per_page=0").is_none());
        assert!(read("search=a&search=b").is_none());
        let order = read("user%5Border%5D=created_at").expect("params");
        assert_eq!(
            USERS.order_sql(&order.order),
            " ORDER BY \"users\".\"created_at\" ASC"
        );
        assert!(read("user%5Border%5D=Created").is_none());
        assert!(IndexParams::read(&parse_query(Some("search=x")).expect("q"), &RESUMES).is_none());
        assert_eq!(
            USERS.search_sql("rust"),
            " WHERE (LOWER(CAST(\"users\".\"email\" AS CHAR(256))) LIKE $1 OR \
             LOWER(CAST(\"users\".\"encrypted_password\" AS CHAR(256))) LIKE $1 OR \
             LOWER(CAST(\"users\".\"name\" AS CHAR(256))) LIKE $1 OR \
             LOWER(CAST(\"users\".\"reset_password_token\" AS CHAR(256))) LIKE $1)"
        );
        assert_eq!(USERS.search_sql(""), "");
    }

    #[test]
    fn reads_a_user_page_as_given_with_no_rails() {
        let users = &crud::USERS;
        assert_eq!(
            route("/admin/users/3000000001abc"),
            Some(Route::Show(users, 3_000_000_001))
        );
        assert_eq!(route("/admin/languages/12abc"), None);
        let query = parse_query(Some("cv_generations%5Bpage%5D=2")).expect("a query");
        let links = ShowLinks::read("users", "12abc", &query, &USER_HAS_MANY).expect("links");
        assert_eq!(
            (links.path.as_str(), links.id.as_str()),
            ("/admin/users/12abc", "12abc")
        );
        assert_eq!(
            (links.page("cv_generations"), links.page("resumes")),
            (2, 1)
        );
        assert_eq!(
            links.other_pages("resumes"),
            [("cv_generations[page]".to_string(), "2".to_string())]
        );
        assert!(links.other_pages("cv_generations").is_empty());
        for bad in ["educations%5Bpage%5D=2", "skills%5Bpage%5D=0", "x=1"] {
            let query = parse_query(Some(bad)).expect("a query");
            assert!(ShowLinks::read("users", "1", &query, &USER_HAS_MANY).is_none());
        }
        assert_eq!(
            page::url_with_nil(
                "/admin/users/1",
                &[
                    ("skills[page]".into(), Some("2".into())),
                    ("cv_generations[page]".into(), None)
                ]
            ),
            "/admin/users/1?cv_generations%5Bpage%5D&skills%5Bpage%5D=2"
        );
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT, HeaderValue::from_static("application/json"));
        assert!(json_accept(&headers));
        headers.insert(header::ACCEPT, HeaderValue::from_static("*/*"));
        assert!(!json_accept(&headers));
    }

    /// Basic auth comes first on every `/admin` path; once in, no route is the 404.
    #[test]
    fn checks_credentials_before_the_route() {
        let credentials = credentials();
        let mut signed = HeaderMap::new();
        signed.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&basic("rust-admin:rust-record-admin")).unwrap(),
        );
        let mut odd = HeaderMap::new();
        odd.insert(header::AUTHORIZATION, HeaderValue::from_static("Basic  x"));
        let get = Method::GET;
        let post = Method::POST;
        for path in [
            "/admin/xyz",
            "/admin",
            "/admin/users.json",
            "/admin/credit_purchases",
        ] {
            assert_eq!(
                door(&credentials, &HeaderMap::new(), path, &get),
                Door::Denied
            );
            assert_eq!(door(&credentials, &odd, path, &get), Door::Denied);
        }
        for path in [
            "/admin/xyz",
            "/admin/users.json",
            "/admin/credit_purchases",
            "/admin/coupons/new",
            "/admin/users/1/edit/more",
        ] {
            assert_eq!(
                door(&credentials, &signed, path, &get),
                Door::NotFound,
                "{path}"
            );
        }
        assert_eq!(door(&credentials, &signed, "/admin", &post), Door::NotFound);
        assert_eq!(
            door(&credentials, &signed, "/admin/health", &post),
            Door::NotFound
        );
        assert_eq!(
            door(&credentials, &signed, "/admin/users/new", &post),
            Door::NotFound
        );
        assert_eq!(
            door(&credentials, &signed, "/admin/users", &post),
            Door::Open(Route::Index(&crud::USERS))
        );
        assert_eq!(
            door(&credentials, &signed, "/admin", &get),
            Door::Open(Route::Index(&crud::USERS))
        );
        assert_eq!(
            door(&credentials, &HeaderMap::new(), "/sidekiq", &get),
            Door::Open(Route::Sidekiq)
        );
    }

    /// A refused write to a route Rails has went through the CSRF check first, which loaded
    /// the session: its 401 writes the session back (`write::denied`). A read, or a write Rails
    /// routes to its 404, is the plain 401.
    #[test]
    fn a_refused_routed_write_writes_the_session_back() {
        let request = |method: Method, path: &str| {
            Request::builder()
                .method(method)
                .uri(path)
                .body(Body::empty())
                .unwrap()
        };
        for path in [
            "/admin/languages",
            "/admin/email_load_test/stop_test",
            "/admin/cv_generations/regenerate_all_pdfs",
        ] {
            assert!(denied_write(&request(Method::POST, path)), "{path}");
            assert!(!denied_write(&request(Method::GET, path)), "{path}");
        }
        for path in ["/admin", "/admin/health", "/admin/xyz", "/sidekiq"] {
            assert!(!denied_write(&request(Method::POST, path)), "{path}");
        }
    }

    /// Any query gets a page: kaminari's `to_i` for `_page`, unknown keys ignored.
    #[test]
    fn reads_any_index_query_with_no_rails() {
        for (value, page) in [
            ("-1", 1),
            ("abc", 1),
            ("0", 1),
            ("+3", 3),
            (" 4", 4),
            ("1_0", 10),
            ("1__0", 1),
            ("99999999999", 999_999),
        ] {
            assert_eq!(ruby_page(value), page, "{value}");
        }
        let read = |query: &str| {
            let pairs =
                parse_query(Some(query)).unwrap_or_else(|| parse_query_lenient(Some(query)));
            IndexParams::read(&pairs, &USERS)
                .or_else(|| IndexParams::read(&IndexParams::clean(&pairs, &USERS), &USERS))
                .expect("params")
        };
        assert_eq!(read("_page=-1").page, 1);
        assert_eq!(read("page=abc").page, 1);
        assert_eq!(read("_page=1&_page=2").page, 2);
        assert_eq!(read("_page=%zz&_page=3").page, 3);
        assert_eq!(read("user%5Bdirection%5D=up&_page=2").page, 2);
        assert_eq!(read("per_page=0").per_page, PER_PAGE);
        assert_eq!(read("search=a%00b").search_terms(), "a b");
        assert!(read("user%5Border%5D=Created").order.attribute.is_none());
        assert_eq!(
            IndexParams::read(
                &IndexParams::clean(&parse_query_lenient(Some("search=x")), &RESUMES),
                &RESUMES
            )
            .expect("params")
            .search_terms(),
            ""
        );
        let links = ShowLinks::lenient(
            "users",
            "1",
            &parse_query_lenient(Some("skills%5Bpage%5D=-2&x=1&resumes%5Bpage%5D=3")),
            &USER_HAS_MANY,
        );
        assert_eq!((links.page("skills"), links.page("resumes")), (1, 3));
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
