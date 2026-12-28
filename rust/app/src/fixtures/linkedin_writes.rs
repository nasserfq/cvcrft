//! The recording state of the LinkedIn import writes that read no PDF (rust/README.md, AI
//! requests: LinkedIn import writes; was rust/fixtures/linkedin_writes.rb): their users, imports
//! and résumés. Touches only the users under @li4b.rust.test (ids 3_000_000_951..), their résumés
//! and LinkedIn imports.

use std::sync::LazyLock;

use serde_json::{Value, json};

use super::{PASSWORD, Result, database, indented, join_ids, psql, quote, to_json};

const DOMAIN: &str = "li4b.rust.test";
const FIRST_ID: i64 = 3_000_000_951;
const FIRST_IMPORT_ID: i64 = 3_000_040_001;
const CREATED: &str = "2026-11-03 10:20:30.123456";

fn data() -> Value {
    json!({
        "complete_name": "سارة أحمد", "email": "sara@example.test", "phone_number": "+966500000000",
        "city": "الرياض", "country": "SA", "professional_summary": "مهندسة <برمجيات> & بيانات",
        "work_experiences": [
            { "job_title": "Engineer", "company": "Acme", "start_date": "2020-01", "end_date": "", "is_current": true,
              "responsibilities": ["Built the API", "Led the team"] }
        ],
        "educations": [{ "degree": "BSc", "institution": "KSU", "start_date": "2014", "end_date": "2018", "gpa": "4.5",
                         "is_current": false }],
        "skills": [{ "category": "Languages", "skill_names": ["Ruby", "Rust"] }],
        "certifications": [],
        "languages": [{ "language": "Arabic", "proficiency": "Native" }]
    })
}

/// A seeded import: status, parsed_data, original_filename, with a résumé.
struct Import {
    status: &'static str,
    data: Value,
    filename: Option<&'static str>,
    with_resume: bool,
}

/// name, locale, its import (each user has one at most, key "a").
static USERS: LazyLock<Vec<(&'static str, &'static str, Option<Import>)>> = LazyLock::new(|| {
    let import = |status, data, filename, with_resume| {
        Some(Import {
            status,
            data,
            filename,
            with_resume,
        })
    };
    let mut float = data();
    float["score"] = json!(3.5);
    vec![
        (
            "li-update",
            "ar",
            import("completed", data(), Some("profile.pdf"), false),
        ),
        (
            "li-update-en",
            "en",
            import("completed", json!({}), Some("profile.pdf"), false),
        ),
        (
            "li-update-same",
            "ar",
            import("completed", data(), Some("profile.pdf"), false),
        ),
        (
            "li-update-pending",
            "ar",
            import("processing", json!({}), Some("profile.pdf"), false),
        ),
        (
            "li-update-float",
            "ar",
            import("completed", float, Some("profile.pdf"), false),
        ),
        (
            "li-update-missing",
            "ar",
            import("completed", data(), Some("profile.pdf"), false),
        ),
        (
            "li-update-hash",
            "ar",
            import("completed", data(), Some("profile.pdf"), false),
        ),
        (
            "li-update-no-filename",
            "ar",
            import("completed", data(), None, false),
        ),
        ("li-update-other", "ar", None),
        (
            "li-save-existing",
            "ar",
            import("completed", data(), Some("profile.pdf"), true),
        ),
        (
            "li-save-pending",
            "en",
            import("pending", json!({}), Some("profile.pdf"), false),
        ),
        (
            "li-destroy",
            "ar",
            import("failed", json!({}), Some("profile.pdf"), false),
        ),
        ("li-destroy-other", "en", None),
    ]
});

fn ids() -> Vec<i64> {
    (0..USERS.len() as i64).map(|i| FIRST_ID + i).collect()
}

pub fn reset() -> Result<()> {
    let list = join_ids(&ids());
    let mut sql = String::from("BEGIN;\n");
    sql += &format!("DELETE FROM linkedin_imports WHERE user_id IN ({list});\n");
    sql += &format!("DELETE FROM resumes WHERE user_id IN ({list});\n");
    sql += &format!("DELETE FROM users WHERE id IN ({list}) OR email LIKE '%@{DOMAIN}';\n");
    let mut import_id = FIRST_IMPORT_ID;
    for (i, (name, locale, import)) in USERS.iter().enumerate() {
        let uid = FIRST_ID + i as i64;
        let resume_id = uid + 100;
        sql += &format!(
            "INSERT INTO users (id, email, name, encrypted_password, locale, created_at, updated_at) VALUES \
             ({uid}, '{name}@{DOMAIN}', 'LI4B {name}', '{PASSWORD}', '{locale}', '{CREATED}', '{CREATED}');\n"
        );
        let Some(import) = import else { continue };
        if import.with_resume {
            sql += &format!(
                "INSERT INTO resumes (id, user_id, title, complete_name, email, is_draft, source, created_at, updated_at) VALUES \
                 ({resume_id}, {uid}, 'LI4B CV', 'LI4B {name}', '{name}@{DOMAIN}', false, 'linkedin', \
                 '{CREATED}', '{CREATED}');\n"
            );
        }
        sql += &format!(
            "INSERT INTO linkedin_imports (id, user_id, status, original_filename, parsed_data, resume_id, created_at, \
             updated_at) VALUES ({import_id}, {uid}, '{}', \
             {}, {}, \
             {}, '{CREATED}', '{CREATED}');\n",
            import.status,
            import.filename.map_or("NULL".into(), |f| format!("'{f}'")),
            quote(&to_json(&import.data)),
            if import.with_resume {
                resume_id.to_string()
            } else {
                "NULL".into()
            }
        );
        import_id += 1;
    }
    sql += "COMMIT;\n";
    psql(&database()?, &sql).map(drop)
}

pub fn dump() -> Result<Vec<String>> {
    let db = database()?;
    let list = join_ids(&ids());
    let mut out = vec!["linkedin writes imports:".to_string()];
    indented(
        &mut out,
        &psql(
            &db,
            &format!(
                "SELECT i.id - {FIRST_IMPORT_ID}, u.email, i.status, i.original_filename, i.parsed_data::text,
                        i.resume_id - u.id, i.extracted_text IS NULL, i.updated_at = i.created_at, i.updated_at > '2026-11-04'
                 FROM linkedin_imports i JOIN users u ON u.id = i.user_id
                 WHERE i.user_id IN ({list}) ORDER BY i.id\n"
            ),
        )?,
    );
    out.push("linkedin writes resumes:".into());
    indented(
        &mut out,
        &psql(
            &db,
            &format!(
                "SELECT r.id - u.id, u.email, r.title, r.source FROM resumes r JOIN users u ON u.id = r.user_id
                 WHERE r.user_id IN ({list}) ORDER BY r.id\n"
            ),
        )?,
    );
    Ok(out)
}
