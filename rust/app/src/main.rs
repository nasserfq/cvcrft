mod allow_browser;
mod cv_pdf;
#[cfg(test)]
mod design_tests;
mod effects;
// `seera fixtures reset|dump NAME`: the recording's state scripts (rust/fixtures/db-reset.sh).
mod fixtures;
#[cfg(test)]
mod front_door_tests;
mod headers;
mod migrate;
mod original;
mod pdf_reader;
mod ported;
// Read by the units that render pages (Phase 3 on); only its tests use it until then.
#[allow(dead_code, unused_imports)]
mod rails_session;
mod remember;
mod sign_in;
mod units;
mod worker;

use std::net::SocketAddr;
use std::time::Duration;

use axum::serve::ListenerExt;
use original::shutdown_signal;

/// After SIGTERM: how long the open requests and the queued PostHog events have to finish. Under
/// the 10 seconds `docker stop` waits (Kamal passes no `-t` for a role behind kamal-proxy, which
/// has drained the container's requests already).
const STOP_BUDGET: Duration = Duration::from_secs(9);

#[tokio::main]
async fn main() -> std::process::ExitCode {
    // `seera worker`: the Sidekiq-compatible worker for the jobs ported to Rust (src/worker/).
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("worker") => return worker::run().await,
        // `seera migrate [lint]`: `rails db:prepare` without Ruby (src/migrate/).
        Some("migrate") => return migrate::run(&args[1..]).await,
        // `seera fixtures reset|dump NAME...`: the recording's state, for rust/fixtures/db-reset.sh
        // and db-dump.sh (src/fixtures/).
        Some("fixtures") => return fixtures::run(&args[1..]),
        _ => {}
    }
    front_door().await;
    std::process::ExitCode::SUCCESS
}

async fn front_door() {
    original::report_fallbacks();
    // Server-side PostHog (`track_event`), as config/initializers/posthog.rb sets it up.
    effects::posthog::init(std::path::Path::new(original::ROOT), |name| {
        std::env::var(name).ok()
    });
    // Routes no unit claims get Rails' 404 (units::not_found), and a write's trailing slashes go
    // before the routes match, as in Rails' router: around the router, as a layer on it would run
    // after routing.
    let app = axum::Router::new()
        .fallback_service(units::router().with_state(original::Original))
        .layer(axum::middleware::from_fn(
            units::trailing_slash::route_without,
        ));
    // Signed-out visits to signed-in pages: the login redirect (`original::proxy` asks first).
    sign_in::init(std::path::Path::new(original::ROOT));
    let port = std::env::var("PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8080);
    let listener = tokio::net::TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], port)))
        .await
        .expect("binding the port");
    let listener = listener.tap_io(|tcp| {
        let _ = tcp.set_nodelay(true);
    });
    eprintln!("front door: listening on port {port}");
    let serving = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal());
    tokio::select! {
        served = std::future::IntoFuture::into_future(serving) => served.expect("serving"),
        () = async {
            shutdown_signal().await;
            tokio::time::sleep(STOP_BUDGET).await;
        } => {}
    }
    // posthog-rails' `at_exit`: what is queued goes out before the process exits.
    effects::posthog::flush(STOP_BUDGET).await;
}
