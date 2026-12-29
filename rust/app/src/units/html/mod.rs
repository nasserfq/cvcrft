//! What the HTML page units (pages, SEO, home) share: who may be served, the session and CSRF
//! tokens, the locale, and the headers around the page, as ApplicationController and production's
//! middleware give them to a visitor who is not signed in.
//!
//! A visit is served in Rust only when Rails is sure to give the same answer: GET or HEAD with no
//! body, a browser `allow_browser` lets through, an HTML `Accept`, no XHR, only the query keys
//! below, no remember-me cookie, and either no session or one Rust can read that holds nothing but
//! `session_id` and `_csrf_token` (no signed-in user, no flash, no return path). Everything else
//! goes to Rails, which is also the answer whenever a template cannot render.
//!
//! The page carries CSRF tokens, so Rails keeps the session: it writes `_cvcraft_session` on every
//! page (the cookie store commits a session it loaded, and `expire_after` rewrites the cookie),
//! with a new `_csrf_token` and `session_id` the first time. Rust writes the same cookie with
//! `rails_session`, from the same `SECRET_KEY_BASE`.

pub mod assets;
pub mod i18n;
pub mod old_browser;
pub mod public;
pub mod views;

use std::path::Path;
use std::time::{Instant, SystemTime};

use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use minijinja::Value;
use serde_json::{Map, Value as Json};
use sha2::{Digest, Sha256};

use crate::headers::{self, Rails};
use crate::rails_session::{
    self, CSRF_SESSION_KEY, Keys, REMEMBER_COOKIE, RealToken, SESSION_COOKIE, WARDEN_USER_KEY,
    WardenUser,
};
use views::Views;

const HTML: &str = "text/html; charset=utf-8";
const JSON: &str = "application/json; charset=utf-8";
/// Rails' default `Cache-Control` for an answer that sets none.
const PRIVATE: &str = "max-age=0, private, must-revalidate";
/// Rack::ETag's `Cache-Control` for an answer it does not tag (a status other than 200 or 201).
const NO_CACHE: &str = "no-cache";

/// Query keys a page may carry that Rails reads nowhere on these pages (campaign tags), besides
/// `locale`. Any other key, `format` and the route's own names included, goes to Rails.
const HARMLESS_QUERY: [&str; 3] = ["gclid", "fbclid", "ref"];

/// The writable pool for what `switch_locale` and Devise write on the user with no Rails behind
/// the front door (`Visit::sign_in_as`, `forget_me!`): its own connections, opened on first use.
pub fn writer() -> &'static sqlx::PgPool {
    static WRITER: std::sync::OnceLock<sqlx::PgPool> = std::sync::OnceLock::new();
    WRITER.get_or_init(rails_session::PgUsers::writer_from_env)
}

/// In a unit's `harmless` list: any plain query key is one the action reads nowhere (or reads
/// through `Visit::param`), as for a provider's callback, which may add keys of its own.
pub const ANY_QUERY_KEY: &str = "*";

/// What every page unit loads at start.
pub struct Site {
    pub views: Views,
    rails: Rails,
    keys: Keys,
}

impl Site {
    /// From the Rails root and the environment Rails reads too (`SECRET_KEY_BASE`, the CSP and
    /// PostHog variables). An `Err` keeps the unit off.
    pub fn load(root: &Path) -> Result<Self, String> {
        Ok(Self {
            views: Views::load(root, |name| std::env::var(name).ok())?,
            rails: Rails::from_env()?,
            keys: Keys::from_env()?,
        })
    }

    #[cfg(test)]
    pub fn for_tests(secret_key_base: &str) -> Self {
        Self {
            views: Views::with_stylesheet(
                Path::new(crate::original::ROOT),
                |_| None,
                "/assets/application-0123abcd.css".into(),
            )
            .expect("views"),
            rails: Rails::with_env(|_| None).expect("headers"),
            keys: Keys::derive(secret_key_base),
        }
    }

    pub fn keys(&self) -> &Keys {
        &self.keys
    }
}

/// A request Rust may answer, read as Rails reads it.
pub struct Visit {
    started: Instant,
    now: SystemTime,
    head: bool,
    pub path: String,
    /// `I18n.locale` for the request.
    pub locale: &'static str,
    /// `params[:locale]` and the `locale` cookie, which `switch_locale` reads.
    param_locale: Option<String>,
    cookie_locale: Option<String>,
    /// The `locale` cookie `switch_locale` sets, if any.
    set_locale: Option<String>,
    session: Map<String, Json>,
    /// The session's CSRF token: made when a page prints one (`Visit::read`), left as it is for a
    /// signed-in JSON answer, which prints none (`None` when the session holds none).
    real_token: Option<RealToken>,
    request_id: HeaderValue,
    if_none_match: Option<HeaderValue>,
    /// Rails answers `Vary: Accept` when it read the format from `Accept`.
    vary_accept: bool,
    /// HomeController's `edge_cacheable?`: no query, no session cookie, no locale cookie (`None`
    /// when Rust cannot tell).
    pub first_visit: Option<bool>,
    /// `request.session_options[:skip]`: the session cookie is not written.
    skip_session: bool,
    /// `request.format`, as `respond_to` reads it.
    pub format: Format,
    /// A POST, PATCH, PUT or DELETE (`read_signed_in_write`).
    write: bool,
    /// The flash this answer leaves in the session for the next request (`flash[:notice]` before a
    /// redirect).
    flash: Option<(&'static str, String)>,
    /// The query parameters a unit let through (`harmless`), as `params` reads them.
    params: Vec<(String, Option<String>)>,
    /// `Set-Cookie` lines written before the locale and session cookies (Devise deleting a
    /// remember-me cookie it could not use, `public::Door`).
    extra_cookies: Vec<String>,
}

/// Why Rust leaves a visit to Rails: a fixed word for the fallback log (`why=`).
pub type Why = &'static str;

/// `request.format` as `respond_to` and `formats` read it: the path's `.json`
/// (`params[:format]`), else `Accept`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Html,
    Json,
    /// `*/*`: `respond_to` picks its first format.
    Any,
}

/// The requests a unit lets through: the method, and what `Accept` (and the path's format) may
/// be. Any other request goes to Rails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Accepts {
    /// A page (GET or HEAD, no body): an HTML `Accept` only (`html_accept`).
    Html,
    /// A JSON endpoint (GET or HEAD, no body); `true` when the path ended in `.json`
    /// (`Accept` unread, no `Vary`), else the format `json_accept` reads.
    Json(bool),
    /// A write (POST, PATCH, PUT or DELETE, with a body or none); `true` when the path ended in
    /// `.json` (as `Json(true)`), else in the format `json_accept` reads, as `Json(false)`.
    Write(bool),
    /// A form posted with POST or DELETE whose answer is a redirect: no format read, no `Vary`.
    Form,
    /// A GET (no body) whose answer is a redirect, whatever it accepts: a sign-in provider sending
    /// the visitor back (no format read, no `Vary`).
    Return,
    /// An admin form (POST, PATCH, PUT or DELETE): a redirect, or the form again as HTML, so an
    /// HTML `Accept` only (`html_accept`, whose `Vary` the form page sends).
    AdminWrite,
}

/// Which sessions a unit serves.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sessions {
    /// No session, or one holding only `session_id` and `_csrf_token` (a page for anyone).
    Anonymous,
    /// A Warden user, and besides it only `session_id`, `_csrf_token` and `user_return_to` (no
    /// flash). The user is checked against the database before the answer (`sign_in`).
    SignedIn,
    /// The admin panel: `Anonymous`, or a session `SignedIn` would take (Warden user unchecked),
    /// either also with a flash (the page after an admin write shows it).
    AdminFlashed,
    /// No Warden user: what `Anonymous` allows, a `user_return_to` and a flash of `notice` and
    /// `alert` texts (the login page, which shows them).
    Flashed,
    /// A social sign-in under way: what `Flashed` allows but no flash, and what OmniAuth and
    /// `before_request_phase` keep between the request phase and the callback (`social`).
    Social,
    /// What `SignedIn` allows, with a `flash` (`Flash::from_session` checks it): only with no
    /// Rails behind the front door (`read_signed_in_flashed`).
    SignedInFlashed,
    /// What `Social` allows, also with a Warden user and a flash (`social_signed_in`): only with
    /// no Rails behind the front door (`read_social_form`, `read_social_callback`).
    SocialSignedIn,
}

/// A flash the login page shows: `flash[:notice]` and `flash[:alert]` after
/// `Flash::FlashHash.from_session_value` dropped the discarded ones.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Flash {
    pub notice: Option<String>,
    pub alert: Option<String>,
}

impl Flash {
    /// The flash the login page prints with no Rails behind the front door, whatever the session
    /// holds: `flash[:notice]` and `flash[:alert]` as ERB prints them (`to_s`: a text, a number,
    /// `true`/`false`; `nil` prints nothing), and the rest dropped, as `commit_flash` drops every
    /// key once the page has loaded the flash. A value of another shape is not shown.
    pub fn lenient(value: Option<&Json>) -> Self {
        let flashes = value
            .and_then(|value| value.get("flashes"))
            .and_then(Json::as_object);
        let discard: Vec<&str> = value
            .and_then(|value| value.get("discard"))
            .and_then(Json::as_array)
            .map(|list| list.iter().filter_map(Json::as_str).collect())
            .unwrap_or_default();
        let text = |key: &str| -> Option<String> {
            if discard.contains(&key) {
                return None;
            }
            match flashes?.get(key)? {
                Json::String(text) => Some(text.clone()),
                Json::Number(number) => Some(number.to_string()),
                Json::Bool(flag) => Some(flag.to_string()),
                _ => None,
            }
        };
        Self {
            notice: text("notice"),
            alert: text("alert"),
        }
    }

    /// The session's `flash` as Rails 8.1 stores it (`{"discard": [...], "flashes": {...}}`),
    /// or `None` when it holds anything but `notice` and `alert` texts. With no Rails behind the
    /// front door, other keys (Devise's `timedout: true`) are taken too, whatever they hold: no
    /// view reads them (they print `flash[:notice]` and `flash[:alert]` only), and they go or stay
    /// with the rest, as `commit_flash` and `flash.keep` treat every key alike.
    fn from_session(value: &Json) -> Option<Self> {
        let value = value.as_object()?;
        if value.keys().any(|key| key != "discard" && key != "flashes") {
            return None;
        }
        let discard = match value.get("discard") {
            None | Some(Json::Null) => Vec::new(),
            Some(list) => list
                .as_array()?
                .iter()
                .map(|key| key.as_str())
                .collect::<Option<Vec<_>>>()?,
        };
        let mut flash = Self::default();
        for (key, text) in value.get("flashes")?.as_object()? {
            if key != "notice" && key != "alert" {
                continue;
            }
            let text = text.as_str()?.to_string();
            let kept = !discard.contains(&key.as_str());
            match key.as_str() {
                "notice" => flash.notice = kept.then_some(text),
                "alert" => flash.alert = kept.then_some(text),
                _ => return None,
            }
        }
        Some(flash)
    }
}

impl Visit {
    /// The visit, or `None` when Rails should answer it.
    pub fn read(req: &Request, keys: &Keys) -> Option<Self> {
        let (mut visit, _) = Self::read_as(req, keys, Sessions::Anonymous, &[], Accepts::Html)?;
        visit.real_token = Some(RealToken::from_session(&mut visit.session)?);
        Some(visit)
    }

    /// An admin page's visit (a session with no user or a signed-in one; the page prints CSRF
    /// tokens, made as `read` makes them), also with a flash in the session (`redirect_to ..., notice:` after an admin
    /// write): taken out of the session, as `commit_flash` does once the page has shown it, and
    /// returned as `(key, text)` pairs in the order the page prints them. `None` for a flash that
    /// holds anything but texts.
    pub fn read_admin_flashed(req: &Request, keys: &Keys) -> Option<(Self, Vec<(String, String)>)> {
        let (mut visit, _) = Self::read_as(req, keys, Sessions::AdminFlashed, &[], Accepts::Html)?;
        let flash = match visit.session.shift_remove("flash") {
            Some(value) => admin_flash(&value)?,
            None => Vec::new(),
        };
        visit.real_token = Some(RealToken::from_session(&mut visit.session)?);
        Some((visit, flash))
    }

    /// An admin form's write (POST, PATCH, PUT or DELETE, the body the unit reads and checks
    /// itself): a session `read_admin` takes, an HTML `Accept`. The session's CSRF token is left
    /// as it is (`None` when it has none: no token can pass then).
    /// A flash left in the session is taken out and returned, as `read_admin_flashed` does: the
    /// write's own flash replaces it, and a page it renders would print it.
    pub fn read_admin_write(req: &Request, keys: &Keys) -> Option<(Self, Vec<(String, String)>)> {
        let (mut visit, _) =
            Self::read_as(req, keys, Sessions::AdminFlashed, &[], Accepts::AdminWrite)?;
        let flash = match visit.session.shift_remove("flash") {
            Some(value) => admin_flash(&value)?,
            None => Vec::new(),
        };
        visit.real_token = match visit.session.get(CSRF_SESSION_KEY) {
            Some(token) => Some(RealToken::decode(token.as_str()?)?),
            None => None,
        };
        Some((visit, flash))
    }

