//! Action Cable's `/cable` (actioncable 8.1.4 on Solid Cable 3.0.12, `actioncable-v1-json`), off
//! unless `RUST_ANYTHING_UNIT_CABLE=rust`:
//!
//! - The request: a `GET` WebSocket upgrade (`Connection: upgrade`, `Upgrade: websocket`,
//!   `Sec-WebSocket-Version: 13`, a key) whose `Origin` is `https://` and its `Host`
//!   (`allow_same_origin_as_host`, the request being HTTPS under `assume_ssl`). Anything else
//!   goes to Rails, which answers it as before (its 404 `Page not found` for another origin).
//! - The user: `ApplicationCable::Connection#connect`, `env["warden"].user`: the session
//!   cookie's Warden key, its salt checked (`rails_session::PgUsers::session_user`); no
//!   remember-me. Nobody: `{"type":"disconnect","reason":"unauthorized","reconnect":false}`,
//!   then a close (1000). A session or key Rust cannot read, or a database error: Rails.
//! - Then `{"type":"welcome"}`, `{"type":"ping","message":<unix time>}` every 3 seconds, and
//!   the client's commands, each JSON (`Subscriptions#execute_command`):
//!   - `subscribe`: the identifier (JSON text of an object) once; its `channel` is
//!     `Coach::ChatChannel` (`Coach::Chat.find_by(id: params[:chat_id], user: current_user)`:
//!     found, `stream_from("coach:<id>")` then `confirm_subscription`; none,
//!     `reject_subscription`) or `ApplicationCable::Channel` (confirmed, no stream), `::` in
//!     front or not. Another class: nothing.
//!   - `unsubscribe`: the subscription and its stream end; nothing is sent.
//!   - `message`, anything else, JSON that is not a command: nothing is sent.
//! - Each row Solid Cable holds for a stream (`listener`): `{"identifier":…,"message":…}`, the
//!   payload parsed and encoded again (`effects::as_json`).
//!
//! The frames are websocket-driver's (`websocket`). rust/README.md (Action Cable) lists what
//! differs from Rails; rust/fixtures/cable-cross-check compares the frames of both.

mod listener;
mod websocket;

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;

use crate::effects::{as_json, solid_cable};
use crate::original::{self, Original};
use crate::rails_session::{self, Keys, PgUsers, WardenUser};
use listener::{Delivery, Listener, Subscription};
use websocket::{Incoming, Stop};

/// Kill switch, off by default: `RUST_ANYTHING_UNIT_CABLE=rust` answers `/cable` in Rust; unset
/// or anything else leaves it to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_CABLE";

/// config.action_cable.mount_path's default.
pub const PATH: &str = "/cable";

/// Whether the switch's value turns the unit on.
pub fn opted_in(value: Option<&str>) -> bool {
    value == Some("rust")
}

/// The Ruby files this port follows, with the SHA-256 of each as it was ported.
const SOURCES: &[(&str, &str)] = &[
    (
        "app/channels/application_cable/connection.rb",
        "ed133743d080cf7ac8b73e8d2a5b1f819b9b5535b03b1caa5589ffa5a3e8c03d",
    ),
    (
        "app/channels/application_cable/channel.rb",
        "38d579eae4970bc9bb298cc8d4bfb0e4d6390d94e5d4e3068be6c8479c5551ed",
    ),
    (
        "packs/coach/app/channels/coach/chat_channel.rb",
        "21a293ee998a3204dc42fdff3fdcb9be0d92d6b3cc9a929b1d738cb7feba5d18",
    ),
    solid_cable::CONFIG,
];

/// The gems whose behaviour this follows, as Gemfile.lock pins them.
const GEMS: [&str; 3] = [
    "    actioncable (8.1.4)",
    "    solid_cable (3.0.12)",
    "    websocket-driver (0.8.0)",
];

/// `ActionCable::INTERNAL[:protocols]`.
const PROTOCOLS: [&str; 2] = ["actioncable-v1-json", "actioncable-unsupported"];

/// `ActionCable::Server::Base`'s heartbeat.
const PING_EVERY: Duration = Duration::from_secs(3);

