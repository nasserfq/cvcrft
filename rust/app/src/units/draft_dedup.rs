//! `ResumeDraftDeduplicator.call(current_user)` (packs/resume_builder), which `ResumesController`
//! runs first in `index` and `new`: the user's drafts grouped by `signature_for`, and in each group
//! of two or more every draft but the most recently updated one destroyed (`resume.destroy`, one
//! transaction each, `units::resume_writes::destroy_locked`).
//!
//! Where Rust cannot tell a draft's group as Ruby would (a `draft_data` that is not a JSON
//! object, a step `current_draft_step` reads otherwise, a value whose `to_s` Rust does not write
//! as Ruby 3.3 does: a float, a nested string with control or format characters, `"`, `\`, `#`
//! or `|`), or two drafts of a group were updated at the same instant (`max_by` then keeps the
//! database's first), the draft is kept: with no Rails, the page is answered all the same.
//! `None` only for a database error. Nothing is destroyed before every group is known.

use std::collections::HashMap;

use serde_json::Value as Json;
use sqlx::PgPool;

use super::html::views::ruby_strip;
use super::resume_index::{self, Draft};
use super::resume_writes;
use crate::rails_session;

/// `user.resumes.drafts` with what `signature_for` reads, and whether destroying the draft would
/// run callbacks Rust does not port.
const DRAFTS_SQL: &str = "SELECT r.\"id\", r.\"draft_data\"::text, r.\"professional_summary\", \
     r.\"professional_summary_english\", r.\"complete_name\", r.\"email\", r.\"phone_number\", \
     r.\"city\", r.\"country\", \
     to_char(r.\"updated_at\", 'YYYY-MM-DD HH24:MI:SS.US'), \
     concat_ws(',', \
       (SELECT count(*) FROM \"work_experiences\" WHERE \"resume_id\" = r.\"id\"), \
       (SELECT count(*) FROM \"educations\" WHERE \"resume_id\" = r.\"id\"), \
       (SELECT count(*) FROM \"skills\" WHERE \"resume_id\" = r.\"id\"), \
       (SELECT count(*) FROM \"certifications\" WHERE \"resume_id\" = r.\"id\"), \
       (SELECT count(*) FROM \"languages\" WHERE \"resume_id\" = r.\"id\")), \
     EXISTS (SELECT 1 FROM \"ai_translations\" WHERE \"resume_id\" = r.\"id\") \
     OR EXISTS (SELECT 1 FROM \"cv_generations\" WHERE \"resume_id\" = r.\"id\") \
     FROM \"resumes\" r WHERE r.\"user_id\" = $1 AND r.\"is_draft\" = TRUE";

/// `meaningful_draft_data_signature`'s fields, in order.
const MEANINGFUL_FIELDS: [&str; 12] = [
    "complete_name",
    "email",
    "phone_number",
    "city",
    "country",
    "professional_summary",
    "professional_summary_english",
    "education",
    "work_experience",
    "skills",
    "certifications",
    "languages",
];

/// `JSON.parse`'s default `max_nesting`.
const MAX_NESTING: usize = 100;

type Row = (
    i64,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
    String,
    bool,
);

/// `signature_for(resume)`: the empty starter's, or the full one.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Signature {
    EmptyStarter(String),
    Full {
        step: i64,
        columns: Vec<String>,
        counts: String,
        data: String,
    },
}

