//! The recording state of the account's small routes (rust/README.md, Account; was
//! rust/fixtures/account.rb): /up, /auth/status, the language switch, /api/translation_limit,
//! /api/redeem_coupon, the profile page, its PDPL export and the account deletion. Touches only
//! the users under @acct.rust.test (ids 3_000_000_431..), their rows (ids 3_000_110_001..), the
//! OTP codes sent to them and their coupon API rate limits. The coupon redemptions in Redis are
//! `buy`'s (it clears and prints every code's set).

use super::{PASSWORD, Result, bytea, cache_database, database, indented, join_ids, psql, quote};

const DOMAIN: &str = "acct.rust.test";
const FIRST_ID: i64 = 3_000_000_431;
const FIRST_ROW_ID: i64 = 3_000_110_001;
const CREATED: &str = "2026-11-01 08:09:10.123456";
/// name, locale, display name, rows.
const USERS: [(&str, &str, Option<&str>, bool); 6] = [
    ("full", "ar", Some("سارة <أحمد> بن علي"), true),
    ("empty", "en", None, false),
    ("locale", "ar", Some("Lina"), false),
    ("coupon", "en", Some("Coupon Tester"), false),
    ("delete", "ar", Some("Delete Me"), true),
    ("delete-bad", "en", Some("Keep Me"), true),
];

fn index(name: &str) -> i64 {
    USERS
        .iter()
        .position(|u| u.0 == name)
        .expect("a user of this file") as i64
}

fn id(name: &str) -> i64 {
    FIRST_ID + index(name)
}

fn ids() -> Vec<i64> {
    USERS.iter().map(|u| id(u.0)).collect()
}

fn email(name: &str) -> String {
    format!("{name}@{DOMAIN}")
}

fn row(name: &str, n: i64) -> i64 {
    FIRST_ROW_ID + index(name) * 50 + n
}

fn rate_keys() -> String {
    ids()
        .iter()
        .map(|id| bytea(&format!("production:rate-limit:api/coupons:coupon:{id}")))
        .collect::<Vec<_>>()
        .join(", ")
}

fn q(value: Option<&str>) -> String {
    value.map_or("NULL".into(), quote)
}

/// A seeded generation: row number, résumé, status, model, metadata, created and updated at.
type Generation = (
    i64,
    Option<i64>,
    &'static str,
    &'static str,
    Option<&'static str>,
    &'static str,
);