/// How long a closing socket waits for the client's close.
const CLOSE_WAIT: Duration = Duration::from_secs(5);

const CHAT_SQL: &str = "SELECT \"coach_chats\".\"id\" FROM \"coach_chats\" \
     WHERE \"coach_chats\".\"id\" = $1 AND \"coach_chats\".\"user_id\" = $2 LIMIT 1";

pub struct Cable {
    keys: Keys,
    db: PgUsers,
    listener: Arc<Listener>,
}

impl Cable {
    /// `Err` when a file this port follows changed, or Action Cable is configured in a way it
    /// does not follow (`/cable` then stays with Rails).
    pub fn load(root: &Path, db: PgUsers, cable: PgPool) -> Result<Self, String> {
        as_ported(root)?;
        Ok(Self {
            keys: Keys::from_env()?,
            db,
            listener: Listener::new(cable),
        })
    }

    /// `env["warden"].user`'s id: `Some(None)` for nobody, `None` when Rails should decide.
    async fn user(&self, headers: &HeaderMap) -> Option<Option<i64>> {
        let now = SystemTime::now();
        let Some(raw) = rails_session::request_cookie(headers, rails_session::SESSION_COOKIE)
        else {
            return Some(None);
        };
        let session = match self
            .keys
            .read_encrypted(rails_session::SESSION_COOKIE, &raw, now)
        {
            // Unreadable: Rails starts an empty session.
            None => return Some(None),
            Some(read) => match read.value {
                Value::Object(session) => session,
                _ => return None,
            },
        };
        if !session.contains_key(rails_session::WARDEN_USER_KEY) {
            return Some(None);
        }
        let user = WardenUser::from_session(&session)?;
        match self.db.session_user(&user).await {
            Ok(found) => Some(found.map(|user| user.id)),
            Err(why) => {
                eprintln!("front door: {SWITCH}: reading the user: {why}");
                None
            }
        }
    }
}

/// `Err` when a file this port follows changed, or Action Cable is configured in a way this does
/// not follow.
fn as_ported(root: &Path) -> Result<(), String> {
    for (path, digest) in SOURCES {
        let bytes = std::fs::read(root.join(path)).map_err(|e| format!("{path}: {e}"))?;
        let found: String = Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if found != *digest {
            return Err(format!("{path} changed since it was ported ({found})"));
        }
    }
    let read =
        |path: &str| std::fs::read_to_string(root.join(path)).map_err(|e| format!("{path}: {e}"));
    let lock = read("Gemfile.lock")?;
    if let Some(gem) = GEMS
        .iter()
        .find(|gem| !lock.lines().any(|line| line == **gem))
    {
        return Err(format!("Gemfile.lock: not{gem}"));
    }
    let production = read("config/environments/production.rb")?;
    if !production
        .lines()
        .any(|line| line.trim() == "config.assume_ssl = true")
    {
        return Err("config/environments/production.rb: assume_ssl is not on".into());
    }
    for path in ["config/application.rb", "config/environments/production.rb"] {
        let configured = read(path)?.lines().any(|line| {
            let line = line.trim_start();
            !line.starts_with('#') && line.contains("action_cable.")
        });
        if configured {
            return Err(format!("{path} configures Action Cable"));
        }
    }
    Ok(())
}

/// What the handshake asked for, when Rust answers it.
struct Handshake {
    accept: String,
    protocol: Option<&'static str>,
}

