//! Seera Apply's pages (packs/job_applications): `GET /my-jobs` (`DashboardController#show`) in
//! its first two states and `GET /my-jobs/setup` (`ProfilesController#edit`), for a signed-in
//! user, in the app layout (`units::app_page`).
//!
//! A session holding a flash stays with Rails; with no Rails (`SEERA_ORIGINAL=none`) Rust serves
//! it too (`Visit::read_signed_in_flashed`): the dashboard prints and sweeps it, setup (whose view
//! never reads `flash`) leaves it in the session.
//!
//! As the controllers: `authenticate_user!` (Rails keeps signed-out visits), `require_seera_apply!`
//! (Seera Apply off for the user: Rails' 404 page), then the action.
//! - The dashboard: no finished CV (`PublicApi.latest_complete` is nil), or preferences that are
//!   not `ready?` (none saved, or no titles or no cities): the preferences form. Once they are
//!   ready the page shows the tracker and the matches (`units::apply_dashboard`), which stay with
//!   Rails when it is behind the front door.
//! - Setup: the saved profile, or a new one whose phone is the newest finished CV's
//!   (`phone_number.to_s.strip`) when it matches `Profile::PHONE_FORMAT`. A select value outside
//!   the model's list stays with Rails. `Profile#consented?` checks the box and names the button.
//!
//! `Profile::VISA_STATUSES`, `NOTICE_PERIODS`, `JobApplications::CONSENT_VERSION` and `CITIES` are read from
//! the pack's Ruby at start, so they cannot drift. The writes (`PATCH /my-jobs/preferences`,
//! `/my-jobs/setup`, `/my-jobs/sending`, the applications' approve, skip and answer) are
//! `units::ai_writes::apply`.
//!
//! The documents (`GET /my-jobs/applications/:id/cv` and `/proof`, `ApplicationsController`'s
//! `send_document`): the user's application's document of that kind, or Rails' 404 page;
//! `message/rfc822` as `text/plain`; a type in `INLINE_TYPES` inline, any other as
//! `application/octet-stream` attachment; the filename as `ContentDisposition` writes it
//! (`resume_pdf::content_disposition`). A GET to an application's write has no route: Rails' 404, Rust's with no Rails.

use std::path::Path;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use minijinja::Value;

use super::app_page::{self, AppPage, Page, Viewer};
use super::apply_dashboard;
use super::html::views::html_escape;
use super::html::{self, Site, Visit};
use crate::original::{self, Original};
use crate::rails_session::{PgUsers, WardenUser};

/// Kill switch: `RUST_ANYTHING_UNIT_MY_JOBS=original` leaves Seera Apply's pages to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_MY_JOBS";

/// `my_jobs_root_path`, `my_jobs_setup_path` and the applications' members (`cv` and `proof` are
/// GETs), as config/routes.rb's `scope "my-jobs"` names them.
pub const PATHS: [&str; 3] = [
    "/my-jobs",
    "/my-jobs/setup",
    "/my-jobs/applications/{id}/{action}",
];

/// What the setup form shows (`@profile`, its errors, the consent box), for `MyJobs::setup_refused`.
pub struct SetupForm {
    pub nationality: Option<String>,
    pub visa_status: Option<String>,
    pub notice_period: Option<String>,
    pub expected_salary_sar: Option<i32>,
    pub phone: Option<String>,
    pub linkedin_url: Option<String>,
    /// `@profile.consented?`.
    pub consented: bool,
    /// `params[:consent] == "1"`.
    pub consent_param: bool,
    /// `@consent_missing`.
    pub consent_missing: bool,
    /// `errors.attribute_names.uniq`, in the validations' order.
    pub errors: Vec<&'static str>,
}

