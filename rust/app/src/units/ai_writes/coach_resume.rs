//! `ResumeBuilder::PublicApi.create_from_draft(user, draft)` for the coach's `send_to_seera`,
//! inside the caller's transaction: the résumé created as a draft (`create!`, with `Resume`'s
//! validations), `ResumeDraftSync.sync!` (the header picked, every section row created with its
//! model's validations, `skip_validations_for_pdf` on), then `update!(is_draft: false)`.
//!
//! [`create`] answers the résumé's id, `Made::Invalid` where Rails raises `RecordInvalid` (its 422
//! page; nothing is written), or `Made::Rails` for a draft Rust does not read as Ruby would (a
//! value that is not text where Active Record would cast it, a list item that is not text,
//! responsibilities Rust cannot print as `Array#to_s` does): Rails then answers.

use serde_json::{Map, Value as Json};

use crate::units::html::views::ruby_strip;
use crate::units::resume_items::has_year_month;
use crate::units::resume_update::{self, Cell, NewRow};
use crate::units::writes::{self, Stamp, blank};

/// `RecordInvalid`: a validation refused a row.
#[derive(Debug, PartialEq, Eq)]
pub struct Invalid;

/// What `create` did.
#[derive(Debug, PartialEq, Eq)]
pub enum Made {
    /// The résumé's id.
    Resume(i64),
    /// `RecordInvalid` (nothing written).
    Invalid,
    /// A draft Rust does not read as Ruby would (nothing written).
    Rails,
}

/// The sections in `sync!`'s order: the draft's key, `resume_update::NESTED`'s index, the keys
/// `meaningful_entry?` requires.
const SECTIONS: [(&str, usize, &[&str]); 5] = [
    (
        "work_experience",
        0,
        &["job_title", "company", "start_date"],
    ),
    ("education", 2, &["degree", "institution", "start_date"]),
    ("skills", 1, &[]),
    ("certifications", 3, &["name", "organization"]),
    ("languages", 4, &["language", "proficiency"]),
];

const HEADER: [&str; 5] = ["complete_name", "email", "phone_number", "city", "country"];

/// Text or nil, as a `string`/`text` column takes it without a cast Rust would have to copy.
fn text(value: Option<&Json>) -> Result<Option<String>, ()> {
    match value {
        None | Some(Json::Null) => Ok(None),
        Some(Json::String(text)) if !text.contains('\0') => Ok(Some(text.clone())),
        Some(_) => Err(()),
    }
}

/// `to_s.strip.present?`.
fn strip_present(value: Option<&str>) -> bool {
    !blank(Some(ruby_strip(value.unwrap_or_default())))
}

/// The résumé made from `draft` for `user_id`: its id, or what Rails would answer.
pub async fn create(
    tx: &mut sqlx::PgConnection,
    user_id: i64,
    draft: &Map<String, Json>,
    now: Stamp,
) -> Result<Made, sqlx::Error> {
    let plan = match plan(draft, &now.iso8601(0)[..7]) {
        Ok(Ok(plan)) => plan,
        Ok(Err(Invalid)) => return Ok(Made::Invalid),
        Err(()) => return Ok(Made::Rails),
    };
    let stamp = now.column();
    // `user.resumes.create!(header.merge(is_draft: true, source: "coach"))`.
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO \"resumes\" (\"user_id\", \"complete_name\", \"email\", \"phone_number\", \
         \"city\", \"country\", \"is_draft\", \"source\", \"created_at\", \"updated_at\") \
         VALUES ($1, $2, $3, $4, $5, $6, TRUE, 'coach', $7::timestamp, $7::timestamp) \
         RETURNING \"id\"",
    )
    .bind(user_id)
    .bind(&plan.created[0])
    .bind(&plan.created[1])
    .bind(&plan.created[2])
    .bind(&plan.created[3])
    .bind(&plan.created[4])
    .bind(&stamp)
    .fetch_one(&mut *tx)
    .await?;
    // `sync!`'s `save!(validate: false)`, then `update!(is_draft: false)`: one write with both.
    sqlx::query(
        "UPDATE \"resumes\" SET \"complete_name\" = $2, \"email\" = $3, \"phone_number\" = $4, \
         \"city\" = $5, \"country\" = $6, \"professional_summary\" = $7, \
         \"professional_summary_english\" = $8, \"is_draft\" = FALSE, \
         \"updated_at\" = $9::timestamp WHERE \"resumes\".\"id\" = $1",
    )
    .bind(id)
    .bind(&plan.synced[0])
    .bind(&plan.synced[1])
    .bind(&plan.synced[2])
    .bind(&plan.synced[3])
    .bind(&plan.synced[4])
    .bind(&plan.synced[5])
    .bind(&plan.synced[6])
    .bind(&stamp)
    .execute(&mut *tx)
    .await?;
    for row in &plan.rows {
        resume_update::insert_row(tx, id, row, now)
            .await
            .map_err(sqlx::Error::Protocol)?;
    }
    Ok(Made::Resume(id))
}

