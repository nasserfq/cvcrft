//! The AI coach's pages (packs/coach): `GET /coach` (`Coach::ChatsController#index`) and
//! `GET /coach/chats/:id` (`#show`), for a signed-in user, in the app layout (`units::app_page`).
//!
//! As the controller: `authenticate_user!` (Rails keeps signed-out visits), then `require_coach!`
//! (Coach off for the user: Rails' 404 page), then the action. `show` finds the chat among the
//! user's own (`Coach::Chat.where(user:).find`; another's or none: the 404 page) and prints its
//! messages `slice(:id, :role, :content, :fields)` with `content` decrypted (`encrypts :content`,
//! `rails_session::ArEncryption`), its draft and proposals, and `turn_running?`.
//!
//! Rails keeps: what `units::app_page` and `html::Visit` leave to it (signed out, a flash, other
//! query keys, methods, browsers, Billing on), an id that is not plain digits, an integer past
//! `u64` in a `jsonb` column. A message Rust cannot decrypt shows empty (Rails raised); a
//! database error is Rails' 500 page.
//!
//! With no Rails Rust also answers any plain query key (neither action
//! reads one), an id as `find` casts it (`12abc` is 12), plain text from before encryption (as
//! `support_unencrypted_data` reads it), and a JSON request (PublicExceptions' 404, else the
//! 406 of an action with only an HTML template).
//!
//! The writes are `units::ai_writes::coach`; the Action Cable stream (`/cable`,
//! `Coach::ChatChannel`) is `units::cable` (off by default), and `Coach::TurnJob` the worker's.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use minijinja::Value;
use serde_json::{Map, Value as Json};

use super::app_page::{self, AppPage, Page, Viewer};
use super::html::assets::ViteTag;
use super::html::views::html_escape;
use super::html::{self, Site, Visit};
use super::resumes::{self, Kind};
use crate::headers;
use crate::original::{self, Original};
use crate::rails_session::{self, ArEncryption, PgUsers};

/// The unit's name in the front door's log (`<name> off: <why>` when it cannot load).
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_COACH";

/// `coach_root_path` and `coach_chat_path`, as config/routes.rb's `namespace :coach` names them.
pub const PATHS: [&str; 2] = ["/coach", "/coach/chats/{id}"];

/// `Coach::Chat::TURN_TIMEOUT`.
const TURN_TIMEOUT: Duration = Duration::from_secs(120);

/// `ResumeBuilder::PublicApi.list`: the user's résumés, newest first, with what the picker prints
/// (two updated at the same instant, whose order Rails leaves to the database: the newer id first).
const RESUMES_SQL: &str = "SELECT \"id\", \"title\", \"complete_name\", \
     to_char(\"updated_at\", 'YYYY-MM-DD'), to_char(\"updated_at\", 'YYYY-MM-DD HH24:MI:SS.US') \
     FROM \"resumes\" WHERE \"resumes\".\"user_id\" = $1 \
     ORDER BY \"resumes\".\"updated_at\" DESC, \"resumes\".\"id\" DESC";

const CHAT_SQL: &str = "SELECT \"draft\"::text, \"proposals\"::text FROM \"coach_chats\" \
     WHERE \"coach_chats\".\"user_id\" = $1 AND \"coach_chats\".\"id\" = $2 LIMIT 1";

/// `@chat.messages.order(:id)`, with what `turn_running?` reads of each: ended (`updated_at >
/// created_at`) and younger than `TURN_TIMEOUT` (`$2`, the cutoff as UTC text).
const MESSAGES_SQL: &str = "SELECT \"id\", \"role\", \"content\", \"fields\"::text, \
     \"updated_at\" > \"created_at\", \"created_at\" > $2::timestamp \
     FROM \"coach_messages\" WHERE \"coach_messages\".\"coach_chat_id\" = $1 \
     ORDER BY \"coach_messages\".\"id\" ASC";

pub struct Coach {
    page: AppPage,
    encryption: ArEncryption,
    coach_chat: ViteTag,
}

type MessageRow = (i64, String, String, String, bool, bool);
/// id, title, complete_name, `updated_at.to_date`, `updated_at` to the microsecond.
type ResumeRow = (i64, Option<String>, Option<String>, String, String);

impl Coach {
    pub fn load(
        root: &Path,
        site: Arc<Site>,
        db: PgUsers,
        vars: &[(String, String)],
    ) -> Result<Self, String> {
        let page = AppPage::load(root, site, db, vars)?;
        let coach_chat = page.vite_tag("entrypoints/coach_chat.jsx")?;
        Ok(Self {
            page,
            encryption: ArEncryption::from_env()?,
            coach_chat,
        })
    }

