//! The recording state of the CV uploads (rust/README.md; was rust/fixtures/upload_writes.rb):
//! their users, rate limits, rows and jobs. Touches only the users under @up4b.rust.test (ids
//! 3_000_000_751..), their imports, analyses and ledger entries, the rows past FIRST_ROW_ID, the
//! cache's `production:rate-limit:cv_imports:` and `production:rate-limit:cv_analyses:` entries
//! and the CvImportJob and CvAnalysisJob jobs of those rows.

use serde_json::Value;

use super::linkedin_import::upload_job;
use super::{
    Key, PASSWORD, Redis, Result, cache_database, cache_insert, database, dig, encrypted_row,
    encryption_key, indented, join_ids, lines, now_nanos, parse_job, parse_job_strict, psql,
    rate_limits, to_f, to_i,
};

const DOMAIN: &str = "up4b.rust.test";
const FIRST_ID: i64 = 3_000_000_751;
/// The rows the requests create start here (both tables); reset deletes past it.
const FIRST_ROW_ID: i64 = 3_000_060_000;
const CREATED: &str = "2026-11-03 10:20:30.123456";
/// The user whose earlier import was charged a credit: Rails keeps their uploads.
const LEDGER_USER: &str = "imp-ledger";
const JOB_CLASSES: [&str; 2] = ["CvImportJob", "CvAnalysisJob"];

/// name, locale, document_ai_count, rate-limit count (import, analysis).
const USERS: [(&str, &str, i64, Option<i64>); 27] = [
    ("imp-ok", "ar", 2, None),
    ("imp-en", "en", 0, None),
    ("imp-arabic", "ar", 0, None),
    ("imp-mixed", "en", 0, None),
    ("imp-last", "ar", 19, None),
    ("imp-limit", "en", 20, None),
    ("imp-limited", "ar", 0, Some(5)),
    ("imp-under-limit", "ar", 0, Some(4)),
    ("imp-type", "ar", 0, None),
    ("imp-rotated", "ar", 0, None),
    ("imp-corrupt", "ar", 0, None),
    ("imp-blank", "ar", 0, None),
    ("imp-no-file", "ar", 0, None),
    ("imp-ledger", "ar", 20, None),
    ("imp-bad-token", "ar", 0, None),
    ("imp-analytics", "ar", 0, None),
    ("imp-traced", "ar", 0, None),
    ("an-ok", "en", 3, None),
    ("an-ar", "ar", 0, None),
    ("an-html", "ar", 0, None),
    ("an-blank", "en", 0, None),
    ("an-blank-html", "ar", 0, None),
    ("an-limit", "en", 20, None),
    ("an-limit-html", "ar", 20, None),
    ("an-limited", "ar", 0, Some(5)),
    ("an-language", "ar", 0, None),
    ("an-rotated", "en", 0, None),
];

fn id(name: &str) -> i64 {
    FIRST_ID
        + USERS
            .iter()
            .position(|u| u.0 == name)
            .expect("a user of this file") as i64
}

fn ids() -> Vec<i64> {
    USERS.iter().map(|u| id(u.0)).collect()
}

fn ours(job: &Value) -> bool {
    dig(job, &[Key::Name("class")])
        .as_str()
        .is_some_and(|class| JOB_CLASSES.contains(&class))
        && to_i(dig(job, &[Key::Name("args"), Key::Index(0)])) >= FIRST_ROW_ID
}

