//! `ResumesController#optimize_ats` (`POST /resumes/:id/optimize_ats`) for a signed-in user, with
//! `AtsOptimizationService#optimize` (packs/ai_tools/app/services/ats_optimization_service.rb),
//! which calls no AI: a score from the résumé's sections and a keyword list, then
//! `@resume.update(ats_score:, ats_keywords:)`.
//!
//! As Rails: `set_resume` (the user's résumé, then `professional_summary` set to
//! `professional_summary_english` when that is present, a change `update` saves too); the score
//! (sections, work experience descriptions, skills, the sixteen target keywords in the text); the
//! keywords (each description's words, each skill's name, the summary's words, Ruby's ASCII-only
//! `\w` and `\s`, `downcase` per character as Ruby does it, `uniq`, short and common words out). An
//! exception the service rescues (a skill with no name, no `summary`: `downcase` on nil) is the
//! failure's alert with Ruby's message. `update` runs the model's validations
//! (`writes::resume_valid`; `ats_score` must be 1 to 100) and writes only the changed columns with
//! `updated_at`; a résumé that does not validate is not written, and the action still says it
//! worked, as Rails' does. Then the redirect to the résumé with the flash.
//!
//! Rails keeps: a résumé that is not the user's (404; without Rails, public/404.html), JSON
//! requests, and what `units::writes` leaves to it.

use std::sync::Arc;
use std::time::SystemTime;

use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value as Json};
use sqlx::PgPool;

use super::html::{Format, Site};
use super::json_api::plain_id;
use super::not_found::no_original;
use super::resumes;
use super::writes::{self, Csrf, Write};
use crate::effects::pg::timestamp;
use crate::original::{self, Original};
use crate::rails_session::PgUsers;

/// Kill switch: `RUST_ANYTHING_UNIT_OPTIMIZE_ATS=original` leaves `optimize_ats` to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_OPTIMIZE_ATS";

pub const PATH: &str = "/resumes/{id}/optimize_ats";

const TEXTS: [&str; 2] = [
    "ux_i18n.resumes.ats_optimization_completed",
    "ux_i18n.resumes.ats_optimization_failed",
];

/// `extract_target_keywords`.
const TARGET_KEYWORDS: [&str; 16] = [
    "project management",
    "leadership",
    "communication",
    "problem solving",
    "teamwork",
    "analytical",
    "strategic planning",
    "customer service",
    "development",
    "implementation",
    "coordination",
    "optimization",
    "research",
    "analysis",
    "planning",
    "organization",
];

/// `common_words`.
const COMMON_WORDS: [&str; 18] = [
    "the", "and", "or", "but", "in", "on", "at", "to", "for", "of", "with", "by", "from", "up",
    "down", "out", "off", "over",
];
const MORE_COMMON_WORDS: [&str; 1] = ["under"];

/// The résumé's columns `update` validates and the service reads.
const RESUME_SQL: &str = "SELECT row_to_json(r)::text FROM (SELECT \"id\", \"user_id\", \"title\", \
     \"target_position\", \"summary\", \"ats_score\", \"ats_keywords\", \"professional_summary\", \
     \"complete_name\", \"email\", \"phone_number\", \"city\", \"country\", \
     \"professional_summary_english\" FROM \"resumes\" WHERE \"resumes\".\"user_id\" = $1 AND \
     \"resumes\".\"id\" = $2 LIMIT 1) r";

pub struct ResumeAts {
    site: Arc<Site>,
    db: PgUsers,
    writer: PgPool,
}

impl ResumeAts {
    pub fn load(site: Arc<Site>, db: PgUsers, writer: PgPool) -> Result<Self, String> {
        for locale in ["ar", "en"] {
            for key in TEXTS {
                site.views
                    .text_with(locale, key, &[("error", "x".into())])?;
            }
        }
        Ok(Self { site, db, writer })
    }

