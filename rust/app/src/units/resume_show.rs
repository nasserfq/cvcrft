//! `GET /resumes/:id`: ResumesController#show for a signed-in user, in HTML (show.html.erb in the
//! app layout) or JSON (`/resumes/:id.json`, or `Accept: application/json`: the résumé's header
//! fields `as_json`, the builder's fast first load).
//!
//! Who Rust serves is who the edit page serves (`units::resume_edit`): the session's user found in
//! `users` with its salt, the locale Rails would not save on the user, Coach, Seera Apply and
//! Billing off for the user (the header's links), a host Rails prints as Rust does. Another user's
//! résumé or none: Rails' 404 page for HTML; JSON's 404 is Rails' own JSON, so Rails answers it.
//! With no Rails Rust answers those too: the header's links and credit
//! chip (`billing::Ledger::header_balance`), PublicExceptions' JSON 404, and a session holding a
//! flash (`Visit::read_signed_in_json_flashed`: show never reads `flash`, which stays for the next
//! page).
//!
//! The page as `show` renders it after `set_resume` (the English summary in place of the summary
//! when present): the work experiences by `start_date`, the other sections in the association's
//! own order, the skills grouped by category as `group_by` groups them, ResumesHelper's
//! `date_range` and `format_date` (only for the date shapes the helper names; any other text goes
//! through `Date.parse`, which Rust does not port, so Rails answers), the edit link (the LinkedIn
//! import the résumé came from, when there is one) and the ATS templates
//! (`AtsTemplatePdfService.template_catalog`, read at start from the style presets).

use std::path::Path;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::response::Response;
use minijinja::Value;
use serde_json::{Map, Value as Json};

use super::billing::{self, Ledger};
use super::html::{self, Format, Site, Visit, views};
use super::resume_edit::{self, Flag};
use super::resumes::{self, Kind};
use crate::original::{self, Original};
use crate::rails_session::{self, PgUsers, WardenUser};

/// The unit's name in the front door's log (`<name> off: <why>` when it cannot load).
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_RESUME_SHOW";

/// `resume_path`, as `config/routes.rb`'s `resources :resumes` names it (`/resumes/:id(.:format)`).
pub const PATH: &str = "/resumes/{id}";

/// The résumé's columns the page and the JSON read, in the order `as_json(only: [...])` lists
/// the JSON's.
const RESUME_SQL: &str = "SELECT row_to_json(r)::text FROM (SELECT \"id\", \"complete_name\", \
     \"email\", \"phone_number\", \"city\", \"country\", \"professional_summary\", \
     \"professional_summary_english\", \"created_at\", \"updated_at\", \"target_position\", \
     \"source\" FROM \"resumes\" WHERE \"resumes\".\"user_id\" = $1 AND \"resumes\".\"id\" = $2 \
     LIMIT 1) r";

const RESUME_COLUMNS: [(&str, Kind); 12] = [
    ("id", Kind::Integer),
    ("complete_name", Kind::Text),
    ("email", Kind::Text),
    ("phone_number", Kind::Text),
    ("city", Kind::Text),
    ("country", Kind::Text),
    ("professional_summary", Kind::Text),
    ("professional_summary_english", Kind::Text),
    ("created_at", Kind::Timestamp),
    ("updated_at", Kind::Timestamp),
    ("target_position", Kind::Text),
    ("source", Kind::Text),
];

/// How many of `RESUME_COLUMNS` the JSON prints (`only:`), before `pdf_url`.
const JSON_COLUMNS: usize = 10;

/// `ResumesHelper#date_range`'s word for "until now".
const UNTIL_NOW: &str = "حتى الآن";

pub struct ResumeShow {
    site: Arc<Site>,
    db: PgUsers,
    /// public/404.html, Rails' answer to `RecordNotFound`.
    not_found: html::NotFoundPages,
    flags: [Flag; 3],
    /// The wallet, for the credit chip: loaded only with no Rails behind the front door.
    ledger: Option<Ledger>,
    importmap: String,
    sentry: Option<html::assets::Sentry>,
    /// `AtsTemplatePdfService.template_catalog`: each style's key and name, in order.
    templates: Vec<(String, String)>,
}

