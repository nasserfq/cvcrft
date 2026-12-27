use std::ffi::OsString;
use std::io::Write;
use std::net::{IpAddr, Ipv6Addr, SocketAddr, TcpListener};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

/// The Rails repository: where the original starts, and where units read its files.
pub const ROOT: &str = match option_env!("RUST_ANYTHING_REPO") {
    Some(root) => root,
    None => concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
};
const RUN: &[&str] = &["rust/rails-server", "{port}"];
/// Names another script, relative to the repository, that starts the original on the port given
/// as its argument: production sets it to `bin/rails-behind-front-door` (Puma).
const RUN_ENV: &str = "SEERA_RAILS_SERVER";
/// rust-anything's record and replay set it to a file that counts the cases Rails answers (one
/// `METHOD /path?query` line each, appended, never rotated): for them only, never production.
const FALLBACK_LOG: &str = "RUST_ANYTHING_FALLBACK_LOG";
/// `on` prints one line to stdout for every request handed to Rails (see `log_fallback`): what
/// production uses to see what Rails still answers.
pub const LOG_FALLBACKS: &str = "SEERA_LOG_FALLBACKS";
const READY: Option<&str> = Some("GET /up");

fn resolve(word: &str, port: u16) -> OsString {
    let word = word.replace("{port}", &port.to_string());
    if word.starts_with('-') {
        return word.into();
    }
    let path = Path::new(ROOT).join(&word);
    let looks_like_path = word.contains('/') || word.contains('\\') || path.is_file();
    if looks_like_path && path.exists() {
        return std::path::absolute(&path).unwrap_or(path).into_os_string();
    }
    word.into()
}

fn log() -> Option<std::fs::File> {
    let path = std::env::var_os(FALLBACK_LOG)?;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()
}

/// Tells `rust-anything app replay` this build counts its fallbacks, even when it makes none.
pub fn report_fallbacks() {
    let _ = log();
    if logging_fallbacks() {
        eprintln!("front door: {LOG_FALLBACKS} on: one line per request Rails answers");
    }
}

fn logging_fallbacks() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var(LOG_FALLBACKS).is_ok_and(|v| v == "on"))
}

/// Why a request went to Rails: the unit that handed it over and its reason, both fixed words,
/// and for a decline, what the unit could not serve (`why`, e.g. `browser`, `session-signed-in`).
#[derive(Clone, Copy, Debug)]
struct Fallback {
    unit: &'static str,
    reason: &'static str,
    why: Option<&'static str>,
}

/// A unit hands the request to Rails: `proxy`, with the unit's name and its reason for the
/// fallback log (`SEERA_LOG_FALLBACKS`).
pub async fn fallback(
    unit: &'static str,
    reason: &'static str,
    original: State<Original>,
    mut req: Request,
) -> Response {
    req.extensions_mut().insert(Fallback {
        unit,
        reason,
        why: None,
    });
    proxy(original, req).await
}

/// A unit declines the request: `fallback(unit, "declined", ..)` with what it could not serve
/// (`why`, a fixed word), which the fallback log prints as `why=`.
pub async fn declined(
    unit: &'static str,
    why: &'static str,
    original: State<Original>,
    mut req: Request,
) -> Response {
    req.extensions_mut().insert(Fallback {
        unit,
        reason: "declined",
        why: Some(why),
    });
    proxy(original, req).await
}

/// The route for the fallback log: the matched route's pattern (`/resumes/{id}`) when a unit's
/// route matched, else the path with what could identify someone cut out: numbers as `:id`,
/// long or odd segments (tokens, emails, digests) as `:x`. Never the query.
fn route_for_log(req_path: &str, matched: Option<&str>) -> String {
    if let Some(matched) = matched {
        return matched.to_string();
    }
    let mut out = String::new();
    for (i, segment) in req_path.split('/').enumerate() {
        if i > 0 {
            out.push('/');
        }
        let plain = segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
        if !segment.is_empty() && segment.bytes().all(|b| b.is_ascii_digit()) {
            out.push_str(":id");
        } else if !plain
            || segment.len() > 32
            || (segment.len() >= 16 && segment.bytes().any(|b| b.is_ascii_digit()))
        {
            out.push_str(":x");
        } else {
            out.push_str(segment);
        }
        if out.len() > 200 {
            out.push_str("...");
            break;
        }
    }
    out
}

