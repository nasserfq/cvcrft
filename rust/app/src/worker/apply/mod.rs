//! Seera Apply's jobs (packs/job_applications/app/jobs/job_applications/), as Rails runs them.
//! See rust/README.md "Worker" and docs/state-machines.md "Seera Apply fetch and match" and
//! "Seera Apply applications".
//!
//! - `FetchPostingsJob` (`fetch.rs`): employers.yml seeded, every active employer's feed read
//!   (Greenhouse, Lever, Ashby, Workable, SmartRecruiters, Workday), Gulf postings upserted, the
//!   missing ones closed, retention, then `MatchJob`.
//! - `MatchJob` (`matching.rs`): `Matcher` (the keyword prefilter, `AiUsage.reserve!`, one AI
//!   call per 5 postings, every score stored once), then `QueueJob`.
//! - `QueueJob`, `DispatchJob` (`queueing.rs`): preparing rows within `DAILY_PACK_LIMIT`, then
//!   `PrepareJob`; one `SendJob` per user for their oldest queued row.
//! - `PrepareJob` (`prepare.rs`): `PackBuilder` (questions over HTTP, `TailoredSummary`, the CV PDF
//!   with that summary, `ProfileAnswers`, saved answers, `CoverLetter`, `Answerer`), then
//!   `finish_pack!`; ActiveJob's `retry_on` (3 attempts, 5 for an open breaker), then `give_up`.
//! - `SendJob` (`send.rs`, `browser.rs`): `BrowserSlot`, `Sender` (the claim under the profile
//!   lock with its holds, the PDPL disclosure, the submitter, the outcome, `charge!`), the email
//!   submitter through SES `SendRawEmail` and the browser submitters in headless Chromium.
//!
//! Every Ruby file followed is pinned by SHA-256 (`SOURCES`): a changed one fails `cargo test`
//! while the Rails app is in the repository.

mod answers;
pub mod browser;
mod fetch;
mod matching;
mod prepare;
mod questions;
mod queueing;
mod send;
pub mod text;

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};
use sha2::Digest;
use sqlx::{PgPool, Row};
use yaml_rust2::{Yaml, YamlLoader};

use super::jobs::Jobs;
use super::{Failure, Outcome, routing};
use crate::effects::sentry_report::RubyError;
use crate::headers::civil_from_days;