impl ResumeShow {
    /// public/404.html, the import map, the ATS style presets and the feature flags and Sentry
    /// settings in `vars` (the environment).
    pub fn load(
        root: &Path,
        site: Arc<Site>,
        db: PgUsers,
        vars: &[(String, String)],
    ) -> Result<Self, String> {
        let var = |name: &str| vars.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone());
        let not_found = html::NotFoundPages::load(root)?;
        let importmap = html::assets::importmap_tags(&views::load_manifest(root)?)?;
        let vite = html::assets::Vite::load(root, vars)?;
        Ok(Self {
            site,
            db,
            not_found,
            flags: [
                Flag::load(&var, "COACH"),
                Flag::load(&var, "SEERA_APPLY"),
                Flag::load(&var, "BILLING"),
            ],
            ledger: Ledger::from_env(var).ok(),
            importmap,
            sentry: html::assets::Sentry::load(&vite, var)?,
            templates: template_catalog()?,
        })
    }

    /// The page or the JSON, Rails' 404 page, or `None` when Rails should answer.
    async fn answer(
        &self,
        mut visit: Visit,
        user: WardenUser,
        id: i64,
        base_url: String,
        fullpath: String,
        format: ShowFormat,
    ) -> Option<Response> {
        let user = self
            .db
            .session_user(&user)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding the user: {why}"))
            .ok()??;
        let mut flags = [false; 3];
        if visit.format == Format::Html {
            for (on, flag) in flags.iter_mut().zip(&self.flags) {
                *on = flag.on(&user.email)?;
            }
            if flags[2] && self.ledger.is_none() {
                return None;
            }
        }
        visit.sign_in_as(user.id, &user.locale).await?;
        let row = sqlx::query_scalar::<_, String>(RESUME_SQL)
            .bind(user.id)
            .bind(id)
            .fetch_optional(self.db.pool())
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding the résumé: {why}"))
            .ok()?;
        if format == ShowFormat::Xml {
            // PublicExceptions in XML: `RecordNotFound` from `set_resume`, else `respond_to`'s
            // `UnknownFormat`.
            let status = if row.is_some() {
                axum::http::StatusCode::NOT_ACCEPTABLE
            } else {
                axum::http::StatusCode::NOT_FOUND
            };
            return Some(super::not_found::exception(
                status,
                super::not_found::ExceptionFormat::Xml,
                visit.head(),
                Some(visit.request_id()),
                visit.started(),
            ));
        }
        // Another format (`.pdf`, `.txt`): `UnknownFormat`, which PublicExceptions answers with
        // an empty 406 (no public/406.html); `RecordNotFound` the 404 page.
        if format == ShowFormat::Other {
            if row.is_some() {
                return Some(super::not_found::exception(
                    axum::http::StatusCode::NOT_ACCEPTABLE,
                    super::not_found::ExceptionFormat::Html,
                    visit.head(),
                    Some(visit.request_id()),
                    visit.started(),
                ));
            }
            return Some(html::not_found(
                self.not_found.page(&visit),
                visit.head(),
                Some(visit.request_id()),
                visit.started(),
            ));
        }
        let Some(row) = row else {
            // PublicExceptions answers a JSON request with JSON.
            if visit.format == Format::Json {
                return Some(super::not_found::json_not_found(
                    visit.head(),
                    Some(visit.request_id()),
                    visit.started(),
                ));
            }
            return Some(html::not_found(
                self.not_found.page(&visit),
                visit.head(),
                Some(visit.request_id()),
                visit.started(),
            ));
        };
        let resume = resume_fields(&row)
            .map_err(|why| eprintln!("front door: {SWITCH}: résumé {id}: {why}"))
            .ok()?;
        if visit.format == Format::Json {
            let body = resume_as_json(&resume, id);
            return visit.respond_json(&self.site, body);
        }
        let page = self
            .page(&visit, &resume, user.id, id)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: résumé {id}: {why}"))
            .ok()?;
        visit.print_tokens()?;
        let views = &self.site.views;
        let content = views
            .render("resumes/show.html", visit.context(page.context))
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .ok()?;
        // The layout's header asks for the balance after the view has rendered.
        let credit_balance = match (&self.ledger, flags[2]) {
            (Some(ledger), true) => Some(billing::delimit(i64::from(
                ledger
                    .header_balance(user.id)
                    .await
                    .map_err(|why| {
                        eprintln!("front door: {SWITCH}: balance of user {}: {why}", user.id)
                    })
                    .ok()??,
            ))),
            _ => None,
        };
        let sentry = self.sentry.as_ref().map(|sentry| {
            minijinja::context! {
                dsn => sentry.dsn.clone(),
                route => "ResumesController#show",
                release => sentry.release.clone(),
                monitoring_tag => Value::from_safe_string(sentry.monitoring.html.clone()),
            }
        });
        let body = views
            .render(
                "layouts/application.html",
                visit.context(minijinja::context! {
                    content => Value::from_safe_string(content),
                    title => page.title,
                    body_class => "sr-app-long",
                    ambient_scrolls => true,
                    original_url => format!("{base_url}{fullpath}"),
                    base_url => base_url,
                    javascript_importmap_tags => Value::from_safe_string(self.importmap.clone()),
                    sentry => sentry,
                    user_signed_in => true,
                    user_email => user.email,
                    coach_enabled => flags[0],
                    jobs_enabled => flags[1],
                    credit_balance => credit_balance,
                    logout_nav_token => visit.form_token("/auth/logout", "delete"),
                    logout_menu_token => visit.form_token("/auth/logout", "delete"),
                }),
            )
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .ok()?;
        let mut links = vec![views.preload_link.as_str()];
        if let Some(sentry) = &self.sentry {
            links.push(&sentry.monitoring.link);
        }
        let link = html::preload_links(&links);
        visit.respond_with_links(&self.site, body, link)
    }

    /// What show.html.erb prints, worked out as the view and its helpers do.
    async fn page(
        &self,
        visit: &Visit,
        resume: &Map<String, Json>,
        user_id: i64,
        id: i64,
    ) -> Result<Page, String> {
        let views = &self.site.views;
        let text = |name: &str| str_field(resume, name);
        let no_name = views.text(visit.locale, "resume.no_name")?;
        let name = present(text("complete_name"))
            .unwrap_or(&no_name)
            .to_string();
        let separator = views.text(visit.locale, "resume.location_separator")?;
        let location = (present(text("city")).is_some() || present(text("country")).is_some())
            .then(|| {
                [text("city"), text("country")]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(&separator)
            });

        let rows = |endpoint: &'static str| async move {
            let section = resumes::section(endpoint).ok_or("no section")?;
            let rows = resumes::rows(&self.db, &section, id)
                .await
                .map_err(|e| format!("reading {}: {e}", section.table))?;
            rows.iter()
                .map(|row| match resumes::row_as_json(row, section.columns)? {
                    Json::Object(fields) => Ok(fields),
                    _ => Err("a row that is not an object".to_string()),
                })
                .collect::<Result<Vec<_>, String>>()
        };

        let mut experiences = Vec::new();
        for exp in rows("experiences").await? {
            let field = |name: &str| str_field(&exp, name);
            let description = present(field("arabic_description"))
                .or(present(field("english_description")))
                .or(field("responsibilities"));
            experiences.push(minijinja::context! {
                title => present(field("job_title")).or(field("position")),
                company => field("company"),
                dates => date_range(
                    field("start_date"),
                    field("end_date"),
                    exp.get("is_current") == Some(&Json::Bool(true)),
                    false,
                )?,
                description => present(description),
            });
        }
        let mut educations = Vec::new();
        for edu in rows("educations").await? {
            let field = |name: &str| str_field(&edu, name);
            educations.push(minijinja::context! {
                degree => field("degree"),
                institution => field("institution"),
                gpa => present(field("gpa")),
                dates => date_range(
                    field("start_date"),
                    field("end_date"),
                    edu.get("is_current") == Some(&Json::Bool(true)),
                    true,
                )?,
            });
        }
        let mut groups: Vec<(Option<String>, Vec<Vec<String>>)> = Vec::new();
        for skill in rows("skills_section").await? {
            let category = match skill.get("category") {
                None | Some(Json::Null) => None,
                Some(Json::String(category)) => Some(category.clone()),
                Some(other) => return Err(format!("category {other}")),
            };
            let items = skill_items(&skill)?;
            match groups.iter_mut().find(|(c, _)| *c == category) {
                Some((_, skills)) => skills.push(items),
                None => groups.push((category, vec![items])),
            }
        }
        let skill_groups: Vec<Value> = groups
            .into_iter()
            .map(|(category, skills)| {
                minijinja::context! {
                    heading => present(category.as_deref()),
                    skills => skills,
                }
            })
            .collect();
        let mut certifications = Vec::new();
        for cert in rows("certifications_section").await? {
            let field = |name: &str| str_field(&cert, name);
            let date = match present(field("date")) {
                Some(date) => Some(format_date(Some(date), false)?.unwrap_or_default()),
                None => None,
            };
            certifications.push(minijinja::context! {
                name => field("name"),
                organization => present(field("organization")),
                date => date,
            });
        }
        let mut languages = Vec::new();
        for lang in rows("languages_section").await? {
            let field = |name: &str| str_field(&lang, name);
            languages.push(minijinja::context! {
                language => field("language"),
                proficiency => present(field("proficiency")),
            });
        }
        let edit_link = match self
            .linkedin_import(id, user_id, text("source") == Some("linkedin"))
            .await
            .map_err(|e| format!("reading linkedin_imports: {e}"))?
        {
            Some(import) => format!("/linkedin-import/{import}"),
            None => format!("/resumes/{id}/edit"),
        };
        let stamp = |name: &str, with_time: bool| {
            text(name)
                .and_then(|t| strftime(t, with_time))
                .ok_or_else(|| format!("{name} {:?}", text(name)))
        };
        let context = minijinja::context! {
            resume => minijinja::context! {
                id => id,
                target_position => present(text("target_position")),
                email => present(text("email")),
                phone_number => present(text("phone_number")),
                professional_summary => present(text("professional_summary")),
            },
            name_words => views::ruby_split(&name),
            location => location,
            edit_link => edit_link,
            templates => self.templates.clone(),
            experiences => experiences,
            educations => educations,
            skill_groups => skill_groups,
            certifications => certifications,
            languages => languages,
            updated_at => stamp("updated_at", true)?,
            created_at => stamp("created_at", false)?,
        };
        Ok(Page {
            title: name,
            context,
        })
    }

    /// `@resume.linkedin_import_for_edit`'s id: the import `has_one :linkedin_import` finds (no
    /// order), else for a résumé whose source is `linkedin` the user's latest completed import.
    async fn linkedin_import(
        &self,
        id: i64,
        user_id: i64,
        from_linkedin: bool,
    ) -> Result<Option<i64>, sqlx::Error> {
        let own = sqlx::query_scalar::<_, i64>(
            "SELECT \"linkedin_imports\".\"id\" FROM \"linkedin_imports\" \
             WHERE \"linkedin_imports\".\"resume_id\" = $1 LIMIT 1",
        )
        .bind(id)
        .fetch_optional(self.db.pool())
        .await?;
        if own.is_some() || !from_linkedin {
            return Ok(own);
        }
        sqlx::query_scalar::<_, i64>(
            "SELECT \"linkedin_imports\".\"id\" FROM \"linkedin_imports\" \
             WHERE \"linkedin_imports\".\"user_id\" = $1 AND \"linkedin_imports\".\"status\" = 'completed' \
             ORDER BY \"linkedin_imports\".\"created_at\" DESC LIMIT 1",
        )
        .bind(user_id)
        .fetch_optional(self.db.pool())
        .await
    }
}

