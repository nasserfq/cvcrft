//! What the signed-in Coach and Seera Apply pages share (`units::coach`, `units::my_jobs`): who
//! Rust serves, the feature flags the header and the controllers read, Rails' 404, and the page in
//! the app layout (app/views/layouts/application.html.erb) with its signed-in header.
//!
//! Who Rust serves is who `units::resumes` serves (`Visit::read_signed_in`, `PgUsers::session_user`,
//! `Visit::sign_in`), and only a user Billing is off for: the header's credit chip
//! (`header_credit_balance`) is left to Rails. With no Rails (`SEERA_ORIGINAL=none`) Rust prints
//! the chip too (`billing::Ledger::header_balance`, which may grant the signup bonus), and a flag
//! `off_for` is unsure of is read with `Flag::on_for`. Coach and JobApplications are read for the user as
//! `enabled_for?` reads them; the header prints their links, and each controller's
//! `require_*!` answers Rails' 404 page when its own flag is off.

use std::path::Path;
use std::sync::Arc;

use axum::http::{StatusCode, Uri};
use axum::response::Response;
use minijinja::Value;

use super::billing::{self, Ledger};
use super::html::assets::{self, Sentry, Vite, ViteTag};
use super::html::views;
use super::html::{self, Site, Visit};
use super::resume_edit::Flag;
use crate::rails_session::{PgUsers, SessionUser, WardenUser};

/// What the app layout needs, loaded once at start.
pub struct AppPage {
    pub site: Arc<Site>,
    pub db: PgUsers,
    /// public/404.html: Rails' answer to `RecordNotFound` and `RoutingError`.
    not_found: html::NotFoundPages,
    coach: Flag,
    jobs: Flag,
    billing: Flag,
    /// The wallet, for the credit chip: loaded only with no Rails behind the front door.
    ledger: Option<Ledger>,
    importmap: String,
    sentry: Option<Sentry>,
    vite: Vite,
}

/// The signed-in user and what is on for them.
pub struct Viewer {
    pub user: SessionUser,
    /// `Coach.enabled_for?(current_user)`.
    pub coach: bool,
    /// `JobApplications.enabled_for?(current_user)`.
    pub jobs: bool,
    /// `header_credit_balance` through `number_with_delimiter`, when `Billing.enabled_for?`.
    pub credit_balance: Option<String>,
}

/// One page's own parts, for the layout.
pub struct Page<'a> {
    /// `ControllerClass#action`, for Sentry's meta tag.
    pub route: &'static str,
    /// `content_for :title`.
    pub title: String,
    /// The view, rendered.
    pub content: String,
    /// `request.base_url` (`html::base_url`) and `request.original_fullpath`.
    pub base_url: String,
    pub fullpath: String,
    /// The `Link` entries the view's own tags send, before the layout's.
    pub view_links: &'a [&'a str],
}

