//! Buying and redeeming: CreditsController#purchase and #complete (packs/billing) and
//! ProfilesController#redeem_coupon (packs/accounts), for a signed-in user, with every effect Rails
//! has:
//!
//! - `coupon`: `POST /profile/redeem_coupon`: the `coupon` rate limit, `CouponService.redeem`
//!   (config/coupons.yml read at start, the redemption set in Redis, the bonus credits in the
//!   ledger), the flash and the redirect;
//! - `purchase`: `POST /credits/purchase`: the `purchase` rate limit, `Checkout#start!` (the
//!   pending purchase, Moyasar's invoice, its id and URL) and the redirect to the checkout;
//! - `complete`: `GET /credits/complete`: `Checkout#settle!` (Moyasar's invoice read back, the
//!   credits granted once under the purchase's lock) and the redirect with its flash.
//!
//! What they share: who Rust serves (a signed-in session without a flash, the user's saved locale,
//! HTML; `track_event` through `effects::posthog`), the
//! `rate_limit_per_user` counters as Solid Cache rows (`effects::solid_cache`) and Rails' answer to
//! one past its limit (`render_rate_limited`: `redirect_back` with the alert), and the texts.
//!
//! Everything that sends a request to Rails is decided before the first write (the counter); from
//! there on Rust answers, as Rails would, with Rails' 500 page for what Rails does not rescue.

pub mod callback;
pub mod complete;
pub mod coupon;
pub mod coupon_api;
pub mod moyasar;
pub mod purchase;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::body::Bytes;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use sqlx::PgPool;

use super::billing::Ledger;
use super::html::{self, Site, Visit};
use super::resume_edit::Flag;
use crate::effects::pg::Databases;
use crate::effects::solid_cache::{self, namespaced};
use crate::rails_session::PgUsers;

/// `Rails.env`: the cache's namespace (config/cache.yml).
const RAILS_ENV: &str = "production";

/// The flash texts the three actions set, checked at start in both locales.
const TEXTS: [&str; 9] = [
    "ux_i18n.rate_limited",
    "coupons.code_required",
    "coupons.invalid_or_expired",
    "coupons.already_redeemed",
    "coupons.redeemed_success",
    "billing.unknown_pack",
    "billing.checkout_failed",
    "billing.purchase_pending",
    "billing.invoice_description",
];

/// What the three units load at start.
pub struct Buy {
    site: Arc<Site>,
    db: PgUsers,
    ledger: Ledger,
    cache: PgPool,
    /// `Billing.enabled_for?`.
    billing: Flag,
    /// public/404.html and public/500.html, as ShowExceptions sends them.
    not_found: html::NotFoundPages,
    error_page: Bytes,
}

impl Buy {
    /// `Err` (the units stay off) for another `RAILS_ENV` (the rate limits would count in another
    /// cache) or a missing text or page.
    pub fn load(
        root: &Path,
        site: Arc<Site>,
        db: PgUsers,
        ledger: Ledger,
        databases: &Databases,
        env: &impl Fn(&str) -> Option<String>,
    ) -> Result<Self, String> {
        let rails_env = env("RAILS_ENV").unwrap_or_default();
        if rails_env != RAILS_ENV {
            return Err(format!(
                "RAILS_ENV is {rails_env:?}: the rate limits count in production's Solid Cache"
            ));
        }
        for locale in ["ar", "en"] {
            for key in TEXTS.iter().chain(&["billing.purchase_success"]) {
                site.views.text(locale, key)?;
            }
        }
        let read = |name: &str| {
            let path = root.join(name);
            std::fs::read(&path)
                .map(Bytes::from)
                .map_err(|e| format!("{}: {e}", path.display()))
        };
        Ok(Self {
            billing: Flag::load(env, "BILLING"),
            not_found: html::NotFoundPages::load(root)?,
            error_page: read("public/500.html")?,
            site,
            db,
            ledger,
            cache: databases.cache().clone(),
        })
    }

    /// `t(key)` in the request's locale (checked at start).
    fn text(&self, locale: &str, key: &str) -> String {
        self.site.views.text(locale, key).unwrap_or_default()
    }

    /// `redirect_to path, kind => text`.
    fn redirect(
        &self,
        visit: Visit,
        base: &str,
        kind: &'static str,
        text: String,
        path: &str,
    ) -> Response {
        self.redirect_to(visit, kind, text, &format!("{base}{path}"))
    }

