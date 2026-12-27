//! ResumesController's writes on a résumé, for a signed-in user: `destroy`
//! (`DELETE /resumes/:id`, or a form's `POST` with `_method=delete`, as `button_to` sends it).
//!
//! Who Rust serves is who `units::writes` reads (session, user, locale, CSRF);
//! `track_event("resume_deleted")` goes through `effects::posthog`. `@resume.destroy` runs its `dependent:` callbacks: the five sections are
//! deleted (their models have no callbacks), LinkedIn and CV imports let go of the résumé
//! (`nullify`), then the row, in one transaction under its lock; AI translations and generated CVs
//! are deleted with the sections. Another user's résumé or none: Rails' 404 page, or
//! PublicExceptions' JSON.

use std::path::Path;
use std::sync::Arc;

use axum::http::Method;
use axum::response::Response;
use sqlx::PgPool;

use super::html::{self, Format, Site};
use super::writes::Write;
use super::{not_found, resume_show};
use crate::rails_session::PgUsers;

/// Kill switch: `RUST_ANYTHING_UNIT_RESUME_WRITES=original` leaves the résumé's writes to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_RESUME_WRITES";

/// The sections, AI translations and generated CVs `has_many ..., dependent: :destroy` deletes
/// (none of their models has a callback or a dependent of its own), in the model's order, then the
/// imports `dependent: :nullify` lets go of the résumé.
const DEPENDENTS: [&str; 9] = [
    "DELETE FROM \"work_experiences\" WHERE \"work_experiences\".\"resume_id\" = $1",
    "DELETE FROM \"skills\" WHERE \"skills\".\"resume_id\" = $1",
    "DELETE FROM \"educations\" WHERE \"educations\".\"resume_id\" = $1",
    "DELETE FROM \"certifications\" WHERE \"certifications\".\"resume_id\" = $1",
    "DELETE FROM \"languages\" WHERE \"languages\".\"resume_id\" = $1",
    "DELETE FROM \"ai_translations\" WHERE \"ai_translations\".\"resume_id\" = $1",
    "DELETE FROM \"cv_generations\" WHERE \"cv_generations\".\"resume_id\" = $1",
    "UPDATE \"linkedin_imports\" SET \"resume_id\" = NULL WHERE \"linkedin_imports\".\"resume_id\" = $1",
    "UPDATE \"cv_imports\" SET \"resume_id\" = NULL WHERE \"cv_imports\".\"resume_id\" = $1",
];

pub struct ResumeWrites {
    site: Arc<Site>,
    db: PgUsers,
    writer: PgPool,
    /// public/404.html, Rails' answer to `RecordNotFound`.
    not_found: html::NotFoundPages,
}

impl ResumeWrites {
    pub fn load(root: &Path, site: Arc<Site>, db: PgUsers, writer: PgPool) -> Result<Self, String> {
        let not_found = html::NotFoundPages::load(root)?;
        Ok(Self {
            site,
            db,
            writer,
            not_found,
        })
    }

    pub(super) fn site(&self) -> &Site {
        &self.site
    }

    pub(super) async fn answer(&self, mut write: Write, path: &str) -> Option<Response> {
        let (id, false) = resume_show::route(path)? else {
            return None;
        };
        if write.method != Method::DELETE || write.analytics.unknown() {
            return None;
        }
        let user = self
            .db
            .session_user(&write.user)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding the user: {why}"))
            .ok()??;
        write.visit.sign_in_as(user.id, &user.locale).await?;
        self.destroy(write, user.id, id).await
    }

    /// `destroy`: the résumé and its sections, then the redirect to the list or 204.
    async fn destroy(&self, write: Write, user_id: i64, id: i64) -> Option<Response> {
        let mut tx = self
            .writer
            .begin()
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .ok()?;
        let outcome = destroy_locked(&mut tx, user_id, id).await;
        let Write {
            mut visit,
            base_url,
            analytics,
            ..
        } = write;
        match outcome {
            Ok(Destroyed::Yes) => {}
            Ok(Destroyed::NotFound) => {
                let _ = tx.rollback().await;
                return Some(match visit.format {
                    Format::Json => not_found::exception(
                        axum::http::StatusCode::NOT_FOUND,
                        not_found::ExceptionFormat::Json,
                        false,
                        Some(visit.request_id()),
                        visit.started(),
                    ),
                    Format::Html | Format::Any => html::not_found(
                        self.not_found.page(&visit),
                        false,
                        Some(visit.request_id()),
                        visit.started(),
                    ),
                });
            }
            Err(why) => {
                eprintln!("front door: {SWITCH}: destroying résumé {id}: {why}");
                let _ = tx.rollback().await;
                return None;
            }
        }
        if let Err(why) = tx.commit().await {
            eprintln!("front door: {SWITCH}: destroying résumé {id}: {why}");
            return None;
        }
        analytics.track(
            user_id,
            "resume_deleted",
            serde_json::json!({ "resume_id": id }),
        );
        match visit.format {
            Format::Html | Format::Any => {
                let text = self
                    .site
                    .views
                    .text(visit.locale, "ux_i18n.resumes.deleted")
                    .ok()?;
                visit.set_flash("notice", text);
                visit.redirect(&self.site, &format!("{base_url}/resumes"))
            }
            Format::Json => visit.no_content(&self.site),
        }
    }
}

pub(super) enum Destroyed {
    Yes,
    NotFound,
}

pub(super) async fn destroy_locked(
    tx: &mut sqlx::PgConnection,
    user_id: i64,
    id: i64,
) -> Result<Destroyed, sqlx::Error> {
    let found = sqlx::query_scalar::<_, i64>(
        "SELECT \"resumes\".\"id\" FROM \"resumes\" WHERE \"resumes\".\"user_id\" = $1 \
         AND \"resumes\".\"id\" = $2 LIMIT 1 FOR UPDATE",
    )
    .bind(user_id)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    if found.is_none() {
        return Ok(Destroyed::NotFound);
    }
    for sql in DEPENDENTS {
        sqlx::query(sql).bind(id).execute(&mut *tx).await?;
    }
    sqlx::query("DELETE FROM \"resumes\" WHERE \"resumes\".\"id\" = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    Ok(Destroyed::Yes)
}
