//! What the units that write share: reading a signed-in write as Rails reads it (method override,
//! parameters, CSRF), the writable pool's timestamps and the model validations they port.
//!
//! A write is served in Rust only when Rails is sure to do the same, and goes to Rails whole
//! (method, headers and the body as sent) otherwise:
//! - the session and its user as for a signed-in page (`Visit::read_signed_in_write`);
//! - a body of `application/x-www-form-urlencoded` (Rack's nested keys `a`, `a[b]`, `a[b][c]`,
//!   `a[]`), `application/json` (any JSON, as `json_params` reads it; an empty body is no
//!   parameters; one that does not parse is Rails' 400, `parse_error`), `multipart/form-data` as
//!   `units::multipart` reads it (its fields are parameters; the file is `upload` for the units
//!   that take one, `read_upload`, and ignored otherwise) or none; the media type as Rack reads
//!   it (`media_type`: any parameters); Rack's `_method` override to DELETE, PATCH or PUT in a
//!   form; no `locale` or `format` parameter;
//! - `verified_request?` passes: the `Origin` is none or `request.base_url`, and
//!   `authenticity_token` or `X-CSRF-Token` is valid for the session's token (global or for this
//!   path and method). Rails answers a request that fails it (422). [`Csrf::SkippedForJson`] is
//!   ResumesController's `skip_before_action :verify_authenticity_token, only: [:create], if:
//!   -> { request.format.json? }`: Rails merges `only` and `if` into one `unless` list, and a
//!   callback is skipped when any of them holds, so every JSON request there skips the check.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, header};
use axum::response::Response;
use serde_json::{Map, Value as Json};

use super::html::{self, Visit};
use super::multipart;
use crate::effects::posthog::{Analytics, RequestFacts};
use crate::headers;
use crate::rails_session::{self, Keys, WardenUser};

/// The largest body a unit reads, as the proxy does.
pub(crate) const MAX_BODY: usize = 64 * 1024 * 1024;

/// A signed-in write Rust may answer, read as Rails reads it.
pub struct Write {
    pub visit: Visit,
    pub user: WardenUser,
    /// `request.parameters` without the route's: the query, then the body.
    pub params: Map<String, Json>,
    /// `request.request_method`, after Rack::MethodOverride.
    pub method: Method,
    /// `request.base_url`, for `redirect_to`'s absolute `Location`.
    pub base_url: String,
    /// `analytics_consent?`, and what `track_event` sends to PostHog (`effects::posthog`).
    pub analytics: Analytics,
    /// The body was JSON: Rails' ParamsWrapper also wraps its keys under the controller's name.
    pub json_body: bool,
    /// The file a `multipart/form-data` body sent (`read_upload` only): `params[upload.name]`.
    pub upload: Option<multipart::Upload>,
}

/// The request as it came: what a unit hands back to Rails.
pub struct Sent {
    pub parts: Parts,
    pub(crate) body: Bytes,
}

impl Sent {
    pub fn into_request(self) -> Request {
        Request::from_parts(self.parts, Body::from(self.body))
    }
}

/// What the forgery check does to a write (`forgery`).
pub(crate) enum Forgery {
    /// It raises: Rails' 422.
    Fails(Response),
    /// It passes, or the controller skips it for this request.
    Passes,
}

/// Whether the controller runs `verify_authenticity_token` on a JSON request.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Csrf {
    Always,
    SkippedForJson,
}

/// Reads the request. The write is `None` when Rails should answer it; `Sent` always holds the
/// request as it came, body included. `Err` when the body cannot be read whole.
pub async fn read(
    req: Request,
    keys: &Keys,
    csrf: Csrf,
) -> Result<(Option<Write>, Sent), &'static str> {
    let read = Visit::read_signed_in_write(&req, keys);
    read_body(req, read, csrf, false).await
}

/// As `read`, for an action that takes a file: also a `multipart/form-data` body. `json_path`
/// when the route's path ended in `.json` (`Visit::read_signed_in_write_to`).
pub async fn read_upload(
    req: Request,
    keys: &Keys,
    csrf: Csrf,
    json_path: bool,
) -> Result<(Option<Write>, Sent), &'static str> {
    let read = Visit::read_signed_in_write_to(&req, keys, json_path);
    read_body(req, read, csrf, true).await
}

async fn read_body(
    req: Request,
    read: Option<(Visit, WardenUser)>,
    csrf: Csrf,
    uploads: bool,
) -> Result<(Option<Write>, Sent), &'static str> {
    let (parts, body) = req.into_parts();
    let body = axum::body::to_bytes(body, MAX_BODY)
        .await
        .map_err(|_| "front door: request body too large or unreadable")?;
    let write = read.and_then(|(visit, user)| write(visit, user, &parts, &body, csrf, uploads));
    Ok((write, Sent { parts, body }))
}

fn write(
    visit: Visit,
    user: WardenUser,
    parts: &Parts,
    body: &[u8],
    csrf: Csrf,
    uploads: bool,
) -> Option<Write> {
    let headers = &parts.headers;
    if headers.contains_key("x-http-method-override") {
        return None;
    }
    let query = match parts.uri.query() {
        Some(query) => parse_nested(query)?,
        None => Map::new(),
    };
    let mut upload = None;
    let (mut params, form) = match content_type(headers)?.as_deref() {
        None if body.is_empty() => (Map::new(), false),
        // Every action reads a multipart form's fields (a `FormData` sent where JSON failed); only
        // the actions that take a file keep it.
        Some("multipart/form-data") => {
            let raw = headers.get(header::CONTENT_TYPE)?.to_str().ok()?;
            let parsed = multipart::parse(raw, body)?;
            if uploads {
                upload = parsed.upload;
            }
            (parsed.fields, true)
        }
        Some("application/x-www-form-urlencoded") => {
            (parse_nested(std::str::from_utf8(body).ok()?)?, true)
        }
        // `parse_formatted_parameters` reads no body (`content_length.zero?`) as no parameters.
        Some("application/json") if body.is_empty() => (Map::new(), false),
        Some("application/json") => (json_params(body)?, false),
        _ => return None,
    };
    // Rack::MethodOverride reads `_method` from a form's body only.
    let body_method = params.get("_method").filter(|_| form).cloned();
    // `request_parameters.merge(query_parameters)`: the query wins, key by key.
    params.extend(query);
    if params.contains_key("locale") || params.contains_key("format") {
        return None;
    }
    // A query key named as the file would replace it.
    if upload
        .as_ref()
        .is_some_and(|u| params.contains_key(&u.name))
    {
        return None;
    }
    let method = match (&parts.method, body_method) {
        (_, None) if !params.contains_key("_method") => parts.method.clone(),
        (&Method::POST, Some(Json::String(name))) => match name.to_ascii_uppercase().as_str() {
            "DELETE" => Method::DELETE,
            "PATCH" => Method::PATCH,
            "PUT" => Method::PUT,
            _ => return None,
        },
        _ => return None,
    };
    let base_url = html::base_url(headers)?;
    let origin = match one(headers, header::ORIGIN)? {
        Some(origin) => Some(origin.to_str().ok()?.to_string()),
        None => None,
    };
    let csrf_header = match one(headers, header::HeaderName::from_static("x-csrf-token"))? {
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
    let skipped = csrf == Csrf::SkippedForJson && visit.format == html::Format::Json;
    if !skipped && verified != Ok(true) {
        return None;
    }
    let peer = parts
        .extensions
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|info| info.0.ip());
    let analytics = Analytics::read(&RequestFacts {
        headers,
        method: method.as_str(),
        path: parts.uri.path(),
        query: parts.uri.query(),
        base_url: &base_url,
        peer,
    });
    Some(Write {
        visit,
        user,
        method,
        base_url,
        analytics,
        json_body: !form && !body.is_empty(),
        upload,
        params: without_nul(params),
    })
}

/// The params with every NUL taken out of keys and text. Postgres' `text` and `jsonb` refuse
/// `\u0000`, so Rails answered a 500 for any write that saved one; Rust saves the rest instead.
fn without_nul(params: Map<String, Json>) -> Map<String, Json> {
    fn clean(value: Json) -> Json {
        match value {
            Json::String(text) if text.contains('\0') => Json::String(text.replace('\0', "")),
            Json::Array(items) => Json::Array(items.into_iter().map(clean).collect()),
            Json::Object(fields) => Json::Object(without_nul(fields)),
            other => other,
        }
    }
    params
        .into_iter()
        .map(|(key, value)| (key.replace('\0', ""), clean(value)))
        .collect()
}

