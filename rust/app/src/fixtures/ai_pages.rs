//! The recording state of the CV analysis pages, the job-tailored CV pages and their writes, the
//! résumé list page, optimize_ats and /api/export_pdf (rust/README.md, AI pages; was
//! rust/fixtures/ai_pages.rb): their users, résumés, generations and analyses. Touches only the
//! users under @aip5.rust.test (ids 3_000_001_301..), their résumés, generations, analyses, rate
//! limits and jobs. Every write case has a user of its own, so the cases never share a row.

use std::sync::LazyLock;

use base64::Engine;
use serde_json::{Map, Value, json};

use super::{
    Key, PASSWORD, Redis, Result, cache_database, database, dig, includes, indented, join_ids,
    parse_job, psql, quote, stamp, to_json,
};
use crate::effects::solid_cache::key_hash;

const DOMAIN: &str = "aip5.rust.test";
const FIRST_ID: i64 = 3_000_001_301;
/// Sections get ids of their own, not the sequences': cross-check reseeds with seed.rb, which sets
/// those sequences back below rows these resets leave, so a later insert would collide.
const EXPERIENCE_ID: i64 = 3_000_093_001;
const SKILL_ID: i64 = 3_000_094_001;
const EDUCATION_ID: i64 = 3_000_095_001;
const T0: &str = "2026-11-05 09:10:11.123456";
/// T0 in nanoseconds since the epoch.
const T0_NANOS: i128 = 1_793_869_811_123_456_000;
const JOB: &str = "Senior Rails engineer to lead <our> platform team & mentor developers";

/// T0 and `minutes` after it.
fn at(minutes: i64) -> String {
    stamp(T0_NANOS + i128::from(minutes) * 60 * 1_000_000_000)
}

fn results() -> Value {
    json!({
        "overall_score": 78,
        "section_scores": { "experience": 80, "skills": 70, "education": 90 },
        "strengths": ["Clear <structure> & layout", "خبرة قوية"],
        "improvements": ["Add metrics"],
        "ats_tips": ["Use standard headings"],
        "detailed_feedback": { "summary": "Good \"overall\"\nnext line" }
    })
}

/// A finished generation's metadata as the job writes it (the json column's text as stored).
fn done_meta() -> Value {
    let pdf = base64::engine::general_purpose::STANDARD.encode("%PDF-1.4\n% rust ai pages\n");
    json!({
        "complete_name": "Sara <Dev>", "email": "sara@example.test", "temperature": 0.7, "max_tokens": 10_000,
        "ats_template": "harvard_classic", "source": "job_description", "pdf_generated": true,
        "pdf_filename": "sara_dev_tailored_cv.pdf", "pdf_size": 123_456, "pdf_data": pdf, "pdf_version": 3,
        "generated_data": { "professional_summary": "Summary" }
    })
}

fn options() -> Value {
    json!({ "complete_name": "Sara", "email": "sara@example.test", "temperature": 0.7, "max_tokens": 10_000,
            "ats_template": "harvard_classic", "source": "job_description" })
}

fn options_with(key: &str, value: Value) -> Value {
    let mut o = options();
    o[key] = value;
    o
}

fn draft() -> Value {
    json!({ "job_description": "Backend developer with Postgres experience", "resume_id": "RESUME",
            "complete_name": "Sara", "email": "sara@example.test", "temperature": "0.5", "max_tokens": "8000",
            "saved_at": "2026-11-05T09:20:11Z" })
}

