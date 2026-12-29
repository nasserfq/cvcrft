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

/// The break-test battery a visitor can fire without signing in: odd bodies, pasted novels,
/// repeated fields, odd types and formats, a stale form, odd referers. No answer may be the 503
/// `original::proxy` gives a decline (each one also goes to Sentry in production). The units load
/// only with the recording's environment (`. rust/fixtures/env.sh && rust_record_database_env`):
/// skipped without `SECRET_KEY_BASE`, as every unit would be off and answer 404.
#[tokio::test]
async fn no_break_test_input_reaches_the_503() {
    if std::env::var_os("SECRET_KEY_BASE").is_none() {
        eprintln!("SECRET_KEY_BASE not set: skipped");
        return;
    }
    // As main.rs: `proxy` asks `sign_in` (the login redirect, the forgery 422) before its 503.
    crate::sign_in::init(std::path::Path::new(crate::original::ROOT));
    let door = front_door().await;
    let novel = "a".repeat(200_000);
    let form = "application/x-www-form-urlencoded";
    let posts: Vec<(&str, &str, String)> = vec![
        ("/auth/send_otp", form, format!("email={novel}")),
        (
            "/auth/send_otp",
            form,
            "email=a%40b.test&email=c%40d.test".into(),
        ),
        (
            "/auth/send_otp",
            "application/json",
            "{\"email\":\"\\ud800\"}".into(),
        ),
        ("/auth/send_otp", "text/plain", "email=a@b.test".into()),
        (
            "/auth/send_otp",
            "multipart/form-data; boundary=x",
            "--x--".into(),
        ),
        (
            "/auth/verify_otp",
            form,
            "email=a%40b.test&otp_code=1&otp_code=2".into(),
        ),
        (
            "/auth/verify_otp",
            "application/x-www-form-urlencoded;charset=UTF-8",
            "otp_code=%ZZ".into(),
        ),
        (
            "/credits/purchase",
            "application/json",
            "{\"pack\":[1]}".into(),
        ),
        ("/coach/chats", form, "resume_id=12".into()),
        (
            "/resumes",
            "application/json",
            "{\"resume\":{\"complete_name\":1.5}}".into(),
        ),
        ("/locale/xx", form, String::new()),
    ];
    let mut seen = Vec::new();
    for (path, content_type, body) in &posts {
        let request = format!(
            "POST {path} HTTP/1.1\r\nHost: a\r\nContent-Type: {content_type}\r\n\
             Referer: https://a/%zz#x\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        seen.push((format!("POST {path}"), send(door, &request).await));
    }
    for path in [
        "/admin/users/12.json",
        "/resumes/12/generate_pdf?preview=true",
        "/resumes/12abc",
        "/coach/chats/99999999999999999999",
        "/cv-templates/%E2%80%8F",
        "/jobs/riyadh?page=-1",
        "/sitemap.xml?x=%00",
    ] {
        // The recording's dummy admin credentials (rust/fixtures/env.sh), for the admin paths.
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: a\r\nAccept: application/json\r\n\
             Authorization: Basic cnVzdC1hZG1pbjpydXN0LXJlY29yZC1hZG1pbg==\r\n\
             Connection: close\r\n\r\n"
        );
        seen.push((format!("GET {path}"), send(door, &request).await));
    }
    seen.extend(signed_in_battery(door).await);
    let mut declined = Vec::new();
    for (what, answer) in &seen {
        assert!(!answer.is_empty(), "{what}: no answer");
        if answer.contains("no original to answer this") {
            declined.push(what.as_str());
        }
    }
    assert!(declined.is_empty(), "reached the 503: {declined:#?}");
}