/// `Array#to_sentence` with English's `support.array` (Arabic falls back on it).
pub fn to_sentence(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [a, b] => format!("{a} and {b}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    }
}

/// `PublicApi.latest_complete`: the newest finished résumé's phone (`read(...)["phone_number"]`).
const LATEST_COMPLETE_SQL: &str = "SELECT \"phone_number\" FROM \"resumes\" \
     WHERE \"resumes\".\"user_id\" = $1 AND \"resumes\".\"is_draft\" = FALSE \
     ORDER BY \"resumes\".\"updated_at\" DESC, \"resumes\".\"id\" DESC LIMIT 1";

/// `Application.where(user: current_user).find(params[:id])` and its document of a kind
/// (`documents.find_by(kind:)`), in one query: either missing is the same 404.
const DOCUMENT_SQL: &str = "SELECT \"apply_documents\".\"content_type\", \
     \"apply_documents\".\"filename\", \"apply_documents\".\"data\" \
     FROM \"apply_applications\" INNER JOIN \"apply_documents\" \
     ON \"apply_documents\".\"application_id\" = \"apply_applications\".\"id\" \
     AND \"apply_documents\".\"kind\" = $3 \
     WHERE \"apply_applications\".\"user_id\" = $1 AND \"apply_applications\".\"id\" = $2 \
     LIMIT 1";

/// `ApplicationsController::INLINE_TYPES`.
const INLINE_TYPES: [&str; 4] = ["application/pdf", "image/jpeg", "image/png", "text/plain"];

const PREFERENCE_SQL: &str = "SELECT \"titles\", \"cities\" FROM \"apply_preferences\" \
     WHERE \"apply_preferences\".\"user_id\" = $1 LIMIT 1";

const PROFILE_SQL: &str = "SELECT \"nationality\", \"visa_status\", \"notice_period\", \
     \"expected_salary_sar\", \"phone\", \"linkedin_url\", \"consent_version\", \
     \"consented_at\" IS NOT NULL FROM \"apply_profiles\" \
     WHERE \"apply_profiles\".\"user_id\" = $1 LIMIT 1";

type ProfileRow = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i32>,
    Option<String>,
    Option<String>,
    Option<String>,
    bool,
);

pub struct MyJobs {
    page: AppPage,
    visa_statuses: Vec<String>,
    notice_periods: Vec<String>,
    consent_version: String,
    /// `JobApplications::CITIES`, in order: the preferences form's chips and legend.
    cities: Vec<String>,
    /// What the ready dashboard reads (`units::apply_dashboard`).
    ready: apply_dashboard::Settings,
    /// Rails' 404 for a GET to an application's write (no such route), with no Rails.
    not_found: Option<Arc<html::NotFoundPages>>,
}

impl MyJobs {
    pub fn load(
        root: &Path,
        site: Arc<Site>,
        db: PgUsers,
        vars: &[(String, String)],
    ) -> Result<Self, String> {
        Ok(Self {
            page: AppPage::load(root, site, db, vars)?,
            visa_statuses: constant_words("VISA_STATUSES")?,
            notice_periods: constant_words("NOTICE_PERIODS")?,
            consent_version: constant_string("CONSENT_VERSION")?,
            cities: constant_words("CITIES")?,
            ready: apply_dashboard::Settings {
                min_score: constant_integer("MIN_SCORE")?,
                consent_version: constant_string("CONSENT_VERSION")?,
                time_zone: constant_string("TIME_ZONE")?,
            },
            not_found: html::NotFoundPages::load(root).ok().map(Arc::new),
        })
    }

    async fn answer(
        &self,
        mut visit: Visit,
        user: WardenUser,
        flash: html::Flash,
        base_url: String,
        fullpath: String,
    ) -> Option<Response> {
        let viewer = self.page.viewer(SWITCH, &mut visit, &user).await?;
        if !viewer.jobs {
            return Some(self.page.not_found(&visit));
        }
        if let Some((id, kind)) = document_route(&visit.path) {
            return self.document(visit, viewer.user.id, id, kind).await;
        }
        visit.print_tokens()?;
        if visit.path == "/my-jobs/setup" {
            self.setup(visit, viewer, base_url, fullpath).await
        } else {
            self.dashboard(visit, viewer, flash, base_url, fullpath)
                .await
        }
    }

    /// `ApplicationsController#cv` and `#proof`: `send_document`, or Rails' 404 page for another
    /// user's application or a missing document (`RecordNotFound`).
    async fn document(&self, visit: Visit, user_id: i64, id: i64, kind: &str) -> Option<Response> {
        let row: Option<(String, String, Vec<u8>)> = sqlx::query_as(DOCUMENT_SQL)
            .bind(user_id)
            .bind(id)
            .bind(kind)
            .fetch_optional(self.page.db.pool())
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: application {id}'s {kind}: {why}"))
            .ok()?;
        let Some((content_type, filename, data)) = row else {
            return Some(self.page.not_found(&visit));
        };
        let (content_type, disposition) = document_type(&content_type);
        let disposition = super::resume_pdf::content_disposition(disposition, &filename)?;
        visit.send_data(&self.page.site, data, content_type, &disposition)
    }

