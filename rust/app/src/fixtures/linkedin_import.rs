//! The recording state of the LinkedIn import pages and upload (rust/README.md; was
//! rust/fixtures/linkedin_import.rb): their users, imports, rate limits and jobs. Touches only
//! the users under @li5.rust.test (ids 3_000_000_351..), their imports and ledger entries, the
//! imports past FIRST_ROW_ID, the cache's `production:rate-limit:linkedin_imports:` entries and
//! the LinkedinImportJob jobs of those imports.

use serde_json::{Value, json};

use super::{
    Key, PASSWORD, Redis, Result, cache_database, cache_insert, checks, database, dig,
    encrypted_row, encryption_key, envelope, indented, join_ids, lines, now_nanos, parse_job,
    parse_job_strict, psql, quote, rate_limits, timing, to_f, to_i, to_json,
};

const DOMAIN: &str = "li5.rust.test";
const FIRST_ID: i64 = 3_000_000_351;
/// The seeded imports (show cases) start here; the rows the uploads create at FIRST_ROW_ID.
const FIRST_IMPORT_ID: i64 = 3_000_069_001;
pub(super) const FIRST_ROW_ID: i64 = 3_000_070_000;
const CREATED: &str = "2026-11-03 10:20:30.123456";
/// The user an earlier LinkedIn import charged a credit: Rails keeps their uploads.
const LEDGER_USER: &str = "up-ledger";
const JOB_CLASS: &str = "LinkedinImportJob";

fn data() -> Value {
    json!({
        "complete_name": "سارة <أحمد> & Co", "email": "sara@example.test", "phone_number": "+966500000000",
        "city": "الرياض", "country": "SA", "professional_summary": "مهندسة 'برمجيات'\nLine \"two\" </script>",
        "work_experiences": [
            { "job_title": "Engineer", "company": "Acme", "start_date": "2020-01", "end_date": null, "is_current": true,
              "responsibilities": ["Built the API", "Led the team \u{2028} ok"] }
        ],
        "educations": [{ "degree": "BSc", "institution": "KSU", "start_date": "2014", "end_date": "2018", "gpa": "4.5",
                         "is_current": false }],
        "skills": [{ "category": "Languages", "skill_names": ["Ruby", "Rust"] }],
        "certifications": [],
        "languages": [{ "language": "Arabic", "proficiency": "Native" }],
        "years": 10
    })
}

/// name, locale, document_ai_count, rate-limit count, imports (key, status, parsed_data as JSON text).
type User = (
    &'static str,
    &'static str,
    i64,
    Option<i64>,
    Vec<(&'static str, &'static str, Option<String>)>,
);