    async fn answer(&self, mut write: Write, path: &str) -> Option<Response> {
        if write.method != Method::POST || write.visit.format == Format::Json {
            return None;
        }
        let id = route(path)?;
        let user = self
            .db
            .session_user(&write.user)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding the user: {why}"))
            .ok()??;
        write.visit.sign_in_as(user.id, &user.locale).await?;
        let found = self
            .read(user.id, id)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .ok()?;
        let resume = match found {
            Some(resume) => resume?,
            None if no_original() => return resumes::record_not_found(&write.visit),
            None => return None,
        };
        let Write {
            mut visit,
            base_url,
            ..
        } = write;
        let outcome = match optimize(&resume) {
            Ok(update) => match self.update(&resume, update).await {
                Ok(()) => Ok(()),
                // `rescue => e` around the update too.
                Err(why) => Err(format!("PG::Error: {why}")),
            },
            Err(message) => Err(message),
        };
        let views = &self.site.views;
        match outcome {
            Ok(()) => {
                let text = views
                    .text(visit.locale, "ux_i18n.resumes.ats_optimization_completed")
                    .ok()?;
                visit.set_flash("notice", text);
            }
            Err(error) => {
                let text = views
                    .text_with(
                        visit.locale,
                        "ux_i18n.resumes.ats_optimization_failed",
                        &[("error", error)],
                    )
                    .ok()?;
                visit.set_flash("alert", text);
            }
        }
        visit.redirect(&self.site, &format!("{base_url}/resumes/{id}"))
    }

    /// The résumé and its sections as the service reads them: `Ok(None)` when it is not the
    /// user's; `Ok(Some(None))` sends the request to Rails (values Rust does not read as Ruby
    /// does).
    async fn read(&self, user_id: i64, id: i64) -> Result<Option<Option<Resume>>, sqlx::Error> {
        let pool = self.db.pool();
        let row: Option<String> = sqlx::query_scalar(RESUME_SQL)
            .bind(user_id)
            .bind(id)
            .fetch_optional(pool)
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let Ok(Json::Object(row)) = serde_json::from_str::<Json>(&row) else {
            return Ok(Some(None));
        };
        // The same statements Rails sends (no ORDER BY), so the rows come in its order.
        let experiences: Vec<(Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT \"work_experiences\".\"english_description\", \"work_experiences\".\"company\" \
             FROM \"work_experiences\" WHERE \"work_experiences\".\"resume_id\" = $1",
        )
        .bind(id)
        .fetch_all(pool)
        .await?;
        let skills: Vec<(Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT \"skills\".\"name\", \"skills\".\"category\" FROM \"skills\" \
             WHERE \"skills\".\"resume_id\" = $1",
        )
        .bind(id)
        .fetch_all(pool)
        .await?;
        Ok(Some(Resume::read(row, experiences, skills)))
    }

