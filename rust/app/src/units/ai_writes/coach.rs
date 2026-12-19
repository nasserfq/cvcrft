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
//!   :content` stores it), `Coach.charge!` (`:free`: billing is off for every user Rust serves and
//!   no coupon gives `unlimited_coach`), then `Coach::TurnJob.perform_later(chat id, message id)`
//!   (`effects::sidekiq::Job`, queue `coach`) and `head :accepted`. Rails' worker runs the turn and
//!   broadcasts its chunks over Action Cable; `/cable` stays with Rails.
//! - `create` with `path=scratch`: the chat and its opening question (encrypted, with the two name
//!   fields) in one transaction, then the redirect to the chat.
//! - `reject`: under the chat's row lock, the proposal named (`params[:proposal_id].to_s` against
//!   each `p["id"]`) removed with every equal one (`proposals - [proposal]`) and `updated_at`
//!   written; the draft does not change, so nothing is broadcast; `head :ok`. None named:
//!   `head :not_found`, for `accept` too.
//! - `send_to_seera`: a blank draft redirects to the chat with the `empty` alert; a chat whose
//!   `resume_id` is still one of the user's résumés redirects to it (no write).
//!
//! Rails keeps: an import (`path=import` parses a PDF), a `path` the model refuses (422 page), an
//! `accept` that finds its proposal (`Coach::Draft.rewrite` and the Action Cable broadcast of the
//! new draft), a `send_to_seera` that makes the résumé (`PublicApi.create_from_draft`), `content`
//! that is not text (Active Record casts it, with another encoding), a JSON request whose chat is
//! missing (Rails' JSON 404), a chat whose `path` or `proposals` Rust does not read as Rails does,
//! and whatever `AiWrites` and `units::writes` leave to it.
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
use super::{AiWrites, Busy, Refusal, Throttle};
use crate::effects::pg::timestamp;
use crate::effects::sidekiq::Job;
use crate::original::{self, Original};
use crate::rails_session::ArEncryption;
use crate::units::app_page::plain_id;
use crate::units::html::{self, Format, Visit};
use crate::units::resume_edit::Flag;
use crate::units::writes::{self, Csrf, Write};

/// Kill switch: `RUST_ANYTHING_UNIT_COACH_WRITES=original` leaves the coach's writes to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_COACH_WRITES";

/// `coach_chats_path` and the chat's member POSTs.
pub const PATHS: [&str; 2] = ["/coach/chats", "/coach/chats/{id}/{action}"];

/// The texts the actions print, checked at start for both locales.
pub(super) const TEXTS: [&str; 8] = [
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
}

