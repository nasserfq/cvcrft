//! `GET /resumes/:id/edit`: ResumesController#edit for a signed-in user, the résumé builder's page.
//! `edit` renders `new` (packs/resume_builder/app/views/resumes/new.html.erb) in the app layout
//! (app/views/layouts/application.html.erb) with its signed-in header, after `set_resume`
//! (`current_user.resumes.find`, the English summary in place of the summary when present).
//!
//! Who Rust serves, as `units::resumes` does (`Visit::read_signed_in`, `PgUsers::session_user`,
//! `Visit::sign_in`), plus:
//! - a `step` query key, which the redirect from `new` adds and nothing on the server reads;
//! - only a user Coach and JobApplications are off for (`*_ENABLED`, `*_TESTERS`, read at start):
//!   the header's coach and jobs links stay with Rails; with no Rails (`SEERA_ORIGINAL=none`) Rust
//!   prints them, as shared/_site_header does. Billing may be on: the header's credit chip
//!   (`header_credit_balance`, `billing::Ledger::header_balance`, which may grant the signup bonus
//!   once the résumé is found) and the form's `data-billing-enabled`;
//! - a host Rails prints as Rust does (`html::base_url`, for `og:url` and `og:image`).
//!
//! The page as Rails renders it: the résumé `to_json(only: [...])` in the `only` order, each
//! association's rows `to_json` (no order) when it has any, `updated_at.iso8601(6)`, the import
//! map and Vite tags (`html::assets`), Sentry's meta tags when `SENTRY_DSN` is set, the session's
//! CSRF token (made when it has none) with per-form tokens for the language switch and the two
//! logout forms, and the `Link` header the view's then the layout's tags send.

use std::path::Path;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::Uri;
use axum::response::Response;
use minijinja::Value;
use serde_json::{Map, Value as Json};

use super::billing::{self, Ledger};
use super::html::assets::{self, Sentry, Vite, ViteTag};
use super::html::views::{self, ruby_strip};
use super::html::{self, Site, Visit};
use super::resumes::{self, Kind};
use crate::original::{self, Original};
use crate::rails_session::{self, PgUsers, WardenUser};

/// Kill switch: `RUST_ANYTHING_UNIT_RESUME_EDIT=original` leaves the edit page to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_RESUME_EDIT";

/// `edit_resume_path`, as `config/routes.rb`'s `resources :resumes` names it.
pub const PATH: &str = "/resumes/{id}/edit";

/// Query keys the edit page carries that its action and view read nowhere.
const HARMLESS_QUERY: [&str; 1] = ["step"];

/// `@resume.to_json(only: [...])`: these columns, in this order (`only` comes first in
/// `serializable_hash`), then `updated_at` for `window.resumeData.updated_at`.
const RESUME_SQL: &str = "SELECT row_to_json(r)::text FROM (SELECT \"id\", \"complete_name\", \
     \"email\", \"phone_number\", \"city\", \"country\", \"professional_summary\", \
     \"professional_summary_english\", \"is_draft\", \"draft_data\", \"updated_at\" \
     FROM \"resumes\" WHERE \"resumes\".\"user_id\" = $1 AND \"resumes\".\"id\" = $2 LIMIT 1) r";

pub(super) const RESUME_COLUMNS: [(&str, Kind); 11] = [
    ("id", Kind::Integer),
    ("complete_name", Kind::Text),
    ("email", Kind::Text),
    ("phone_number", Kind::Text),
    ("city", Kind::Text),
    ("country", Kind::Text),
    ("professional_summary", Kind::Text),
    ("professional_summary_english", Kind::Text),
    ("is_draft", Kind::Boolean),
    ("draft_data", Kind::Json),
    ("updated_at", Kind::Text),
];

/// A feature flag as `Coach.enabled_for?`, `JobApplications.enabled_for?` and
/// `Billing.enabled_for?` read it: on for everyone when `<NAME>_ENABLED` is `true`, else for the
/// test login account (`TestLogin.user?`), else for the emails in `<NAME>_TESTERS`
/// (comma-separated, stripped, any case). `units::app_page` reads them too.
pub struct Flag {
    everyone: bool,
    /// `TestLogin.email` while `TestLogin.enabled?`, else `None`.
    test_user: Option<String>,
    testers: Vec<String>,
}

/// `TestLogin::MIN_TOKEN_LENGTH`.
const TEST_LOGIN_MIN_TOKEN_LENGTH: usize = 32;

