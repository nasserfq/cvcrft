//! `CvImportJob` and `LinkedinImportJob` (packs/imports/app/jobs/), as Sidekiq runs them:
//!
//! - `perform(import_id, overage_key = nil)`: the row by id (`find`: `RecordNotFound` raises), a
//!   terminal row left alone, `mark_processing!` (`update!`: written only when the status changes,
//!   after the model's validations), the `extracted_text` decrypted (`encrypts`), one
//!   `AiModel.complete` with the job's prompts (the Ruby file's `<<~PROMPT` heredocs, as ported:
//!   `crate::ported`), temperature 0.3, 8000 tokens and the
//!   job's Jev question; the reply's JSON (`AiModel.json_body`, `JSON.parse`) shaped as
//!   `parse_openai_response` shapes it; then, under the row lock and unless it is terminal by
//!   now, `mark_completed!` (status `completed`, `parsed_data`).
//! - `sidekiq_retry_in`: `AiCircuit.retry_delay(error) || 10 * (count + 1)`.
//! - `sidekiq_retries_exhausted`: `fail_active!(id, error.message)` (refunds the import's
//!   `document_ai` charge) then `refund_overage(id, overage_key)`.
//!
//! An encrypted `extracted_text` Rust cannot read (plain text from before encryption, another
//! key) sends the job back to Rails before anything is written.

#[cfg(test)]
use std::path::Path;
use std::sync::OnceLock;
use std::time::SystemTime;

use regex::Regex;
use serde_json::{Map, Value};
use sqlx::Row;

use super::jobs::Jobs;
use super::{Failure, Outcome};
use crate::effects::pg::timestamp;

/// One of the two import jobs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Import {
    Cv,
    Linkedin,
}

impl Import {
    pub fn from_class(class: &str) -> Option<Self> {
        match class {
            "CvImportJob" => Some(Self::Cv),
            "LinkedinImportJob" => Some(Self::Linkedin),
            _ => None,
        }
    }

    fn table(self) -> &'static str {
        match self {
            Self::Cv => "cv_imports",
            Self::Linkedin => "linkedin_imports",
        }
    }

    /// `charge_key`'s prefix.
    pub fn prefix(self) -> &'static str {
        match self {
            Self::Cv => "cv_import",
            Self::Linkedin => "linkedin_import",
        }
    }

    fn model(self) -> &'static str {
        match self {
            Self::Cv => "CvImport",
            Self::Linkedin => "LinkedinImport",
        }
    }

    /// The column `CvImport` validates (`inclusion: LANGUAGES, allow_nil: true`); LinkedIn has none.
    fn detected_language(self) -> &'static str {
        match self {
            Self::Cv => "i.detected_language",
            Self::Linkedin => "NULL::varchar",
        }
    }

    fn log_tag(self) -> &'static str {
        match self {
            Self::Cv => "CvImport",
            Self::Linkedin => "LinkedinImport",
        }
    }

    /// The job's Ruby file, under the Rails root.
    #[cfg(test)]
    fn path(self) -> &'static str {
        match self {
            Self::Cv => "packs/imports/app/jobs/cv_import_job.rb",
            Self::Linkedin => "packs/imports/app/jobs/linkedin_import_job.rb",
        }
    }

    fn check(self) -> &'static str {
        match self {
            Self::Cv => {
                "Does the output capture the CV in the input faithfully, with nothing invented or left out?"
            }
            Self::Linkedin => {
                "Does the output capture the LinkedIn profile in the input faithfully, with nothing invented or left out?"
            }
        }
    }

    /// The key of the job's prompts in `crate::ported`.
    fn ported_key(self) -> &'static str {
        match self {
            Self::Cv => "cv_import_prompts",
            Self::Linkedin => "linkedin_import_prompts",
        }
    }

    /// The job's two prompts, as ported (`crate::ported`).
    pub fn load(self) -> Result<Prompts, String> {
        let key = self.ported_key();
        Ok(Prompts {
            system: crate::ported::field(key, "system")?,
            user_before: crate::ported::field(key, "user_before")?,
            user_after: crate::ported::field(key, "user_after")?,
        })
    }

    /// The job's two prompts from the Ruby file Rails runs under `root`, for `crate::ported`:
    /// `Err` when the file is not there, its prompts are not plain heredocs Rust reads, or a line
    /// this file mirrors changed.
    #[cfg(test)]
    pub fn read_ruby(self, root: &Path) -> Result<Prompts, String> {
        let path = root.join(self.path());
        let source =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let check = format!("check: \"{}\")", self.check());
        for line in MIRRORED.iter().copied().chain([check.as_str()]) {
            if !source.contains(line) {
                return Err(format!("{}: no longer has `{line}`", self.path()));
            }
        }
        Prompts::read(&source)
    }
}

