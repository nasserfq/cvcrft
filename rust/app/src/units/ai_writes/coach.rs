//! The coach's writes (packs/coach, `Coach::ChatsController`), for a user `AiWrites` serves and
//! `Coach.enabled_for?` lets in: `POST /coach/chats` (a chat from scratch), `POST
//! /coach/chats/:id/message`, `reject` and `accept` of a proposal, and `send_to_seera`.
//!
//! In Rails' order: `authenticate_user!`, `require_coach!` (off for the user: Rails), `set_chat`
//! (one of the user's chats; another's or none: the 404 page), then `rate_limit_per_user`
//! (`coach-message`, 20 a minute; `coach-chat`, 10) and `refuse_when_ai_busy` for a message
//! (`queue: "coach"`), then the action:
//! - `message`: `Coach.daily_cap_reached?` (60 user messages today, UTC, unless `unlimited_coach`:
//!   429 JSON), then under the
//!   chat's row lock (`with_lock`) `turn_running?` (409 JSON), the message saved (`content` checked
//!   as the model's validations do, else `head :unprocessable_entity`; encrypted as `encrypts
//!   :content` stores it), `Coach.charge!` (`charge_message`; `:blocked` is 402), then `Coach::TurnJob.perform_later(chat id, message id)`
//!   (`effects::sidekiq::Job`, queue `coach`) and `head :accepted`. Rails' worker runs the turn and
//!   broadcasts its chunks over Action Cable; `/cable` stays with Rails.
//! - `create` with `path=scratch`: the chat and its opening question (encrypted, with the two name
//!   fields) in one transaction, then the redirect to the chat.
//! - `create` with `path=import` and a PDF: see [`import`].
//! - `reject` and `accept`: under the chat's row lock, the proposal named (`params[:proposal_id]
//!   .to_s` against each `p["id"]`) removed with every equal one (`proposals - [proposal]`) and
//!   `updated_at` written; `accept` also rewrites the draft (`Coach::Draft.rewrite`, the worker's
//!   `CoachPrompts`) and broadcasts it (`Coach.broadcast`, Solid Cable) when it changed, or answers
//!   422 when the draft no longer takes it. None named: `head :not_found`.
//! - `send_to_seera`: a blank draft redirects to the chat with the `empty` alert; otherwise the
//!   chat's résumé when it is still one of the user's, else one made from the draft
//!   (`PublicApi.create_from_draft`, `coach_resume`), then the redirect to it.
//!
//! Rails keeps: a `path` the model refuses
//! (422 page), `content` that is not text (Active Record casts it, with another encoding), a JSON
//! request whose chat is missing or whose user has no coach (Rails' JSON 404), a chat whose
//! `path`, `draft` or `proposals` Rust does not read as Rails does, a draft `create_from_draft`
//! would cast otherwise, and whatever `AiWrites` and `units::writes` leave to it. With no Rails
//! (`SEERA_ORIGINAL=none`) Rust answers the refused `path` (after the rate limit, as Rails),
//! an integer `content` (`to_s`, stored with the `US-ASCII` header) or a boolean (`"t"`, `"f"`),
//! and the JSON 404s.
//!
//! A push that fails after the message is saved is Rails' 500 page (`perform_later` raises; the
//! message stays, and `turn_running?` keeps the chat busy until `TURN_TIMEOUT`, as in Rails).

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value as Json, json};

use super::charge::{self, Payer};
use super::coach_resume;
use super::{AiWrites, Busy, Refusal, Throttle};
use crate::effects::pg::timestamp;
use crate::effects::sidekiq::Job;
use crate::effects::solid_cable;
use crate::original::{self, Original};
use crate::rails_session;
use crate::rails_session::ArEncryption;
use crate::units::app_page::plain_id;
use crate::units::html::{self, Format, Visit};
use crate::units::resume_edit::Flag;
use crate::units::writes::{self, Csrf, Stamp, Write};
use crate::worker::coach::CoachPrompts;

/// Kill switch: `RUST_ANYTHING_UNIT_COACH_WRITES=original` leaves the coach's writes to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_COACH_WRITES";

/// `coach_chats_path` and the chat's member POSTs.
pub const PATHS: [&str; 2] = ["/coach/chats", "/coach/chats/{id}/{action}"];

/// The texts the actions print, checked at start for both locales.
pub(super) const TEXTS: [&str; 12] = [
    "coach.import.not_pdf",
    "coach.import.too_big",
    "coach.import.unreadable",
    "coach.import.review_seera",
    "coach.no_credits",
    "ux_credits.get_credits",
    "coach.first_question",
    "coach.first_name",
    "coach.last_name",
    "coach.error",
    "coach.send_to_seera.empty",
    "coach.daily_cap",
];

const MESSAGE_THROTTLE: Throttle = Throttle {
    controller_path: "coach/chats",
    name: "coach-message",
    to: 20,
    within: Duration::from_secs(60),
};

const CHAT_THROTTLE: Throttle = Throttle {
    controller_path: "coach/chats",
    name: "coach-chat",
    to: 10,
    within: Duration::from_secs(60),
};

/// `Coach::TurnJob.queue_name`.
const QUEUE: &str = "coach";
/// `Coach::DAILY_LIMIT`.
const DAILY_LIMIT: i64 = 60;
/// `Coach::FREE_MESSAGES`' default.
const DEFAULT_FREE_MESSAGES: i64 = 60;
/// `Coach::Chat::TURN_TIMEOUT`.
const TURN_TIMEOUT: Duration = Duration::from_secs(120);
/// `Coach::Message`'s `length: { maximum: 20_000 }` on `content`.
const MAX_CONTENT: usize = 20_000;
/// `Coach::Chat::PATHS`.
const CHAT_PATHS: [&str; 2] = ["scratch", "import"];

