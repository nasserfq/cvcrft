//! `CvGeneratorJob` (packs/ai_tools/app/jobs/cv_generator_job.rb) and the `CvGenerator::*`
//! objects it runs (packs/ai_tools/app/services/cv_generator/), as Sidekiq runs them:
//!
//! - `perform(job_description, user_id, resume_id, options)`: the user's generation by
//!   `options["cv_generation_id"]`; none, or one that is not `processing`, is left alone (logged).
//!   `resume_id` blank raises `ArgumentError`, a résumé that is not the user's raises
//!   `RecordNotFound`: both fail the row at once (`fail_processing!`, its refund) and are killed
//!   (`sidekiq_retry_in` answers `:kill`, so `sidekiq_retries_exhausted` runs and the job goes to
//!   the dead set).
//! - `ResumeSnapshot#to_h` of the saved résumé, `PromptBuilder`'s prompts (the system prompt as
//!   ported, `crate::ported`, the user prompt built as the Ruby builds it for a
//!   snapshot, `JSON.pretty_generate` as serde's pretty printer spells it), one
//!   `AiModel.complete` with the options' `temperature`/`max_tokens` (0.7 and 10000 by default:
//!   Nova Lite's limit) and the job's Jev question (a rejection asks `AI_STRONG_MODEL` once),
//!   `ResponseParser` (the fence, `JSON.parse` with the json gem's comments and nesting limit, the
//!   snapshot's sections kept), `EnglishSummary` (a summary Windows-1252 cannot hold translated
//!   once, `NotEnglish` otherwise).
//! - A row cancelled meanwhile stops the run. The PDF (`PdfRenderer`: `AtsTemplatePdfService` in
//!   `crate::cv_pdf`, the same pages and text, other bytes), written to `tmp/pdfs/generated` as
//!   Prawn writes it, then `ResultPersister#record!` under the row lock (a cancelled row is not
//!   written; `update!` and its validations) and `mark_completed` (conditional on `processing`).
//! - Any other error keeps the row `processing` with `error` and `error_backtrace` merged into
//!   `metadata` and raises: `sidekiq_retry_in` is `AiCircuit.retry_delay` (60-90 s past an open
//!   breaker) or Sidekiq's own backoff; `sidekiq_retries_exhausted` fails the row
//!   (`fail_processing!`) and refunds the run (`refund_overage`).
//!
//! Rails runs the job instead (it goes back before anything is written) when the options have no
//! `cv_generation_id` (the legacy finder, which may create the row), for a `regenerate` run (the
//! controller runs those inline anyway), for arguments Rust does not read as Ruby does, for a
//! résumé whose text the PDF port does not draw as Prawn would, a name `parameterize` would
//! transliterate, `skill_names` that are not a list of strings, and a row whose validations
//! already fail. After the model answered, a summary that is not a string (or one the PDF port
//! does not draw) also goes back to Rails, which asks the model again: nothing was written.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::{Map, Value, json};
#[cfg(test)]
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};

use super::bedrock::{AiModel, Reply, ruby_to_f, ruby_to_i};
#[cfg(test)]
use super::imports::heredoc;
use super::imports::{blank, index, record_id, ruby_strip, truthy};
use super::jobs::Jobs;
use super::sweeper::{json_object, present, truncate};
use super::{Failure, Outcome};
use crate::cv_pdf::templates::{Certification, Education, Experience, Language, Skill};
use crate::cv_pdf::{self, Data, Fonts, Resume};
use crate::effects::pg::timestamp;

/// The Ruby files this port follows, with the SHA-256 of each as it was ported. Any change to
/// one fails `cargo test` (naming the file) until the port is checked against it and the digest
/// updated.
#[cfg(test)]
pub(super) const SOURCES: &[(&str, &str)] = &[
    (
        "packs/ai_tools/app/jobs/cv_generator_job.rb",
        "959763e9967e5b495aa2ee5f13f493a0951a04727a340528f063750bc93a7014",
    ),
    (
        "packs/ai_tools/app/services/cv_generator/english_summary.rb",
        "f59411e898d7ad5670dd05fc3acb9f973ceb99288b694411eba57e84d40af0a7",
    ),
    (
        "packs/ai_tools/app/services/cv_generator/pdf_renderer.rb",
        "f85441d86d846c356a12e6f9881817256514a1b52bc969576c65a125144b0e26",
    ),
    (
        "packs/ai_tools/app/services/cv_generator/prompt_builder.rb",
        "7dd3270bfd9da2d4b58c1e12ab8f164576d08c9b1b431242313b8d3f6f8d46c8",
    ),
    (
        "packs/ai_tools/app/services/cv_generator/response_parser.rb",
        "776a85f61e0458f518c70d4c71d44014233dbe2acf49c15d70e7378c415dcd96",
    ),
    (
        "packs/ai_tools/app/services/cv_generator/result_persister.rb",
        "29c57a914f57dd801701186827031c6492c954bcdd311c9dc7c3f0ba2467a74b",
    ),
    (
        "packs/ai_tools/app/services/cv_generator/resume_snapshot.rb",
        "726c90a06e90f2528e92178125f47e1b71f697c5e885d03f4dcaf6fc8ffe1c52",
    ),
    (
        "packs/ai_tools/app/models/cv_generation.rb",
        "26579ca91ce93a09acd9e008d127c93b86ebf3b9f3c236097ff50d0bd2ec0607",
    ),
];

/// `CvBuilderPdfJob`'s Ruby file, as it was ported (builder_pdf.rs).
#[cfg(test)]
pub(super) const SOURCE_BUILDER: (&str, &str) = (
    "packs/resume_builder/app/jobs/cv_builder_pdf_job.rb",
    "abd3ad5f2b94018104b5f42df074683d3616316f27e7bc40ccc56aefa7478fbf",
);

/// The `check:` question `call_azure_openai_api` asks Jev.
const CHECK: &str = "Is the professional summary in the output strong, in English, tailored to the job in the input, and free of facts the input does not support?";
/// `CvGenerator::PdfRenderer::VERSION`.
pub(crate) const PDF_VERSION: &str = "2.2";
/// `CvGenerator::ResultPersister::STALE_KEYS`.
const STALE_KEYS: &[&str] = &["error", "error_backtrace", "pdf_error", "regenerating_at"];
/// `CvGeneration::STATUSES`.
const STATUSES: &[&str] = &["processing", "completed", "failed", "cancelled", "draft"];
/// `CvGeneratorJob::NON_RETRYABLE_ERRORS`: killed at once.
pub(super) const NON_RETRYABLE: &[&str] = &["ArgumentError", "ActiveRecord::RecordNotFound"];
const NOT_ENGLISH: &str = "CvGenerator::EnglishSummary::NotEnglish";

/// Each file of `sources` under `root` as it was ported (its digest), or why not.
#[cfg(test)]
pub(super) fn unchanged(root: &Path, sources: &[(&str, &str)]) -> Result<(), String> {
    for (path, digest) in sources {
        let bytes = std::fs::read(root.join(path)).map_err(|e| format!("{path}: {e}"))?;
        let found = super::ses::hex(&Sha256::digest(&bytes));
        if found != *digest {
            return Err(format!("{path} changed since it was ported ({found})"));
        }
    }
    Ok(())
}

