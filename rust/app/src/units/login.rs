//! `GET /login`: AuthController#login (packs/accounts/app/views/auth/login.html.erb, `layout false`)
//! for a visitor who is not signed in: the email step, and the code step when `otp_sent=true`,
//! with the flash `send_otp` and `verify_otp` leave, the social sign-in buttons SocialAuth has on,
//! the session cookie, CSRF tokens, locale cookie and headers (`units::html`).
//!
//! Rails answers what `units::html::Visit::read_flashed` leaves to it (a signed-in session, which
//! `redirect_if_authenticated` sends on; a flash with anything but `notice` and `alert` texts;
//! other query keys; remember-me; other methods; browsers `allow_browser` refuses) and any page
//! that fails to render. Rust writes nothing but the cookies: the code itself is sent and checked
//! by Rails (`send_otp`, `verify_otp`).
//!
//! With no Rails (`SEERA_ORIGINAL=none`), a signed-in visitor Warden finds gets
//! `redirect_if_authenticated`'s redirect: `params[:return_to].presence ||
//! session.delete(:user_return_to)` when `safe_return_to` takes it, else `/`.

#[cfg(test)]
use std::path::Path;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::response::Response;
use minijinja::Value;

use super::html::views::html_escape;
use super::html::{self, Site, Visit};
use super::otp::verify::safe_return_to;
use crate::original::{self, Original};
use crate::rails_session::PgUsers;

/// Kill switch: `RUST_ANYTHING_UNIT_LOGIN=original` leaves `/login` to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_LOGIN";

pub const PATH: &str = "/login";

/// Rails' default `Cache-Control` for a page that sets none.
const CACHE_CONTROL: &str = "max-age=0, private, must-revalidate";

/// The query keys the view reads (`params[:return_to]`, `[:otp_sent]`, `[:email]`).
const PARAMS: [&str; 3] = ["return_to", "otp_sent", "email"];

/// `SocialAuth::PROVIDERS`, in its order: the provider, its short name and the variables that
/// must all be set (not blank) for it to be on.
const PROVIDERS: [(&str, &str, &[&str]); 3] = [
    (
        "google_oauth2",
        "google",
        &["GOOGLE_CLIENT_ID", "GOOGLE_CLIENT_SECRET"],
    ),
    (
        "apple",
        "apple",
        &[
            "APPLE_CLIENT_ID",
            "APPLE_TEAM_ID",
            "APPLE_KEY_ID",
            "APPLE_PRIVATE_KEY",
        ],
    ),
    (
        "linkedin",
        "linkedin",
        &["LINKEDIN_CLIENT_ID", "LINKEDIN_CLIENT_SECRET"],
    ),
];

/// A provider's social button: `button_to omniauth_authorize_path(:user, provider)` with its
/// logo and label, as the view builds it.
struct Provider {
    name: &'static str,
    short: &'static str,
    logo: String,
}

pub struct Login {
    site: Arc<Site>,
    /// `SocialAuth.providers`: the providers whose variables are all set, read at start as Rails
    /// reads them at boot.
    providers: Vec<Provider>,
    /// The users, for `redirect_if_authenticated`: only with no Rails behind the front door.
    users: Option<PgUsers>,
}

impl Login {
    /// The social logos (`_social_logo.html.erb`, as ported: `crate::ported`) and the providers
    /// `env_var` turns on.
    pub fn load(site: Arc<Site>, env_var: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let mut providers = Vec::new();
        for (name, short, vars) in PROVIDERS {
            let on = vars
                .iter()
                .all(|var| env_var(var).is_some_and(|value| !ruby_blank(&value)));
            if on {
                let logo = crate::ported::field("social_logos", name)?;
                providers.push(Provider { name, short, logo });
            }
        }
        let users = super::not_found::no_original().then(PgUsers::from_env);
        Ok(Self {
            site,
            providers,
            users,
        })
    }