/// What the coach's writes load at start, besides `AiWrites`.
pub struct CoachWrites {
    ai: Arc<AiWrites>,
    coach: Flag,
    /// `Coach::FREE_MESSAGES`: `ENV.fetch("COACH_FREE_MESSAGES", 60).to_i`.
    free_messages: i64,
    encryption: ArEncryption,
    /// public/404.html, `RecordNotFound`'s page.
    not_found: html::NotFoundPages,
    /// public/422.html, `RecordInvalid`'s page (`rescue_responses`: 422).
    invalid: axum::body::Bytes,
    /// `Coach::Draft` (what `accept` rewrites with), `None` when the Ruby it follows changed:
    /// `accept` then goes to Rails.
    prompts: Option<CoachPrompts>,
    /// The coach's pages (`units::coach`), for `import_failed`'s index; `None` when that unit is
    /// off: an import that fails goes to Rails then.
    pages: Option<Arc<crate::units::coach::Coach>>,
}

impl CoachWrites {
    pub fn load(
        root: &Path,
        ai: Arc<AiWrites>,
        pages: Option<Arc<crate::units::coach::Coach>>,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, String> {
        for locale in ["ar", "en"] {
            for key in TEXTS {
                ai.site.views.text_with(
                    locale,
                    key,
                    &[
                        ("limit", DAILY_LIMIT.to_string()),
                        ("free", "60".into()),
                        ("cost", "1".into()),
                        ("title", "t".into()),
                    ],
                )?;
            }
        }
        let not_found = html::NotFoundPages::load(root)?;
        let path = root.join("public/422.html");
        let invalid = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let free_messages = match env("COACH_FREE_MESSAGES") {
            None => DEFAULT_FREE_MESSAGES,
            Some(text) => {
                super::ruby_to_i(&text).ok_or_else(|| format!("COACH_FREE_MESSAGES {text:?}"))?
            }
        };
        let prompts = CoachPrompts::load(&env)
            .map_err(|why| eprintln!("front door: {SWITCH}: accept stays with Rails: {why}"))
            .ok();
        Ok(Self {
            pages,
            prompts,
            free_messages,
            coach: Flag::load(&env, "COACH"),
            encryption: ArEncryption::from_env()?,
            not_found,
            invalid: axum::body::Bytes::from(invalid),
            ai,
        })
    }

    /// `RecordInvalid` raised in the action: ShowExceptions' public/422.html.
    fn invalid_page(&self, visit: &Visit, why: &str) -> Response {
        eprintln!("front door: {SWITCH}: {why}");
        html::public_exception(
            StatusCode::UNPROCESSABLE_ENTITY,
            &self.invalid,
            false,
            Some(visit.request_id()),
            visit.started(),
        )
    }

    /// `RecordNotFound` or `RoutingError`: public/404.html, or for a JSON request
    /// PublicExceptions' JSON (Rails keeps that one while it is behind the front door).
    fn missing(&self, visit: &Visit, no_original: bool) -> Option<Response> {
        if visit.format != Format::Json {
            return Some(self.not_found_page(visit));
        }
        no_original.then(|| {
            crate::units::not_found::json_not_found(
                false,
                Some(visit.request_id()),
                visit.started(),
            )
        })
    }

    fn not_found_page(&self, visit: &Visit) -> Response {
        html::not_found(
            self.not_found.page(visit),
            false,
            Some(visit.request_id()),
            visit.started(),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Create,
    Message,
    Accept,
    Reject,
    SendToSeera,
}

/// The action and chat id a path names; `None` for what Rails routes elsewhere.
fn route(path: &str) -> Option<(Action, Option<i64>)> {
    if path == "/coach/chats" {
        return Some((Action::Create, None));
    }
    let (id, action) = path.strip_prefix("/coach/chats/")?.split_once('/')?;
    let action = match action {
        "message" => Action::Message,
        "accept" => Action::Accept,
        "reject" => Action::Reject,
        "send_to_seera" => Action::SendToSeera,
        _ => return None,
    };
    Some((action, Some(plain_id(id)?)))
}

pub async fn serve(
    coach: Arc<CoachWrites>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let Some((action, chat)) = route(req.uri().path()) else {
        return original::fallback("ai_writes/coach", "other-route", State(original), req).await;
    };
    let headers = req.headers().clone();
    // `create` takes the import's PDF (`multipart/form-data`).
    let read = if action == Action::Create {
        writes::read_upload(req, coach.ai.site.keys(), Csrf::Always, false).await
    } else {
        writes::read(req, coach.ai.site.keys(), Csrf::Always).await
    };
    let (write, sent) = match read {
        Ok(read) => read,
        Err(why) => return (StatusCode::PAYLOAD_TOO_LARGE, why).into_response(),
    };
    if let Some(write) = write
        && let Some(response) = answer(&coach, write, action, chat, &headers).await
    {
        return response;
    }
    original::fallback(
        "ai_writes/coach",
        "declined",
        State(original),
        sent.into_request(),
    )
    .await
}

async fn answer(
    coach: &CoachWrites,
    mut write: Write,
    action: Action,
    chat: Option<i64>,
    headers: &axum::http::HeaderMap,
) -> Option<Response> {
    if write.method != Method::POST {
        return None;
    }
    let ai = &coach.ai;
    let user = ai.user(&mut write, SWITCH).await?;
    let no_original = crate::units::not_found::no_original();
    if coach.coach.off_for(&user.email)? {
        // `require_coach!`'s `RoutingError`: the 404 page, in JSON for a JSON request.
        return coach.missing(&write.visit, no_original);
    }
    let Some(chat_id) = chat else {
        if write.params.get("path") == Some(&Json::String("import".into())) {
            return import(coach, write, &user, headers).await;
        }
        return create(coach, write, user.id, headers).await;
    };
    let pool = ai.db.primary();
    let found: Option<(String, String)> = sqlx::query_as(
        "SELECT \"path\", \"draft\"::text FROM \"coach_chats\" \
         WHERE \"coach_chats\".\"user_id\" = $1 AND \"coach_chats\".\"id\" = $2 LIMIT 1",
    )
    .bind(user.id)
    .bind(chat_id)
    .fetch_optional(pool)
    .await
    .map_err(|why| eprintln!("front door: {SWITCH}: finding chat {chat_id}: {why}"))
    .ok()?;
    let Some((path, draft)) = found else {
        // `RecordNotFound`: the HTML 404 page, in JSON for a JSON request.
        return coach.missing(&write.visit, no_original);
    };
    if !CHAT_PATHS.contains(&path.as_str()) {
        return None;
    }
    match action {
        Action::Message => message(coach, write, &user.payer, chat_id, headers).await,
        Action::Accept | Action::Reject => settle(coach, write, chat_id, action).await,
        Action::SendToSeera => send_to_seera(coach, write, user.id, chat_id, &draft).await,
        Action::Create => None,
    }
}

/// `POST /coach/chats/:id/message`.
async fn message(
    coach: &CoachWrites,
    write: Write,
    payer: &Payer,
    chat_id: i64,
    headers: &axum::http::HeaderMap,
) -> Option<Response> {
    let ai = &coach.ai;
    let user_id = payer.id;
    // `params[:content]`: text, or nothing (the model refuses a blank one). Anything else Active
    // Record casts with an encoding of its own: Rails.
    // With no Rails, also an integer or a boolean, as the string type casts them (`to_s`, in
    // US-ASCII for an integer; `"t"`, `"f"`).
    let no_original = crate::units::not_found::no_original();
    let content = match write.params.get("content") {
        None | Some(Json::Null) => None,
        Some(Json::String(text)) => Some((text.clone(), None)),
        Some(Json::Number(n)) if no_original && (n.is_i64() || n.is_u64()) => {
            Some((n.to_string(), Some("US-ASCII")))
        }
        Some(Json::Bool(on)) if no_original => Some((if *on { "t" } else { "f" }.into(), None)),
        Some(_) => return None,
    };
    let trace = ai.trace(headers)?;
    let refusal = Refusal::read(&write.visit, headers, &write.base_url)?;
    let busy = ai.busy(QUEUE, SystemTime::now(), SWITCH).await?;
    let visit = match ai
        .gate(
            write.visit,
            &refusal,
            &MESSAGE_THROTTLE,
            user_id,
            &busy,
            SWITCH,
        )
        .await?
    {
        Ok(visit) => visit,
        Err(refused) => return Some(refused),
    };
    // From here Rust answers whatever happens: the counter is written.
    let pool = ai.db.primary();
    let now = SystemTime::now();
    // `Coach.daily_cap_reached?`: never with `unlimited_coach`.
    let today = if payer.unlimited_coach {
        Ok(0)
    } else {
        daily_count(pool, user_id, now).await
    };
    match today {
        Ok(count) if count >= DAILY_LIMIT => {
            let error = ai
                .site
                .views
                .text_with(
                    visit.locale,
                    "coach.daily_cap",
                    &[("limit", DAILY_LIMIT.to_string())],
                )
                .ok()?;
            return ai.json(
                visit,
                &json!({ "error": error }),
                StatusCode::TOO_MANY_REQUESTS,
            );
        }
        Ok(_) => {}
        Err(why) => return Some(server_error(ai, &visit, &why)),
    }
    let valid = content
        .as_ref()
        .filter(|(text, _)| !writes::blank(Some(text)) && text.chars().count() <= MAX_CONTENT);
    let stored = valid.map(|(text, encoding)| coach.encryption.encrypt_encoded(text, *encoding));
    let pay = Pay {
        payer,
        free_messages: coach.free_messages,
        signup_bonus: ai.signup_bonus,
    };
    let saved = match start_turn(pool, chat_id, stored.as_deref(), now, &pay).await {
        Ok(saved) => saved,
        Err(why) => return Some(server_error(ai, &visit, &why)),
    };
    let message_id = match saved {
        Turn::Busy => {
            let error = ai.site.views.text(visit.locale, "coach.error").ok()?;
            return ai.json(visit, &json!({ "error": error }), StatusCode::CONFLICT);
        }
        Turn::Invalid => return visit.head_status(&ai.site, StatusCode::UNPROCESSABLE_ENTITY),
        Turn::Blocked => {
            // `no_credits_message` and `credits_upsell`, 402.
            let locale = visit.locale;
            let error = ai
                .site
                .views
                .text_with(
                    locale,
                    "coach.no_credits",
                    &[
                        ("free", coach.free_messages.to_string()),
                        ("cost", charge::COACH_MESSAGE_COST.to_string()),
                    ],
                )
                .ok()?;
            let mut body = serde_json::Map::new();
            body.insert("error".into(), Json::String(error));
            body.extend(
                payer.upsell(|| ai.site.views.text(locale, "ux_credits.get_credits").ok())?,
            );
            return ai.json(visit, &Json::Object(body), StatusCode::PAYMENT_REQUIRED);
        }
        Turn::Started(id) => id,
    };
    let job = Job {
        class: "Coach::TurnJob",
        queue: QUEUE,
        arguments: vec![json!(chat_id), json!(message_id)],
        locale: visit.locale,
    };
    if let Err(why) = ai
        .redis
        .push(QUEUE, &job.payload(trace, SystemTime::now()))
        .await
    {
        return Some(server_error(ai, &visit, &why));
    }
    visit.head_status(&ai.site, StatusCode::ACCEPTED)
}

/// What the action's `with_lock` block did.
enum Turn {
    /// `turn_running?`: nothing saved.
    Busy,
    /// `message.save` refused the content: nothing saved.
    Invalid,
    /// The message's id.
    Started(i64),
    /// `Coach.charge!` :blocked: the transaction rolled back, nothing saved.
    Blocked,
}

/// What `Coach.charge!` reads about the user.
struct Pay<'a> {
    payer: &'a Payer,
    free_messages: i64,
    signup_bonus: i32,
}

/// `Coach.daily_count`: the user's messages in the chats created today (`Time.current.all_day`, UTC).
async fn daily_count(pool: &sqlx::PgPool, user_id: i64, now: SystemTime) -> Result<i64, String> {
    let day = &timestamp(now)[..10];
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM \"coach_messages\" INNER JOIN \"coach_chats\" ON \"coach_chats\".\"id\" = \
         \"coach_messages\".\"coach_chat_id\" WHERE \"coach_messages\".\"role\" = 'user' AND \
         \"coach_chats\".\"user_id\" = $1 AND \"coach_messages\".\"created_at\" BETWEEN $2::timestamp \
         AND $3::timestamp",
    )
    .bind(user_id)
    .bind(format!("{day} 00:00:00"))
    .bind(format!("{day} 23:59:59.999999"))
    .fetch_one(pool)
    .await
    .map_err(|e| e.to_string())
}

/// The action's `@chat.with_lock` block: the chat's row locked, `turn_running?`, then the message
/// saved (`stored` is the encrypted content, `None` when the validations refuse it).
async fn start_turn(
    pool: &sqlx::PgPool,
    chat_id: i64,
    stored: Option<&str>,
    now: SystemTime,
    pay: &Pay<'_>,
) -> Result<Turn, String> {
    let result = async {
        let mut tx = pool.begin().await?;
        sqlx::query("SELECT 1 FROM \"coach_chats\" WHERE \"coach_chats\".\"id\" = $1 LIMIT 1 FOR UPDATE")
            .bind(chat_id)
            .execute(&mut *tx)
            .await?;
        let cutoff = timestamp(now.checked_sub(TURN_TIMEOUT).unwrap_or(now));
        let last: Option<(String, bool, bool)> = sqlx::query_as(
            "SELECT \"role\", \"updated_at\" > \"created_at\", \"created_at\" > $2::timestamp \
             FROM \"coach_messages\" WHERE \"coach_messages\".\"coach_chat_id\" = $1 \
             ORDER BY \"coach_messages\".\"id\" DESC LIMIT 1",
        )
        .bind(chat_id)
        .bind(&cutoff)
        .fetch_optional(&mut *tx)
        .await?;
        let running = last.is_some_and(|(role, ended, recent)| role == "user" && !ended && recent);
        let turn = if running {
            Turn::Busy
        } else if let Some(stored) = stored {
            let created = timestamp(now);
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO \"coach_messages\" (\"coach_chat_id\", \"role\", \"content\", \
                 \"created_at\", \"updated_at\", \"fields\") VALUES ($1, 'user', $2, $3::timestamp, \
                 $3::timestamp, '[]') RETURNING \"id\"",
            )
            .bind(chat_id)
            .bind(stored)
            .bind(&created)
            .fetch_one(&mut *tx)
            .await?;
            if charge_message(&mut tx, id, pay).await? {
                Turn::Started(id)
            } else {
                // `raise ActiveRecord::Rollback`: the message is not kept.
                tx.rollback().await?;
                return Ok(Turn::Blocked);
            }
        } else {
            Turn::Invalid
        };
        tx.commit().await?;
        Ok::<_, sqlx::Error>(turn)
    }
    .await;
    result.map_err(|e| e.to_string())
}

