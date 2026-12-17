//! `SendJob`, `BrowserSlot`, `Sender` (the claim under the profile lock and its holds, the PDPL
//! disclosure, the submitter, the outcome, `charge!` through `Billing::UsageGate.allow!`), and the
//! email submitter (`Submitters::Email`: the message built and sent through SES `SendRawEmail`).

use std::time::{Duration, SystemTime};

use serde_json::{Map, Value, json};
use sqlx::{PgConnection, Row};

use super::answers::Question;
use super::browser::{self, Ats, Form, Stop, Submitted};
use super::matching::{latest_complete, read_resume};
use super::prepare::{
    ApplicationRow, PostingRow, Set, UNFINISHED, find_application, find_application_in,
    find_posting, find_profile, lock_profile, transition, update_where,
};
use super::{
    Apply, BASE_JOB_APPLICATIONS, DAILY_SEND_LIMIT, JOB_APPLICATION_COST, Running, User, find_user,
    redis_failure, riyadh_day, text,
};
use crate::effects::pg::timestamp;
use crate::units::billing;
use crate::worker::jobs::Jobs;
use crate::worker::{Failure, Outcome};

const CLASS: &str = "JobApplications::SendJob";
const SLOT_KEY: &str = "seera_apply:browser";
const SLOT_TTL: u64 = 300;
const SLOT_RELEASE: &str = "if redis.call('get', KEYS[1]) == ARGV[1] then return redis.call('del', KEYS[1]) else return 0 end";
/// `Application::MAX_ATTEMPTS`.
const MAX_ATTEMPTS: i32 = 3;
/// `Disclosure::DATA_CATEGORIES`.
const DATA_CATEGORIES: &[&str] = &[
    "name",
    "email",
    "phone",
    "city",
    "linkedin_url",
    "cv",
    "nationality",
    "visa_status",
    "notice_period",
    "expected_salary",
    "form_answers",
];
const EML: &str = "message/rfc822";

/// Why a send stopped (`Sender#call`'s rescues).
enum SendStop {
    Retryable(String),
    Failed(Failure),
}

impl From<Failure> for SendStop {
    fn from(f: Failure) -> Self {
        Self::Failed(f)
    }
}

impl From<Stop> for SendStop {
    fn from(stop: Stop) -> Self {
        match stop {
            Stop::Retryable(m) => Self::Retryable(m),
            Stop::Failed(f) => Self::Failed(f),
        }
    }
}

/// A hold `hold_for` finds.
enum Hold {
    Busy,
    Named(&'static str),
}

impl Jobs {
    /// `SendJob#perform(application_id)`.
    pub(in crate::worker) async fn send_job(
        &self,
        id: i64,
        running: &Running,
    ) -> Result<Outcome, Failure> {
        let apply = match self.apply() {
            Ok(apply) => apply,
            Err(why) => return Ok(Outcome::Rails(why)),
        };
        let Some(application) = find_application(&self.db, id).await? else {
            return Ok(Outcome::Done);
        };
        if application.status != "queued" {
            return Ok(Outcome::Done);
        }
        let Some(user) = find_user(&self.db, application.user_id).await? else {
            return Ok(Outcome::Done);
        };
        if !apply.enabled_for(user.email.as_deref()) {
            return Ok(Outcome::Done);
        }
        if application.channel == "email"
            && let Err(why) = &self.ses
        {
            return Ok(Outcome::Rails(format!(
                "an email send without SES settings: {why}"
            )));
        }
        if application.channel != "browser" {
            self.sender(apply, id).await?;
            return Ok(Outcome::Done);
        }
        let Some(token) = self.acquire_slot().await? else {
            let at = SystemTime::now() + Duration::from_secs(60);
            self.perform_later(
                CLASS,
                "apply_browser",
                vec![Value::from(id)],
                running,
                false,
                Some(at),
            )
            .await?;
            return Ok(Outcome::Done);
        };
        let sent = self.sender(apply, id).await;
        self.release_slot(&token).await;
        sent?;
        Ok(Outcome::Done)
    }

    /// `BrowserSlot.acquire`: a token when the slot was free.
    async fn acquire_slot(&self) -> Result<Option<String>, Failure> {
        let mut raw = [0u8; 16];
        getrandom::fill(&mut raw).expect("the system's random numbers");
        let token: String = raw.iter().map(|b| format!("{b:02x}")).collect();
        let mut con = self
            .redis
            .get_multiplexed_async_connection()
            .await
            .map_err(redis_failure)?;
        let set: Option<String> = redis::cmd("SET")
            .arg(SLOT_KEY)
            .arg(&token)
            .arg("NX")
            .arg("EX")
            .arg(SLOT_TTL)
            .query_async(&mut con)
            .await
            .map_err(redis_failure)?;
        Ok((set.as_deref() == Some("OK")).then_some(token))
    }

    /// `BrowserSlot.release(token)`: the TTL frees it anyway when this fails.
    async fn release_slot(&self, token: &str) {
        let released = async {
            let mut con = self.redis.get_multiplexed_async_connection().await?;
            redis::cmd("EVAL")
                .arg(SLOT_RELEASE)
                .arg(1)
                .arg(SLOT_KEY)
                .arg(token)
                .query_async::<i64>(&mut con)
                .await
        };
        if let Err(e) = released.await {
            eprintln!("worker: [seera_apply] browser slot not released: RedisClient::Error ({e})");
        }
    }

