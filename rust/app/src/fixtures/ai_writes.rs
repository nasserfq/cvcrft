//! The recording state of the POSTs that start AI work (rust/README.md, AI requests; was
//! rust/fixtures/ai_writes.rb): their users, résumés and rows (free counters, rows, rate-limit
//! entries, queued jobs). Touches only the users under @ai4b.rust.test (ids 3_000_000_801..),
//! their résumés, translations and CV generations, the cache's
//! `production:rate-limit:api/translations:` and `production:rate-limit:cv_generations:` entries
//! and `ai_circuit:open_until`, AiTranslationJob and CvGeneratorJob jobs of those users in the
//! `default` queue, one coupon redemption, and the next id of cv_generations (a created
//! generation's id is in the answer, so record and replay start the sequence at the same number).
//! Each case writes as a user of its own: a rate-limit entry lives a minute, so two cases on one
//! user would count differently when the recording and the replay run at different speeds.

use std::collections::HashMap;
use std::sync::LazyLock;

use serde_json::{Value, json};

use super::{
    Key, PASSWORD, Redis, Result, cache_database, cache_insert, checks, database, dig, envelope,
    includes, indented, join_ids, json_text, lines, now_nanos, parse_job, parse_job_strict,
    pretty_json, psql, rate_limits, timing, to_f, to_i, to_json,
};

const DOMAIN: &str = "ai4b.rust.test";
const FIRST_ID: i64 = 3_000_000_801;
const CREATED: &str = "2026-11-03 10:20:30.123456";
const RESUME_TITLE: &str = "AI4B CV";
const OTHER_RESUME_ID: i64 = 3_000_000_998;
/// The coupon config/coupons.yml lists first: a redemption makes the user Rails'.
const COUPON_USER: &str = "summary-coupon";

type TranslationUser = (
    &'static str,
    &'static str,
    i64,
    i64,
    usize,
    usize,
    Option<i64>,
);

/// The translation users: name, locale, summary count, jobs count, completed summary rows,
/// completed jobs rows, rate-limit count.
const USERS: [TranslationUser; 25] = [
    ("summary-ok", "ar", 1, 0, 0, 0, None),
    ("summary-en", "en", 0, 0, 0, 0, None),
    ("summary-limit", "ar", 5, 0, 0, 0, None),
    ("summary-rows-limit", "en", 1, 0, 5, 0, None),
    ("summary-last", "ar", 4, 0, 0, 0, None),
    ("summary-blank", "ar", 0, 0, 0, 0, None),
    ("summary-form", "ar", 2, 0, 0, 0, None),
    ("summary-short", "ar", 0, 0, 0, 0, None),
    ("summary-other-resume", "ar", 0, 0, 0, 0, None),
    ("summary-analytics", "ar", 0, 0, 0, 0, None),
    ("summary-bad-token", "ar", 0, 0, 0, 0, None),
    ("summary-traced", "ar", 0, 0, 0, 0, None),
    ("summary-coupon", "ar", 0, 0, 0, 0, None),
    ("limited-fetch", "ar", 0, 0, 0, 0, Some(20)),
    ("limited-json", "en", 0, 0, 0, 0, Some(20)),
    ("limited-referer", "ar", 0, 0, 0, 0, Some(20)),
    ("under-limit", "ar", 0, 0, 0, 0, Some(19)),
    ("jobs-ok", "ar", 0, 3, 0, 0, None),
    ("jobs-en", "en", 0, 0, 0, 0, None),
    ("jobs-missing", "ar", 0, 0, 0, 0, None),
    ("jobs-empty", "ar", 0, 0, 0, 0, None),
    ("jobs-limit", "ar", 0, 2, 0, 5, None),
    ("jobs-not-objects", "ar", 0, 0, 0, 0, None),
    ("summary-long", "en", 0, 0, 0, 0, None),
    ("jobs-word", "ar", 0, 0, 0, 0, None),
];

#[derive(Clone, Copy, PartialEq)]
enum Resume {
    Saved,
    Draft,
    None,
}

