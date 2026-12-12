//! ResumesController's writes on a résumé, for a signed-in user: `destroy`
//! (`DELETE /resumes/:id`, or a form's `POST` with `_method=delete`, as `button_to` sends it).
//!
//! Who Rust serves is who `units::writes` reads (session, user, locale, CSRF), and only when
//! `track_event` sends nothing (no `analytics_consent=granted` cookie: with it Rails sends the
//! event to PostHog). `@resume.destroy` runs its `dependent:` callbacks: the five sections are
//! deleted (their models have no callbacks), LinkedIn and CV imports let go of the résumé
//! (`nullify`), then the row, in one transaction under its lock. A résumé with AI translations or
//! generated CVs (models with callbacks of their own) goes to Rails. Another user's résumé or none:
//! Rails' 404 page for HTML; JSON goes to Rails.

use std::path::Path;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use sqlx::PgPool;

use super::html::{self, Accepts, Format, Site};
use super::resume_show;
use super::writes::{self, Csrf, Write};
use crate::original::{self, Original};
use crate::rails_session::PgUsers;

/// Kill switch: `RUST_ANYTHING_UNIT_RESUME_WRITES=original` leaves the résumé's writes to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_RESUME_WRITES";

/// The sections `has_many ..., dependent: :destroy` deletes, in the model's order, then the
/// imports `dependent: :nullify` lets go of the résumé.
const DEPENDENTS: [&str; 7] = [
    "DELETE FROM \"work_experiences\" WHERE \"work_experiences\".\"resume_id\" = $1",
    "DELETE FROM \"skills\" WHERE \"skills\".\"resume_id\" = $1",
    "DELETE FROM \"educations\" WHERE \"educations\".\"resume_id\" = $1",
    "DELETE FROM \"certifications\" WHERE \"certifications\".\"resume_id\" = $1",
    "DELETE FROM \"languages\" WHERE \"languages\".\"resume_id\" = $1",
    "UPDATE \"linkedin_imports\" SET \"resume_id\" = NULL WHERE \"linkedin_imports\".\"resume_id\" = $1",
    "UPDATE \"cv_imports\" SET \"resume_id\" = NULL WHERE \"cv_imports\".\"resume_id\" = $1",
];

pub struct ResumeWrites {
    site: Arc<Site>,
    db: PgUsers,
    writer: PgPool,
    /// public/404.html, Rails' answer to `RecordNotFound`.
    not_found: Bytes,
}

impl ResumeWrites {
    pub fn load(root: &Path, site: Arc<Site>, db: PgUsers, writer: PgPool) -> Result<Self, String> {
        let path = root.join("public/404.html");
        let not_found = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Self {
            site,
            db,
            writer,
            not_found: Bytes::from(not_found),
        })
    }

    async fn answer(&self, mut write: Write, path: &str) -> Option<Response> {
        let (id, false) = resume_show::route(path)? else {
            return None;
        };
        if write.method != Method::DELETE || write.analytics_consent {
            return None;
        }
        let user = self
            .db
            .session_user(&write.user)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding the user: {why}"))
            .ok()??;
        write.visit.sign_in(&user.locale)?;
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
            ..
        } = write;
        match outcome {
            Ok(Destroyed::Yes) => {}
            Ok(Destroyed::NotFound) => {
                let _ = tx.rollback().await;
                return (visit.format == Format::Html).then(|| {
                    html::not_found(
                        &self.not_found,
                        false,
                        Some(visit.request_id()),
                        visit.started(),
                    )
                });
            }
            Ok(Destroyed::Rails) => {
                let _ = tx.rollback().await;
                return None;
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
        match visit.format {
            Format::Html => {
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

enum Destroyed {
    Yes,
    NotFound,
    /// Something only Rails' callbacks handle: roll back and let Rails answer.
    Rails,
}

async fn destroy_locked(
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
    let others = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM \"ai_translations\" WHERE \"resume_id\" = $1) \
         OR EXISTS (SELECT 1 FROM \"cv_generations\" WHERE \"resume_id\" = $1)",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if others {
        return Ok(Destroyed::Rails);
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

pub async fn serve(
    writes: Arc<ResumeWrites>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let path = req.uri().path().to_string();
    let (write, sent) = match writes::read(
        req,
        writes.site.keys(),
        Accepts::HtmlOrJson,
        Csrf::SkippedForJson,
    )
    .await
    {
        Ok(read) => read,
        Err(why) => return (StatusCode::PAYLOAD_TOO_LARGE, why).into_response(),
    };
    if let Some(write) = write
        && let Some(response) = writes.answer(write, &path).await
    {
        return response;
    }
    original::proxy(State(original), sent.into_request()).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The model's `dependent:` associations, in order, are the ones `destroy_locked` deletes or
    /// lets go of, or sends to Rails: a new one must be ported (or sent to Rails) before it ships.
    #[test]
    fn dependents_follow_the_model() {
        let model = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../packs/resume_builder/app/models/resume.rb"),
        )
        .expect("the Resume model");
        let declared: Vec<String> = model
            .lines()
            .filter_map(|line| {
                let rest = line.trim().strip_prefix("has_many :")?;
                let (table, options) = rest.split_once(',').unwrap_or((rest, ""));
                options
                    .contains("dependent:")
                    .then(|| format!("{table} {}", options.trim()))
            })
            .collect();
        let ported: Vec<String> = DEPENDENTS
            .iter()
            .map(|sql| {
                let table = sql.split('"').nth(1).expect("a table");
                let how = if sql.starts_with("DELETE") {
                    "dependent: :destroy"
                } else {
                    "dependent: :nullify"
                };
                format!("{table} {how}")
            })
            .collect();
        let mut expected = ported[..5].to_vec();
        expected.push("ai_translations dependent: :destroy".into());
        expected.push("cv_generations dependent: :destroy".into());
        expected.extend_from_slice(&ported[5..]);
        assert_eq!(declared, expected);
    }
}
