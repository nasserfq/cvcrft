# Required by config/initializers/sidekiq.rb (not autoloaded: the middleware is added at boot).
#
# Hands Sidekiq jobs to the Rust worker (`seera worker`, rust/README.md "Worker"), one class at a
# time. A job of a class Rust owns is pushed to `rust_<queue>` instead of `<queue>`: Rails' Sidekiq
# never listens to those queues (config/sidekiq.yml), the Rust worker listens only to them, so a
# job runs in one of the two, never both.
#
# Rust owns a class when SEERA_RUST_WORKER is "on" (default off), the class is in CLASSES and its
# switch RUST_ANYTHING_JOB_<CLASS> (e.g. RUST_ANYTHING_JOB_SEND_OTP_EMAIL_JOB) is not "original".
# The front door's enqueues decide the same way (rust/app/src/worker/routing.rs, whose test reads
# CLASSES from this file). The client middleware sees every push: perform_later, sidekiq-cron and
# the retry poller, so a retry follows the switch too, and a job in a rust_ queue whose class Rust
# no longer owns goes back to its own queue.
module RustJobRouting
  PREFIX = "rust_".freeze
  CLASSES = %w[SendOtpEmailJob DataRetentionJob StaleWorkSweeperJob SloCheckJob CvImportJob LinkedinImportJob AiTranslationJob CvAnalysisJob CvGeneratorJob CvBuilderPdfJob Coach::TurnJob JobApplications::FetchPostingsJob JobApplications::DispatchJob JobApplications::MatchJob JobApplications::PrepareJob JobApplications::QueueJob JobApplications::SendJob EmailLoadTestJob SimultaneousEmailLoadTestJob BatchEmailService].freeze

  module_function

  def enabled?(env = ENV)
    env["SEERA_RUST_WORKER"] == "on"
  end

  def switch(klass)
    "RUST_ANYTHING_JOB_#{klass.to_s.underscore.tr('/', '_').upcase}"
  end

  def rust?(klass, env = ENV)
    enabled?(env) && CLASSES.include?(klass.to_s) && env[switch(klass)] != "original"
  end

  def queue_for(klass, queue, env = ENV)
    base = queue.to_s.delete_prefix(PREFIX)
    rust?(klass, env) ? "#{PREFIX}#{base}" : base
  end

  # Moves jobs left in rust_ queues back to their own queues (Rails' Sidekiq runs them), for a
  # Sidekiq server starting while the Rust worker is off. Returns how many moved.
  def drain_to_rails!(redis)
    moved = 0
    redis.smembers("queues").select { |name| name.start_with?(PREFIX) }.each do |queue|
      base = queue.delete_prefix(PREFIX)
      while (payload = redis.rpop("queue:#{queue}"))
        job = Sidekiq.load_json(payload)
        job["queue"] = base
        redis.sadd("queues", base)
        redis.lpush("queue:#{base}", Sidekiq.dump_json(job))
        moved += 1
      end
    end
    moved
  end

  class ClientMiddleware
    include Sidekiq::ClientMiddleware

    def call(_job_class, job, _queue, _redis_pool)
      job["queue"] = RustJobRouting.queue_for(job["wrapped"] || job["class"], job["queue"])
      yield
    end
  end
end
