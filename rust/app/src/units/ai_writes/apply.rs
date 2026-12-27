//! Seera Apply's writes (packs/job_applications), for a user `AiWrites` serves and
//! `JobApplications.enabled_for?` lets in, as the dashboard and setup forms send them (a form
//! post with `_method=patch` and `authenticity_token`):
//! - `PATCH /my-jobs/preferences` (`PreferencesController#update`): the titles split, squished and
//!   cut as `preference_params` does, the cities; the row inserted or its changed columns updated;
//!   then `MatchJob.perform_later(user id)` when they changed and `AiCircuit.busy?` is false (the
//!   breaker read as `AiWrites::busy`, queue `default`); the redirect with `saved`.
//! - `PATCH /my-jobs/setup` (`ProfilesController#update`): `rate_limit_per_user`
//!   `seera-apply-profile` (30 a minute), the six answers stripped (`expected_salary_sar` without
//!   commas, always assigned), the consent, the profile's validations, then `save!` and
//!   `give_consent!` unless consented, in one transaction; the redirect with `saved`.
//! - `PATCH /my-jobs/sending` (`ProfilesController#sending`): the same rate limit; a state outside
//!   `STATES` is `head :bad_request`; no profile, or no consent for `on`/`paused`, redirects to the
//!   setup; else `update!(state: "on")`, `pause!` or `turn_off!` (only the columns that change);
//!   the redirect to the dashboard.
//! - `PATCH /my-jobs/applications/:id/approve` and `skip` (`ApplicationsController`):
//!   `rate_limit_per_user` `seera-apply-application` (30 a minute), the user's application (another's
//!   or none: the 404 page), `approve!` (`needs_approval -> queued` with `approved_at`, then
//!   `SendJob.perform_later(id)`, `sidekiq_options retry: false`, queue `apply_browser`) or `skip!`
//!   (`needs_approval`, `needs_answer` or `queued` -> `skipped`), each a conditional `update_all`;
//!   the redirect with `approved`/`skipped`, or `stale` when the row had moved on.
//! - `PATCH /my-jobs/applications/:id/answer`: the same rate limit and 404, `answer_params` (only
//!   the ids in `missing`; a checkbox question with options takes a list, compacted, any other a
//!   stripped text; a value of the other shape is dropped as `permit` drops it), then `answer!`:
//!   nothing left or a row not `needs_answer` is `stale`; else the answers merged and either
//!   `needs_answer` with what is still missing or `needs_approval`/`queued` (`approval_required`,
//!   or fewer than `APPROVALS_REQUIRED` sent) in one conditional update, then `remember_answers`
//!   (not files, not `Sensitive`, by `Profile.answer_key`) into the profile's `saved_answers`
//!   under its lock, the last `MAX_SAVED_ANSWERS` kept; the redirect with `saved`.
//!
//! Rails keeps: what the models refuse (the preference's titles or cities, the profile's
//! validations, a missing consent: Rails' 422 or alert; with no Rails, `SEERA_ORIGINAL=none`, Rust
//! answers them, the setup form again through `units::my_jobs`), a `linkedin_url` Rust does not parse as
//! `URI.parse` does (anything but a plain `https://host/path`), values that are not text, a NUL,
//! answers sent as JSON or not as a hash, an application row the worker did not write as it does,
//! and whatever `AiWrites` and `units::writes` leave to it.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value as Json, json};

use super::{AiWrites, Busy, Refusal, Throttle};
use crate::effects::pg::timestamp;
use crate::effects::sidekiq::Job;
use crate::effects::solid_cache;
use crate::original::{self, Original};
use crate::units::app_page::plain_id;
use crate::units::html::{self, Format, Visit};
use crate::units::my_jobs::{MyJobs, SetupForm, constant_integer, constant_string, constant_words};
use crate::units::resume_edit::Flag;
use crate::units::writes::{self, Csrf, Write};

/// Kill switch: `RUST_ANYTHING_UNIT_MY_JOBS_WRITES=original` leaves Seera Apply's writes to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_MY_JOBS_WRITES";

/// The routes this unit takes. `/my-jobs/setup` is also the setup page (`units::my_jobs`), which
/// keeps GET and HEAD.
pub const PATHS: [&str; 4] = [
    "/my-jobs/preferences",
    "/my-jobs/setup",
    "/my-jobs/sending",
    "/my-jobs/applications/{id}/{action}",
];

/// The texts the actions print, checked at start for both locales.
pub(super) const TEXTS: [&str; 4] = [
    "seera_apply.flash.saved",
    "seera_apply.flash.approved",
    "seera_apply.flash.skipped",
    "seera_apply.flash.stale",
];

const PROFILE_THROTTLE: Throttle = Throttle {
    controller_path: "job_applications/profiles",
    name: "seera-apply-profile",
    to: 30,
    within: Duration::from_secs(60),
};

const APPLICATION_THROTTLE: Throttle = Throttle {
    controller_path: "job_applications/applications",
    name: "seera-apply-application",
    to: 30,
    within: Duration::from_secs(60),
};

/// `Preference::MAX_TITLES`, `MAX_TITLE_LENGTH`.
const MAX_TITLES: usize = 10;
const MAX_TITLE_LENGTH: usize = 80;
/// `Profile::STATES`.
const STATES: [&str; 3] = ["off", "on", "paused"];
/// `Profile`'s `length: { maximum: 60 }` on `nationality`.
const MAX_NATIONALITY: usize = 60;
/// `ProfilesController::FIELDS`, in order.
const FIELDS: [&str; 6] = [
    "nationality",
    "visa_status",
    "notice_period",
    "expected_salary_sar",
    "phone",
    "linkedin_url",
];

/// What Seera Apply's writes load at start, besides `AiWrites`.
pub struct ApplyWrites {
    ai: Arc<AiWrites>,
    jobs: Flag,
    visa_statuses: Vec<String>,
    notice_periods: Vec<String>,
    consent_version: String,
    cities: Vec<String>,
    not_found: html::NotFoundPages,
    /// `JobApplications::APPROVALS_REQUIRED`.
    approvals_required: i64,
    /// `Profile::MAX_SAVED_ANSWERS`.
    max_saved_answers: usize,
    /// The setup page, which `update` renders again when it refuses the answers (no Rails).
    setup_page: Option<Arc<MyJobs>>,
}