/// `TestLogin.email` when `TestLogin.enabled?`: `TEST_LOGIN_TOKEN` of 32 or more characters and
/// `TEST_USER_EMAIL` not blank once stripped. Left as written (not downcased here): `off_for`
/// sends text that is not ASCII to Rails.
pub fn test_login_email(var: &impl Fn(&str) -> Option<String>) -> Option<String> {
    let token = var("TEST_LOGIN_TOKEN").unwrap_or_default();
    let email = ruby_strip(&var("TEST_USER_EMAIL").unwrap_or_default()).to_string();
    (token.chars().count() >= TEST_LOGIN_MIN_TOKEN_LENGTH && !email.is_empty()).then_some(email)
}

impl Flag {
    pub fn load(var: &impl Fn(&str) -> Option<String>, name: &str) -> Self {
        Self {
            everyone: var(&format!("{name}_ENABLED")).as_deref() == Some("true"),
            test_user: test_login_email(var),
            testers: var(&format!("{name}_TESTERS"))
                .unwrap_or_default()
                .split(',')
                .map(|email| ruby_strip(email).to_string())
                .collect(),
        }
    }

    /// `Some(false)` when off for this user; `None` when Ruby's `downcase` and Rust's might
    /// disagree (text that is not ASCII) or an empty email might match an empty entry.
    pub fn off_for(&self, email: &str) -> Option<bool> {
        if self.everyone {
            return Some(false);
        }
        if email.is_empty() || !email.is_ascii() || self.testers.iter().any(|t| !t.is_ascii()) {
            return None;
        }
        if let Some(test_user) = &self.test_user {
            if !test_user.is_ascii() {
                return None;
            }
            // `TestLogin.user?`: the user's email stripped and downcased.
            if ruby_strip(email).eq_ignore_ascii_case(test_user) {
                return Some(false);
            }
        }
        let email = email.to_ascii_lowercase();
        Some(!self.testers.iter().any(|t| t.to_ascii_lowercase() == email))
    }

    /// `enabled_for?(user)` decided for every email, for the front door without Rails
    /// (`html::public`): where `off_for` is unsure, Ruby's `downcase` is taken as Unicode
    /// lowercasing, and `split(",")` drops the empty entries at the end as Ruby does.
    pub fn on_for(&self, email: &str) -> bool {
        if let Some(off) = self.off_for(email) {
            return !off;
        }
        let email = email.to_lowercase();
        let test_user = self
            .test_user
            .as_ref()
            .is_some_and(|test_user| ruby_strip(&email) == test_user.to_lowercase());
        let mut testers: Vec<String> = self.testers.iter().map(|t| t.to_lowercase()).collect();
        while testers.last().is_some_and(String::is_empty) {
            testers.pop();
        }
        test_user || testers.contains(&email)
    }

    /// `enabled_for?(user)`: `None` (Rails answers) where `off_for` is unsure and Rails is behind
    /// the front door; with no Rails (`SEERA_ORIGINAL=none`), `on_for`.
    pub fn on(&self, email: &str) -> Option<bool> {
        match self.off_for(email) {
            Some(off) => Some(!off),
            None if super::not_found::no_original() => Some(self.on_for(email)),
            None => None,
        }
    }
}

/// What the app layout's header reads for the user: `Coach.enabled_for?`,
/// `JobApplications.enabled_for?` and the credit chip (`header_credit_balance` through
/// `number_with_delimiter`, when `Billing.enabled_for?`; the form's `data-billing-enabled` too).
pub(super) struct Header {
    pub coach: bool,
    pub jobs: bool,
    pub credit_balance: Option<String>,
}

/// What new.html.erb prints of the résumé: `@resume.to_json(only: [...])`, its
/// `updated_at.iso8601(6).to_json`, and each association's key and rows `to_json` when it has any.
pub(super) struct Page {
    pub resume_json: String,
    pub updated_at_json: String,
    pub associations: Vec<Value>,
    /// The header's links and credit chip.
    pub header: Header,
    /// `flash[:alert]`, which shared/flash_alert prints (a flashed session is read only with no
    /// Rails behind the front door: `Visit::read_signed_in_flashed`).
    pub flash_alert: Option<String>,
}

pub struct ResumeEdit {
    site: Arc<Site>,
    db: PgUsers,
    /// public/404.html, Rails' answer to `RecordNotFound`.
    not_found: html::NotFoundPages,
    /// Coach, Seera Apply, Billing.
    flags: [Flag; 3],
    /// The wallet, for the credit chip; `None` keeps billing testers with Rails.
    ledger: Option<Ledger>,
    importmap: String,
    resume_form: ViteTag,
    sentry: Option<Sentry>,
}

