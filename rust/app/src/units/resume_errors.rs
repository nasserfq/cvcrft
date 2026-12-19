//! `@resume.errors` as `render json: { errors: @resume.errors }` prints it, for the résumé
//! `ResumesController#create` and `#update` (`finish_resume`) save: `Resume`'s validations and,
//! before them (the autosave callbacks `accepts_nested_attributes_for` adds come first), each
//! new section row's, named `<association>.<attribute>` (`index_errors` off). Messages are
//! ActiveModel's English defaults: config/locales has no `activerecord` or `errors.messages`
//! texts, and `i18n.fallbacks` is `[:en]`, so an Arabic visit gets them too.
//!
//! `errors.as_json` is `to_hash`: each attribute once, in the order its first error was added,
//! with every message in order (duplicates kept).

use serde_json::{Map, Value as Json};

use super::resume_items::has_year_month;
use super::resume_update::{Cell, NewRow, has_arabic};
use super::writes::{blank, mailto_email};

/// `has_many`s in `NESTED`'s order (the order the autosave validations run), by section index.
const ASSOCIATIONS: [&str; 5] = [
    "work_experiences",
    "skills",
    "educations",
    "certifications",
    "languages",
];

const BLANK: &str = "can't be blank";
const INVALID: &str = "is invalid";
const ARABIC: &str = "must be translated to English with AI";

/// The errors, in order. Empty: the record is valid.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Errors(Vec<(String, String)>);

