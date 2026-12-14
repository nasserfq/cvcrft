//! The server side of RFC 6455 as Action Cable's websocket-driver (0.8, `Driver.rack`, no
//! extensions) speaks it: the handshake's `Sec-WebSocket-Accept` and protocol, client frames
//! read (masked, fragments joined, text checked as UTF-8, at most `MAX_LENGTH` bytes), pings
//! answered, a close echoed, and unmasked text and close frames written.

use base64::Engine as _;
use sha1::{Digest, Sha1};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// RFC 6455's GUID for `Sec-WebSocket-Accept`.
const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
/// websocket-driver's default `max_length`, 2^26 - 1.
pub const MAX_LENGTH: u64 = (1 << 26) - 1;

/// websocket-driver's close codes.
pub const NORMAL: u16 = 1000;
pub const PROTOCOL_ERROR: u16 = 1002;
pub const UNACCEPTABLE: u16 = 1003;
pub const ENCODING_ERROR: u16 = 1007;
pub const TOO_LARGE: u16 = 1009;

/// `Hybi.generate_accept`: the key with the GUID, SHA-1, base64.
pub fn accept(key: &str) -> String {
    let digest = Sha1::digest(format!("{key}{GUID}").as_bytes());
    base64::engine::general_purpose::STANDARD.encode(digest)
}

/// The protocol websocket-driver picks: the client's list (`Sec-WebSocket-Protocol`, split on
/// commas and the spaces around them), the first one the server supports.
pub fn pick_protocol<'a>(offered: &str, supported: &[&'a str]) -> Option<&'a str> {
    let parts: Vec<&str> = offered.split(',').collect();
    let last = parts.len().saturating_sub(1);
    parts.iter().enumerate().find_map(|(i, part)| {
        let mut part = *part;
        if i > 0 {
            part = part.trim_start_matches(' ');
        }
        if i < last {
            part = part.trim_end_matches(' ');
        }
        supported.iter().find(|s| **s == part).copied()
    })
}

/// A message from the client.
#[derive(Debug, PartialEq, Eq)]
pub enum Incoming {
    Text(String),
    /// Binary data: Action Cable logs it and drops it.
    Binary,
    Ping(Vec<u8>),
    Pong,
    /// The client's close: the code to echo (1000 without one) and its reason.
    Close(u16, Vec<u8>),
}

/// Why reading stopped: the connection is gone, or the client broke the protocol (the close
/// code websocket-driver answers with).
#[derive(Debug, PartialEq, Eq)]
pub enum Stop {
    Gone,
    Fail(u16),
}

/// The client's side of the socket, with the message it is in the middle of (a control frame
/// may come between a message's fragments).
pub struct Reader<R> {
    inner: R,
    message: Option<(u8, Vec<u8>)>,
}

impl<R: AsyncRead + Unpin> Reader<R> {
    pub fn new(inner: R) -> Self {
        Self {
            inner,
            message: None,
        }
    }