    /// The form a failed admin write renders again (`render :new, status: :unprocessable_entity`)
    /// prints CSRF tokens: the session's, made when it has none.
    pub fn admin_tokens(&mut self) -> Option<()> {
        self.print_tokens()
    }

    /// The login page's visit: as `read`, also with a `user_return_to` and a flash in the
    /// session (`Sessions::Flashed`), and the query keys in `harmless`, which `param` reads. The
    /// flash is taken out of the session, as `commit_flash` does once the page has read it.
    pub fn read_flashed(req: &Request, keys: &Keys, harmless: &[&str]) -> Option<(Self, Flash)> {
        Self::read_flashed_why(req, keys, harmless).ok()
    }

    /// `read_flashed`, or why Rails should answer: a fixed word for the fallback log.
    pub fn read_flashed_why(
        req: &Request,
        keys: &Keys,
        harmless: &[&str],
    ) -> Result<(Self, Flash), Why> {
        let (mut visit, _) = Self::read_why(req, keys, Sessions::Flashed, harmless, Accepts::Html)?;
        let flash = match visit.session.shift_remove("flash") {
            Some(value) => Flash::from_session(&value).ok_or("session-flash")?,
            None => Flash::default(),
        };
        visit.real_token = Some(RealToken::from_session(&mut visit.session).ok_or("csrf-token")?);
        Ok((visit, flash))
    }

    /// A form a signed-in user posts (`button_to ... method: :delete`): as `read_signed_in`, but a
    /// POST or DELETE whose body the unit has read and checked itself, with any `Accept` (the
    /// answer is a redirect).
    ///
    /// With no Rails, also on a session holding a flash, which stays (`flash_kept`).
    pub fn read_signed_in_form(req: &Request, keys: &Keys) -> Option<(Self, WardenUser)> {
        Self::read_signed_in_flashed_as(req, keys, &[], Accepts::Form)
            .map(|(visit, user, _)| (visit, user))
    }

    /// A form a visitor who is not signed in posts (the login page's email and code forms): a
    /// POST whose body the unit has read and checks itself, with any `Accept` (the answer is a
    /// redirect), and a session `read_flashed` would serve but without a flash. The session's
    /// CSRF token is left as it is (`None` when it has none: no token can pass then).
    pub fn read_anonymous_form(req: &Request, keys: &Keys) -> Option<Self> {
        if req.method() != Method::POST {
            return None;
        }
        let (mut visit, _) = Self::read_as(req, keys, Sessions::Flashed, &[], Accepts::Form)?;
        if visit.session.contains_key("flash") {
            return None;
        }
        visit.real_token = match visit.session.get(CSRF_SESSION_KEY) {
            Some(token) => Some(RealToken::decode(token.as_str()?)?),
            None => None,
        };
        Some(visit)
    }

    /// A form posted by a visitor `read_flashed` would serve (`Admin::EmailLoadTestController`'s
    /// actions, whose answer is a redirect with a flash): as `read_anonymous_form`, but a flash
    /// left in the session is dropped, as the one the action sets replaces it on commit.
    pub fn read_flashed_form(req: &Request, keys: &Keys) -> Option<Self> {
        if req.method() != Method::POST {
            return None;
        }
        let (mut visit, _) = Self::read_as(req, keys, Sessions::Flashed, &[], Accepts::Form)?;
        visit.session.shift_remove("flash");
        visit.real_token = match visit.session.get(CSRF_SESSION_KEY) {
            Some(token) => Some(RealToken::decode(token.as_str()?)?),
            None => None,
        };
        Some(visit)
    }

    /// A JSON answer (`format.json { render json: }`) to a visitor `read` would serve: `None`
    /// unless Rails would pick JSON (`.json`, or `Accept: application/json`). Rails writes the
    /// session back only when the request brought one.
    pub fn read_anonymous_json(
        req: &Request,
        keys: &Keys,
        json_path: bool,
        harmless: &[&str],
    ) -> Option<Self> {
        let (mut visit, _) = Self::read_as(
            req,
            keys,
            Sessions::Anonymous,
            harmless,
            Accepts::Json(json_path),
        )?;
        if visit.format != Format::Json {
            return None;
        }
        if visit.session.is_empty() {
            visit.skip_session = true;
        }
        Some(visit)
    }

    /// The POST that starts a social sign-in (OmniAuth's request phase, a Rack middleware): as
    /// `read_anonymous_form`, also with what an earlier sign-in left in the session
    /// (`Sessions::Social`).
    pub fn read_social_form(req: &Request, keys: &Keys) -> Option<Self> {
        if req.method() != Method::POST {
            return None;
        }
        let (mut visit, _) = Self::read_as(req, keys, Sessions::Social, &[], Accepts::Form)
            .or_else(|| Self::read_social_signed_in(req, keys, &[], Accepts::Form))?;
        visit.real_token = match visit.session.get(CSRF_SESSION_KEY) {
            Some(token) => Some(RealToken::decode(token.as_str()?)?),
            None => None,
        };
        Some(visit)
    }

    /// A provider's callback (a GET with the query keys in `harmless`, which `param` reads), on a
    /// session `Sessions::Social` allows, or with no Rails behind the front door one
    /// `Sessions::SocialSignedIn` allows (`warden_user` names its user). The CSRF token is left
    /// as it is.
    ///
    /// Any other plain query key is taken too: OmniAuth's callback phase reads
    /// `state`, `code` and the error keys, and the callback action reads no parameter, so a key a
    /// provider adds that the unit does not list changes nothing.
    pub fn read_social_callback(req: &Request, keys: &Keys, harmless: &[&str]) -> Option<Self> {
        let mut listed = harmless.to_vec();
        listed.push(ANY_QUERY_KEY);
        let harmless = listed.as_slice();
        let (visit, _) = Self::read_as(req, keys, Sessions::Social, harmless, Accepts::Return)
            .or_else(|| Self::read_social_signed_in(req, keys, harmless, Accepts::Return))?;
        Some(visit)
    }

    /// `Sessions::SocialSignedIn`.
    fn read_social_signed_in(
        req: &Request,
        keys: &Keys,
        harmless: &[&str],
        accepts: Accepts,
    ) -> Option<(Self, Option<WardenUser>)> {
        Self::read_as(req, keys, Sessions::SocialSignedIn, harmless, accepts)
    }

    /// The Warden user the session names, still unchecked (`None` for none).
    pub fn warden_user(&self) -> Option<WardenUser> {
        WardenUser::from_session(&self.session)
    }

    /// Warden finding no user for the session's (`current_user` nil): the key leaves the session,
    /// as `SessionSerializer#fetch` deletes it.
    pub fn drop_warden_user(&mut self) {
        self.session.shift_remove(WARDEN_USER_KEY);
    }

    /// `session[key] = value`.
    pub fn put(&mut self, key: &str, value: Json) {
        self.session.insert(key.to_string(), value);
    }

    /// The session's `key` when it holds a string.
    pub fn session_string(&self, key: &str) -> Option<&str> {
        self.session.get(key).and_then(Json::as_str)
    }

    /// `session.delete(key)`.
    pub fn take(&mut self, key: &str) -> Option<Json> {
        self.session.shift_remove(key)
    }

    /// Devise's `sign_in(:user, user)` on a session with no user: Warden stores `[[id], salt]`
    /// and asks the store to renew the session (a new `session_id`, in the old one's place). Keys
    /// starting with `devise.` go (`expire_data_after_sign_in!`). The CSRF token stays where it
    /// was, unchanged: after a POST that passed the forgery check, Rails' session still holds the
    /// request's token, so forms already on the page
    /// keep working.
    pub fn sign_in_user(&mut self, id: i64, encrypted_password: &str) {
        self.expire_data_after_sign_in();
        self.session.insert(
            WARDEN_USER_KEY.into(),
            WardenUser::to_value(id, encrypted_password),
        );
        if let Some(id) = self.session.get_mut("session_id") {
            *id = Json::String(rails_session::new_session_id());
        }
    }

    /// Devise's `expire_data_after_sign_in!`: keys starting with `devise.` leave the session. All
    /// `sign_in(:user, user)` does when the session's user is that user already.
    pub fn expire_data_after_sign_in(&mut self) {
        self.session.retain(|key, _| !key.starts_with("devise."));
    }

    /// As `read_signed_in_with`, also for a session holding a flash of `notice` and `alert` texts
    /// (the one `verify_otp` leaves before its redirect, `redirect_to ..., alert:`) when there is
    /// no Rails behind the front door. The flash is returned and left in
    /// the session, as Rails leaves it for an action that never reads `flash`: a page whose view
    /// reads it calls `sweep_flash` (`commit_flash` drops what the request loaded), a redirect
    /// with `flash.keep` leaves it.
    pub fn read_signed_in_flashed(
        req: &Request,
        keys: &Keys,
        harmless: &[&str],
    ) -> Option<(Self, WardenUser, Flash)> {
        Self::read_signed_in_flashed_as(req, keys, harmless, Accepts::Html)
    }

    /// A JSON answer (`read_signed_in_json`) also on a session holding a flash with no Rails, and
    /// with the query keys in `harmless`, which `param` reads.
    pub fn read_signed_in_json_flashed_with(
        req: &Request,
        keys: &Keys,
        json_path: bool,
        harmless: &[&str],
    ) -> Option<(Self, WardenUser, Flash)> {
        Self::read_signed_in_flashed_as(req, keys, harmless, Accepts::Json(json_path))
    }

    /// As `read_signed_in_form` (a POST or DELETE whose body the unit reads and checks itself),
    /// also for a session holding a flash with no Rails behind the front door. The visit only,
    /// as `otp::Posted` reads it (`warden_user` names the user).
    pub fn read_signed_in_form_flashed(req: &Request, keys: &Keys) -> Option<Self> {
        Self::read_signed_in_flashed_as(req, keys, &[], Accepts::Form).map(|(visit, ..)| visit)
    }

    /// `SignedIn`, else (with no Rails) `SignedInFlashed`, as `accepts` reads the request; the
    /// session's CSRF token decoded and left as it is.
    ///
    /// `flash_kept`: an action that never touches `flash` leaves what the session holds as it is
    /// (`commit_flash` only writes a flash the request loaded), so the readers whose actions never
    /// read it take such a session too and keep the flash for the page that prints it.
    fn read_signed_in_flashed_as(
        req: &Request,
        keys: &Keys,
        harmless: &[&str],
        accepts: Accepts,
    ) -> Option<(Self, WardenUser, Flash)> {
        let (mut visit, user, flash) =
            match Self::read_as(req, keys, Sessions::SignedIn, harmless, accepts) {
                Some((visit, user)) => (visit, user, Flash::default()),
                None => {
                    let (visit, user) =
                        Self::read_as(req, keys, Sessions::SignedInFlashed, harmless, accepts)?;
                    let flash = Flash::from_session(visit.session.get("flash")?)?;
                    (visit, user, flash)
                }
            };
        visit.real_token = match visit.session.get(CSRF_SESSION_KEY) {
            Some(token) => Some(RealToken::decode(token.as_str()?)?),
            None => None,
        };
        Some((visit, user?, flash))
    }

    /// `commit_flash` after a view read `flash`: what the request loaded is dropped from the
    /// session (a flash this answer sets is still written).
    pub fn sweep_flash(&mut self) {
        self.session.shift_remove("flash");
    }

    /// A signed-in visit and the user its session names, still unchecked: the user must be found
    /// (`rails_session::PgUsers::session_user`) and the locale settled with `sign_in` before
    /// answering. `None` when Rails should answer: no user in the session, a flash or any other
    /// key, or anything `read` refuses.
    pub fn read_signed_in(req: &Request, keys: &Keys) -> Option<(Self, WardenUser)> {
        Self::read_signed_in_with(req, keys, &[])
    }

    /// As `read_signed_in`, also taking the query keys in `harmless`, which the unit's action and
    /// view read nowhere (the edit page's `step`).
    ///
    /// With no Rails, also on a session holding a flash, which stays (`flash_kept`): for the
    /// actions whose views never read `flash` (the callers that print it use
    /// `read_signed_in_flashed`).
    pub fn read_signed_in_with(
        req: &Request,
        keys: &Keys,
        harmless: &[&str],
    ) -> Option<(Self, WardenUser)> {
        Self::read_signed_in_flashed_as(req, keys, harmless, Accepts::Html)
            .map(|(visit, user, _)| (visit, user))
    }

    /// A signed-in visit to a JSON endpoint (`render json:`), with the format Rails negotiates:
    /// `json_path` when the route's path ended in `.json` (`params[:format]`, `Accept` unread),
    /// else from `Accept` (`json_accept`). The session's CSRF token is left as it is: a JSON
    /// answer prints none. `None` when Rails should answer, as `read_signed_in`.
    ///
    /// With no Rails, also on a session holding a flash, which stays (`flash_kept`): a JSON
    /// answer never reads it.
    pub fn read_signed_in_json(
        req: &Request,
        keys: &Keys,
        json_path: bool,
    ) -> Option<(Self, WardenUser)> {
        Self::read_signed_in_flashed_as(req, keys, &[], Accepts::Json(json_path))
            .map(|(visit, user, _)| (visit, user))
    }

