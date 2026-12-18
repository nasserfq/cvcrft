//! `JobApplications::FetchPostingsJob#perform` with `EmployerSeeder` and `Fetchers::*`.
//!
//! - Dark unless `enabled_anywhere?`.
//! - `EmployerSeeder.call`: config/employers.yml (a list, or `{"employers" => [...]}`), each entry
//!   checked as `invalid_reason` does, `find_or_initialize_by(ats:, identifier:)`, the attributes
//!   assigned as Ruby assigns them, saved only when changed; employers missing from the file
//!   deactivated. Skipped entries are logged.
//! - Every active employer by id: its fetcher, the postings `uniq` by `external_id`, then in one
//!   transaction the `upsert_all` (Rails 8.1's SQL: `CURRENT_TIMESTAMP` stamps, `updated_at` moved
//!   only when an updated column changed), open postings the feed no longer lists closed, and
//!   `last_fetched_at`. A failing feed writes `last_error` (`"<Class>: <message>"`, 1000
//!   characters) and the run goes on; Sentry gets it where Rails' would.
//! - `clean_up`: `Application.purge_old!`, closed postings past 90 days, AI counters past 30.
//! - `MatchJob.perform_later`.
//!
//! What differs: a feed's network failure is named as the Ruby exception it stands for
//! (`Net::OpenTimeout`, `Net::ReadTimeout`, `Errno::ECONNREFUSED`, `SocketError`) with Rust's
//! message, and a bad JSON body's message is serde's; a `posted_at` Rust does not read as ISO 8601
//! (Ruby's `Time.zone.parse` reads more forms) is left empty.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use sqlx::Row;
use yaml_rust2::{Yaml, YamlLoader};

use super::text::{self, re};
use super::{Apply, Running};
use crate::effects::pg::timestamp;
use crate::worker::jobs::Jobs;
use crate::worker::{Failure, Outcome};

const MAX_PAGES: usize = 10;
const MAX_DESCRIPTION: usize = 20_000;
const CLOSED_RETENTION_DAYS: u64 = 90;
const AI_USAGE_RETENTION_DAYS: u64 = 30;
const DOCUMENT_RETENTION_DAYS: u64 = 90;
const ANSWER_RETENTION_DAYS: u64 = 180;
const ATS: &[&str] = &[
    "greenhouse",
    "lever",
    "ashby",
    "workable",
    "smartrecruiters",
    "workday",
];
const ATTRIBUTES: &[&str] = &["name", "host", "site", "country", "verified"];

/// An employer row.
#[derive(Debug, Clone, PartialEq)]
pub struct Employer {
    pub id: i64,
    pub name: Option<String>,
    pub ats: String,
    pub identifier: String,
    pub host: Option<String>,
    pub site: Option<String>,
    pub country: Option<String>,
    pub verified: bool,
    pub active: bool,
}

/// `Fetchers::Base::Posting`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Posting {
    pub external_id: String,
    pub title: Option<String>,
    pub location: Option<String>,
    pub country: Option<String>,
    pub url: Option<String>,
    pub apply_url: Option<String>,
    pub description: Option<String>,
    pub posted_at: Option<String>,
}

/// A YAML value as Psych's `safe_load` gives it, as JSON.
fn yaml_value(yaml: &Yaml) -> Value {
    match yaml {
        Yaml::Real(s) => s
            .parse::<f64>()
            .map_or(Value::from(s.as_str()), Value::from),
        Yaml::Integer(i) => Value::from(*i),
        Yaml::String(s) => Value::from(s.as_str()),
        Yaml::Boolean(b) => Value::from(*b),
        Yaml::Array(items) => Value::Array(items.iter().map(yaml_value).collect()),
        Yaml::Hash(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                let key = match k {
                    Yaml::String(s) => s.clone(),
                    other => text::to_s(&yaml_value(other)),
                };
                out.insert(key, yaml_value(v));
            }
            Value::Object(out)
        }
        _ => Value::Null,
    }
}

/// `EmployerSeeder#entries`.
pub fn seed_entries(yaml: &str) -> Result<Vec<Value>, Failure> {
    let docs = YamlLoader::load_from_str(yaml)
        .map_err(|e| Failure::new("Psych::SyntaxError", e.to_string()))?;
    let data = docs.first().map(yaml_value).unwrap_or(Value::Null);
    let data = match data {
        Value::Object(map) => map.get("employers").cloned().unwrap_or(Value::Null),
        other => other,
    };
    Ok(text::array(&data))
}