/// PublicExceptions' JSON for a 422 (`{ status:, error: }.to_json`, Rack 3's wording).
const FORGERY_JSON: &str = r#"{"status":422,"error":"Unprocessable Content"}"#;

/// The format PublicExceptions answers in (`request.formats.first`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ErrorFormat {
    Html,
    Json,
}

/// The request's method after Rack's `_method` override and its params (query and body), as
/// Rails reads them. `None` for a shape Rust does not read as Rails does: `X-Http-Method-Override`
/// or `X-Requested-With`, a body that is not a form, JSON object or multipart form, a `format`
/// parameter, a `_method` Rack reads otherwise.
pub fn read_params(sent: &Sent) -> Option<(Method, Map<String, Json>)> {
    let parts = &sent.parts;
    let headers = &parts.headers;
    if headers.contains_key("x-http-method-override") || headers.contains_key("x-requested-with") {
        return None;
    }
    let mut params = match parts.uri.query() {
        Some(query) => parse_nested(query)?,
        None => Map::new(),
    };
    let body = &sent.body[..];
    let (body_params, form) = match content_type(headers)?.as_deref() {
        None if body.is_empty() => (Map::new(), false),
        Some("multipart/form-data") => {
            let raw = headers.get(header::CONTENT_TYPE)?.to_str().ok()?;
            (multipart::parse(raw, body)?.fields, true)
        }
        Some("application/x-www-form-urlencoded") => {
            (parse_nested(std::str::from_utf8(body).ok()?)?, true)
        }
        Some("application/json") if body.is_empty() => (Map::new(), false),
        Some("application/json") => match serde_json::from_slice::<Json>(body).ok()? {
            Json::Object(fields) => (fields, false),
            _ => return None,
        },
        _ => return None,
    };
    let body_method = body_params.get("_method").filter(|_| form).cloned();
    let query = std::mem::take(&mut params);
    params = body_params;
    params.extend(query);
    if params.contains_key("format") {
        return None;
    }
    let method = match (&parts.method, body_method) {
        (_, None) if !params.contains_key("_method") => parts.method.clone(),
        (&Method::POST, Some(Json::String(name))) => match name.to_ascii_uppercase().as_str() {
            "DELETE" => Method::DELETE,
            "PATCH" => Method::PATCH,
            "PUT" => Method::PUT,
            _ => return None,
        },
        _ => return None,
    };
    Some((method, params))
}

/// With no Rails behind the front door: what Rails answers a write that
/// fails the forgery check. `verify_authenticity_token` is the first callback of every
/// controller (`protect_from_forgery with: :exception`, from ActionController::Base), so a failed
/// check raises `InvalidAuthenticityToken` before `allow_browser`, `authenticate_user!` or the
/// action: ShowExceptions answers 422 with public/422.html, or PublicExceptions' JSON for a JSON
/// request, with no cookie (the exception skips the session's commit). `Passes` when the check
/// passes or the controller skips it. `None` when the route is not one of `WRITE_ROUTES` or the
/// request has a shape Rust does not read as Rails does (`read_params`, a session cookie Rust
/// cannot read, an `Accept` whose format Rust does not pick as Rails).
fn forgery(sent: &Sent, keys: &Keys) -> Option<Forgery> {
    let (method, params) = read_params(sent)?;
    let parts = &sent.parts;
    let headers = &parts.headers;
    if method == Method::GET || method == Method::HEAD {
        return None;
    }
    let csrf = routed(&method, parts.uri.path())?;
    let format = error_format(parts.uri.path(), headers)?;
    if csrf == Csrf::SkippedForJson && format == ErrorFormat::Json {
        return Some(Forgery::Passes);
    }
    // The skip's `only: [:create]` is a condition of its own (`Csrf`): `create` skips the check
    // for any format.
    let collection = parts.uri.path().trim_end_matches(".json");
    if csrf == Csrf::SkippedForJson
        && method == Method::POST
        && matches!(collection, "/resumes" | "/cv_generations")
    {
        return Some(Forgery::Passes);
    }
    let base_url = html::base_url(headers)?;
    let origin = match one(headers, header::ORIGIN)? {
        Some(origin) => Some(origin.to_str().ok()?.to_string()),
        None => None,
    };
    let csrf_header = match one(headers, header::HeaderName::from_static("x-csrf-token"))? {
        Some(token) => Some(token.to_str().ok()?.to_string()),
        None => None,
    };
    // The session's token (`real_csrf_token`): none without a session, so no token can pass.
    let real = match rails_session::request_cookie(headers, rails_session::SESSION_COOKIE) {
        None => None,
        Some(_) => {
            let session = keys.read_session(headers, SystemTime::now())?;
            match session.data.get("_csrf_token") {
                None => None,
                Some(token) => Some(rails_session::RealToken::decode(token.as_str()?)?),
            }
        }
    };
    let param_token = params.get("authenticity_token").and_then(Json::as_str);
    let verified = rails_session::verified_request(
        method.as_str(),
        parts.uri.path(),
        origin.as_deref(),
        &base_url,
        &[param_token, csrf_header.as_deref()],
        real.as_ref(),
    )
    .ok()?;
    if verified {
        return Some(Forgery::Passes);
    }
    Some(Forgery::Fails(public_exception(&FORGERY, format, headers)?))
}

/// What ShowExceptions answers for one exception: its status, public/<status>.html, and
/// PublicExceptions' JSON (`{ status:, error: }.to_json`, Rack 3's wording).
struct PublicError {
    status: axum::http::StatusCode,
    file: &'static str,
    json: &'static str,
    page: std::sync::OnceLock<Option<Bytes>>,
}

/// `InvalidAuthenticityToken`.
static FORGERY: PublicError = PublicError {
    status: axum::http::StatusCode::UNPROCESSABLE_ENTITY,
    file: "public/422.html",
    json: FORGERY_JSON,
    page: std::sync::OnceLock::new(),
};

/// `ActionDispatch::Http::Parameters::ParseError`: a JSON body that does not parse.
static PARSE_ERROR: PublicError = PublicError {
    status: axum::http::StatusCode::BAD_REQUEST,
    file: "public/400.html",
    json: r#"{"status":400,"error":"Bad Request"}"#,
    page: std::sync::OnceLock::new(),
};

/// `error`'s answer in `format`, with no cookie (the exception skips the session's commit).
/// `None` when the page cannot be read.
fn public_exception(
    error: &PublicError,
    format: ErrorFormat,
    headers: &HeaderMap,
) -> Option<Response> {
    let started = std::time::Instant::now();
    let request_id = headers::request_id(headers);
    Some(match format {
        ErrorFormat::Html => {
            let page = error
                .page
                .get_or_init(|| {
                    std::fs::read(std::path::Path::new(crate::original::ROOT).join(error.file))
                        .ok()
                        .map(Bytes::from)
                })
                .as_ref()?;
            html::public_exception(error.status, page, false, request_id, started)
        }
        ErrorFormat::Json => {
            let mut response = Response::new(Body::from(error.json));
            *response.status_mut() = error.status;
            let out = response.headers_mut();
            out.insert(
                header::CONTENT_TYPE,
                header::HeaderValue::from_static("application/json; charset=UTF-8"),
            );
            out.insert(
                header::CONTENT_LENGTH,
                header::HeaderValue::from(error.json.len()),
            );
            out.insert(header::STRICT_TRANSPORT_SECURITY, headers::HSTS);
            if let Some(id) = request_id {
                out.insert("x-request-id", id);
            }
            out.insert("x-runtime", headers::runtime(started));
            response
        }
    })
}

/// Rails' 400 for a write to one of `WRITE_ROUTES` whose JSON body does not parse (invalid JSON,
/// a lone surrogate): the first `params` read, the forgery check's, raises `ParseError`.
/// `None` for any other request.
fn parse_error(sent: &Sent) -> Option<Response> {
    let parts = &sent.parts;
    let headers = &parts.headers;
    if sent.body.is_empty()
        || media_type(headers).as_deref() != Some("application/json")
        || routed(&parts.method, parts.uri.path()).is_none()
        || serde_json::from_slice::<Json>(&sent.body).is_ok()
    {
        return None;
    }
    // `request.formats` cannot read the body's `format` either: the path's, else `Accept`.
    let format = error_format(parts.uri.path(), headers).unwrap_or(ErrorFormat::Html);
    public_exception(&PARSE_ERROR, format, headers)
}