struct Page {
    title: String,
    context: Value,
}

pub async fn serve(
    show: Arc<ResumeShow>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    // `?format=` read as the path's format, any other plain query key read as Rails reads it
    // (show reads none), and `.xml` answered.
    let (format_param, lenient) = match html::take_query_key(&req, "format") {
        Some((value, rebuilt)) => (value, Some(rebuilt)),
        None => (None, None),
    };
    let read_req = lenient.as_ref().unwrap_or(&req);
    let routed = route_with(req.uri().path()).and_then(|(id, format)| {
        match (format, format_param.as_deref()) {
            (format, None) => Some((id, format)),
            (ShowFormat::Html, Some("json")) => Some((id, ShowFormat::Json)),
            (ShowFormat::Html, Some("xml")) => Some((id, ShowFormat::Xml)),
            _ => None,
        }
    });
    if let Some((id, format)) = routed {
        let harmless: &[&str] = &[html::ANY_QUERY_KEY];
        // The request (its body is not `Sync`) is not borrowed across the queries' `await`.
        // A flash: neither the view nor the JSON reads it, so it stays in the session.
        let read = Visit::read_signed_in_json_flashed_with(
            read_req,
            show.site.keys(),
            format != ShowFormat::Html,
            harmless,
        );
        let base_url = html::base_url(req.headers());
        if let (Some((mut visit, user, _)), Some(base_url)) = (read, base_url) {
            // `respond_to` lists `format.html` first: `*/*` is answered as HTML.
            visit.html_first();
            let fullpath = resume_edit::original_fullpath(req.uri());
            if let Some(response) = show
                .answer(visit, user, id, base_url, fullpath, format)
                .await
            {
                return response;
            }
        }
    }
    original::fallback("resume_show", "declined", State(original), req).await
}

