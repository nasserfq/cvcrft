//! `GET /credits/complete`: CreditsController#complete with `Billing::Checkout#settle!`
//! (packs/billing), for a signed-in user billing is on for (else Rails' 404, `require_billing!`).
//!
//! The user's purchase (`find`, else 404), then `settle!`: nothing more for a paid one
//! or one without an invoice; else the invoice read back (`fetch_invoice`) and, as Ruby compares
//! it, an expired, failed or cancelled invoice of this purchase marks a pending one `failed`, and a
//! paid one for this id, amount and currency grants the credits once (`purchase:<id>`, the
//! purchase's row locked, then the user's) and marks it `paid`. Then the purchase read again: paid
//! gets "payment received" with its credits, anything else (Moyasar's error too) "not received
//! yet", and `/credits`.

use std::sync::Arc;
use std::time::SystemTime;

use axum::extract::{Request, State};
use axum::response::Response;

use super::moyasar::{Answer, Rb};
use super::purchase::{Payments, db_error, receiver};
use crate::effects::pg::timestamp;
use crate::effects::posthog::{Analytics, RequestFacts};
use crate::effects::sentry::RequestTrace;
use crate::effects::sentry_report::{RubyError, Scope};
use crate::original::{self, Original};
use crate::units::billing;
use crate::units::html::Visit;
/// Kill switch: `RUST_ANYTHING_UNIT_CREDITS_COMPLETE=original` leaves the return from the checkout to Rails.
pub const COMPLETE_SWITCH: &str = "RUST_ANYTHING_UNIT_CREDITS_COMPLETE";

pub const COMPLETE_PATH: &str = "/credits/complete";

/// `Checkout::UNPAID_FINAL_STATUSES`.
const UNPAID_FINAL_STATUSES: [&str; 4] = ["expired", "failed", "canceled", "cancelled"];

/// `CreditPurchase::STATUSES`.
const STATUSES: [&str; 3] = ["pending", "paid", "failed"];

/// The purchase as `complete` (and the callback, `super::callback`) reads it.
pub(super) struct Purchase {
    pub(super) id: i64,
    pack: String,
    credits: i32,
    amount_halalas: i32,
    currency: String,
    status: String,
    pub(super) moyasar_invoice_id: Option<String>,
}

/// The columns `Purchase::from_row` reads: id, pack, credits, amount_halalas, currency, status,
/// moyasar_invoice_id.
pub(super) type PurchaseRow = (i64, String, i32, i32, String, String, Option<String>);

impl Purchase {
    pub(super) fn from_row(row: PurchaseRow) -> Self {
        let (id, pack, credits, amount_halalas, currency, status, moyasar_invoice_id) = row;
        Self {
            id,
            pack,
            credits,
            amount_halalas,
            currency,
            status,
            moyasar_invoice_id,
        }
    }

    /// `validates :pack, :credits, :amount_halalas, :currency, presence: true` and the status's
    /// inclusion: what `update!` checks before writing.
    pub(super) fn valid(&self) -> bool {
        !self.pack.chars().all(char::is_whitespace)
            && !self.currency.chars().all(char::is_whitespace)
            && STATUSES.contains(&self.status.as_str())
    }

    pub(super) fn paid(&self) -> bool {
        self.status == "paid"
    }
}

pub async fn serve_complete(
    payments: Arc<Payments>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    if let Some(read) = read_complete(&payments, &req)
        && let Some(trace) = payments.moyasar.trace(req.headers())
        && let Some(response) = complete(&payments, read, &trace, req.headers()).await
    {
        return response;
    }
    original::fallback("buy/complete", "declined", State(original), req).await
}

/// The visit, its user, `request.base_url`, the purchase id and what `track_event` sends, as
/// `complete` reads them.
type CompleteVisit = (
    Visit,
    crate::rails_session::WardenUser,
    String,
    i64,
    Analytics,
);

fn read_complete(payments: &Payments, req: &Request) -> Option<CompleteVisit> {
    let keys = payments.buy.site.keys();
    let (visit, warden) = Visit::read_signed_in_with(req, keys, &["purchase_id"])?;
    if visit.path != COMPLETE_PATH {
        return None;
    }
    let base_url = crate::units::html::base_url(req.headers())?;
    // `find(params[:purchase_id])` for plain decimal ids; anything else Rails casts its own way.
    let id: i64 = match visit.param("purchase_id")? {
        Some(text)
            if (1..=18).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit()) =>
        {
            text.parse().ok()?
        }
        _ => return None,
    };
    let analytics = Analytics::read(&RequestFacts {
        headers: req.headers(),
        method: req.method().as_str(),
        path: req.uri().path(),
        query: req.uri().query(),
        base_url: &base_url,
        peer: req
            .extensions()
            .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
            .map(|info| info.0.ip()),
    });
    if analytics.unknown() {
        return None;
    }
    Some((visit, warden, base_url, id, analytics))
}