    /// A JSON endpoint anyone may call, which renders JSON whatever the format (no `respond_to`):
    /// a session `read` would serve (`None` user), or one `read_signed_in_json` would (its Warden
    /// user, still unchecked). The CSRF token is left as it is.
    pub fn read_any_json(req: &Request, keys: &Keys) -> Option<(Self, Option<WardenUser>)> {
        if let Some((mut visit, user)) =
            Self::read_as(req, keys, Sessions::Anonymous, &[], Accepts::Json(false))
        {
            visit.real_token = match visit.session.get(CSRF_SESSION_KEY) {
                Some(token) => Some(RealToken::decode(token.as_str()?)?),
                None => None,
            };
            return Some((visit, user));
        }
        let (visit, user, _) =
            Self::read_signed_in_flashed_as(req, keys, &[], Accepts::Json(false))?;
        Some((visit, Some(user)))
    }

    /// LocalesController#update for a valid `locale`: `switch_locale` reads the route's
    /// `params[:locale]` first, and the action sets the cookie whether or not it changed.
    pub fn choose_locale(&mut self, locale: &'static str) {
        self.locale = locale;
        let expires = headers::http_date(headers::a_year_after(self.now));
        self.set_locale = Some(format!(
            "locale={locale}; path=/; expires={expires}; httponly; samesite=lax; secure"
        ));
    }

    /// A signed-in write (POST, PATCH, PUT or DELETE, with a body or none), read as
    /// `read_signed_in_json(.., false)` reads a GET, `*/*` as HTML (every write's `respond_to`
    /// lists `format.html` first). The unit still checks its CSRF token (`verified`) before
    /// writing anything: a request that fails it goes to Rails, which refuses it.
    pub fn read_signed_in_write(req: &Request, keys: &Keys) -> Option<(Self, WardenUser)> {
        Self::read_signed_in_write_to(req, keys, false)
    }

    /// As `read_signed_in_write`, for a route whose path may end in `.json`: `json_path` when it
    /// did (`params[:format]`: JSON whatever the `Accept`, no `Vary`).
    ///
    /// With no Rails, also on a session holding a flash, which stays (`flash_kept`) unless the
    /// answer sets its own (`set_flash` replaces it, as `redirect_to ..., notice:` does).
    pub fn read_signed_in_write_to(
        req: &Request,
        keys: &Keys,
        json_path: bool,
    ) -> Option<(Self, WardenUser)> {
        let (mut visit, user, _) =
            Self::read_signed_in_flashed_as(req, keys, &[], Accepts::Write(json_path))?;
        visit.html_first();
        Some((visit, user))
    }

    /// `respond_to` with `format.html` listed first: `*/*` (`Format::Any`) is answered as HTML.
    pub fn html_first(&mut self) {
        if self.format == Format::Any {
            self.format = Format::Html;
        }
    }

    fn read_as(
        req: &Request,
        keys: &Keys,
        sessions: Sessions,
        harmless: &[&str],
        accepts: Accepts,
    ) -> Option<(Self, Option<WardenUser>)> {
        Self::read_why(req, keys, sessions, harmless, accepts).ok()
    }

    /// A page for anyone (`read`), or why Rails should answer it: a fixed word for the fallback
    /// log (`original::declined`), and the cue for `public::Door` when no Rails is behind the
    /// front door.
    pub fn read_page(req: &Request, keys: &Keys) -> Result<Self, Why> {
        let (mut visit, _) = Self::read_why(req, keys, Sessions::Anonymous, &[], Accepts::Html)?;
        visit.real_token = Some(RealToken::from_session(&mut visit.session).ok_or("csrf-token")?);
        Ok(visit)
    }

    /// `read_as`, with why Rails should answer when Rust does not.
    fn read_why(
        req: &Request,
        keys: &Keys,
        sessions: Sessions,
        harmless: &[&str],
        accepts: Accepts,
    ) -> Result<(Self, Option<WardenUser>), Why> {
        let started = Instant::now();
        let now = SystemTime::now();
        let (method, headers) = (req.method(), req.headers());
        let method_ok = match accepts {
            Accepts::Write(_) | Accepts::AdminWrite => {
                [Method::POST, Method::PATCH, Method::PUT, Method::DELETE].contains(method)
            }
            Accepts::Form => method == Method::POST || method == Method::DELETE,
            Accepts::Return => method == Method::GET,
            Accepts::Html | Accepts::Json(_) => method == Method::GET || method == Method::HEAD,
        };
        if !method_ok {
            return Err("method");
        }
        if matches!(accepts, Accepts::Return | Accepts::Html | Accepts::Json(_))
            && headers::has_body(headers)
        {
            return Err("body");
        }
        if headers::upgrades(headers) {
            return Err("upgrade");
        }
        if !matches!(sessions, Sessions::AdminFlashed) && !headers::browser_allowed(headers) {
            return Err("browser");
        }
        // `X-Requested-With` (an extension, jQuery): a page for anyone leaves it to
        // `public::Door`, which answers it as Rails does; any other page renders as without it
        // (with no Rails, refusing it would be a 503; `request.xhr?` changes nothing it renders).
        if headers.contains_key("x-requested-with") && matches!(sessions, Sessions::Anonymous) {
            return Err("xhr");
        }
        // A signed-in page answers what a page for anyone leaves to `public::Door` (any query key
        // it does not read, `text/html` listed first): with no Rails, refusing would be a 503.
        let lenient = matches!(sessions, Sessions::SignedIn | Sessions::SignedInFlashed);
        let (format, vary_accept) = match accepts {
            Accepts::Html | Accepts::AdminWrite => (
                Format::Html,
                html_accept(headers)
                    .or_else(|| (lenient && html_first(headers)).then_some(true))
                    .ok_or("accept")?,
            ),
            Accepts::Json(true) | Accepts::Write(true) => (Format::Json, false),
            Accepts::Json(false) | Accepts::Write(false) => json_accept(headers).ok_or("accept")?,
            // A form's answer is a redirect, which reads no format and sends no `Vary`.
            Accepts::Form | Accepts::Return => (Format::Html, false),
        };
        let admin = matches!(sessions, Sessions::AdminFlashed);
        let query = if admin {
            Query {
                locale: None,
                empty: req.uri().query().is_none_or(str::is_empty),
                params: Vec::new(),
            }
        } else {
            Query::read(req.uri().query(), harmless, lenient).ok_or("query")?
        };
        let cookies = Cookies::read(headers).ok_or("cookies")?;
        if cookies.get(REMEMBER_COOKIE).is_some() {
            return Err("remember-me");
        }
        let session = match cookies.get(SESSION_COOKIE) {
            None => Map::new(),
            Some(raw) => {
                let raw = raw.as_deref().ok_or("session-unreadable")?;
                let read = keys
                    .read_encrypted(SESSION_COOKIE, raw, now)
                    .ok_or("session-unreadable")?;
                match read.value {
                    Json::Object(_) if read.rotated => return Err("session-rotated"),
                    Json::Object(data) => data,
                    _ => return Err("session-unreadable"),
                }
            }
        };
        let user = match session_user(&session, sessions) {
            Ok(user) => user,
            // Keys no action of this request reads are left as they are (Rails ignores them).
            Err(why) => session_user(&read_keys(&session, sessions), sessions).map_err(|_| why)?,
        };
        let cookie_locale = cookies.get("locale").cloned().flatten();
        // `blank?` also counts Unicode spaces: a non-ASCII cookie leaves the question open.
        let first_visit = match cookie_locale.as_deref() {
            Some(locale) if !locale.is_ascii() => None,
            locale => Some(
                query.empty && cookies.get(SESSION_COOKIE).is_none() && locale.is_none_or(is_blank),
            ),
        };
        let (locale, set_locale) = if admin {
            ("en", None)
        } else {
            let locale = locale_for(query.locale.as_deref(), cookie_locale.as_deref(), None);
            let set_locale = set_locale_cookie(
                cookie_locale.as_deref(),
                query.locale.as_deref(),
                locale,
                false,
                now,
            );
            (locale, set_locale)
        };
        let mut none_match = headers.get_all(header::IF_NONE_MATCH).iter();
        let if_none_match = match (none_match.next(), none_match.next()) {
            (Some(_), Some(_)) => return Err("if-none-match"),
            (tag, _) => tag.cloned(),
        };
        let visit = Self {
            started,
            now,
            head: method == Method::HEAD,
            path: req.uri().path().to_string(),
            locale,
            param_locale: query.locale,
            cookie_locale,
            set_locale,
            session,
            real_token: None,
            request_id: headers::request_id(headers).ok_or("request-id")?,
            if_none_match,
            vary_accept,
            first_visit,
            skip_session: false,
            format,
            write: matches!(
                accepts,
                Accepts::Write(_) | Accepts::Form | Accepts::AdminWrite
            ),
            flash: None,
            params: query.params,
            extra_cookies: Vec::new(),
        };
        Ok((visit, user))
    }

    /// `switch_locale` for a signed-in user whose saved locale is `user_locale`: the parameter,
    /// else the cookie, else the user's, else Arabic, and the cookie saved whenever it differs.
    /// `None` when the locale would also be saved on the user (`update_column`), which only
    /// `sign_in_as` writes: for tests, which have no database.
    #[cfg(test)]
    pub fn sign_in(&mut self, user_locale: &str) -> Option<()> {
        let locale = locale_for(
            self.param_locale.as_deref(),
            self.cookie_locale.as_deref(),
            Some(user_locale),
        );
        if user_locale != locale {
            return None;
        }
        self.locale = locale;
        self.set_locale = set_locale_cookie(
            self.cookie_locale.as_deref(),
            self.param_locale.as_deref(),
            locale,
            true,
            self.now,
        );
        Some(())
    }

    /// A `locale` parameter from the body (`params[:locale]` of a form), which `switch_locale`
    /// reads before the query's: the cookie and the locale it settles follow it.
    pub fn take_param_locale(&mut self, locale: String) {
        self.param_locale = Some(locale);
        self.locale = locale_for(
            self.param_locale.as_deref(),
            self.cookie_locale.as_deref(),
            None,
        );
        self.set_locale = set_locale_cookie(
            self.cookie_locale.as_deref(),
            self.param_locale.as_deref(),
            self.locale,
            false,
            self.now,
        );
    }

    /// `switch_locale` for the signed-in user `id` whose saved locale is `user_locale`, as
    /// `sign_in` settles it. With no Rails behind the front door also when
    /// Rails saves the locale on the user: `current_user.update_column(:locale, locale)` (no
    /// callbacks, no `updated_at`) is made here, before the action, as `switch_locale` makes it.
    /// `None` when Rails should answer (or that write failed: Rails' 500).
    ///
    /// The units call it after the forgery check (`writes::Write` is only made once it passed),
    /// so a forged write cannot change the saved locale.
    pub async fn sign_in_as(&mut self, id: i64, user_locale: &str) -> Option<()> {
        let Some(locale) = self.sign_in_saving(user_locale) else {
            return Some(());
        };
        sqlx::query("UPDATE \"users\" SET \"locale\" = $1 WHERE \"users\".\"id\" = $2")
            .bind(locale)
            .bind(id)
            .execute(writer())
            .await
            .map_err(|why| eprintln!("front door: saving the user's locale: {why}"))
            .ok()?;
        Some(())
    }

