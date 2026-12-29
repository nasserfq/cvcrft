//! The recurring jobs, scheduled by `seera worker` when `SEERA_RUST_CRON=on` (default off) instead
//! of sidekiq-cron in Rails' Sidekiq. config/initializers/sidekiq.rb turns sidekiq-cron's poller
//! off under the same switch, so one of the two schedules, never both.
//!
//! - The table (`SCHEDULE`) is Rust's own copy of config/schedule.yml (a test compares them while
//!   the file exists); nothing reads the YAML at run time.
//! - Times are UTC, as sidekiq-cron reads them in the containers (`Time.now.utc`, no `TZ`).
//! - Every `TICK` each worker process looks for entries due: the latest matching minute at or
//!   before now, at most `GRACE` old (sidekiq-cron's `reschedule_grace_period`, 60 s). A due entry
//!   is claimed in Redis first (`claim`), so it is enqueued exactly once however many worker
//!   processes or containers run, and only then pushed.
//! - The claim is sidekiq-cron's own: `ZADD cron_job:default:<name>:enqueued <time.to_f>
//!   <time.iso8601>` answers 1 only to the first caller for that scheduled time, then the set is
//!   trimmed to the last 24 hours (`remove_previous_enqueues`) and given a 48 h expiry. Because
//!   it is the same key Rails' poller claims with, a Rails Sidekiq still running the old schedule
//!   during a deploy cannot enqueue the same run a second time.
//! - An entry sidekiq-cron marks `disabled` (the Sidekiq web page's Disable) stays off here too.
//! - The push is the ActiveJob payload `perform_later` makes (`effects::sidekiq::Job`), to
//!   `rust_<queue>` whenever the worker is on (`routing::queue_for`), whatever the class: a class
//!   the worker does not run fails terminally there, as no Rails reads `<queue>`.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use redis::aio::MultiplexedConnection;
use serde_json::Map;
use tokio::sync::watch;

use super::routing;
use crate::effects::sidekiq::Job;
use crate::headers::civil_from_days;

/// One entry of config/schedule.yml.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    pub name: &'static str,
    pub cron: &'static str,
    pub class: &'static str,
    pub queue: &'static str,
}

/// config/schedule.yml, entry for entry. UTC.
pub const SCHEDULE: &[Entry] = &[
    Entry {
        name: "data_retention",
        cron: "15 3 * * *",
        class: "DataRetentionJob",
        queue: "default",
    },
    Entry {
        name: "stale_work_sweeper",
        cron: "*/10 * * * *",
        class: "StaleWorkSweeperJob",
        queue: "default",
    },
    Entry {
        name: "slo_check",
        cron: "5 * * * *",
        class: "SloCheckJob",
        queue: "default",
    },
    Entry {
        name: "seera_apply_fetch",
        cron: "30 4 * * *",
        class: "JobApplications::FetchPostingsJob",
        queue: "default",
    },
    Entry {
        name: "seera_apply_dispatch",
        cron: "*/15 * * * *",
        class: "JobApplications::DispatchJob",
        queue: "default",
    },
];

/// How often each worker process looks for due entries.
const TICK: Duration = Duration::from_secs(10);
/// sidekiq-cron's `reschedule_grace_period`: a run more than this late is skipped.
const GRACE: i64 = 60;
/// sidekiq-cron's `REMEMBER_THRESHOLD`: claims kept this long.
const REMEMBER: i64 = 24 * 60 * 60;
/// The claim set's expiry, past `REMEMBER`, so an entry that is dropped leaves nothing behind.
const CLAIM_TTL: i64 = 2 * REMEMBER;

/// Whether Rust schedules: `SEERA_RUST_CRON=on` (default off).
pub fn enabled(env: &impl Fn(&str) -> Option<String>) -> bool {
    env("SEERA_RUST_CRON").as_deref() == Some("on")
}

/// A five-field cron line (minute, hour, day of month, month, day of week), each field `*`,
/// `*/n`, a number, a range `a-b`, `a-b/n`, or a list of those. Day of month and day of week
/// match either when both are restricted, as cron does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cron {
    minutes: u64,
    hours: u64,
    days: u64,
    months: u64,
    weekdays: u64,
    days_any: bool,
    weekdays_any: bool,
}