    /// `Sender#call`.
    async fn sender(&self, apply: &Apply, id: i64) -> Result<(), Failure> {
        let mut disclosure = None;
        match self.send_claimed(apply, id, &mut disclosure).await {
            Ok(()) => Ok(()),
            Err(SendStop::Retryable(message)) => self.retry_or_fail(id, message, disclosure).await,
            Err(SendStop::Failed(failure)) => self.fail_after_error(id, failure, disclosure).await,
        }
    }

    async fn send_claimed(
        &self,
        apply: &Apply,
        id: i64,
        disclosure: &mut Option<i64>,
    ) -> Result<(), SendStop> {
        if !self.claim(apply, id).await? {
            return Ok(());
        }
        let application = find_application(&self.db, id).await?.ok_or_else(|| {
            Failure::new(
                "ActiveRecord::RecordNotFound",
                "Couldn't find JobApplications::Application",
            )
        })?;
        let posting = find_posting(&self.db, application.posting_id)
            .await?
            .ok_or_else(|| Failure::new("NoMethodError", "undefined method 'employer' for nil"))?;
        let submitter = match application.channel.as_str() {
            "browser" => Ats::from_name(&posting.ats).map(Some),
            "email" => Some(None),
            _ => None,
        };
        let recipient = recipient_for(&application, &posting);
        let Some(submitter) = submitter.filter(|_| !text::blank(&recipient)) else {
            return self
                .finish_fallback(id, "unsupported", None)
                .await
                .map_err(Into::into);
        };
        let cv = sqlx::query("SELECT data, filename FROM apply_documents WHERE application_id = $1 AND kind = 'cv_pdf' LIMIT 1")
            .bind(id)
            .fetch_optional(&self.db)
            .await
            .map_err(Failure::pg)?;
        let Some(cv) = cv else {
            return self
                .finish_fallback(id, "prepare_failed", None)
                .await
                .map_err(Into::into);
        };
        let cv_data: Vec<u8> = cv.get("data");
        let cv_name: String = cv.get("filename");
        *disclosure = Some(
            self.record_disclosure(&application, &posting, &recipient)
                .await?,
        );

        let result = match submitter {
            Some(ats) => {
                let questions = text::array(&application.questions)
                    .iter()
                    .filter_map(|q| q.as_object().map(Question::normalize))
                    .collect();
                let answers = match &application.answers {
                    Value::Object(map) => map.clone(),
                    _ => Map::new(),
                };
                let form = Form {
                    ats,
                    form_url: apply.board_url(&browser::form_url(ats, &posting.reference())),
                    questions,
                    answers,
                    cv_pdf: cv_data,
                    cv_document_name: cv_name,
                    dry_run: apply.dry_run,
                    chromium: apply.chromium.clone(),
                    board: apply.board.clone(),
                };
                browser::submit(&form, &self.db, id).await?
            }
            None => {
                self.email_submit(apply, &application, &posting, &cv_data)
                    .await?
            }
        };
        if result.sent {
            return self
                .finish_sent(apply, id, result, *disclosure)
                .await
                .map_err(Into::into);
        }
        let code = result
            .error_code()
            .filter(|c| !text::blank(c))
            .unwrap_or_else(|| "send_error".into());
        if super::prepare::fallback(&self.db, id, &code).await? {
            self.store_proof(id, &result).await;
        }
        mark_disclosure(&self.db, *disclosure, "fallback").await?;
        Ok(())
    }

    /// `claim!`: queued -> sending under the profile lock, or a hold set and the row left queued.
    async fn claim(&self, apply: &Apply, id: i64) -> Result<bool, Failure> {
        let Some(application) = find_application(&self.db, id).await? else {
            return Err(Failure::new(
                "ActiveRecord::RecordNotFound",
                "Couldn't find JobApplications::Application",
            ));
        };
        let Some(profile) = find_profile(&self.db, application.user_id).await? else {
            return Ok(false);
        };
        let mut tx = self.db.begin().await.map_err(Failure::pg)?;
        let profile = lock_profile(&mut tx, profile.id).await?.ok_or_else(|| {
            Failure::new(
                "ActiveRecord::RecordNotFound",
                "Couldn't find JobApplications::Profile",
            )
        })?;
        let application = find_application_in(&mut tx, id).await?.ok_or_else(|| {
            Failure::new(
                "ActiveRecord::RecordNotFound",
                "Couldn't find JobApplications::Application",
            )
        })?;
        let claimed = if application.status != "queued" {
            false
        } else if posting_closed(&mut tx, application.posting_id).await? {
            update_where(
                &mut tx,
                id,
                UNFINISHED,
                Some("failed_fallback"),
                &[
                    ("error_code", Set::Text(Some("closed".into()))),
                    ("hold", Set::Null),
                ],
                "",
            )
            .await?;
            false
        } else {
            match self
                .hold_for(&mut tx, apply, &profile, &application)
                .await?
            {
                Some(Hold::Busy) => false,
                Some(Hold::Named(hold)) => {
                    if application.hold.as_deref() != Some(hold) {
                        sqlx::query("UPDATE apply_applications SET hold = $2, updated_at = $3::timestamp WHERE id = $1")
                            .bind(id)
                            .bind(hold)
                            .bind(timestamp(SystemTime::now()))
                            .execute(&mut *tx)
                            .await
                            .map_err(Failure::pg)?;
                    }
                    false
                }
                None => {
                    update_where(
                        &mut tx,
                        id,
                        &["queued"],
                        Some("sending"),
                        &[
                            ("hold", Set::Null),
                            ("error_code", Set::Null),
                            ("claimed_at", Set::Time(SystemTime::now())),
                            ("submit_clicked_at", Set::Null),
                            ("attempts", Set::Int(application.attempts + 1)),
                        ],
                        "",
                    )
                    .await?
                }
            }
        };
        tx.commit().await.map_err(Failure::pg)?;
        Ok(claimed)
    }

