//! `CvBuilderPdfJob` (packs/resume_builder/app/jobs/cv_builder_pdf_job.rb), as Sidekiq runs it.
//! Rails calls it inline (`Api::TranslationsController#export_pdf`) and nothing enqueues it today;
//! a job that does reach Sidekiq returns a hash nobody reads, so what it leaves is its writes:
//!
//! - `perform(options)`: the résumé by `options["resume_id"]`, which must belong to
//!   `options["user_id"]` (otherwise "Resume not found", logged: the job rescues every error and
//!   never retries); no id and no `resume_params` is "No resume ID or parameters provided".
//! - `generate_pdf`: `ProfessionalSummaryText.normalize(professional_summary_english.presence ||
//!   professional_summary)`, written back with `update_column` when present; then the data
//!   (`skill_names.join(", ")`: a résumé whose skill has none fails here, after the write, as in
//!   Rails) and `AtsTemplatePdfService.generate_pdf` (`crate::cv_pdf`), the PDF written to
//!   `tmp/pdfs/generated` under a new UUID as Prawn writes it.
//!
//! It fails terminally (`Outcome::Rails`, before anything is written) for `resume_params` (an
//! unsaved résumé), ids and options Rust does not read as Ruby does, and text the PDF port does not
//! draw as Prawn. The job has no row, no status and no charge (the export's PDF is drawn inline by
//! `units::export_pdf`, which answers its own errors), so its `retries_exhausted` only logs, as
//! its `rescue` does, and the sweeper has nothing of it to sweep.

use serde_json::{Map, Value};

use super::generation::{SavedResume, saved_resume, write_pdf};
use super::imports::{blank, record_id};
use super::jobs::Jobs;
use super::{Failure, Outcome};
use crate::cv_pdf::templates::{Education, Skill};
use crate::cv_pdf::text::{normalize_summary, presence};
use crate::cv_pdf::{self, Data};

/// What the job does once it has its options.
enum Plan {
    /// Rescued and logged: nothing written.
    Error(String),
    Render {
        resume_id: i64,
        user_id: Option<i64>,
        template: Value,
    },
}

/// `fetch_or_create_resume`'s choice; `None` for options Rust does not read as Ruby does.
fn plan(options: &Map<String, Value>) -> Option<Plan> {
    let template = options.get("template").cloned().unwrap_or(Value::Null);
    let resume_id = options.get("resume_id");
    if !blank(resume_id) {
        let resume_id = record_id(resume_id?)?;
        // `resume&.user_id == user_id`: an Integer column against the JSON value.
        let user_id = match options.get("user_id") {
            Some(Value::Number(n)) if n.is_i64() => n.as_i64(),
            None | Some(Value::Null) => None,
            // A float, a string, anything else: Ruby's `==` with an Integer, left to Rails.
            Some(_) => return None,
        };
        return Some(Plan::Render {
            resume_id,
            user_id,
            template,
        });
    }
    if !blank(options.get("resume_params")) {
        return None;
    }
    Some(Plan::Error("No resume ID or parameters provided".into()))
}

/// `s.skill_names.join(", ")` of a decoded value: `Ok(None)` when Ruby raises (`join` on
/// something that is not an Array), `Err` for elements Rust does not join as Ruby.
fn joined(names: &Result<Value, String>) -> Result<Option<String>, String> {
    match names.as_ref().map_err(Clone::clone)? {
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::String(s) => Ok(s.clone()),
                Value::Null => Ok(String::new()),
                _ => Err("skill_names Rust does not join as Ruby".to_string()),
            })
            .collect::<Result<Vec<_>, _>>()
            .map(|names| Some(names.join(", "))),
        _ => Ok(None),
    }
}

/// What `generate_pdf` makes of a saved résumé, decided before anything is written: shared by
/// the job and the front door's `export_pdf` (`units::export_pdf`).
pub(crate) enum Built {
    /// What Rails raised on (a PDF past `cv_pdf`'s text bound, Prawn's `CannotFit`): the job
    /// fails terminally, `export_pdf` answers its error JSON.
    Undrawn(String),
    /// `summary_to_use` (written back when present) and the PDF; `None` when
    /// `skill_names.join` raises, after that write, as in Rails.
    Drawn {
        summary: Option<String>,
        pdf: Option<Vec<u8>>,
    },
}

