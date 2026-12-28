//! The recording state of the Coach and Seera Apply writes (rust/README.md; was
//! rust/fixtures/coach_writes.rb): their users, chats, messages, Seera Apply rows, rate limits and
//! jobs. Touches only the users under @cw.rust.test (ids 3_000_000_601..), the chats and messages
//! past FIRST_CHAT_ID and FIRST_MESSAGE_ID, the Seera Apply rows past FIRST_APPLICATION_ID,
//! FIRST_POSTING_ID and FIRST_EMPLOYER_ID, the cache's `production:rate-limit:coach/chats:` and
//! `production:rate-limit:job_applications/` entries and their Coach::TurnJob,
//! JobApplications::MatchJob and JobApplications::SendJob jobs. rust/fixtures/env.sh lists every
//! user but `cw-not-tester` as a Coach and Seera Apply tester.

use serde_json::{Value, json};

use super::{
    Key, PASSWORD, Redis, Result, SECRET_KEY_BASE, active_job_fixed, cache_database, cache_insert,
    checks, database, dig, encrypted_row, encryption_key, indented, interpolate, iso_ok, job_id_ok,
    join_ids, keys, lines, now_nanos, parse_job, parse_job_strict, psql, quote, rate_limits, stamp,
    timing, to_f, to_i, to_json,
};

const DOMAIN: &str = "cw.rust.test";
const FIRST_ID: i64 = 3_000_000_601;
/// Seeded chats and messages start here; reset deletes everything past FIRST_CHAT_ID.
const FIRST_CHAT_ID: i64 = 3_000_070_001;
const NEXT_CHAT_ID: i64 = 3_000_071_000;
const FIRST_MESSAGE_ID: i64 = 3_000_072_001;
const NEXT_MESSAGE_ID: i64 = 3_000_079_000;
const FIRST_APPLICATION_ID: i64 = 3_000_080_001;
const FIRST_POSTING_ID: i64 = 3_000_081_001;
const FIRST_EMPLOYER_ID: i64 = 3_000_082_001;
const CREATED: &str = "2026-11-03 10:20:30.123456";
/// A turn still running whatever the clock says: a user message from the future, not ended.
const FUTURE: &str = "2099-01-01 00:00:00";

