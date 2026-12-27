//! `GET /credits`: CreditsController#index (packs/billing) for a signed-in user.
//!
//! As Rails answers it, after `authenticate_user!` and `require_billing!`:
//! - billing off for the user (`Billing.enabled_for?`: `BILLING_ENABLED`, `BILLING_TESTERS`, read
//!   at start): `ActionController::RoutingError`, Rails' 404 page (`html::not_found`);
//! - billing on: `Billing::Credits.balance` (which grants the signup bonus the first time, a write:
//!   `units::billing`), the packs, the newest 20 ledger entries (`recent.limit(20)`), in the app
//!   layout with the signed-in header and its credit chip (`header_credit_balance`, the same
//!   balance), the purchase forms with their per-form CSRF tokens.
//!
//! Who Rust serves is who the résumé edit page serves (`units::resume_edit`): a readable signed-in
//! session without a flash (the page prints `flash[:notice]` and `[:alert]`, which `complete` and
//! `purchase` leave; with no Rails, `SEERA_ORIGINAL=none`, Rust prints them too), the user's saved locale, Coach and Seera Apply off for the user (their header
//! links are left to Rails; with no Rails, `SEERA_ORIGINAL=none`, Rust prints them), no query (with no Rails, any plain key), HTML, browsers `allow_browser` lets
//! through. Signed-out visits get Rails' redirect to the login page.

use std::path::Path;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::response::Response;
use minijinja::Value;

use super::billing::{self, Ledger, PACKS, REASONS};
use super::html::assets::{self, Sentry, Vite};
use super::html::{self, Site, Visit, views};
use super::resume_edit::{Flag, original_fullpath};
use crate::original::{self, Original};
use crate::rails_session::{PgUsers, WardenUser};

/// Kill switch: `RUST_ANYTHING_UNIT_CREDITS=original` leaves `/credits` to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_CREDITS";

/// `credits_path`.
pub const PATH: &str = "/credits";

/// `current_user.credit_ledger_entries.recent.limit(20)`, with `created_at` as the view prints it
/// (`strftime("%Y-%m-%d %H:%M")`, UTC as `config.time_zone` leaves it).
const ENTRIES_SQL: &str = "SELECT reason, amount, to_char(created_at, 'YYYY-MM-DD HH24:MI') \
     FROM credit_ledger_entries WHERE user_id = $1 ORDER BY created_at DESC, id DESC LIMIT 20";

pub struct Credits {
    site: Arc<Site>,
    db: PgUsers,
    ledger: Ledger,
    not_found: html::NotFoundPages,
    /// Coach, Seera Apply, Billing.
    flags: [Flag; 3],
    importmap: String,
    sentry: Option<Sentry>,
}

