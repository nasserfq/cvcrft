//! `POST /api/redeem_coupon`: Api::CouponsController#redeem, the coupon form's JSON twin, for a
//! signed-in user.
//!
//! In Rails' order: the forgery check (`X-CSRF-Token` or `authenticity_token`; Rails answers a
//! failure), `rate_limit_per_user` `coupon` (5 per 10 minutes per user, its own counter
//! `rate-limit:api/coupons:coupon:<id>`: past it, `render_rate_limited`'s JSON 429, or for an HTML
//! request `redirect_back` with the alert), then `params[:code].to_s.strip` (blank: 422),
//! `CouponService.redeem` as the form's unit does it (`units::buy::coupon`: unknown, inactive,
//! expired or not allowed: 404; already redeemed: 422), and the answer: `success`, `message`,
//! `coupon.as_json` and the user's `usage_limits.as_json` after the redemption
//! (`units::account::usage`). What Rails does not rescue (Redis or the database failing after the
//! counter) gets PublicExceptions' 500 (JSON for a JSON request, else the page).
//!
//! Rails keeps: signed-out visits, an `analytics_consent` cookie (`track_event` would send the
//! redemption to PostHog), a `code` that is not a string or not ASCII, a locale Rails would save
//! on the user, and what `writes::read` refuses.

use std::sync::Arc;
use std::time::SystemTime;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value as Json};

use super::coupon::{self, Coupon, Coupons, LIMIT, Redeemed, WITHIN};
use super::{back_location, rate_limit_key, ruby_strip};
use crate::headers;
use crate::original::{self, Original};
use crate::rails_session;
use crate::units::account::usage::Usage;
use crate::units::html::{Format, Visit};
use crate::units::writes::{self, Csrf, Write};

/// Kill switch: `RUST_ANYTHING_UNIT_REDEEM_COUPON_API=original` leaves `/api/redeem_coupon` to
/// Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_REDEEM_COUPON_API";

pub const PATH: &str = "/api/redeem_coupon";

/// PublicExceptions' JSON for a 500.
const SERVER_ERROR_JSON: &str = r#"{"status":500,"error":"Internal Server Error"}"#;

pub async fn serve(
    coupons: Arc<Coupons>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let headers = req.headers().clone();
    let (write, sent) = match writes::read(req, coupons.buy.site.keys(), Csrf::Always).await {
        Ok(read) => read,
        Err(why) => return (StatusCode::PAYLOAD_TOO_LARGE, why).into_response(),
    };
    if let Some(write) = write
        && let Some(response) = answer(&coupons, write, &headers).await
    {
        return response;
    }
    original::proxy(State(original), sent.into_request()).await
}

/// `ConfigCoupon#as_json`.
pub fn coupon_json(coupon: &Coupon) -> Map<String, Json> {
    let mut out = Map::new();
    out.insert("code".into(), Json::String(coupon.code.clone()));
    out.insert("unlimited".into(), coupon.unlimited.into());
    for (name, value) in [
        (
            "bonus_summary_translations",
            coupon.bonus_summary_translations,
        ),
        ("bonus_jobs_translations", coupon.bonus_jobs_translations),
        (
            "bonus_cv_builder_generations",
            coupon.bonus_cv_builder_generations,
        ),
        (
            "bonus_job_based_generations",
            coupon.bonus_job_based_generations,
        ),
        ("bonus_credits", coupon.bonus_credits),
    ] {
        out.insert(name.into(), value.into());
    }
    out
}

fn error(text: String) -> String {
    let mut out = Map::new();
    out.insert("error".into(), Json::String(text));
    rails_session::as_json_encode(&Json::Object(out))
}

enum Plan {
    CodeRequired,
    Invalid,
    Redeem(Coupon),
}