/// name, locale. Users whose names start with `msg-`, `chat-`, `prop-` and `send-` each get one
/// chat (see `reset`); `apply-` users get Seera Apply rows.
const USERS: [(&str, &str); 67] = [
    ("msg-ok", "ar"),
    ("msg-en", "en"),
    ("msg-stale", "ar"),
    ("msg-ended", "en"),
    ("msg-busy", "ar"),
    ("msg-blank", "ar"),
    ("msg-long", "en"),
    ("msg-none", "ar"),
    ("msg-number", "ar"),
    ("msg-cap", "en"),
    ("msg-under-cap", "ar"),
    ("msg-limited", "ar"),
    ("msg-limited-json", "en"),
    ("msg-under-limit", "ar"),
    ("msg-other", "ar"),
    ("msg-missing", "ar"),
    ("msg-bad-token", "ar"),
    ("msg-analytics", "ar"),
    ("msg-traced", "ar"),
    ("msg-html", "ar"),
    ("msg-form", "en"),
    ("chat-new", "ar"),
    ("chat-new-en", "en"),
    ("chat-limited", "ar"),
    ("chat-under-limit", "en"),
    ("chat-import", "ar"),
    ("chat-path", "ar"),
    ("chat-none", "en"),
    ("prop-reject", "ar"),
    ("prop-reject-dup", "en"),
    ("prop-reject-missing", "ar"),
    ("prop-accept-missing", "ar"),
    ("prop-accept", "ar"),
    ("prop-reject-number", "ar"),
    ("send-empty", "ar"),
    ("send-empty-en", "en"),
    ("send-mine", "ar"),
    ("send-new", "ar"),
    ("send-gone", "en"),
    ("cw-not-tester", "ar"),
    ("apply-pref-new", "ar"),
    ("apply-pref-same", "en"),
    ("apply-pref-change", "ar"),
    ("apply-pref-en", "en"),
    ("apply-pref-bad-city", "ar"),
    ("apply-pref-long-title", "ar"),
    ("apply-setup-new", "ar"),
    ("apply-setup-edit", "en"),
    ("apply-setup-withdrawn", "ar"),
    ("apply-setup-no-consent", "ar"),
    ("apply-setup-bad-phone", "en"),
    ("apply-setup-limited", "ar"),
    ("apply-setup-http", "ar"),
    ("apply-sending-pause", "ar"),
    ("apply-sending-on", "en"),
    ("apply-sending-off", "ar"),
    ("apply-sending-none", "ar"),
    ("apply-sending-unconsented", "en"),
    ("apply-sending-bad", "ar"),
    ("apply-sending-limited", "ar"),
    ("apply-approve", "ar"),
    ("apply-approve-en", "en"),
    ("apply-approve-stale", "ar"),
    ("apply-skip", "ar"),
    ("apply-skip-stale", "en"),
    ("apply-approve-other", "ar"),
    ("apply-approve-limited", "ar"),
];
/// Seera Apply preferences: name, titles, cities.
const PREFERENCES: [(&str, &[&str], &[&str]); 3] = [
    (
        "apply-pref-same",
        &["Backend Engineer", "مطور"],
        &["riyadh", "remote"],
    ),
    ("apply-pref-change", &["Backend Engineer"], &["riyadh"]),
    ("apply-pref-en", &[], &["jeddah"]),
];
/// Seera Apply profiles: name, state, consented.
const PROFILES: [(&str, &str, bool); 9] = [
    ("apply-setup-edit", "on", true),
    ("apply-setup-withdrawn", "off", false),
    ("apply-setup-limited", "on", true),
    ("apply-sending-pause", "on", true),
    ("apply-sending-on", "paused", true),
    ("apply-sending-off", "on", true),
    ("apply-sending-unconsented", "off", false),
    ("apply-sending-bad", "on", true),
    ("apply-sending-limited", "on", true),
];
/// Seera Apply applications: name, status.
const APPLICATIONS: [(&str, &str); 7] = [
    ("apply-approve", "needs_approval"),
    ("apply-approve-en", "needs_approval"),
    ("apply-approve-stale", "queued"),
    ("apply-skip", "needs_answer"),
    ("apply-skip-stale", "sent"),
    ("apply-approve-other", "needs_approval"),
    ("apply-approve-limited", "needs_approval"),
];
const CONSENT_VERSION: &str = "2026-11-28";
/// Pre-filled rate limits: name, controller path:name, count.
const LIMITED: [(&str, &str, i64); 8] = [
    ("msg-limited", "coach/chats:coach-message", 20),
    ("msg-limited-json", "coach/chats:coach-message", 20),
    ("msg-under-limit", "coach/chats:coach-message", 19),
    ("chat-limited", "coach/chats:coach-chat", 10),
    ("chat-under-limit", "coach/chats:coach-chat", 9),
    (
        "apply-setup-limited",
        "job_applications/profiles:seera-apply-profile",
        30,
    ),
    (
        "apply-sending-limited",
        "job_applications/profiles:seera-apply-profile",
        30,
    ),
    (
        "apply-approve-limited",
        "job_applications/applications:seera-apply-application",
        30,
    ),
];
const COACH_QUEUE: &str = "coach";
const QUEUES: [&str; 3] = [COACH_QUEUE, "default", "apply_browser"];
const JOB_CLASSES: [&str; 3] = [
    "Coach::TurnJob",
    "JobApplications::MatchJob",
    "JobApplications::SendJob",
];

/// The proposals every proposal chat holds.
fn proposals() -> Vec<Value> {
    vec![
        json!({ "id": "p1", "section": "professional_summary", "index": null, "before": "Old", "after": "New <summary> & \"more\"" }),
        json!({ "id": "p2", "section": "work_experience", "index": 0, "before": "Built", "after": ["Led", "Shipped"] }),
    ]
}