    /// `switch_locale` for a signed-in user whose saved locale is `user_locale`, as `sign_in`
    /// settles it, also when Rails saves the locale on the user: the locale
    /// `current_user.update_column(:locale, locale)` writes then, `None` when the saved one stands.
    pub fn sign_in_saving(&mut self, user_locale: &str) -> Option<&'static str> {
        let locale = locale_for(
            self.param_locale.as_deref(),
            self.cookie_locale.as_deref(),
            Some(user_locale),
        );
        self.locale = locale;
        self.set_locale = set_locale_cookie(
            self.cookie_locale.as_deref(),
            self.param_locale.as_deref(),
            locale,
            true,
            self.now,
        );
        (user_locale != locale).then_some(locale)
    }

    /// `switch_locale` for a session that names a Warden user, with no Rails behind the front
    /// door (the units that also serve a visitor who is not signed in): the user found with its
    /// salt settles the locale (`sign_in_saving`), and the locale is saved on the user as
    /// `current_user.update_column(:locale, ...)` does (no callbacks, no `updated_at`) when it
    /// changed; a user Warden cannot find leaves the session (`drop_warden_user`), and the visit
    /// goes on signed out. A database failure is `Err` (the action raises: Rails' 500).
    pub async fn settle_session_user(
        &mut self,
        users: &rails_session::PgUsers,
        writer: &sqlx::PgPool,
    ) -> Result<(), sqlx::Error> {
        let Some(warden) = self.warden_user() else {
            return Ok(());
        };
        match users.session_user(&warden).await? {
            Some(user) => {
                if let Some(locale) = self.sign_in_saving(&user.locale) {
                    sqlx::query("UPDATE \"users\" SET \"locale\" = $1 WHERE \"users\".\"id\" = $2")
                        .bind(locale)
                        .bind(user.id)
                        .execute(writer)
                        .await?;
                }
            }
            None => self.drop_warden_user(),
        }
        Ok(())
    }

    /// The language of Rails' error pages (lib/localized_public_exceptions.rb): the `locale`
    /// parameter, else the cookie, else Arabic. The user's saved locale plays no part. Admin pages
    /// read no query here; the one that can 404 (show) takes none.
    pub fn error_locale(&self) -> &'static str {
        locale_for(
            self.param_locale.as_deref(),
            self.cookie_locale.as_deref(),
            None,
        )
    }

    /// Devise's `forget_cookies` on `sign_out`: `cookies.delete(:remember_user_token)`.
    pub fn forget_remember_cookie(&mut self) {
        self.extra_cookies
            .push(crate::remember::DELETE_COOKIE.to_string());
    }

    /// `request.head?`.
    pub fn head(&self) -> bool {
        self.head
    }

    /// When the request was read.
    pub fn started(&self) -> Instant {
        self.started
    }

    /// The request id Rails answers with.
    pub fn request_id(&self) -> HeaderValue {
        self.request_id.clone()
    }

    /// A signed-in page prints CSRF tokens: the session's, made and stored when it has none, as
    /// `csrf_meta_tags` does (`real_csrf_token`). `None` when the stored one cannot be read.
    pub fn print_tokens(&mut self) -> Option<()> {
        self.real_token = Some(RealToken::from_session(&mut self.session)?);
        Some(())
    }

    /// The masked per-form token a form for `action` and `method` prints (`form_with`,
    /// `button_to`). `None` before `print_tokens`.
    pub fn form_token(&self, action: &str, method: &str) -> Option<String> {
        self.real_token
            .as_ref()
            .map(|token| token.form_authenticity_token_for(action, method, &self.path))
    }

    /// The session's CSRF token, if it holds one (for `rails_session::verified_request`).
    pub fn real_token(&self) -> Option<&RealToken> {
        self.real_token.as_ref()
    }

    /// An answer given before `switch_locale` runs (a `rescue_from` for the forgery check, which
    /// runs first): no `locale` cookie.
    pub fn without_locale_cookie(&mut self) {
        self.set_locale = None;
    }

    /// `flash[name] = text` (`redirect_to ..., notice:`): the session the answer writes carries it,
    /// as `ActionDispatch::Flash` stores it, for the next request.
    pub fn set_flash(&mut self, name: &'static str, text: String) {
        self.flash = Some((name, text));
    }

    /// `params[name]` for a key the unit let through: `None` when absent, `Some(None)` for a key
    /// with no `=` (nil to Rails), the last one when it repeats.
    pub fn param(&self, name: &str) -> Option<Option<&str>> {
        self.params
            .iter()
            .rev()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_deref())
    }

    /// A new masked copy of the session's token, as each `form_authenticity_token` call prints
    /// one. `None` before the token is read or made.
    pub fn masked_token(&self) -> Option<String> {
        self.real_token
            .as_ref()
            .map(RealToken::form_authenticity_token)
    }

    /// When the request was read, as the wall clock had it.
    pub fn now(&self) -> SystemTime {
        self.now
    }

    /// `sign_out(:user)` on the session: Warden's `logout(:user)` deletes the user's key and its
    /// `warden.user.user.session`, and keeps everything else (session id and CSRF token too).
    pub fn sign_out(&mut self) {
        self.session.shift_remove("warden.user.user.session");
        self.session.shift_remove(WARDEN_USER_KEY);
    }

    /// `request.session_options[:skip] = true`: the answer carries no session cookie.
    pub fn skip_session(&mut self) {
        self.skip_session = true;
    }

    /// What every template gets: the locale and direction, the CSRF tokens (the masked global one
    /// for `csrf_meta_tags` and the header's language switch form), the year and the path,
    /// merged with the page's own values.
    pub fn context(&self, page: Value) -> Value {
        let target = if self.locale == "ar" { "en" } else { "ar" };
        let year = headers::civil_from_days(headers::unix_seconds(self.now).div_euclid(86_400)).0;
        minijinja::context! {
            locale => self.locale,
            ar => self.locale == "ar",
            dir => if self.locale == "ar" { "rtl" } else { "ltr" },
            target_locale => target,
            csrf_token => self.real_token.as_ref().map(RealToken::form_authenticity_token),
            locale_form_token => self.real_token.as_ref().map(|token| {
                token.form_authenticity_token_for(&format!("/locale/{target}"), "patch", &self.path)
            }),
            year => year,
            request_path => self.path.clone(),
            ..page
        }
    }

    /// The page as Rails sends it: `Cache-Control`, a weak ETag of the body (Rack::ETag) and a 304
    /// for exactly that `If-None-Match` (Rack::ConditionalGet), the stylesheet's preload `Link`,
    /// the locale cookie then the session cookie, the controller's security headers, request id
    /// and runtime. HEAD gets the headers alone.
    pub fn respond(
        self,
        site: &Site,
        body: String,
        cache_control: &'static str,
        preload_link: bool,
    ) -> Option<Response> {
        let link = preload_link.then(|| site.views.preload_link.clone());
        self.respond_as(site, body, HTML, cache_control, link, StatusCode::OK)
    }

    /// A page whose `Link` header lists more than the stylesheet (`preload_links`), with Rails'
    /// default `Cache-Control`.
    pub fn respond_with_links(self, site: &Site, body: String, link: String) -> Option<Response> {
        self.respond_as(site, body, HTML, PRIVATE, Some(link), StatusCode::OK)
    }

    /// `render json:` of an encoded body (`rails_session::as_json_encode`), with what `respond`
    /// adds around a page except the stylesheet's `Link`, which only a page's
    /// `stylesheet_link_tag` sends.
    pub fn respond_json(self, site: &Site, body: String) -> Option<Response> {
        self.respond_as(site, body, JSON, PRIVATE, None, StatusCode::OK)
    }

    /// `render layout: false` of an XML template (`respond_to { |format| format.xml }`), with what
    /// `respond_json` adds around a body.
    pub fn respond_xml(self, site: &Site, body: String) -> Option<Response> {
        self.respond_as(
            site,
            body,
            "application/xml; charset=utf-8",
            PRIVATE,
            None,
            StatusCode::OK,
        )
    }

    /// Whether the session holds nothing (no cookie, or one that did not decrypt): the cookie
    /// store then writes none.
    pub fn session_empty(&self) -> bool {
        self.session.is_empty()
    }

    fn respond_as(
        self,
        site: &Site,
        body: String,
        content_type: &'static str,
        cache_control: &'static str,
        link: Option<String>,
        status: StatusCode,
    ) -> Option<Response> {
        let digest = Sha256::digest(body.as_bytes());
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        let etag = HeaderValue::from_str(&format!("W/\"{}\"", &hex[..32])).ok()?;
        // Rack::ConditionalGet answers only GET and HEAD.
        let fresh = !self.write
            && status == StatusCode::OK
            && self
                .if_none_match
                .as_ref()
                .is_some_and(|tag| tag.as_bytes() == etag.as_bytes());
        let status = if fresh {
            StatusCode::NOT_MODIFIED
        } else {
            status
        };
        let mut response = Response::new(if fresh || self.head {
            Body::empty()
        } else {
            Body::from(body)
        });
        *response.status_mut() = status;
        let out = response.headers_mut();
        if !fresh {
            out.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        }
        out.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(cache_control),
        );
        out.insert(header::ETAG, etag);
        if self.vary_accept {
            out.insert(header::VARY, HeaderValue::from_static("Accept"));
        }
        if let Some(link) = link {
            out.insert(header::LINK, HeaderValue::from_str(&link).ok()?);
        }
        self.finish(site, status, response)
    }

    /// A page rendered with `status:` other than 200 (an admin form again, 422): `no-cache`, no
    /// ETag, the stylesheet's `Link`, the cookies and headers `respond_with_links` sends.
    pub fn respond_status_with_links(
        self,
        site: &Site,
        body: String,
        link: String,
        status: StatusCode,
    ) -> Option<Response> {
        let mut response = Response::new(if self.head {
            Body::empty()
        } else {
            Body::from(body)
        });
        *response.status_mut() = status;
        let out = response.headers_mut();
        out.insert(header::CONTENT_TYPE, HeaderValue::from_static(HTML));
        out.insert(header::CACHE_CONTROL, HeaderValue::from_static(NO_CACHE));
        if self.vary_accept {
            out.insert(header::VARY, HeaderValue::from_static("Accept"));
        }
        out.insert(header::LINK, HeaderValue::from_str(&link).ok()?);
        self.finish(site, status, response)
    }

    /// `render :page, status:` of a page with a stylesheet (its preload `Link`) whose controller
    /// set `Cache-Control` itself (`no-store`): Rack::ETag's ETag and Rack::ConditionalGet's 304
    /// for a 200 only, as `respond` sends them.
    pub fn respond_page_status(
        self,
        site: &Site,
        body: String,
        cache_control: &'static str,
        status: StatusCode,
    ) -> Option<Response> {
        let link = site.views.preload_link.clone();
        if status == StatusCode::OK {
            return self.respond_as(site, body, HTML, cache_control, Some(link), status);
        }
        let mut response = Response::new(if self.head {
            Body::empty()
        } else {
            Body::from(body)
        });
        *response.status_mut() = status;
        let out = response.headers_mut();
        out.insert(header::CONTENT_TYPE, HeaderValue::from_static(HTML));
        out.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(cache_control),
        );
        if self.vary_accept {
            out.insert(header::VARY, HeaderValue::from_static("Accept"));
        }
        out.insert(header::LINK, HeaderValue::from_str(&link).ok()?);
        self.finish(site, status, response)
    }

    /// A form post that renders a page instead of redirecting: the `Vary: Accept` its render
    /// sends, as a page's (`html_accept`). `None` for an `Accept` the page would not answer as
    /// HTML: Rails answers it.
    pub fn render_html_from_form(&mut self, headers: &axum::http::HeaderMap) -> Option<()> {
        self.vary_accept = html_accept(headers)?;
        Some(())
    }

    /// `redirect_to location` (302, `Cache-Control: no-cache`, an empty HTML body), with the
    /// flash, the locale and session cookies and the controller's headers. `location` is
    /// absolute, as `redirect_to` makes it from `request.base_url`.
    pub fn redirect(self, site: &Site, location: &str) -> Option<Response> {
        self.redirect_status(site, location, StatusCode::FOUND)
    }

    /// `redirect_to location, status:`, as `redirect` (`:see_other` after an admin update or destroy).
    pub fn redirect_status(
        self,
        site: &Site,
        location: &str,
        status: StatusCode,
    ) -> Option<Response> {
        let mut response = Response::new(Body::empty());
        *response.status_mut() = status;
        let out = response.headers_mut();
        out.insert(header::CONTENT_TYPE, HeaderValue::from_static(HTML));
        out.insert(header::CACHE_CONTROL, HeaderValue::from_static(NO_CACHE));
        out.insert(header::LOCATION, HeaderValue::from_str(location).ok()?);
        self.finish(site, status, response)
    }

    /// The redirect a Rack middleware answers before any controller (OmniAuth's
    /// `Rack::Response#redirect`): `body` as given, `text/plain`, `no-cache` from Rack::ETag, the
    /// session cookie, the CSP and HSTS, the request id and runtime; no controller headers and no
    /// locale cookie (`switch_locale` does not run).
    pub fn middleware_redirect(
        self,
        site: &Site,
        location: &str,
        body: String,
    ) -> Option<Response> {
        let mut response = Response::new(Body::from(body));
        *response.status_mut() = StatusCode::FOUND;
        let out = response.headers_mut();
        out.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        );
        out.insert(header::CACHE_CONTROL, HeaderValue::from_static(NO_CACHE));
        out.insert(header::LOCATION, HeaderValue::from_str(location).ok()?);
        if let Some(session) = self.session_to_write() {
            let cookie = site.keys.session_set_cookie(&session, self.now);
            out.append(header::SET_COOKIE, HeaderValue::from_str(&cookie).ok()?);
        }
        site.rails.middleware_headers(out);
        out.insert("x-request-id", self.request_id);
        out.insert("x-runtime", headers::runtime(self.started));
        Some(response)
    }

    /// `render json: body, status:`: with an ETag for 200 and 201 (Rack::ETag), `no-cache` and
    /// none (so no 304 either) for any other status; no body for a HEAD.
    pub fn respond_json_status(
        self,
        site: &Site,
        body: String,
        status: StatusCode,
    ) -> Option<Response> {
        if status == StatusCode::OK || status == StatusCode::CREATED {
            return self.respond_as(site, body, JSON, PRIVATE, None, status);
        }
        let mut response = Response::new(if self.head {
            Body::empty()
        } else {
            Body::from(body)
        });
        *response.status_mut() = status;
        let out = response.headers_mut();
        out.insert(header::CONTENT_TYPE, HeaderValue::from_static(JSON));
        out.insert(header::CACHE_CONTROL, HeaderValue::from_static(NO_CACHE));
        if self.vary_accept {
            out.insert(header::VARY, HeaderValue::from_static("Accept"));
        }
        self.finish(site, status, response)
    }

    /// `send_file path, type:, disposition:, filename:` (`disposition` is the whole
    /// `Content-Disposition`), with the file's bytes: no charset (`sending_file`), `Content-Transfer-Encoding:
    /// binary`, and no ETag (Rack::ETag digests no file body), so Rack::ETag's `no-cache`.
    pub fn send_file(
        self,
        site: &Site,
        body: Vec<u8>,
        content_type: &'static str,
        disposition: &str,
    ) -> Option<Response> {
        let disposition = HeaderValue::from_str(disposition).ok()?;
        let mut response = Response::new(if self.head {
            Body::empty()
        } else {
            Body::from(body)
        });
        *response.status_mut() = StatusCode::OK;
        let out = response.headers_mut();
        out.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        out.insert(header::CONTENT_DISPOSITION, disposition);
        out.insert(
            "content-transfer-encoding",
            HeaderValue::from_static("binary"),
        );
        out.insert(header::CACHE_CONTROL, HeaderValue::from_static(NO_CACHE));
        if self.vary_accept {
            out.insert(header::VARY, HeaderValue::from_static("Accept"));
        }
        self.finish(site, StatusCode::OK, response)
    }

    /// `head :no_content`: no body, no type.
    pub fn no_content(self, site: &Site) -> Option<Response> {
        let mut response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::NO_CONTENT;
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static(NO_CACHE));
        self.finish(site, StatusCode::NO_CONTENT, response)
    }

    /// `head status` for a status with content (not 1xx, 204 or 304): no body, `no-cache`, the
    /// type of the request's format without a charset (`text/html` unless it asked for JSON).
    pub fn head_status(self, site: &Site, status: StatusCode) -> Option<Response> {
        let mut response = Response::new(Body::empty());
        *response.status_mut() = status;
        let out = response.headers_mut();
        let content_type = if self.format == Format::Json {
            "application/json"
        } else {
            "text/html"
        };
        out.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        out.insert(header::CACHE_CONTROL, HeaderValue::from_static(NO_CACHE));
        self.finish(site, status, response)
    }

    /// `send_data bytes, type:, disposition:, filename:` (`disposition` is the whole
    /// `Content-Disposition`): with what `respond_json` adds around a body, Rack::ETag's weak ETag
    /// and a 304 for exactly that `If-None-Match`, and `Content-Transfer-Encoding: binary`.
    pub fn send_data(
        self,
        site: &Site,
        body: Vec<u8>,
        content_type: &'static str,
        disposition: &str,
    ) -> Option<Response> {
        let digest = Sha256::digest(&body);
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        let etag = HeaderValue::from_str(&format!("W/\"{}\"", &hex[..32])).ok()?;
        let disposition = HeaderValue::from_str(disposition).ok()?;
        let fresh = self
            .if_none_match
            .as_ref()
            .is_some_and(|tag| tag.as_bytes() == etag.as_bytes());
        let status = if fresh {
            StatusCode::NOT_MODIFIED
        } else {
            StatusCode::OK
        };
        let mut response = Response::new(if fresh || self.head {
            Body::empty()
        } else {
            Body::from(body)
        });
        *response.status_mut() = status;
        let out = response.headers_mut();
        if !fresh {
            out.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
            out.insert(header::CONTENT_DISPOSITION, disposition);
            out.insert(
                "content-transfer-encoding",
                HeaderValue::from_static("binary"),
            );
        }
        out.insert(header::CACHE_CONTROL, HeaderValue::from_static(PRIVATE));
        out.insert(header::ETAG, etag);
        if self.vary_accept {
            out.insert(header::VARY, HeaderValue::from_static("Accept"));
        }
        self.finish(site, status, response)
    }

    /// `render plain: text, status:` for a status Rack::ETag does not tag: `no-cache`, no ETag.
    pub fn render_plain_status(
        self,
        site: &Site,
        text: String,
        status: StatusCode,
    ) -> Option<Response> {
        let mut response = Response::new(if self.head {
            Body::empty()
        } else {
            Body::from(text)
        });
        *response.status_mut() = status;
        let out = response.headers_mut();
        out.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        );
        out.insert(header::CACHE_CONTROL, HeaderValue::from_static(NO_CACHE));
        if self.vary_accept {
            out.insert(header::VARY, HeaderValue::from_static("Accept"));
        }
        self.finish(site, status, response)
    }

    /// The cookies, the controller's headers, the request id and the runtime on an answer.
    fn finish(self, site: &Site, status: StatusCode, mut response: Response) -> Option<Response> {
        let out = response.headers_mut();
        // Rails' cookie jar writes the cookies it sets (the locale, then the session) before the
        // ones it deletes (the remember-me cookie), in that order.
        if let Some(cookie) = &self.set_locale {
            out.append(header::SET_COOKIE, HeaderValue::from_str(cookie).ok()?);
        }
        if let Some(session) = self.session_to_write().filter(|_| !self.skip_session) {
            let cookie = site.keys.session_set_cookie(&session, self.now);
            out.append(header::SET_COOKIE, HeaderValue::from_str(&cookie).ok()?);
        }
        for cookie in &self.extra_cookies {
            out.append(header::SET_COOKIE, HeaderValue::from_str(cookie).ok()?);
        }
        site.rails.controller_headers(status, out);
        out.insert("x-request-id", self.request_id);
        out.insert("x-runtime", headers::runtime(self.started));
        Some(response)
    }

    /// The session as the cookie store writes it: with its `session_id`, a new one the first
    /// time (added last, as `write_session` does), and the flash this answer sets
    /// (`Flash::FlashHash#to_session_value`: no keys discarded, the one message).
    fn session_to_write(&self) -> Option<Map<String, Json>> {
        let mut session = self.session.clone();
        if let Some((name, text)) = &self.flash {
            let mut flashes = Map::new();
            flashes.insert((*name).to_string(), Json::String(text.clone()));
            let mut flash = Map::new();
            flash.insert("discard".into(), Json::Array(Vec::new()));
            flash.insert("flashes".into(), Json::Object(flashes));
            session.insert("flash".into(), Json::Object(flash));
        }
        if !session.contains_key("session_id") {
            session.insert(
                "session_id".into(),
                Json::String(rails_session::new_session_id()),
            );
        }
        Some(session)
    }
}