    /// Reads frames until one whole message (or a control frame) is in.
    pub async fn read(&mut self) -> Result<Incoming, Stop> {
        let Self {
            inner: reader,
            message,
        } = self;
        loop {
            let mut head = [0u8; 2];
            reader.read_exact(&mut head).await.map_err(|_| Stop::Gone)?;
            let fin = head[0] & 0x80 != 0;
            let rsv = head[0] & 0x70;
            let opcode = head[0] & 0x0f;
            let masked = head[1] & 0x80 != 0;
            let mut length = u64::from(head[1] & 0x7f);
            let control = opcode & 0x08 != 0;
            // In websocket-driver's order: reserved bits, opcode, fragmented control frame, a new
            // message inside another, masking, then the lengths.
            if rsv != 0 || !matches!(opcode, 0x0..=0x2 | 0x8..=0xa) || (control && !fin) {
                return Err(Stop::Fail(PROTOCOL_ERROR));
            }
            if message.is_some() && matches!(opcode, 0x1 | 0x2) {
                return Err(Stop::Fail(PROTOCOL_ERROR));
            }
            if !masked {
                return Err(Stop::Fail(UNACCEPTABLE));
            }
            if length == 126 {
                let mut bytes = [0u8; 2];
                reader
                    .read_exact(&mut bytes)
                    .await
                    .map_err(|_| Stop::Gone)?;
                length = u64::from(u16::from_be_bytes(bytes));
            } else if length == 127 {
                let mut bytes = [0u8; 8];
                reader
                    .read_exact(&mut bytes)
                    .await
                    .map_err(|_| Stop::Gone)?;
                length = u64::from_be_bytes(bytes);
            }
            if control && length > 125 {
                return Err(Stop::Fail(PROTOCOL_ERROR));
            }
            let so_far = message.as_ref().map_or(0, |(_, data)| data.len() as u64);
            if so_far + length > MAX_LENGTH {
                return Err(Stop::Fail(TOO_LARGE));
            }
            let mut mask = [0u8; 4];
            reader.read_exact(&mut mask).await.map_err(|_| Stop::Gone)?;
            let mut payload = vec![0u8; length as usize];
            reader
                .read_exact(&mut payload)
                .await
                .map_err(|_| Stop::Gone)?;
            for (i, byte) in payload.iter_mut().enumerate() {
                *byte ^= mask[i % 4];
            }
            match opcode {
                0x8 => return close(payload),
                0x9 => return Ok(Incoming::Ping(payload)),
                0xa => return Ok(Incoming::Pong),
                0x0 => match message.as_mut() {
                    Some((_, data)) => data.extend_from_slice(&payload),
                    None => return Err(Stop::Fail(PROTOCOL_ERROR)),
                },
                _ => *message = Some((opcode, payload)),
            }
            if fin {
                let (opcode, data) = message.take().expect("a started message");
                return match opcode {
                    0x1 => String::from_utf8(data)
                        .map(Incoming::Text)
                        .map_err(|_| Stop::Fail(ENCODING_ERROR)),
                    _ => Ok(Incoming::Binary),
                };
            }
        }
    }
}

/// websocket-driver's `handle_close`: the client's code echoed when it is one a client may send
/// (1000-1003, 1007-1011, 3000-4999), 1000 without one, 1002 for anything else or a reason that
/// is not UTF-8.
fn close(payload: Vec<u8>) -> Result<Incoming, Stop> {
    if payload.is_empty() {
        return Ok(Incoming::Close(NORMAL, Vec::new()));
    }
    if payload.len() < 2 {
        return Ok(Incoming::Close(PROTOCOL_ERROR, Vec::new()));
    }
    let code = u16::from_be_bytes([payload[0], payload[1]]);
    let reason = payload[2..].to_vec();
    let allowed = matches!(code, 1000..=1003 | 1007..=1011 | 3000..=4999);
    if !allowed || std::str::from_utf8(&reason).is_err() {
        return Ok(Incoming::Close(PROTOCOL_ERROR, reason));
    }
    Ok(Incoming::Close(code, reason))
}

