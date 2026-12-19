//! `GET /profile/export`: ProfilesController#export, the PDPL data export ("Download my data"),
//! for a signed-in user.
//!
//! As Rails answers it: `UserDataExport#to_json` (`JSON.pretty_generate`) sent with `send_data`
//! (`application/json`, `attachment`, `seera-data-<UTC date>.json`). The document, key for key:
//! `user` (`USER_COLUMNS`, in that order), `resumes` (each résumé's columns and its work
//! experiences, educations, skills, certifications and languages, by id), the user's
//! `cv_analyses`, `cv_imports`, `linkedin_imports` (their `extracted_text` decrypted, as Active
//! Record encryption reads it), `cv_generations` (`metadata` without `pdf_data`),
//! `ai_translations`, `coach_chats` (with their `messages`, `content` decrypted),
//! `credit_ledger_entries`, `credit_purchases`, `seera_apply` (`JobApplications.export_for`:
//! `preference`, `matches` with their posting's title, company, URL and city, `profile`,
//! `applications`, `disclosures`), `identities` (provider, uid, email, created_at),
//! `exported_at` (`Time#iso8601`) and `privacy_policy_version`.
//!
//! Each row is its `attributes`, columns in the table's order, values as the JSON gem prints them
//! under ActiveSupport: times as `Time#to_s` (`2026-12-16 20:56:09 UTC`, no fraction), `json` and
//! `jsonb` as parsed, `skills.skill_names` decoded (`serialize ..., coder: JSON`; blank is nil),
//! arrays as lists. Strings are escaped as the JSON gem does (`\"`, `\\`, control characters,
//! nothing else), which `serde_json` matches.
//!
//! Rails keeps: what `Visit::read_signed_in` refuses, a locale Rails would save on the user, a
//! float anywhere (Ruby prints floats its own way), a column type or value this file does not
//! read, an encrypted value Rust cannot decrypt (Rails may read it as plain text), more than one
//! Seera Apply preference or profile, and the database failing.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::SystemTime;

use axum::extract::{Request, State};
use axum::response::Response;
use serde_json::{Map, Value as Json};
use sqlx::PgPool;

use super::Account;
use crate::headers;
use crate::original::{self, Original};
use crate::rails_session::ArEncryption;
use crate::units::html::Visit;
use crate::units::json_api;

/// Kill switch: `RUST_ANYTHING_UNIT_PROFILE_EXPORT=original` leaves `/profile/export` to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_PROFILE_EXPORT";

pub const PATH: &str = "/profile/export";

/// `UserDataExport::USER_COLUMNS`, in order.
const USER_COLUMNS: [&str; 13] = [
    "id",
    "email",
    "name",
    "locale",
    "created_at",
    "updated_at",
    "summary_translations_count",
    "jobs_translations_count",
    "job_based_generations_count",
    "document_ai_count",
    "credit_balance",
    "privacy_accepted_at",
    "privacy_policy_version",
];

/// `UserDataExport::RESUME_CHILDREN`, in order.
const RESUME_CHILDREN: [&str; 5] = [
    "work_experiences",
    "educations",
    "skills",
    "certifications",
    "languages",
];

/// The `encrypts` columns of the tables the export reads.
const ENCRYPTED: [(&str, &str); 4] = [
    ("cv_analyses", "extracted_text"),
    ("cv_imports", "extracted_text"),
    ("linkedin_imports", "extracted_text"),
    ("coach_messages", "content"),
];

/// The tables the export reads, as SQL names (the queries name no other).
const TABLES: [&str; 22] = [
    "users",
    "resumes",
    "work_experiences",
    "educations",
    "skills",
    "certifications",
    "languages",
    "cv_analyses",
    "cv_imports",
    "linkedin_imports",
    "cv_generations",
    "ai_translations",
    "coach_chats",
    "coach_messages",
    "credit_ledger_entries",
    "credit_purchases",
    "apply_preferences",
    "apply_matches",
    "apply_profiles",
    "apply_applications",
    "apply_disclosures",
    "user_identities",
];

/// `PrivacyPolicy::VERSION`, read from app/models/privacy_policy.rb at start.
pub fn privacy_policy_version(root: &std::path::Path) -> Result<String, String> {
    let path = root.join("app/models/privacy_policy.rb");
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    text.lines()
        .find_map(|line| {
            let rest = line.trim().strip_prefix("VERSION = \"")?;
            let version = rest.strip_suffix('"')?;
            version
                .bytes()
                .all(|b| b.is_ascii_digit() || b == b'-')
                .then(|| version.to_string())
        })
        .ok_or_else(|| format!("{}: no VERSION = \"...\"", path.display()))
}