/// `PublicApi.list(user).find { |r| r["id"].to_s == id }` and `PublicApi.read(user, id)`: the
/// title the picker prints (`title.presence || complete_name`) and the résumé in the draft's flat
/// shape. `Ok(None)`: not one of the user's (`RecordNotFound`). `Ok(Some(Err(())))`: a value Rust
/// does not read as Ruby would (Rails answers).
pub async fn read(
    pool: &sqlx::PgPool,
    user_id: i64,
    id: i64,
) -> Result<Option<Result<(Option<String>, Json), ()>>, sqlx::Error> {
    let row: Option<(Option<String>, String)> = sqlx::query_as(
        "SELECT \"title\", json_build_object('complete_name', \"complete_name\", 'email', \"email\", \
         'phone_number', \"phone_number\", 'city', \"city\", 'country', \"country\", \
         'professional_summary', \"professional_summary\", \
         'professional_summary_english', \"professional_summary_english\")::text \
         FROM \"resumes\" WHERE \"resumes\".\"user_id\" = $1 AND \"resumes\".\"id\" = $2 LIMIT 1",
    )
    .bind(user_id)
    .bind(id)
    .fetch_optional(pool)
    .await?;
    let Some((title, raw)) = row else {
        return Ok(None);
    };
    let Ok(Json::Object(mut raw)) = serde_json::from_str::<Json>(&raw) else {
        return Ok(Some(Err(())));
    };
    let present = |text: &Option<String>| text.clone().filter(|t| !blank(Some(t)));
    let name = match raw.get("complete_name") {
        Some(Json::String(name)) => Some(name.clone()),
        _ => None,
    };
    let title = present(&title).or(name);
    let sections: [(&str, &str); 5] = [
        (
            "work_experience",
            "SELECT json_build_object('job_title', \"job_title\", 'company', \"company\", \
             'start_date', \"start_date\", 'end_date', \"end_date\", 'is_current', \"is_current\", \
             'responsibilities', \"responsibilities\")::text FROM \"work_experiences\" \
             WHERE \"resume_id\" = $1 ORDER BY \"id\"",
        ),
        (
            "education",
            "SELECT json_build_object('degree', \"degree\", 'institution', \"institution\", \
             'start_date', \"start_date\", 'end_date', \"end_date\", 'gpa', \"gpa\", \
             'is_current', \"is_current\")::text FROM \"educations\" WHERE \"resume_id\" = $1 ORDER BY \"id\"",
        ),
        (
            "skills",
            "SELECT json_build_object('category', \"category\", 'skill_names', \"skill_names\")::text \
             FROM \"skills\" WHERE \"resume_id\" = $1 ORDER BY \"id\"",
        ),
        (
            "certifications",
            "SELECT json_build_object('name', \"name\", 'organization', \"organization\", \
             'date', \"date\")::text FROM \"certifications\" WHERE \"resume_id\" = $1 ORDER BY \"id\"",
        ),
        (
            "languages",
            "SELECT json_build_object('language', \"language\", 'proficiency', \"proficiency\")::text \
             FROM \"languages\" WHERE \"resume_id\" = $1 ORDER BY \"id\"",
        ),
    ];
    for (key, sql) in sections {
        let rows: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .fetch_all(pool)
            .await?;
        let mut entries = Vec::with_capacity(rows.len());
        for row in rows {
            let Ok(mut row) = serde_json::from_str::<Json>(&row) else {
                return Ok(Some(Err(())));
            };
            let Some(fields) = row.as_object_mut() else {
                return Ok(Some(Err(())));
            };
            if key == "work_experience" {
                let parsed = match fields.get("responsibilities") {
                    Some(Json::String(raw)) => parse_responsibilities(raw),
                    // `Array(nil)`.
                    _ => Some(Json::Array(Vec::new())),
                };
                let Some(parsed) = parsed else {
                    return Ok(Some(Err(())));
                };
                fields.insert("responsibilities".into(), parsed);
            }
            if key == "skills" {
                // `Array(s.skill_names)`: the JSON coder's list, `[]` for none.
                let names = match fields.get("skill_names") {
                    Some(Json::String(raw)) if !blank(Some(raw)) => {
                        match serde_json::from_str::<Json>(raw) {
                            Ok(Json::Array(items)) => Json::Array(items),
                            Ok(Json::Null) => Json::Array(Vec::new()),
                            _ => return Ok(Some(Err(()))),
                        }
                    }
                    _ => Json::Array(Vec::new()),
                };
                fields.insert("skill_names".into(), names);
            }
            entries.push(row);
        }
        raw.insert(key.into(), Json::Array(entries));
    }
    let raw = match crate::units::json_api::plain(Json::Object(raw)) {
        Ok(raw) => raw,
        Err(_) => return Ok(Some(Err(()))),
    };
    Ok(Some(Ok((title, raw))))
}

