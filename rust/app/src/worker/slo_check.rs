//! `SloCheckJob#perform` (app/jobs/slo_check_job.rb), hourly: a Sentry warning for each AI kind
//! whose 24 h success rate is under `ServiceLevels::AI_SUCCESS_TARGET` (98 %) with at least
//! `AI_SUCCESS_MIN_FINISHED` (20) finished, and one when the Sidekiq dead set grew since the last
//! run (its size kept in `Rails.cache` under `slo_check_job/dead_count`; the first run only
//! records it). The fingerprints carry the UTC date, so a miss opens at most one Sentry issue a
//! day, the same issue whichever of Rails or Rust sends it.
//!
//! The stats are the Health page's (`units::admin::health::ai_window`, the same SQL as
//! `ServiceLevels.ai_work`). The events go through `effects::sentry_report::Reporter` (the
//! front door's buying path): `capture_message` with the same message, level `warning`, tags,
//! extra and fingerprint; Sentry is off where Rails' is (no DSN, not production). What differs:
//! the event carries Rust's SDK name and no Ruby context or breadcrumbs.

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};

use super::jobs::Jobs;
use super::{Failure, Outcome};
use crate::effects::solid_cache::{self, namespaced};
use crate::headers::civil_from_days;
use crate::units::admin::health::{
    AI_SUCCESS_MIN_FINISHED, AI_SUCCESS_TARGET, AI_SUCCESS_WINDOW, Stats, WINDOWS, ai_window,
    round1,
};

/// `SloCheckJob::DEAD_COUNT_KEY`.
const DEAD_COUNT_KEY: &str = "slo_check_job/dead_count";

/// One `Sentry.capture_message(message, level: :warning, tags:, extra:, fingerprint:)`.
#[derive(Debug, Clone, PartialEq)]
pub struct Warning {
    pub message: String,
    pub tags: Map<String, Value>,
    pub extra: Map<String, Value>,
    pub fingerprint: Vec<String>,
}

