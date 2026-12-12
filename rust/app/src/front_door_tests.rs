//! The front door over real sockets: a client, the router, and a stand-in for Rails.

use std::net::SocketAddr;

use axum::Router;
use axum::extract::Request;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::original::Original;
use crate::units;

/// A stand-in for Rails that answers every request with what it received: the request line, then
/// each header as `name: value`, in order.
async fn echo_upstream() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let address = listener.local_addr().expect("an address");
    let echo = Router::new().fallback(|req: Request| async move {
        let mut seen = format!("{} {}\n", req.method(), req.uri());
        for (name, value) in req.headers() {
            seen.push_str(&format!(
                "{name}: {}\n",
                String::from_utf8_lossy(value.as_bytes())
            ));
        }
        seen
    });
    tokio::spawn(async move { axum::serve(listener, echo).await });
    format!("http://{address}")
}

/// The front door on a port of its own, in front of `base`, with each unit as `on` says.
async fn front_door(base: String, on: fn(&str) -> bool) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let address = listener.local_addr().expect("an address");
    let app = units::router_with(on).with_state(Original::at(base));
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
    });
    address
}

/// Sends `request` as is and returns the whole answer.
async fn send(address: SocketAddr, request: &str) -> String {
    let mut stream = TcpStream::connect(address).await.expect("connecting");
    stream.write_all(request.as_bytes()).await.expect("sending");
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await.expect("reading");
    String::from_utf8_lossy(&answer).into_owned()
}

fn all_on(_: &str) -> bool {
    true
}

fn all_original(_: &str) -> bool {
    false
}

#[tokio::test]
async fn forwards_headers_as_received_and_appends_the_peer_to_x_forwarded_for() {
    let door = front_door(echo_upstream().await, all_on).await;
    let answer = send(
        door,
        "GET /jobs?locale=en HTTP/1.1\r\n\
         Host: cvcrft.com\r\n\
         X-Forwarded-For: 162.158.1.1\r\n\
         X-Forwarded-Proto: https\r\n\
         X-Forwarded-Host: cvcrft.com\r\n\
         CF-Connecting-IP: 203.0.113.7\r\n\
         Client-IP: 198.51.100.9\r\n\
         Cookie: locale=en\r\n\
         User-Agent: test\r\n\
         Connection: close\r\n\r\n",
    )
    .await;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    let body = answer.split("\r\n\r\n").nth(1).expect("a body");
    assert!(body.contains("GET /jobs?locale=en\n"), "{body}");
    assert!(body.contains("\nhost: cvcrft.com\n"), "{body}");
    assert!(
        body.contains("\nx-forwarded-for: 162.158.1.1, 127.0.0.1\n"),
        "{body}"
    );
    assert!(body.contains("\nx-forwarded-proto: https\n"), "{body}");
    assert!(body.contains("\nx-forwarded-host: cvcrft.com\n"), "{body}");
    assert!(body.contains("\ncf-connecting-ip: 203.0.113.7\n"), "{body}");
    // Rails drops Client-IP itself (lib/strip_client_ip_header.rb): the front door passes it on.
    assert!(body.contains("\nclient-ip: 198.51.100.9\n"), "{body}");
    assert!(body.contains("\ncookie: locale=en\n"), "{body}");
    assert!(body.contains("\nuser-agent: test\n"), "{body}");
    assert_eq!(body.matches("x-forwarded-for").count(), 1, "{body}");
    assert!(!body.contains("forwarded:"), "{body}");
    assert!(!body.contains("\nconnection:"), "{body}");
}

#[tokio::test]
async fn joins_several_x_forwarded_for_lines_and_adds_one_when_there_is_none() {
    let door = front_door(echo_upstream().await, all_on).await;
    let answer = send(
        door,
        "GET / HTTP/1.1\r\nHost: a\r\n\
         X-Forwarded-For: 203.0.113.7\r\n\
         X-Forwarded-For: 172.18.0.2, 10.0.0.1\r\n\
         Connection: close\r\n\r\n",
    )
    .await;
    assert!(
        answer.contains("\nx-forwarded-for: 203.0.113.7, 172.18.0.2, 10.0.0.1, 127.0.0.1\n"),
        "{answer}"
    );
    let answer = send(
        door,
        "GET / HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(
        answer.contains("\nx-forwarded-for: 127.0.0.1\n"),
        "{answer}"
    );
}