/// A session Rust may serve: nothing in it but the cookie store's `session_id` and a CSRF token,
/// so no Warden user, no flash and nothing a controller left for later.
fn anonymous(session: &Map<String, Json>) -> bool {
    session
        .iter()
        .all(|(key, value)| plain_session_entry(key, value))
}

/// A signed-in session Rust may serve: a Warden user (checked later), the entries `anonymous`
/// allows, and a `user_return_to` the app saved before sign-in (kept as it is). No flash: the
/// next page Rails renders shows it. It must hold its `session_id`: Rails finds nobody signed in
/// in a session cookie without one (`credits-no-session-id`).
fn signed_in(session: &Map<String, Json>) -> bool {
    session.contains_key(WARDEN_USER_KEY)
        && session.contains_key("session_id")
        && session.iter().all(|(key, value)| match key.as_str() {
            WARDEN_USER_KEY => WardenUser::from_session(session).is_some(),
            "user_return_to" => value.is_string(),
            _ => plain_session_entry(key, value),
        })
}

/// A signed-in session with a flash: `signed_in` once the flash is set aside.
fn signed_in_flashed(session: &Map<String, Json>) -> bool {
    let mut rest = session.clone();
    rest.shift_remove("flash").is_some() && signed_in(&rest)
}

/// A session a social sign-in may go on with: what `anonymous` allows, a `user_return_to` (kept as
/// it is), and what the request phase stores: `omniauth.params` (a hash), `omniauth.origin` and
/// `omniauth.state` (strings; Apple's `omniauth.nonce` too), `social_privacy_consent` (`true` or `false`) and `social_return_to`
/// (a string). No flash, no Warden user.
///
/// `social_return_to` may also be null: `before_request_phase` stores `return_to.presence`, nil
/// for a blank one. The keys OmniAuth and the callback keep may hold any value: the callback
/// reads each as Rails does whatever it holds (`== true` for the
/// consent, a state or nonce that is not a string never matches, `safe_return_to` takes only a
/// string, the rest are dropped).
fn social(session: &Map<String, Json>) -> bool {
    session.iter().all(|(key, value)| match key.as_str() {
        key if SOCIAL_KEYS.contains(&key) => true,
        "social_return_to" => value.is_string() || value.is_null(),
        "user_return_to" | "omniauth.origin" | "omniauth.state" | "omniauth.nonce" => {
            value.is_string()
        }
        "omniauth.params" => value.is_object(),
        "social_privacy_consent" => value.is_boolean(),
        _ => plain_session_entry(key, value),
    })
}

/// A session the login page may serve: what `anonymous` allows, a `user_return_to` (kept as it
/// is) and a `flash` (`Flash::from_session` checks it).
fn flashed(session: &Map<String, Json>) -> bool {
    session.iter().all(|(key, value)| match key.as_str() {
        "user_return_to" => value.is_string(),
        "flash" => true,
        _ => plain_session_entry(key, value),
    })
}

/// A session an admin page may show with its flash: what `read_admin` takes, and a `flash`
/// (`admin_flash` reads it).
fn admin_flashed(session: &Map<String, Json>) -> bool {
    let mut rest = session.clone();
    rest.shift_remove("flash");
    anonymous(&rest) || signed_in(&rest)
}

/// The session's `flash` as `_flashes.html.erb` prints it (`flash.each`, the discarded ones
/// already swept): `(key, text)` in the order stored. `None` for anything but texts.
fn admin_flash(value: &Json) -> Option<Vec<(String, String)>> {
    let value = value.as_object()?;
    if value.keys().any(|key| key != "discard" && key != "flashes") {
        return None;
    }
    let discard = match value.get("discard") {
        None | Some(Json::Null) => Vec::new(),
        Some(list) => list
            .as_array()?
            .iter()
            .map(|key| key.as_str())
            .collect::<Option<Vec<_>>>()?,
    };
    let mut flash = Vec::new();
    for (key, text) in value.get("flashes")?.as_object()? {
        let text = text.as_str()?;
        if !discard.contains(&key.as_str()) {
            flash.push((key.clone(), text.to_string()));
        }
    }
    Some(flash)
}

fn plain_session_entry(key: &str, value: &Json) -> bool {
    match key {
        "session_id" => value.as_str().is_some_and(|id| !id.is_empty()),
        CSRF_SESSION_KEY => value
            .as_str()
            .is_some_and(|t| RealToken::decode(t).is_some()),
        _ => false,
    }
}

/// The Warden user of a session of the kind `sessions` (`None` for a kind without one), or why
/// the session is not of that kind.
fn session_user(
    session: &Map<String, Json>,
    sessions: Sessions,
) -> Result<Option<WardenUser>, Why> {
    match sessions {
        Sessions::Anonymous if anonymous(session) => Ok(None),
        Sessions::Flashed if flashed(session) => Ok(None),
        Sessions::Social if social(session) => Ok(None),
        Sessions::SocialSignedIn if social_signed_in(session) => {
            Ok(WardenUser::from_session(session))
        }
        Sessions::SignedIn if signed_in(session) => {
            Ok(Some(WardenUser::from_session(session).ok_or("session")?))
        }
        Sessions::AdminFlashed if admin_flashed(session) => Ok(None),
        Sessions::SignedInFlashed if signed_in_flashed(session) => {
            Ok(Some(WardenUser::from_session(session).ok_or("session")?))
        }
        _ => Err(session_why(session)),
    }
}