    async fn answer(
        &self,
        mut visit: Visit,
        user: rails_session::WardenUser,
        flash_alert: Option<String>,
        base_url: String,
        fullpath: String,
    ) -> Option<Response> {
        let chat = route(&visit.path)?;
        let viewer = self.page.viewer(SWITCH, &mut visit, &user).await?;
        if !viewer.coach {
            return Some(self.page.not_found(&visit));
        }
        // Both views read `flash[:alert]`: `commit_flash` drops what the request loaded.
        visit.sweep_flash();
        visit.print_tokens()?;
        let page = (base_url, fullpath, flash_alert);
        match chat {
            None => {
                self.index(
                    visit,
                    viewer,
                    page,
                    ("Coach::ChatsController#index", StatusCode::OK),
                )
                .await
            }
            Some(id) => self.show(visit, viewer, id, page).await,
        }
    }

    /// A JSON request with no Rails behind the front door: `authenticate_user!`, `switch_locale`,
    /// `require_coach!` and `set_chat` (each refusal PublicExceptions' JSON 404), then the action,
    /// whose implicit render finds only an HTML template: `UnknownFormat`, the JSON 406.
    async fn answer_json(
        &self,
        mut visit: Visit,
        user: rails_session::WardenUser,
    ) -> Option<Response> {
        let chat = route(&visit.path)?;
        let user = self
            .page
            .db
            .session_user(&user)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding the user: {why}"))
            .ok()??;
        let coach = self.page.coach_on(&user.email)?;
        visit.sign_in_as(user.id, &user.locale).await?;
        let found = match chat {
            _ if !coach => false,
            None => true,
            Some(id) => sqlx::query_scalar::<_, i64>(
                "SELECT \"coach_chats\".\"id\" FROM \"coach_chats\" WHERE \"coach_chats\".\"user_id\" \
                 = $1 AND \"coach_chats\".\"id\" = $2 LIMIT 1",
            )
            .bind(user.id)
            .bind(id)
            .fetch_optional(self.page.db.pool())
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding chat {id}: {why}"))
            .ok()?
            .is_some(),
        };
        let status = if found {
            StatusCode::NOT_ACCEPTABLE
        } else {
            StatusCode::NOT_FOUND
        };
        Some(super::not_found::exception(
            status,
            super::not_found::ExceptionFormat::Json,
            visit.head(),
            Some(visit.request_id()),
            visit.started(),
        ))
    }

    /// `create`'s `import_failed`: `flash.now[:alert] = message`, then `render :index, status:`
    /// for the user `write` signed in (`units::ai_writes::coach`).
    pub async fn import_failed(
        &self,
        mut visit: Visit,
        user: &rails_session::WardenUser,
        alert: String,
        status: StatusCode,
        base_url: String,
    ) -> Option<Response> {
        let viewer = self.page.viewer(SWITCH, &mut visit, user).await?;
        visit.print_tokens()?;
        let page = (base_url, "/coach/chats".to_string(), Some(alert));
        self.index(
            visit,
            viewer,
            page,
            ("Coach::ChatsController#create", status),
        )
        .await
    }

