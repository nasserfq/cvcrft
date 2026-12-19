//! `DELETE /profile`: ProfilesController#destroy, the PDPL erasure (the profile page's "delete my
//! account": a POST with `_method=delete`), for a signed-in user.
//!
//! In Rails' order: the forgery check (Rails answers a failure), `authenticate_user!`,
//! `switch_locale`, then one transaction: `OtpVerification.where(email:).delete_all` and
//! `user.destroy!`, which runs the `dependent:` options in the order the models declare them
//! (`erase`): the identities; each résumé with its work experiences, skills, educations,
//! certifications, languages, AI translations and CV generations (anyone's that name it), its
//! LinkedIn and CV imports (anyone's) left pointing at nothing (`nullify`, no timestamps); the
//! user's AI translations, CV generations, LinkedIn imports, CV imports and CV analyses; the
//! ledger, purchases and coupon redemptions (`delete_all`); then the user's row, whose foreign
//! keys cascade to the Coach chats and messages and the Seera Apply rows (`ON DELETE CASCADE`) and
//! leave chats that named a deleted résumé pointing at nothing. No model has a destroy callback,
//! no job is enqueued, no mail is sent, nothing is refunded. After the commit:
//! `CouponRedemptionStore.forget_user!` (`SREM coupon:redemptions:<code> <id>` for every coupon of
//! the registry), `sign_out` (Warden's `logout(:user)` on the session; Devise's `forget_me!` writes
//! nothing for a record that is gone, and no remember-me cookie came) and `redirect_to root_path`
//! with the notice.
//!
//! Rails keeps: what `writes::read` refuses (signed-out visits, CSRF failures, other bodies), a
//! stale user, a locale Rails would save on the user, any parameter but `_method` and
//! `authenticity_token`, and a transaction that fails (rolled back: Rails tries it again). Redis
//! failing after the commit gets Rails' 500 page, as Rails answers it.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use sqlx::PgPool;

use super::Account;
use crate::effects::sidekiq::Redis;
use crate::original::{self, Original};
use crate::units::buy::coupon::Registry;
use crate::units::html;
use crate::units::writes::{self, Csrf};

/// Kill switch: `RUST_ANYTHING_UNIT_PROFILE_DELETE=original` leaves `DELETE /profile` to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_PROFILE_DELETE";

/// The erasure, statement by statement, in the order `user.destroy!` runs it. `$1` is the user's
/// id; `resumes` are the user's résumés, read before any is deleted.
const ERASE: [&str; 20] = [
    // has_many :identities, dependent: :destroy
    "DELETE FROM user_identities WHERE user_id = $1",
    // has_many :resumes, dependent: :destroy; each résumé's own dependents, in Resume's order
    "DELETE FROM work_experiences WHERE resume_id IN (SELECT id FROM resumes WHERE user_id = $1)",
    "DELETE FROM skills WHERE resume_id IN (SELECT id FROM resumes WHERE user_id = $1)",
    "DELETE FROM educations WHERE resume_id IN (SELECT id FROM resumes WHERE user_id = $1)",
    "DELETE FROM certifications WHERE resume_id IN (SELECT id FROM resumes WHERE user_id = $1)",
    "DELETE FROM languages WHERE resume_id IN (SELECT id FROM resumes WHERE user_id = $1)",
    "DELETE FROM ai_translations WHERE resume_id IN (SELECT id FROM resumes WHERE user_id = $1)",
    "DELETE FROM cv_generations WHERE resume_id IN (SELECT id FROM resumes WHERE user_id = $1)",
    "UPDATE linkedin_imports SET resume_id = NULL \
     WHERE resume_id IN (SELECT id FROM resumes WHERE user_id = $1)",
    "UPDATE cv_imports SET resume_id = NULL \
     WHERE resume_id IN (SELECT id FROM resumes WHERE user_id = $1)",
    "DELETE FROM resumes WHERE user_id = $1",
    // The user's own rows, in User's order.
    "DELETE FROM ai_translations WHERE user_id = $1",
    "DELETE FROM cv_generations WHERE user_id = $1",
    "DELETE FROM linkedin_imports WHERE user_id = $1",
    "DELETE FROM cv_imports WHERE user_id = $1",
    "DELETE FROM cv_analyses WHERE user_id = $1",
    "DELETE FROM credit_ledger_entries WHERE user_id = $1",
    "DELETE FROM credit_purchases WHERE user_id = $1",
    "DELETE FROM coupon_redemptions WHERE user_id = $1",
    // The row itself: coach_chats, coach_messages and apply_* cascade in the database.
    "DELETE FROM users WHERE id = $1",
];