/// Reads one user's rows as `attributes` prints them.
pub struct Reader<'a> {
    pool: &'a PgPool,
    encryption: &'a ArEncryption,
    /// Each table's columns and their types (`pg_type.typname`), in the table's order.
    types: HashMap<&'static str, Vec<(String, String)>>,
}

impl<'a> Reader<'a> {
    pub async fn new(pool: &'a PgPool, encryption: &'a ArEncryption) -> Result<Self, String> {
        let rows: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT c.relname::text, a.attname::text, t.typname::text FROM pg_attribute a \
             JOIN pg_class c ON c.oid = a.attrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
             JOIN pg_type t ON t.oid = a.atttypid \
             WHERE n.nspname = current_schema() AND c.relname = ANY($1) AND c.relkind = 'r' \
             AND a.attnum > 0 AND NOT a.attisdropped ORDER BY c.relname, a.attnum",
        )
        .bind(TABLES.to_vec())
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
        let mut types: HashMap<&'static str, Vec<(String, String)>> = HashMap::new();
        for (table, column, kind) in rows {
            let Some(table) = TABLES.iter().find(|t| **t == table) else {
                continue;
            };
            types.entry(table).or_default().push((column, kind));
        }
        Ok(Self {
            pool,
            encryption,
            types,
        })
    }

    /// The rows `sql` selects (`row_to_json` text of `table`'s rows), each as `attributes`.
    async fn rows(
        &self,
        table: &'static str,
        sql: &str,
        id: i64,
    ) -> Result<Vec<Map<String, Json>>, String> {
        let texts = sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(sql.to_owned()))
            .bind(id)
            .fetch_all(self.pool)
            .await
            .map_err(|e| format!("{table}: {e}"))?;
        texts
            .iter()
            .map(|text| self.attributes(table, text))
            .collect()
    }

    /// `table`'s rows whose `column` is `id`, by id.
    async fn owned(
        &self,
        table: &'static str,
        column: &str,
        id: i64,
    ) -> Result<Vec<Map<String, Json>>, String> {
        let sql =
            format!("SELECT row_to_json(t)::text FROM {table} t WHERE {column} = $1 ORDER BY id");
        self.rows(table, &sql, id).await
    }

    /// `table`'s rows whose `column` is among the ids of `parent`'s rows owned by the user, by id,
    /// grouped by that column.
    async fn children(
        &self,
        table: &'static str,
        column: &str,
        parent: &str,
        user_id: i64,
    ) -> Result<HashMap<i64, Vec<Map<String, Json>>>, String> {
        let sql = format!(
            "SELECT row_to_json(t)::text FROM {table} t WHERE {column} IN \
             (SELECT id FROM {parent} WHERE user_id = $1) ORDER BY id"
        );
        let mut out: HashMap<i64, Vec<Map<String, Json>>> = HashMap::new();
        for row in self.rows(table, &sql, user_id).await? {
            let parent_id = row
                .get(column)
                .and_then(Json::as_i64)
                .ok_or_else(|| format!("{table}.{column}: not an id"))?;
            out.entry(parent_id).or_default().push(row);
        }
        Ok(out)
    }

    /// One row as `attributes` holds it.
    fn attributes(&self, table: &'static str, text: &str) -> Result<Map<String, Json>, String> {
        let columns = self
            .types
            .get(table)
            .ok_or_else(|| format!("{table}: no columns"))?;
        let Json::Object(mut row) =
            serde_json::from_str::<Json>(text).map_err(|e| e.to_string())?
        else {
            return Err(format!("{table}: not a row"));
        };
        let mut out = Map::new();
        for (column, kind) in columns {
            let value = row
                .remove(column)
                .ok_or_else(|| format!("{table}.{column}: missing"))?;
            let value = if ENCRYPTED.contains(&(table, column.as_str())) {
                match value {
                    Json::Null => Json::Null,
                    Json::String(stored) => Json::String(
                        self.encryption
                            .decrypt(&stored)
                            .ok_or_else(|| format!("{table}.{column}: not decryptable"))?,
                    ),
                    _ => return Err(format!("{table}.{column}: not text")),
                }
            } else if (table, column.as_str()) == ("skills", "skill_names") {
                serialized_json(value).map_err(|why| format!("{table}.{column}: {why}"))?
            } else {
                cast(kind, value).map_err(|why| format!("{table}.{column}: {why}"))?
            };
            out.insert(column.clone(), value);
        }
        Ok(out)
    }
}

