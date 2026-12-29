//! `Coach::TurnJob#perform(chat_id, message_id)` (packs/coach/app/jobs/coach/turn_job.rb), as
//! Rails runs it with RubyLLM 2.1.1 on Bedrock and Action Cable on Solid Cable:
//!
//! - The chat by id (gone: logged, nothing else). An `import` chat with a blank draft first gets
//!   `Coach::Extract` (one Converse request to `COACH_FAST_MODEL` with the draft's JSON schema,
//!   through `AiCircuit.call`), `Coach::Draft.clean` of the reply, the draft saved and broadcast.
//! - `Coach::Agent#reply` through `AiCircuit.call`: the chat's messages (the leading assistant
//!   ones dropped, the last one the user's with `<current_draft>` appended), the instructions for
//!   the chat's path, the five tools and RubyLLM's prompt-cache point, streamed from
//!   `COACH_MODEL` (ConverseStream); every tool call run as the tool's `execute` runs it, and the
//!   model asked again with the results until it answers without one.
//! - The tools: `save_section` (`Draft.merge` under the chat's row lock, the draft broadcast),
//!   `propose_rewrite` (`Draft.rewrite` checked under the lock, the proposal appended and
//!   broadcast), `next_step` and `review_cv` (`Coach::Judge`: TypeSafe's Jev when `JEV_API_KEY`
//!   is set, `COACH_FAST_MODEL` with the judgment schema otherwise or when Jev fails), and
//!   `ask_fields` (the input boxes kept for the reply). RubyLLM's argument checks and its
//!   results: a string as it is, a hash as ActiveSupport's JSON.
//! - Streaming: every non-blank text delta appended, and a `chunk` broadcast with the whole text
//!   so far when `FLUSH_EVERY` (0.15 s) has passed since the last; one more after the reply.
//! - The reply saved (`content` encrypted as `encrypts` does, the boxes in `fields`) and `done`
//!   broadcast. On any error before that: the turn's user message touched (`end_turn!`), its
//!   charge refunded (`Coach.refund!`), `error` broadcast; never re-raised.
//!
//! Broadcasts are rows in Solid Cable's `solid_cable_messages` (`effects::solid_cable`), which
//! Rails' Action Cable (or the front door's `/cable`) delivers. What Rust copies from the Ruby
//! files (instructions, tool specs, schemas, Jev questions) is in `coach/prompts.json`, written
//! from the Ruby files when they were ported; the JSON is the source of truth now.

use std::time::{Instant, SystemTime};

use serde_json::{Map, Value, json};
use sqlx::Row;

use super::bedrock::{OPEN_ERROR, Streamed, StreamedToolCall, ToolInput};
use super::jobs::Jobs;
use super::{Failure, Outcome};
use crate::effects::as_json::{encode as active_support_json, ruby_float};
use crate::effects::pg::timestamp;
use crate::effects::solid_cable;

/// `Coach::TurnJob::FLUSH_EVERY`, seconds.
const FLUSH_EVERY: f64 = 0.15;
/// `Coach::Message`'s `length: { maximum: 20_000 }`.
const MAX_CONTENT: usize = 20_000;
/// The tools in `Coach::Agent::TOOLS` order (the names `tools.keys.to_json` lists).
const TOOLS: &[&str] = &[
    "save_section",
    "propose_rewrite",
    "next_step",
    "review_cv",
    "ask_fields",
];

/// What the job copies from the Ruby files, and the models it asks.
#[derive(Debug)]
pub struct CoachPrompts {
    instructions: Map<String, Value>,
    tool_config: Value,
    extract_instructions: String,
    extract_schema: Value,
    max_text_chars: usize,
    judge_instructions: String,
    judge_schema: Value,
    judge_questions: Value,
    sections: Vec<String>,
    header: Vec<String>,
    levels: usize,
    fields: Map<String, Value>,
    required: Map<String, Value>,
    ask_field_types: Vec<String>,
    /// `Coach::Llm::MODEL` and `FAST_MODEL` (`COACH_MODEL`, `COACH_FAST_MODEL`).
    model: String,
    fast_model: String,
}

impl CoachPrompts {
    /// The prompts (coach/prompts.json) and the models `env` names.
    pub fn load(env: &impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let data: Value = serde_json::from_str(include_str!("coach/prompts.json"))
            .map_err(|e| format!("coach/prompts.json: {e}"))?;
        let text = |key: &str| {
            data.get(key)
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| format!("coach/prompts.json: no {key}"))
        };
        let object = |key: &str| {
            data.get(key)
                .and_then(Value::as_object)
                .cloned()
                .ok_or_else(|| format!("coach/prompts.json: no {key}"))
        };
        let strings = |key: &str| -> Result<Vec<String>, String> {
            data.get(key)
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .ok_or_else(|| format!("coach/prompts.json: no {key}"))
        };
        if data.get("flush_every").and_then(Value::as_f64) != Some(FLUSH_EVERY) {
            return Err("Coach::TurnJob::FLUSH_EVERY is not 0.15".into());
        }
        Ok(Self {
            instructions: object("instructions")?,
            tool_config: data["tool_config"].clone(),
            extract_instructions: text("extract_instructions")?,
            extract_schema: data["extract_schema"].clone(),
            max_text_chars: data["max_text_chars"].as_u64().ok_or("no max_text_chars")? as usize,
            judge_instructions: text("judge_instructions")?,
            judge_schema: data["judge_schema"].clone(),
            judge_questions: data["judge_questions"].clone(),
            sections: strings("sections")?,
            header: strings("header")?,
            levels: strings("levels")?.len(),
            fields: object("fields")?,
            required: object("required")?,
            ask_field_types: strings("ask_field_types")?,
            model: env("COACH_MODEL").unwrap_or_else(|| "us.anthropic.claude-sonnet-4-6".into()),
            fast_model: env("COACH_FAST_MODEL")
                .unwrap_or_else(|| "us.anthropic.claude-haiku-4-5-20251001-v1:0".into()),
        })
    }

    fn list(&self, map: &Map<String, Value>, section: &str) -> Vec<String> {
        map.get(section)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// The chat as the job holds it (`Coach::Chat`, reloaded by each `with_lock`).
#[derive(Debug, Clone)]
struct Chat {
    id: i64,
    user_id: i64,
    path: String,
    draft: Value,
}

/// One message: role and decrypted content.
#[derive(Debug, Clone)]
struct Message {
    role: String,
    content: String,
}

/// The conversation RubyLLM sends, in its own terms.
#[derive(Debug, Clone)]
enum Turn {
    Text {
        role: String,
        content: String,
    },
    Assistant {
        content: String,
        calls: Vec<(String, String, Value)>,
    },
    ToolResult {
        id: String,
        content: String,
    },
}

/// Why the turn ended without a reply: the error `rescue => e` catches.
type Raised = Failure;

impl Jobs {
    /// `Coach::TurnJob#perform(chat_id, message_id = nil)`.
    pub(super) async fn coach_turn(&self, arguments: &[Value]) -> Result<Outcome, Failure> {
        let (chat_id, message_id) = match turn_arguments(arguments) {
            Ok(ids) => ids,
            Err(why) => return Ok(Outcome::Rails(why.into())),
        };
        let (Ok(prompts), Ok(encryption), Ok(ai)) =
            (&self.coach_prompts, &self.encryption, &self.ai)
        else {
            return Ok(Outcome::Rails("not ready".into()));
        };
        let row = sqlx::query(
            "SELECT \"id\", \"user_id\", \"path\", \"draft\"::text FROM \"coach_chats\" \
             WHERE \"coach_chats\".\"id\" = $1 LIMIT 1",
        )
        .bind(chat_id)
        .fetch_optional(&self.db)
        .await;
        // `chat` is still nil in the rescue: logged (Rails tells Sentry), nothing else.
        let row = match row {
            Ok(row) => row,
            Err(e) => {
                eprintln!("worker: [Coach::TurnJob] PG::Error: {e}");
                return Ok(Outcome::Done);
            }
        };
        let Some(row) = row else {
            eprintln!(
                "worker: [Coach::TurnJob] ActiveRecord::RecordNotFound: Couldn't find Coach::Chat with 'id'={chat_id}"
            );
            return Ok(Outcome::Done);
        };
        let draft: Value = serde_json::from_str(row.get::<&str, _>(3))
            .map_err(|e| Failure::new("JSON::ParserError", e.to_string()))?;
        let chat = Chat {
            id: row.get(0),
            user_id: row.get(1),
            path: row.get(2),
            draft,
        };
        // Every message decrypted before anything is written: one Rust cannot read stays Rails'.
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT \"role\", \"content\" FROM \"coach_messages\" \
             WHERE \"coach_messages\".\"coach_chat_id\" = $1 ORDER BY \"coach_messages\".\"id\" ASC",
        )
        .bind(chat.id)
        .fetch_all(&self.db)
        .await
        .map_err(Failure::pg)?;
        let mut messages = Vec::with_capacity(rows.len());
        for (role, stored) in rows {
            let Some(content) = encryption.decrypt(&stored) else {
                return Ok(Outcome::Rails("a message Rust cannot decrypt".into()));
            };
            messages.push(Message { role, content });
        }
        let mut run = Run {
            jobs: self,
            prompts,
            ai,
            chat,
            fields: Vec::new(),
            streamed: String::new(),
            sent: 0,
            flushed_at: Instant::now(),
        };
        let answer = run.perform(&messages).await;
        let raised = match answer {
            Ok(_) => return Ok(Outcome::Done),
            Err(Ended::Saved(e)) => {
                // A saved reply was paid for and shows on reload: nothing to refund or undo.
                eprintln!(
                    "worker: [Coach::TurnJob] {}: {} (after the reply was saved)",
                    e.class, e.message
                );
                return Ok(Outcome::Done);
            }
            Err(Ended::Raised(e)) => e,
        };
        if raised.class != OPEN_ERROR {
            eprintln!(
                "worker: [Coach::TurnJob] {}: {} (Rails reports it to Sentry)",
                raised.class, raised.message
            );
        }
        run.give_up(message_id).await?;
        Ok(Outcome::Done)
    }
}

