//! Which Sidekiq jobs the Rust worker runs, decided the same way on both sides of the handoff:
//! `lib/rust_job_routing.rb` (Rails' Sidekiq client middleware, so every Rails enqueue, the
//! cron's and the retry poller's included) and `effects::sidekiq::Redis::push` (the front door's
//! enqueues) both send a job of a class Rust owns to `rust_<queue>` instead of `<queue>`. Rails'
//! Sidekiq never listens to a `rust_` queue (config/sidekiq.yml), so it never runs such a job; the
//! Rust worker listens only to them.
//!
//! A class is Rust's when `SEERA_RUST_WORKER` is `on`, the class is in `CLASSES` (the same list
//! as `RustJobRouting::CLASSES`; a test reads the Ruby file) and its switch
//! `RUST_ANYTHING_JOB_<CLASS>` is not `original`. Anything else keeps its own queue, and a job
//! found in a `rust_` queue whose class is no longer Rust's goes back to its own queue (Rails'
//! middleware does the same on its next push of it; the Rust worker hands it back when it pops it).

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

/// `RUST_ANYTHING_JOB_<CLASS>`: `"JobApplications::MatchJob"` → `RUST_ANYTHING_JOB_JOB_APPLICATIONS_MATCH_JOB`,
/// as Ruby's `klass.underscore.tr("/", "_").upcase`.
pub fn switch(class: &str) -> String {
    format!(
        "RUST_ANYTHING_JOB_{}",
        underscore(class).to_ascii_uppercase()
    )
}

/// Whether Rust runs `class`: the worker on, the class ported, its switch not `original`.
pub fn rust_owns(class: &str, env: &impl Fn(&str) -> Option<String>) -> bool {
    enabled(env) && CLASSES.contains(&class) && env(&switch(class)).as_deref() != Some("original")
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

/// ActiveSupport's `underscore` for a constant name (`::` → `/`, acronym-free CamelCase).
fn underscore(class: &str) -> String {
    let word = class.replace("::", "/");
    let chars: Vec<char> = word.chars().collect();
    let mut out = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if c.is_ascii_uppercase() && i > 0 {
            let prev = chars[i - 1];
            let next_lower = chars.get(i + 1).is_some_and(|n| n.is_ascii_lowercase());
            if prev.is_ascii_lowercase()
                || prev.is_ascii_digit()
                || (prev.is_ascii_uppercase() && next_lower)
            {
                out.push('_');
            }
        }
        out.push(c.to_ascii_lowercase());
    }
    out.replace('/', "_").replace("__", "_")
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
    fn names_switches_as_ruby_does() {
        assert_eq!(
            switch("SendOtpEmailJob"),
            "RUST_ANYTHING_JOB_SEND_OTP_EMAIL_JOB"
        );
        assert_eq!(
            switch("DataRetentionJob"),
            "RUST_ANYTHING_JOB_DATA_RETENTION_JOB"
        );
        assert_eq!(
            switch("JobApplications::MatchJob"),
            "RUST_ANYTHING_JOB_JOB_APPLICATIONS_MATCH_JOB"
        );
        assert_eq!(switch("Coach::TurnJob"), "RUST_ANYTHING_JOB_COACH_TURN_JOB");
        assert_eq!(
            switch("CvGeneratorJob"),
            "RUST_ANYTHING_JOB_CV_GENERATOR_JOB"
        );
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
        let original = env(&[
            ("SEERA_RUST_WORKER", "on"),
            ("RUST_ANYTHING_JOB_SEND_OTP_EMAIL_JOB", "original"),
        ]);
        assert_eq!(
            queue_for("SendOtpEmailJob", "rust_default", &original),
            "default"
        );
        assert_eq!(
            queue_for("DataRetentionJob", "default", &original),
            "rust_default"
        );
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

    /// `RustJobRouting::CLASSES` lists the same classes, in the same order.
    #[test]
    fn lists_the_classes_rails_routes() {
        let ruby = include_str!("../../../../lib/rust_job_routing.rb");
        let line = ruby
            .lines()
            .find(|line| line.trim_start().starts_with("CLASSES = %w["))
            .expect("CLASSES in lib/rust_job_routing.rb");
        let inner = line.split_once("%w[").unwrap().1.split_once(']').unwrap().0;
        let classes: Vec<&str> = inner.split_whitespace().collect();
        assert_eq!(classes, CLASSES);
    }
}
