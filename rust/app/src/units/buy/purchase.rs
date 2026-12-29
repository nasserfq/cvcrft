//! `POST /credits/purchase`: CreditsController#purchase with `Billing::Checkout#start!`
//! (packs/billing), for a signed-in user billing is on for (else Rails' 404, `require_billing!`).
//!
//! In Rails' order: the forgery check (Rails answers a failure), `rate_limit_per_user`
//! `purchase` (5 a minute per user: past it, `redirect_back` with "too many requests"), the pack
//! (`Billing.pack(params[:pack])`: unknown, "that pack doesn't exist" and `/credits`), the pending
//! `credit_purchases` row (`create!`), Moyasar's invoice (`create_invoice`: the Arabic description
//! and the complete, back and callback URLs on the request's host), the invoice's id and URL saved
//! on the row (`update!`, only what changed), then the redirect to the checkout URL. A failure
//! after the row exists marks it `failed` (`update_columns`) and is raised again: Moyasar's error
//! gets "couldn't open the payment page" and `/credits`, anything else Rails' 500. With no Rails, a
//! Moyasar Rust cannot reach (refused, timed out, reset, TLS) gets the same alert, not the 500.
//!
//! The one answer Rust does not reproduce: an invoice whose `id` or `url` Moyasar sends as a JSON
//! float, list or object (Rails stores Ruby's printout of it and redirects there): Rust marks the
//! purchase failed and answers 500, and logs `DIFF`. Moyasar sends strings.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::Value as Json;

use super::moyasar::{Answer, Moyasar, Rb, Unstored};
use super::{Buy, back_location, rate_limit_key};
use crate::effects::pg::timestamp;
use crate::effects::sentry_report::{RubyError, Scope};
use crate::original::{self, Original};
use crate::rails_session::SessionUser;
use crate::units::billing::PACKS;
use crate::units::html::{Format, Visit};
use crate::units::writes::{self, Csrf, Write};

/// The unit's name in the front door's log (`<name> off: <why>` when it cannot load).
pub const PURCHASE_SWITCH: &str = "RUST_ANYTHING_UNIT_CREDITS_PURCHASE";
pub const PURCHASE_PATH: &str = "/credits/purchase";

/// `rate_limit_per_user to: 5, within: 1.minute, only: :purchase, name: "purchase"`.
const LIMIT: i64 = 5;
const WITHIN: Duration = Duration::from_secs(60);

/// What the purchase and complete units load at start, besides `Buy`.
pub struct Payments {
    pub(super) buy: Arc<Buy>,
    pub(super) moyasar: Moyasar,
}

impl Payments {
    pub fn load(buy: Arc<Buy>, env: &impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        Ok(Self {
            buy,
            moyasar: Moyasar::from_env(env)?,
        })
    }

    /// The signed-in user billing is on for, the locale settled: `Err(answer)` for Rails' 404
    /// (billing off), `Ok(None)` when Rails should answer.
    pub(super) async fn billing_user(
        &self,
        visit: &mut Visit,
        user: &crate::rails_session::WardenUser,
        switch: &str,
    ) -> Result<Option<SessionUser>, Response> {
        let Ok(Some(user)) = self
            .buy
            .db
            .session_user(user)
            .await
            .map_err(|why| eprintln!("front door: {switch}: finding the user: {why}"))
        else {
            return Ok(None);
        };
        let Some(off) = self.buy.billing.off_for(&user.email) else {
            return Ok(None);
        };
        if visit.sign_in_as(user.id, &user.locale).await.is_none() {
            return Ok(None);
        }
        if off {
            return Err(self.buy.not_found(visit));
        }
        Ok(Some(user))
    }

    /// `Rails.logger.error(line)`: the log line, and Sentry's log item when it sends.
    pub(super) fn log_error(&self, scope: &Scope<'_>, switch: &str, line: &str) {
        eprintln!("front door: {switch}: {line}");
        if let Some(reporter) = self.moyasar.reporter() {
            reporter.log_error(scope, line);
        }
    }

    /// An exception the action does not rescue: Rails' 500 page, and the error event
    /// sentry-rails sends when Sentry sends.
    pub(super) fn raised(
        &self,
        scope: &Scope<'_>,
        switch: &str,
        visit: &Visit,
        error: &RubyError,
    ) -> Response {
        eprintln!("front door: {switch}: {error}");
        if let Some(reporter) = self.moyasar.reporter() {
            reporter.exception(scope, error);
        }
        self.buy.server_error(visit)
    }
}