impl AppPage {
    /// public/404.html, config/importmap.rb with Propshaft's manifest, Vite's manifest, and the
    /// feature flags and Sentry settings in `vars` (the environment).
    pub fn load(
        root: &Path,
        site: Arc<Site>,
        db: PgUsers,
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
            coach: Flag::load(&var, "COACH"),
            jobs: Flag::load(&var, "SEERA_APPLY"),
            billing: Flag::load(&var, "BILLING"),
            ledger: super::not_found::no_original()
                .then(|| Ledger::from_env(var).ok())
                .flatten(),
            importmap,
            sentry: Sentry::load(&vite, var)?,
            vite,
        })
    }

    /// `vite_javascript_tag name`, built at start.
    pub fn vite_tag(&self, name: &str) -> Result<ViteTag, String> {
        self.vite.javascript_tag(name)
    }

    /// The session's user, found as Warden finds it, with the locale settled as `switch_locale`
    /// settles it and the flags read for them. `None` when Rails should answer: no such user or a
    /// stale salt, Billing on (or unsure), a flag Rust cannot read for this email, a locale Rails
    /// would save on the user. `unit` names the caller in the log.
    pub async fn viewer(&self, unit: &str, visit: &mut Visit, user: &WardenUser) -> Option<Viewer> {
        let user = self
            .db
            .session_user(user)
            .await
            .map_err(|why| eprintln!("front door: {unit}: finding the user: {why}"))
            .ok()??;
        let billing_on = self.billing.on(&user.email)?;
        let coach = self.coach.on(&user.email)?;
        let jobs = self.jobs.on(&user.email)?;
        visit.sign_in_as(user.id, &user.locale).await?;
        // The layout's header asks for the balance after the view: nothing the view reads
        // depends on it.
        let credit_balance = match (billing_on, &self.ledger) {
            (false, _) => None,
            (true, None) => return None,
            (true, Some(ledger)) => Some(billing::delimit(i64::from(
                ledger
                    .header_balance(user.id)
                    .await
                    .map_err(|why| {
                        eprintln!("front door: {unit}: balance of user {}: {why}", user.id)
                    })
                    .ok()??,
            ))),
        };
        Some(Viewer {
            user,
            coach,
            jobs,
            credit_balance,
        })
    }

    /// `Coach.enabled_for?` for this email, `None` for a flag Rust cannot read: for the answers
    /// that print no page (a JSON request to the coach's pages).
    pub fn coach_on(&self, email: &str) -> Option<bool> {
        self.coach.on(email)
    }

    /// Rails' 404 page, as `html::not_found` sends it.
    pub fn not_found(&self, visit: &Visit) -> Response {
        html::not_found(
            self.not_found.page(visit),
            visit.head(),
            Some(visit.request_id()),
            visit.started(),
        )
    }

    /// The view in the app layout with the signed-in header, and the `Link` header the view's then
    /// the layout's tags send. `visit.print_tokens()` must have run (the view's forms used them).
    pub fn respond(&self, visit: Visit, viewer: Viewer, page: Page<'_>) -> Option<Response> {
        self.respond_with(visit, viewer, page, minijinja::context! {})
    }

    /// As `respond`, with the view's `content_for :head` (rendered) in the layout's head.
    pub fn respond_with_head(
        &self,
        visit: Visit,
        viewer: Viewer,
        page: Page<'_>,
        head: Option<String>,
    ) -> Option<Response> {
        let head = head.map(Value::from_safe_string);
        self.respond_with(visit, viewer, page, minijinja::context! { head })
    }

    /// As `respond`, with what else the view set for the layout (`content_for :head`,
    /// `:body_class`, `:ambient_scrolls`, `:description`) in `extra`.
    pub fn respond_with(
        &self,
        visit: Visit,
        viewer: Viewer,
        page: Page<'_>,
        extra: Value,
    ) -> Option<Response> {
        self.respond_status(visit, viewer, page, extra, StatusCode::OK)
    }

    /// As `respond_with`, rendered with `status:`: a status other than 200 gets Rails' `no-cache`
    /// and no ETag (Rack::ETag digests a 200 or 201 only).
    pub fn respond_status(
        &self,
        visit: Visit,
        viewer: Viewer,
        page: Page<'_>,
        extra: Value,
        status: StatusCode,
    ) -> Option<Response> {
        let sentry = self.sentry.as_ref().map(|sentry| {
            minijinja::context! {
                dsn => sentry.dsn.clone(),
                route => page.route,
                release => sentry.release.clone(),
                monitoring_tag => Value::from_safe_string(sentry.monitoring.html.clone()),
            }
        });
        let body = self
            .site
            .views
            .render(
                "layouts/application.html",
                visit.context(minijinja::value::merge_maps([extra, minijinja::context! {
                    content => Value::from_safe_string(page.content),
                    title => page.title,
                    original_url => format!("{}{}", page.base_url, page.fullpath),
                    base_url => page.base_url,
                    javascript_importmap_tags => Value::from_safe_string(self.importmap.clone()),
                    sentry => sentry,
                    user_signed_in => true,
                    user_email => viewer.user.email,
                    coach_enabled => viewer.coach,
                    jobs_enabled => viewer.jobs,
                    credit_balance => viewer.credit_balance,
                    logout_nav_token => visit.form_token("/auth/logout", "delete"),
                    logout_menu_token => visit.form_token("/auth/logout", "delete"),
                }])),
            )
            .map_err(|why| eprintln!("front door: {}: {why}", page.route))
            .ok()?;
        let mut links: Vec<&str> = page.view_links.to_vec();
        links.push(&self.site.views.preload_link);
        if let Some(sentry) = &self.sentry {
            links.push(&sentry.monitoring.link);
        }
        let link = html::preload_links(&links);
        if status == StatusCode::OK {
            visit.respond_with_links(&self.site, body, link)
        } else {
            visit.respond_status_with_links(&self.site, body, link, status)
        }
    }
}

/// `request.original_fullpath`: the path, and `?` and the query as sent when there is one.
pub fn original_fullpath(uri: &Uri) -> String {
    match uri.query() {
        Some(query) if !query.is_empty() => format!("{}?{query}", uri.path()),
        _ => uri.path().to_string(),
    }
}

/// A record id in the path as `units::resumes` reads it: plain digits, no leading zero, within
/// `bigint`. Rails reads `12abc` as 12, so anything else stays with Rails.
pub fn plain_id(id: &str) -> Option<i64> {
    let plain = !id.is_empty()
        && id.len() <= 18
        && id.bytes().all(|b| b.is_ascii_digit())
        && !id.starts_with('0');
    if plain { id.parse().ok() } else { None }
}

/// Ruby's `blank?` for a string: empty or only whitespace (`[[:space:]]`, Unicode's White_Space).
pub fn blank(text: &str) -> bool {
    text.chars().all(char::is_whitespace)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_ids_only() {
        assert_eq!(plain_id("3000000401"), Some(3_000_000_401));
        for id in ["", "0", "012", "12abc", "1.5", "9999999999999999999"] {
            assert_eq!(plain_id(id), None, "{id}");
        }
    }

    #[test]
    fn blank_as_ruby_reads_it() {
        assert!(blank(""));
        assert!(blank(" \t\u{3000}\u{a0}"));
        assert!(!blank(" x "));
    }
}
