# Sidekiq configuration
require Rails.root.join("lib/rust_job_routing").to_s
# Disable strict argument checking to allow HashWithIndifferentAccess
Sidekiq.strict_args!(false)

Sidekiq.configure_server do |config|
  config.redis = { url: ENV.fetch("REDIS_URL", "redis://localhost:6379/0") }

  # Configure logging
  config.logger.level = Logger::INFO

  # The one place Sidekiq's thread count is set. config/sidekiq.yml has no
  # :concurrency on purpose: this block runs after the CLI reads that file, so
  # a value there was always overridden. config/database.yml sizes the DB pool
  # from the same SIDEKIQ_CONCURRENCY (default 5).
  config.concurrency = Integer(ENV.fetch("SIDEKIQ_CONCURRENCY", 5))

  # A job that ran out of retries (or was killed at once) lands in the Dead
  # set. Tell Sentry, so its new-issue email says so.
  config.death_handlers << ->(job, exception) { DeadJobReporter.call(job, exception) }

  # The Rust worker's handoff (lib/rust_job_routing.rb): pushes from this process (the cron, the
  # retry poller, jobs enqueuing jobs) go to rust_<queue> for the classes Rust owns. While the
  # Rust worker is off, jobs it left in rust_ queues come back here at start.
  config.client_middleware { |chain| chain.add RustJobRouting::ClientMiddleware }
  config.on(:startup) do
    next if RustJobRouting.enabled?

    moved = config.redis { |redis| RustJobRouting.drain_to_rails!(redis) }
    Rails.logger.info "[RustJobRouting] moved #{moved} jobs back from rust_ queues" if moved.positive?
  end
end

# Recurring jobs (sidekiq-cron). The gem loads config/schedule.yml in its own
# configure_server startup hook, so only Sidekiq server processes touch the
# schedule; web/console boots never talk to Redis for it. load_from_hash!
# there also removes jobs that were dropped from the file. Disabled in tests
# so nothing is ever scheduled from the test suite.
#
# SEERA_RUST_CRON=on hands the schedule to the Rust worker (rust/app/src/worker/cron.rs, its own
# copy of config/schedule.yml): the file is not loaded and the poller does not start, so the
# entries already in Redis do not run here either. Off again, the next start loads the file.
Sidekiq::Cron.configure do |config|
  rust_cron = ENV["SEERA_RUST_CRON"] == "on"
  config.cron_schedule_file = Rails.root.join("config/schedule.yml").to_s
  config.enabled = !Rails.env.test? && !rust_cron
  config.cron_poll_interval = 0 if rust_cron
end

Sidekiq.configure_client do |config|
  config.redis = { url: ENV.fetch("REDIS_URL", "redis://localhost:6379/0") }
  config.client_middleware { |chain| chain.add RustJobRouting::ClientMiddleware }
end

# Configure Sidekiq web interface (optional)
if defined?(Sidekiq::Web)
  Sidekiq::Web.set :sessions, false
  Sidekiq::Web.set :protection, false
end