impl Errors {
    fn add(&mut self, attribute: &str, message: impl Into<String>) {
        self.0.push((attribute.to_string(), message.into()));
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// `errors.full_messages` for the résumé's own attributes: `"#{attribute.humanize} #{message}"`
    /// (no `activerecord.attributes` texts), in order. `None` for a nested row's attribute.
    pub fn full_messages(&self) -> Option<Vec<String>> {
        self.0
            .iter()
            .map(|(attribute, message)| {
                (!attribute.contains('.')).then(|| format!("{} {message}", humanize(attribute)))
            })
            .collect()
    }

    /// `{ errors: errors.as_json }`.
    pub fn as_json(&self) -> Json {
        let mut hash = Map::new();
        for (attribute, message) in &self.0 {
            let messages = hash
                .entry(attribute.clone())
                .or_insert_with(|| Json::Array(Vec::new()));
            if let Json::Array(list) = messages {
                list.push(Json::String(message.clone()));
            }
        }
        let mut out = Map::new();
        out.insert("errors".into(), Json::Object(hash));
        Json::Object(out)
    }

    /// `presence: true`.
    fn presence(&mut self, attribute: &str, value: Option<&str>) {
        if blank(value) {
            self.add(attribute, BLANK);
        }
    }

    /// `length: { minimum:, maximum: }` (a nil value counts as 0 characters); with `allow_blank`,
    /// nothing for a blank value.
    fn length(
        &mut self,
        attribute: &str,
        value: Option<&str>,
        min: Option<usize>,
        max: usize,
        allow_blank: bool,
    ) {
        if allow_blank && blank(value) {
            return;
        }
        let count = value.map_or(0, |text| text.chars().count());
        if let Some(min) = min
            && count < min
        {
            self.add(
                attribute,
                format!("is too short (minimum is {min} characters)"),
            );
        }
        if count > max {
            self.add(
                attribute,
                format!("is too long (maximum is {max} characters)"),
            );
        }
    }
}

/// ActiveSupport's `humanize` of an attribute name: a trailing `_id` dropped, `_` as spaces, the
/// first letter capitalized.
fn humanize(attribute: &str) -> String {
    let name = attribute
        .strip_suffix("_id")
        .unwrap_or(attribute)
        .replace('_', " ");
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// `@resume.valid?`'s errors for the résumé's attributes after the assignment (`row`, as
/// `row_to_json` prints the columns), the new section rows, and whether the English summary
/// changed. `None` for a column of a type Rust does not expect.
pub fn resume_errors(
    row: &Map<String, Json>,
    english_changed: bool,
    rows: &[NewRow],
    this_month: &str,
) -> Option<Errors> {
    let mut errors = Errors::default();
    for row in rows {
        row_errors(&mut errors, row, this_month);
    }
    let text = |name: &str| -> Option<Option<&str>> {
        match row.get(name) {
            None | Some(Json::Null) => Some(None),
            Some(Json::String(text)) => Some(Some(text.as_str())),
            Some(_) => None,
        }
    };
    if !matches!(row.get("user_id"), Some(Json::Number(_))) {
        errors.add("user_id", BLANK);
    }
    let name = text("complete_name")?;
    errors.presence("complete_name", name);
    errors.length("complete_name", name, Some(2), 100, false);
    let email = text("email")?;
    errors.presence("email", email);
    if !mailto_email(email.unwrap_or_default()) {
        errors.add("email", INVALID);
    }
    errors.length("phone_number", text("phone_number")?, None, 50, true);
    errors.length("city", text("city")?, None, 100, true);
    errors.length("country", text("country")?, None, 100, true);
    let summary = text("professional_summary")?;
    errors.length("professional_summary", summary, None, 1000, true);
    let english = text("professional_summary_english")?;
    errors.length("professional_summary_english", english, None, 1000, true);
    if english_changed && english.is_some_and(has_arabic) {
        errors.add("professional_summary_english", ARABIC);
    }
    errors.length("title", text("title")?, Some(3), 100, true);
    errors.length(
        "target_position",
        text("target_position")?,
        Some(3),
        100,
        true,
    );
    errors.length("summary", text("summary")?, None, 1000, true);
    match row.get("ats_score") {
        None | Some(Json::Null) => {}
        Some(Json::Number(n)) => {
            let n = n.as_i64()?;
            if n <= 0 {
                errors.add("ats_score", "must be greater than 0");
            }
            if n >= 101 {
                errors.add("ats_score", "must be less than 101");
            }
        }
        Some(_) => return None,
    }
    Some(errors)
}

/// A new row's model validations, as its association's errors.
fn row_errors(errors: &mut Errors, row: &NewRow, this_month: &str) {
    let association = ASSOCIATIONS[row.section];
    let attribute = |name: &str| format!("{association}.{name}");
    let value = |name: &str| {
        row.cells.iter().find_map(|(n, cell)| match cell {
            Cell::Text(text) if *n == name => text.as_deref(),
            _ => None,
        })
    };
    match association {
        "work_experiences" => {
            for name in ["company", "job_title"] {
                errors.presence(&attribute(name), value(name));
                errors.length(&attribute(name), value(name), Some(2), 100, false);
            }
            errors.presence(&attribute("start_date"), value("start_date"));
            // `if: :responsibilities_changed?`: assigned and not nil.
            if value("responsibilities").is_some_and(has_arabic) {
                errors.add(&attribute("responsibilities"), ARABIC);
            }
            let start = value("start_date").filter(|t| !blank(Some(t)));
            let end = value("end_date").filter(|t| !blank(Some(t)));
            if let (Some(start), Some(end)) = (start, end)
                && has_year_month(start)
                && has_year_month(end)
                && end.as_bytes() <= start.as_bytes()
            {
                errors.add(&attribute("end_date"), "must be after start date");
            }
            if let Some(start) = start
                && has_year_month(start)
                && start.as_bytes() > this_month.as_bytes()
            {
                errors.add(&attribute("start_date"), "cannot be in the future");
            }
        }
        "skills" => {
            errors.presence(&attribute("category"), value("category"));
            // The decoded list: none or empty is blank.
            if value("skill_names").is_none_or(|names| names == "[]") {
                errors.add(&attribute("skill_names"), BLANK);
            }
        }
        "educations" => {
            for name in ["degree", "institution", "start_date"] {
                errors.presence(&attribute(name), value(name));
            }
        }
        "certifications" => {
            for name in ["name", "organization"] {
                errors.presence(&attribute(name), value(name));
            }
        }
        _ => {
            for name in ["language", "proficiency"] {
                errors.presence(&attribute(name), value(name));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(value: Json) -> Map<String, Json> {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn prints_the_errors_as_rails() {
        let rows = vec![
            NewRow {
                section: 0,
                cells: vec![
                    ("job_title", Cell::Text(Some("Dev".into()))),
                    ("company", Cell::Text(Some("A".into()))),
                    ("start_date", Cell::Text(Some("2030-01".into()))),
                ],
            },
            NewRow {
                section: 1,
                cells: vec![("category", Cell::Text(Some(" ".into())))],
            },
        ];
        let errors = resume_errors(
            &row(json!({"user_id": 1, "complete_name": "", "email": "x", "title": "ab"})),
            false,
            &rows,
            "2026-12",
        )
        .unwrap();
        assert_eq!(
            errors.as_json(),
            json!({"errors": {
                "work_experiences.company": ["is too short (minimum is 2 characters)"],
                "work_experiences.start_date": ["cannot be in the future"],
                "skills.category": ["can't be blank"],
                "skills.skill_names": ["can't be blank"],
                "complete_name": ["can't be blank", "is too short (minimum is 2 characters)"],
                "email": ["is invalid"],
                "title": ["is too short (minimum is 3 characters)"],
            }})
        );
        let valid = resume_errors(
            &row(json!({"user_id": 1, "complete_name": "Sara", "email": "s@x.io"})),
            true,
            &[],
            "2026-12",
        )
        .unwrap();
        assert!(valid.is_empty());
    }

    #[test]
    fn prints_full_messages_as_rails() {
        let errors = resume_errors(
            &row(json!({"user_id": 1, "complete_name": "a", "email": "x", "ats_score": 0})),
            false,
            &[],
            "2026-12",
        )
        .unwrap();
        assert_eq!(
            errors.full_messages().unwrap(),
            [
                "Complete name is too short (minimum is 2 characters)",
                "Email is invalid",
                "Ats score must be greater than 0",
            ]
        );
        assert_eq!(humanize("user_id"), "User");
        let rows = vec![NewRow {
            section: 4,
            cells: vec![],
        }];
        let nested = resume_errors(&row(json!({"user_id": 1})), false, &rows, "2026-12");
        assert_eq!(nested.unwrap().full_messages(), None);
    }
}