impl ApplyWrites {
    pub fn load(
        root: &Path,
        ai: Arc<AiWrites>,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, String> {
        for locale in ["ar", "en"] {
            for key in TEXTS {
                ai.site.views.text(locale, key)?;
            }
        }
        let not_found = html::NotFoundPages::load(root)?;
        Ok(Self {
            jobs: Flag::load(&env, "SEERA_APPLY"),
            visa_statuses: constant_words("VISA_STATUSES")?,
            notice_periods: constant_words("NOTICE_PERIODS")?,
            consent_version: constant_string("CONSENT_VERSION")?,
            cities: constant_words("CITIES")?,
            not_found,
            approvals_required: i64::from(constant_integer("APPROVALS_REQUIRED")?),
            max_saved_answers: usize::try_from(constant_integer("MAX_SAVED_ANSWERS")?)
                .map_err(|e| e.to_string())?,
            ai,
            setup_page: None,
        })
    }

    /// The setup page `update` renders again with no Rails behind the front door.
    pub fn with_setup_page(mut self, page: Option<Arc<MyJobs>>) -> Self {
        self.setup_page = page;
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Preferences,
    Setup,
    Sending,
    Approve,
    Skip,
    Answer,
}

fn route(path: &str) -> Option<(Action, Option<i64>)> {
    match path {
        "/my-jobs/preferences" => return Some((Action::Preferences, None)),
        "/my-jobs/setup" => return Some((Action::Setup, None)),
        "/my-jobs/sending" => return Some((Action::Sending, None)),
        _ => {}
    }
    let (id, action) = path
        .strip_prefix("/my-jobs/applications/")?
        .split_once('/')?;
    let action = match action {
        "approve" => Action::Approve,
        "skip" => Action::Skip,
        "answer" => Action::Answer,
        _ => return None,
    };
    Some((action, Some(plain_id(id)?)))
}

pub async fn serve(
    apply: Arc<ApplyWrites>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let Some((action, id)) = route(req.uri().path()) else {
        return original::fallback("ai_writes/apply", "other-route", State(original), req).await;
    };
    let headers = req.headers().clone();
    let (write, sent) = match writes::read(req, apply.ai.site.keys(), Csrf::Always).await {
        Ok(read) => read,
        Err(why) => return (StatusCode::PAYLOAD_TOO_LARGE, why).into_response(),
    };
    if let Some(write) = write
        && let Some(response) = answer(&apply, write, action, id, &headers).await
    {
        return response;
    }
    original::fallback(
        "ai_writes/apply",
        "declined",
        State(original),
        sent.into_request(),
    )
    .await
}

async fn answer(
    apply: &ApplyWrites,
    mut write: Write,
    action: Action,
    id: Option<i64>,
    headers: &axum::http::HeaderMap,
) -> Option<Response> {
    if write.method != Method::PATCH {
        return None;
    }
    let ai = &apply.ai;
    let user = ai.user(&mut write, SWITCH).await?;
    if apply.jobs.off_for(&user.email)? {
        return None;
    }
    let refusal = Refusal::read(&write.visit, headers, &write.base_url)?;
    match (action, id) {
        (Action::Preferences, _) => preferences(apply, write, user.id, headers).await,
        (Action::Setup, _) => setup(apply, write, user.id, &refusal).await,
        (Action::Sending, _) => sending(apply, write, user.id, &refusal).await,
        (Action::Approve | Action::Skip, Some(id)) => {
            application(apply, write, user.id, id, action, &refusal, headers).await
        }
        (Action::Answer, Some(id)) => answer_application(apply, write, user.id, id, &refusal).await,
        _ => None,
    }
}

/// `redirect_to path, notice:` (or `alert:`) as an absolute URL.
fn redirect(
    apply: &ApplyWrites,
    mut visit: Visit,
    base_url: &str,
    path: &str,
    flash: Option<(&'static str, &str)>,
) -> Option<Response> {
    if let Some((name, key)) = flash {
        let text = apply.ai.site.views.text(visit.locale, key).ok()?;
        visit.set_flash(name, text);
    }
    visit.redirect(&apply.ai.site, &format!("{base_url}{path}"))
}

/// An exception after the first write: Rails' 500 page.
fn server_error(ai: &AiWrites, visit: &Visit, why: &str) -> Response {
    eprintln!("front door: {SWITCH}: {why}");
    html::public_exception(
        StatusCode::INTERNAL_SERVER_ERROR,
        &ai.error_page,
        false,
        Some(visit.request_id()),
        visit.started(),
    )
}

// --- preferences ---

/// `params.fetch(:preference, {}).permit(:titles, cities: [])` turned into attributes as
/// `preference_params` does: `None` (Rails) for what Rust does not read the same.
#[derive(Debug, PartialEq)]
struct PreferenceParams {
    titles: Option<Vec<String>>,
    cities: Option<Vec<String>>,
}

/// An `apply_preferences` row: id, titles, cities (an element may be NULL in Postgres).
type PreferenceRow = (i64, Vec<Option<String>>, Vec<Option<String>>);

fn preference_params(params: &Map<String, Json>) -> Option<PreferenceParams> {
    let fields = match params.get("preference") {
        None => {
            return Some(PreferenceParams {
                titles: None,
                cities: None,
            });
        }
        Some(Json::Object(fields)) => fields,
        Some(_) => return None,
    };
    let titles = match fields.get("titles") {
        None => None,
        Some(Json::String(text)) if !text.contains('\0') => Some(split_titles(text)),
        Some(Json::Null) => Some(Vec::new()),
        Some(_) => return None,
    };
    let cities = match fields.get("cities") {
        None => None,
        Some(Json::Array(items)) => {
            let mut cities: Vec<String> = Vec::new();
            for item in items {
                let Json::String(city) = item else {
                    return None;
                };
                if !writes::blank(Some(city)) && !cities.contains(city) {
                    cities.push(city.clone());
                }
            }
            Some(cities)
        }
        Some(_) => return None,
    };
    Some(PreferenceParams { titles, cities })
}

/// `to_s.split(/[,،\n]/).map(&:squish).compact_blank.uniq.first(MAX_TITLES)`.
fn split_titles(text: &str) -> Vec<String> {
    let mut titles: Vec<String> = Vec::new();
    for part in text.split([',', '،', '\n']) {
        let squished = part
            .split(char::is_whitespace)
            .filter(|w| !w.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if !squished.is_empty() && !titles.contains(&squished) {
            titles.push(squished);
        }
    }
    titles.truncate(MAX_TITLES);
    titles
}

async fn preferences(
    apply: &ApplyWrites,
    write: Write,
    user_id: i64,
    headers: &axum::http::HeaderMap,
) -> Option<Response> {
    let ai = &apply.ai;
    let params = preference_params(&write.params)?;
    let pool = ai.db.primary();
    let existing: Option<PreferenceRow> = sqlx::query_as(
        "SELECT \"id\", \"titles\", \"cities\" FROM \"apply_preferences\" WHERE \
         \"apply_preferences\".\"user_id\" = $1 LIMIT 1",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .map_err(|why| eprintln!("front door: {SWITCH}: the preference: {why}"))
    .ok()?;
    let (row, old_titles, old_cities) = match existing {
        Some((id, titles, cities)) => (
            Some(id),
            titles.into_iter().collect::<Option<Vec<_>>>()?,
            cities.into_iter().collect::<Option<Vec<_>>>()?,
        ),
        None => (None, Vec::new(), Vec::new()),
    };
    let titles = params.titles.unwrap_or_else(|| old_titles.clone());
    let cities = params.cities.unwrap_or_else(|| old_cities.clone());
    let titles_valid =
        titles.len() <= MAX_TITLES && titles.iter().all(|t| t.chars().count() <= MAX_TITLE_LENGTH);
    let cities_valid = cities.iter().all(|c| apply.cities.contains(c));
    if !(titles_valid && cities_valid) {
        // `save` fails: nothing written, the alert naming the fields. With Rails behind the front
        // door, Rails answers.
        if !crate::units::not_found::no_original() {
            return None;
        }
        let mut visit = write.visit;
        let text = apply.invalid_alert(visit.locale, !titles_valid, !cities_valid)?;
        visit.set_flash("alert", text);
        return visit.redirect(&ai.site, &format!("{}/my-jobs", write.base_url));
    }
    let titles_changed = titles != old_titles;
    let cities_changed = cities != old_cities;
    let changed = titles_changed || cities_changed;
    // `AiCircuit.busy?` runs only when the attributes changed; read now, before any write.
    let busy = if changed {
        Some(ai.busy("default", SystemTime::now(), SWITCH).await?)
    } else {
        None
    };
    let trace = ai.trace(headers)?;
    let visit = write.visit;
    let now = timestamp(SystemTime::now());
    let saved = match row {
        None => sqlx::query(
            "INSERT INTO \"apply_preferences\" (\"user_id\", \"titles\", \"cities\", \
                 \"created_at\", \"updated_at\") VALUES ($1, $2, $3, $4::timestamp, $4::timestamp)",
        )
        .bind(user_id)
        .bind(&titles)
        .bind(&cities)
        .bind(&now)
        .execute(pool)
        .await
        .map(|_| ()),
        Some(id) if changed => {
            let mut sets = Vec::new();
            if titles_changed {
                sets.push("\"titles\" = $2");
            }
            if cities_changed {
                sets.push("\"cities\" = $3");
            }
            sets.push("\"updated_at\" = $4::timestamp");
            // The column names are this function's own constants.
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE \"apply_preferences\" SET {} WHERE \"apply_preferences\".\"id\" = $1",
                sets.join(", ")
            )))
            .bind(id)
            .bind(&titles)
            .bind(&cities)
            .bind(&now)
            .execute(pool)
            .await
            .map(|_| ())
        }
        Some(_) => Ok(()),
    };
    if let Err(why) = saved {
        return Some(server_error(ai, &visit, &why.to_string()));
    }
    if let Some(busy) = busy {
        if let Some(expired) = &busy.expired
            && let Err(why) = solid_cache::delete(ai.db.cache(), expired).await
        {
            eprintln!("front door: {SWITCH}: AiCircuit: deleting the expired entry: {why}");
        }
        if !busy.busy {
            let job = Job {
                class: "JobApplications::MatchJob",
                queue: "default",
                arguments: vec![json!(user_id)],
                locale: visit.locale,
            };
            if let Err(why) = ai
                .redis
                .push("default", &job.payload(trace, SystemTime::now()))
                .await
            {
                return Some(server_error(ai, &visit, &why));
            }
        }
    }
    let base_url = write.base_url;
    redirect(
        apply,
        visit,
        &base_url,
        "/my-jobs",
        Some(("notice", "seera_apply.flash.saved")),
    )
}

// --- profile ---

/// An `apply_profiles` row as the validations read it.
#[derive(Clone, Debug, Default, PartialEq)]
struct Profile {
    nationality: Option<String>,
    visa_status: Option<String>,
    notice_period: Option<String>,
    expected_salary_sar: Option<i32>,
    phone: Option<String>,
    linkedin_url: Option<String>,
    state: String,
    consent_version: Option<String>,
    consented: bool,
}

type ProfileRow = (
    i64,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i32>,
    Option<String>,
    Option<String>,
    String,
    Option<String>,
    bool,
);

const PROFILE_SQL: &str = "SELECT \"id\", \"nationality\", \"visa_status\", \"notice_period\", \
     \"expected_salary_sar\", \"phone\", \"linkedin_url\", \"state\", \"consent_version\", \
     \"consented_at\" IS NOT NULL FROM \"apply_profiles\" WHERE \"apply_profiles\".\"user_id\" = $1 \
     LIMIT 1";

async fn find_profile(pool: &sqlx::PgPool, user_id: i64) -> Option<Option<(i64, Profile)>> {
    let row: Option<ProfileRow> = sqlx::query_as(PROFILE_SQL)
        .bind(user_id)
        .fetch_optional(pool)
        .await
        .map_err(|why| eprintln!("front door: {SWITCH}: the profile: {why}"))
        .ok()?;
    Some(row.map(|r| {
        (
            r.0,
            Profile {
                nationality: r.1,
                visa_status: r.2,
                notice_period: r.3,
                expected_salary_sar: r.4,
                phone: r.5,
                linkedin_url: r.6,
                state: r.7,
                consent_version: r.8,
                consented: r.9,
            },
        )
    }))
}

impl ApplyWrites {
    /// `t("seera_apply.flash.invalid", fields: fields.to_sentence)` for a preference whose titles
    /// or cities `save` refused: `field_label` of each (the titles' heading, the cities' names
    /// joined with " · "), joined as English's `support.array` joins them (Arabic falls back on it,
    /// `config.i18n.fallbacks`).
    fn invalid_alert(&self, locale: &str, titles: bool, cities: bool) -> Option<String> {
        let views = &self.ai.site.views;
        let mut fields = Vec::new();
        if titles {
            fields.push(views.text(locale, "seera_apply.titles").ok()?);
        }
        if cities {
            let names = self
                .cities
                .iter()
                .map(|city| {
                    views
                        .text(locale, &format!("seera_apply.cities.{city}"))
                        .ok()
                })
                .collect::<Option<Vec<_>>>()?;
            fields.push(names.join(" · "));
        }
        views
            .text_with(
                locale,
                "seera_apply.flash.invalid",
                &[("fields", fields.join(" and "))],
            )
            .ok()
    }

    /// `consented?`.
    fn consented(&self, profile: &Profile) -> bool {
        profile.consent_version.as_deref() == Some(self.consent_version.as_str())
            && profile.consented
    }

    /// `valid?`: `None` when Rust cannot tell (a `linkedin_url` outside what it parses).
    fn valid(&self, profile: &Profile) -> Option<bool> {
        Some(self.errors(profile)?.is_empty())
    }

    /// `errors.attribute_names.uniq` after `valid?`, in the validations' order. `None` when Rust
    /// cannot tell (a `linkedin_url` outside what it parses).
    fn errors(&self, profile: &Profile) -> Option<Vec<&'static str>> {
        let nationality = profile.nationality.as_deref();
        let inside = |value: &Option<String>, list: &[String]| {
            value
                .as_deref()
                .is_some_and(|v| list.iter().any(|item| item == v))
        };
        let linkedin = linkedin_check(profile.linkedin_url.as_deref().unwrap_or(""))?;
        let checks = [
            (
                "nationality",
                !writes::blank(nationality)
                    && nationality.is_some_and(|n| n.chars().count() <= MAX_NATIONALITY),
            ),
            (
                "visa_status",
                inside(&profile.visa_status, &self.visa_statuses),
            ),
            (
                "notice_period",
                inside(&profile.notice_period, &self.notice_periods),
            ),
            ("state", STATES.contains(&profile.state.as_str())),
            (
                "expected_salary_sar",
                profile
                    .expected_salary_sar
                    .is_none_or(|s| s > 0 && s < 10_000_000),
            ),
            ("phone", phone_valid(profile.phone.as_deref().unwrap_or(""))),
            ("linkedin_url", linkedin),
        ];
        Some(
            checks
                .into_iter()
                .filter(|(_, ok)| !ok)
                .map(|(name, _)| name)
                .collect(),
        )
    }
}

/// `PHONE_FORMAT`: `\A\+?[0-9 ]{8,16}\z`.
fn phone_valid(phone: &str) -> bool {
    let digits = phone.strip_prefix('+').unwrap_or(phone);
    (8..=16).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit() || b == b' ')
}

