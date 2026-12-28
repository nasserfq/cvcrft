//! The recording state of the CV generation draft and delete writes, the résumé's ATS
//! optimization and the builder's PDF export refusals (rust/README.md: AI requests, CV generation
//! writes; was rust/fixtures/cvgen_writes.rb): their users, résumés, generations, rate limits and
//! jobs. Touches only the users under @cg4b.rust.test (ids 3_000_001_101..), their résumés,
//! sections and generations, their `production:rate-limit:api/translations:pdf:` entries and their
//! CvGeneratorJob jobs.

use std::collections::HashMap;
use std::sync::LazyLock;

use serde_json::{Value, json};

use super::ai_writes::{except, last_key, resume_check, user_check};
use super::{
    Key, PASSWORD, Redis, Result, cache_database, cache_insert, checks, database, dig, envelope,
    hex, includes, indented, join_ids, lines, marshal_integer, now_nanos, parse_job,
    parse_job_strict, psql, quote, split_fields, timing, to_f, to_i, to_json, unhex,
};

const DOMAIN: &str = "cg4b.rust.test";
const FIRST_ID: i64 = 3_000_001_101;
const FIRST_GENERATION_ID: i64 = 3_000_090_001;
/// Sections get ids of their own, not the sequences': cross-check reseeds with seed.rb, which sets
/// those sequences back below rows these resets leave, so a later insert would collide.
const FIRST_EXPERIENCE_ID: i64 = 3_000_091_001;
const FIRST_SKILL_ID: i64 = 3_000_092_001;
const CREATED: &str = "2026-11-03 10:20:30.123456";
const JOB_DESCRIPTION: &str = "مهندس برمجيات أول <Rails> & Rust\nخبرة خمس سنوات في بناء الأنظمة";
const JOB_CLASS: &str = "CvGeneratorJob";

fn draft() -> Value {
    json!({
        "job_description": format!("{JOB_DESCRIPTION} (مسودة)"), "resume_id": null, "complete_name": "سارة <أحمد>",
        "email": "", "temperature": "0.5", "max_tokens": "9000", "saved_at": "2026-11-03T10:20:30Z"
    })
}

/// A seeded generation (key "a"): status, is_draft, metadata, draft_data (resume_id filled in).
struct Generation {
    status: &'static str,
    is_draft: bool,
    metadata: Option<Value>,
    data: Value,
}

/// name, locale, job_based count, a saved résumé, pdf rate-limit count, its generation.
type User = (
    &'static str,
    &'static str,
    i64,
    bool,
    Option<i64>,
    Option<Generation>,
);

static USERS: LazyLock<Vec<User>> = LazyLock::new(|| {
    let generation = |status, is_draft, metadata: Option<Value>, data| {
        Some(Generation {
            status,
            is_draft,
            metadata,
            data,
        })
    };
    let source = || Some(json!({ "source": "job_description" }));
    let empty = || json!({});
    vec![
        (
            "sd-json",
            "ar",
            0,
            true,
            None,
            generation("failed", false, source(), empty()),
        ),
        (
            "sd-html",
            "en",
            0,
            true,
            None,
            generation("pending", false, None, empty()),
        ),
        (
            "sd-processing",
            "ar",
            0,
            true,
            None,
            generation("processing", false, None, empty()),
        ),
        (
            "sd-short",
            "en",
            0,
            true,
            None,
            generation("failed", false, None, empty()),
        ),
        (
            "rd-json",
            "ar",
            3,
            true,
            None,
            generation("draft", true, None, draft()),
        ),
        (
            "rd-html",
            "en",
            0,
            true,
            None,
            generation("draft", true, source(), draft()),
        ),
        (
            "rd-limit",
            "ar",
            20,
            true,
            None,
            generation("draft", true, None, draft()),
        ),
        (
            "rd-not-draft",
            "ar",
            0,
            true,
            None,
            generation("completed", false, None, empty()),
        ),
        (
            "rd-running",
            "en",
            0,
            true,
            None,
            generation("processing", true, None, draft()),
        ),
        (
            "rd-no-resume",
            "ar",
            0,
            false,
            None,
            generation("draft", true, None, draft()),
        ),
        (
            "del-html",
            "ar",
            0,
            true,
            None,
            generation("failed", false, None, empty()),
        ),
        (
            "del-json",
            "en",
            0,
            true,
            None,
            generation("completed", false, None, empty()),
        ),
        (
            "del-processing",
            "ar",
            2,
            true,
            None,
            generation("processing", false, source(), empty()),
        ),
        ("del-other", "ar", 0, true, None, None),
        ("ats-ok", "ar", 0, true, None, None),
        ("ats-nil-skill", "en", 0, true, None, None),
        ("pdf-limited", "ar", 0, true, Some(10), None),
        ("pdf-blank", "ar", 0, true, Some(9), None),
        ("pdf-other", "en", 0, true, None, None),
    ]
});