    async fn index(
        &self,
        visit: Visit,
        viewer: Viewer,
        (base_url, fullpath, flash_alert): (String, String, Option<String>),
        (route, status): (&'static str, StatusCode),
    ) -> Option<Response> {
        let rows: Vec<ResumeRow> = match sqlx::query_as(RESUMES_SQL)
            .bind(viewer.user.id)
            .fetch_all(self.page.db.pool())
            .await
        {
            Ok(rows) => rows,
            Err(why) => {
                eprintln!("front door: {SWITCH}: reading the résumés: {why}");
                return Some(server_error(&visit));
            }
        };
        let options: Vec<String> = rows
            .iter()
            .map(|(id, title, name, date, _)| {
                format!(
                    "<option value=\"{id}\">{} · {date}</option>",
                    html_escape(picker_title(title.as_deref(), name.as_deref()))
                )
            })
            .collect();
        let views = &self.page.site.views;
        let content = views
            .render(
                "coach/chats/index.html",
                visit.context(minijinja::context! {
                    resume_options => (!options.is_empty())
                        .then(|| Value::from_safe_string(options.join("\n"))),
                    scratch_token => visit.form_token("/coach/chats", "post"),
                    import_token => visit.form_token("/coach/chats", "post"),
                    flash_alert => flash_alert,
                }),
            )
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .ok()?;
        let title = views.text(visit.locale, "coach.title").ok()?;
        let page = Page {
            route,
            title,
            content,
            base_url,
            fullpath,
            view_links: &[],
        };
        self.page
            .respond_status(visit, viewer, page, minijinja::context! {}, status)
    }

    async fn show(
        &self,
        visit: Visit,
        viewer: Viewer,
        id: i64,
        (base_url, fullpath, flash_alert): (String, String, Option<String>),
    ) -> Option<Response> {
        let db = self.page.db.pool();
        let chat: Option<(String, String)> = match sqlx::query_as(CHAT_SQL)
            .bind(viewer.user.id)
            .bind(id)
            .fetch_optional(db)
            .await
        {
            Ok(chat) => chat,
            Err(why) => {
                eprintln!("front door: {SWITCH}: finding chat {id}: {why}");
                return Some(server_error(&visit));
            }
        };
        let Some((draft, proposals)) = chat else {
            return Some(self.page.not_found(&visit));
        };
        let cutoff = utc_text(SystemTime::now().checked_sub(TURN_TIMEOUT)?);
        let rows: Vec<MessageRow> = match sqlx::query_as(MESSAGES_SQL)
            .bind(id)
            .bind(cutoff)
            .fetch_all(db)
            .await
        {
            Ok(rows) => rows,
            Err(why) => {
                eprintln!("front door: {SWITCH}: messages of chat {id}: {why}");
                return Some(server_error(&visit));
            }
        };
        let turn_running = rows
            .last()
            .is_some_and(|(_, role, _, _, ended, recent)| role == "user" && !ended && *recent);
        let mut messages = Vec::with_capacity(rows.len());
        for (message_id, role, content, fields, _, _) in rows {
            // `support_unencrypted_data`: Rails reads what is no message as the text itself
            // (rows from before encryption).
            let content = match self.encryption.decrypt(&content) {
                Some(text) => text,
                None if !ArEncryption::is_message(&content) => content,
                // Rails raised `Decryption` (a 500 on every visit); the chat opens with this
                // message empty instead, and Sentry hears of it.
                None => {
                    eprintln!(
                        "front door: {SWITCH}: message {message_id}: content Rust cannot read"
                    );
                    crate::original::report_error("coach", "decrypt");
                    String::new()
                }
            };
            let mut message = Map::new();
            message.insert("id".into(), Json::from(message_id));
            message.insert("role".into(), Json::String(role));
            message.insert("content".into(), Json::String(content));
            message.insert("fields".into(), jsonb(&fields)?);
            messages.push(Json::Object(message));
        }
        let path = format!("/coach/chats/{id}");
        let data = [
            ("chat-id", id.to_string()),
            ("message-url", format!("{path}/message")),
            (
                "messages",
                rails_session::as_json_encode(&Json::Array(messages)),
            ),
            ("draft", rails_session::as_json_encode(&jsonb(&draft)?)),
            (
                "proposals",
                rails_session::as_json_encode(&jsonb(&proposals)?),
            ),
            ("turn-running", turn_running.to_string()),
            ("accept-url", format!("{path}/accept")),
            ("reject-url", format!("{path}/reject")),
        ];
        let mut chat_root = String::from("<div id=\"coach-chat-root\"");
        for (name, value) in data {
            chat_root.push_str(&format!(" data-{name}=\"{}\"", html_escape(&value)));
        }
        chat_root.push_str("></div>");
        let send_to_seera_path = format!("{path}/send_to_seera");
        let views = &self.page.site.views;
        let content = views
            .render(
                "coach/chats/show.html",
                visit.context(minijinja::context! {
                    send_token => visit.form_token(&send_to_seera_path, "post"),
                    send_to_seera_path => send_to_seera_path,
                    chat_root => Value::from_safe_string(chat_root),
                    coach_chat_tag => Value::from_safe_string(self.coach_chat.html.clone()),
                    flash_alert => flash_alert,
                }),
            )
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .ok()?;
        let title = views.text(visit.locale, "coach.title").ok()?;
        let page = Page {
            route: "Coach::ChatsController#show",
            title,
            content,
            base_url,
            fullpath,
            view_links: &[self.coach_chat.link.as_str()],
        };
        self.page.respond(visit, viewer, page)
    }
}

pub async fn serve(coach: Arc<Coach>, State(original): State<Original>, req: Request) -> Response {
    // Any plain query key is read as Rails reads it: neither action reads one.
    let harmless: &[&str] = &[html::ANY_QUERY_KEY];
    // A JSON request: the actions run, then find no JSON template.
    if let Some((visit, user, _)) =
        Visit::read_signed_in_json_flashed_with(&req, coach.page.site.keys(), false, harmless)
        && visit.format == html::Format::Json
        && let Some(response) = coach.answer_json(visit, user).await
    {
        return response;
    }
    // The request (its body is not `Sync`) is not borrowed across the queries' `await`.
    let read = Visit::read_signed_in_flashed(&req, coach.page.site.keys(), harmless);
    let base_url = html::base_url(req.headers());
    if let (Some((visit, user, flash)), Some(base_url)) = (read, base_url) {
        let fullpath = app_page::original_fullpath(req.uri());
        if let Some(response) = coach
            .answer(visit, user, flash.alert, base_url, fullpath)
            .await
        {
            return response;
        }
    }
    original::fallback("coach", "declined", State(original), req).await
}

/// Rails' 500 page for a database error (and a Sentry report).
fn server_error(visit: &Visit) -> Response {
    super::not_found::server_error(
        "coach",
        "database",
        visit.head(),
        Some(visit.request_id()),
        visit.started(),
    )
}

/// The chat a path names (`None` for the index), as `find(params[:id])` reads the id; `None`
/// (outside) for what Rust leaves to Rails.
fn route(path: &str) -> Option<Option<i64>> {
    if path == "/coach" {
        return Some(None);
    }
    let id = path.strip_prefix("/coach/chats/")?;
    if id.contains(['/', '.']) {
        return None;
    }
    Some(Some(super::resume_show::record_id(id)?))
}

/// The picker's label before the date: `resume.title.presence || resume.complete_name` (list),
/// then `.presence || '—'` (the view).
fn picker_title<'a>(title: Option<&'a str>, name: Option<&'a str>) -> &'a str {
    let present = |text: Option<&'a str>| text.filter(|text| !app_page::blank(text));
    present(title).or(present(name)).unwrap_or("—")
}

/// A `jsonb` column's text as Rails reads it (keys in jsonb's order), `None` with an integer
/// past `u64` (which serde reads as a float).
fn jsonb(text: &str) -> Option<Json> {
    let value = serde_json::from_str::<Json>(text)
        .map_err(|why| eprintln!("front door: {SWITCH}: jsonb: {why}"))
        .ok()?;
    resumes::attribute(Kind::Json, value).ok()
}

/// A time as `timestamp without time zone` text in UTC, to the microsecond (the cutoff Rails'
/// `TURN_TIMEOUT.ago` compares with).
fn utc_text(time: SystemTime) -> String {
    let since = time
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let seconds = i64::try_from(since.as_secs()).unwrap_or_default();
    let (year, month, day) = headers::civil_from_days(seconds.div_euclid(86_400));
    let rest = seconds.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}.{:06}",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60,
        since.subsec_micros()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picker_titles_as_rails_prints_them() {
        assert_eq!(picker_title(Some("CV"), Some("Sara")), "CV");
        assert_eq!(picker_title(Some(" "), Some("Sara")), "Sara");
        assert_eq!(picker_title(None, Some("\u{3000}")), "—");
        assert_eq!(picker_title(None, None), "—");
    }