    /// `hold_for(profile)`.
    async fn hold_for(
        &self,
        tx: &mut PgConnection,
        apply: &Apply,
        profile: &super::answers::Profile,
        application: &ApplicationRow,
    ) -> Result<Option<Hold>, Failure> {
        let consented =
            profile.consent_version.as_deref() == Some(super::CONSENT_VERSION) && profile.consented;
        if !consented {
            return Ok(Some(Hold::Named("paused")));
        }
        if !profile.sending() && !application.approved {
            return Ok(Some(Hold::Named("paused")));
        }
        let busy: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM apply_applications WHERE user_id = $1 AND status = 'sending')",
        )
        .bind(application.user_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(Failure::pg)?;
        if busy {
            return Ok(Some(Hold::Busy));
        }
        let (start, end) = riyadh_day(SystemTime::now());
        let sent_today: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM apply_applications WHERE user_id = $1 AND status IN ('sending', 'sent') \
             AND claimed_at BETWEEN $2::timestamp AND $3::timestamp",
        )
        .bind(application.user_id)
        .bind(timestamp(start))
        .bind(timestamp(end))
        .fetch_one(&mut *tx)
        .await
        .map_err(Failure::pg)?;
        if sent_today >= DAILY_SEND_LIMIT {
            return Ok(Some(Hold::Named("daily_cap")));
        }
        if !self.available(tx, apply, application.user_id).await? {
            return Ok(Some(Hold::Named("no_credits")));
        }
        Ok(None)
    }

    /// `Billing::UsageGate.available?(user, :job_application)`.
    async fn available(
        &self,
        tx: &mut PgConnection,
        apply: &Apply,
        user_id: i64,
    ) -> Result<bool, Failure> {
        let user = user_row(tx, user_id, false).await?;
        if apply.unlimited(user_id, user.email.as_deref()).await?
            || BASE_JOB_APPLICATIONS - user.job_applications_count > 0
        {
            return Ok(true);
        }
        if !apply.billing_enabled_for(user.email.as_deref()) {
            return Ok(false);
        }
        Ok(balance(tx, apply, user_id).await? >= JOB_APPLICATION_COST)
    }

    /// `Sender#charge!`: the charge of a sent row, once, under its row lock. `None` when there
    /// was nothing to charge.
    pub(in crate::worker) async fn charge(&self, id: i64) -> Result<Option<&'static str>, Failure> {
        let apply = self.apply().map_err(|e| Failure::new("RuntimeError", e))?;
        let mut tx = self.db.begin().await.map_err(Failure::pg)?;
        let row = sqlx::query("SELECT status, charge, user_id FROM apply_applications WHERE id = $1 LIMIT 1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(Failure::pg)?
            .ok_or_else(|| Failure::new("ActiveRecord::RecordNotFound", "Couldn't find JobApplications::Application"))?;
        let status: String = row.get("status");
        let charge: Option<String> = row.get("charge");
        let user_id: i64 = row.get("user_id");
        if status != "sent" || charge.is_some() {
            tx.commit().await.map_err(Failure::pg)?;
            return Ok(None);
        }
        let outcome = allow(&mut tx, apply, user_id, id).await?;
        let stored = if outcome == "blocked" {
            "uncollected"
        } else {
            outcome
        };
        sqlx::query(
            "UPDATE apply_applications SET charge = $2, updated_at = $3::timestamp WHERE id = $1",
        )
        .bind(id)
        .bind(stored)
        .bind(timestamp(SystemTime::now()))
        .execute(&mut *tx)
        .await
        .map_err(Failure::pg)?;
        tx.commit().await.map_err(Failure::pg)?;
        if outcome == "blocked"
            && let Ok(Some(reporter)) = &self.sentry
        {
            let mut tags = Map::new();
            tags.insert("pack".into(), Value::from("job_applications"));
            reporter.message(
                "warning",
                &format!("[seera_apply] sent application {id} could not be charged"),
                &tags,
                &Map::new(),
                &[],
                &format!("Sidekiq/{CLASS}"),
            );
        }
        Ok(Some(outcome))
    }

    /// `Disclosure.record!(application)`: the PDPL row, before anything is sent.
    async fn record_disclosure(
        &self,
        application: &ApplicationRow,
        posting: &PostingRow,
        recipient: &str,
    ) -> Result<i64, Failure> {
        let profile = find_profile(&self.db, application.user_id)
            .await?
            .ok_or_else(|| {
                Failure::new(
                    "ActiveRecord::RecordNotFound",
                    "Couldn't find JobApplications::Profile",
                )
            })?;
        let categories: Vec<String> = DATA_CATEGORIES
            .iter()
            .filter(|c| profile.expected_salary_sar.is_some() || **c != "expected_salary")
            .map(|c| c.to_string())
            .collect();
        let consent = profile
            .consent_version
            .clone()
            .unwrap_or_else(|| super::CONSENT_VERSION.into());
        let mut errors = Vec::new();
        if text::blank(&posting.employer) {
            errors.push("Employer name can't be blank");
        }
        if text::blank(&consent) {
            errors.push("Consent version can't be blank");
        }
        if !errors.is_empty() {
            return Err(Failure::new(
                "ActiveRecord::RecordInvalid",
                format!("Validation failed: {}", errors.join(", ")),
            ));
        }
        let now = timestamp(SystemTime::now());
        sqlx::query_scalar(
            "INSERT INTO apply_disclosures (user_id, application_id, employer_name, channel, recipient, \
             data_categories, consent_version, created_at, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8::timestamp, $8::timestamp) RETURNING id",
        )
        .bind(application.user_id)
        .bind(application.id)
        .bind(&posting.employer)
        .bind(&application.channel)
        .bind(recipient)
        .bind(categories)
        .bind(consent)
        .bind(now)
        .fetch_one(&self.db)
        .await
        .map_err(Failure::pg)
    }

    /// `finish_sent(result, disclosure)`.
    async fn finish_sent(
        &self,
        apply: &Apply,
        id: i64,
        result: Submitted,
        disclosure: Option<i64>,
    ) -> Result<(), Failure> {
        let _ = apply;
        let moved = transition(
            &self.db,
            id,
            &["sending"],
            "sent",
            &[
                ("sent_at", Set::Time(SystemTime::now())),
                (
                    "confirmation",
                    Set::Json(Value::Object(result.confirmation.clone())),
                ),
            ],
        )
        .await?;
        if moved {
            self.store_proof(id, &result).await;
        }
        mark_disclosure(&self.db, disclosure, "sent").await?;
        let status: Option<String> =
            sqlx::query_scalar("SELECT status FROM apply_applications WHERE id = $1")
                .bind(id)
                .fetch_optional(&self.db)
                .await
                .map_err(Failure::pg)?;
        if status.as_deref() == Some("sent") {
            self.charge(id).await?;
        }
        Ok(())
    }

    /// `store_proof(result)`: a proof that cannot be stored never undoes a send.
    async fn store_proof(&self, id: i64, result: &Submitted) {
        let Some(bytes) = result.proof.as_deref().filter(|b| !b.is_empty()) else {
            return;
        };
        let kind = result
            .proof_type
            .as_deref()
            .filter(|t| !text::blank(t))
            .unwrap_or("image/jpeg");
        let extension = if kind == EML { "eml" } else { "jpg" };
        let filename = format!("application-{id}-proof.{extension}");
        if let Err(e) =
            super::prepare::store_document(&self.db, id, "proof", bytes, kind, &filename).await
        {
            eprintln!(
                "worker: [seera_apply] proof not stored for application {id}: {}",
                e.message
            );
        }
    }

    async fn finish_fallback(
        &self,
        id: i64,
        code: &str,
        disclosure: Option<i64>,
    ) -> Result<(), Failure> {
        super::prepare::fallback(&self.db, id, code).await?;
        mark_disclosure(&self.db, disclosure, "fallback").await
    }

    /// `retry_or_fail(error, disclosure)`: before the click, queued again or failed once the
    /// attempts are used up.
    async fn retry_or_fail(
        &self,
        id: i64,
        message: String,
        disclosure: Option<i64>,
    ) -> Result<(), Failure> {
        let application = find_application(&self.db, id).await?.ok_or_else(|| {
            Failure::new(
                "ActiveRecord::RecordNotFound",
                "Couldn't find JobApplications::Application",
            )
        })?;
        if application.submit_clicked {
            return self
                .fail_after_error(
                    id,
                    Failure::new("JobApplications::Submitters::Retryable", message),
                    disclosure,
                )
                .await;
        }
        eprintln!("worker: [seera_apply] application {id} will retry: {message}");
        if application.attempts >= MAX_ATTEMPTS {
            super::prepare::fallback(&self.db, id, "timeout").await?;
            mark_disclosure(&self.db, disclosure, "fallback").await?;
        } else {
            transition(
                &self.db,
                id,
                &["sending"],
                "queued",
                &[("claimed_at", Set::Null)],
            )
            .await?;
            mark_disclosure(&self.db, disclosure, "retry").await?;
        }
        Ok(())
    }

    /// `fail_after_error(error, disclosure)`: after the click `unconfirmed`, before it
    /// `send_error`; never retried.
    async fn fail_after_error(
        &self,
        id: i64,
        failure: Failure,
        disclosure: Option<i64>,
    ) -> Result<(), Failure> {
        eprintln!(
            "worker: [seera_apply] send failed for application {id}: {}: {}",
            failure.class, failure.message
        );
        self.report(CLASS, &failure, &[]);
        let application = find_application(&self.db, id).await?.ok_or_else(|| {
            Failure::new(
                "ActiveRecord::RecordNotFound",
                "Couldn't find JobApplications::Application",
            )
        })?;
        let mut status = application.status.clone();
        if status == "sending" {
            let code = if application.submit_clicked {
                "unconfirmed"
            } else {
                "send_error"
            };
            if super::prepare::fallback(&self.db, id, code).await? {
                status = "failed_fallback".into();
            } else if let Some(now) = find_application(&self.db, id).await? {
                status = now.status;
            }
        }
        if status != "sent" {
            mark_disclosure(&self.db, disclosure, "error").await?;
        }
        Ok(())
    }

    /// `Submitters::Email#call`.
    async fn email_submit(
        &self,
        apply: &Apply,
        application: &ApplicationRow,
        posting: &PostingRow,
        cv: &[u8],
    ) -> Result<Submitted, SendStop> {
        let ses = self
            .ses
            .as_ref()
            .map_err(|e| Failure::new("KeyError", e.clone()))?;
        let user = find_user(&self.db, application.user_id)
            .await?
            .ok_or_else(|| Failure::new("NoMethodError", "undefined method 'email' for nil"))?;
        let apply_email = posting.apply_email.clone().unwrap_or_default();
        let user_email = user.email.clone().unwrap_or_default();
        if text::blank(&apply_email) || text::blank(&user_email) {
            return Ok(Submitted::fallback("unsupported"));
        }
        let profile = find_profile(&self.db, application.user_id)
            .await?
            .ok_or_else(|| {
                Failure::new(
                    "ActiveRecord::RecordNotFound",
                    "Couldn't find JobApplications::Profile",
                )
            })?;
        let name = self.sender_name(&user).await?;
        let letter = Letter {
            name: name.clone(),
            from: ses.source().to_string(),
            user_email: user_email.clone(),
            apply_email: apply_email.clone(),
            subject: format!("Application: {} – {name}", text::squish(&posting.title)),
            body: email_body(&EmailFields {
                name: &name,
                title: &text::squish(&posting.title),
                employer: &posting.employer,
                summary: text::strip(application.summary.as_deref().unwrap_or("")),
                notice_period: &label(profile.notice_period.as_deref(), NOTICE_LABELS),
                visa_status: &label(profile.visa_status.as_deref(), VISA_LABELS),
                salary: profile.expected_salary_sar,
                phone: profile.phone.as_deref().unwrap_or(""),
                linkedin_url: profile.linkedin_url.as_deref().unwrap_or(""),
                email: &user_email,
            }),
            cv_filename: email_cv_filename(&name),
            message_id: message_id(),
            date: SystemTime::now(),
        };
        let eml = letter.build(Some(cv), None);
        let proof = if eml.len() <= super::prepare::PROOF_MAX {
            eml.clone()
        } else {
            letter.build(None, Some(&letter.cv_filename))
        };
        if apply.dry_run {
            let mut result = Submitted::fallback("dry_run");
            result.proof = Some(proof);
            result.proof_type = Some(EML.into());
            return Ok(result);
        }
        let message_id = match ses.send_raw_email(&eml).await {
            Ok(id) => id,
            Err(f)
                if f.class.starts_with("Aws::SES::Errors::")
                    || f.class == "Seahorse::Client::NetworkingError" =>
            {
                return Err(SendStop::Retryable(format!(
                    "SES: {}: {}",
                    f.class, f.message
                )));
            }
            Err(f) => return Err(f.into()),
        };
        mark_submit_clicked(&self.db, application.id).await?;
        let mut confirmation = Map::new();
        confirmation.insert("message_id".into(), Value::from(message_id));
        confirmation.insert("url".into(), Value::Null);
        confirmation.insert(
            "text".into(),
            Value::from(format!("Emailed to {apply_email}")),
        );
        Ok(Submitted {
            sent: true,
            proof: Some(proof),
            proof_type: Some(EML.into()),
            confirmation,
        })
    }

    /// `name`: the account's name, else the newest finished résumé's, else the email's local part.
    async fn sender_name(&self, user: &User) -> Result<String, Failure> {
        let own = text::squish(user.name.as_deref().unwrap_or(""));
        if !text::blank(&own) {
            return Ok(own);
        }
        if let Some(resume_id) = latest_complete(&self.db, user.id).await? {
            let cv = read_resume(&self.db, user.id, resume_id)
                .await?
                .ok_or_else(|| {
                    Failure::new("ActiveRecord::RecordNotFound", "Couldn't find Resume")
                })?;
            let name = text::squish(&text::to_s(cv.get("complete_name").unwrap_or(&Value::Null)));
            if !text::blank(&name) {
                return Ok(name);
            }
        }
        let email = user.email.clone().unwrap_or_default();
        Ok(email.split('@').next().unwrap_or("").to_string())
    }
}