/// The Ruby lines this file mirrors, in both jobs.
#[cfg(test)]
const MIRRORED: &[&str] = &[
    "sidekiq_options retry: 3, backtrace: true",
    "sidekiq_retry_in { |count, error| AiCircuit.retry_delay(error) || 10 * (count + 1) }",
    "temperature: 0.3, max_tokens: 8000,",
    "return if @import.terminal?",
    "@import.with_lock { @import.mark_completed!(result) unless @import.terminal? }",
];

/// `build_system_prompt` and `build_user_prompt(extracted_text)`'s two halves.
#[derive(Debug)]
pub struct Prompts {
    system: String,
    user_before: String,
    user_after: String,
}

impl Prompts {
    /// What `crate::ported` stores.
    #[cfg(test)]
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "system": self.system,
            "user_before": self.user_before,
            "user_after": self.user_after,
        })
    }

    #[cfg(test)]
    fn read(source: &str) -> Result<Self, String> {
        let system = heredoc(source, "def build_system_prompt\n")?;
        let user = heredoc(source, "def build_user_prompt(extracted_text)\n")?;
        if system.contains("#{") {
            return Err("build_system_prompt interpolates".into());
        }
        let (before, after) = user
            .split_once("#{extracted_text}")
            .ok_or("build_user_prompt without #{extracted_text}")?;
        if after.contains("#{") {
            return Err("build_user_prompt interpolates twice".into());
        }
        Ok(Self {
            system,
            user_before: before.to_string(),
            user_after: after.to_string(),
        })
    }

    pub fn user(&self, extracted_text: &str) -> String {
        format!("{}{extracted_text}{}", self.user_before, self.user_after)
    }
}

/// The `<<~PROMPT ... PROMPT` heredoc right after `def_line`, as Ruby reads it: the least indent
/// of its non-blank lines taken off every line, each line ending in `\n`. `Err` for a backslash
/// (an escape Ruby would read) or a shape this does not read.
#[cfg(test)]
pub(super) fn heredoc(source: &str, def_line: &str) -> Result<String, String> {
    let start = source
        .find(def_line)
        .ok_or_else(|| format!("no {}", def_line.trim()))?
        + def_line.len();
    let rest = &source[start..];
    let mut lines = rest.lines();
    if lines.next().map(str::trim) != Some("<<~PROMPT") {
        return Err(format!("{} is not a <<~PROMPT heredoc", def_line.trim()));
    }
    let mut body: Vec<&str> = Vec::new();
    for line in lines {
        if line.trim() == "PROMPT" {
            let indent = body
                .iter()
                .filter(|l| !l.trim().is_empty())
                .map(|l| l.len() - l.trim_start_matches([' ', '\t']).len())
                .min()
                .unwrap_or(0);
            let text: String = body
                .iter()
                .map(|l| {
                    let lead = l.len() - l.trim_start_matches([' ', '\t']).len();
                    format!("{}\n", &l[lead.min(indent)..])
                })
                .collect();
            if text.contains('\\') {
                return Err(format!("{} holds a backslash", def_line.trim()));
            }
            return Ok(text);
        }
        body.push(line);
    }
    Err(format!("{}: unterminated heredoc", def_line.trim()))
}

/// The id a job was given, as `find` takes it.
pub(super) fn record_id(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => n.as_i64(),
        Value::String(s) if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) => {
            s.parse().ok()
        }
        _ => None,
    }
}

