//! The admin panel's recording state (rust/README.md, Admin; was rust/fixtures/admin_state.rb):
//! what the admin write cases and the email load test pages read and write.
//!
//! Reset: Sidekiq's queues, counters and sets in REDIS_URL start the same every run (the email
//! load test page and its monitor print them): every `queue:*` list, `queues`, `retry`, `dead`,
//! `schedule`, `stat:processed` and `stat:failed` go, then `queues` lists `default` and `mailers`
//! (one job in it), with fixed counters. Dump: those, the jobs the load test enqueued, and the rows
//! the admin write cases touch (seed.rb's :empty user and résumé, the rows created past its
//! NEXT_IDS, seed_pdf.rb's AI generations, which the PDF redraw rewrites).

use serde_json::Value;

use super::{
    Key, Redis, Result, database, dig, indented, interpolate, jid_ok, job_id_ok, psql, to_json,
};

/// The user and the résumé the write cases edit (seed.rb's :empty user and résumé).
const EDITED_USER: i64 = 3_000_000_003;
const EDITED_RESUME: i64 = 3_000_000_103;
/// The ids each table's next row gets (seed.rb's NEXT_IDS), and the 99 after it.
const CREATED: [(&str, i64); 7] = [
    ("resumes", 3_000_000_500),
    ("work_experiences", 3_000_001_500),
    ("skills", 3_000_002_500),
    ("educations", 3_000_003_500),
    ("certifications", 3_000_004_500),
    ("languages", 3_000_005_500),
    ("ai_translations", 3_000_007_500),
];
/// seed_pdf.rb's AI generations, which POST /admin/cv_generations/regenerate_all_pdfs redraws
/// (those with generated data): their metadata in stored order, the bytes of a redrawn PDF (Rust's
/// differ from Prawn's, rust/README.md CV PDFs), its size and time left out.
const PDF_GENERATIONS: (i64, i64) = (3_000_008_201, 3_000_008_299);
/// A mail job left in the `mailers` queue (stop_test clears it).
const MAILER_JOB: &str = r#"{"retry":true,"queue":"mailers","wrapped":"ActionMailer::MailDeliveryJob","args":[{"job_class":"ActionMailer::MailDeliveryJob","job_id":"00000000-0000-4000-8000-000000000001","arguments":["UserMailer","welcome","deliver_now",{"args":[]}]}],"class":"Sidekiq::ActiveJob::Wrapper","jid":"0123456789abcdef01234567","created_at":1797000000000,"enqueued_at":1797000000000}"#;

pub fn reset() -> Result<()> {
    database()?;
    let mut r = Redis::open()?;
    let queues: Vec<Vec<u8>> = r.call("KEYS", &[b"queue:*"])?;
    if !queues.is_empty() {
        let names: Vec<&[u8]> = queues.iter().map(Vec::as_slice).collect();
        r.call::<i64>("DEL", &names)?;
    }
    r.call::<i64>(
        "DEL",
        &[
            b"queues",
            b"retry",
            b"dead",
            b"schedule",
            b"stat:processed",
            b"stat:failed",
        ],
    )?;
    r.call::<i64>("SADD", &[b"queues", b"default", b"mailers"])?;
    r.call::<i64>("LPUSH", &[b"queue:mailers", MAILER_JOB.as_bytes()])?;
    r.call::<()>("SET", &[b"stat:processed", b"12"])?;
    r.call::<()>("SET", &[b"stat:failed", b"3"])?;
    Ok(())
}