/// A user's rows: résumés (key, draft, columns), generations (key, status, attributes), analyses
/// (key, status, attributes).
#[derive(Default)]
struct Spec {
    locale: &'static str,
    counters: i64,
    resumes: Vec<(&'static str, bool, Value)>,
    generations: Vec<(&'static str, &'static str, Value)>,
    analyses: Vec<(&'static str, &'static str, Value)>,
}

static USERS: LazyLock<Vec<(&'static str, Spec)>> = LazyLock::new(|| {
    let spec = |locale| Spec {
        locale,
        ..Spec::default()
    };
    let done_resume = || vec![("done", false, json!({}))];
    let write = |locale, status: &'static str, attrs: Value| Spec {
        locale,
        resumes: done_resume(),
        generations: vec![("g", status, attrs)],
        ..Spec::default()
    };
    let with_meta = |meta: Value| json!({ "resume": "done", "meta": meta });
    let with_draft = |d: Value| json!({ "resume": "done", "is_draft": true, "draft": d });
    let mut draft_json = draft();
    draft_json["temperature"] = json!("");
    draft_json["max_tokens"] = Value::Null;
    let mut draft_short = draft();
    draft_short["job_description"] = json!("tiny");
    let mut float_results = results();
    float_results["overall_score"] = json!(7.5);
    vec![
        // The pages' users: everything they show, in Arabic and English, and the edge rows.
        (
            "pg-ar",
            Spec {
                locale: "ar",
                resumes: vec![
                    (
                        "done",
                        false,
                        json!({ "complete_name": "سارة <أحمد>", "email": "sara@example.test",
                                        "professional_summary": "مهندسة برمجيات & بيانات",
                                        "professional_summary_english": "Software engineer with ten years building Rails platforms" }),
                    ),
                    (
                        "linkedin",
                        false,
                        json!({ "complete_name": "Sara LinkedIn", "email": "li@example.test", "source": "linkedin" }),
                    ),
                    (
                        "draft",
                        true,
                        json!({ "complete_name": "Draft Sara", "email": "draft@example.test", "professional_summary": "ملخص",
                                        "draft_data": { "current_step": 2, "saved_at": "2026-11-05T10:00:00.000Z" } }),
                    ),
                    (
                        "starter",
                        true,
                        json!({ "complete_name": null, "email": null }),
                    ),
                ],
                generations: vec![
                    (
                        "done",
                        "completed",
                        json!({ "resume": "done", "tokens_used": 12_345,
                                               "generated_content": "A tailored <summary>\n\"two\"", "meta": done_meta() }),
                    ),
                    ("running", "processing", with_meta(options())),
                    (
                        "failed",
                        "failed",
                        json!({ "resume": "done", "tokens_used": 0, "meta": options_with("error", json!("timed out")) }),
                    ),
                    ("draft", "draft", with_draft(draft())),
                    ("cancelled", "cancelled", with_meta(options())),
                    (
                        "builder",
                        "completed",
                        json!({ "resume": "done", "ai_model": "cv_builder", "meta": {} }),
                    ),
                    (
                        "pdf-error",
                        "completed",
                        json!({ "resume": null, "generated_content": "Summary",
                                                    "meta": { "pdf_error": "Prawn <failed>", "pdf_generated": false } }),
                    ),
                    (
                        "long",
                        "completed",
                        json!({ "resume": "done", "job_description": "Long description ".repeat(20).trim(),
                                               "generated_content": "Generated text ".repeat(30).trim(),
                                               "meta": { "pdf_generated": true, "pdf_size": 999, "pdf_filename": "cv.pdf" } }),
                    ),
                ],
                analyses: vec![
                    (
                        "done",
                        "completed",
                        json!({ "language": "ar", "results": results(), "target_job": "مهندس <برمجيات>",
                                               "target_industry": "Tech & IT" }),
                    ),
                    (
                        "done-en",
                        "completed",
                        json!({ "language": "en", "results": results(), "original_filename": null }),
                    ),
                    (
                        "running",
                        "processing",
                        json!({ "language": "en", "progress": 40 }),
                    ),
                    (
                        "pending",
                        "pending",
                        json!({ "language": "ar", "progress": 0 }),
                    ),
                    (
                        "failed",
                        "failed",
                        json!({ "language": "ar", "progress": 3, "error_message": "تعذر <التحليل>" }),
                    ),
                    (
                        "failed-blank",
                        "failed",
                        json!({ "language": "en", "progress": 3, "error_message": "" }),
                    ),
                    (
                        "float",
                        "completed",
                        json!({ "language": "ar", "results": float_results }),
                    ),
                ],
                ..Spec::default()
            },
        ),
        (
            "pg-en",
            Spec {
                locale: "en",
                resumes: vec![(
                    "done",
                    false,
                    json!({ "complete_name": "Sam", "email": "sam@example.test", "professional_summary": "Engineer" }),
                )],
                generations: vec![(
                    "done",
                    "completed",
                    json!({ "resume": "done", "tokens_used": 999, "generated_content": "Summary", "meta": done_meta() }),
                )],
                analyses: vec![(
                    "done",
                    "completed",
                    json!({ "language": "en", "results": results() }),
                )],
                ..Spec::default()
            },
        ),
        // No résumé: the generator's pages send the user to the builder; an empty list.
        ("pg-none", spec("ar")),
        // Only drafts: the same for the generator; the list shows them.
        (
            "pg-drafts",
            Spec {
                locale: "en",
                resumes: vec![(
                    "draft",
                    true,
                    json!({ "complete_name": "D", "email": "d@example.test" }),
                )],
                ..Spec::default()
            },
        ),
        // Two drafts the list's deduplicator would delete: Rails answers.
        (
            "pg-dups",
            Spec {
                locale: "ar",
                resumes: vec![
                    (
                        "done",
                        false,
                        json!({ "complete_name": "Dup", "email": "dup@example.test" }),
                    ),
                    (
                        "a",
                        true,
                        json!({ "complete_name": null, "email": "same@example.test" }),
                    ),
                    (
                        "b",
                        true,
                        json!({ "complete_name": null, "email": "same@example.test" }),
                    ),
                ],
                ..Spec::default()
            },
        ),
        // The writes: one user each.
        (
            "w-destroy",
            write("ar", "completed", with_meta(done_meta())),
        ),
        (
            "w-destroy-json",
            write("en", "failed", with_meta(options())),
        ),
        (
            "w-destroy-running",
            write("ar", "processing", with_meta(options())),
        ),
        (
            "w-destroy-overage",
            write(
                "ar",
                "processing",
                with_meta(options_with("overage_key", json!("k1"))),
            ),
        ),
        ("w-destroy-other", spec("ar")),
        ("w-save-draft", write("ar", "failed", with_meta(options()))),
        (
            "w-save-draft-html",
            write("en", "cancelled", with_meta(options())),
        ),
        (
            "w-save-draft-completed",
            write("ar", "completed", with_meta(done_meta())),
        ),
        ("w-resume-draft", write("ar", "draft", with_draft(draft()))),
        (
            "w-resume-draft-json",
            write("en", "draft", with_draft(draft_json)),
        ),
        (
            "w-resume-draft-no-resume",
            Spec {
                locale: "ar",
                generations: vec![(
                    "g",
                    "draft",
                    json!({ "resume": null, "is_draft": true, "draft": draft() }),
                )],
                ..Spec::default()
            },
        ),
        (
            "w-resume-draft-limit",
            Spec {
                counters: 5,
                ..write("ar", "draft", with_draft(draft()))
            },
        ),
        (
            "w-resume-draft-limit-json",
            Spec {
                counters: 5,
                ..write("en", "draft", with_draft(draft()))
            },
        ),
        (
            "w-resume-draft-done",
            write("ar", "completed", with_meta(done_meta())),
        ),
        (
            "w-resume-draft-running",
            write("en", "processing", with_meta(options())),
        ),
        (
            "w-resume-draft-short",
            write(
                "ar",
                "draft",
                json!({ "resume": "done", "is_draft": true, "job_description": "short", "draft": draft_short }),
            ),
        ),
        (
            "w-regenerate-free",
            write("ar", "completed", with_meta(done_meta())),
        ),
        (
            "w-optimize",
            Spec {
                locale: "ar",
                resumes: vec![(
                    "done",
                    false,
                    json!({ "summary": "Developed and managed teams; 5 projects shipped." }),
                )],
                ..Spec::default()
            },
        ),
        (
            "w-optimize-blank",
            Spec {
                locale: "en",
                resumes: vec![("done", false, json!({ "summary": null }))],
                ..Spec::default()
            },
        ),
        ("w-optimize-other", spec("ar")),
        ("w-export-no-id", spec("ar")),
        ("w-export-other", spec("en")),
        (
            "w-edit-update",
            write("ar", "completed", with_meta(done_meta())),
        ),
    ]
});