/// `PublicApi.parse_responsibilities` of the stored text: `JSON.parse`, or its lines stripped
/// without the blank ones. `None` where `JSON.parse` might read the text otherwise.
fn parse_responsibilities(raw: &str) -> Option<Json> {
    match serde_json::from_str::<Json>(raw) {
        Ok(parsed) => Some(parsed),
        // Not JSON (`CI/CD pipelines`): the lines, as the rescue splits them. The json gem also
        // skips `/* */` comments; text that only parses that way is read as lines too.
        Err(_) => Some(Json::Array(
            raw.split('\n')
                .map(ruby_strip)
                .filter(|line| !blank(Some(line)))
                .map(|line| Json::String(line.to_string()))
                .collect(),
        )),
    }
}

/// What `create` writes.
#[derive(Debug, PartialEq, Eq)]
struct Plan {
    /// The header `create!` takes (`d.slice(...)`: a key not in the draft is nil too).
    created: [Option<String>; 5],
    /// The seven columns after `sync!`'s `assign_attributes`.
    synced: [Option<String>; 7],
    rows: Vec<NewRow>,
}

/// The writes, checked as the validations would: `Ok(Err(Invalid))` where Rails raises.
fn plan(draft: &Map<String, Json>, this_month: &str) -> Result<Result<Plan, Invalid>, ()> {
    let mut created: [Option<String>; 5] = Default::default();
    for (i, key) in HEADER.iter().enumerate() {
        created[i] = text(draft.get(*key))?;
    }
    // `create!`: `Resume`'s validations, `skip_validations_for_pdf` not set.
    let length_ok = |value: &Option<String>, max: usize| {
        blank(value.as_deref()) || value.as_deref().is_some_and(|t| t.chars().count() <= max)
    };
    let name = created[0].as_deref();
    let email = created[1].as_deref();
    let created_ok = !blank(name)
        && name.is_some_and(|t| (2..=100).contains(&t.chars().count()))
        && !blank(email)
        && email.is_some_and(writes::mailto_email)
        && length_ok(&created[2], 50)
        && length_ok(&created[3], 100)
        && length_ok(&created[4], 100);
    if !created_ok {
        return Ok(Err(Invalid));
    }
    // `pick(data, *keys)`: the first `present?` value.
    let pick = |keys: &[&str]| -> Result<Option<String>, ()> {
        for key in keys {
            let value = text(draft.get(*key))?;
            if !blank(value.as_deref()) {
                return Ok(value);
            }
        }
        Ok(None)
    };
    let synced = [
        pick(&["complete_name"])?,
        pick(&["email"])?,
        pick(&["phone_number"])?,
        pick(&["city"])?,
        pick(&["country"])?,
        pick(&["professional_summary", "professional_summary_english"])?,
        pick(&["professional_summary_english", "professional_summary"])?,
    ];
    let mut rows = Vec::new();
    for (key, section, required) in SECTIONS {
        // `parse_collection`: a list as it is, nil none; text (`JSON.parse`) and the rest Rails.
        let items = match draft.get(key) {
            None | Some(Json::Null) => continue,
            Some(Json::Array(items)) => items,
            Some(_) => return Err(()),
        };
        for item in items {
            let Json::Object(item) = item else {
                continue;
            };
            let row = if key == "skills" {
                skill_row(item)?
            } else {
                let mut values = Vec::new();
                for name in required {
                    values.push(text(item.get(*name))?);
                }
                if !values.iter().all(|v| strip_present(v.as_deref())) {
                    continue;
                }
                Some(entry_row(section, item)?)
            };
            let Some(row) = row else {
                continue;
            };
            if !row_valid(&row, this_month) {
                return Ok(Err(Invalid));
            }
            rows.push(row);
        }
    }
    // `update!(is_draft: false)`: the validations `skip_validations_for_pdf` leaves.
    let synced_ok = length_ok(&synced[2], 50)
        && length_ok(&synced[3], 100)
        && length_ok(&synced[4], 100)
        && length_ok(&synced[5], 1000)
        && length_ok(&synced[6], 1000);
    if !synced_ok {
        return Ok(Err(Invalid));
    }
    Ok(Ok(Plan {
        created,
        synced,
        rows,
    }))
}

