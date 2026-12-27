//! What a unit writes besides its answer, in the formats Rails writes and reads them, so Rails and
//! its Sidekiq worker carry on from a Rust write as from their own:
//!
//! - `as_json`: `ActiveSupport::JSON.encode` of parsed JSON, floats as Ruby spells them.
//! - `pg`: the app's database and Solid Cache's (`cvcraft_production_cache`, or `CACHE_DATABASE_NAME`), writable, connected
//!   as config/database.yml's production block connects; `timestamp` prints a time as Active
//!   Record binds it.
//! - `solid_cable`: `ActionCable.server.broadcast` on Solid Cable, and what its listener polls.
//! - `solid_cache`: `Rails.cache.increment` (Solid Cache 1.0.10, cache format 7.1), which
//!   `rate_limit` counts with.
//! - `sidekiq`: `perform_later` through Sidekiq 8.1's ActiveJob adapter: the job JSON pushed to
//!   Redis as `Sidekiq::Client` pushes it.
//! - `sentry`: the `trace_propagation_headers` sentry-sidekiq adds to every job, with or without a
//!   DSN (the request's new trace).
//! - `sentry_report`: the error events and error logs sentry-rails sends for an action, through
//!   the DSN's envelope endpoint.
//! - `https`: the TLS setup outgoing HTTPS calls share.
//! - `posthog`: `track_event` and `identify_user` (posthog-ruby's batches), for visitors who
//!   consented to analytics, sent in the background.
//! - `remote_ip`: `request.remote_ip` (ActionDispatch::RemoteIp), which rate limits key on.
//!
//! A unit decides everything that could send the request to Rails before its first write: once
//! Rust has written, it answers.

pub mod as_json;
pub mod fpconv;
pub mod https;
pub mod pg;
pub mod posthog;
pub mod remote_ip;
pub mod sentry;
pub mod sentry_report;
pub mod sidekiq;
pub mod solid_cable;
pub mod solid_cache;