    /// The page, or `None` when Rails should answer.
    pub fn answer(&self, req: &Request) -> Option<Response> {
        if req.uri().path() != PATH {
            return None;
        }
        let (visit, flash) = Visit::read_flashed(req, self.site.keys(), &PARAMS)?;
        let param = |name| visit.param(name).flatten();
        let return_to = param("return_to");
        let email = param("email");
        let otp_step = param("otp_sent") == Some("true");
        let mut social = Vec::new();
        for provider in &self.providers {
            let label = self.site.views.text(
                visit.locale,
                &format!("social_auth.continue_with.{}", provider.short),
            );
            let label = label
                .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
                .ok()?;
            let action = format!("/users/auth/{}", provider.name);
            let token = visit.form_token(&action, "post")?;
            social.push(minijinja::context! {
                form => Value::from_safe_string(social_button(&action, &provider.logo, &label, &token, return_to)),
            });
        }
        let context = visit.context(minijinja::context! {
            otp_step => otp_step,
            return_to => return_to,
            email => email,
            flash_notice => flash.notice.as_deref(),
            flash_alert => flash.alert.as_deref(),
            notice_present => flash.notice.as_deref().is_some_and(|text| !ruby_blank(text)),
            social_providers => social,
            email_form_token => visit.masked_token(),
            otp_form_token => visit.masked_token(),
            resend_form_token => visit.masked_token(),
        });
        let body = self
            .site
            .views
            .render("auth/login.html", context)
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .ok()?;
        visit.respond(&self.site, body, CACHE_CONTROL, true)
    }
}

/// The login page Rust renders for `target` with `cookie`, for `rust/fixtures`: its `Set-Cookie`
/// lines and body.
#[cfg(test)]
pub fn render_for_fixtures(
    secret_key_base: &str,
    target: &str,
    cookie: &str,
) -> (Vec<String>, String) {
    let login =
        Login::load(Arc::new(Site::for_tests(secret_key_base)), |_| None).expect("the login unit");
    let req = axum::http::Request::builder()
        .uri(target)
        .header(axum::http::header::COOKIE, cookie)
        .body(axum::body::Body::empty())
        .expect("a request");
    let response = login.answer(&req).expect("an answer");
    let cookies = response
        .headers()
        .get_all(axum::http::header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().expect("text").to_string())
        .collect();
    let body = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("a runtime")
        .block_on(axum::body::to_bytes(response.into_body(), usize::MAX))
        .expect("the body");
    (cookies, String::from_utf8(body.to_vec()).expect("UTF-8"))
}

pub async fn serve(login: Arc<Login>, State(original): State<Original>, req: Request) -> Response {
    if let Some(response) = login.answer(&req) {
        return response;
    }
    if let Some(read) = login.read_signed_in(&req)
        && let Some(response) = login.redirect_signed_in(read).await
    {
        return response;
    }
    original::fallback("login", "declined", State(original), req).await
}

impl Login {
    /// A signed-in visitor (a flash in the session too: the redirect does not read it), with no
    /// Rails behind the front door: the visit, its user, the return path `redirect_if_authenticated`
    /// takes (`params[:return_to].presence || session.delete(:user_return_to)`) and
    /// `request.base_url`.
    fn read_signed_in(
        &self,
        req: &Request,
    ) -> Option<(
        Visit,
        crate::rails_session::WardenUser,
        Option<String>,
        String,
    )> {
        self.users.as_ref()?;
        if req.uri().path() != PATH {
            return None;
        }
        let (mut visit, user, _) = Visit::read_signed_in_flashed(req, self.site.keys(), &PARAMS)?;
        let param = visit
            .param("return_to")
            .flatten()
            .filter(|text| !ruby_blank(text))
            .map(str::to_string);
        let return_to = match param {
            Some(path) => Some(path),
            None => match visit.take("user_return_to") {
                None => None,
                Some(serde_json::Value::String(path)) => Some(path),
                Some(_) => return None,
            },
        };
        Some((visit, user, return_to, html::base_url(req.headers())?))
    }