/// The keys of the session a request of the kind `sessions` reads: the cookie store's
/// `session_id`, the CSRF token, Warden's user, the flash and `user_return_to`, and for a social
/// sign-in what OmniAuth and `before_request_phase` keep. Any other key (one an abandoned social
/// sign-in left on a page, or one no action reads) is one Rails ignores for this request.
fn read_keys(session: &Map<String, Json>, sessions: Sessions) -> Map<String, Json> {
    let social = matches!(sessions, Sessions::Social | Sessions::SocialSignedIn);
    session
        .iter()
        .filter(|(key, _)| {
            matches!(
                key.as_str(),
                "session_id" | CSRF_SESSION_KEY | WARDEN_USER_KEY | "flash" | "user_return_to"
            ) || (social && SOCIAL_KEYS.contains(&key.as_str()))
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// What OmniAuth (`omniauth.*`) and `before_request_phase` (`social_*`) keep between a social
/// sign-in's request phase and its callback.
const SOCIAL_KEYS: [&str; 6] = [
    "omniauth.origin",
    "omniauth.state",
    "omniauth.nonce",
    "omniauth.params",
    "social_return_to",
    "social_privacy_consent",
];

/// A social sign-in's session with no Rails behind the front door: what `social` allows, also
/// with a Warden user (well formed) and a flash. OmniAuth's middleware reads neither; the
/// callback action replaces the flash (`redirect_to ..., notice:` or `alert:`) and settles the
/// user (`switch_locale`'s `current_user`, Devise's `sign_in`).
fn social_signed_in(session: &Map<String, Json>) -> bool {
    let mut rest = session.clone();
    rest.shift_remove("flash");
    if rest.contains_key(WARDEN_USER_KEY) {
        if WardenUser::from_session(&rest).is_none() {
            return false;
        }
        rest.shift_remove(WARDEN_USER_KEY);
    }
    social(&rest)
}

/// Why a session no reader took goes to Rails, for the fallback log: a signed-in user, a flash, or
/// some other key (or a malformed value).
fn session_why(session: &Map<String, Json>) -> Why {
    if session.contains_key(WARDEN_USER_KEY) {
        "session-signed-in"
    } else if session.contains_key("flash") {
        "session-flash"
    } else {
        "session-keys"
    }
}

/// Rails' 404 pages, as lib/localized_public_exceptions.rb picks them: public/404.en.html
/// (English first) for `?locale=en` or the `en` locale cookie, public/404.html (Arabic first) for
/// anyone else.
#[derive(Clone, Debug, Default)]
pub struct NotFoundPages {
    ar: Bytes,
    en: Bytes,
}

impl NotFoundPages {
    /// Reads public/404.html and public/404.en.html under the Rails root.
    pub fn load(root: &Path) -> Result<Self, String> {
        let read = |name: &str| {
            let path = root.join(name);
            std::fs::read(&path)
                .map(Bytes::from)
                .map_err(|e| format!("{}: {e}", path.display()))
        };
        Ok(Self {
            ar: read("public/404.html")?,
            en: read("public/404.en.html")?,
        })
    }

    /// The page for `visit`'s language ([`Visit::error_locale`]).
    pub fn page(&self, visit: &Visit) -> &Bytes {
        self.for_locale(visit.error_locale())
    }

    /// The page for `locale` (`"en"` or `"ar"`).
    pub fn for_locale(&self, locale: &str) -> &Bytes {
        if locale == "en" { &self.en } else { &self.ar }
    }
}

/// `ActiveRecord::RecordNotFound` (or `ActionController::RoutingError`) in production:
/// ShowExceptions hands it to PublicExceptions, which sends public/404.html (`page`) with only its
/// type and length. No cookie: the exception skips the cookie jar and the session store. HSTS, the
/// request id and the runtime come from the middleware outside it; Puma drops the body of a HEAD
/// and keeps its length.
pub fn not_found(
    page: &Bytes,
    head: bool,
    request_id: Option<HeaderValue>,
    started: Instant,
) -> Response {
    public_exception(StatusCode::NOT_FOUND, page, head, request_id, started)
}

/// What `not_found` sends, for any status PublicExceptions answers with a `public/<status>.html`
/// page (500 for an exception the action does not rescue).
pub fn public_exception(
    status: StatusCode,
    page: &Bytes,
    head: bool,
    request_id: Option<HeaderValue>,
    started: Instant,
) -> Response {
    let mut response = Response::new(if head {
        Body::empty()
    } else {
        Body::from(page.clone())
    });
    *response.status_mut() = status;
    let out = response.headers_mut();
    out.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=UTF-8"),
    );
    out.insert(header::CONTENT_LENGTH, HeaderValue::from(page.len()));
    out.insert(header::STRICT_TRANSPORT_SECURITY, headers::HSTS);
    if let Some(id) = request_id {
        out.insert("x-request-id", id);
    }
    out.insert("x-runtime", headers::runtime(started));
    response
}

/// `request.format` is HTML: `Some(vary)` when it is, `vary` true when Rails read it from
/// `Accept` (`should_apply_vary_header?`: exactly `text/html` or `*/*`), false for no `Accept` or
/// a browser's (`BROWSER_LIKE_ACCEPTS`, which Rails reads as HTML without a `Vary`). `None` for
/// any other `Accept`.
fn html_accept(headers: &HeaderMap) -> Option<bool> {
    let mut accepts = headers.get_all(header::ACCEPT).iter();
    let accept = match (accepts.next(), accepts.next()) {
        (None, _) => return Some(false),
        (Some(_), Some(_)) => return None,
        (Some(accept), None) => accept.to_str().ok()?,
    };
    if accept.is_empty() {
        return Some(false);
    }
    let browser_like = accept
        .split(',')
        .skip(1)
        .any(|part| part.trim_start_matches(' ').starts_with("*/*"))
        || accept
            .split(',')
            .rev()
            .skip(1)
            .any(|part| part.trim_end_matches(' ') == "*/*");
    if browser_like {
        Some(false)
    } else if accept == "text/html" || accept == "*/*" {
        Some(true)
    } else {
        None
    }
}

/// One `Accept` whose first type is `text/html` (`text/html,application/xhtml+xml`):
/// `request.format` is HTML, with `Vary: Accept`.
fn html_first(headers: &HeaderMap) -> bool {
    let mut accepts = headers.get_all(header::ACCEPT).iter();
    let (Some(accept), None) = (accepts.next(), accepts.next()) else {
        return false;
    };
    let first = accept.to_str().unwrap_or_default().split(',').next();
    first
        .and_then(|first| first.split(';').next())
        .is_some_and(|first| first.trim() == "text/html")
}

/// A GET whose `Accept` names a format no page renders (`image/webp`, a repeated header): Rails'
/// `UnknownFormat`, which `original::before_any_unit` answers with PublicExceptions' empty 406.
pub fn unknown_format(headers: &HeaderMap) -> bool {
    json_accept(headers).is_none() && !html_first(headers)
}

/// `request.format` from `Accept` for a path without a format, and whether Rails answers
/// `Vary: Accept` (`should_apply_vary_header?`): none or a browser's is HTML with no `Vary`;
/// exactly `application/json`, `*/*` or `text/html` is that format with a `Vary`. `None` for any
/// other `Accept`.
fn json_accept(headers: &HeaderMap) -> Option<(Format, bool)> {
    match html_accept(headers) {
        Some(false) => Some((Format::Html, false)),
        Some(true) => {
            let accept = headers.get(header::ACCEPT)?.as_bytes();
            Some((
                if accept == b"*/*" {
                    Format::Any
                } else {
                    Format::Html
                },
                true,
            ))
        }
        None => {
            let mut accepts = headers.get_all(header::ACCEPT).iter();
            match (accepts.next(), accepts.next()) {
                (Some(accept), None) if accept.as_bytes() == b"application/json" => {
                    Some((Format::Json, true))
                }
                _ => None,
            }
        }
    }
}

/// `request.base_url` in production (`assume_ssl`): `https://` and the host and port of the last
/// `X-Forwarded-Host` entry when there is one, else of `Host`, the port left out when it is 443.
/// `None` when Rails might print it otherwise: no host, two such headers, a host that is not
/// plain letters, digits, dots and dashes (IPv6, `_`, anything to escape), a port past 5 digits.
pub fn base_url(headers: &HeaderMap) -> Option<String> {
    let one = |name: header::HeaderName| -> Option<Option<String>> {
        let mut values = headers.get_all(name).iter();
        match (values.next(), values.next()) {
            (None, _) => Some(None),
            (Some(_), Some(_)) => None,
            (Some(value), None) => Some(Some(value.to_str().ok()?.to_string())),
        }
    };
    let forwarded = one(header::HeaderName::from_static("x-forwarded-host"))?;
    let raw = match forwarded.filter(|f| !is_blank(f) && f.is_ascii()) {
        // `split(/,\s?/).last`: Ruby's split drops trailing empty parts.
        Some(forwarded) => forwarded
            .split(',')
            .map(|part| {
                part.strip_prefix([' ', '\t', '\n', '\x0b', '\x0c', '\r'])
                    .unwrap_or(part)
            })
            .rfind(|part| !part.is_empty())?
            .to_string(),
        None => one(header::HOST)??,
    };
    let (host, port) = match raw.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            (host, Some(port))
        }
        _ => (raw.as_str(), None),
    };
    let plain = !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
    if !plain {
        return None;
    }
    let port = match port {
        None => String::new(),
        Some(port) if port.len() > 5 => return None,
        Some(port) => match port.parse::<u32>().ok()? {
            443 => String::new(),
            port => format!(":{port}"),
        },
    };
    Some(format!("https://{host}{port}"))
}

/// The `Link` header `send_preload_links_header` builds from `links`, in order: each added while
/// the header stays within 1000 bytes (`MAX_HEADER_SIZE`), the first that would not fit and all
/// after it left out.
pub fn preload_links(links: &[&str]) -> String {
    let mut header = String::new();
    for link in links {
        if header.len() + link.len() > 1000 {
            break;
        }
        if !header.is_empty() {
            header.push(',');
        }
        header.push_str(link);
    }
    header
}

/// The query as ActionDispatch reads the parts the pages use.
struct Query {
    /// `params[:locale]`: the last one wins; `locale` without `=` is nil.
    locale: Option<String>,
    /// `request.query_parameters.empty?`.
    empty: bool,
    /// The keys in the unit's `harmless` list, decoded, in order.
    params: Vec<(String, Option<String>)>,
}

impl Query {
    /// `None` when Rails might read it differently or read a key the page cares about: a key
    /// other than `locale`, `utm_*` and [`HARMLESS_QUERY`], a bracketed or empty key, a bad `%`,
    /// text that is not UTF-8, a `;`, a non-ASCII `locale`. `lenient` (a signed-in page, which
    /// no `public::Door` answers after it): only what Rack cannot parse (Rails' `BadRequest`, the
    /// 400 `original::before_any_unit` gives) and a `format` key are refused; any other key the
    /// page does not read is ignored as the action ignores it, and a non-ASCII `locale` is none.
    fn read(query: Option<&str>, harmless: &[&str], lenient: bool) -> Option<Self> {
        let Some(query) = query else {
            return Some(Self {
                locale: None,
                empty: true,
                params: Vec::new(),
            });
        };
        if lenient {
            // What Rack cannot parse (`a=1&a[]=2` too) is Rails' 400, never ignored.
            public::parse_query(Some(query))?;
        } else if query.contains([' ', ';', '#']) {
            return None;
        }
        let mut locale = None;
        let mut empty = true;
        let mut params = Vec::new();
        for part in query.split('&').filter(|part| !part.is_empty()) {
            let (key, value) = match part.split_once('=') {
                Some((key, value)) => (key, Some(value)),
                None => (part, None),
            };
            let key = String::from_utf8(headers::form_decode(key)?).ok()?;
            let value = match value {
                Some(value) => Some(String::from_utf8(headers::form_decode(value)?).ok()?),
                None => None,
            };
            // `ANY_QUERY_KEY`: every plain key (no brackets, which Rack nests, and not `format`).
            let listed = harmless.contains(&key.as_str())
                || (harmless.contains(&ANY_QUERY_KEY)
                    && !key.is_empty()
                    && key != "locale"
                    && key != "format"
                    && !key.contains(['[', ']']));
            if listed {
                params.push((key.clone(), value.clone()));
            }
            let harmless = HARMLESS_QUERY.contains(&key.as_str())
                || listed
                || key.strip_prefix("utm_").is_some_and(|rest| {
                    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_lowercase())
                });
            if key == "locale" {
                if !lenient && value.as_ref().is_some_and(|v| !v.is_ascii()) {
                    return None;
                }
                locale = Some(value.filter(|v| v.is_ascii()));
            } else if !harmless && (!lenient || key == "format") {
                return None;
            }
            empty = false;
        }
        Some(Self {
            locale: locale.flatten(),
            empty,
            params,
        })
    }
}

/// The request (a GET or HEAD: no body) without the header `name`.
pub fn without_header(req: &Request, name: &str) -> Option<Request> {
    let mut builder = Request::builder()
        .method(req.method().clone())
        .uri(req.uri().clone());
    for (header_name, header_value) in req.headers() {
        if header_name.as_str() != name {
            builder = builder.header(header_name, header_value);
        }
    }
    builder.body(Body::empty()).ok()
}

/// A GET (or HEAD) without the query key `name`: its value (`Some(None)` for a key with no `=`,
/// the last one when it repeats) and the request without it, the same method, path and headers.
/// `None` when the query has no such key or cannot be split as Rack splits it.
pub fn take_query_key(req: &Request, name: &str) -> Option<(Option<String>, Request)> {
    let query = req.uri().query()?;
    if query.contains([' ', ';', '#']) {
        return None;
    }
    let mut value = None;
    let mut kept = Vec::new();
    for part in query.split('&') {
        let (key, raw) = match part.split_once('=') {
            Some((key, raw)) => (key, Some(raw)),
            None => (part, None),
        };
        if String::from_utf8(headers::form_decode(key)?).ok()? == name {
            value = Some(match raw {
                Some(raw) => Some(String::from_utf8(headers::form_decode(raw)?).ok()?),
                None => None,
            });
        } else {
            kept.push(part);
        }
    }
    let value = value?;
    let kept = kept.join("&");
    let target = if kept.is_empty() {
        req.uri().path().to_string()
    } else {
        format!("{}?{kept}", req.uri().path())
    };
    let mut builder = Request::builder()
        .method(req.method().clone())
        .uri(target.parse::<axum::http::Uri>().ok()?);
    for (header_name, header_value) in req.headers() {
        builder = builder.header(header_name, header_value);
    }
    let rebuilt = builder.body(Body::empty()).ok()?;
    Some((value, rebuilt))
}

