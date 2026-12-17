//! Administrate's `create`, `update` and `destroy` for every resource (`RUST_ANYTHING_UNIT_ADMIN_WRITES`),
//! as `crud` describes them: the form's POST (`_method=patch` or `delete` for an existing record,
//! as `form_with` and `button_to` send them), checked as Rails checks it: the CSRF token first
//! (`protect_from_forgery with: :exception`, declared before the Basic auth), then the
//! credentials. A request Rails would refuse for its token goes to Rails, which answers 422.

use std::sync::Arc;
use std::time::Instant;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::response::Response;
use serde_json::{Map, Value as Json};

use super::crud::{self, Cast, Decline, Lookups, Model, Resource};
use super::{Admin, html};
use crate::original::{self, Original};
use crate::rails_session;
use crate::units::html::Visit;
use crate::units::writes::{self, Stamp};

pub async fn serve(
    admin: Arc<Admin>,
    resource: &'static Resource,
    id: Option<i64>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let started = Instant::now();
    // A flash left from an earlier redirect would show on a re-rendered form: Rails has it.
    let visit = Visit::read_admin_write(&req, admin.site.keys())
        .and_then(|(visit, old)| old.is_empty().then_some(visit));
    let base_url = html::base_url(req.headers());
    let (parts, body) = req.into_parts();
    let Ok(body) = axum::body::to_bytes(body, writes::MAX_BODY).await else {
        eprintln!("front door: admin: request body too large or unreadable");
        let mut response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::PAYLOAD_TOO_LARGE;
        return response;
    };
    let rebuilt = |parts, body| Request::from_parts(parts, Body::from(body));
    let read = match (visit, base_url) {
        (Some(visit), Some(base_url)) => read(&parts, &body, visit, base_url, id),
        _ => None,
    };
    let Some(write) = read else {
        return original::fallback("admin", "declined", State(original), rebuilt(parts, body))
            .await;
    };
    // The credentials, after the token (the callbacks' order). Rails' 401 here also writes the
    // session back (the CSRF check loaded it): Rails answers it.
    let probe = Request::from_parts(clone_parts(&parts), Body::empty());
    if !matches!(admin.check_auth(&probe, started), Some(Ok(()))) {
        return original::fallback("admin", "declined", State(original), rebuilt(parts, body))
            .await;
    }
    let answer = match (write.method.clone(), id) {
        (Method::POST, None) => admin.create(resource, write).await,
        (Method::PATCH | Method::PUT, Some(id)) => admin.update(resource, id, write).await,
        (Method::DELETE, Some(id)) => admin.destroy(resource, id, write).await,
        _ => Err(Decline("method")),
    };
    match answer {
        Ok(response) => response,
        Err(Decline(why)) => {
            eprintln!("front door: admin write declined: {why}");
            original::fallback("admin", "declined", State(original), rebuilt(parts, body)).await
        }
    }
}

pub(super) fn clone_parts(parts: &axum::http::request::Parts) -> axum::http::request::Parts {
    let mut req = Request::new(());
    *req.method_mut() = parts.method.clone();
    *req.uri_mut() = parts.uri.clone();
    *req.headers_mut() = parts.headers.clone();
    req.into_parts().0
}

/// A form write Rust may answer: its visit, params and method after `_method`.
pub(super) struct AdminWrite {
    pub visit: Visit,
    pub params: Map<String, Json>,
    pub method: Method,
    pub base_url: String,
}

/// Reads the body as Rails does (a form, or none), the method override and the CSRF check.
pub(super) fn read(
    parts: &axum::http::request::Parts,
    body: &[u8],
    visit: Visit,
    base_url: String,
    id: Option<i64>,
) -> Option<AdminWrite> {
    let headers = &parts.headers;
    if headers.contains_key("x-http-method-override") || parts.uri.query().is_some() {
        return None;
    }
    let params = match writes::content_type(headers)?.as_deref() {
        None if body.is_empty() => Map::new(),
        Some("application/x-www-form-urlencoded") => {
            writes::parse_nested(std::str::from_utf8(body).ok()?)?
        }
        _ => return None,
    };
    if params.contains_key("locale") || params.contains_key("format") {
        return None;
    }
    let method = match (&parts.method, params.get("_method")) {
        (method, None) => method.clone(),
        (&Method::POST, Some(Json::String(name))) => match name.to_ascii_uppercase().as_str() {
            "DELETE" => Method::DELETE,
            "PATCH" => Method::PATCH,
            "PUT" => Method::PUT,
            _ => return None,
        },
        _ => return None,
    };
    let _ = id;
    let origin = match writes::one(headers, header::ORIGIN)? {
        Some(origin) => Some(origin.to_str().ok()?.to_string()),
        None => None,
    };
    let csrf_header = match writes::one(headers, header::HeaderName::from_static("x-csrf-token"))? {
        Some(token) => Some(token.to_str().ok()?.to_string()),
        None => None,
    };
    let param_token = params.get("authenticity_token").and_then(Json::as_str);
    let verified = rails_session::verified_request(
        method.as_str(),
        parts.uri.path(),
        origin.as_deref(),
        &base_url,
        &[param_token, csrf_header.as_deref()],
        visit.real_token(),
    );
    if verified != Ok(true) {
        return None;
    }
    Some(AdminWrite {
        visit,
        params,
        method,
        base_url,
    })
}