impl CoachWrites {
    pub fn load(
        root: &Path,
        ai: Arc<AiWrites>,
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
                    ],
                )?;
            }
        }
        let not_found = html::NotFoundPages::load(root)?;
        let free_messages = match env("COACH_FREE_MESSAGES") {
            None => DEFAULT_FREE_MESSAGES,
            Some(text) => {
                super::ruby_to_i(&text).ok_or_else(|| format!("COACH_FREE_MESSAGES {text:?}"))?
            }
        };
        Ok(Self {
            free_messages,
            coach: Flag::load(&env, "COACH"),
            encryption: ArEncryption::from_env()?,
            not_found,
            ai,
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
    let (write, sent) = match writes::read(req, coach.ai.site.keys(), Csrf::Always).await {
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
    if coach.coach.off_for(&user.email)? {
        return None;
    }
    let Some(chat_id) = chat else {
        return create(coach, write, user.id, headers).await;
    };
    let pool = ai.db.primary();
    let found: Option<(String, String, String, Option<i64>)> = sqlx::query_as(
        "SELECT \"path\", \"draft\"::text, \"proposals\"::text, \"resume_id\" FROM \"coach_chats\" \
         WHERE \"coach_chats\".\"user_id\" = $1 AND \"coach_chats\".\"id\" = $2 LIMIT 1",
    )
    .bind(user.id)
    .bind(chat_id)
    .fetch_optional(pool)
    .await
    .map_err(|why| eprintln!("front door: {SWITCH}: finding chat {chat_id}: {why}"))
    .ok()?;
    let Some((path, draft, _, resume_id)) = found else {
        // `RecordNotFound`: the HTML 404 page, unless the request asked for JSON.
        if write.visit.format == Format::Json {
            return None;
        }
        return Some(coach.not_found_page(&write.visit));
    };
    if !CHAT_PATHS.contains(&path.as_str()) {
        return None;
    }
    match action {
        Action::Message => message(coach, write, &user.payer, chat_id, headers).await,
        Action::Accept | Action::Reject => settle(coach, write, chat_id, action).await,
        Action::SendToSeera => {
            send_to_seera(coach, write, user.id, chat_id, &draft, resume_id).await
        }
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
    let content = match write.params.get("content") {
        None | Some(Json::Null) => None,
        Some(Json::String(text)) => Some(text.clone()),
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
        .as_deref()
        .filter(|text| !writes::blank(Some(text)) && text.chars().count() <= MAX_CONTENT);
    let stored = valid.map(|text| coach.encryption.encrypt(text));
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

/// `POST /coach/chats` with `path=scratch`: the chat and its opening question, then its page.
async fn create(
    coach: &CoachWrites,
    write: Write,
    user_id: i64,
    headers: &axum::http::HeaderMap,
) -> Option<Response> {
    let ai = &coach.ai;
    if write.params.get("path") != Some(&Json::String("scratch".into())) {
        return None;
    }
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

/// `accept` and `reject`'s `settle_proposal`, as far as Rust takes it: the proposal named, under the
/// chat's row lock. `reject` drops it; `accept` of one that exists goes to Rails (before any write).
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
    let proposals: String = sqlx::query_scalar(
        "SELECT \"proposals\"::text FROM \"coach_chats\" WHERE \"coach_chats\".\"id\" = $1 LIMIT 1 \
         FOR UPDATE",
    )
    .bind(chat_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|why| eprintln!("front door: {SWITCH}: locking chat {chat_id}: {why}"))
    .ok()?;
    let remaining = match without(&proposals, &id)? {
        None => {
            tx.commit()
                .await
                .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
                .ok()?;
            return write.visit.head_status(&ai.site, StatusCode::NOT_FOUND);
        }
        Some(_) if action == Action::Accept => return None,
        Some(remaining) => remaining,
    };
    let updated = sqlx::query(
        "UPDATE \"coach_chats\" SET \"proposals\" = $1::jsonb, \"updated_at\" = $2::timestamp \
         WHERE \"coach_chats\".\"id\" = $3",
    )
    .bind(Json::Array(remaining).to_string())
    .bind(timestamp(SystemTime::now()))
    .bind(chat_id)
    .execute(&mut *tx)
    .await;
    let committed = match updated {
        Ok(_) => tx.commit().await,
        Err(why) => Err(why),
    };
    match committed {
        Ok(()) => write.visit.head_status(&ai.site, StatusCode::OK),
        Err(why) => Some(server_error(ai, &write.visit, &why.to_string())),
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
/// none is named, `Some(Some(remaining))` otherwise; `None` (Rails) when the column is not a list
/// of objects without floats (Ruby would index or compare them otherwise).
fn without(proposals: &str, id: &str) -> Option<Option<Vec<Json>>> {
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
    Some(Some(list.into_iter().filter(|p| *p != found).collect()))
}

/// `send_to_seera` where no résumé is made: a blank draft, or the chat's résumé still the user's.
async fn send_to_seera(
    coach: &CoachWrites,
    mut write: Write,
    user_id: i64,
    chat_id: i64,
    draft: &str,
    resume_id: Option<i64>,
) -> Option<Response> {
    let ai = &coach.ai;
    let chat_url = format!("{}/coach/chats/{chat_id}", write.base_url);
    match serde_json::from_str::<Json>(draft).ok()? {
        Json::Object(fields) if fields.is_empty() => {
            let alert = ai
                .site
                .views
                .text(write.visit.locale, "coach.send_to_seera.empty")
                .ok()?;
            write.visit.set_flash("alert", alert);
            return write.visit.redirect(&ai.site, &chat_url);
        }
        Json::Object(_) => {}
        _ => return None,
    }
    let resume_id = resume_id?;
    // `with_lock`, then `PublicApi.list(current_user).any?`: the user's résumé, or Rails makes one.
    let pool = ai.db.primary();
    let mine = async {
        let mut tx = pool.begin().await?;
        sqlx::query(
            "SELECT 1 FROM \"coach_chats\" WHERE \"coach_chats\".\"id\" = $1 LIMIT 1 FOR UPDATE",
        )
        .bind(chat_id)
        .execute(&mut *tx)
        .await?;
        let mine: Option<i64> = sqlx::query_scalar(
            "SELECT \"resumes\".\"id\" FROM \"resumes\" WHERE \"resumes\".\"user_id\" = $1 AND \
             \"resumes\".\"id\" = $2 LIMIT 1",
        )
        .bind(user_id)
        .bind(resume_id)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok::<_, sqlx::Error>(mine.is_some())
    }
    .await
    .map_err(|why| eprintln!("front door: {SWITCH}: chat {chat_id}: {why}"))
    .ok()?;
    if !mine {
        return None;
    }
    let location = format!("{}/resumes/{resume_id}", write.base_url);
    write.visit.redirect(&ai.site, &location)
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
        assert_eq!(without(list, "p1"), Some(Some(vec![json!({ "id": "p2" })])));
        assert_eq!(without(list, "p9"), Some(None));
        // Ruby compares `7 == "7"` as false: an integer id is never named.
        assert_eq!(without(r#"[{"id": 7}]"#, "7"), Some(None));
        assert_eq!(without(r#"[{"id": "p1", "x": 0.5}]"#, "p1"), None);
        assert_eq!(without(r#"["p1"]"#, "p1"), None);
        assert_eq!(without(r#"{}"#, "p1"), None);
    }
}
