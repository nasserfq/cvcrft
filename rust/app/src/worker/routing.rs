//! Where Sidekiq jobs go: while `SEERA_RUST_WORKER` is `on`, `effects::sidekiq::Redis::push` (the
//! front door's enqueues), the cron and the retry poller send every job to `rust_<queue>` instead
//! of `<queue>`, the queues the Rust worker listens to (as Rails' Sidekiq client middleware,
//! `RustJobRouting`, did for the classes it owned).
//!
//! Rails is gone, so no class is left for another worker: one the Rust worker does not run (not in
//! `CLASSES`) goes to the `rust_` queue too, and the worker fails it terminally (the dead set and a
//! Sentry report) instead of leaving it in a queue nobody reads. With the worker off, jobs keep
//! their own queue, as before.

/// The prefix of the queues only the Rust worker reads.
pub const PREFIX: &str = "rust_";

/// The job classes the Rust worker runs (`RustJobRouting::CLASSES`); any other one dies.
pub const CLASSES: &[&str] = &[
    "SendOtpEmailJob",
    "DataRetentionJob",
    "StaleWorkSweeperJob",
    "SloCheckJob",
    "CvImportJob",
    "LinkedinImportJob",
    "AiTranslationJob",
    "CvAnalysisJob",
    "CvGeneratorJob",
    "CvBuilderPdfJob",
    "Coach::TurnJob",
    "JobApplications::FetchPostingsJob",
    "JobApplications::DispatchJob",
    "JobApplications::MatchJob",
    "JobApplications::PrepareJob",
    "JobApplications::QueueJob",
    "JobApplications::SendJob",
    "EmailLoadTestJob",
    "SimultaneousEmailLoadTestJob",
    "BatchEmailService",
];

/// The classes of `CLASSES` that are plain `Sidekiq::Job`s (no ActiveJob wrapper): their payload's
/// `args` are `perform`'s arguments.
pub const NATIVE: &[&str] = &[
    "CvImportJob",
    "LinkedinImportJob",
    "AiTranslationJob",
    "CvAnalysisJob",
    "CvGeneratorJob",
    "CvBuilderPdfJob",
    "BatchEmailService",
];

/// Whether the Rust worker is on: `SEERA_RUST_WORKER=on` (default off).
pub fn enabled(env: &impl Fn(&str) -> Option<String>) -> bool {
    env("SEERA_RUST_WORKER").as_deref() == Some("on")
}

/// Whether the worker runs `class`: the worker on and the class ported. A job of any other class
/// fails terminally when the worker pops it.
pub fn rust_owns(class: &str, env: &impl Fn(&str) -> Option<String>) -> bool {
    enabled(env) && CLASSES.contains(&class)
}

/// The queue a job of `class` meant for `queue` (with or without the prefix) goes to: the
/// worker's `rust_` twin of it whenever the worker is on, whatever the class.
pub fn queue_for(_class: &str, queue: &str, env: &impl Fn(&str) -> Option<String>) -> String {
    let base = queue.strip_prefix(PREFIX).unwrap_or(queue);
    if enabled(env) {
        format!("{PREFIX}{base}")
    } else {
        base.to_string()
    }
}

/// The class a Sidekiq payload runs: `wrapped` for an ActiveJob, else `class`.
pub fn job_class(payload: &serde_json::Value) -> Option<&str> {
    payload
        .get("wrapped")
        .and_then(|v| v.as_str())
        .or_else(|| payload.get("class").and_then(|v| v.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(vars: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |name| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, v)| v.to_string())
        }
    }

    #[test]
    fn routes_every_class_while_the_worker_is_on() {
        let off = env(&[]);
        assert_eq!(queue_for("SendOtpEmailJob", "default", &off), "default");
        assert_eq!(
            queue_for("SendOtpEmailJob", "rust_default", &off),
            "default"
        );
        let on = env(&[("SEERA_RUST_WORKER", "on")]);
        assert_eq!(queue_for("SendOtpEmailJob", "default", &on), "rust_default");
        assert_eq!(
            queue_for("SendOtpEmailJob", "rust_default", &on),
            "rust_default"
        );
        assert_eq!(queue_for("Coach::TurnJob", "coach", &on), "rust_coach");
        assert_eq!(
            queue_for("JobApplications::MatchJob", "default", &on),
            "rust_default"
        );
        // No Rails to run it: the worker pops it and fails it terminally (the dead set, Sentry).
        assert_eq!(queue_for("UnportedJob", "default", &on), "rust_default");
        assert!(!rust_owns("UnportedJob", &on));
        assert!(rust_owns("Coach::TurnJob", &on));
        assert!(!rust_owns("Coach::TurnJob", &off));
        let other = env(&[("SEERA_RUST_WORKER", "true")]);
        assert_eq!(queue_for("SendOtpEmailJob", "default", &other), "default");
    }

    #[test]
    fn reads_the_class_of_both_payload_kinds() {
        let wrapped = serde_json::json!({"class": "Sidekiq::ActiveJob::Wrapper", "wrapped": "SendOtpEmailJob"});
        assert_eq!(job_class(&wrapped), Some("SendOtpEmailJob"));
        let native = serde_json::json!({"class": "CvAnalysisJob"});
        assert_eq!(job_class(&native), Some("CvAnalysisJob"));
    }
}