/// `UsageGate.allow!(user, :job_application, key: "job_application:<id>")` inside the caller's
/// transaction: `"credit"`, `"free"` or `"blocked"`.
async fn allow(
    tx: &mut PgConnection,
    apply: &Apply,
    user_id: i64,
    application_id: i64,
) -> Result<&'static str, Failure> {
    let request_key = format!("job_application:{application_id}");
    let ledger_key = format!("overage:job_application:{user_id}:{request_key}");
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM credit_ledger_entries WHERE idempotency_key = $1)",
    )
    .bind(&ledger_key)
    .fetch_one(&mut *tx)
    .await
    .map_err(Failure::pg)?;
    if exists {
        return Ok("credit");
    }
    // `usage_limits.consume!(:job_application)` under the user's row lock.
    let user = user_row(tx, user_id, true).await?;
    if apply.unlimited(user_id, user.email.as_deref()).await?
        || BASE_JOB_APPLICATIONS - user.job_applications_count > 0
    {
        sqlx::query("UPDATE users SET job_applications_count = COALESCE(job_applications_count, 0) + 1 WHERE id = $1")
            .bind(user_id)
            .execute(&mut *tx)
            .await
            .map_err(Failure::pg)?;
        return Ok("free");
    }
    if !apply.billing_enabled_for(user.email.as_deref()) {
        return Ok("blocked");
    }
    // `Credits.spend!`.
    ensure_signup_bonus(tx, apply, user_id).await?;
    let balance: i32 =
        sqlx::query_scalar("SELECT credit_balance FROM users WHERE id = $1 LIMIT 1 FOR UPDATE")
            .bind(user_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(Failure::pg)?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM credit_ledger_entries WHERE idempotency_key = $1)",
    )
    .bind(&ledger_key)
    .fetch_one(&mut *tx)
    .await
    .map_err(Failure::pg)?;
    if exists {
        return Ok("credit");
    }
    if balance < JOB_APPLICATION_COST {
        return Ok("blocked");
    }
    let metadata = json!({"kind": "job_application", "request_key": request_key}).to_string();
    billing::record(
        tx,
        user_id,
        -JOB_APPLICATION_COST,
        "overage_job_application",
        &ledger_key,
        &metadata,
        SystemTime::now(),
    )
    .await
    .map_err(Failure::pg)?;
    Ok("credit")
}