/// `EmployerSeeder#invalid_reason`.
fn invalid_reason(entry: &Value) -> Option<String> {
    let Value::Object(map) = entry else {
        return Some("not a mapping".into());
    };
    let get = |k: &str| map.get(k).cloned().unwrap_or(Value::Null);
    if !text::value_present(&get("name")) {
        return Some("name is required".into());
    }
    if !text::value_present(&get("identifier")) {
        return Some("identifier is required".into());
    }
    let ats = text::strip(&text::to_s(&get("ats"))).to_lowercase();
    if !ATS.contains(&ats.as_str()) {
        return Some(format!("unknown ats {}", text::inspect(&get("ats"))));
    }
    if ats == "workday"
        && (!text::value_present(&get("host")) || !text::value_present(&get("site")))
    {
        return Some("workday needs host and site".into());
    }
    None
}

/// A value assigned to a string column: `v.is_a?(String) ? v.strip.presence : v`, cast.
fn string_attribute(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(s) => text::presence(text::strip(s)).map(str::to_string),
        Value::Bool(true) => Some("t".into()),
        Value::Bool(false) => Some("f".into()),
        other => Some(text::to_s(other)),
    }
}

impl Jobs {
    /// `FetchPostingsJob#perform`.
    pub(in crate::worker) async fn fetch_postings(
        &self,
        running: &Running,
    ) -> Result<Outcome, Failure> {
        let Ok(apply) = &self.apply else {
            return Ok(Outcome::Rails("Seera Apply is not ready".into()));
        };
        if !apply.enabled_anywhere() {
            return Ok(Outcome::Done);
        }
        let invalid = self.seed_employers(apply).await?;
        for line in invalid {
            eprintln!("worker: [seera_apply] employers.yml skipped {line}");
        }
        let ids: Vec<i64> =
            sqlx::query_scalar("SELECT id FROM apply_employers WHERE active = TRUE ORDER BY id")
                .fetch_all(&self.db)
                .await
                .map_err(Failure::pg)?;
        for id in ids {
            let Some(employer) = self.employer(id).await? else {
                continue;
            };
            self.fetch_employer(apply, &employer).await?;
        }
        self.clean_up().await?;
        self.perform_later(
            "JobApplications::MatchJob",
            "default",
            vec![],
            running,
            true,
            None,
        )
        .await?;
        Ok(Outcome::Done)
    }

    pub(super) async fn employer(&self, id: i64) -> Result<Option<Employer>, Failure> {
        let row = sqlx::query(
            "SELECT id, name, ats, identifier, host, site, country, verified, active \
             FROM apply_employers WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&self.db)
        .await
        .map_err(Failure::pg)?;
        Ok(row.map(|r| Employer {
            id: r.get("id"),
            name: r.get("name"),
            ats: r.get("ats"),
            identifier: r.get("identifier"),
            host: r.get("host"),
            site: r.get("site"),
            country: r.get("country"),
            verified: r.get("verified"),
            active: r.get("active"),
        }))
    }

    /// `EmployerSeeder.call`: the skipped entries' lines.
    async fn seed_employers(&self, apply: &Apply) -> Result<Vec<String>, Failure> {
        let path = apply
            .root
            .join("packs/job_applications/config/employers.yml");
        let yaml = match std::fs::read_to_string(&path) {
            Ok(yaml) => yaml,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(vec![format!("{} not found", path.display())]);
            }
            Err(e) => return Err(Failure::new("Errno::EIO", e.to_string())),
        };
        let mut invalid = Vec::new();
        let mut seen: Vec<i64> = Vec::new();
        for (i, entry) in seed_entries(&yaml)?.iter().enumerate() {
            if let Some(error) = invalid_reason(entry) {
                let what = match entry {
                    Value::Object(map) => text::to_s(map.get("name").unwrap_or(&Value::Null)),
                    other => text::inspect(other),
                };
                invalid.push(format!("entry {} ({what}): {error}", i + 1));
                continue;
            }
            let map = entry.as_object().expect("a mapping");
            let get = |k: &str| map.get(k).cloned().unwrap_or(Value::Null);
            let ats = text::strip(&text::to_s(&get("ats"))).to_lowercase();
            let identifier = text::strip(&text::to_s(&get("identifier"))).to_string();
            let found: Option<i64> = sqlx::query_scalar(
                "SELECT id FROM apply_employers WHERE ats = $1 AND identifier = $2 LIMIT 1",
            )
            .bind(&ats)
            .bind(&identifier)
            .fetch_optional(&self.db)
            .await
            .map_err(Failure::pg)?;
            let before = match found {
                Some(id) => self.employer(id).await?,
                None => None,
            };
            let mut employer = before.clone().unwrap_or(Employer {
                id: 0,
                name: None,
                ats: ats.clone(),
                identifier: identifier.clone(),
                host: None,
                site: None,
                country: None,
                verified: false,
                active: true,
            });
            for attribute in ATTRIBUTES {
                if !map.contains_key(*attribute) {
                    continue;
                }
                let value = string_attribute(&get(attribute));
                match *attribute {
                    "name" => employer.name = value,
                    "host" => employer.host = value,
                    "site" => employer.site = value,
                    "country" => employer.country = value,
                    _ => {}
                }
            }
            employer.country = employer.country.map(|c| c.to_uppercase());
            employer.verified = text::boolean_cast(&get("verified")).unwrap_or(false);
            employer.active = if map.contains_key("active") {
                text::boolean_cast(&get("active")) != Some(false)
            } else {
                true
            };
            let now = timestamp(SystemTime::now());
            let id = match before {
                None => sqlx::query_scalar(
                    "INSERT INTO apply_employers \
                     (name, ats, identifier, host, site, country, verified, active, created_at, updated_at) \
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9::timestamp, $9::timestamp) RETURNING id",
                )
                .bind(&employer.name)
                .bind(&employer.ats)
                .bind(&employer.identifier)
                .bind(&employer.host)
                .bind(&employer.site)
                .bind(&employer.country)
                .bind(employer.verified)
                .bind(employer.active)
                .bind(&now)
                .fetch_one(&self.db)
                .await
                .map_err(Failure::pg)?,
                Some(before) if before != employer => {
                    sqlx::query(
                        "UPDATE apply_employers SET name = $2, host = $3, site = $4, country = $5, \
                         verified = $6, active = $7, updated_at = $8::timestamp WHERE id = $1",
                    )
                    .bind(before.id)
                    .bind(&employer.name)
                    .bind(&employer.host)
                    .bind(&employer.site)
                    .bind(&employer.country)
                    .bind(employer.verified)
                    .bind(employer.active)
                    .bind(&now)
                    .execute(&self.db)
                    .await
                    .map_err(Failure::pg)?;
                    before.id
                }
                Some(before) => before.id,
            };
            seen.push(id);
        }
        sqlx::query(
            "UPDATE apply_employers SET active = FALSE, updated_at = $2::timestamp \
             WHERE active = TRUE AND NOT (id = ANY($1))",
        )
        .bind(&seen)
        .bind(timestamp(SystemTime::now()))
        .execute(&self.db)
        .await
        .map_err(Failure::pg)?;
        Ok(invalid)
    }