/// What a database error raises in Rails, as near as Rust can name it.
pub(super) fn db_error(why: &sqlx::Error) -> RubyError {
    RubyError::new(
        "ActiveRecord::StatementInvalid",
        format!("PG::Error: {why}"),
    )
}

/// What `Hash#fetch(key)` raises on Moyasar's answer (`Rb::fetch`'s class).
fn fetch_error(class: &str, key: &str, invoice: &Rb) -> RubyError {
    match class {
        "KeyError" => RubyError::new("KeyError", format!("key not found: \"{key}\"")),
        "TypeError" => RubyError::new("TypeError", "no implicit conversion of String into Integer"),
        _ => RubyError::new(
            "NoMethodError",
            format!("undefined method `fetch' for {}", receiver(invoice)),
        ),
    }
}

/// How Ruby 3.3's NoMethodError names a receiver.
pub(super) fn receiver(value: &Rb) -> &'static str {
    match value {
        Rb::Nil => "nil",
        Rb::True => "true",
        Rb::False => "false",
        Rb::Int(_) => "an instance of Integer",
        Rb::Float(_) => "an instance of Float",
        Rb::Str(_) => "an instance of String",
        Rb::Array(_) => "an instance of Array",
        Rb::Hash(_) => "an instance of Hash",
    }
}

pub async fn serve_purchase(
    payments: Arc<Payments>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let headers = req.headers().clone();
    let (write, sent) = match writes::read(req, payments.buy.site.keys(), Csrf::Always).await {
        Ok(read) => read,
        Err(why) => return (StatusCode::PAYLOAD_TOO_LARGE, why).into_response(),
    };
    if let Some(write) = write
        && let Some(response) = purchase(&payments, write, &headers).await
    {
        return response;
    }
    original::fallback(
        "buy/purchase",
        "declined",
        State(original),
        sent.into_request(),
    )
    .await
}

