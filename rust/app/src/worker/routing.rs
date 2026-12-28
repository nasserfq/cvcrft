//! Which Sidekiq jobs the Rust worker runs: `effects::sidekiq::Redis::push` (the front door's
//! enqueues), the cron and the retry poller send a job of a class Rust owns to `rust_<queue>`
//! instead of `<queue>`, the queues the Rust worker listens to (as Rails' Sidekiq client
//! middleware, `RustJobRouting`, did).
//!
//! A class is Rust's when `SEERA_RUST_WORKER` is `on` and the class is in `CLASSES`. Anything else
//! keeps its own queue, and a job found in a `rust_` queue whose class is not Rust's goes back to
//! its own queue (the Rust worker hands it back when it pops it).

/// The prefix of the queues only the Rust worker reads.
pub const PREFIX: &str = "rust_";

/// The job classes the Rust worker can run (`RustJobRouting::CLASSES`).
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

/// Whether Rust runs `class`: the worker on and the class ported.
pub fn rust_owns(class: &str, env: &impl Fn(&str) -> Option<String>) -> bool {
    enabled(env) && CLASSES.contains(&class)
}

/// The queue a job of `class` meant for `queue` (with or without the prefix) goes to.
pub fn queue_for(class: &str, queue: &str, env: &impl Fn(&str) -> Option<String>) -> String {
    let base = queue.strip_prefix(PREFIX).unwrap_or(queue);
    if rust_owns(class, env) {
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
    fn routes_only_owned_classes_while_the_worker_is_on() {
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
        assert_eq!(queue_for("UnportedJob", "default", &on), "default");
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