/// A work experience, education, certification or language row as `sync_*` creates it.
fn entry_row(section: usize, item: &Map<String, Json>) -> Result<NewRow, ()> {
    let names: &[&'static str] = match section {
        0 => &["job_title", "company", "start_date", "end_date"],
        2 => &["degree", "institution", "start_date", "end_date", "gpa"],
        3 => &["name", "organization", "date"],
        _ => &["language", "proficiency"],
    };
    let mut cells = Vec::new();
    for name in names {
        cells.push((*name, Cell::Text(text(item.get(*name))?)));
    }
    if section == 0 || section == 2 {
        let current = match item.get("is_current") {
            None => None,
            Some(value) => resume_update::boolean(value).ok_or(())?,
        };
        cells.push(("is_current", Cell::Boolean(current)));
    }
    if section == 0 {
        // `Array(value).map(&:to_s).map(&:strip).reject(&:blank?)`, stored as `Array#to_s`.
        let items = match item.get("responsibilities") {
            None | Some(Json::Null) => Vec::new(),
            Some(Json::Array(items)) => items.clone(),
            Some(other) => vec![other.clone()],
        };
        let mut lines = Vec::new();
        for line in items {
            let Json::String(line) = line else {
                return Err(());
            };
            let line = ruby_strip(&line);
            if !blank(Some(line)) {
                lines.push(line.to_string());
            }
        }
        let stored = resume_update::inspect(&lines).ok_or(())?;
        cells.push(("responsibilities", Cell::Text(Some(stored))));
    }
    Ok(NewRow { section, cells })
}

/// `sync_skills`' row: `None` when the category is blank or no name is left.
fn skill_row(item: &Map<String, Json>) -> Result<Option<NewRow>, ()> {
    let category = text(item.get("category"))?.unwrap_or_default();
    let category = ruby_strip(&category).to_string();
    let names = match item.get("skill_names") {
        None | Some(Json::Null) => Vec::new(),
        Some(Json::Array(items)) => items.clone(),
        Some(other) => vec![other.clone()],
    };
    let mut kept = Vec::new();
    for name in names {
        let Json::String(name) = name else {
            return Err(());
        };
        if name.contains('\0') {
            return Err(());
        }
        let name = ruby_strip(&name);
        if !blank(Some(name)) {
            kept.push(name.to_string());
        }
    }
    if blank(Some(&category)) || kept.is_empty() {
        return Ok(None);
    }
    let stored = serde_json::to_string(&kept).map_err(|_| ())?;
    Ok(Some(NewRow {
        section: 1,
        cells: vec![
            ("category", Cell::Text(Some(category))),
            ("skill_names", Cell::Text(Some(stored))),
        ],
    }))
}