/// The write routes of config/routes.rb whose controllers run the forgery check, as
/// `METHOD /path` with `:x` for a dynamic segment, and whether the controller skips it for JSON
/// (ResumesController and CvGenerationsController, `Csrf::SkippedForJson`). Any other method or
/// path is Rails' routing 404, which comes before the check; the admin panel and the sign-out
/// are left out.
pub(crate) const WRITE_ROUTES: &[(&str, &str, Csrf)] = &[
    ("POST", "/api/redeem_coupon", Csrf::Always),
    ("POST", "/api/translate_job_descriptions", Csrf::Always),
    ("POST", "/api/translate_professional_summary", Csrf::Always),
    ("POST", "/auth/send_otp", Csrf::Always),
    ("POST", "/auth/verify_otp", Csrf::Always),
    ("POST", "/coach/chats", Csrf::Always),
    ("POST", "/coach/chats/:x/accept", Csrf::Always),
    ("POST", "/coach/chats/:x/message", Csrf::Always),
    ("POST", "/coach/chats/:x/reject", Csrf::Always),
    ("POST", "/coach/chats/:x/send_to_seera", Csrf::Always),
    ("POST", "/credits/purchase", Csrf::Always),
    ("POST", "/cv-analysis", Csrf::Always),
    ("POST", "/cv-import", Csrf::Always),
    ("POST", "/cv_generations", Csrf::SkippedForJson),
    ("DELETE", "/cv_generations/:x", Csrf::SkippedForJson),
    ("PATCH", "/cv_generations/:x", Csrf::SkippedForJson),
    ("PUT", "/cv_generations/:x", Csrf::SkippedForJson),
    ("POST", "/cv_generations/:x/cancel", Csrf::SkippedForJson),
    (
        "POST",
        "/cv_generations/:x/regenerate",
        Csrf::SkippedForJson,
    ),
    (
        "POST",
        "/cv_generations/:x/resume_draft",
        Csrf::SkippedForJson,
    ),
    ("POST", "/cv_generations/:x/retry", Csrf::SkippedForJson),
    (
        "POST",
        "/cv_generations/:x/save_draft",
        Csrf::SkippedForJson,
    ),
    ("POST", "/linkedin-import", Csrf::Always),
    ("DELETE", "/linkedin-import/:x", Csrf::Always),
    ("PATCH", "/linkedin-import/:x", Csrf::Always),
    ("POST", "/linkedin-import/:x/save-to-cv", Csrf::Always),
    ("PATCH", "/locale/:x", Csrf::Always),
    ("PATCH", "/my-jobs/applications/:x/answer", Csrf::Always),
    ("PATCH", "/my-jobs/applications/:x/approve", Csrf::Always),
    ("PATCH", "/my-jobs/applications/:x/skip", Csrf::Always),
    ("PATCH", "/my-jobs/preferences", Csrf::Always),
    ("PATCH", "/my-jobs/sending", Csrf::Always),
    ("PATCH", "/my-jobs/setup", Csrf::Always),
    ("DELETE", "/profile", Csrf::Always),
    ("POST", "/profile/redeem_coupon", Csrf::Always),
    ("POST", "/resumes", Csrf::SkippedForJson),
    ("DELETE", "/resumes/:x", Csrf::SkippedForJson),
    ("PATCH", "/resumes/:x", Csrf::SkippedForJson),
    ("PUT", "/resumes/:x", Csrf::SkippedForJson),
    ("POST", "/resumes/:x/optimize_ats", Csrf::SkippedForJson),
    ("POST", "/resumes/:x/resume_draft", Csrf::SkippedForJson),
    ("POST", "/resumes/:x/save_draft", Csrf::SkippedForJson),
    ("POST", "/resumes/:x/skills", Csrf::Always),
    ("DELETE", "/resumes/:x/skills/:x", Csrf::Always),
    ("PATCH", "/resumes/:x/skills/:x", Csrf::Always),
    ("PUT", "/resumes/:x/skills/:x", Csrf::Always),
    ("DELETE", "/resumes/:x/work_experiences/:x", Csrf::Always),
    ("PATCH", "/resumes/:x/work_experiences/:x", Csrf::Always),
    ("PUT", "/resumes/:x/work_experiences/:x", Csrf::Always),
    ("POST", "/test-login", Csrf::Always),
];

/// The forgery check `WRITE_ROUTES` names for the request, as the router matches it: each
/// segment as written (a dynamic one has no `.`), the last one with an optional `.format`.
fn routed(method: &Method, path: &str) -> Option<Csrf> {
    let rest = path.strip_prefix('/')?;
    let mut segments: Vec<&str> = rest.split('/').collect();
    if let Some(last) = segments.last_mut()
        && let Some((name, format)) = last.split_once('.')
    {
        if name.is_empty() || format.is_empty() || format.contains('.') {
            return None;
        }
        *last = name;
    }
    let found = WRITE_ROUTES.iter().find(|(m, route, _)| {
        let pattern: Vec<&str> = route[1..].split('/').collect();
        *m == method.as_str()
            && pattern.len() == segments.len()
            && pattern.iter().zip(&segments).all(|(p, s)| {
                if *p == ":x" {
                    !s.is_empty() && !s.contains('.')
                } else {
                    p == s
                }
            })
    });
    found.map(|(_, _, csrf)| *csrf)
}

/// `request.formats.first` as PublicExceptions reads it for these routes: the path's `.json`
/// (the route's `format`), else an `Accept` that is exactly `application/json`; HTML for none,
/// a browser's, `*/*` or `text/html`. `None` for any other `Accept`.
fn error_format(path: &str, headers: &HeaderMap) -> Option<ErrorFormat> {
    if path.ends_with(".json") {
        return Some(ErrorFormat::Json);
    }
    if path.ends_with(".xml") {
        return None;
    }
    let accept = match one(headers, header::ACCEPT)? {
        None => return Some(ErrorFormat::Html),
        Some(accept) => accept.to_str().ok()?,
    };
    // `BROWSER_LIKE_ACCEPTS`: /,\s*\*\/\*|\*\/\*\s*,/
    let browser_like = accept
        .split(',')
        .skip(1)
        .any(|part| part.trim_start_matches([' ', '\t']).starts_with("*/*"))
        || accept
            .split(',')
            .rev()
            .skip(1)
            .any(|part| part.trim_end_matches([' ', '\t']).ends_with("*/*"));
    match accept {
        "" | "*/*" | "text/html" => Some(ErrorFormat::Html),
        "application/json" => Some(ErrorFormat::Json),
        _ if browser_like => Some(ErrorFormat::Html),
        _ => None,
    }
}

/// With no Rails behind the front door, what `original::proxy` asks before its 503 for a request
/// no unit answered: the forgery check's 422 (`forgery`), else `allow_browser`'s 406
/// (`html::old_browser`), else the routing 404 for a method config/routes.rb has no route for
/// on a path it routes (`html::old_browser::unrouted`), else `authenticate_user!`'s answer to a
/// visitor Warden finds no user for (`sign_in::answer_without_rails`), else the request as it came.
/// `Err` when the body cannot be read whole.
pub async fn forgery_answer(
    req: Request,
    site: &html::Site,
) -> Result<Result<Response, Request>, Response> {
    use axum::response::IntoResponse;
    let (parts, body) = req.into_parts();
    let Ok(body) = axum::body::to_bytes(body, MAX_BODY).await else {
        return Err((
            axum::http::StatusCode::PAYLOAD_TOO_LARGE,
            "front door: request body too large or unreadable",
        )
            .into_response());
    };
    let sent = Sent { parts, body };
    if let Some(response) = parse_error(&sent) {
        return Ok(Ok(response));
    }
    let passes = match forgery(&sent, site.keys()) {
        Some(Forgery::Fails(response)) => return Ok(Ok(response)),
        Some(Forgery::Passes) => true,
        None => false,
    };
    if let Some(response) = html::old_browser::answer(&sent, site, passes) {
        return Ok(Ok(response));
    }
    if let Some((method, _)) = read_params(&sent)
        && html::old_browser::unrouted(&method, sent.parts.uri.path())
    {
        let pages = super::not_found::pages();
        return Ok(Ok(super::not_found::serve(pages, sent.into_request()).await));
    }
    // `authenticate_user!` for a visitor Warden finds no user for (`sign_in`).
    if let Some(response) = crate::sign_in::answer_without_rails(&sent, passes).await {
        return Ok(Ok(response));
    }
    Ok(Err(sent.into_request()))
}