fn id(index: usize) -> i64 {
    FIRST_ID + index as i64
}

fn ids() -> Vec<i64> {
    (0..USERS.len()).map(id).collect()
}

fn email(name: &str) -> String {
    format!("{name}@{DOMAIN}")
}

/// Rows get ids from their place: résumés 3_000_06x_xxx, generations 3_000_07x_xxx, analyses
/// 3_000_08x_xxx.
fn row_id<T>(
    base: i64,
    rows: impl Fn(&Spec) -> &Vec<T>,
    key_of: impl Fn(&T) -> &str,
    name: &str,
    key: &str,
) -> i64 {
    let index = USERS
        .iter()
        .flat_map(|(user, spec)| rows(spec).iter().map(move |row| (*user, row)))
        .position(|(user, row)| user == name && key_of(row) == key)
        .expect("a seeded row");
    base + index as i64
}

fn resume_id(name: &str, key: &str) -> i64 {
    row_id(3_000_060_001, |s| &s.resumes, |r| r.0, name, key)
}

fn generation_id(name: &str, key: &str) -> i64 {
    row_id(3_000_070_001, |s| &s.generations, |r| r.0, name, key)
}

fn analysis_id(name: &str, key: &str) -> i64 {
    row_id(3_000_080_001, |s| &s.analyses, |r| r.0, name, key)
}