fn draft() -> Value {
    json!({
        "complete_name": "Sara <Dev>", "professional_summary": "Old",
        "work_experience": [{ "job_title": "Engineer", "company": "Acme & Sons", "start_date": "2022-03",
                              "responsibilities": ["Built"] }]
    })
}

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
    (0..USERS.len() as i64).map(|i| FIRST_ID + i).collect()
}

fn email(name: &str) -> String {
    format!("{name}@{DOMAIN}")
}

fn chat_id(name: &str) -> i64 {
    FIRST_CHAT_ID + index(name)
}

fn resume_id(name: &str) -> i64 {
    3_000_090_001 + index(name)
}

fn application_id(name: &str) -> i64 {
    FIRST_APPLICATION_ID + index(name)
}

/// The message rows every chat starts with: role, text, created_at, updated_at.
fn messages_for(name: &str, now: i128) -> Vec<(&'static str, String, String, String)> {
    let row = |role, text: &str, created: &str, updated: &str| {
        (
            role,
            text.to_string(),
            created.to_string(),
            updated.to_string(),
        )
    };
    let mut rows = vec![row("assistant", "ما اسمك الكامل؟", CREATED, CREATED)];
    match name {
        "msg-stale" => rows.push(row("user", "Hello?", CREATED, CREATED)),
        "msg-ended" => rows.push(row("user", "Sara", CREATED, "2026-11-03 10:21:00")),
        "msg-busy" => rows.push(row("user", "Still thinking", FUTURE, FUTURE)),
        "msg-cap" | "msg-under-cap" => {
            // The day's user messages (Coach.daily_count), then the coach's reply.
            let today = stamp(now);
            let count = if name == "msg-cap" { 60 } else { 59 };
            rows.extend((0..count).map(|i| row("user", &format!("Message {i}"), &today, &today)));
            rows.push(row("assistant", "Reply", &today, &today));
        }
        _ => {}
    }
    rows
}

fn array(items: &[&str]) -> String {
    format!(
        "ARRAY[{}]::varchar[]",
        items.iter().map(|i| quote(i)).collect::<Vec<_>>().join(",")
    )
}

/// One of this file's jobs: the chat's turn, a user's match, an application's send.
fn ours(job: &Value) -> bool {
    let wrapped = dig(job, &[Key::Name("wrapped")]).as_str().unwrap_or("");
    if !JOB_CLASSES.contains(&wrapped) {
        return false;
    }
    let argument = to_i(dig(
        job,
        &[
            Key::Name("args"),
            Key::Index(0),
            Key::Name("arguments"),
            Key::Index(0),
        ],
    ));
    match wrapped {
        "Coach::TurnJob" => argument >= FIRST_CHAT_ID,
        "JobApplications::MatchJob" => ids().contains(&argument),
        "JobApplications::SendJob" => argument >= FIRST_APPLICATION_ID,
        _ => false,
    }
}