/// One stdout line for a request Rails answered (`SEERA_LOG_FALLBACKS=on`): the method, the route
/// (no query, no cookies, no ids), the unit, its reason and `why=` (`fallback_words`), and Rails'
/// status (503 with no Rails behind the front door).
fn log_fallback(method: &str, route: &str, fallback: Option<Fallback>, status: Option<u16>) {
    if !logging_fallbacks() {
        return;
    }
    let (unit, reason, why) = fallback_words(fallback);
    let method = if method.bytes().all(|b| b.is_ascii_uppercase()) {
        method
    } else {
        "OTHER"
    };
    let status = status.map_or_else(|| "none".to_string(), |s| s.to_string());
    println!(
        "front door: fallback method={method} route={route} unit={unit} reason={reason} why={why} status={status}"
    );
}

/// The unit, reason and `why` a fallback line prints: every line has a `why`, the decline's own
/// word, else the reason (`no-unit` for a path no unit routes).
fn fallback_words(fallback: Option<Fallback>) -> (&'static str, &'static str, &'static str) {
    match fallback {
        None => ("-", "no-unit", "no-unit"),
        Some(f) => (f.unit, f.reason, f.why.unwrap_or(f.reason)),
    }
}

/// The original server, started on a free port of its own.
#[derive(Clone)]
pub struct Original {
    base: String,
    proxy_client: ProxyClient,
    child: Arc<Running>,
}

/// Forwards requests as they came. reqwest adds `Accept: */*` to every request that has none,
/// which makes Rails answer with `Vary: Accept`, so the proxy uses hyper's client instead.
type ProxyClient =
    hyper_util::client::legacy::Client<hyper_util::client::legacy::connect::HttpConnector, Body>;

fn proxy_client() -> ProxyClient {
    let mut connector = hyper_util::client::legacy::connect::HttpConnector::new();
    connector.set_connect_timeout(Some(Duration::from_secs(10)));
    connector.set_nodelay(true);
    hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
        .build(connector)
}

/// The original's process and the processes it started, stopped when the last handle goes.
struct Running(Mutex<Option<Child>>);

/// Sends `signal` to `pid` (a process group when negative) with kill(2) itself: the production
/// image has no `kill` program (procps is not installed), so running one would fail silently.
#[cfg(unix)]
fn send(pid: i32, signal: libc::c_int) {
    // SAFETY: kill(2) takes two integers and reads no memory of this process; a process that is
    // already gone only makes it return ESRCH, which is ignored like every other failure here.
    let _ = unsafe { libc::kill(pid, signal) };
}