/// `perform(chat_id, message_id = nil)`'s ids, or why Rust does not read them.
fn turn_arguments(arguments: &[Value]) -> Result<(i64, Option<i64>), &'static str> {
    let (chat_id, message_id) = match arguments {
        [chat] => (chat, None),
        [chat, Value::Null] => (chat, None),
        [chat, Value::Number(m)] => match m.as_i64() {
            Some(m) => (chat, Some(m)),
            None => return Err("a message id Rust does not read"),
        },
        _ => return Err("arguments Rust does not read"),
    };
    match chat_id {
        Value::Number(n) => n
            .as_i64()
            .map(|chat_id| (chat_id, message_id))
            .ok_or("a chat id that is not an integer"),
        _ => Err("a chat id that is not an integer"),
    }
}

impl Jobs {
    /// The job could not run (or died): the same end as its rescue, once. The turn's user message
    /// ended (`end_turn!`), its charge refunded (`Coach.refund!`) and `error` broadcast, unless a
    /// reply was saved for it. Running it again (or after the job's own rescue) changes nothing.
    pub(super) async fn coach_turn_exhausted(
        &self,
        arguments: &[Value],
        failure: &Failure,
    ) -> Result<(), Failure> {
        let Ok((chat_id, message_id)) = turn_arguments(arguments) else {
            return Ok(());
        };
        let user_id: Option<i64> =
            sqlx::query_scalar("SELECT \"user_id\" FROM \"coach_chats\" WHERE \"id\" = $1 LIMIT 1")
                .bind(chat_id)
                .fetch_optional(&self.db)
                .await
                .map_err(Failure::pg)?;
        let Some(user_id) = user_id else {
            return Ok(());
        };
        if self
            .end_unanswered_turn(chat_id, user_id, message_id)
            .await?
            .is_none()
        {
            return Ok(());
        }
        eprintln!(
            "worker: [Coach::TurnJob] chat {chat_id}: turn ended and refunded: {}: {}",
            failure.class, failure.message
        );
        let payload = active_support_json(&json!({"type": "error"}));
        if let Err(e) =
            solid_cable::broadcast(&self.cable, &format!("coach:{chat_id}"), &payload).await
        {
            eprintln!("worker: [Coach::TurnJob] chat {chat_id}: broadcast: {e}");
        }
        Ok(())
    }