fn users() -> Vec<User> {
    let data = data();
    let text = |s: &str| Some(s.to_string());
    let page_en = json!({ "complete_name": data["complete_name"], "skills": data["skills"] });
    let none = Vec::new;
    vec![
        // The pages.
        (
            "page-ar",
            "ar",
            0,
            None,
            vec![
                ("done", "completed", Some(to_json(&data))),
                ("busy", "processing", text("{}")),
                ("failed", "failed", text("{}")),
                ("pending", "pending", text("{}")),
                ("nil", "completed", None),
                ("float", "completed", text(r#"{"score": 0.5}"#)),
                ("empty", "completed", text("{}")),
            ],
        ),
        (
            "page-en",
            "en",
            0,
            None,
            vec![("done", "completed", Some(to_json(&page_en)))],
        ),
        // The uploads.
        ("up-ok", "ar", 2, None, none()),
        ("up-en", "en", 0, None, none()),
        ("up-html", "ar", 0, None, none()),
        ("up-fetch", "ar", 0, None, none()),
        ("up-arabic", "ar", 0, None, none()),
        ("up-blank", "en", 0, None, none()),
        ("up-last", "ar", 19, None, none()),
        ("up-limit", "en", 20, None, none()),
        ("up-limit-html", "ar", 20, None, none()),
        ("up-limited", "ar", 0, Some(5), none()),
        ("up-limited-html", "ar", 0, Some(5), none()),
        ("up-under-limit", "ar", 0, Some(4), none()),
        ("up-rotated", "ar", 0, None, none()),
        ("up-corrupt", "ar", 0, None, none()),
        ("up-no-file", "ar", 0, None, none()),
        ("up-ledger", "ar", 0, None, none()),
        ("up-bad-token", "ar", 0, None, none()),
        ("up-analytics", "ar", 0, None, none()),
        ("up-traced", "ar", 0, None, none()),
    ]
}

fn id_of(users: &[User], name: &str) -> i64 {
    FIRST_ID
        + users
            .iter()
            .position(|u| u.0 == name)
            .expect("a user of this file") as i64
}

fn ids(users: &[User]) -> Vec<i64> {
    (0..users.len() as i64).map(|i| FIRST_ID + i).collect()
}

/// A job of the uploads' imports (`args[0]` past FIRST_ROW_ID).
fn ours(job: &Value) -> bool {
    dig(job, &[Key::Name("class")]).as_str() == Some(JOB_CLASS)
        && to_i(dig(job, &[Key::Name("args"), Key::Index(0)])) >= FIRST_ROW_ID
}

pub fn reset() -> Result<()> {
    let users = users();
    let list = join_ids(&ids(&users));
    let mut sql = String::from("BEGIN;\n");
    sql += &format!(
        "DELETE FROM linkedin_imports WHERE user_id IN ({list}) OR id >= {FIRST_ROW_ID};\n"
    );
    sql += &format!("DELETE FROM credit_ledger_entries WHERE user_id IN ({list});\n");
    sql += &format!("DELETE FROM users WHERE id IN ({list}) OR email LIKE '%@{DOMAIN}';\n");
    let mut import_id = FIRST_IMPORT_ID;
    for (name, locale, count, _, imports) in &users {
        let uid = id_of(&users, name);
        sql += &format!(
            "INSERT INTO users (id, email, name, encrypted_password, locale, document_ai_count, created_at, updated_at) \
             VALUES ({uid}, '{name}@{DOMAIN}', 'LI5 {name}', '{PASSWORD}', '{locale}', {count}, \
             '{CREATED}', '{CREATED}');\n"
        );
        for (_, status, data) in imports {
            sql += &format!(
                "INSERT INTO linkedin_imports (id, user_id, status, original_filename, parsed_data, error_message, \
                 created_at, updated_at) VALUES ({import_id}, {uid}, '{status}', 'Profile.pdf', \
                 {}, {}, \
                 '{CREATED}', '{CREATED}');\n",
                data.as_deref().map_or("NULL".into(), quote),
                if *status == "failed" {
                    "'timed <out>'"
                } else {
                    "NULL"
                }
            );
            import_id += 1;
        }
    }
    let ledger = id_of(&users, LEDGER_USER);
    sql += &format!(
        "INSERT INTO credit_ledger_entries (user_id, amount, balance_after, reason, idempotency_key, metadata, \
         created_at, updated_at) VALUES ({ledger}, -2, 0, 'overage_document_ai', \
         'overage:document_ai:{ledger}:linkedin_import:1', '{{}}', '{CREATED}', '{CREATED}');\n"
    );
    sql += &format!("SELECT setval('linkedin_imports_id_seq', {FIRST_ROW_ID}, false);\n");
    sql += "COMMIT;\n";
    psql(&database()?, &sql)?;

    let now = to_f(now_nanos());
    let mut cache = String::from(
        "BEGIN;\nDELETE FROM solid_cache_entries WHERE key LIKE 'production:rate-limit:linkedin_imports:%'::bytea;\n",
    );
    for (name, _, _, limited, _) in &users {
        let Some(count) = limited else { continue };
        let key = format!(
            "production:rate-limit:linkedin_imports:linkedin-import:{}",
            id_of(&users, name)
        );
        cache += &cache_insert(&key, *count, now + 3600.0)?;
    }
    cache += "COMMIT;\n";
    psql(&cache_database()?, &cache)?;

    Redis::open()?.remove_jobs("default", |raw| {
        ours(&parse_job(raw).unwrap_or(Value::Null))
    })
}

pub fn dump() -> Result<Vec<String>> {
    let users = users();
    let db = database()?;
    let list = join_ids(&ids(&users));
    let mut out = vec!["linkedin import users:".to_string()];
    indented(
        &mut out,
        &psql(
            &db,
            &format!(
                "SELECT email, document_ai_count, credit_balance, updated_at = created_at FROM users WHERE id IN ({list}) ORDER BY id\n"
            ),
        )?,
    );
    out.push("linkedin import rows:".into());
    let key = encryption_key();
    let rows = psql(
        &db,
        &format!(
            "SELECT i.id - {FIRST_IMPORT_ID}, u.email, i.status, i.original_filename, i.parsed_data::text, i.error_message,
                    i.resume_id, i.job_id, i.created_at = i.updated_at, i.extracted_text
             FROM linkedin_imports i JOIN users u ON u.id = i.user_id WHERE i.user_id IN ({list}) ORDER BY i.id\n"
        ),
    )?;
    out.extend(lines(&rows).map(|line| format!("  {}", encrypted_row(&key, line, true))));
    out.push("linkedin import ledger:".into());
    indented(
        &mut out,
        &psql(
            &db,
            &format!(
                "SELECT u.email, e.amount, e.balance_after, e.reason, e.idempotency_key, e.metadata::text
                 FROM credit_ledger_entries e JOIN users u ON u.id = e.user_id WHERE e.user_id IN ({list}) ORDER BY e.id\n"
            ),
        )?,
    );
    // No "still live": an entry lives a minute, and the later cases run at other speeds in record and replay.
    out.push("linkedin import rate limits:".into());
    for limit in rate_limits("key LIKE 'production:rate-limit:linkedin_imports:%'::bytea")? {
        out.push(limit.line(""));
    }
    out.push("linkedin import jobs:".into());
    for raw in Redis::open()?.lrange("queue:default")?.iter().rev() {
        let job = parse_job_strict(raw)?;
        if ours(&job) {
            out.push(format!("  {}", upload_job(&job, FIRST_ROW_ID)));
        }
    }
    Ok(out)
}

/// An upload's job (LinkedinImportJob, CvImportJob, CvAnalysisJob): its envelope, its arguments
/// with the row id counted from `first_row`, and the timing checks.
pub(super) fn upload_job(job: &Value, first_row: i64) -> String {
    let args = dig(job, &[Key::Name("args")])
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut shown = Vec::with_capacity(args.len());
    if let Some(first) = args.first() {
        shown.push(match super::as_integer(first) {
            Some(id) => json!(id - first_row),
            None => json!(first.as_f64().unwrap_or(0.0) - first_row as f64),
        });
        shown.extend(args[1..].iter().cloned());
    }
    let mut items = envelope(job);
    items.push(("args", to_json(&Value::Array(shown))));
    items.extend(timing(job));
    checks(&items)
}