/// A seeded generation: its key, status, metadata (none: NULL) and whether it names the résumé.
struct Generation {
    key: &'static str,
    status: &'static str,
    metadata: Option<Value>,
    with_resume: bool,
}

/// A CV generation user: name, locale, job_based count, résumé, rate-limit count, generations.
struct GenUser {
    name: &'static str,
    locale: &'static str,
    count: i64,
    resume: Resume,
    limited: Option<i64>,
    generations: Vec<Generation>,
}

fn failed_metadata() -> Value {
    json!({
        "complete_name": "سارة <أحمد>", "email": "sara@example.test", "temperature": 0.7, "max_tokens": 10000,
        "ats_template": "original_classic", "force_pdf_regeneration": true, "source": "job_description",
        "pdf_error": "boom", "overage_key": "retry:old"
    })
}

fn regen_metadata() -> Value {
    json!({
        "complete_name": "سارة <أحمد>", "temperature": 0.7, "max_tokens": 10000, "regenerating_at": 1_700_000_000,
        "pdf_generated": true, "source": "job_description"
    })
}

fn source() -> Value {
    json!({ "source": "job_description" })
}

static GEN_USERS: LazyLock<Vec<GenUser>> = LazyLock::new(|| {
    let gen_ = |key, status, metadata: Option<Value>, with_resume| Generation {
        key,
        status,
        metadata,
        with_resume,
    };
    let user = |name, locale, count, resume, limited, generations| GenUser {
        name,
        locale,
        count,
        resume,
        limited,
        generations,
    };
    use Resume::{None as NoResume, Saved};
    vec![
        user("gen-create-ok", "ar", 3, Saved, None, vec![]),
        user("gen-create-en", "en", 0, Saved, None, vec![]),
        user("gen-create-clamp", "ar", 0, Saved, None, vec![]),
        user("gen-create-no-resume", "ar", 0, NoResume, None, vec![]),
        user("gen-create-draft", "en", 0, Resume::Draft, None, vec![]),
        user("gen-create-cap", "ar", 0, Saved, None, vec![]),
        user("gen-create-limit", "ar", 20, Saved, None, vec![]),
        user("gen-create-rows-limit", "en", 1, Saved, None, vec![]),
        user("gen-create-last", "ar", 19, Saved, None, vec![]),
        user("gen-create-blank-resume", "ar", 0, Saved, None, vec![]),
        user("gen-create-other-resume", "ar", 0, Saved, None, vec![]),
        user("gen-create-short", "en", 0, Saved, None, vec![]),
        user("gen-create-blank-jd", "ar", 0, Saved, None, vec![]),
        user("gen-create-html", "ar", 0, Saved, None, vec![]),
        user("gen-create-limited", "ar", 0, Saved, Some(5), vec![]),
        user("gen-create-odd-temperature", "ar", 0, Saved, None, vec![]),
        user(
            "gen-retry-ok",
            "ar",
            2,
            Saved,
            None,
            vec![gen_("failed", "failed", Some(failed_metadata()), true)],
        ),
        user(
            "gen-retry-en",
            "en",
            0,
            Saved,
            None,
            vec![gen_("failed", "failed", None, true)],
        ),
        user(
            "gen-retry-processing",
            "ar",
            0,
            Saved,
            None,
            vec![gen_("running", "processing", Some(source()), true)],
        ),
        user(
            "gen-retry-limit",
            "ar",
            20,
            Saved,
            None,
            vec![gen_("failed", "failed", Some(failed_metadata()), true)],
        ),
        user(
            "gen-retry-no-resume",
            "ar",
            0,
            Saved,
            None,
            vec![gen_("failed", "failed", Some(source()), false)],
        ),
        user("gen-retry-other", "ar", 0, Saved, None, vec![]),
        user(
            "gen-retry-limited",
            "ar",
            0,
            Saved,
            Some(5),
            vec![gen_("failed", "failed", Some(failed_metadata()), true)],
        ),
        user(
            "gen-cancel-ok",
            "ar",
            1,
            Saved,
            None,
            vec![gen_(
                "running",
                "processing",
                Some(json!({ "source": "job_description", "temperature": 0.7 })),
                true,
            )],
        ),
        user(
            "gen-cancel-en",
            "en",
            1,
            Saved,
            None,
            vec![gen_("running", "processing", None, true)],
        ),
        user(
            "gen-cancel-done",
            "ar",
            0,
            Saved,
            None,
            vec![gen_("done", "completed", Some(source()), true)],
        ),
        user(
            "gen-cancel-overage",
            "ar",
            0,
            Saved,
            None,
            vec![gen_(
                "running",
                "processing",
                Some(json!({ "source": "job_description", "overage_key": "abc" })),
                true,
            )],
        ),
        user(
            "gen-cancel-bad-token",
            "ar",
            0,
            Saved,
            None,
            vec![gen_("running", "processing", None, true)],
        ),
        user(
            "gen-cancel-json",
            "ar",
            0,
            Saved,
            None,
            vec![gen_("running", "processing", None, true)],
        ),
        // Regenerate where no AI runs: no free use left (claimed and released), not completed, no
        // résumé, claimed by another regenerate (a claim far in the future stays fresh however
        // slow the run).
        user(
            "gen-regen-blocked",
            "ar",
            20,
            Saved,
            None,
            vec![gen_("done", "completed", Some(regen_metadata()), true)],
        ),
        user(
            "gen-regen-blocked-en",
            "en",
            20,
            Saved,
            None,
            vec![gen_("done", "completed", None, true)],
        ),
        user(
            "gen-regen-processing",
            "ar",
            0,
            Saved,
            None,
            vec![gen_("running", "processing", Some(source()), true)],
        ),
        user(
            "gen-regen-no-resume",
            "en",
            0,
            Saved,
            None,
            vec![gen_("done", "completed", Some(source()), false)],
        ),
        user(
            "gen-regen-claimed",
            "ar",
            0,
            Saved,
            None,
            vec![gen_(
                "done",
                "completed",
                Some(json!({ "source": "job_description", "regenerating_at": 4_000_000_000_i64 })),
                true,
            )],
        ),
        user(
            "gen-regen-limited",
            "ar",
            20,
            Saved,
            Some(5),
            vec![gen_("done", "completed", None, true)],
        ),
        user(
            "gen-regen-json",
            "ar",
            20,
            Saved,
            None,
            vec![gen_("done", "completed", Some(source()), true)],
        ),
        user(
            "gen-regen-odd-claim",
            "ar",
            20,
            Saved,
            None,
            vec![gen_(
                "done",
                "completed",
                Some(json!({ "source": "job_description", "regenerating_at": "1700000000" })),
                true,
            )],
        ),
        user("gen-regen-other", "ar", 0, Saved, None, vec![]),
    ]
});