    /// Under the chat's row lock: the turn (`message_id`, or the chat's newest user message),
    /// unless the next message after it is the assistant's reply, ended (`touch`, when it is not
    /// yet) and refunded (`Coach.refund!`, its own idempotency key) in one transaction. The turn,
    /// or `None` when there is none to end.
    pub(super) async fn end_unanswered_turn(
        &self,
        chat_id: i64,
        user_id: i64,
        message_id: Option<i64>,
    ) -> Result<Option<i64>, Failure> {
        let mut tx = self.db.begin().await.map_err(Failure::pg)?;
        let locked: Option<i64> = sqlx::query_scalar(
            "SELECT \"id\" FROM \"coach_chats\" WHERE \"id\" = $1 LIMIT 1 FOR UPDATE",
        )
        .bind(chat_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(Failure::pg)?;
        if locked.is_none() {
            return Ok(None);
        }
        let turn: Option<i64> = match message_id {
            Some(id) => sqlx::query_scalar(
                "SELECT \"id\" FROM \"coach_messages\" WHERE \"coach_chat_id\" = $1 \
                 AND \"role\" = 'user' AND \"id\" = $2 LIMIT 1",
            )
            .bind(chat_id)
            .bind(id),
            None => sqlx::query_scalar(
                "SELECT \"id\" FROM \"coach_messages\" WHERE \"coach_chat_id\" = $1 \
                 AND \"role\" = 'user' ORDER BY \"id\" DESC LIMIT 1",
            )
            .bind(chat_id),
        }
        .fetch_optional(&mut *tx)
        .await
        .map_err(Failure::pg)?;
        let Some(turn) = turn else {
            return Ok(None);
        };
        let next: Option<String> = sqlx::query_scalar(
            "SELECT \"role\" FROM \"coach_messages\" WHERE \"coach_chat_id\" = $1 AND \"id\" > $2 \
             ORDER BY \"id\" ASC LIMIT 1",
        )
        .bind(chat_id)
        .bind(turn)
        .fetch_optional(&mut *tx)
        .await
        .map_err(Failure::pg)?;
        if next.as_deref() == Some("assistant") {
            return Ok(None);
        }
        sqlx::query(
            "UPDATE \"coach_messages\" SET \"updated_at\" = $2::timestamp \
             WHERE \"id\" = $1 AND \"updated_at\" <= \"created_at\"",
        )
        .bind(turn)
        .bind(timestamp(SystemTime::now()))
        .execute(&mut *tx)
        .await
        .map_err(Failure::pg)?;
        refund_turn(&mut tx, user_id, turn).await?;
        tx.commit().await.map_err(Failure::pg)?;
        Ok(Some(turn))
    }
}

/// `Coach.refund!(user, turn)`: the charge under `coach_message:<turn>` given back once
/// (`refund:<key>`); nothing when the turn was free.
async fn refund_turn(
    conn: &mut sqlx::PgConnection,
    user_id: i64,
    turn: i64,
) -> Result<(), Failure> {
    let key = format!("coach_message:{turn}");
    let charge: Option<(i64, i32)> = sqlx::query_as(
        "SELECT \"id\", \"amount\" FROM \"credit_ledger_entries\" WHERE \"idempotency_key\" = $1 \
         AND \"user_id\" = $2 LIMIT 1",
    )
    .bind(&key)
    .bind(user_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(Failure::pg)?;
    let Some((charge_id, amount)) = charge else {
        return Ok(());
    };
    let refund = amount
        .checked_neg()
        .filter(|n| *n > 0)
        .ok_or_else(|| Failure::new("ArgumentError", "amount must be positive"))?;
    let metadata = json!({"refunded_entry_id": charge_id}).to_string();
    crate::units::billing::record(
        conn,
        user_id,
        refund,
        "refund",
        &format!("refund:{key}"),
        &metadata,
        SystemTime::now(),
    )
    .await
    .map_err(Failure::pg)?;
    Ok(())
}

/// How `perform` stopped short.
enum Ended {
    /// Before the reply was saved: the turn is refunded.
    Raised(Raised),
    /// After: nothing more happens.
    Saved(Failure),
}

impl From<Failure> for Ended {
    fn from(failure: Failure) -> Self {
        Self::Raised(failure)
    }
}

/// One run of the job.
struct Run<'a> {
    jobs: &'a Jobs,
    prompts: &'a CoachPrompts,
    ai: &'a super::bedrock::AiModel,
    chat: Chat,
    /// `Coach::Tools::AskFields#fields`.
    fields: Vec<Value>,
    streamed: String,
    sent: usize,
    flushed_at: Instant,
}

impl Run<'_> {
    async fn perform(&mut self, messages: &[Message]) -> Result<i64, Ended> {
        if self.chat.path == "import" && blank(&self.chat.draft) {
            let first = messages.first().ok_or_else(|| {
                Failure::new("NoMethodError", "undefined method 'content' for nil")
            })?;
            let draft = self.extract(&first.content).await?;
            self.save_draft(draft).await?;
            self.broadcast(json!({"type": "draft", "draft": self.chat.draft}))
                .await?;
        }
        self.flushed_at = Instant::now();
        if self.ai.circuit_open().await? {
            return Err(Failure::new(OPEN_ERROR, "AI provider unavailable (circuit open)").into());
        }
        let reply = self.reply(messages).await;
        self.ai
            .circuit_after(reply.as_ref().map(|_| ()).map_err(|e| match e {
                Ended::Raised(f) | Ended::Saved(f) => f,
            }))
            .await?;
        let reply = reply?;
        self.flush().await?;
        // `reply` is only the text after the last tool call; save everything the user saw.
        let content = if present(&self.streamed) {
            Some(self.streamed.clone())
        } else {
            reply
        };
        let content = content
            .filter(|c| present(c) && c.chars().count() <= MAX_CONTENT)
            .ok_or_else(|| {
                Failure::new(
                    "ActiveRecord::RecordInvalid",
                    "Validation failed: Content can't be blank or is too long",
                )
            })?;
        let stored = self
            .jobs
            .encryption
            .as_ref()
            .expect("ready")
            .encrypt(&content);
        let now = timestamp(SystemTime::now());
        let fields = Value::Array(self.fields.clone());
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO \"coach_messages\" (\"coach_chat_id\", \"role\", \"content\", \"created_at\", \
             \"updated_at\", \"fields\") VALUES ($1, 'assistant', $2, $3::timestamp, $3::timestamp, $4::jsonb) \
             RETURNING \"id\"",
        )
        .bind(self.chat.id)
        .bind(stored)
        .bind(&now)
        .bind(fields.to_string())
        .fetch_one(&self.jobs.db)
        .await
        .map_err(Failure::pg)?;
        self.broadcast(
            json!({"type": "done", "message_id": id, "text": content, "fields": fields}),
        )
        .await
        .map_err(|e| match e {
            Ended::Raised(f) | Ended::Saved(f) => Ended::Saved(f),
        })?;
        Ok(id)
    }

    /// The rescue: the turn's user message ended, its charge refunded, `error` broadcast.
    async fn give_up(&mut self, message_id: Option<i64>) -> Result<(), Failure> {
        let db = &self.jobs.db;
        let turn: Option<i64> = match message_id {
            Some(id) => sqlx::query_scalar(
                "SELECT \"id\" FROM \"coach_messages\" WHERE \"coach_messages\".\"coach_chat_id\" = $1 \
                 AND \"coach_messages\".\"role\" = 'user' AND \"coach_messages\".\"id\" = $2 LIMIT 1",
            )
            .bind(self.chat.id)
            .bind(id),
            None => sqlx::query_scalar(
                "SELECT \"id\" FROM \"coach_messages\" WHERE \"coach_messages\".\"coach_chat_id\" = $1 \
                 AND \"coach_messages\".\"role\" = 'user' ORDER BY \"coach_messages\".\"id\" DESC LIMIT 1",
            )
            .bind(self.chat.id),
        }
        .fetch_optional(db)
        .await
        .map_err(Failure::pg)?;
        if let Some(turn) = turn {
            // `end_turn!` (`touch`) frees the chat for the next message.
            sqlx::query("UPDATE \"coach_messages\" SET \"updated_at\" = $2::timestamp WHERE \"coach_messages\".\"id\" = $1")
                .bind(turn)
                .bind(timestamp(SystemTime::now()))
                .execute(db)
                .await
                .map_err(Failure::pg)?;
            self.refund(turn).await?;
        }
        self.broadcast(json!({"type": "error"}))
            .await
            .map_err(|e| match e {
                Ended::Raised(f) | Ended::Saved(f) => f,
            })
    }

    /// `Coach.refund!(chat.user, turn)`.
    async fn refund(&self, turn: i64) -> Result<(), Failure> {
        let mut tx = self.jobs.db.begin().await.map_err(Failure::pg)?;
        refund_turn(&mut tx, self.chat.user_id, turn).await?;
        tx.commit().await.map_err(Failure::pg)
    }

    /// `Coach.broadcast(chat, payload)`.
    async fn broadcast(&self, payload: Value) -> Result<(), Ended> {
        solid_cable::broadcast(
            &self.jobs.cable,
            &format!("coach:{}", self.chat.id),
            &active_support_json(&payload),
        )
        .await
        .map_err(|e| Ended::Raised(Failure::pg(e)))
    }

    /// The `flush` lambda: a chunk with the whole text so far, when there is more to send.
    async fn flush(&mut self) -> Result<(), Ended> {
        let size = self.streamed.chars().count();
        if size > self.sent {
            self.broadcast(json!({"type": "chunk", "text": self.streamed}))
                .await?;
        }
        self.sent = size;
        self.flushed_at = Instant::now();
        Ok(())
    }

    /// `chat.update!(draft: AiCircuit.call { Coach::Extract.call(text) })`'s block.
    async fn extract(&self, text: &str) -> Result<Value, Ended> {
        if self.ai.circuit_open().await? {
            return Err(Failure::new(OPEN_ERROR, "AI provider unavailable (circuit open)").into());
        }
        let text: String = text.chars().take(self.prompts.max_text_chars).collect();
        let body = structured_body(
            &self.prompts.extract_instructions,
            &text,
            &self.prompts.extract_schema,
        );
        let answer = self.ai.converse_json(&self.prompts.fast_model, &body).await;
        let answer = match answer {
            Ok(answer) => answer,
            Err(failure) => {
                self.ai.circuit_after(Err(&failure)).await?;
                return Err(failure.into());
            }
        };
        let draft = self.prompts.clean(&parsed(&answer)?);
        self.ai.circuit_after(Ok(())).await?;
        Ok(draft)
    }

    /// `chat.update!(draft:)` without a lock: a write only when the draft changed.
    async fn save_draft(&mut self, draft: Value) -> Result<(), Failure> {
        if draft != self.chat.draft {
            sqlx::query(
                "UPDATE \"coach_chats\" SET \"draft\" = $2::jsonb, \"updated_at\" = $3::timestamp \
                 WHERE \"coach_chats\".\"id\" = $1",
            )
            .bind(self.chat.id)
            .bind(active_support_json(&draft))
            .bind(timestamp(SystemTime::now()))
            .execute(&self.jobs.db)
            .await
            .map_err(Failure::pg)?;
        }
        self.chat.draft = draft;
        Ok(())
    }

    /// `Coach::Agent#reply`, the text deltas going through the job's block. The reply's text.
    async fn reply(&mut self, messages: &[Message]) -> Result<Option<String>, Ended> {
        let instructions = self
            .prompts
            .instructions
            .get(&self.chat.path)
            .and_then(Value::as_str)
            .ok_or_else(|| {
                Failure::new("KeyError", format!("key not found: {:?}", self.chat.path))
            })?
            .to_string();
        let mut history: Vec<&Message> = messages
            .iter()
            .skip_while(|m| m.role == "assistant")
            .collect();
        let last = history.pop();
        let Some(last) = last.filter(|m| m.role == "user") else {
            return Err(
                Failure::new("ArgumentError", "the last message must be the user's").into(),
            );
        };
        let mut turns: Vec<Turn> = history
            .iter()
            .map(|m| Turn::Text {
                role: m.role.clone(),
                content: m.content.clone(),
            })
            .collect();
        turns.push(Turn::Text {
            role: "user".into(),
            content: format!(
                "{}\n\n<current_draft>{}</current_draft>",
                last.content,
                active_support_json(&self.chat.draft)
            ),
        });
        loop {
            let body = json!({
                "messages": render_turns(&turns),
                "system": [{"text": instructions}],
                "inferenceConfig": {},
                "toolConfig": self.prompts.tool_config,
            });
            let message = self.stream(&body).await?;
            if message.tool_calls.is_empty() {
                return Ok((!message.text.is_empty()).then_some(message.text));
            }
            let mut calls = Vec::with_capacity(message.tool_calls.len());
            for call in &message.tool_calls {
                calls.push((
                    call.id.clone(),
                    call.name.clone().unwrap_or_default(),
                    arguments(call)?,
                ));
            }
            turns.push(Turn::Assistant {
                content: message.text.clone(),
                calls: calls.clone(),
            });
            for (id, name, input) in calls {
                let result = self.call_tool(&name, &input).await?;
                turns.push(Turn::ToolResult {
                    id,
                    content: result,
                });
            }
        }
    }

    /// One streamed request, each non-blank delta through the job's block.
    async fn stream(&mut self, body: &Value) -> Result<Streamed, Ended> {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let ai = self.ai;
        let model = self.prompts.model.clone();
        let request = async move {
            let result = ai.converse_stream(&model, body, &tx).await;
            drop(tx);
            result
        };
        let consume = async {
            let mut failed = None;
            while let Some(text) = rx.recv().await {
                if failed.is_some() || !present(&text) {
                    continue;
                }
                self.streamed.push_str(&text);
                if self.flushed_at.elapsed().as_secs_f64() >= FLUSH_EVERY
                    && let Err(e) = self.flush().await
                {
                    failed = Some(e);
                }
            }
            failed
        };
        let (result, failed) = tokio::join!(request, consume);
        if let Some(failed) = failed {
            return Err(failed);
        }
        Ok(result?)
    }

    /// `Chat#execute_tool` and the tool's `call`: the result's text.
    async fn call_tool(&mut self, name: &str, input: &Value) -> Result<String, Failure> {
        let Some(tool) = TOOLS.iter().find(|t| **t == name) else {
            return Ok(as_result(&json!({
                "error": format!(
                    "Model tried to call unavailable tool `{name}`. Available tools: {}.",
                    serde_json::to_string(TOOLS).expect("JSON")
                )
            })));
        };
        let Value::Object(args) = input else {
            return Err(Failure::new(
                "TypeError",
                "no implicit conversion into Hash",
            ));
        };
        let (required, optional): (&[&str], &[&str]) = match *tool {
            "save_section" => (&["section", "json"], &[]),
            "propose_rewrite" => (&["section", "after"], &["index"]),
            "ask_fields" => (&["fields"], &[]),
            _ => (&[], &[]),
        };
        if let Some(missing) = required.iter().find(|k| !args.contains_key(**k)) {
            return Ok(as_result(&json!({
                "error": format!("Invalid tool arguments: missing keyword: {missing}")
            })));
        }
        if let Some(unknown) = args
            .keys()
            .find(|k| !required.contains(&k.as_str()) && !optional.contains(&k.as_str()))
        {
            return Ok(as_result(&json!({
                "error": format!("Invalid tool arguments: unknown keyword: {unknown}")
            })));
        }
        let result = match *tool {
            "save_section" => self.save_section(&args["section"], &args["json"]).await?,
            "propose_rewrite" => {
                self.propose_rewrite(&args["section"], &args["after"], args.get("index"))
                    .await?
            }
            "next_step" => Value::from(self.judge().await?.0),
            "review_cv" => Value::Object(self.judge().await?.1),
            _ => self.ask_fields(&args["fields"])?,
        };
        Ok(as_result(&result))
    }

    /// `Coach::Tools::SaveSection#execute(section:, json:)`.
    async fn save_section(&mut self, section: &Value, json: &Value) -> Result<Value, Failure> {
        let Value::String(json) = json else {
            return Err(Failure::new(
                "TypeError",
                "no implicit conversion into String",
            ));
        };
        let value = match ruby_json_parse(json) {
            Ok(value) => value,
            Err(message) => return Ok(json!({"error": message})),
        };
        let mut tx = self.jobs.db.begin().await.map_err(Failure::pg)?;
        let draft = self.lock(&mut tx).await?;
        let merged = match self.prompts.merge(&draft, section, &value) {
            Ok(merged) => merged,
            Err(Invalid(message)) => {
                tx.rollback().await.map_err(Failure::pg)?;
                return Ok(json!({"error": message}));
            }
        };
        if merged != draft {
            sqlx::query(
                "UPDATE \"coach_chats\" SET \"draft\" = $2::jsonb, \"updated_at\" = $3::timestamp \
                 WHERE \"coach_chats\".\"id\" = $1",
            )
            .bind(self.chat.id)
            .bind(active_support_json(&merged))
            .bind(timestamp(SystemTime::now()))
            .execute(&mut *tx)
            .await
            .map_err(Failure::pg)?;
        }
        tx.commit().await.map_err(Failure::pg)?;
        self.chat.draft = merged;
        self.broadcast(json!({"type": "draft", "draft": self.chat.draft}))
            .await
            .map_err(ended_failure)?;
        Ok(Value::from("saved"))
    }

    /// `Coach::Tools::ProposeRewrite#execute(section:, after:, index: nil)`.
    async fn propose_rewrite(
        &mut self,
        section: &Value,
        after: &Value,
        index: Option<&Value>,
    ) -> Result<Value, Failure> {
        let field = rewritable_field(section);
        let index = match field {
            Some(_) => index.and_then(ruby_integer),
            None => None,
        };
        let value = match field {
            Some(_) => Value::Array(
                ruby_lines(&ruby_to_s(after))
                    .into_iter()
                    .map(|line| ruby_strip(&line).to_string())
                    .filter(|line| present(line))
                    .map(Value::from)
                    .collect(),
            ),
            None => after.clone(),
        };
        let mut tx = self.jobs.db.begin().await.map_err(Failure::pg)?;
        let draft = self.lock(&mut tx).await?;
        let proposals: Value = {
            let text: String = sqlx::query_scalar(
                "SELECT \"proposals\"::text FROM \"coach_chats\" WHERE \"coach_chats\".\"id\" = $1",
            )
            .bind(self.chat.id)
            .fetch_one(&mut *tx)
            .await
            .map_err(Failure::pg)?;
            serde_json::from_str(&text)
                .map_err(|e| Failure::new("JSON::ParserError", e.to_string()))?
        };
        let checked = self
            .prompts
            .rewrite(&draft, section, index, &value)
            .and_then(|()| self.prompts.rewritable(&draft, section, index));
        let before = match checked {
            Ok(before) => before,
            Err(Invalid(message)) => {
                tx.rollback().await.map_err(Failure::pg)?;
                return Ok(json!({"error": message}));
            }
        };
        let mut id = [0u8; 4];
        getrandom::fill(&mut id).expect("the system's random numbers");
        let section_name = section.as_str().unwrap_or_default();
        let proposal = json!({
            "id": super::ses::hex(&id),
            "section": section,
            "index": index,
            "field": field.unwrap_or(section_name),
            "before": before,
            "after": value,
        });
        let Value::Array(mut list) = proposals else {
            return Err(Failure::new(
                "NoMethodError",
                "undefined method '+' for proposals",
            ));
        };
        list.push(proposal.clone());
        sqlx::query(
            "UPDATE \"coach_chats\" SET \"proposals\" = $2::jsonb, \"updated_at\" = $3::timestamp \
             WHERE \"coach_chats\".\"id\" = $1",
        )
        .bind(self.chat.id)
        .bind(active_support_json(&Value::Array(list)))
        .bind(timestamp(SystemTime::now()))
        .execute(&mut *tx)
        .await
        .map_err(Failure::pg)?;
        tx.commit().await.map_err(Failure::pg)?;
        self.chat.draft = draft;
        self.broadcast(json!({"type": "proposal", "proposal": proposal}))
            .await
            .map_err(ended_failure)?;
        Ok(Value::from(
            "proposed; wait for the user to accept or reject it",
        ))
    }

    /// `@chat.with_lock`'s reload: the row locked, its draft read again.
    async fn lock(&mut self, tx: &mut sqlx::PgConnection) -> Result<Value, Failure> {
        let text: Option<String> = sqlx::query_scalar(
            "SELECT \"draft\"::text FROM \"coach_chats\" WHERE \"coach_chats\".\"id\" = $1 LIMIT 1 FOR UPDATE",
        )
        .bind(self.chat.id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(Failure::pg)?;
        let text = text.ok_or_else(|| {
            Failure::new(
                "ActiveRecord::RecordNotFound",
                format!("Couldn't find Coach::Chat with 'id'={}", self.chat.id),
            )
        })?;
        let draft: Value = serde_json::from_str(&text)
            .map_err(|e| Failure::new("JSON::ParserError", e.to_string()))?;
        self.chat.draft = draft.clone();
        Ok(draft)
    }

    /// `Coach::Tools::AskFields#execute(fields:)`.
    fn ask_fields(&mut self, fields: &Value) -> Result<Value, Failure> {
        let Value::String(fields) = fields else {
            return Err(Failure::new(
                "TypeError",
                "no implicit conversion into String",
            ));
        };
        let list = match ruby_json_parse(fields) {
            Ok(list) => list,
            Err(message) => return Ok(json!({"error": message})),
        };
        let Value::Array(list) = list else {
            return Ok(json!({"error": "send a JSON array of 1 to 6 boxes"}));
        };
        if !(1..=6).contains(&list.len()) {
            return Ok(json!({"error": "send a JSON array of 1 to 6 boxes"}));
        }
        self.fields = list
            .iter()
            .filter_map(|field| {
                let (label, kind) = match field {
                    Value::Object(map) => (map.get("label"), map.get("type")),
                    other => (Some(other), None),
                };
                let label: String = ruby_strip(&label.map(ruby_to_s).unwrap_or_default())
                    .chars()
                    .take(60)
                    .collect();
                let kind = match kind {
                    Some(Value::String(t)) if self.prompts.ask_field_types.contains(t) => t.clone(),
                    _ => "text".to_string(),
                };
                present(&label).then(|| json!({"label": label, "type": kind}))
            })
            .collect();
        Ok(Value::from("the boxes will show under your reply"))
    }

    /// `Coach::Judge.call(@chat.draft)`: the next step and the scores.
    async fn judge(&self) -> Result<(String, Map<String, Value>), Failure> {
        let text = self.sanitize(&self.chat.draft)?;
        if self.ai.judge_configured() {
            let body = json!({
                "model": "jev-latest",
                "state": text,
                "questions": self.prompts.judge_questions,
            });
            match self.ai.judge(&body).await {
                Ok(answer) => {
                    if let Some(judgment) = self.judgment(&answer) {
                        let (choice, scores) = judgment?;
                        return Ok(self.judge_result(Some(&Value::from(choice)), scores));
                    }
                    eprintln!(
                        "worker: [Coach::Judge] RubyLLM::Error: System One returned an invalid judgment (Rails reports it to Sentry)"
                    );
                }
                Err(failure) => eprintln!(
                    "worker: [Coach::Judge] {}: {} (Rails reports it to Sentry)",
                    failure.class, failure.message
                ),
            }
        }
        // `fallback`: the fast model with the judgment schema.
        let body = structured_body(
            &self.prompts.judge_instructions,
            &text,
            &self.prompts.judge_schema,
        );
        let answer = self
            .ai
            .converse_json(&self.prompts.fast_model, &body)
            .await?;
        let parsed = match parsed(&answer)? {
            Value::Null => Map::new(),
            Value::Object(map) => map,
            Value::Array(pairs) => ruby_to_h(&pairs)?,
            _ => return Err(Failure::new("NoMethodError", "undefined method 'to_h'")),
        };
        let mut scores = Vec::new();
        for section in &self.prompts.sections {
            let value = match parsed.get("scores") {
                None | Some(Value::Null) => Value::Null,
                Some(Value::Object(map)) => map.get(section).cloned().unwrap_or(Value::Null),
                Some(_) => return Err(Failure::new("TypeError", "scores cannot dig")),
            };
            scores.push((section.clone(), ruby_to_f(&value)?));
        }
        Ok(self.judge_result(parsed.get("next_step"), scores))
    }

    /// `parse_judgment_response` and `Judge.call`'s reading of it: `None` when RubyLLM raises
    /// (the fallback runs), `Some(Err)` for what `Judge.call` raises itself.
    fn judgment(&self, answer: &Value) -> Option<Result<Judgment, Failure>> {
        let answers = answer.get("answers")?.as_object()?;
        let questions = self.prompts.judge_questions.as_object()?;
        let mut choice = None;
        let mut scores = Vec::new();
        for (name, question) in questions {
            let answer = answers.get(name)?.as_object()?;
            let kind = question.get("type")?.as_str()?;
            let probabilities = answer.get("probabilities")?.as_object()?;
            answer.get("confidence")?;
            if kind == "choice" {
                let options = question.get("criteria")?.as_object()?;
                let picked = answer.get("choice")?.as_str()?;
                options.get(picked)?;
                if !options.keys().all(|k| probabilities.contains_key(k)) {
                    return None;
                }
                choice = Some(picked.to_string());
            } else {
                let legend = answer.get("legend")?.as_object()?;
                let score = answer.get("score")?;
                for level in 0..self.prompts.levels {
                    let key = level.to_string();
                    legend.get(&key)?;
                    probabilities.get(&key)?;
                }
                scores.push((name.clone(), score.clone()));
            }
        }
        let choice = choice?;
        let divisor = (self.prompts.levels - 1) as f64;
        let mut out = Vec::new();
        for section in &self.prompts.sections {
            let score = scores
                .iter()
                .find(|(name, _)| name == section)
                .map(|(_, s)| s.clone())
                .unwrap_or(Value::Null);
            match ruby_to_f(&score) {
                Ok(score) => out.push((section.clone(), score / divisor)),
                Err(e) => return Some(Err(e)),
            }
        }
        Some(Ok((choice, out)))
    }

    /// `Judge.result(next_step, scores)`: scores clamped to 0..1, the next step one of the
    /// sections (else the lowest score's).
    fn judge_result(
        &self,
        next_step: Option<&Value>,
        scores: Vec<(String, f64)>,
    ) -> (String, Map<String, Value>) {
        let scores: Vec<(String, f64)> = scores
            .into_iter()
            .map(|(s, v)| (s, if v.is_nan() { v } else { v.clamp(0.0, 1.0) }))
            .collect();
        let named = match next_step {
            Some(Value::String(s)) if self.prompts.sections.contains(s) => Some(s.clone()),
            _ => None,
        };
        let next = named.unwrap_or_else(|| {
            let mut lowest: Option<&(String, f64)> = None;
            for entry in &scores {
                if lowest.is_none_or(|l| entry.1 < l.1) {
                    lowest = Some(entry);
                }
            }
            lowest.map(|l| l.0.clone()).unwrap_or_default()
        });
        let map = scores
            .into_iter()
            .map(|(s, v)| (s, Value::from(v)))
            .collect();
        (next, map)
    }

    /// `Judge.sanitize(draft)`: section text only; of the header, the names of filled fields.
    fn sanitize(&self, draft: &Value) -> Result<String, Failure> {
        let Value::Object(draft) = draft else {
            return Err(Failure::new("NoMethodError", "undefined method 'except'"));
        };
        let filled: Vec<&str> = self
            .prompts
            .header
            .iter()
            .filter(|k| draft.get(k.as_str()).is_some_and(|v| !blank(v)))
            .map(String::as_str)
            .collect();
        let header = format!(
            "## header\n{}",
            if filled.is_empty() {
                "(empty)".to_string()
            } else {
                format!("filled in: {}", filled.join(", "))
            }
        );
        let mut parts = vec![header];
        for section in self.prompts.sections.iter().filter(|s| *s != "header") {
            let value = if self.prompts.header.contains(section) {
                &Value::Null
            } else {
                draft.get(section).unwrap_or(&Value::Null)
            };
            parts.push(format!("## {section}\n{}", judge_render(value)));
        }
        Ok(parts.join("\n\n"))
    }
}