/// The battery's signed-in GETs (a stale tab, a hand-edited URL, a template that is no key), for
/// the first seeded user with a résumé (`RAILS_SESSION_TEST_DATABASE_URL`; none without it).
async fn signed_in_battery(door: SocketAddr) -> Vec<(String, String)> {
    let Ok(url) = std::env::var("RAILS_SESSION_TEST_DATABASE_URL") else {
        eprintln!("RAILS_SESSION_TEST_DATABASE_URL not set: signed-in battery skipped");
        return Vec::new();
    };
    let pool = sqlx::PgPool::connect(&url)
        .await
        .expect("the seeded database");
    let (user_id, password, resume_id): (i64, String, i64) = sqlx::query_as(
        "SELECT u.id, u.encrypted_password, r.id FROM users u JOIN resumes r ON r.user_id = u.id \
         WHERE u.encrypted_password LIKE '$2%' ORDER BY u.id, r.id LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .expect("a seeded user with a résumé");
    let site = crate::units::html::Site::load(std::path::Path::new(crate::original::ROOT))
        .expect("the site");
    // Warden's session: `[[id], authenticatable_salt]` (the hash's first 29 characters).
    let session = serde_json::json!({
        "session_id": "break-test",
        "warden.user.user.key": [[user_id], &password[..29]],
    });
    let raw = site
        .keys()
        .write_encrypted(crate::rails_session::SESSION_COOKIE, &session, None);
    let cookie = format!(
        "{}={}",
        crate::rails_session::SESSION_COOKIE,
        crate::rails_session::escape(&raw)
    );
    let mut seen = Vec::new();
    for path in [
        format!("/resumes/{resume_id}/generate_pdf?preview=true"),
        format!("/resumes/{resume_id}/generate_pdf?template=%00"),
        "/resumes/999999999999/generate_pdf".to_string(),
        format!("/resumes/{resume_id}"),
        format!("/resumes/{resume_id}/edit"),
        "/resumes".to_string(),
        "/coach".to_string(),
        "/coach/chats/999999999".to_string(),
        "/credits".to_string(),
        "/profile".to_string(),
        "/my-jobs".to_string(),
        // Hand-edited URLs: odd ids, repeated and nested keys, a stray format.
        format!("/resumes/{resume_id}abc"),
        format!("/resumes/{resume_id}?a[]=1&a[]=2"),
        "/resumes?page=-1&page=abc".to_string(),
        "/credits?x[y]=1".to_string(),
        "/profile?locale=zz".to_string(),
        "/coach?draft=%ff".to_string(),
        "/my-jobs?status[]=x".to_string(),
        format!("/resumes/{resume_id}/edit?step=999"),
        format!("/resumes/{resume_id}.pdf"),
        "/cv_generations".to_string(),
        "/ai_translations".to_string(),
    ] {
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: a\r\nCookie: {cookie}\r\n\
             User-Agent: Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 \
             (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36\r\nConnection: close\r\n\r\n"
        );
        seen.push((format!("GET {path} signed in"), send(door, &request).await));
    }
    // The same pages with what a browser or an extension may add: an XHR, an odd `Accept`, a
    // second tab's remember-me cookie, HEAD.
    let pages = [
        format!("/resumes/{resume_id}"),
        format!("/resumes/{resume_id}/edit"),
        "/resumes".to_string(),
        "/coach".to_string(),
        "/credits".to_string(),
        "/profile".to_string(),
        "/my-jobs".to_string(),
    ];
    let extras = [
        ("xhr", "GET", "X-Requested-With: XMLHttpRequest\r\n"),
        ("accept", "GET", "Accept: image/webp\r\n"),
        ("remember-me", "GET", "Cookie: remember_user_token=x\r\n"),
        ("head", "HEAD", ""),
    ];
    for path in &pages {
        for (name, method, extra) in extras {
            let request = format!(
                "{method} {path} HTTP/1.1\r\nHost: a\r\nCookie: {cookie}\r\n{extra}\
                 User-Agent: Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 \
                 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36\r\nConnection: close\r\n\r\n"
            );
            seen.push((
                format!("{method} {path} signed in, {name}"),
                send(door, &request).await,
            ));
        }
    }
    seen
}