impl Admin {
    /// What the validations read from the database for a draft.
    async fn lookups(&self, d: &crud::Draft) -> Result<Lookups, Decline> {
        let exists = |table: &'static str, value: Option<&Cast>| {
            let id = match value {
                Some(Cast::Int(id)) => Some(*id),
                _ => None,
            };
            async move {
                match id {
                    None => Ok(None),
                    Some(id) => self
                        .exists(table, id)
                        .await
                        .map(Some)
                        .ok_or(Decline("database")),
                }
            }
        };
        let resume_exists = exists("resumes", d.values.get("resume")).await?;
        let user_value = d.values.get("user").or_else(|| d.values.get("user_id"));
        let user_exists = exists("users", user_value).await?;
        // An optional `belongs_to :resume` naming a missing row fails the foreign key.
        if matches!(d.resource.model, Model::CvGeneration | Model::AiTranslation)
            && resume_exists == Some(false)
        {
            return Err(Decline("missing optional resume"));
        }
        let email_taken = if d.resource.model == Model::User {
            match d.values.get("email") {
                Some(Cast::Text(email)) => sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS (SELECT 1 FROM \"users\" WHERE \"users\".\"email\" = $1 \
                     AND \"users\".\"id\" IS DISTINCT FROM $2)",
                )
                .bind(email)
                .bind(d.id)
                .fetch_one(self.db.pool())
                .await
                .map_err(|_| Decline("database"))?,
                _ => false,
            }
        } else {
            false
        };
        Ok(Lookups {
            resume_exists: resume_exists.or(Some(false)).filter(|_| true),
            user_exists: user_exists.or(Some(false)),
            email_taken,
        })
    }

    async fn create(
        &self,
        resource: &'static Resource,
        write: AdminWrite,
    ) -> Result<Response, Decline> {
        let (assigned, many) = crud::assign(resource, &write.params)?;
        if many.values().any(|ids| !ids.is_empty()) {
            return Err(Decline("has_many ids on create"));
        }
        let d = crud::draft(resource, None, None, &assigned)?;
        let lookups = self.lookups(&d).await?;
        let errors = crud::validate(&d, &lookups);
        let AdminWrite {
            mut visit,
            base_url,
            ..
        } = write;
        if !errors.0.is_empty() {
            let stored = self
                .stored_state(resource, None, None)
                .await
                .ok_or(Decline("database"))?;
            let state = crud::failed_state(resource, stored, &d, &assigned, &many, &errors);
            return self
                .render_form(resource, None, &state, visit, &base_url)
                .await;
        }
        let now = Stamp::now().column();
        let (sql, binds) = crud::write_sql(&d, &now);
        let mut query = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql));
        for bind in binds {
            query = query.bind(bind);
        }
        let id = query.fetch_one(&self.writer).await.map_err(|e| {
            eprintln!("front door: admin: creating a {}: {e}", resource.key);
            Decline("database")
        })?;
        visit.set_flash(
            "notice",
            format!("{} was successfully created.", resource.human),
        );
        visit
            .redirect(&self.site, &format!("{base_url}{}/{id}", resource.path()))
            .ok_or(Decline("redirect"))
    }

    async fn update(
        &self,
        resource: &'static Resource,
        id: i64,
        write: AdminWrite,
    ) -> Result<Response, Decline> {
        let record = match self.record(resource, id).await {
            Err(()) => return Err(Decline("database")),
            Ok(None) => return Ok(self.not_found(&write.visit)),
            Ok(Some(record)) => record,
        };
        let (assigned, many) = crud::assign(resource, &write.params)?;
        let stored = self
            .stored_state(resource, Some(id), Some(&record))
            .await
            .ok_or(Decline("database"))?;
        for (name, ids) in &many {
            let mut given = ids.clone();
            let mut current = stored.many.get(name).cloned().unwrap_or_default();
            given.sort_unstable();
            given.dedup();
            current.sort_unstable();
            if given != current {
                return Err(Decline("has_many ids change"));
            }
        }
        let d = crud::draft(resource, Some(id), Some(&record), &assigned)?;
        let lookups = self.lookups(&d).await?;
        let errors = crud::validate(&d, &lookups);
        let AdminWrite {
            mut visit,
            base_url,
            ..
        } = write;
        if !errors.0.is_empty() {
            let state = crud::failed_state(resource, stored, &d, &assigned, &many, &errors);
            return self
                .render_form(resource, Some(id), &state, visit, &base_url)
                .await;
        }
        if !d.changed.is_empty() {
            let now = Stamp::now().column();
            let (sql, binds) = crud::write_sql(&d, &now);
            let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
            for bind in binds {
                query = query.bind(bind);
            }
            query.execute(&self.writer).await.map_err(|e| {
                eprintln!("front door: admin: updating {} {id}: {e}", resource.key);
                Decline("database")
            })?;
        }
        visit.set_flash(
            "notice",
            format!("{} was successfully updated.", resource.human),
        );
        visit
            .redirect_status(
                &self.site,
                &format!("{base_url}{}/{id}", resource.path()),
                StatusCode::SEE_OTHER,
            )
            .ok_or(Decline("redirect"))
    }

    async fn destroy(
        &self,
        resource: &'static Resource,
        id: i64,
        write: AdminWrite,
    ) -> Result<Response, Decline> {
        let AdminWrite {
            mut visit,
            base_url,
            ..
        } = write;
        let mut tx = self.writer.begin().await.map_err(|_| Decline("database"))?;
        let t = resource.table;
        let found = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(format!(
            "SELECT \"{t}\".\"id\" FROM \"{t}\" WHERE \"{t}\".\"id\" = $1 LIMIT 1"
        )))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| Decline("database"))?;
        if found.is_none() {
            let _ = tx.rollback().await;
            return Ok(self.not_found(&visit));
        }
        for sql in crud::dependents(resource) {
            if let Err(e) = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(id)
                .execute(&mut *tx)
                .await
            {
                eprintln!("front door: admin: destroying {} {id}: {e}", resource.key);
                let _ = tx.rollback().await;
                return Err(Decline("database"));
            }
        }
        if let Err(e) = sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM \"{t}\" WHERE \"{t}\".\"id\" = $1"
        )))
        .bind(id)
        .execute(&mut *tx)
        .await
        {
            eprintln!("front door: admin: destroying {} {id}: {e}", resource.key);
            let _ = tx.rollback().await;
            return Err(Decline("database"));
        }
        tx.commit().await.map_err(|_| Decline("database"))?;
        visit.set_flash(
            "notice",
            format!("{} was successfully destroyed.", resource.human),
        );
        // `{action: :index}`: the users' index is the namespace root, routed first.
        let index = if resource.route == "users" {
            "/admin".to_string()
        } else {
            resource.path()
        };
        visit
            .redirect_status(
                &self.site,
                &format!("{base_url}{index}"),
                StatusCode::SEE_OTHER,
            )
            .ok_or(Decline("redirect"))
    }

    /// The form again with its errors (`render :new` or `:edit`, 422).
    async fn render_form(
        &self,
        resource: &'static Resource,
        id: Option<i64>,
        state: &crud::FormState,
        mut visit: Visit,
        base_url: &str,
    ) -> Result<Response, Decline> {
        visit.admin_tokens().ok_or(Decline("token"))?;
        let choices = self.choices(resource).await.ok_or(Decline("database"))?;
        let action = match id {
            Some(id) => format!("{}/{id}", resource.path()),
            None => resource.path(),
        };
        let method = if id.is_some() { "patch" } else { "post" };
        let token = visit.form_token(&action, method).ok_or(Decline("token"))?;
        let form = crud::form(resource, id, state, &choices, &token).ok_or(Decline("form"))?;
        let (title, main) = crud::form_page(resource, id, &form);
        let root_url = format!("{base_url}/");
        let body = self
            .layout(&visit, &root_url, resource.route, &title, &[], &main)
            .ok_or(Decline("layout"))?;
        visit
            .respond_status_with_links(
                &self.site,
                body,
                self.stylesheet_link.clone(),
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .ok_or(Decline("respond"))
    }
}