impl Cron {
    pub fn parse(line: &str) -> Result<Self, String> {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [minute, hour, day, month, weekday] = fields.as_slice() else {
            return Err(format!("{line:?}: not five fields"));
        };
        let mut weekdays = field(weekday, 0, 7)?;
        // 7 is Sunday too.
        if weekdays & (1 << 7) != 0 {
            weekdays = (weekdays | 1) & !(1 << 7);
        }
        Ok(Self {
            minutes: field(minute, 0, 59)?,
            hours: field(hour, 0, 23)?,
            days: field(day, 1, 31)?,
            months: field(month, 1, 12)?,
            weekdays,
            days_any: *day == "*",
            weekdays_any: *weekday == "*",
        })
    }

    /// Whether the minute starting at `minute` (seconds since the epoch, UTC) matches.
    pub fn matches(&self, minute: i64) -> bool {
        let days = minute.div_euclid(86_400);
        let of_day = minute.rem_euclid(86_400);
        let (_, month, day) = civil_from_days(days);
        // 1970-01-01 was a Thursday (4).
        let weekday = (days + 4).rem_euclid(7);
        let bit = |set: u64, n: i64| set & (1 << n) != 0;
        let day_ok = match (self.days_any, self.weekdays_any) {
            (false, false) => bit(self.days, day) || bit(self.weekdays, weekday),
            _ => bit(self.days, day) && bit(self.weekdays, weekday),
        };
        bit(self.minutes, of_day / 60 % 60)
            && bit(self.hours, of_day / 3600)
            && bit(self.months, month)
            && day_ok
    }

    /// The first matching minute strictly after `time` (seconds since the epoch).
    pub fn next_after(&self, time: i64) -> Option<i64> {
        let start = time.div_euclid(60) * 60 + 60;
        (0..MAX_SEARCH)
            .map(|i| start + i * 60)
            .find(|&m| self.matches(m))
    }

    /// The latest matching minute at or before `time`: sidekiq-cron's `last_time`.
    pub fn previous_at_or_before(&self, time: i64) -> Option<i64> {
        let start = time.div_euclid(60) * 60;
        (0..MAX_SEARCH)
            .map(|i| start - i * 60)
            .find(|&m| self.matches(m))
    }
}

/// How far `next_after` and `previous_at_or_before` look: four years of minutes (a 29 February).
const MAX_SEARCH: i64 = 4 * 366 * 24 * 60;

fn field(text: &str, low: i64, high: i64) -> Result<u64, String> {
    let mut set = 0u64;
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => (
                range,
                step.parse::<i64>()
                    .ok()
                    .filter(|s| *s > 0)
                    .ok_or_else(|| format!("{text:?}: bad step"))?,
            ),
            None => (part, 1),
        };
        let (from, to) = if range == "*" {
            (low, high)
        } else if let Some((a, b)) = range.split_once('-') {
            (number(a)?, number(b)?)
        } else {
            let n = number(range)?;
            // `n/step` runs from n to the end, as cron reads it.
            (n, if part.contains('/') { high } else { n })
        };
        if from < low || to > high || from > to {
            return Err(format!("{text:?}: out of {low}-{high}"));
        }
        let mut n = from;
        while n <= to {
            set |= 1 << n;
            n += step;
        }
    }
    Ok(set)
}

fn number(text: &str) -> Result<i64, String> {
    text.parse().map_err(|_| format!("{text:?}: not a number"))
}

/// The scheduled time a tick at `now` should run, if any: the latest matching minute, when it is
/// at most `GRACE` seconds old.
pub fn due(cron: &Cron, now: i64) -> Option<i64> {
    let last = cron.previous_at_or_before(now)?;
    (now - last <= GRACE).then_some(last)
}

/// sidekiq-cron's claim key for an entry.
pub fn claim_key(name: &str) -> String {
    format!("cron_job:default:{name}:enqueued")
}