impl Jobs {
    /// `perform(import_id, _overage_key = nil)`.
    pub(super) async fn import(
        &self,
        kind: Import,
        arguments: &[Value],
    ) -> Result<Outcome, Failure> {
        let (Some(id), 1..=2) = (arguments.first().and_then(record_id), arguments.len()) else {
            return Ok(Outcome::Rails("arguments Rust does not read".into()));
        };
        let Ok(ai) = &self.ai else {
            return Ok(Outcome::Rails("no Bedrock settings".into()));
        };
        let Ok(encryption) = &self.encryption else {
            return Ok(Outcome::Rails("no column key".into()));
        };
        let prompts = match self.import_prompts(kind) {
            Ok(prompts) => prompts,
            Err(why) => return Ok(Outcome::Rails(why)),
        };
        let table = kind.table();
        let select = format!(
            "SELECT i.status, i.extracted_text, i.original_filename, {} AS detected_language, \
             EXISTS (SELECT 1 FROM users u WHERE u.id = i.user_id) AS user_exists \
             FROM {table} i WHERE i.id = $1 LIMIT 1",
            kind.detected_language()
        );
        // `table` is one of this file's constants; values are bound.
        let row = sqlx::query(sqlx::AssertSqlSafe(select.as_str()))
            .bind(id)
            .fetch_optional(&self.db)
            .await
            .map_err(Failure::pg)?;
        let Some(row) = row else {
            return Err(Failure::new(
                "ActiveRecord::RecordNotFound",
                format!("Couldn't find {} with 'id'={id}", kind.model()),
            ));
        };
        let status: String = row.get("status");
        if terminal(&status) {
            return Ok(Outcome::Done);
        }
        let stored: Option<String> = row.get("extracted_text");
        let extracted_text = match &stored {
            None => String::new(),
            Some(stored) => match encryption.decrypt(stored) {
                Some(text) => text,
                None => {
                    return Ok(Outcome::Rails("extracted_text Rust cannot decrypt".into()));
                }
            },
        };
        validate(&row)?;
        // `mark_processing!`: `update!(status: "processing")`, a write only when it changes.
        if status != "processing" {
            let update = format!(
                "UPDATE {table} SET status = 'processing', updated_at = $2::timestamp WHERE id = $1"
            );
            sqlx::query(sqlx::AssertSqlSafe(update.as_str()))
                .bind(id)
                .bind(timestamp(SystemTime::now()))
                .execute(&self.db)
                .await
                .map_err(Failure::pg)?;
        }
        let result = async {
            let reply = ai
                .complete(
                    &prompts.system,
                    &prompts.user(&extracted_text),
                    0.3,
                    8000,
                    Some(kind.check()),
                )
                .await?;
            let parsed = match kind {
                Import::Cv => cv_result(reply.content.as_deref())?,
                Import::Linkedin => linkedin_result(reply.content.as_deref())?,
            };
            self.complete_import(kind, id, parsed).await
        }
        .await;
        match result {
            Ok(()) => {
                eprintln!(
                    "worker: [{}] Successfully parsed import {id}",
                    kind.log_tag()
                );
                Ok(Outcome::Done)
            }
            Err(failure) => {
                eprintln!(
                    "worker: [{}] Failed to parse import {id}: {}",
                    kind.log_tag(),
                    failure.message
                );
                Err(failure)
            }
        }
    }

    /// `@import.with_lock { @import.mark_completed!(result) unless @import.terminal? }`.
    async fn complete_import(
        &self,
        kind: Import,
        id: i64,
        parsed: Map<String, Value>,
    ) -> Result<(), Failure> {
        let table = kind.table();
        let mut tx = self.db.begin().await.map_err(Failure::pg)?;
        let select = format!(
            "SELECT i.status, i.original_filename, {} AS detected_language, \
             EXISTS (SELECT 1 FROM users u WHERE u.id = i.user_id) AS user_exists \
             FROM {table} i WHERE i.id = $1 LIMIT 1 FOR UPDATE OF i",
            kind.detected_language()
        );
        let row = sqlx::query(sqlx::AssertSqlSafe(select.as_str()))
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(Failure::pg)?
            .ok_or_else(|| {
                Failure::new(
                    "ActiveRecord::RecordNotFound",
                    format!("Couldn't find {} with 'id'={id}", kind.model()),
                )
            })?;
        let status: String = row.get("status");
        if terminal(&status) {
            return tx.commit().await.map_err(Failure::pg);
        }
        validate(&row)?;
        // CvImport's `mark_completed!` also clears `error_message`.
        let clear = match kind {
            Import::Cv => "error_message = NULL, ",
            Import::Linkedin => "",
        };
        let update = format!(
            "UPDATE {table} SET status = 'completed', parsed_data = $2::jsonb, {clear}\
             updated_at = $3::timestamp WHERE id = $1"
        );
        sqlx::query(sqlx::AssertSqlSafe(update.as_str()))
            .bind(id)
            .bind(Value::Object(parsed).to_string())
            .bind(timestamp(SystemTime::now()))
            .execute(&mut *tx)
            .await
            .map_err(Failure::pg)?;
        tx.commit().await.map_err(Failure::pg)
    }