pub fn reset() -> Result<()> {
    let now = now_nanos();
    let list = join_ids(&ids());
    let mut sql = String::from("BEGIN;\n");
    sql += &format!(
        "DELETE FROM coach_messages WHERE id >= {FIRST_MESSAGE_ID} OR coach_chat_id IN \
         (SELECT id FROM coach_chats WHERE user_id IN ({list}) OR id >= {FIRST_CHAT_ID});\n"
    );
    sql +=
        &format!("DELETE FROM coach_chats WHERE user_id IN ({list}) OR id >= {FIRST_CHAT_ID};\n");
    sql += &format!("DELETE FROM resumes WHERE user_id IN ({list});\n");
    sql += &format!(
        "DELETE FROM apply_applications WHERE user_id IN ({list}) OR id >= {FIRST_APPLICATION_ID};\n"
    );
    sql += &format!(
        "DELETE FROM apply_postings WHERE id >= {FIRST_POSTING_ID} AND id < {FIRST_EMPLOYER_ID};\n"
    );
    sql += &format!(
        "DELETE FROM apply_employers WHERE id >= {FIRST_EMPLOYER_ID} AND id < {};\n",
        FIRST_EMPLOYER_ID + 1000
    );
    sql += &format!("DELETE FROM apply_profiles WHERE user_id IN ({list});\n");
    sql += &format!("DELETE FROM apply_preferences WHERE user_id IN ({list});\n");
    sql += &format!("DELETE FROM users WHERE id IN ({list}) OR email LIKE '%@{DOMAIN}';\n");
    for (name, locale) in USERS {
        sql += &format!(
            "INSERT INTO users (id, email, name, encrypted_password, locale, created_at, updated_at) \
             VALUES ({}, '{}', 'CW {name}', '{PASSWORD}', '{locale}', '{CREATED}', '{CREATED}');\n",
            id(name),
            email(name)
        );
    }
    // send-mine's chat names its résumé; send-gone's names send-new's (not the user's).
    for name in ["send-mine", "send-new"] {
        sql += &format!(
            "INSERT INTO resumes (id, user_id, title, complete_name, is_draft, source, created_at, updated_at) \
             VALUES ({}, {}, 'CV', 'Sara', false, 'manual', '{CREATED}', '{CREATED}');\n",
            resume_id(name),
            id(name)
        );
    }
    for (name, titles, cities) in PREFERENCES {
        sql += &format!(
            "INSERT INTO apply_preferences (user_id, titles, cities, created_at, updated_at) VALUES ({}, \
             {}, {}, '{CREATED}', '{CREATED}');\n",
            id(name),
            array(titles),
            array(cities)
        );
    }
    for (name, state, consented) in PROFILES {
        sql += &format!(
            "INSERT INTO apply_profiles (user_id, nationality, visa_status, notice_period, expected_salary_sar, phone, \
             linkedin_url, state, consent_version, consented_at, saved_answers, created_at, updated_at) VALUES \
             ({}, 'Saudi', 'saudi_citizen', 'one_month', 25000, '+966501234567', \
             'https://www.linkedin.com/in/rust-cw', '{state}', {}, \
             {}, '{{}}', '{CREATED}', '{CREATED}');\n",
            id(name),
            if consented {
                format!("'{CONSENT_VERSION}'")
            } else {
                "NULL".into()
            },
            if consented {
                format!("'{CREATED}'")
            } else {
                "NULL".into()
            }
        );
    }
    sql += &format!(
        "INSERT INTO apply_employers (id, name, ats, identifier, created_at, updated_at) VALUES \
         ({FIRST_EMPLOYER_ID}, 'CW Employer', 'greenhouse', 'cw-rust-test', '{CREATED}', '{CREATED}');\n"
    );
    sql += &format!(
        "INSERT INTO apply_postings (id, employer_id, external_id, title, url, apply_url, fetched_at, created_at, \
         updated_at) VALUES ({FIRST_POSTING_ID}, {FIRST_EMPLOYER_ID}, 'cw-1', 'Backend Engineer', \
         'https://example.test/jobs/1', 'https://example.test/jobs/1/apply', '{CREATED}', '{CREATED}', '{CREATED}');\n"
    );
    for (name, status) in APPLICATIONS {
        // apply-approve-other's row belongs to apply-approve, who has one for this posting already.
        if name == "apply-approve-other" {
            continue;
        }
        sql += &format!(
            "INSERT INTO apply_applications (id, user_id, posting_id, status, channel, hold, created_at, updated_at) \
             VALUES ({}, {}, {FIRST_POSTING_ID}, '{status}', 'greenhouse', \
             {}, '{CREATED}', '{CREATED}');\n",
            application_id(name),
            id(name),
            if status == "needs_approval" {
                "'paused'"
            } else {
                "NULL"
            }
        );
    }
    let encryption = crate::rails_session::ArEncryption::derive_with(
        crate::rails_session::KeyDigest::Sha1,
        SECRET_KEY_BASE,
    );
    let mut message_id = FIRST_MESSAGE_ID;
    for (name, _) in USERS {
        if !["msg-", "prop-", "send-"]
            .iter()
            .any(|p| name.starts_with(p))
            || name == "msg-missing"
        {
            continue;
        }
        let owner = if name == "msg-other" {
            id("msg-ok")
        } else {
            id(name)
        };
        let draft = if (name.starts_with("prop-") || name.starts_with("send-"))
            && !name.starts_with("send-empty")
        {
            draft()
        } else {
            json!({})
        };
        let mut chat_proposals = if name.starts_with("prop-") {
            proposals()
        } else {
            vec![]
        };
        if name == "prop-reject-dup" {
            chat_proposals.push(proposals()[0].clone());
        }
        if name == "prop-reject-number" {
            let mut first = proposals()[0].clone();
            first["id"] = json!(7);
            chat_proposals = vec![first];
        }
        let resume = match name {
            "send-mine" => resume_id("send-mine").to_string(),
            "send-gone" => resume_id("send-new").to_string(),
            _ => "NULL".into(),
        };
        sql += &format!(
            "INSERT INTO coach_chats (id, user_id, path, draft, proposals, resume_id, created_at, updated_at) \
             VALUES ({}, {owner}, 'scratch', {}, {}, \
             {resume}, '{CREATED}', '{CREATED}');\n",
            chat_id(name),
            quote(&to_json(&draft)),
            quote(&to_json(&Value::Array(chat_proposals)))
        );
        for (role, text, created, updated) in messages_for(name, now) {
            sql += &format!(
                "INSERT INTO coach_messages (id, coach_chat_id, role, content, fields, created_at, updated_at) \
                 VALUES ({message_id}, {}, '{role}', {}, '[]', '{created}', '{updated}');\n",
                chat_id(name),
                quote(&encryption.encrypt(&text))
            );
            message_id += 1;
        }
    }
    sql += &format!("SELECT setval('coach_chats_id_seq', {NEXT_CHAT_ID}, false);\n");
    sql += &format!("SELECT setval('coach_messages_id_seq', {NEXT_MESSAGE_ID}, false);\n");
    sql += "COMMIT;\n";
    psql(&database()?, &sql)?;

    let mut cache = String::from(
        "BEGIN;\nDELETE FROM solid_cache_entries WHERE key LIKE 'production:rate-limit:coach/chats:%'::bytea \
         OR key LIKE 'production:rate-limit:job_applications/%'::bytea;\n",
    );
    for (name, scope, count) in LIMITED {
        let key = format!("production:rate-limit:{scope}:{}", id(name));
        cache += &cache_insert(&key, count, to_f(now) + 3600.0)?;
    }
    cache += "COMMIT;\n";
    psql(&cache_database()?, &cache)?;

    let mut r = Redis::open()?;
    for queue in QUEUES {
        r.remove_jobs(queue, |raw| parse_job(raw).is_some_and(|job| ours(&job)))?;
    }
    Ok(())
}