impl Running {
    fn signal(&self, signal: &str) {
        if let Ok(slot) = self.0.lock()
            && let Some(child) = slot.as_ref()
        {
            #[cfg(unix)]
            if let Ok(group) = i32::try_from(child.id()) {
                let number = match signal {
                    "-INT" => libc::SIGINT,
                    "-TERM" => libc::SIGTERM,
                    _ => libc::SIGKILL,
                };
                send(-group, number);
            }
            #[cfg(windows)]
            if signal == "-KILL" {
                let _ = Command::new("taskkill")
                    .args(["/T", "/F", "/PID", &child.id().to_string()])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
    }

    /// SIGTERM to the original's own process only (Puma, in the image), as Thruster sent it to
    /// Puma before there was a front door: Puma finishes its requests and exits.
    fn terminate(&self) {
        #[cfg(unix)]
        if let Ok(slot) = self.0.lock()
            && let Some(child) = slot.as_ref()
            && let Ok(pid) = i32::try_from(child.id())
        {
            send(pid, libc::SIGTERM);
        }
    }

    fn exited(&self) -> Option<std::process::ExitStatus> {
        let mut slot = self.0.lock().ok()?;
        slot.as_mut()?.try_wait().ok().flatten()
    }

    fn stop(&self) {
        self.signal("-KILL");
        if let Ok(mut slot) = self.0.lock()
            && let Some(mut child) = slot.take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Set by Ctrl-C or SIGTERM, which the original also gets: Ctrl-C and a SIGTERM while it starts
/// go to its whole process group; once it serves, SIGTERM goes to its own process only, as
/// Thruster (PID 1, which relays `docker stop`'s SIGTERM here) sent it to Puma before there was a
/// front door, and Puma finishes the open requests and exits.
static STOPPING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// When Ctrl-C or SIGTERM came: the time `finish` has left counts from here.
static STOP_REQUESTED: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A port free on both loopback addresses.
fn free_port() -> u16 {
    for _ in 0..16 {
        let v4 = TcpListener::bind("127.0.0.1:0").expect("a free port");
        let port = v4.local_addr().expect("a free port").port();
        match TcpListener::bind(SocketAddr::from((Ipv6Addr::LOCALHOST, port))) {
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => continue,
            _ => return port,
        }
    }
    panic!("no free loopback port");
}

impl Original {
    pub async fn start() -> Self {
        let client = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("an HTTP client");
        let configured = std::env::var(RUN_ENV).ok().filter(|p| !p.is_empty());
        let run: Vec<&str> = match configured.as_deref() {
            Some(program) => vec![program, "{port}"],
            None => RUN.to_vec(),
        };
        let (program, rest) = run.split_first().expect("the original's command");
        let mut attempt = 0;
        'start: loop {
            attempt += 1;
            let port = free_port();
            let mut command = Command::new(resolve(program, port));
            command
                .args(rest.iter().map(|w| resolve(w, port)))
                .args(std::env::args_os().skip(1))
                .current_dir(ROOT)
                .env("PORT", port.to_string())
                .env_remove(FALLBACK_LOG)
                .env_remove(journal::ENV)
                .stdin(Stdio::null());
            #[cfg(unix)]
            std::os::unix::process::CommandExt::process_group(&mut command, 0);
            #[cfg(unix)]
            let (mut interrupt, mut terminate) = {
                use tokio::signal::unix::{SignalKind, signal};
                (
                    signal(SignalKind::interrupt()).expect("a SIGINT handler"),
                    signal(SignalKind::terminate()).expect("a SIGTERM handler"),
                )
            };
            let running = Arc::new(Running(Mutex::new(Some(
                command.spawn().expect("starting the original"),
            ))));
            #[cfg(unix)]
            {
                let running = Arc::downgrade(&running);
                tokio::spawn(async move {
                    let signal = tokio::select! {
                        _ = interrupt.recv() => "-INT",
                        _ = terminate.recv() => "-TERM",
                    };
                    let _ = STOP_REQUESTED.set(Instant::now());
                    STOPPING.store(true, std::sync::atomic::Ordering::Relaxed);
                    if let Some(running) = running.upgrade() {
                        if signal == "-INT" || !STARTED.load(std::sync::atomic::Ordering::Relaxed) {
                            running.signal(signal);
                        } else {
                            running.terminate();
                        }
                    }
                });
            }
            let deadline = Instant::now().checked_add(Duration::from_secs(120));
            loop {
                let mut up = None;
                for host in ["127.0.0.1", "[::1]"] {
                    // Each attempt gets only the budget that is left, so a connect that never
                    // answers still honours `--ready-timeout`.
                    let left = deadline.map_or(Duration::from_secs(5), |d| {
                        d.saturating_duration_since(Instant::now())
                            .min(Duration::from_secs(5))
                    });
                    let answers = if let Some(request) = READY {
                        // A framework opens the port before its routes answer, so the configured
                        // request has to succeed: an open port alone is not ready.
                        let (method, path) = request.split_once(' ').unwrap_or(("GET", request));
                        let method = reqwest::Method::from_bytes(method.as_bytes())
                            .unwrap_or(reqwest::Method::GET);
                        let url = format!("http://{host}:{port}{path}");
                        left > Duration::ZERO
                            && tokio::time::timeout(left, client.request(method, url).send())
                                .await
                                .is_ok_and(|r| r.is_ok_and(|resp| resp.status().is_success()))
                    } else {
                        let ip = host.trim_matches(['[', ']']);
                        left > Duration::ZERO
                            && tokio::time::timeout(
                                left,
                                tokio::net::TcpStream::connect((ip, port)),
                            )
                            .await
                            .is_ok_and(|r| r.is_ok())
                    };
                    if answers {
                        up = Some(host);
                        break;
                    }
                }
                if STOPPING.load(std::sync::atomic::Ordering::Relaxed) {
                    panic!("stopped before the original listened on port {port}");
                }
                if let Some(status) = running.exited() {
                    let taken = std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()
                        || std::net::TcpStream::connect((Ipv6Addr::LOCALHOST, port)).is_ok();
                    if taken && attempt < 3 {
                        continue 'start;
                    }
                    panic!("the original exited ({status}) before listening on port {port}");
                }
                if let Some(host) = up {
                    STARTED.store(true, std::sync::atomic::Ordering::Relaxed);
                    return Original {
                        base: format!("http://{host}:{port}"),
                        proxy_client: proxy_client(),
                        child: running,
                    };
                }
                if !deadline.is_none_or(|d| Instant::now() < d) {
                    panic!("the original did not listen on port {port}");
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }

    pub fn stop(&self) {
        self.child.stop();
    }

    /// Resolves when the original exits on its own: not after Ctrl-C or SIGTERM, which stop it
    /// on purpose.
    pub async fn exited(&self) -> std::process::ExitStatus {
        loop {
            tokio::time::sleep(Duration::from_millis(500)).await;
            if STOPPING.load(std::sync::atomic::Ordering::Relaxed) {
                continue;
            }
            if let Some(status) = self.child.exited() {
                return status;
            }
        }
    }

    /// After Ctrl-C or SIGTERM: waits for the original to exit until `budget` has passed since
    /// the signal, then SIGKILLs whatever is left of its process group.
    pub async fn finish(&self, budget: Duration) {
        let deadline = STOP_REQUESTED.get().copied().unwrap_or_else(Instant::now) + budget;
        while Instant::now() < deadline && self.child.exited().is_none() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        self.child.stop();
    }

    /// No original at all (`SEERA_ORIGINAL=none`, `units::not_found`): nothing to start or stop,
    /// and `proxy` answers 503.
    pub fn none() -> Self {
        Original {
            base: String::new(),
            proxy_client: proxy_client(),
            child: Arc::new(Running(Mutex::new(None))),
        }
    }

    /// An original already listening at `base` (tests): nothing to start or stop.
    #[cfg(test)]
    pub fn at(base: String) -> Self {
        Original {
            base,
            proxy_client: proxy_client(),
            child: Arc::new(Running(Mutex::new(None))),
        }
    }
}

/// `X-Forwarded-For` as a reverse proxy passes it on: the values received, joined with `, `,
/// then the address of the peer that sent the request. Rails takes the visitor from the right of
/// that list, skipping trusted proxies (loopback and private ranges), so the extra hop changes
/// nothing for `request.remote_ip`: Thruster, in front, appends the same kind of address.
pub fn forwarded_for(headers: &HeaderMap, peer: Option<IpAddr>) -> Option<HeaderValue> {
    let mut joined: Vec<u8> = Vec::new();
    for value in headers.get_all("x-forwarded-for") {
        if !joined.is_empty() {
            joined.extend_from_slice(b", ");
        }
        joined.extend_from_slice(value.as_bytes());
    }
    if let Some(peer) = peer {
        if !joined.is_empty() {
            joined.extend_from_slice(b", ");
        }
        joined.extend_from_slice(peer.to_canonical().to_string().as_bytes());
    }
    if joined.is_empty() {
        return None;
    }
    HeaderValue::from_bytes(&joined).ok()
}

/// The protocol of an HTTP/1.1 upgrade (`Connection: upgrade` and `Upgrade: websocket`): Action
/// Cable's `/cable` WebSocket goes through the front door as a tunnel.
fn upgrade_protocol(headers: &HeaderMap) -> Option<HeaderValue> {
    let asks = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(','))
        .any(|token| token.trim().eq_ignore_ascii_case("upgrade"));
    if asks {
        headers.get(header::UPGRADE).cloned()
    } else {
        None
    }
}

/// Writes the journal line off the async workers (the file system may be slow) and waits for it
/// before the answer goes out, so a client that has its answer finds the line written.
async fn journal_http(
    method: &str,
    target: &str,
    sent: &Option<axum::body::Bytes>,
    status: Option<u16>,
) {
    if let Some(sent) = sent {
        let (method, target, sent) = (method.to_string(), target.to_string(), sent.clone());
        let _ = tokio::task::spawn_blocking(move || {
            journal::record_http(&method, &target, &sent, status);
        })
        .await;
    }
}

/// Sends the request to the original and passes its answer through. Each call is one fallback.
pub async fn proxy(State(original): State<Original>, req: Request) -> Response {
    // `authenticate_user!`'s answer to a signed-out visitor, whichever unit declined the route.
    if let Some(response) = crate::sign_in::answer(&req) {
        return response;
    }
    if original.base.is_empty() {
        // No Rails: a write that fails the forgery check gets Rails' 422, and a browser
        // `allow_browser` turns away its 406, whichever unit declined.
        let req = match crate::sign_in::site() {
            Some(site) => match crate::units::writes::forgery_answer(req, site).await {
                Ok(Ok(response)) => return response,
                Ok(Err(req)) => req,
                Err(response) => return response,
            },
            None => req,
        };
        // No Rails (`SEERA_ORIGINAL=none`): still one log line, so what is left shows up.
        let fallback = req.extensions().get::<Fallback>().copied();
        let route = route_for_log(
            req.uri().path(),
            req.extensions()
                .get::<axum::extract::MatchedPath>()
                .map(|m| m.as_str()),
        );
        log_fallback(req.method().as_str(), &route, fallback, Some(503));
        // Replay counts it as a fallback too: a case no unit answers fails the CI gate.
        if let Some(mut file) = log() {
            let target = req.uri().path_and_query().map_or("/", |p| p.as_str());
            let _ = writeln!(file, "{} {target}", req.method());
        }
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "front door: no original to answer this (SEERA_ORIGINAL=none)",
        )
            .into_response();
    }
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0.ip());
    let (mut parts, body) = req.into_parts();
    let fallback = parts.extensions.remove::<Fallback>();
    let route = route_for_log(
        parts.uri.path(),
        parts
            .extensions
            .get::<axum::extract::MatchedPath>()
            .map(|m| m.as_str()),
    );
    let upgrade = upgrade_protocol(&parts.headers).and_then(|protocol| {
        let client = parts.extensions.remove::<hyper::upgrade::OnUpgrade>()?;
        Some((protocol, client))
    });
    let target = parts
        .uri
        .path_and_query()
        .map_or("/", |p| p.as_str())
        .to_string();
    if let Some(mut file) = log() {
        let _ = writeln!(file, "{} {target}", parts.method);
    }
    let Ok(body) = axum::body::to_bytes(body, 64 * 1024 * 1024).await else {
        log_fallback(parts.method.as_str(), &route, fallback, Some(413));
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            "front door: request body too large or unreadable",
        )
            .into_response();
    };
    let method = parts.method.to_string();
    let sent = journal::enabled().then(|| body.clone());
    let mut request = axum::http::Request::builder()
        .method(parts.method)
        .uri(format!("{}{target}", original.base));
    let conn_headers: Vec<String> = parts
        .headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(','))
        .map(|h| h.trim().to_ascii_lowercase())
        .collect();
    for (name, value) in &parts.headers {
        let lower = name.as_str().to_ascii_lowercase();
        let hop = matches!(
            lower.as_str(),
            "connection"
                | "keep-alive"
                | "proxy-connection"
                | "proxy-authenticate"
                | "proxy-authorization"
                | "te"
                | "trailer"
                | "transfer-encoding"
                | "upgrade"
                | "content-length"
                | "x-forwarded-for"
        ) || conn_headers.iter().any(|h| h == &lower);
        if !hop {
            request = request.header(name, value);
        }
    }
    if let Some(forwarded) = forwarded_for(&parts.headers, peer) {
        request = request.header("x-forwarded-for", forwarded);
    }
    if let Some((protocol, _)) = &upgrade {
        request = request
            .header(header::CONNECTION, "upgrade")
            .header(header::UPGRADE, protocol);
    }
    let Ok(request) = request.body(Body::from(body)) else {
        log_fallback(&method, &route, fallback, Some(400));
        return (
            StatusCode::BAD_REQUEST,
            "front door: request not forwardable",
        )
            .into_response();
    };
    let sent_request = tokio::time::timeout(
        Duration::from_secs(60),
        original.proxy_client.request(request),
    )
    .await
    .map_err(|_| "no answer within 60 seconds".to_string())
    .and_then(|answer| answer.map_err(|e| e.to_string()));
    match sent_request {
        Ok(mut answer) => {
            let status = answer.status();
            let switching = status == StatusCode::SWITCHING_PROTOCOLS;
            if switching && let Some((_, client)) = upgrade {
                let server = hyper::upgrade::on(&mut answer);
                tokio::spawn(async move {
                    if let (Ok(client), Ok(server)) = (client.await, server.await) {
                        let mut client = hyper_util::rt::TokioIo::new(client);
                        let mut server = hyper_util::rt::TokioIo::new(server);
                        let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
                    }
                });
            }
            let mut response = Response::builder().status(status);
            for (name, value) in answer.headers() {
                if name != header::TRANSFER_ENCODING && (switching || name != header::CONNECTION) {
                    response = response.header(name, value);
                }
            }
            // The body is streamed through, so the journal notes the status the original
            // announced: a body that breaks off later reaches the client under that status too.
            journal_http(&method, &target, &sent, Some(status.as_u16())).await;
            log_fallback(&method, &route, fallback, Some(status.as_u16()));
            response
                .body(Body::new(answer.into_body()))
                .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
        }
        Err(e) => {
            journal_http(&method, &target, &sent, None).await;
            log_fallback(&method, &route, fallback, None);
            (
                StatusCode::BAD_GATEWAY,
                format!("front door: the original did not answer: {e}"),
            )
                .into_response()
        }
    }
}

#[allow(dead_code)]
mod journal {
    // The fallback journal of a generated front door. This one file is the whole writer: it is pasted
    // into the CLI and the HTTP front door (`include_str!`) and also included by the strict reader of
    // `obligations fallbacks`, which takes its bounds (`MAX_FILE`, `MAX_LINE`, the status range) from
    // here, so the writer never produces a line the reader refuses.
    //
    // It stays out of the way: when `RUST_ANYTHING_FALLBACK_JOURNAL` names no file nothing happens, and
    // when it does, every error is swallowed. The line is written once the original's outcome is known
    // (a command's exit code; a request's status, before its body streams through), in one
    // `write_all`, to a file opened for appending. Never the content of a stdin or a body, nor a
    // header: a length and a FNV-1a 64 digest. No `serde_json`: the generated crate does not have it.