async fn complete(
    payments: &Payments,
    read: CompleteVisit,
    trace: &RequestTrace<'_>,
    headers: &axum::http::HeaderMap,
) -> Option<Response> {
    let buy = &payments.buy;
    let (mut visit, warden, base_url, id, analytics) = read;
    let request_id = visit.request_id();
    let scope = Scope {
        trace,
        transaction: "CreditsController#complete",
        method: if visit.head() { "HEAD" } else { "GET" },
        url: format!("{base_url}{COMPLETE_PATH}"),
        headers,
        request_id: request_id.to_str().unwrap_or_default(),
    };
    let user = match payments
        .billing_user(&mut visit, &warden, COMPLETE_SWITCH)
        .await
    {
        Ok(user) => user?,
        Err(not_found) => return Some(not_found),
    };
    let pool = buy.ledger.pool();
    let row = sqlx::query_as(
        "SELECT \"id\", \"pack\", \"credits\", \"amount_halalas\", \"currency\", \"status\", \
         \"moyasar_invoice_id\" FROM \"credit_purchases\" \
         WHERE \"credit_purchases\".\"user_id\" = $1 AND \"credit_purchases\".\"id\" = $2 LIMIT 1",
    )
    .bind(user.id)
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(|why| eprintln!("front door: {COMPLETE_SWITCH}: purchase {id}: {why}"))
    .ok()?;
    let Some(purchase) = row.map(Purchase::from_row) else {
        return Some(buy.not_found(&visit));
    };
    // A row `update!` would refuse: Rails raises where Rust cannot tell what it prints.
    if !purchase.valid() {
        return None;
    }
    let locale = visit.locale;
    let pending = |visit| {
        let text = buy.text(locale, "billing.purchase_pending");
        Some(buy.redirect(visit, &base_url, "alert", text, "/credits"))
    };
    let invoice_id = match &purchase.moyasar_invoice_id {
        Some(invoice_id) if !purchase.paid() && !invoice_id.chars().all(char::is_whitespace) => {
            invoice_id.clone()
        }
        _ => {
            let paid = Paid(&analytics, user.id);
            return Some(finish(payments, &scope, visit, &base_url, id, paid).await);
        }
    };
    match settle(
        payments,
        &scope,
        &purchase,
        &invoice_id,
        trace,
        COMPLETE_SWITCH,
    )
    .await
    {
        Settled::Done => {
            let paid = Paid(&analytics, user.id);
            Some(finish(payments, &scope, visit, &base_url, id, paid).await)
        }
        Settled::MoyasarError(why) => {
            let line = format!("[billing] settle failed: {why}");
            payments.log_error(&scope, COMPLETE_SWITCH, &line);
            pending(visit)
        }
        Settled::Raised(error) => Some(payments.raised(&scope, COMPLETE_SWITCH, &visit, &error)),
    }
}

/// Who `track_event("credits_purchased")` names, for a paid purchase.
struct Paid<'a>(&'a Analytics, i64);

/// `purchase.reload.paid?` and the redirect with its flash.
async fn finish(
    payments: &Payments,
    scope: &Scope<'_>,
    visit: Visit,
    base_url: &str,
    id: i64,
    Paid(analytics, user_id): Paid<'_>,
) -> Response {
    let buy = &payments.buy;
    let reloaded = sqlx::query_as::<_, (String, i32, String)>(
        "SELECT \"status\", \"credits\", \"pack\" FROM \"credit_purchases\" \
         WHERE \"credit_purchases\".\"id\" = $1 LIMIT 1",
    )
    .bind(id)
    .fetch_optional(buy.ledger.pool())
    .await;
    match reloaded {
        Ok(Some((status, credits, pack))) if status == "paid" => {
            analytics.track(
                user_id,
                "credits_purchased",
                serde_json::json!({"pack": pack, "credits": credits}),
            );
            let text = buy
                .site
                .views
                .text_with(
                    visit.locale,
                    "billing.purchase_success",
                    &[("credits", credits.to_string())],
                )
                .unwrap_or_default();
            buy.redirect(visit, base_url, "notice", text, "/credits")
        }
        Ok(Some(_)) => {
            let text = buy.text(visit.locale, "billing.purchase_pending");
            buy.redirect(visit, base_url, "alert", text, "/credits")
        }
        Ok(None) => buy.not_found(&visit),
        Err(why) => payments.raised(scope, COMPLETE_SWITCH, &visit, &db_error(&why)),
    }
}