    /// `@resume.update(...)`: the validations, then the changed columns and `updated_at`.
    async fn update(&self, resume: &Resume, update: Update) -> Result<(), sqlx::Error> {
        let mut row = resume.row.clone();
        if let Some(summary) = &resume.summary_from_english {
            row.insert("professional_summary".into(), Json::String(summary.clone()));
        }
        row.insert("ats_score".into(), Json::from(update.score));
        if writes::resume_valid(&row) != Some(true) {
            return Ok(());
        }
        let score_changed = resume.row.get("ats_score") != Some(&Json::from(update.score));
        let keywords = Json::Array(update.keywords.into_iter().map(Json::String).collect());
        let keywords_changed = resume.ats_keywords.as_ref() != Some(&keywords);
        let summary = resume.summary_from_english.as_ref();
        if !score_changed && !keywords_changed && summary.is_none() {
            return Ok(());
        }
        let mut tx = self.writer.begin().await?;
        sqlx::query(
            "UPDATE \"resumes\" SET \
             \"professional_summary\" = CASE WHEN $1 THEN $2 ELSE \"professional_summary\" END, \
             \"ats_score\" = $3, \
             \"ats_keywords\" = CASE WHEN $4 THEN $5::json ELSE \"ats_keywords\" END, \
             \"updated_at\" = $6::timestamp WHERE \"resumes\".\"id\" = $7",
        )
        .bind(summary.is_some())
        .bind(summary)
        .bind(update.score as i32)
        .bind(keywords_changed)
        .bind(serde_json::to_string(&keywords).unwrap_or_default())
        .bind(timestamp(SystemTime::now()))
        .bind(resume.id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await
    }
}

/// What the service reads.
#[derive(Debug, Clone, PartialEq)]
struct Resume {
    id: i64,
    /// The columns, as `row_to_json` prints them.
    row: Map<String, Json>,
    summary: Option<String>,
    /// `professional_summary_english`, when `set_resume` copies it over a different
    /// `professional_summary` (the change `update` writes).
    summary_from_english: Option<String>,
    /// `ats_keywords` as stored (`None` for SQL NULL).
    ats_keywords: Option<Json>,
    /// `english_description` of each work experience.
    experiences: Vec<Option<String>>,
    /// Each skill's `name` and `category`.
    skills: Vec<(Option<String>, Option<String>)>,
}

impl Resume {
    fn read(
        row: Map<String, Json>,
        experiences: Vec<(Option<String>, Option<String>)>,
        skills: Vec<(Option<String>, Option<String>)>,
    ) -> Option<Self> {
        let id = row.get("id")?.as_i64()?;
        let text = |name: &str| match row.get(name) {
            None | Some(Json::Null) => Some(None),
            Some(Json::String(text)) => Some(Some(text.clone())),
            Some(_) => None,
        };
        let summary = text("summary")?;
        let english = text("professional_summary_english")?;
        let current = text("professional_summary")?;
        let summary_from_english = english
            .filter(|e| !writes::blank(Some(e)))
            .filter(|e| current.as_ref() != Some(e));
        // A skill name `downcase` turns into something Rust's lower case may not: Rails.
        let plain = |name: &str| {
            name.chars()
                .all(|c| c.is_ascii() || c.to_lowercase().eq(std::iter::once(c)))
        };
        if skills
            .iter()
            .any(|(name, _)| name.as_deref().is_some_and(|n| !plain(n)))
        {
            return None;
        }
        Some(Self {
            id,
            ats_keywords: row.get("ats_keywords").filter(|v| !v.is_null()).cloned(),
            summary,
            summary_from_english,
            experiences: experiences.into_iter().map(|(d, _)| d).collect(),
            skills,
            row,
        })
    }
}

/// What `update` is asked to write.
#[derive(Debug, PartialEq)]
struct Update {
    score: i64,
    keywords: Vec<String>,
}

/// `AtsOptimizationService#optimize`: the score and keywords, or the message of what it rescued.
fn optimize(resume: &Resume) -> Result<Update, String> {
    let score = score(resume);
    let keywords = current_keywords(resume)?;
    Ok(Update { score, keywords })
}

/// `calculate_current_ats_score`.
fn score(resume: &Resume) -> i64 {
    let present = |t: &Option<String>| !writes::blank(t.as_deref());
    let mut score = 0;
    if present(&resume.summary) {
        score += 20;
    }
    if !resume.experiences.is_empty() {
        score += 20;
    }
    if !resume.skills.is_empty() {
        score += 20;
    }
    // `calculate_content_score`.
    for description in &resume.experiences {
        if present(description) {
            score += 5;
        }
        if description
            .as_ref()
            .is_some_and(|d| d.chars().count() > 100)
        {
            score += 5;
        }
        if description
            .as_ref()
            .is_some_and(|d| d.contains("developed") || d.contains("managed"))
        {
            score += 5;
        }
    }
    if resume.skills.len() >= 5 {
        score += 10;
    }
    let category = |name: &str| {
        resume
            .skills
            .iter()
            .any(|(_, c)| c.as_deref() == Some(name))
    };
    if category("technical") {
        score += 5;
    }
    if category("soft") {
        score += 5;
    }
    // `calculate_keyword_score`.
    let text = ruby_downcase(&resume_text(resume));
    for keyword in TARGET_KEYWORDS {
        if text.contains(keyword) {
            score += 3;
        }
    }
    score.min(100)
}

/// `extract_resume_text`: the summary, the descriptions and the skill names, joined.
fn resume_text(resume: &Resume) -> String {
    let descriptions: Vec<&str> = resume
        .experiences
        .iter()
        .filter_map(|d| d.as_deref())
        .collect();
    let names: Vec<&str> = resume
        .skills
        .iter()
        .map(|(name, _)| name.as_deref().unwrap_or(""))
        .collect();
    let mut parts: Vec<String> = Vec::new();
    if let Some(summary) = &resume.summary {
        parts.push(summary.clone());
    }
    parts.push(descriptions.join(" "));
    parts.push(names.join(" "));
    parts.join(" ")
}

/// `extract_current_keywords`: `Err` with Ruby's message where it calls `downcase` on nil.
fn current_keywords(resume: &Resume) -> Result<Vec<String>, String> {
    const NIL_DOWNCASE: &str = "undefined method `downcase' for nil";
    let mut keywords: Vec<String> = Vec::new();
    for description in resume.experiences.iter().flatten() {
        if !writes::blank(Some(description)) {
            keywords.extend(words(description));
        }
    }
    for (name, _) in &resume.skills {
        let name = name.as_deref().ok_or(NIL_DOWNCASE)?;
        keywords.push(ruby_downcase(name));
    }
    let summary = resume.summary.as_deref().ok_or(NIL_DOWNCASE)?;
    keywords.extend(words(summary));
    let mut unique: Vec<String> = Vec::new();
    for keyword in keywords {
        if !unique.contains(&keyword) {
            unique.push(keyword);
        }
    }
    unique.retain(|k| k.chars().count() >= 3 && !common(k));
    Ok(unique)
}

fn common(word: &str) -> bool {
    COMMON_WORDS.contains(&word) || MORE_COMMON_WORDS.contains(&word)
}

/// `extract_keywords_from_text`: `downcase`, every character but ASCII `\w` and `\s` a space,
/// split on ASCII white space, words over 3 characters that are not common.
fn words(text: &str) -> Vec<String> {
    let cleaned: String = ruby_downcase(text)
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || ruby_space(c) {
                c
            } else {
                ' '
            }
        })
        .collect();
    cleaned
        .split(ruby_space)
        .filter(|w| w.chars().count() > 3 && !common(w))
        .map(str::to_string)
        .collect()
}