    /// `FetchPostingsJob#fetch(employer)`: errors are written to the employer, never raised.
    async fn fetch_employer(&self, apply: &Apply, employer: &Employer) -> Result<(), Failure> {
        let result = match fetch(apply, employer).await {
            Ok(postings) => self.store_postings(employer, postings).await,
            Err(failure) => Err(failure),
        };
        match result {
            Ok(count) => {
                eprintln!(
                    "worker: [seera_apply] {}/{}: {count} Gulf postings",
                    employer.ats, employer.identifier
                );
                Ok(())
            }
            Err(failure) => {
                eprintln!(
                    "worker: [seera_apply] fetch failed for {}/{}: {}: {}",
                    employer.ats, employer.identifier, failure.class, failure.message
                );
                self.report(
                    "JobApplications::FetchPostingsJob",
                    &failure,
                    &[("ats", employer.ats.as_str())],
                );
                sqlx::query(
                    "UPDATE apply_employers SET last_error = $2, updated_at = $3::timestamp WHERE id = $1",
                )
                .bind(employer.id)
                .bind(text::first(&format!("{}: {}", failure.class, failure.message), 1_000))
                .bind(timestamp(SystemTime::now()))
                .execute(&self.db)
                .await
                .map_err(Failure::pg)?;
                Ok(())
            }
        }
    }

