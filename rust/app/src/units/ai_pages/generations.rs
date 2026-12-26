//! The job-tailored CV pages (`CvGenerationsController`), for a signed-in user, in the app layout
//! (`units::app_page`):
//!
//! - `GET /cv_generations` (`#index`): the user's AI generations (`ai_generated.recent
//!   .without_pdf_data`, filtered by a plain `resume_id`), each with its `button_to` forms.
//! - `GET /cv_generations/new` (`#new`): the page the React generator (`entrypoints/cv_generation.jsx`,
//!   Vite) mounts on, with the ATS templates (`ats_template_options_for_cv_generation`) and the
//!   `template` and `job_title` the link brought.
//! - `GET /cv_generations/:id` (`#show`): one of the user's generations; another's or none is
//!   Rails' 404 page (`RecordNotFound`).
//! - `GET /cv_generations/:id/edit` and `PATCH`/`PUT /cv_generations/:id`: the routes exist
//!   (`resources :cv_generations`) but the controller has no `edit` or `update`, so Rails answers
//!   `ActionNotFound` with its 404 page before any callback (no session is read or written).
//!
//! index and new first run `ensure_user_has_resume`: without a saved CV (`resumes.not_drafts`) the
//! user is sent to `/resumes/new` with the `resume.need_resume_for_job` alert.
//!
//! Rails keeps: what `units::app_page` and `html::Visit` leave to it (signed out, a flash unless
//! there is no Rails, `Visit::read_signed_in_flashed`, other query keys, JSON, browsers, Billing
//! on), `?recent_with_pdf` (JSON), an id or `resume_id` that is
//! not plain digits, two generations made at the same instant (their order is the database's), a
//! status outside the model's, and stored values Rust cannot be sure Ruby prints the same: a
//! `draft_data` that is not an object, a `saved_at` that is not an ISO 8601 time, a `pdf_size`
//! that is not an integer, or a draft's `resume_id` that is not a plain id.

use std::path::Path;

use axum::extract::Request;
use axum::http::Method;
use axum::middleware::Next;
use axum::response::Response;
use minijinja::Value;
use serde_json::{Map, Value as Json};
use sha2::{Digest, Sha256};

use super::super::app_page::{self, AppPage, Page, Viewer};
use super::super::html::assets::ViteTag;
use super::super::html::{self, Visit};
use super::human_size;
#[cfg(test)]
use super::read_constant;
use crate::headers;
use crate::rails_session::{self, WardenUser};

/// Kill switch: `RUST_ANYTHING_UNIT_CV_GENERATION_PAGES=original` leaves these pages to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_CV_GENERATION_PAGES";

/// `current_user.resumes.not_drafts.exists?`.
pub(super) const HAS_RESUME_SQL: &str = "SELECT EXISTS (SELECT 1 FROM \"resumes\" \
     WHERE \"resumes\".\"user_id\" = $1 AND \"resumes\".\"is_draft\" = FALSE)";

/// What the pages read of a generation: `metadata` without `pdf_data` (`without_pdf_data`), and
/// whether `pdf_data` is a non-blank string (`metadata["pdf_data"].present?`, show only).
macro_rules! columns {
    () => {
        "\"id\", \"resume_id\", \"job_description\", \"generated_content\", \
         \"status\", \"tokens_used\", \"is_draft\", \"ai_model\", \"draft_data\"::text, \
         (\"metadata\"::jsonb - 'pdf_data')::text, \
         json_typeof(\"metadata\" -> 'pdf_data'), \
         coalesce((\"metadata\" ->> 'pdf_data') !~ '^[[:space:]]*$', FALSE), \
         to_char(\"created_at\", 'YYYY-MM-DD HH24:MI'), to_char(\"updated_at\", 'YYYY-MM-DD HH24:MI'), \
         to_char(\"created_at\", 'YYYY-MM-DD HH24:MI:SS.US')"
    };
}