/// A header sent at most once: `Some(None)` when absent, `None` when repeated.
pub(crate) fn one(
    headers: &HeaderMap,
    name: header::HeaderName,
) -> Option<Option<&header::HeaderValue>> {
    let mut values = headers.get_all(name).iter();
    match (values.next(), values.next()) {
        (Some(_), Some(_)) => None,
        (value, _) => Some(value),
    }
}

/// The body's media type, lower case without parameters (`charset`); `Some(None)` when there is
/// no `Content-Type`, `None` when it is repeated or not text.
pub(crate) fn content_type(headers: &HeaderMap) -> Option<Option<String>> {
    Some(match one(headers, header::CONTENT_TYPE)? {
        None => None,
        Some(value) => {
            let value = value.to_str().ok()?;
            let media = value.split(';').next().unwrap_or_default();
            Some(media.trim().to_ascii_lowercase())
        }
    })
}

/// The body's media type (the `Content-Type` before `;`, trimmed, ASCII lower case), as Rack's
/// `media_type` reads it: `application/x-www-form-urlencoded;charset=UTF-8` is a form. `None`
/// when there is none, or it is repeated or not text.
pub(crate) fn media_type(headers: &HeaderMap) -> Option<String> {
    content_type(headers).flatten()
}

/// A JSON body's parameters as Rails reads them (`parse_formatted_parameters`, then
/// `deep_munge`): an object's keys, anything else under `_json`; each number as `json_number`
/// keeps it, `null`s in lists dropped. `None` when the body is not JSON (Rails raises
/// `ParseError`, a 400: `parse_error`).
pub(crate) fn json_params(body: &[u8]) -> Option<Map<String, Json>> {
    Some(match munge(serde_json::from_slice::<Json>(body).ok()?) {
        Json::Object(fields) => fields,
        other => Map::from_iter([("_json".to_string(), other)]),
    })
}

/// `deep_munge` (`NoNilParamEncoder`): lists lose their `nil`s; and the numbers Ruby holds as
/// something Rust's JSON does not print the same are kept as Ruby prints them (`json_number`).
fn munge(value: Json) -> Json {
    match value {
        Json::Number(n) => json_number(&n),
        Json::Array(items) => Json::Array(
            items
                .into_iter()
                .filter(|item| !item.is_null())
                .map(munge)
                .collect(),
        ),
        Json::Object(fields) => {
            Json::Object(fields.into_iter().map(|(k, v)| (k, munge(v))).collect())
        }
        other => other,
    }
}

/// A JSON number as the action sees it: an `i64` as it is; a larger integer, or a float, as the
/// text Ruby's `to_s` gives it (`Integer#to_s`, `Float#to_s`: `1.5`, `1.0e+20`), which is what
/// a string column or a view keeps of it.
fn json_number(n: &serde_json::Number) -> Json {
    if n.is_i64() {
        return Json::Number(n.clone());
    }
    if let Some(big) = n.as_u64() {
        return Json::String(big.to_string());
    }
    Json::String(ruby_float(n.as_f64().unwrap_or_default()))
}

/// Ruby's `Float#to_s` for a finite float: the shortest digits that read back the same, plain
/// when the decimal point falls within `-4 < decpt <= 15` (`100.0`, `0.0001`), else
/// `d.ddde±XX` (`1.0e+15`, `1.0e-05`).
pub(crate) fn ruby_float(f: f64) -> String {
    if !f.is_finite() {
        return if f.is_nan() {
            "NaN".into()
        } else if f > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        };
    }
    let sign = if f.is_sign_negative() { "-" } else { "" };
    if f == 0.0 {
        return format!("{sign}0.0");
    }
    let sci = format!("{:e}", f.abs());
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or_default();
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let decpt = exp + 1;
    let text = if (1..=15).contains(&decpt) {
        let point = decpt as usize;
        if digits.len() <= point {
            format!("{digits}{}.0", "0".repeat(point - digits.len()))
        } else {
            format!("{}.{}", &digits[..point], &digits[point..])
        }
    } else if (-3..=0).contains(&decpt) {
        format!("0.{}{digits}", "0".repeat(decpt.unsigned_abs() as usize))
    } else {
        let rest = if digits.len() > 1 { &digits[1..] } else { "0" };
        let exp_sign = if exp < 0 { '-' } else { '+' };
        format!(
            "{}.{rest}e{exp_sign}{:02}",
            &digits[..1],
            exp.unsigned_abs()
        )
    };
    format!("{sign}{text}")
}

/// Rack's `parse_nested_query` for the keys Rust reads the same: `a`, `a[b]...` (hashes) and a
/// final `[]` (a list of values). `None` for anything else: `a[][b]`, a key both a value and a
/// hash, a bad `%`, text that is not UTF-8, spaces or `;` (Rack splits on `& *`).
pub fn parse_nested(text: &str) -> Option<Map<String, Json>> {
    if text.contains([' ', ';', '#']) {
        return None;
    }
    let mut params = Map::new();
    for part in text.split('&').filter(|part| !part.is_empty()) {
        let (key, value) = match part.split_once('=') {
            Some((key, value)) => (key, Some(value)),
            None => (part, None),
        };
        let key = String::from_utf8(headers::form_decode(key)?).ok()?;
        let value = match value {
            Some(value) => Json::String(String::from_utf8(headers::form_decode(value)?).ok()?),
            None => Json::Null,
        };
        insert_key(&mut params, &key, value)?;
    }
    Some(params)
}

/// One `key=value` into `params` as Rack's `normalize_params` puts it, for the keys
/// `parse_nested` reads (`a`, `a[b]...`, a final `[]`); a later plain value replaces an earlier
/// one. `None` for any other key. `units::multipart` puts a form's fields in the same way.
pub(crate) fn insert_key(params: &mut Map<String, Json>, key: &str, value: Json) -> Option<()> {
    let (name, mut rest) = match key.find('[') {
        Some(i) if i > 0 => (&key[..i], &key[i..]),
        None if !key.is_empty() && !key.contains(']') => (key, ""),
        _ => return None,
    };
    let mut path = vec![name.to_string()];
    let mut list = false;
    while !rest.is_empty() {
        let inner = rest.strip_prefix('[')?;
        let (segment, after) = inner.split_once(']')?;
        if segment.contains('[') {
            return None;
        }
        if segment.is_empty() {
            if !after.is_empty() {
                return None;
            }
            list = true;
        } else {
            path.push(segment.to_string());
        }
        rest = after;
    }
    insert(params, &path, value, list)
}

fn insert(map: &mut Map<String, Json>, path: &[String], value: Json, list: bool) -> Option<()> {
    let (first, rest) = path.split_first()?;
    if rest.is_empty() {
        if list {
            if value.is_null() {
                return None;
            }
            match map
                .entry(first.clone())
                .or_insert_with(|| Json::Array(Vec::new()))
            {
                Json::Array(items) => items.push(value),
                _ => return None,
            }
        } else {
            if matches!(map.get(first), Some(Json::Array(_) | Json::Object(_))) {
                return None;
            }
            map.insert(first.clone(), value);
        }
        return Some(());
    }
    match map
        .entry(first.clone())
        .or_insert_with(|| Json::Object(Map::new()))
    {
        Json::Object(inner) => insert(inner, rest, value, list),
        _ => None,
    }
}

/// A moment as Rails keeps it in a `timestamp(6)` column: UTC, whole microseconds (Active Record
/// drops the rest, `apply_seconds_precision`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Stamp {
    secs: i64,
    nanos: u32,
}