const GEN_FIRST_ID: i64 = FIRST_ID + 50;
/// The seeded generations' ids; the rows a create writes start after NEXT_GENERATION_ID.
const FIRST_GENERATION_ID: i64 = 3_000_020_001;
const NEXT_GENERATION_ID: i64 = 3_000_030_000;
/// The cap user's 150 completed rows and the rows-limit user's 20, under their own ids.
const BULK_GENERATION_ID: i64 = 3_000_025_001;
const BULK_TEXT: &str = "AI4B earlier generation";
const JOB_DESCRIPTION: &str = "مهندس برمجيات أول <Rails> & Rust\nخبرة خمس سنوات";
const JOB_CLASSES: [&str; 2] = ["AiTranslationJob", "CvGeneratorJob"];

fn id(name: &str) -> Option<i64> {
    if let Some(i) = GEN_USERS.iter().position(|u| u.name == name) {
        return Some(GEN_FIRST_ID + i as i64);
    }
    USERS
        .iter()
        .position(|u| u.0 == name)
        .map(|i| FIRST_ID + i as i64)
}

fn known_id(name: &str) -> i64 {
    id(name).expect("a user of this file")
}

fn resume_id(name: &str) -> i64 {
    known_id(name) + 100
}

fn ids() -> Vec<i64> {
    USERS
        .iter()
        .map(|u| u.0)
        .chain(GEN_USERS.iter().map(|u| u.name))
        .map(known_id)
        .collect()
}

