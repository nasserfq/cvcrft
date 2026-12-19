//! `GET /profile`: ProfilesController#show, the signed-in user's account page.
//!
//! As Rails answers it, after `authenticate_user!` and `switch_locale`: the user's name, email and
//! month of joining, the four counts, the résumés and drafts (newest first, each with its delete
//! form's own CSRF token), the coupon form (its placeholder `SecureRandom.alphanumeric(8).upcase`),
//! the free allowances (`UserUsageLimits`: `units::account::usage`), the credit note and wallet
//! chip when billing is on for the user (`Billing::Credits.balance`, which grants the signup bonus
//! the first time: `units::billing`), the newest five CV generations with their download links,
//! the export link and the account deletion form, with shared/_confirm_dialog, in the app layout
//! (`sr-app-long`, the ambient orbs scrolling).
//!
//! Who Rust serves is who the credits page serves (`units::credits`): a readable signed-in session
//! without a flash, the user's saved locale, Coach and Seera Apply off for the user (their header
//! links are not ported), HTML, browsers `allow_browser` lets through. Rails keeps visitors who
//! gave analytics consent (`track_event("profile_viewed")` sends PostHog an event) and
//! generations whose metadata is not a JSON object (Rails' `without_pdf_data` or `dig` fails).
//! With no Rails (`SEERA_ORIGINAL=none`) Rust also prints the header's Coach and Seera Apply links
//! and sends `profile_viewed` through `effects::posthog`.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::response::Response;
use minijinja::Value;
use serde_json::Value as Json;

use super::Account;
use super::usage::Usage;
use crate::effects::posthog::{Analytics, RequestFacts};
use crate::original::{self, Original};
use crate::rails_session::{WardenUser, request_cookie};
use crate::units::billing;
use crate::units::html::{self, Visit, views};
use crate::units::resume_edit::original_fullpath;

/// Kill switch: `RUST_ANYTHING_UNIT_PROFILE=original` leaves the page to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_PROFILE";

/// `profile_path`.
pub const PATH: &str = "/profile";

/// `credit_costs` (`Billing::UsageGate::COSTS`): translation, document AI, job-based generation,
/// coach message.
const COSTS: [(&str, i64); 4] = [("translation", 1), ("import", 2), ("job", 3), ("coach", 1)];

/// The user's name, email and `created_at.strftime("%B %Y")` (English month names: `strftime`
/// does not translate).
const USER_SQL: &str =
    "SELECT name, email, to_char(created_at, 'FMMonth YYYY') FROM users WHERE id = $1";

/// `resumes.not_drafts.recent` (`is_draft = false`), with `updated_at.strftime("%Y-%m-%d")`.
const RESUMES_SQL: &str = "SELECT id, complete_name, email, to_char(updated_at, 'YYYY-MM-DD') \
     FROM resumes WHERE user_id = $1 AND is_draft = false ORDER BY created_at DESC";

/// `resumes.drafts.recent`, with `updated_at.strftime("%Y-%m-%d %H:%M")`.
const DRAFTS_SQL: &str = "SELECT id, complete_name, to_char(updated_at, 'YYYY-MM-DD HH24:MI') \
     FROM resumes WHERE user_id = $1 AND is_draft = true ORDER BY created_at DESC";

/// `cv_generations.recent.without_pdf_data.count(:all)`.
const GENERATIONS_COUNT_SQL: &str = "SELECT COUNT(*) FROM cv_generations WHERE user_id = $1";

/// `cv_generations.recent.without_pdf_data.limit(5)`: what the history prints of each.
const GENERATIONS_SQL: &str = "SELECT id, resume_id, status, ai_model, \
     jsonb_typeof(metadata::jsonb), (metadata::jsonb -> 'pdf_generated')::text, \
     to_char(created_at, 'YYYY-MM-DD'), to_char(created_at, 'HH24:MI') \
     FROM cv_generations WHERE user_id = $1 ORDER BY created_at DESC LIMIT 5";