#[tokio::test]
async fn answers_the_trailing_slash_redirect_itself() {
    let door = front_door(echo_upstream().await, all_on).await;
    let answer = send(
        door,
        "GET /cv-templates/?locale=en HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(answer.starts_with("HTTP/1.1 301"), "{answer}");
    assert!(
        answer.contains("\r\nlocation: /cv-templates?locale=en\r\n"),
        "{answer}"
    );
    assert!(
        answer.contains("\r\ncontent-type: text/html\r\n"),
        "{answer}"
    );
    assert!(!answer.contains("\r\nvary:"), "Thruster adds it: {answer}");
    assert!(answer.ends_with("\r\n\r\n"), "an empty body: {answer}");
    let answer = send(
        door,
        "POST /jobs/ HTTP/1.1\r\nHost: a\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(
        answer.contains("POST /jobs/\n"),
        "Rails answers a POST: {answer}"
    );
}

#[tokio::test]
async fn kill_switch_sends_the_trailing_slash_back_to_rails() {
    let door = front_door(echo_upstream().await, all_original).await;
    let answer = send(
        door,
        "GET /jobs/ HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert!(answer.contains("GET /jobs/\n"), "{answer}");
}

#[tokio::test]
async fn answers_the_sitemap_and_robots_txt_itself_gzip_or_not() {
    let door = front_door(echo_upstream().await, all_on).await;
    let answer = send(
        door,
        "GET /sitemap.xml HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert!(
        answer.contains("\r\ncontent-type: application/xml; charset=utf-8\r\n"),
        "{answer}"
    );
    assert!(answer.contains("<loc>https://cvcrft.com/jobs/riyadh</loc>"));
    let answer = send(
        door,
        "GET /sitemap.xml HTTP/1.1\r\nHost: a\r\nAccept-Encoding: gzip\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert!(
        !answer.contains("content-encoding"),
        "Thruster gzips it: {answer}"
    );
    assert!(answer.contains("<loc>https://cvcrft.com/jobs/riyadh</loc>"));
    let answer = send(
        door,
        "GET /robots.txt HTTP/1.1\r\nHost: a\r\nAccept-Encoding: gzip\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert!(
        answer.contains("\r\ncache-control: public, max-age=31556952\r\n"),
        "{answer}"
    );
    assert!(answer.contains("User-agent"), "{answer}");
    let answer = send(
        door,
        "GET /robots.txt HTTP/1.1\r\nHost: a\r\nRange: bytes=0-9\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(
        answer.contains("GET /robots.txt\n"),
        "Rails answers a Range: {answer}"
    );
}

#[tokio::test]
async fn kill_switches_send_robots_and_sitemap_back_to_rails() {
    let door = front_door(echo_upstream().await, all_original).await;
    for path in ["/sitemap.xml", "/robots.txt"] {
        let answer = send(
            door,
            &format!("GET {path} HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n"),
        )
        .await;
        assert!(answer.contains(&format!("GET {path}\n")), "{answer}");
    }
}

/// A stand-in for Action Cable: answers the upgrade with 101, then echoes every byte back.
async fn websocket_upstream() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let address = listener.local_addr().expect("an address");
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("a connection");
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).await.expect("the request");
            head.push(byte[0]);
        }
        let head = String::from_utf8_lossy(&head).to_ascii_lowercase();
        assert!(head.contains("\r\nupgrade: websocket\r\n"), "{head}");
        assert!(head.contains("\r\nconnection: upgrade\r\n"), "{head}");
        stream
            .write_all(
                b"HTTP/1.1 101 Switching Protocols\r\n\
                  Upgrade: websocket\r\nConnection: Upgrade\r\n\r\n",
            )
            .await
            .expect("the answer");
        let mut buffer = [0u8; 64];
        loop {
            let read = stream.read(&mut buffer).await.expect("reading");
            if read == 0 {
                break;
            }
            stream.write_all(&buffer[..read]).await.expect("echoing");
        }
    });
    format!("http://{address}")
}

#[tokio::test]
async fn tunnels_websocket_upgrades_to_rails() {
    let door = front_door(websocket_upstream().await, all_on).await;
    let mut stream = TcpStream::connect(door).await.expect("connecting");
    stream
        .write_all(
            b"GET /cable HTTP/1.1\r\nHost: a\r\nUpgrade: websocket\r\n\
              Connection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
              Sec-WebSocket-Version: 13\r\n\r\n",
        )
        .await
        .expect("sending");
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).await.expect("the answer");
        head.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&head).to_ascii_lowercase();
    assert!(head.starts_with("http/1.1 101"), "{head}");
    assert!(head.contains("\r\nupgrade: websocket\r\n"), "{head}");
    stream.write_all(b"ping").await.expect("sending");
    let mut echoed = [0u8; 4];
    stream.read_exact(&mut echoed).await.expect("the echo");
    assert_eq!(&echoed, b"ping");
}
