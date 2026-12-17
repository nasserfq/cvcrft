//! `POST /credits/moyasar/callback`: CreditsController#moyasar_callback with
//! `Billing::Checkout#settle!` (packs/billing), answered by Rust.
//!
//! Moyasar's server posts here, with no session and no CSRF token (the action skips
//! `verify_authenticity_token`). Nothing in the body is trusted, as in Rails: the body only names
//! invoice ids (`callback_invoice_ids`: `id`, `data[invoice_id]`, `data[id]`, strings or numbers,
//! read by `moyasar_callback::invoice_ids`), the purchase is the one stored under one of them
//! (`CreditPurchase.find_by(moyasar_invoice_id:)`), and `settle!` reads that invoice back from
//! Moyasar's API with the secret key (`MoyasarClient#fetch_invoice`) before anything is granted.
//! So a forged, replayed or tampered call can only make Rust ask Moyasar again:
//!
//! - no id, or no purchase for them: `head :ok`, nothing read from Moyasar;
//! - a paid purchase: `head :ok`, nothing read (`settle!` returns early: no double credit);
//! - an invoice Moyasar calls expired, failed, canceled or cancelled, for this id: a pending
//!   purchase `failed` (`fail!`, under the row lock), `head :ok`;
//! - paid, for this id, amount and currency (`amount.to_i`, `currency.to_s.upcase`): under the
//!   purchase's lock, then the user's (`billing::record`), one `purchase:<id>` grant of its
//!   credits with metadata `{pack, moyasar_invoice_id}` and the purchase `paid` with `paid_at`;
//!   the idempotency key and both locks make a second callback, a racing `complete` or a Rails
//!   writer a no-op; `head :ok`;
//! - paid but not matching: `[billing] invoice ... does not match purchase ...` logged (and sent
//!   to Sentry as a log item), nothing written, `head :ok`;
//! - Moyasar's error (`MoyasarClient::Error`: a non-2xx answer, a body that is not JSON):
//!   `[billing] callback settle failed: ...` logged (and sent to Sentry), `head :service_unavailable`;
//! - anything else Ruby raises (a dropped or refused connection, a timeout, a TLS failure, an odd
//!   invoice, a database error): Rails' 500 (public/500.html, or PublicExceptions' JSON for a
//!   JSON request) and sentry-rails' error event.
//!
//! The answers are what Rails sends for `head`: no body, `Cache-Control: no-cache`, the type of
//! the request's format (`text/html`, or `application/json` for exactly that `Accept`), the
//! controller's security headers, no cookie (the action never writes the session).
//!
//! Rails keeps (decided before the body is read or anything written; with
//! `RUST_ANYTHING_UNIT_MOYASAR_SHADOW` on, the shadow check runs beside it as before): a cookie
//! (the session could name a user whose locale `switch_locale` saves), a `locale` or `format`
//! parameter (a locale cookie, another format), another `Accept`, XHR, a browser `allow_browser`
//! refuses, an incoming Sentry trace, a body or parameters `invoice_ids` does not read, two
//! purchases for the ids (`find_by` picks one in the database's order), a purchase its validations
//! refuse, and any method but POST (Rails' routing 404).

use std::sync::Arc;
use std::time::Instant;

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use serde_json::Value as Json;

use super::complete::{Purchase, PurchaseRow, Settled, settle};
use super::purchase::Payments;
use crate::effects::sentry_report::{RubyError, Scope};
use crate::headers;
use crate::original::{self, Original};
use crate::units::html;
use crate::units::moyasar_callback::{self, Shadow};

/// Kill switch: `RUST_ANYTHING_UNIT_MOYASAR_CALLBACK=original` leaves the callback to Rails (and
/// to the shadow check, `RUST_ANYTHING_UNIT_MOYASAR_SHADOW`, when that is on).
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_MOYASAR_CALLBACK";

/// `moyasar_callback_credits_path`.
pub const PATH: &str = moyasar_callback::PATH;

/// The action, as sentry-rails names its transaction.
const TRANSACTION: &str = "CreditsController#moyasar_callback";

/// Moyasar's callbacks are small JSON documents; a larger body goes to Rails unread.
const MAX_BODY: usize = 64 * 1024;

/// What the callback loads at start.
pub struct Callback {
    payments: Arc<Payments>,
    rails: headers::Rails,
    /// The shadow check, for what Rust leaves to Rails (`RUST_ANYTHING_UNIT_MOYASAR_SHADOW`).
    shadow: Option<Arc<Shadow>>,
}