    /// The flash, then `redirect_to location`. Called once Rust has written, so it never hands the
    /// request back: a location the response cannot carry (never one these units make) gets the
    /// 500 page.
    fn redirect_to(
        &self,
        mut visit: Visit,
        kind: &'static str,
        text: String,
        location: &str,
    ) -> Response {
        let error = self.server_error(&visit);
        visit.set_flash(kind, text);
        visit.redirect(&self.site, location).unwrap_or_else(|| {
            eprintln!("front door: buy: cannot redirect to {location:?}");
            error
        })
    }

    /// An exception the action does not rescue: Rails' 500 page, no cookie.
    fn server_error(&self, visit: &Visit) -> Response {
        // PublicExceptions answers a JSON request in JSON.
        if visit.format == html::Format::Json {
            const BODY: &str = r#"{"status":500,"error":"Internal Server Error"}"#;
            let mut response = Response::new(axum::body::Body::from(BODY));
            *response.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
            let out = response.headers_mut();
            out.insert(
                header::CONTENT_TYPE,
                header::HeaderValue::from_static("application/json; charset=UTF-8"),
            );
            out.insert(
                header::CONTENT_LENGTH,
                header::HeaderValue::from(BODY.len()),
            );
            out.insert(header::STRICT_TRANSPORT_SECURITY, crate::headers::HSTS);
            out.insert("x-request-id", visit.request_id());
            out.insert("x-runtime", crate::headers::runtime(visit.started()));
            return response;
        }
        html::public_exception(
            StatusCode::INTERNAL_SERVER_ERROR,
            &self.error_page,
            false,
            Some(visit.request_id()),
            visit.started(),
        )
    }

    /// `ActiveRecord::RecordNotFound` or `ActionController::RoutingError`: Rails' 404 page.
    fn not_found(&self, visit: &Visit) -> Response {
        // PublicExceptions answers a JSON request in JSON.
        if visit.format == html::Format::Json {
            return crate::units::not_found::json_not_found(
                visit.head(),
                Some(visit.request_id()),
                visit.started(),
            );
        }
        html::not_found(
            self.not_found.page(visit),
            visit.head(),
            Some(visit.request_id()),
            visit.started(),
        )
    }

    /// One `rate_limit` increment of `rate-limit:<scope>:<name>:<user id>`, in its own
    /// transaction. `Ok(None)` when the entry holds what Rust cannot read (nothing written).
    async fn count(
        &self,
        key: &str,
        within: Duration,
        now: SystemTime,
    ) -> Result<Option<i64>, sqlx::Error> {
        let mut tx = self.cache.begin().await?;
        match solid_cache::increment(&mut tx, key, within, now).await? {
            Some(count) => {
                tx.commit().await?;
                solid_cache::track_writes(&self.cache, 1);
                Ok(Some(count))
            }
            None => {
                tx.rollback().await?;
                Ok(None)
            }
        }
    }
}

/// `rate_limit_per_user`'s key: `rate-limit:<controller_path>:<name>:<current_user.id>`, in the
/// cache's namespace.
fn rate_limit_key(scope: &str, name: &str, user_id: i64) -> Option<String> {
    namespaced(RAILS_ENV, &format!("rate-limit:{scope}:{name}:{user_id}"))
}

/// Where `render_rate_limited`'s `redirect_back fallback_location: root_path` goes, decided before
/// any write: the `Referer` when it is on the request's host (`_url_host_allowed?`), else `/`.
/// A `Referer` Rust does not read as Ruby's `URI` does (repeated, not a plain
/// `http(s)://host[:port]` URL of the plainest characters, a `#`, a stray `%`) also goes to `/`,
/// as Rails' does whenever `URI` raises on it: never a decline.
pub(crate) fn back_location(headers: &HeaderMap, base_url: &str) -> String {
    read_back(headers, base_url).unwrap_or_else(|| format!("{base_url}/"))
}