    use std::ffi::OsString;
    use std::io::Write;

    pub const ENV: &str = "RUST_ANYTHING_FALLBACK_JOURNAL";
    /// A journal that already holds this much takes no more lines.
    pub const MAX_FILE: u64 = 1024 * 1024;
    /// A line longer than this is replaced by a `skipped` line.
    pub const MAX_LINE: usize = 64 * 1024;
    /// The HTTP statuses a line carries (hyper accepts 100 to 999). Any other status is written as no
    /// answer. The reader of `obligations fallbacks` takes its bounds from here.
    pub const HTTP_STATUS_MIN: u16 = 100;
    pub const HTTP_STATUS_MAX: u16 = 999;

    /// FNV-1a 64 as 16 lowercase hexadecimal digits.
    pub fn fnv(bytes: &[u8]) -> String {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for b in bytes {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        format!("{hash:016x}")
    }

    /// The file named by the variable, when it names one.
    fn target() -> Option<OsString> {
        std::env::var_os(ENV).filter(|path| !path.is_empty())
    }

    pub fn enabled() -> bool {
        target().is_some()
    }

    /// `text` as a JSON string: `"` and `\` escaped, characters below 0x20 as `\u00XX`, the rest as is.
    fn quote(text: &str, out: &mut String) {
        out.push('"');
        for c in text.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                c if u32::from(c) < 0x20 => out.push_str(&format!("\\u{:04x}", u32::from(c))),
                c => out.push(c),
            }
        }
        out.push('"');
    }

