//! `POST /credits/moyasar/callback`: CreditsController#moyasar_callback, in SHADOW mode. Rails
//! still answers every call; Rust never writes or answers here.
//!
//! What Rust does beside it: it reads the body as Rails does (`callback_invoice_ids`: `id`,
//! `data[invoice_id]`, `data[id]`, strings or numbers, blanks dropped, duplicates removed; query
//! keys win over the body's), finds the purchases those ids name and their wallet state, lets Rails
//! answer, then reads them again and checks what `Billing::Checkout#settle!` may have done against
//! its rules (`docs/state-machines.md`, Credit purchase):
//!
//! - no purchase: `200`, nothing to settle;
//! - a paid purchase stays as it was;
//! - `503` (Moyasar unreachable): nothing changed;
//! - pending or failed to paid: `200`, `paid_at` set, exactly one `purchase:<id>` ledger entry of
//!   the purchase's credits, reason `purchase`, metadata `{pack, moyasar_invoice_id}`;
//! - pending to failed: `200`, no ledger entry;
//! - unchanged: no ledger entry appeared.
//!
//! Each call logs one line, `front door: moyasar shadow: ok ...` or `... DIFF ...`, to stderr. The
//! check runs after the response has gone out, so it adds no latency. A settle racing this one
//! (the user's `complete` redirect) can log a false DIFF; the log line names the purchase to look
//! at. Moving the answer itself to Rust needs Moyasar's API from Rust (the invoice fetch) and is not
//! done: the money path stays in Rails.

use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::Response;
use serde_json::Value as Json;

use super::billing::Ledger;
use crate::headers;
use crate::original::{self, Original};

/// Kill switch: `RUST_ANYTHING_UNIT_MOYASAR_SHADOW=original` turns the shadow check off (Rails
/// answers either way).
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_MOYASAR_SHADOW";

/// `moyasar_callback_credits_path`.
pub const PATH: &str = "/credits/moyasar/callback";

/// Moyasar's callbacks are small JSON documents; a larger body is forwarded unread.
const MAX_BODY: usize = 64 * 1024;

const PURCHASES_SQL: &str = "SELECT p.id, p.user_id, p.status, p.credits, p.pack, \
     p.moyasar_invoice_id, p.paid_at IS NOT NULL, \
     (SELECT count(*) FROM credit_ledger_entries e WHERE e.idempotency_key = 'purchase:' || p.id), \
     (SELECT count(*) FROM credit_ledger_entries e WHERE e.idempotency_key = 'purchase:' || p.id \
        AND e.user_id = p.user_id AND e.amount = p.credits AND e.reason = 'purchase' \
        AND e.metadata = jsonb_build_object('pack', p.pack, 'moyasar_invoice_id', p.moyasar_invoice_id)) \
     FROM credit_purchases p WHERE p.moyasar_invoice_id = ANY($1) ORDER BY p.id";

/// A purchase and its ledger entry, as the check reads them.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Purchase {
    id: i64,
    user_id: i64,
    status: String,
    credits: i32,
    pack: String,
    invoice: String,
    paid_at: bool,
    /// Ledger entries with the key `purchase:<id>`.
    entries: i64,
    /// Those of them that are what `settle!` grants.
    exact_entries: i64,
}

pub struct Shadow {
    ledger: Ledger,
}

impl Shadow {
    pub fn new(ledger: Ledger) -> Self {
        Self { ledger }
    }

    async fn purchases(&self, ids: &[String]) -> Result<Vec<Purchase>, sqlx::Error> {
        let rows = sqlx::query_as::<
            _,
            (
                i64,
                i64,
                String,
                i32,
                String,
                Option<String>,
                bool,
                i64,
                i64,
            ),
        >(PURCHASES_SQL)
        .bind(ids)
        .fetch_all(self.ledger.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(id, user_id, status, credits, pack, invoice, paid_at, entries, exact)| Purchase {
                    id,
                    user_id,
                    status,
                    credits,
                    pack,
                    invoice: invoice.unwrap_or_default(),
                    paid_at,
                    entries,
                    exact_entries: exact,
                },
            )
            .collect())
    }
}