/// `Credits.ensure_signup_bonus!(user)`.
async fn ensure_signup_bonus(
    tx: &mut PgConnection,
    apply: &Apply,
    user_id: i64,
) -> Result<(), Failure> {
    if apply.signup_bonus <= 0 {
        return Ok(());
    }
    billing::record(
        tx,
        user_id,
        apply.signup_bonus,
        "signup_bonus",
        &format!("signup_bonus:{user_id}"),
        "{}",
        SystemTime::now(),
    )
    .await
    .map_err(Failure::pg)?;
    Ok(())
}

/// `Credits.balance(user)`: the signup bonus first.
async fn balance(tx: &mut PgConnection, apply: &Apply, user_id: i64) -> Result<i32, Failure> {
    ensure_signup_bonus(tx, apply, user_id).await?;
    sqlx::query_scalar("SELECT credit_balance FROM users WHERE id = $1 LIMIT 1")
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(Failure::pg)
}

struct UserRow {
    email: Option<String>,
    job_applications_count: i32,
}

async fn user_row(tx: &mut PgConnection, user_id: i64, lock: bool) -> Result<UserRow, Failure> {
    let sql = if lock {
        "SELECT email, job_applications_count FROM users WHERE id = $1 LIMIT 1 FOR UPDATE"
    } else {
        "SELECT email, job_applications_count FROM users WHERE id = $1 LIMIT 1"
    };
    let row = sqlx::query(sql)
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(Failure::pg)?
        .ok_or_else(|| Failure::new("ActiveRecord::RecordNotFound", "Couldn't find User"))?;
    Ok(UserRow {
        email: row.get("email"),
        job_applications_count: row.get("job_applications_count"),
    })
}