    /// The line of one fallback of a command line. `stdin` is what the front door sent to the original,
    /// when it read it first.
    pub fn cli_line(args: &[OsString], stdin: Option<&[u8]>, status: u8) -> String {
        let mut lossy = false;
        let mut line = String::from("{\"v\":1,\"kind\":\"cli\",\"args\":[");
        for (i, arg) in args.iter().enumerate() {
            if i > 0 {
                line.push(',');
            }
            match arg.to_str() {
                Some(text) => quote(text, &mut line),
                None => {
                    lossy = true;
                    quote(&arg.to_string_lossy(), &mut line);
                }
            }
        }
        line.push(']');
        if lossy {
            line.push_str(",\"lossy\":true");
        }
        if let Some(input) = stdin {
            line.push_str(&format!(
                ",\"stdin_bytes\":{},\"stdin_fnv\":\"{}\"",
                input.len(),
                fnv(input)
            ));
        }
        line.push_str(&format!(",\"status\":{status}}}"));
        bounded(line)
    }

    /// The line of one fallback of an HTTP request. `status` is absent when the original did not answer.
    pub fn http_line(method: &str, path: &str, body: &[u8], status: Option<u16>) -> String {
        if !path.starts_with('/') {
            return skipped(path.len(), path.as_bytes());
        }
        let status = status.filter(|s| (HTTP_STATUS_MIN..=HTTP_STATUS_MAX).contains(s));
        let mut line = String::from("{\"v\":1,\"kind\":\"http\",\"method\":");
        quote(method, &mut line);
        line.push_str(",\"path\":");
        quote(path, &mut line);
        if !body.is_empty() {
            line.push_str(&format!(
                ",\"body_bytes\":{},\"body_fnv\":\"{}\"",
                body.len(),
                fnv(body)
            ));
        }
        if let Some(status) = status {
            line.push_str(&format!(",\"status\":{status}"));
        }
        line.push('}');
        bounded(line)
    }