pub async fn serve(
    shadow: Arc<Shadow>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    if req.method() != Method::POST {
        return original::fallback("moyasar_callback", "method", State(original), req).await;
    }
    let length = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok());
    let readable = !req.headers().contains_key(header::TRANSFER_ENCODING)
        && req.headers().get_all(header::CONTENT_LENGTH).iter().count() <= 1
        && length.is_none_or(|n| n <= MAX_BODY);
    if !readable {
        eprintln!("front door: moyasar shadow: skipped (body not read)");
        return original::fallback("moyasar_callback", "body", State(original), req).await;
    }
    let (parts, body) = req.into_parts();
    let Ok(body) = axum::body::to_bytes(body, MAX_BODY).await else {
        let mut response = Response::new(Body::from(Bytes::new()));
        *response.status_mut() = StatusCode::BAD_REQUEST;
        return response;
    };
    let ids = invoice_ids(parts.uri.query(), &parts.headers, &body);
    let req = Request::from_parts(parts, Body::from(body));
    let Some(ids) = ids else {
        eprintln!("front door: moyasar shadow: skipped (params Rust does not read)");
        return original::fallback("moyasar_callback", "params", State(original), req).await;
    };
    let before = if ids.is_empty() {
        Ok(Vec::new())
    } else {
        shadow.purchases(&ids).await
    };
    let response =
        original::fallback("moyasar_callback", "shadow-only", State(original), req).await;
    let status = response.status().as_u16();
    tokio::spawn(async move {
        let line = match before {
            Err(why) => format!("skipped (reading purchases: {why})"),
            Ok(before) => {
                let after = if before.is_empty() {
                    Ok(Vec::new())
                } else {
                    shadow.purchases(&ids).await
                };
                match after {
                    Err(why) => format!("skipped (reading purchases again: {why})"),
                    Ok(after) => {
                        let diffs = check(status, &before, &after);
                        let names: Vec<String> = before
                            .iter()
                            .map(|p| format!("purchase {}", p.id))
                            .collect();
                        if diffs.is_empty() {
                            format!("ok ids={ids:?} status={status} [{}]", names.join(", "))
                        } else {
                            format!("DIFF ids={ids:?} status={status}: {}", diffs.join("; "))
                        }
                    }
                }
            }
        };
        eprintln!("front door: moyasar shadow: {line}");
    });
    response
}

/// `callback_invoice_ids` as Rails computes it from `params`, or `None` when the request has a
/// shape this reading does not cover (Rails then answers alone, unchecked).
pub(crate) fn invoice_ids(
    query: Option<&str>,
    headers: &HeaderMap,
    body: &[u8],
) -> Option<Vec<String>> {
    let mut params = Params::default();
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|v| {
            v.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        });
    match content_type.as_deref() {
        _ if body.is_empty() => {}
        Some("application/json") => params.json(body)?,
        Some("application/x-www-form-urlencoded") => {
            params.form(std::str::from_utf8(body).ok()?)?;
        }
        _ => return None,
    }
    // `request_parameters.merge(query_parameters)`: the query's keys win.
    if let Some(query) = query {
        let mut from_query = Params::default();
        from_query.form(query)?;
        params.overlay(from_query);
    }
    let mut ids = Vec::new();
    for id in [params.id, params.data_invoice_id, params.data_id]
        .into_iter()
        .flatten()
    {
        // `compact_blank`: whitespace-only strings are blank too.
        if id.chars().all(char::is_whitespace) || ids.contains(&id) {
            continue;
        }
        ids.push(id);
    }
    Some(ids)
}

/// The three values `callback_invoice_ids` reads. `None` is a missing key or a value Rails drops
/// (not a String or Numeric).
#[derive(Default)]
struct Params {
    id: Option<String>,
    data_invoice_id: Option<String>,
    data_id: Option<String>,
    /// Whether the source had `data` at all (then its hash replaces the other's).
    has_data: bool,
    has_id: bool,
}

impl Params {
    fn overlay(&mut self, top: Params) {
        if top.has_id {
            self.id = top.id;
            self.has_id = true;
        }
        if top.has_data {
            self.data_invoice_id = top.data_invoice_id;
            self.data_id = top.data_id;
            self.has_data = true;
        }
    }