impl Callback {
    pub fn load(payments: Arc<Payments>, shadow: Option<Arc<Shadow>>) -> Result<Self, String> {
        Ok(Self {
            payments,
            rails: headers::Rails::from_env()?,
            shadow,
        })
    }
}

/// The format `head` and PublicExceptions answer in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Html,
    Json,
}

/// What Rust reads of the request before its body.
struct Read {
    format: Format,
    request_id: HeaderValue,
    base_url: String,
}

pub async fn serve(cb: Arc<Callback>, State(original): State<Original>, req: Request) -> Response {
    let started = Instant::now();
    let Some(read) = read(req.method(), req.headers()) else {
        return decline(&cb, original, req).await;
    };
    let (parts, body) = req.into_parts();
    let Ok(body) = axum::body::to_bytes(body, MAX_BODY).await else {
        // The client went away mid-body (the length was checked): nothing to answer it with.
        let mut response = Response::new(Body::from(Bytes::new()));
        *response.status_mut() = StatusCode::BAD_REQUEST;
        return response;
    };
    let query = parts.uri.query();
    let ids = moyasar_callback::invoice_ids(query, &parts.headers, &body)
        .filter(|_| !names_param(query, &parts.headers, &body, &["locale", "format"]));
    let headers = parts.headers.clone();
    let req = Request::from_parts(parts, Body::from(body));
    let Some(ids) = ids else {
        return decline(&cb, original, req).await;
    };
    let Some(trace) = cb.payments.moyasar.trace(&headers) else {
        return decline(&cb, original, req).await;
    };
    let scope = Scope {
        trace: &trace,
        transaction: TRANSACTION,
        method: "POST",
        url: format!("{}{PATH}", read.base_url),
        headers: &headers,
        request_id: read.request_id.to_str().unwrap_or_default(),
    };
    let purchase = if ids.is_empty() {
        None
    } else {
        match find(&cb.payments, &ids).await {
            Found::One(purchase) => Some(purchase),
            Found::None => None,
            Found::Rails => return decline(&cb, original, req).await,
        }
    };
    // From here Rust answers: `settle!` may call Moyasar and write.
    let outcome = match &purchase {
        // `settle!` returns at once for a paid purchase (and one without an invoice).
        Some(purchase) if !purchase.paid() => {
            let invoice_id = purchase.moyasar_invoice_id.clone().unwrap_or_default();
            settle(&cb.payments, &scope, purchase, &invoice_id, &trace, SWITCH).await
        }
        _ => Settled::Done,
    };
    match outcome {
        Settled::Done => cb.head(StatusCode::OK, &read, started),
        Settled::MoyasarError(why) => {
            let line = format!("[billing] callback settle failed: {why}");
            cb.payments.log_error(&scope, SWITCH, &line);
            cb.head(StatusCode::SERVICE_UNAVAILABLE, &read, started)
        }
        Settled::Raised(error) => cb.raised(&scope, &error, &read, started),
    }
}

/// What Rust leaves to Rails, with the shadow check beside it when that is on.
async fn decline(cb: &Callback, original: Original, req: Request) -> Response {
    match &cb.shadow {
        Some(shadow) => moyasar_callback::serve(shadow.clone(), State(original), req).await,
        None => original::proxy(State(original), req).await,
    }
}

/// Who Rust serves, read from the method and headers alone (see the module's list).
fn read(method: &Method, headers: &HeaderMap) -> Option<Read> {
    if method != Method::POST
        || headers.contains_key(header::COOKIE)
        || headers.contains_key("x-requested-with")
        || headers.contains_key("sentry-trace")
        || headers.contains_key("baggage")
        || headers::upgrades(headers)
        || !headers::browser_allowed(headers)
    {
        return None;
    }
    let length = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok());
    let readable = !headers.contains_key(header::TRANSFER_ENCODING)
        && headers.get_all(header::CONTENT_LENGTH).iter().count() <= 1
        && length.is_none_or(|n| n <= MAX_BODY);
    if !readable {
        return None;
    }
    Some(Read {
        format: format(headers)?,
        request_id: headers::request_id(headers)?,
        base_url: html::base_url(headers)?,
    })
}