/// The Ruby files this port follows, with the SHA-256 of each as it was ported
/// (`tests` checks them while the Rails app is in the repository).
#[cfg(test)]
pub const SOURCES: &[(&str, &str)] = &[
    (
        "app/services/dead_job_reporter.rb",
        "7cd999910c52ab8e0d050e92b1bd7fbb406871fd4b208a98337a06406e6070e6",
    ),
    (
        "packs/accounts/app/services/test_login.rb",
        "a62fdd7796258cb81f27ee6978bbfc520a7e4183d24bd3cc3b2cca53f1d95886",
    ),
    (
        "packs/accounts/app/services/user_usage_limits.rb",
        "5c7e80589a359a2339abc5fbb0bd827a8383d91813ad3293090ee0346722fb31",
    ),
    (
        "packs/billing/app/services/billing.rb",
        "d648e3a371f678476b0fc6337b03ba45c45452bfcf4f8b46e02506c52b330a2c",
    ),
    (
        "packs/billing/app/services/billing/credits.rb",
        "278f82250fefe547e5299b33ee40e77184b06a7793ff6bbc2d186af04908592b",
    ),
    (
        "packs/billing/app/services/billing/usage_gate.rb",
        "cd608b732abd4d42c5fdc78baa63e2003955b9fb2276f480e1bfc937dce221f2",
    ),
    (
        "packs/job_applications/app/jobs/job_applications/dispatch_job.rb",
        "8a68fdea94d320c46ac7d5febbae1b79928eb619e2105b192fa836131d6ed6f4",
    ),
    (
        "packs/job_applications/app/jobs/job_applications/fetch_postings_job.rb",
        "0005250077e590d0b5921ec1f65c1c957584360eb1251783ae4b6e83418e3eac",
    ),
    (
        "packs/job_applications/app/jobs/job_applications/match_job.rb",
        "7577ad8602c64b1a60fcde11d32dc5a12c30a1ddd734f4d4f729699d7c835484",
    ),
    (
        "packs/job_applications/app/jobs/job_applications/prepare_job.rb",
        "c99459c3832e37f71c13db86be33a0ca8f289d95c1e4317b56bd2deaefbb9bf3",
    ),
    (
        "packs/job_applications/app/jobs/job_applications/queue_job.rb",
        "4a531107f22d05eacf8de99fc61f8a53912110e2397709dab7ad4648f4c98305",
    ),
    (
        "packs/job_applications/app/jobs/job_applications/send_job.rb",
        "ffe5cc74c574946df70164d0a69d527551955be6a27586228b3a475cd4a614d7",
    ),
    (
        "packs/job_applications/app/models/job_applications/ai_usage.rb",
        "4aec201a587d8dcc1a1663389e7801aeaba45fe949c0dd0de94e7dac75e7271d",
    ),
    (
        "packs/job_applications/app/models/job_applications/application.rb",
        "7e6201d2a27626b24c5868a0544342b28f91e49d64ca5f582ed1fd45e3a23245",
    ),
    (
        "packs/job_applications/app/models/job_applications/disclosure.rb",
        "9288a3c6f1969865008276fdb410b5e040596ac89c6d972c535172dee6b01879",
    ),
    (
        "packs/job_applications/app/models/job_applications/document.rb",
        "a0db68bf585fc57f3e072d5fe620eaaf467d77c0a91aabc6a7e9a1a9a3a027e7",
    ),
    (
        "packs/job_applications/app/models/job_applications/employer.rb",
        "4505facd46ae70eb41e42c3bae52306dcec6b87ccba3cf3afca2f2a933be51b9",
    ),
    (
        "packs/job_applications/app/models/job_applications/match.rb",
        "044f6445058703f4bcd291fc3d5d3a8f7f2c65406824d2f1d585365e41c6160f",
    ),
    (
        "packs/job_applications/app/models/job_applications/posting.rb",
        "34b916123347d2b811665271978b9fb7fadeca7caac81d79cddde4fd2917e939",
    ),
    (
        "packs/job_applications/app/models/job_applications/preference.rb",
        "fe2334e111585fb7924cbee0d1bbffa4acbc5f6086a4c91fea2fb2a37755cc56",
    ),
    (
        "packs/job_applications/app/models/job_applications/profile.rb",
        "86509a26b69fc33a5f56d2782fc7b9f0c89c21e4e31d4f439564626e487886c6",
    ),
    (
        "packs/job_applications/app/services/job_applications.rb",
        "6200e2cec7a537d783732f9c760ef53650c3368c4a0c3c894476393a57a416cb",
    ),
    (
        "packs/job_applications/app/services/job_applications/answerer.rb",
        "37f23760b4adff8b3e2a6075c00b942c046e00617022a8553695dde90313db3d",
    ),
    (
        "packs/job_applications/app/services/job_applications/apply_email.rb",
        "ccc9840577be18f07807b185caf3f58d7667863416206f26faf3999e54600772",
    ),
    (
        "packs/job_applications/app/services/job_applications/browser_slot.rb",
        "bc91dc6df3e292b6408058b791e4c3dde017236377b38959a051e76cb7767037",
    ),
    (
        "packs/job_applications/app/services/job_applications/channel.rb",
        "ea1e73fc8fa42bab7acdf09b3424bcdab0d1f69a3ddfd70a849d6fb089e6c0d0",
    ),
    (
        "packs/job_applications/app/services/job_applications/cover_letter.rb",
        "973d6bcf6a0a473efc8fc8b6848c277b8987dff641f7a6e27a531668c022ff89",
    ),
    (
        "packs/job_applications/app/services/job_applications/cv_facts.rb",
        "4735d1e4c46eee91c5f5ee888399a9d51fca45e3abaa11b96bd2a06edd070024",
    ),
    (
        "packs/job_applications/app/services/job_applications/employer_seeder.rb",
        "9ee5d026415c2b7bb7dd5ef4fe5bcf5ce90f27600733bec743945174b44422bf",
    ),
    (
        "packs/job_applications/app/services/job_applications/fetchers.rb",
        "24da0cf41fd983c1291e2f1346d64c98a6b25f3397ee507c0002225e4b73cb56",
    ),
    (
        "packs/job_applications/app/services/job_applications/fetchers/ashby.rb",
        "79fa9da299127f2e229830f136d7d30e1d51845f8525fcc61daf39318251a925",
    ),
    (
        "packs/job_applications/app/services/job_applications/fetchers/base.rb",
        "7dbe4ad72652d8d0c850a23cf4b1743ae4e860fe156d256f212ab35c5b2e036d",
    ),
    (
        "packs/job_applications/app/services/job_applications/fetchers/greenhouse.rb",
        "6d7c3678270b40331eb4b6e179ee6fe4ba24df348fe2f7e8094b86b4cce5e4e8",
    ),
    (
        "packs/job_applications/app/services/job_applications/fetchers/lever.rb",
        "e436a5d4f90adad64447b7744717a5b55bdba6c0164560662f818e37d6091631",
    ),
    (
        "packs/job_applications/app/services/job_applications/fetchers/smart_recruiters.rb",
        "9bd04fadd45db5847ffb29f2c7c25cf70411fe1640edeb2df0a9c4acc33a2ccf",
    ),
    (
        "packs/job_applications/app/services/job_applications/fetchers/workable.rb",
        "92a784069fcd0f5545d693ee55d63980a27904281a6feec4cb167b70a8bc9d3a",
    ),
    (
        "packs/job_applications/app/services/job_applications/fetchers/workday.rb",
        "32fa901b0ab8b63c2ddeaccac11ab9a33e0d7c2b9a15143966a8765fea60812f",
    ),
    (
        "packs/job_applications/app/services/job_applications/gulf_location.rb",
        "a11ecb7e13a6e890eed7ee7dad4e379633d1a87ddacd014322432fe3a657b839",
    ),
    (
        "packs/job_applications/app/services/job_applications/matcher.rb",
        "5b701a55910853b20e748e11bcc422b5f2a19e2bcaf8ca02675927514e1b97e3",
    ),
    (
        "packs/job_applications/app/services/job_applications/pack_builder.rb",
        "d56ca4944bb8d638c5334f0d9129ff63b6c6a07cefef98dd75a5ba4b9004a9a2",
    ),
    (
        "packs/job_applications/app/services/job_applications/profile_answers.rb",
        "afe5f40a1d8c764a559d6ed493d9ef6e355a4f1f399c4ce24c8c74c5d25adc9c",
    ),
    (
        "packs/job_applications/app/services/job_applications/sender.rb",
        "dd0059c745b1b3b72f1b1525ad3ac6b61fd99b8f3800de9994c75920a8ed9099",
    ),
    (
        "packs/job_applications/app/services/job_applications/sensitive.rb",
        "2a1d6a1f401bdfc76888a026a7ad31ddcd56d2e3cecbaec6552ef21af8173d42",
    ),
    (
        "packs/job_applications/app/services/job_applications/submitters.rb",
        "92343c80f0907a514a97afa91991b6a9591e2fcdb7b62274e5fe44bc24a0734a",
    ),
    (
        "packs/job_applications/app/services/job_applications/submitters/ashby.rb",
        "767b9f110bbbd9a5022a93d528d60893683f9cc8311d4561e19affebd4442cc4",
    ),
    (
        "packs/job_applications/app/services/job_applications/submitters/base.rb",
        "cf7ab8b3f21f305b507aa7e6d333ffc5982c7680586600fa4982210aec14ab57",
    ),
    (
        "packs/job_applications/app/services/job_applications/submitters/browser.rb",
        "d5fe178c580a111d57e247d39bd0777ff51f35d81a80524c2d7cab338c3cdfcf",
    ),
    (
        "packs/job_applications/app/services/job_applications/submitters/email.rb",
        "649e740d13ab6be30288bbf4ea30f7b2a16840f4dda1d231ee272d2fafd055c0",
    ),
    (
        "packs/job_applications/app/services/job_applications/submitters/greenhouse.rb",
        "4b222059b0a5c2f33cd33383b317c6390b29875d649b8e5e528d6322ab25dd2b",
    ),
    (
        "packs/job_applications/app/services/job_applications/submitters/lever.rb",
        "6a32228db72b45faff5a7469bbd6015b4117970b9896e5108888fc04e4fe8f51",
    ),
    (
        "packs/job_applications/app/services/job_applications/submitters/workable.rb",
        "d7638f52e5711dbc2e40f0c39999db74bcd1019843855dd5d43b61cfcbc8abdc",
    ),
    (
        "packs/job_applications/app/services/job_applications/tailored_summary.rb",
        "5d2b01d361cf1459cd776792283482b58ac2a9c447d565c94609b5cde4159d3b",
    ),
    (
        "packs/job_applications/app/services/job_applications/title_tokens.rb",
        "6dd7d9b6368b96f6dba8780c876e210e631d95b68f4198bac3182f33aea363bc",
    ),
    (
        "packs/job_applications/app/services/job_applications/web_url.rb",
        "8a6167bcb50abb89519aadb4fdf0744a720c3bad38067e962dd346de67acaccd",
    ),
    (
        "packs/job_applications/app/views/job_applications/emails/application.text.erb",
        "fd18bf08cb14659f2839659c04b1956e0588a8e2298c8b77cc0b238996cdc264",
    ),
    (
        "packs/resume_builder/app/public/resume_builder/public_api.rb",
        "ac8483929db7962cea344945e9560869dc7e54699ec6ed9a7530c2b1c634106b",
    ),
    (
        "packs/resume_builder/app/services/resume_pdf_service.rb",
        "bf9db9f2803bdb829bf7bb67cf25d4c3b512bffc7ff0400682843376ab4ef638",
    ),
];