impl Handshake {
    /// `websocket.possible? && allow_request_origin?`, as Rails sees the request through
    /// Thruster and the front door: `None` sends it to Rails.
    fn read(req: &Request) -> Option<Self> {
        if req.method() != Method::GET {
            return None;
        }
        let headers = req.headers();
        let one = |name: &str| -> Option<&str> {
            let mut values = headers.get_all(name).iter();
            let value = values.next()?;
            if values.next().is_some() {
                return None;
            }
            value.to_str().ok()
        };
        let upgrade = headers
            .get_all(header::CONNECTION)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .any(|token| token.trim().eq_ignore_ascii_case("upgrade"));
        if !upgrade || !one("upgrade")?.eq_ignore_ascii_case("websocket") {
            return None;
        }
        if one("sec-websocket-version")? != "13" {
            return None;
        }
        let key = one("sec-websocket-key")?;
        let host = one("host")?;
        if one("origin")? != format!("https://{host}") {
            return None;
        }
        let offered: Vec<&str> = headers
            .get_all("sec-websocket-protocol")
            .iter()
            .map(|v| v.to_str().ok())
            .collect::<Option<_>>()?;
        let protocol = if offered.is_empty() {
            None
        } else {
            websocket::pick_protocol(&offered.join(", "), &PROTOCOLS)
        };
        Some(Self {
            accept: websocket::accept(key),
            protocol,
        })
    }

    fn response(&self) -> Response {
        let mut response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
        let headers = response.headers_mut();
        headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
        headers.insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
        if let Ok(accept) = HeaderValue::from_str(&self.accept) {
            headers.insert(header::SEC_WEBSOCKET_ACCEPT, accept);
        }
        if let Some(protocol) = self.protocol {
            headers.insert(
                header::SEC_WEBSOCKET_PROTOCOL,
                HeaderValue::from_static(protocol),
            );
        }
        response
    }
}

pub async fn serve(
    cable: Arc<Cable>,
    State(original): State<Original>,
    mut req: Request,
) -> Response {
    let Some(handshake) = Handshake::read(&req) else {
        return original::fallback("cable", "not-a-handshake", State(original), req).await;
    };
    let Some(user) = cable.user(req.headers()).await else {
        return original::fallback("cable", "no-user", State(original), req).await;
    };
    let Some(on_upgrade) = req.extensions_mut().remove::<hyper::upgrade::OnUpgrade>() else {
        return original::fallback("cable", "no-upgrade", State(original), req).await;
    };
    tokio::spawn(async move {
        match on_upgrade.await {
            Ok(upgraded) => {
                let (reader, writer) = tokio::io::split(TokioIo::new(upgraded));
                Connection::new(cable, user, writer).run(reader).await;
            }
            Err(why) => eprintln!("front door: {SWITCH}: upgrade: {why}"),
        }
    });
    handshake.response()
}

/// What `subscribe`'s `params[:chat_id]` finds, as `find_by(id:)` casts it for the bigint
/// column (`ActiveModel::Type::Integer#serialize`, a value out of range matching nothing).
#[derive(Debug, PartialEq, Eq)]
enum ChatId {
    /// This id.
    Id(i64),
    /// No row can match (`nil`, a boolean, a hash, a string that is not a number, out of
    /// range): rejected.
    Nothing,
    /// An array, which Rails looks the chat up among (each value cast its own way): Rust sends
    /// nothing (rust/README.md, Action Cable).
    Unsupported,
}

impl ChatId {
    fn cast(value: Option<&Value>) -> Self {
        match value {
            None | Some(Value::Null | Value::Bool(_) | Value::Object(_)) => Self::Nothing,
            Some(Value::Number(n)) => match (n.as_i64(), n.as_u64(), n.as_f64()) {
                (Some(id), _, _) => Self::Id(id),
                (None, Some(_), _) => Self::Nothing,
                // `Float#to_i`, in range.
                (None, None, Some(f)) => {
                    let whole = f.trunc();
                    if (-9.223_372_036_854_776e18..9.223_372_036_854_776e18).contains(&whole) {
                        Self::Id(whole as i64)
                    } else {
                        Self::Nothing
                    }
                }
                (None, None, None) => Self::Nothing,
            },
            Some(Value::String(text)) => ruby_to_i(text).map_or(Self::Nothing, Self::Id),
            Some(Value::Array(_)) => Self::Unsupported,
        }
    }
}