/// A column's value from `row_to_json`, as its Ruby value prints under `JSON.pretty_generate`.
fn cast(kind: &str, value: Json) -> Result<Json, String> {
    match (kind, value) {
        (_, Json::Null) => Ok(Json::Null),
        ("timestamp", Json::String(text)) => time_to_s(&text)
            .map(Json::String)
            .ok_or_else(|| format!("timestamp {text}")),
        ("json" | "jsonb", value) => json_api::plain(value),
        ("int4" | "int8", value @ Json::Number(_)) if value.is_i64() => Ok(value),
        ("bool", value @ Json::Bool(_)) => Ok(value),
        ("varchar" | "text", value @ Json::String(_)) => Ok(value),
        ("_varchar" | "_text", Json::Array(items))
            if items.iter().all(|i| i.is_string() || i.is_null()) =>
        {
            Ok(Json::Array(items))
        }
        (kind, value) => Err(format!("{kind} {value}")),
    }
}

/// `serialize :column, coder: JSON`: `ActiveSupport::JSON.decode(text)` unless blank (nil).
fn serialized_json(value: Json) -> Result<Json, String> {
    match value {
        Json::Null => Ok(Json::Null),
        Json::String(text) if json_api::blank(&text) => Ok(Json::Null),
        Json::String(text) => {
            json_api::plain(serde_json::from_str(&text).map_err(|e| format!("not JSON: {e}"))?)
        }
        other => Err(format!("{other} for serialized text")),
    }
}

/// `Time#to_s` of a UTC time from `row_to_json`'s `timestamp` text (`2026-12-16T20:56:09.123456`):
/// `2026-12-16 20:56:09 UTC`. `None` for anything else (`infinity`, BC, a year past 9999).
pub fn time_to_s(text: &str) -> Option<String> {
    let b = text.as_bytes();
    let digits = |range: std::ops::Range<usize>| {
        b.get(range)
            .is_some_and(|d| d.iter().all(u8::is_ascii_digit))
    };
    let shaped = b.len() >= 19
        && digits(0..4)
        && b[4] == b'-'
        && digits(5..7)
        && b[7] == b'-'
        && digits(8..10)
        && b[10] == b'T'
        && digits(11..13)
        && b[13] == b':'
        && digits(14..16)
        && b[16] == b':'
        && digits(17..19)
        && (b.len() == 19 || (b[19] == b'.' && b.len() > 20 && digits(20..b.len())));
    shaped.then(|| format!("{} {} UTC", &text[..10], &text[11..19]))
}

/// `Time#iso8601` in UTC: `2026-12-16T20:56:09Z`.
fn iso8601(now: SystemTime) -> String {
    let seconds = headers::unix_seconds(now);
    let (year, month, day) = headers::civil_from_days(seconds.div_euclid(86_400));
    let of_day = seconds.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60
    )
}

/// `UserDataExport#filename`: `seera-data-<UTC date>.json`.
pub fn filename(now: SystemTime) -> String {
    format!("seera-data-{}.json", &iso8601(now)[..10])
}