async fn purchase(
    payments: &Payments,
    mut write: Write,
    headers: &axum::http::HeaderMap,
) -> Option<Response> {
    let buy = &payments.buy;
    if write.visit.path != PURCHASE_PATH
        || write.method != Method::POST
        || !matches!(write.visit.format, Format::Html | Format::Json)
        || write.analytics.unknown()
    {
        return None;
    }
    let user = match payments
        .billing_user(&mut write.visit, &write.user, PURCHASE_SWITCH)
        .await
    {
        Ok(user) => user?,
        Err(not_found) => return Some(not_found),
    };
    // `Billing.pack(params[:pack])`: `PACKS[id.to_s]`; a list or hash prints as no pack's id.
    let pack = match write.params.get("pack") {
        Some(Json::String(id)) => PACKS.iter().find(|(pack, _, _)| pack == id).copied(),
        _ => None,
    };
    // The invoice's description, always in Arabic.
    let pack = match pack {
        Some((id, credits, halalas)) => {
            let description = buy
                .site
                .views
                .text_with(
                    "ar",
                    "billing.invoice_description",
                    &[("credits", credits.to_string())],
                )
                .ok()?;
            Some((id, credits, halalas, description))
        }
        None => None,
    };
    // JSON gets the same redirects as HTML, the checkout's too (`redirect_to` and its alerts do
    // not look at the format); a JSON body's `pack` is read as a form's.
    let back = back_location(headers, &write.base_url);
    let key = rate_limit_key("credits", "purchase", user.id)?;
    // The request's trace, as Rails' Sentry middleware starts it.
    let trace = payments.moyasar.trace(headers)?;
    let request_id = write.visit.request_id();
    let scope = Scope {
        trace: &trace,
        transaction: "CreditsController#purchase",
        method: "POST",
        url: format!("{}{PURCHASE_PATH}", write.base_url),
        headers,
        request_id: request_id.to_str().unwrap_or_default(),
    };
    let now = SystemTime::now();

    let count = match buy.count(&key, WITHIN, now).await {
        Ok(Some(count)) => count,
        Ok(None) => {
            let error = RubyError::new("TypeError", "a rate-limit entry Rust does not read");
            return Some(payments.raised(&scope, PURCHASE_SWITCH, &write.visit, &error));
        }
        Err(why) => {
            return Some(payments.raised(&scope, PURCHASE_SWITCH, &write.visit, &db_error(&why)));
        }
    };
    let Write {
        visit,
        base_url,
        analytics,
        ..
    } = write;
    let locale = visit.locale;
    if count > LIMIT {
        let text = buy.text(locale, "ux_i18n.rate_limited");
        if visit.format == Format::Json {
            let body = crate::rails_session::as_json_encode(&serde_json::json!({ "error": text }));
            return visit.respond_json_status(&buy.site, body, StatusCode::TOO_MANY_REQUESTS);
        }
        return Some(buy.redirect_to(visit, "alert", text, &back));
    }
    let Some((pack, credits, halalas, description)) = pack else {
        let text = buy.text(locale, "billing.unknown_pack");
        return Some(buy.redirect(visit, &base_url, "alert", text, "/credits"));
    };

    let pool = buy.ledger.pool();
    let created = timestamp(SystemTime::now());
    let inserted = sqlx::query_scalar::<_, i64>(
        "INSERT INTO \"credit_purchases\" (\"user_id\", \"pack\", \"credits\", \"amount_halalas\", \
         \"currency\", \"status\", \"moyasar_invoice_id\", \"checkout_url\", \"paid_at\", \
         \"created_at\", \"updated_at\") VALUES ($1, $2, $3, $4, 'SAR', 'pending', NULL, NULL, \
         NULL, $5::timestamp, $5::timestamp) RETURNING \"id\"",
    )
    .bind(user.id)
    .bind(pack)
    .bind(credits)
    .bind(halalas)
    .bind(&created)
    .fetch_one(pool)
    .await;
    let id = match inserted {
        Ok(id) => id,
        Err(why) => {
            return Some(payments.raised(&scope, PURCHASE_SWITCH, &visit, &db_error(&why)));
        }
    };
    let body = serde_json::json!({
        "amount": halalas,
        "currency": "SAR",
        "description": description,
        "success_url": format!("{base_url}/credits/complete?purchase_id={id}"),
        "back_url": format!("{base_url}/credits"),
        "callback_url": format!("{base_url}/credits/moyasar/callback"),
    })
    .to_string();

    let invoice = match payments.moyasar.create_invoice(body, &trace).await {
        Answer::Data(invoice) => invoice,
        Answer::Error(why) => {
            if let Err(error) = mark_failed(payments, id).await {
                return Some(payments.raised(&scope, PURCHASE_SWITCH, &visit, &error));
            }
            let line = format!("[billing] checkout failed: {why}");
            payments.log_error(&scope, PURCHASE_SWITCH, &line);
            let text = buy.text(locale, "billing.checkout_failed");
            return Some(buy.redirect(visit, &base_url, "alert", text, "/credits"));
        }
        Answer::Raised(error) => {
            // `update_columns` in the rescue: its own failure would replace the exception.
            let error = match mark_failed(payments, id).await {
                Ok(()) if unreachable(&error) => {
                    // Moyasar could not be reached (refused, timed out, reset, TLS): the same
                    // "couldn't open the payment page" alert as its own errors, not the 500.
                    let line = format!("[billing] checkout failed: {error}");
                    payments.log_error(&scope, PURCHASE_SWITCH, &line);
                    let text = buy.text(locale, "billing.checkout_failed");
                    return Some(buy.redirect(visit, &base_url, "alert", text, "/credits"));
                }
                Ok(()) => error,
                Err(failed) => failed.caused_by(error),
            };
            return Some(payments.raised(&scope, PURCHASE_SWITCH, &visit, &error));
        }
    };
    // `invoice.fetch("id")`, `invoice.fetch("url")`, then `update!` of both.
    let saved = match (invoice.fetch("id"), invoice.fetch("url")) {
        (Ok(invoice_id), Ok(url)) => match (invoice_id.to_column(), url.to_column()) {
            (Ok(invoice_id), Ok(url)) => save_invoice(payments, id, invoice_id, url).await,
            (a, b) => {
                if a == Err(Unstored::Unported) || b == Err(Unstored::Unported) {
                    eprintln!(
                        "front door: {PURCHASE_SWITCH}: DIFF purchase {id}: Moyasar's invoice id \
                         or url is not a string, number or nil; Rails would store its printout"
                    );
                    Err(RubyError::new(
                        "RuntimeError",
                        "front door: Moyasar's invoice id or url is not a string, number or nil",
                    ))
                } else {
                    // Text Postgres refuses (a NUL, bytes that are not UTF-8).
                    Err(RubyError::new(
                        "ActiveRecord::StatementInvalid",
                        "PG::CharacterNotInRepertoire: ERROR:  invalid byte sequence",
                    ))
                }
            }
        },
        (Err(raise), _) => Err(fetch_error(raise, "id", &invoice)),
        (_, Err(raise)) => Err(fetch_error(raise, "url", &invoice)),
    };
    let url = match saved {
        Ok(url) => url,
        Err(error) => {
            let error = match mark_failed(payments, id).await {
                Ok(()) => error,
                Err(failed) => failed.caused_by(error),
            };
            return Some(payments.raised(&scope, PURCHASE_SWITCH, &visit, &error));
        }
    };
    analytics.track(
        user.id,
        "credits_checkout_started",
        serde_json::json!({"pack": pack, "credits": credits}),
    );
    // `redirect_to purchase.checkout_url, allow_other_host: true`.
    match url
        .as_deref()
        .and_then(|url| redirect_location(url, &base_url))
    {
        Some(location) if location.contains('\x7f') => {
            // Rails sends a DEL in the header; the http crate refuses to.
            eprintln!("front door: {PURCHASE_SWITCH}: DIFF purchase {id}: Location {location:?}");
            let error = RubyError::new(
                "RuntimeError",
                "front door: a DEL in the checkout URL, which Rails would send",
            );
            Some(payments.raised(&scope, PURCHASE_SWITCH, &visit, &error))
        }
        Some(location) => {
            let error = buy.server_error(&visit);
            Some(visit.redirect(&buy.site, &location).unwrap_or(error))
        }
        None => {
            // `redirect_to nil` or an unsafe URL: ActionControllerError, UnsafeRedirectError.
            let error = match &url {
                None => RubyError::new(
                    "ActionController::ActionControllerError",
                    "Cannot redirect to nil!",
                ),
                Some(url) => RubyError::new(
                    "ActionController::Redirecting::UnsafeRedirectError",
                    format!("The redirect URL {url} contains one or more invalid characters"),
                ),
            };
            Some(payments.raised(&scope, PURCHASE_SWITCH, &visit, &error))
        }
    }
}