/// The classes this module runs.
pub const CLASSES: &[&str] = &[
    "JobApplications::FetchPostingsJob",
    "JobApplications::DispatchJob",
    "JobApplications::MatchJob",
    "JobApplications::PrepareJob",
    "JobApplications::QueueJob",
    "JobApplications::SendJob",
];

/// `JobApplications::DAILY_SCORE_LIMIT`, `MIN_SCORE`, `APPLY_MIN_SCORE`, `DAILY_SEND_LIMIT`,
/// `DAILY_PACK_LIMIT`, `APPROVALS_REQUIRED`, `CONSENT_VERSION`, `SUBMITTERS`.
pub const DAILY_SCORE_LIMIT: i32 = 40;
pub const MIN_SCORE: i32 = 7;
pub const APPLY_MIN_SCORE: i32 = 8;
pub const DAILY_SEND_LIMIT: i64 = 5;
pub const DAILY_PACK_LIMIT: i32 = 10;
pub const APPROVALS_REQUIRED: i64 = 3;
pub const CONSENT_VERSION: &str = "2026-11-28";
pub const SUBMITTERS: &[&str] = &["greenhouse", "ashby"];
/// `Asia/Riyadh`: UTC+3, no daylight saving.
const RIYADH_OFFSET: i64 = 3 * 3600;
/// `UserUsageLimits::BASE_JOB_APPLICATIONS`, `UsageGate::COSTS[:job_application]`.
pub const BASE_JOB_APPLICATIONS: i32 = 3;
pub const JOB_APPLICATION_COST: i32 = 5;
const USER_AGENT: &str = "SeeraJobs/1.0 (+https://cvcrft.com)";