    /// The transaction of `fetch`: upsert, close, `last_fetched_at`. Returns how many postings.
    async fn store_postings(
        &self,
        employer: &Employer,
        postings: Vec<Posting>,
    ) -> Result<usize, Failure> {
        let mut unique: Vec<Posting> = Vec::new();
        for posting in postings {
            if !unique.iter().any(|p| p.external_id == posting.external_id) {
                unique.push(posting);
            }
        }
        let now = timestamp(SystemTime::now());
        let mut tx = self.db.begin().await.map_err(Failure::pg)?;
        let updated = [
            "title",
            "location",
            "country",
            "city",
            "url",
            "apply_url",
            "apply_email",
            "description",
            "posted_at",
            "fetched_at",
            "closed_at",
        ];
        let unchanged = updated
            .iter()
            .map(|c| format!("apply_postings.{c} IS NOT DISTINCT FROM excluded.{c}"))
            .collect::<Vec<_>>()
            .join(" AND ");
        let sets = updated
            .iter()
            .map(|c| format!("{c} = excluded.{c}"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "INSERT INTO apply_postings (external_id, title, location, country, url, apply_url, \
             description, posted_at, employer_id, city, apply_email, fetched_at, closed_at, \
             created_at, updated_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8::timestamp, $9, $10, \
             $11, $12::timestamp, NULL, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP) \
             ON CONFLICT (employer_id, external_id) DO UPDATE SET {sets}, updated_at = \
             (CASE WHEN ({unchanged}) THEN apply_postings.updated_at ELSE CURRENT_TIMESTAMP END)"
        );
        for p in &unique {
            sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
                .bind(&p.external_id)
                .bind(&p.title)
                .bind(&p.location)
                .bind(&p.country)
                .bind(&p.url)
                .bind(&p.apply_url)
                .bind(&p.description)
                .bind(&p.posted_at)
                .bind(employer.id)
                .bind(text::city_for(p.location.as_deref()))
                .bind(text::apply_email(p.description.as_deref()))
                .bind(&now)
                .execute(&mut *tx)
                .await
                .map_err(Failure::pg)?;
        }
        let ids: Vec<String> = unique.iter().map(|p| p.external_id.clone()).collect();
        sqlx::query(
            "UPDATE apply_postings SET closed_at = $3::timestamp, updated_at = $3::timestamp \
             WHERE employer_id = $1 AND closed_at IS NULL AND NOT (external_id = ANY($2))",
        )
        .bind(employer.id)
        .bind(&ids)
        .bind(&now)
        .execute(&mut *tx)
        .await
        .map_err(Failure::pg)?;
        sqlx::query(
            "UPDATE apply_employers SET last_fetched_at = $2::timestamp, last_error = NULL, \
             updated_at = $3::timestamp WHERE id = $1",
        )
        .bind(employer.id)
        .bind(&now)
        .bind(timestamp(SystemTime::now()))
        .execute(&mut *tx)
        .await
        .map_err(Failure::pg)?;
        tx.commit().await.map_err(Failure::pg)?;
        Ok(unique.len())
    }

    /// `clean_up`: `Application.purge_old!`, closed postings, old AI counters.
    async fn clean_up(&self) -> Result<(), Failure> {
        let now = SystemTime::now();
        let ago = |days: u64| timestamp(now - Duration::from_secs(days * 86_400));
        let terminal = "('sent', 'failed_fallback', 'skipped')";
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM apply_documents WHERE application_id IN (SELECT id FROM apply_applications \
             WHERE status IN {terminal} AND updated_at < $1::timestamp)"
        )))
        .bind(ago(DOCUMENT_RETENTION_DAYS))
        .execute(&self.db)
        .await
        .map_err(Failure::pg)?;
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE apply_applications SET answers = '{{}}'::jsonb, cover_letter = NULL \
             WHERE status IN {terminal} AND updated_at < $1::timestamp \
             AND (answers <> '{{}}'::jsonb OR cover_letter IS NOT NULL)"
        )))
        .bind(ago(ANSWER_RETENTION_DAYS))
        .execute(&self.db)
        .await
        .map_err(Failure::pg)?;
        sqlx::query("DELETE FROM apply_postings WHERE closed_at < $1::timestamp")
            .bind(ago(CLOSED_RETENTION_DAYS))
            .execute(&self.db)
            .await
            .map_err(Failure::pg)?;
        sqlx::query("DELETE FROM apply_ai_usages WHERE day < $1::date")
            .bind(super::days_ago_date(now, AI_USAGE_RETENTION_DAYS))
            .execute(&self.db)
            .await
            .map_err(Failure::pg)?;
        Ok(())
    }
}

/// `Fetchers::FetchError`.
fn fetch_error(employer: &Employer, what: &str) -> Failure {
    Failure::new(
        "JobApplications::Fetchers::FetchError",
        format!("{}/{}: {what}", employer.ats, employer.identifier),
    )
}

/// `Base#request`: the JSON of a 2xx answer, else `FetchError`.
async fn request(
    apply: &Apply,
    employer: &Employer,
    method: reqwest::Method,
    url: &str,
    body: Option<Value>,
) -> Result<Value, Failure> {
    let (status, text) = apply
        .request(method, url, "application/json", body.map(|b| b.to_string()))
        .await?;
    if !(200..300).contains(&status) {
        return Err(fetch_error(employer, &format!("HTTP {status}")));
    }
    serde_json::from_str(&text).map_err(|e| {
        fetch_error(
            employer,
            &format!("bad JSON ({})", text::first(&e.to_string(), 80)),
        )
    })
}

async fn get(apply: &Apply, employer: &Employer, url: &str) -> Result<Value, Failure> {
    request(apply, employer, reqwest::Method::GET, url, None).await
}

async fn post(
    apply: &Apply,
    employer: &Employer,
    url: &str,
    body: Value,
) -> Result<Value, Failure> {
    request(apply, employer, reqwest::Method::POST, url, Some(body)).await
}