/// `Coach.charge!(user, message)` inside the chat's lock, after the message is saved (so it counts
/// itself): free with `unlimited_coach`, with billing off, or within the first `FREE_MESSAGES`
/// of the user's messages; else `Credits.spend!` of `UsageGate.cost(:coach_message)` under
/// `coach_message:<message id>` (reason `coach_message`, no metadata). Whether the turn may start
/// (`false` is `:blocked`).
async fn charge_message(
    tx: &mut sqlx::PgConnection,
    message_id: i64,
    pay: &Pay<'_>,
) -> Result<bool, sqlx::Error> {
    let payer = pay.payer;
    if payer.unlimited_coach || !payer.billing {
        return Ok(true);
    }
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM \"coach_messages\" INNER JOIN \"coach_chats\" ON \"coach_chats\".\"id\" = \
         \"coach_messages\".\"coach_chat_id\" WHERE \"coach_messages\".\"role\" = 'user' AND \
         \"coach_chats\".\"user_id\" = $1",
    )
    .bind(payer.id)
    .fetch_one(&mut *tx)
    .await?;
    if count <= pay.free_messages {
        return Ok(true);
    }
    let spent = charge::spend(
        tx,
        payer.id,
        charge::COACH_MESSAGE_COST,
        "coach_message",
        &format!("coach_message:{message_id}"),
        "{}",
        pay.signup_bonus,
    )
    .await?;
    Ok(spent.is_some())
}