    fn json(&mut self, body: &[u8]) -> Option<()> {
        let Json::Object(map) = serde_json::from_slice::<Json>(body).ok()? else {
            // An array is wrapped as `_json`: no `id` or `data`.
            return Some(());
        };
        if let Some(id) = map.get("id") {
            self.has_id = true;
            self.id = json_id(id)?;
        }
        if let Some(data) = map.get("data") {
            self.has_data = true;
            if let Json::Object(data) = data {
                self.data_invoice_id = match data.get("invoice_id") {
                    Some(v) => json_id(v)?,
                    None => None,
                };
                self.data_id = match data.get("id") {
                    Some(v) => json_id(v)?,
                    None => None,
                };
            }
        }
        Some(())
    }

    /// Rack's form parsing for the keys that matter; any other spelling of `id` or `data` (arrays,
    /// deeper nesting, `data` as both a string and a hash) is left unread.
    fn form(&mut self, text: &str) -> Option<()> {
        for pair in text.split('&').filter(|p| !p.is_empty()) {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let key = String::from_utf8(headers::form_decode(key)?).ok()?;
            let value = String::from_utf8(headers::form_decode(value)?).ok()?;
            match key.as_str() {
                "id" => {
                    self.has_id = true;
                    self.id = Some(value);
                }
                "data[invoice_id]" => {
                    self.has_data = true;
                    self.data_invoice_id = Some(value);
                }
                "data[id]" => {
                    self.has_data = true;
                    self.data_id = Some(value);
                }
                other if other.starts_with("id[") || other.starts_with("data") => return None,
                _ => {}
            }
        }
        Some(())
    }
}

/// A JSON value as `id.is_a?(String) || id.is_a?(Numeric)` then `to_s` keeps it: `Some(None)`
/// when Rails drops it, `None` for a float (Ruby prints those its own way).
fn json_id(value: &Json) -> Option<Option<String>> {
    match value {
        Json::String(s) => Some(Some(s.clone())),
        Json::Number(n) if n.is_i64() || n.is_u64() => Some(Some(n.to_string())),
        Json::Number(_) => None,
        _ => Some(None),
    }
}