    /// `redirect_if_authenticated`, after `switch_locale`: `redirect_to safe_return_to(return_to)
    /// || root_path`. `None` when Warden would not find the user (Rails would show the page).
    async fn redirect_signed_in(
        &self,
        (mut visit, user, return_to, base): (
            Visit,
            crate::rails_session::WardenUser,
            Option<String>,
            String,
        ),
    ) -> Option<Response> {
        let user = self
            .users
            .as_ref()?
            .session_user(&user)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding the user: {why}"))
            .ok()??;
        visit.sign_in_as(user.id, &user.locale).await?;
        let path = return_to.as_deref().and_then(safe_return_to).unwrap_or("/");
        visit.redirect(&self.site, &format!("{base}{path}"))
    }
}

/// `button_to omniauth_authorize_path(:user, provider), method: :post, form: {...}, params:
/// {return_to:, privacy_consent: "0"}, class: ... do ... end` inside the view's loop: the form,
/// the button holding the block (the logo partial, then the label line), the per-form token, then
/// the params sorted by name. A nil `return_to` prints no `value`.
fn social_button(
    action: &str,
    logo: &str,
    label: &str,
    token: &str,
    return_to: Option<&str>,
) -> String {
    let return_to = return_to.map_or_else(String::new, |value| {
        format!(" value=\"{}\"", html_escape(value))
    });
    format!(
        "<form class=\"w-full\" data-social-form=\"\" data-turbo=\"false\" method=\"post\" \
         action=\"{action}\"><button class=\"sr-btn sr-outline w-full justify-center gap-3 \
         text-[15px] font-medium cursor-pointer\" type=\"submit\">\n                            \
         {logo}\n                            <span>{label}</span>\n</button><input type=\"hidden\" \
         name=\"authenticity_token\" value=\"{token}\" autocomplete=\"off\" /><input \
         type=\"hidden\" name=\"privacy_consent\" value=\"0\" autocomplete=\"off\" /><input \
         type=\"hidden\" name=\"return_to\"{return_to} autocomplete=\"off\" /></form>",
        token = html_escape(token),
        label = html_escape(label),
    )
}

/// Each provider's logo from packs/accounts/app/views/auth/_social_logo.html.erb under the Rails
/// root, for `crate::ported`.
#[cfg(test)]
pub fn social_logos_from_ruby(
    root: &Path,
) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    let path = root.join("packs/accounts/app/views/auth/_social_logo.html.erb");
    let source = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut logos = serde_json::Map::new();
    for (name, _, _) in PROVIDERS {
        let logo = social_logo(&source, name)
            .ok_or_else(|| format!("{}: no mark for {name}", path.display()))?;
        logos.insert(name.to_string(), logo.into());
    }
    Ok(logos)
}

/// The lines of `_social_logo.html.erb` between `<% when :name %>` and the next `<% when` or
/// `<% end %>`, as the partial prints them (each `<% %>` line leaves nothing).
#[cfg(test)]
fn social_logo(source: &str, name: &str) -> Option<String> {
    let start = format!("<% when :{name} %>\n");
    let at = source.find(&start)? + start.len();
    let rest = &source[at..];
    let end = rest.find("<% when").or_else(|| rest.find("<% end %>"))?;
    let logo = &rest[..end];
    (!logo.contains("<%")).then(|| logo.to_string())
}