/// `request.format` as `head` and PublicExceptions read it: no `Accept`, a browser's (a `*/*`
/// beside other types), `*/*` or `text/html` alone is HTML; exactly `application/json` is JSON.
/// `None` (Rails answers) for any other.
fn format(headers: &HeaderMap) -> Option<Format> {
    let mut accepts = headers.get_all(header::ACCEPT).iter();
    let accept = match (accepts.next(), accepts.next()) {
        (None, _) => return Some(Format::Html),
        (Some(_), Some(_)) => return None,
        (Some(accept), None) => accept.to_str().ok()?,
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
        "" | "*/*" | "text/html" => Some(Format::Html),
        "application/json" => Some(Format::Json),
        _ if browser_like => Some(Format::Html),
        _ => None,
    }
}

/// Whether the query or the body carries one of `names` as a parameter (`params[name]`, a nested
/// `name[...]` included), which `switch_locale` or the format would read.
fn names_param(query: Option<&str>, headers: &HeaderMap, body: &[u8], names: &[&str]) -> bool {
    let form_names = |text: &str| {
        text.split('&').any(|pair| {
            let key = pair.split_once('=').map_or(pair, |(key, _)| key);
            let key = headers::form_decode(key)
                .map(|key| String::from_utf8_lossy(&key).into_owned())
                .unwrap_or_else(|| key.to_string());
            names.iter().any(|name| {
                key == *name
                    || key
                        .strip_prefix(name)
                        .is_some_and(|rest| rest.starts_with('['))
            })
        })
    };
    if query.is_some_and(form_names) {
        return true;
    }
    let json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("application/json")
        });
    if json {
        return match serde_json::from_slice::<Json>(body) {
            Ok(Json::Object(map)) => names.iter().any(|name| map.contains_key(*name)),
            _ => false,
        };
    }
    form_names(&String::from_utf8_lossy(body))
}

/// The purchases stored under the ids.
enum Found {
    None,
    One(Purchase),
    /// Two or more (`find_by` would take one in the database's order), one its validations
    /// refuse, or a database error: Rails answers.
    Rails,
}

/// `CreditPurchase.find_by(moyasar_invoice_id: invoice_ids)`, two rows at most.
const FIND_SQL: &str = "SELECT \"id\", \"pack\", \"credits\", \"amount_halalas\", \"currency\", \
     \"status\", \"moyasar_invoice_id\" FROM \"credit_purchases\" \
     WHERE \"credit_purchases\".\"moyasar_invoice_id\" = ANY($1) LIMIT 2";

/// `CreditPurchase.find_by(moyasar_invoice_id: invoice_ids)`.
async fn find(payments: &Payments, ids: &[String]) -> Found {
    let rows: Result<Vec<PurchaseRow>, sqlx::Error> = sqlx::query_as(FIND_SQL)
        .bind(ids)
        .fetch_all(payments.buy.ledger.pool())
        .await;
    let mut rows = match rows {
        Ok(rows) => rows,
        Err(why) => {
            eprintln!("front door: {SWITCH}: finding the purchase: {why}");
            return Found::Rails;
        }
    };
    match (rows.pop(), rows.is_empty()) {
        (None, _) => Found::None,
        (Some(row), true) => {
            let purchase = Purchase::from_row(row);
            // A row `update!` would refuse: Rails raises where Rust cannot tell what it prints.
            if purchase.valid() {
                Found::One(purchase)
            } else {
                Found::Rails
            }
        }
        (Some(_), false) => Found::Rails,
    }
}

impl Callback {
    /// `head status`.
    fn head(&self, status: StatusCode, read: &Read, started: Instant) -> Response {
        head(&self.rails, status, read, started)
    }

    /// An exception the action does not rescue: sentry-rails' event when Sentry sends, then
    /// PublicExceptions' 500 (public/500.html, or its JSON).
    fn raised(
        &self,
        scope: &Scope<'_>,
        error: &RubyError,
        read: &Read,
        started: Instant,
    ) -> Response {
        eprintln!("front door: {SWITCH}: {error}");
        if let Some(reporter) = self.payments.moyasar.reporter() {
            reporter.exception(scope, error);
        }
        match read.format {
            Format::Html => html::public_exception(
                StatusCode::INTERNAL_SERVER_ERROR,
                &self.payments.buy.error_page,
                false,
                Some(read.request_id.clone()),
                started,
            ),
            Format::Json => json_server_error(read, started),
        }
    }
}

