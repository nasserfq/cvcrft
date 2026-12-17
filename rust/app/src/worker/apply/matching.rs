//! `JobApplications::MatchJob#perform(user_id = nil)` with `Matcher`, `CvFacts` and `AiUsage`.
//!
//! - One user, or every preference with titles and cities (by preference id); each enabled user
//!   matched, then `QueueJob.perform_later(user.id)`. A failure for one user is logged (and sent
//!   to Sentry where Rails' would) and the run goes on; an open AI breaker ends the run, logged.
//! - `Matcher#call`: the user's preference (`ready?`), newest finished résumé, today's
//!   `apply_ai_usages` row (`AiUsage.for` creates it), the candidates (open, fetched in the last
//!   2 days, in the user's cities, not scored, newest first, 2000 at most, sharing a title word),
//!   then per batch of 5 `AiUsage.reserve!` under the row lock and one AI call
//!   (`AiModel.complete`, temperature 0.2, 800 tokens). An open breaker gives the batch's
//!   reservation back (`bump!` by minus its size) and raises; any other AI failure keeps it. The
//!   reply's `scores` become `apply_matches` rows (`insert_all`, unique per user and posting).

use std::time::SystemTime;

use serde_json::{Map, Value, json};
use sqlx::{PgPool, Row};

use super::text;
use super::{DAILY_SCORE_LIMIT, Running, User, find_user, today};
use crate::effects::as_json::encode as active_support_json;
use crate::effects::pg::timestamp;
use crate::worker::bedrock::OPEN_ERROR;
use crate::worker::jobs::Jobs;
use crate::worker::{Failure, Outcome};

const BATCH: usize = 5;
const SCAN_LIMIT: i64 = 2_000;
const DESCRIPTION_CHARS: usize = 1_500;
const CV_FACTS_MAX_CHARS: usize = 6_000;
pub const MATCH_SYSTEM_PROMPT: &str = "You rate how well a candidate fits a job, 1-10. Use only the CV facts given.\nReply JSON {\"scores\":[{\"posting_id\":int,\"score\":int,\"reason\":\"one sentence\"}]}.\n";

/// `AiUsage::COUNTERS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Counter {
    Scores,
    Packs,
}

impl Counter {
    fn column(self) -> &'static str {
        match self {
            Counter::Scores => "scores",
            Counter::Packs => "packs",
        }
    }
}

/// `AiUsage.for(user, day)`: today's row, created when missing. Returns the counter's value.
pub async fn usage_for(db: &PgPool, user_id: i64, counter: Counter) -> Result<i32, Failure> {
    let day = today(SystemTime::now());
    let sql = format!(
        "SELECT {} FROM apply_ai_usages WHERE user_id = $1 AND day = $2::date LIMIT 1",
        counter.column()
    );
    let found: Option<i32> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(user_id)
        .bind(&day)
        .fetch_optional(db)
        .await
        .map_err(Failure::pg)?;
    if let Some(value) = found {
        return Ok(value);
    }
    let now = timestamp(SystemTime::now());
    sqlx::query(
        "INSERT INTO apply_ai_usages (user_id, day, created_at, updated_at) \
         VALUES ($1, $2::date, $3::timestamp, $3::timestamp) ON CONFLICT (user_id, day) DO NOTHING",
    )
    .bind(user_id)
    .bind(&day)
    .bind(&now)
    .execute(db)
    .await
    .map_err(Failure::pg)?;
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(user_id)
        .bind(&day)
        .fetch_one(db)
        .await
        .map_err(Failure::pg)
}

/// `AiUsage.remaining(user, counter, limit)`.
pub async fn remaining(
    db: &PgPool,
    user_id: i64,
    counter: Counter,
    limit: i32,
) -> Result<i32, Failure> {
    Ok((limit - usage_for(db, user_id, counter).await?).max(0))
}