/// Runs the deduplicator for `user_id`. `Some(n)`: `n` drafts were destroyed. `None` when Rails
/// should answer (see the module's comment) or the database failed; nothing is destroyed then,
/// unless a destroy itself failed half way (each is its own transaction, as in Rails).
pub async fn call(writer: &PgPool, user_id: i64, unit: &str) -> Option<usize> {
    let rows: Vec<Row> = sqlx::query_as(DRAFTS_SQL)
        .bind(user_id)
        .fetch_all(writer)
        .await
        .map_err(|why| eprintln!("front door: {unit}: reading the drafts: {why}"))
        .ok()?;
    let doomed = doomed(&rows)?;
    let mut removed = 0;
    for id in doomed {
        let mut tx = writer
            .begin()
            .await
            .map_err(|why| eprintln!("front door: {unit}: {why}"))
            .ok()?;
        match resume_writes::destroy_locked(&mut tx, user_id, id).await {
            Ok(resume_writes::Destroyed::Yes) => {
                tx.commit()
                    .await
                    .map_err(|why| eprintln!("front door: {unit}: destroying draft {id}: {why}"))
                    .ok()?;
                removed += 1;
            }
            // Gone since it was read: `destroy` of a row already deleted deletes nothing.
            Ok(resume_writes::Destroyed::NotFound) => {
                let _ = tx.rollback().await;
                removed += 1;
            }
            Err(why) => {
                eprintln!("front door: {unit}: destroying draft {id}: {why}");
                let _ = tx.rollback().await;
                return None;
            }
        }
    }
    Some(removed)
}

/// The drafts the deduplicator destroys. With no Rails to leave the page to, what Rust cannot
/// tell as Ruby would is kept instead of declining the page: a draft whose signature Rust does
/// not compute is in no group, a group whose newest two share an instant destroys none, and a
/// draft with callbacks Rust does not port (translations, generations) stays. Keeping a
/// duplicate draft shows one more card; destroying the wrong one would lose work.
fn doomed(rows: &[Row]) -> Option<Vec<i64>> {
    let mut groups: HashMap<Signature, Vec<&Row>> = HashMap::new();
    for row in rows {
        if let Some(signature) = signature(row) {
            groups.entry(signature).or_default().push(row);
        }
    }
    let mut doomed = Vec::new();
    for group in groups.values().filter(|group| group.len() > 1) {
        let Some(latest) = group.iter().map(|row| &row.9).max() else {
            continue;
        };
        let keepers: Vec<&&Row> = group.iter().filter(|row| &row.9 == latest).collect();
        if keepers.len() != 1 {
            continue;
        }
        let keeper = keepers[0].0;
        for row in group.iter().filter(|row| row.0 != keeper && !row.11) {
            doomed.push(row.0);
        }
    }
    doomed.sort_unstable();
    Some(doomed)
}

/// `signature_for(resume)`.
fn signature(row: &Row) -> Option<Signature> {
    let has_rows = row.10.split(',').any(|count| count != "0");
    let draft: Draft = (row.0, row.1.clone(), row.2.clone(), row.3.clone(), has_rows);
    if resume_index::empty_starter_step(&draft)?.is_some() {
        return Some(Signature::EmptyStarter(normalized(row.5.as_deref())));
    }
    let data = match &row.1 {
        None => Json::Null,
        Some(text) => serde_json::from_str::<Json>(text).ok()?,
    };
    let step = resume_index::current_draft_step(&data)?;
    let columns = [&row.4, &row.5, &row.6, &row.7, &row.8, &row.3, &row.2]
        .iter()
        .map(|text| normalized(text.as_deref()))
        .collect();
    Some(Signature::Full {
        step,
        columns,
        counts: row.10.clone(),
        data: meaningful_signature(&data)?,
    })
}

/// `normalized(value)` of a text column: `to_s.strip.downcase`.
fn normalized(text: Option<&str>) -> String {
    downcase(ruby_strip(text.unwrap_or_default()))
}

/// `String#downcase`: Unicode's full lower-case mapping, character by character (Ruby has no
/// final-sigma rule, so neither does this).
fn downcase(text: &str) -> String {
    text.chars().flat_map(char::to_lowercase).collect()
}

/// `meaningful_draft_data_signature(draft_data)`.
fn meaningful_signature(data: &Json) -> Option<String> {
    let fields = match data {
        _ if blank(data) => return Some(String::new()),
        Json::Object(fields) => fields,
        _ => return None,
    };
    let values = MEANINGFUL_FIELDS
        .iter()
        .map(|field| meaningful_value(fields.get(*field).unwrap_or(&Json::Null)))
        .collect::<Option<Vec<_>>>()?;
    Some(values.join("|"))
}