    /// `sidekiq_retries_exhausted`: `fail_active!(id, error.message)`, then `refund_overage`.
    pub(super) async fn import_exhausted(
        &self,
        kind: Import,
        arguments: &[Value],
        failure: &Failure,
    ) -> Result<(), Failure> {
        let Some(id) = arguments.first().and_then(record_id) else {
            return Ok(());
        };
        self.fail_active(kind.table(), kind.prefix(), id, &failure.message)
            .await?;
        // `refund_overage(import_id, overage_key)`: nothing for a blank key.
        let Some(key) = super::sweeper::present(arguments.get(1)) else {
            return Ok(());
        };
        let select = format!("SELECT user_id, status FROM {} WHERE id = $1", kind.table());
        let row: Option<(i64, String)> = sqlx::query_as(sqlx::AssertSqlSafe(select.as_str()))
            .bind(id)
            .fetch_optional(&self.db)
            .await
            .map_err(Failure::pg)?;
        if let Some((user_id, status)) = row
            && status != "completed"
        {
            if !self.user_exists(user_id).await? {
                return Err(Failure::new(
                    "NoMethodError",
                    "undefined method `id' for nil",
                ));
            }
            self.refund(user_id, "document_ai", &key).await?;
        }
        Ok(())
    }
}

fn terminal(status: &str) -> bool {
    status == "completed" || status == "failed"
}

/// The import's validations (`belongs_to :user`, `status` in `STATUSES`, `original_filename`
/// present), which `update!` runs; Rails raises `RecordInvalid`.
fn validate(row: &sqlx::postgres::PgRow) -> Result<(), Failure> {
    let mut errors = Vec::new();
    if !row.get::<bool, _>("user_exists") {
        errors.push("User must exist");
    }
    let filename: Option<String> = row.get("original_filename");
    if filename.is_none_or(|f| f.trim().is_empty()) {
        errors.push("Original filename can't be blank");
    }
    // `CvImport::LANGUAGES`.
    let language: Option<String> = row.get("detected_language");
    if language.is_some_and(|l| !["en", "ar", "mixed", "unknown"].contains(&l.as_str())) {
        errors.push("Detected language is not included in the list");
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(Failure::new(
            "ActiveRecord::RecordInvalid",
            format!("Validation failed: {}", errors.join(", ")),
        ))
    }
}

/// `AiModel.json_body(content)`.
pub fn json_body(content: Option<&str>) -> String {
    static FENCED: OnceLock<Regex> = OnceLock::new();
    static OPEN: OnceLock<Regex> = OnceLock::new();
    static CLOSE: OnceLock<Regex> = OnceLock::new();
    let text = ruby_strip(content.unwrap_or_default());
    let fenced = FENCED
        .get_or_init(|| Regex::new(r"(?s)```(?:json)?(?-u:\s)*(.*?)(?-u:\s)*```").expect("regex"));
    if let Some(found) = fenced.captures(text) {
        return found[1].to_string();
    }
    let open = OPEN.get_or_init(|| Regex::new(r"\A```(?:json)?(?-u:\s)*").expect("regex"));
    let close = CLOSE.get_or_init(|| Regex::new(r"(?-u:\s)*```\z").expect("regex"));
    let text = open.replace(text, "");
    close.replace(&text, "").into_owned()
}