/// `current_user.cv_generations.ai_generated.recent.without_pdf_data`, and `.where(resume_id:)`
/// when `$2` is not null.
const INDEX_SQL: &str = concat!(
    "SELECT ",
    columns!(),
    " FROM \"cv_generations\" WHERE \"cv_generations\".\"user_id\" = $1 \
     AND (cv_generations.ai_model IS DISTINCT FROM 'cv_builder') \
     AND ($2::bigint IS NULL OR \"cv_generations\".\"resume_id\" = $2) \
     ORDER BY \"cv_generations\".\"created_at\" DESC"
);

/// `current_user.cv_generations.find(params[:id])`.
const SHOW_SQL: &str = concat!(
    "SELECT ",
    columns!(),
    " FROM \"cv_generations\" WHERE \"cv_generations\".\"user_id\" = $1 \
     AND \"cv_generations\".\"id\" = $2 LIMIT 1"
);

type Row = (
    i64,
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i32>,
    bool,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    bool,
    String,
    String,
    String,
);

/// The page Rust answers, from the path and method.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Action {
    Index,
    New,
    Show(i64),
    /// `edit` or `update`: no such action.
    Missing,
}

pub struct Generations {
    pdf_preview: ViteTag,
    cv_generation: ViteTag,
    /// `ats_template_options_for_cv_generation` without its texts: each key and its preview URLs
    /// (thumb, thumb@2x, full).
    templates: Vec<(String, [String; 3])>,
    /// `CvGeneration::MAX_PROCESSING_TIME` in seconds.
    max_processing: u64,
    /// `Billing::UsageGate.cost(:job_based_generation)`.
    regenerate_cost: i64,
}

struct Read {
    visit: Visit,
    user: WardenUser,
    /// `flash[:alert]`: a flashed session only with no Rails behind the front door.
    flash_alert: Option<String>,
    action: Action,
    base_url: String,
    fullpath: String,
}

