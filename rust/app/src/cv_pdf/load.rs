//! A saved résumé read as `ResumePdfService.generate_pdf` reads it: the résumé's columns, its
//! associations in the order Active Record loads them (the same `WHERE resume_id = $1` with no
//! `ORDER BY`), and the `data` hash the service builds from them.

use serde_json::Value as Json;
use sqlx::PgPool;
use sqlx::Row;

use super::prawn::Unsupported;
use super::templates::{Certification, Data, Education, Experience, Language, Resume, Skill};

/// The résumé row besides what the renderers read: what `generate_pdf` decides with.
#[derive(Clone, Debug)]
pub struct Saved {
    pub resume: Resume,
    pub data: Data,
    pub title: Option<String>,
    /// `draft_data.present?` (the preview syncs such a draft first).
    pub has_draft_data: bool,
}

#[derive(Debug)]
pub enum LoadError {
    /// No such résumé of this user: `RecordNotFound`.
    NotFound,
    /// Something Rust does not read as Rails does: Rails answers.
    Unsupported(Unsupported),
    Database(sqlx::Error),
}

impl From<sqlx::Error> for LoadError {
    fn from(why: sqlx::Error) -> Self {
        Self::Database(why)
    }
}

impl From<Unsupported> for LoadError {
    fn from(why: Unsupported) -> Self {
        Self::Unsupported(why)
    }
}

fn unsupported(why: impl Into<String>) -> LoadError {
    LoadError::Unsupported(Unsupported(why.into()))
}