fn generation_id(name: &str, key: &str) -> i64 {
    let index = GEN_USERS
        .iter()
        .flat_map(|u| u.generations.iter().map(move |g| (u.name, g.key)))
        .position(|pair| pair == (name, key))
        .expect("a seeded generation");
    FIRST_GENERATION_ID + index as i64
}

/// The keys of config/coupons.yml, as ConfigCoupon reads them (stripped, upper case).
fn coupon_codes() -> Result<Vec<String>> {
    static CODE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?m)^  ([0-9A-Za-z_-]+):\s*$").expect("regex"));
    let path = format!("{}/config/coupons.yml", crate::original::ROOT);
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
    Ok(CODE
        .captures_iter(&text)
        .map(|c| c[1].trim().to_uppercase())
        .collect())
}

pub fn reset() -> Result<()> {
    let now = now_nanos();
    let list = join_ids(&ids());
    let mut sql = String::from("BEGIN;\n");
    sql += &format!("DELETE FROM ai_translations WHERE user_id IN ({list});\n");
    sql += &format!("DELETE FROM cv_generations WHERE user_id IN ({list});\n");
    sql += &format!("DELETE FROM resumes WHERE user_id IN ({list});\n");
    sql += &format!("DELETE FROM users WHERE id IN ({list}) OR email LIKE '%@{DOMAIN}';\n");
    for (name, locale, summary, jobs, summary_rows, jobs_rows, _) in USERS {
        let uid = known_id(name);
        sql += &format!(
            "INSERT INTO users (id, email, name, encrypted_password, locale, summary_translations_count, \
             jobs_translations_count, created_at, updated_at) VALUES ({uid}, '{name}@{DOMAIN}', 'AI4B {name}', \
             '{PASSWORD}', '{locale}', {summary}, {jobs}, '{CREATED}', '{CREATED}');\n"
        );
        sql += &format!(
            "INSERT INTO resumes (id, user_id, title, complete_name, email, is_draft, created_at, updated_at) VALUES \
             ({}, {uid}, '{RESUME_TITLE}', 'AI4B {name}', '{name}@{DOMAIN}', false, '{CREATED}', '{CREATED}');\n",
            resume_id(name)
        );
        for (flag, count) in [
            ("professional_summary", summary_rows),
            ("job_descriptions", jobs_rows),
        ] {
            for n in 0..count {
                sql += &format!(
                    "INSERT INTO ai_translations (user_id, arabic_text, english_text, ai_model, status, metadata, created_at, updated_at) \
                     VALUES ({uid}, 'نص سابق {n}', 'Earlier {n}', 'gpt-4.1-mini', 'completed', \
                     '{{\"{flag}\": true, \"job_id\": \"{:024x}\"}}', '{CREATED}', '{CREATED}');\n",
                    uid * 10 + n as i64
                );
            }
        }
    }
    for user in GEN_USERS.iter() {
        let (name, uid) = (user.name, known_id(user.name));
        sql += &format!(
            "INSERT INTO users (id, email, name, encrypted_password, locale, job_based_generations_count, \
             created_at, updated_at) VALUES ({uid}, '{name}@{DOMAIN}', 'AI4B {name}', '{PASSWORD}', \
             '{}', {}, '{CREATED}', '{CREATED}');\n",
            user.locale, user.count
        );
        if user.resume != Resume::None {
            sql += &format!(
                "INSERT INTO resumes (id, user_id, title, complete_name, email, is_draft, created_at, updated_at) VALUES \
                 ({}, {uid}, '{RESUME_TITLE}', 'AI4B {name}', '{name}@{DOMAIN}', \
                 {}, '{CREATED}', '{CREATED}');\n",
                resume_id(name),
                user.resume == Resume::Draft
            );
        }
        for g in &user.generations {
            sql += &format!(
                "INSERT INTO cv_generations (id, user_id, resume_id, job_description, ai_model, status, metadata, \
                 created_at, updated_at) VALUES ({}, {uid}, \
                 {}, '{JOB_DESCRIPTION} ({})', \
                 'gpt-4.1-mini', '{}', {}, \
                 '{CREATED}', '{CREATED}');\n",
                generation_id(name, g.key),
                if g.with_resume {
                    resume_id(name).to_string()
                } else {
                    "NULL".into()
                },
                g.key,
                g.status,
                g.metadata
                    .as_ref()
                    .map_or("NULL".into(), |m| format!("'{}'", pretty_json(m)))
            );
        }
    }
    let bulk = [
        ("gen-create-cap", 150, "{}"),
        (
            "gen-create-rows-limit",
            20,
            r#"{"source": "job_description"}"#,
        ),
    ];
    for (n, (name, count, metadata)) in bulk.into_iter().enumerate() {
        sql += &format!(
            "INSERT INTO cv_generations (id, user_id, resume_id, job_description, ai_model, status, metadata, \
             created_at, updated_at) SELECT {} + i, {}, {}, \
             '{BULK_TEXT}', 'gpt-4.1-mini', 'completed', '{metadata}', '{CREATED}', '{CREATED}' \
             FROM generate_series(0, {}) i;\n",
            BULK_GENERATION_ID + n as i64 * 1000,
            known_id(name),
            resume_id(name),
            count - 1
        );
    }
    sql += &format!("SELECT setval('cv_generations_id_seq', {NEXT_GENERATION_ID});\n");
    // A résumé of another user (seed_ai.rb's English tester has none to lose).
    sql += &format!("DELETE FROM resumes WHERE id = {OTHER_RESUME_ID};\n");
    sql += &format!(
        "INSERT INTO resumes (id, user_id, title, is_draft, created_at, updated_at) VALUES \
         ({OTHER_RESUME_ID}, {}, 'Not yours', false, '{CREATED}', '{CREATED}');\n",
        known_id("summary-ok")
    );
    sql += "COMMIT;\n";
    psql(&database()?, &sql)?;

    let mut cache = String::from(
        "BEGIN;\nDELETE FROM solid_cache_entries WHERE key LIKE 'production:rate-limit:api/translations:%'::bytea \
         OR key LIKE 'production:rate-limit:cv_generations:%'::bytea \
         OR key = 'production:ai_circuit:open_until'::bytea;\n",
    );
    let limits = USERS
        .iter()
        .map(|u| (u.0, u.6, "api/translations:translate"))
        .chain(
            GEN_USERS
                .iter()
                .map(|u| (u.name, u.limited, "cv_generations:cv-generation")),
        );
    for (name, limited, scope) in limits {
        let Some(count) = limited else { continue };
        let key = format!("production:rate-limit:{scope}:{}", known_id(name));
        // 3 hours, longer than a recording: the dump's ttl<=60 must not flip partway through.
        cache += &cache_insert(&key, count, to_f(now) + 3.0 * 3600.0)?;
    }
    cache += "COMMIT;\n";
    psql(&cache_database()?, &cache)?;

    let ids = ids();
    let mut r = Redis::open()?;
    r.remove_jobs("default", |raw| {
        let job = parse_job(raw).unwrap_or(Value::Null);
        dig(&job, &[Key::Name("class")])
            .as_str()
            .is_some_and(|class| JOB_CLASSES.contains(&class))
            && includes(&ids, dig(&job, &[Key::Name("args"), Key::Index(1)]))
    })?;
    let coupon_user = known_id(COUPON_USER).to_string();
    let codes = coupon_codes()?;
    for code in &codes {
        r.call::<i64>(
            "SREM",
            &[
                format!("coupon:redemptions:{code}").as_bytes(),
                coupon_user.as_bytes(),
            ],
        )?;
    }
    if let Some(first) = codes.first() {
        r.call::<i64>(
            "SADD",
            &[
                format!("coupon:redemptions:{first}").as_bytes(),
                coupon_user.as_bytes(),
            ],
        )?;
    }
    Ok(())
}