    /// The newest finished résumé's phone: `None` for no such résumé.
    async fn latest_complete(&self, user_id: i64) -> Result<Option<Option<String>>, ()> {
        sqlx::query_scalar::<_, Option<String>>(LATEST_COMPLETE_SQL)
            .bind(user_id)
            .fetch_optional(self.page.db.pool())
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: the latest résumé: {why}"))
    }

    async fn dashboard(
        &self,
        mut visit: Visit,
        viewer: Viewer,
        flash: html::Flash,
        base_url: String,
        fullpath: String,
    ) -> Option<Response> {
        let no_cv = self.latest_complete(viewer.user.id).await.ok()?.is_none();
        let preference: Option<(Vec<String>, Vec<String>)> = sqlx::query_as(PREFERENCE_SQL)
            .bind(viewer.user.id)
            .fetch_optional(self.page.db.pool())
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: the preference: {why}"))
            .ok()?;
        let (titles, cities) = preference.unwrap_or_default();
        // `ready?`: the tracker and the matches, with no Rails behind the front door.
        let ready = !no_cv && !titles.is_empty() && !cities.is_empty();
        let tracker = if ready {
            if !super::not_found::no_original() {
                return None;
            }
            apply_dashboard::context(
                self.page.db.pool(),
                &self.ready,
                &self.page.site.views,
                &visit,
                viewer.user.id,
                viewer.credit_balance.is_some(),
            )
            .await?
        } else {
            minijinja::context! { ready => false }
        };
        // The view reads `flash`: `commit_flash` drops what the request loaded.
        visit.sweep_flash();
        let views = &self.page.site.views;
        let content = views
            .render(
                "job_applications/dashboard/show.html",
                visit.context(minijinja::context! {
                    flash_alert => flash.alert,
                    flash_notice => flash.notice,
                    no_cv => no_cv,
                    titles => titles.join(", "),
                    cities => cities,
                    all_cities => self.cities.clone(),
                    preferences_token => visit.form_token("/my-jobs/preferences", "patch"),
                    ..tracker
                }),
            )
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .ok()?;
        let title = views.text(visit.locale, "seera_apply.title").ok()?;
        let page = Page {
            route: "JobApplications::DashboardController#show",
            title,
            content,
            base_url,
            fullpath,
            view_links: &[],
        };
        self.page.respond(visit, viewer, page)
    }

    async fn setup(
        &self,
        visit: Visit,
        viewer: Viewer,
        base_url: String,
        fullpath: String,
    ) -> Option<Response> {
        let saved: Option<ProfileRow> = sqlx::query_as(PROFILE_SQL)
            .bind(viewer.user.id)
            .fetch_optional(self.page.db.pool())
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: the profile: {why}"))
            .ok()?;
        let row = match saved {
            Some(row) => row,
            None => {
                let phone = self
                    .latest_complete(viewer.user.id)
                    .await
                    .ok()?
                    .map(|phone| new_profile_phone(phone.as_deref()))
                    .unwrap_or(Some(None))?;
                (None, None, None, None, phone, None, None, false)
            }
        };
        let (
            nationality,
            visa_status,
            notice_period,
            salary,
            phone,
            linkedin,
            version,
            consented_at,
        ) = row;
        let consented = consented_at && version.as_deref() == Some(self.consent_version.as_str());
        // `params[:consent] == "1"` checks the box too (a query key only with no Rails).
        let consent_param = visit.param("consent") == Some(Some("1"));
        let form = SetupForm {
            nationality,
            visa_status,
            notice_period,
            expected_salary_sar: salary,
            phone,
            linkedin_url: linkedin,
            consented,
            consent_param,
            consent_missing: false,
            errors: Vec::new(),
        };
        self.render_setup(visit, viewer, base_url, fullpath, form, StatusCode::OK)
    }