impl Generations {
    pub fn load(
        root: &Path,
        page: &AppPage,
        var: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Self, String> {
        // `StaleWorkSweeperJob::STALE_AFTER` and `UsageGate::COSTS[:job_based_generation]`.
        let stale = crate::ported::integer("stale_after_minutes")?;
        let regenerate_cost = crate::ported::integer("regenerate_cost")?;
        Ok(Self {
            pdf_preview: page.vite_tag("entrypoints/pdf_preview.js")?,
            cv_generation: page.vite_tag("entrypoints/cv_generation.jsx")?,
            templates: ats_templates(root, var)?,
            max_processing: u64::try_from(stale + 10).map_err(|e| e.to_string())? * 60,
            regenerate_cost,
        })
    }

    /// The page, or Rails' answer when Rust leaves the request to it.
    pub async fn serve(&self, page: &AppPage, req: Request, next: Next) -> Response {
        if let Some(read) = read(page, &req)
            && let Some(response) = self.answer(page, read).await
        {
            return response;
        }
        next.run(req).await
    }

    async fn answer(&self, page: &AppPage, read: Read) -> Option<Response> {
        let Read {
            mut visit,
            user,
            flash_alert,
            action,
            base_url,
            fullpath,
        } = read;
        if action == Action::Missing {
            return Some(page.not_found(&visit));
        }
        let viewer = page.viewer(SWITCH, &mut visit, &user).await?;
        if matches!(action, Action::Index | Action::New) {
            let has_resume: bool = sqlx::query_scalar(HAS_RESUME_SQL)
                .bind(viewer.user.id)
                .fetch_one(page.db.pool())
                .await
                .map_err(|why| eprintln!("front door: {SWITCH}: finding a résumé: {why}"))
                .ok()?;
            if !has_resume {
                let alert = page
                    .site
                    .views
                    .text(visit.locale, "resume.need_resume_for_job")
                    .ok()?;
                visit.set_flash("alert", alert);
                return visit.redirect(&page.site, &format!("{base_url}/resumes/new"));
            }
        }
        // Each view reads `flash` (shared/flash_alert): `commit_flash` drops what it loaded.
        visit.sweep_flash();
        visit.print_tokens()?;
        let parts = Parts {
            page,
            viewer,
            flash_alert,
            base_url,
            fullpath,
        };
        match action {
            Action::Index => self.index(visit, parts).await,
            Action::New => self.new_page(visit, parts),
            Action::Show(id) => self.show(visit, parts, id).await,
            Action::Missing => None,
        }
    }

    async fn index(&self, visit: Visit, parts: Parts<'_>) -> Option<Response> {
        let resume_id = match visit.param("resume_id") {
            None | Some(None) => None,
            Some(Some(id)) if app_page::blank(id) => None,
            Some(Some(id)) => Some(app_page::plain_id(id)?),
        };
        let rows: Vec<Row> = sqlx::query_as(INDEX_SQL)
            .bind(parts.viewer.user.id)
            .bind(resume_id)
            .fetch_all(parts.page.db.pool())
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: reading the generations: {why}"))
            .ok()?;
        if rows.windows(2).any(|pair| pair[0].14 == pair[1].14) {
            return None;
        }
        let mut generations = Vec::with_capacity(rows.len());
        for row in rows {
            generations.push(generation(&visit, row, false)?);
        }
        let views = &parts.page.site.views;
        let content = views
            .render(
                "cv_generations/index.html",
                visit.context(minijinja::context! {
                    generations,
                    flash_alert => parts.flash_alert.clone(),
                }),
            )
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .ok()?;
        let title = views
            .text(visit.locale, "ux_i18n2.cv_generations.index.title")
            .ok()?;
        let route = "CvGenerationsController#index";
        parts.respond(visit, route, title, content, &[], long_page())
    }

    fn new_page(&self, visit: Visit, parts: Parts<'_>) -> Option<Response> {
        let views = &parts.page.site.views;
        let locale = visit.locale;
        let text = |key: &str| views.text(locale, key).ok();
        let mut templates = Vec::with_capacity(self.templates.len());
        for (key, [thumb, thumb_2x, full]) in &self.templates {
            let mut item = Map::new();
            item.insert("key".into(), Json::String(key.clone()));
            let name = text(&format!("cv_generation.ats.{key}.name"))?;
            item.insert("name".into(), Json::String(name));
            let description = text(&format!("cv_generation.ats.{key}.description"))?;
            item.insert("description".into(), Json::String(description));
            item.insert("preview_url".into(), Json::String(full.clone()));
            item.insert("thumb_url".into(), Json::String(thumb.clone()));
            item.insert("thumb_2x_url".into(), Json::String(thumb_2x.clone()));
            item.insert("full_url".into(), Json::String(full.clone()));
            templates.push(Json::Object(item));
        }
        let wanted = visit.param("template").flatten().unwrap_or_default();
        let default = self
            .templates
            .iter()
            .find(|(key, _)| key == wanted)
            .or(self.templates.first())
            .map(|(key, _)| key.clone())?;
        let prefill = match visit.param("job_title") {
            Some(Some(title)) => Some(squish(title).chars().take(200).collect::<String>()),
            _ => None,
        }
        .filter(|title| !title.is_empty());
        let content = views
            .render(
                "cv_generations/new.html",
                visit.context(minijinja::context! {
                    flash_alert => parts.flash_alert.clone(),
                    prefill_job_title => prefill,
                    max_wait_seconds => self.max_processing,
                    ats_templates_json => rails_session::as_json_encode(&Json::Array(templates)),
                    default_ats_template_json => rails_session::as_json_encode(&Json::String(default)),
                }),
            )
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .ok()?;
        let head = views
            .render(
                "cv_generations/_new_head.html",
                visit.context(minijinja::context! {
                    pdf_preview_tag => self.pdf_preview.html.clone(),
                    cv_generation_tag => self.cv_generation.html.clone(),
                }),
            )
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .ok()?;
        let title = text("cv_generation.page_title")?;
        let extra = minijinja::value::merge_maps([
            long_page(),
            minijinja::context! {
                head => Value::from_safe_string(head),
                description => text("cv_generation.page_description")?,
            },
        ]);
        let links = [
            self.pdf_preview.link.as_str(),
            self.cv_generation.link.as_str(),
        ];
        let route = "CvGenerationsController#new";
        parts.respond(visit, route, title, content, &links, extra)
    }

    async fn show(&self, visit: Visit, parts: Parts<'_>, id: i64) -> Option<Response> {
        let row: Option<Row> = sqlx::query_as(SHOW_SQL)
            .bind(parts.viewer.user.id)
            .bind(id)
            .fetch_optional(parts.page.db.pool())
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding generation {id}: {why}"))
            .ok()?;
        let Some(row) = row else {
            return Some(parts.page.not_found(&visit));
        };
        let generation = generation(&visit, row, true)?;
        let is_true = |name: &str| generation.get_attr(name).ok().is_some_and(|v| v.is_true());
        let pdf_preview = is_true("pdf_data") && is_true("pdf");
        let views = &parts.page.site.views;
        let content = views
            .render(
                "cv_generations/show.html",
                visit.context(minijinja::context! {
                    flash_alert => parts.flash_alert.clone(),
                    generation,
                    max_attempts => self.max_processing.div_ceil(4),
                    regenerate_cost => self.regenerate_cost,
                }),
            )
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .ok()?;
        let title = views
            .text_with(
                visit.locale,
                "ux_i18n2.cv_generations.show.title",
                &[("id", id.to_string())],
            )
            .ok()?;
        let preview_link = [self.pdf_preview.link.as_str()];
        let (extra, links): (Value, &[&str]) = if pdf_preview {
            // `content_for :head` captured inside the view, at its indentation there.
            let head = format!("            {}\n", self.pdf_preview.html);
            let extra = minijinja::value::merge_maps([
                long_page(),
                minijinja::context! { head => Value::from_safe_string(head) },
            ]);
            (extra, &preview_link[..])
        } else {
            (long_page(), &[])
        };
        let route = "CvGenerationsController#show";
        parts.respond(visit, route, title, content, links, extra)
    }
}

/// The parts every page shares on its way to the layout.
struct Parts<'a> {
    page: &'a AppPage,
    viewer: Viewer,
    flash_alert: Option<String>,
    base_url: String,
    fullpath: String,
}