/// `CvGenerator::PromptBuilder`'s system prompt and `EnglishSummary::SYSTEM_PROMPT`, as ported.
#[derive(Debug)]
pub struct GenerationPrompts {
    system: String,
    english_summary: String,
}

impl GenerationPrompts {
    /// The prompts as ported (`crate::ported`).
    pub fn load() -> Result<Self, String> {
        const KEY: &str = "generation_prompts";
        Ok(Self {
            system: crate::ported::field(KEY, "system")?,
            english_summary: crate::ported::field(KEY, "english_summary")?,
        })
    }

    /// What `crate::ported` stores.
    #[cfg(test)]
    pub fn to_json(&self) -> Value {
        json!({"system": self.system, "english_summary": self.english_summary})
    }

    /// The prompts from the Ruby files under `root`, for `crate::ported`: `Err` when one changed
    /// since it was ported or is not there.
    #[cfg(test)]
    pub fn from_ruby(root: &Path) -> Result<Self, String> {
        unchanged(root, SOURCES)?;
        let read = |path: &str| {
            std::fs::read_to_string(root.join(path)).map_err(|e| format!("{path}: {e}"))
        };
        let builder = read("packs/ai_tools/app/services/cv_generator/prompt_builder.rb")?;
        let system = heredoc(
            &builder,
            "# ... (This remains the same JSON structure as in the original request, which is correct for generating structured data)\n",
        )?;
        let english = read("packs/ai_tools/app/services/cv_generator/english_summary.rb")?;
        let english_summary = constant_heredoc(&english, "SYSTEM_PROMPT = <<~PROMPT.freeze\n")?;
        for text in [&system, &english_summary] {
            if text.contains("#{") {
                return Err("a CvGenerator system prompt interpolates".into());
            }
        }
        Ok(Self {
            system,
            english_summary,
        })
    }
}

/// `NAME = <<~PROMPT.freeze` ... `PROMPT`, dedented as Ruby does.
#[cfg(test)]
fn constant_heredoc(source: &str, line: &str) -> Result<String, String> {
    let start = source
        .find(line)
        .ok_or_else(|| format!("no {}", line.trim()))?
        + line.len();
    // `heredoc` reads the body after a line that is exactly `<<~PROMPT`.
    heredoc(&format!("{line}<<~PROMPT\n{}", &source[start..]), line)
}

/// `PromptBuilder#user_prompt` for a snapshot (the job always has one: its résumé).
fn user_prompt(job_description: &str, snapshot: &Value) -> String {
    let pretty = serde_json::to_string_pretty(snapshot).expect("a JSON value");
    let requirements = [
        "IMPORTANT: Keep ALL existing work experience, skills, education, certifications, and languages exactly as they are",
        "ONLY generate a new professional summary that aligns with the job description",
        "Analyze the existing experience and skills to craft a targeted summary",
        "Highlight the most relevant aspects of the existing experience for this specific role",
        "Ensure the summary connects past achievements to the new role's requirements",
        "Make the professional summary concise and impactful (3-4 sentences)",
        "Include relevant keywords from the job description",
        "Emphasize achievements and skills that match the role",
        "Use strong action verbs and specific metrics",
        "Write the professional summary in English, even when the job description or the existing CV is in Arabic or another language",
    ]
    .iter()
    .enumerate()
    .map(|(i, line)| format!("{}. {line}", i + 1))
    .collect::<Vec<_>>()
    .join("\n");
    format!(
        "Please update ONLY the professional summary of the existing CV to target the following job description. \n           Keep all other sections (work experience, skills, education, etc.) EXACTLY as they are.\n\
         \n\
         JOB DESCRIPTION:\n\
         \"{job_description}\"\n\
         \n\
         EXISTING CV DATA:\n\
         Please use the following existing CV data as a base and adapt it for the new job description.\n\
         Keep relevant experiences and skills exactly as they are, ONLY update the professional summary.\n\
         \n\
         {pretty}\n\
         \n\
         INSTRUCTIONS:\n\
         1. Keep ALL existing experience data exactly as is - DO NOT modify any dates, companies, or responsibilities\n\
         2. Keep ALL existing skills, education, certifications, and languages exactly as is\n\
         3. ONLY rewrite the professional summary to target the new position\n\
         4. Ensure the new summary highlights the most relevant aspects of the existing experience\n\
         5. Focus on connecting past achievements to the new role requirements\n\
         \n\
         \n\
         REQUIREMENTS:\n\
         {requirements}\n\
         \n\
         IMPORTANT: Return the existing CV data structure with ONLY the professional_summary field updated. \n           DO NOT modify any other fields (work_experiences, skills, education, certifications, languages).\n\
         \n\
         Return the data in the JSON format specified in the system prompt.\n"
    )
}

/// What `JSON.parse` (json 2.18) makes of a text, as far as Rust can tell.
#[derive(Debug, PartialEq)]
pub(super) enum RubyJson {
    Parsed(Value),
    /// The json gem raises `JSON::ParserError` too.
    Invalid,
    /// The json gem may read it where serde does not (a number past f64): left to Rails.
    Unsure,
}

/// `JSON.parse(text)`: the json gem skips `/* */` and `//` comments between tokens and refuses
/// nesting deeper than 100; the rest of its grammar is serde's.
pub(super) fn ruby_json(text: &str) -> RubyJson {
    let Some(text) = without_comments(text) else {
        return RubyJson::Invalid;
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(value) if depth(&value) > 100 => RubyJson::Invalid,
        Ok(value) => RubyJson::Parsed(value),
        Err(e) if e.to_string().contains("number out of range") => RubyJson::Unsure,
        Err(_) => RubyJson::Invalid,
    }
}

/// The text with each comment outside strings turned into a space; `None` for an unterminated
/// `/*`.
fn without_comments(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            match c {
                '\\' => out.extend(chars.next()),
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_string = true;
                out.push(c);
            }
            ('/', Some('*')) => {
                chars.next();
                let mut star = false;
                loop {
                    match chars.next()? {
                        '/' if star => break,
                        ch => star = ch == '*',
                    }
                }
                out.push(' ');
            }
            ('/', Some('/')) => {
                for ch in chars.by_ref() {
                    if ch == '\n' {
                        break;
                    }
                }
                out.push(' ');
            }
            _ => out.push(c),
        }
    }
    Some(out)
}

fn depth(value: &Value) -> usize {
    match value {
        Value::Array(items) => 1 + items.iter().map(depth).max().unwrap_or(0),
        Value::Object(map) => 1 + map.values().map(depth).max().unwrap_or(0),
        _ => 0,
    }
}

/// `EnglishSummary.pdf_safe?`: the text encodes to Windows-1252.
pub(super) fn pdf_safe(text: &str) -> bool {
    const EXTRA: &str = "€‚ƒ„…†‡ˆ‰Š‹ŒŽ‘’“”•–—˜™š›œžŸ";
    text.chars()
        .all(|c| c <= '\u{7f}' || ('\u{a0}'..='\u{ff}').contains(&c) || EXTRA.contains(c))
}

