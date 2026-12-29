//! Administrate's `create`, `update` and `destroy` for every resource (`RUST_ANYTHING_UNIT_ADMIN_WRITES`),
//! as `crud` describes them: the form's POST (`_method=patch` or `delete` for an existing record,
//! as `form_with` and `button_to` send them), checked as Rails checks it: the CSRF token first
//! (`protect_from_forgery with: :exception`, declared before the Basic auth), then the
//! credentials. A request Rails would refuse for its token, or for its credentials (a 401 that
//! writes the session back), goes to Rails; with no Rails behind the front door
//! Rust answers both (`refusal`).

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
        (Some(visit), Some(base_url)) => read_checked(&parts, &body, visit, base_url),
        _ => Err(Refused::Rails),
    };
    let routed = |method: &Method| match id {
        None => *method == Method::POST,
        Some(_) => matches!(*method, Method::PATCH | Method::PUT | Method::DELETE),
    };
    let write = match refusal(&admin, read, &parts, started, &routed) {
        Ok(write) => write,
        Err(Some(response)) => return response,
        Err(None) => {
            return original::fallback("admin", "declined", State(original), rebuilt(parts, body))
                .await;
        }
    };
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

/// Why `read_checked` refused a write.
pub(super) enum Refused {
    /// Rails might read it otherwise: Rails answers.
    Rails,
    /// The CSRF check fails (`InvalidAuthenticityToken`), with the visit and the method after
    /// `_method`.
    Forgery(Box<Visit>, Method),
}

/// The token, then the credentials (the callbacks' order), for a write `routed` says has a
/// route (else Rails' routing 404 comes first: Rails answers): `Ok` to go on, `Err(Some)` the
/// answer Rails gives, `Err(None)` for Rails. With Rails behind the front door every refusal
/// goes to it: the 401 writes the session back (the CSRF check loaded it).
pub(super) fn refusal(
    admin: &Admin,
    read: Result<AdminWrite, Refused>,
    parts: &axum::http::request::Parts,
    started: Instant,
    routed: &dyn Fn(&Method) -> bool,
) -> Result<AdminWrite, Option<Response>> {
    let write = match read {
        Ok(write) => write,
        Err(Refused::Forgery(visit, method)) if routed(&method) => {
            return Err(forgery_page().map(|page| {
                html::public_exception(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    page,
                    false,
                    Some(visit.request_id()),
                    visit.started(),
                )
            }));
        }
        Err(_) => return Err(None),
    };
    let probe = Request::from_parts(clone_parts(parts), Body::empty());
    match admin.check_auth(&probe, started) {
        Some(Ok(())) => Ok(write),
        Some(Err(_)) if routed(&write.method) => Err(denied_with_session(admin, write.visit)),
        _ => Err(None),
    }
}

/// A write with no credentials Rust grants, to a route Rails has: the token first, then the 401
/// with the session written back (`denied_with_session`); a token that fails is the 422. A
/// request whose session or form Rust does not read gets `Admin::denied`'s 401, no session.
pub(super) async fn denied(admin: &Admin, req: Request) -> Response {
    let started = Instant::now();
    let visit = Visit::read_admin_write(&req, admin.site.keys()).map(|(visit, _)| visit);
    let base_url = html::base_url(req.headers());
    let (parts, body) = req.into_parts();
    let plain = |parts| admin.denied(&Request::from_parts(parts, Body::empty()), started);
    let Ok(body) = axum::body::to_bytes(body, writes::MAX_BODY).await else {
        return plain(parts);
    };
    let read = match (visit, base_url) {
        (Some(visit), Some(base_url)) => read_checked(&parts, &body, visit, base_url),
        _ => Err(Refused::Rails),
    };
    let answer = match read {
        Ok(write) => denied_with_session(admin, write.visit),
        Err(Refused::Forgery(visit, _)) => forgery_page().map(|page| {
            html::public_exception(
                StatusCode::UNPROCESSABLE_ENTITY,
                page,
                false,
                Some(visit.request_id()),
                visit.started(),
            )
        }),
        Err(Refused::Rails) => None,
    };
    answer.unwrap_or_else(|| plain(parts))
}

/// public/422.html, what PublicExceptions sends for `InvalidAuthenticityToken` (no
/// `422.<locale>.html` exists).
fn forgery_page() -> Option<&'static axum::body::Bytes> {
    static PAGE: std::sync::OnceLock<Option<axum::body::Bytes>> = std::sync::OnceLock::new();
    super::public_file(&PAGE, "public/422.html")
}

/// `request_http_basic_authentication` after the CSRF check loaded the session: the 401 as
/// `Admin::denied` sends it, with the session cookie written back.
pub(super) fn denied_with_session(admin: &Admin, visit: Visit) -> Option<Response> {
    let mut response = visit.render_plain_status(
        &admin.site,
        "HTTP Basic: Access denied.\n".into(),
        StatusCode::UNAUTHORIZED,
    )?;
    let out = response.headers_mut();
    out.insert(
        header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("text/html; charset=utf-8"),
    );
    out.insert(
        header::WWW_AUTHENTICATE,
        axum::http::HeaderValue::from_static("Basic realm=\"Application\""),
    );
    Some(response)
}

/// A form write Rust may answer: its visit, params and method after `_method`.
pub(super) struct AdminWrite {
    pub visit: Visit,
    pub params: Map<String, Json>,
    pub method: Method,
    pub base_url: String,
}

/// Reads the body as Rails does (a form, or none), the method override and the CSRF check, and
/// says why it refused.
pub(super) fn read_checked(
    parts: &axum::http::request::Parts,
    body: &[u8],
    visit: Visit,
    base_url: String,
) -> Result<AdminWrite, Refused> {
    let (params, method) = read_form(parts, body).ok_or(Refused::Rails)?;
    let headers = &parts.headers;
    let origin = match writes::one(headers, header::ORIGIN).ok_or(Refused::Rails)? {
        Some(origin) => Some(origin.to_str().map_err(|_| Refused::Rails)?.to_string()),
        None => None,
    };
    let csrf_name = header::HeaderName::from_static("x-csrf-token");
    let csrf_header = match writes::one(headers, csrf_name).ok_or(Refused::Rails)? {
        Some(token) => Some(token.to_str().map_err(|_| Refused::Rails)?.to_string()),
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
    match verified {
        Ok(true) => Ok(AdminWrite {
            visit,
            params,
            method,
            base_url,
        }),
        Ok(false) => Err(Refused::Forgery(Box::new(visit), method)),
        Err(_) => Err(Refused::Rails),
    }
}

/// The form's params and the method after `_method`, as Rails reads them.
fn read_form(
    parts: &axum::http::request::Parts,
    body: &[u8],
) -> Option<(Map<String, Json>, Method)> {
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
    Some((params, method))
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