pub(super) enum Settled {
    /// `settle!` returned (whatever it wrote).
    Done,
    /// `MoyasarClient::Error`: the action's rescue.
    MoyasarError(String),
    /// Anything else Ruby raises: Rails' 500.
    Raised(RubyError),
}

/// `Checkout#settle!` once the purchase is pending or failed and has an invoice. `switch` names
/// the unit in the log (`complete` or the callback).
pub(super) async fn settle(
    payments: &Payments,
    scope: &Scope<'_>,
    purchase: &Purchase,
    invoice_id: &str,
    trace: &RequestTrace<'_>,
    switch: &str,
) -> Settled {
    let invoice = match payments.moyasar.fetch_invoice(invoice_id, trace).await {
        Answer::Data(invoice) => invoice,
        Answer::Error(why) => return Settled::MoyasarError(why),
        Answer::Raised(why) => return Settled::Raised(why),
    };
    match judge(&invoice, purchase, invoice_id) {
        Ok(Verdict::Fail) => match lock_and(payments, purchase.id, Locked::Fail).await {
            Ok(()) => Settled::Done,
            Err(why) => Settled::Raised(why),
        },
        Ok(Verdict::Grant) => match lock_and(payments, purchase.id, Locked::Grant).await {
            Ok(()) => Settled::Done,
            Err(why) => Settled::Raised(why),
        },
        Ok(Verdict::Nothing) => Settled::Done,
        Ok(Verdict::Mismatch(invoice_id)) => {
            let line = format!(
                "[billing] invoice {invoice_id} does not match purchase {}",
                purchase.id
            );
            payments.log_error(scope, switch, &line);
            Settled::Done
        }
        Err(raise) => Settled::Raised(index_error(raise, &invoice)),
    }
}

/// What reading Moyasar's invoice raises in `settle!` (`Rb::index`, `Rb::to_i`), as near as Rust
/// names it (no error_highlight snippet).
fn index_error(class: &str, invoice: &Rb) -> RubyError {
    match class {
        "TypeError" => RubyError::new("TypeError", "no implicit conversion of String into Integer"),
        "NoMethodError" => RubyError::new(
            "NoMethodError",
            format!("undefined method `[]' for {}", receiver(invoice)),
        ),
        "FloatDomainError" => RubyError::new("FloatDomainError", "Infinity"),
        other => RubyError::new(other, "invalid byte sequence in UTF-8"),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Nothing,
    Fail,
    Grant,
    /// Paid, but not the invoice and price stored: Rails logs `invoice['id']` (`to_s`).
    Mismatch(String),
}

/// What `settle!` decides from the invoice, as Ruby compares its values.
fn judge(invoice: &Rb, purchase: &Purchase, invoice_id: &str) -> Result<Verdict, &'static str> {
    let status = invoice.index("status")?;
    let final_unpaid = UNPAID_FINAL_STATUSES
        .iter()
        .any(|s| Rb::is_str(status.as_ref(), s));
    if final_unpaid {
        // `fail!`: only the invoice we created.
        let same = Rb::is_str(invoice.index("id")?.as_ref(), invoice_id);
        return Ok(if same {
            Verdict::Fail
        } else {
            Verdict::Nothing
        });
    }
    if !Rb::is_str(status.as_ref(), "paid") {
        return Ok(Verdict::Nothing);
    }
    // `invoice["id"] == ... && invoice["amount"].to_i == ... && invoice["currency"].to_s.upcase == ...`
    // Not those: `Rails.logger.error("[billing] invoice #{invoice['id']} does not match ...")`.
    let id = invoice.index("id")?;
    let mismatch = || {
        Ok(Verdict::Mismatch(
            id.as_ref().map(Rb::to_s).unwrap_or_default(),
        ))
    };
    if !Rb::is_str(id.as_ref(), invoice_id) {
        return mismatch();
    }
    if Rb::to_i(invoice.index("amount")?.as_ref())? != Some(i64::from(purchase.amount_halalas)) {
        return mismatch();
    }
    if !Rb::upcase_is(invoice.index("currency")?.as_ref(), &purchase.currency)? {
        return mismatch();
    }
    Ok(Verdict::Grant)
}

/// What `settle!` writes under the purchase's lock.
enum Locked {
    Fail,
    Grant,
}

