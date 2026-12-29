//! Which Sidekiq jobs the Rust worker runs: `effects::sidekiq::Redis::push` (the front door's
//! enqueues), the cron and the retry poller send a job of a class Rust owns to `rust_<queue>`
//! instead of `<queue>`, the queues the Rust worker listens to (as Rails' Sidekiq client
//! middleware, `RustJobRouting`, did).
//!
//! A class is Rust's when it is in `CLASSES`. Anything else keeps its own queue, and a job found
//! in a `rust_` queue whose class is not Rust's goes back to its own queue (the Rust worker hands
//! it back when it pops it).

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

/// Whether Rust runs `class`: the class is ported.
pub fn rust_owns(class: &str) -> bool {
    CLASSES.contains(&class)
}

/// The queue a job of `class` meant for `queue` (with or without the prefix) goes to.
pub fn queue_for(class: &str, queue: &str) -> String {
    let base = queue.strip_prefix(PREFIX).unwrap_or(queue);
    if rust_owns(class) {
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

    #[test]
    fn routes_only_owned_classes() {
        assert_eq!(queue_for("SendOtpEmailJob", "default"), "rust_default");
        assert_eq!(queue_for("SendOtpEmailJob", "rust_default"), "rust_default");
        assert_eq!(queue_for("Coach::TurnJob", "coach"), "rust_coach");
        assert_eq!(
            queue_for("JobApplications::MatchJob", "default"),
            "rust_default"
        );
        assert_eq!(queue_for("UnportedJob", "default"), "default");
        assert_eq!(queue_for("UnportedJob", "rust_default"), "default");
    }

    #[test]
    fn reads_the_class_of_both_payload_kinds() {
        let wrapped = serde_json::json!({"class": "Sidekiq::ActiveJob::Wrapper", "wrapped": "SendOtpEmailJob"});
        assert_eq!(job_class(&wrapped), Some("SendOtpEmailJob"));
        let native = serde_json::json!({"class": "CvAnalysisJob"});
        assert_eq!(job_class(&native), Some("CvAnalysisJob"));
    }
}