/// The request's cookies as Rack parses them (`parse_cookies_header`: split on `;` and the
/// spaces after it, the first of a name wins, values form-decoded or kept as sent, a name with
/// no `=` has no value).
struct Cookies(Vec<(String, Option<String>)>);

impl Cookies {
    /// `None` for more than one `Cookie` header, which servers join in ways Rack may not split.
    fn read(headers: &HeaderMap) -> Option<Self> {
        let mut lines = headers.get_all(header::COOKIE).iter();
        let line = match (lines.next(), lines.next()) {
            (None, _) => return Some(Self(Vec::new())),
            (Some(_), Some(_)) => return None,
            (Some(line), None) => line.to_str().ok()?,
        };
        let mut cookies: Vec<(String, Option<String>)> = Vec::new();
        for (i, part) in line.split(';').enumerate() {
            let part = if i == 0 {
                part
            } else {
                part.trim_start_matches(' ')
            };
            if part.is_empty() {
                continue;
            }
            let (name, value) = match part.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (part, None),
            };
            if cookies.iter().any(|(n, _)| n == name) {
                continue;
            }
            let value = value.map(|value| {
                headers::form_decode(value)
                    .and_then(|bytes| String::from_utf8(bytes).ok())
                    .unwrap_or_else(|| value.to_string())
            });
            cookies.push((name.to_string(), value));
        }
        Some(Self(cookies))
    }

    fn get(&self, name: &str) -> Option<&Option<String>> {
        self.0.iter().find(|(n, _)| n == name).map(|(_, v)| v)
    }
}

fn is_blank(text: &str) -> bool {
    text.bytes().all(|b| b" \t\n\x0b\x0c\r".contains(&b))
}

/// `extract_locale`: a valid parameter, else a valid cookie, else the signed-in user's saved
/// locale when valid, else Arabic.
fn locale_for(param: Option<&str>, cookie: Option<&str>, user: Option<&str>) -> &'static str {
    let valid = |locale: Option<&str>| i18n::LOCALES.into_iter().find(|l| Some(*l) == locale);
    valid(param)
        .or(valid(cookie))
        .or(valid(user))
        .unwrap_or("ar")
}