impl Parts<'_> {
    fn respond(
        self,
        visit: Visit,
        route: &'static str,
        title: String,
        content: String,
        links: &[&str],
        extra: Value,
    ) -> Option<Response> {
        let page = Page {
            route,
            title,
            content,
            base_url: self.base_url,
            fullpath: self.fullpath,
            view_links: links,
        };
        self.page.respond_with(visit, self.viewer, page, extra)
    }
}

/// `content_for :body_class, "sr-app-long"` and `:ambient_scrolls, true`.
pub(super) fn long_page() -> Value {
    minijinja::context! { body_class => "sr-app-long", ambient_scrolls => true }
}

/// What the request asks for, read without holding it across an `await`.
fn read(page: &AppPage, req: &Request) -> Option<Read> {
    let path = req.uri().path();
    let rest = path.strip_prefix("/cv_generations")?;
    let segments: Vec<&str> = rest.split('/').skip(1).collect();
    let method = req.method();
    let get = method == Method::GET || method == Method::HEAD;
    let update = method == Method::PATCH || method == Method::PUT;
    let (action, harmless): (Action, &[&str]) = match (rest, segments.as_slice()) {
        ("", _) if get => (Action::Index, &["resume_id"]),
        (_, ["new"]) if get => (Action::New, &["template", "job_title", "cv_generation_id"]),
        (_, [id]) if get => (Action::Show(app_page::plain_id(id)?), &[]),
        (_, [id, "edit"]) if get => {
            app_page::plain_id(id)?;
            (Action::Missing, &[])
        }
        (_, [id]) if update => {
            app_page::plain_id(id)?;
            (Action::Missing, &[])
        }
        _ => return None,
    };
    let keys = page.site.keys();
    let (visit, user, flash_alert) = if update {
        let (visit, user) = Visit::read_signed_in_write(req, keys)?;
        (visit, user, None)
    } else {
        let (visit, user, flash) = Visit::read_signed_in_flashed(req, keys, harmless)?;
        (visit, user, flash.alert)
    };
    Some(Read {
        visit,
        user,
        flash_alert,
        action,
        base_url: html::base_url(req.headers())?,
        fullpath: app_page::original_fullpath(req.uri()),
    })
}