/// Ruby's `String#strip`: ASCII whitespace (and NUL) off both ends.
pub(super) fn ruby_strip(text: &str) -> &str {
    let is_space = |c: char| matches!(c, ' ' | '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | '\0');
    text.trim_matches(is_space)
}

/// `JSON.parse(json_body)`, with `parse_openai_response`'s message on a parse error.
fn parse_reply(content: Option<&str>) -> Result<Value, Failure> {
    serde_json::from_str(&json_body(content)).map_err(|e| {
        Failure::new(
            "RuntimeError",
            format!("Failed to parse AI response as JSON: {e}"),
        )
    })
}

/// Ruby's `parsed[key]` on what `JSON.parse` gave: a Hash's value, a String's substring, or the
/// error Ruby raises for anything else.
pub(super) fn index(value: &Value, key: &str) -> Result<Option<Value>, Failure> {
    match value {
        Value::Object(map) => Ok(map.get(key).cloned()),
        Value::String(s) => Ok(s.contains(key).then(|| Value::from(key))),
        Value::Array(_) | Value::Number(_) if !matches!(value, Value::Number(n) if n.is_f64()) => {
            Err(Failure::new(
                "TypeError",
                "no implicit conversion of String into Integer",
            ))
        }
        Value::Null => Err(Failure::new(
            "NoMethodError",
            "undefined method `[]' for nil",
        )),
        Value::Bool(b) => Err(Failure::new(
            "NoMethodError",
            format!("undefined method `[]' for {b}"),
        )),
        other => Err(Failure::new(
            "NoMethodError",
            format!(
                "undefined method `[]' for an instance of {}",
                ruby_class(other)
            ),
        )),
    }
}

pub(super) fn ruby_class(value: &Value) -> &'static str {
    match value {
        Value::Null => "NilClass",
        Value::Bool(true) => "TrueClass",
        Value::Bool(false) => "FalseClass",
        Value::Number(n) if n.is_f64() => "Float",
        Value::Number(_) => "Integer",
        Value::String(_) => "String",
        Value::Array(_) => "Array",
        Value::Object(_) => "Hash",
    }
}

/// Ruby truthiness.
pub(super) fn truthy(value: Option<&Value>) -> bool {
    !matches!(value, None | Some(Value::Null | Value::Bool(false)))
}

/// `value || default`.
fn or(value: Option<Value>, default: Value) -> Value {
    if truthy(value.as_ref()) {
        value.unwrap_or(default)
    } else {
        default
    }
}

/// ActiveSupport's `blank?` for JSON values.
pub(super) fn blank(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null | Value::Bool(false)) => true,
        Some(Value::String(s)) => s.chars().all(char::is_whitespace),
        Some(Value::Array(a)) => a.is_empty(),
        Some(Value::Object(o)) => o.is_empty(),
        Some(_) => false,
    }
}

/// `Array(value).reject(&:blank?)`.
fn present_array(value: Option<Value>) -> Value {
    let items: Vec<Value> = match value {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items,
        Some(Value::Object(map)) => map
            .into_iter()
            .map(|(k, v)| Value::Array(vec![Value::from(k), v]))
            .collect(),
        Some(other) => vec![other],
    };
    Value::Array(items.into_iter().filter(|v| !blank(Some(v))).collect())
}

const STRING_FIELDS: [&str; 6] = [
    "complete_name",
    "email",
    "phone_number",
    "city",
    "country",
    "professional_summary",
];

/// `LinkedinImportJob#parse_openai_response`.
fn linkedin_result(content: Option<&str>) -> Result<Map<String, Value>, Failure> {
    let parsed = parse_reply(content)?;
    let mut out = Map::new();
    for field in STRING_FIELDS {
        out.insert(field.into(), or(index(&parsed, field)?, Value::from("")));
    }
    for field in [
        "work_experiences",
        "educations",
        "skills",
        "certifications",
        "languages",
    ] {
        out.insert(
            field.into(),
            or(index(&parsed, field)?, Value::Array(Vec::new())),
        );
    }
    Ok(out)
}