    #[test]
    fn jsonb_in_its_own_order() {
        assert_eq!(
            jsonb(r#"{"n": 1, "type": "text", "label": "City"}"#).map(|v| v.to_string()),
            Some(r#"{"n":1,"type":"text","label":"City"}"#.to_string())
        );
        assert_eq!(
            jsonb(r#"{"score": 0.5}"#).map(|v| crate::rails_session::as_json_encode(&v)),
            Some(r#"{"score":0.5}"#.to_string())
        );
        assert_eq!(jsonb("[123456789012345678901234567890]"), None);
        assert_eq!(jsonb("[]"), Some(Json::Array(vec![])));
    }

    #[test]
    fn routes_as_rails_finds_the_chat() {
        assert_eq!(route("/coach"), Some(None));
        assert_eq!(route("/coach/chats/12"), Some(Some(12)));
        assert_eq!(route("/coach/chats/12.json"), None);
        assert_eq!(route("/coach/chats/12/x"), None);
        assert_eq!(route("/coach/chats/12abc"), Some(Some(12)));
        assert_eq!(route("/coach/chats/abc"), Some(Some(0)));
    }

    #[test]
    fn cutoff_text() {
        let time = SystemTime::UNIX_EPOCH + Duration::from_micros(1_793_607_330_654_321);
        assert_eq!(utc_text(time), "2026-11-02 08:15:30.654321");
    }
}
