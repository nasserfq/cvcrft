//! `JobApplications::QueueJob#perform(user_id)` and `DispatchJob#perform`, with `Channel.for`.
//!
//! - Queue: an enabled user whose profile is `sending?`; their shown matches (score 8 and up on
//!   open postings) without an application, best first; browser and email channels before manual;
//!   within `DAILY_PACK_LIMIT` less the rows still preparing; `insert_all` of `preparing` rows
//!   (unique per user and posting), then `PrepareJob.perform_later` for each inserted id.
//! - Dispatch: dark unless `enabled_anywhere?`; per user without a `sending` row, their oldest
//!   queued row (approved first), and `SendJob.perform_later` for enabled users.

use std::time::SystemTime;

use serde_json::Value;
use sqlx::Row;

use super::matching::{Counter, remaining};
use super::{
    APPLY_MIN_SCORE, CONSENT_VERSION, DAILY_PACK_LIMIT, MIN_SCORE, Running, SUBMITTERS, find_user,
    text,
};
use crate::effects::pg::timestamp;
use crate::worker::jobs::Jobs;
use crate::worker::{Failure, Outcome};

/// `Channel.for(posting)`.
pub fn channel(ats: &str, apply_email: Option<&str>) -> &'static str {
    if SUBMITTERS.contains(&ats) {
        "browser"
    } else if text::present(apply_email).is_some() {
        "email"
    } else {
        "manual"
    }
}

impl Jobs {
    /// `QueueJob#perform(user_id)`.
    pub(in crate::worker) async fn queue_job(
        &self,
        user_id: i64,
        running: &Running,
    ) -> Result<Outcome, Failure> {
        let apply = self.apply().map_err(|e| Failure::new("RuntimeError", e))?;
        let Some(user) = find_user(&self.db, user_id).await? else {
            return Ok(Outcome::Done);
        };
        if !apply.enabled_for(user.email.as_deref()) {
            return Ok(Outcome::Done);
        }
        let profile = sqlx::query(
            "SELECT state, consent_version, consented_at IS NOT NULL AS consented \
             FROM apply_profiles WHERE user_id = $1 LIMIT 1",
        )
        .bind(user.id)
        .fetch_optional(&self.db)
        .await
        .map_err(Failure::pg)?;
        let sending = profile.is_some_and(|p| {
            p.get::<String, _>("state") == "on"
                && p.get::<Option<String>, _>("consent_version").as_deref() == Some(CONSENT_VERSION)
                && p.get::<bool, _>("consented")
        });
        if !sending {
            return Ok(Outcome::Done);
        }
        let candidates = sqlx::query(
            "SELECT m.posting_id, e.ats, p.apply_email FROM apply_matches m \
             INNER JOIN apply_postings p ON p.id = m.posting_id \
             LEFT JOIN apply_employers e ON e.id = p.employer_id \
             WHERE m.score >= $2 AND p.closed_at IS NULL AND m.user_id = $1 AND m.score >= $3 \
             AND m.posting_id NOT IN (SELECT posting_id FROM apply_applications WHERE user_id = $1) \
             ORDER BY m.score DESC, m.id ASC",
        )
        .bind(user.id)
        .bind(MIN_SCORE)
        .bind(APPLY_MIN_SCORE)
        .fetch_all(&self.db)
        .await
        .map_err(Failure::pg)?;
        if candidates.is_empty() {
            return Ok(Outcome::Done);
        }
        let mut rows: Vec<(i64, &'static str)> = candidates
            .iter()
            .map(|r| {
                let ats: Option<String> = r.get("ats");
                let email: Option<String> = r.get("apply_email");
                (
                    r.get("posting_id"),
                    channel(ats.as_deref().unwrap_or(""), email.as_deref()),
                )
            })
            .collect();
        // `sort_by.with_index { [manual ? 1 : 0, index] }`: stable.
        rows.sort_by_key(|(_, c)| (*c == "manual") as u8);
        let preparing: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM apply_applications WHERE user_id = $1 AND status = 'preparing'",
        )
        .bind(user.id)
        .fetch_one(&self.db)
        .await
        .map_err(Failure::pg)?;
        let left = i64::from(remaining(&self.db, user.id, Counter::Packs, DAILY_PACK_LIMIT).await?);
        let taken = (left - preparing).min(rows.len() as i64);
        if taken <= 0 {
            return Ok(Outcome::Done);
        }
        let now = timestamp(SystemTime::now());
        let mut tx = self.db.begin().await.map_err(Failure::pg)?;
        let mut ids = Vec::new();
        for (posting_id, channel) in rows.iter().take(taken as usize) {
            let id: Option<i64> = sqlx::query_scalar(
                "INSERT INTO apply_applications (user_id, posting_id, status, channel, created_at, updated_at) \
                 VALUES ($1, $2, 'preparing', $3, $4::timestamp, $4::timestamp) \
                 ON CONFLICT (user_id, posting_id) DO NOTHING RETURNING id",
            )
            .bind(user.id)
            .bind(posting_id)
            .bind(channel)
            .bind(&now)
            .fetch_optional(&mut *tx)
            .await
            .map_err(Failure::pg)?;
            ids.extend(id);
        }
        tx.commit().await.map_err(Failure::pg)?;
        for id in ids {
            self.perform_later(
                "JobApplications::PrepareJob",
                "default",
                vec![Value::from(id)],
                running,
                true,
                None,
            )
            .await?;
        }
        Ok(Outcome::Done)
    }

    /// `DispatchJob#perform`.
    pub(in crate::worker) async fn dispatch(&self, running: &Running) -> Result<Outcome, Failure> {
        let apply = self.apply().map_err(|e| Failure::new("RuntimeError", e))?;
        if !apply.enabled_anywhere() {
            return Ok(Outcome::Done);
        }
        let rows = sqlx::query(
            "SELECT DISTINCT ON (user_id) id, user_id FROM apply_applications \
             WHERE status = 'queued' AND user_id NOT IN \
             (SELECT user_id FROM apply_applications WHERE status = 'sending') \
             ORDER BY user_id, approved_at IS NULL, approved_at, created_at, id",
        )
        .fetch_all(&self.db)
        .await
        .map_err(Failure::pg)?;
        for row in rows {
            let id: i64 = row.get("id");
            let user = find_user(&self.db, row.get("user_id")).await?;
            if user.is_some_and(|u| apply.enabled_for(u.email.as_deref())) {
                self.perform_later(
                    "JobApplications::SendJob",
                    "apply_browser",
                    vec![Value::from(id)],
                    running,
                    false,
                    None,
                )
                .await?;
            }
        }
        Ok(Outcome::Done)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_channels() {
        assert_eq!(channel("greenhouse", None), "browser");
        assert_eq!(channel("ashby", Some("a@b.co")), "browser");
        assert_eq!(channel("lever", Some("jobs@acme.com")), "email");
        assert_eq!(channel("workable", Some(" ")), "manual");
    }
}