    /// `ProfilesController#update`'s `render :edit, status: :unprocessable_content`, with no Rails
    /// behind the front door (`units::ai_writes::apply` decided it after the rate limit): the
    /// form again with the submitted answers and their errors, for the session's user.
    pub async fn setup_refused(
        &self,
        mut visit: Visit,
        base_url: String,
        form: SetupForm,
    ) -> Option<Response> {
        let user = visit.warden_user()?;
        let viewer = self.page.viewer(SWITCH, &mut visit, &user).await?;
        visit.print_tokens()?;
        let fullpath = visit.path.clone();
        self.render_setup(
            visit,
            viewer,
            base_url,
            fullpath,
            form,
            StatusCode::UNPROCESSABLE_ENTITY,
        )
    }

    /// edit.html.erb for `form`, in the app layout: `edit` (200) or `update` again (422).
    fn render_setup(
        &self,
        visit: Visit,
        viewer: Viewer,
        base_url: String,
        fullpath: String,
        form: SetupForm,
        status: StatusCode,
    ) -> Option<Response> {
        let refused = status != StatusCode::OK;
        let visa_options = self.options(
            &visit,
            "visa_statuses",
            &self.visa_statuses,
            &form.visa_status,
            refused,
        )?;
        let notice_options = self.options(
            &visit,
            "notice_periods",
            &self.notice_periods,
            &form.notice_period,
            refused,
        )?;
        let views = &self.page.site.views;
        let alert = self.setup_alert(&visit, &form)?;
        let errors: std::collections::BTreeMap<&str, bool> =
            form.errors.iter().map(|field| (*field, true)).collect();
        let content = views
            .render(
                "job_applications/profiles/edit.html",
                visit.context(minijinja::context! {
                    profile => minijinja::context! {
                        nationality => form.nationality,
                        expected_salary_sar => form.expected_salary_sar,
                        phone => form.phone,
                        linkedin_url => form.linkedin_url,
                    },
                    consented => form.consented,
                    consent_checked => form.consented || form.consent_param,
                    consent_invalid => form.consent_missing,
                    errors => errors,
                    alert => alert,
                    visa_options => Value::from_safe_string(visa_options),
                    notice_options => Value::from_safe_string(notice_options),
                    setup_token => visit.form_token("/my-jobs/setup", "patch"),
                }),
            )
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .ok()?;
        let title = views.text(visit.locale, "seera_apply.setup.title").ok()?;
        let page = Page {
            route: if refused {
                "JobApplications::ProfilesController#update"
            } else {
                "JobApplications::ProfilesController#edit"
            },
            title,
            content,
            base_url,
            fullpath,
            view_links: &[],
        };
        self.page
            .respond_status(visit, viewer, page, minijinja::context! {}, status)
    }

    /// The setup-errors line: `t("seera_apply.flash.invalid", fields: ...to_sentence)` for the
    /// fields with errors (`t("seera_apply.setup.#{a}")`) and `consent_required`, joined with " · ".
    /// `Some(None)` when there is nothing to say.
    fn setup_alert(&self, visit: &Visit, form: &SetupForm) -> Option<Option<String>> {
        let views = &self.page.site.views;
        let mut parts = Vec::new();
        if !form.errors.is_empty() {
            let labels = form
                .errors
                .iter()
                .map(|field| {
                    views
                        .text(visit.locale, &format!("seera_apply.setup.{field}"))
                        .ok()
                })
                .collect::<Option<Vec<_>>>()?;
            let fields = to_sentence(&labels);
            parts.push(
                views
                    .text_with(
                        visit.locale,
                        "seera_apply.flash.invalid",
                        &[("fields", fields)],
                    )
                    .ok()?,
            );
        }
        if form.consent_missing {
            parts.push(
                views
                    .text(visit.locale, "seera_apply.setup.consent_required")
                    .ok()?,
            );
        }
        Some((!parts.is_empty()).then(|| parts.join(" · ")))
    }