/// `linkedin_url_is_linkedin`: text that does not start with `https:` (any case) is never a
/// `URI::HTTPS` (another scheme, a relative reference, or `URI::InvalidURIError`), so invalid;
/// else as `linkedin_valid` reads it.
fn linkedin_check(url: &str) -> Option<bool> {
    if !url
        .get(..6)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https:"))
    {
        return Some(false);
    }
    linkedin_valid(url)
}

/// `linkedin_url_is_linkedin` for a plain `https://host[/path]` (no user, port, query or
/// fragment): `URI.parse` gives a `URI::HTTPS` with that host. `None` for anything else.
fn linkedin_valid(url: &str) -> Option<bool> {
    let rest = url.strip_prefix("https://")?;
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let plain_host = !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
    let plain_path = path
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-._~/".contains(&b));
    if !plain_host || !plain_path {
        return None;
    }
    let host = host.to_ascii_lowercase();
    Some(host == "linkedin.com" || host.ends_with(".linkedin.com"))
}

/// Ruby's `String#strip` on text with no NUL: ASCII white space at both ends.
fn ruby_strip(text: &str) -> &str {
    text.trim_matches(['\t', '\n', '\x0b', '\x0c', '\r', ' '])
}

/// `profile_params` applied to `profile` (`assign_attributes`): `None` (Rails) for values that
/// are not text, a NUL, or a salary Rust does not cast as Active Record does.
fn assign_profile(params: &Map<String, Json>, profile: &mut Profile) -> Option<()> {
    let fields = match params.get("profile") {
        None => Map::new(),
        Some(Json::Object(fields)) => fields.clone(),
        Some(_) => return None,
    };
    let mut values: Vec<(&str, String)> = Vec::new();
    for name in FIELDS {
        match fields.get(name) {
            None => {}
            Some(Json::String(text)) if !text.contains('\0') => {
                values.push((name, ruby_strip(text).to_string()));
            }
            Some(_) => return None,
        }
    }
    let mut salary: Option<String> = None;
    for (name, value) in values {
        match name {
            "nationality" => profile.nationality = Some(value),
            "visa_status" => profile.visa_status = Some(value),
            "notice_period" => profile.notice_period = Some(value),
            "phone" => profile.phone = Some(value),
            "linkedin_url" => profile.linkedin_url = Some(value),
            _ => salary = Some(value),
        }
    }
    // `attrs["expected_salary_sar"] = attrs["expected_salary_sar"].presence&.delete(",")`: always
    // assigned, nil when absent or blank.
    profile.expected_salary_sar = match salary.filter(|s| !writes::blank(Some(s))) {
        None => None,
        Some(text) => {
            let digits = text.replace(',', "");
            if digits.is_empty() || digits.len() > 9 || !digits.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            Some(digits.parse().ok()?)
        }
    };
    Some(())
}