fn read_back(headers: &HeaderMap, base_url: &str) -> Option<String> {
    let mut referers = headers.get_all(header::REFERER).iter();
    let referer = match (referers.next(), referers.next()) {
        (None, _) => return Some(format!("{base_url}/")),
        (Some(referer), None) => referer.to_str().ok()?,
        (Some(_), Some(_)) => return None,
    };
    if referer.is_empty() {
        // `request.referer` is "", which `redirect_back` takes as present and on no host:
        // `_url_host_allowed?("")` is false (not a path), so the fallback.
        return Some(format!("{base_url}/"));
    }
    // A path (`_url_host_allowed?`: no host, starts with one `/`): `redirect_to` puts it on the
    // request's own host, fragment and all.
    if referer.starts_with('/') && !referer.starts_with("//") {
        let (path, fragment) = referer.split_once('#').unwrap_or((referer, ""));
        if !plain_tail(path) || !plain_tail(fragment) || fragment.contains(['#', '?']) {
            return None;
        }
        return Some(format!("{base_url}{referer}"));
    }
    let rest = referer
        .strip_prefix("https://")
        .or_else(|| referer.strip_prefix("http://"))?;
    let (authority, tail) = match rest.find(['/', '?']) {
        Some(at) => rest.split_at(at),
        None => (rest, ""),
    };
    let host = match authority.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => host,
        Some(_) => return None,
        None => authority,
    };
    let plain_host = !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
    if !plain_host || !plain_tail(tail) {
        return None;
    }
    let request_host = base_url
        .strip_prefix("https://")
        .or_else(|| base_url.strip_prefix("http://"))
        .map(|h| h.rsplit_once(':').map_or(h, |(host, _)| host))?;
    if host == request_host {
        Some(referer.to_string())
    } else {
        Some(format!("{base_url}/"))
    }
}

/// A path and query of RFC 3986's characters (no fragment), each `%` starting an escape.
fn plain_tail(tail: &str) -> bool {
    let bytes = tail.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%' {
            if i + 2 >= bytes.len()
                || !(bytes[i + 1].is_ascii_hexdigit() && bytes[i + 2].is_ascii_hexdigit())
            {
                return false;
            }
            i += 3;
            continue;
        }
        if !(b.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/?".contains(&b)) {
            return false;
        }
        i += 1;
    }
    true
}

/// Ruby's `String#strip` (3.3) on ASCII text: NUL and `\t\n\v\f\r ` off both ends.
fn ruby_strip(text: &str) -> &str {
    text.trim_matches(['\0', '\t', '\n', '\x0b', '\x0c', '\r', ' '])
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn back(referer: Option<&str>) -> Option<String> {
        let read = read_back(&referer_headers(referer), "https://seera.test");
        // Whatever `read_back` cannot read goes to `/`.
        assert_eq!(
            back_location(&referer_headers(referer), "https://seera.test"),
            read.clone().unwrap_or_else(|| "https://seera.test/".into())
        );
        read
    }

    fn referer_headers(referer: Option<&str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(referer) = referer {
            headers.insert(
                header::REFERER,
                HeaderValue::from_str(referer).expect("a value"),
            );
        }
        headers
    }

    #[test]
    fn goes_back_as_redirect_back_does() {
        assert_eq!(back(None).as_deref(), Some("https://seera.test/"));
        assert_eq!(
            back(Some("/profile#x")).as_deref(),
            Some("https://seera.test/profile#x")
        );
        assert_eq!(
            back(Some("/credits?a=1")).as_deref(),
            Some("https://seera.test/credits?a=1")
        );
        assert_eq!(back(Some("//evil.test/x")), None);
        assert_eq!(back(Some("/a b")), None);
        assert_eq!(back(Some("")).as_deref(), Some("https://seera.test/"));
        assert_eq!(
            back(Some("https://seera.test/profile")).as_deref(),
            Some("https://seera.test/profile")
        );
        assert_eq!(
            back(Some("http://seera.test:3000/credits?a=%2F&b=1")).as_deref(),
            Some("http://seera.test:3000/credits?a=%2F&b=1")
        );
        assert_eq!(
            back(Some("https://seera.test")).as_deref(),
            Some("https://seera.test")
        );
        assert_eq!(
            back(Some("https://evil.test/profile")).as_deref(),
            Some("https://seera.test/")
        );
        for unread in [
            "https://seera.test/a#b",
            "https://seera.test/%zz",
            "https://seera.test/%",
            "https://u@seera.test/",
            "https://seera.test:x/",
            "https://seera.test/a b",
            "javascript:alert(1)",
            "https://[::1]/",
        ] {
            assert_eq!(back(Some(unread)), None, "{unread}");
        }
    }

    #[test]
    fn strips_as_ruby() {
        assert_eq!(ruby_strip("\0 \tab c\x0b\x0c\r\n"), "ab c");
        assert_eq!(ruby_strip(""), "");
    }

    #[test]
    fn keys_as_rate_limit_writes_them() {
        assert_eq!(
            rate_limit_key("profiles", "coupon", 7).as_deref(),
            Some("production:rate-limit:profiles:coupon:7")
        );
        assert_eq!(
            rate_limit_key("credits", "purchase", 3_000_000_012).as_deref(),
            Some("production:rate-limit:credits:purchase:3000000012")
        );
    }
}