/// `CvImportJob#parse_openai_response`.
fn cv_result(content: Option<&str>) -> Result<Map<String, Value>, Failure> {
    if content.is_none_or(str::is_empty) {
        return Err(Failure::new("RuntimeError", "AI response was empty"));
    }
    let parsed = parse_reply(content)?;
    let mut out = Map::new();
    for field in STRING_FIELDS {
        out.insert(field.into(), or(index(&parsed, field)?, Value::from("")));
    }
    let list = |field: &str| -> Result<Value, Failure> {
        Ok(or(index(&parsed, field)?, Value::Array(Vec::new())))
    };
    out.insert(
        "work_experiences".into(),
        normalize(list("work_experiences")?, |exp| {
            if blank(index(exp, "job_title")?.as_ref()) && blank(index(exp, "company")?.as_ref()) {
                return Ok(None);
            }
            let current = index(exp, "is_current")?;
            let mut m = Map::new();
            m.insert("job_title".into(), or(index(exp, "job_title")?, "".into()));
            m.insert("company".into(), or(index(exp, "company")?, "".into()));
            m.insert(
                "start_date".into(),
                or(index(exp, "start_date")?, "".into()),
            );
            let end = if truthy(current.as_ref()) {
                Value::from("")
            } else {
                or(index(exp, "end_date")?, "".into())
            };
            m.insert("end_date".into(), end);
            m.insert("is_current".into(), or(current, Value::Bool(false)));
            m.insert(
                "responsibilities".into(),
                present_array(index(exp, "responsibilities")?),
            );
            Ok(Some(m))
        })?,
    );
    out.insert(
        "educations".into(),
        normalize(list("educations")?, |edu| {
            if blank(index(edu, "degree")?.as_ref()) && blank(index(edu, "institution")?.as_ref()) {
                return Ok(None);
            }
            let mut m = Map::new();
            for field in ["degree", "institution", "start_date", "end_date", "gpa"] {
                m.insert(field.into(), or(index(edu, field)?, "".into()));
            }
            m.insert(
                "is_current".into(),
                or(index(edu, "is_current")?, Value::Bool(false)),
            );
            Ok(Some(m))
        })?,
    );
    out.insert(
        "skills".into(),
        normalize(list("skills")?, |skill| {
            let names = present_array(index(skill, "skill_names")?);
            let category = index(skill, "category")?;
            if blank(category.as_ref()) || names.as_array().is_some_and(Vec::is_empty) {
                return Ok(None);
            }
            let mut m = Map::new();
            m.insert("category".into(), category.unwrap_or(Value::Null));
            m.insert("skill_names".into(), names);
            Ok(Some(m))
        })?,
    );
    out.insert(
        "certifications".into(),
        normalize(list("certifications")?, |cert| {
            if blank(index(cert, "name")?.as_ref()) {
                return Ok(None);
            }
            let mut m = Map::new();
            for field in ["name", "organization", "date"] {
                m.insert(field.into(), or(index(cert, field)?, "".into()));
            }
            Ok(Some(m))
        })?,
    );
    out.insert(
        "languages".into(),
        normalize(list("languages")?, |lang| {
            if blank(index(lang, "language")?.as_ref()) {
                return Ok(None);
            }
            let mut m = Map::new();
            for field in ["language", "proficiency"] {
                m.insert(field.into(), or(index(lang, field)?, "".into()));
            }
            Ok(Some(m))
        })?,
    );
    Ok(out)
}