fn rows_sql(name: &str) -> String {
    let uid = id(name);
    let t = format!("'{CREATED}'");
    let resume = row(name, 1);
    let draft = row(name, 2);
    let mut sql = String::new();
    sql += &format!(
        "INSERT INTO user_identities (id, user_id, provider, uid, created_at, updated_at) VALUES \
         ({}, {uid}, 'google_oauth2', 'acct-{name}', {t}, {t});\n",
        row(name, 3)
    );
    sql += &format!(
        "INSERT INTO resumes (id, user_id, complete_name, email, professional_summary, is_draft, created_at, updated_at) VALUES \
         ({resume}, {uid}, 'سارة & <Co>', 'sara@example.test', E'Line one\\nline \"two\" </script>', false, {t}, {t}), \
         ({draft}, {uid}, NULL, NULL, NULL, true, {t}, '2026-11-02 09:10:11'), \
         ({}, {uid}, '   ', NULL, NULL, false, '2026-11-01 08:09:11', {t});\n",
        row(name, 4)
    );
    for (i, table) in [
        "work_experiences",
        "educations",
        "certifications",
        "languages",
    ]
    .iter()
    .enumerate()
    {
        sql += &format!(
            "INSERT INTO {table} (id, resume_id, created_at, updated_at) VALUES ({}, {resume}, {t}, {t});\n",
            row(name, 10 + i as i64)
        );
    }
    sql += &format!(
        "INSERT INTO skills (id, resume_id, name, skill_names, created_at, updated_at) VALUES \
         ({}, {resume}, 'Languages', '[\"Ruby\",\"Rust\"]', {t}, {t});\n",
        row(name, 15)
    );
    sql += &format!(
        "INSERT INTO ai_translations (id, user_id, resume_id, status, metadata, created_at, updated_at) VALUES \
         ({}, {uid}, {resume}, 'completed', '{{\"professional_summary\": true}}', {t}, {t}), \
         ({}, {uid}, NULL, 'failed', NULL, {t}, {t});\n",
        row(name, 16),
        row(name, 17)
    );
    let gens: [Generation; 6] = [
        (
            20,
            Some(resume),
            "completed",
            "cv_builder",
            Some(r#"{"pdf_data": "JVBERi0=", "pdf_generated": true}"#),
            "2026-11-01 10:00:00",
        ),
        (
            21,
            None,
            "completed",
            "claude",
            Some(r#"{"pdf_generated": "true", "source": "job_description"}"#),
            "2026-11-01 09:00:00",
        ),
        (
            22,
            None,
            "completed",
            "claude",
            Some(r#"{"pdf_generated": "false"}"#),
            "2026-11-01 08:30:00",
        ),
        (
            23,
            Some(draft),
            "failed",
            "claude",
            None,
            "2026-11-01 08:20:00",
        ),
        (
            24,
            None,
            "processing",
            "claude",
            Some("{}"),
            "2026-11-01 08:15:00",
        ),
        (25, None, "completed", "claude", None, "2026-11-01 08:10:00"),
    ];
    for (n, rid, status, model, metadata, at) in gens {
        sql += &format!(
            "INSERT INTO cv_generations (id, user_id, resume_id, status, ai_model, metadata, job_description, created_at, updated_at) \
             VALUES ({}, {uid}, {}, '{status}', '{model}', {}, 'A job description', '{at}', '{at}');\n",
            row(name, n),
            rid.map_or("NULL".into(), |r| r.to_string()),
            q(metadata)
        );
    }
    sql += &format!(
        "INSERT INTO cv_analyses (id, user_id, status, created_at, updated_at) VALUES ({}, {uid}, 'completed', {t}, {t});\n",
        row(name, 30)
    );
    sql += &format!(
        "INSERT INTO cv_imports (id, user_id, resume_id, status, created_at, updated_at) VALUES ({}, {uid}, {resume}, 'completed', {t}, {t});\n",
        row(name, 31)
    );
    sql += &format!(
        "INSERT INTO linkedin_imports (id, user_id, resume_id, status, created_at, updated_at) VALUES ({}, {uid}, {draft}, 'completed', {t}, {t});\n",
        row(name, 32)
    );
    sql += &format!(
        "INSERT INTO credit_ledger_entries (id, user_id, amount, balance_after, reason, idempotency_key, created_at, updated_at) VALUES \
         ({}, {uid}, 5, 5, 'signup_bonus', 'acct-{name}', {t}, {t});\n",
        row(name, 33)
    );
    sql += &format!(
        "INSERT INTO credit_purchases (id, user_id, credits, pack, amount_halalas, created_at, updated_at) VALUES \
         ({}, {uid}, 100, 'starter', 1900, {t}, {t});\n",
        row(name, 34)
    );
    sql += &format!(
        "INSERT INTO otp_verifications (email, otp_code, expires_at, created_at, updated_at) VALUES \
         ('{}', '123456', '2026-11-01 08:19:10', {t}, {t});\n",
        email(name)
    );
    sql
}

pub fn reset() -> Result<()> {
    let list = join_ids(&ids());
    let resumes = format!("SELECT id FROM resumes WHERE user_id IN ({list})");
    let mut sql = String::from("BEGIN;\n");
    sql += &format!("DELETE FROM otp_verifications WHERE email LIKE '%@{DOMAIN}';\n");
    for table in [
        "work_experiences",
        "skills",
        "educations",
        "certifications",
        "languages",
    ] {
        sql += &format!("DELETE FROM {table} WHERE resume_id IN ({resumes});\n");
    }
    for table in [
        "user_identities",
        "ai_translations",
        "cv_generations",
        "linkedin_imports",
        "cv_imports",
        "cv_analyses",
        "credit_ledger_entries",
        "credit_purchases",
        "coupon_redemptions",
    ] {
        sql += &format!("DELETE FROM {table} WHERE user_id IN ({list});\n");
    }
    sql += &format!("DELETE FROM resumes WHERE user_id IN ({list});\n");
    sql += &format!("DELETE FROM users WHERE id IN ({list}) OR email LIKE '%@{DOMAIN}';\n");
    for (name, locale, display, rows) in USERS {
        sql += &format!(
            "INSERT INTO users (id, email, name, encrypted_password, locale, created_at, updated_at) VALUES \
             ({}, '{}', {}, '{PASSWORD}', '{locale}', '{CREATED}', '{CREATED}');\n",
            id(name),
            email(name),
            q(display)
        );
        if rows {
            sql += &rows_sql(name);
        }
    }
    sql += "COMMIT;\n";
    psql(&database()?, &sql)?;
    psql(
        &cache_database()?,
        &format!(
            "DELETE FROM solid_cache_entries WHERE key IN ({});\n",
            rate_keys()
        ),
    )
    .map(drop)
}

pub fn dump() -> Result<Vec<String>> {
    let db = database()?;
    let list = join_ids(&ids());
    let last = FIRST_ROW_ID + 999;
    let mut out = vec!["account users:".to_string()];
    indented(
        &mut out,
        &psql(
            &db,
            &format!(
                "SELECT u.email, u.locale, u.updated_at > '2026-11-02',
                   (SELECT COUNT(*) FROM user_identities WHERE user_id = u.id),
                   (SELECT COUNT(*) FROM resumes WHERE user_id = u.id),
                   (SELECT COUNT(*) FROM ai_translations WHERE user_id = u.id),
                   (SELECT COUNT(*) FROM cv_generations WHERE user_id = u.id),
                   (SELECT COUNT(*) FROM cv_analyses WHERE user_id = u.id),
                   (SELECT COUNT(*) FROM cv_imports WHERE user_id = u.id),
                   (SELECT COUNT(*) FROM linkedin_imports WHERE user_id = u.id),
                   (SELECT COUNT(*) FROM credit_ledger_entries WHERE user_id = u.id),
                   (SELECT COUNT(*) FROM credit_purchases WHERE user_id = u.id),
                   (SELECT COUNT(*) FROM coupon_redemptions WHERE user_id = u.id)
                 FROM users u WHERE u.id IN ({list}) OR u.email LIKE '%@{DOMAIN}' ORDER BY u.email\n"
            ),
        )?,
    );
    out.push("account rows left:".into());
    indented(
        &mut out,
        &psql(
            &db,
            &format!(
                "SELECT 'resume rows', COUNT(*) FROM (
                   SELECT id FROM work_experiences WHERE id BETWEEN {FIRST_ROW_ID} AND {last}
                   UNION ALL SELECT id FROM skills WHERE id BETWEEN {FIRST_ROW_ID} AND {last}
                   UNION ALL SELECT id FROM educations WHERE id BETWEEN {FIRST_ROW_ID} AND {last}
                   UNION ALL SELECT id FROM certifications WHERE id BETWEEN {FIRST_ROW_ID} AND {last}
                   UNION ALL SELECT id FROM languages WHERE id BETWEEN {FIRST_ROW_ID} AND {last}) r
                 UNION ALL SELECT 'otp ' || email, COUNT(*) FROM otp_verifications WHERE email LIKE '%@{DOMAIN}' GROUP BY email
                 ORDER BY 1\n"
            ),
        )?,
    );
    out.push("account coupon rate limits:".into());
    indented(
        &mut out,
        &psql(
            &cache_database()?,
            &format!(
                "SELECT encode(key, 'escape'), byte_size FROM solid_cache_entries WHERE key IN ({}) ORDER BY key\n",
                rate_keys()
            ),
        )?,
    );
    Ok(out)
}