    /// The line standing for what was not written: its size and the FNV-1a 64 digest of it, so that two
    /// different fallbacks of one size are two different entries to the reader.
    fn skipped(bytes: usize, what: &[u8]) -> String {
        format!(
            "{{\"v\":1,\"kind\":\"skipped\",\"bytes\":{bytes},\"fnv\":\"{}\"}}",
            fnv(what)
        )
    }

    fn bounded(line: String) -> String {
        if line.len() > MAX_LINE {
            skipped(line.len(), line.as_bytes())
        } else {
            line
        }
    }

    /// Whether `file` is the file behind this process's stdout or stderr (same device and inode): a
    /// journal named like the redirected output would add its line to what the program prints.
    #[cfg(unix)]
    fn is_standard_stream(file: &std::fs::File) -> bool {
        use std::os::fd::AsFd;
        use std::os::unix::fs::MetadataExt;
        let Ok(mine) = file.metadata() else {
            return true;
        };
        [
            std::io::stdout().as_fd().try_clone_to_owned(),
            std::io::stderr().as_fd().try_clone_to_owned(),
        ]
        .into_iter()
        .flatten()
        .any(|fd| {
            std::fs::File::from(fd)
                .metadata()
                .is_ok_and(|m| m.dev() == mine.dev() && m.ino() == mine.ino())
        })
    }