/// What `start_import` starts from, read before the rate limit (nothing is written).
enum Source {
    /// `pdf_error` or the parse's rescue: the alert's key.
    Refused(&'static str),
    /// The PDF's `parse[:text].first(20_000)`, with an empty draft.
    Pdf(String),
    /// One of the user's résumés: `Draft.clean(PublicApi.read(...))` and the `review_seera` text.
    Resume(Json, String),
    /// `resume_id` names none of the user's résumés: `RecordNotFound`.
    NotFound,
}

/// `POST /coach/chats` with `path=import` and a PDF (`start_import`): the rate limit and the
/// coach queue's breaker, `Coach.daily_cap_reached?`, `pdf_error`, the PDF's text
/// (`CvPdfImportService`, `pdf_reader::import_text`), then in one transaction the chat (`path:
/// "import"`, an empty draft) and the text as the user's first message, `Coach.charge!`
/// (`:blocked` rolls both back), then `Coach::TurnJob` and the redirect to the chat. A refusal
/// is `import_failed`: the index page with the alert (`units::coach`). With a `resume_id`, the
/// user's résumé (`coach_resume::read`, `Draft.clean`) is the draft and `review_seera` the message;
/// another's or none is the 404 page.
async fn import(
    coach: &CoachWrites,
    write: Write,
    user: &super::Member,
    headers: &axum::http::HeaderMap,
) -> Option<Response> {
    let ai = &coach.ai;
    let pages = coach.pages.as_ref()?;
    // `params[:resume_id].present?`.
    let resume_id = match write.params.get("resume_id") {
        None | Some(Json::Null) => None,
        Some(Json::String(text)) if writes::blank(Some(text)) => None,
        Some(Json::String(text)) => Some(text.clone()),
        Some(_) => return None,
    };
    let source = match resume_id {
        // `r["id"].to_s == params[:resume_id].to_s`: the id as Ruby prints it.
        Some(text) => match plain_id(&text) {
            None => Source::NotFound,
            Some(id) => match coach_resume::read(ai.db.primary(), user.id, id).await {
                Err(why) => {
                    eprintln!("front door: {SWITCH}: reading résumé {id}: {why}");
                    return None;
                }
                Ok(None) => Source::NotFound,
                Ok(Some(Err(()))) => return None,
                Ok(Some(Ok((title, raw)))) => {
                    let draft = coach.prompts.as_ref()?.clean(&raw);
                    let text = ai
                        .site
                        .views
                        .text_with(
                            write.visit.locale,
                            "coach.import.review_seera",
                            &[("title", title.unwrap_or_default())],
                        )
                        .ok()?;
                    Source::Resume(draft, text)
                }
            },
        },
        None => match super::uploads::pdf_file(&write) {
            Some(file) if file.content_type.as_deref() == Some("application/pdf") => {
                if file.data.len() > super::uploads::MAX_PDF {
                    Source::Refused("coach.import.too_big")
                } else {
                    match crate::pdf_reader::import_text(&file.data).ok()? {
                        None => Source::Refused("coach.import.unreadable"),
                        Some(parsed) => {
                            Source::Pdf(parsed.text.chars().take(MAX_CONTENT).collect())
                        }
                    }
                }
            }
            // A file of another type, a field of that name, or none.
            _ => Source::Refused("coach.import.not_pdf"),
        },
    };
    let trace = ai.trace(headers)?;
    let refusal = Refusal::read(&write.visit, headers, &write.base_url)?;
    let busy = ai.busy(QUEUE, SystemTime::now(), SWITCH).await?;
    let warden = write.user.clone();
    let base_url = write.base_url.clone();
    let chat_base = write.base_url.clone();
    let visit = match ai
        .gate(
            write.visit,
            &refusal,
            &CHAT_THROTTLE,
            user.id,
            &busy,
            SWITCH,
        )
        .await?
    {
        Ok(visit) => visit,
        Err(refused) => return Some(refused),
    };
    // From here Rust answers whatever happens: the counter is written.
    let views = &ai.site.views;
    let locale = visit.locale;
    let pool = ai.db.primary();
    let now = SystemTime::now();
    let today = if user.payer.unlimited_coach {
        Ok(0)
    } else {
        daily_count(pool, user.id, now).await
    };
    let failed = |visit: Visit, alert: String, status: StatusCode| async move {
        pages
            .import_failed(visit, &warden, alert, status, base_url)
            .await
    };
    match today {
        Ok(count) if count >= DAILY_LIMIT => {
            let alert = views
                .text_with(
                    locale,
                    "coach.daily_cap",
                    &[("limit", DAILY_LIMIT.to_string())],
                )
                .ok()?;
            return failed(visit, alert, StatusCode::TOO_MANY_REQUESTS).await;
        }
        Ok(_) => {}
        Err(why) => return Some(server_error(ai, &visit, &why)),
    }
    let (draft, text) = match source {
        Source::Refused(key) => {
            let alert = views.text(locale, key).ok()?;
            return failed(visit, alert, StatusCode::UNPROCESSABLE_ENTITY).await;
        }
        Source::NotFound => return Some(coach.not_found_page(&visit)),
        Source::Pdf(text) => (Json::Object(serde_json::Map::new()), text),
        Source::Resume(draft, text) => (draft, text),
    };
    // `messages.create!`: a blank content raises `RecordInvalid`.
    if writes::blank(Some(&text)) {
        return Some(coach.invalid_page(&visit, "the PDF's text is blank (RecordInvalid)"));
    }
    let stored = coach.encryption.encrypt(&text);
    let pay = Pay {
        payer: &user.payer,
        free_messages: coach.free_messages,
        signup_bonus: ai.signup_bonus,
    };
    let started = async {
        let created = timestamp(SystemTime::now());
        let mut tx = pool.begin().await?;
        let chat_id: i64 = sqlx::query_scalar(
            "INSERT INTO \"coach_chats\" (\"user_id\", \"path\", \"draft\", \"created_at\", \
             \"updated_at\", \"proposals\", \"resume_id\") VALUES ($1, 'import', $3::jsonb, \
             $2::timestamp, $2::timestamp, '[]', NULL) RETURNING \"id\"",
        )
        .bind(user.id)
        .bind(&created)
        .bind(rails_session::as_json_encode(&draft))
        .fetch_one(&mut *tx)
        .await?;
        let message_id: i64 = sqlx::query_scalar(
            "INSERT INTO \"coach_messages\" (\"coach_chat_id\", \"role\", \"content\", \
             \"created_at\", \"updated_at\", \"fields\") VALUES ($1, 'user', $2, $3::timestamp, \
             $3::timestamp, '[]') RETURNING \"id\"",
        )
        .bind(chat_id)
        .bind(&stored)
        .bind(timestamp(SystemTime::now()))
        .fetch_one(&mut *tx)
        .await?;
        if !charge_message(&mut tx, message_id, &pay).await? {
            tx.rollback().await?;
            return Ok(None);
        }
        tx.commit().await?;
        Ok::<_, sqlx::Error>(Some((chat_id, message_id)))
    }
    .await;
    let (chat_id, message_id) = match started {
        Ok(Some(ids)) => ids,
        Ok(None) => {
            let alert = views
                .text_with(
                    locale,
                    "coach.no_credits",
                    &[
                        ("free", coach.free_messages.to_string()),
                        ("cost", charge::COACH_MESSAGE_COST.to_string()),
                    ],
                )
                .ok()?;
            return failed(visit, alert, StatusCode::PAYMENT_REQUIRED).await;
        }
        Err(why) => return Some(server_error(ai, &visit, &why.to_string())),
    };
    let job = Job {
        class: "Coach::TurnJob",
        queue: QUEUE,
        arguments: vec![json!(chat_id), json!(message_id)],
        locale,
    };
    if let Err(why) = ai
        .redis
        .push(QUEUE, &job.payload(trace, SystemTime::now()))
        .await
    {
        return Some(server_error(ai, &visit, &why));
    }
    let location = format!("{chat_base}/coach/chats/{chat_id}");
    visit.redirect(&ai.site, &location)
}

/// `POST /coach/chats` with `path=scratch`: the chat and its opening question, then its page.
async fn create(
    coach: &CoachWrites,
    write: Write,
    user_id: i64,
    headers: &axum::http::HeaderMap,
) -> Option<Response> {
    let ai = &coach.ai;
    // A `path` the model refuses (none, or text not in `PATHS`): `create!` raises
    // `RecordInvalid` after the rate limit, public/422.html. Rust answers it with no Rails.
    let invalid = match write.params.get("path") {
        Some(Json::String(path)) if path == "scratch" => false,
        None | Some(Json::Null | Json::String(_)) if crate::units::not_found::no_original() => true,
        _ => return None,
    };
    let refusal = Refusal::read(&write.visit, headers, &write.base_url)?;
    let views = &ai.site.views;
    let locale = write.visit.locale;
    let question = views.text(locale, "coach.first_question").ok()?;
    let fields = json!([
        { "label": views.text(locale, "coach.first_name").ok()?, "type": "text" },
        { "label": views.text(locale, "coach.last_name").ok()?, "type": "text" },
    ]);
    let visit = match ai
        .gate(
            write.visit,
            &refusal,
            &CHAT_THROTTLE,
            user_id,
            &Busy::unread(),
            SWITCH,
        )
        .await?
    {
        Ok(visit) => visit,
        Err(refused) => return Some(refused),
    };
    if invalid {
        return Some(coach.invalid_page(
            &visit,
            "Validation failed: Path is not included in the list",
        ));
    }
    let stored = coach.encryption.encrypt(&question);
    let created = async {
        let now = timestamp(SystemTime::now());
        let mut tx = ai.db.primary().begin().await?;
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO \"coach_chats\" (\"user_id\", \"path\", \"draft\", \"created_at\", \
             \"updated_at\", \"proposals\", \"resume_id\") VALUES ($1, 'scratch', '{}', \
             $2::timestamp, $2::timestamp, '[]', NULL) RETURNING \"id\"",
        )
        .bind(user_id)
        .bind(&now)
        .fetch_one(&mut *tx)
        .await?;
        let now = timestamp(SystemTime::now());
        sqlx::query(
            "INSERT INTO \"coach_messages\" (\"coach_chat_id\", \"role\", \"content\", \
             \"created_at\", \"updated_at\", \"fields\") VALUES ($1, 'assistant', $2, $3::timestamp, \
             $3::timestamp, $4::jsonb)",
        )
        .bind(id)
        .bind(&stored)
        .bind(&now)
        .bind(fields.to_string())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok::<_, sqlx::Error>(id)
    }
    .await;
    match created {
        Ok(id) => {
            let location = format!("{}/coach/chats/{id}", write.base_url);
            visit.redirect(&ai.site, &location)
        }
        Err(why) => Some(server_error(ai, &visit, &why.to_string())),
    }
}

