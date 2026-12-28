//! The front door over real sockets: a client and the router, with no Rails behind it.

use std::net::SocketAddr;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::original::Original;
use crate::units;

/// The front door on a port of its own, every unit on.
async fn front_door() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let address = listener.local_addr().expect("an address");
    let app = units::router_with(|_| true).with_state(Original);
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

#[tokio::test]
async fn answers_the_trailing_slash_redirect_itself() {
    let door = front_door().await;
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
    // Without the trailing-slash layer main.rs puts around the router, a POST's slash stays,
    // and no route has it: Rails' 404.
    assert!(
        answer.starts_with("HTTP/1.1 404"),
        "no redirect for a POST: {answer}"
    );
}

#[tokio::test]
async fn answers_the_sitemap_and_robots_txt_itself_gzip_or_not() {
    let door = front_door().await;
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
    // The unit leaves a Range to public/robots.txt, as ActionDispatch::Static sends it.
    assert!(
        answer.starts_with("HTTP/1.1 206"),
        "public/robots.txt answers a Range: {answer}"
    );
}
