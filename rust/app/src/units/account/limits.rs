//! `GET /api/translation_limit`: Api::TranslationsController#translation_limit, which the résumé
//! builder asks before it offers a translation, for a signed-in user.
//!
//! As Rails answers it: `UserUsageLimits#as_json` (`usage`, the redeemed coupons' bonuses
//! included), merged with `credits` (`Billing::UsageGate.quote` for the two translation kinds: free
//! while the allowance lasts, else a credit while billing is on and the balance covers the cost,
//! then `enabled` and `balance`, which grants the signup bonus the first time, a write) and, while
//! billing is on, `credits_upsell` (`upgrade_url`, `upgrade_label`). JSON whatever the format.
//!
//! Rails keeps: signed-out visits (`authenticate_user!`'s 401 or redirect), what `Visit` refuses,
//! a locale Rails would save on the user, a user billing is on for when the wallet cannot be read,
//! Redis failing, an email that is not ASCII.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::response::Response;
use serde_json::{Map, Value as Json};

use super::Account;
use super::usage::Usage;
use crate::original::{self, Original};
use crate::rails_session;
use crate::units::html::Visit;

/// Kill switch: `RUST_ANYTHING_UNIT_TRANSLATION_LIMIT=original` leaves the endpoint to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_TRANSLATION_LIMIT";

pub const PATH: &str = "/api/translation_limit";

/// The route, and its `.json` form.
pub const PATHS: [&str; 2] = [PATH, "/api/translation_limit.json"];

/// `Billing::UsageGate::COSTS[:summary_translation]` and `[:jobs_translation]`.
const TRANSLATION_COST: i64 = 1;

pub async fn serve(
    account: Arc<Account>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let json_path = match req.uri().path() {
        PATH => Some(false),
        path if path == PATHS[1] => Some(true),
        _ => None,
    };
    if let Some(json_path) = json_path
        && let Some((visit, warden)) =
            Visit::read_signed_in_json(&req, account.site.keys(), json_path)
        && let Some(response) = answer(&account, visit, warden).await
    {
        return response;
    }
    original::proxy(State(original), req).await
}

async fn answer(
    account: &Account,
    mut visit: Visit,
    warden: rails_session::WardenUser,
) -> Option<Response> {
    let user = account
        .db
        .session_user(&warden)
        .await
        .map_err(|why| eprintln!("front door: {SWITCH}: finding the user: {why}"))
        .ok()??;
    let billing = account.billing_on(&user.email)?;
    visit.sign_in_as(user.id, &user.locale).await?;
    let usage = Usage::load(
        account.db.pool(),
        &account.registry,
        &account.redis,
        user.id,
        &user.email,
    )
    .await
    .map_err(|why| eprintln!("front door: {SWITCH}: usage of user {}: {why}", user.id))
    .ok()??;
    let balance = if billing {
        let ledger = account.ledger.as_ref()?;
        let balance = ledger
            .balance(user.id)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: balance of user {}: {why}", user.id))
            .ok()??;
        Some(i64::from(balance))
    } else {
        None
    };
    let upgrade_label = if billing {
        Some(
            account
                .site
                .views
                .text(visit.locale, "ux_credits.get_credits")
                .ok()?,
        )
    } else {
        None
    };
    let body = body(&usage, balance, upgrade_label);
    visit.respond_json(
        &account.site,
        rails_session::as_json_encode(&Json::Object(body)),
    )
}

/// `usage_limits.as_json.merge(credits: quote, **credits_upsell)`: `balance` and the label are
/// `Some` while billing is on for the user.
pub fn body(
    usage: &Usage,
    balance: Option<i64>,
    upgrade_label: Option<String>,
) -> Map<String, Json> {
    let enabled = balance.is_some();
    let affordable = balance.is_some_and(|balance| balance >= TRANSLATION_COST);
    let kind = |free: bool| {
        let mut out = Map::new();
        out.insert("free_available".into(), free.into());
        out.insert("will_use_credit".into(), (!free && affordable).into());
        out.insert("allowed".into(), (free || affordable).into());
        out.insert("cost".into(), TRANSLATION_COST.into());
        Json::Object(out)
    };
    let mut credits = Map::new();
    credits.insert("summary_translation".into(), kind(usage.summary_free()));
    credits.insert("jobs_translation".into(), kind(usage.jobs_free()));
    credits.insert("enabled".into(), enabled.into());
    credits.insert("balance".into(), balance.map_or(Json::Null, Json::from));
    let mut out = usage.as_json();
    out.insert("credits".into(), Json::Object(credits));
    if let Some(label) = upgrade_label {
        out.insert("upgrade_url".into(), Json::String("/credits".into()));
        out.insert("upgrade_label".into(), Json::String(label));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage() -> Usage {
        Usage {
            unlimited: false,
            summary_used: 5,
            jobs_used: 1,
            job_based_used: 0,
            document_ai_used: 0,
            bonus_summary: 0,
            bonus_jobs: 0,
            bonus_job_based: 0,
            translations: 6,
        }
    }

    #[test]
    fn quotes_as_usage_gate() {
        let off = Json::Object(body(&usage(), None, None)).to_string();
        assert!(off.ends_with(r#""credits":{"summary_translation":{"free_available":false,"will_use_credit":false,"allowed":false,"cost":1},"jobs_translation":{"free_available":true,"will_use_credit":false,"allowed":true,"cost":1},"enabled":false,"balance":null}}"#), "{off}");
        let on = Json::Object(body(&usage(), Some(3), Some("Get credits".into()))).to_string();
        assert!(on.ends_with(r#""credits":{"summary_translation":{"free_available":false,"will_use_credit":true,"allowed":true,"cost":1},"jobs_translation":{"free_available":true,"will_use_credit":false,"allowed":true,"cost":1},"enabled":true,"balance":3},"upgrade_url":"/credits","upgrade_label":"Get credits"}"#), "{on}");
        let broke = Json::Object(body(&usage(), Some(0), Some("x".into()))).to_string();
        assert!(broke.contains(r#""summary_translation":{"free_available":false,"will_use_credit":false,"allowed":false,"cost":1}"#));
    }

    /// The Rails lines this unit copies: change them together.
    #[test]
    fn copies_what_rails_declares() {
        let root = std::path::Path::new(crate::original::ROOT);
        let read = |path: &str| std::fs::read_to_string(root.join(path)).expect("the Rails source");
        let controller = read("packs/ai_tools/app/controllers/api/translations_controller.rb");
        assert!(controller.contains(
            "credits = Billing::UsageGate.quote(current_user, %i[summary_translation jobs_translation])"
        ));
        assert!(controller.contains(
            "render json: usage_limits.as_json.merge(credits: credits, **credits_upsell)"
        ));
        let gate = read("packs/billing/app/services/billing/usage_gate.rb");
        for line in [
            "summary_translation: 1,",
            "jobs_translation: 1,",
            "{ free_available: free, will_use_credit: !free && affordable, allowed: free || affordable, cost: cost(kind) }",
            "end.merge(enabled: enabled, balance: balance)",
        ] {
            assert!(gate.contains(line), "usage_gate.rb: {line}");
        }
        let upsell = read("packs/billing/app/controllers/credits_upsell.rb");
        assert!(upsell.contains(
            "{ upgrade_url: credits_path, upgrade_label: t(\"ux_credits.get_credits\") }"
        ));
    }
}