/// `String#blank?`: empty or only whitespace (Unicode's included).
fn ruby_blank(text: &str) -> bool {
    text.chars().all(char::is_whitespace)
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use axum::body::Body;
    use axum::http::{Method, StatusCode, header};
    use serde_json::{Value as Json, json};

    use super::*;
    use crate::rails_session::{CSRF_SESSION_KEY, Keys, RealToken};

    const SECRET: &str = "login-test-not-a-secret";

    fn login(env: &[(&str, &str)]) -> Login {
        let env: Vec<(String, String)> = env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Login::load(Arc::new(Site::for_tests(SECRET)), |name| {
            env.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
        })
        .expect("the login unit")
    }

    fn request(method: Method, target: &str, cookie: Option<&str>) -> Request {
        let mut builder = axum::http::Request::builder().method(method).uri(target);
        if let Some(cookie) = cookie {
            builder = builder.header(header::COOKIE, cookie);
        }
        builder.body(Body::empty()).expect("a request")
    }

    fn session_cookie(data: Json) -> String {
        let raw = Keys::derive(SECRET).write_encrypted("_cvcraft_session", &data, None);
        format!("_cvcraft_session={}", crate::rails_session::escape(&raw))
    }

    fn session_of(response: &Response) -> serde_json::Map<String, Json> {
        let line = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|v| v.to_str().expect("text"))
            .find(|v| v.starts_with("_cvcraft_session="))
            .expect("a session cookie");
        let pair = line.split(';').next().expect("a pair");
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(header::COOKIE, pair.parse().expect("a header"));
        Keys::derive(SECRET)
            .read_session(&headers, SystemTime::now())
            .expect("a session Rails can read")
            .data
    }

    fn body(response: Response) -> String {
        let bytes = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a runtime")
            .block_on(axum::body::to_bytes(response.into_body(), usize::MAX))
            .expect("the body");
        String::from_utf8(bytes.to_vec()).expect("UTF-8")
    }

    #[test]
    fn email_step_with_tokens_the_session_accepts() {
        let response = login(&[])
            .answer(&request(Method::GET, "/login?return_to=%2Fresumes", None))
            .expect("an answer");
        assert_eq!(response.status(), StatusCode::OK);
        let session = session_of(&response);
        let real = RealToken::decode(session[CSRF_SESSION_KEY].as_str().expect("a token"))
            .expect("a token");
        let page = body(response);
        assert!(page.contains("action=\"/auth/send_otp\""));
        assert!(!page.contains("id=\"otp-step\""));
        assert!(page.contains(
            "<input type=\"hidden\" name=\"return_to\" id=\"return_to\" value=\"/resumes\" autocomplete=\"off\" />"
        ));
        let form = super::super::pages::attribute_after(
            &page,
            "name=\"authenticity_token\" id=\"authenticity_token\" value=\"",
        );
        assert!(real.valid_authenticity_token(&form, "/auth/send_otp", "POST"));
        assert!(!page.contains("action=\"/users/auth/"));
    }

    #[test]
    fn code_step_escapes_the_email() {
        let page = body(
            login(&[])
                .answer(&request(
                    Method::GET,
                    "/login?otp_sent=true&email=%22%3E%3Cb%3E",
                    None,
                ))
                .expect("an answer"),
        );
        assert!(page.contains("id=\"otp-step\""));
        assert!(page.contains("value=\"&quot;&gt;&lt;b&gt;\""));
        assert!(!page.contains("\"><b>"));
    }

    #[test]
    fn shows_the_flash_once_and_drops_it_from_the_session() {
        let cookie = session_cookie(json!({
            "session_id": "abc",
            "user_return_to": "/resumes",
            "flash": {"discard": [], "flashes": {"alert": "<i>No</i>", "notice": "Sent"}},
        }));
        let response = login(&[])
            .answer(&request(Method::GET, "/login", Some(&cookie)))
            .expect("an answer");
        let session = session_of(&response);
        assert!(!session.contains_key("flash"), "{session:?}");
        assert_eq!(session["user_return_to"], "/resumes");
        assert_eq!(session["session_id"], "abc");
        let page = body(response);
        assert!(page.contains("<p class=\"m-0 text-[15px]\">&lt;i&gt;No&lt;/i&gt;</p>"));
        assert!(page.contains("<p class=\"m-0 text-[15px]\">Sent</p>"));
        assert!(page.contains("if (true && Date.now()"));
    }

    #[test]
    fn social_buttons_carry_per_form_tokens() {
        let unit = login(&[
            ("GOOGLE_CLIENT_ID", "id"),
            ("GOOGLE_CLIENT_SECRET", "secret"),
            ("LINKEDIN_CLIENT_ID", " "),
            ("LINKEDIN_CLIENT_SECRET", "secret"),
        ]);
        assert_eq!(unit.providers.len(), 1, "LinkedIn's id is blank");
        let response = unit
            .answer(&request(Method::GET, "/login?locale=en", None))
            .expect("an answer");
        let session = session_of(&response);
        let real = RealToken::decode(session[CSRF_SESSION_KEY].as_str().expect("a token"))
            .expect("a token");
        let page = body(response);
        assert!(page.contains("<span>Continue with Google</span>"));
        let form = &page[page
            .find("action=\"/users/auth/google_oauth2\"")
            .expect("the form")..];
        let token = super::super::pages::attribute_after(
            form,
            "<input type=\"hidden\" name=\"authenticity_token\" value=\"",
        );
        assert!(real.valid_authenticity_token(&token, "/users/auth/google_oauth2", "POST"));
        assert!(!real.valid_authenticity_token(&token, "/auth/send_otp", "POST"));
        assert!(page.contains("name=\"return_to\" autocomplete=\"off\" /></form>"));
    }

    #[test]
    fn leaves_the_rest_to_rails() {
        let unit = login(&[]);
        let rails = |method: Method, target: &str, cookie: Option<&str>| {
            unit.answer(&request(method, target, cookie)).is_none()
        };
        let signed_in = session_cookie(
            json!({"session_id": "a", "warden.user.user.key": [[1], "$2a$04$abcdefghijklmnopqrstuv"]}),
        );
        let other_flash =
            session_cookie(json!({"flash": {"discard": [], "flashes": {"timedout": true}}}));
        let numbered_flash =
            session_cookie(json!({"flash": {"discard": [], "flashes": {"notice": 1}}}));
        assert!(rails(Method::POST, "/login", None));
        assert!(rails(Method::GET, "/login", Some(&signed_in)));
        assert!(rails(Method::GET, "/login", Some(&other_flash)));
        assert!(rails(Method::GET, "/login", Some(&numbered_flash)));
        assert!(rails(Method::GET, "/login?page=2", None));
        assert!(rails(Method::GET, "/login?email[]=a", None));
        assert!(rails(Method::GET, "/login", Some("remember_user_token=x")));
        assert!(!rails(Method::GET, "/login?otp_sent=true&email", None));
        assert!(!rails(Method::HEAD, "/login", None));
    }

    #[test]
    fn reads_the_logos_from_the_partial() {
        let unit = login(&[
            ("GOOGLE_CLIENT_ID", "id"),
            ("GOOGLE_CLIENT_SECRET", "s"),
            ("APPLE_CLIENT_ID", "a"),
            ("APPLE_TEAM_ID", "t"),
            ("APPLE_KEY_ID", "k"),
            ("APPLE_PRIVATE_KEY", "p"),
            ("LINKEDIN_CLIENT_ID", "l"),
            ("LINKEDIN_CLIENT_SECRET", "s"),
        ]);
        let names: Vec<_> = unit.providers.iter().map(|p| p.name).collect();
        assert_eq!(names, ["google_oauth2", "apple", "linkedin"]);
        assert!(
            unit.providers[0]
                .logo
                .starts_with("  <svg class=\"flex-none w-5 h-5\"")
        );
        assert!(unit.providers[0].logo.ends_with("  </svg>\n"));
        assert!(unit.providers[1].logo.contains("viewBox=\"0 0 24 24\""));
        assert!(!unit.providers[2].logo.contains("<%"));
    }
}