/// `accept` and `reject`'s `settle_proposal`: the proposal named, under the chat's row lock.
/// `reject` drops it; `accept` rewrites the draft with it (`Coach::Draft.rewrite`) and drops it,
/// or, when the draft no longer takes it (`Draft::Invalid`), only drops it (422). A draft that
/// changed is broadcast to the chat (`Coach.broadcast`, `type: "draft"`) after the commit.
async fn settle(
    coach: &CoachWrites,
    write: Write,
    chat_id: i64,
    action: Action,
) -> Option<Response> {
    let ai = &coach.ai;
    let id = proposal_param(write.params.get("proposal_id"))?;
    let pool = ai.db.primary();
    let mut tx = pool
        .begin()
        .await
        .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
        .ok()?;
    let (proposals, draft): (String, String) = sqlx::query_as(
        "SELECT \"proposals\"::text, \"draft\"::text FROM \"coach_chats\" \
         WHERE \"coach_chats\".\"id\" = $1 LIMIT 1 FOR UPDATE",
    )
    .bind(chat_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|why| eprintln!("front door: {SWITCH}: locking chat {chat_id}: {why}"))
    .ok()?;
    let (proposal, remaining) = match without(&proposals, &id)? {
        None => {
            tx.commit()
                .await
                .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
                .ok()?;
            return write.visit.head_status(&ai.site, StatusCode::NOT_FOUND);
        }
        Some(found) => found,
    };
    // `accept`: the new draft (`Ok`), or `Draft::Invalid` (`Err`).
    let (rewritten, old) = if action == Action::Accept {
        let prompts = coach.prompts.as_ref()?;
        let old = crate::units::json_api::plain(serde_json::from_str::<Json>(&draft).ok()?).ok()?;
        if !old.is_object() {
            return None;
        }
        let index = proposal.get("index").and_then(Json::as_i64);
        let section = proposal.get("section").unwrap_or(&Json::Null);
        let after = proposal.get("after").unwrap_or(&Json::Null);
        let rewritten = prompts.rewrite_draft(&old, section, index, after).ok()?;
        (Some(rewritten.map_err(|_| ())), Some(old))
    } else {
        (None, None)
    };
    let now = timestamp(SystemTime::now());
    let remaining = rails_session::as_json_encode(&Json::Array(remaining));
    let updated = match &rewritten {
        Some(Ok(new)) => {
            sqlx::query(
                "UPDATE \"coach_chats\" SET \"draft\" = $1::jsonb, \"proposals\" = $2::jsonb, \
                 \"updated_at\" = $3::timestamp WHERE \"coach_chats\".\"id\" = $4",
            )
            .bind(rails_session::as_json_encode(new))
            .bind(&remaining)
            .bind(&now)
            .bind(chat_id)
            .execute(&mut *tx)
            .await
        }
        _ => sqlx::query(
            "UPDATE \"coach_chats\" SET \"proposals\" = $1::jsonb, \"updated_at\" = $2::timestamp \
                 WHERE \"coach_chats\".\"id\" = $3",
        )
        .bind(&remaining)
        .bind(&now)
        .bind(chat_id)
        .execute(&mut *tx)
        .await,
    };
    let committed = match updated {
        Ok(_) => tx.commit().await,
        Err(why) => Err(why),
    };
    if let Err(why) = committed {
        return Some(server_error(ai, &write.visit, &why.to_string()));
    }
    match (rewritten, old) {
        (Some(Err(())), _) => write
            .visit
            .head_status(&ai.site, StatusCode::UNPROCESSABLE_ENTITY),
        // `saved_change_to_draft?`: Hash equality, whatever the keys' order.
        (Some(Ok(new)), Some(old)) if new != old => {
            let payload = json!({ "type": "draft", "draft": new });
            let sent = solid_cable::broadcast(
                ai.db.cable(),
                &format!("coach:{chat_id}"),
                &rails_session::as_json_encode(&payload),
            )
            .await;
            match sent {
                Ok(()) => write.visit.head_status(&ai.site, StatusCode::OK),
                Err(why) => Some(server_error(ai, &write.visit, &why.to_string())),
            }
        }
        _ => write.visit.head_status(&ai.site, StatusCode::OK),
    }
}