/// `generate_pdf(resume, template)` up to the drawing: the summary, the data and
/// `AtsTemplatePdfService.generate_pdf`'s pages (`crate::cv_pdf`), with no write.
pub(crate) fn build(fonts: &cv_pdf::Fonts, saved: &SavedResume, template: &str) -> Built {
    let resume = &saved.resume;
    let summary = presence(resume.professional_summary_english.as_deref())
        .or(resume.professional_summary.as_deref());
    let summary = match normalize_summary(summary) {
        Ok(summary) => summary,
        Err(why) => return Built::Undrawn(why.0),
    };
    let mut skills = Vec::new();
    let mut join_error = false;
    for skill in &saved.skills {
        match joined(&skill.skill_names) {
            Err(why) => return Built::Undrawn(why),
            Ok(None) => {
                join_error = true;
                break;
            }
            Ok(Some(details)) => skills.push(Skill {
                category: skill.category.clone(),
                details: Some(details),
            }),
        }
    }
    let data = Data {
        professional_summary: summary.clone(),
        educations: saved
            .educations
            .iter()
            .map(|e| Education {
                degree: e.degree.clone(),
                institution: e.institution.clone(),
                start_date: e.start_date.clone(),
                end_date: if e.is_current == Some(true) {
                    Some("Present".into())
                } else {
                    e.end_date.clone()
                },
            })
            .collect(),
        skills,
        certifications: saved.certifications.clone(),
        languages: saved.languages.clone(),
    };
    let key = cv_pdf::template(template).key;
    let pdf = if join_error {
        None
    } else {
        match cv_pdf::render(fonts, key, resume, &data) {
            Ok(pdf) => Some(pdf),
            Err(why) => return Built::Undrawn(format!("a PDF Rust does not draw: {}", why.0)),
        }
    };
    Built::Drawn { summary, pdf }
}

impl Jobs {
    /// `CvBuilderPdfJob#perform(options)`.
    pub(super) async fn builder_pdf(&self, arguments: &[Value]) -> Result<Outcome, Failure> {
        let [Value::Object(options)] = arguments else {
            return Ok(Outcome::Rails("arguments Rust does not read".into()));
        };
        let Ok(fonts) = &self.fonts else {
            return Ok(Outcome::Rails("no fonts".into()));
        };
        let Some(plan) = plan(options) else {
            return Ok(Outcome::Rails("options Rust does not read".into()));
        };
        eprintln!("worker: === CV BUILDER PDF JOB STARTED ===");
        let (resume_id, user_id, template) = match plan {
            Plan::Error(message) => return Ok(error(&message)),
            Plan::Render {
                resume_id,
                user_id,
                template,
            } => (resume_id, user_id, template),
        };
        let Some(saved) = saved_resume(&self.db, resume_id, None).await? else {
            return Ok(error("Resume not found"));
        };
        if saved.user_id != user_id {
            return Ok(error("Resume not found"));
        }
        if saved.user_id.is_none() {
            return Ok(Outcome::Rails("a résumé without a user".into()));
        }
        let key = template.as_str().unwrap_or("");
        let (summary, pdf) = match build(fonts, &saved, key) {
            Built::Undrawn(why) => return Ok(Outcome::Rails(why)),
            Built::Drawn { summary, pdf } => (summary, pdf),
        };
        // `update_column(:professional_summary_english, summary_to_use)`: no validations, no
        // `updated_at`.
        if let Some(summary) = summary.as_deref().filter(|s| !cv_pdf::text::blank(s)) {
            sqlx::query("UPDATE resumes SET professional_summary_english = $2 WHERE id = $1")
                .bind(resume_id)
                .bind(summary)
                .execute(&self.db)
                .await
                .map_err(Failure::pg)?;
        }
        let Some(pdf) = pdf else {
            return Ok(error(
                "undefined method `join' for a skill without skill_names",
            ));
        };
        match write_pdf(&self.root, &pdf) {
            Ok(path) => {
                eprintln!(
                    "worker: PDF generated at {}\nworker: === CV BUILDER PDF JOB COMPLETED ===",
                    path.display()
                );
                Ok(Outcome::Done)
            }
            Err(failure) => Ok(error(&failure.message)),
        }
    }
}

/// The job could not run (or died): there is no row to fail and nothing was charged, so it is
/// logged as the job's `rescue` logs it.
pub(super) fn builder_pdf_exhausted(failure: &Failure) {
    error(&format!("{}: {}", failure.class, failure.message));
}

/// `rescue => e`: logged, `{ status: "error", message: }` returned, nothing raised.
fn error(message: &str) -> Outcome {
    eprintln!("worker: Error in CV Builder PDF Job: {message}");
    Outcome::Done
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn options(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn plans_as_fetch_or_create_resume() {
        assert!(matches!(
            plan(&options(
                json!({"resume_id": 3, "user_id": 4, "template": "x"})
            )),
            Some(Plan::Render {
                resume_id: 3,
                user_id: Some(4),
                ..
            })
        ));
        assert!(matches!(
            plan(&options(json!({"resume_id": "", "user_id": 4}))),
            Some(Plan::Error(_))
        ));
        assert!(plan(&options(json!({"resume_params": {"a": 1}}))).is_none());
        assert!(plan(&options(json!({"resume_id": 3, "user_id": "4"}))).is_none());
        assert!(plan(&options(json!({"resume_id": "3x"}))).is_none());
    }

    #[test]
    fn joins_skill_names_as_ruby() {
        assert_eq!(
            joined(&Ok(json!(["a", null, "b"]))).unwrap().as_deref(),
            Some("a, , b")
        );
        assert_eq!(joined(&Ok(Value::Null)).unwrap(), None);
        assert_eq!(joined(&Ok(json!("a"))).unwrap(), None);
        assert!(joined(&Ok(json!([1]))).is_err());
    }
}