pub fn dump() -> Result<Vec<String>> {
    let mut out = vec!["admin:".to_string()];
    let mut r = Redis::open()?;
    let mut names = r.smembers("queues")?;
    names.sort();
    let mut counts = Vec::new();
    for name in &names {
        let length: i64 = r.call("LLEN", &[format!("queue:{name}").as_bytes()])?;
        counts.push(format!("{name}={length}"));
    }
    out.push(format!("  queues: {}", counts.join(" ")));
    let mut sets = Vec::new();
    for set in ["retry", "dead", "schedule"] {
        let size: i64 = r.call("ZCARD", &[set.as_bytes()])?;
        sets.push(format!("{set}={size}"));
    }
    out.push(format!("  sets: {}", sets.join(" ")));
    for raw in r.lrange("queue:default")? {
        let Ok(job) = serde_json::from_slice::<Value>(&raw) else {
            continue;
        };
        if !interpolate(dig(&job, &[Key::Name("wrapped")])).ends_with("EmailLoadTestJob") {
            continue;
        }
        let data = dig(&job, &[Key::Name("args"), Key::Index(0)]);
        let field = |value: &Value, name| dig(value, &[Key::Name(name)]).clone();
        let fixed = Value::Array(vec![
            field(&job, "retry"),
            field(&job, "queue"),
            field(&job, "wrapped"),
            field(&job, "class"),
            field(data, "job_class"),
            field(data, "queue_name"),
            field(data, "arguments"),
            field(data, "locale"),
            field(data, "executions"),
            field(data, "priority"),
        ]);
        out.push(format!(
            "  job: {} job_id={} jid={}",
            to_json(&fixed),
            job_id_ok(dig(data, &[Key::Name("job_id")])),
            jid_ok(&job)
        ));
    }
    let created: Vec<String> = CREATED
        .iter()
        .map(|(table, first)| {
            let edited = match *table {
                "resumes" => format!(" OR id = {EDITED_RESUME}"),
                "ai_translations" => String::new(),
                _ => format!(" OR resume_id = {EDITED_RESUME}"),
            };
            format!(
                "SELECT '{table} ' || (to_jsonb(x) - 'created_at' - 'updated_at' || jsonb_build_object('updated_at', pg_temp.ts(updated_at)))::text \
                 FROM {table} x WHERE id BETWEEN {first} AND {}{edited} ORDER BY id;",
                first + 99
            )
        })
        .collect();
    let (first_pdf, last_pdf) = PDF_GENERATIONS;
    let sql = format!(
        r#"CREATE FUNCTION pg_temp.ts(t timestamp) RETURNS text LANGUAGE sql AS $$
  SELECT CASE WHEN t IS NULL THEN NULL
              WHEN t < timestamp '2026-11-02' THEN to_char(t, 'YYYY-MM-DD"T"HH24:MI:SS.US')
              ELSE 'written' END
$$;
CREATE FUNCTION pg_temp.pdf_ts(t timestamp) RETURNS text LANGUAGE sql AS $$
  SELECT CASE WHEN t < timestamp '2026-12-02' THEN to_char(t, 'YYYY-MM-DD"T"HH24:MI:SS') ELSE 'written' END
$$;
SELECT 'users ' || count(*) || ' test=' || count(*) FILTER (WHERE email LIKE '%test%') FROM users;
SELECT 'user ' || (to_jsonb(u) - 'encrypted_password' - 'created_at' - 'updated_at'
         || jsonb_build_object('updated_at', pg_temp.ts(updated_at)))::text
  FROM users u WHERE id = {EDITED_USER};
{}
SELECT 'cv_generations ' || (to_jsonb(x) - 'created_at' - 'updated_at' || jsonb_build_object('updated_at', pg_temp.ts(updated_at)))::text
  FROM cv_generations x WHERE id BETWEEN 3000006001 AND 3000006006 ORDER BY id;
SELECT 'pdf generation ' || g.id || ' ' || coalesce(pg_temp.pdf_ts(g.updated_at), '') || ' ' || coalesce((
         SELECT string_agg(e.key || '=' || CASE
                  WHEN e.key IN ('pdf_data', 'pdf_size', 'pdf_generated_at') AND g.updated_at > timestamp '2026-12-02'
                    THEN 'redrawn'
                  WHEN e.key = 'pdf_data' THEN md5(e.value::text)
                  ELSE e.value::text END, ' ' ORDER BY e.n)
         FROM json_each(g.metadata) WITH ORDINALITY AS e(key, value, n)), 'NULL')
  FROM cv_generations g WHERE g.id BETWEEN {first_pdf} AND {last_pdf} ORDER BY g.id;
"#,
        created.join("\n")
    );
    indented(&mut out, &psql(&database()?, &sql)?);
    Ok(out)
}