/// `params[:proposal_id].to_s` for what Rust prints as Ruby does: text, an integer, nothing.
fn proposal_param(value: Option<&Json>) -> Option<String> {
    match value {
        None | Some(Json::Null) => Some(String::new()),
        Some(Json::String(text)) => Some(text.clone()),
        Some(Json::Number(n)) if n.is_i64() || n.is_u64() => Some(n.to_string()),
        Some(Json::Bool(b)) => Some(b.to_string()),
        Some(_) => None,
    }
}

/// `@chat.proposals.find { |p| p["id"] == id }`, then `proposals - [proposal]`: `Some(None)` when
/// none is named, `Some(Some((proposal, remaining)))` otherwise; `None` (Rails) when the column is not a list
/// of objects without floats (Ruby would index or compare them otherwise).
fn without(proposals: &str, id: &str) -> Option<Option<(Json, Vec<Json>)>> {
    let parsed: Json = serde_json::from_str(proposals).ok()?;
    let Json::Array(list) =
        crate::units::resumes::attribute(crate::units::resumes::Kind::Json, parsed).ok()?
    else {
        return None;
    };
    if !list.iter().all(Json::is_object) {
        return None;
    }
    let Some(found) = list
        .iter()
        .find(|p| p.get("id") == Some(&Json::String(id.to_string())))
        .cloned()
    else {
        return Some(None);
    };
    let remaining = list.into_iter().filter(|p| *p != found).collect();
    Some(Some((found, remaining)))
}