/// `Time#iso8601` of a UTC time: `2026-12-16T03:15:00Z`.
pub fn iso8601(time: i64) -> String {
    let (year, month, day) = civil_from_days(time.div_euclid(86_400));
    let of_day = time.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60
    )
}

/// Claims the run of `name` scheduled at `scheduled`: `true` for exactly one caller, whichever
/// process (Rust or sidekiq-cron) asks first.
pub async fn claim(
    con: &mut MultiplexedConnection,
    name: &str,
    scheduled: i64,
    now: i64,
) -> Result<bool, redis::RedisError> {
    let key = claim_key(name);
    // `formatted_enqueue_time`: Ruby's `Float#to_s` of a whole number of seconds.
    let score = format!("{scheduled}.0");
    let (added,): (i64,) = redis::pipe()
        .atomic()
        .cmd("ZADD")
        .arg(&key)
        .arg(&score)
        .arg(iso8601(scheduled))
        .cmd("ZREMRANGEBYSCORE")
        .arg(&key)
        .arg(0)
        .arg(format!("({}", now - REMEMBER))
        .ignore()
        .cmd("EXPIRE")
        .arg(&key)
        .arg(CLAIM_TTL)
        .ignore()
        .query_async(con)
        .await?;
    Ok(added == 1)
}

/// Whether sidekiq-cron has the entry disabled (`cron_job:default:<name>` `status`).
async fn disabled(con: &mut MultiplexedConnection, name: &str) -> Result<bool, redis::RedisError> {
    let status: Option<String> = redis::cmd("HGET")
        .arg(format!("cron_job:default:{name}"))
        .arg("status")
        .query_async(con)
        .await?;
    Ok(status.as_deref() == Some("disabled"))
}

/// `Klass.set(queue:).perform_later`, routed as Rails' client middleware routes it. Returns the
/// queue it went to.
async fn enqueue(
    con: &mut MultiplexedConnection,
    entry: &Entry,
    now: SystemTime,
) -> Result<String, redis::RedisError> {
    let env = |name: &str| std::env::var(name).ok();
    let queue = routing::queue_for(entry.class, entry.queue, &env);
    let payload = Job {
        class: entry.class,
        queue: &queue,
        arguments: Vec::new(),
        locale: "en",
    }
    .payload(Map::new(), now);
    redis::pipe()
        .sadd("queues", &queue)
        .ignore()
        .lpush(format!("queue:{queue}"), payload)
        .ignore()
        .query_async::<()>(con)
        .await?;
    Ok(queue)
}

/// One tick: every due entry claimed, then pushed.
async fn tick(
    con: &mut MultiplexedConnection,
    schedule: &[(Entry, Cron)],
) -> Result<(), redis::RedisError> {
    let now = SystemTime::now();
    let secs = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
    for (entry, cron) in schedule {
        let Some(scheduled) = due(cron, secs) else {
            continue;
        };
        if disabled(con, entry.name).await? || !claim(con, entry.name, scheduled, secs).await? {
            continue;
        }
        let queue = enqueue(con, entry, now).await?;
        eprintln!(
            "worker: cron: {} ({}) for {} to {queue}",
            entry.name,
            entry.class,
            iso8601(scheduled)
        );
    }
    Ok(())
}