/// `name.to_s.parameterize.presence&.then { "#{slug}_resume.pdf" } || "resume.pdf"`; `None`
/// when `I18n.transliterate` would spell a character in Latin letters (Rails decides then).
pub(crate) fn pdf_filename(name: Option<&str>) -> Option<String> {
    let name = name.unwrap_or("");
    let latin = |c: char| {
        ('\u{c0}'..='\u{17f}').contains(&c)
            || ('\u{300}'..='\u{36f}').contains(&c)
            || c == '\u{1e9e}'
    };
    if name.chars().any(latin) {
        return None;
    }
    // Every other character outside ASCII is transliterated to `?`: `/[^a-z0-9\-_]+/i` makes
    // each run of anything but letters, digits, `-` and `_` one `-`, `/-{2,}/` squeezes, `/^-|-$/`
    // goes.
    let mut slug = String::new();
    for c in name.chars() {
        let kept = c.is_ascii_alphanumeric() || c == '_' || c == '-';
        let c = if kept { c.to_ascii_lowercase() } else { '-' };
        if c == '-' && slug.ends_with('-') {
            continue;
        }
        slug.push(c);
    }
    let slug = slug.strip_prefix('-').unwrap_or(&slug);
    let slug = slug.strip_suffix('-').unwrap_or(slug);
    Some(if slug.is_empty() {
        "resume.pdf".into()
    } else {
        format!("{slug}_resume.pdf")
    })
}

/// `Base64.encode64`: lines of 60 characters, each ending in a newline.
pub(crate) fn encode64(bytes: &[u8]) -> String {
    use base64::Engine as _;
    let plain = base64::engine::general_purpose::STANDARD.encode(bytes);
    let mut out = String::with_capacity(plain.len() + plain.len() / 60 + 1);
    for chunk in plain.as_bytes().chunks(60) {
        out.push_str(std::str::from_utf8(chunk).expect("base64 is ASCII"));
        out.push('\n');
    }
    out
}

/// `AtsPdfGenerator.unique_pdf_path` and Prawn's write: `tmp/pdfs/generated` under the Rails
/// root, PDFs older than a day there deleted, the PDF under a new UUID.
pub(crate) fn write_pdf(root: &Path, pdf: &[u8]) -> Result<PathBuf, Failure> {
    let dir = root.join("tmp/pdfs/generated");
    let io = |e: std::io::Error| Failure::new("SystemCallError", e.to_string());
    std::fs::create_dir_all(&dir).map_err(io)?;
    let day_ago = SystemTime::now() - Duration::from_secs(86_400);
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let old = entry
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|at| at < day_ago);
            if old && path.extension().is_some_and(|e| e == "pdf") {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    let path = dir.join(format!("{}.pdf", uuid::Uuid::new_v4()));
    std::fs::write(&path, pdf).map_err(io)?;
    Ok(path)
}

/// `skill_names` (`serialize coder: JSON`): nil for blank text, else what JSON decodes to; `Err`
/// for text Rust does not decode as the json gem.
fn decode_skill_names(raw: Option<String>) -> Result<Value, String> {
    let Some(raw) = raw.filter(|raw| !cv_pdf::text::blank(raw)) else {
        return Ok(Value::Null);
    };
    match ruby_json(&raw) {
        RubyJson::Parsed(value) => Ok(value),
        _ => Err("skill_names Rust does not decode as Rails".into()),
    }
}

/// A skill row.
pub(crate) struct SkillRow {
    pub name: Option<String>,
    pub category: Option<String>,
    pub skill_names: Result<Value, String>,
}

/// An education row.
pub(crate) struct EducationRow {
    pub degree: Option<String>,
    pub institution: Option<String>,
    pub start_date: Option<String>,
    pub end_date: Option<String>,
    pub gpa: Option<String>,
    pub is_current: Option<bool>,
}

/// A saved résumé and its associations, each in the order Active Record loads them (the same
/// `WHERE resume_id = $1`, no `ORDER BY`).
pub(crate) struct SavedResume {
    pub user_id: Option<i64>,
    pub resume: Resume,
    pub skills: Vec<SkillRow>,
    pub educations: Vec<EducationRow>,
    pub certifications: Vec<Certification>,
    pub languages: Vec<Language>,
}

/// `Resume.find_by(id:)` (and `user_id:` when given) with what the PDF jobs read.
pub(crate) async fn saved_resume(
    db: &PgPool,
    id: i64,
    user_id: Option<i64>,
) -> Result<Option<SavedResume>, Failure> {
    let row = sqlx::query(
        "SELECT user_id, complete_name, email, phone_number, city, country, professional_summary, \
         professional_summary_english FROM resumes \
         WHERE resumes.id = $1 AND ($2::bigint IS NULL OR resumes.user_id = $2) LIMIT 1",
    )
    .bind(id)
    .bind(user_id)
    .fetch_optional(db)
    .await
    .map_err(Failure::pg)?;
    let Some(row) = row else { return Ok(None) };
    let experiences = sqlx::query(
        "SELECT job_title, company, start_date, end_date, is_current, responsibilities \
         FROM work_experiences WHERE work_experiences.resume_id = $1",
    )
    .bind(id)
    .fetch_all(db)
    .await
    .map_err(Failure::pg)?
    .into_iter()
    .map(|r| Experience {
        job_title: r.get("job_title"),
        company: r.get("company"),
        start_date: r.get("start_date"),
        end_date: r.get("end_date"),
        is_current: r.get("is_current"),
        responsibilities: r.get("responsibilities"),
    })
    .collect();
    let skills =
        sqlx::query("SELECT name, category, skill_names FROM skills WHERE skills.resume_id = $1")
            .bind(id)
            .fetch_all(db)
            .await
            .map_err(Failure::pg)?
            .into_iter()
            .map(|r| SkillRow {
                name: r.get("name"),
                category: r.get("category"),
                skill_names: decode_skill_names(r.get("skill_names")),
            })
            .collect();
    let educations = sqlx::query(
        "SELECT degree, institution, start_date, end_date, gpa, is_current FROM educations \
         WHERE educations.resume_id = $1",
    )
    .bind(id)
    .fetch_all(db)
    .await
    .map_err(Failure::pg)?
    .into_iter()
    .map(|r| EducationRow {
        degree: r.get("degree"),
        institution: r.get("institution"),
        start_date: r.get("start_date"),
        end_date: r.get("end_date"),
        gpa: r.get("gpa"),
        is_current: r.get("is_current"),
    })
    .collect();
    let certifications = sqlx::query(
        "SELECT name, organization, date FROM certifications \
         WHERE certifications.resume_id = $1",
    )
    .bind(id)
    .fetch_all(db)
    .await
    .map_err(Failure::pg)?
    .into_iter()
    .map(|r| Certification {
        name: r.get("name"),
        organization: r.get("organization"),
        date: r.get("date"),
    })
    .collect();
    let languages =
        sqlx::query("SELECT language, proficiency FROM languages WHERE languages.resume_id = $1")
            .bind(id)
            .fetch_all(db)
            .await
            .map_err(Failure::pg)?
            .into_iter()
            .map(|r| Language {
                language: r.get("language"),
                proficiency: r.get("proficiency"),
            })
            .collect();
    Ok(Some(SavedResume {
        user_id: row.get("user_id"),
        resume: Resume {
            complete_name: row.get("complete_name"),
            email: row.get("email"),
            phone_number: row.get("phone_number"),
            city: row.get("city"),
            country: row.get("country"),
            professional_summary: row.get("professional_summary"),
            professional_summary_english: row.get("professional_summary_english"),
            work_experiences: experiences,
        },
        skills,
        educations,
        certifications,
        languages,
    }))
}

