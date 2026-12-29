//! Where Sidekiq jobs go: `effects::sidekiq::Redis::push` (the front door's enqueues), the cron
//! and the retry poller send every job to `rust_<queue>` instead of `<queue>`, the queues the Rust
//! worker listens to (as Rails' Sidekiq client middleware, `RustJobRouting`, did for the classes
//! it owned).
//!
//! Rails is gone, so no class is left for another worker: one the Rust worker does not run (not in
//! `CLASSES`) goes to the `rust_` queue too, and the worker fails it terminally (the dead set and a
//! Sentry report) instead of leaving it in a queue nobody reads.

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

/// Whether the worker runs `class`: the class is ported. A job of any other class fails
/// terminally when the worker pops it.
pub fn rust_owns(class: &str) -> bool {
    CLASSES.contains(&class)
}

/// The queue a job of `class` meant for `queue` (with or without the prefix) goes to: the
/// worker's `rust_` twin of it, whatever the class.
pub fn queue_for(_class: &str, queue: &str) -> String {
    let base = queue.strip_prefix(PREFIX).unwrap_or(queue);
    format!("{PREFIX}{base}")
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

    #[test]
    fn routes_every_class() {
        assert_eq!(queue_for("SendOtpEmailJob", "default"), "rust_default");
        assert_eq!(queue_for("SendOtpEmailJob", "rust_default"), "rust_default");
        assert_eq!(
            queue_for("JobApplications::MatchJob", "default"),
            "rust_default"
        );
        assert_eq!(queue_for("Coach::TurnJob", "coach"), "rust_coach");
        // No Rails to run it: the worker pops it and fails it terminally (the dead set, Sentry).
        assert_eq!(queue_for("UnportedJob", "default"), "rust_default");
        assert_eq!(queue_for("UnportedJob", "rust_default"), "rust_default");
        assert!(!rust_owns("UnportedJob"));
        assert!(rust_owns("Coach::TurnJob"));
    }

    #[test]
    fn reads_the_class_of_both_payload_kinds() {
        let wrapped = serde_json::json!({"class": "Sidekiq::ActiveJob::Wrapper", "wrapped": "SendOtpEmailJob"});
        assert_eq!(job_class(&wrapped), Some("SendOtpEmailJob"));
        let native = serde_json::json!({"class": "CvAnalysisJob"});
        assert_eq!(job_class(&native), Some("CvAnalysisJob"));
    }
}