/// `String#to_i` when it is a bigint: leading whitespace, a sign, digits with single
/// underscores between them. `None` for no number (`non_numeric_string?`) or one out of range.
fn ruby_to_i(text: &str) -> Option<i64> {
    let rest = text.trim_start_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r']);
    let (negative, rest) = match rest.as_bytes().first() {
        Some(b'-') => (true, &rest[1..]),
        Some(b'+') => (false, &rest[1..]),
        _ => (false, rest),
    };
    let bytes = rest.as_bytes();
    if !bytes.first().is_some_and(u8::is_ascii_digit) {
        return None;
    }
    let mut value: i128 = 0;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            d @ b'0'..=b'9' => {
                value = value * 10 + i128::from(d - b'0');
                if value > i128::from(i64::MAX) + 1 {
                    return None;
                }
            }
            b'_' if bytes.get(i + 1).is_some_and(u8::is_ascii_digit) => {}
            _ => break,
        }
        i += 1;
    }
    let value = if negative { -value } else { value };
    i64::try_from(value).ok()
}

/// The channel classes `safe_constantize` finds for this app (`ActionCable::Channel::Base >`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Channel {
    Chat,
    Application,
}

impl Channel {
    fn named(name: &str) -> Option<Self> {
        match name.strip_prefix("::").unwrap_or(name) {
            "Coach::ChatChannel" => Some(Self::Chat),
            "ApplicationCable::Channel" => Some(Self::Application),
            _ => None,
        }
    }
}

/// What the socket sends after a command.
#[derive(Debug, PartialEq, Eq)]
enum Reply {
    Nothing,
    Confirm(String),
    Reject(String),
}

struct Connection<W> {
    cable: Arc<Cable>,
    user: Option<i64>,
    writer: W,
    /// The subscriptions by identifier; `None` for one without a stream.
    subscriptions: HashMap<String, Option<Subscription>>,
    to: mpsc::UnboundedSender<Delivery>,
    deliveries: mpsc::UnboundedReceiver<Delivery>,
}

enum Event {
    Read(Result<Incoming, Stop>),
    Delivery(Delivery),
    Ping,
}

impl<W: AsyncWrite + Unpin> Connection<W> {
    fn new(cable: Arc<Cable>, user: Option<i64>, writer: W) -> Self {
        let (to, deliveries) = mpsc::unbounded_channel();
        Self {
            cable,
            user,
            writer,
            subscriptions: HashMap::new(),
            to,
            deliveries,
        }
    }