fn opt(value: &Option<String>) -> Value {
    value.as_deref().map_or(Value::Null, Value::from)
}

/// `ResumeSnapshot#to_h`, and the `data` `PdfRenderer` draws from it (without the summary).
fn snapshot(saved: &SavedResume) -> Result<(Value, Data), String> {
    let resume = &saved.resume;
    let experiences: Vec<Value> = resume
        .work_experiences
        .iter()
        .map(|exp| {
            // `responsibilities.split("\n").reject(&:empty?)`; nil is `[]`.
            let responsibilities: Vec<Value> = exp
                .responsibilities
                .as_deref()
                .map(|r| {
                    r.split('\n')
                        .filter(|l| !l.is_empty())
                        .map(Value::from)
                        .collect()
                })
                .unwrap_or_default();
            let end_date = if exp.is_current == Some(true) {
                Value::from("Present")
            } else {
                opt(&exp.end_date)
            };
            json!({
                "job_title": opt(&exp.job_title),
                "company": opt(&exp.company),
                "start_date": opt(&exp.start_date),
                "end_date": end_date,
                "responsibilities": responsibilities,
            })
        })
        .collect();
    // `group_by(category)`, first-seen order; each group's names flattened, nil and blank out.
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    for skill in &saved.skills {
        let names = match skill.skill_names.as_ref().map_err(Clone::clone)? {
            Value::Array(items) if !items.is_empty() => items
                .iter()
                .map(|item| match item {
                    Value::String(s) => Ok(Some(s.clone())),
                    Value::Null => Ok(None),
                    _ => Err("skill_names Rust does not flatten as Ruby".to_string()),
                })
                .collect::<Result<Vec<_>, _>>()?,
            value if !blank(Some(value)) => {
                return Err("skill_names that are not a list".into());
            }
            _ => match skill.name.as_deref().filter(|n| !cv_pdf::text::blank(n)) {
                Some(name) => vec![Some(name.to_string())],
                None => Vec::new(),
            },
        };
        let category = skill
            .category
            .clone()
            .unwrap_or_else(|| "Technical Skills".into());
        let names = names
            .into_iter()
            .flatten()
            .filter(|n| !cv_pdf::text::blank(n));
        match groups.iter_mut().find(|(c, _)| *c == category) {
            Some((_, all)) => all.extend(names),
            None => groups.push((category, names.collect())),
        }
    }
    let skills: Vec<Value> = groups
        .iter()
        .map(|(category, names)| {
            json!({"category": category, "names": names, "details": names.join(", ")})
        })
        .collect();
    let educations: Vec<Value> = saved
        .educations
        .iter()
        .map(|edu| {
            let mut m = Map::new();
            m.insert("degree".into(), opt(&edu.degree));
            m.insert("institution".into(), opt(&edu.institution));
            m.insert("start_date".into(), opt(&edu.start_date));
            m.insert("end_date".into(), opt(&edu.end_date));
            if let Some(gpa) = edu.gpa.as_deref().filter(|g| !cv_pdf::text::blank(g)) {
                m.insert("gpa".into(), Value::from(gpa));
            }
            Value::Object(m)
        })
        .collect();
    let certifications: Vec<Value> = saved
        .certifications
        .iter()
        .map(|c| json!({"name": opt(&c.name), "organization": opt(&c.organization), "date": opt(&c.date)}))
        .collect();
    let languages: Vec<Value> = saved
        .languages
        .iter()
        .map(|l| json!({"language": opt(&l.language), "proficiency": opt(&l.proficiency)}))
        .collect();
    let snapshot = json!({
        "professional_summary": opt(&resume.professional_summary),
        "work_experiences": experiences,
        "skills": skills,
        "educations": educations,
        "certifications": certifications,
        "languages": languages,
    });
    let data = Data {
        professional_summary: None,
        educations: saved
            .educations
            .iter()
            .map(|e| Education {
                degree: e.degree.clone(),
                institution: e.institution.clone(),
                start_date: e.start_date.clone(),
                end_date: e.end_date.clone(),
            })
            .collect(),
        skills: groups
            .iter()
            .map(|(category, names)| Skill {
                category: Some(category.clone()),
                details: Some(names.join(", ")),
            })
            .collect(),
        certifications: saved.certifications.clone(),
        languages: saved.languages.clone(),
    };
    Ok((snapshot, data))
}

/// `ResponseParser#call`'s fence: `content.match(/```(?:json)?\s*(.*?)\s*```/m)`, no strip.
fn unfence(content: &str) -> &str {
    static FENCED: OnceLock<Regex> = OnceLock::new();
    let fenced = FENCED
        .get_or_init(|| Regex::new(r"(?s)```(?:json)?(?-u:\s)*(.*?)(?-u:\s)*```").expect("regex"));
    fenced
        .captures(content)
        .and_then(|c| c.get(1))
        .map_or(content, |m| m.as_str())
}

/// `ResponseParser#call` with a snapshot: the summary, the notes and the reply as stored.
#[derive(Debug, PartialEq)]
struct Parsed {
    summary: Value,
    ats_notes: &'static str,
    generation_notes: &'static str,
    raw_response: String,
    tokens_used: i64,
}

/// `Ok(None)`: the json gem may read the reply otherwise (Rails decides).
fn parse(reply: &Reply) -> Result<Option<Parsed>, Failure> {
    let Some(content) = reply.content.as_deref() else {
        return Err(Failure::new(
            "NoMethodError",
            "undefined method `match' for nil",
        ));
    };
    let content = unfence(content).to_string();
    let tokens_used = reply.input_tokens.unwrap_or(0) + reply.output_tokens.unwrap_or(0);
    Ok(match ruby_json(&content) {
        RubyJson::Unsure => None,
        RubyJson::Invalid => Some(Parsed {
            summary: Value::from(content.clone()),
            ats_notes: "Response was not in expected JSON format",
            generation_notes: "Response was not in expected JSON format",
            raw_response: content,
            tokens_used,
        }),
        RubyJson::Parsed(parsed) => Some(Parsed {
            summary: index(&parsed, "professional_summary")?.unwrap_or(Value::Null),
            ats_notes: "Preserved all existing resume data",
            generation_notes: "Updated only professional summary while preserving all existing data",
            raw_response: content,
            tokens_used,
        }),
    })
}

/// The job's arguments, as Rust reads them.
struct Args {
    job_description: String,
    user_id: i64,
    resume_id: Value,
    options: Map<String, Value>,
    generation_id: i64,
}

impl Args {
    fn read(arguments: &[Value]) -> Option<Self> {
        let [job_description, user_id, resume_id, Value::Object(options)] = arguments else {
            return None;
        };
        let generation_id = record_id(options.get("cv_generation_id")?)?;
        Some(Self {
            job_description: job_description.as_str()?.to_string(),
            user_id: record_id(user_id)?,
            resume_id: resume_id.clone(),
            options: options.clone(),
            generation_id,
        })
    }

    /// `(@options[:temperature] || 0.7).to_f`; `None` for a value without `to_f`.
    fn temperature(&self) -> Option<f64> {
        match self.options.get("temperature") {
            None | Some(Value::Null | Value::Bool(false)) => Some(0.7),
            Some(Value::Number(n)) => n.as_f64(),
            Some(Value::String(s)) => Some(ruby_to_f(s)),
            Some(_) => None,
        }
    }