    /// What `f.select field, list.map { |s| [t(".#{s}"), s] }, { prompt: t('.choose') }` prints:
    /// the prompt when the value is blank, then each option, the value's selected. `None` for a
    /// value outside the list (Rails would print no prompt and select nothing).
    fn options(
        &self,
        visit: &Visit,
        scope: &str,
        list: &[String],
        value: &Option<String>,
        refused: bool,
    ) -> Option<String> {
        let views = &self.page.site.views;
        let text = |key: &str| views.text(visit.locale, key).ok().map(|t| html_escape(&t));
        let mut options = Vec::with_capacity(list.len() + 1);
        match value.as_deref() {
            None | Some("") => options.push(format!(
                "<option value=\"\">{}</option>",
                text("seera_apply.setup.choose")?
            )),
            // `update` again with a value outside the list (the model refused it): no prompt,
            // nothing selected.
            Some(value) if !list.iter().any(|item| item == value) && !refused => return None,
            Some(_) => {}
        }
        for item in list {
            let selected = if value.as_deref() == Some(item.as_str()) {
                "selected=\"selected\" "
            } else {
                ""
            };
            options.push(format!(
                "<option {selected}value=\"{}\">{}</option>",
                html_escape(item),
                text(&format!("seera_apply.setup.{scope}.{item}"))?
            ));
        }
        Some(options.join("\n"))
    }
}

pub async fn serve(jobs: Arc<MyJobs>, State(original): State<Original>, req: Request) -> Response {
    // `/my-jobs/applications/:id/approve` (and the others but `cv` and `proof`) has no GET route:
    // Rails' 404, which only Rails sends while it is behind the front door.
    let path = req.uri().path();
    let read_only =
        req.method() == axum::http::Method::GET || req.method() == axum::http::Method::HEAD;
    if path.starts_with("/my-jobs/applications/") && document_route(path).is_none() {
        if read_only && super::not_found::no_original() {
            return super::not_found::serve(jobs.not_found.clone(), req).await;
        }
        return original::fallback("my_jobs", "other-route", State(original), req).await;
    }
    // The request (its body is not `Sync`) is not borrowed across the queries' `await`.
    // A flash (the writes' `redirect_to my_jobs_root_path, notice:`) only with no Rails behind the
    // front door: the dashboard prints it, setup leaves it in the session.
    // `params[:tab]` (the dashboard's tracker) and `params[:consent]` (setup's box) are read
    // through `Visit::param`.
    // With no Rails, any plain key (setup reads `consent`).
    let harmless: &[&str] = if super::not_found::no_original() {
        &["tab", html::ANY_QUERY_KEY]
    } else {
        &["tab"]
    };
    let read = Visit::read_signed_in_flashed(&req, jobs.page.site.keys(), harmless);
    let base_url = html::base_url(req.headers());
    if let (Some((visit, user, flash)), Some(base_url)) = (read, base_url) {
        let fullpath = app_page::original_fullpath(req.uri());
        if let Some(response) = jobs.answer(visit, user, flash, base_url, fullpath).await {
            return response;
        }
    }
    original::fallback("my_jobs", "declined", State(original), req).await
}

/// `cv_my_jobs_application_path(id)` or `proof_...`: the id and the document's kind.
fn document_route(path: &str) -> Option<(i64, &'static str)> {
    let (id, action) = path
        .strip_prefix("/my-jobs/applications/")?
        .split_once('/')?;
    let kind = match action {
        "cv" => "cv_pdf",
        "proof" => "proof",
        _ => return None,
    };
    Some((super::app_page::plain_id(id)?, kind))
}

/// `send_document`'s type and disposition: an email proof (`message/rfc822`) is text; a type
/// outside `INLINE_TYPES` downloads as bytes.
fn document_type(content_type: &str) -> (&'static str, &'static str) {
    let content_type = if content_type == "message/rfc822" {
        "text/plain"
    } else {
        content_type
    };
    match INLINE_TYPES.iter().find(|inline| **inline == content_type) {
        Some(inline) => (inline, "inline"),
        None => ("application/octet-stream", "attachment"),
    }
}

/// `new_profile`'s phone from the résumé's `phone_number`: `.to_s.strip`, kept when it matches
/// `PHONE_FORMAT` (`\A\+?[0-9 ]{8,16}\z`). `Some(None)` for no phone; `None` when Ruby's `strip`
/// and Rust's might differ (a NUL byte).
fn new_profile_phone(raw: Option<&str>) -> Option<Option<String>> {
    let raw = raw.unwrap_or_default();
    if raw.contains('\0') {
        return None;
    }
    let phone = raw.trim_matches(|c| matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r'));
    let digits = phone.strip_prefix('+').unwrap_or(phone);
    let fits =
        (8..=16).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit() || b == b' ');
    Some(fits.then(|| phone.to_string()))
}