/// The columns `save!` writes for the changes from `old` to `new`, as SQL text values.
fn profile_changes(old: &Profile, new: &Profile) -> Vec<(&'static str, Option<String>)> {
    let mut changes = Vec::new();
    let mut text = |name, a: &Option<String>, b: &Option<String>| {
        if a != b {
            changes.push((name, b.clone()));
        }
    };
    text("nationality", &old.nationality, &new.nationality);
    text("visa_status", &old.visa_status, &new.visa_status);
    text("notice_period", &old.notice_period, &new.notice_period);
    let (a, b) = (
        old.expected_salary_sar.map(|s| s.to_string()),
        new.expected_salary_sar.map(|s| s.to_string()),
    );
    text("expected_salary_sar", &a, &b);
    text("phone", &old.phone, &new.phone);
    text("linkedin_url", &old.linkedin_url, &new.linkedin_url);
    changes
}

/// `UPDATE apply_profiles SET <changes>, updated_at WHERE id`, in a transaction.
async fn update_profile(
    tx: &mut sqlx::PgConnection,
    id: i64,
    changes: &[(&'static str, Option<String>)],
    now: &str,
) -> Result<(), sqlx::Error> {
    if changes.is_empty() {
        return Ok(());
    }
    let mut sets = Vec::new();
    for (i, (name, _)) in changes.iter().enumerate() {
        let cast = match *name {
            "expected_salary_sar" => "::integer",
            "consented_at" => "::timestamp",
            _ => "",
        };
        sets.push(format!("\"{name}\" = ${}{cast}", i + 2));
    }
    sets.push(format!(
        "\"updated_at\" = ${}::timestamp",
        changes.len() + 2
    ));
    let sql = format!(
        "UPDATE \"apply_profiles\" SET {} WHERE \"apply_profiles\".\"id\" = $1",
        sets.join(", ")
    );
    // The column names come from this module's constants, never from the request.
    let mut query = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(id);
    for (_, value) in changes {
        query = query.bind(value.clone());
    }
    query.bind(now).execute(tx).await.map(|_| ())
}

async fn setup(
    apply: &ApplyWrites,
    write: Write,
    user_id: i64,
    refusal: &Refusal,
) -> Option<Response> {
    let ai = &apply.ai;
    let pool = ai.db.primary();
    let found = find_profile(pool, user_id).await?;
    let old = found
        .as_ref()
        .map(|(_, p)| p.clone())
        .unwrap_or_else(|| Profile {
            state: "off".into(),
            ..Profile::default()
        });
    let mut profile = old.clone();
    assign_profile(&write.params, &mut profile)?;
    let consent_missing = write.params.get("consent") != Some(&Json::String("1".into()));
    let errors = apply.errors(&profile)?;
    // Missing consent or an invalid profile renders the form again (422): Rails, or with no
    // Rails behind the front door the setup page (`units::my_jobs`), after the rate limit.
    if consent_missing || !errors.is_empty() {
        let page = apply.setup_page.as_ref()?;
        if !crate::units::not_found::no_original() || errors.contains(&"state") {
            return None;
        }
        let visit = match ai
            .gate(
                write.visit,
                refusal,
                &PROFILE_THROTTLE,
                user_id,
                &Busy::unread(),
                SWITCH,
            )
            .await?
        {
            Ok(visit) => visit,
            Err(refused) => return Some(refused),
        };
        let form = SetupForm {
            consented: apply.consented(&profile),
            nationality: profile.nationality,
            visa_status: profile.visa_status,
            notice_period: profile.notice_period,
            expected_salary_sar: profile.expected_salary_sar,
            phone: profile.phone,
            linkedin_url: profile.linkedin_url,
            consent_param: !consent_missing,
            consent_missing,
            errors,
        };
        let (request_id, started) = (visit.request_id(), visit.started());
        return Some(
            page.setup_refused(visit, write.base_url, form)
                .await
                .unwrap_or_else(|| {
                    eprintln!("front door: {SWITCH}: the setup form could not be rendered");
                    html::public_exception(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        &ai.error_page,
                        false,
                        Some(request_id),
                        started,
                    )
                }),
        );
    }
    let visit = match ai
        .gate(
            write.visit,
            refusal,
            &PROFILE_THROTTLE,
            user_id,
            &Busy::unread(),
            SWITCH,
        )
        .await?
    {
        Ok(visit) => visit,
        Err(refused) => return Some(refused),
    };
    let consented = apply.consented(&profile);
    let version = apply.consent_version.clone();
    let saved = async {
        let mut tx = pool.begin().await?;
        let now = timestamp(SystemTime::now());
        let id = match &found {
            Some((id, _)) => {
                update_profile(&mut tx, *id, &profile_changes(&old, &profile), &now).await?;
                *id
            }
            None => {
                sqlx::query_scalar(
                    "INSERT INTO \"apply_profiles\" (\"user_id\", \"nationality\", \"visa_status\", \
                     \"notice_period\", \"expected_salary_sar\", \"phone\", \"linkedin_url\", \
                     \"state\", \"consent_version\", \"consented_at\", \"saved_answers\", \
                     \"created_at\", \"updated_at\") VALUES ($1, $2, $3, $4, $5, $6, $7, 'off', NULL, \
                     NULL, '{}', $8::timestamp, $8::timestamp) RETURNING \"id\"",
                )
                .bind(user_id)
                .bind(&profile.nationality)
                .bind(&profile.visa_status)
                .bind(&profile.notice_period)
                .bind(profile.expected_salary_sar)
                .bind(&profile.phone)
                .bind(&profile.linkedin_url)
                .bind(&now)
                .fetch_one(&mut *tx)
                .await?
            }
        };
        if !consented {
            // `give_consent!`: `update!(consent_version:, consented_at: Time.current, state: "on")`,
            // the columns that change (`consented_at` always does).
            let now = timestamp(SystemTime::now());
            let state_was = if found.is_some() { profile.state.as_str() } else { "off" };
            let mut changes: Vec<(&'static str, Option<String>)> = Vec::new();
            let version_was = if found.is_some() { profile.consent_version.clone() } else { None };
            if version_was.as_deref() != Some(version.as_str()) {
                changes.push(("consent_version", Some(version.clone())));
            }
            changes.push(("consented_at", Some(now.clone())));
            if state_was != "on" {
                changes.push(("state", Some("on".into())));
            }
            update_profile(&mut tx, id, &changes, &now).await?;
        }
        tx.commit().await?;
        Ok::<_, sqlx::Error>(())
    }
    .await;
    if let Err(why) = saved {
        return Some(server_error(ai, &visit, &why.to_string()));
    }
    redirect(
        apply,
        visit,
        &write.base_url,
        "/my-jobs",
        Some(("notice", "seera_apply.flash.saved")),
    )
}

async fn sending(
    apply: &ApplyWrites,
    write: Write,
    user_id: i64,
    refusal: &Refusal,
) -> Option<Response> {
    let ai = &apply.ai;
    let pool = ai.db.primary();
    let found = find_profile(pool, user_id).await?;
    let state = match write.params.get("state") {
        Some(Json::String(state)) if STATES.contains(&state.as_str()) => Some(state.clone()),
        _ => None,
    };
    // What the action does past the rate limit, decided before it: the update's validations.
    if let (Some(state), Some((_, profile))) = (&state, &found)
        && (state == "off" || apply.consented(profile))
        && !apply.valid(profile)?
    {
        return None;
    }
    let visit = match ai
        .gate(
            write.visit,
            refusal,
            &PROFILE_THROTTLE,
            user_id,
            &Busy::unread(),
            SWITCH,
        )
        .await?
    {
        Ok(visit) => visit,
        Err(refused) => return Some(refused),
    };
    let Some(state) = state else {
        return visit.head_status(&ai.site, StatusCode::BAD_REQUEST);
    };
    let Some((id, profile)) = found.filter(|(_, p)| state == "off" || apply.consented(p)) else {
        return redirect(apply, visit, &write.base_url, "/my-jobs/setup", None);
    };
    let mut changes: Vec<(&'static str, Option<String>)> = Vec::new();
    if profile.state != state {
        changes.push(("state", Some(state.clone())));
    }
    if state == "off" {
        if profile.consent_version.is_some() {
            changes.push(("consent_version", None));
        }
        if profile.consented {
            changes.push(("consented_at", None));
        }
    }
    let updated = async {
        let mut tx = pool.begin().await?;
        update_profile(&mut tx, id, &changes, &timestamp(SystemTime::now())).await?;
        tx.commit().await
    }
    .await;
    if let Err(why) = updated {
        return Some(server_error(ai, &visit, &why.to_string()));
    }
    redirect(apply, visit, &write.base_url, "/my-jobs", None)
}

// --- applications ---

async fn application(
    apply: &ApplyWrites,
    write: Write,
    user_id: i64,
    id: i64,
    action: Action,
    refusal: &Refusal,
    headers: &axum::http::HeaderMap,
) -> Option<Response> {
    let ai = &apply.ai;
    let trace = ai.trace(headers)?;
    let visit = match ai
        .gate(
            write.visit,
            refusal,
            &APPLICATION_THROTTLE,
            user_id,
            &Busy::unread(),
            SWITCH,
        )
        .await?
    {
        Ok(visit) => visit,
        Err(refused) => return Some(refused),
    };
    let pool = ai.db.primary();
    let found: Result<Option<i64>, _> = sqlx::query_scalar(
        "SELECT \"id\" FROM \"apply_applications\" WHERE \"apply_applications\".\"user_id\" = $1 \
         AND \"apply_applications\".\"id\" = $2 LIMIT 1",
    )
    .bind(user_id)
    .bind(id)
    .fetch_optional(pool)
    .await;
    match found {
        Ok(Some(_)) => {}
        // `RecordNotFound` after the counter: the HTML 404 page (a JSON one is Rails' own).
        Ok(None) if visit.format != Format::Json => {
            return Some(html::not_found(
                apply.not_found.page(&visit),
                false,
                Some(visit.request_id()),
                visit.started(),
            ));
        }
        Ok(None) => return None,
        Err(why) => return Some(server_error(ai, &visit, &why.to_string())),
    }
    let now = timestamp(SystemTime::now());
    let moved = match action {
        Action::Approve => {
            sqlx::query(
                "UPDATE \"apply_applications\" SET \"approved_at\" = $2::timestamp, \"hold\" = NULL, \
                 \"status\" = 'queued', \"updated_at\" = $2::timestamp WHERE \
                 \"apply_applications\".\"id\" = $1 AND \"apply_applications\".\"status\" = 'needs_approval'",
            )
            .bind(id)
            .bind(&now)
            .execute(pool)
            .await
        }
        _ => {
            sqlx::query(
                "UPDATE \"apply_applications\" SET \"hold\" = NULL, \"status\" = 'skipped', \
                 \"updated_at\" = $2::timestamp WHERE \"apply_applications\".\"id\" = $1 AND \
                 \"apply_applications\".\"status\" IN ('needs_approval', 'needs_answer', 'queued')",
            )
            .bind(id)
            .bind(&now)
            .execute(pool)
            .await
        }
    };
    let moved = match moved {
        Ok(done) => done.rows_affected() == 1,
        Err(why) => return Some(server_error(ai, &visit, &why.to_string())),
    };
    if moved && action == Action::Approve {
        let job = Job {
            class: "JobApplications::SendJob",
            queue: "apply_browser",
            arguments: vec![json!(id)],
            locale: visit.locale,
        };
        let payload = job.payload_with_retry(Json::Bool(false), trace, SystemTime::now());
        if let Err(why) = ai.redis.push("apply_browser", &payload).await {
            return Some(server_error(ai, &visit, &why));
        }
    }
    let flash = match (moved, action) {
        (false, _) => ("alert", "seera_apply.flash.stale"),
        (true, Action::Approve) => ("notice", "seera_apply.flash.approved"),
        (true, _) => ("notice", "seera_apply.flash.skipped"),
    };
    redirect(apply, visit, &write.base_url, "/my-jobs", Some(flash))
}

// --- answer ---

/// `params.fetch(:answers, {})` as a form sends it: `None` (Rails) for a JSON body or answers
/// that are not a hash (`permit` would raise).
fn answers_param(write: &Write) -> Option<Map<String, Json>> {
    if write.json_body {
        return None;
    }
    match write.params.get("answers") {
        None => Some(Map::new()),
        Some(Json::Object(answers)) => Some(answers.clone()),
        Some(_) => None,
    }
}

/// `Array(question["options"]).any?`.
fn any_option(options: Option<&Json>) -> bool {
    match options {
        None | Some(Json::Null | Json::Bool(false)) => false,
        Some(Json::Array(items)) => items
            .iter()
            .any(|item| !matches!(item, Json::Null | Json::Bool(false))),
        Some(Json::Object(pairs)) => !pairs.is_empty(),
        Some(_) => true,
    }
}

/// `questions.find { |q| q["id"].to_s == id }`.
fn question<'a>(questions: &'a [Json], id: &str) -> Option<&'a Json> {
    questions
        .iter()
        .find(|q| crate::worker::apply::text::to_s(q.get("id").unwrap_or(&Json::Null)) == id)
}

/// `answer_params` then `answer!`'s `slice(*missing).compact_blank`: the values in `missing`'s
/// order. A checkbox question with options takes a list (`id => []`), any other a scalar; a value
/// of the other shape is not permitted and dropped. `None` (Rails) for what a form does not send.
fn answer_values(
    answers: &Map<String, Json>,
    missing: &[String],
    questions: &[Json],
) -> Option<Vec<(String, Json)>> {
    let mut values = Vec::new();
    for id in missing {
        let multi = question(questions, id).is_some_and(|q| {
            q.get("type").and_then(Json::as_str) == Some("checkbox") && any_option(q.get("options"))
        });
        let value = match (answers.get(id), multi) {
            (None, _) => continue,
            (Some(Json::String(text)), false) => {
                if text.contains('\0') {
                    return None;
                }
                let text = crate::worker::apply::text::strip(text);
                if writes::blank(Some(text)) {
                    continue;
                }
                Json::String(text.to_string())
            }
            (Some(Json::Array(items)), true) => {
                let mut kept = Vec::new();
                for item in items {
                    let Json::String(text) = item else {
                        return None;
                    };
                    if !writes::blank(Some(text)) {
                        kept.push(Json::String(text.clone()));
                    }
                }
                if kept.is_empty() {
                    continue;
                }
                Json::Array(kept)
            }
            (Some(Json::String(_) | Json::Array(_)), _) => continue,
            (Some(_), _) => return None,
        };
        values.push((id.clone(), value));
    }
    Some(values)
}

/// `remember_answers(values)` up to `remember_answers!`'s `fresh`: by `answer_key(label)`, the
/// questions that are not files and not `Sensitive`, in order (a key seen twice keeps its first
/// place and its last value, as `to_h` does).
fn fresh_answers(values: &[(String, Json)], questions: &[Json]) -> Vec<(String, Json)> {
    use crate::worker::apply::text;
    let mut fresh: Vec<(String, Json)> = Vec::new();
    for (id, value) in values {
        let Some(q) = question(questions, id) else {
            continue;
        };
        let label = text::to_s(q.get("label").unwrap_or(&Json::Null));
        if q.get("type").and_then(Json::as_str) == Some("file") || text::sensitive(&label) {
            continue;
        }
        let key = text::answer_key(&label);
        if text::blank(&key) {
            continue;
        }
        match fresh.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = value.clone(),
            None => fresh.push((key, value.clone())),
        }
    }
    fresh
}

/// `saved_answers.merge(fresh).to_a.last(max).to_h`, `saved` in the order Postgres keeps it.
fn merge_saved(
    saved: Vec<(String, Json)>,
    fresh: Vec<(String, Json)>,
    max: usize,
) -> Map<String, Json> {
    let mut merged = saved;
    for (key, value) in fresh {
        match merged.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = value,
            None => merged.push((key, value)),
        }
    }
    let skip = merged.len().saturating_sub(max);
    merged.into_iter().skip(skip).collect()
}