/// `send_to_seera`: a blank draft redirects to the chat with the `empty` alert; otherwise, under
/// the chat's row lock, the chat's résumé when it is still one of the user's, else a new one made
/// from the draft (`PublicApi.create_from_draft`, `ai_writes::coach_resume`) and kept on the chat;
/// then the redirect to it. A draft the model's validations refuse is Rails' 422 page
/// (`RecordInvalid`; the transaction rolled back).
async fn send_to_seera(
    coach: &CoachWrites,
    mut write: Write,
    user_id: i64,
    chat_id: i64,
    draft: &str,
) -> Option<Response> {
    let ai = &coach.ai;
    let chat_url = format!("{}/coach/chats/{chat_id}", write.base_url);
    let fields = match serde_json::from_str::<Json>(draft).ok()? {
        Json::Object(fields) if fields.is_empty() => {
            let alert = ai
                .site
                .views
                .text(write.visit.locale, "coach.send_to_seera.empty")
                .ok()?;
            write.visit.set_flash("alert", alert);
            return write.visit.redirect(&ai.site, &chat_url);
        }
        Json::Object(fields) => fields,
        _ => return None,
    };
    let pool = ai.db.primary();
    let outcome = async {
        let mut tx = pool.begin().await?;
        // `@chat.with_lock`: the row locked and read again.
        let resume_id: Option<i64> = sqlx::query_scalar(
            "SELECT \"resume_id\" FROM \"coach_chats\" WHERE \"coach_chats\".\"id\" = $1 \
             LIMIT 1 FOR UPDATE",
        )
        .bind(chat_id)
        .fetch_one(&mut *tx)
        .await?;
        // `PublicApi.list(current_user).any? { |r| r["id"] == @chat.resume_id }`.
        let mine = match resume_id {
            Some(resume_id) => sqlx::query_scalar::<_, i64>(
                "SELECT \"resumes\".\"id\" FROM \"resumes\" WHERE \"resumes\".\"user_id\" = $1 \
                 AND \"resumes\".\"id\" = $2 LIMIT 1",
            )
            .bind(user_id)
            .bind(resume_id)
            .fetch_optional(&mut *tx)
            .await?
            .is_some(),
            None => false,
        };
        if mine {
            tx.commit().await?;
            return Ok(coach_resume::Made::Resume(resume_id.unwrap_or_default()));
        }
        let now = Stamp::now();
        let made = coach_resume::create(&mut tx, user_id, &fields, now).await?;
        let coach_resume::Made::Resume(id) = made else {
            tx.rollback().await?;
            return Ok(made);
        };
        sqlx::query(
            "UPDATE \"coach_chats\" SET \"resume_id\" = $2, \"updated_at\" = $3::timestamp \
             WHERE \"coach_chats\".\"id\" = $1",
        )
        .bind(chat_id)
        .bind(id)
        .bind(now.column())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok::<_, sqlx::Error>(made)
    }
    .await;
    match outcome {
        Ok(coach_resume::Made::Resume(id)) => {
            let location = format!("{}/resumes/{id}", write.base_url);
            write.visit.redirect(&ai.site, &location)
        }
        Ok(coach_resume::Made::Invalid) => Some(coach.invalid_page(
            &write.visit,
            &format!("chat {chat_id}: the draft's résumé is invalid (RecordInvalid)"),
        )),
        Ok(coach_resume::Made::Rails) => None,
        Err(why) => Some(server_error(ai, &write.visit, &why.to_string())),
    }
}