/// One generation as the views read it. `show` reads `pdf_ready` as show.html.erb does
/// (`present?` and not `"false"`), the index as index.html.erb does (any truthy value).
fn generation(visit: &Visit, row: Row, show: bool) -> Option<Value> {
    let (
        id,
        resume_id,
        job_description,
        generated_content,
        status,
        tokens_used,
        is_draft,
        ai_model,
        draft_data,
        metadata,
        pdf_data_type,
        pdf_data_present,
        created,
        updated,
        _,
    ) = row;
    let status = status?;
    if !["processing", "completed", "failed", "cancelled", "draft"].contains(&status.as_str()) {
        return None;
    }
    let draft = is_draft || status == "draft";
    let present = |text: Option<String>| text.filter(|text| !app_page::blank(text));
    let draft_data = match draft_data {
        Some(text) => serde_json::from_str::<Json>(&text).ok()?,
        None => Json::Null,
    };
    let saved_draft = match (&draft_data, draft) {
        (Json::Object(data), true) if !data.is_empty() => Some(saved_draft(data, show)?),
        (Json::Object(_) | Json::Null, _) => None,
        _ => return None,
    };
    let metadata = match metadata {
        Some(text) => serde_json::from_str::<Json>(&text).ok()?,
        None => Json::Null,
    };
    let metadata = match metadata {
        Json::Object(map) => map,
        Json::Null => Map::new(),
        _ => return None,
    };
    let pdf_generated = metadata.get("pdf_generated").unwrap_or(&Json::Null);
    let pdf_ready = if show {
        present_json(pdf_generated) && pdf_generated.as_str() != Some("false")
    } else {
        !matches!(pdf_generated, Json::Null | Json::Bool(false))
    };
    let pdf = if pdf_ready {
        let size = match metadata.get("pdf_size") {
            None | Some(Json::Null) => String::new(),
            Some(Json::Number(n)) => human_size(n.as_i64()?),
            Some(_) => return None,
        };
        let filename = match metadata.get("pdf_filename") {
            None | Some(Json::Null) => String::new(),
            Some(Json::String(name)) => name.clone(),
            Some(Json::Number(n)) if n.is_i64() => n.to_string(),
            Some(_) => return None,
        };
        Some(minijinja::context! { size, filename })
    } else {
        None
    };
    let pdf_error = match metadata.get("pdf_error") {
        None | Some(Json::Null) => None,
        Some(Json::String(error)) => present(Some(error.clone())),
        Some(_) if !show => None,
        Some(_) => return None,
    };
    let pdf_data = match pdf_data_type.as_deref() {
        None | Some("null") => false,
        Some("string") => pdf_data_present,
        Some(_) if !show => false,
        Some(_) => return None,
    };
    let path = format!("/cv_generations/{id}");
    Some(minijinja::context! {
        id,
        status,
        chip_status => if draft { "draft".to_string() } else { status.clone() },
        draft,
        created,
        updated,
        tokens_used,
        ai_model => present(ai_model),
        resume_id,
        job_description => present(job_description),
        generated_content => present(generated_content),
        saved_draft,
        pdf,
        pdf_error,
        pdf_data,
        resume_draft_token => visit.form_token(&format!("{path}/resume_draft"), "post"),
        retry_token => visit.form_token(&format!("{path}/retry"), "post"),
        cancel_token => visit.form_token(&format!("{path}/cancel"), "post"),
        regenerate_token => visit.form_token(&format!("{path}/regenerate"), "post"),
        delete_token => visit.form_token(&path, "delete"),
    })
}