type GenerationRow = (
    i64,
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
    String,
);

pub async fn serve(
    account: Arc<Account>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let read = Visit::read_signed_in_flashed(&req, account.site.keys(), &[]);
    let base_url = html::base_url(req.headers());
    let consent =
        request_cookie(req.headers(), "analytics_consent").is_some_and(|v| v == "granted");
    // With no Rails, `track_event("profile_viewed")` goes through `effects::posthog`.
    let analytics = match (consent, &base_url) {
        (false, _) => Some(Analytics::Off),
        (true, Some(base_url)) if super::super::not_found::no_original() => {
            let analytics = Analytics::read(&RequestFacts {
                headers: req.headers(),
                method: req.method().as_str(),
                path: req.uri().path(),
                query: req.uri().query(),
                base_url,
                peer: req
                    .extensions()
                    .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
                    .map(|info| info.0.ip()),
            });
            (!analytics.unknown()).then_some(analytics)
        }
        (true, _) => None,
    };
    if let (Some(analytics), Some((visit, user, flash)), Some(base_url)) =
        (analytics, read, base_url)
        && let Some(response) = answer(
            &account,
            visit,
            user,
            flash,
            base_url,
            original_fullpath(req.uri()),
            &analytics,
        )
        .await
    {
        return response;
    }
    original::fallback("profile", "declined", State(original), req).await
}

/// Ruby's `blank?` for a string: empty or only whitespace.
fn blank(text: &str) -> bool {
    text.chars().all(char::is_whitespace)
}

/// `ActiveModel::Type::Boolean.new.cast` of a JSON value (its text, `None` for none).
fn cast_boolean(json: Option<&str>) -> bool {
    let Some(value) = json.and_then(|text| serde_json::from_str::<Json>(text).ok()) else {
        return false;
    };
    match value {
        Json::Null | Json::Bool(false) => false,
        Json::Number(n) => n.as_f64() != Some(0.0),
        Json::String(s) => !matches!(
            s.as_str(),
            "" | "0" | "f" | "F" | "false" | "FALSE" | "off" | "OFF"
        ),
        _ => true,
    }
}

/// The view's `pct`: the share left, whole percent, 0 when there is no maximum.
fn pct(left: i64, max: i64) -> i64 {
    if max > 0 {
        ((left as f64 / max as f64) * 100.0).clamp(0.0, 100.0) as i64
    } else {
        0
    }
}

/// `@user.name&.first&.upcase || @user.email&.first&.upcase || "U"` (an empty name gives `""`).
fn initial(name: Option<&str>, email: &str) -> String {
    match name {
        Some(name) => name
            .chars()
            .next()
            .map(|c| c.to_uppercase().collect())
            .unwrap_or_default(),
        None => email
            .chars()
            .next()
            .map_or_else(|| "U".into(), |c| c.to_uppercase().collect()),
    }
}

/// `SecureRandom.alphanumeric(8).upcase`: eight of `A-Za-z0-9`, uppercased.
fn coupon_placeholder() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut out = String::with_capacity(8);
    while out.len() < 8 {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).expect("the system's random numbers");
        // 248 = 4 × 62: the bytes below it pick a character evenly.
        for b in bytes.into_iter().filter(|b| *b < 248) {
            if out.len() < 8 {
                out.push((ALPHABET[usize::from(b) % 62] as char).to_ascii_uppercase());
            }
        }
    }
    out
}