fn index(name: &str) -> i64 {
    USERS
        .iter()
        .position(|u| u.0 == name)
        .expect("a user of this file") as i64
}

fn id(name: &str) -> Option<i64> {
    USERS
        .iter()
        .position(|u| u.0 == name)
        .map(|i| FIRST_ID + i as i64)
}

fn resume_id(name: &str) -> i64 {
    FIRST_ID + index(name) + 1000
}

fn ids() -> Vec<i64> {
    (0..USERS.len() as i64).map(|i| FIRST_ID + i).collect()
}

fn pdf_key(uid: i64) -> String {
    format!("production:rate-limit:api/translations:pdf:{uid}")
}

pub fn reset() -> Result<()> {
    let now = to_f(now_nanos());
    let list = join_ids(&ids());
    let resumes = join_ids(&USERS.iter().map(|u| resume_id(u.0)).collect::<Vec<_>>());
    let mut sql = String::from("BEGIN;\n");
    sql += &format!("DELETE FROM cv_generations WHERE user_id IN ({list});\n");
    sql += &format!("DELETE FROM work_experiences WHERE resume_id IN ({resumes});\n");
    sql += &format!("DELETE FROM skills WHERE resume_id IN ({resumes});\n");
    sql += &format!("DELETE FROM resumes WHERE user_id IN ({list});\n");
    sql += &format!("DELETE FROM users WHERE id IN ({list}) OR email LIKE '%@{DOMAIN}';\n");
    let mut generation_id = FIRST_GENERATION_ID;
    for (name, locale, count, saved, _, generation) in USERS.iter() {
        let uid = FIRST_ID + index(name);
        let rid = resume_id(name);
        sql += &format!(
            "INSERT INTO users (id, email, name, encrypted_password, locale, job_based_generations_count, \
             created_at, updated_at) VALUES ({uid}, '{name}@{DOMAIN}', 'CG4B {name}', '{PASSWORD}', \
             '{locale}', {count}, '{CREATED}', '{CREATED}');\n"
        );
        if *saved {
            sql += &format!(
                "INSERT INTO resumes (id, user_id, title, complete_name, email, summary, professional_summary, \
                 professional_summary_english, is_draft, created_at, updated_at) VALUES ({rid}, {uid}, \
                 'CG4B CV', 'CG4B {name}', '{name}@{DOMAIN}', 'Senior engineer who leads teams and ships Rails products', \
                 'Senior engineer', {}, false, \
                 '{CREATED}', '{CREATED}');\n",
                if *name == "ats-ok" {
                    "'Senior engineer focused on Ruby and Rust'"
                } else {
                    "NULL"
                }
            );
        }
        let Some(g) = generation else { continue };
        let mut data = g.data.clone();
        if data.as_object().is_some_and(|map| !map.is_empty()) {
            data["resume_id"] = json!(if *saved {
                rid.to_string()
            } else {
                String::new()
            });
        }
        sql += &format!(
            "INSERT INTO cv_generations (id, user_id, resume_id, job_description, ai_model, status, metadata, is_draft, \
             draft_data, created_at, updated_at) VALUES ({generation_id}, {uid}, \
             {}, {}, 'gpt-4.1-mini', \
             '{}', {}, {}, \
             {}, '{CREATED}', '{CREATED}');\n",
            if *saved {
                rid.to_string()
            } else {
                "NULL".into()
            },
            quote(&format!("{JOB_DESCRIPTION} (a)")),
            g.status,
            g.metadata
                .as_ref()
                .map_or("NULL".into(), |m| quote(&to_json(m))),
            g.is_draft,
            quote(&to_json(&data))
        );
        generation_id += 1;
    }
    let mut skill_id = FIRST_SKILL_ID;
    let sections: [(&str, [Option<&str>; 2]); 2] = [
        ("ats-ok", [Some("Ruby"), Some("Rails")]),
        ("ats-nil-skill", [Some("Leadership"), None]),
    ];
    for (experience_id, (name, skills)) in (FIRST_EXPERIENCE_ID..).zip(sections) {
        let rid = resume_id(name);
        sql += &format!(
            "INSERT INTO work_experiences (id, resume_id, company, job_title, english_description, created_at, updated_at) \
             VALUES ({experience_id}, {rid}, 'Acme', 'Engineer', 'Developed scalable APIs with Python, Docker and AWS; managed \
             agile delivery and improved performance', '{CREATED}', '{CREATED}');\n"
        );
        for skill in skills {
            sql += &format!(
                "INSERT INTO skills (id, resume_id, name, category, created_at, updated_at) VALUES \
                 ({skill_id}, {rid}, {}, 'Technical', '{CREATED}', '{CREATED}');\n",
                skill.map_or("NULL".into(), quote)
            );
            skill_id += 1;
        }
    }
    sql += "COMMIT;\n";
    psql(&database()?, &sql)?;

    let keys: Vec<String> = ids()
        .into_iter()
        .map(|uid| format!("'\\x{}'", hex(pdf_key(uid).as_bytes())))
        .collect();
    let mut cache = format!(
        "BEGIN;\nDELETE FROM solid_cache_entries WHERE key IN ({});\n",
        keys.join(",")
    );
    for (name, _, _, _, limited, _) in USERS.iter() {
        let Some(count) = limited else { continue };
        // 3 hours, longer than a recording: the dump's ttl<=60 must not flip partway through.
        cache += &cache_insert(&pdf_key(FIRST_ID + index(name)), *count, now + 3.0 * 3600.0)?;
    }
    cache += "COMMIT;\n";
    psql(&cache_database()?, &cache)?;

    let ids = ids();
    Redis::open()?.remove_jobs("default", |raw| {
        let job = parse_job(raw).unwrap_or(Value::Null);
        dig(&job, &[Key::Name("class")]).as_str() == Some(JOB_CLASS)
            && includes(&ids, dig(&job, &[Key::Name("args"), Key::Index(1)]))
    })
}