impl CoachPrompts {
    // --- Coach::Draft ---

    /// `Draft.merge(draft, section, value)`.
    pub(crate) fn merge(
        &self,
        draft: &Value,
        section: &Value,
        value: &Value,
    ) -> Result<Value, Invalid> {
        let Value::Object(draft) = draft else {
            return Err(Invalid("the draft is not a hash".into()));
        };
        let mut merged = draft.clone();
        let name = section.as_str().unwrap_or_default();
        match name {
            "header" if section.is_string() => {
                let Value::Object(value) = value else {
                    return Err(Invalid(format!(
                        "header must be a JSON object with {}",
                        self.header.join(", ")
                    )));
                };
                for key in &self.header {
                    if let Some(v) = value.get(key) {
                        merged.insert(key.clone(), v.clone());
                    }
                }
            }
            "professional_summary" | "professional_summary_english" if section.is_string() => {
                match value {
                    Value::String(s) if present(s) => {
                        merged.insert(name.to_string(), value.clone());
                    }
                    _ => return Err(Invalid(format!("{name} must be a non-empty string"))),
                }
            }
            _ if section.is_string() && self.required.contains_key(name) => {
                let Value::Array(entries) = value else {
                    return Err(Invalid(format!(
                        "{name} must be a JSON array of objects (the whole list)"
                    )));
                };
                let mut out = Vec::with_capacity(entries.len());
                for (i, entry) in entries.iter().enumerate() {
                    out.push(self.entry(name, entry, i)?);
                }
                merged.insert(name.to_string(), Value::Array(out));
            }
            _ => {
                return Err(Invalid(format!(
                    "unknown section {}; use one of {}",
                    ruby_inspect(section),
                    self.sections.join(", ")
                )));
            }
        }
        Ok(Value::Object(merged))
    }