/// The transaction: the OTP codes sent to the email, then `user.destroy!`. `Ok(false)` when the
/// user was gone before it started (nothing written).
pub async fn erase(pool: &PgPool, user_id: i64, email: &str) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let found: Option<i64> = sqlx::query_scalar("SELECT id FROM users WHERE id = $1 FOR UPDATE")
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await?;
    if found.is_none() {
        tx.rollback().await?;
        return Ok(false);
    }
    sqlx::query("DELETE FROM otp_verifications WHERE email = $1")
        .bind(email)
        .execute(&mut *tx)
        .await?;
    for statement in ERASE {
        sqlx::query(statement)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(true)
}

/// `CouponRedemptionStore.forget_user!` (RedisBackend): `SREM` the user from every coupon's set.
pub async fn forget_coupons(
    registry: &Registry,
    redis: &Redis,
    user_id: i64,
) -> Result<(), String> {
    if registry.coupons().is_empty() {
        return Ok(());
    }
    let member = user_id.to_string();
    let keys: Vec<String> = registry
        .coupons()
        .iter()
        .map(|c| format!("coupon:redemptions:{}", c.code))
        .collect();
    let commands: Vec<Vec<&[u8]>> = keys
        .iter()
        .map(|key| vec![b"SREM".as_slice(), key.as_bytes(), member.as_bytes()])
        .collect();
    redis.integers(&commands).await.map(|_| ())
}