pub fn dump() -> Result<Vec<String>> {
    let now = to_f(now_nanos());
    let db = database()?;
    let ids = ids();
    let list = join_ids(&ids);
    let mut out = vec!["cvgen writes users:".to_string()];
    indented(
        &mut out,
        &psql(
            &db,
            &format!(
                "SELECT email, job_based_generations_count, credit_balance, updated_at = created_at
                 FROM users WHERE id IN ({list}) ORDER BY id\n"
            ),
        )?,
    );
    out.push("cvgen writes generations:".into());
    let mut generations: HashMap<i64, String> = HashMap::new();
    let text = psql(
        &db,
        &format!(
            "SELECT g.id, u.email, g.resume_id - u.id, g.status, g.is_draft, replace(g.job_description, chr(10), '\\n'),
                    replace(g.metadata::text, chr(10), '\\n'),
                    regexp_replace(replace(g.draft_data::text, chr(10), '\\n'), '\"saved_at\":\"[^\"]*\"', '\"saved_at\":\"T\"'),
                    g.draft_data::text ~ '\"saved_at\":\"\\d{{4}}-\\d\\d-\\d\\dT\\d\\d:\\d\\d:\\d\\dZ\"',
                    g.updated_at = g.created_at, g.updated_at > '2026-11-04'
             FROM cv_generations g JOIN users u ON u.id = g.user_id
             WHERE g.user_id IN ({list}) ORDER BY g.id\n"
        ),
    )?;
    for line in lines(&text) {
        let mut fields: Vec<String> = line.split('|').map(String::from).collect();
        let gid = to_i(&Value::from(fields[0].as_str()));
        generations.insert(gid, fields.get(1).cloned().unwrap_or_default());
        fields[0] = (gid - FIRST_GENERATION_ID).to_string();
        out.push(format!("  {}", fields.join("|")));
    }
    out.push("cvgen writes resumes:".into());
    indented(
        &mut out,
        &psql(
            &db,
            &format!(
                "SELECT r.id - u.id, u.email, r.professional_summary, r.ats_score, r.ats_keywords::text,
                        r.updated_at = r.created_at, r.updated_at > '2026-11-04'
                 FROM resumes r JOIN users u ON u.id = r.user_id
                 WHERE r.user_id IN ({list}) ORDER BY r.id\n"
            ),
        )?,
    );
    out.push("cvgen writes rate limits:".into());
    let text = psql(
        &cache_database()?,
        "SELECT encode(key, 'hex'), encode(value, 'hex')
         FROM solid_cache_entries WHERE key LIKE 'production:rate-limit:api/translations:pdf:30000011%'::bytea ORDER BY key\n",
    )?;
    for line in lines(&text) {
        let fields = split_fields(line);
        let key =
            String::from_utf8_lossy(&unhex(fields.first().copied().unwrap_or(""))).into_owned();
        let value = unhex(fields.get(1).copied().unwrap_or(""));
        let uid = to_i(&Value::from(key.rsplit(':').next().unwrap_or("")));
        if !ids.contains(&uid) {
            continue;
        }
        let expires: [u8; 8] = value
            .get(3..11)
            .and_then(|b| b.try_into().ok())
            .unwrap_or([0; 8]);
        let expires_at = f64::from_le_bytes(expires);
        out.push(format!(
            "  {} count={} ttl<=60={}",
            USERS[usize::try_from(uid - FIRST_ID).expect("one of ids")].0,
            marshal_integer(value.get(15..).unwrap_or(&[]))?,
            expires_at - now <= 60.0
        ));
    }
    out.push("cvgen writes jobs:".into());
    for raw in Redis::open()?.lrange("queue:default")?.iter().rev() {
        let job = parse_job_strict(raw)?;
        if dig(&job, &[Key::Name("class")]).as_str() != Some(JOB_CLASS)
            || !includes(&ids, dig(&job, &[Key::Name("args"), Key::Index(1)]))
        {
            continue;
        }
        let arg = |i| dig(&job, &[Key::Name("args"), Key::Index(i)]);
        let (text, user_id, resume, options) = (arg(0), arg(1), arg(2), arg(3));
        let email = super::as_integer(dig(options, &[Key::Name("cv_generation_id")]))
            .and_then(|gid| generations.get(&gid));
        let mut items = envelope(&job);
        items.extend([
            (
                "user",
                user_check(email.map(String::as_str), user_id, DOMAIN, id),
            ),
            ("text", to_json(text)),
            ("resume", resume_check(resume, user_id)),
            ("options", to_json(&except(options, &["cv_generation_id"]))),
            ("last", last_key(options)),
        ]);
        items.extend(timing(&job));
        out.push(format!("  {}", checks(&items)));
    }
    Ok(out)
}