impl ResumeEdit {
    /// public/404.html, config/importmap.rb with Propshaft's manifest, Vite's manifest and the
    /// feature flags and Sentry settings in `vars` (the environment).
    pub fn load(
        root: &Path,
        site: Arc<Site>,
        db: PgUsers,
        ledger: Option<Ledger>,
        vars: &[(String, String)],
    ) -> Result<Self, String> {
        let var = |name: &str| vars.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone());
        let not_found = html::NotFoundPages::load(root)?;
        let importmap = assets::importmap_tags(&views::load_manifest(root)?)?;
        let vite = Vite::load(root, vars)?;
        Ok(Self {
            site,
            db,
            not_found,
            flags: [
                Flag::load(&var, "COACH"),
                Flag::load(&var, "SEERA_APPLY"),
                Flag::load(&var, "BILLING"),
            ],
            ledger,
            importmap,
            resume_form: vite.javascript_tag("entrypoints/resume_form.jsx")?,
            sentry: Sentry::load(&vite, var)?,
        })
    }

    /// The page, Rails' 404, or `None` when Rails should answer.
    async fn answer(
        &self,
        mut visit: Visit,
        user: WardenUser,
        flash_alert: Option<String>,
        base_url: String,
        fullpath: String,
    ) -> Option<Response> {
        let id = route(&visit.path)?;
        let user = self
            .db
            .session_user(&user)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding the user: {why}"))
            .ok()??;
        let flags = self.flags_for(&user.email)?;
        visit.sign_in_as(user.id, &user.locale).await?;
        let row = sqlx::query_scalar::<_, String>(RESUME_SQL)
            .bind(user.id)
            .bind(id)
            .fetch_optional(self.db.pool())
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding the résumé: {why}"))
            .ok()?;
        let Some(row) = row else {
            return Some(html::not_found(
                self.not_found.page(&visit),
                visit.head(),
                Some(visit.request_id()),
                visit.started(),
            ));
        };
        let (resume_json, updated_at_json) = resume_as_json(&row)
            .map_err(|why| eprintln!("front door: {SWITCH}: résumé {id}: {why}"))
            .ok()?;
        let mut associations = Vec::new();
        for (table, key) in resumes::ASSOCIATIONS {
            let section = resumes::association(table)?;
            let rows = resumes::rows(&self.db, &section, id)
                .await
                .map_err(|why| eprintln!("front door: {SWITCH}: reading {table}: {why}"))
                .ok()?;
            if rows.is_empty() {
                continue;
            }
            let json = resumes::rows_as_json(&rows, section.columns)
                .map_err(|why| eprintln!("front door: {SWITCH}: {table} of résumé {id}: {why}"))
                .ok()?;
            associations.push(Value::from(vec![
                Value::from(key),
                Value::from_safe_string(json),
            ]));
        }
        // The layout's header asks for the balance after the view has rendered.
        let header = self.header(flags, user.id).await?;
        self.render(
            visit,
            user.email,
            Page {
                resume_json,
                updated_at_json,
                associations,
                header,
                flash_alert,
            },
            base_url,
            fullpath,
            "ResumesController#edit",
        )
    }

    /// A JSON request with no Rails behind the front door: `authenticate_user!`, `switch_locale`
    /// and `set_resume` (PublicExceptions' JSON 404), then `render :new`, which has no JSON
    /// template: `ActionView::MissingTemplate`, PublicExceptions' JSON 500.
    async fn answer_json(&self, mut visit: Visit, user: WardenUser) -> Option<Response> {
        let id = route(&visit.path)?;
        let user = self
            .db
            .session_user(&user)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding the user: {why}"))
            .ok()??;
        visit.sign_in_as(user.id, &user.locale).await?;
        let found = sqlx::query_scalar::<_, i64>(
            "SELECT \"resumes\".\"id\" FROM \"resumes\" WHERE \"resumes\".\"user_id\" = $1 \
             AND \"resumes\".\"id\" = $2 LIMIT 1",
        )
        .bind(user.id)
        .bind(id)
        .fetch_optional(self.db.pool())
        .await
        .map_err(|why| eprintln!("front door: {SWITCH}: finding the résumé: {why}"))
        .ok()?;
        let status = if found.is_some() {
            axum::http::StatusCode::INTERNAL_SERVER_ERROR
        } else {
            axum::http::StatusCode::NOT_FOUND
        };
        Some(super::not_found::exception(
            status,
            super::not_found::ExceptionFormat::Json,
            visit.head(),
            Some(visit.request_id()),
            visit.started(),
        ))
    }

    /// Coach, Seera Apply and Billing for this email, `None` when Rails should answer: Coach or
    /// Seera Apply on (the header's links; with no Rails, Rust prints them), a flag Rust cannot
    /// read, or billing on without the ledger.
    pub(super) fn flags_for(&self, email: &str) -> Option<[bool; 3]> {
        let [coach, seera_apply, billing] = &self.flags;
        let flags = [coach.on(email)?, seera_apply.on(email)?, billing.on(email)?];
        if (flags[0] || flags[1]) && !super::not_found::no_original() {
            return None;
        }
        if flags[2] && self.ledger.is_none() {
            return None;
        }
        Some(flags)
    }

    /// The header for a user with these `flags_for`: the credit chip read (and the signup bonus
    /// granted) when billing is on. `None` when the balance cannot be read.
    pub(super) async fn header(&self, flags: [bool; 3], user_id: i64) -> Option<Header> {
        let [coach, jobs, billing_on] = flags;
        let credit_balance = match (&self.ledger, billing_on) {
            (Some(ledger), true) => Some(
                ledger
                    .header_balance(user_id)
                    .await
                    .map_err(|why| {
                        eprintln!("front door: {SWITCH}: balance of user {user_id}: {why}")
                    })
                    .ok()??,
            ),
            _ => None,
        };
        Some(Header {
            coach,
            jobs,
            credit_balance: credit_balance.map(|b| billing::delimit(i64::from(b))),
        })
    }

    /// new.html.erb in the app layout for `page`, as `route` (the action Sentry names) renders it.
    pub(super) fn render(
        &self,
        mut visit: Visit,
        user_email: String,
        page: Page,
        base_url: String,
        fullpath: String,
        route: &'static str,
    ) -> Option<Response> {
        let Page {
            resume_json,
            updated_at_json,
            associations,
            header,
            flash_alert,
        } = page;
        // The view reads `flash` (shared/flash_alert): `commit_flash` drops what it loaded.
        visit.sweep_flash();
        visit.print_tokens()?;
        let views = &self.site.views;
        let title = views.text(visit.locale, "resume.new_title").ok()?;
        let content = views
            .render(
                "resumes/new.html",
                visit.context(minijinja::context! {
                    billing_enabled => header.credit_balance.is_some(),
                    resume_form_tag => Value::from_safe_string(self.resume_form.html.clone()),
                    resume_json => Value::from_safe_string(resume_json),
                    updated_at_json => Value::from_safe_string(updated_at_json),
                    associations => associations,
                    flash_alert => flash_alert,
                }),
            )
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .ok()?;
        let sentry = self.sentry.as_ref().map(|sentry| {
            minijinja::context! {
                dsn => sentry.dsn.clone(),
                route => route,
                release => sentry.release.clone(),
                monitoring_tag => Value::from_safe_string(sentry.monitoring.html.clone()),
            }
        });
        let body = views
            .render(
                "layouts/application.html",
                visit.context(minijinja::context! {
                    content => Value::from_safe_string(content),
                    title => title,
                    body_class => "sr-app-long",
                    ambient_scrolls => true,
                    original_url => format!("{base_url}{fullpath}"),
                    base_url => base_url,
                    javascript_importmap_tags => Value::from_safe_string(self.importmap.clone()),
                    sentry => sentry,
                    user_signed_in => true,
                    user_email => user_email,
                    coach_enabled => header.coach,
                    jobs_enabled => header.jobs,
                    credit_balance => header.credit_balance,
                    logout_nav_token => visit.form_token("/auth/logout", "delete"),
                    logout_menu_token => visit.form_token("/auth/logout", "delete"),
                }),
            )
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .ok()?;
        // The view's tags send theirs first, then the layout's (stylesheet, monitoring).
        let mut links = vec![self.resume_form.link.as_str(), views.preload_link.as_str()];
        if let Some(sentry) = &self.sentry {
            links.push(&sentry.monitoring.link);
        }
        let link = html::preload_links(&links);
        visit.respond_with_links(&self.site, body, link)
    }
}