    /// `(@options[:max_tokens] || 10000).to_i`; `None` for a value without `to_i`.
    fn max_tokens(&self) -> Option<i64> {
        match self.options.get("max_tokens") {
            None | Some(Value::Null | Value::Bool(false)) => Some(10_000),
            Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f.trunc() as i64)),
            Some(Value::String(s)) => Some(ruby_to_i(s)),
            Some(_) => None,
        }
    }
}

/// The generation row as the job reads it.
struct Generation {
    status: Option<String>,
    metadata: Map<String, Value>,
    job_description: Option<String>,
    ai_model: Option<String>,
    tokens_used: Option<i64>,
    user_exists: bool,
}

impl Generation {
    /// `CvGeneration`'s validations, in the order Rails adds their messages.
    fn errors(&self) -> Vec<&'static str> {
        let mut errors = Vec::new();
        if !self.user_exists {
            errors.push("User must exist");
        }
        let description = self.job_description.as_deref();
        if description.is_none_or(cv_pdf::text::blank) {
            errors.push("Job description can't be blank");
        }
        let length = description.map_or(0, |d| d.chars().count());
        if length < 10 {
            errors.push("Job description is too short (minimum is 10 characters)");
        } else if length > 5000 {
            errors.push("Job description is too long (maximum is 5000 characters)");
        }
        if self.ai_model.as_deref().is_none_or(cv_pdf::text::blank) {
            errors.push("Ai model can't be blank");
        }
        match self.status.as_deref() {
            None => errors.extend([
                "Status can't be blank",
                "Status is not included in the list",
            ]),
            Some(status) if cv_pdf::text::blank(status) => {
                errors.extend([
                    "Status can't be blank",
                    "Status is not included in the list",
                ]);
            }
            Some(status) if !STATUSES.contains(&status) => {
                errors.push("Status is not included in the list");
            }
            Some(_) => {}
        }
        if self.tokens_used.is_some_and(|t| t < 0) {
            errors.push("Tokens used must be greater than or equal to 0");
        }
        errors
    }
}

/// What the `json` column stores: `ActiveRecord::Type::Json#serialize` is
/// `ActiveSupport::JSON::Encoding.encode_without_escape`, no HTML or U+2028/U+2029 escapes (floats
/// as serde_json spells them, rust/README.md Worker).
fn json_column(value: &Value) -> String {
    value.to_string()
}

/// The generation row by id, then `$tail`.
macro_rules! select_generation {
    ($tail:literal) => {
        concat!(
            "SELECT g.status, g.metadata::text AS metadata, g.job_description, g.ai_model, \
             g.tokens_used::bigint AS tokens_used, \
             EXISTS (SELECT 1 FROM users u WHERE u.id = g.user_id) AS user_exists \
             FROM cv_generations g WHERE g.id = $1",
            $tail
        )
    };
}

fn generation(row: &sqlx::postgres::PgRow) -> Result<Generation, Failure> {
    Ok(Generation {
        status: row.get("status"),
        metadata: json_object(row.get("metadata"))?,
        job_description: row.get("job_description"),
        ai_model: row.get("ai_model"),
        tokens_used: row.get("tokens_used"),
        user_exists: row.get("user_exists"),
    })
}

/// How a run ends before anything is stored.
enum Stop {
    /// Back to Rails, with why.
    Rails(String),
    /// Raised: handled as `handle_cv_generation_error` does.
    Raise(Failure),
}

impl From<Failure> for Stop {
    fn from(failure: Failure) -> Self {
        Self::Raise(failure)
    }
}

/// What a run reads besides its row: the worker's `Jobs`, or the front door's `regenerate`
/// (`Inline`), which runs the job in the request as the controller does.
struct Generator<'a> {
    db: &'a PgPool,
    root: &'a Path,
    ai: &'a AiModel,
    prompts: &'a GenerationPrompts,
    fonts: &'a Fonts,
}

/// A run up to the model call: the saved résumé, its snapshot and the PDF's data, the options,
/// the filename and the template, all checked before anything is written.
struct Prepared {
    saved: SavedResume,
    snapshot: Value,
    data: Data,
    temperature: f64,
    max_tokens: i64,
    filename: String,
    template: &'static str,
}