/// One unmasked frame, as a server writes it.
fn frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 10);
    out.push(0x80 | opcode);
    match payload.len() {
        n if n < 126 => out.push(n as u8),
        n if n <= usize::from(u16::MAX) => {
            out.push(126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            out.push(127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    out.extend_from_slice(payload);
    out
}

pub async fn write_text<W: AsyncWrite + Unpin>(writer: &mut W, text: &str) -> std::io::Result<()> {
    writer.write_all(&frame(0x1, text.as_bytes())).await?;
    writer.flush().await
}

pub async fn write_pong<W: AsyncWrite + Unpin>(writer: &mut W, data: &[u8]) -> std::io::Result<()> {
    writer.write_all(&frame(0xa, data)).await?;
    writer.flush().await
}

pub async fn write_close<W: AsyncWrite + Unpin>(
    writer: &mut W,
    code: u16,
    reason: &[u8],
) -> std::io::Result<()> {
    let mut payload = code.to_be_bytes().to_vec();
    payload.extend_from_slice(reason);
    writer.write_all(&frame(0x8, &payload)).await?;
    writer.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame as a client sends it, masked.
    fn client(first: u8, payload: &[u8]) -> Vec<u8> {
        let mask = [1u8, 2, 3, 4];
        let mut out = vec![first];
        match payload.len() {
            n if n < 126 => out.push(0x80 | n as u8),
            n => {
                out.push(0x80 | 126);
                out.extend_from_slice(&(n as u16).to_be_bytes());
            }
        }
        out.extend_from_slice(&mask);
        out.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        out
    }

    async fn read_all(bytes: Vec<u8>) -> Vec<Result<Incoming, Stop>> {
        let mut reader = Reader::new(bytes.as_slice());
        let mut out = Vec::new();
        loop {
            let next = reader.read().await;
            let stop = next.is_err();
            out.push(next);
            if stop {
                return out;
            }
        }
    }

    #[test]
    fn accept_is_rfc_6455s_example() {
        assert_eq!(
            accept("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn picks_the_clients_first_supported_protocol() {
        let supported = ["actioncable-v1-json", "actioncable-unsupported"];
        assert_eq!(
            pick_protocol("actioncable-v1-json, actioncable-unsupported", &supported),
            Some("actioncable-v1-json")
        );
        assert_eq!(
            pick_protocol(
                "x , actioncable-unsupported,actioncable-v1-json",
                &supported
            ),
            Some("actioncable-unsupported")
        );
        assert_eq!(pick_protocol("x, y", &supported), None);
    }

    #[tokio::test]
    async fn reads_messages_fragments_and_control_frames() {
        let mut bytes = client(0x81, "héllo".as_bytes());
        bytes.extend(client(0x01, b"ab"));
        bytes.extend(client(0x89, b"p"));
        bytes.extend(client(0x80, b"cd"));
        bytes.extend(client(0x82, &[0, 1]));
        bytes.extend(client(0x81, &[b'x'; 300]));
        bytes.extend(client(0x88, &[0x03, 0xe9, b'o', b'k']));
        assert_eq!(
            read_all(bytes).await,
            vec![
                Ok(Incoming::Text("héllo".into())),
                Ok(Incoming::Ping(b"p".to_vec())),
                Ok(Incoming::Text("abcd".into())),
                Ok(Incoming::Binary),
                Ok(Incoming::Text("x".repeat(300))),
                Ok(Incoming::Close(1001, b"ok".to_vec())),
                Err(Stop::Gone),
            ]
        );
    }

    #[tokio::test]
    async fn refuses_what_websocket_driver_refuses() {
        let unmasked = vec![0x81, 0x01, b'a'];
        assert_eq!(
            read_all(unmasked).await,
            vec![Err(Stop::Fail(UNACCEPTABLE))]
        );
        let bad_utf8 = client(0x81, &[0xff]);
        assert_eq!(
            read_all(bad_utf8).await,
            vec![Err(Stop::Fail(ENCODING_ERROR))]
        );
        let orphan = client(0x80, b"a");
        assert_eq!(
            read_all(orphan).await,
            vec![Err(Stop::Fail(PROTOCOL_ERROR))]
        );
        let opcode = client(0x83, b"a");
        assert_eq!(
            read_all(opcode).await,
            vec![Err(Stop::Fail(PROTOCOL_ERROR))]
        );
        let reserved = client(0x88, &[0x03, 0xec]);
        assert_eq!(
            read_all(reserved).await[0],
            Ok(Incoming::Close(PROTOCOL_ERROR, Vec::new()))
        );
    }

    #[tokio::test]
    async fn writes_server_frames() {
        let mut out = Vec::new();
        write_text(&mut out, "hi").await.unwrap();
        write_close(&mut out, NORMAL, b"").await.unwrap();
        assert_eq!(out, vec![0x81, 2, b'h', b'i', 0x88, 2, 0x03, 0xe8]);
        let mut long = Vec::new();
        write_text(&mut long, &"y".repeat(200)).await.unwrap();
        assert_eq!(&long[..4], &[0x81, 126, 0, 200]);
    }
}