/// What `settle!` may have done between `before` and `after`, against its rules.
fn check(status: u16, before: &[Purchase], after: &[Purchase]) -> Vec<String> {
    let mut diffs = Vec::new();
    if status != 200 && status != 503 {
        diffs.push(format!("Rails answered {status}, not 200 or 503"));
    }
    if before.is_empty() {
        if status != 200 {
            diffs.push("no purchase, yet not 200".into());
        }
        return diffs;
    }
    let changed: Vec<i64> = before
        .iter()
        .filter(|b| after.iter().find(|a| a.id == b.id) != Some(*b))
        .map(|b| b.id)
        .collect();
    if changed.len() > 1 {
        diffs.push(format!("more than one purchase changed: {changed:?}"));
    }
    for b in before {
        let Some(a) = after.iter().find(|a| a.id == b.id) else {
            diffs.push(format!("purchase {} is gone", b.id));
            continue;
        };
        let fixed = a.user_id == b.user_id
            && a.credits == b.credits
            && a.pack == b.pack
            && a.invoice == b.invoice;
        if !fixed {
            diffs.push(format!(
                "purchase {}: user, credits, pack or invoice changed",
                b.id
            ));
        }
        if a == b {
            continue;
        }
        if status == 503 {
            diffs.push(format!(
                "purchase {}: changed although Rails answered 503",
                b.id
            ));
            continue;
        }
        match (b.status.as_str(), a.status.as_str()) {
            ("paid", _) => diffs.push(format!("purchase {}: paid, yet changed", b.id)),
            (_, "paid") => {
                if !a.paid_at {
                    diffs.push(format!("purchase {}: paid without paid_at", b.id));
                }
                if a.entries != 1 || a.exact_entries != 1 {
                    diffs.push(format!(
                        "purchase {}: paid with {} ledger entries ({} as settle! grants), not 1",
                        b.id, a.entries, a.exact_entries
                    ));
                }
                if b.entries > a.entries {
                    diffs.push(format!("purchase {}: a ledger entry disappeared", b.id));
                }
            }
            ("pending", "failed") => {
                if a.entries != b.entries {
                    diffs.push(format!("purchase {}: failed with a new ledger entry", b.id));
                }
            }
            (from, to) => diffs.push(format!("purchase {}: {from} -> {to}", b.id)),
        }
    }
    diffs
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn json_headers() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        headers
    }

    fn form_headers() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        headers
    }

    #[test]
    fn reads_the_invoice_ids_as_callback_invoice_ids() {
        let ids = |q: Option<&str>, h: &HeaderMap, b: &str| invoice_ids(q, h, b.as_bytes());
        let json = json_headers();
        assert_eq!(
            ids(None, &json, r#"{"id":"inv_1"}"#),
            Some(vec!["inv_1".into()])
        );
        assert_eq!(
            ids(
                None,
                &json,
                r#"{"type":"payment_paid","data":{"invoice_id":4242,"id":"pay_1"}}"#
            ),
            Some(vec!["4242".into(), "pay_1".into()])
        );
        assert_eq!(
            ids(
                None,
                &json,
                r#"{"id":"a","data":{"invoice_id":"a","id":" "}}"#
            ),
            Some(vec!["a".into()])
        );
        assert_eq!(ids(None, &json, r#"{"id":["a"],"data":"x"}"#), Some(vec![]));
        assert_eq!(ids(None, &json, r#"[1,2]"#), Some(vec![]));
        assert_eq!(ids(None, &json, r#"{"id":1.5}"#), None);
        assert_eq!(ids(None, &json, "not json"), None);
        assert_eq!(
            ids(Some("id=q"), &json, r#"{"id":"b"}"#),
            Some(vec!["q".into()])
        );
        let form = form_headers();
        assert_eq!(
            ids(None, &form, "id=inv%5F1&data%5Binvoice_id%5D=x+y"),
            Some(vec!["inv_1".into(), "x y".into()])
        );
        assert_eq!(ids(None, &form, "id[]=a"), None);
        assert_eq!(ids(None, &form, "data=a"), None);
        assert_eq!(
            ids(Some("id=q"), &HeaderMap::new(), ""),
            Some(vec!["q".into()])
        );
        assert_eq!(ids(None, &HeaderMap::new(), "id=a"), None);
    }

    fn purchase(status: &str, entries: i64) -> Purchase {
        Purchase {
            id: 1,
            user_id: 2,
            status: status.into(),
            credits: 100,
            pack: "credits_100".into(),
            invoice: "inv".into(),
            paid_at: status == "paid",
            entries,
            exact_entries: entries,
        }
    }

    /// Whether `check` finds a difference for one purchase.
    fn differs(status: u16, before: &Purchase, after: &Purchase) -> bool {
        !check(
            status,
            std::slice::from_ref(before),
            std::slice::from_ref(after),
        )
        .is_empty()
    }

    #[test]
    fn checks_settle_against_its_rules() {
        let pending = purchase("pending", 0);
        let paid = purchase("paid", 1);
        let failed = purchase("failed", 0);
        assert!(check(200, &[], &[]).is_empty());
        assert!(!check(503, &[], &[]).is_empty());
        assert!(!differs(200, &pending, &paid));
        assert!(!differs(200, &failed, &paid));
        assert!(!differs(200, &pending, &failed));
        assert!(!differs(200, &paid, &paid));
        assert!(!differs(503, &pending, &pending));
        assert!(differs(503, &pending, &paid));
        assert!(differs(200, &paid, &failed));
        assert!(differs(200, &failed, &pending));
        assert!(differs(500, &pending, &pending));
        let mut twice = paid.clone();
        twice.entries = 2;
        assert!(differs(200, &pending, &twice));
        let mut wrong = paid.clone();
        wrong.exact_entries = 0;
        assert!(differs(200, &pending, &wrong));
        let mut no_paid_at = paid;
        no_paid_at.paid_at = false;
        assert!(differs(200, &pending, &no_paid_at));
        let mut appeared = pending.clone();
        appeared.entries = 1;
        assert!(differs(200, &pending, &appeared));
    }
}