/// Net::HTTP's errors for a Moyasar it could not reach or that hung up (`moyasar::net_error`),
/// which the user can only retry: answered as `MoyasarClient::Error` is.
fn unreachable(error: &RubyError) -> bool {
    matches!(
        error.class(),
        "Net::OpenTimeout"
            | "Net::ReadTimeout"
            | "Errno::ECONNREFUSED"
            | "Errno::ECONNRESET"
            | "EOFError"
            | "SocketError"
            | "Socket::ResolutionError"
            | "OpenSSL::SSL::SSLError"
    )
}

/// `purchase.update!(moyasar_invoice_id:, checkout_url:)` on the new row (both nil before): only
/// the changed columns and `updated_at`, nothing when neither changed. The checkout URL as saved.
async fn save_invoice(
    payments: &Payments,
    id: i64,
    invoice_id: Option<String>,
    url: Option<String>,
) -> Result<Option<String>, RubyError> {
    if invoice_id.is_none() && url.is_none() {
        return Ok(None);
    }
    sqlx::query(
        "UPDATE \"credit_purchases\" SET \
         \"moyasar_invoice_id\" = CASE WHEN $2 THEN $3 ELSE \"moyasar_invoice_id\" END, \
         \"checkout_url\" = CASE WHEN $4 THEN $5 ELSE \"checkout_url\" END, \
         \"updated_at\" = $6::timestamp WHERE \"credit_purchases\".\"id\" = $1",
    )
    .bind(id)
    .bind(invoice_id.is_some())
    .bind(&invoice_id)
    .bind(url.is_some())
    .bind(&url)
    .bind(timestamp(SystemTime::now()))
    .execute(payments.buy.ledger.pool())
    .await
    .map_err(|e| db_error(&e))?;
    Ok(url)
}