    async fn run<R: AsyncRead + Unpin + Send + 'static>(mut self, reader: R) {
        let (read_to, mut reads) = mpsc::unbounded_channel();
        let mut reader = websocket::Reader::new(reader);
        let reading = tokio::spawn(async move {
            loop {
                let next = reader.read().await;
                let stop = next.is_err() || matches!(next, Ok(Incoming::Close(..)));
                if read_to.send(next).is_err() || stop {
                    return;
                }
            }
        });
        self.serve(&mut reads).await;
        reading.abort();
    }

    async fn serve(&mut self, reads: &mut mpsc::UnboundedReceiver<Result<Incoming, Stop>>) {
        if self.user.is_none() {
            let unauthorized = r#"{"type":"disconnect","reason":"unauthorized","reconnect":false}"#;
            if websocket::write_text(&mut self.writer, unauthorized)
                .await
                .is_ok()
            {
                self.close(reads, websocket::NORMAL, b"").await;
            }
            return;
        }
        if websocket::write_text(&mut self.writer, r#"{"type":"welcome"}"#)
            .await
            .is_err()
        {
            return;
        }
        let start = tokio::time::Instant::now() + PING_EVERY;
        let mut pings = tokio::time::interval_at(start, PING_EVERY);
        loop {
            let event = tokio::select! {
                read = reads.recv() => Event::Read(read.unwrap_or(Err(Stop::Gone))),
                Some(delivery) = self.deliveries.recv() => Event::Delivery(delivery),
                _ = pings.tick() => Event::Ping,
            };
            let written = match event {
                Event::Ping => {
                    let now = SystemTime::now()
                        .duration_since(SystemTime::UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs());
                    let ping = format!(r#"{{"type":"ping","message":{now}}}"#);
                    websocket::write_text(&mut self.writer, &ping).await
                }
                Event::Delivery(delivery) => match stream_frame(&delivery) {
                    Some(frame) => websocket::write_text(&mut self.writer, &frame).await,
                    None => Ok(()),
                },
                Event::Read(Ok(Incoming::Text(text))) => match self.command(&text).await {
                    Reply::Nothing => Ok(()),
                    Reply::Confirm(id) => self.reply(&id, "confirm_subscription").await,
                    Reply::Reject(id) => self.reply(&id, "reject_subscription").await,
                },
                Event::Read(Ok(Incoming::Ping(data))) => {
                    websocket::write_pong(&mut self.writer, &data).await
                }
                Event::Read(Ok(Incoming::Binary | Incoming::Pong)) => Ok(()),
                Event::Read(Ok(Incoming::Close(code, reason))) => {
                    let _ = websocket::write_close(&mut self.writer, code, &reason).await;
                    return;
                }
                Event::Read(Err(Stop::Fail(code))) => {
                    let _ = websocket::write_close(&mut self.writer, code, b"").await;
                    return;
                }
                Event::Read(Err(Stop::Gone)) => return,
            };
            if written.is_err() {
                return;
            }
        }
    }

    /// The server's close: sent, then the client's awaited a while.
    async fn close(
        &mut self,
        reads: &mut mpsc::UnboundedReceiver<Result<Incoming, Stop>>,
        code: u16,
        reason: &[u8],
    ) {
        if websocket::write_close(&mut self.writer, code, reason)
            .await
            .is_err()
        {
            return;
        }
        let _ = tokio::time::timeout(CLOSE_WAIT, async {
            while let Some(Ok(read)) = reads.recv().await {
                if matches!(read, Incoming::Close(..)) {
                    return;
                }
            }
        })
        .await;
    }

    async fn reply(&mut self, identifier: &str, kind: &str) -> std::io::Result<()> {
        let frame = as_json::encode(&json!({ "identifier": identifier, "type": kind }));
        websocket::write_text(&mut self.writer, &frame).await
    }

    /// `Subscriptions#execute_command`.
    async fn command(&mut self, text: &str) -> Reply {
        let Ok(Value::Object(data)) = serde_json::from_str::<Value>(text) else {
            return Reply::Nothing;
        };
        match data.get("command").and_then(Value::as_str) {
            Some("subscribe") => match data.get("identifier") {
                Some(Value::String(identifier)) => self.subscribe(identifier).await,
                _ => Reply::Nothing,
            },
            Some("unsubscribe") => {
                if let Some(Value::String(identifier)) = data.get("identifier") {
                    self.subscriptions.remove(identifier);
                }
                Reply::Nothing
            }
            _ => Reply::Nothing,
        }
    }

    /// `Subscriptions#add`, then the channel's `subscribe_to_channel`.
    async fn subscribe(&mut self, identifier: &str) -> Reply {
        let Ok(Value::Object(params)) = serde_json::from_str::<Value>(identifier) else {
            return Reply::Nothing;
        };
        if self.subscriptions.contains_key(identifier) {
            return Reply::Nothing;
        }
        let Some(Value::String(name)) = params.get("channel") else {
            return Reply::Nothing;
        };
        let Some(channel) = Channel::named(name) else {
            return Reply::Nothing;
        };
        if channel == Channel::Application {
            self.subscriptions.insert(identifier.to_string(), None);
            return Reply::Confirm(identifier.to_string());
        }
        let user = self.user.unwrap_or_default();
        let id = match ChatId::cast(params.get("chat_id")) {
            ChatId::Nothing => return Reply::Reject(identifier.to_string()),
            ChatId::Unsupported => return Reply::Nothing,
            ChatId::Id(id) => id,
        };
        let found: Result<Option<i64>, sqlx::Error> = sqlx::query_scalar(CHAT_SQL)
            .bind(id)
            .bind(user)
            .fetch_optional(self.cable.db.pool())
            .await;
        let chat = match found {
            Ok(Some(chat)) => chat,
            Ok(None) => return Reply::Reject(identifier.to_string()),
            Err(why) => {
                eprintln!("front door: {SWITCH}: finding the chat: {why}");
                self.subscriptions.insert(identifier.to_string(), None);
                return Reply::Nothing;
            }
        };
        let subscribed = self
            .cable
            .listener
            .subscribe(format!("coach:{chat}"), identifier.into(), self.to.clone())
            .await;
        match subscribed {
            Ok(subscription) => {
                self.subscriptions
                    .insert(identifier.to_string(), Some(subscription));
                Reply::Confirm(identifier.to_string())
            }
            Err(why) => {
                eprintln!("front door: {SWITCH}: subscribing: {why}");
                self.subscriptions.insert(identifier.to_string(), None);
                Reply::Nothing
            }
        }
    }
}

/// The default stream handler: the payload decoded, then sent as the message (`None` for a
/// payload that is not JSON, which Rails logs).
fn stream_frame(delivery: &Delivery) -> Option<String> {
    let message: Value = serde_json::from_str(&delivery.payload).ok()?;
    Some(as_json::encode(
        &json!({ "identifier": &*delivery.identifier, "message": message }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_ids_as_active_model_casts_them() {
        let cast = |json: &str| ChatId::cast(Some(&serde_json::from_str(json).unwrap()));
        assert_eq!(cast("12"), ChatId::Id(12));
        assert_eq!(cast(r#""12""#), ChatId::Id(12));
        assert_eq!(cast(r#"" +1_2abc""#), ChatId::Id(12));
        assert_eq!(cast(r#""1__2""#), ChatId::Id(1));
        assert_eq!(cast(r#""-3""#), ChatId::Id(-3));
        assert_eq!(cast(r#""abc""#), ChatId::Nothing);
        assert_eq!(cast(r#""+ 1""#), ChatId::Nothing);
        assert_eq!(cast(r#""99999999999999999999""#), ChatId::Nothing);
        assert_eq!(cast("18446744073709551615"), ChatId::Nothing);
        assert_eq!(cast("null"), ChatId::Nothing);
        assert_eq!(ChatId::cast(None), ChatId::Nothing);
        assert_eq!(cast("12.0"), ChatId::Id(12));
        assert_eq!(cast("12.7"), ChatId::Id(12));
        assert_eq!(cast("-0.5"), ChatId::Id(0));
        assert_eq!(cast("1e300"), ChatId::Nothing);
        assert_eq!(cast("100000000000000000000"), ChatId::Nothing);
        assert_eq!(cast("true"), ChatId::Nothing);
        assert_eq!(cast(r#"{"a":1}"#), ChatId::Nothing);
        assert_eq!(cast("[12]"), ChatId::Unsupported);
    }

    #[test]
    fn channels_safe_constantize_finds() {
        assert_eq!(Channel::named("Coach::ChatChannel"), Some(Channel::Chat));
        assert_eq!(Channel::named("::Coach::ChatChannel"), Some(Channel::Chat));
        assert_eq!(
            Channel::named("ApplicationCable::Channel"),
            Some(Channel::Application)
        );
        assert_eq!(Channel::named("ActionCable::Channel::Base"), None);
        assert_eq!(Channel::named("coach::chatchannel"), None);
    }

    #[test]
    fn only_rust_turns_it_on() {
        assert!(opted_in(Some("rust")));
        assert!(!opted_in(None));
        assert!(!opted_in(Some("original")));
        assert!(!opted_in(Some("on")));
    }

    #[test]
    fn stream_frames_encode_the_payload_again() {
        let delivery = Delivery {
            identifier: r#"{"channel":"Coach::ChatChannel","chat_id":1}"#.into(),
            payload: r#"{"type":"chunk","text":"<b>","n":1.0}"#.into(),
        };
        assert_eq!(
            stream_frame(&delivery).unwrap(),
            r#"{"identifier":"{\"channel\":\"Coach::ChatChannel\",\"chat_id\":1}","message":{"type":"chunk","text":"\u003cb\u003e","n":1.0}}"#
        );
        let broken = Delivery {
            identifier: "x".into(),
            payload: "not json".into(),
        };
        assert_eq!(stream_frame(&broken), None);
    }

    #[test]
    fn the_sources_are_as_ported() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        as_ported(&root).unwrap();
    }
}