pub async fn serve(
    edit: Arc<ResumeEdit>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let no_original = super::not_found::no_original();
    // With no Rails behind the front door any plain query key is read as Rails reads it (edit
    // reads `step` only, in the page's script).
    let harmless: &[&str] = if no_original {
        &["step", html::ANY_QUERY_KEY]
    } else {
        &HARMLESS_QUERY
    };
    // A JSON request with no Rails: `render :new` finds no JSON template, after `set_resume`.
    if no_original
        && let Some((visit, user, _)) =
            Visit::read_signed_in_json_flashed_with(&req, edit.site.keys(), false, harmless)
        && visit.format == html::Format::Json
        && let Some(response) = edit.answer_json(visit, user).await
    {
        return response;
    }
    // The request (its body is not `Sync`) is not borrowed across the queries' `await`.
    let read = Visit::read_signed_in_flashed(&req, edit.site.keys(), harmless);
    let base_url = html::base_url(req.headers());
    if let (Some((visit, user, flash)), Some(base_url)) = (read, base_url) {
        let fullpath = original_fullpath(req.uri());
        if let Some(response) = edit
            .answer(visit, user, flash.alert, base_url, fullpath)
            .await
        {
            return response;
        }
    }
    original::fallback("resume_edit", "declined", State(original), req).await
}