/// `data[key]` where Ruby's `[]` on a non-hash raises.
fn index<'a>(data: &'a Value, key: &str) -> Result<&'a Value, Failure> {
    static NULL: Value = Value::Null;
    match data {
        Value::Object(map) => Ok(map.get(key).unwrap_or(&NULL)),
        Value::Array(_) => Err(Failure::new(
            "TypeError",
            "no implicit conversion of String into Integer",
        )),
        Value::Null => Err(Failure::new(
            "NoMethodError",
            "undefined method '[]' for nil".to_string(),
        )),
        _ => Ok(&NULL),
    }
}

/// `hash.dig(*keys)`, nil through missing keys.
fn dig<'a>(value: &'a Value, keys: &[&str]) -> &'a Value {
    static NULL: Value = Value::Null;
    keys.iter().fold(value, |v, k| v.get(*k).unwrap_or(&NULL))
}

/// A feed value as a string attribute (`to_s`-cast, nil kept).
fn attr(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Bool(true) => Some("t".into()),
        Value::Bool(false) => Some("f".into()),
        other => Some(text::to_s(other)),
    }
}

/// `Base#html_to_text`.
fn html_to_text(html: Option<&str>) -> Option<String> {
    let html = html.filter(|h| !text::blank(h))?;
    Some(text::first(
        &text::squish(&text::fragment_text(html)),
        MAX_DESCRIPTION,
    ))
}

/// `Base#plain`.
fn plain(value: &Value) -> Option<String> {
    let squished = text::first(&text::squish(&text::to_s(value)), MAX_DESCRIPTION);
    text::presence(&squished).map(str::to_string)
}

/// `Base#time`: milliseconds since the epoch, or a time string, as a `timestamp`.
pub fn time(value: &Value) -> Option<String> {
    match value {
        Value::Number(n) if n.is_i64() || n.is_u64() => {
            let millis = n.as_i64()?;
            let at = UNIX_EPOCH + Duration::from_millis(u64::try_from(millis).ok()?);
            Some(timestamp(at))
        }
        Value::String(s) => parse_time(s),
        _ => None,
    }
}

/// `Time.zone.parse` (UTC) of the ISO 8601 forms feeds use.
pub fn parse_time(text: &str) -> Option<String> {
    let caps = re!(
        r"^(?-u:\s)*(\d{4})-(\d{2})-(\d{2})(?:[T ](\d{2}):(\d{2})(?::(\d{2})(?:\.(\d+))?)?(?:(?-u:\s)*(Z|z|UTC|[+-]\d{2}(?::?\d{2})?))?)?(?-u:\s)*$"
    )
    .captures(text)?;
    let num = |i: usize| {
        caps.get(i)
            .map_or(Some(0), |m| m.as_str().parse::<i64>().ok())
    };
    let (year, month, day) = (num(1)?, num(2)?, num(3)?);
    let (hour, minute, second) = (num(4)?, num(5)?, num(6)?);
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let micros = caps.get(7).map_or(0, |m| {
        let digits: String = m.as_str().chars().chain("000000".chars()).take(6).collect();
        digits.parse::<i64>().unwrap_or(0)
    });
    let offset = match caps.get(8).map(|m| m.as_str()) {
        None | Some("Z" | "z" | "UTC") => 0,
        Some(zone) => {
            let sign = if zone.starts_with('-') { -1 } else { 1 };
            let digits: String = zone[1..].chars().filter(char::is_ascii_digit).collect();
            let hours: i64 = digits.get(..2)?.parse().ok()?;
            let minutes: i64 = digits
                .get(2..)
                .filter(|m| !m.is_empty())
                .map_or(Some(0), |m| m.parse().ok())?;
            sign * (hours * 3600 + minutes * 60)
        }
    };
    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + hour * 3600 + minute * 60 + second - offset;
    let secs = u64::try_from(secs).ok()?;
    Some(timestamp(
        UNIX_EPOCH + Duration::from_secs(secs) + Duration::from_micros(micros as u64),
    ))
}

/// Days since 1970-01-01 of a civil date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `Base#gulf`: Gulf postings with a web link, the country stamped, `apply_url` checked.
fn gulf(employer: &Employer, postings: Vec<Posting>) -> Vec<Posting> {
    postings
        .into_iter()
        .filter_map(|mut p| {
            if text::blank(&p.external_id)
                || p.title.as_deref().is_none_or(text::blank)
                || !text::web_url(p.url.as_deref())
            {
                return None;
            }
            let code = text::for_posting(
                p.location.as_deref(),
                p.country.as_deref(),
                employer.country.as_deref(),
            )?;
            p.country = Some(code.to_string());
            if !text::web_url(p.apply_url.as_deref()) {
                p.apply_url = p.url.clone();
            }
            Some(p)
        })
        .collect()
}