async fn posting_closed(tx: &mut PgConnection, posting_id: i64) -> Result<bool, Failure> {
    let closed: Option<bool> =
        sqlx::query_scalar("SELECT closed_at IS NOT NULL FROM apply_postings WHERE id = $1")
            .bind(posting_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(Failure::pg)?;
    closed.ok_or_else(|| Failure::new("NoMethodError", "undefined method 'closed_at' for nil"))
}

/// `Application#mark_submit_clicked!`: false when the row is no longer this send's.
pub async fn mark_submit_clicked(db: &sqlx::PgPool, id: i64) -> Result<bool, Failure> {
    let now = timestamp(SystemTime::now());
    let done = sqlx::query(
        "UPDATE apply_applications SET submit_clicked_at = $2::timestamp, updated_at = $2::timestamp \
         WHERE id = $1 AND status = 'sending' AND submit_clicked_at IS NULL",
    )
    .bind(id)
    .bind(now)
    .execute(db)
    .await
    .map_err(Failure::pg)?;
    Ok(done.rows_affected() == 1)
}

/// `disclosure.mark!(outcome)`.
async fn mark_disclosure(
    db: &sqlx::PgPool,
    disclosure: Option<i64>,
    outcome: &str,
) -> Result<(), Failure> {
    let Some(id) = disclosure else { return Ok(()) };
    sqlx::query(
        "UPDATE apply_disclosures SET outcome = $2, updated_at = $3::timestamp WHERE id = $1",
    )
    .bind(id)
    .bind(outcome)
    .bind(timestamp(SystemTime::now()))
    .execute(db)
    .await
    .map_err(Failure::pg)?;
    Ok(())
}

/// `Disclosure.recipient_for(application)`: the address for an email, else the form's host.
fn recipient_for(application: &ApplicationRow, posting: &PostingRow) -> String {
    if application.channel == "email" {
        return posting.apply_email.clone().unwrap_or_default();
    }
    match text::uri_host(&posting.apply_url) {
        Ok(Some(host)) if !text::blank(&host) => host,
        _ => posting.apply_url.clone(),
    }
}

const NOTICE_LABELS: &[(&str, &str)] = &[
    ("immediate", "Immediate"),
    ("two_weeks", "Two weeks"),
    ("one_month", "One month"),
    ("two_months", "Two months"),
    ("three_months", "Three months"),
];
const VISA_LABELS: &[(&str, &str)] = &[
    ("saudi_citizen", "Saudi citizen"),
    ("gcc_citizen", "GCC citizen"),
    ("iqama_transferable", "Iqama holder, transferable"),
    ("iqama_not_transferable", "Iqama holder, not transferable"),
    ("needs_sponsorship", "Needs visa sponsorship"),
];

/// `LABELS.fetch(value, value.to_s.humanize)`.
fn label(value: Option<&str>, labels: &[(&str, &str)]) -> String {
    let value = value.unwrap_or("");
    if let Some((_, l)) = labels.iter().find(|(k, _)| *k == value) {
        return (*l).to_string();
    }
    let spaced = value.strip_suffix("_id").unwrap_or(value).replace('_', " ");
    let spaced = spaced.trim_start_matches(' ');
    let mut chars = spaced.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + &chars.as_str().to_lowercase(),
        None => String::new(),
    }
}