/// The résumé id in `/resumes/:id/edit`, plain digits only, as `units::resumes` reads it.
fn route(path: &str) -> Option<i64> {
    let id = path.strip_prefix("/resumes/")?.strip_suffix("/edit")?;
    if id.contains(['/', '.']) {
        return None;
    }
    super::resume_show::record_id(id)
}

/// `request.original_fullpath`: the path, and `?` and the query as sent when there is one.
pub(crate) fn original_fullpath(uri: &Uri) -> String {
    match uri.query() {
        Some(query) if !query.is_empty() => format!("{}?{query}", uri.path()),
        _ => uri.path().to_string(),
    }
}

/// `@resume.to_json(only: [...])` after `set_resume`, and `@resume.updated_at&.iso8601(6).to_json`,
/// from the row `RESUME_SQL` reads.
pub(super) fn resume_as_json(row: &str) -> Result<(String, String), String> {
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
    let mut updated_at = Json::Null;
    for ((name, kind), (_, value)) in RESUME_COLUMNS.iter().zip(fields) {
        if *name == "updated_at" {
            updated_at = value;
            continue;
        }
        let value = resumes::attribute(*kind, value).map_err(|why| format!("{name}: {why}"))?;
        out.insert((*name).to_string(), value);
    }
    // `set_resume`: "Always use AI-generated summary", when it is `present?`.
    if let Some(Json::String(english)) = out.get("professional_summary_english")
        && !english.chars().all(char::is_whitespace)
    {
        let english = english.clone();
        out.insert("professional_summary".into(), Json::String(english));
    }
    let updated_at = match updated_at {
        Json::Null => "null".to_string(),
        Json::String(text) => rails_session::as_json_encode(&Json::String(
            resumes::xmlschema(&text, 6).ok_or_else(|| format!("updated_at {text}"))?,
        )),
        other => return Err(format!("updated_at {other}")),
    };
    Ok((
        rails_session::as_json_encode(&Json::Object(out)),
        updated_at,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_plain_ids_only() {
        assert_eq!(route("/resumes/12/edit"), Some(12));
        for path in [
            "/resumes/12abc/edit",
            "/resumes/012/edit",
            "/resumes//edit",
            "/resumes/12/edit.json",
            "/resumes/12/experiences",
            "/resumes/9999999999999999999/edit",
        ] {
            assert_eq!(route(path), None, "{path}");
        }
    }

    #[test]
    fn fullpath_keeps_the_query_as_sent() {
        let uri: Uri = "/resumes/1/edit?step=2&locale=en".parse().expect("a URI");
        assert_eq!(original_fullpath(&uri), "/resumes/1/edit?step=2&locale=en");
        let uri: Uri = "/resumes/1/edit?".parse().expect("a URI");
        assert_eq!(original_fullpath(&uri), "/resumes/1/edit");
    }

    #[test]
    fn resume_as_set_resume_and_to_json_print_it() {
        let row = r#"{"id":7,"complete_name":"Sara <Dev> & Co","email":null,"phone_number":null,"city":null,"country":null,"professional_summary":"ملخص","professional_summary_english":"Builds \"fast\" apps.\u2028","is_draft":false,"draft_data":{ "step" : 2 },"updated_at":"2026-11-01T09:32:15.1234"}"#;
        assert_eq!(
            resume_as_json(row),
            Ok((
                r#"{"id":7,"complete_name":"Sara \u003cDev\u003e \u0026 Co","email":null,"phone_number":null,"city":null,"country":null,"professional_summary":"Builds \"fast\" apps.\u2028","professional_summary_english":"Builds \"fast\" apps.\u2028","is_draft":false,"draft_data":{"step":2}}"#.to_string(),
                r#""2026-11-01T09:32:15.123400Z""#.to_string()
            ))
        );
        // A blank English summary leaves the summary as it is.
        let row = r#"{"id":7,"complete_name":null,"email":null,"phone_number":null,"city":null,"country":null,"professional_summary":"ملخص","professional_summary_english":" 　","is_draft":true,"draft_data":null,"updated_at":"2026-11-01T09:32:15"}"#;
        let (json, updated_at) = resume_as_json(row).expect("JSON");
        assert!(json.contains(r#""professional_summary":"ملخص""#), "{json}");
        assert_eq!(updated_at, r#""2026-11-01T09:32:15.000000Z""#);
        for refused in [
            r#"{"id":7}"#,
            r#"{"id":7,"complete_name":null,"email":null,"phone_number":null,"city":null,"country":null,"professional_summary":null,"professional_summary_english":null,"is_draft":false,"draft_data":{"x":123456789012345678901234567890},"updated_at":"2026-11-01T09:32:15"}"#,
        ] {
            assert!(resume_as_json(refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn feature_flags_as_enabled_for_reads_them() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == name)
                    .map(|(_, v)| v.to_string())
            }
        };
        let flag = Flag::load(
            &env(&[
                ("COACH_ENABLED", "false"),
                ("COACH_TESTERS", " A@x.test , b@x.test"),
            ]),
            "COACH",
        );
        assert_eq!(flag.off_for("a@X.test"), Some(false));
        assert_eq!(flag.off_for("c@x.test"), Some(true));
        assert_eq!(flag.off_for(""), None);
        assert_eq!(flag.off_for("é@x.test"), None);
        assert_eq!(
            Flag::load(&env(&[]), "COACH").off_for("a@x.test"),
            Some(true)
        );
        let everyone = Flag::load(&env(&[("BILLING_ENABLED", "true")]), "BILLING");
        assert_eq!(everyone.off_for("a@x.test"), Some(false));
        let not_quite = Flag::load(&env(&[("BILLING_ENABLED", "TRUE")]), "BILLING");
        assert_eq!(not_quite.off_for("a@x.test"), Some(true));
    }

    /// `TestLogin.user?` in each `enabled_for?`: the test account is a tester for every flag
    /// while `TEST_LOGIN_TOKEN` (32+ characters) and `TEST_USER_EMAIL` are both set.
    #[test]
    fn the_test_login_account_is_a_tester() {
        let token = "t".repeat(32);
        let short = "t".repeat(31);
        let load = |pairs: Vec<(&'static str, String)>| {
            Flag::load(
                &move |name: &str| {
                    pairs
                        .iter()
                        .find(|(n, _)| *n == name)
                        .map(|(_, v)| v.clone())
                },
                "COACH",
            )
        };
        let on = load(vec![
            ("TEST_LOGIN_TOKEN", token.clone()),
            ("TEST_USER_EMAIL", " Test@X.test ".into()),
            ("COACH_TESTERS", "a@x.test".into()),
        ]);
        assert_eq!(on.off_for("test@x.test"), Some(false));
        assert_eq!(on.off_for("TEST@x.test"), Some(false));
        assert_eq!(on.off_for("a@x.test"), Some(false));
        assert_eq!(on.off_for("c@x.test"), Some(true));
        let short_token = load(vec![
            ("TEST_LOGIN_TOKEN", short),
            ("TEST_USER_EMAIL", "test@x.test".into()),
        ]);
        assert_eq!(short_token.off_for("test@x.test"), Some(true));
        let no_email = load(vec![
            ("TEST_LOGIN_TOKEN", token.clone()),
            ("TEST_USER_EMAIL", "  ".into()),
        ]);
        assert_eq!(no_email.off_for("test@x.test"), Some(true));
        let no_token = load(vec![("TEST_USER_EMAIL", "test@x.test".into())]);
        assert_eq!(no_token.off_for("test@x.test"), Some(true));
        let unsure = load(vec![
            ("TEST_LOGIN_TOKEN", token),
            ("TEST_USER_EMAIL", "té@x.test".into()),
        ]);
        assert_eq!(unsure.off_for("c@x.test"), None);
    }
}