    /// `Draft.entry(section, entry, index)`.
    pub(crate) fn entry(
        &self,
        section: &str,
        entry: &Value,
        index: usize,
    ) -> Result<Value, Invalid> {
        let Value::Object(entry) = entry else {
            return Err(Invalid(format!("{section}[{index}] must be a JSON object")));
        };
        let missing: Vec<String> = self
            .list(&self.required, section)
            .into_iter()
            .filter(|k| entry.get(k).is_none_or(blank))
            .collect();
        if !missing.is_empty() {
            return Err(Invalid(format!(
                "{section}[{index}] is missing {}; ask the user for it",
                missing.join(", ")
            )));
        }
        for key in ["skill_names", "responsibilities"] {
            if let Some(v) = entry.get(key)
                && !v.is_array()
            {
                return Err(Invalid(format!(
                    "{section}[{index}].{key} must be an array of strings"
                )));
            }
        }
        let mut out = Map::new();
        for key in self.list(&self.fields, section) {
            if let Some(v) = entry.get(&key) {
                out.insert(key, v.clone());
            }
        }
        Ok(Value::Object(out))
    }

    /// `Draft.clean(raw)`: whatever passes `merge`, the rest dropped.
    pub(crate) fn clean(&self, raw: &Value) -> Value {
        let empty = Map::new();
        let raw = raw.as_object().unwrap_or(&empty);
        let mut draft = Value::Object(Map::new());
        for section in &self.sections {
            let value = if section == "header" {
                let mut header = Map::new();
                for key in &self.header {
                    if let Some(v) = raw.get(key).filter(|v| !blank(v)) {
                        header.insert(key.clone(), v.clone());
                    }
                }
                Value::Object(header)
            } else {
                raw.get(section).cloned().unwrap_or(Value::Null)
            };
            let value = match value {
                Value::Array(items) => Value::Array(
                    items
                        .into_iter()
                        .filter(|item| self.entry(section, item, 0).is_ok())
                        .collect(),
                ),
                other => other,
            };
            if blank(&value) {
                continue;
            }
            if let Ok(merged) = self.merge(&draft, &Value::from(section.as_str()), &value) {
                draft = merged;
            }
        }
        draft
    }