/// `head status`: no body, `no-cache`, the format's type without a charset, the controller's
/// headers, the request id and runtime; no cookie (the action never writes the session).
fn head(rails: &headers::Rails, status: StatusCode, read: &Read, started: Instant) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = status;
    let out = response.headers_mut();
    let content_type = match read.format {
        Format::Html => "text/html",
        Format::Json => "application/json",
    };
    out.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    rails.controller_headers(status, out);
    out.insert("x-request-id", read.request_id.clone());
    out.insert("x-runtime", headers::runtime(started));
    response
}

/// PublicExceptions' 500 for a JSON request (`render(status, content_type, body)`).
fn json_server_error(read: &Read, started: Instant) -> Response {
    let body = r#"{"status":500,"error":"Internal Server Error"}"#;
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
    let out = response.headers_mut();
    out.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=UTF-8"),
    );
    out.insert(header::CONTENT_LENGTH, HeaderValue::from(body.len()));
    out.insert(header::STRICT_TRANSPORT_SECURITY, headers::HSTS);
    out.insert("x-request-id", read.request_id.clone());
    out.insert("x-runtime", headers::runtime(started));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.append(
                header::HeaderName::from_bytes(name.as_bytes()).expect("a name"),
                HeaderValue::from_str(value).expect("a value"),
            );
        }
        headers
    }

    fn moyasar(extra: &[(&str, &str)]) -> HeaderMap {
        let mut pairs = vec![
            ("host", "seera.test"),
            ("content-type", "application/json"),
            ("accept", "*/*"),
            ("user-agent", "Moyasar"),
        ];
        pairs.extend_from_slice(extra);
        with(&pairs)
    }

    #[test]
    fn serves_only_what_rails_answers_the_same() {
        let post = Method::POST;
        let read = read(&post, &moyasar(&[])).expect("served");
        assert_eq!(read.format, Format::Html);
        assert_eq!(read.base_url, "https://seera.test");
        assert!(super::read(&Method::GET, &moyasar(&[])).is_none());
        for refused in [
            ("cookie", "locale=en"),
            ("x-requested-with", "XMLHttpRequest"),
            (
                "sentry-trace",
                "0123456789abcdef0123456789abcdef-0123456789abcdef-1",
            ),
            ("baggage", "sentry-trace_id=abc"),
            ("transfer-encoding", "chunked"),
            ("content-length", "70000"),
            ("upgrade", "websocket"),
        ] {
            assert!(
                super::read(&post, &moyasar(&[refused])).is_none(),
                "{refused:?}"
            );
        }
        // An old Safari: allow_browser's 406.
        let old = with(&[
            ("host", "seera.test"),
            (
                "user-agent",
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/15.6 Safari/605.1.15",
            ),
        ]);
        assert!(super::read(&post, &old).is_none());
        // No host Rust prints as Rails does.
        assert!(super::read(&post, &with(&[("user-agent", "Moyasar")])).is_none());
    }

    #[test]
    fn reads_the_format_as_head_does() {
        let format = |accept: Option<&str>| {
            let mut headers = HeaderMap::new();
            if let Some(accept) = accept {
                headers.insert(header::ACCEPT, HeaderValue::from_str(accept).unwrap());
            }
            super::format(&headers)
        };
        assert_eq!(format(None), Some(Format::Html));
        assert_eq!(format(Some("")), Some(Format::Html));
        assert_eq!(format(Some("*/*")), Some(Format::Html));
        assert_eq!(format(Some("text/html")), Some(Format::Html));
        assert_eq!(
            format(Some("application/json, text/plain, */*")),
            Some(Format::Html)
        );
        assert_eq!(format(Some("*/* , text/html")), Some(Format::Html));
        assert_eq!(format(Some("application/json")), Some(Format::Json));
        assert_eq!(format(Some("text/plain")), None);
        assert_eq!(format(Some("application/json; q=0.9")), None);
    }

    #[test]
    fn finds_the_locale_and_format_parameters() {
        let json = moyasar(&[]);
        let form = with(&[("content-type", "application/x-www-form-urlencoded")]);
        let names = ["locale", "format"];
        let has = |q: Option<&str>, h: &HeaderMap, b: &str| names_param(q, h, b.as_bytes(), &names);
        assert!(!has(None, &json, r#"{"id":"inv_1"}"#));
        assert!(has(None, &json, r#"{"id":"inv_1","locale":"en"}"#));
        assert!(has(None, &json, r#"{"format":"json"}"#));
        assert!(!has(None, &json, r#"{"data":{"locale":"en"}}"#));
        assert!(has(Some("locale=en"), &json, "{}"));
        assert!(has(Some("id=1&format=json"), &json, "{}"));
        assert!(has(Some("locale%5Bx%5D=1"), &json, "{}"));
        assert!(!has(Some("localex=1"), &json, "{}"));
        assert!(has(None, &form, "id=inv_1&locale=ar"));
        assert!(!has(None, &form, "id=inv_1&status=paid"));
    }

    #[tokio::test]
    async fn answers_as_head_and_public_exceptions_do() {
        let rails = headers::Rails::with_env(|_| None).expect("headers");
        let mut read = read(&Method::POST, &moyasar(&[("x-request-id", "abc-1")])).unwrap();
        for (status, format, content_type) in [
            (StatusCode::OK, Format::Html, "text/html"),
            (StatusCode::SERVICE_UNAVAILABLE, Format::Html, "text/html"),
            (StatusCode::OK, Format::Json, "application/json"),
        ] {
            read.format = format;
            let response = head(&rails, status, &read, Instant::now());
            assert_eq!(response.status(), status);
            let out = response.headers();
            assert_eq!(out[header::CONTENT_TYPE], content_type);
            assert_eq!(out[header::CACHE_CONTROL], "no-cache");
            assert_eq!(out["x-request-id"], "abc-1");
            assert!(out.contains_key(header::CONTENT_SECURITY_POLICY));
            assert!(out.contains_key(header::STRICT_TRANSPORT_SECURITY));
            assert!(!out.contains_key(header::SET_COOKIE));
            assert!(!out.contains_key(header::VARY));
            let body = axum::body::to_bytes(response.into_body(), 1024)
                .await
                .unwrap();
            assert!(body.is_empty());
        }
        let response = json_server_error(&read, Instant::now());
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/json; charset=UTF-8"
        );
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        assert_eq!(
            &body[..],
            br#"{"status":500,"error":"Internal Server Error"}"#
        );
    }

    #[test]
    fn reads_only_the_ids_rails_reads() {
        // Forged or odd bodies name no invoice, so nothing is fetched or granted.
        let json = moyasar(&[]);
        let ids = |b: &str| moyasar_callback::invoice_ids(None, &json, b.as_bytes());
        assert_eq!(ids("{}"), Some(vec![]));
        assert_eq!(
            ids(r#"{"id":null,"amount":1900,"status":"paid"}"#),
            Some(vec![])
        );
        assert_eq!(ids(r#"{"id":{"$ne":""}}"#), Some(vec![]));
        assert_eq!(ids(r#"{"id":true}"#), Some(vec![]));
        assert_eq!(ids(r#"{"id":"  "}"#), Some(vec![]));
        assert_eq!(ids("{"), None);
        assert_eq!(
            ids(r#"{"id":"inv_1","data":{"invoice_id":"inv_2","id":"inv_1"}}"#),
            Some(vec!["inv_1".to_string(), "inv_2".to_string()])
        );
    }

    /// The Rails lines this unit copies: change them together.
    #[test]
    fn copies_what_rails_declares() {
        let root = std::path::Path::new(crate::original::ROOT);
        let controller = std::fs::read_to_string(
            root.join("packs/billing/app/controllers/credits_controller.rb"),
        )
        .expect("the Rails source");
        for line in [
            "before_action :authenticate_user!, except: :moyasar_callback",
            "before_action :require_billing!, except: :moyasar_callback",
            "skip_before_action :verify_authenticity_token, only: :moyasar_callback",
            "invoice_ids = callback_invoice_ids",
            "purchase = CreditPurchase.find_by(moyasar_invoice_id: invoice_ids) if invoice_ids.any?",
            "Billing::Checkout.new.settle!(purchase) if purchase",
            "head :ok",
            "Rails.logger.error(\"[billing] callback settle failed: #{e.message}\")",
            "head :service_unavailable",
            "[ params[:id], data[:invoice_id], data[:id] ]",
        ] {
            assert!(controller.contains(line), "credits_controller.rb: {line}");
        }
        let routes = std::fs::read_to_string(root.join("config/routes.rb")).expect("routes");
        assert!(routes.contains(
            "post \"moyasar/callback\", action: :moyasar_callback, as: :moyasar_callback"
        ));
    }
}