/// An unlimited coupon from config/coupons.yml (`ConfigCoupon#unlimited?`).
#[derive(Debug, Clone)]
struct Coupon {
    code: String,
    /// `emails`: SHA-256 digests (upper-case hex) of the accounts that may use it; empty for all.
    emails: Vec<String>,
}

/// What the jobs read from the environment and files when the worker starts.
pub struct Apply {
    pub root: PathBuf,
    enabled: bool,
    testers: Vec<String>,
    testers_present: bool,
    test_login: Option<String>,
    pub dry_run: bool,
    billing_enabled: bool,
    billing_testers: Vec<String>,
    pub signup_bonus: i32,
    coupons: Vec<Coupon>,
    coupon_redis: redis::Client,
    /// `SEERA_APPLY_BOARD_URL` (tests only): every job-board and form URL `https://<host>/<path>`
    /// goes to `<base>/<host>/<path>` instead, so tests and the cross-check use local fakes.
    pub board: Option<String>,
    pub http: reqwest::Client,
    /// `CHROMIUM_PATH` (default `/rails/bin/chromium-clean`) when it is executable.
    pub chromium: Option<PathBuf>,
}

impl Apply {
    pub fn load(root: &Path, env: &impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let list = |name: &str| -> Vec<String> {
            env(name)
                .unwrap_or_default()
                .split(',')
                .map(|e| e.trim().to_lowercase())
                .collect()
        };
        let token = env("TEST_LOGIN_TOKEN").unwrap_or_default();
        let test_email = env("TEST_USER_EMAIL")
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        let test_login =
            (token.chars().count() >= 32 && !text::blank(&test_email)).then_some(test_email);
        let coupons_path =
            root.join(env("COUPONS_FILE").unwrap_or_else(|| "config/coupons.yml".into()));
        let coupons = match std::fs::read_to_string(&coupons_path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(format!("{}: {e}", coupons_path.display())),
            Ok(yaml) => unlimited_coupons(&yaml)?,
        };
        let coupon_redis = redis::Client::open(
            env("REDIS_URL").unwrap_or_else(|| "redis://localhost:6379/1".into()),
        )
        .map_err(|e| format!("REDIS_URL: {e}"))?;
        let http = reqwest::Client::builder()
            .use_preconfigured_tls(super::ses::tls_config())
            .connect_timeout(Duration::from_secs(5))
            .read_timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| e.to_string())?;
        let chromium = PathBuf::from(
            env("CHROMIUM_PATH").unwrap_or_else(|| "/rails/bin/chromium-clean".into()),
        );
        let executable = std::fs::metadata(&chromium).is_ok_and(|m| {
            use std::os::unix::fs::PermissionsExt;
            m.is_file() && m.permissions().mode() & 0o111 != 0
        });
        let signup_bonus =
            crate::units::billing::signup_bonus(env("SIGNUP_BONUS_CREDITS").as_deref())?;
        Ok(Self {
            root: root.to_path_buf(),
            enabled: env("SEERA_APPLY_ENABLED").as_deref() == Some("true"),
            testers: list("SEERA_APPLY_TESTERS"),
            testers_present: !text::blank(&env("SEERA_APPLY_TESTERS").unwrap_or_default()),
            test_login,
            dry_run: env("SEERA_APPLY_DRY_RUN").as_deref() == Some("true"),
            billing_enabled: env("BILLING_ENABLED").as_deref() == Some("true"),
            billing_testers: list("BILLING_TESTERS"),
            signup_bonus,
            coupons,
            coupon_redis,
            board: env("SEERA_APPLY_BOARD_URL")
                .filter(|v| !v.is_empty())
                .map(|v| v.trim_end_matches('/').to_string()),
            http,
            chromium: executable.then_some(chromium),
        })
    }

    /// `TestLogin.user?(user)`.
    fn test_login(&self, email: Option<&str>) -> bool {
        self.test_login
            .as_deref()
            .is_some_and(|t| text::strip(email.unwrap_or("")).to_lowercase() == t)
    }

    /// `JobApplications.enabled_for?(user)` for a user with this email.
    pub fn enabled_for(&self, email: Option<&str>) -> bool {
        self.enabled
            || self.test_login(email)
            || self.testers.contains(&email.unwrap_or("").to_lowercase())
    }

    /// `JobApplications.enabled_anywhere?`.
    pub fn enabled_anywhere(&self) -> bool {
        self.enabled || self.testers_present
    }

    /// `Billing.enabled_for?(user)`.
    pub fn billing_enabled_for(&self, email: Option<&str>) -> bool {
        self.billing_enabled
            || self.test_login(email)
            || self
                .billing_testers
                .contains(&email.unwrap_or("").to_lowercase())
    }

    /// `UserUsageLimits#unlimited?`: a redeemed coupon that is unlimited and allowed for the user.
    pub async fn unlimited(&self, user_id: i64, email: Option<&str>) -> Result<bool, Failure> {
        if self.coupons.is_empty() {
            return Ok(false);
        }
        let digest = super::ses::hex(&sha2::Sha256::digest(
            text::strip(email.unwrap_or("")).to_uppercase().as_bytes(),
        ))
        .to_uppercase();
        let mut con = self
            .coupon_redis
            .get_multiplexed_async_connection()
            .await
            .map_err(redis_failure)?;
        for coupon in &self.coupons {
            if !(coupon.emails.is_empty() || coupon.emails.contains(&digest)) {
                continue;
            }
            let member: bool = redis::cmd("SISMEMBER")
                .arg(format!("coupon:redemptions:{}", coupon.code))
                .arg(user_id.to_string())
                .query_async(&mut con)
                .await
                .map_err(redis_failure)?;
            if member {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The URL a request goes to: itself, or under `SEERA_APPLY_BOARD_URL` in tests.
    pub fn board_url(&self, url: &str) -> String {
        match (&self.board, url.split_once("://")) {
            (Some(base), Some((_, rest))) => format!("{base}/{rest}"),
            _ => url.to_string(),
        }
    }

    /// One request as `Net::HTTP` makes it for the fetchers and the questions: `Accept`,
    /// `User-Agent`, 5 s to connect, 20 s to read. The answer's status and body.
    pub async fn request(
        &self,
        method: reqwest::Method,
        url: &str,
        accept: &str,
        body: Option<String>,
    ) -> Result<(u16, String), Failure> {
        let mut request = self
            .http
            .request(method, self.board_url(url))
            .header("Accept", accept)
            .header("User-Agent", USER_AGENT);
        if let Some(body) = body {
            request = request
                .header("Content-Type", "application/json")
                .body(body);
        }
        let answer = request.send().await.map_err(net_failure)?;
        let status = answer.status().as_u16();
        let body = answer.text().await.map_err(net_failure)?;
        Ok((status, body))
    }
}

/// A Net::HTTP failure as the Ruby exception it would be.
fn net_failure(e: reqwest::Error) -> Failure {
    if e.is_timeout() {
        if e.is_connect() {
            Failure::new("Net::OpenTimeout", "execution expired")
        } else {
            Failure::new("Net::ReadTimeout", "Net::ReadTimeout")
        }
    } else if e.is_connect() {
        Failure::new(
            "Errno::ECONNREFUSED",
            format!("Failed to open TCP connection ({e})"),
        )
    } else {
        Failure::new("SocketError", e.to_string())
    }
}

pub(super) fn redis_failure(e: redis::RedisError) -> Failure {
    Failure::new("RedisClient::Error", e.to_string())
}

/// The unlimited coupons of config/coupons.yml (`CouponRegistry.all`, `unlimited?`).
fn unlimited_coupons(yaml: &str) -> Result<Vec<Coupon>, String> {
    let docs = YamlLoader::load_from_str(yaml).map_err(|e| e.to_string())?;
    let Some(Yaml::Hash(top)) = docs.first() else {
        return Ok(Vec::new());
    };
    let Some(Yaml::Hash(coupons)) = top.get(&Yaml::String("coupons".into())) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for (code, attrs) in coupons {
        let code = match code {
            Yaml::String(s) => s.trim().to_uppercase(),
            Yaml::Integer(i) => i.to_string(),
            other => return Err(format!("a coupon key Rust does not read: {other:?}")),
        };
        let Yaml::Hash(attrs) = attrs else { continue };
        let unlimited = attrs
            .get(&Yaml::String("unlimited".into()))
            .is_some_and(|v| !matches!(v, Yaml::Null | Yaml::Boolean(false) | Yaml::BadValue));
        if !unlimited {
            continue;
        }
        let emails = match attrs.get(&Yaml::String("emails".into())) {
            Some(Yaml::Array(items)) => items
                .iter()
                .map(|e| match e {
                    Yaml::String(s) => s.trim().to_uppercase(),
                    Yaml::Integer(i) => i.to_string(),
                    _ => String::new(),
                })
                .collect(),
            Some(Yaml::String(s)) => vec![s.trim().to_uppercase()],
            _ => Vec::new(),
        };
        out.push(Coupon { code, emails });
    }
    Ok(out)
}

/// A user as the jobs read one.
#[derive(Debug, Clone)]
pub struct User {
    pub id: i64,
    pub email: Option<String>,
    pub name: Option<String>,
}

/// `User.find_by(id:)`.
pub async fn find_user(db: &PgPool, id: i64) -> Result<Option<User>, Failure> {
    let row = sqlx::query("SELECT id, email, name FROM users WHERE id = $1 LIMIT 1")
        .bind(id)
        .fetch_optional(db)
        .await
        .map_err(Failure::pg)?;
    Ok(row.map(|r| User {
        id: r.get("id"),
        email: r.get("email"),
        name: r.get("name"),
    }))
}

/// `Date.current` (UTC, no `config.time_zone`), as `YYYY-MM-DD`.
pub fn today(now: SystemTime) -> String {
    let secs = unix(now);
    let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
    format!("{y:04}-{m:02}-{d:02}")
}

/// `n.days.ago.to_date` as `YYYY-MM-DD`.
pub fn days_ago_date(now: SystemTime, days: u64) -> String {
    today(now - Duration::from_secs(days * 86_400))
}

/// `Time.current.in_time_zone("Asia/Riyadh").all_day`: the Riyadh day's first and last
/// microsecond, in UTC.
pub fn riyadh_day(now: SystemTime) -> (SystemTime, SystemTime) {
    let local = unix(now) + RIYADH_OFFSET;
    let start = local.div_euclid(86_400) * 86_400 - RIYADH_OFFSET;
    let start = UNIX_EPOCH + Duration::from_secs(start.max(0) as u64);
    (start, start + Duration::from_micros(86_400_000_000 - 1))
}

fn unix(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

/// `Time.now.utc.iso8601(9)`.
pub fn iso8601_nanos(time: SystemTime) -> String {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = since.as_secs() as i64;
    let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
    let of_day = secs.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:09}Z",
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60,
        since.subsec_nanos()
    )
}

fn hex_id(bytes: usize) -> String {
    let mut raw = vec![0u8; bytes];
    getrandom::fill(&mut raw).expect("the system's random numbers");
    raw.iter().map(|b| format!("{b:02x}")).collect()
}

/// The ActiveJob payload (`Sidekiq::ActiveJob::Wrapper`) of `class.perform_later(*arguments)`,
/// or of `retry_job`/`set(wait:)` when `at` is given; `active_job` overrides keys of the
/// serialized job (a retry's `job_id`, `executions`, ...).
#[allow(clippy::too_many_arguments)] // ActiveJob's own fields, each set by a different caller
pub fn active_job_payload(
    class: &str,
    queue: &str,
    arguments: Vec<Value>,
    locale: &str,
    retry: bool,
    at: Option<SystemTime>,
    active_job: Option<&Map<String, Value>>,
    now: SystemTime,
) -> String {
    let millis = u64::try_from(
        now.duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX);
    let mut job = json!({
        "job_class": class,
        "job_id": uuid::Uuid::new_v4().hyphenated().to_string(),
        "provider_job_id": null,
        "queue_name": queue,
        "priority": null,
        "arguments": arguments,
        "executions": 0,
        "exception_executions": {},
        "locale": locale,
        "timezone": "UTC",
        "enqueued_at": iso8601_nanos(now),
        "scheduled_at": at.map(iso8601_nanos),
    });
    if let (Some(overrides), Some(target)) = (active_job, job.as_object_mut()) {
        for (k, v) in overrides {
            target.insert(k.clone(), v.clone());
        }
    }
    let mut item = Map::new();
    item.insert("retry".into(), Value::Bool(retry));
    item.insert("queue".into(), Value::from(queue));
    item.insert("wrapped".into(), Value::from(class));
    item.insert("args".into(), Value::Array(vec![job]));
    item.insert("class".into(), Value::from("Sidekiq::ActiveJob::Wrapper"));
    item.insert("jid".into(), Value::String(hex_id(12)));
    item.insert("created_at".into(), Value::from(millis));
    item.insert(
        "trace_propagation_headers".into(),
        Value::Object(Map::new()),
    );
    if at.is_none() {
        item.insert("enqueued_at".into(), Value::from(millis));
    }
    Value::Object(item).to_string()
}

/// The job being run: its ActiveJob hash (`args[0]`), for its locale and retries.
#[derive(Debug, Clone, Default)]
pub struct Running {
    pub jid: String,
    pub active_job: Map<String, Value>,
    pub retry: bool,
}

impl Running {
    pub fn from_payload(job: &Map<String, Value>) -> Self {
        let active_job = job
            .get("args")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        Self {
            jid: job
                .get("jid")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            active_job,
            retry: !matches!(job.get("retry"), Some(Value::Bool(false))),
        }
    }

    /// `I18n.locale` while the job runs: its own.
    pub fn locale(&self) -> &str {
        self.active_job
            .get("locale")
            .and_then(Value::as_str)
            .unwrap_or("en")
    }
}

impl Jobs {
    pub(super) fn apply(&self) -> Result<&Apply, String> {
        self.apply.as_ref().map_err(Clone::clone)
    }

    /// Why Rust cannot run this Seera Apply class now, or `Ok`.
    pub(super) fn apply_ready(&self, class: &str) -> Result<(), String> {
        self.apply()?;
        match class {
            "JobApplications::MatchJob" => self.ai.as_ref().map(|_| ()).map_err(Clone::clone),
            "JobApplications::PrepareJob" => {
                self.ai.as_ref().map_err(Clone::clone)?;
                self.fonts.as_ref().map(|_| ()).map_err(Clone::clone)
            }
            _ => Ok(()),
        }
    }

    /// `perform` of a Seera Apply class.
    pub(super) async fn apply_perform(
        &self,
        class: &str,
        arguments: &[Value],
        running: &Running,
    ) -> Result<Outcome, Failure> {
        let id = |args: &[Value]| match args {
            [Value::Number(n)] => n.as_i64(),
            _ => None,
        };
        match class {
            "JobApplications::FetchPostingsJob" if arguments.is_empty() => {
                self.fetch_postings(running).await
            }
            "JobApplications::DispatchJob" if arguments.is_empty() => self.dispatch(running).await,
            "JobApplications::MatchJob" if arguments.is_empty() => {
                self.match_job(None, running).await
            }
            "JobApplications::MatchJob" if matches!(arguments, [Value::Null]) => {
                self.match_job(None, running).await
            }
            "JobApplications::MatchJob" => match id(arguments) {
                Some(id) => self.match_job(Some(id), running).await,
                None => Ok(Outcome::Rails("a user id Rust does not read".into())),
            },
            "JobApplications::QueueJob" => match id(arguments) {
                Some(id) => self.queue_job(id, running).await,
                None => Ok(Outcome::Rails("a user id Rust does not read".into())),
            },
            "JobApplications::PrepareJob" => match id(arguments) {
                Some(id) => self.prepare_job(id, running).await,
                None => Ok(Outcome::Rails(
                    "an application id Rust does not read".into(),
                )),
            },
            "JobApplications::SendJob" => match id(arguments) {
                Some(id) => self.send_job(id, running).await,
                None => Ok(Outcome::Rails(
                    "an application id Rust does not read".into(),
                )),
            },
            _ => Ok(Outcome::Rails(format!(
                "{class} with arguments Rust does not read"
            ))),
        }
    }

    /// `Klass.perform_later(*arguments)` (or `set(wait:)` with `at`), routed as Rails' client
    /// middleware routes it.
    pub(super) async fn perform_later(
        &self,
        class: &str,
        queue: &str,
        arguments: Vec<Value>,
        running: &Running,
        retry: bool,
        at: Option<SystemTime>,
    ) -> Result<(), Failure> {
        let env = |name: &str| std::env::var(name).ok();
        let routed = routing::queue_for(class, queue, &env);
        let now = SystemTime::now();
        let payload = active_job_payload(
            class,
            queue,
            arguments,
            running.locale(),
            retry,
            at,
            None,
            now,
        );
        self.push(&routed, payload, at).await
    }

    /// Sidekiq's `atomic_push` of one payload: the queue, or the `schedule` set when `at` is given.
    pub(super) async fn push(
        &self,
        queue: &str,
        payload: String,
        at: Option<SystemTime>,
    ) -> Result<(), Failure> {
        let mut payload: Map<String, Value> = serde_json::from_str(&payload)
            .map_err(|e| Failure::new("JSON::ParserError", e.to_string()))?;
        payload.insert("queue".into(), Value::from(queue));
        let payload = Value::Object(payload).to_string();
        let mut con = self
            .redis
            .get_multiplexed_async_connection()
            .await
            .map_err(redis_failure)?;
        match at {
            Some(at) => {
                let score = at
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs_f64();
                redis::cmd("ZADD")
                    .arg("schedule")
                    .arg(score.to_string())
                    .arg(payload)
                    .query_async::<()>(&mut con)
                    .await
            }
            None => {
                redis::pipe()
                    .sadd("queues", queue)
                    .ignore()
                    .lpush(format!("queue:{queue}"), payload)
                    .ignore()
                    .query_async::<()>(&mut con)
                    .await
            }
        }
        .map_err(redis_failure)
    }

    /// `Sentry.capture_exception(error, tags: { pack: "job_applications", ... })`, where Sentry
    /// sends (as Rails' would).
    pub(super) fn report(&self, class: &str, failure: &Failure, tags: &[(&str, &str)]) {
        if let Ok(Some(reporter)) = &self.sentry {
            let mut map = Map::new();
            map.insert("pack".into(), Value::from("job_applications"));
            for (k, v) in tags {
                map.insert((*k).into(), Value::from(*v));
            }
            reporter.job_exception(
                &RubyError::new(&failure.class, failure.message.clone()),
                &map,
                &format!("Sidekiq/{class}"),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_are_as_ported() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        super::super::generation::unchanged(&root, SOURCES).unwrap();
    }

    #[test]
    fn days_in_riyadh() {
        // 2026-12-16 22:30 UTC is 2026-12-17 01:30 in Riyadh.
        let now = UNIX_EPOCH + Duration::from_secs(1_797_460_200);
        let (start, end) = riyadh_day(now);
        assert_eq!(
            crate::effects::pg::timestamp(start),
            "2026-12-16 21:00:00.000000"
        );
        assert_eq!(
            crate::effects::pg::timestamp(end),
            "2026-12-17 20:59:59.999999"
        );
        assert_eq!(today(now), "2026-12-16");
    }

    #[test]
    fn reads_unlimited_coupons() {
        let coupons = unlimited_coupons(
            "coupons:\n  ab:\n    unlimited: true\n    emails:\n      - x1\n  cd:\n    bonus_credits: 1\n",
        )
        .unwrap();
        assert_eq!(coupons.len(), 1);
        assert_eq!(coupons[0].code, "AB");
        assert_eq!(coupons[0].emails, vec!["X1".to_string()]);
    }

    #[test]
    fn builds_active_job_payloads() {
        let now = UNIX_EPOCH + Duration::from_secs(1_797_460_200);
        let payload: Value = serde_json::from_str(&active_job_payload(
            "JobApplications::SendJob",
            "apply_browser",
            vec![Value::from(7)],
            "ar",
            false,
            None,
            None,
            now,
        ))
        .unwrap();
        assert_eq!(payload["retry"], false);
        assert_eq!(payload["wrapped"], "JobApplications::SendJob");
        assert_eq!(payload["args"][0]["arguments"], json!([7]));
        assert_eq!(payload["args"][0]["locale"], "ar");
        assert_eq!(payload["enqueued_at"], 1_797_460_200_000u64);
    }
}