/// An application as `answer!` reads it: status, questions, answers, missing, approval_required.
type AnswerRow = (String, String, String, String, bool);

/// `PATCH /my-jobs/applications/:id/answer` (`ApplicationsController#answer`).
async fn answer_application(
    apply: &ApplyWrites,
    write: Write,
    user_id: i64,
    id: i64,
    refusal: &Refusal,
) -> Option<Response> {
    let ai = &apply.ai;
    // Read before the counter: Rails would count the request, then raise.
    let answers = answers_param(&write)?;
    let visit = match ai
        .gate(
            write.visit,
            refusal,
            &APPLICATION_THROTTLE,
            user_id,
            &Busy::unread(),
            SWITCH,
        )
        .await?
    {
        Ok(visit) => visit,
        Err(refused) => return Some(refused),
    };
    let pool = ai.db.primary();
    let found: Result<Option<AnswerRow>, _> = sqlx::query_as(
        "SELECT \"status\", \"questions\"::text, \"answers\"::text, \"missing\"::text, \"approval_required\" \
         FROM \"apply_applications\" WHERE \"apply_applications\".\"user_id\" = $1 \
         AND \"apply_applications\".\"id\" = $2 LIMIT 1",
    )
    .bind(user_id)
    .bind(id)
    .fetch_optional(pool)
    .await;
    let (status, questions, old_answers, missing, approval_required) = match found {
        Ok(Some(row)) => row,
        Ok(None) if visit.format != Format::Json => {
            return Some(html::not_found(
                apply.not_found.page(&visit),
                false,
                Some(visit.request_id()),
                visit.started(),
            ));
        }
        Ok(None) => return None,
        Err(why) => return Some(server_error(ai, &visit, &why.to_string())),
    };
    // Rows the worker writes: questions a list of hashes, answers a hash, missing a list of ids.
    let parse = |text: &str| serde_json::from_str::<Json>(text).ok();
    let (questions, old_answers, missing) =
        (parse(&questions)?, parse(&old_answers)?, parse(&missing)?);
    let Json::Array(questions) = questions else {
        return None;
    };
    if !questions.iter().all(Json::is_object) {
        return None;
    }
    let Json::Object(mut merged) = old_answers else {
        return None;
    };
    let Json::Array(missing) = missing else {
        return None;
    };
    let missing: Vec<String> = missing
        .into_iter()
        .map(|id| match id {
            Json::String(id) => Some(id),
            _ => None,
        })
        .collect::<Option<_>>()?;
    let values = answer_values(&answers, &missing, &questions)?;
    let moved = if values.is_empty() || status != "needs_answer" {
        false
    } else {
        for (key, value) in &values {
            merged.insert(key.clone(), value.clone());
        }
        let still_missing: Vec<&String> = missing
            .iter()
            .filter(|id| !values.iter().any(|(k, _)| k == *id))
            .collect();
        let now = timestamp(SystemTime::now());
        let answers = Json::Object(merged).to_string();
        let moved = if still_missing.is_empty() {
            let approval = if approval_required {
                Ok(true)
            } else {
                sqlx::query_scalar::<_, i64>(
                    "SELECT COUNT(*) FROM \"apply_applications\" WHERE \
                     \"apply_applications\".\"user_id\" = $1 AND \"apply_applications\".\"status\" = 'sent'",
                )
                .bind(user_id)
                .fetch_one(pool)
                .await
                .map(|sent| sent < apply.approvals_required)
            };
            let approval = match approval {
                Ok(approval) => approval,
                Err(why) => return Some(server_error(ai, &visit, &why.to_string())),
            };
            sqlx::query(
                "UPDATE \"apply_applications\" SET \"answers\" = $2::jsonb, \"missing\" = '[]'::jsonb, \
                 \"approval_required\" = $3, \"status\" = $4, \"updated_at\" = $5::timestamp \
                 WHERE \"apply_applications\".\"id\" = $1 AND \"apply_applications\".\"status\" = 'needs_answer'",
            )
            .bind(id)
            .bind(&answers)
            .bind(approval)
            .bind(if approval { "needs_approval" } else { "queued" })
            .bind(&now)
            .execute(pool)
            .await
        } else {
            sqlx::query(
                "UPDATE \"apply_applications\" SET \"answers\" = $2::jsonb, \"missing\" = $3::jsonb, \
                 \"status\" = 'needs_answer', \"updated_at\" = $4::timestamp \
                 WHERE \"apply_applications\".\"id\" = $1 AND \"apply_applications\".\"status\" = 'needs_answer'",
            )
            .bind(id)
            .bind(&answers)
            .bind(json!(still_missing).to_string())
            .bind(&now)
            .execute(pool)
            .await
        };
        match moved {
            Ok(done) => done.rows_affected() == 1,
            Err(why) => return Some(server_error(ai, &visit, &why.to_string())),
        }
    };
    if moved {
        let fresh = fresh_answers(&values, &questions);
        if !fresh.is_empty()
            && let Err(why) = remember_answers(pool, user_id, fresh, apply.max_saved_answers).await
        {
            return Some(server_error(ai, &visit, &why.to_string()));
        }
    }
    let flash = if moved {
        ("notice", "seera_apply.flash.saved")
    } else {
        ("alert", "seera_apply.flash.stale")
    };
    redirect(apply, visit, &write.base_url, "/my-jobs", Some(flash))
}