    #[cfg(not(unix))]
    fn is_standard_stream(_file: &std::fs::File) -> bool {
        false
    }

    /// Appends `line` and a newline in one write to the regular file `path`, unless the journal is
    /// already full. Never opens anything else: a named pipe with no reader would hold the process, and
    /// `/dev/stdout` would add the line to the output. Every failure is swallowed.
    pub fn append_to(path: &std::ffi::OsStr, line: &str) {
        match std::fs::metadata(path) {
            Ok(meta) if meta.is_file() => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return,
        }
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let Ok(mut file) = options.open(path) else {
            return;
        };
        // The path may have changed between the two looks: judge what was opened.
        match file.metadata() {
            Ok(meta) if meta.is_file() && meta.len() < MAX_FILE => {}
            _ => return,
        }
        if is_standard_stream(&file) {
            return;
        }
        let mut bytes = Vec::with_capacity(line.len() + 1);
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
        let _ = file.write_all(&bytes);
    }

    fn append(line: &str) {
        if let Some(path) = target() {
            append_to(&path, line);
        }
    }

    /// One fallback of a command line, after the original returned `status`.
    pub fn record_cli(args: &[OsString], stdin: Option<&[u8]>, status: u8) {
        if enabled() {
            append(&cli_line(args, stdin, status));
        }
    }