pub fn dump() -> Result<Vec<String>> {
    let now = to_f(now_nanos());
    let db = database()?;
    let list = join_ids(&ids());
    let mut out = vec!["ai writes users:".to_string()];
    indented(
        &mut out,
        &psql(
            &db,
            &format!(
                "SELECT email, summary_translations_count, jobs_translations_count, job_based_generations_count, credit_balance,
                        updated_at = created_at
                 FROM users WHERE id IN ({list}) ORDER BY id\n"
            ),
        )?,
    );
    out.push("ai writes translations:".into());
    let mut rows: HashMap<i64, (String, String)> = HashMap::new();
    let text = psql(
        &db,
        &format!(
            "SELECT t.id, u.email, t.resume_id - u.id, t.status, t.ai_model, replace(t.arabic_text, chr(10), '\\n'),
                    replace(t.english_text, chr(10), '\\n'),
                    t.created_at = t.updated_at, t.metadata - 'job_id', t.metadata->>'job_id', t.tokens_used IS NULL,
                    t.translation_quality IS NULL
             FROM ai_translations t JOIN users u ON u.id = t.user_id
             WHERE t.user_id IN ({list}) AND t.created_at > '2026-11-04' ORDER BY u.id, t.id\n"
        ),
    )?;
    for line in lines(&text) {
        let fields: Vec<&str> = line.split('|').collect();
        if fields.len() < 6 {
            return Err(format!("ai writes translations: unexpected row {line:?}"));
        }
        let n = fields.len();
        let (tid, email, resume) = (fields[0], fields[1], fields[2]);
        let (job_id, tokens, quality) = (fields[n - 3], fields[n - 2], fields[n - 1]);
        rows.insert(
            to_i(&Value::from(tid)),
            (email.to_string(), job_id.to_string()),
        );
        let hex24 = job_id.len() == 24 && job_id.bytes().all(|b| b.is_ascii_hexdigit());
        let mut row = vec![email.to_string(), resume.to_string()];
        row.extend(fields[3..n - 3].iter().map(|f| f.to_string()));
        row.extend([hex24.to_string(), tokens.to_string(), quality.to_string()]);
        out.push(format!("  {}", row.join("|")));
    }
    out.push("ai writes generations:".into());
    let mut generations: HashMap<i64, String> = HashMap::new();
    let text = psql(
        &db,
        &format!(
            "SELECT g.id, u.email, g.resume_id - u.id, g.status, g.ai_model, replace(g.job_description, chr(10), '\\n'),
                    replace(g.metadata::text, chr(10), '\\n'), g.created_at = g.updated_at, g.updated_at > '2026-11-04', g.generated_content IS NULL,
                    g.tokens_used IS NULL, g.is_draft, g.draft_data::text
             FROM cv_generations g JOIN users u ON u.id = g.user_id
             WHERE g.user_id IN ({list}) AND g.job_description IS DISTINCT FROM '{BULK_TEXT}' ORDER BY g.id\n"
        ),
    )?;
    for line in lines(&text) {
        let mut fields = line.split('|');
        let gid = fields.next().unwrap_or("");
        let email = fields.next().unwrap_or("");
        generations.insert(to_i(&Value::from(gid)), email.to_string());
        out.push(format!("  {line}"));
    }
    // No "still live": an entry lives a minute, and the later cases run at other speeds in record and replay.
    out.push("ai writes rate limits:".into());
    for limit in rate_limits(
        "key LIKE 'production:rate-limit:api/translations:%'::bytea
         OR key LIKE 'production:rate-limit:cv_generations:%'::bytea
         OR key = 'production:ai_circuit:open_until'::bytea",
    )? {
        out.push(limit.line(&limit.ttl_within(now, 60)));
    }
    out.push("ai writes jobs:".into());
    let ids = ids();
    let mut r = Redis::open()?;
    for raw in r.lrange("queue:default")?.iter().rev() {
        let job = parse_job_strict(raw)?;
        let class = dig(&job, &[Key::Name("class")]).as_str().unwrap_or("");
        if !JOB_CLASSES.contains(&class)
            || !includes(&ids, dig(&job, &[Key::Name("args"), Key::Index(1)]))
        {
            continue;
        }
        out.push(format!(
            "  {}",
            if class == "CvGeneratorJob" {
                describe_generation(&job, &generations)
            } else {
                describe(&job, &rows)
            }
        ));
    }
    Ok(out)
}