/// An exception after the first write: Rails' 500 page.
fn server_error(ai: &AiWrites, visit: &Visit, why: &str) -> Response {
    eprintln!("front door: {SWITCH}: {why}");
    html::public_exception(
        StatusCode::INTERNAL_SERVER_ERROR,
        &ai.error_page,
        false,
        Some(visit.request_id()),
        visit.started(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes() {
        assert_eq!(route("/coach/chats"), Some((Action::Create, None)));
        assert_eq!(
            route("/coach/chats/12/message"),
            Some((Action::Message, Some(12)))
        );
        assert_eq!(
            route("/coach/chats/12/send_to_seera"),
            Some((Action::SendToSeera, Some(12)))
        );
        assert_eq!(route("/coach/chats/012/reject"), None);
        assert_eq!(route("/coach/chats/12/other"), None);
    }

    #[test]
    fn proposal_ids_as_ruby_prints_them() {
        assert_eq!(proposal_param(None), Some(String::new()));
        assert_eq!(proposal_param(Some(&json!("p1"))), Some("p1".into()));
        assert_eq!(proposal_param(Some(&json!(7))), Some("7".into()));
        assert_eq!(proposal_param(Some(&json!([1]))), None);
    }

    #[test]
    fn removes_every_equal_proposal() {
        let list = r#"[{"id": "p1", "a": 1}, {"id": "p2"}, {"a": 1, "id": "p1"}]"#;
        assert_eq!(
            without(list, "p1"),
            Some(Some((
                json!({"id": "p1", "a": 1}),
                vec![json!({ "id": "p2" })]
            )))
        );
        assert_eq!(without(list, "p9"), Some(None));
        // Ruby compares `7 == "7"` as false: an integer id is never named.
        assert_eq!(without(r#"[{"id": 7}]"#, "7"), Some(None));
        assert_eq!(
            without(
                r#"[{"id": "p1", "x": 123456789012345678901234567890}]"#,
                "p1"
            ),
            None
        );
        assert_eq!(without(r#"["p1"]"#, "p1"), None);
        assert_eq!(without(r#"{}"#, "p1"), None);
    }
}