/// `UserDataExport#as_json` for `user_id` at `now`.
pub async fn document(
    pool: &PgPool,
    encryption: &ArEncryption,
    user_id: i64,
    privacy_policy_version: &str,
    now: SystemTime,
) -> Result<Map<String, Json>, String> {
    let reader = Reader::new(pool, encryption).await?;
    let mut users = reader.owned("users", "id", user_id).await?;
    let Some(mut user) = users.pop() else {
        return Err(format!("user {user_id} is gone"));
    };
    let mut sliced = Map::new();
    for column in USER_COLUMNS {
        let value = user
            .remove(column)
            .ok_or_else(|| format!("users.{column}: missing"))?;
        sliced.insert(column.into(), value);
    }

    let mut resumes = reader.owned("resumes", "user_id", user_id).await?;
    for table in RESUME_CHILDREN {
        let mut children = reader
            .children(table, "resume_id", "resumes", user_id)
            .await?;
        for resume in &mut resumes {
            let id = resume
                .get("id")
                .and_then(Json::as_i64)
                .ok_or("resumes.id: not an id")?;
            let rows = children.remove(&id).unwrap_or_default();
            resume.insert(
                table.into(),
                Json::Array(rows.into_iter().map(Json::Object).collect()),
            );
        }
    }

    let mut generations = reader.owned("cv_generations", "user_id", user_id).await?;
    for generation in &mut generations {
        // `(generation.metadata || {}).except("pdf_data")`, in the column's place.
        let metadata = match generation.get_mut("metadata") {
            Some(Json::Object(metadata)) => {
                metadata.shift_remove("pdf_data");
                Json::Object(std::mem::take(metadata))
            }
            Some(Json::Null) => Json::Object(Map::new()),
            _ => return Err("cv_generations.metadata: not a hash".into()),
        };
        generation.insert("metadata".into(), metadata);
    }

    let mut chats = reader.owned("coach_chats", "user_id", user_id).await?;
    let mut messages = reader
        .children("coach_messages", "coach_chat_id", "coach_chats", user_id)
        .await?;
    for chat in &mut chats {
        let id = chat
            .get("id")
            .and_then(Json::as_i64)
            .ok_or("coach_chats.id: not an id")?;
        let rows = messages.remove(&id).unwrap_or_default();
        chat.insert(
            "messages".into(),
            Json::Array(rows.into_iter().map(Json::Object).collect()),
        );
    }

    let seera_apply = seera_apply(&reader, user_id).await?;

    let identities = reader
        .owned("user_identities", "user_id", user_id)
        .await?
        .into_iter()
        .map(|mut row| {
            let mut out = Map::new();
            for column in ["provider", "uid", "email", "created_at"] {
                let value = row
                    .remove(column)
                    .ok_or_else(|| format!("user_identities.{column}: missing"))?;
                out.insert(column.into(), value);
            }
            Ok(Json::Object(out))
        })
        .collect::<Result<Vec<_>, String>>()?;

    let list =
        |rows: Vec<Map<String, Json>>| Json::Array(rows.into_iter().map(Json::Object).collect());
    let mut out = Map::new();
    out.insert("user".into(), Json::Object(sliced));
    out.insert("resumes".into(), list(resumes));
    for table in ["cv_analyses", "cv_imports", "linkedin_imports"] {
        out.insert(
            table.into(),
            list(reader.owned(table, "user_id", user_id).await?),
        );
    }
    out.insert("cv_generations".into(), list(generations));
    out.insert(
        "ai_translations".into(),
        list(reader.owned("ai_translations", "user_id", user_id).await?),
    );
    out.insert("coach_chats".into(), list(chats));
    for table in ["credit_ledger_entries", "credit_purchases"] {
        out.insert(
            table.into(),
            list(reader.owned(table, "user_id", user_id).await?),
        );
    }
    out.insert("seera_apply".into(), Json::Object(seera_apply));
    out.insert("identities".into(), Json::Array(identities));
    out.insert("exported_at".into(), Json::String(iso8601(now)));
    out.insert(
        "privacy_policy_version".into(),
        Json::String(privacy_policy_version.into()),
    );
    Ok(out)
}

/// `JobApplications.export_for(user)`.
async fn seera_apply(reader: &Reader<'_>, user_id: i64) -> Result<Map<String, Json>, String> {
    // `find_by(user:)`: one row at most, or Rails' pick among several is the database's.
    let single = |mut rows: Vec<Map<String, Json>>, table: &str| match rows.len() {
        0 => Ok(Json::Null),
        1 => Ok(Json::Object(rows.remove(0))),
        _ => Err(format!("{table}: more than one row for the user")),
    };
    let preference = single(
        reader
            .owned("apply_preferences", "user_id", user_id)
            .await?,
        "apply_preferences",
    )?;
    let profile = single(
        reader.owned("apply_profiles", "user_id", user_id).await?,
        "apply_profiles",
    )?;
    let postings: Vec<(i64, String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT m.id, p.title, e.name, p.url, p.city FROM apply_matches m \
         JOIN apply_postings p ON p.id = m.posting_id \
         JOIN apply_employers e ON e.id = p.employer_id WHERE m.user_id = $1",
    )
    .bind(user_id)
    .fetch_all(reader.pool)
    .await
    .map_err(|e| format!("apply_matches: {e}"))?;
    let mut postings: HashMap<i64, Json> = postings
        .into_iter()
        .map(|(id, title, company, url, city)| {
            let mut posting = Map::new();
            posting.insert("title".into(), Json::String(title));
            posting.insert("company".into(), Json::String(company));
            posting.insert("url".into(), Json::String(url));
            posting.insert("city".into(), city.map_or(Json::Null, Json::String));
            (id, Json::Object(posting))
        })
        .collect();
    let mut matches = Vec::new();
    for mut row in reader.owned("apply_matches", "user_id", user_id).await? {
        let id = row
            .get("id")
            .and_then(Json::as_i64)
            .ok_or("apply_matches.id: not an id")?;
        let posting = postings
            .remove(&id)
            .ok_or_else(|| format!("apply_matches {id}: no posting or employer"))?;
        row.insert("posting".into(), posting);
        matches.push(Json::Object(row));
    }
    let list =
        |rows: Vec<Map<String, Json>>| Json::Array(rows.into_iter().map(Json::Object).collect());
    let mut out = Map::new();
    out.insert("preference".into(), preference);
    out.insert("matches".into(), Json::Array(matches));
    out.insert("profile".into(), profile);
    out.insert(
        "applications".into(),
        list(
            reader
                .owned("apply_applications", "user_id", user_id)
                .await?,
        ),
    );
    out.insert(
        "disclosures".into(),
        list(
            reader
                .owned("apply_disclosures", "user_id", user_id)
                .await?,
        ),
    );
    Ok(out)
}