impl Generator<'_> {
    /// `perform` up to `call_azure_openai_api`: the résumé (blank id: `ArgumentError`; not the
    /// user's: `RecordNotFound`), `ResumeSnapshot` and what Rust must reproduce before the model
    /// is asked (anything else stays in Rails).
    async fn prepare(&self, args: &Args, found: &Generation) -> Result<Prepared, Stop> {
        if blank(Some(&args.resume_id)) {
            return Err(Failure::new("ArgumentError", "resume_id is required").into());
        }
        let Some(resume_id) = record_id(&args.resume_id) else {
            return Err(Stop::Rails("a resume_id Rust does not read".into()));
        };
        let Some(saved) = saved_resume(self.db, resume_id, Some(args.user_id)).await? else {
            return Err(Failure::new(
                "ActiveRecord::RecordNotFound",
                "Couldn't find Resume with [WHERE \"resumes\".\"id\" = $1 AND \"resumes\".\"user_id\" = $2]",
            )
            .into());
        };
        let (snapshot, mut data) = snapshot(&saved).map_err(Stop::Rails)?;
        let (Some(temperature), Some(max_tokens)) = (args.temperature(), args.max_tokens()) else {
            return Err(Stop::Rails(
                "a temperature or max_tokens Ruby cannot convert".into(),
            ));
        };
        let Some(filename) = pdf_filename(saved.resume.complete_name.as_deref()) else {
            return Err(Stop::Rails("a name parameterize transliterates".into()));
        };
        let template = match args.options.get("ats_template") {
            Some(value) if truthy(Some(value)) => value.clone(),
            _ => found
                .metadata
                .get("ats_template")
                .cloned()
                .unwrap_or(Value::Null),
        };
        let template = cv_pdf::template(template.as_str().unwrap_or("")).key;
        let errors = found.errors();
        if !errors.is_empty() {
            return Err(Stop::Rails(format!(
                "an invalid row: {}",
                errors.join(", ")
            )));
        }
        data.professional_summary = Some("Summary.".into());
        cv_pdf::render(self.fonts, template, &saved.resume, &data)
            .map_err(|why| Stop::Rails(format!("a PDF Rust does not draw: {}", why.0)))?;
        Ok(Prepared {
            saved,
            snapshot,
            data,
            temperature,
            max_tokens,
            filename,
            template,
        })
    }

    /// `perform` from `call_azure_openai_api` on: the model, the cancelled check, the PDF,
    /// `ResultPersister#record!` and `mark_completed` (`regenerate`: the row is completed already).
    async fn finish(
        &self,
        id: i64,
        job_description: &str,
        prepared: Prepared,
        regenerate: bool,
    ) -> Result<Outcome, Stop> {
        let Prepared {
            saved,
            snapshot,
            mut data,
            temperature,
            max_tokens,
            filename,
            template,
        } = prepared;
        // `call_azure_openai_api`.
        let user = user_prompt(job_description, &snapshot);
        let reply = self
            .ai
            .complete(
                &self.prompts.system,
                &user,
                temperature,
                max_tokens,
                Some(CHECK),
            )
            .await?;
        let Some(parsed) = parse(&reply)? else {
            return Err(Stop::Rails(
                "a reply the json gem may read otherwise".into(),
            ));
        };
        let summary = match parsed.summary {
            Value::Null => None,
            Value::String(summary) => Some(summary),
            _ => {
                return Err(Stop::Rails(
                    "a professional summary that is not a string".into(),
                ));
            }
        };
        let summary = self.english_summary(summary).await?;
        let cancelled: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM cv_generations WHERE id = $1 AND status = 'cancelled')",
        )
        .bind(id)
        .fetch_one(self.db)
        .await
        .map_err(Failure::pg)?;
        if cancelled {
            eprintln!("worker: CvGeneration {id} was cancelled; stopping");
            return Ok(Outcome::Done);
        }

        // `PdfRenderer#call`.
        data.professional_summary = summary.clone();
        let pdf = cv_pdf::render(self.fonts, template, &saved.resume, &data)
            .map_err(|why| Stop::Rails(format!("a summary Rust does not draw: {}", why.0)))?;
        write_pdf(self.root, &pdf)?;
        let mut pdf_metadata = Map::new();
        pdf_metadata.insert("ats_template".into(), Value::from(template));
        pdf_metadata.insert("pdf_generated".into(), Value::Bool(true));
        pdf_metadata.insert("pdf_filename".into(), Value::from(filename));
        pdf_metadata.insert("pdf_size".into(), Value::from(pdf.len()));
        pdf_metadata.insert("pdf_data".into(), Value::from(encode64(&pdf)));
        pdf_metadata.insert("pdf_version".into(), Value::from(PDF_VERSION));
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        pdf_metadata.insert("pdf_generated_at".into(), Value::from(now));

        // `ResultPersister#record!`.
        let summary_value = summary.map_or(Value::Null, Value::from);
        let generated = json!({
            "professional_summary": summary_value,
            "work_experiences": snapshot["work_experiences"],
            "skills": snapshot["skills"],
            "educations": snapshot["educations"],
            "certifications": snapshot["certifications"],
            "languages": snapshot["languages"],
        });
        let mut tx = self.db.begin().await.map_err(Failure::pg)?;
        let row = sqlx::query(select_generation!(" LIMIT 1 FOR UPDATE OF g"))
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(Failure::pg)?
            .ok_or_else(|| {
                Failure::new(
                    "ActiveRecord::RecordNotFound",
                    format!("Couldn't find CvGeneration with 'id'={id}"),
                )
            })?;
        let mut locked = generation(&row)?;
        if locked.status.as_deref() == Some("cancelled") {
            tx.commit().await.map_err(Failure::pg)?;
            eprintln!("worker: CvGeneration {id} was cancelled; stopping");
            return Ok(Outcome::Done);
        }
        locked.tokens_used = Some(parsed.tokens_used);
        let errors = locked.errors();
        if !errors.is_empty() {
            return Err(Failure::new(
                "ActiveRecord::RecordInvalid",
                format!("Validation failed: {}", errors.join(", ")),
            )
            .into());
        }
        let mut metadata = locked.metadata;
        metadata.retain(|key, _| !STALE_KEYS.contains(&key.as_str()));
        metadata.insert("generated_data".into(), generated);
        metadata.insert(
            "ats_optimization_notes".into(),
            Value::from(parsed.ats_notes),
        );
        metadata.insert(
            "generation_notes".into(),
            Value::from(parsed.generation_notes),
        );
        metadata.insert("raw_response".into(), Value::from(parsed.raw_response));
        metadata.extend(pdf_metadata);
        sqlx::query(
            "UPDATE cv_generations SET generated_content = $2, tokens_used = $3, \
             metadata = $4::json, updated_at = $5::timestamp WHERE id = $1",
        )
        .bind(id)
        .bind(summary_value.as_str())
        .bind(i32::try_from(parsed.tokens_used).unwrap_or(i32::MAX))
        .bind(json_column(&Value::Object(metadata)))
        .bind(timestamp(SystemTime::now()))
        .execute(&mut *tx)
        .await
        .map_err(Failure::pg)?;
        tx.commit().await.map_err(Failure::pg)?;

        // `mark_completed`: a regenerated row is completed already.
        if regenerate {
            eprintln!("worker: === CV GENERATION COMPLETED SUCCESSFULLY ===");
            return Ok(Outcome::Done);
        }
        let done = sqlx::query(
            "UPDATE cv_generations SET status = 'completed', updated_at = $2::timestamp \
             WHERE id = $1 AND status = 'processing'",
        )
        .bind(id)
        .bind(timestamp(SystemTime::now()))
        .execute(self.db)
        .await
        .map_err(Failure::pg)?
        .rows_affected();
        if done == 1 {
            eprintln!("worker: === CV GENERATION COMPLETED SUCCESSFULLY ===");
        } else {
            eprintln!("worker: CvGeneration {id} was cancelled; stopping");
        }
        Ok(Outcome::Done)
    }

    /// `EnglishSummary#call`: a summary Windows-1252 cannot hold, translated once.
    async fn english_summary(&self, summary: Option<String>) -> Result<Option<String>, Failure> {
        let Some(summary) = summary else {
            return Ok(None);
        };
        if cv_pdf::text::blank(&summary) || pdf_safe(&summary) {
            return Ok(Some(summary));
        }
        let reply = self
            .ai
            .complete(&self.prompts.english_summary, &summary, 0.2, 1000, None)
            .await?;
        let translated = ruby_strip(reply.content.as_deref().unwrap_or("")).to_string();
        if cv_pdf::text::blank(&translated) || !pdf_safe(&translated) {
            return Err(Failure::new(
                NOT_ENGLISH,
                "Professional summary is not in English",
            ));
        }
        Ok(Some(translated))
    }
}

/// `CvGenerationsController#regenerate` with a free use left runs `CvGeneratorJob#perform` in the
/// request (`regenerate_pdf`): the front door does the same with what the worker runs it with.
pub(crate) struct Inline {
    ai: AiModel,
    prompts: GenerationPrompts,
    fonts: Fonts,
    root: PathBuf,
}

/// A regenerate run checked up to the model call, before the controller claims the row.
pub(crate) enum InlineStart {
    Ready(Box<InlineRun>),
    /// `perform` raises before the model (a résumé that is not the user's): the controller
    /// rescues it after the claim and the charge, and shows the message.
    Raise(Failure),
    /// Rust does not reproduce this run: Rails answers, nothing written.
    Rails(String),
}

pub(crate) struct InlineRun {
    args: Args,
    prepared: Prepared,
}

/// How a regenerate run ended.
pub(crate) enum InlineEnd {
    Done,
    /// What `perform` raised (`handle_cv_generation_error` leaves a completed row alone): the
    /// controller's `rescue` shows `Failure.message` (`AiCircuit::OpenError`: the busy text).
    Raised(Failure),
    /// After the model answered, a reply Rust does not store as Ruby would: nothing written,
    /// Rails runs it again.
    Rails(String),
}

impl Inline {
    /// `Err` (the free-use regenerate stays in Rails) when Rust cannot run the job as Rails
    /// does: no Bedrock settings, no font.
    pub(crate) fn load(
        root: &Path,
        env: &impl Fn(&str) -> Option<String>,
        cache: PgPool,
    ) -> Result<Self, String> {
        Ok(Self {
            ai: AiModel::from_env(env, cache)?,
            prompts: GenerationPrompts::load()?,
            fonts: Fonts::load(root)?,
            root: root.to_path_buf(),
        })
    }