/// `options.except(*names)`, in the options' order.
pub(super) fn except(options: &Value, names: &[&str]) -> Value {
    match options {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(k, _)| !names.contains(&k.as_str()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// `email && user_id == id(user_name(email))`, for a file's users.
pub(super) fn user_check(
    email: Option<&str>,
    user_id: &Value,
    domain: &str,
    id: impl Fn(&str) -> Option<i64>,
) -> String {
    match email {
        None => String::new(),
        Some(email) => {
            let name = email.strip_suffix(&format!("@{domain}")).unwrap_or(email);
            (id(name).is_some_and(|id| {
                super::as_integer(user_id) == Some(id) || user_id.as_f64() == Some(id as f64)
            }))
            .to_string()
        }
    }
}

/// `resume && resume - user_id`.
pub(super) fn resume_check(resume: &Value, user_id: &Value) -> String {
    match (
        resume,
        super::as_integer(resume),
        super::as_integer(user_id),
    ) {
        (Value::Null, _, _) => String::new(),
        (Value::Bool(false), _, _) => "false".into(),
        (_, Some(r), Some(u)) => (r - u).to_string(),
        (other, _, _) => super::interpolate(other),
    }
}

/// A job as Rails' worker reads it, minus what is random (ids, times, trace ids), with checks on
/// those against the row it names.
fn describe(job: &Value, rows: &HashMap<i64, (String, String)>) -> String {
    let arg = |i| dig(job, &[Key::Name("args"), Key::Index(i)]);
    let (text, user_id, resume, options) = (arg(0), arg(1), arg(2), arg(3));
    let row = super::as_integer(dig(options, &[Key::Name("translation_id")]))
        .and_then(|id| rows.get(&id));
    let job_id = dig(options, &[Key::Name("job_id")]);
    let job_id_ok = match row {
        Some((_, expected)) => job_id.as_str() == Some(expected.as_str()),
        None => job_id.is_null(),
    };
    let mut items = envelope(job);
    items.extend([
        (
            "user",
            user_check(row.map(|(email, _)| email.as_str()), user_id, DOMAIN, id),
        ),
        ("text", to_json(text)),
        ("resume", resume_check(resume, user_id)),
        ("options", super::keys(options)),
        (
            "values",
            json_text(&except(options, &["job_id", "translation_id"])),
        ),
        ("job_id", job_id_ok.to_string()),
    ]);
    items.extend(timing(job));
    checks(&items)
}

/// A CvGeneratorJob: its options in order, the generation it names one of the user's.
fn describe_generation(job: &Value, generations: &HashMap<i64, String>) -> String {
    let arg = |i| dig(job, &[Key::Name("args"), Key::Index(i)]);
    let (text, user_id, resume, options) = (arg(0), arg(1), arg(2), arg(3));
    let email = super::as_integer(dig(options, &[Key::Name("cv_generation_id")]))
        .and_then(|id| generations.get(&id));
    let mut items = envelope(job);
    items.extend([
        (
            "user",
            user_check(email.map(String::as_str), user_id, DOMAIN, id),
        ),
        ("text", to_json(text)),
        ("resume", resume_check(resume, user_id)),
        (
            "options",
            json_text(&except(options, &["cv_generation_id"])),
        ),
        ("last", last_key(options)),
    ]);
    items.extend(timing(job));
    checks(&items)
}

/// `options.keys.last`.
pub(super) fn last_key(options: &Value) -> String {
    options
        .as_object()
        .and_then(|map| map.keys().next_back().cloned())
        .unwrap_or_default()
}