/// `ServiceLevels.ai_breaches`: the kinds with enough finished work whose success rate is under
/// the target.
pub fn breaches<'a>(window: &'a [(&'static str, Stats)]) -> Vec<(&'static str, &'a Stats)> {
    window
        .iter()
        .filter(|(_, stats)| {
            stats.completed + stats.failed >= AI_SUCCESS_MIN_FINISHED
                && stats
                    .success_rate()
                    .is_some_and(|rate| rate < AI_SUCCESS_TARGET)
        })
        .map(|(kind, stats)| (*kind, stats))
        .collect()
}

/// `Float#round(1)` as a JSON number, as Sentry's `extra` gets it.
fn rounded(x: Option<f64>) -> Value {
    x.and_then(round1)
        .and_then(|text| text.parse::<f64>().ok())
        .map_or(Value::Null, Value::from)
}

/// `report_ai_breach(kind, stats)`.
pub fn ai_warning(kind: &str, stats: &Stats, date: &str) -> Warning {
    let rate = stats
        .success_rate()
        .and_then(|rate| round1(rate * 100.0))
        .unwrap_or_default();
    let target = round1(AI_SUCCESS_TARGET * 100.0).unwrap_or_default();
    let mut tags = Map::new();
    tags.insert("slo".into(), Value::from("ai_success"));
    tags.insert("kind".into(), Value::from(kind));
    let mut extra = Map::new();
    extra.insert("completed".into(), Value::from(stats.completed));
    extra.insert("failed".into(), Value::from(stats.failed));
    extra.insert("p50".into(), rounded(stats.p50));
    extra.insert("p95".into(), rounded(stats.p95));
    Warning {
        message: format!("SLO missed: {kind} success {rate}% < {target}% over {AI_SUCCESS_WINDOW}"),
        tags,
        extra,
        fingerprint: vec!["slo-ai-success".into(), kind.into(), date.into()],
    }
}

/// `check_dead_jobs` once the counts are known: the warning when the dead set grew since a
/// recorded count.
pub fn dead_warning(previous: Option<i64>, dead: i64, date: &str) -> Option<Warning> {
    let previous = previous.filter(|previous| dead > *previous)?;
    let mut tags = Map::new();
    tags.insert("slo".into(), Value::from("dead_jobs"));
    Some(Warning {
        message: format!("Sidekiq dead jobs grew from {previous} to {dead}"),
        tags,
        extra: Map::new(),
        fingerprint: vec!["slo-dead-jobs".into(), date.into()],
    })
}

/// `Date.current.iso8601` (UTC).
pub fn date(now: SystemTime) -> String {
    let secs = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
    let (year, month, day) = civil_from_days(secs.div_euclid(86_400));
    format!("{year:04}-{month:02}-{day:02}")
}

impl Jobs {
    /// `SloCheckJob#perform`.
    pub(super) async fn slo_check(&self) -> Result<Outcome, Failure> {
        let now = SystemTime::now();
        let today = date(now);
        let secs = now
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64();
        let length = WINDOWS
            .iter()
            .find(|(name, _)| *name == AI_SUCCESS_WINDOW)
            .map(|(_, length)| *length)
            .expect("the SLO's window");
        let window = ai_window(&self.db, secs - length, secs)
            .await
            .map_err(Failure::pg)?;
        let breaches = breaches(&window);
        for (kind, stats) in &breaches {
            self.warn(&ai_warning(kind, stats, &today));
        }
        let dead_grew = self.check_dead_jobs(now, &today).await;
        let kinds: Vec<&str> = breaches.iter().map(|(kind, _)| *kind).collect();
        let kinds = if kinds.is_empty() {
            "none".to_string()
        } else {
            kinds.join(",")
        };
        eprintln!("worker: [SloCheckJob] ai_breaches={kinds} dead_grew={dead_grew}");
        Ok(Outcome::Done)
    }

    /// `check_dead_jobs`: `Sidekiq::Stats#dead_size` (Redis down: nothing checked, as
    /// `ServiceLevels.sidekiq` answers nil), the count recorded, the warning when it grew. Cache
    /// errors are logged and read as nothing, as Solid Cache's failsafe does.
    async fn check_dead_jobs(&self, now: SystemTime, today: &str) -> bool {
        let dead: Result<i64, redis::RedisError> = async {
            let mut con = self.redis.get_multiplexed_async_connection().await?;
            redis::cmd("ZCARD").arg("dead").query_async(&mut con).await
        }
        .await;
        let dead = match dead {
            Ok(dead) => dead,
            Err(e) => {
                eprintln!("worker: [ServiceLevels] Sidekiq stats unavailable: {e}");
                return false;
            }
        };
        let Some(key) = namespaced(&self.cache_namespace, DEAD_COUNT_KEY) else {
            return false;
        };
        let previous = solid_cache::read_integer(&self.cache, &key, now)
            .await
            .unwrap_or_else(|e| {
                eprintln!("worker: [SloCheckJob] cache read: {e}");
                None
            });
        if let Err(e) = solid_cache::write(&self.cache, &key, dead).await {
            eprintln!("worker: [SloCheckJob] cache write: {e}");
        }
        match dead_warning(previous, dead, today) {
            Some(warning) => {
                self.warn(&warning);
                true
            }
            None => false,
        }
    }

    fn warn(&self, warning: &Warning) {
        if let Ok(Some(reporter)) = &self.sentry {
            reporter.message(
                "warning",
                &warning.message,
                &warning.tags,
                &warning.extra,
                &warning.fingerprint,
                "Sidekiq/SloCheckJob",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(completed: i64, failed: i64) -> Stats {
        Stats {
            completed,
            failed,
            p50: Some(4.04),
            p95: Some(9.0),
        }
    }

    #[test]
    fn breaches_below_98_percent_with_20_finished() {
        let window = vec![
            ("cv_generations", stats(18, 2)),  // 90 %, 20 finished: a miss
            ("cv_analyses", stats(98, 2)),     // exactly 98 %: holds
            ("ai_translations", stats(97, 3)), // 97 %: a miss
            ("cv_imports", stats(10, 9)),      // 19 finished: not judged
            ("linkedin_imports", stats(0, 0)), // nothing finished
            ("coach_turns", stats(1000, 1)),   // holds
        ];
        let kinds: Vec<&str> = breaches(&window).iter().map(|(k, _)| *k).collect();
        assert_eq!(kinds, ["cv_generations", "ai_translations"]);
    }

    #[test]
    fn words_the_warnings_as_rails() {
        let warning = ai_warning("cv_analyses", &stats(18, 2), "2026-12-16");
        assert_eq!(
            warning.message,
            "SLO missed: cv_analyses success 90.0% < 98.0% over 24h"
        );
        assert_eq!(
            Value::Object(warning.extra),
            serde_json::json!({"completed": 18, "failed": 2, "p50": 4.0, "p95": 9.0})
        );
        assert_eq!(
            Value::Object(warning.tags),
            serde_json::json!({"slo": "ai_success", "kind": "cv_analyses"})
        );
        assert_eq!(
            warning.fingerprint,
            ["slo-ai-success", "cv_analyses", "2026-12-16"]
        );
        let odd = ai_warning("cv_imports", &stats(2, 1), "d");
        assert_eq!(
            odd.message,
            "SLO missed: cv_imports success 66.7% < 98.0% over 24h"
        );
    }

    #[test]
    fn warns_when_the_dead_set_grew_only() {
        assert_eq!(
            dead_warning(None, 2, "d"),
            None,
            "the first run only records"
        );
        assert_eq!(dead_warning(Some(2), 2, "d"), None);
        assert_eq!(dead_warning(Some(5), 2, "d"), None);
        let grew = dead_warning(Some(2), 5, "2026-12-16").expect("grew");
        assert_eq!(grew.message, "Sidekiq dead jobs grew from 2 to 5");
        assert_eq!(grew.fingerprint, ["slo-dead-jobs", "2026-12-16"]);
        assert_eq!(
            date(UNIX_EPOCH + std::time::Duration::from_secs(1_797_379_199)),
            "2026-12-15"
        );
    }
}