/// `Fetchers::REGISTRY.fetch(employer.ats).new(employer).call`.
pub async fn fetch(apply: &Apply, employer: &Employer) -> Result<Vec<Posting>, Failure> {
    let id = text::cgi_escape(&employer.identifier);
    match employer.ats.as_str() {
        "greenhouse" => {
            let data = get(
                apply,
                employer,
                &format!("https://boards-api.greenhouse.io/v1/boards/{id}/jobs?content=true"),
            )
            .await?;
            let jobs = text::array(index(&data, "jobs")?);
            let postings = jobs
                .iter()
                .map(|job| Posting {
                    external_id: text::to_s(&job["id"]),
                    title: attr(&job["title"]),
                    location: attr(dig(job, &["location", "name"])),
                    country: None,
                    url: attr(&job["absolute_url"]),
                    apply_url: attr(&job["absolute_url"]),
                    description: html_to_text(Some(&text::cgi_unescape_html(&text::to_s(
                        &job["content"],
                    )))),
                    posted_at: time(&job["updated_at"]),
                })
                .collect();
            Ok(gulf(employer, postings))
        }
        "lever" => {
            let site = text::cgi_escape(
                text::present(employer.site.as_deref()).unwrap_or(&employer.identifier),
            );
            let data = get(
                apply,
                employer,
                &format!("https://api.lever.co/v0/postings/{site}?mode=json"),
            )
            .await?;
            let postings = text::array(&data)
                .iter()
                .map(|job| Posting {
                    external_id: text::to_s(&job["id"]),
                    title: attr(&job["text"]),
                    location: attr(dig(job, &["categories", "location"])),
                    country: attr(&job["country"]),
                    url: attr(&job["hostedUrl"]),
                    apply_url: attr(&job["applyUrl"]),
                    description: plain(&job["descriptionPlain"]),
                    posted_at: time(&job["createdAt"]),
                })
                .collect();
            Ok(gulf(employer, postings))
        }
        "ashby" => {
            let data = get(
                apply,
                employer,
                &format!(
                    "https://api.ashbyhq.com/posting-api/job-board/{id}?includeCompensation=false"
                ),
            )
            .await?;
            let postings = text::array(index(&data, "jobs")?)
                .iter()
                .filter(|job| job["isListed"] != Value::Bool(false))
                .map(|job| Posting {
                    external_id: text::to_s(&job["id"]),
                    title: attr(&job["title"]),
                    location: attr(&job["location"]),
                    country: attr(dig(job, &["address", "postalAddress", "addressCountry"])),
                    url: attr(&job["jobUrl"]),
                    apply_url: attr(&job["applyUrl"]),
                    description: plain(&job["descriptionPlain"]),
                    posted_at: time(&job["publishedAt"]),
                })
                .collect();
            Ok(gulf(employer, postings))
        }
        "workable" => match workable_widget(apply, employer).await {
            Ok(postings) => Ok(gulf(employer, postings)),
            Err(e) if e.class == "JobApplications::Fetchers::FetchError" => {
                eprintln!(
                    "worker: [seera_apply] workable widget failed for {}, trying v3: {}",
                    employer.identifier, e.message
                );
                Ok(gulf(employer, workable_v3(apply, employer).await?))
            }
            Err(e) => Err(e),
        },
        "smartrecruiters" => {
            let mut jobs = Vec::new();
            let mut offset = 0;
            for _ in 0..MAX_PAGES {
                let data = get(apply, employer, &format!("https://api.smartrecruiters.com/v1/companies/{id}/postings?limit=100&offset={offset}")).await?;
                let page = text::array(index(&data, "content")?);
                let empty = page.is_empty();
                jobs.extend(page);
                offset += 100;
                if empty || offset >= text::to_i(&data["totalFound"]).unwrap_or(0) {
                    break;
                }
            }
            let postings = jobs
                .iter()
                .map(|job| {
                    let url = format!(
                        "https://jobs.smartrecruiters.com/{}/{}",
                        employer.identifier,
                        text::to_s(&job["id"])
                    );
                    let location = if job["location"].is_null() {
                        json!({})
                    } else {
                        job["location"].clone()
                    };
                    let parts: Vec<String> = ["city", "region", "country"]
                        .iter()
                        .map(|k| location[*k].clone())
                        .filter(text::value_present)
                        .map(|v| text::to_s(&v))
                        .collect();
                    Posting {
                        external_id: text::to_s(&job["id"]),
                        title: attr(&job["name"]),
                        location: Some(parts.join(", ")),
                        country: attr(&location["country"]),
                        url: Some(url.clone()),
                        apply_url: Some(url),
                        description: None,
                        posted_at: time(&job["releasedDate"]),
                    }
                })
                .collect();
            Ok(gulf(employer, postings))
        }
        "workday" => {
            let (Some(host), Some(site)) = (
                text::present(employer.host.as_deref()),
                text::present(employer.site.as_deref()),
            ) else {
                return Err(Failure::new(
                    "JobApplications::Fetchers::FetchError",
                    format!(
                        "workday/{}: host and site are required",
                        employer.identifier
                    ),
                ));
            };
            let url = format!(
                "https://{host}/wday/cxs/{}/{site}/jobs",
                employer.identifier
            );
            let mut jobs = Vec::new();
            let mut offset = 0;
            for _ in 0..MAX_PAGES {
                let data = post(
                    apply,
                    employer,
                    &url,
                    json!({"limit": 20, "offset": offset, "searchText": ""}),
                )
                .await?;
                let page = text::array(index(&data, "jobPostings")?);
                let empty = page.is_empty();
                jobs.extend(page);
                offset += 20;
                if empty || offset >= text::to_i(&data["total"]).unwrap_or(0) {
                    break;
                }
            }
            let now = SystemTime::now();
            let postings = jobs
                .iter()
                .map(|job| {
                    let url = format!(
                        "https://{host}/en-US/{site}{}",
                        text::to_s(&job["externalPath"])
                    );
                    let bullet = text::array(&job["bulletFields"])
                        .into_iter()
                        .next()
                        .unwrap_or(Value::Null);
                    let external = if text::value_present(&bullet) {
                        bullet
                    } else {
                        job["externalPath"].clone()
                    };
                    Posting {
                        external_id: text::to_s(&external),
                        title: attr(&job["title"]),
                        location: attr(&job["locationsText"]),
                        country: None,
                        url: Some(url.clone()),
                        apply_url: Some(url),
                        description: None,
                        posted_at: posted_on(&text::to_s(&job["postedOn"]), now),
                    }
                })
                .collect();
            Ok(gulf(employer, postings))
        }
        other => Err(Failure::new(
            "JobApplications::Fetchers::FetchError",
            format!("unknown ats {other}"),
        )),
    }
}

