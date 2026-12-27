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
//! With no Rails (`SEERA_ORIGINAL=none`), every `GET`/`HEAD /login` is answered as Rails answers
//! it (`html::public::Door`): a query Rack cannot parse gets the 400 page, a refused browser the
//! 406 page, other query keys and headers are read as Rails reads them; the session's user, else
//! a remember-me cookie, is found as Warden finds it, and a signed-in visitor gets
//! `redirect_if_authenticated`'s redirect (`params[:return_to].presence ||
//! session.delete(:user_return_to)` when `safe_return_to` takes it, else `/`); an `Accept` with no
//! HTML gets the 406 `UnknownFormat` answer; any flash is printed (`notice` and `alert`) and
//! dropped. Another method gets the routing 404.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::Method;
use axum::response::Response;
use minijinja::Value;

use super::html::public::{Door, Entry};
use super::html::views::html_escape;
use super::html::{self, Flash, Site, Visit, Why};
use super::otp::verify::safe_return_to;
use crate::original::{self, Original};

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
    /// What Rails would answer, with no Rails behind the front door.
    door: Option<Arc<Door>>,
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
        Ok(Self {
            site,
            providers,
            door: None,
        })
    }

    /// Answers what Rails would take when no Rails is behind the front door.
    pub fn with_door(mut self, door: Option<Arc<Door>>) -> Self {
        self.door = door;
        self
    }

    /// The page, or `None` when Rails should answer.
    #[cfg(test)]
    pub fn answer(&self, req: &Request) -> Option<Response> {
        self.answer_why(req).ok()
    }

    /// The page, or why Rails should answer (a fixed word for the fallback log).
    pub fn answer_why(&self, req: &Request) -> Result<Response, Why> {
        if req.uri().path() != PATH {
            return Err("route");
        }
        let (visit, flash) = Visit::read_flashed_why(req, self.site.keys(), &PARAMS)?;
        let param = |name| visit.param(name).flatten();
        let page = Page {
            return_to: param("return_to"),
            email: param("email"),
            email_shown: param("email"),
            otp_step: param("otp_sent") == Some("true"),
        };
        let body = self.render(&visit, &flash, &page).ok_or("render")?;
        visit
            .respond(&self.site, body, CACHE_CONTROL, true)
            .ok_or("render")
    }

    /// auth/login.html for `visit` (its CSRF tokens printed), or `None` when it fails to render.
    fn render(&self, visit: &Visit, flash: &Flash, page: &Page<'_>) -> Option<String> {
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
                form => Value::from_safe_string(social_button(&action, &provider.logo, &label, &token, page.return_to)),
            });
        }
        let context = visit.context(minijinja::context! {
            otp_step => page.otp_step,
            return_to => page.return_to,
            email => page.email,
            email_shown => page.email_shown,
            flash_notice => flash.notice.as_deref(),
            flash_alert => flash.alert.as_deref(),
            notice_present => flash.notice.as_deref().is_some_and(|text| !ruby_blank(text)),
            social_providers => social,
            email_form_token => visit.masked_token(),
            otp_form_token => visit.masked_token(),
            resend_form_token => visit.masked_token(),
        });
        self.site
            .views
            .render("auth/login.html", context)
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .ok()
    }

    /// The page as Rails answers it whatever the request, with no Rails behind the front door.
    async fn lenient(&self, door: &Door, req: Request) -> Response {
        if req.method() != Method::GET && req.method() != Method::HEAD {
            return door.no_route(req).await;
        }
        let base = html::base_url(req.headers());
        let mut lenient = match door.read(&req) {
            Entry::Answer(response) => return response,
            Entry::Visit(lenient) => *lenient,
        };
        drop(req);
        let viewer = match door.sign_in(&mut lenient).await {
            Ok(viewer) => viewer,
            Err(response) => return response,
        };
        let return_to = lenient.param("return_to").map(str::to_string);
        let mut email = lenient.param("email").map(str::to_string);
        let mut email_shown = email.clone();
        if let Some((value, shown)) = email_array(&lenient.query) {
            email = Some(value);
            email_shown = Some(shown);
        }
        let otp_step = lenient.param("otp_sent") == Some("true");
        if viewer.is_some() {
            // `redirect_if_authenticated`: `params[:return_to].presence ||
            // session.delete(:user_return_to)`, through `safe_return_to`, else `root_path`.
            let mut visit = lenient.visit;
            let param = return_to.filter(|text| !ruby_blank(text));
            let stored = match visit.take("user_return_to") {
                Some(serde_json::Value::String(path)) => Some(path),
                _ => None,
            };
            let path = param
                .or(stored)
                .as_deref()
                .and_then(safe_return_to)
                .unwrap_or("/")
                .to_string();
            let Some(base) = base else {
                return door.fail(&visit, "no base URL for the redirect");
            };
            let (head, request_id, started) = (visit.head(), visit.request_id(), visit.started());
            return visit
                .redirect(&self.site, &format!("{base}{path}"))
                .unwrap_or_else(|| {
                    eprintln!("front door: {SWITCH}: the redirect could not be sent");
                    door.server_error(head, request_id, started)
                });
        }
        if let Some(response) = door.not_acceptable(&lenient) {
            return response;
        }
        let mut visit = lenient.visit;
        if let Err(response) = door.print_tokens(&mut visit) {
            return response;
        }
        let flash = Flash::lenient(visit.take("flash").as_ref());
        let page = Page {
            return_to: return_to.as_deref(),
            email: email.as_deref(),
            email_shown: email_shown.as_deref(),
            otp_step,
        };
        match self.render(&visit, &flash, &page) {
            Some(body) => door.respond(visit, body, CACHE_CONTROL, true),
            None => door.fail(&visit, "the login page did not render"),
        }
    }
}