    fn generator<'a>(&'a self, db: &'a PgPool) -> Generator<'a> {
        Generator {
            db,
            root: &self.root,
            ai: &self.ai,
            prompts: &self.prompts,
            fonts: &self.fonts,
        }
    }

    /// `perform(@cv_generation.job_description, current_user.id, @cv_generation.resume_id,
    /// options)` up to the model call, for the user's completed generation `id`: `options` are
    /// the metadata's `OPTION_KEYS` but `overage_key` and `source`, with `cv_generation_id` and
    /// `regenerate`.
    pub(crate) async fn start(
        &self,
        db: &PgPool,
        id: i64,
        user_id: i64,
        resume_id: i64,
        metadata: &Map<String, Value>,
    ) -> Result<InlineStart, Failure> {
        let row = sqlx::query(select_generation!(" AND g.user_id = $2 LIMIT 1"))
            .bind(id)
            .bind(user_id)
            .fetch_optional(db)
            .await
            .map_err(Failure::pg)?;
        let Some(row) = row else {
            return Ok(InlineStart::Rails("the generation is gone".into()));
        };
        let found = generation(&row)?;
        if found.status.as_deref() != Some("completed") {
            return Ok(InlineStart::Rails("not a completed generation".into()));
        }
        let Some(job_description) = found.job_description.clone() else {
            return Ok(InlineStart::Rails("no job description".into()));
        };
        let mut options = Map::new();
        for key in OPTION_KEYS {
            if let Some(value) = metadata.get(*key)
                && *key != "overage_key"
                && *key != "source"
            {
                options.insert((*key).to_string(), value.clone());
            }
        }
        options.insert("cv_generation_id".into(), Value::from(id));
        options.insert("regenerate".into(), Value::Bool(true));
        let args = Args {
            job_description,
            user_id,
            resume_id: Value::from(resume_id),
            options,
            generation_id: id,
        };
        Ok(match self.generator(db).prepare(&args, &found).await {
            Ok(prepared) => InlineStart::Ready(Box::new(InlineRun { args, prepared })),
            Err(Stop::Rails(why)) => InlineStart::Rails(why),
            Err(Stop::Raise(failure)) => InlineStart::Raise(failure),
        })
    }

    /// The rest of `perform`, after the controller's claim and charge.
    pub(crate) async fn finish(&self, db: &PgPool, run: InlineRun) -> InlineEnd {
        let InlineRun { args, prepared } = run;
        eprintln!(
            "front door: === CV GENERATOR JOB STARTED === Job Description: {}",
            truncate(&args.job_description, 200)
        );
        let generator = self.generator(db);
        match generator
            .finish(args.generation_id, &args.job_description, prepared, true)
            .await
        {
            Ok(_) => InlineEnd::Done,
            Err(Stop::Rails(why)) => InlineEnd::Rails(why),
            Err(Stop::Raise(failure)) => {
                eprintln!(
                    "front door: === CV GENERATION FAILED === Error: {}",
                    failure.message
                );
                InlineEnd::Raised(failure)
            }
        }
    }
}

/// `CvGeneratorJob::OPTION_KEYS`.
const OPTION_KEYS: &[&str] = &[
    "complete_name",
    "email",
    "temperature",
    "max_tokens",
    "ats_template",
    "source",
    "overage_key",
];

impl Jobs {
    /// `CvGeneratorJob#perform(job_description, user_id, resume_id, options)`.
    pub(super) async fn generation(&self, arguments: &[Value]) -> Result<Outcome, Failure> {
        let Some(args) = Args::read(arguments) else {
            return Ok(Outcome::Rails("arguments Rust does not read".into()));
        };
        let (Ok(ai), Ok(prompts), Ok(fonts)) = (&self.ai, &self.generation_prompts, &self.fonts)
        else {
            return Ok(Outcome::Rails(
                "no Bedrock settings, prompts or fonts".into(),
            ));
        };
        eprintln!(
            "worker: === CV GENERATOR JOB STARTED === Job Description: {}",
            truncate(&args.job_description, 200)
        );
        let id = args.generation_id;
        let row = sqlx::query(select_generation!(" AND g.user_id = $2 LIMIT 1"))
            .bind(id)
            .bind(args.user_id)
            .fetch_optional(&self.db)
            .await
            .map_err(Failure::pg)?;
        let Some(row) = row else {
            eprintln!("worker: CvGeneration {id} not found; nothing to do");
            return Ok(Outcome::Done);
        };
        let found = generation(&row)?;
        // `runnable?`: a processing row, or a completed one to regenerate (the controller runs
        // those inline; a pushed one goes to Rails).
        match found.status.as_deref() {
            Some("processing") => {}
            Some("completed") if !blank(args.options.get("regenerate")) => {
                return Ok(Outcome::Rails("a regenerate run".into()));
            }
            status => {
                eprintln!(
                    "worker: CvGeneration {id} is {}; skipping",
                    status.unwrap_or("")
                );
                return Ok(Outcome::Done);
            }
        }
        let generator = Generator {
            db: &self.db,
            root: &self.root,
            ai,
            prompts,
            fonts,
        };
        let run = async {
            let prepared = generator.prepare(&args, &found).await?;
            generator
                .finish(id, &args.job_description, prepared, false)
                .await
        };
        match run.await {
            Ok(outcome) => Ok(outcome),
            Err(Stop::Rails(why)) => Ok(Outcome::Rails(why)),
            Err(Stop::Raise(failure)) => {
                eprintln!(
                    "worker: === CV GENERATION FAILED === Error: {}",
                    failure.message
                );
                self.generation_error(id, &failure).await?;
                Err(failure)
            }
        }
    }

    /// `handle_cv_generation_error`: a processing row is failed now for an error a retry can't
    /// fix, else keeps its status with the error noted.
    async fn generation_error(&self, id: i64, failure: &Failure) -> Result<(), Failure> {
        if NON_RETRYABLE.contains(&failure.class.as_str()) {
            self.generation_fail_processing(id, &failure.message)
                .await?;
            return Ok(());
        }
        let row = sqlx::query(select_generation!(" LIMIT 1"))
            .bind(id)
            .fetch_optional(&self.db)
            .await
            .map_err(Failure::pg)?;
        let Some(row) = row else { return Ok(()) };
        let found = generation(&row)?;
        if found.status.as_deref() != Some("processing") {
            return Ok(());
        }
        let mut metadata = found.metadata;
        metadata.insert("error".into(), Value::from(failure.message.as_str()));
        // No Ruby backtrace in Rust (rust/README.md Worker).
        metadata.insert("error_backtrace".into(), Value::Array(Vec::new()));
        sqlx::query(
            "UPDATE cv_generations SET metadata = $2::json, updated_at = $3::timestamp WHERE id = $1",
        )
        .bind(id)
        .bind(json_column(&Value::Object(metadata)))
        .bind(timestamp(SystemTime::now()))
        .execute(&self.db)
        .await
        .map_err(Failure::pg)?;
        Ok(())
    }