/// Workday's "Posted Today", "Posted Yesterday", "Posted 3 Days Ago": that day's start (UTC).
fn posted_on(text: &str, now: SystemTime) -> Option<String> {
    let day_start = |days: u64| {
        let at = now - Duration::from_secs(days * 86_400);
        let secs = at.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        timestamp(UNIX_EPOCH + Duration::from_secs(secs - secs % 86_400))
    };
    if re!(r"(?i)today").is_match(text) {
        Some(day_start(0))
    } else if re!(r"(?i)yesterday").is_match(text) {
        Some(day_start(1))
    } else {
        let caps = re!(r"(?i)((?-u:\d)+)\+?(?-u:\s)+days?(?-u:\s)+ago").captures(text)?;
        Some(day_start(caps[1].parse().ok()?))
    }
}

fn workable_job_url(employer: &Employer, shortcode: &str) -> String {
    format!(
        "https://apply.workable.com/{}/j/{shortcode}/",
        employer.identifier
    )
}

/// `[city, region || state, country].compact_blank.uniq.join(", ")`.
fn workable_location(place: &Value) -> String {
    let region = if text::truthy(&place["region"]) {
        &place["region"]
    } else {
        &place["state"]
    };
    let mut parts: Vec<String> = Vec::new();
    for value in [&place["city"], region, &place["country"]] {
        if !text::value_present(value) {
            continue;
        }
        let s = text::to_s(value);
        if !parts.contains(&s) {
            parts.push(s);
        }
    }
    parts.join(", ")
}

/// `place["countryCode"] || place["country"]`.
fn workable_country(place: &Value) -> Option<String> {
    if text::truthy(&place["countryCode"]) {
        attr(&place["countryCode"])
    } else {
        attr(&place["country"])
    }
}

async fn workable_widget(apply: &Apply, employer: &Employer) -> Result<Vec<Posting>, Failure> {
    let id = text::cgi_escape(&employer.identifier);
    let data = get(
        apply,
        employer,
        &format!("https://apply.workable.com/api/v1/widget/accounts/{id}?details=true"),
    )
    .await?;
    Ok(text::array(index(&data, "jobs")?)
        .iter()
        .map(|job| {
            let shortcode = text::to_s(&job["shortcode"]);
            let url = if text::value_present(&job["url"]) {
                text::to_s(&job["url"])
            } else {
                workable_job_url(employer, &shortcode)
            };
            let visible: Vec<Value> = text::array(&job["locations"])
                .into_iter()
                .filter(|l| !text::truthy(&l["hidden"]))
                .collect();
            let places = if visible.is_empty() {
                vec![job.clone()]
            } else {
                visible
            };
            let place = places
                .iter()
                .find(|l| {
                    let country = workable_country(l).unwrap_or_default();
                    text::country_for(&[&workable_location(l), &country]).is_some()
                })
                .unwrap_or(&places[0]);
            let apply_url = if text::value_present(&job["application_url"]) {
                text::to_s(&job["application_url"])
            } else {
                format!("{}apply/", workable_job_url(employer, &shortcode))
            };
            let published = if text::truthy(&job["published_on"]) {
                &job["published_on"]
            } else {
                &job["created_at"]
            };
            Posting {
                external_id: shortcode,
                title: attr(&job["title"]),
                location: Some(workable_location(place)),
                country: workable_country(place),
                url: Some(url),
                apply_url: Some(apply_url),
                description: html_to_text(
                    job["description"]
                        .as_str()
                        .map(String::from)
                        .or_else(|| attr(&job["description"]))
                        .as_deref(),
                ),
                posted_at: time(published),
            }
        })
        .collect())
}