/// A draft's `draft_data`, as the views print it.
fn saved_draft(data: &Map<String, Json>, show: bool) -> Option<Value> {
    let saved_at = match data.get("saved_at") {
        None | Some(Json::Null) => None,
        Some(Json::String(text)) if text.is_empty() => None,
        Some(Json::String(text)) => Some(utc_stamp(text)?),
        Some(_) => return None,
    };
    let job_description = match data.get("job_description") {
        None | Some(Json::Null) => None,
        Some(Json::String(text)) if app_page::blank(text) => None,
        Some(Json::String(text)) => Some(text.clone()),
        Some(_) => return None,
    };
    let resume_id = match data.get("resume_id") {
        None | Some(Json::Null) | Some(Json::Bool(false)) => None,
        Some(Json::Number(n)) if n.as_i64().is_some_and(|n| n > 0) => Some(n.to_string()),
        // The index prints it as text; show links to it, which needs a plain id.
        Some(Json::String(text)) if !show || app_page::plain_id(text).is_some() => {
            Some(text.clone())
        }
        Some(_) => return None,
    };
    Some(minijinja::context! { saved_at, job_description, resume_id })
}

/// Ruby's `present?` of a JSON value.
fn present_json(value: &Json) -> bool {
    match value {
        Json::Null | Json::Bool(false) => false,
        Json::Bool(true) | Json::Number(_) => true,
        Json::String(text) => !app_page::blank(text),
        Json::Array(items) => !items.is_empty(),
        Json::Object(map) => !map.is_empty(),
    }
}

/// `Time.zone.parse(text).strftime("%Y-%m-%d %H:%M")` in UTC, for the ISO 8601 times
/// `save_draft` writes (`Time.current.iso8601`): `YYYY-MM-DDTHH:MM:SS`, optional fraction, then
/// `Z` or `±HH:MM`. Anything else: `None` (Rails keeps the page).
pub(super) fn utc_stamp(text: &str) -> Option<String> {
    let b = text.as_bytes();
    let digits = |range: std::ops::Range<usize>| -> Option<i64> {
        let part = text.get(range)?;
        if part.bytes().all(|c| c.is_ascii_digit()) {
            part.parse().ok()
        } else {
            None
        }
    };
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' {
        return None;
    }
    if b[13] != b':' || b[16] != b':' {
        return None;
    }
    let (year, month, day) = (digits(0..4)?, digits(5..7)?, digits(8..10)?);
    let (hour, minute, second) = (digits(11..13)?, digits(14..16)?, digits(17..19)?);
    let mut rest = &text[19..];
    if let Some(fraction) = rest.strip_prefix('.') {
        let end = fraction.find(|c: char| !c.is_ascii_digit())?;
        if end == 0 {
            return None;
        }
        rest = &fraction[end..];
    }
    let offset = match rest {
        "Z" => 0,
        _ => {
            let sign = match rest.as_bytes().first()? {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            let zone = &rest[1..];
            if zone.len() != 5 || zone.as_bytes()[2] != b':' {
                return None;
            }
            let h: i64 = zone[..2].parse().ok()?;
            let m: i64 = zone[3..].parse().ok()?;
            sign * (h * 60 + m)
        }
    };
    if !(1..=12).contains(&month) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let days = headers::days_from_civil(year, month, day);
    if headers::civil_from_days(days) != (year, month, day) {
        return None;
    }
    let minutes = days * 1440 + hour * 60 + minute - offset;
    let (y, mo, d) = headers::civil_from_days(minutes.div_euclid(1440));
    let rest = minutes.rem_euclid(1440);
    Some(format!(
        "{y:04}-{mo:02}-{d:02} {:02}:{:02}",
        rest / 60,
        rest % 60
    ))
}