    /// `Draft.rewritable(draft, section, index)`.
    pub(crate) fn rewritable(
        &self,
        draft: &Value,
        section: &Value,
        index: Option<i64>,
    ) -> Result<Value, Invalid> {
        let Some(field) = rewritable_section(section) else {
            return Err(Invalid(
                "only professional_summary and work_experience can be rewritten".into(),
            ));
        };
        let name = section.as_str().unwrap_or_default();
        let value = draft.get(name).cloned().unwrap_or(Value::Null);
        let Some(field) = field else {
            return Ok(value);
        };
        let entries = ruby_array(&value);
        let Some(i) = index
            .and_then(|i| usize::try_from(i).ok())
            .filter(|i| *i < entries.len())
        else {
            let shown = index.map_or_else(|| "nil".to_string(), |i| i.to_string());
            return Err(Invalid(format!(
                "{name} has {} entries, so index {shown} does not exist",
                entries.len()
            )));
        };
        Ok(entries[i].get(field).cloned().unwrap_or(Value::Null))
    }

    /// `Draft.rewrite(draft, section, index, value)`: the new draft. `Ok(Err(..))` for
    /// `Draft::Invalid`; `Err(())` where Ruby would raise something else (an entry that is not a
    /// hash, a section that is not a list).
    pub(crate) fn rewrite_draft(
        &self,
        draft: &Value,
        section: &Value,
        index: Option<i64>,
        value: &Value,
    ) -> Result<Result<Value, Invalid>, ()> {
        if let Err(invalid) = self.rewritable(draft, section, index) {
            return Ok(Err(invalid));
        }
        let Some(field) = rewritable_field(section) else {
            return Ok(self.merge(draft, section, value));
        };
        let name = section.as_str().unwrap_or_default();
        let Some(Value::Array(mut entries)) = draft.get(name).cloned() else {
            return Err(());
        };
        let i = usize::try_from(index.unwrap_or_default()).map_err(|_| ())?;
        match entries.get_mut(i) {
            Some(Value::Object(entry)) => {
                entry.insert(field.to_string(), value.clone());
            }
            _ => return Err(()),
        }
        Ok(self.merge(draft, section, &Value::Array(entries)))
    }

    /// `Draft.rewrite(draft, section, index, value)`, for its checks only.
    pub(crate) fn rewrite(
        &self,
        draft: &Value,
        section: &Value,
        index: Option<i64>,
        value: &Value,
    ) -> Result<(), Invalid> {
        self.rewritable(draft, section, index)?;
        let Some(field) = rewritable_field(section) else {
            return self.merge(draft, section, value).map(|_| ());
        };
        let name = section.as_str().unwrap_or_default();
        let mut entries = draft
            .get(name)
            .and_then(Value::as_array)
            .cloned()
            .ok_or_else(|| Invalid(format!("{name} is not a list")))?;
        let i = usize::try_from(index.unwrap_or_default()).unwrap_or_default();
        match entries.get_mut(i) {
            Some(Value::Object(entry)) => {
                entry.insert(field.to_string(), value.clone());
            }
            _ => return Err(Invalid(format!("{name}[{i}] must be a JSON object"))),
        }
        self.merge(draft, section, &Value::Array(entries))
            .map(|_| ())
    }
}

/// Jev's next step and the scores, each `score / (LEVELS.size - 1)`.
type Judgment = (String, Vec<(String, f64)>);

/// `Coach::Draft::Invalid`'s message.
#[derive(Debug)]
pub(crate) struct Invalid(pub(crate) String);

fn ended_failure(e: Ended) -> Failure {
    match e {
        Ended::Raised(f) | Ended::Saved(f) => f,
    }
}

/// `Draft::REWRITABLE.key?(section)` and its field: `Some(None)` for the summary.
fn rewritable_section(section: &Value) -> Option<Option<&'static str>> {
    match section.as_str() {
        Some("professional_summary") => Some(None),
        Some("work_experience") => Some(Some("responsibilities")),
        _ => None,
    }
}