/// Ruby's `\s`: ASCII space, tab, line feed, vertical tab, form feed, carriage return.
fn ruby_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r')
}

/// `String#downcase`: each character's full lower case, with no context (Ruby has no final
/// sigma rule).
fn ruby_downcase(text: &str) -> String {
    text.chars().flat_map(char::to_lowercase).collect()
}

fn route(path: &str) -> Option<i64> {
    let id = path
        .strip_prefix("/resumes/")?
        .strip_suffix("/optimize_ats")?;
    plain_id(id)
}

pub async fn serve(
    unit: Arc<ResumeAts>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let path = req.uri().path().to_string();
    let (write, sent) = match writes::read(req, unit.site.keys(), Csrf::SkippedForJson).await {
        Ok(read) => read,
        Err(why) => return (StatusCode::PAYLOAD_TOO_LARGE, why).into_response(),
    };
    if let Some(write) = write
        && let Some(response) = unit.answer(write, &path).await
    {
        return response;
    }
    original::fallback(
        "resume_ats",
        "declined",
        State(original),
        sent.into_request(),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resume(
        summary: Option<&str>,
        experiences: &[Option<&str>],
        skills: &[(Option<&str>, &str)],
    ) -> Resume {
        Resume {
            id: 1,
            row: Map::new(),
            summary: summary.map(str::to_string),
            summary_from_english: None,
            ats_keywords: None,
            experiences: experiences.iter().map(|d| d.map(str::to_string)).collect(),
            skills: skills
                .iter()
                .map(|(n, c)| (n.map(str::to_string), Some(c.to_string())))
                .collect(),
        }
    }

    #[test]
    fn splits_words_as_ruby() {
        assert_eq!(
            words("Led the Development-team; مرحبا managed 2024 budgets\u{a0}x"),
            vec!["development", "team", "managed", "2024", "budgets"]
        );
        assert_eq!(ruby_downcase("ΣΑΣ İ"), "σασ i\u{307}");
    }

    #[test]
    fn scores_and_keywords_as_the_service() {
        let r = resume(
            Some("Project management and leadership"),
            &[
                Some("Developed and managed the research analysis platform"),
                None,
            ],
            &[(Some("Rust"), "technical"), (Some("Teamwork"), "soft")],
        );
        // 20 + 20 + 20, the first experience 5 + 0 + 0 ("Developed" is capitalised; "managed"
        // matches: 5), technical 5, soft 5, keywords: project management, leadership, teamwork,
        // development? no, research, analysis.
        let update = optimize(&r).expect("no nil");
        assert_eq!(update.score, 20 + 20 + 20 + 5 + 5 + 5 + 5 + 3 * 5);
        assert_eq!(
            update.keywords,
            vec![
                "developed",
                "managed",
                "research",
                "analysis",
                "platform",
                "rust",
                "teamwork",
                "project",
                "management",
                "leadership"
            ]
        );
    }

    #[test]
    fn fails_as_ruby_on_nil() {
        let no_summary = resume(None, &[], &[]);
        assert_eq!(
            optimize(&no_summary),
            Err("undefined method `downcase' for nil".into())
        );
        let no_name = resume(Some("x"), &[], &[(None, "technical")]);
        assert_eq!(
            optimize(&no_name),
            Err("undefined method `downcase' for nil".into())
        );
    }

    #[test]
    fn routes_plain_ids() {
        assert_eq!(route("/resumes/12/optimize_ats"), Some(12));
        assert_eq!(route("/resumes/x/optimize_ats"), None);
        assert_eq!(route("/resumes/12/optimize_ats.json"), None);
    }
}