/// `items.map { ... }.compact`: an Array's elements (a Hash maps over its pairs), anything else
/// has no `map`.
fn normalize(
    items: Value,
    each: impl Fn(&Value) -> Result<Option<Map<String, Value>>, Failure>,
) -> Result<Value, Failure> {
    let elements: Vec<Value> = match items {
        Value::Array(items) => items,
        Value::Object(map) => map
            .into_iter()
            .map(|(k, v)| Value::Array(vec![Value::from(k), v]))
            .collect(),
        other => {
            return Err(Failure::new(
                "NoMethodError",
                format!(
                    "undefined method `map' for an instance of {}",
                    ruby_class(&other)
                ),
            ));
        }
    };
    let mut out = Vec::new();
    for element in &elements {
        if let Some(m) = each(element)? {
            out.push(Value::Object(m));
        }
    }
    Ok(Value::Array(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn root() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    #[test]
    fn reads_both_jobs_prompts() {
        for kind in [Import::Cv, Import::Linkedin] {
            let prompts = kind.load().unwrap();
            assert!(
                prompts.system.starts_with("You are an expert"),
                "{}",
                prompts.system
            );
            assert!(prompts.system.ends_with("}\n"));
            let user = prompts.user("TEXT");
            assert!(user.contains("---\nTEXT\n---\n"), "{user}");
            assert!(user.starts_with("Parse the following"));
        }
        let linkedin = Import::Linkedin.load().unwrap();
        assert!(
            linkedin
                .system
                .contains("\n  \"complete_name\": \"Full Name\",\n")
        );
    }

    /// The Ruby lines this file mirrors, as they stand.
    #[test]
    fn mirrors_the_ruby_jobs_and_models() {
        for kind in [Import::Cv, Import::Linkedin] {
            let job = std::fs::read_to_string(root().join(kind.path())).unwrap();
            for line in MIRRORED {
                assert!(job.contains(line), "{kind:?}: {line}");
            }
            assert!(job.contains(&format!("check: \"{}\")", kind.check())));
        }
        let cv = include_str!("../../../../packs/imports/app/models/cv_import.rb");
        assert!(cv.contains("LANGUAGES = %w[en ar mixed unknown]"));
        assert!(
            cv.contains("update!(status: \"completed\", parsed_data: data, error_message: nil)")
        );
        let linkedin = include_str!("../../../../packs/imports/app/models/linkedin_import.rb");
        assert!(linkedin.contains("update!(status: \"completed\", parsed_data: data)\n"));
        for model in [cv, linkedin] {
            assert!(model.contains("TERMINAL_STATUSES = %w[completed failed]"));
            assert!(model.contains("validates :original_filename, presence: true"));
        }
    }

    #[test]
    fn reads_heredocs_as_ruby_does() {
        let source = "  def build_system_prompt\n    <<~PROMPT\n      a\n        b\n\n      c\n    PROMPT\n  end\n";
        assert_eq!(
            heredoc(source, "def build_system_prompt\n").unwrap(),
            "a\n  b\n\nc\n"
        );
        let escaped = "  def build_system_prompt\n    <<~PROMPT\n      a\\n\n    PROMPT\n";
        assert!(heredoc(escaped, "def build_system_prompt\n").is_err());
    }

    #[test]
    fn takes_json_out_of_replies_as_ai_model_does() {
        assert_eq!(json_body(Some("```json\n{\"a\":1}\n```")), "{\"a\":1}");
        assert_eq!(json_body(Some("Here:\n```\n{}\n``` done")), "{}");
        assert_eq!(json_body(Some("```json\n{\"a\":1")), "{\"a\":1");
        assert_eq!(json_body(Some("  {\"a\":1}  ")), "{\"a\":1}");
        assert_eq!(json_body(None), "");
    }

    #[test]
    fn shapes_linkedin_replies() {
        let out = linkedin_result(Some(
            r#"{"complete_name":"Sara","skills":null,"email":false}"#,
        ))
        .unwrap();
        assert_eq!(out["complete_name"], "Sara");
        assert_eq!(out["email"], "");
        assert_eq!(out["skills"], json!([]));
        assert_eq!(out.len(), 11);
        assert!(
            linkedin_result(Some("nope"))
                .unwrap_err()
                .message
                .starts_with("Failed to parse AI response as JSON: ")
        );
        assert_eq!(linkedin_result(Some("[1]")).unwrap_err().class, "TypeError");
        assert_eq!(
            linkedin_result(Some("null")).unwrap_err().class,
            "NoMethodError"
        );
    }

    #[test]
    fn shapes_cv_replies() {
        let reply = r#"{"complete_name":"Sara",
          "work_experiences":[{"job_title":"PM","is_current":true,"end_date":"2024","responsibilities":["a"," ",null]},{"job_title":" ","company":""}],
          "educations":[{"degree":"BSc"}],
          "skills":[{"category":"Tech","skill_names":["Go",""]},{"category":"","skill_names":["x"]},{"category":"Soft","skill_names":[]}],
          "certifications":[{"name":"AWS"},{"name":""}],
          "languages":[{"language":"Arabic","proficiency":"Native"}]}"#;
        let out = cv_result(Some(reply)).unwrap();
        assert_eq!(
            Value::Object(out),
            json!({
                "complete_name":"Sara","email":"","phone_number":"","city":"","country":"","professional_summary":"",
                "work_experiences":[{"job_title":"PM","company":"","start_date":"","end_date":"","is_current":true,"responsibilities":["a"]}],
                "educations":[{"degree":"BSc","institution":"","start_date":"","end_date":"","gpa":"","is_current":false}],
                "skills":[{"category":"Tech","skill_names":["Go"]}],
                "certifications":[{"name":"AWS","organization":"","date":""}],
                "languages":[{"language":"Arabic","proficiency":"Native"}]
            })
        );
        assert_eq!(
            cv_result(Some("")).unwrap_err().message,
            "AI response was empty"
        );
        assert_eq!(
            cv_result(None).unwrap_err().message,
            "AI response was empty"
        );
        assert_eq!(
            cv_result(Some(r#"{"skills":"x"}"#)).unwrap_err().class,
            "NoMethodError"
        );
    }
}
