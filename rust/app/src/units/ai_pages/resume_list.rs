//! `GET /resumes` in HTML (`ResumesController#index`), for a signed-in user, in the app layout
//! (`units::app_page`): the user's drafts, saved CVs and completed AI generations, with their
//! counters and `button_to` forms. The JSON list and `/resumes/new` are `units::resume_index`.
//!
//! The action first runs `ResumeDraftDeduplicator.call(current_user)`, which deletes all but one
//! of each group of look-alike drafts. Every group's signature holds the draft's email
//! (`to_s.strip.downcase`), so drafts whose emails all differ make no group: Rust serves only
//! those users (emails in ASCII, as Ruby's `downcase` and Rust's agree there), and a user with
//! two drafts under one email goes to Rails. With no Rails, `units::draft_dedup` runs it first.
//!
//! As the view reads them: a draft's step is `draft_data["current_step"] || 1`, its "last
//! updated" `Time.parse(draft_data["saved_at"])` printed in the time's own offset (or
//! `updated_at` when that is not a string); a saved CV links to its LinkedIn import
//! (`linkedin_import_for_edit`: its own, or for a LinkedIn CV the user's newest completed one)
//! or to itself.
//!
//! Rails keeps: what `units::app_page` and `html::Visit` leave to it (signed out, a flash unless
//! there is no Rails, `Visit::read_signed_in_flashed`, other
//! query keys, browsers, Billing on), drafts the deduplicator could group, two rows of a list
//! made at the same instant (their order is the database's), a CV with two LinkedIn imports, a
//! `draft_data` that is not an object, a step that is not an integer, and a `saved_at` that is not
//! an ISO 8601 time with its offset (`Time.parse` reads much more, in the server's zone).

use axum::extract::Request;
use axum::http::Method;
use axum::middleware::Next;
use axum::response::Response;
use serde_json::Value as Json;

use super::super::app_page::{self, AppPage, Page};
use super::super::html::views::ruby_strip;
use super::super::html::{self, Visit};
use super::generations::long_page;
use super::ruby_float;
use crate::headers;

/// Kill switch: `RUST_ANYTHING_UNIT_RESUME_LIST=original` leaves the HTML list to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_RESUME_LIST";

/// `current_user.resumes.{drafts,not_drafts}.recent` (`$2`: drafts or not), with the counts the
/// cards print and the LinkedIn import a saved CV links to.
const RESUMES_SQL: &str = "SELECT r.\"id\", r.\"complete_name\", r.\"email\", r.\"source\", \
     r.\"professional_summary_english\", r.\"professional_summary\", r.\"draft_data\"::text, \
     to_char(r.\"created_at\", 'DD/MM/YYYY'), to_char(r.\"updated_at\", 'DD/MM/YYYY'), \
     to_char(r.\"updated_at\", 'DD/MM/YYYY HH24:MI'), \
     to_char(r.\"created_at\", 'YYYY-MM-DD HH24:MI:SS.US'), \
     (SELECT count(*) FROM \"work_experiences\" w WHERE w.\"resume_id\" = r.\"id\"), \
     (SELECT count(*) FROM \"educations\" e WHERE e.\"resume_id\" = r.\"id\"), \
     (SELECT count(*) FROM \"skills\" s WHERE s.\"resume_id\" = r.\"id\"), \
     (SELECT count(*) FROM \"linkedin_imports\" l WHERE l.\"resume_id\" = r.\"id\"), \
     (SELECT min(l.\"id\") FROM \"linkedin_imports\" l WHERE l.\"resume_id\" = r.\"id\") \
     FROM \"resumes\" r WHERE r.\"user_id\" = $1 AND r.\"is_draft\" = $2 \
     ORDER BY r.\"created_at\" DESC";

/// `user.linkedin_imports.completed.order(created_at: :desc)`: the newest two, to see a tie.
const LATEST_IMPORT_SQL: &str = "SELECT \"id\", to_char(\"created_at\", 'YYYY-MM-DD HH24:MI:SS.US') \
     FROM \"linkedin_imports\" WHERE \"linkedin_imports\".\"user_id\" = $1 \
     AND \"linkedin_imports\".\"status\" = 'completed' \
     ORDER BY \"linkedin_imports\".\"created_at\" DESC LIMIT 2";