/// The row's model validations with `skip_validations_for_pdf` on (`WorkExperience` skips its
/// presence and Arabic checks then; the other models have none to skip).
fn row_valid(row: &NewRow, this_month: &str) -> bool {
    let value = |name: &str| {
        row.cells.iter().find_map(|(n, cell)| match cell {
            Cell::Text(text) if *n == name => text.as_deref(),
            _ => None,
        })
    };
    let present = |name: &str| !blank(value(name));
    match row.section {
        0 => {
            let start = value("start_date");
            let end = value("end_date");
            let dates_ok = match (start, end) {
                (Some(start), Some(end)) if !blank(Some(start)) && !blank(Some(end)) => {
                    !(has_year_month(start)
                        && has_year_month(end)
                        && end.as_bytes() <= start.as_bytes())
                }
                _ => true,
            };
            let not_future = match start {
                Some(start) if !blank(Some(start)) && has_year_month(start) => {
                    start.as_bytes() <= this_month.as_bytes()
                }
                _ => true,
            };
            dates_ok && not_future
        }
        1 => present("category"),
        2 => present("degree") && present("institution") && present("start_date"),
        3 => present("name") && present("organization"),
        _ => present("language") && present("proficiency"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn draft(value: Json) -> Map<String, Json> {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn plans_the_resume_as_create_from_draft() {
        let d = draft(json!({
            "complete_name": "Sara Ali", "email": "sara@example.com",
            "professional_summary_english": "Builds things.",
            "work_experience": [
                {"job_title": "Dev", "company": "Acme", "start_date": "2020-01",
                 "end_date": "2022-01", "responsibilities": [" Ship ", "", "Fix"]},
                {"job_title": " ", "company": "Skipped", "start_date": "2020-01"}
            ],
            "skills": [{"category": " Tech ", "skill_names": ["Go ", " "]},
                       {"category": "", "skill_names": ["x"]}],
            "languages": [{"language": "Arabic", "proficiency": "Native"}],
            "extra": 1.5
        }));
        let plan = plan(&d, "2026-12").unwrap().unwrap();
        assert_eq!(plan.created[0].as_deref(), Some("Sara Ali"));
        assert_eq!(plan.synced[5].as_deref(), Some("Builds things."));
        assert_eq!(plan.synced[6].as_deref(), Some("Builds things."));
        assert_eq!(plan.rows.len(), 3);
        assert_eq!(
            plan.rows[0].cells.last(),
            Some(&(
                "responsibilities",
                Cell::Text(Some("[\"Ship\", \"Fix\"]".into()))
            ))
        );
        assert_eq!(
            plan.rows[1].cells,
            vec![
                ("category", Cell::Text(Some("Tech".into()))),
                ("skill_names", Cell::Text(Some("[\"Go\"]".into()))),
            ]
        );
    }

    #[test]
    fn refuses_as_the_validations_do() {
        let base = json!({"complete_name": "Sara", "email": "sara@example.com"});
        let mut no_email = base.clone();
        no_email["email"] = json!("not an email");
        assert_eq!(plan(&draft(no_email), "2026-12"), Ok(Err(Invalid)));
        let mut future = base.clone();
        future["work_experience"] =
            json!([{"job_title": "Dev", "company": "Acme", "start_date": "2030-01"}]);
        assert_eq!(plan(&draft(future), "2026-12"), Ok(Err(Invalid)));
        let mut long = base.clone();
        long["professional_summary"] = json!("x".repeat(1001));
        assert_eq!(plan(&draft(long), "2026-12"), Ok(Err(Invalid)));
        let mut odd = base;
        odd["city"] = json!(5);
        assert_eq!(plan(&draft(odd), "2026-12"), Err(()));
    }

    #[test]
    fn parses_responsibilities_as_the_public_api() {
        assert_eq!(
            parse_responsibilities("[\"a\", \"b\"]"),
            Some(json!(["a", "b"]))
        );
        assert_eq!(
            parse_responsibilities(" one\n\n two \n"),
            Some(json!(["one", "two"]))
        );
        assert_eq!(
            parse_responsibilities("Built CI/CD\nShipped"),
            Some(serde_json::json!(["Built CI/CD", "Shipped"]))
        );
    }
}
