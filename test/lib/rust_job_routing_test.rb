require "test_helper"

# The Rust worker's handoff (lib/rust_job_routing.rb): a job of a class Rust owns goes to
# rust_<queue>, which Rails' Sidekiq never reads; everything else keeps its queue.
class RustJobRoutingTest < ActiveSupport::TestCase
  ON = { "SEERA_RUST_WORKER" => "on" }.freeze

  test "off unless SEERA_RUST_WORKER is on" do
    assert_equal "default", RustJobRouting.queue_for("SendOtpEmailJob", "default", {})
    assert_equal "default", RustJobRouting.queue_for("SendOtpEmailJob", "default", { "SEERA_RUST_WORKER" => "true" })
    assert_equal "default", RustJobRouting.queue_for("SendOtpEmailJob", "rust_default", {})
  end

  test "routes the classes Rust owns, and only them" do
    assert_equal "rust_default", RustJobRouting.queue_for("SendOtpEmailJob", "default", ON)
    assert_equal "rust_default", RustJobRouting.queue_for("DataRetentionJob", "rust_default", ON)
    assert_equal "rust_default", RustJobRouting.queue_for("CvGeneratorJob", "default", ON)
    assert_equal "rust_cv_builder", RustJobRouting.queue_for("CvBuilderPdfJob", "cv_builder", ON)
    assert_equal "rust_coach", RustJobRouting.queue_for("Coach::TurnJob", "coach", ON)
    assert_equal "rust_default", RustJobRouting.queue_for("JobApplications::MatchJob", "default", ON)
    assert_equal "rust_apply_browser", RustJobRouting.queue_for("JobApplications::SendJob", "apply_browser", ON)
    assert_equal "default", RustJobRouting.queue_for("EmailLoadTestJob", "default", ON)
  end

  test "a switch set to original keeps the class in Rails" do
    env = ON.merge("RUST_ANYTHING_JOB_SEND_OTP_EMAIL_JOB" => "original")

    assert_equal "default", RustJobRouting.queue_for("SendOtpEmailJob", "rust_default", env)
    assert_equal "rust_default", RustJobRouting.queue_for("DataRetentionJob", "default", env)
  end

  test "switch names" do
    assert_equal "RUST_ANYTHING_JOB_SEND_OTP_EMAIL_JOB", RustJobRouting.switch("SendOtpEmailJob")
    assert_equal "RUST_ANYTHING_JOB_JOB_APPLICATIONS_MATCH_JOB", RustJobRouting.switch("JobApplications::MatchJob")
  end

  test "every class it routes exists" do
    RustJobRouting::CLASSES.each { |name| assert name.safe_constantize, name }
  end

  test "the client middleware rewrites the queue of the payload it pushes" do
    middleware = RustJobRouting::ClientMiddleware.new
    job = { "class" => "Sidekiq::ActiveJob::Wrapper", "wrapped" => "SendOtpEmailJob", "queue" => "default" }
    other = { "class" => "Sidekiq::ActiveJob::Wrapper", "wrapped" => "EmailLoadTestJob", "queue" => "rust_default" }

    with_env("SEERA_RUST_WORKER" => "on") do
      middleware.call(nil, job, "default", nil) { }
      middleware.call(nil, other, "rust_default", nil) { }
    end

    assert_equal "rust_default", job["queue"]
    assert_equal "default", other["queue"]
  end

  test "Rails' Sidekiq never reads a rust_ queue" do
    queues = YAML.safe_load(ERB.new(Rails.root.join("config/sidekiq.yml").read).result, permitted_classes: [ Symbol ])[:queues]

    assert queues.map(&:first).none? { |name| name.start_with?(RustJobRouting::PREFIX) }
  end

  private

  def with_env(vars)
    previous = vars.keys.to_h { |key| [ key, ENV[key] ] }
    vars.each { |key, value| ENV[key] = value }
    yield
  ensure
    previous.each { |key, value| ENV[key] = value }
  end
end