struct EmailFields<'a> {
    name: &'a str,
    title: &'a str,
    employer: &'a str,
    summary: &'a str,
    notice_period: &'a str,
    visa_status: &'a str,
    salary: Option<i32>,
    phone: &'a str,
    linkedin_url: &'a str,
    email: &'a str,
}

/// job_applications/emails/application.text.erb, as Erubi renders it (tag-only lines trimmed).
fn email_body(f: &EmailFields<'_>) -> String {
    let mut out = format!(
        "Dear {} hiring team,\n\nI would like to apply for the {} role. My CV is attached.\n",
        f.employer, f.title
    );
    if !text::blank(f.summary) {
        out.push_str(&format!("\n{}\n", f.summary));
    }
    out.push_str(&format!(
        "\nNotice period: {}\nWork status: {}\n",
        f.notice_period, f.visa_status
    ));
    if let Some(salary) = f.salary {
        out.push_str(&format!(
            "Expected salary: SAR {} per month\n",
            billing::delimit(i64::from(salary))
        ));
    }
    out.push_str(&format!(
        "Phone: {}\nLinkedIn: {}\nEmail: {}\n\nKind regards,\n{}\n\n--\nSent by Seera (cvcrft.com) at {}'s request. Reply to this email to reach {} directly.\n",
        f.phone, f.linkedin_url, f.email, f.name, f.name, f.name
    ));
    out
}

/// `cv_filename`: `<name parameterized with "_", case kept>_CV.pdf`, or `cv_CV.pdf`.
fn email_cv_filename(name: &str) -> String {
    let base = text::parameterize(name);
    let base = if base.is_empty() {
        "cv".to_string()
    } else {
        base
    };
    format!("{base}_CV.pdf")
}

/// `<random@host.mail>` as the Mail gem makes a Message-ID.
fn message_id() -> String {
    let mut raw = [0u8; 12];
    getrandom::fill(&mut raw).expect("the system's random numbers");
    let tag: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "localhost".into());
    format!("<{tag}@{host}.mail>")
}

/// The email `Submitters::Email#build` makes.
struct Letter {
    name: String,
    from: String,
    user_email: String,
    apply_email: String,
    subject: String,
    body: String,
    cv_filename: String,
    message_id: String,
    date: SystemTime,
}

impl Letter {
    /// The message as `mail.to_s` writes it (CRLF lines): the text part and the CV, or without
    /// the CV and with `X-Seera-Attachment-Omitted` when that is given.
    fn build(&self, cv: Option<&[u8]>, omitted: Option<&str>) -> Vec<u8> {
        let mut head = vec![
            format!("Date: {}", rfc2822(self.date)),
            format!(
                "From: {}",
                from_header(&self.from, &format!("{} via Seera", self.name))
            ),
            format!("Reply-To: {}", self.user_email),
            format!("To: {}", self.apply_email),
            format!("Cc: {}", self.user_email),
            format!("Message-ID: {}", self.message_id),
            format!("Subject: {}", encode_word(&self.subject)),
            "Mime-Version: 1.0".to_string(),
        ];
        if let Some(name) = omitted {
            head.push(format!("X-Seera-Attachment-Omitted: {}", encode_word(name)));
        }
        let (encoding, text_body) = body_encoding(&self.body);
        let mut out = String::new();
        match cv {
            Some(cv) => {
                let boundary = format!("--==_mimepart_{}", &self.message_id[1..13]);
                head.push(format!(
                    "Content-Type: multipart/mixed; boundary=\"{boundary}\"; charset=UTF-8"
                ));
                head.push("Content-Transfer-Encoding: 7bit".into());
                out.push_str(&head.join("\r\n"));
                out.push_str("\r\n\r\n");
                out.push_str(&format!("--{boundary}\r\n"));
                out.push_str("Content-Type: text/plain; charset=UTF-8\r\n");
                out.push_str(&format!("Content-Transfer-Encoding: {encoding}\r\n\r\n"));
                out.push_str(&text_body);
                out.push_str(&format!("\r\n--{boundary}\r\n"));
                let filename = encode_word(&self.cv_filename);
                out.push_str(&format!(
                    "Content-Type: application/pdf; filename={filename}\r\n"
                ));
                out.push_str("Content-Transfer-Encoding: base64\r\n");
                out.push_str(&format!(
                    "Content-Disposition: attachment; filename={filename}\r\n\r\n"
                ));
                out.push_str(&base64_lines(cv));
                out.push_str(&format!("--{boundary}--\r\n"));
            }
            None => {
                head.push("Content-Type: text/plain; charset=UTF-8".into());
                head.push(format!("Content-Transfer-Encoding: {encoding}"));
                out.push_str(&head.join("\r\n"));
                out.push_str("\r\n\r\n");
                out.push_str(&text_body);
            }
        }
        out.into_bytes()
    }
}

/// The text part: 7bit when it is ASCII, else base64.
fn body_encoding(body: &str) -> (&'static str, String) {
    let crlf = body.replace("\r\n", "\n").replace('\n', "\r\n");
    if crlf.is_ascii() {
        ("7bit", crlf)
    } else {
        ("base64", base64_lines(crlf.as_bytes()))
    }
}