/// `purchase.update_columns(status: "failed", updated_at: Time.current)`. `Err` when it failed
/// (Rails raises that error instead).
async fn mark_failed(payments: &Payments, id: i64) -> Result<(), RubyError> {
    let done = sqlx::query(
        "UPDATE \"credit_purchases\" SET \"status\" = 'failed', \"updated_at\" = $2::timestamp \
         WHERE \"credit_purchases\".\"id\" = $1",
    )
    .bind(id)
    .bind(timestamp(SystemTime::now()))
    .execute(payments.buy.ledger.pool())
    .await;
    match done {
        Ok(_) => Ok(()),
        Err(why) => {
            eprintln!("front door: {PURCHASE_SWITCH}: marking purchase {id} failed: {why}");
            Err(db_error(&why))
        }
    }
}

/// `_compute_redirect_to_location` for a String, `.delete("\0\r\n")`, then
/// `_ensure_url_is_http_header_safe`: `None` where Rails raises. A URL with a scheme (or `//`)
/// stays as it is, anything else goes after `request.protocol + request.host_with_port`.
fn redirect_location(url: &str, base_url: &str) -> Option<String> {
    let location = if has_scheme(url) {
        url.to_string()
    } else {
        format!("{base_url}{url}")
    };
    let location: String = location
        .chars()
        .filter(|c| !matches!(c, '\0' | '\r' | '\n'))
        .collect();
    if location
        .chars()
        .any(|c| matches!(c, '\x00'..='\x08' | '\x0a'..='\x1f'))
    {
        return None;
    }
    Some(location)
}

/// `/\A([a-z][a-z\d\-+.]*:|\/\/).*/i`: with `/i`, Onigmo also takes `ſ` (s) and the Kelvin sign
/// (k) for letters.
fn has_scheme(url: &str) -> bool {
    if url.starts_with("//") {
        return true;
    }
    let letter = |c: char| c.is_ascii_alphabetic() || c == '\u{17f}' || c == '\u{212a}';
    let mut chars = url.chars();
    if !chars.next().is_some_and(letter) {
        return false;
    }
    for c in chars {
        if c == ':' {
            return true;
        }
        if !(letter(c) || c.is_ascii_digit() || matches!(c, '-' | '+' | '.')) {
            return false;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirects_as_redirect_to_does() {
        let base = "https://seera.test";
        let r = |url| redirect_location(url, base);
        assert_eq!(
            r("https://checkout.moyasar.com/invoices/x").as_deref(),
            Some("https://checkout.moyasar.com/invoices/x")
        );
        assert_eq!(r("//cdn.test/x").as_deref(), Some("//cdn.test/x"));
        assert_eq!(r("/credits").as_deref(), Some("https://seera.test/credits"));
        assert_eq!(r("pay").as_deref(), Some("https://seera.testpay"));
        assert_eq!(r("").as_deref(), Some("https://seera.test"));
        assert_eq!(r("a+b.c-d:x").as_deref(), Some("a+b.c-d:x"));
        assert_eq!(r("1a:x").as_deref(), Some("https://seera.test1a:x"));
        assert_eq!(r("https://x/\r\na").as_deref(), Some("https://x/a"));
        assert_eq!(r("https://x/\x01"), None);
        assert_eq!(r("https://x/\ta").as_deref(), Some("https://x/\ta"));
    }

    /// A Moyasar nobody answers (the port closed) raises what Net::HTTP raises, and the checkout
    /// answers it with the alert, not the 500; an exception of Rust's own stays the 500.
    #[tokio::test]
    async fn an_unreachable_moyasar_is_the_checkout_alert() {
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bound");
        let port = closed.local_addr().expect("addr").port();
        drop(closed);
        let env = move |name: &str| match name {
            "MOYASAR_SECRET_KEY" => Some("sk_test".to_string()),
            "MOYASAR_API_URL" => Some(format!("http://127.0.0.1:{port}/v1")),
            "RAILS_ENV" => Some("production".to_string()),
            _ => None,
        };
        let moyasar = Moyasar::from_env(&env).expect("loads");
        let trace = moyasar
            .trace(&axum::http::HeaderMap::new())
            .expect("a trace");
        let Answer::Raised(refused) = moyasar.create_invoice("{}".into(), &trace).await else {
            panic!("not raised");
        };
        assert!(unreachable(&refused), "{refused}");
        for class in [
            "Net::OpenTimeout",
            "Net::ReadTimeout",
            "EOFError",
            "Errno::ECONNRESET",
        ] {
            assert!(unreachable(&RubyError::new(class, "x")), "{class}");
        }
        assert!(!unreachable(&RubyError::new("NoMethodError", "x")));
        assert!(!unreachable(&RubyError::new("KeyError", "x")));
    }
}