    /// One fallback of an HTTP request, after the original answered `status` (or did not).
    pub fn record_http(method: &str, path: &str, body: &[u8], status: Option<u16>) {
        if enabled() {
            append(&http_line(method, path, body, status));
        }
    }
}

/// Ctrl-C or SIGTERM: stop taking requests and finish the open ones.
pub async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("a SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[cfg(test)]
mod tests {
    use super::{Fallback, fallback_words, route_for_log};

    #[test]
    fn every_fallback_line_has_a_why() {
        assert_eq!(fallback_words(None), ("-", "no-unit", "no-unit"));
        let decline = Fallback {
            unit: "login",
            reason: "declined",
            why: Some("query"),
        };
        assert_eq!(
            fallback_words(Some(decline)),
            ("login", "declined", "query")
        );
        let other = Fallback {
            unit: "cable",
            reason: "no-user",
            why: None,
        };
        assert_eq!(fallback_words(Some(other)), ("cable", "no-user", "no-user"));
    }

    #[test]
    fn logs_routes_without_ids_or_tokens() {
        assert_eq!(
            route_for_log("/resumes/12", Some("/resumes/{id}")),
            "/resumes/{id}"
        );
        assert_eq!(route_for_log("/resumes/12/edit", None), "/resumes/:id/edit");
        assert_eq!(route_for_log("/", None), "/");
        assert_eq!(route_for_log("/ingest/e/", None), "/ingest/e/");
        assert_eq!(
            route_for_log("/r/0f3a9c1e2b7d4e8f9a0b", None),
            "/r/:x",
            "a digest"
        );
        assert_eq!(route_for_log("/u/someone@example.com", None), "/u/:x");
        assert_eq!(route_for_log("/a%20b/c", None), "/:x/c");
        assert!(route_for_log(&"/abc".repeat(100), None).ends_with("..."));
    }
}