fn rewritable_field(section: &Value) -> Option<&'static str> {
    rewritable_section(section).flatten()
}

/// A tool call's arguments as `tool_calls_from_stream` parses them.
fn arguments(call: &StreamedToolCall) -> Result<Value, Failure> {
    match &call.input {
        ToolInput::Text(text) if text.is_empty() => Ok(Value::Object(Map::new())),
        ToolInput::Text(text) => serde_json::from_str(text).map_err(|e| {
            Failure::new(
                "RubyLLM::ToolCallParseError",
                format!("the tool call's arguments are not JSON: {e}"),
            )
        }),
        ToolInput::Value(value) => Ok(value.clone()),
    }
}

/// `format_messages` with RubyLLM's automatic cache point on the last message that is not a
/// tool result.
fn render_turns(turns: &[Turn]) -> Value {
    let target = turns
        .iter()
        .rposition(|t| !matches!(t, Turn::ToolResult { .. }));
    let mut rendered: Vec<Value> = Vec::new();
    let mut results: Vec<Value> = Vec::new();
    for (i, turn) in turns.iter().enumerate() {
        if let Turn::ToolResult { id, content } = turn {
            let text = if content.is_empty() {
                "(no output)"
            } else {
                content.as_str()
            };
            results.push(json!({"toolResult": {"toolUseId": id, "content": [{"text": text}]}}));
            continue;
        }
        if !results.is_empty() {
            rendered.push(json!({"role": "user", "content": std::mem::take(&mut results)}));
        }
        let (role, mut blocks) = match turn {
            Turn::Text { role, content } => (
                if role == "assistant" {
                    "assistant"
                } else {
                    "user"
                },
                text_blocks(content),
            ),
            Turn::Assistant { content, calls } => {
                let mut blocks = text_blocks(content);
                for (id, name, input) in calls {
                    blocks
                        .push(json!({"toolUse": {"toolUseId": id, "name": name, "input": input}}));
                }
                ("assistant", blocks)
            }
            Turn::ToolResult { .. } => unreachable!("handled above"),
        };
        if Some(i) == target {
            blocks.push(json!({"cachePoint": {"type": "default"}}));
        }
        if !blocks.is_empty() {
            rendered.push(json!({"role": role, "content": blocks}));
        }
    }
    if !results.is_empty() {
        rendered.push(json!({"role": "user", "content": results}));
    }
    Value::Array(rendered)
}

fn text_blocks(content: &str) -> Vec<Value> {
    if content.is_empty() {
        Vec::new()
    } else {
        vec![json!({"text": content})]
    }
}

/// A chat with instructions and a schema asked one question (`with_schema(...).ask(text)`).
fn structured_body(instructions: &str, text: &str, schema: &Value) -> Value {
    let inner = schema.get("schema").cloned().unwrap_or(Value::Null);
    let mut messages = Vec::new();
    if !text.is_empty() {
        messages.push(json!({"role": "user", "content": [{"text": text}]}));
    }
    json!({
        "messages": messages,
        "system": [{"text": instructions}],
        "inferenceConfig": {},
        "outputConfig": {"textFormat": {"type": "json_schema", "structure": {"jsonSchema": {
            "schema": inner.to_string(),
            "name": schema.get("name").cloned().unwrap_or(Value::Null),
        }}}},
    })
}

/// `response.parsed`: the reply's text as JSON, nil when there is none.
fn parsed(answer: &Value) -> Result<Value, Failure> {
    let mut text = String::new();
    if let Some(Value::Array(blocks)) = answer.pointer("/output/message/content") {
        for block in blocks {
            if let Some(Value::String(t)) = block.get("text") {
                text.push_str(t);
            }
        }
    }
    if text.is_empty() {
        return Ok(Value::Null);
    }
    ruby_json_parse(&text).map_err(|m| Failure::new("JSON::ParserError", m))
}

/// A tool's result as RubyLLM sends it: a string as it is, anything else as JSON.
fn as_result(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => active_support_json(other),
    }
}

/// `JSON.parse(text)` (the json gem allows any value at the top). The error's message differs
/// from the json gem's wording.
fn ruby_json_parse(text: &str) -> Result<Value, String> {
    serde_json::from_str(text).map_err(|e| format!("unexpected token: {e}"))
}

/// `Judge.render(value)`.
fn judge_render(value: &Value) -> String {
    let text = match value {
        Value::Array(items) => items
            .iter()
            .map(|e| match e {
                Value::Object(map) => {
                    let mut parts = Vec::new();
                    for v in map.values() {
                        flatten_into(v, &mut parts);
                    }
                    format!("- {}", parts.join(" | "))
                }
                other => format!("- {}", ruby_to_s(other)),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        other => ruby_to_s(other),
    };
    if present(&text) {
        text
    } else {
        "(empty)".into()
    }
}

/// `Array#flatten` then each element's `to_s` (as `join` does).
fn flatten_into(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Array(items) => items.iter().for_each(|v| flatten_into(v, out)),
        other => out.push(ruby_to_s(other)),
    }
}

/// `Array(value)`.
fn ruby_array(value: &Value) -> Vec<Value> {
    match value {
        Value::Null => Vec::new(),
        Value::Array(items) => items.clone(),
        Value::Object(map) => map
            .iter()
            .map(|(k, v)| Value::Array(vec![Value::from(k.as_str()), v.clone()]))
            .collect(),
        other => vec![other.clone()],
    }
}

/// `Array#to_h` of `[key, value]` pairs.
fn ruby_to_h(pairs: &[Value]) -> Result<Map<String, Value>, Failure> {
    let mut map = Map::new();
    for pair in pairs {
        match pair {
            Value::Array(kv) if kv.len() == 2 => match &kv[0] {
                Value::String(k) => {
                    map.insert(k.clone(), kv[1].clone());
                }
                _ => return Err(Failure::new("TypeError", "a key Rust does not keep")),
            },
            _ => {
                return Err(Failure::new(
                    "TypeError",
                    "wrong element type (expected array)",
                ));
            }
        }
    }
    Ok(map)
}

/// `value.to_f` of a parsed JSON value (`NoMethodError` for what has no `to_f`).
fn ruby_to_f(value: &Value) -> Result<f64, Failure> {
    match value {
        Value::Null => Ok(0.0),
        Value::Number(n) => Ok(n.as_f64().unwrap_or(0.0)),
        Value::String(s) => Ok(super::bedrock::ruby_to_f(s)),
        _ => Err(Failure::new("NoMethodError", "undefined method 'to_f'")),
    }
}

/// `Integer(value, exception: false)`.
fn ruby_integer(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => n.as_i64().or_else(|| {
            n.as_f64()
                .filter(|f| f.is_finite() && f.abs() < 9.2e18)
                .map(|f| f.trunc() as i64)
        }),
        Value::String(s) => {
            let t = s.trim_matches(|c: char| c.is_ascii_whitespace());
            let (negative, digits) = match t.strip_prefix('-') {
                Some(rest) => (true, rest),
                None => (false, t.strip_prefix('+').unwrap_or(t)),
            };
            let (radix, digits) = match digits.get(..2).map(str::to_ascii_lowercase).as_deref() {
                Some("0x") => (16, &digits[2..]),
                Some("0b") => (2, &digits[2..]),
                Some("0o") => (8, &digits[2..]),
                _ if digits.len() > 1 && digits.starts_with('0') => (8, &digits[1..]),
                _ => (10, digits),
            };
            if digits.is_empty()
                || digits.starts_with('_')
                || digits.ends_with('_')
                || digits.contains("__")
            {
                return None;
            }
            let n = i64::from_str_radix(&digits.replace('_', ""), radix).ok()?;
            Some(if negative { -n } else { n })
        }
        _ => None,
    }
}

/// Ruby's `to_s` of a parsed JSON value.
fn ruby_to_s(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => ruby_inspect(other),
    }
}