impl Credits {
    pub fn load(
        root: &Path,
        site: Arc<Site>,
        db: PgUsers,
        ledger: Ledger,
        vars: &[(String, String)],
    ) -> Result<Self, String> {
        let var = |name: &str| vars.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone());
        let not_found = html::NotFoundPages::load(root)?;
        let importmap = assets::importmap_tags(&views::load_manifest(root)?)?;
        let vite = Vite::load(root, vars)?;
        Ok(Self {
            site,
            db,
            ledger,
            not_found,
            flags: [
                Flag::load(&var, "COACH"),
                Flag::load(&var, "SEERA_APPLY"),
                Flag::load(&var, "BILLING"),
            ],
            importmap,
            sentry: Sentry::load(&vite, var)?,
        })
    }

    async fn answer(
        &self,
        mut visit: Visit,
        user: WardenUser,
        flash: html::Flash,
        base_url: String,
        fullpath: String,
    ) -> Option<Response> {
        if visit.path != PATH {
            return None;
        }
        let user = self
            .db
            .session_user(&user)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding the user: {why}"))
            .ok()??;
        let [coach, seera_apply, billing] = &self.flags;
        let billing_off = !billing.on(&user.email)?;
        visit.sign_in_as(user.id, &user.locale).await?;
        if billing_off {
            return Some(html::not_found(
                self.not_found.page(&visit),
                visit.head(),
                Some(visit.request_id()),
                visit.started(),
            ));
        }
        let (coach_on, jobs_on) = (coach.on(&user.email)?, seera_apply.on(&user.email)?);
        if (coach_on || jobs_on) && !super::not_found::no_original() {
            return None;
        }
        let balance = self
            .ledger
            .balance(user.id)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: balance of user {}: {why}", user.id))
            .ok()??;
        let rows = sqlx::query_as::<_, (String, i32, String)>(ENTRIES_SQL)
            .bind(user.id)
            .fetch_all(self.ledger.pool())
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: entries of user {}: {why}", user.id))
            .ok()?;
        let mut entries = Vec::with_capacity(rows.len());
        for (reason, amount, created_at) in rows {
            // `t("billing.reasons.#{reason}", default: reason.humanize)`: every reason the model
            // allows is translated; another goes to Rails.
            if !REASONS.contains(&reason.as_str()) {
                return None;
            }
            entries.push(minijinja::context! {
                reason => reason,
                created_at => created_at,
                positive => amount > 0,
                amount => if amount > 0 { format!("+{amount}") } else { amount.to_string() },
            });
        }

        // The view reads `flash`: `commit_flash` drops what the request loaded.
        visit.sweep_flash();
        visit.print_tokens()?;
        let purchase_token = visit.form_token("/credits/purchase", "post")?;
        let packs: Vec<Value> = PACKS
            .iter()
            .enumerate()
            .map(|(i, (id, credits, halalas))| {
                minijinja::context! {
                    id => *id,
                    credits => billing::delimit(i64::from(*credits)),
                    per_credit => per_credit(*halalas, *credits),
                    price => price_sar(*halalas),
                    delay => delay(i),
                    purchase_token => purchase_token.clone(),
                }
            })
            .collect();
        let views = &self.site.views;
        let content = views
            .render(
                "credits/index.html",
                visit.context(minijinja::context! {
                    balance => billing::delimit(i64::from(balance)),
                    balance_count => balance,
                    packs => packs,
                    entries => entries,
                    signup_bonus => self.ledger.signup_bonus,
                    flash_notice => flash.notice,
                    flash_alert => flash.alert,
                }),
            )
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .ok()?;
        let title = views.text(visit.locale, "billing.title").ok()?;
        let sentry = self.sentry.as_ref().map(|sentry| {
            minijinja::context! {
                dsn => sentry.dsn.clone(),
                route => "CreditsController#index",
                release => sentry.release.clone(),
                monitoring_tag => Value::from_safe_string(sentry.monitoring.html.clone()),
            }
        });
        let body = views
            .render(
                "layouts/application.html",
                visit.context(minijinja::context! {
                    content => Value::from_safe_string(content),
                    title => title,
                    ambient_scrolls => false,
                    original_url => format!("{base_url}{fullpath}"),
                    base_url => base_url,
                    javascript_importmap_tags => Value::from_safe_string(self.importmap.clone()),
                    sentry => sentry,
                    user_signed_in => true,
                    user_email => user.email,
                    coach_enabled => coach_on,
                    jobs_enabled => jobs_on,
                    credit_balance => billing::delimit(i64::from(balance)),
                    logout_nav_token => visit.form_token("/auth/logout", "delete"),
                    logout_menu_token => visit.form_token("/auth/logout", "delete"),
                }),
            )
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .ok()?;
        let mut links = vec![views.preload_link.as_str()];
        if let Some(sentry) = &self.sentry {
            links.push(&sentry.monitoring.link);
        }
        let link = html::preload_links(&links);
        visit.respond_with_links(&self.site, body, link)
    }
}

pub async fn serve(
    credits: Arc<Credits>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    // With no Rails behind the front door any plain query key is read as Rails reads it: the
    // action reads none.
    let harmless: &[&str] = if super::not_found::no_original() {
        &[html::ANY_QUERY_KEY]
    } else {
        &[]
    };
    let read = Visit::read_signed_in_flashed(&req, credits.site.keys(), harmless);
    let base_url = html::base_url(req.headers());
    if let (Some((visit, user, flash)), Some(base_url)) = (read, base_url)
        && let Some(response) = credits
            .answer(visit, user, flash, base_url, original_fullpath(req.uri()))
            .await
    {
        return response;
    }
    original::fallback("credits", "declined", State(original), req).await
}

/// `number_with_precision(price / credits, precision: 2)` with `price` the SAR float: rounded half
/// up from the exact halalas, as BigDecimal rounds the float's shortest decimal (both packs' prices
/// are whole SAR, so the float is exact).
fn per_credit(halalas: i32, credits: i32) -> String {
    // Hundredths of a riyal per credit = halalas / credits, rounded half up.
    let hundredths = (2 * i64::from(halalas) + i64::from(credits)) / (2 * i64::from(credits));
    format!("{}.{:02}", hundredths / 100, hundredths % 100)
}

/// `number_with_precision(price, precision: 0)`: whole riyals, half up.
fn price_sar(halalas: i32) -> String {
    ((i64::from(halalas) + 50) / 100).to_string()
}

/// `(i * 0.08).round(2)` as Ruby prints the Float.
fn delay(i: usize) -> String {
    let hundredths = i * 8;
    if hundredths.is_multiple_of(100) {
        format!("{}.0", hundredths / 100)
    } else if hundredths.is_multiple_of(10) {
        format!("{}.{}", hundredths / 100, (hundredths % 100) / 10)
    } else {
        format!("{}.{:02}", hundredths / 100, hundredths % 100)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_numbers_as_the_view_prints_them() {
        assert_eq!(per_credit(1900, 100), "0.19");
        assert_eq!(per_credit(4900, 300), "0.16");
        assert_eq!(price_sar(1900), "19");
        assert_eq!(price_sar(4900), "49");
        assert_eq!(delay(0), "0.0");
        assert_eq!(delay(1), "0.08");
    }
}