/// The `JobApplications` and `JobApplications::Profile` constants Rust reads, as ported
/// (`crate::ported`).
fn constant(name: &str) -> Result<&'static serde_json::Value, String> {
    crate::ported::get("job_applications")?
        .get(name)
        .ok_or_else(|| format!("ported.json: no job_applications.{name}"))
}

/// A `%w[...]` constant (`constant`).
pub(super) fn constant_words(name: &str) -> Result<Vec<String>, String> {
    constant(name)?
        .as_array()
        .and_then(|list| {
            list.iter()
                .map(|v| v.as_str().map(str::to_string))
                .collect::<Option<Vec<_>>>()
        })
        .filter(|words| !words.is_empty())
        .ok_or_else(|| format!("ported.json: job_applications.{name} is not a list of words"))
}

/// A text constant (`constant`).
pub(super) fn constant_string(name: &str) -> Result<String, String> {
    constant(name)?
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| format!("ported.json: job_applications.{name} is not a text"))
}

/// An integer constant (`constant`).
pub(super) fn constant_integer(name: &str) -> Result<i32, String> {
    constant(name)?
        .as_i64()
        .and_then(|n| i32::try_from(n).ok())
        .ok_or_else(|| format!("ported.json: job_applications.{name} is not an integer"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_documents_route_and_type() {
        assert_eq!(
            document_route("/my-jobs/applications/7/cv"),
            Some((7, "cv_pdf"))
        );
        assert_eq!(
            document_route("/my-jobs/applications/7/proof"),
            Some((7, "proof"))
        );
        assert_eq!(document_route("/my-jobs/applications/7/approve"), None);
        assert_eq!(document_route("/my-jobs/applications/07/cv"), None);
        assert_eq!(
            document_type("application/pdf"),
            ("application/pdf", "inline")
        );
        assert_eq!(document_type("message/rfc822"), ("text/plain", "inline"));
        assert_eq!(
            document_type("text/html"),
            ("application/octet-stream", "attachment")
        );
    }

    /// The dashboard prints a redirect's alert, then its notice, as show.html.erb does (with no
    /// Rails behind the front door; a flashed session stays with Rails otherwise).
    #[test]
    fn the_dashboard_prints_the_flash_as_the_view_does() {
        let views = html::Site::for_tests("my-jobs-not-a-secret").views;
        let render = |alert: Option<&str>, notice: Option<&str>| {
            views
                .render(
                    "job_applications/dashboard/show.html",
                    minijinja::context! {
                        locale => "en",
                        dir => "ltr",
                        no_cv => true,
                        flash_alert => alert,
                        flash_notice => notice,
                    },
                )
                .expect("the dashboard")
        };
        let plain = render(None, None);
        assert!(!plain.contains("role=\"alert\"") && !plain.contains("role=\"status\""));
        let page = render(Some("Pick <b>a city</b>"), Some("Saved"));
        let alert = "<p class=\"glass-soft sr-up m-0 rounded-2xl px-5 py-4 text-[15px]\" \
             style=\"color: var(--sr-warn)\" role=\"alert\">Pick &lt;b&gt;a city&lt;/b&gt;</p>";
        let notice = "<p class=\"glass-soft sr-up m-0 rounded-2xl px-5 py-4 text-[15px]\" \
             style=\"color: var(--sr-ok)\" role=\"status\">Saved</p>";
        let (at_alert, at_notice) = (page.find(alert), page.find(notice));
        assert!(at_alert.is_some() && at_notice.is_some(), "{page}");
        assert!(at_alert < at_notice && at_notice < page.find("data-testid=\"no-cv\""));
    }

    #[test]
    fn phone_as_new_profile_takes_it() {
        assert_eq!(
            new_profile_phone(Some(" +966 50 123 4567 ")),
            Some(Some("+966 50 123 4567".into()))
        );
        assert_eq!(
            new_profile_phone(Some("0501234567")),
            Some(Some("0501234567".into()))
        );
        assert_eq!(new_profile_phone(Some("+966-50-123")), Some(None));
        assert_eq!(new_profile_phone(Some("1234567")), Some(None));
        assert_eq!(new_profile_phone(None), Some(None));
        assert_eq!(new_profile_phone(Some("12345678\0")), None);
    }
}