/// The page, or `None` when Rails should answer.
async fn answer(
    account: &Account,
    mut visit: Visit,
    user: WardenUser,
    flash: html::Flash,
    base_url: String,
    fullpath: String,
    analytics: &Analytics,
) -> Option<Response> {
    if visit.path != PATH {
        return None;
    }
    let log = |what: &str, why: String| eprintln!("front door: {SWITCH}: {what}: {why}");
    let user = account
        .db
        .session_user(&user)
        .await
        .map_err(|why| log("finding the user", why.to_string()))
        .ok()??;
    let [coach, seera_apply, _] = &account.flags;
    let billing_on = account.billing_on(&user.email)?;
    let (coach_on, jobs_on) = (coach.on(&user.email)?, seera_apply.on(&user.email)?);
    if (coach_on || jobs_on) && !super::super::not_found::no_original() {
        return None;
    }
    visit.sign_in_as(user.id, &user.locale).await?;
    // The page's forms print tokens from here on (`form_authenticity_token` makes the session's
    // token when it has none, as after a remember-me sign-in).
    visit.print_tokens()?;
    let pool = account.db.pool();
    let (name, email, member_since) =
        sqlx::query_as::<_, (Option<String>, String, String)>(USER_SQL)
            .bind(user.id)
            .fetch_optional(pool)
            .await
            .map_err(|why| log("the user", why.to_string()))
            .ok()??;
    let usage = Usage::load(pool, &account.registry, &account.redis, user.id, &email)
        .await
        .map_err(|why| log("usage", why))
        .ok()??;
    let resumes = sqlx::query_as::<_, (i64, Option<String>, Option<String>, String)>(RESUMES_SQL)
        .bind(user.id)
        .fetch_all(pool)
        .await
        .map_err(|why| log("résumés", why.to_string()))
        .ok()?;
    let drafts = sqlx::query_as::<_, (i64, Option<String>, String)>(DRAFTS_SQL)
        .bind(user.id)
        .fetch_all(pool)
        .await
        .map_err(|why| log("drafts", why.to_string()))
        .ok()?;
    let generations_count: i64 = sqlx::query_scalar(GENERATIONS_COUNT_SQL)
        .bind(user.id)
        .fetch_one(pool)
        .await
        .map_err(|why| log("generations", why.to_string()))
        .ok()?;
    let generations = sqlx::query_as::<_, GenerationRow>(GENERATIONS_SQL)
        .bind(user.id)
        .fetch_all(pool)
        .await
        .map_err(|why| log("generations", why.to_string()))
        .ok()?;
    let balance = if billing_on {
        let ledger = account.ledger.as_ref()?;
        Some(
            ledger
                .balance(user.id)
                .await
                .map_err(|why| log("balance", why.to_string()))
                .ok()??,
        )
    } else {
        None
    };

    let views = &account.site.views;
    let locale = visit.locale;
    let text = |key: &str| views.text(locale, key).ok();

    let no_name = text("profile.no_name")?;
    let mut resume_items = Vec::with_capacity(resumes.len());
    for (id, complete_name, resume_email, date) in &resumes {
        let name = complete_name
            .clone()
            .filter(|n| !blank(n))
            .unwrap_or_else(|| no_name.clone());
        resume_items.push(minijinja::context! {
            id => id,
            name => name,
            email => resume_email.clone().unwrap_or_default(),
            date => date,
            token => visit.form_token(&format!("/resumes/{id}"), "delete")?,
        });
    }
    let draft_no_name = text("profile.draft_no_name")?;
    let mut draft_items = Vec::with_capacity(drafts.len());
    for (id, complete_name, date) in &drafts {
        let name = complete_name
            .clone()
            .filter(|n| !blank(n))
            .unwrap_or_else(|| draft_no_name.clone());
        draft_items.push(minijinja::context! {
            id => id,
            name => name,
            date => date,
            token => visit.form_token(&format!("/resumes/{id}"), "delete")?,
        });
    }
    let mut generation_items = Vec::with_capacity(generations.len());
    for (id, resume_id, status, ai_model, kind, pdf_generated, date, time) in &generations {
        if !matches!(kind.as_deref(), None | Some("object")) {
            return None;
        }
        let status = status.clone().unwrap_or_default();
        let ai_pdf =
            ai_model.as_deref() != Some("cv_builder") && cast_boolean(pdf_generated.as_deref());
        let href = match (status == "completed", ai_pdf, resume_id) {
            (true, true, _) => Some(format!("/cv_generations/{id}/download_pdf")),
            (true, false, Some(resume_id)) => {
                Some(format!("/api/export_pdf?resume_id={resume_id}"))
            }
            _ => None,
        };
        generation_items.push(minijinja::context! {
            date => date,
            time => time,
            status => status,
            href => href,
        });
    }

    let row = |label: &str, left: Option<i64>, max: Option<i64>, i: usize| {
        let (left, max) = (left.unwrap_or_default(), max.unwrap_or_default());
        minijinja::context! {
            label => label,
            left => left,
            max => max,
            width => if usage.unlimited { 100 } else { pct(left, max) },
            // `(i * 0.1).round(2)`, for the two rows a card has at most.
            delay => if i == 0 { "0.0" } else { "0.1" },
        }
    };
    let credit_cards = vec![
        minijinja::context! {
            title => "profile.generation_credits",
            icon => "check",
            rows => vec![row(
                "profile.job_based_generation",
                usage.remaining_job_based(),
                usage.max_job_based(),
                0,
            )],
        },
        minijinja::context! {
            title => "profile.translation_credits",
            icon => "translate",
            rows => vec![
                row(
                    "profile.professional_summary",
                    usage.remaining_summary(),
                    usage.max_summary(),
                    0,
                ),
                row("profile.job_descriptions", usage.remaining_jobs(), usage.max_jobs(), 1),
            ],
        },
    ];
    let credit_note = match balance {
        Some(balance) if !usage.unlimited => {
            let mut values: Vec<(&str, String)> =
                COSTS.iter().map(|(k, v)| (*k, v.to_string())).collect();
            values.push(("coach_free", account.coach_free_messages.to_string()));
            values.push(("count", balance.to_string()));
            Some(
                views
                    .text_with(locale, "ux_overage.profile.then_credit_each", &values)
                    .ok()?,
            )
        }
        _ => None,
    };
    let display_name = name
        .clone()
        .filter(|n| !blank(n))
        .unwrap_or_else(|| email.split('@').next().unwrap_or_default().to_string());
    let stats = vec![
        minijinja::context! { value => resumes.len(), label => "profile.completed_resumes", icon => "doc" },
        minijinja::context! { value => drafts.len(), label => "profile.drafts_in_progress", icon => "pen" },
        minijinja::context! { value => generations_count, label => "profile.pdf_files", icon => "download" },
        minijinja::context! { value => usage.translations, label => "profile.ai_translations", icon => "translate" },
    ];

    // The view reads `flash`: `commit_flash` drops what the request loaded.
    visit.sweep_flash();
    let coupon_token = visit.form_token("/profile/redeem_coupon", "post")?;
    let delete_token = visit.form_token(PATH, "delete")?;
    let content = views
        .render(
            "profiles/show.html",
            visit.context(minijinja::context! {
                initial => initial(name.as_deref(), &email),
                words => views::ruby_split(&display_name),
                email => email,
                member_since => member_since,
                billing_balance => balance,
                stats => stats,
                resumes => resume_items,
                drafts => draft_items,
                coupon_token => coupon_token,
                coupon_placeholder => coupon_placeholder(),
                unlimited => usage.unlimited,
                credit_cards => credit_cards,
                credit_note => credit_note,
                generations => generation_items,
                delete_token => delete_token,
                flash_notice => flash.notice,
                flash_alert => flash.alert,
            }),
        )
        .map_err(|why| log("rendering", why))
        .ok()?;
    let title = text("profile.title")?;
    let sentry = account.sentry.as_ref().map(|sentry| {
        minijinja::context! {
            dsn => sentry.dsn.clone(),
            route => "ProfilesController#show",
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
                javascript_importmap_tags => Value::from_safe_string(account.importmap.clone()),
                sentry => sentry,
                user_signed_in => true,
                user_email => user.email,
                coach_enabled => coach_on,
                jobs_enabled => jobs_on,
                credit_balance => balance.map(|b| billing::delimit(i64::from(b))),
                logout_nav_token => visit.form_token("/auth/logout", "delete"),
                logout_menu_token => visit.form_token("/auth/logout", "delete"),
            }),
        )
        .map_err(|why| log("rendering", why))
        .ok()?;
    let mut links = vec![views.preload_link.as_str()];
    if let Some(sentry) = &account.sentry {
        links.push(&sentry.monitoring.link);
    }
    let link = html::preload_links(&links);
    let response = visit.respond_with_links(&account.site, body, link)?;
    analytics.track(
        user.id,
        "profile_viewed",
        serde_json::json!({
            "total_resumes": resumes.len(),
            "total_drafts": drafts.len(),
            "total_cv_generations": generations_count,
            "job_based_remaining": usage.remaining_job_based(),
        }),
    );
    Some(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_as_the_view_does() {
        assert_eq!(pct(5, 5), 100);
        assert_eq!(pct(1, 3), 33);
        assert_eq!(pct(7, 25), 28);
        assert_eq!(pct(0, 0), 0);
        assert_eq!(initial(Some("émile"), "x@y"), "É");
        assert_eq!(initial(Some(""), "x@y"), "");
        assert_eq!(initial(None, "x@y"), "X");
        assert!(cast_boolean(Some("true")));
        assert!(cast_boolean(Some("\"yes\"")));
        assert!(!cast_boolean(Some("\"false\"")));
        assert!(!cast_boolean(Some("0")));
        assert!(!cast_boolean(Some("\"\"")));
        assert!(!cast_boolean(None));
        let placeholder = coupon_placeholder();
        assert_eq!(placeholder.len(), 8);
        assert!(
            placeholder
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        );
    }

    /// The Rails lines this unit copies: change them together.
    #[test]
    fn copies_what_rails_declares() {
        let root = std::path::Path::new(crate::original::ROOT);
        let read = |path: &str| std::fs::read_to_string(root.join(path)).expect("the Rails source");
        let controller = read("packs/accounts/app/controllers/profiles_controller.rb");
        for line in [
            "@resumes = current_user.resumes.not_drafts.recent",
            "@drafts = current_user.resumes.drafts.recent",
            "@cv_generations = current_user.cv_generations.recent.without_pdf_data",
            "credits_enabled: Billing.enabled_for?(current_user),",
            "track_event(\"profile_viewed\", {",
        ] {
            assert!(controller.contains(line), "profiles_controller.rb: {line}");
        }
        let view = read("packs/accounts/app/views/profiles/show.html.erb");
        for line in [
            "<% pct = ->(left, max) { max.to_f.positive? ? ((left.to_f / max) * 100).clamp(0, 100).to_i : 0 } %>",
            "<% display_name = @user.name.presence || @user.email.split('@').first %>",
            "<% initial = @user.name&.first&.upcase || @user.email&.first&.upcase || \"U\" %>",
            "<% @cv_generations.limit(5).each do |gen| %>",
            "t('profile.member_since', date: @user.created_at.strftime(\"%B %Y\"))",
        ] {
            assert!(view.contains(line), "show.html.erb: {line}");
        }
        let helper = read("app/helpers/application_helper.rb");
        assert!(helper.contains("SecureRandom.alphanumeric(8).upcase"));
        let gate = read("packs/billing/app/services/billing/usage_gate.rb");
        for (key, (_, cost)) in [
            "summary_translation: ",
            "document_ai: ",
            "job_based_generation: ",
            "coach_message: ",
        ]
        .iter()
        .zip(COSTS)
        {
            assert!(
                gate.contains(&format!("{key}{cost},")),
                "usage_gate.rb: {key}{cost}"
            );
        }
    }
}