/// `persist_locale_preference`: the cookie is saved when it differs and either a `locale`
/// parameter was given (not blank) or a user is signed in.
fn set_locale_cookie(
    cookie: Option<&str>,
    param: Option<&str>,
    locale: &str,
    signed_in: bool,
    now: SystemTime,
) -> Option<String> {
    if !(signed_in || param.is_some_and(|p| !is_blank(p))) || cookie == Some(locale) {
        return None;
    }
    let expires = headers::http_date(headers::a_year_after(now));
    Some(format!(
        "locale={locale}; path=/; expires={expires}; httponly; samesite=lax; secure"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The session `verify_otp` leaves: a Warden user and the "signed in" notice.
    #[test]
    fn reads_a_signed_in_session_with_a_flash_apart() {
        let mut session = Map::new();
        session.insert("session_id".into(), Json::String("abc123".into()));
        session.insert(
            WARDEN_USER_KEY.into(),
            WardenUser::to_value(
                7,
                "$2a$12$abcdefghijklmnopqrstuuABCDEFGHIJKLMNOPQRSTUVWXYZ01234",
            ),
        );
        assert!(signed_in(&session) && !signed_in_flashed(&session));
        let flash = serde_json::json!({"discard": [], "flashes": {"notice": "Signed in"}});
        session.insert("flash".into(), flash.clone());
        assert!(!signed_in(&session) && signed_in_flashed(&session));
        assert_eq!(
            Flash::from_session(&flash),
            Some(Flash {
                notice: Some("Signed in".into()),
                alert: None
            })
        );
        // Other keys of any value are taken and set aside (Devise's `timedout`).
        let timedout =
            serde_json::json!({"discard": [], "flashes": {"alert": "Expired", "timedout": true}});
        let expected = Flash {
            notice: None,
            alert: Some("Expired".into()),
        };
        assert_eq!(Flash::from_session(&timedout), Some(expected));
        // Anything else beside the flash still goes to Rails.
        session.insert("other".into(), Json::Bool(true));
        assert!(!signed_in_flashed(&session));
        // A flash without a user is the login page's, not a signed-in one.
        let mut anonymous = Map::new();
        anonymous.insert("session_id".into(), Json::String("abc123".into()));
        anonymous.insert("flash".into(), flash);
        assert!(!signed_in_flashed(&anonymous));
    }

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.append(
                axum::http::HeaderName::from_bytes(name.as_bytes()).expect("a name"),
                HeaderValue::from_str(value).expect("a value"),
            );
        }
        headers
    }

    #[test]
    fn html_accept_headers() {
        let vary = |accept: &str| html_accept(&headers(&[("accept", accept)]));
        assert_eq!(html_accept(&HeaderMap::new()), Some(false));
        assert_eq!(
            vary("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"),
            Some(false)
        );
        assert_eq!(vary("*/*"), Some(true));
        assert_eq!(vary("text/html"), Some(true));
        assert_eq!(vary("application/json"), None);
        assert_eq!(vary("application/json, text/html"), None);
        assert_eq!(vary("text/plain"), None);
    }

    #[test]
    fn json_endpoint_formats_as_rails_negotiates_them() {
        let browser = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";
        assert_eq!(json_accept(&headers(&[])), Some((Format::Html, false)));
        assert_eq!(
            json_accept(&headers(&[("accept", browser)])),
            Some((Format::Html, false))
        );
        assert_eq!(
            json_accept(&headers(&[("accept", "application/json")])),
            Some((Format::Json, true))
        );
        assert_eq!(
            json_accept(&headers(&[("accept", "*/*")])),
            Some((Format::Any, true))
        );
        assert_eq!(
            json_accept(&headers(&[("accept", "text/html")])),
            Some((Format::Html, true))
        );
        for other in [
            "application/json, text/plain",
            "text/plain",
            "application/xml",
        ] {
            assert_eq!(json_accept(&headers(&[("accept", other)])), None, "{other}");
        }
    }

    #[test]
    fn reads_the_query_as_rails_would_or_not_at_all() {
        let locale = |q: &str| Query::read(Some(q), &[], false).map(|q| q.locale);
        assert_eq!(locale("locale=en"), Some(Some("en".into())));
        assert_eq!(locale("locale=en&locale=ar"), Some(Some("ar".into())));
        assert_eq!(locale("utm_source=x&locale=en"), Some(Some("en".into())));
        assert_eq!(locale("gclid=1"), Some(None));
        assert_eq!(locale("job_slug=x"), None);
        assert_eq!(locale("format=json"), None);
        assert_eq!(locale("signed_out=true"), None);
        assert_eq!(locale("locale[]=en"), None);
        assert_eq!(locale("locale=%zz"), None);
        assert!(Query::read(None, &[], false).expect("no query").empty);
        assert!(Query::read(Some(""), &[], false).expect("empty").empty);
        assert!(
            !Query::read(Some("utm_source=x"), &[], false)
                .expect("a key")
                .empty
        );
    }

    #[test]
    fn a_signed_in_page_ignores_the_keys_it_does_not_read() {
        let lenient = |q: &str| Query::read(Some(q), &["page"], true).map(|q| q.params);
        assert_eq!(
            lenient("a[]=1&a[]=2&x[y]=1&page=2&b;c=1"),
            Some(vec![("page".into(), Some("2".into()))])
        );
        assert_eq!(
            Query::read(Some("locale=%D8%B9"), &[], true).map(|q| q.locale),
            Some(None),
            "a locale switch_locale does not know"
        );
        // Still refused: what Rack cannot parse (the 400), and `format`.
        for refused in ["a=%zz", "a=%ff", "a=1&a[]=2", "format=json"] {
            assert!(Query::read(Some(refused), &[], true).is_none(), "{refused}");
        }
        let accept = |value: &str| headers(&[("accept", value)]);
        assert!(html_first(&accept("text/html,application/xhtml+xml")));
        assert!(!html_first(&accept("application/xhtml+xml,text/html")));
        assert!(unknown_format(&accept("image/webp")));
        assert!(!unknown_format(&accept("text/html;q=0.9,application/xml")));
        assert!(!unknown_format(&accept("application/json")));
    }

    #[test]
    fn reads_cookies_as_rack_does() {
        let jar = Cookies::read(&headers(&[(
            "cookie",
            "_ga=1; locale=en;locale=ar; analytics_consent=granted; x",
        )]))
        .expect("one line");
        assert_eq!(jar.get("locale"), Some(&Some("en".into())));
        assert_eq!(jar.get("x"), Some(&None));
        assert_eq!(jar.get("_cvcraft_session"), None);
        assert!(Cookies::read(&headers(&[("cookie", "a=1"), ("cookie", "b=2")])).is_none());
    }

    #[test]
    fn locale_and_its_cookie_as_switch_locale_does() {
        let now = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_797_093_531);
        assert_eq!(locale_for(None, None, None), "ar");
        assert_eq!(locale_for(Some("fr"), Some("en"), None), "en");
        assert_eq!(locale_for(Some("ar"), Some("en"), None), "ar");
        assert_eq!(locale_for(None, Some("fr"), Some("en")), "en");
        assert_eq!(locale_for(None, Some("ar"), Some("en")), "ar");
        assert_eq!(locale_for(None, None, Some("fr")), "ar");
        let set = |cookie, param| {
            let locale = locale_for(param, cookie, None);
            set_locale_cookie(cookie, param, locale, false, now)
        };
        assert_eq!(
            set(None, Some("en")).as_deref(),
            Some(
                "locale=en; path=/; expires=Sun, 12 Dec 2027 16:38:51 GMT; httponly; samesite=lax; secure"
            )
        );
        assert_eq!(set(Some("en"), Some("en")), None);
        assert_eq!(set(Some("en"), None), None);
        assert_eq!(set(None, Some(" ")), None);
        assert!(set(Some("en"), Some("fr")).is_none());
        assert!(set(Some("fr"), Some("fr")).is_some());
        // Signed in, the cookie follows the locale even without a parameter.
        assert!(set_locale_cookie(None, None, "ar", true, now).is_some());
        assert!(set_locale_cookie(Some("ar"), None, "ar", true, now).is_none());
    }

    fn visit_with(
        session: serde_json::Value,
        query: &str,
        cookie: &str,
    ) -> Option<(Visit, WardenUser)> {
        let keys = Keys::derive("html-test-not-a-secret");
        let raw = keys.write_encrypted(SESSION_COOKIE, &session, None);
        let cookie = format!("{SESSION_COOKIE}={}{cookie}", rails_session::escape(&raw));
        let req = axum::http::Request::builder()
            .uri(format!("/resumes/1/experiences{query}"))
            .header(header::COOKIE, cookie)
            .body(Body::empty())
            .expect("a request");
        Visit::read_signed_in(&req, &keys)
    }

    #[test]
    fn signed_in_sessions_and_their_locale() {
        let user = serde_json::json!([[7], "$2a$04$salt"]);
        let (mut visit, warden) = visit_with(
            serde_json::json!({"session_id": "abc", "warden.user.user.key": user, "user_return_to": "/resumes"}),
            "",
            "",
        )
        .expect("signed in");
        assert_eq!(warden.id, 7);
        assert!(visit.real_token.is_none(), "no CSRF token is made for JSON");
        assert_eq!(visit.sign_in("en"), Some(()));
        assert_eq!(visit.locale, "en");
        assert!(
            visit
                .set_locale
                .as_deref()
                .is_some_and(|c| c.starts_with("locale=en;"))
        );

        // The cookie or parameter differs from the user's saved locale: Rails saves it on the user.
        let (mut visit, _) = visit_with(
            serde_json::json!({"session_id": "abc", "warden.user.user.key": user}),
            "",
            "; locale=en",
        )
        .expect("signed in");
        assert_eq!(visit.sign_in("ar"), None);
        let (mut visit, _) = visit_with(
            serde_json::json!({"session_id": "abc", "warden.user.user.key": user}),
            "?locale=ar",
            "",
        )
        .expect("signed in");
        assert_eq!(visit.sign_in("ar"), Some(()));
        assert!(visit.set_locale.is_some());
        let (mut visit, _) = visit_with(
            serde_json::json!({"session_id": "abc", "warden.user.user.key": user}),
            "",
            "; locale=ar",
        )
        .expect("signed in");
        assert_eq!(visit.sign_in("ar"), Some(()));
        assert!(visit.set_locale.is_none(), "the cookie already says ar");

        for refused in [
            serde_json::json!({"session_id": "abc"}),
            // No session_id: Rails finds nobody signed in.
            serde_json::json!({"warden.user.user.key": user}),
            serde_json::json!({"warden.user.user.key": [7, "salt"]}),
            serde_json::json!({"warden.user.user.key": user, "flash": {"discard": [], "flashes": {"notice": "x"}}}),
            serde_json::json!({"warden.user.user.key": user, "social_return_to": "/x"}),
            serde_json::json!({"warden.user.user.key": user, "user_return_to": 5}),
            serde_json::json!({"warden.user.user.key": user, "_csrf_token": "not base64!"}),
        ] {
            assert!(visit_with(refused.clone(), "", "").is_none(), "{refused}");
        }
        assert!(
            visit_with(
                serde_json::json!({"warden.user.user.key": user}),
                "",
                "; remember_user_token=x"
            )
            .is_none()
        );
    }

    #[test]
    fn only_anonymous_sessions() {
        let token = rails_session::generate_csrf_token();
        let ok = serde_json::json!({"session_id": "abc", "_csrf_token": token});
        assert!(anonymous(ok.as_object().expect("a map")));
        for bad in [
            serde_json::json!({"session_id": "abc", "warden.user.user.key": [[1], "salt"]}),
            serde_json::json!({"session_id": "abc", "flash": {"discard": [], "flashes": {"notice": "x"}}}),
            serde_json::json!({"session_id": "abc", "user_return_to": "/resumes"}),
            serde_json::json!({"_csrf_token": "not base64!"}),
        ] {
            assert!(!anonymous(bad.as_object().expect("a map")), "{bad}");
            let user = bad.get("warden.user.user.key").is_some();
            assert_eq!(signed_in(bad.as_object().expect("a map")), user, "{bad}");
        }
    }

    const SECRET: &str = "visit-test-not-a-secret";
    const SALT_HASH: &str = "$2a$12$abcdefghijklmnopqrstuuABCDEFGHIJKLMNOPQRSTUVWXYZ01234";

    fn with_session(method: Method, target: &str, session: &Json) -> Request {
        let raw = Keys::derive(SECRET).write_encrypted(SESSION_COOKIE, session, None);
        axum::http::Request::builder()
            .method(method)
            .uri(target)
            .header(header::ACCEPT, "text/html")
            .header(
                header::COOKIE,
                format!("{SESSION_COOKIE}={}", rails_session::escape(&raw)),
            )
            .body(Body::empty())
            .expect("a request")
    }

    fn signed_in_session(extra: &[(&str, Json)]) -> Json {
        let mut session = Map::new();
        session.insert("session_id".into(), Json::String("abc123".into()));
        session.insert(WARDEN_USER_KEY.into(), WardenUser::to_value(7, SALT_HASH));
        for (key, value) in extra {
            session.insert((*key).into(), value.clone());
        }
        Json::Object(session)
    }

    /// What an abandoned social sign-in leaves (`omniauth.state`, `social_return_to`) is a key no
    /// page reads: Rails ignores it, and with no Rails Rust does too, keeping it in the session.
    #[test]
    fn keys_no_action_reads_are_left_alone_without_rails() {
        let leftover = [
            ("omniauth.state", Json::String("abc".into())),
            ("social_return_to", Json::String("/resumes".into())),
            ("something.else", serde_json::json!({"a": 1})),
        ];
        let mut anonymous_session = Map::new();
        anonymous_session.insert("session_id".into(), Json::String("abc123".into()));
        for (key, value) in &leftover {
            anonymous_session.insert((*key).into(), value.clone());
        }
        assert!(session_user(&anonymous_session, Sessions::Anonymous).is_err());
        let read = read_keys(&anonymous_session, Sessions::Anonymous);
        assert_eq!(read.keys().collect::<Vec<_>>(), ["session_id"]);
        assert_eq!(session_user(&read, Sessions::Anonymous), Ok(None));
        // A social sign-in reads its own keys, whatever OmniAuth's hold (`social`).
        let read = read_keys(&anonymous_session, Sessions::Social);
        assert!(read.contains_key("omniauth.state") && !read.contains_key("something.else"));
        let mut odd = anonymous_session.clone();
        odd.insert("social_return_to".into(), Json::Bool(true));
        assert!(session_user(&read_keys(&odd, Sessions::Social), Sessions::Social).is_ok());
        // The keys a request reads are never set aside: a user or a flash still decides.
        let signed = signed_in_session(&leftover);
        let read = read_keys(signed.as_object().expect("a map"), Sessions::Anonymous);
        assert!(session_user(&read, Sessions::Anonymous).is_err());
        assert_eq!(
            session_user(&read, Sessions::SignedIn).map(|user| user.map(|u| u.id)),
            Ok(Some(7))
        );

        // Through the reader: Rust reads the page and keeps the keys.
        let req = with_session(Method::GET, "/resumes", &signed);
        let keys = Keys::derive(SECRET);
        let (visit, user) = Visit::read_signed_in(&req, &keys).expect("read without Rails");
        assert_eq!(user.id, 7);
        assert!(visit.session.contains_key("omniauth.state"));
        assert!(visit.session.contains_key("something.else"));
    }

    /// A callback on a signed-in session holding a flash: with no Rails only, and the user is
    /// named for `switch_locale` and Devise's `sign_in`.
    #[test]
    fn social_sign_ins_take_signed_in_and_flashed_sessions_without_rails() {
        let flash = serde_json::json!({"discard": [], "flashes": {"alert": "Expired"}});
        let session = signed_in_session(&[
            ("omniauth.state", Json::String("abc".into())),
            ("omniauth.params", serde_json::json!({})),
            ("social_privacy_consent", Json::Bool(true)),
            ("flash", flash),
        ]);
        let map = session.as_object().expect("a map");
        assert!(!social(map) && social_signed_in(map));
        let mut malformed = map.clone();
        malformed.insert(WARDEN_USER_KEY.into(), Json::String("7".into()));
        assert!(!social_signed_in(&malformed));

        let keys = Keys::derive(SECRET);
        let target = "/users/auth/google_oauth2/callback?state=abc&code=xyz";
        let req = with_session(Method::GET, target, &session);
        let visit = Visit::read_social_callback(&req, &keys, &["state", "code"])
            .expect("read without Rails");
        assert_eq!(visit.warden_user().map(|user| user.id), Some(7));
        assert_eq!(visit.session_string("omniauth.state"), Some("abc"));
    }

    /// `/resumes/:id.json` and the test login's post on a session holding a flash: with no Rails
    /// only, the flash left in the session.
    #[test]
    fn reads_json_and_forms_on_a_flashed_session_without_rails() {
        let flash = serde_json::json!({"discard": [], "flashes": {"notice": "Saved"}});
        let session = signed_in_session(&[("flash", flash.clone())]);
        let keys = Keys::derive(SECRET);
        let json = with_session(Method::GET, "/resumes/5.json", &session);
        let form = with_session(Method::POST, "/test-login", &session);
        let (visit, user, read) = Visit::read_signed_in_json_flashed_with(&json, &keys, true, &[])
            .expect("JSON without Rails");
        assert_eq!((user.id, read.notice.as_deref()), (7, Some("Saved")));
        assert_eq!(visit.session.get("flash"), Some(&flash));
        let visit = Visit::read_signed_in_form_flashed(&form, &keys).expect("a form without Rails");
        assert_eq!(visit.warden_user().map(|user| user.id), Some(7));
        assert_eq!(visit.session.get("flash"), Some(&flash));
    }

    /// `switch_locale` for a signed-in user: the cookie wins and is saved on the user when it
    /// differs (`update_column`); the user's own locale needs no write.
    #[test]
    fn settles_a_signed_in_locale_as_switch_locale() {
        let keys = Keys::derive(SECRET);
        let session = signed_in_session(&[]);
        let mut req = with_session(Method::GET, "/test-login", &session);
        let cookie = req.headers()[header::COOKIE]
            .to_str()
            .expect("text")
            .to_string();
        req.headers_mut().insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("{cookie}; locale=en")).expect("a header"),
        );
        let (mut visit, ..) = Visit::read_signed_in_flashed(&req, &keys, &[]).expect("a visit");
        assert_eq!(visit.sign_in_saving("ar"), Some("en"));
        assert_eq!(visit.locale, "en");
        assert_eq!(visit.sign_in_saving("en"), None);
        visit.drop_warden_user();
        assert!(visit.warden_user().is_none());
    }

    /// The JSON answers, the writes and the forms never read `flash`: with no Rails they take a
    /// session holding one and leave it there for the page that prints it.
    #[test]
    fn keeps_a_flash_for_actions_that_never_read_it_without_rails() {
        let flash = serde_json::json!({"discard": [], "flashes": {"alert": "Not found"}});
        let session = signed_in_session(&[("flash", flash.clone())]);
        let keys = Keys::derive(SECRET);
        let json = with_session(Method::GET, "/cv-analysis/5/status.json", &session);
        let write = with_session(Method::POST, "/cv-analysis", &session);
        let page = with_session(Method::GET, "/resumes/5/experiences", &session);
        let (visit, user) = Visit::read_signed_in_json(&json, &keys, true).expect("JSON");
        assert_eq!((user.id, visit.session.get("flash")), (7, Some(&flash)));
        let (mut visit, _) = Visit::read_signed_in_write(&write, &keys).expect("a write");
        assert_eq!(visit.session.get("flash"), Some(&flash));
        // `redirect_to ..., alert:` replaces what the request loaded.
        visit.set_flash("alert", "Too big".into());
        let written = visit.session_to_write().expect("a session");
        assert_eq!(
            written["flash"]["flashes"],
            serde_json::json!({"alert": "Too big"})
        );
        let (visit, _) = Visit::read_signed_in_form(&write, &keys).expect("a form");
        assert_eq!(visit.session.get("flash"), Some(&flash));
        let (visit, _) = Visit::read_signed_in(&page, &keys).expect("a page");
        assert_eq!(visit.session.get("flash"), Some(&flash));
        let (_, user) = Visit::read_any_json(&json, &keys).expect("any JSON");
        assert_eq!(user.map(|u| u.id), Some(7));
    }

    /// `before_request_phase` stores `return_to.presence`: a blank one is null, read as no path.
    /// With no Rails the keys OmniAuth and the callback keep may hold any value (the callback
    /// reads each as Rails does).
    #[test]
    fn social_sessions_as_rails_writes_them() {
        let mut session = Map::new();
        session.insert("session_id".into(), Json::String("abc123".into()));
        session.insert("social_return_to".into(), Json::Null);
        session.insert("omniauth.state".into(), Json::String("abc".into()));
        assert!(social(&session));
        session.insert("social_privacy_consent".into(), Json::String("1".into()));
        session.insert("omniauth.state".into(), serde_json::json!(5));
        assert!(social(&session));
        session.insert("user_return_to".into(), serde_json::json!(5));
        // `user_return_to` is not OmniAuth's: still a string or nothing.
        assert!(!social(&session));
        session.shift_remove("user_return_to");
        assert!(social(&session));
    }

    /// OmniAuth's callback reads `state`, `code` and the error keys, the action none: with no
    /// Rails a key the provider adds is taken (and readable), a nested one is not.
    #[test]
    fn callbacks_take_any_plain_query_key_without_rails() {
        let mut session = Map::new();
        session.insert("session_id".into(), Json::String("abc123".into()));
        session.insert("omniauth.state".into(), Json::String("abc".into()));
        let session = Json::Object(session);
        let keys = Keys::derive(SECRET);
        let target = "/users/auth/google_oauth2/callback?state=abc&code=xyz&iss=g&new_key=1";
        let req = with_session(Method::GET, target, &session);
        let nested = with_session(Method::GET, &format!("{target}&a[b]=1"), &session);
        let format = with_session(Method::GET, &format!("{target}&format=json"), &session);
        let visit = Visit::read_social_callback(&req, &keys, &["state", "code"]).expect("read");
        assert_eq!(visit.param("code"), Some(Some("xyz")));
        assert_eq!(visit.param("new_key"), Some(Some("1")));
        assert!(Visit::read_social_callback(&nested, &keys, &["state", "code"]).is_none());
        assert!(Visit::read_social_callback(&format, &keys, &["state", "code"]).is_none());
    }

    /// With Rails behind the front door, `sign_in_as` is `sign_in`: a locale Rails would save on
    /// the user stays with Rails.
    #[tokio::test]
    async fn sign_in_as_leaves_the_locale_write_to_rails() {
        let keys = Keys::derive(SECRET);
        let mut req = with_session(Method::GET, "/resumes", &signed_in_session(&[]));
        let cookie = req.headers()[header::COOKIE]
            .to_str()
            .expect("text")
            .to_string();
        req.headers_mut().insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("{cookie}; locale=en")).expect("a header"),
        );
        let (mut visit, _) = Visit::read_signed_in(&req, &keys).expect("a visit");
        assert_eq!(visit.sign_in_as(7, "ar").await, None);
        assert_eq!(visit.sign_in_as(7, "en").await, Some(()));
        assert_eq!(visit.locale, "en");
    }
}