/// A value as SQL: hashes and arrays as their JSON text.
fn q(value: &Value) -> String {
    match value {
        Value::Null => "NULL".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => quote(s),
        other => quote(&to_json(other)),
    }
}

fn insert(table: &str, cols: &Map<String, Value>) -> String {
    format!(
        "INSERT INTO {table} ({}) VALUES ({});\n",
        cols.keys().cloned().collect::<Vec<_>>().join(", "),
        cols.values().map(q).collect::<Vec<_>>().join(", ")
    )
}

/// `hash.merge(other)`: `other`'s values, existing keys where they were.
fn merge(mut base: Map<String, Value>, other: &Value) -> Map<String, Value> {
    if let Some(other) = other.as_object() {
        for (k, v) in other {
            base.insert(k.clone(), v.clone());
        }
    }
    base
}

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

/// `attrs.fetch(key, default)`.
fn fetch(attrs: &Value, key: &str, default: Value) -> Value {
    attrs
        .as_object()
        .and_then(|m| m.get(key))
        .cloned()
        .unwrap_or(default)
}

/// `attrs[key]`.
fn get(attrs: &Value, key: &str) -> Value {
    fetch(attrs, key, Value::Null)
}

/// The Solid Cache rate-limit entries the write cases count in (`cv-generation`, `pdf`).
fn rate_limit_hashes() -> String {
    ids()
        .iter()
        .flat_map(|user| {
            [
                format!("production:rate-limit:cv_generations:cv-generation:{user}"),
                format!("production:rate-limit:api/translations:pdf:{user}"),
            ]
        })
        .map(|key| key_hash(&key).to_string())
        .collect::<Vec<_>>()
        .join(",")
}