/// `purchase.with_lock { ... }`: the row reloaded `FOR UPDATE`, then `fail!`'s or the grant's
/// writes, one transaction.
async fn lock_and(payments: &Payments, id: i64, write: Locked) -> Result<(), RubyError> {
    let pool = payments.buy.ledger.pool();
    let mut tx = pool.begin().await.map_err(|e| db_error(&e))?;
    let row = sqlx::query_as(
        "SELECT \"id\", \"pack\", \"credits\", \"amount_halalas\", \"currency\", \"status\", \
         \"moyasar_invoice_id\" FROM \"credit_purchases\" \
         WHERE \"credit_purchases\".\"id\" = $1 LIMIT 1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| db_error(&e))?;
    let purchase = Purchase::from_row(row.ok_or_else(|| {
        RubyError::new(
            "ActiveRecord::RecordNotFound",
            format!("Couldn't find CreditPurchase with 'id'={id}"),
        )
    })?);
    match write {
        Locked::Fail if purchase.status == "pending" => {
            if !purchase.valid() {
                return Err(RubyError::new(
                    "ActiveRecord::RecordInvalid",
                    "Validation failed",
                ));
            }
            sqlx::query(
                "UPDATE \"credit_purchases\" SET \"status\" = 'failed', \
                 \"updated_at\" = $2::timestamp WHERE \"credit_purchases\".\"id\" = $1",
            )
            .bind(id)
            .bind(timestamp(SystemTime::now()))
            .execute(&mut *tx)
            .await
            .map_err(|e| db_error(&e))?;
        }
        Locked::Grant if !purchase.paid() => {
            if !purchase.valid() {
                return Err(RubyError::new(
                    "ActiveRecord::RecordInvalid",
                    "Validation failed",
                ));
            }
            // `Credits.grant!` raises for an amount that is not positive.
            if purchase.credits <= 0 {
                return Err(RubyError::new("ArgumentError", "amount must be positive"));
            }
            let user_id: i64 = sqlx::query_scalar(
                "SELECT \"user_id\" FROM \"credit_purchases\" WHERE \"id\" = $1",
            )
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| db_error(&e))?;
            let metadata = serde_json::json!({
                "pack": purchase.pack,
                "moyasar_invoice_id": purchase.moyasar_invoice_id,
            })
            .to_string();
            let recorded = billing::record(
                &mut tx,
                user_id,
                purchase.credits,
                "purchase",
                &format!("purchase:{id}"),
                &metadata,
                SystemTime::now(),
            )
            .await
            .map_err(|e| db_error(&e))?;
            if recorded.is_none() {
                return Err(RubyError::new(
                    "ActiveRecord::RecordNotFound",
                    format!("Couldn't find User with 'id'={user_id}"),
                ));
            }
            // `update!(status: "paid", paid_at: Time.current)`: paid_at first, then updated_at.
            let paid_at = timestamp(SystemTime::now());
            sqlx::query(
                "UPDATE \"credit_purchases\" SET \"status\" = 'paid', \
                 \"paid_at\" = $2::timestamp, \"updated_at\" = $3::timestamp \
                 WHERE \"credit_purchases\".\"id\" = $1",
            )
            .bind(id)
            .bind(paid_at)
            .bind(timestamp(SystemTime::now()))
            .execute(&mut *tx)
            .await
            .map_err(|e| db_error(&e))?;
        }
        _ => {}
    }
    tx.commit().await.map_err(|e| db_error(&e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn purchase() -> Purchase {
        Purchase {
            id: 1,
            pack: "credits_100".into(),
            credits: 100,
            amount_halalas: 1900,
            currency: "SAR".into(),
            status: "pending".into(),
            moyasar_invoice_id: Some("inv_1".into()),
        }
    }

    fn invoice(json: &str) -> Rb {
        super::super::moyasar::parse(json.as_bytes()).expect("JSON")
    }

    #[test]
    fn judges_as_settle_does() {
        let p = purchase();
        let judge = |json: &str| judge(&invoice(json), &p, "inv_1");
        assert_eq!(
            judge(r#"{"id":"inv_1","status":"paid","amount":1900,"currency":"SAR"}"#),
            Ok(Verdict::Grant)
        );
        assert_eq!(
            judge(r#"{"id":"inv_1","status":"paid","amount":"1900","currency":"sar"}"#),
            Ok(Verdict::Grant)
        );
        assert_eq!(
            judge(r#"{"id":"inv_1","status":"paid","amount":1900.5,"currency":"SAR"}"#),
            Ok(Verdict::Grant)
        );
        assert_eq!(
            judge(r#"{"id":"inv_1","status":"paid","amount":1000,"currency":"SAR"}"#),
            Ok(Verdict::Mismatch("inv_1".into()))
        );
        assert_eq!(
            judge(r#"{"id":"other","status":"paid","amount":1900,"currency":"SAR"}"#),
            Ok(Verdict::Mismatch("other".into()))
        );
        assert_eq!(
            judge(r#"{"id":"inv_1","status":"paid","amount":1900,"currency":"USD"}"#),
            Ok(Verdict::Mismatch("inv_1".into()))
        );
        assert_eq!(
            judge(r#"{"id":"inv_1","status":"expired"}"#),
            Ok(Verdict::Fail)
        );
        assert_eq!(
            judge(r#"{"id":"other","status":"failed"}"#),
            Ok(Verdict::Nothing)
        );
        assert_eq!(
            judge(r#"{"id":"inv_1","status":"initiated"}"#),
            Ok(Verdict::Nothing)
        );
        assert_eq!(
            judge(r#"{"id":4242,"status":"paid"}"#),
            Ok(Verdict::Mismatch("4242".into()))
        );
        assert_eq!(judge(r#""paid status""#), Ok(Verdict::Nothing));
        assert_eq!(judge("[1]"), Err("TypeError"));
        assert_eq!(judge("null"), Err("NoMethodError"));
        assert_eq!(
            judge(r#"{"id":"inv_1","status":"paid","amount":true}"#),
            Err("NoMethodError")
        );
        assert_eq!(
            judge(r#"{"id":"inv_1","status":"paid","amount":1e400}"#),
            Err("FloatDomainError")
        );
        assert_eq!(
            judge(r#"{"id":"inv_1","status":"paid","amount":1900,"currency":"ſAR"}"#),
            Ok(Verdict::Grant)
        );
        // Short-circuit: the amount is not read once the id differs.
        assert_eq!(
            judge(r#"{"id":"x","status":"paid","amount":true}"#),
            Ok(Verdict::Mismatch("x".into()))
        );
    }

    #[test]
    fn validates_as_credit_purchase() {
        let mut p = purchase();
        assert!(p.valid());
        p.status = "refunded".into();
        assert!(!p.valid());
        p.status = "paid".into();
        p.pack = " ".into();
        assert!(!p.valid());
    }

    /// The Rails lines this unit copies: change them together.
    #[test]
    fn copies_what_rails_declares() {
        let root = std::path::Path::new(crate::original::ROOT);
        let read = |path: &str| std::fs::read_to_string(root.join(path)).expect("the Rails source");
        let controller = read("packs/billing/app/controllers/credits_controller.rb");
        for line in [
            "purchase = current_user.credit_purchases.find(params[:purchase_id])",
            "if purchase.reload.paid?",
            "redirect_to credits_path, notice: t(\"billing.purchase_success\", credits: purchase.credits)",
            "redirect_to credits_path, alert: t(\"billing.purchase_pending\")",
        ] {
            assert!(controller.contains(line), "credits_controller.rb: {line}");
        }
        let checkout = read("packs/billing/app/services/billing/checkout.rb");
        for line in [
            "UNPAID_FINAL_STATUSES = %w[expired failed canceled cancelled].freeze",
            "return purchase if purchase.paid? || purchase.moyasar_invoice_id.blank?",
            "return fail!(purchase, invoice) if UNPAID_FINAL_STATUSES.include?(invoice[\"status\"])",
            "return purchase unless invoice[\"status\"] == \"paid\"",
            "unless invoice[\"id\"] == purchase.moyasar_invoice_id &&",
            "invoice[\"amount\"].to_i == purchase.amount_halalas &&",
            "invoice[\"currency\"].to_s.upcase == purchase.currency",
            "reason: \"purchase\", key: \"purchase:#{purchase.id}\",",
            "metadata: { pack: purchase.pack, moyasar_invoice_id: purchase.moyasar_invoice_id })",
            "purchase.update!(status: \"paid\", paid_at: Time.current)",
            "return purchase unless invoice[\"id\"] == purchase.moyasar_invoice_id",
            "purchase.update!(status: \"failed\") if purchase.status == \"pending\"",
        ] {
            assert!(checkout.contains(line), "checkout.rb: {line}");
        }
        let model = read("packs/billing/app/models/credit_purchase.rb");
        assert!(model.contains("STATUSES = %w[pending paid failed].freeze"));
        assert!(
            model.contains("validates :pack, :credits, :amount_halalas, :currency, presence: true")
        );
    }
}