pub async fn serve(
    account: Arc<Account>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let (write, sent) = match writes::read(req, account.site.keys(), Csrf::Always).await {
        Ok(read) => read,
        Err(why) => return (StatusCode::PAYLOAD_TOO_LARGE, why).into_response(),
    };
    if let Some(mut write) = write
        && write.visit.path == super::profile::PATH
        && write.method == Method::DELETE
        && write
            .params
            .keys()
            .all(|key| key == "_method" || key == "authenticity_token")
    {
        let user = account
            .db
            .session_user(&write.user)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding the user: {why}"))
            .ok()
            .flatten();
        if let Some(user) = user
            && write
                .visit
                .sign_in_as(user.id, &user.locale)
                .await
                .is_some()
            && let Some(notice) = account
                .site
                .views
                .text(write.visit.locale, "pdpl_profile.deleted_notice")
                .ok()
        {
            match erase(&account.writer, user.id, &user.email).await {
                Ok(true) => {
                    let mut visit = write.visit;
                    if let Err(why) =
                        forget_coupons(&account.registry, &account.redis, user.id).await
                    {
                        eprintln!(
                            "front door: {SWITCH}: forgetting user {}'s coupons: {why}",
                            user.id
                        );
                        return html::public_exception(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            &account.error_page,
                            false,
                            Some(visit.request_id()),
                            visit.started(),
                        );
                    }
                    visit.sign_out();
                    visit.set_flash("notice", notice);
                    let location = format!("{}/", write.base_url);
                    if let Some(response) = visit.redirect(&account.site, &location) {
                        return response;
                    }
                    eprintln!("front door: {SWITCH}: cannot redirect to {location:?}");
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
                Ok(false) => {}
                Err(why) => eprintln!("front door: {SWITCH}: erasing user {}: {why}", user.id),
            }
        }
    }
    original::proxy(State(original), sent.into_request()).await
}

#[cfg(test)]
mod tests {
    /// The Rails lines this unit copies: change them together.
    #[test]
    fn copies_what_rails_declares() {
        let root = std::path::Path::new(crate::original::ROOT);
        let read = |path: &str| std::fs::read_to_string(root.join(path)).expect("the Rails source");
        let controller = read("packs/accounts/app/controllers/profiles_controller.rb");
        for line in [
            "OtpVerification.where(email: user.email).delete_all\n      user.destroy!",
            "CouponRedemptionStore.forget_user!(user.id)",
            "sign_out(user)\n    redirect_to root_path, notice: t(\"pdpl_profile.deleted_notice\")",
        ] {
            assert!(controller.contains(line), "profiles_controller.rb: {line}");
        }
        let user = read("packs/accounts/app/models/user.rb");
        assert!(user.contains(
            "  has_many :identities, class_name: \"UserIdentity\", dependent: :destroy\n  has_many :resumes, dependent: :destroy\n  has_many :work_experiences, through: :resumes\n  has_many :skills, through: :resumes\n  has_many :ai_translations, dependent: :destroy\n  has_many :cv_generations, dependent: :destroy\n  has_many :linkedin_imports, dependent: :destroy\n  has_many :cv_imports, dependent: :destroy\n  has_many :cv_analyses, dependent: :destroy\n  has_many :credit_ledger_entries, dependent: :delete_all\n  has_many :credit_purchases, dependent: :delete_all\n  has_many :coupon_redemptions, dependent: :delete_all\n"
        ));
        let resume = read("packs/resume_builder/app/models/resume.rb");
        assert!(resume.contains(
            "  has_many :work_experiences, dependent: :destroy\n  has_many :skills, dependent: :destroy\n  has_many :educations, dependent: :destroy\n  has_many :certifications, dependent: :destroy\n  has_many :languages, dependent: :destroy\n  has_many :ai_translations, dependent: :destroy\n  has_many :cv_generations, dependent: :destroy\n  has_one :linkedin_import\n  has_many :linkedin_imports, dependent: :nullify\n  has_many :cv_imports, dependent: :nullify\n"
        ));
        // No model the erasure touches has a destroy callback or an attachment to purge.
        for dir in ["app/models", "packs"] {
            let mut stack = vec![root.join(dir)];
            while let Some(path) = stack.pop() {
                for entry in std::fs::read_dir(&path).expect("a folder").flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        stack.push(path);
                    } else if path.to_string_lossy().contains("/models/")
                        && path.extension().is_some_and(|e| e == "rb")
                    {
                        let text = std::fs::read_to_string(&path).expect("a model");
                        for hook in [
                            "before_destroy",
                            "after_destroy",
                            "around_destroy",
                            "after_commit",
                            "has_one_attached",
                            "has_many_attached",
                        ] {
                            assert!(!text.contains(hook), "{}: {hook}", path.display());
                        }
                    }
                }
            }
        }
        // The foreign keys the last DELETE relies on.
        let schema = read("db/schema.rb");
        for line in [
            "add_foreign_key \"coach_chats\", \"users\", on_delete: :cascade",
            "add_foreign_key \"coach_messages\", \"coach_chats\", on_delete: :cascade",
            "add_foreign_key \"coach_chats\", \"resumes\", on_delete: :nullify",
            "add_foreign_key \"apply_applications\", \"users\", on_delete: :cascade",
            "add_foreign_key \"apply_disclosures\", \"users\", on_delete: :cascade",
            "add_foreign_key \"apply_matches\", \"users\", on_delete: :cascade",
            "add_foreign_key \"apply_preferences\", \"users\", on_delete: :cascade",
            "add_foreign_key \"apply_profiles\", \"users\", on_delete: :cascade",
            "add_foreign_key \"apply_ai_usages\", \"users\", on_delete: :cascade",
        ] {
            assert!(schema.contains(line), "schema.rb: {line}");
        }
        let users_keys = schema
            .lines()
            .filter(|l| l.starts_with("  add_foreign_key") && l.contains("\"users\""))
            .count();
        assert_eq!(
            users_keys, 17,
            "a new foreign key to users: add it to ERASE or check it cascades"
        );
        let store = read("packs/accounts/app/services/coupon_redemption_store.rb");
        assert!(store.contains(
            "CouponRegistry.all.each { |coupon| redis.srem(key(coupon.code), user_id.to_s) }"
        ));
    }
}