pub fn reset() -> Result<()> {
    let list = join_ids(&ids());
    let mut sql = String::from("BEGIN;\n");
    sql += &format!("DELETE FROM cv_generations WHERE user_id IN ({list});\n");
    sql += &format!("DELETE FROM cv_analyses WHERE user_id IN ({list});\n");
    for table in [
        "work_experiences",
        "skills",
        "educations",
        "certifications",
        "languages",
    ] {
        sql += &format!(
            "DELETE FROM {table} WHERE resume_id IN (SELECT id FROM resumes WHERE user_id IN ({list}));\n"
        );
    }
    sql += &format!("DELETE FROM resumes WHERE user_id IN ({list});\n");
    sql += &format!("DELETE FROM users WHERE id IN ({list}) OR email LIKE '%@{DOMAIN}';\n");
    let mut minute = 0;
    for (index, (name, spec)) in USERS.iter().enumerate() {
        let uid = id(index);
        sql += &format!(
            "INSERT INTO users (id, email, name, encrypted_password, locale, job_based_generations_count, created_at, updated_at) \
             VALUES ({uid}, {}, {}, {}, {}, \
             {}, '{T0}', '{T0}');\n",
            quote(&email(name)),
            quote(&format!("AIP {name}")),
            quote(PASSWORD),
            quote(spec.locale),
            spec.counters
        );
        for (key, draft, attrs) in &spec.resumes {
            minute += 1;
            let attrs = merge(
                object(
                    json!({ "complete_name": format!("AIP {name}"), "email": email(name), "source": "manual" }),
                ),
                attrs,
            );
            let cols = merge(
                object(
                    json!({ "id": resume_id(name, key), "user_id": uid, "is_draft": draft,
                               "created_at": at(minute), "updated_at": at(minute + 1) }),
                ),
                &Value::Object(attrs),
            );
            sql += &insert("resumes", &cols);
        }
        if *name == "pg-ar" {
            let rid = resume_id(name, "done");
            sql += &format!(
                "INSERT INTO work_experiences (id, resume_id, job_title, company, created_at, updated_at) VALUES ({EXPERIENCE_ID}, {rid}, 'Engineer', 'Acme', '{T0}', '{T0}');\n"
            );
            sql += &format!(
                "INSERT INTO skills (id, resume_id, category, skill_names, created_at, updated_at) VALUES ({SKILL_ID}, {rid}, 'technical', '[\"Ruby\"]', '{T0}', '{T0}');\n"
            );
            sql += &format!(
                "INSERT INTO educations (id, resume_id, degree, institution, created_at, updated_at) VALUES ({EDUCATION_ID}, {rid}, 'BSc', 'KSU', '{T0}', '{T0}');\n"
            );
        }
        if *name == "w-optimize" {
            let rid = resume_id(name, "done");
            sql += &format!(
                "INSERT INTO work_experiences (id, resume_id, job_title, company, english_description, created_at, updated_at) VALUES \
                 ({}, {rid}, 'Lead', 'Acme Corp', {}, '{T0}', '{T0}');\n",
                EXPERIENCE_ID + 1,
                quote(
                    "Developed the billing platform and managed a team of eight engineers across three countries, \
                       with a focus on leadership, communication and planning."
                )
            );
            for (i, skill) in ["Ruby", "Rust", "Leadership"].iter().enumerate() {
                sql += &format!(
                    "INSERT INTO skills (id, resume_id, name, category, created_at, updated_at) VALUES ({}, {rid}, {}, \
                     {}, '{T0}', '{T0}');\n",
                    SKILL_ID + 1 + i as i64,
                    quote(skill),
                    quote(if i == 2 { "soft" } else { "technical" })
                );
            }
        }
        for (key, status, attrs) in &spec.generations {
            minute += 1;
            let resume = get(attrs, "resume").as_str().map(|r| resume_id(name, r));
            let draft = match get(attrs, "draft") {
                Value::Object(map) => Value::Object(
                    map.into_iter()
                        .map(|(k, v)| {
                            let v = if v.as_str() == Some("RESUME") {
                                json!(resume.map_or(String::new(), |r| r.to_string()))
                            } else {
                                v
                            };
                            (k, v)
                        })
                        .collect(),
                ),
                _ => json!({}),
            };
            let mut cols = Map::new();
            cols.insert("id".into(), json!(generation_id(name, key)));
            cols.insert("user_id".into(), json!(uid));
            cols.insert("resume_id".into(), resume.map_or(Value::Null, |r| json!(r)));
            cols.insert(
                "job_description".into(),
                fetch(attrs, "job_description", json!(JOB)),
            );
            cols.insert("generated_content".into(), get(attrs, "generated_content"));
            cols.insert(
                "ai_model".into(),
                fetch(attrs, "ai_model", json!("gpt-4.1-mini")),
            );
            cols.insert("status".into(), json!(status));
            cols.insert("tokens_used".into(), get(attrs, "tokens_used"));
            cols.insert("metadata".into(), get(attrs, "meta"));
            cols.insert("is_draft".into(), fetch(attrs, "is_draft", json!(false)));
            cols.insert("draft_data".into(), draft);
            cols.insert("created_at".into(), json!(at(minute)));
            cols.insert("updated_at".into(), json!(at(minute + 1)));
            sql += &insert("cv_generations", &cols);
        }
        for (key, status, attrs) in &spec.analyses {
            minute += 1;
            let results = match get(attrs, "results") {
                Value::Null => json!({}),
                other => other,
            };
            let mut cols = Map::new();
            cols.insert("id".into(), json!(analysis_id(name, key)));
            cols.insert("user_id".into(), json!(uid));
            cols.insert("status".into(), json!(status));
            cols.insert(
                "original_filename".into(),
                fetch(attrs, "original_filename", json!("my <cv>.pdf")),
            );
            cols.insert("analysis_results".into(), results);
            cols.insert("error_message".into(), get(attrs, "error_message"));
            cols.insert("target_job".into(), get(attrs, "target_job"));
            cols.insert("target_industry".into(), get(attrs, "target_industry"));
            cols.insert("language".into(), get(attrs, "language"));
            cols.insert(
                "progress".into(),
                fetch(
                    attrs,
                    "progress",
                    json!(if *status == "completed" { 100 } else { 0 }),
                ),
            );
            cols.insert("created_at".into(), json!(at(minute)));
            cols.insert("updated_at".into(), json!(at(minute + 1)));
            sql += &insert("cv_analyses", &cols);
        }
    }
    sql += "COMMIT;\n";
    psql(&database()?, &sql)?;
    psql(
        &cache_database()?,
        &format!(
            "DELETE FROM solid_cache_entries WHERE key_hash IN ({});\n",
            rate_limit_hashes()
        ),
    )?;
    let ids = ids();
    Redis::open()?.remove_jobs("default", |raw| {
        let job = parse_job(raw).unwrap_or(Value::Null);
        includes(&ids, dig(&job, &[Key::Name("args"), Key::Index(1)]))
    })
}