/// `JSON.pretty_generate`: two spaces, `"key": value`, `[]` and `{}` when empty, strings escaped
/// as the JSON gem escapes them (which `serde_json` does too).
pub fn pretty(document: &Map<String, Json>) -> String {
    serde_json::to_string_pretty(document).unwrap_or_default()
}

pub async fn serve(
    account: Arc<Account>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    if req.uri().path() == PATH
        && let Some((visit, warden)) = Visit::read_signed_in(&req, account.site.keys())
        && let Some(response) = answer(&account, visit, warden).await
    {
        return response;
    }
    original::proxy(State(original), req).await
}

async fn answer(
    account: &Account,
    mut visit: Visit,
    warden: crate::rails_session::WardenUser,
) -> Option<Response> {
    let encryption = account.encryption.as_ref()?;
    let user = account
        .db
        .session_user(&warden)
        .await
        .map_err(|why| eprintln!("front door: {SWITCH}: finding the user: {why}"))
        .ok()??;
    visit.sign_in_as(user.id, &user.locale).await?;
    let now = SystemTime::now();
    let document = document(
        account.db.pool(),
        encryption,
        user.id,
        &account.privacy_policy_version,
        now,
    )
    .await
    .map_err(|why| eprintln!("front door: {SWITCH}: user {}: {why}", user.id))
    .ok()?;
    let name = filename(now);
    let disposition = format!("attachment; filename=\"{name}\"; filename*=UTF-8''{name}");
    visit.send_data(
        &account.site,
        pretty(&document).into_bytes(),
        "application/json",
        &disposition,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_as_time_to_s() {
        assert_eq!(
            time_to_s("2026-12-16T20:56:09.123456").as_deref(),
            Some("2026-12-16 20:56:09 UTC")
        );
        assert_eq!(
            time_to_s("2026-12-16T20:56:09").as_deref(),
            Some("2026-12-16 20:56:09 UTC")
        );
        for odd in [
            "infinity",
            "2026-12-16 20:56:09",
            "12026-12-16T20:56:09",
            "2026-12-16T20:56:09.",
        ] {
            assert_eq!(time_to_s(odd), None, "{odd}");
        }
        let at = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_797_454_569);
        assert_eq!(iso8601(at), "2026-12-16T20:56:09Z");
        assert_eq!(filename(at), "seera-data-2026-12-16.json");
    }

    #[test]
    fn casts_columns_as_attributes() {
        assert_eq!(cast("int8", Json::from(3)), Ok(Json::from(3)));
        assert_eq!(
            cast("jsonb", serde_json::json!({"a": [1, "é"]})),
            Ok(serde_json::json!({"a": [1, "é"]}))
        );
        assert!(cast("jsonb", serde_json::json!({"a": 0.5})).is_err());
        assert!(cast("numeric", Json::from(1)).is_err());
        assert!(cast("int4", Json::from("1")).is_err());
        assert_eq!(serialized_json(Json::from(" ")), Ok(Json::Null));
        assert_eq!(
            serialized_json(Json::from(r#"["a","b"]"#)),
            Ok(serde_json::json!(["a", "b"]))
        );
        assert!(serialized_json(Json::from("{")).is_err());
    }

    #[test]
    fn pretty_as_the_json_gem() {
        let doc = serde_json::json!({
            "a": "\u{1}\u{1f}\u{7f}\u{2028}/<>&é😀\u{8}\u{c}\n\r\t\"\\",
            "b": [], "c": {}, "d": [{"x": null}], "e": [1, [2]]
        });
        let Json::Object(doc) = doc else {
            unreachable!()
        };
        // What `JSON.pretty_generate` (json 2.18) printed for the same hash.
        assert_eq!(
            pretty(&doc),
            "{\n  \"a\": \"\\u0001\\u001f\u{7f}\u{2028}/<>&é😀\\b\\f\\n\\r\\t\\\"\\\\\",\n  \"b\": [],\n  \"c\": {},\n  \"d\": [\n    {\n      \"x\": null\n    }\n  ],\n  \"e\": [\n    1,\n    [\n      2\n    ]\n  ]\n}"
        );
    }

    #[test]
    fn reads_the_privacy_policy_version() {
        let root = std::path::Path::new(crate::original::ROOT);
        let version = privacy_policy_version(root).expect("VERSION");
        assert_eq!(version.len(), 10);
    }

    /// The Rails lines this unit copies: change them together.
    #[test]
    fn copies_what_rails_declares() {
        let root = std::path::Path::new(crate::original::ROOT);
        let read = |path: &str| std::fs::read_to_string(root.join(path)).expect("the Rails source");
        let export = read("packs/accounts/app/services/user_data_export.rb");
        for line in [
            "id email name locale created_at updated_at\n    summary_translations_count jobs_translations_count\n    job_based_generations_count document_ai_count credit_balance\n    privacy_accepted_at privacy_policy_version",
            "RESUME_CHILDREN = %i[work_experiences educations skills certifications languages].freeze",
            "\"user\" => user.attributes.slice(*USER_COLUMNS),",
            "\"cv_analyses\" => rows(user.cv_analyses),",
            "\"cv_imports\" => rows(user.cv_imports),",
            "\"linkedin_imports\" => rows(user.linkedin_imports),",
            "\"cv_generations\" => cv_generations,",
            "\"ai_translations\" => rows(user.ai_translations),",
            "\"coach_chats\" => coach_chats,",
            "\"credit_ledger_entries\" => rows(user.credit_ledger_entries),",
            "\"credit_purchases\" => rows(user.credit_purchases),",
            "\"seera_apply\" => JobApplications.export_for(user),",
            "\"identities\" => identities,",
            "\"exported_at\" => now.iso8601,",
            "JSON.pretty_generate(as_json)",
            "\"seera-data-#{now.to_date.iso8601}.json\"",
            "generation.attributes.merge(\"metadata\" => (generation.metadata || {}).except(\"pdf_data\"))",
            "identity.attributes.slice(\"provider\", \"uid\", \"email\", \"created_at\")",
            "chat.attributes.merge(\"messages\" => chat.messages.sort_by(&:id).map(&:attributes))",
        ] {
            assert!(export.contains(line), "user_data_export.rb: {line}");
        }
        let apply = read("packs/job_applications/app/services/job_applications.rb");
        assert!(apply.contains("\"posting\" => { \"title\" => posting.title, \"company\" => posting.employer.name, \"url\" => posting.url, \"city\" => posting.city }"));
        assert!(apply.contains("{ \"preference\" => Preference.find_by(user:)&.attributes, \"matches\" => matches,\n      \"profile\" => Profile.find_by(user:)&.attributes, \"applications\" => applications, \"disclosures\" => disclosures }"));
        let controller = read("packs/accounts/app/controllers/profiles_controller.rb");
        assert!(controller.contains("send_data export.to_json,\n              filename: export.filename,\n              type: \"application/json\",\n              disposition: \"attachment\""));
        for (table, column) in ENCRYPTED {
            let model = match table {
                "cv_analyses" => "packs/ai_tools/app/models/cv_analysis.rb",
                "cv_imports" => "packs/imports/app/models/cv_import.rb",
                "linkedin_imports" => "packs/imports/app/models/linkedin_import.rb",
                _ => "packs/coach/app/models/coach/message.rb",
            };
            assert!(
                read(model).contains(&format!("encrypts :{column}")),
                "{model}"
            );
        }
        assert!(
            read("packs/resume_builder/app/models/skill.rb")
                .contains("serialize :skill_names, coder: JSON")
        );
    }
}