async fn workable_v3(apply: &Apply, employer: &Employer) -> Result<Vec<Posting>, Failure> {
    let url = format!(
        "https://apply.workable.com/api/v3/accounts/{}/jobs",
        text::cgi_escape(&employer.identifier)
    );
    let mut body =
        json!({"query": "", "location": [], "department": [], "worktype": [], "remote": []});
    let mut jobs = Vec::new();
    for _ in 0..MAX_PAGES {
        let data = post(apply, employer, &url, body.clone()).await?;
        jobs.extend(text::array(index(&data, "results")?));
        if !text::value_present(&data["nextPage"]) {
            break;
        }
        body["token"] = data["nextPage"].clone();
    }
    Ok(jobs
        .iter()
        .map(|job| {
            let location = if job["location"].is_null() {
                json!({})
            } else {
                job["location"].clone()
            };
            let shortcode = text::to_s(&job["shortcode"]);
            Posting {
                external_id: shortcode.clone(),
                title: attr(&job["title"]),
                location: Some(workable_location(&location)),
                country: workable_country(&location),
                url: Some(workable_job_url(employer, &shortcode)),
                apply_url: Some(format!("{}apply/", workable_job_url(employer, &shortcode))),
                description: None,
                posted_at: time(&job["published"]),
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_employers_yml() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let yaml =
            std::fs::read_to_string(root.join("packs/job_applications/config/employers.yml"))
                .unwrap();
        let entries = seed_entries(&yaml).unwrap();
        assert!(entries.len() > 50);
        assert!(entries.iter().all(|e| invalid_reason(e).is_none()));
        assert_eq!(
            invalid_reason(&json!("x")).as_deref(),
            Some("not a mapping")
        );
        assert_eq!(
            invalid_reason(&json!({"name": "A", "identifier": "a", "ats": "taleo"})).as_deref(),
            Some("unknown ats \"taleo\"")
        );
        assert_eq!(
            invalid_reason(&json!({"name": "A", "identifier": "a", "ats": "workday"})).as_deref(),
            Some("workday needs host and site")
        );
    }

    #[test]
    fn parses_feed_times() {
        assert_eq!(
            parse_time("2026-10-01T12:00:00Z").as_deref(),
            Some("2026-10-01 12:00:00.000000")
        );
        assert_eq!(
            parse_time("2026-10-01T12:00:00-04:00").as_deref(),
            Some("2026-10-01 16:00:00.000000")
        );
        assert_eq!(
            parse_time("2026-10-01T09:40:20.123Z").as_deref(),
            Some("2026-10-01 09:40:20.123000")
        );
        assert_eq!(
            parse_time("2026-10-01").as_deref(),
            Some("2026-10-01 00:00:00.000000")
        );
        assert_eq!(parse_time("soon"), None);
        assert_eq!(
            time(&json!(1_790_000_000_123u64)).as_deref(),
            Some("2026-09-21 14:13:20.123000")
        );
    }

    #[test]
    fn reads_workday_dates() {
        let now = UNIX_EPOCH + Duration::from_secs(1_797_460_200);
        assert_eq!(
            posted_on("Posted Today", now).as_deref(),
            Some("2026-12-16 00:00:00.000000")
        );
        assert_eq!(
            posted_on("Posted 30+ Days Ago", now).as_deref(),
            Some("2026-11-16 00:00:00.000000")
        );
        assert_eq!(posted_on("", now), None);
    }

    #[test]
    fn keeps_gulf_postings() {
        let employer = Employer {
            id: 1,
            name: Some("Acme".into()),
            ats: "greenhouse".into(),
            identifier: "acme".into(),
            host: None,
            site: None,
            country: Some("SA".into()),
            verified: true,
            active: true,
        };
        let posting = |location: &str, url: &str| Posting {
            external_id: "1".into(),
            title: Some("PM".into()),
            location: Some(location.into()),
            url: Some(url.into()),
            apply_url: Some("not a url".into()),
            ..Default::default()
        };
        let kept = gulf(
            &employer,
            vec![
                posting("Riyadh", "https://a.co/1"),
                posting("London", "https://a.co/2"),
                posting("Remote", "https://a.co/3"),
                posting("Riyadh", "ftp://a"),
            ],
        );
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].country.as_deref(), Some("SA"));
        assert_eq!(kept[0].apply_url.as_deref(), Some("https://a.co/1"));
    }
}