pub fn dump() -> Result<Vec<String>> {
    let db = database()?;
    let list = join_ids(&ids());
    let mut out = vec!["coach writes chats:".to_string()];
    indented(
        &mut out,
        &psql(
            &db,
            &format!(
                "SELECT c.id - {FIRST_CHAT_ID}, u.email, c.path, c.draft::text, c.proposals::text, c.resume_id,
                        c.created_at = c.updated_at, c.updated_at > '{CREATED}'
                 FROM coach_chats c JOIN users u ON u.id = c.user_id WHERE c.user_id IN ({list}) ORDER BY c.id\n"
            ),
        )?,
    );
    out.push("coach writes messages:".into());
    let key = encryption_key();
    let rows = psql(
        &db,
        &format!(
            "SELECT m.id - {FIRST_MESSAGE_ID}, m.coach_chat_id - {FIRST_CHAT_ID}, m.role, m.fields::text,
                    m.created_at = m.updated_at, m.content
             FROM coach_messages m JOIN coach_chats c ON c.id = m.coach_chat_id
             WHERE c.user_id IN ({list}) AND m.id >= {NEXT_MESSAGE_ID}
             ORDER BY m.id\n"
        ),
    )?;
    out.extend(lines(&rows).map(|line| format!("  {}", encrypted_row(&key, line, false))));
    let sections = [
        (
            "coach writes message counts:",
            format!(
                "SELECT u.email, count(m.id) FROM users u JOIN coach_chats c ON c.user_id = u.id
                 JOIN coach_messages m ON m.coach_chat_id = c.id WHERE u.id IN ({list}) GROUP BY u.email ORDER BY u.email\n"
            ),
        ),
        (
            "apply writes preferences:",
            format!(
                "SELECT u.email, p.titles, p.cities, p.created_at = p.updated_at, p.updated_at > '{CREATED}'
                 FROM apply_preferences p JOIN users u ON u.id = p.user_id WHERE p.user_id IN ({list}) ORDER BY u.id\n"
            ),
        ),
        (
            "apply writes profiles:",
            format!(
                "SELECT u.email, p.nationality, p.visa_status, p.notice_period, p.expected_salary_sar, p.phone, p.linkedin_url,
                        p.state, p.consent_version, p.consented_at IS NOT NULL, p.consented_at > '{CREATED}', p.saved_answers::text,
                        p.created_at = p.updated_at, p.updated_at > '{CREATED}'
                 FROM apply_profiles p JOIN users u ON u.id = p.user_id WHERE p.user_id IN ({list}) ORDER BY u.id\n"
            ),
        ),
        (
            "apply writes applications:",
            format!(
                "SELECT a.id - {FIRST_APPLICATION_ID}, u.email, a.status, a.hold, a.approved_at IS NOT NULL,
                        a.updated_at > '{CREATED}'
                 FROM apply_applications a JOIN users u ON u.id = a.user_id WHERE a.user_id IN ({list}) ORDER BY a.id\n"
            ),
        ),
    ];
    for (title, sql) in sections {
        out.push(title.into());
        indented(&mut out, &psql(&db, &sql)?);
    }
    out.push("coach writes rate limits:".into());
    for limit in rate_limits(
        "key LIKE 'production:rate-limit:coach/chats:%'::bytea
         OR key LIKE 'production:rate-limit:job_applications/%'::bytea",
    )? {
        out.push(limit.line(""));
    }
    out.push("coach writes jobs:".into());
    let mut r = Redis::open()?;
    for queue in QUEUES {
        for raw in r.lrange(&format!("queue:{queue}"))?.iter().rev() {
            let job = parse_job_strict(raw)?;
            if ours(&job) {
                out.push(format!("  {}", describe(&job)));
            }
        }
    }
    let mut queues: Vec<String> = r
        .smembers("queues")?
        .into_iter()
        .filter(|q| q == COACH_QUEUE || q == "apply_browser")
        .collect();
    queues.sort();
    queues.dedup();
    out.push(format!(
        "  queues: {}",
        super::inspect(&Value::from(queues))
    ));
    Ok(out)
}