/// `current_user.cv_generations.where(status: "completed").recent.without_pdf_data`.
const GENERATIONS_SQL: &str = "SELECT \"id\", \"job_description\", \"generated_content\", \
     (\"metadata\"::jsonb -> 'pdf_generated')::text, to_char(\"created_at\", 'DD/MM/YYYY'), \
     to_char(\"created_at\", 'YYYY-MM-DD HH24:MI:SS.US') \
     FROM \"cv_generations\" WHERE \"cv_generations\".\"user_id\" = $1 \
     AND \"cv_generations\".\"status\" = 'completed' ORDER BY \"cv_generations\".\"created_at\" DESC";

type ResumeRow = (
    i64,
    Option<String>,
    Option<String>,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
    String,
    String,
    String,
    i64,
    i64,
    i64,
    i64,
    Option<i64>,
);

type GenerationRow = (
    i64,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
    String,
);

/// The page, or Rails' answer when Rust leaves the request to it.
pub async fn serve(page: &AppPage, req: Request, next: Next) -> Response {
    if let Some((visit, user, flash_alert, base_url, fullpath)) = read(page, &req)
        && let Some(response) = answer(page, visit, user, flash_alert, base_url, fullpath).await
    {
        return response;
    }
    next.run(req).await
}

/// The visit, its user, `flash[:alert]` (a flashed session only with no Rails behind the front
/// door), `request.base_url` and the full path.
type Read = (
    Visit,
    crate::rails_session::WardenUser,
    Option<String>,
    String,
    String,
);

fn read(page: &AppPage, req: &Request) -> Option<Read> {
    if req.method() != Method::GET && req.method() != Method::HEAD {
        return None;
    }
    let (visit, user, flash) = Visit::read_signed_in_flashed(req, page.site.keys(), &[])?;
    Some((
        visit,
        user,
        flash.alert,
        html::base_url(req.headers())?,
        app_page::original_fullpath(req.uri()),
    ))
}