async fn answer(
    coupons: &Coupons,
    mut write: Write,
    headers: &axum::http::HeaderMap,
) -> Option<Response> {
    let buy = &coupons.buy;
    if write.visit.path != PATH || write.method != Method::POST || write.analytics.unknown() {
        return None;
    }
    let code = match write.params.get("code") {
        None => String::new(),
        Some(Json::String(code)) if code.is_ascii() => code.clone(),
        Some(_) => return None,
    };
    let back = back_location(headers, &write.base_url)?;
    let user = buy
        .db
        .session_user(&write.user)
        .await
        .map_err(|why| eprintln!("front door: {SWITCH}: finding the user: {why}"))
        .ok()??;
    if !user.email.is_ascii() {
        return None;
    }
    write.visit.sign_in_as(user.id, &user.locale).await?;
    let key = rate_limit_key("api/coupons", "coupon", user.id)?;
    let now = SystemTime::now();
    let code = ruby_strip(&code);
    let plan = if code.is_empty() {
        Plan::CodeRequired
    } else {
        match coupons.registry.find(code) {
            Some(coupon) if coupon.redeemable(now) && coupon.allowed_for(&user.email) => {
                Plan::Redeem(coupon.clone())
            }
            _ => Plan::Invalid,
        }
    };
    let count = buy
        .count(&key, WITHIN, now)
        .await
        .map_err(|why| eprintln!("front door: {SWITCH}: rate limit: {why}"))
        .ok()??;
    let Write {
        visit, analytics, ..
    } = write;
    let locale = visit.locale;
    let json = visit.format == Format::Json;
    let site = &buy.site;
    if count > LIMIT {
        let text = buy.text(locale, "ux_i18n.rate_limited");
        if json {
            return visit.respond_json_status(site, error(text), StatusCode::TOO_MANY_REQUESTS);
        }
        return Some(buy.redirect_to(visit, "alert", text, &back));
    }
    let coupon = match plan {
        Plan::CodeRequired => {
            let text = buy.text(locale, "coupons.code_required");
            return visit.respond_json_status(site, error(text), StatusCode::UNPROCESSABLE_ENTITY);
        }
        Plan::Invalid => {
            let text = buy.text(locale, "coupons.invalid_or_expired");
            return visit.respond_json_status(site, error(text), StatusCode::NOT_FOUND);
        }
        Plan::Redeem(coupon) => coupon,
    };
    let redeemed = coupon::redeem(coupons, &coupon, user.id).await;
    let limits = match redeemed {
        Ok(Redeemed::Already) => {
            let text = buy.text(locale, "coupons.already_redeemed");
            return visit.respond_json_status(site, error(text), StatusCode::UNPROCESSABLE_ENTITY);
        }
        Ok(Redeemed::Now) => Usage::load(
            buy.db.pool(),
            &coupons.registry,
            &coupons.redis,
            user.id,
            &user.email,
        )
        .await
        .and_then(|usage| usage.ok_or_else(|| format!("user {} is gone", user.id))),
        Err(why) => Err(why),
    };
    let limits = match limits {
        Ok(usage) => {
            analytics.track(
                user.id,
                "coupon_redeemed",
                serde_json::json!({"coupon_code": coupon.code, "unlimited": coupon.unlimited}),
            );
            usage.as_json()
        }
        Err(why) => {
            eprintln!(
                "front door: {SWITCH}: redeeming for user {}: {why}",
                user.id
            );
            return Some(server_error(buy, &visit, json));
        }
    };
    let mut out = Map::new();
    out.insert("success".into(), Json::Bool(true));
    out.insert(
        "message".into(),
        Json::String(buy.text(locale, "coupons.redeemed_success")),
    );
    out.insert("coupon".into(), Json::Object(coupon_json(&coupon)));
    out.insert("limits".into(), Json::Object(limits));
    visit.respond_json(site, rails_session::as_json_encode(&Json::Object(out)))
}

/// An exception the action does not rescue: PublicExceptions' JSON for a JSON request, else the
/// 500 page; no cookie either way.
fn server_error(buy: &super::Buy, visit: &Visit, json: bool) -> Response {
    if !json {
        return buy.server_error(visit);
    }
    let mut response = Response::new(Body::from(SERVER_ERROR_JSON));
    *response.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
    let out = response.headers_mut();
    out.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    out.insert(
        header::CONTENT_LENGTH,
        HeaderValue::from(SERVER_ERROR_JSON.len()),
    );
    out.insert(header::STRICT_TRANSPORT_SECURITY, headers::HSTS);
    out.insert("x-request-id", visit.request_id());
    out.insert("x-runtime", headers::runtime(visit.started()));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coupon_as_config_coupon_as_json() {
        let mut coupon = Coupon::plain("ABC");
        coupon.bonus_credits = 100;
        assert_eq!(
            Json::Object(coupon_json(&coupon)).to_string(),
            r#"{"code":"ABC","unlimited":false,"bonus_summary_translations":0,"bonus_jobs_translations":0,"bonus_cv_builder_generations":0,"bonus_job_based_generations":0,"bonus_credits":100}"#
        );
    }

    /// The Rails lines this unit copies: change them together.
    #[test]
    fn copies_what_rails_declares() {
        let root = std::path::Path::new(crate::original::ROOT);
        let read = |path: &str| std::fs::read_to_string(root.join(path)).expect("the Rails source");
        let controller = read("packs/accounts/app/controllers/api/coupons_controller.rb");
        for line in [
            "rate_limit_per_user to: 5, within: 10.minutes, only: :redeem, name: \"coupon\"",
            "code = params[:code].to_s.strip",
            "return render json: { error: I18n.t(\"coupons.code_required\") }, status: :unprocessable_entity",
            "coupon = CouponService.redeem(current_user, code)",
            "limits = current_user.usage_limits.as_json",
            "message: I18n.t(\"coupons.redeemed_success\"),",
            "coupon: coupon.as_json,",
            "render json: { error: I18n.t(\"coupons.already_redeemed\") }, status: :unprocessable_entity",
            "render json: { error: I18n.t(\"coupons.invalid_or_expired\") }, status: :not_found",
        ] {
            assert!(controller.contains(line), "coupons_controller.rb: {line}");
        }
        let limit = read("app/controllers/concerns/user_rate_limit.rb");
        assert!(limit.contains("render json: { error: message }, status: :too_many_requests"));
        let coupon = read("packs/accounts/app/services/config_coupon.rb");
        assert!(coupon.contains(
            "bonus_job_based_generations: bonus_job_based_generations,\n      bonus_credits: bonus_credits"
        ));
    }
}