/// `normalized_meaningful_value(value)`.
fn meaningful_value(value: &Json) -> Option<String> {
    if blank(value) {
        return Some(String::new());
    }
    if let Json::String(text) = value
        && ruby_strip(text).starts_with(['[', '{'])
    {
        let parsed = match serde_json::from_str::<Json>(text) {
            Ok(parsed) if depth(&parsed) <= MAX_NESTING => parsed,
            // `JSON::NestingError` is a `ParserError`: rescued.
            Ok(_) => return Some(downcase(ruby_strip(text))),
            // Not JSON (the json gem would also read `/* */` comments here; such text is taken
            // as it is, never a decline).
            Err(_) => return Some(downcase(ruby_strip(text))),
        };
        if effectively_empty(&parsed) {
            return Some(String::new());
        }
        let parsed = super::json_api::plain(parsed).ok()?;
        return Some(downcase(&rails_session::as_json_encode(&parsed)));
    }
    Some(downcase(ruby_strip(&to_s(value)?)))
}

/// `collection_effectively_empty?(value)`.
fn effectively_empty(value: &Json) -> bool {
    if blank(value) {
        return true;
    }
    // `Array(value)`: a hash becomes its pairs, which are not hashes.
    let Json::Array(items) = value else {
        return true;
    };
    items.iter().all(|item| match item {
        Json::Object(fields) => fields.values().all(|entry| {
            blank(entry) || matches!(entry, Json::Array(list) if list.iter().all(blank))
        }),
        _ => true,
    })
}

/// `blank?` of a parsed JSON value.
fn blank(value: &Json) -> bool {
    match value {
        Json::Null | Json::Bool(false) => true,
        Json::String(text) => text.chars().all(char::is_whitespace),
        Json::Array(items) => items.is_empty(),
        Json::Object(fields) => fields.is_empty(),
        Json::Bool(true) | Json::Number(_) => false,
    }
}

/// `value.to_s` for what Rust writes as Ruby 3.3 does, `None` otherwise.
fn to_s(value: &Json) -> Option<String> {
    match value {
        Json::String(text) => Some(text.clone()),
        Json::Null => Some(String::new()),
        other => inspect(other),
    }
}

/// `inspect` (Ruby 3.3) of a JSON value, `None` where Rust might write it otherwise.
fn inspect(value: &Json) -> Option<String> {
    Some(match value {
        Json::Null => "nil".into(),
        Json::Bool(b) => b.to_string(),
        Json::Number(n) if n.is_i64() || n.is_u64() => n.to_string(),
        Json::Number(_) => return None,
        Json::String(text) => {
            if text.chars().any(|c| {
                c.is_control() || matches!(c, '"' | '\\' | '#' | '|') || format_character(c)
            }) {
                return None;
            }
            format!("\"{text}\"")
        }
        Json::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(inspect)
                .collect::<Option<Vec<_>>>()?
                .join(", ")
        ),
        Json::Object(fields) => format!(
            "{{{}}}",
            fields
                .iter()
                .map(|(key, value)| Some(format!(
                    "{}=>{}",
                    inspect(&Json::String(key.clone()))?,
                    inspect(value)?
                )))
                .collect::<Option<Vec<_>>>()?
                .join(", ")
        ),
    })
}

/// Characters `inspect` may escape as not printable: format characters, separators and the
/// ones outside the planes in common use.
pub(crate) fn format_character(c: char) -> bool {
    matches!(c,
        '\u{ad}' | '\u{600}'..='\u{605}' | '\u{61c}' | '\u{6dd}' | '\u{70f}' | '\u{180e}'
        | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}'
        | '\u{feff}' | '\u{fff0}'..='\u{ffff}' | '\u{e000}'..='\u{f8ff}')
        || u32::from(c) >= 0x2_0000
}