pub fn dump() -> Result<Vec<String>> {
    let db = database()?;
    let ids = ids();
    let list = join_ids(&ids);
    let mut out = vec!["ai pages generations:".to_string()];
    indented(
        &mut out,
        &psql(
            &db,
            &format!(
                "SELECT g.id - 3000070000, u.email, g.status, g.is_draft, g.resume_id - 3000060000, g.job_description,
                        (g.metadata::jsonb - 'pdf_data')::text, g.draft_data::jsonb - 'saved_at', g.draft_data->>'saved_at' IS NOT NULL,
                        g.updated_at = g.created_at + interval '1 minute'
                 FROM cv_generations g JOIN users u ON u.id = g.user_id
                 WHERE g.user_id IN ({list}) AND u.email LIKE 'w-%' ORDER BY g.id\n"
            ),
        )?,
    );
    out.push("ai pages resumes:".into());
    indented(
        &mut out,
        &psql(
            &db,
            &format!(
                "SELECT r.id - 3000060000, u.email, r.is_draft, r.ats_score, r.ats_keywords::text, r.summary,
                        r.professional_summary_english, r.updated_at = r.created_at + interval '1 minute'
                 FROM resumes r JOIN users u ON u.id = r.user_id
                 WHERE r.user_id IN ({list}) ORDER BY r.id\n"
            ),
        )?,
    );
    out.push("ai pages users:".into());
    indented(
        &mut out,
        &psql(
            &db,
            &format!(
                "SELECT email, job_based_generations_count, updated_at = '{T0}' FROM users WHERE id IN ({list}) ORDER BY id\n"
            ),
        )?,
    );
    out.push("ai pages rate limits:".into());
    indented(
        &mut out,
        &psql(
            &cache_database()?,
            &format!(
                "SELECT encode(key, 'escape'), length(value) FROM solid_cache_entries
                 WHERE key_hash IN ({}) ORDER BY 1\n",
                rate_limit_hashes()
            ),
        )?,
    );
    out.push("ai pages jobs:".into());
    for raw in Redis::open()?.lrange("queue:default")?.iter().rev() {
        let Some(job) = parse_job(raw) else { continue };
        let args = dig(&job, &[Key::Name("args")]);
        if !args.is_array() || !includes(&ids, dig(args, &[Key::Index(1)])) {
            continue;
        }
        let field = |name| super::interpolate(dig(&job, &[Key::Name(name)]));
        out.push(format!(
            "  {} {} retry={} {}",
            field("class"),
            field("queue"),
            field("retry"),
            to_json(args)
        ));
    }
    Ok(out)
}