/// `current_user.resumes.find(id)` and everything the PDF reads from it.
pub async fn saved_resume(pool: &PgPool, user_id: i64, id: i64) -> Result<Saved, LoadError> {
    let row = sqlx::query(
        "SELECT complete_name, email, phone_number, city, country, professional_summary, \
         professional_summary_english, title, draft_data::text AS draft_data \
         FROM resumes WHERE resumes.user_id = $1 AND resumes.id = $2 LIMIT 1",
    )
    .bind(user_id)
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or(LoadError::NotFound)?;
    let text = |name: &str| row.try_get::<Option<String>, _>(name);
    let draft: Option<String> = text("draft_data")?;
    let draft = match draft.as_deref() {
        None => Json::Null,
        Some(raw) => {
            serde_json::from_str(raw).map_err(|e| unsupported(format!("draft_data: {e}")))?
        }
    };

    let experiences = sqlx::query(
        "SELECT job_title, company, start_date, end_date, is_current, responsibilities \
         FROM work_experiences WHERE work_experiences.resume_id = $1",
    )
    .bind(id)
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|row| {
        Ok(Experience {
            job_title: row.try_get("job_title")?,
            company: row.try_get("company")?,
            start_date: row.try_get("start_date")?,
            end_date: row.try_get("end_date")?,
            is_current: row.try_get("is_current")?,
            responsibilities: row.try_get("responsibilities")?,
        })
    })
    .collect::<Result<Vec<_>, sqlx::Error>>()?;

    let skills = sqlx::query(
        "SELECT name, level, category, skill_names FROM skills WHERE skills.resume_id = $1",
    )
    .bind(id)
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|row| {
        let name: Option<String> = row.try_get("name")?;
        let level: Option<String> = row.try_get("level")?;
        let skill_names: Option<String> = row.try_get("skill_names")?;
        Ok(Skill {
            category: row.try_get("category")?,
            details: Some(skill_details(
                name.as_deref(),
                level.as_deref(),
                skill_names.as_deref(),
            )?),
        })
    })
    .collect::<Result<Vec<_>, LoadError>>()?;

    let mut educations = sqlx::query(
        "SELECT degree, institution, start_date, end_date FROM educations \
         WHERE educations.resume_id = $1",
    )
    .bind(id)
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|row| {
        Ok(Education {
            degree: row.try_get("degree")?,
            institution: row.try_get("institution")?,
            start_date: row.try_get("start_date")?,
            end_date: row.try_get("end_date")?,
        })
    })
    .collect::<Result<Vec<_>, sqlx::Error>>()?;
    if educations.is_empty() {
        educations = draft_educations(&draft)?;
    }

    let certifications = sqlx::query(
        "SELECT name, organization, date FROM certifications \
         WHERE certifications.resume_id = $1",
    )
    .bind(id)
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|row| {
        Ok(Certification {
            name: row.try_get("name")?,
            organization: row.try_get("organization")?,
            date: row.try_get("date")?,
        })
    })
    .collect::<Result<Vec<_>, sqlx::Error>>()?;

    let languages =
        sqlx::query("SELECT language, proficiency FROM languages WHERE languages.resume_id = $1")
            .bind(id)
            .fetch_all(pool)
            .await?
            .into_iter()
            .map(|row| {
                Ok(Language {
                    language: row.try_get("language")?,
                    proficiency: row.try_get("proficiency")?,
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()?;

    let professional_summary: Option<String> = text("professional_summary")?;
    Ok(Saved {
        has_draft_data: present_json(&draft),
        title: text("title")?,
        data: Data {
            professional_summary: professional_summary.clone(),
            educations,
            skills,
            certifications,
            languages,
        },
        resume: Resume {
            complete_name: text("complete_name")?,
            email: text("email")?,
            phone_number: text("phone_number")?,
            city: text("city")?,
            country: text("country")?,
            professional_summary,
            professional_summary_english: text("professional_summary_english")?,
            work_experiences: experiences,
        },
    })
}

/// `present?` of a decoded JSON value.
fn present_json(value: &Json) -> bool {
    match value {
        Json::Null | Json::Bool(false) => false,
        Json::String(text) => !super::text::blank(text),
        Json::Array(items) => !items.is_empty(),
        Json::Object(fields) => !fields.is_empty(),
        _ => true,
    }
}

/// A skill's details: `Array(skill_names).join(", ")` when present, else `display_name`
/// (`"#{name} (#{level})"`). `skill_names` is JSON text (`serialize coder: JSON`, blank is nil).
fn skill_details(
    name: Option<&str>,
    level: Option<&str>,
    skill_names: Option<&str>,
) -> Result<String, LoadError> {
    let names = match skill_names.filter(|raw| !super::text::blank(raw)) {
        None => Json::Null,
        // Text the json gem refuses raises in Rails; either way Rails answers.
        Some(raw) => {
            serde_json::from_str(raw).map_err(|e| unsupported(format!("skill_names: {e}")))?
        }
    };
    if !present_json(&names) {
        return Ok(format!("{} ({})", name.unwrap_or(""), level.unwrap_or("")));
    }
    fn join(value: &Json, out: &mut Vec<String>) -> Result<(), LoadError> {
        match value {
            Json::String(text) => out.push(text.clone()),
            Json::Null => out.push(String::new()),
            Json::Bool(flag) => out.push(flag.to_string()),
            Json::Number(n) if n.is_i64() || n.is_u64() => out.push(n.to_string()),
            Json::Array(items) => {
                for item in items {
                    join(item, out)?;
                }
            }
            _ => return Err(unsupported("skill_names Rust does not print as Ruby")),
        }
        Ok(())
    }
    let mut parts = Vec::new();
    join(&names, &mut parts)?;
    Ok(parts.join(", "))
}

/// The educations ResumePdfService falls back on when the résumé has none: the draft's
/// `education` list, each entry's keys as the builder may name them. `Array(raw_edu)` of anything
/// but a list: one entry for a string (the builder saves its lists as JSON text), number or
/// `true`, one per pair for an object (`Hash#to_a`); none of them a Hash, so each is empty.
fn draft_educations(draft: &Json) -> Result<Vec<Education>, LoadError> {
    let list = match draft {
        Json::Null => return Ok(Vec::new()),
        Json::Object(fields) => match fields.get("education") {
            None | Some(Json::Null) | Some(Json::Bool(false)) => return Ok(Vec::new()),
            Some(Json::Array(items)) => items,
            Some(Json::Object(pairs)) => return Ok(vec![Education::default(); pairs.len()]),
            Some(Json::String(_) | Json::Number(_) | Json::Bool(true)) => {
                return Ok(vec![Education::default()]);
            }
        },
        _ => return Err(unsupported("draft_data that is not an object")),
    };
    list.iter()
        .map(|entry| {
            let Json::Object(h) = entry else {
                return Ok(Education::default());
            };
            // `h[a] || h[b] || ...`: nil and false fall through, anything else is taken.
            let pick = |keys: &[&str]| -> Result<Option<String>, LoadError> {
                for key in keys {
                    match h.get(*key) {
                        None | Some(Json::Null) | Some(Json::Bool(false)) => continue,
                        Some(Json::String(text)) => return Ok(Some(text.clone())),
                        Some(_) => {
                            return Err(unsupported("a draft education value that is not text"));
                        }
                    }
                }
                Ok(None)
            };
            Ok(Education {
                degree: pick(&["degree", "qualification"])?,
                institution: pick(&["institution", "school", "university"])?,
                start_date: pick(&["start_date", "from"])?,
                end_date: pick(&["end_date", "to"])?,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_draft_education_as_array_does() {
        let count = |education: Json| {
            draft_educations(&serde_json::json!({ "education": education }))
                .map(|list| list.len())
                .ok()
        };
        // The builder's autosave stores the list as JSON text: `Array(text)` is one entry.
        assert_eq!(count(Json::String("[{\"degree\":\"\"}]".into())), Some(1));
        assert_eq!(count(Json::String(String::new())), Some(1));
        assert_eq!(count(serde_json::json!(3)), Some(1));
        assert_eq!(count(Json::Bool(true)), Some(1));
        assert_eq!(count(Json::Bool(false)), Some(0));
        assert_eq!(count(serde_json::json!({"a": 1, "b": 2})), Some(2));
        assert_eq!(count(serde_json::json!([{"degree": "BSc"}, "x"])), Some(2));
        let entry = draft_educations(&serde_json::json!({"education": "[]"})).ok();
        assert!(entry.is_some_and(|list| list[0].degree.is_none()));
    }

    #[test]
    fn prints_skill_names_as_ruby() {
        assert_eq!(
            skill_details(None, None, Some("[\"Ruby\", \"Rails\"]")).unwrap(),
            "Ruby, Rails"
        );
        assert_eq!(
            skill_details(Some("Go"), Some("expert"), Some("[]")).unwrap(),
            "Go (expert)"
        );
        assert_eq!(skill_details(Some("Go"), None, None).unwrap(), "Go ()");
        assert_eq!(
            skill_details(None, None, Some("[[\"a\", null], 3]")).unwrap(),
            "a, , 3"
        );
        assert!(skill_details(None, None, Some("[1.5]")).is_err());
    }
}