/// Ruby 3.3's `inspect` of a parsed JSON value.
fn ruby_inspect(value: &Value) -> String {
    match value {
        Value::Null => "nil".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) if n.is_f64() => ruby_float(n.as_f64().unwrap_or(0.0)),
        Value::Number(n) => n.to_string(),
        Value::String(s) => {
            let mut out = String::from("\"");
            for c in s.chars() {
                match c {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    '\t' => out.push_str("\\t"),
                    '\r' => out.push_str("\\r"),
                    '\u{1b}' => out.push_str("\\e"),
                    '#' => out.push('#'),
                    c if (c as u32) < 0x20 || c == '\u{7f}' => {
                        out.push_str(&format!("\\x{:02X}", c as u32));
                    }
                    c => out.push(c),
                }
            }
            out.push('"');
            out
        }
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(ruby_inspect)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(k, v)| format!(
                    "{}=>{}",
                    ruby_inspect(&Value::from(k.as_str())),
                    ruby_inspect(v)
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// `String#lines`: each line with its `\n`.
fn ruby_lines(text: &str) -> Vec<String> {
    text.split_inclusive('\n').map(str::to_string).collect()
}

/// `String#strip`: ASCII whitespace and NUL at both ends.
fn ruby_strip(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_ascii_whitespace() || c == '\u{0b}' || c == '\0')
}

/// `blank?` of a parsed JSON value: nil, false, an empty or whitespace-only string, an empty
/// array or hash.
fn blank(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => true,
        Value::String(s) => !present(s),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
        _ => false,
    }
}

/// `String#present?`: not empty and not only `[[:space:]]`.
fn present(text: &str) -> bool {
    !text.chars().all(char::is_whitespace)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[test]
    fn reads_the_prompts() {
        let prompts = CoachPrompts::load(&|_| None).unwrap();
        assert_eq!(prompts.model, "us.anthropic.claude-sonnet-4-6");
        assert_eq!(prompts.sections.len(), 8);
        assert_eq!(prompts.levels, 4);
        assert!(
            prompts.instructions["scratch"]
                .as_str()
                .unwrap()
                .starts_with("You are Seera's CV coach.")
        );
    }

    #[test]
    fn encodes_as_active_support_does() {
        let value = json!({"a": "<b> & \u{2028}", "f": 1.0, "g": 0.5, "h": 1e20, "i": 3});
        assert_eq!(
            active_support_json(&value),
            r#"{"a":"\u003cb\u003e \u0026 \u2028","f":1.0,"g":0.5,"h":1.0e+20,"i":3}"#
        );
    }

    #[test]
    fn reads_integers_as_ruby_does() {
        assert_eq!(ruby_integer(&json!(2)), Some(2));
        assert_eq!(ruby_integer(&json!(1.9)), Some(1));
        assert_eq!(ruby_integer(&json!(" 12 ")), Some(12));
        assert_eq!(ruby_integer(&json!("0x1A")), Some(26));
        assert_eq!(ruby_integer(&json!("1_000")), Some(1000));
        assert_eq!(ruby_integer(&json!("010")), Some(8));
        assert_eq!(ruby_integer(&json!("1.5")), None);
        assert_eq!(ruby_integer(&json!(null)), None);
        assert_eq!(ruby_integer(&json!(true)), None);
    }

    #[test]
    fn renders_turns_as_ruby_llm_does() {
        let turns = vec![
            Turn::Text {
                role: "user".into(),
                content: "hi".into(),
            },
            Turn::Assistant {
                content: String::new(),
                calls: vec![("t1".into(), "next_step".into(), json!({}))],
            },
            Turn::ToolResult {
                id: "t1".into(),
                content: "skills".into(),
            },
        ];
        assert_eq!(
            render_turns(&turns),
            json!([
                {"role": "user", "content": [{"text": "hi"}]},
                {"role": "assistant", "content": [
                    {"toolUse": {"toolUseId": "t1", "name": "next_step", "input": {}}},
                    {"cachePoint": {"type": "default"}}
                ]},
                {"role": "user", "content": [{"toolResult": {"toolUseId": "t1", "content": [{"text": "skills"}]}}]}
            ])
        );
    }

    #[test]
    fn inspects_as_ruby_does() {
        assert_eq!(
            ruby_inspect(&json!({"a": [1, "x", null]})),
            r#"{"a"=>[1, "x", nil]}"#
        );
        assert_eq!(ruby_to_s(&json!(1.0)), "1.0");
        assert_eq!(
            judge_render(&json!([{"a": "x", "b": ["y", "z"]}, "w"])),
            "- x | y | z\n- w"
        );
        assert_eq!(judge_render(&json!("  ")), "(empty)");
    }

    #[test]
    fn reads_the_turn_arguments() {
        assert_eq!(turn_arguments(&[json!(3)]), Ok((3, None)));
        assert_eq!(turn_arguments(&[json!(3), Value::Null]), Ok((3, None)));
        assert_eq!(turn_arguments(&[json!(3), json!(9)]), Ok((3, Some(9))));
        assert!(turn_arguments(&[json!("3")]).is_err());
        assert!(turn_arguments(&[json!(3), json!(1.5)]).is_err());
        assert!(turn_arguments(&[]).is_err());
    }

    /// A chat with one user message at `age` seconds old and, when `answered`, the reply.
    pub(in crate::worker) async fn chat_with_turn(
        db: &sqlx::PgPool,
        user_id: i64,
        age: i64,
        answered: bool,
    ) -> (i64, i64) {
        let chat: i64 = sqlx::query_scalar(
            "INSERT INTO coach_chats (user_id, path, created_at, updated_at) \
             VALUES ($1, 'scratch', now(), now()) RETURNING id",
        )
        .bind(user_id)
        .fetch_one(db)
        .await
        .unwrap();
        let turn: i64 = sqlx::query_scalar(
            "INSERT INTO coach_messages (coach_chat_id, role, content, created_at, updated_at) \
             VALUES ($1, 'user', 'x', now() - make_interval(secs => $2), \
             now() - make_interval(secs => $2)) RETURNING id",
        )
        .bind(chat)
        .bind(age as f64)
        .fetch_one(db)
        .await
        .unwrap();
        if answered {
            sqlx::query(
                "INSERT INTO coach_messages (coach_chat_id, role, content, created_at, updated_at) \
                 VALUES ($1, 'assistant', 'y', now(), now())",
            )
            .bind(chat)
            .execute(db)
            .await
            .unwrap();
        }
        (chat, turn)
    }

    pub(in crate::worker) async fn turn_ended(db: &sqlx::PgPool, turn: i64) -> bool {
        sqlx::query_scalar("SELECT updated_at > created_at FROM coach_messages WHERE id = $1")
            .bind(turn)
            .fetch_one(db)
            .await
            .unwrap()
    }

    /// A charged turn whose job cannot run: ended and refunded once, however often it runs; a
    /// turn that got its reply is left alone.
    #[tokio::test]
    async fn an_unrunnable_turn_ends_and_refunds_once() {
        use crate::worker::jobs::tests::{charge, on_test_database, refunds, user};
        let Some(jobs) = on_test_database().await else {
            return;
        };
        let db = jobs.db.clone();
        let user_id = user(&db, 5).await;
        let (chat, turn) = chat_with_turn(&db, user_id, 5, false).await;
        charge(&db, user_id, &format!("coach_message:{turn}")).await;
        let failure = Failure::new(crate::worker::NOT_RUNNABLE, "not ready");
        let arguments = [json!(chat), json!(turn)];
        jobs.retries_exhausted("Coach::TurnJob", &arguments, &failure)
            .await;
        jobs.retries_exhausted("Coach::TurnJob", &arguments, &failure)
            .await;
        assert!(turn_ended(&db, turn).await);
        assert_eq!(
            refunds(&db, user_id).await,
            vec![format!("refund:coach_message:{turn}")]
        );
        let replies: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM coach_messages WHERE coach_chat_id = $1 AND role = 'assistant'",
        )
        .bind(chat)
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(replies, 0, "no reply saved");

        let other = user(&db, 5).await;
        let (chat, turn) = chat_with_turn(&db, other, 5, true).await;
        charge(&db, other, &format!("coach_message:{turn}")).await;
        jobs.retries_exhausted("Coach::TurnJob", &[json!(chat)], &failure)
            .await;
        assert!(!turn_ended(&db, turn).await);
        assert!(refunds(&db, other).await.is_empty());
    }
}
