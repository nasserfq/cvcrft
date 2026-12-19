//! The account's own routes (packs/accounts and the small ones around them), for the visitor
//! Rails is sure to answer the same way (see each unit):
//!
//! - `status`: `GET /auth/status` (AuthController#status);
//! - `locale`: `PATCH /locale/:locale` (LocalesController#update, the header's language switch);
//! - `limits`: `GET /api/translation_limit` (Api::TranslationsController#translation_limit);
//! - `profile`: `GET /profile` (ProfilesController#show);
//! - `destroy`: `DELETE /profile` (ProfilesController#destroy, the PDPL erasure);
//! - `export`: `GET /profile/export` (ProfilesController#export, the PDPL data export).
//!
//! `usage` is `UserUsageLimits`, which `limits`, `profile` and the coupon API
//! (`units::buy::coupon_api`) print.

pub mod destroy;
pub mod export;
pub mod limits;
pub mod locale;
pub mod profile;
pub mod status;
pub mod usage;

use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::http::Method;
use axum::routing::any;
use sqlx::PgPool;

use super::billing::Ledger;
use super::buy::coupon::Registry;
use super::html::assets::{self, Sentry, Vite};
use super::html::{Site, views};
use super::resume_edit::Flag;
use crate::effects::sidekiq::Redis;
use crate::original::{self, Original};
use crate::rails_session::{ArEncryption, PgUsers};

/// What the account units load once, at start.
pub struct Account {
    pub site: Arc<Site>,
    /// Read-only.
    pub db: PgUsers,
    /// Writable: the locale, the erasure.
    pub writer: PgPool,
    /// The wallet (`Billing::Credits.balance`), when billing can be read; without it the users
    /// billing is on for go to Rails.
    pub ledger: Option<Ledger>,
    /// config/coupons.yml (`COUPONS_FILE`), as `CouponRegistry` reads it.
    pub registry: Registry,
    /// `CouponRedemptionStore`'s Redis (`REDIS_URL`, default database 1).
    pub redis: Redis,
    /// Coach, Seera Apply, Billing.
    pub flags: [Flag; 3],
    /// `Coach::FREE_MESSAGES` (`COACH_FREE_MESSAGES`, default 60, read with Ruby's `to_i`).
    pub coach_free_messages: i64,
    pub importmap: String,
    pub sentry: Option<Sentry>,
    /// Active Record encryption's keys (the export decrypts what Rails decrypts), when set.
    pub encryption: Option<ArEncryption>,
    /// `PrivacyPolicy::VERSION`.
    pub privacy_policy_version: String,
    /// public/500.html, as ShowExceptions sends it.
    pub error_page: axum::body::Bytes,
}

impl Account {
    pub fn load(
        root: &Path,
        site: Arc<Site>,
        db: PgUsers,
        writer: PgPool,
        ledger: Option<Ledger>,
        vars: &[(String, String)],
    ) -> Result<Self, String> {
        let var = |name: &str| vars.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone());
        let vite = Vite::load(root, vars)?;
        Ok(Self {
            registry: Registry::load(root, var("COUPONS_FILE").as_deref())?,
            redis: Redis::from_env_or(var, "redis://localhost:6379/1")?,
            flags: [
                Flag::load(&var, "COACH"),
                Flag::load(&var, "SEERA_APPLY"),
                Flag::load(&var, "BILLING"),
            ],
            coach_free_messages: var("COACH_FREE_MESSAGES").map_or(60, |v| ruby_to_i(&v)),
            importmap: assets::importmap_tags(root, &views::load_manifest(root)?)?,
            sentry: Sentry::load(&vite, var)?,
            encryption: ArEncryption::from_env().ok(),
            privacy_policy_version: export::privacy_policy_version(root)?,
            error_page: std::fs::read(root.join("public/500.html"))
                .map(axum::body::Bytes::from)
                .map_err(|e| format!("public/500.html: {e}"))?,
            site,
            db,
            writer,
            ledger,
        })
    }

    /// `Billing.enabled_for?(user)`: `None` when Rust cannot tell (`Flag::off_for`).
    pub fn billing_on(&self, email: &str) -> Option<bool> {
        self.flags[2].off_for(email).map(|off| !off)
    }
}