pub fn reset() -> Result<()> {
    let list = join_ids(&ids());
    let mut sql = String::from("BEGIN;\n");
    sql += &format!("DELETE FROM cv_imports WHERE user_id IN ({list}) OR id >= {FIRST_ROW_ID};\n");
    sql += &format!("DELETE FROM cv_analyses WHERE user_id IN ({list}) OR id >= {FIRST_ROW_ID};\n");
    sql += &format!("DELETE FROM credit_ledger_entries WHERE user_id IN ({list});\n");
    sql += &format!("DELETE FROM users WHERE id IN ({list}) OR email LIKE '%@{DOMAIN}';\n");
    for (name, locale, count, _) in USERS {
        sql += &format!(
            "INSERT INTO users (id, email, name, encrypted_password, locale, document_ai_count, created_at, updated_at) \
             VALUES ({}, '{name}@{DOMAIN}', 'UP4B {name}', '{PASSWORD}', '{locale}', {count}, \
             '{CREATED}', '{CREATED}');\n",
            id(name)
        );
    }
    let ledger = id(LEDGER_USER);
    sql += &format!(
        "INSERT INTO credit_ledger_entries (user_id, amount, balance_after, reason, idempotency_key, metadata, \
         created_at, updated_at) VALUES ({ledger}, -2, 0, 'overage_document_ai', \
         'overage:document_ai:{ledger}:cv_import:1', '{{}}', '{CREATED}', '{CREATED}');\n"
    );
    sql += &format!("SELECT setval('cv_imports_id_seq', {FIRST_ROW_ID}, false);\n");
    sql += &format!("SELECT setval('cv_analyses_id_seq', {FIRST_ROW_ID}, false);\n");
    sql += "COMMIT;\n";
    psql(&database()?, &sql)?;

    let now = to_f(now_nanos());
    let mut cache = String::from(
        "BEGIN;\nDELETE FROM solid_cache_entries WHERE key LIKE 'production:rate-limit:cv_imports:%'::bytea \
         OR key LIKE 'production:rate-limit:cv_analyses:%'::bytea;\n",
    );
    for (name, _, _, limited) in USERS {
        let Some(count) = limited else { continue };
        let scope = if name.starts_with("imp-") {
            "cv_imports:cv-import"
        } else {
            "cv_analyses:cv-analysis"
        };
        let key = format!("production:rate-limit:{scope}:{}", id(name));
        cache += &cache_insert(&key, count, now + 3600.0)?;
    }
    cache += "COMMIT;\n";
    psql(&cache_database()?, &cache)?;

    Redis::open()?.remove_jobs("default", |raw| {
        ours(&parse_job(raw).unwrap_or(Value::Null))
    })
}

pub fn dump() -> Result<Vec<String>> {
    let db = database()?;
    let list = join_ids(&ids());
    let key = encryption_key();
    let mut out = vec!["upload writes users:".to_string()];
    indented(
        &mut out,
        &psql(
            &db,
            &format!(
                "SELECT email, document_ai_count, updated_at = created_at FROM users WHERE id IN ({list}) ORDER BY id\n"
            ),
        )?,
    );
    out.push("upload writes imports:".into());
    let rows = psql(
        &db,
        &format!(
            "SELECT i.id - {FIRST_ROW_ID}, u.email, i.status, i.original_filename, i.detected_language, i.parsed_data::text,
                    i.error_message, i.resume_id, i.job_id, i.created_at = i.updated_at, i.extracted_text
             FROM cv_imports i JOIN users u ON u.id = i.user_id WHERE i.user_id IN ({list}) ORDER BY i.id\n"
        ),
    )?;
    out.extend(lines(&rows).map(|line| format!("  {}", encrypted_row(&key, line, true))));
    out.push("upload writes analyses:".into());
    let rows = psql(
        &db,
        &format!(
            "SELECT a.id - {FIRST_ROW_ID}, u.email, a.status, a.original_filename, a.target_job, a.target_industry, a.language,
                    a.analysis_results::text, a.metadata::text, a.progress, a.ai_model, a.tokens_used, a.error_message,
                    a.created_at = a.updated_at, a.extracted_text
             FROM cv_analyses a JOIN users u ON u.id = a.user_id WHERE a.user_id IN ({list}) ORDER BY a.id\n"
        ),
    )?;
    out.extend(lines(&rows).map(|line| format!("  {}", encrypted_row(&key, line, true))));
    // No "still live": an entry lives a minute, and the later cases run at other speeds in record and replay.
    out.push("upload writes rate limits:".into());
    for limit in rate_limits(
        "key LIKE 'production:rate-limit:cv_imports:%'::bytea
         OR key LIKE 'production:rate-limit:cv_analyses:%'::bytea",
    )? {
        out.push(limit.line(""));
    }
    out.push("upload writes jobs:".into());
    for raw in Redis::open()?.lrange("queue:default")?.iter().rev() {
        let job = parse_job_strict(raw)?;
        if ours(&job) {
            out.push(format!("  {}", upload_job(&job, FIRST_ROW_ID)));
        }
    }
    Ok(out)
}