/// The format of `/resumes/:id(.:format)` show answers in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShowFormat {
    Html,
    Json,
    /// `respond_to` has no XML: `ActionController::UnknownFormat`, after `set_resume`.
    Xml,
    /// Any other extension (`.pdf`): `UnknownFormat` too, answered as HTML.
    Other,
}

/// The show route: any segment Rails casts to an id (`record_id`), as HTML, `.json` or `.xml`.
fn route_with(path: &str) -> Option<(i64, ShowFormat)> {
    let rest = path.strip_prefix("/resumes/")?;
    if rest.contains('/') {
        return None;
    }
    let (id, format) = match rest.split_once('.') {
        None => (rest, ShowFormat::Html),
        Some((id, "json")) => (id, ShowFormat::Json),
        Some((id, "xml")) => (id, ShowFormat::Xml),
        Some((id, extension)) if !extension.is_empty() && !extension.contains('.') => {
            (id, ShowFormat::Other)
        }
        Some(_) => return None,
    };
    // `new` is its own route.
    if id.is_empty() || id == "new" {
        return None;
    }
    record_id(id).map(|id| (id, format))
}

/// The résumé id in `/resumes/:id` or `/resumes/:id.json`, plain digits only, as the other
/// résumé units read it.
pub(super) fn route(path: &str) -> Option<(i64, bool)> {
    let rest = path.strip_prefix("/resumes/")?;
    let (id, json) = match rest.strip_suffix(".json") {
        Some(id) => (id, true),
        None => (rest, false),
    };
    plain_id(id).map(|id| (id, json))
}