async fn answer(
    page: &AppPage,
    mut visit: Visit,
    user: crate::rails_session::WardenUser,
    flash_alert: Option<String>,
    base_url: String,
    fullpath: String,
) -> Option<Response> {
    let viewer = page.viewer(SWITCH, &mut visit, &user).await?;
    if super::super::not_found::no_original() {
        super::super::draft_dedup::call(html::writer(), viewer.user.id, SWITCH).await?;
    }
    let db = page.db.pool();
    let fail = |what: &str| {
        let what = what.to_string();
        move |why: sqlx::Error| eprintln!("front door: {SWITCH}: reading {what}: {why}")
    };
    let draft_rows: Vec<ResumeRow> = sqlx::query_as(RESUMES_SQL)
        .bind(viewer.user.id)
        .bind(true)
        .fetch_all(db)
        .await
        .map_err(fail("the drafts"))
        .ok()?;
    if !super::super::not_found::no_original() && !distinct_emails(&draft_rows)? {
        return None;
    }
    let resume_rows: Vec<ResumeRow> = sqlx::query_as(RESUMES_SQL)
        .bind(viewer.user.id)
        .bind(false)
        .fetch_all(db)
        .await
        .map_err(fail("the résumés"))
        .ok()?;
    let generation_rows: Vec<GenerationRow> = sqlx::query_as(GENERATIONS_SQL)
        .bind(viewer.user.id)
        .fetch_all(db)
        .await
        .map_err(fail("the generations"))
        .ok()?;
    let tie = |stamps: Vec<&String>| stamps.windows(2).any(|pair| pair[0] == pair[1]);
    if tie(draft_rows.iter().map(|row| &row.10).collect())
        || tie(resume_rows.iter().map(|row| &row.10).collect())
        || tie(generation_rows.iter().map(|row| &row.5).collect())
    {
        return None;
    }
    // `linkedin_import_for_edit` for a LinkedIn CV without its own import.
    let needs_latest = resume_rows
        .iter()
        .any(|row| row.14 == 0 && row.3 == "linkedin");
    let latest_import = if needs_latest {
        let rows: Vec<(i64, String)> = sqlx::query_as(LATEST_IMPORT_SQL)
            .bind(viewer.user.id)
            .fetch_all(db)
            .await
            .map_err(fail("the LinkedIn imports"))
            .ok()?;
        if rows.len() == 2 && rows[0].1 == rows[1].1 {
            return None;
        }
        rows.first().map(|row| row.0)
    } else {
        None
    };
    let present = |text: &Option<String>| text.clone().filter(|text| !app_page::blank(text));
    let summary = |row: &ResumeRow| present(&row.4).or_else(|| present(&row.5));
    let mut drafts = Vec::with_capacity(draft_rows.len());
    for (i, row) in draft_rows.iter().enumerate() {
        let (step, saved_at) = draft_fields(row.6.as_deref(), &row.9)?;
        let progress = step.parse::<i64>().ok()? * 25;
        drafts.push(minijinja::context! {
            id => row.0,
            delay => stagger(i),
            step,
            progress,
            name => present(&row.1),
            email => present(&row.2),
            linkedin => row.3 == "linkedin",
            summary => summary(row),
            experiences => row.11,
            educations => row.12,
            skills => row.13,
            saved_at,
            created => row.7.clone(),
            delete_token => visit.form_token(&format!("/resumes/{}", row.0), "delete"),
        });
    }
    let mut resumes = Vec::with_capacity(resume_rows.len());
    for (i, row) in resume_rows.iter().enumerate() {
        if row.14 > 1 {
            return None;
        }
        let import = match row.15 {
            Some(id) => Some(id),
            None if row.3 == "linkedin" => latest_import,
            None => None,
        };
        let (show_path, edit_path) = match import {
            Some(id) => (
                format!("/linkedin-import/{id}"),
                format!("/linkedin-import/{id}"),
            ),
            None => (
                format!("/resumes/{}", row.0),
                format!("/resumes/{}/edit", row.0),
            ),
        };
        resumes.push(minijinja::context! {
            id => row.0,
            delay => stagger(i),
            show_path,
            edit_path,
            name => present(&row.1),
            email_raw => row.2.clone().unwrap_or_default(),
            linkedin => row.3 == "linkedin",
            summary => summary(row),
            experiences => row.11,
            educations => row.12,
            skills => row.13,
            updated => row.8.clone(),
            created => row.7.clone(),
            delete_token => visit.form_token(&format!("/resumes/{}", row.0), "delete"),
        });
    }
    let mut generations = Vec::with_capacity(generation_rows.len());
    for (i, row) in generation_rows.iter().enumerate() {
        let pdf_ready = match row.3.as_deref() {
            None | Some("null") | Some("false") => false,
            Some(_) => true,
        };
        generations.push(minijinja::context! {
            id => row.0,
            delay => stagger(i),
            created => row.4.clone(),
            pdf_ready,
            job_description => present(&row.1),
            generated_content => present(&row.2),
            delete_token => visit.form_token(&format!("/cv_generations/{}", row.0), "delete"),
        });
    }
    let views = &page.site.views;
    let text = |key: &str| views.text(visit.locale, key).ok();
    let total = drafts.len() + resumes.len() + generations.len();
    let pct = |n: usize| {
        if total == 0 {
            0
        } else {
            // `((n.to_f / total) * 100).round`: half away from zero.
            ((n as f64 / total as f64) * 100.0).round() as i64
        }
    };
    let counters = [
        (total, text("resume.total_resumes")?),
        (drafts.len(), text("resume.drafts")?),
        (resumes.len(), text("resume.completed")?),
        (generations.len(), text("resume.ai_generated")?),
    ];
    let stats: Vec<_> = counters
        .into_iter()
        .enumerate()
        .map(|(i, (value, label))| {
            minijinja::context! {
                value,
                label,
                delay => ruby_float(round_to(i as f64 * 0.06, 2)),
                bar_delay => ruby_float(round_to(i as f64 * 0.1, 1)),
                pct => pct(value),
            }
        })
        .collect();
    let groups: Vec<_> = [
        ("drafts", text("resume.drafts")?, drafts.len()),
        ("completed", text("resume.completed")?, resumes.len()),
        ("ai", text("resume.ai_generated")?, generations.len()),
    ]
    .into_iter()
    .filter(|(_, _, size)| *size > 0)
    .map(|(key, label, size)| minijinja::context! { key, label, size })
    .collect();
    // The view reads `flash` (shared/flash_alert): `commit_flash` drops what it loaded.
    visit.sweep_flash();
    visit.print_tokens()?;
    let content = views
        .render(
            "resumes/index.html",
            visit.context(minijinja::context! {
                total_count => total,
                stats,
                groups,
                drafts,
                resumes,
                generations,
                flash_alert,
            }),
        )
        .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
        .ok()?;
    let title = text("resume.my_resume")?;
    let parts = Page {
        route: "ResumesController#index",
        title,
        content,
        base_url,
        fullpath,
        view_links: &[],
    };
    page.respond_with(visit, viewer, parts, long_page())
}