fn base64_lines(data: &[u8]) -> String {
    use base64::Engine as _;
    let encoded = base64::engine::general_purpose::STANDARD.encode(data);
    let mut out = String::with_capacity(encoded.len() + encoded.len() / 38 + 2);
    for chunk in encoded.as_bytes().chunks(76) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        out.push_str("\r\n");
    }
    out
}

/// RFC 2047 `=?UTF-8?B?...?=` for a header value with characters outside ASCII.
fn encode_word(value: &str) -> String {
    use base64::Engine as _;
    if value.is_ascii() {
        return value.to_string();
    }
    format!(
        "=?UTF-8?B?{}?=",
        base64::engine::general_purpose::STANDARD.encode(value.as_bytes())
    )
}

/// `Mail::Address#format` with the display name.
fn from_header(sender: &str, display: &str) -> String {
    let address = match (sender.find('<'), sender.rfind('>')) {
        (Some(open), Some(close)) if open < close => sender[open + 1..close].trim().to_string(),
        _ => sender.trim().to_string(),
    };
    let display = if !display.is_ascii() {
        encode_word(display)
    } else if display.chars().any(|c| "()<>[]:;@\\,.\"".contains(c)) {
        format!("\"{}\"", display.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        display.to_string()
    };
    format!("{display} <{address}>")
}

/// `Date: Wed, 17 Dec 2026 10:00:00 +0000`.
fn rfc2822(time: SystemTime) -> String {
    let secs = time
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let days = secs.div_euclid(86_400);
    let (y, m, d) = crate::headers::civil_from_days(days);
    let weekday = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"][days.rem_euclid(7) as usize];
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ][(m as usize).saturating_sub(1).min(11)];
    let of_day = secs.rem_euclid(86_400);
    format!(
        "{weekday}, {d:02} {month} {y} {:02}:{:02}:{:02} +0000",
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields<'a>(summary: &'a str, salary: Option<i32>) -> EmailFields<'a> {
        EmailFields {
            name: "Sara Ali",
            title: "Product Manager",
            employer: "Acme",
            summary,
            notice_period: "One month",
            visa_status: "Saudi citizen",
            salary,
            phone: "+966500000000",
            linkedin_url: "https://www.linkedin.com/in/sara",
            email: "sara@example.com",
        }
    }

    #[test]
    fn writes_the_email_as_the_template() {
        let body = email_body(&fields("Ten years of product work.", Some(25_000)));
        assert_eq!(
            body,
            "Dear Acme hiring team,\n\nI would like to apply for the Product Manager role. My CV is attached.\n\nTen years of product work.\n\nNotice period: One month\nWork status: Saudi citizen\nExpected salary: SAR 25,000 per month\nPhone: +966500000000\nLinkedIn: https://www.linkedin.com/in/sara\nEmail: sara@example.com\n\nKind regards,\nSara Ali\n\n--\nSent by Seera (cvcrft.com) at Sara Ali's request. Reply to this email to reach Sara Ali directly.\n"
        );
        let short = email_body(&fields("", None));
        assert!(
            short.contains(
                "attached.\n\nNotice period: One month\nWork status: Saudi citizen\nPhone:"
            )
        );
    }

    #[test]
    fn names_things_as_rails() {
        assert_eq!(email_cv_filename("Sara Ali"), "Sara_Ali_CV.pdf");
        assert_eq!(email_cv_filename("سارة"), "cv_CV.pdf");
        assert_eq!(label(Some("one_month"), NOTICE_LABELS), "One month");
        assert_eq!(label(Some("six_weeks"), NOTICE_LABELS), "Six weeks");
        assert_eq!(
            from_header("Seera <no-reply@cvcrft.com>", "Sara via Seera"),
            "Sara via Seera <no-reply@cvcrft.com>"
        );
        assert_eq!(
            from_header("no-reply@cvcrft.com", "S. Ali via Seera"),
            "\"S. Ali via Seera\" <no-reply@cvcrft.com>"
        );
        assert_eq!(
            rfc2822(SystemTime::UNIX_EPOCH + Duration::from_secs(1_797_460_200)),
            "Wed, 16 Dec 2026 22:30:00 +0000"
        );
    }

    #[test]
    fn builds_the_message() {
        let letter = Letter {
            name: "Sara Ali".into(),
            from: "no-reply@cvcrft.com".into(),
            user_email: "sara@example.com".into(),
            apply_email: "jobs@acme.test".into(),
            subject: "Application: PM – Sara Ali".into(),
            body: "Hello\n".into(),
            cv_filename: "Sara_Ali_CV.pdf".into(),
            message_id: "<0123456789abcdef@host.mail>".into(),
            date: SystemTime::UNIX_EPOCH,
        };
        let full = String::from_utf8(letter.build(Some(b"%PDF-1.4"), None)).unwrap();
        assert!(full.contains("Subject: =?UTF-8?B?"));
        assert!(full.contains("Content-Disposition: attachment; filename=Sara_Ali_CV.pdf"));
        assert!(full.contains("JVBERi0xLjQ="));
        let bare = String::from_utf8(letter.build(None, Some("Sara_Ali_CV.pdf"))).unwrap();
        assert!(bare.contains("X-Seera-Attachment-Omitted: Sara_Ali_CV.pdf"));
        assert!(!bare.contains("JVBERi0xLjQ="));
    }
}