/// The id `find(params[:id])` looks up: `plain_id`, and also what ActiveModel's integer cast
/// (`to_i`) makes of any other segment: its leading digits (`12abc` is 12), or 0 for none (`abc`; no row has it, so Rails'
/// 404). `None` for a sign, an underscore after the digits (`to_i` reads `1_2` as 12) or an id
/// past `bigint`.
pub(super) fn record_id(id: &str) -> Option<i64> {
    if let Some(id) = plain_id(id) {
        return Some(id);
    }
    if id.is_empty() {
        return None;
    }
    let digits = id.bytes().take_while(u8::is_ascii_digit).count();
    let rest = &id[digits..];
    if rest.starts_with(['+', '-', '_', ' ', '\t', '\n']) || id.starts_with(['+', '-']) {
        return None;
    }
    let digits = id[..digits].trim_start_matches('0');
    if digits.is_empty() {
        return Some(0);
    }
    if digits.len() > 18 {
        return None;
    }
    digits.parse().ok()
}

/// An id of plain digits that fits `bigint`, as Rails reads it too (`12abc` is 12 to Rails).
pub(super) fn plain_id(id: &str) -> Option<i64> {
    let plain = !id.is_empty()
        && id.len() <= 18
        && id.bytes().all(|b| b.is_ascii_digit())
        && !id.starts_with('0');
    if plain { id.parse().ok() } else { None }
}

/// The résumé's row after `set_resume`: the English summary in place of the summary when it is
/// `present?`, and each column as `as_json` types it.
fn resume_fields(row: &str) -> Result<Map<String, Json>, String> {
    let Json::Object(fields) =
        serde_json::from_str::<Json>(row).map_err(|e| format!("row: {e}"))?
    else {
        return Err("a row that is not an object".into());
    };
    let names: Vec<&str> = fields.keys().map(String::as_str).collect();
    let expected: Vec<&str> = RESUME_COLUMNS.iter().map(|(name, _)| *name).collect();
    if names != expected {
        return Err(format!("columns {names:?}"));
    }
    let mut out = Map::with_capacity(fields.len());
    for ((name, kind), (_, value)) in RESUME_COLUMNS.iter().zip(fields) {
        let value = resumes::attribute(*kind, value).map_err(|why| format!("{name}: {why}"))?;
        out.insert((*name).to_string(), value);
    }
    if let Some(english) = present(str_field(&out, "professional_summary_english")) {
        let english = english.to_string();
        out.insert("professional_summary".into(), Json::String(english));
    }
    Ok(out)
}

/// `@resume.as_json(only: [...], methods: [:pdf_url])`.
fn resume_as_json(resume: &Map<String, Json>, id: i64) -> String {
    let mut out: Map<String, Json> = resume
        .iter()
        .take(JSON_COLUMNS)
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    out.insert(
        "pdf_url".into(),
        Json::String(format!("/resumes/{id}/generate_pdf")),
    );
    rails_session::as_json_encode(&Json::Object(out))
}

fn str_field<'a>(fields: &'a Map<String, Json>, name: &str) -> Option<&'a str> {
    fields.get(name).and_then(Json::as_str)
}

/// `presence` of a string: `None` when nil or `blank?` (only whitespace).
pub(super) fn present(text: Option<&str>) -> Option<&str> {
    text.filter(|t| !t.chars().all(char::is_whitespace))
}

/// What `<%= value %>` prints for a decoded JSON scalar (`to_s`): text as it is, a number as Ruby
/// spells it, `true`/`false`, nothing for nil. `None` for a list or a hash.
fn erb_text(value: &Json) -> Option<String> {
    match value {
        Json::String(text) => Some(text.clone()),
        Json::Null => Some(String::new()),
        Json::Bool(flag) => Some(flag.to_string()),
        Json::Number(n) if n.is_i64() || n.is_u64() => Some(n.to_string()),
        Json::Number(n) => n
            .as_f64()
            .filter(|f| f.abs() < 1e19)
            .map(crate::effects::as_json::ruby_float),
        Json::Array(_) | Json::Object(_) => None,
    }
}

/// What the view prints for one skill: `skill.skill_names.presence || [skill.name].compact`.
/// `Err` for names that are not a list of strings (Ruby would print them otherwise, or raise).
fn skill_items(skill: &Map<String, Json>) -> Result<Vec<String>, String> {
    match skill.get("skill_names") {
        Some(Json::Array(names)) if !names.is_empty() => names
            .iter()
            .map(|name| erb_text(name).ok_or_else(|| format!("skill name {name}")))
            .collect(),
        None | Some(Json::Null) | Some(Json::Array(_)) => match skill.get("name") {
            Some(Json::String(name)) => Ok(vec![name.clone()]),
            None | Some(Json::Null) => Ok(Vec::new()),
            Some(other) => Err(format!("skill name {other}")),
        },
        Some(other) => Err(format!("skill names {other}")),
    }
}