/// The scheduler task of `seera worker`, until stopped.
pub async fn scheduler(redis: redis::Client, mut stop: watch::Receiver<bool>) {
    let schedule: Vec<(Entry, Cron)> = SCHEDULE
        .iter()
        .map(|entry| {
            (
                *entry,
                Cron::parse(entry.cron).expect("SCHEDULE's cron lines parse"),
            )
        })
        .collect();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    for (entry, cron) in &schedule {
        let next = cron.next_after(now).map_or_else(|| "never".into(), iso8601);
        eprintln!(
            "worker: cron: {} `{}` {} on {}, next {next}",
            entry.name, entry.cron, entry.class, entry.queue
        );
    }
    let mut con = None;
    loop {
        if con.is_none() {
            con = super::connect(&redis).await;
        }
        if let Some(connection) = con.as_mut()
            && let Err(e) = tick(connection, &schedule).await
        {
            eprintln!("worker: cron: {e}");
            con = None;
        }
        tokio::select! {
            () = tokio::time::sleep(TICK) => {}
            _ = stop.wait_for(|stop| *stop) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-12-16 00:00:00 UTC, a Wednesday.
    const DAY: i64 = 1_797_379_200;

    fn at(hour: i64, minute: i64, second: i64) -> i64 {
        DAY + hour * 3600 + minute * 60 + second
    }

    fn cron(line: &str) -> Cron {
        Cron::parse(line).expect("parses")
    }

    #[test]
    fn knows_the_day() {
        assert_eq!(iso8601(DAY), "2026-12-16T00:00:00Z");
        assert_eq!(iso8601(at(3, 15, 0)), "2026-12-16T03:15:00Z");
    }

    #[test]
    fn computes_the_next_fire_of_every_entry() {
        let now = at(3, 14, 30);
        let next: Vec<(&str, String)> = SCHEDULE
            .iter()
            .map(|e| {
                (
                    e.name,
                    iso8601(cron(e.cron).next_after(now).expect("fires")),
                )
            })
            .collect();
        assert_eq!(
            next,
            vec![
                ("data_retention", "2026-12-16T03:15:00Z".to_string()),
                ("stale_work_sweeper", "2026-12-16T03:20:00Z".to_string()),
                ("slo_check", "2026-12-16T04:05:00Z".to_string()),
                ("seera_apply_fetch", "2026-12-16T04:30:00Z".to_string()),
                ("seera_apply_dispatch", "2026-12-16T03:15:00Z".to_string()),
            ]
        );
        // Daily ones roll over to the next day; minute ones to the next hour.
        assert_eq!(
            iso8601(cron("15 3 * * *").next_after(at(3, 15, 0)).unwrap()),
            "2026-12-17T03:15:00Z"
        );
        assert_eq!(
            iso8601(cron("*/15 * * * *").next_after(at(23, 45, 0)).unwrap()),
            "2026-12-17T00:00:00Z"
        );
        assert_eq!(
            iso8601(cron("5 * * * *").next_after(at(23, 59, 59)).unwrap()),
            "2026-12-17T00:05:00Z"
        );
        // Year end.
        assert_eq!(
            iso8601(cron("30 4 * * *").next_after(DAY + 16 * 86_400).unwrap()),
            "2027-01-01T04:30:00Z"
        );
    }

    #[test]
    fn reads_cron_fields() {
        let every_ten = cron("*/10 * * * *");
        assert!(every_ten.matches(at(5, 0, 0)));
        assert!(every_ten.matches(at(5, 50, 0)));
        assert!(!every_ten.matches(at(5, 55, 0)));
        let list = cron("1,2,30-32 9-10 * * *");
        assert!(list.matches(at(9, 31, 0)));
        assert!(list.matches(at(10, 2, 0)));
        assert!(!list.matches(at(11, 2, 0)));
        // Day of week: 3 is Wednesday, 7 and 0 Sunday; with a day of month too, either matches.
        assert!(cron("0 0 * * 3").matches(DAY));
        assert!(!cron("0 0 * * 0").matches(DAY));
        assert!(cron("0 0 * * 7").matches(DAY + 4 * 86_400));
        assert!(cron("0 0 1 * 3").matches(DAY));
        assert!(!cron("0 0 1 * 0").matches(DAY));
        assert!(cron("0 0 16 12 *").matches(DAY));
        assert!(Cron::parse("* * * *").is_err());
        assert!(Cron::parse("60 * * * *").is_err());
        assert!(Cron::parse("*/0 * * * *").is_err());
    }

    #[test]
    fn runs_within_the_grace_period_only() {
        let slo = cron("5 * * * *");
        assert_eq!(due(&slo, at(3, 5, 0)), Some(at(3, 5, 0)));
        assert_eq!(due(&slo, at(3, 5, 59)), Some(at(3, 5, 0)));
        assert_eq!(due(&slo, at(3, 6, 0)), Some(at(3, 5, 0)));
        assert_eq!(due(&slo, at(3, 6, 1)), None);
        assert_eq!(due(&slo, at(3, 4, 59)), None);
        assert_eq!(slo.previous_at_or_before(at(3, 4, 59)), Some(at(2, 5, 0)));
    }

    /// config/schedule.yml, while it exists, says what `SCHEDULE` says.
    #[test]
    fn copies_schedule_yml() {
        let yml = include_str!("../../../../config/schedule.yml");
        let docs = yaml_rust2::YamlLoader::load_from_str(yml).expect("YAML");
        let hash = docs[0].as_hash().expect("a mapping");
        let theirs: Vec<Entry> = hash
            .iter()
            .map(|(name, entry)| {
                let text = |key: &str| -> &'static str {
                    entry[key]
                        .as_str()
                        .map(|s| &*Box::leak(s.to_string().into_boxed_str()))
                        .expect("a string")
                };
                Entry {
                    name: Box::leak(name.as_str().expect("a name").to_string().into_boxed_str()),
                    cron: text("cron"),
                    class: text("class"),
                    queue: text("queue"),
                }
            })
            .collect();
        assert_eq!(theirs, SCHEDULE);
        for entry in SCHEDULE {
            Cron::parse(entry.cron).expect("parses");
        }
    }

    fn redis_url() -> Option<String> {
        std::env::var("REDIS_URL").ok()
    }

    /// Many workers ticking at once: one claim per scheduled time. Needs Redis at `REDIS_URL` (CI
    /// sets it; the keys are this run's own and removed); skipped without one.
    #[tokio::test]
    async fn claims_each_run_exactly_once() {
        let Some(url) = redis_url() else {
            eprintln!("REDIS_URL unset: skipped");
            return;
        };
        let client = redis::Client::open(url).expect("a Redis URL");
        let mut con = client
            .get_multiplexed_async_connection()
            .await
            .expect("Redis");
        let name = format!("test_{}", uuid::Uuid::new_v4().simple());
        let scheduled = at(3, 15, 0);
        let mut racers = Vec::new();
        for _ in 0..20 {
            let mut con = client
                .get_multiplexed_async_connection()
                .await
                .expect("Redis");
            let name = name.clone();
            racers.push(tokio::spawn(async move {
                claim(&mut con, &name, scheduled, scheduled + 5)
                    .await
                    .expect("claims")
            }));
        }
        let mut won = 0;
        for racer in racers {
            won += usize::from(racer.await.expect("runs"));
        }
        assert_eq!(won, 1);
        // The next run is its own claim; the same one again is not.
        assert!(
            claim(&mut con, &name, scheduled + 600, scheduled + 600)
                .await
                .unwrap()
        );
        assert!(
            !claim(&mut con, &name, scheduled, scheduled + 601)
                .await
                .unwrap()
        );
        // What sidekiq-cron writes for the same run: the same member, so Rails would not enqueue it.
        let members: Vec<(String, f64)> = redis::cmd("ZRANGE")
            .arg(claim_key(&name))
            .arg(0)
            .arg(-1)
            .arg("WITHSCORES")
            .query_async(&mut con)
            .await
            .unwrap();
        assert_eq!(
            members,
            vec![
                ("2026-12-16T03:15:00Z".to_string(), scheduled as f64),
                ("2026-12-16T03:25:00Z".to_string(), (scheduled + 600) as f64),
            ]
        );
        let ttl: i64 = redis::cmd("TTL")
            .arg(claim_key(&name))
            .query_async(&mut con)
            .await
            .unwrap();
        assert!(ttl > 0 && ttl <= CLAIM_TTL);
        // A day later the old claims are trimmed.
        assert!(
            claim(
                &mut con,
                &name,
                scheduled + REMEMBER + 600,
                scheduled + REMEMBER + 601
            )
            .await
            .unwrap()
        );
        let left: i64 = redis::cmd("ZCARD")
            .arg(claim_key(&name))
            .query_async(&mut con)
            .await
            .unwrap();
        assert_eq!(left, 1);
        let _: () = redis::cmd("DEL")
            .arg(claim_key(&name))
            .query_async(&mut con)
            .await
            .unwrap();
    }
}