/// What the page reads from the query (`params[:return_to]`, `[:email]`, `[:otp_sent]`).
struct Page<'a> {
    return_to: Option<&'a str>,
    /// `params[:email]` as `hidden_field_tag` prints it.
    email: Option<&'a str>,
    /// `params[:email]` as `<%= %>` and `t(..., email:)` print it (`to_s`).
    email_shown: Option<&'a str>,
    otp_step: bool,
}

/// `params[:email]` when the query sends it as an array (only `email[]=` keys): what
/// `hidden_field_tag` prints (the values joined with spaces, `nil` as nothing) and what `to_s`
/// prints (`Array#inspect`). `None` for any other query, or values `inspect` would escape in ways
/// not ported.
fn email_array(query: &[(String, Option<String>)]) -> Option<(String, String)> {
    let mut values = Vec::new();
    for (key, value) in query {
        if key == "email[]" {
            values.push(value.clone());
        } else if key == "email" || key.starts_with("email[") {
            return None;
        }
    }
    if values.is_empty() {
        return None;
    }
    let joined = values
        .iter()
        .map(|value| value.as_deref().unwrap_or(""))
        .collect::<Vec<_>>()
        .join(" ");
    let json = serde_json::Value::Array(
        values
            .into_iter()
            .map(|value| value.map_or(serde_json::Value::Null, serde_json::Value::String))
            .collect(),
    );
    let shown = super::admin::ruby_inspect_json(&json.to_string())?;
    Some((joined, shown))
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
    match login.answer_why(&req) {
        Ok(response) => response,
        Err(why) => match &login.door {
            Some(door) => login.lenient(door, req).await,
            None => original::declined("login", why, State(original), req).await,
        },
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
    fn reads_an_email_array_as_rails_prints_it() {
        let q = |pairs: &[(&str, Option<&str>)]| {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_string(), v.map(str::to_string)))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            email_array(&q(&[
                ("otp_sent", Some("true")),
                ("email[]", Some("a@example.com"))
            ])),
            Some(("a@example.com".into(), "[\"a@example.com\"]".into()))
        );
        assert_eq!(
            email_array(&q(&[("email[]", Some("a")), ("email[]", None)])),
            Some(("a ".into(), "[\"a\", nil]".into()))
        );
        assert_eq!(email_array(&q(&[("email", Some("a"))])), None);
        assert_eq!(email_array(&q(&[("email[x]", Some("a"))])), None);
        assert_eq!(email_array(&q(&[("otp_sent", Some("true"))])), None);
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
    fn says_why_rails_should_answer() {
        let unit = login(&[]);
        let why = |method: Method, target: &str, cookie: Option<&str>| {
            unit.answer_why(&request(method, target, cookie)).err()
        };
        assert_eq!(why(Method::POST, "/login", None), Some("method"));
        assert_eq!(why(Method::GET, "/login?page=2", None), Some("query"));
        assert_eq!(
            why(Method::GET, "/login", Some("remember_user_token=x")),
            Some("remember-me")
        );
        assert_eq!(why(Method::GET, "/other", None), Some("route"));
        assert_eq!(why(Method::GET, "/login", None), None);
    }

    #[tokio::test]
    async fn without_rails_answers_what_rails_would() {
        let unit = login(&[]);
        let door = Arc::new(Door::for_tests(unit.site.clone()));
        let unit = Arc::new(unit.with_door(Some(door)));
        let send = |req: Request| serve(unit.clone(), State(Original::none()), req);
        let text = |response: Response| async move {
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("the body");
            String::from_utf8(bytes.to_vec()).expect("UTF-8")
        };
        // Query keys the page does not read: the page, the rest read as given.
        let response = send(request(
            Method::GET,
            "/login?page=2&return_to=%2Fresumes",
            None,
        ))
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["cache-control"], CACHE_CONTROL);
        let page = text(response).await;
        assert!(page.contains("action=\"/auth/send_otp\""));
        assert!(page.contains("value=\"/resumes\""));
        // A flash with Devise's `timedout`: the alert shown, the flash dropped.
        let cookie = session_cookie(json!({
            "session_id": "abc",
            "flash": {"discard": [], "flashes": {"timedout": true, "alert": "Expired"}},
        }));
        let response = send(request(Method::GET, "/login", Some(&cookie))).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!session_of(&response).contains_key("flash"));
        assert!(text(response).await.contains(">Expired</p>"));
        // A remember-me cookie that is not Devise's is ignored.
        let response = send(request(
            Method::GET,
            "/login",
            Some("remember_user_token=x"),
        ))
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        // No HTML in `Accept`: `UnknownFormat`.
        let response = send(
            axum::http::Request::builder()
                .uri("/login")
                .header(header::ACCEPT, "application/json")
                .body(Body::empty())
                .expect("a request"),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_ACCEPTABLE);
        // Only `get "/login"` is routed.
        let response = send(request(Method::POST, "/login", None)).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        // A query Rack cannot parse: public/400.html.
        let response = send(request(Method::GET, "/login?a=%zz", None)).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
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