/// `ResumesHelper#parse_date` for the shapes it names, as (year, month, day): `Ok(None)` where it
/// answers nil, `Err` for text it hands to `Date.parse` (or reads across lines), which Rails
/// answers.
fn parse_date(value: Option<&str>) -> Result<Option<(i32, u32, u32)>, String> {
    let Some(value) = present(value) else {
        return Ok(None);
    };
    let value = views::ruby_strip(value);
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let b = value.as_bytes();
    let month = |m: &str| m.parse::<u32>().ok().filter(|m| (1..=12).contains(m));
    if value.contains('\n') {
        return Err(format!("date {value:?}"));
    }
    // "YYYY-MM": Date.strptime(value, "%Y-%m").
    if b.len() == 7 && digits(&value[..4]) && b[4] == b'-' && digits(&value[5..]) {
        return Ok(month(&value[5..]).map(|m| (value[..4].parse().unwrap_or(0), m, 1)));
    }
    // "YYYY-MM-DD": Date.parse, which reads dates before the Gregorian reform as Julian.
    if b.len() == 10
        && digits(&value[..4])
        && b[4] == b'-'
        && digits(&value[5..7])
        && b[7] == b'-'
        && digits(&value[8..])
    {
        let year: i32 = value[..4].parse().unwrap_or(0);
        if year < 1583 {
            return Err(format!("date {value:?}"));
        }
        let day: u32 = value[8..].parse().unwrap_or(0);
        return Ok(month(&value[5..7])
            .filter(|&m| day >= 1 && day <= days_in_month(year, m))
            .map(|m| (year, m, day)));
    }
    // "MM/YYYY": Date.strptime(value, "%m/%Y").
    if b.len() == 7 && digits(&value[..2]) && b[2] == b'/' && digits(&value[3..]) {
        return Ok(month(&value[..2]).map(|m| (value[3..].parse().unwrap_or(0), m, 1)));
    }
    // "YYYY": Date.new(year, 1, 1).
    if b.len() == 4 && digits(value) {
        return Ok(Some((value.parse().unwrap_or(0), 1, 1)));
    }
    // Anything else: Date.parse, for the shapes `date_parse` reads as Ruby does.
    match date_parse(value, today_year()) {
        Some(parsed) => Ok(parsed),
        // A shape Rust does not read: the helper's nil (no date shown), where Ruby's
        // `Date._parse` might have found one.
        None => Ok(None),
    }
}

/// This year by the wall clock (UTC), which `Date.parse` takes when the text has no year.
fn today_year() -> i32 {
    let days = crate::headers::unix_seconds(std::time::SystemTime::now()).div_euclid(86_400);
    i32::try_from(crate::headers::civil_from_days(days).0).unwrap_or(1970)
}

/// `Date.parse(value)` (stripped, one line) for the shapes CVs hold, as (year, month, day):
/// `Some(None)` for `Date::Error` (the helper's nil), `None` for any other shape. Read as
/// `Date._parse` reads them: an English month name by its first three letters (`Marchy`, `Sept`,
/// `Mar.`) with a four-digit year before or after it and an optional day (`1 March 2020`,
/// `March 1, 2020`, `Jan-2020`, `2020 March`), or alone (this year); `YYYY/M` and `YYYY/M/D`;
/// `M/YYYY`; and `YYYY-MM-DD` followed by anything after a space or `T`. A missing day is the
/// first. Years before 1583 (Julian to Ruby) are left alone.
fn date_parse(value: &str, this_year: i32) -> Option<Option<(i32, u32, u32)>> {
    use std::sync::OnceLock;
    static SHAPES: OnceLock<[regex::Regex; 7]> = OnceLock::new();
    let shapes = SHAPES.get_or_init(|| {
        [
            r"^(?P<mon>[A-Za-z]{3,})\.?[\s,-]*(?P<year>\d{4})$",
            r"^(?P<year>\d{4})\s+(?P<mon>[A-Za-z]{3,})\.?$",
            r"^(?P<day>\d{1,2})\s+(?P<mon>[A-Za-z]{3,})\.?,?\s+(?P<year>\d{4})$",
            r"^(?P<mon>[A-Za-z]{3,})\.?\s+(?P<day>\d{1,2}),?\s+(?P<year>\d{4})$",
            r"^(?P<mon>[A-Za-z]{3,})\.?$",
            r"^(?P<year>\d{4})/(?P<month>\d{1,2})(?:/(?P<day>\d{1,2}))?$",
            r"^(?P<month>\d{1,2})/(?P<year>\d{4})$",
        ]
        .map(|shape| regex::Regex::new(shape).expect("a date shape"))
    });
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let b = value.as_bytes();
    // "YYYY-MM-DD" and a time (or anything) after it.
    let captures = if b.len() > 10
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
        && matches!(b[10], b' ' | b'T')
    {
        (
            value[..4].parse::<i32>().ok()?,
            value[5..7].parse::<u32>().ok()?,
            value[8..10].parse::<u32>().ok()?,
        )
    } else {
        let found = shapes.iter().find_map(|shape| shape.captures(value))?;
        let month = match found.name("mon") {
            Some(name) => {
                let name = name.as_str().to_ascii_lowercase();
                let at = MONTHS.iter().position(|m| name.starts_with(m))?;
                u32::try_from(at).ok()? + 1
            }
            None => found.name("month")?.as_str().parse().ok()?,
        };
        let year = match found.name("year") {
            Some(year) => year.as_str().parse().ok()?,
            None => this_year,
        };
        let day = match found.name("day") {
            Some(day) => day.as_str().parse().ok()?,
            None => 1,
        };
        (year, month, day)
    };
    let (year, month, day) = captures;
    if year < 1583 {
        return None;
    }
    let valid = (1..=12).contains(&month) && day >= 1 && day <= days_in_month(year, month);
    Some(valid.then_some((year, month, day)))
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// `format_date(value)` (`%m/%Y`) or `format_date(value, :year)` (`%Y`).
fn format_date(value: Option<&str>, year_only: bool) -> Result<Option<String>, String> {
    Ok(parse_date(value)?.map(|(year, month, _)| {
        if year_only {
            format!("{year:04}")
        } else {
            format!("{month:02}/{year:04}")
        }
    }))
}

/// `date_range(start, end, is_current, format).presence || '—'`: never blank, as the helper
/// always has an end.
fn date_range(
    start: Option<&str>,
    end: Option<&str>,
    is_current: bool,
    year_only: bool,
) -> Result<String, String> {
    let start = format_date(start, year_only)?;
    let end = if is_current {
        UNTIL_NOW.to_string()
    } else {
        format_date(end, year_only)?.unwrap_or_else(|| UNTIL_NOW.to_string())
    };
    Ok(match start {
        Some(start) => format!("{start} - {end}"),
        None => end,
    })
}

/// `strftime("%d/%m/%Y %H:%M")` (or `"%d/%m/%Y"`) of a UTC time `as_json` printed
/// (`2026-11-01T09:30:15.123Z`).
fn strftime(xmlschema: &str, with_time: bool) -> Option<String> {
    let b = xmlschema.as_bytes();
    if b.len() < 16 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' {
        return None;
    }
    let (year, month, day) = (&xmlschema[..4], &xmlschema[5..7], &xmlschema[8..10]);
    let date = format!("{day}/{month}/{year}");
    Some(if with_time {
        format!("{date} {}", &xmlschema[11..16])
    } else {
        date
    })
}