/// How deeply lists and hashes nest, as `max_nesting` counts.
fn depth(value: &Json) -> usize {
    match value {
        Json::Array(items) => 1 + items.iter().map(depth).max().unwrap_or(0),
        Json::Object(fields) => 1 + fields.values().map(depth).max().unwrap_or(0),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: i64, data: &str, email: &str, updated: &str) -> Row {
        (
            id,
            Some(data.into()),
            None,
            None,
            Some("Name".into()),
            Some(email.into()),
            None,
            None,
            None,
            updated.into(),
            "0,0,0,0,0".into(),
            false,
        )
    }

    #[test]
    fn collapses_empty_starters_per_email() {
        let rows = [
            row(1, "{}", "A@x.com ", "2026-01-01 00:00:00.000001"),
            row(2, "{}", "a@x.com", "2026-01-01 00:00:00.000002"),
            row(3, "{}", "b@x.com", "2026-01-01 00:00:00.000003"),
        ];
        assert_eq!(doomed(&rows), Some(vec![1]));
    }

    #[test]
    fn groups_drafts_with_the_same_content() {
        let filled =
            r#"{"current_step":"2","skills":"[{\"category\":\"A\",\"skill_names\":[\"x\"]}]"}"#;
        let same =
            r#"{"current_step":2,"skills":"[{\"category\":\"a\",\"skill_names\":[\"X\"]}]"}"#;
        let other =
            r#"{"current_step":2,"skills":"[{\"category\":\"b\",\"skill_names\":[\"x\"]}]"}"#;
        let rows = [
            row(1, filled, "a@x.com", "2026-01-01 00:00:00.000003"),
            row(2, same, "a@x.com", "2026-01-01 00:00:00.000002"),
            row(3, other, "a@x.com", "2026-01-01 00:00:00.000001"),
        ];
        assert_eq!(doomed(&rows), Some(vec![2]));
        // A tie for the latest (`max_by` keeps the database's first): both kept, the page answered.
        let tied = [
            row(1, filled, "a@x.com", "2026-01-01 00:00:00.000003"),
            row(2, same, "a@x.com", "2026-01-01 00:00:00.000003"),
        ];
        assert_eq!(doomed(&tied), Some(vec![]));
        // One with callbacks Rust does not port: kept.
        let mut guarded = row(2, same, "a@x.com", "2026-01-01 00:00:00.000002");
        guarded.11 = true;
        assert_eq!(doomed(&[rows[0].clone(), guarded]), Some(vec![]));
        // A draft whose signature Rust does not compute (a float): in no group, the rest still go.
        let float = r#"{"current_step":2,"skills":[1.5]}"#;
        let odd = row(4, float, "a@x.com", "2026-01-01 00:00:00.000004");
        assert_eq!(
            doomed(&[rows[0].clone(), rows[1].clone(), odd]),
            Some(vec![2])
        );
    }

    #[test]
    fn reads_values_as_the_deduplicator() {
        assert_eq!(meaningful_value(&Json::from("  ")), Some(String::new()));
        assert_eq!(meaningful_value(&Json::from(" AbC ")), Some("abc".into()));
        assert_eq!(meaningful_value(&Json::from("[]")), Some(String::new()));
        assert_eq!(
            meaningful_value(&Json::from(r#"[{"a":"","b":[" "]}]"#)),
            Some(String::new())
        );
        assert_eq!(
            meaningful_value(&Json::from("{\"a\":1}")),
            Some(String::new())
        );
        assert_eq!(
            meaningful_value(&Json::from(r#"[{"a":"<B>"}]"#)),
            Some(r#"[{"a":"\u003cb\u003e"}]"#.into())
        );
        assert_eq!(meaningful_value(&Json::from("[oops")), Some("[oops".into()));
        // Not JSON to serde (the json gem's comments): the text as it is, never a decline.
        assert_eq!(
            meaningful_value(&Json::from("[/* c */ 1]")),
            Some("[/* c */ 1]".into())
        );
        assert_eq!(
            meaningful_value(&Json::from("[Senior] Dev/Ops")),
            Some("[senior] dev/ops".into())
        );
        assert_eq!(
            meaningful_value(&serde_json::json!([{"Job": "X", "n": 2}])),
            Some(r#"[{"job"=>"x", "n"=>2}]"#.into())
        );
        assert_eq!(meaningful_value(&serde_json::json!([1.5])), None);
        assert_eq!(
            meaningful_value(&serde_json::json!(true)),
            Some("true".into())
        );
        assert_eq!(downcase("ΣΑΣ İ"), "σασ i\u{307}");
    }
}