/// ActiveSupport's `squish`: whitespace runs (`[[:space:]]`) to one space, ends stripped.
fn squish(text: &str) -> String {
    text.split(char::is_whitespace)
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The ATS templates' keys (`units::resume_show`'s catalog) with their preview URLs
/// (`CvGenerationHelper.ats_preview_url`): `-thumb`, `-thumb@2x` and the full preview, each with
/// `?v=` and the first 8 hex digits of the file's SHA-256 when the file is there.
/// `StaleWorkSweeperJob::STALE_AFTER` (minutes) and `UsageGate::COSTS[:job_based_generation]`
/// from the Ruby files under `root`, for `crate::ported`; `CvGeneration::MAX_PROCESSING_TIME`
/// must still be `STALE_AFTER + 10.minutes`.
#[cfg(test)]
pub fn from_ruby(root: &Path) -> Result<(i64, i64), String> {
    let stale = read_constant(
        root,
        "packs/ai_tools/app/jobs/stale_work_sweeper_job.rb",
        "STALE_AFTER = ",
        ".minutes",
    )?;
    let regenerate_cost = read_constant(
        root,
        "packs/billing/app/services/billing/usage_gate.rb",
        "job_based_generation: ",
        ",",
    )?;
    let model = root.join("packs/ai_tools/app/models/cv_generation.rb");
    let source = std::fs::read_to_string(&model).map_err(|e| format!("{model:?}: {e}"))?;
    if !source.contains("MAX_PROCESSING_TIME = StaleWorkSweeperJob::STALE_AFTER + 10.minutes") {
        return Err(format!(
            "{model:?}: MAX_PROCESSING_TIME is not the one Rust reads"
        ));
    }
    Ok((stale, regenerate_cost))
}

fn ats_templates(
    root: &Path,
    var: &dyn Fn(&str) -> Option<String>,
) -> Result<Vec<(String, [String; 3])>, String> {
    let host = var("ATS_PREVIEW_CDN_HOST").unwrap_or_default();
    let host = host.trim();
    let host = host.strip_suffix('/').unwrap_or(host);
    let dir = root.join("public/ats_previews");
    let url = |file: String| -> Result<String, String> {
        let base = format!("{host}/ats_previews/{file}");
        match std::fs::read(dir.join(&file)) {
            Ok(bytes) => {
                let hash: String = Sha256::digest(&bytes)[..4]
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect();
                Ok(format!("{base}?v={hash}"))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(base),
            Err(e) => Err(format!("{file}: {e}")),
        }
    };
    let mut templates = Vec::new();
    for (key, _) in super::super::resume_show::template_catalog()? {
        let urls = [
            url(format!("{key}-thumb.webp"))?,
            url(format!("{key}-thumb@2x.webp"))?,
            url(format!("{key}.webp"))?,
        ];
        templates.push((key, urls));
    }
    Ok(templates)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each page renders shared/flash_alert where its Rails view does: first in the page's column.
    #[test]
    fn each_page_prints_the_flash_alert_where_rails_does() {
        let root = Path::new(crate::original::ROOT);
        for name in ["index", "new", "show"] {
            let erb = std::fs::read_to_string(root.join(format!(
                "packs/ai_tools/app/views/cv_generations/{name}.html.erb"
            )))
            .expect("the view");
            let column = "pt-10 pb-20 flex flex-col gap-";
            let at = erb.find(column).expect("the column");
            let next = erb[at..].lines().nth(1).expect("a line");
            assert_eq!(next.trim(), "<%= render 'shared/flash_alert' %>", "{name}");
            let (_, source) = super::super::TEMPLATES
                .iter()
                .find(|(path, _)| *path == format!("cv_generations/{name}.html"))
                .expect("the template");
            let at = source.find(column).expect("the column");
            let next = source[at..].lines().nth(1).expect("a line");
            assert_eq!(
                next.trim(),
                "{{ \"\" }}{% include \"shared/_flash_alert.html\" %}{{ \"\" }}",
                "{name}"
            );
        }
    }

    #[test]
    fn stamps_as_rails_prints_them() {
        assert_eq!(
            utc_stamp("2026-11-05T09:20:41Z").as_deref(),
            Some("2026-11-05 09:20")
        );
        assert_eq!(
            utc_stamp("2026-11-05T01:20:41+03:00").as_deref(),
            Some("2026-11-04 22:20")
        );
        assert_eq!(
            utc_stamp("2026-12-31T23:59:59.123-01:30").as_deref(),
            Some("2027-01-01 01:29")
        );
        for odd in [
            "yesterday",
            "2026-11-05",
            "2026-11-05 09:20:41",
            "2026-02-30T00:00:00Z",
        ] {
            assert_eq!(utc_stamp(odd), None, "{odd}");
        }
    }

    #[test]
    fn squished() {
        assert_eq!(squish(" Data \t engineer\u{3000} "), "Data engineer");
        assert_eq!(squish("   "), "");
    }
}