/// `AtsTemplatePdfService.template_catalog`'s keys and names: the classes
/// `AtsStylePresets::AtsStyleCatalog.styles` lists, in order, each from its own file
/// (`def self.key = "..."`, `def self.display_name = "..."`), as ported (`crate::ported`).
pub(crate) fn template_catalog() -> Result<Vec<(String, String)>, String> {
    let styles = crate::ported::pairs("ats_templates")?;
    if styles.is_empty() {
        return Err("ported.json: no ATS templates".into());
    }
    Ok(styles)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_any_extension_as_respond_to_reads_it() {
        assert_eq!(route_with("/resumes/12.json"), Some((12, ShowFormat::Json)));
        assert_eq!(route_with("/resumes/12.xml"), Some((12, ShowFormat::Xml)));
        // A hand-edited `.pdf`: `UnknownFormat` (406), never a decline.
        assert_eq!(route_with("/resumes/12.pdf"), Some((12, ShowFormat::Other)));
        assert_eq!(route_with("/resumes/12."), None);
        assert_eq!(route_with("/resumes/12.a.b"), None);
    }

    #[test]
    fn routes_plain_ids_and_the_json_extension() {
        assert_eq!(route("/resumes/12"), Some((12, false)));
        assert_eq!(route("/resumes/12.json"), Some((12, true)));
        for path in [
            "/resumes/12abc",
            "/resumes/012",
            "/resumes/",
            "/resumes/12.xml",
            "/resumes/12/edit",
            "/resumes/new",
            "/resumes/9999999999999999999",
        ] {
            assert_eq!(route(path), None, "{path}");
        }
    }

    #[test]
    fn dates_as_date_parse_reads_them() {
        let parse = |text| date_parse(text, 2026);
        for (text, want) in [
            ("March 2020", Some((2020, 3, 1))),
            ("mar 2020", Some((2020, 3, 1))),
            ("Sept 2020", Some((2020, 9, 1))),
            ("Mar. 2020", Some((2020, 3, 1))),
            ("Marchy 2020", Some((2020, 3, 1))),
            ("Jan-2020", Some((2020, 1, 1))),
            ("2020 March", Some((2020, 3, 1))),
            ("1 March 2020", Some((2020, 3, 1))),
            ("March 1, 2020", Some((2020, 3, 1))),
            ("June", Some((2026, 6, 1))),
            ("2021/3", Some((2021, 3, 1))),
            ("2022/1", Some((2022, 1, 1))),
            ("3/2020", Some((2020, 3, 1))),
            ("2020-03-15T10:00:00Z", Some((2020, 3, 15))),
            ("2020-06-15 extra", Some((2020, 6, 15))),
        ] {
            assert_eq!(parse(text), Some(want), "{text}");
        }
        assert_eq!(parse("13/2020"), Some(None));
        assert_eq!(parse("Feb 30, 2020"), Some(None));
        for text in ["present", "Q1 2020", "03.2020", "20-01", "abc 2020"] {
            assert_eq!(parse(text), None, "{text}");
        }
    }

    #[test]
    fn dates_as_resumes_helper_formats_them() {
        let range = |s: Option<&str>, e: Option<&str>, current: bool, year: bool| {
            date_range(s, e, current, year)
        };
        assert_eq!(
            range(Some("2022-03"), None, true, false).as_deref(),
            Ok("03/2022 - حتى الآن")
        );
        assert_eq!(
            range(Some("2019-01"), Some("2022-02"), false, false).as_deref(),
            Ok("01/2019 - 02/2022")
        );
        assert_eq!(
            range(Some(" 2014-09-01 "), Some("06/2018"), false, true).as_deref(),
            Ok("2014 - 2018")
        );
        assert_eq!(
            range(Some("2012"), None, false, true).as_deref(),
            Ok("2012 - حتى الآن")
        );
        assert_eq!(range(None, None, false, false).as_deref(), Ok("حتى الآن"));
        assert_eq!(
            range(Some("2022-13"), Some("2023-02-30"), false, false).as_deref(),
            Ok("حتى الآن")
        );
        assert_eq!(
            range(Some("2024-02-29"), None, false, false).as_deref(),
            Ok("02/2024 - حتى الآن")
        );
        assert_eq!(
            range(Some("March 2020"), None, false, false).as_deref(),
            Ok("03/2020 - حتى الآن")
        );
        // A shape Rust does not read is the helper's nil (no date shown).
        assert_eq!(
            range(Some("2020-1"), None, false, false).as_deref(),
            Ok("حتى الآن")
        );
        for unsure in ["2020-03\nx", "1500-02-29"] {
            assert!(range(Some(unsure), None, false, false).is_err(), "{unsure}");
        }
        assert_eq!(format_date(Some("\u{a0}"), false), Ok(None));
    }

    #[test]
    fn footer_dates_as_strftime_prints_them() {
        assert_eq!(
            strftime("2026-11-01T09:32:15.123Z", true).as_deref(),
            Some("01/11/2026 09:32")
        );
        assert_eq!(
            strftime("2026-11-01T09:32:15.123Z", false).as_deref(),
            Some("01/11/2026")
        );
    }

    #[test]
    fn skills_print_their_names_or_their_legacy_name() {
        let skill = |json: Json| json.as_object().expect("a map").clone();
        assert_eq!(
            skill_items(&skill(
                serde_json::json!({"skill_names": ["a", "b"], "name": "x"})
            )),
            Ok(vec!["a".to_string(), "b".to_string()])
        );
        assert_eq!(
            skill_items(&skill(serde_json::json!({"skill_names": [], "name": "x"}))),
            Ok(vec!["x".to_string()])
        );
        assert_eq!(
            skill_items(&skill(
                serde_json::json!({"skill_names": null, "name": null})
            )),
            Ok(Vec::new())
        );
        assert!(skill_items(&skill(serde_json::json!({"skill_names": "a"}))).is_err());
        assert_eq!(
            skill_items(&skill(serde_json::json!({"skill_names": [1, true, null]}))),
            Ok(vec!["1".to_string(), "true".to_string(), String::new()])
        );
        assert!(skill_items(&skill(serde_json::json!({"skill_names": [{"a": 1}]}))).is_err());
    }

    #[test]
    fn the_json_lists_the_header_fields_and_the_pdf_url() {
        let row = r#"{"id":7,"complete_name":"Sara <Dev>","email":null,"phone_number":null,"city":null,"country":null,"professional_summary":"ملخص","professional_summary_english":"Builds.","created_at":"2026-11-01T09:31:15.123456","updated_at":"2026-11-01T09:32:15","target_position":null,"source":"manual"}"#;
        let resume = resume_fields(row).expect("a résumé");
        assert_eq!(
            resume_as_json(&resume, 7),
            r#"{"id":7,"complete_name":"Sara \u003cDev\u003e","email":null,"phone_number":null,"city":null,"country":null,"professional_summary":"Builds.","professional_summary_english":"Builds.","created_at":"2026-11-01T09:31:15.123Z","updated_at":"2026-11-01T09:32:15.000Z","pdf_url":"/resumes/7/generate_pdf"}"#
        );
    }

    #[test]
    fn reads_the_ats_templates_from_the_presets() {
        let templates = template_catalog().expect("the style presets");
        assert_eq!(
            templates.first(),
            Some(&(
                "original_classic".to_string(),
                "Original Classic (Legacy)".to_string()
            ))
        );
        assert!(templates.len() >= 2, "{templates:?}");
    }
}