impl Stamp {
    /// `Time.current`, cut to microseconds.
    pub fn now() -> Self {
        let since = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO);
        Self {
            secs: i64::try_from(since.as_secs()).unwrap_or(i64::MAX),
            nanos: since.subsec_micros() * 1000,
        }
    }

    /// From a `timestamp` as `row_to_json` writes it (`2026-11-01T09:30:15.123456`).
    pub fn from_row(text: &str) -> Option<Self> {
        let b = text.as_bytes();
        let digits = |r: std::ops::Range<usize>| {
            b.get(r.clone())
                .is_some_and(|d| d.iter().all(u8::is_ascii_digit))
                .then(|| text[r].parse::<i64>().ok())
                .flatten()
        };
        if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' {
            return None;
        }
        let (year, month, day) = (digits(0..4)?, digits(5..7)?, digits(8..10)?);
        let (hour, minute, second) = (digits(11..13)?, digits(14..16)?, digits(17..19)?);
        let nanos = match &text[19..] {
            "" => 0,
            rest => {
                let fraction = rest.strip_prefix('.')?;
                if fraction.is_empty()
                    || fraction.len() > 6
                    || !fraction.bytes().all(|d| d.is_ascii_digit())
                {
                    return None;
                }
                format!("{fraction:0<9}").parse::<u32>().ok()?
            }
        };
        Self::from_parts(year, month, day, hour, minute, second, nanos)
    }

    fn from_parts(
        year: i64,
        month: i64,
        day: i64,
        hour: i64,
        minute: i64,
        second: i64,
        nanos: u32,
    ) -> Option<Self> {
        if !(1..=12).contains(&month)
            || !(1..=31).contains(&day)
            || hour > 23
            || minute > 59
            || second > 59
        {
            return None;
        }
        let days = headers::days_from_civil(year, month, day);
        if headers::civil_from_days(days) != (year, month, day) {
            return None;
        }
        Some(Self {
            secs: days * 86_400 + hour * 3600 + minute * 60 + second,
            nanos,
        })
    }

    /// `Time.iso8601(text)` for the shape the builder sends (`2026-11-01T09:30:15.123456Z`, or an
    /// offset `+03:00`): `None` for any other text, which Ruby may read its own way.
    pub fn parse_iso8601(text: &str) -> Option<Self> {
        let b = text.as_bytes();
        if b.len() < 20 || !b.is_ascii() {
            return None;
        }
        let digits = |r: std::ops::Range<usize>| {
            b.get(r.clone())
                .is_some_and(|d| d.iter().all(u8::is_ascii_digit))
                .then(|| text[r].parse::<i64>().ok())
                .flatten()
        };
        if b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
            return None;
        }
        let (year, month, day) = (digits(0..4)?, digits(5..7)?, digits(8..10)?);
        let (hour, minute, second) = (digits(11..13)?, digits(14..16)?, digits(17..19)?);
        let mut rest = &text[19..];
        let mut nanos = 0;
        if let Some(fraction) = rest.strip_prefix('.') {
            let end = fraction
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(fraction.len());
            if end == 0 || end > 9 {
                return None;
            }
            nanos = format!("{:0<9}", &fraction[..end]).parse::<u32>().ok()?;
            rest = &fraction[end..];
        }
        let offset = match rest {
            "Z" => 0,
            _ => {
                let rb = rest.as_bytes();
                if rb.len() != 6 || rb[3] != b':' || !(rb[0] == b'+' || rb[0] == b'-') {
                    return None;
                }
                let (h, m) = (
                    rest[1..3].parse::<i64>().ok()?,
                    rest[4..6].parse::<i64>().ok()?,
                );
                if !rest[1..3].bytes().all(|d| d.is_ascii_digit())
                    || !rest[4..6].bytes().all(|d| d.is_ascii_digit())
                    || h > 23
                    || m > 59
                {
                    return None;
                }
                let sign = if rb[0] == b'-' { -1 } else { 1 };
                sign * (h * 3600 + m * 60)
            }
        };
        let local = Self::from_parts(year, month, day, hour, minute, second, nanos)?;
        Some(Self {
            secs: local.secs - offset,
            nanos,
        })
    }

    /// `floor(6)`: the microseconds a column keeps.
    pub fn floor_micros(self) -> Self {
        Self {
            secs: self.secs,
            nanos: self.nanos / 1000 * 1000,
        }
    }

    fn civil(self) -> (i64, i64, i64, i64, i64, i64) {
        let days = self.secs.div_euclid(86_400);
        let rem = self.secs.rem_euclid(86_400);
        let (year, month, day) = headers::civil_from_days(days);
        (year, month, day, rem / 3600, rem % 3600 / 60, rem % 60)
    }

    /// The column's text, for a bind (`2026-11-01 09:30:15.123456`).
    pub fn column(self) -> String {
        let (y, mo, d, h, mi, s) = self.civil();
        format!(
            "{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}.{:06}",
            self.nanos / 1000
        )
    }

    /// `iso8601(places)` in UTC (`places` 0 prints no fraction).
    pub fn iso8601(self, places: usize) -> String {
        let (y, mo, d, h, mi, s) = self.civil();
        let fraction = if places == 0 {
            String::new()
        } else {
            format!(".{:09}", self.nanos)[..=places].to_string()
        };
        format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}{fraction}Z")
    }
}

/// Ruby's `blank?` for a string: only whitespace (Unicode's, as `[[:space:]]`).
pub fn blank(text: Option<&str>) -> bool {
    text.is_none_or(|t| t.chars().all(char::is_whitespace))
}

/// `URI::MailTo::EMAIL_REGEXP`:
/// `\A[a-zA-Z0-9.!#$%&'*+/=?^_`{|}~-]+@[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?(?:\.[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?)*\z`.
pub fn mailto_email(text: &str) -> bool {
    let Some((local, domain)) = text.split_once('@') else {
        return false;
    };
    let local_ok = !local.is_empty()
        && local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".!#$%&'*+/=?^_`{|}~-".contains(&b));
    let label_ok = |label: &str| {
        let b = label.as_bytes();
        !b.is_empty()
            && b.len() <= 63
            && b[0].is_ascii_alphanumeric()
            && b[b.len() - 1].is_ascii_alphanumeric()
            && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-')
    };
    local_ok && domain.split('.').all(label_ok)
}

/// A résumé row's attributes the model validates (`Resume`'s `validates`), as `row_to_json` reads
/// them: `true` when `valid?` would be. `None` for a value of a type Rust does not expect.
pub fn resume_valid(row: &Map<String, Json>) -> Option<bool> {
    let text = |name: &str| -> Option<Option<&str>> {
        match row.get(name) {
            None | Some(Json::Null) => Some(None),
            Some(Json::String(text)) => Some(Some(text.as_str())),
            Some(_) => None,
        }
    };
    let chars = |t: &str| t.chars().count();
    let within = |name: &str, min: usize, max: usize| -> Option<bool> {
        let value = text(name)?;
        Some(blank(value) || value.is_some_and(|t| (min..=max).contains(&chars(t))))
    };
    if !matches!(row.get("user_id"), Some(Json::Number(_))) {
        return Some(false);
    }
    let name = text("complete_name")?;
    let name_ok = !blank(name) && name.is_some_and(|t| (2..=100).contains(&chars(t)));
    let email = text("email")?;
    let email_ok = !blank(email) && email.is_some_and(mailto_email);
    let ats_ok = match row.get("ats_score") {
        None | Some(Json::Null) => true,
        Some(Json::Number(n)) => n.as_i64().is_some_and(|n| n > 0 && n < 101),
        Some(_) => return None,
    };
    Some(
        name_ok
            && email_ok
            && ats_ok
            && within("phone_number", 0, 50)?
            && within("city", 0, 100)?
            && within("country", 0, 100)?
            && within("professional_summary", 0, 1000)?
            && within("professional_summary_english", 0, 1000)?
            && within("title", 3, 100)?
            && within("target_position", 3, 100)?
            && within("summary", 0, 1000)?,
    )
}