/// `AiUsage.bump!(user, counter, n)`: today's row made if needed, then `update_counters`.
pub async fn bump(db: &PgPool, user_id: i64, counter: Counter, n: i32) -> Result<(), Failure> {
    let day = today(SystemTime::now());
    let now = timestamp(SystemTime::now());
    sqlx::query(
        "INSERT INTO apply_ai_usages (user_id, day, created_at, updated_at) \
         VALUES ($1, $2::date, $3::timestamp, $3::timestamp) ON CONFLICT (user_id, day) DO NOTHING",
    )
    .bind(user_id)
    .bind(&day)
    .bind(&now)
    .execute(db)
    .await
    .map_err(Failure::pg)?;
    let column = counter.column();
    let sql = format!(
        "UPDATE apply_ai_usages SET {column} = COALESCE({column}, 0) + $3 WHERE user_id = $1 AND day = $2::date"
    );
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(user_id)
        .bind(&day)
        .bind(n)
        .execute(db)
        .await
        .map_err(Failure::pg)?;
    Ok(())
}

/// `AiUsage.reserve!(user, counter, n, limit)`: up to `n` of what is left, under the row lock.
pub async fn reserve(
    db: &PgPool,
    user_id: i64,
    counter: Counter,
    n: i32,
    limit: i32,
) -> Result<i32, Failure> {
    usage_for(db, user_id, counter).await?;
    let day = today(SystemTime::now());
    let column = counter.column();
    let mut tx = db.begin().await.map_err(Failure::pg)?;
    let sql = format!(
        "SELECT id, {column} FROM apply_ai_usages WHERE user_id = $1 AND day = $2::date LIMIT 1 FOR UPDATE"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(user_id)
        .bind(&day)
        .fetch_optional(&mut *tx)
        .await
        .map_err(Failure::pg)?
        .ok_or_else(|| {
            Failure::new(
                "ActiveRecord::RecordNotFound",
                "Couldn't find JobApplications::AiUsage",
            )
        })?;
    let id: i64 = row.get(0);
    let used: i32 = row.get(1);
    let taken = n.clamp(0, (limit - used).max(0));
    if taken > 0 {
        let sql = format!(
            "UPDATE apply_ai_usages SET {column} = $2, updated_at = $3::timestamp WHERE id = $1"
        );
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .bind(used + taken)
            .bind(timestamp(SystemTime::now()))
            .execute(&mut *tx)
            .await
            .map_err(Failure::pg)?;
    }
    tx.commit().await.map_err(Failure::pg)?;
    Ok(taken)
}

/// `ResumeBuilder::PublicApi.latest_complete(user)`'s id.
pub async fn latest_complete(db: &PgPool, user_id: i64) -> Result<Option<i64>, Failure> {
    sqlx::query_scalar(
        "SELECT id FROM resumes WHERE user_id = $1 AND is_draft = FALSE \
         ORDER BY updated_at DESC, id DESC LIMIT 1",
    )
    .bind(user_id)
    .fetch_optional(db)
    .await
    .map_err(Failure::pg)
}

/// `PublicApi.parse_responsibilities(raw)` as `Array(...)` sees it.
fn responsibilities(raw: Option<String>) -> Vec<Value> {
    let Some(raw) = raw else { return Vec::new() };
    match crate::worker::generation::ruby_json(&raw) {
        crate::worker::generation::RubyJson::Parsed(value) => text::array(&value),
        _ => raw
            .split('\n')
            .map(|line| text::strip(line).to_string())
            .filter(|line| !text::blank(line))
            .map(Value::from)
            .collect(),
    }
}

/// `ResumeBuilder::PublicApi.read(user, resume_id)`: the header fields and the sections, in
/// Ruby's key order. `None` when the résumé is not the user's (`RecordNotFound`).
pub async fn read_resume(
    db: &PgPool,
    user_id: i64,
    resume_id: i64,
) -> Result<Option<Map<String, Value>>, Failure> {
    let row = sqlx::query(
        "SELECT complete_name, email, phone_number, city, country, professional_summary, \
         professional_summary_english FROM resumes WHERE user_id = $1 AND id = $2 LIMIT 1",
    )
    .bind(user_id)
    .bind(resume_id)
    .fetch_optional(db)
    .await
    .map_err(Failure::pg)?;
    let Some(row) = row else { return Ok(None) };
    let mut cv = Map::new();
    for field in [
        "complete_name",
        "email",
        "phone_number",
        "city",
        "country",
        "professional_summary",
        "professional_summary_english",
    ] {
        let value: Option<String> = row.get(field);
        cv.insert(field.into(), value.map_or(Value::Null, Value::from));
    }
    let opt = |v: Option<String>| v.map_or(Value::Null, Value::from);
    let work = sqlx::query(
        "SELECT job_title, company, start_date, end_date, is_current, responsibilities \
         FROM work_experiences WHERE resume_id = $1 ORDER BY id",
    )
    .bind(resume_id)
    .fetch_all(db)
    .await
    .map_err(Failure::pg)?
    .into_iter()
    .map(|r| {
        let is_current: Option<bool> = r.get("is_current");
        json!({
            "job_title": opt(r.get("job_title")),
            "company": opt(r.get("company")),
            "start_date": opt(r.get("start_date")),
            "end_date": opt(r.get("end_date")),
            "is_current": is_current,
            "responsibilities": responsibilities(r.get("responsibilities")),
        })
    })
    .collect();
    cv.insert("work_experience".into(), Value::Array(work));
    let education = sqlx::query(
        "SELECT degree, institution, start_date, end_date, gpa, is_current FROM educations \
         WHERE resume_id = $1 ORDER BY id",
    )
    .bind(resume_id)
    .fetch_all(db)
    .await
    .map_err(Failure::pg)?
    .into_iter()
    .map(|r| {
        let is_current: Option<bool> = r.get("is_current");
        json!({
            "degree": opt(r.get("degree")),
            "institution": opt(r.get("institution")),
            "start_date": opt(r.get("start_date")),
            "end_date": opt(r.get("end_date")),
            "gpa": opt(r.get("gpa")),
            "is_current": is_current,
        })
    })
    .collect();
    cv.insert("education".into(), Value::Array(education));
    let mut skills = Vec::new();
    for r in
        sqlx::query("SELECT category, skill_names FROM skills WHERE resume_id = $1 ORDER BY id")
            .bind(resume_id)
            .fetch_all(db)
            .await
            .map_err(Failure::pg)?
    {
        let raw: Option<String> = r.get("skill_names");
        let names = match raw.filter(|raw| !text::blank(raw)) {
            None => Value::Null,
            Some(raw) => match crate::worker::generation::ruby_json(&raw) {
                crate::worker::generation::RubyJson::Parsed(value) => value,
                _ => {
                    return Err(Failure::new(
                        "JSON::ParserError",
                        "skill_names Rust does not decode as Rails",
                    ));
                }
            },
        };
        skills
            .push(json!({"category": opt(r.get("category")), "skill_names": text::array(&names)}));
    }
    cv.insert("skills".into(), Value::Array(skills));
    let certifications = sqlx::query("SELECT name, organization, date FROM certifications WHERE resume_id = $1 ORDER BY id")
        .bind(resume_id)
        .fetch_all(db)
        .await
        .map_err(Failure::pg)?
        .into_iter()
        .map(|r| json!({"name": opt(r.get("name")), "organization": opt(r.get("organization")), "date": opt(r.get("date"))}))
        .collect();
    cv.insert("certifications".into(), Value::Array(certifications));
    let languages = sqlx::query(
        "SELECT language, proficiency FROM languages WHERE resume_id = $1 ORDER BY id",
    )
    .bind(resume_id)
    .fetch_all(db)
    .await
    .map_err(Failure::pg)?
    .into_iter()
    .map(|r| json!({"language": opt(r.get("language")), "proficiency": opt(r.get("proficiency"))}))
    .collect();
    cv.insert("languages".into(), Value::Array(languages));
    Ok(Some(cv))
}

/// `CvFacts#to_prompt`: no name, email or phone; 6000 characters at most.
pub fn cv_facts(cv: &Map<String, Value>) -> String {
    let get = |k: &str| cv.get(k).cloned().unwrap_or(Value::Null);
    let summary = match get("professional_summary_english") {
        Value::String(s) if !text::blank(&s) => Value::String(s),
        _ => get("professional_summary"),
    };
    let work: Vec<Value> = text::array(&get("work_experience"))
        .iter()
        .map(|w| {
            let mut out = Map::new();
            for k in [
                "job_title",
                "company",
                "start_date",
                "end_date",
                "is_current",
            ] {
                if let Some(v) = w.get(k) {
                    out.insert(k.into(), v.clone());
                }
            }
            let items: Vec<Value> = text::array(&w["responsibilities"])
                .into_iter()
                .take(4)
                .collect();
            out.insert("responsibilities".into(), Value::Array(items));
            Value::Object(out)
        })
        .collect();
    let education: Vec<Value> = text::array(&get("education"))
        .iter()
        .map(|e| {
            let mut out = Map::new();
            for k in ["degree", "institution", "start_date", "end_date"] {
                if let Some(v) = e.get(k) {
                    out.insert(k.into(), v.clone());
                }
            }
            Value::Object(out)
        })
        .collect();
    let mut skills: Vec<Value> = Vec::new();
    for s in text::array(&get("skills")) {
        for name in text::array(&s["skill_names"]) {
            if !skills.contains(&name) {
                skills.push(name);
            }
        }
    }
    let certifications: Vec<Value> = text::array(&get("certifications"))
        .iter()
        .map(|c| c["name"].clone())
        .collect();
    let mut facts = Map::new();
    facts.insert("summary".into(), summary);
    facts.insert("work_experience".into(), Value::Array(work));
    facts.insert("education".into(), Value::Array(education));
    facts.insert("skills".into(), Value::Array(skills));
    facts.insert("certifications".into(), Value::Array(certifications));
    facts.insert("languages".into(), get("languages"));
    let json = active_support_json(&Value::Object(facts.clone()));
    if json.chars().count() <= CV_FACTS_MAX_CHARS {
        return json;
    }
    if let Some(Value::Array(work)) = facts.get_mut("work_experience") {
        for w in work {
            if let Some(w) = w.as_object_mut() {
                w.remove("responsibilities");
            }
        }
    }
    text::first(
        &active_support_json(&Value::Object(facts)),
        CV_FACTS_MAX_CHARS,
    )
}

/// A candidate posting for the matcher.
struct Candidate {
    id: i64,
    title: String,
    company: Option<String>,
    location: Option<String>,
    description: Option<String>,
}

impl Jobs {
    /// `MatchJob#perform(user_id = nil)`.
    pub(in crate::worker) async fn match_job(
        &self,
        user_id: Option<i64>,
        running: &Running,
    ) -> Result<Outcome, Failure> {
        let users: Vec<Option<User>> = match user_id {
            Some(id) => vec![find_user(&self.db, id).await?],
            None => {
                let ids: Vec<i64> = sqlx::query_scalar(
                    "SELECT user_id FROM apply_preferences \
                     WHERE (cardinality(titles) > 0 AND cardinality(cities) > 0) ORDER BY id",
                )
                .fetch_all(&self.db)
                .await
                .map_err(Failure::pg)?;
                let mut users = Vec::new();
                for id in ids {
                    users.push(find_user(&self.db, id).await?);
                }
                users
            }
        };
        for user in users {
            match self.match_user(user.as_ref(), running).await {
                Err(f) if f.class == OPEN_ERROR => {
                    eprintln!("worker: [seera_apply] matching stopped: {}", f.message);
                    return Ok(Outcome::Done);
                }
                Err(f) => {
                    let id = user.as_ref().map_or(String::new(), |u| u.id.to_string());
                    eprintln!(
                        "worker: [seera_apply] matching failed for user {id}: {}: {}",
                        f.class, f.message
                    );
                    self.report("JobApplications::MatchJob", &f, &[]);
                }
                Ok(()) => {}
            }
        }
        Ok(Outcome::Done)
    }

    /// `MatchJob#match(user)`.
    async fn match_user(&self, user: Option<&User>, running: &Running) -> Result<(), Failure> {
        let apply = self.apply().map_err(|e| Failure::new("RuntimeError", e))?;
        let Some(user) = user.filter(|u| apply.enabled_for(u.email.as_deref())) else {
            return Ok(());
        };
        self.matcher(user).await?;
        self.perform_later(
            "JobApplications::QueueJob",
            "default",
            vec![Value::from(user.id)],
            running,
            true,
            None,
        )
        .await
    }

    /// `Matcher#call`: how many matches it wrote.
    async fn matcher(&self, user: &User) -> Result<usize, Failure> {
        let preference =
            sqlx::query("SELECT titles, cities FROM apply_preferences WHERE user_id = $1 LIMIT 1")
                .bind(user.id)
                .fetch_optional(&self.db)
                .await
                .map_err(Failure::pg)?;
        let Some(preference) = preference else {
            return Ok(0);
        };
        let titles: Vec<String> = preference.get("titles");
        let cities: Vec<String> = preference.get("cities");
        if titles.is_empty() || cities.is_empty() {
            return Ok(0);
        }
        let Some(resume_id) = latest_complete(&self.db, user.id).await? else {
            return Ok(0);
        };
        let left = remaining(&self.db, user.id, Counter::Scores, DAILY_SCORE_LIMIT).await?;
        if left == 0 {
            return Ok(0);
        }
        let cv = read_resume(&self.db, user.id, resume_id)
            .await?
            .ok_or_else(|| Failure::new("ActiveRecord::RecordNotFound", "Couldn't find Resume"))?;
        let facts = cv_facts(&cv);
        let candidates = self.candidates(user.id, &titles, &cities).await?;
        let mut written = 0;
        let chosen: Vec<Candidate> = candidates.into_iter().take(left as usize).collect();
        for batch in chosen.chunks(BATCH) {
            let taken = reserve(
                &self.db,
                user.id,
                Counter::Scores,
                batch.len() as i32,
                DAILY_SCORE_LIMIT,
            )
            .await?;
            if taken == 0 {
                break;
            }
            written += self.score(user, &batch[..taken as usize], &facts).await?;
        }
        Ok(written)
    }

    /// `Matcher#candidates`.
    async fn candidates(
        &self,
        user_id: i64,
        titles: &[String],
        cities: &[String],
    ) -> Result<Vec<Candidate>, Failure> {
        let fresh = timestamp(SystemTime::now() - std::time::Duration::from_secs(2 * 86_400));
        let rows = sqlx::query(
            "SELECT p.id, p.title, p.location, p.description, e.name AS company FROM apply_postings p \
             LEFT JOIN apply_employers e ON e.id = p.employer_id \
             WHERE p.closed_at IS NULL AND p.fetched_at >= $1::timestamp AND p.city = ANY($2) \
             AND p.id NOT IN (SELECT posting_id FROM apply_matches WHERE user_id = $3) \
             ORDER BY p.posted_at DESC NULLS LAST, p.id DESC LIMIT $4",
        )
        .bind(&fresh)
        .bind(cities)
        .bind(user_id)
        .bind(SCAN_LIMIT)
        .fetch_all(&self.db)
        .await
        .map_err(Failure::pg)?;
        Ok(rows
            .into_iter()
            .map(|r| Candidate {
                id: r.get("id"),
                title: r.get("title"),
                company: r.get("company"),
                location: r.get("location"),
                description: r.get("description"),
            })
            .filter(|c| text::titles_overlap(titles, &c.title))
            .collect())
    }

    /// `Matcher#score(batch, facts)`.
    async fn score(&self, user: &User, batch: &[Candidate], facts: &str) -> Result<usize, Failure> {
        let ai = self
            .ai
            .as_ref()
            .map_err(|e| Failure::new("RuntimeError", e.clone()))?;
        let postings: Vec<Value> = batch
            .iter()
            .map(|p| {
                json!({
                    "posting_id": p.id,
                    "title": p.title,
                    "company": p.company,
                    "location": p.location,
                    "description": text::first(p.description.as_deref().unwrap_or(""), DESCRIPTION_CHARS),
                })
            })
            .collect();
        let prompt = format!(
            "CV facts:\n{facts}\n\nJobs:\n{}",
            active_support_json(&Value::Array(postings))
        );
        let reply = match ai
            .complete(MATCH_SYSTEM_PROMPT, &prompt, 0.2, 800, None)
            .await
        {
            Ok(reply) => reply,
            Err(f) if f.class == OPEN_ERROR => {
                bump(&self.db, user.id, Counter::Scores, -(batch.len() as i32)).await?;
                return Err(f);
            }
            Err(f) => {
                eprintln!(
                    "worker: [seera_apply] matcher AI call failed for user {}: {}: {}",
                    user.id, f.class, f.message
                );
                return Ok(0);
            }
        };
        let parsed = match crate::worker::generation::ruby_json(&crate::worker::imports::json_body(
            reply.content.as_deref(),
        )) {
            crate::worker::generation::RubyJson::Parsed(value) => value,
            _ => {
                eprintln!(
                    "worker: [seera_apply] matcher could not parse scores for user {}: JSON::ParserError",
                    user.id
                );
                return Ok(0);
            }
        };
        let rows = match &parsed {
            Value::Object(map) => text::array(map.get("scores").unwrap_or(&Value::Null)),
            // `["scores"]` on an Array or Integer raises TypeError, on nil NoMethodError; on a
            // String it is a substring at most: nothing to write either way.
            _ => Vec::new(),
        };
        let mut by_id: Vec<&Candidate> = batch.iter().collect();
        let mut records: Vec<(i64, i32, Option<String>)> = Vec::new();
        for row in &rows {
            let Value::Object(row) = row else { continue };
            let Some(posting_id) = text::to_i(row.get("posting_id").unwrap_or(&Value::Null)) else {
                eprintln!(
                    "worker: [seera_apply] matcher could not parse scores for user {}: NoMethodError",
                    user.id
                );
                return Ok(0);
            };
            let Some(at) = by_id.iter().position(|c| c.id == posting_id) else {
                continue;
            };
            let posting = by_id.remove(at);
            let Some(score) = text::to_i(row.get("score").unwrap_or(&Value::Null)) else {
                eprintln!(
                    "worker: [seera_apply] matcher could not parse scores for user {}: NoMethodError",
                    user.id
                );
                return Ok(0);
            };
            let reason = text::first(
                &text::squish(&text::to_s(row.get("reason").unwrap_or(&Value::Null))),
                500,
            );
            records.push((
                posting.id,
                score.clamp(1, 10) as i32,
                text::presence(&reason).map(str::to_string),
            ));
        }
        let mut inserted = 0;
        for (posting_id, score, reason) in records {
            let done = sqlx::query(
                "INSERT INTO apply_matches (user_id, posting_id, score, score_reason, created_at, updated_at) \
                 VALUES ($1, $2, $3, $4, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP) \
                 ON CONFLICT (user_id, posting_id) DO NOTHING",
            )
            .bind(user.id)
            .bind(posting_id)
            .bind(score)
            .bind(reason)
            .execute(&self.db)
            .await
            .map_err(Failure::pg)?;
            inserted += done.rows_affected() as usize;
        }
        Ok(inserted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_cv_facts_as_ruby() {
        let cv: Map<String, Value> = serde_json::from_value(json!({
            "complete_name": "Sara", "email": "s@x.com", "phone_number": "1",
            "professional_summary": "Ar", "professional_summary_english": " ",
            "work_experience": [{"job_title": "PM", "company": "A&B", "start_date": "2020", "end_date": null, "is_current": true, "responsibilities": ["a", "b", "c", "d", "e"]}],
            "education": [{"degree": "BSc", "institution": "KSU", "start_date": "2010", "end_date": "2014", "gpa": "4", "is_current": false}],
            "skills": [{"category": "x", "skill_names": ["SQL", "Jira"]}, {"category": "y", "skill_names": ["SQL"]}],
            "certifications": [{"name": "PMP", "organization": "PMI", "date": null}],
            "languages": [{"language": "Arabic", "proficiency": "Native"}]
        }))
        .unwrap();
        assert_eq!(
            cv_facts(&cv),
            r#"{"summary":"Ar","work_experience":[{"job_title":"PM","company":"A\u0026B","start_date":"2020","end_date":null,"is_current":true,"responsibilities":["a","b","c","d"]}],"education":[{"degree":"BSc","institution":"KSU","start_date":"2010","end_date":"2014"}],"skills":["SQL","Jira"],"certifications":["PMP"],"languages":[{"language":"Arabic","proficiency":"Native"}]}"#
        );
    }

    #[test]
    fn parses_responsibilities_as_public_api() {
        assert_eq!(
            responsibilities(Some("[\"a\",\"b\"]".into())),
            vec![json!("a"), json!("b")]
        );
        assert_eq!(
            responsibilities(Some("one\n\n two ".into())),
            vec![json!("one"), json!("two")]
        );
        assert_eq!(responsibilities(None), Vec::<Value>::new());
    }
}