    /// `CvGeneration#fail_processing!(message)`: under the row lock, a processing row failed with
    /// the message merged into `metadata`, then `refund_overage` with that metadata.
    async fn generation_fail_processing(&self, id: i64, message: &str) -> Result<bool, Failure> {
        let mut tx = self.db.begin().await.map_err(Failure::pg)?;
        let row = sqlx::query(
            "SELECT status, metadata::text AS metadata, user_id FROM cv_generations \
             WHERE id = $1 LIMIT 1 FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(Failure::pg)?;
        let Some(row) = row else { return Ok(false) };
        let status: Option<String> = row.get("status");
        if status.as_deref() != Some("processing") {
            tx.commit().await.map_err(Failure::pg)?;
            return Ok(false);
        }
        let mut metadata = json_object(row.get("metadata"))?;
        metadata.insert("error".into(), Value::from(message));
        sqlx::query(
            "UPDATE cv_generations SET status = 'failed', metadata = $2::json, \
             updated_at = $3::timestamp WHERE id = $1",
        )
        .bind(id)
        .bind(json_column(&Value::Object(metadata.clone())))
        .bind(timestamp(SystemTime::now()))
        .execute(&mut *tx)
        .await
        .map_err(Failure::pg)?;
        tx.commit().await.map_err(Failure::pg)?;
        if let Some(key) = present(metadata.get("overage_key")) {
            let user_id: i64 = row.get("user_id");
            self.refund(user_id, "job_based_generation", &key).await?;
        }
        Ok(true)
    }

    /// `sidekiq_retries_exhausted`: the generation (by `cv_generation_id`, the user's) failed
    /// with the error's message, then `refund_overage(user_id, options)`.
    pub(super) async fn generation_exhausted(
        &self,
        arguments: &[Value],
        failure: &Failure,
    ) -> Result<(), Failure> {
        let Some(args) = Args::read(arguments) else {
            return Ok(());
        };
        let owned: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM cv_generations WHERE id = $1 AND user_id = $2 LIMIT 1",
        )
        .bind(args.generation_id)
        .bind(args.user_id)
        .fetch_optional(&self.db)
        .await
        .map_err(Failure::pg)?;
        if owned.is_some() {
            self.generation_fail_processing(args.generation_id, &failure.message)
                .await?;
        }
        if let Some(key) = present(args.options.get("overage_key")) {
            self.refund(args.user_id, "job_based_generation", &key)
                .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    fn read(path: &str) -> String {
        std::fs::read_to_string(root().join(path)).unwrap()
    }

    /// The Ruby files as they were ported: a change names the file to check the port against.
    #[test]
    fn sources_are_as_ported() {
        unchanged(&root(), SOURCES).unwrap();
    }

    #[test]
    fn reads_the_prompts() {
        let prompts = GenerationPrompts::load().unwrap();
        assert_eq!(
            prompts.system,
            read("test/fixtures/files/cv_generator/system_prompt.txt")
        );
        assert_eq!(
            prompts.english_summary,
            "You translate CV professional summaries into clear, professional English.\n\
             Return only the translated summary as plain text: no quotes, no JSON, no notes.\n"
        );
    }

    /// The user prompt as test/fixtures/files/cv_generator pins it for Rails.
    #[test]
    fn builds_the_user_prompt_as_ruby() {
        let snapshot: Value = serde_json::from_str(&read(
            "test/fixtures/files/cv_generator/snapshot_complete_resume.json",
        ))
        .unwrap();
        let expected = read("test/fixtures/files/cv_generator/user_prompt_existing.txt");
        let description = expected
            .split("JOB DESCRIPTION:\n\"")
            .nth(1)
            .unwrap()
            .split("\"\n")
            .next()
            .unwrap();
        assert_eq!(user_prompt(description, &snapshot), expected);
    }

    #[test]
    fn parses_json_as_the_json_gem() {
        assert_eq!(
            ruby_json("{\"a\":1 /* c */}"),
            RubyJson::Parsed(json!({"a": 1}))
        );
        assert_eq!(
            ruby_json("{\"a\":\"//x\"} // tail"),
            RubyJson::Parsed(json!({"a": "//x"}))
        );
        assert_eq!(
            ruby_json("{\"a\":\"\\\"/*\"}"),
            RubyJson::Parsed(json!({"a": "\"/*"}))
        );
        assert_eq!(ruby_json("{\"a\":1 /* c"), RubyJson::Invalid);
        assert_eq!(ruby_json("{\"a\":1,}"), RubyJson::Invalid);
        assert_eq!(ruby_json("\"s\""), RubyJson::Parsed(json!("s")));
        assert_eq!(ruby_json(""), RubyJson::Invalid);
        assert_eq!(ruby_json("1e400"), RubyJson::Unsure);
        let deep = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
        assert!(matches!(ruby_json(&deep(100)), RubyJson::Parsed(_)));
        assert_eq!(ruby_json(&deep(101)), RubyJson::Invalid);
    }

    #[test]
    fn reads_replies_as_the_response_parser() {
        let reply = |text: &str| Reply {
            content: Some(text.into()),
            input_tokens: Some(100),
            output_tokens: Some(50),
        };
        let parsed = parse(&reply(
            "Sure:\n```json\n{\"professional_summary\": \"Lead.\"}\n```",
        ))
        .unwrap()
        .unwrap();
        assert_eq!(parsed.summary, json!("Lead."));
        assert_eq!(parsed.raw_response, "{\"professional_summary\": \"Lead.\"}");
        assert_eq!(parsed.tokens_used, 150);
        let parsed = parse(&reply("  Not JSON. ")).unwrap().unwrap();
        assert_eq!(parsed.summary, json!("  Not JSON. "));
        assert_eq!(parsed.ats_notes, "Response was not in expected JSON format");
        assert_eq!(parse(&reply("[1]")).unwrap_err().class, "TypeError");
        assert_eq!(
            parse(&reply("\"a professional_summary\""))
                .unwrap()
                .unwrap()
                .summary,
            json!("professional_summary")
        );
        assert!(
            parse(&Reply {
                content: None,
                input_tokens: None,
                output_tokens: None
            })
            .is_err()
        );
    }

    #[test]
    fn spells_filenames_as_parameterize() {
        assert_eq!(
            pdf_filename(Some("Sara Al-Ahmad_x  !")).unwrap(),
            "sara-al-ahmad_x_resume.pdf"
        );
        assert_eq!(pdf_filename(Some("سارة")).unwrap(), "resume.pdf");
        assert_eq!(pdf_filename(None).unwrap(), "resume.pdf");
        assert_eq!(pdf_filename(Some("-a--b-")).unwrap(), "a-b_resume.pdf");
        assert_eq!(pdf_filename(Some("Sara سارة")).unwrap(), "sara_resume.pdf");
        assert!(pdf_filename(Some("José")).is_none());
    }

    #[test]
    fn knows_windows_1252() {
        assert!(pdf_safe("Lead – “quoted” € 100 ÿ"));
        assert!(!pdf_safe("مرحبا"));
        assert!(!pdf_safe("\u{81}"));
        assert!(!pdf_safe("Ł"));
    }

    #[test]
    fn encodes_base64_as_ruby() {
        assert_eq!(encode64(b""), "");
        assert_eq!(encode64(b"abc"), "YWJj\n");
        let long = encode64(&[0u8; 60]);
        assert_eq!(long.lines().next().unwrap().len(), 60);
        assert!(long.ends_with('\n'));
        assert_eq!(long.matches('\n').count(), 2);
    }
}