/// A job as Rails' worker reads it, minus what is random (ids, times, trace ids), with checks.
fn describe(job: &Value) -> String {
    let data = dig(job, &[Key::Name("args"), Key::Index(0)]);
    let wrapped = dig(job, &[Key::Name("wrapped")]).as_str().unwrap_or("");
    let argument = |i| to_i(dig(data, &[Key::Name("arguments"), Key::Index(i)]));
    let arguments = match wrapped {
        "Coach::TurnJob" => json!([argument(0) - FIRST_CHAT_ID, argument(1) - NEXT_MESSAGE_ID]),
        "JobApplications::MatchJob" => {
            let name = usize::try_from(argument(0) - FIRST_ID)
                .ok()
                .and_then(|i| USERS.get(i))
                .map_or("", |u| u.0);
            json!([email(name)])
        }
        _ => json!([argument(0) - FIRST_APPLICATION_ID]),
    };
    let mut items = vec![
        ("keys", keys(job)),
        ("job_keys", keys(data)),
        ("arguments", to_json(&arguments)),
        ("locale", interpolate(dig(data, &[Key::Name("locale")]))),
        ("fixed", active_job_fixed(job, data)),
        (
            "job_id",
            job_id_ok(dig(data, &[Key::Name("job_id")])).to_string(),
        ),
        ("iso", iso_ok(data, job).to_string()),
    ];
    items.extend(timing(job));
    checks(&items)
}