/// `Profile.find_by(user_id:)&.remember_answers!(by_label)`: under the row's lock, the merge kept
/// to the last `MAX_SAVED_ANSWERS`, then `update_columns(saved_answers:, updated_at:)`.
async fn remember_answers(
    pool: &sqlx::PgPool,
    user_id: i64,
    fresh: Vec<(String, Json)>,
    max: usize,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    let profile: Option<i64> = sqlx::query_scalar(
        "SELECT \"id\" FROM \"apply_profiles\" WHERE \"apply_profiles\".\"user_id\" = $1 \
         LIMIT 1 FOR UPDATE",
    )
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(profile) = profile else {
        return tx.commit().await;
    };
    // `reload`: the hash in the order Postgres keeps its keys (`preserve_order`).
    let saved: String = sqlx::query_scalar(
        "SELECT \"saved_answers\"::text FROM \"apply_profiles\" WHERE \"apply_profiles\".\"id\" = $1",
    )
    .bind(profile)
    .fetch_one(&mut *tx)
    .await?;
    let saved = match serde_json::from_str::<Json>(&saved) {
        Ok(Json::Object(saved)) => saved.into_iter().collect(),
        _ => return Err(sqlx::Error::Protocol("saved_answers is not a hash".into())),
    };
    let merged = merge_saved(saved, fresh, max);
    sqlx::query(
        "UPDATE \"apply_profiles\" SET \"saved_answers\" = $2::jsonb, \"updated_at\" = $3::timestamp \
         WHERE \"apply_profiles\".\"id\" = $1",
    )
    .bind(profile)
    .bind(Json::Object(merged).to_string())
    .bind(timestamp(SystemTime::now()))
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::units::my_jobs::to_sentence;

    #[test]
    fn routes() {
        assert_eq!(route("/my-jobs/sending"), Some((Action::Sending, None)));
        assert_eq!(
            route("/my-jobs/applications/5/approve"),
            Some((Action::Approve, Some(5)))
        );
        assert_eq!(
            route("/my-jobs/applications/5/answer"),
            Some((Action::Answer, Some(5)))
        );
        assert_eq!(route("/my-jobs/applications/5/cv"), None);
        assert_eq!(route("/my-jobs/applications/x/skip"), None);
    }

    #[test]
    fn answers_as_answer_params_and_answer_read_them() {
        let questions = vec![
            json!({ "id": "q1", "type": "text", "label": "City" }),
            json!({ "id": 2, "type": "checkbox", "label": "Langs", "options": ["ar", "en"] }),
            json!({ "id": "q3", "type": "checkbox", "label": "Agree", "options": [] }),
            json!({ "id": "q4", "type": "text", "label": "Note" }),
        ];
        let missing: Vec<String> = ["q4", "2", "q1", "q3", "q9"].map(String::from).to_vec();
        let answers = json!({
            "q1": "  Riyadh \t",
            "2": ["", "ar", " "],
            "q3": "yes",
            "q4": "   ",
            "q9": ["a"],
            "other": "dropped"
        });
        let values = answer_values(answers.as_object().unwrap(), &missing, &questions).unwrap();
        assert_eq!(
            values,
            vec![
                ("2".to_string(), json!(["ar"])),
                ("q1".to_string(), json!("Riyadh")),
                ("q3".to_string(), json!("yes")),
            ]
        );
        // The other shape is not permitted: dropped. A hash would make Rails raise.
        let shapes = json!({ "q1": ["x"], "2": "ar" });
        assert_eq!(
            answer_values(shapes.as_object().unwrap(), &missing, &questions),
            Some(Vec::new())
        );
        let hash = json!({ "q1": { "a": "b" } });
        assert_eq!(
            answer_values(hash.as_object().unwrap(), &missing, &questions),
            None
        );
        assert!(any_option(Some(&json!("x"))));
        assert!(!any_option(Some(&json!([null, false]))));
        assert!(!any_option(None));
    }

    #[test]
    fn remembers_answers_as_the_profile_does() {
        let questions = vec![
            json!({ "id": "a", "type": "text", "label": "Current City?" }),
            json!({ "id": "b", "type": "file", "label": "CV" }),
            json!({ "id": "c", "type": "text", "label": "Your gender" }),
            json!({ "id": "d", "type": "text", "label": "current  city" }),
            json!({ "id": "e", "type": "text", "label": "..." }),
        ];
        let values: Vec<(String, Json)> = ["a", "b", "c", "d", "e"]
            .iter()
            .map(|id| (id.to_string(), json!(format!("v{id}"))))
            .collect();
        assert_eq!(
            fresh_answers(&values, &questions),
            vec![("current city".to_string(), json!("vd"))]
        );
        let saved = vec![
            ("x".to_string(), json!("1")),
            ("current city".to_string(), json!("old")),
            ("y".to_string(), json!("2")),
        ];
        let fresh = vec![
            ("current city".to_string(), json!("new")),
            ("z".to_string(), json!("3")),
        ];
        let merged = merge_saved(saved, fresh, 3);
        assert_eq!(
            merged.into_iter().collect::<Vec<_>>(),
            vec![
                ("current city".to_string(), json!("new")),
                ("y".to_string(), json!("2")),
                ("z".to_string(), json!("3")),
            ]
        );
    }

    #[test]
    fn titles_as_preference_params_cuts_them() {
        assert_eq!(
            split_titles(" Backend  Engineer ,مطور، Backend Engineer\n\u{3000}Data\tLead ,, "),
            vec!["Backend Engineer", "مطور", "Data Lead"]
        );
        let many: Vec<String> = (0..12).map(|i| format!("t{i}")).collect();
        assert_eq!(split_titles(&many.join(",")).len(), 10);
    }

    #[test]
    fn preference_params_as_permit_reads_them() {
        let params = |v: Json| v.as_object().cloned().unwrap();
        assert_eq!(
            preference_params(&params(
                json!({ "preference": { "titles": "a, b", "cities": ["", "riyadh", "riyadh", " "] } })
            )),
            Some(PreferenceParams {
                titles: Some(vec!["a".into(), "b".into()]),
                cities: Some(vec!["riyadh".into()]),
            })
        );
        assert_eq!(
            preference_params(&params(json!({ "preference": "x" }))),
            None
        );
        assert_eq!(
            preference_params(&params(json!({ "preference": { "cities": "riyadh" } }))),
            None
        );
    }

    #[test]
    fn phones_and_linkedin_urls() {
        assert!(phone_valid("+966 50 123 4567"));
        assert!(phone_valid("05012345"));
        assert!(!phone_valid("0501234"));
        assert!(!phone_valid("+966-50"));
        assert!(!phone_valid(""));
        assert_eq!(
            linkedin_valid("https://www.linkedin.com/in/sara"),
            Some(true)
        );
        assert_eq!(linkedin_valid("https://LinkedIn.com"), Some(true));
        assert_eq!(linkedin_valid("https://evil.com/linkedin.com"), Some(false));
        assert_eq!(linkedin_valid("https://notlinkedin.com/in/x"), Some(false));
        assert_eq!(linkedin_valid("http://linkedin.com"), None);
        assert_eq!(linkedin_valid("https://linkedin.com/in/x?a=1"), None);
        assert_eq!(linkedin_valid(""), None);
        assert_eq!(linkedin_check("http://linkedin.com"), Some(false));
        assert_eq!(linkedin_check(""), Some(false));
        assert_eq!(linkedin_check("linkedin.com/in/x"), Some(false));
        assert_eq!(linkedin_check("HTTPS://linkedin.com"), None);
        assert_eq!(linkedin_check("https://linkedin.com/in/x"), Some(true));
    }

    #[test]
    fn profile_errors_in_the_validations_order() {
        assert_eq!(
            to_sentence(&["Phone".to_string(), "LinkedIn URL".to_string()]),
            "Phone and LinkedIn URL"
        );
        assert_eq!(
            to_sentence(&["a".to_string(), "b".to_string(), "c".to_string()]),
            "a, b, and c"
        );
    }

    #[test]
    fn salaries_as_the_action_reads_them() {
        let mut profile = Profile::default();
        let params = |v: Json| v.as_object().cloned().unwrap();
        assign_profile(
            &params(json!({ "profile": { "expected_salary_sar": " 25,000 " } })),
            &mut profile,
        )
        .unwrap();
        assert_eq!(profile.expected_salary_sar, Some(25_000));
        assign_profile(
            &params(json!({ "profile": { "nationality": " Saudi " } })),
            &mut profile,
        )
        .unwrap();
        assert_eq!(profile.expected_salary_sar, None);
        assert_eq!(profile.nationality.as_deref(), Some("Saudi"));
        assert_eq!(
            assign_profile(
                &params(json!({ "profile": { "expected_salary_sar": "1e3" } })),
                &mut profile
            ),
            None
        );
    }
}