/// `CGI.escape`, as `to_query` escapes a value: letters, digits and `_.-~` kept, a space as `+`,
/// every other byte as `%XX`.
pub fn cgi_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            b => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// A redirect Rust answers a signed-in form with, a flash set (as `resume_drafts` and
/// `resume_writes` do), for `rust/fixtures`: the request carries `session_cookie`
/// (`_cvcraft_session=...`); returns its `Set-Cookie` lines. Rails must read the flash.
#[cfg(test)]
pub fn redirect_for_fixtures(
    secret_key_base: &str,
    session_cookie: &str,
    flash: &'static str,
    text: &str,
) -> Vec<String> {
    let site = html::Site::for_tests(secret_key_base);
    let req = axum::http::Request::builder()
        .method(Method::POST)
        .uri("/resumes/1/resume_draft")
        .header(header::HOST, "seera.test")
        .header(header::ACCEPT, "text/html")
        .header(header::COOKIE, session_cookie)
        .body(Body::empty())
        .expect("a request");
    let (mut visit, _) = Visit::read_signed_in_write(&req, site.keys()).expect("signed in");
    visit.set_flash(flash, text.to_string());
    let response = visit
        .redirect(&site, "https://seera.test/resumes")
        .expect("a redirect");
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().expect("text").to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    /// `forgery`'s 422, `None` when the check passes or Rust leaves it to Rails.
    fn failed(sent: &Sent, keys: &Keys) -> Option<Response> {
        match forgery(sent, keys)? {
            Forgery::Fails(response) => Some(response),
            Forgery::Passes => None,
        }
    }

    use super::*;

    const PAGE: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";
    const FORM: &str = "application/x-www-form-urlencoded";

    /// What `read` makes of a signed-in request to `path` whose session holds `stored`.
    async fn read_as(
        stored: &str,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
        csrf: Csrf,
    ) -> Option<Write> {
        let keys = Keys::derive("writes-test-not-a-secret");
        let session = serde_json::json!({
            "session_id": "abc",
            "warden.user.user.key": [[7], "$2a$04$salt"],
            "_csrf_token": stored,
        });
        let raw = keys.write_encrypted(rails_session::SESSION_COOKIE, &session, None);
        let cookie = format!(
            "{}={}",
            rails_session::SESSION_COOKIE,
            rails_session::escape(&raw)
        );
        let mut builder = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "seera.test")
            .header(header::COOKIE, cookie);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let req = builder
            .body(Body::from(body.to_string()))
            .expect("a request");
        read(req, &keys, csrf).await.expect("a body").0
    }

    /// The request `read_as` sends, as `Sent`.
    fn sent(
        stored: Option<&str>,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> Sent {
        let keys = Keys::derive("writes-test-not-a-secret");
        let mut builder = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "seera.test");
        if let Some(stored) = stored {
            let session = serde_json::json!({ "session_id": "abc", "_csrf_token": stored });
            let raw = keys.write_encrypted(rails_session::SESSION_COOKIE, &session, None);
            builder = builder.header(
                header::COOKIE,
                format!(
                    "{}={}",
                    rails_session::SESSION_COOKIE,
                    rails_session::escape(&raw)
                ),
            );
        }
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let (parts, _) = builder.body(()).expect("a request").into_parts();
        Sent {
            parts,
            body: Bytes::from(body.to_string()),
        }
    }

    #[tokio::test]
    async fn answers_a_failed_forgery_check_as_rails() {
        let keys = Keys::derive("writes-test-not-a-secret");
        let stored = rails_session::generate_csrf_token();
        let real = rails_session::RealToken::decode(&stored).expect("a token");
        let html = [("accept", PAGE), ("content-type", FORM)];
        let json = [
            ("accept", "application/json"),
            ("content-type", "application/json"),
        ];
        let check = |sent: Sent| failed(&sent, &keys).map(|r| r.status().as_u16());
        let path = "/credits/purchase";

        // A wrong token, none, or no session: 422, HTML or JSON as asked.
        let bad = sent(
            Some(&stored),
            "POST",
            path,
            &html,
            "authenticity_token=x&pack=a",
        );
        let response = failed(&bad, &keys).expect("a 422");
        assert_eq!(response.status().as_u16(), 422);
        assert_eq!(
            response.headers()["content-type"],
            "text/html; charset=UTF-8"
        );
        assert!(response.headers().get(header::SET_COOKIE).is_none());
        assert_eq!(check(sent(None, "POST", path, &html, "pack=a")), Some(422));
        let response = failed(
            &sent(
                Some(&stored),
                "POST",
                "/api/redeem_coupon",
                &json,
                r#"{"code":"A"}"#,
            ),
            &keys,
        )
        .expect("a 422");
        assert_eq!(
            response.headers()["content-type"],
            "application/json; charset=UTF-8"
        );
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("a body");
        assert_eq!(&body[..], FORGERY_JSON.as_bytes());

        // A token that passes is the unit's to answer.
        let good = format!(
            "authenticity_token={}",
            rails_session::escape(&real.form_authenticity_token())
        );
        assert_eq!(check(sent(Some(&stored), "POST", path, &html, &good)), None);

        // A method override to a route Rails has; a POST to a member path is its 404.
        let body = "_method=delete&authenticity_token=x";
        assert_eq!(
            check(sent(Some(&stored), "POST", "/resumes/7", &html, body)),
            Some(422)
        );
        assert_eq!(
            check(sent(Some(&stored), "POST", "/resumes/7", &html, "a=1")),
            None
        );
        assert_eq!(check(sent(Some(&stored), "GET", path, &html, "")), None);
        // ResumesController skips the check for JSON, and for `create` in any format.
        assert_eq!(
            check(sent(Some(&stored), "PATCH", "/resumes/7", &json, "{}")),
            None
        );
        assert_eq!(
            check(sent(Some(&stored), "POST", "/resumes", &html, "a=1")),
            None
        );
        // What Rust does not read as Rails: another `Accept`, a `format` parameter, a session
        // cookie it cannot read.
        let xml = [("accept", "application/xml"), ("content-type", FORM)];
        assert_eq!(check(sent(Some(&stored), "POST", path, &xml, "a=1")), None);
        assert_eq!(
            check(sent(Some(&stored), "POST", path, &html, "format=json")),
            None
        );
        let mut garbled = sent(None, "POST", path, &html, "a=1");
        garbled.parts.headers.insert(
            header::COOKIE,
            header::HeaderValue::from_static("_cvcraft_session=garbled"),
        );
        assert_eq!(check(garbled), None);
    }

    #[test]
    fn routes_writes_as_config_routes() {
        let always = Some(Csrf::Always);
        let json = Some(Csrf::SkippedForJson);
        assert_eq!(routed(&Method::POST, "/credits/purchase"), always);
        assert_eq!(routed(&Method::POST, "/cv-analysis.json"), always);
        assert_eq!(routed(&Method::PATCH, "/locale/en"), always);
        assert_eq!(routed(&Method::DELETE, "/resumes/12"), json);
        assert_eq!(routed(&Method::POST, "/resumes/new/save_draft"), json);
        assert_eq!(routed(&Method::POST, "/cv_generations/3/retry"), json);
        assert_eq!(
            routed(&Method::PATCH, "/resumes/1/work_experiences/2.json"),
            always
        );
        assert_eq!(routed(&Method::POST, "/resumes/12"), None);
        assert_eq!(routed(&Method::PATCH, "/resumes/1.xml"), json);
        assert_eq!(routed(&Method::PATCH, "/resumes/1.2.3"), None);
        assert_eq!(routed(&Method::POST, "/credits/purchase/x"), None);
        assert_eq!(routed(&Method::POST, "credits/purchase"), None);
    }

    #[tokio::test]
    async fn verifies_csrf_as_the_controller_does() {
        let stored = rails_session::generate_csrf_token();
        let real = rails_session::RealToken::decode(&stored).expect("a token");
        let path = "/resumes/7/resume_draft";
        let html = [("accept", PAGE), ("content-type", FORM)];
        let json = [("accept", "application/json")];
        let skip = Csrf::SkippedForJson;

        // A form: its own token, or the global one, passes; none or another form's does not.
        let own = real.form_authenticity_token_for(path, "post", path);
        let body = format!("authenticity_token={}", rails_session::escape(&own));
        let write = read_as(&stored, "POST", path, &html, &body, skip)
            .await
            .expect("the form's token");
        assert_eq!(write.visit.format, html::Format::Html);
        assert_eq!(write.base_url, "https://seera.test");
        let global = format!(
            "authenticity_token={}",
            rails_session::escape(&real.form_authenticity_token())
        );
        assert!(
            read_as(&stored, "POST", path, &html, &global, skip)
                .await
                .is_some()
        );
        assert!(
            read_as(&stored, "POST", path, &html, "", skip)
                .await
                .is_none()
        );
        let other = real.form_authenticity_token_for("/resumes/7/save_draft", "post", path);
        let body = format!("authenticity_token={}", rails_session::escape(&other));
        assert!(
            read_as(&stored, "POST", path, &html, &body, skip)
                .await
                .is_none()
        );
        // Another origin fails a form even with its token.
        let evil = [
            ("accept", PAGE),
            ("content-type", FORM),
            ("origin", "https://evil.example"),
        ];
        assert!(
            read_as(&stored, "POST", path, &evil, &global, skip)
                .await
                .is_none()
        );

        // JSON: ResumesController skips the check (no token, any origin); elsewhere it holds.
        let write = read_as(&stored, "POST", path, &json, "", skip)
            .await
            .expect("JSON skips the check");
        assert_eq!(write.visit.format, html::Format::Json);
        let evil_json = [
            ("accept", "application/json"),
            ("origin", "https://evil.example"),
        ];
        assert!(
            read_as(&stored, "POST", path, &evil_json, "", skip)
                .await
                .is_some()
        );
        assert!(
            read_as(&stored, "POST", path, &json, "", Csrf::Always)
                .await
                .is_none()
        );
        let header = real.form_authenticity_token();
        let with_header = [
            ("accept", "application/json"),
            ("x-csrf-token", header.as_str()),
        ];
        assert!(
            read_as(&stored, "POST", path, &with_header, "", Csrf::Always)
                .await
                .is_some()
        );

        // `_method` from a form's body, checked against the token for that method.
        let resume = "/resumes/7";
        let delete = real.form_authenticity_token_for(resume, "delete", resume);
        let body = format!(
            "_method=delete&authenticity_token={}",
            rails_session::escape(&delete)
        );
        let write = read_as(&stored, "POST", resume, &html, &body, skip)
            .await
            .expect("a delete form");
        assert_eq!(write.method, Method::DELETE);
        let post = real.form_authenticity_token_for(resume, "post", resume);
        let body = format!(
            "_method=delete&authenticity_token={}",
            rails_session::escape(&post)
        );
        assert!(
            read_as(&stored, "POST", resume, &html, &body, skip)
                .await
                .is_none()
        );
        // The query (only keys no page reads) wins over the body, key by key; a query `_method`
        // is no override to Rack.
        let body = format!(
            "utm_source=body&authenticity_token={}",
            rails_session::escape(&own)
        );
        let write = read_as(
            &stored,
            "POST",
            &format!("{path}?utm_source=query"),
            &html,
            &body,
            skip,
        )
        .await
        .expect("a form");
        assert_eq!(write.params["utm_source"], "query");
        assert_eq!(write.method, Method::POST);
        let body = format!("authenticity_token={}", rails_session::escape(&delete));
        assert!(
            read_as(
                &stored,
                "POST",
                "/resumes/7?_method=delete",
                &html,
                &body,
                skip
            )
            .await
            .is_none()
        );
        // Rails leaves these: another override, the override header, a query `_method`.
        let body = format!(
            "_method=get&authenticity_token={}",
            rails_session::escape(&delete)
        );
        assert!(
            read_as(&stored, "POST", resume, &html, &body, skip)
                .await
                .is_none()
        );
        let overridden = [
            ("accept", "application/json"),
            ("x-http-method-override", "DELETE"),
        ];
        assert!(
            read_as(&stored, "POST", resume, &overridden, "", skip)
                .await
                .is_none()
        );
        assert!(
            read_as(
                &stored,
                "DELETE",
                "/resumes/7?_method=patch",
                &json,
                "",
                skip
            )
            .await
            .is_none()
        );
    }

    #[tokio::test]
    async fn reads_a_multipart_form_as_the_urlencoded_one() {
        let stored = rails_session::generate_csrf_token();
        let real = rails_session::RealToken::decode(&stored).expect("a token");
        let path = "/resumes/7/resume_draft";
        let token = real.form_authenticity_token_for(path, "post", path);
        let form = format!(
            "authenticity_token={}&resume%5Bcomplete_name%5D=Ana&resume%5Bskills%5D%5B%5D=Rust",
            rails_session::escape(&token)
        );
        let urlencoded = read_as(
            &stored,
            "POST",
            path,
            &[("accept", PAGE), ("content-type", FORM)],
            &form,
            Csrf::Always,
        )
        .await
        .expect("the urlencoded form");
        let boundary = "----WebKitFormBoundaryAbC123";
        let mut body = String::new();
        for (name, value) in [
            ("authenticity_token", token.as_str()),
            ("resume[complete_name]", "Ana"),
            ("resume[skills][]", "Rust"),
        ] {
            body.push_str(&format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            ));
        }
        // A file part, which an action that takes no file ignores.
        body.push_str(&format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"pdf\"; filename=\"a.pdf\"\r\nContent-Type: application/pdf\r\n\r\n%PDF\r\n--{boundary}--\r\n"
        ));
        let content_type = format!("multipart/form-data; boundary={boundary}");
        let multipart = read_as(
            &stored,
            "POST",
            path,
            &[("accept", PAGE), ("content-type", &content_type)],
            &body,
            Csrf::Always,
        )
        .await
        .expect("the multipart form reads as the urlencoded one");
        assert_eq!(multipart.params, urlencoded.params);
        assert_eq!(multipart.method, Method::POST);
        assert!(multipart.upload.is_none());
        assert!(!multipart.json_body);
        // `;charset=UTF-8` with no space is still a form.
        let charset = read_as(
            &stored,
            "POST",
            path,
            &[
                ("accept", PAGE),
                (
                    "content-type",
                    "application/x-www-form-urlencoded;charset=UTF-8",
                ),
            ],
            &form,
            Csrf::Always,
        )
        .await
        .expect("a form with a charset");
        assert_eq!(charset.params, urlencoded.params);
    }

    #[test]
    fn reads_media_types_as_rack_does() {
        let typed = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, value.parse().expect("a value"));
            media_type(&headers)
        };
        for form in [
            "application/x-www-form-urlencoded",
            "application/x-www-form-urlencoded;charset=UTF-8",
            "application/x-www-form-urlencoded; charset=utf-8",
            " Application/X-WWW-Form-URLEncoded ; charset=UTF-8",
        ] {
            assert_eq!(
                typed(form).as_deref(),
                Some("application/x-www-form-urlencoded"),
                "{form}"
            );
        }
        assert_eq!(media_type(&HeaderMap::new()), None);
        let mut twice = HeaderMap::new();
        twice.append(header::CONTENT_TYPE, "text/plain".parse().expect("a value"));
        twice.append(header::CONTENT_TYPE, "text/plain".parse().expect("a value"));
        assert_eq!(media_type(&twice), None);
    }

    #[tokio::test]
    async fn reads_json_numbers_and_lists_as_rails_does() {
        let stored = rails_session::generate_csrf_token();
        let json = [
            ("accept", "application/json"),
            ("content-type", "application/json"),
        ];
        let read = |body: &'static str| {
            let stored = stored.clone();
            async move {
                read_as(
                    &stored,
                    "POST",
                    "/resumes/7/save_draft",
                    &json,
                    body,
                    Csrf::SkippedForJson,
                )
                .await
                .expect("JSON Rust reads")
                .params
            }
        };
        assert_eq!(read(r#"{"n":1.5}"#).await["n"], "1.5");
        assert_eq!(read(r#"{"n":7}"#).await["n"], 7);
        assert_eq!(
            read(r#"{"n":18446744073709551615}"#).await["n"],
            "18446744073709551615"
        );
        assert_eq!(
            Json::Object(read(r#"{"a":[1,null,{"b":1e20}],"c":null}"#).await),
            serde_json::json!({"a": [1, {"b": "1.0e+20"}], "c": null})
        );
        assert_eq!(
            Json::Object(read("[1,2]").await),
            serde_json::json!({"_json": [1, 2]})
        );
    }

    #[tokio::test]
    async fn takes_nul_out_of_every_param() {
        let stored = rails_session::generate_csrf_token();
        let json = [
            ("accept", "application/json"),
            ("content-type", "application/json"),
        ];
        let body = r#"{"resume":{"professional_summary":"a\u0000b","work_experiences_attributes":[{"responsibilities":["x\u0000","\u0000"]}],"k\u0000":"v"}}"#;
        let params = read_as(
            &stored,
            "PATCH",
            "/resumes/7",
            &json,
            body,
            Csrf::SkippedForJson,
        )
        .await
        .expect("JSON Rust reads")
        .params;
        assert_eq!(
            Json::Object(params),
            serde_json::json!({"resume": {
                "professional_summary": "ab",
                "work_experiences_attributes": [{"responsibilities": ["x", ""]}],
                "k": "v",
            }})
        );
        let form = [("accept", PAGE), ("content-type", FORM)];
        let body = format!(
            "authenticity_token={}&resume%5Bsummary%5D=a%00b",
            rails_session::escape(&stored)
        );
        let read = read_as(&stored, "PATCH", "/resumes/7", &form, &body, Csrf::Always)
            .await
            .expect("a form Rust reads");
        assert_eq!(read.params["resume"]["summary"], "ab");
    }

    #[test]
    fn prints_floats_as_ruby_does() {
        // `p [...]` in Ruby 3.3.
        for (float, ruby) in [
            (1.5, "1.5"),
            (1e20, "1.0e+20"),
            (1e15, "1.0e+15"),
            (1e14, "100000000000000.0"),
            (123456789012345.6, "123456789012345.6"),
            (1234567890123456.0, "1.234567890123456e+15"),
            (9999999999999998.0, "9.999999999999998e+15"),
            (100.0, "100.0"),
            (0.001, "0.001"),
            (0.0001, "0.0001"),
            (0.00001, "1.0e-05"),
            (-2.5e-7, "-2.5e-07"),
            (123456789.123, "123456789.123"),
            (1e100, "1.0e+100"),
            (5e-324, "5.0e-324"),
            (0.1 + 0.2, "0.30000000000000004"),
            (0.0, "0.0"),
            (-0.0, "-0.0"),
            (-1.0, "-1.0"),
        ] {
            assert_eq!(ruby_float(float), ruby, "{float:e}");
        }
    }

    #[test]
    fn answers_json_that_does_not_parse_with_rails_400() {
        let json = [
            ("accept", "application/json"),
            ("content-type", "application/json"),
        ];
        let sent_json = |path: &str, body: &str| sent(None, "POST", path, &json, body);
        for bad in [r#"{"name":"\ud800"}"#, "{", r#"{"a":1,}"#, "nope"] {
            let response = parse_error(&sent_json("/resumes/7/save_draft", bad)).expect(bad);
            assert_eq!(
                response.status(),
                axum::http::StatusCode::BAD_REQUEST,
                "{bad}"
            );
            assert_eq!(
                response.headers()[header::CONTENT_TYPE],
                "application/json; charset=UTF-8"
            );
        }
        // A page asks for HTML: public/400.html.
        let page = sent(
            None,
            "POST",
            "/resumes/7/save_draft",
            &[("accept", PAGE), ("content-type", "application/json")],
            "{",
        );
        let response = parse_error(&page).expect("the 400 page");
        assert_eq!(response.status(), axum::http::StatusCode::BAD_REQUEST);
        // JSON that parses, an empty body, another type, an unrouted path: no 400 here.
        assert!(parse_error(&sent_json("/resumes/7/save_draft", r#"{"a":1}"#)).is_none());
        assert!(parse_error(&sent_json("/resumes/7/save_draft", "")).is_none());
        assert!(parse_error(&sent_json("/nowhere", "{")).is_none());
        let form = sent(
            None,
            "POST",
            "/resumes/7/save_draft",
            &[("content-type", FORM)],
            "{",
        );
        assert!(parse_error(&form).is_none());
    }

    #[test]
    fn parses_nested_forms_as_rack_does() {
        let params = parse_nested(
            "_method=delete&authenticity_token=a%2Bb%3D&skill%5Bname%5D=Ruby+on+Rails&skill[level]=x&t[]=1&t[]=2&flag",
        )
        .expect("a form");
        assert_eq!(
            Json::Object(params),
            serde_json::json!({
                "_method": "delete",
                "authenticity_token": "a+b=",
                "skill": {"name": "Ruby on Rails", "level": "x"},
                "t": ["1", "2"],
                "flag": null,
            })
        );
        assert_eq!(
            parse_nested("a=1&a=2").map(Json::Object),
            Some(serde_json::json!({"a": "2"}))
        );
        for refused in [
            "a[][b]=1",
            "a=1&a[b]=2",
            "a[b]=1&a=2",
            "[a]=1",
            "a]=1",
            "a=%zz",
            "a=1;b=2",
            "a= 1",
            "a=%ff",
            "a[]",
        ] {
            assert!(parse_nested(refused).is_none(), "{refused}");
        }
    }

    #[test]
    fn stamps_as_rails_prints_them() {
        let stamp = Stamp::from_row("2026-11-01T09:30:15.123456").expect("a stamp");
        assert_eq!(stamp.column(), "2026-11-01 09:30:15.123456");
        assert_eq!(stamp.iso8601(6), "2026-11-01T09:30:15.123456Z");
        assert_eq!(stamp.iso8601(3), "2026-11-01T09:30:15.123Z");
        assert_eq!(stamp.iso8601(0), "2026-11-01T09:30:15Z");
        assert_eq!(
            Stamp::from_row("2026-11-01T09:30:15").map(|s| s.iso8601(6)),
            Some("2026-11-01T09:30:15.000000Z".into())
        );
        let parsed = Stamp::parse_iso8601("2026-11-01T12:30:15.1234567+03:00").expect("a time");
        assert_eq!(parsed.iso8601(9), "2026-11-01T09:30:15.123456700Z");
        assert!(parsed > stamp);
        assert_eq!(
            parsed.floor_micros().iso8601(9),
            "2026-11-01T09:30:15.123456000Z"
        );
        for refused in [
            "2026-11-01 09:30:15Z",
            "2026-11-01T09:30:15",
            "2026-13-01T09:30:15Z",
            "2026-02-30T09:30:15Z",
            "2026-11-01T09:30:15.Z",
            "2026-11-01t09:30:15z",
            "x",
        ] {
            assert!(Stamp::parse_iso8601(refused).is_none(), "{refused}");
        }
    }

    #[test]
    fn validates_as_the_resume_model_does() {
        assert!(mailto_email("sara@example.test"));
        assert!(mailto_email("a.b+c@x-y.co"));
        for bad in [
            "",
            "a",
            "a@",
            "@x.test",
            "a@-x.test",
            "a@x-.test",
            "a@x..test",
            "a b@x.test",
            "é@x.test",
        ] {
            assert!(!mailto_email(bad), "{bad}");
        }
        let row = |extra: Json| {
            let mut base = serde_json::json!({"user_id": 1, "complete_name": "Sara", "email": "s@x.test", "ats_score": null});
            base.as_object_mut()
                .expect("a map")
                .extend(extra.as_object().expect("a map").clone());
            base.as_object().expect("a map").clone()
        };
        assert_eq!(resume_valid(&row(serde_json::json!({}))), Some(true));
        assert_eq!(
            resume_valid(&row(serde_json::json!({"title": " "}))),
            Some(true)
        );
        assert_eq!(
            resume_valid(&row(serde_json::json!({"title": "ab"}))),
            Some(false)
        );
        assert_eq!(
            resume_valid(&row(serde_json::json!({"complete_name": "S"}))),
            Some(false)
        );
        assert_eq!(
            resume_valid(&row(serde_json::json!({"complete_name": "سا"}))),
            Some(true)
        );
        assert_eq!(
            resume_valid(&row(serde_json::json!({"email": " "}))),
            Some(false)
        );
        assert_eq!(
            resume_valid(&row(serde_json::json!({"ats_score": 101}))),
            Some(false)
        );
        assert_eq!(
            resume_valid(&row(serde_json::json!({"phone_number": "1".repeat(51)}))),
            Some(false)
        );
        assert_eq!(resume_valid(&row(serde_json::json!({"city": 5}))), None);
    }

    #[test]
    fn escapes_query_values_as_cgi_does() {
        assert_eq!(cgi_escape("2"), "2");
        assert_eq!(cgi_escape("a b&c/~é"), "a+b%26c%2F~%C3%A9");
    }
}