/// No two drafts share an email as the deduplicator compares them (`to_s.strip.downcase`).
/// `None` for an email outside ASCII.
fn distinct_emails(rows: &[ResumeRow]) -> Option<bool> {
    let mut emails = Vec::with_capacity(rows.len());
    for row in rows {
        let email = row.2.as_deref().unwrap_or_default();
        if !email.is_ascii() {
            return None;
        }
        emails.push(ruby_strip(email).to_ascii_lowercase());
    }
    emails.sort();
    Some(emails.windows(2).all(|pair| pair[0] != pair[1]))
}

/// A draft's step (as the view prints it) and "last updated" text, from its `draft_data` and
/// `updated_at` (`DD/MM/YYYY HH:MM`). `None` when Rails should answer.
fn draft_fields(draft_data: Option<&str>, updated: &str) -> Option<(String, Option<String>)> {
    let data = match draft_data {
        Some(text) => serde_json::from_str::<Json>(text).ok()?,
        None => Json::Null,
    };
    let data = match data {
        Json::Object(map) => map,
        Json::Null => return Some(("1".into(), None)),
        _ => return None,
    };
    let step = match data.get("current_step") {
        None | Some(Json::Null) | Some(Json::Bool(false)) => "1".to_string(),
        Some(Json::Number(n)) if n.is_i64() => n.to_string(),
        Some(Json::String(text)) if app_page::plain_id(text).is_some() => text.clone(),
        Some(_) => return None,
    };
    let saved_at = match data.get("saved_at") {
        None | Some(Json::Null) | Some(Json::Bool(false)) => None,
        Some(Json::String(text)) => Some(own_offset_stamp(text)?),
        // `Time.parse` of a non-string raises; the view rescues with `updated_at`.
        Some(_) => Some(updated.to_string()),
    };
    Some((step, saved_at))
}

/// `Time.parse(text).strftime("%d/%m/%Y %H:%M")` for an ISO 8601 time with its offset (`Z` or
/// `±HH:MM`): the clock time as written, which `Time.parse` keeps. Anything else: `None`.
fn own_offset_stamp(text: &str) -> Option<String> {
    let b = text.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' {
        return None;
    }
    if b[13] != b':' || b[16] != b':' {
        return None;
    }
    let digits = |range: std::ops::Range<usize>| -> Option<i64> {
        let part = text.get(range)?;
        if part.bytes().all(|c| c.is_ascii_digit()) {
            part.parse().ok()
        } else {
            None
        }
    };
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
    let zone_ok = rest == "Z"
        || (rest.len() == 6
            && matches!(rest.as_bytes()[0], b'+' | b'-')
            && rest.as_bytes()[3] == b':'
            && rest[1..3]
                .bytes()
                .chain(rest[4..].bytes())
                .all(|c| c.is_ascii_digit()));
    if !zone_ok || !(1..=12).contains(&month) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let days = headers::days_from_civil(year, month, day);
    if headers::civil_from_days(days) != (year, month, day) {
        return None;
    }
    Some(format!(
        "{day:02}/{month:02}/{year:04} {hour:02}:{minute:02}"
    ))
}

/// A card's `--sr-rd`: `([i, 6].min * 0.05).round(2)`.
fn stagger(i: usize) -> String {
    ruby_float(round_to(i.min(6) as f64 * 0.05, 2))
}

fn round_to(value: f64, digits: i32) -> f64 {
    let scale = 10f64.powi(digits);
    (value * scale).round() / scale
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staggers_as_ruby_prints_them() {
        let delays: Vec<String> = (0..8).map(stagger).collect();
        assert_eq!(
            delays,
            ["0.0", "0.05", "0.1", "0.15", "0.2", "0.25", "0.3", "0.3"]
        );
        assert_eq!(ruby_float(round_to(3.0 * 0.06, 2)), "0.18");
    }

    #[test]
    fn draft_steps_and_times() {
        assert_eq!(draft_fields(None, "u"), Some(("1".into(), None)));
        assert_eq!(
            draft_fields(
                Some(r#"{"current_step":2,"saved_at":"2026-11-05T10:00:00+03:00"}"#),
                "u"
            ),
            Some(("2".into(), Some("05/11/2026 10:00".into())))
        );
        assert_eq!(
            draft_fields(Some(r#"{"current_step":"3","saved_at":5}"#), "u"),
            Some(("3".into(), Some("u".into())))
        );
        assert_eq!(draft_fields(Some(r#"{"current_step":1.5}"#), "u"), None);
        assert_eq!(draft_fields(Some(r#"{"saved_at":"yesterday"}"#), "u"), None);
        assert_eq!(draft_fields(Some("[]"), "u"), None);
    }
}