/// Ruby's `String#to_i`: leading whitespace, a sign, the digits before anything else; 0 for none.
pub(crate) fn ruby_to_i(text: &str) -> i64 {
    let text = text.trim_start();
    let (sign, rest) = match text.as_bytes().first() {
        Some(b'-') => (-1, &text[1..]),
        Some(b'+') => (1, &text[1..]),
        _ => (1, text),
    };
    let mut n: i64 = 0;
    for (i, c) in rest.char_indices() {
        if c == '_' && i > 0 && rest[i + 1..].starts_with(|d: char| d.is_ascii_digit()) {
            continue;
        }
        let Some(d) = c.to_digit(10) else { break };
        n = n.saturating_mul(10).saturating_add(i64::from(d));
    }
    sign * n
}

/// Adds the account units that are on, and the coupon API (`units::buy::coupon_api`), to
/// `router`; a unit whose files or settings cannot be read stays off, and says why.
pub fn wire(
    mut router: Router<Original>,
    on: &impl Fn(&str) -> bool,
    root: &Path,
    site: &mut impl FnMut() -> Result<Arc<Site>, String>,
    db: &PgUsers,
    writer: &PgPool,
    ledger: &Result<Ledger, String>,
) -> Router<Original> {
    let switches = [
        status::SWITCH,
        locale::SWITCH,
        limits::SWITCH,
        profile::SWITCH,
        destroy::SWITCH,
        export::SWITCH,
    ];
    let wanted = switches.map(on);
    if wanted.contains(&true) {
        let vars: Vec<(String, String)> = std::env::vars().collect();
        let loaded = site().and_then(|site| {
            Account::load(
                root,
                site,
                db.clone(),
                writer.clone(),
                ledger.clone().ok(),
                &vars,
            )
        });
        match loaded {
            Ok(account) => {
                let account = Arc::new(account);
                let [
                    status_on,
                    locale_on,
                    limits_on,
                    show_on,
                    destroy_on,
                    export_on,
                ] = wanted;
                if status_on {
                    let account = account.clone();
                    router = router.route(
                        status::PATH,
                        any(move |state, req| status::serve(account.clone(), state, req)),
                    );
                }
                if locale_on {
                    let account = account.clone();
                    router = router.route(
                        locale::PATH,
                        any(move |state, req| locale::serve(account.clone(), state, req)),
                    );
                }
                if limits_on {
                    for path in limits::PATHS {
                        let account = account.clone();
                        router = router.route(
                            path,
                            any(move |state, req| limits::serve(account.clone(), state, req)),
                        );
                    }
                }
                if export_on {
                    let account = account.clone();
                    router = router.route(
                        export::PATH,
                        any(move |state, req| export::serve(account.clone(), state, req)),
                    );
                }
                // `/profile`: the page (GET, HEAD) and the erasure (DELETE, a form's POST).
                if show_on || destroy_on {
                    router = router.route(
                        profile::PATH,
                        any(move |state, req: axum::extract::Request| {
                            let account = account.clone();
                            let read = matches!(*req.method(), Method::GET | Method::HEAD);
                            async move {
                                match (read, show_on, destroy_on) {
                                    (true, true, _) => profile::serve(account, state, req).await,
                                    (false, _, true) => destroy::serve(account, state, req).await,
                                    _ => original::proxy(state, req).await,
                                }
                            }
                        }),
                    );
                }
            }
            Err(why) => {
                for (switch, on) in switches.into_iter().zip(wanted) {
                    if on {
                        eprintln!("front door: {switch} off: {why}");
                    }
                }
            }
        }
    }
    if on(super::buy::coupon_api::SWITCH) {
        let env = |name: &str| std::env::var(name).ok();
        let loaded = ledger.clone().and_then(|ledger| {
            site().and_then(|site| {
                let databases = crate::effects::pg::Databases::from_env();
                super::buy::Buy::load(root, site, db.clone(), ledger, &databases, &env)
            })
        });
        match loaded.and_then(|buy| super::buy::coupon::Coupons::load(root, Arc::new(buy), env)) {
            Ok(coupons) => {
                let coupons = Arc::new(coupons);
                router = router.route(
                    super::buy::coupon_api::PATH,
                    any(move |state, req| {
                        super::buy::coupon_api::serve(coupons.clone(), state, req)
                    }),
                );
            }
            Err(why) => eprintln!("front door: {} off: {why}", super::buy::coupon_api::SWITCH),
        }
    }
    router
}
