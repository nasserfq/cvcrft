# frozen_string_literal: true

# The Rust worker (`seera worker`, rust/README.md "Worker") against Rails, job by job, run by
# rust/fixtures/worker-cross-check through `rust/rails-server --runner`. It starts a local SES sink
# and the release worker (SEERA_RUST_WORKER=on, REDIS_URL and the database as Rails has them, a
# throwaway credentials file with dummy AWS keys under SEERA_ROOT), then checks:
#
#   A. Handoff: with SEERA_RUST_WORKER=on, Rails' perform_later of a Rust class lands in
#      queue:rust_default (never queue:default), and a class Rust does not own stays in default;
#      a job of another class found in a rust_ queue is handed back to its own queue untouched.
#   B. SendOtpEmailJob: Rails' perform_now and Rust's run of the same code send the same SES
#      SendEmail (the same form body, byte for byte: Source, To, both subjects, HTML and text) signed for the
#      same key and region; an expired code sends nothing in either; an SES error puts Rust's job
#      in the retry set as Sidekiq's JobRetry does (rust_default, retry_count 0, the error class).
#   C. DataRetentionJob: the same seeded rows, Rails' perform_now (rolled back) and Rust's run
#      leave the same rows: the same ids deleted, the same extracted_text cleared, updated_at moved
#      on the same rows.
#
# Everything it writes is under @worker.rust.test, removed first and last. Redis must be the
# checkout's own database (REDIS_URL): the queues and sets it reads are emptied.
require "socket"
require "tmpdir"
require "active_support/encrypted_configuration"

module WorkerCrossCheck
  DOMAIN = "worker.rust.test"
  MASTER_KEY = "00112233445566778899aabbccddeeff" # dummy, as rust/fixtures/credentials
  AWS = { region: "me-south-1", access_key_id: "AKIDWORKERCHECK", secret_access_key: "not-a-secret",
          from_email: "Seera <no-reply@#{DOMAIN}>" }.freeze
  REJECTED = "rejected@#{DOMAIN}"

  module_function

  def run
    @failures = []
    redis_flush!
    cleanup!
    @requests = Queue.new
    sink_port = start_sink
    ENV["AWS_ENDPOINT_URL_SES"] = "http://127.0.0.1:#{sink_port}"
    # AmazonSesService reads these from the credentials, which the recording has none of.
    Rails.application.credentials.send(:options)[:aws] = AWS.dup
    Dir.mktmpdir("worker-cross-check") do |root|
      write_credentials(root)
      worker = start_worker(root)
      begin
        ActiveRecord::Base.uncached do
          check_handoff
          check_send_otp_email
          check_data_retention
        end
      ensure
        Process.kill("TERM", worker)
        Process.wait(worker)
      end
    end
    cleanup!
    redis_flush!
    if @failures.empty?
      puts "worker cross-check: ok"
    else
      puts @failures.map { |f| "FAIL #{f}" }
      exit 1
    end
  end

  def expect(name, ok, detail = nil)
    if ok
      puts "ok   #{name}"
    else
      @failures << "#{name}#{" (#{detail})" if detail}"
    end
  end

  def redis_flush!
    Sidekiq.redis do |r|
      r.del("queues", "retry", "dead", "schedule")
      r.keys("queue:*").each { |key| r.del(key) }
    end
  end

  def write_credentials(root)
    dir = File.join(root, "config")
    FileUtils.mkdir_p(dir)
    File.write(File.join(dir, "master.key"), MASTER_KEY)
    ActiveSupport::EncryptedConfiguration.new(
      config_path: File.join(dir, "credentials.yml.enc"), key_path: File.join(dir, "master.key"),
      env_key: "WORKER_CROSS_CHECK_UNUSED", raise_if_missing_key: true
    ).write({ "aws" => AWS.transform_keys(&:to_s) }.to_yaml)
    File.delete(File.join(dir, "master.key"))
  end

  def start_worker(root)
    bin = ENV.fetch("SEERA_BIN", Rails.root.join("rust/app/target/release/seera").to_s)
    env = { "SEERA_RUST_WORKER" => "on", "SEERA_ROOT" => root, "RAILS_MASTER_KEY" => MASTER_KEY,
            "SIDEKIQ_CONCURRENCY" => "2" }
    log = ENV.fetch("WORKER_CROSS_CHECK_LOG", File::NULL)
    pid = Process.spawn(env, bin, "worker", out: log, err: log)
    sleep 1
    abort "the Rust worker did not start (#{log})" unless Process.waitpid(pid, Process::WNOHANG).nil?
    pid
  end

  # A minimal SES: records each request's form fields and Authorization, answers SendEmail.
  def start_sink
    server = TCPServer.new("127.0.0.1", 0)
    Thread.new do
      loop do
        client = server.accept
        request_line = client.gets
        headers = {}
        while (line = client.gets) && line != "\r\n"
          name, value = line.split(":", 2)
          headers[name.downcase] = value.strip
        end
        body = client.read(headers["content-length"].to_i)
        fields = URI.decode_www_form(body).to_h
        @requests << { line: request_line, headers: headers, fields: fields, body: body }
        if fields["Destination.ToAddresses.member.1"] == REJECTED
          xml = "<ErrorResponse><Error><Type>Sender</Type><Code>MessageRejected</Code>" \
                "<Message>Email address is not verified.</Message></Error></ErrorResponse>"
          client.write("HTTP/1.1 400 Bad Request\r\nContent-Type: text/xml\r\nContent-Length: #{xml.bytesize}\r\nConnection: close\r\n\r\n#{xml}")
        else
          xml = "<SendEmailResponse xmlns=\"http://ses.amazonaws.com/doc/2010-12-01/\"><SendEmailResult>" \
                "<MessageId>0100-#{SecureRandom.hex(8)}</MessageId></SendEmailResult></SendEmailResponse>"
          client.write("HTTP/1.1 200 OK\r\nContent-Type: text/xml\r\nContent-Length: #{xml.bytesize}\r\nConnection: close\r\n\r\n#{xml}")
        end
        client.close
      rescue StandardError => e
        warn "sink: #{e.class}: #{e.message}"
      end
    end
    server.addr[1]
  end

  def next_request(timeout: 15)
    Timeout.timeout(timeout) { @requests.pop }
  rescue Timeout::Error
    nil
  end

  def wait_until(timeout: 15)
    deadline = Time.now + timeout
    until (value = yield)
      return nil if Time.now > deadline

      sleep 0.1
    end
    value
  end

  def queue(name)
    Sidekiq.redis { |r| r.lrange("queue:#{name}", 0, -1) }.map { |json| Sidekiq.load_json(json) }
  end

  def with_worker_on
    previous = ENV["SEERA_RUST_WORKER"]
    ENV["SEERA_RUST_WORKER"] = "on"
    yield
  ensure
    ENV["SEERA_RUST_WORKER"] = previous
  end

  # A. Rails routes, Rust hands back.
  def check_handoff
    stopped = { "SEERA_RUST_WORKER" => "on" }
    expect("A: SendOtpEmailJob routes to rust_default", RustJobRouting.queue_for("SendOtpEmailJob", "default", stopped) == "rust_default")
    expect("A: CvGeneratorJob stays in its queue", RustJobRouting.queue_for("CvGeneratorJob", "cv_builder", stopped) == "cv_builder")
    expect("A: off by default", RustJobRouting.queue_for("SendOtpEmailJob", "default", {}) == "default")
    expect("A: the switch's original", RustJobRouting.queue_for("SendOtpEmailJob", "rust_default",
                                                                 stopped.merge("RUST_ANYTHING_JOB_SEND_OTP_EMAIL_JOB" => "original")) == "default")

    # A Rails job pushed by hand into rust_default (as if its switch went back to original):
    # the worker hands it back to default unchanged but for queue.
    payload = { "retry" => true, "queue" => "rust_default", "wrapped" => "SloCheckJob",
                "args" => [ { "job_class" => "SloCheckJob", "arguments" => [] } ],
                "class" => "Sidekiq::ActiveJob::Wrapper", "jid" => SecureRandom.hex(12),
                "created_at" => 1, "enqueued_at" => 1 }
    Sidekiq.redis { |r| r.lpush("queue:rust_default", Sidekiq.dump_json(payload)) }
    back = wait_until { queue("default").find { |job| job["jid"] == payload["jid"] } }
    expect("A: another class goes back to default", back == payload.merge("queue" => "default"), back.inspect)
    Sidekiq.redis { |r| r.del("queue:default") }
  end

  # B. The email.
  def check_send_otp_email
    email = "code@#{DOMAIN}"
    otp = OtpVerification.generate_for(email)

    SendOtpEmailJob.perform_now(otp.id)
    rails = next_request
    expect("B: Rails sends through the sink", rails && rails[:fields]["Action"] == "SendEmail")

    with_worker_on do
      SendOtpEmailJob.perform_later(otp.id)
      expect("B: perform_later never lands in default", queue("default").empty?)
    end
    rust = next_request
    expect("B: Rust sends the same SendEmail", rust && rails && rust[:fields] == rails[:fields],
           diff(rails&.dig(:fields), rust&.dig(:fields)))
    expect("B: byte for byte the same form body (aws-sdk's param order and escaping)", rust && rails && rust[:body] == rails[:body])
    expect("B: the same subject, both languages",
           rust && rust[:fields]["Message.Subject.Data"] == SeeraEmail.otp(otp.otp_code).subject)
    expect("B: the code in the text", rust && rust[:fields]["Message.Body.Text.Data"].include?(otp.otp_code))
    scope = ->(request) { request[:headers]["authorization"].to_s[/Credential=[^\/]+\/\d+\/([^,]+)/, 1] }
    expect("B: signed for the same key, region and service", rust && rails && scope.call(rust) == scope.call(rails),
           [ scope.call(rails), scope.call(rust) ].inspect)
    expect("B: Rust's auth names the key", rust && rust[:headers]["authorization"].include?("Credential=#{AWS[:access_key_id]}/"))

    expired = OtpVerification.generate_for("expired@#{DOMAIN}")
    expired.update_columns(expires_at: 1.minute.ago)
    SendOtpEmailJob.perform_now(expired.id)
    expect("B: Rails sends no expired code", next_request(timeout: 1).nil?)
    with_worker_on { SendOtpEmailJob.perform_later(expired.id) }
    expect("B: Rust sends no expired code", next_request(timeout: 3).nil?)
    expect("B: and does not retry it", Sidekiq.redis { |r| r.zcard("retry") }.zero?)

    rejected = OtpVerification.generate_for(REJECTED)
    rails_error = begin
      SendOtpEmailJob.perform_now(rejected.id)
      nil
    rescue Aws::SES::Errors::ServiceError => e
      e
    end
    next_request
    expect("B: Rails raises MessageRejected", rails_error.is_a?(Aws::SES::Errors::MessageRejected), rails_error.inspect)
    with_worker_on { SendOtpEmailJob.perform_later(rejected.id) }
    next_request
    retried = wait_until { Sidekiq.redis { |r| r.zrange("retry", 0, -1) }.first }
    job = retried && Sidekiq.load_json(retried)
    expect("B: Rust's failed job waits in the retry set as Sidekiq's JobRetry leaves it",
           job && job["queue"] == "rust_default" && job["retry_count"].zero? && job["failed_at"].is_a?(Integer) &&
             job["error_class"] == rails_error.class.name && job["error_message"] == rails_error.message &&
             job["wrapped"] == "SendOtpEmailJob",
           job.inspect)
    Sidekiq.redis { |r| r.del("retry") }
  end

  def diff(a, b)
    return [ a, b ].inspect unless a.is_a?(Hash) && b.is_a?(Hash)

    (a.keys | b.keys).reject { |k| a[k] == b[k] }.map { |k| "#{k}: #{a[k].to_s[0, 80].inspect} vs #{b[k].to_s[0, 80].inspect}" }.join("; ")
  end

  # C. Retention.
  def check_data_retention
    seed_retention!
    expected = nil
    ActiveRecord::Base.transaction do
      DataRetentionJob.perform_now
      expected = retention_state
      raise ActiveRecord::Rollback
    end
    before = retention_state
    expect("C: Rails' run changes something", expected != before)
    with_worker_on do
      DataRetentionJob.perform_later
      expect("C: perform_later never lands in default", queue("default").none? { |j| j["wrapped"] == "DataRetentionJob" })
    end
    wait_until { retention_state != before }
    sleep 0.5 # the job's last batches
    after = retention_state
    expect("C: Rust leaves the rows Rails leaves", after == expected, diff(expected, after))
  end

  # Old and new rows of every kind the job touches, for users under DOMAIN.
  def seed_retention!
    user = User.create!(email: "retention@#{DOMAIN}", password: SecureRandom.hex(16), name: "Retention")
    old = 31.days.ago
    OtpVerification.insert_all!([ { email: "old@#{DOMAIN}", otp_code: "000001", expires_at: 2.days.ago, created_at: 2.days.ago, updated_at: 2.days.ago },
                                  { email: "new@#{DOMAIN}", otp_code: "000002", expires_at: 1.hour.from_now, created_at: 1.hour.ago, updated_at: 1.hour.ago } ])
    [ CvAnalysis, CvImport, LinkedinImport ].each do |model|
      [ [ "failed", old, "old failed text" ], [ "completed", old, "old completed text" ], [ "completed", old, nil ],
        [ "failed", 1.day.ago, "new failed text" ], [ "completed", 1.day.ago, "new text" ] ].each do |status, at, text|
        record = model.new(user: user, status: status, extracted_text: text, created_at: at, updated_at: at)
        record.save!(validate: false)
      end
    end
  end

  def retention_state
    users = User.where("email LIKE ?", "%@#{DOMAIN}").ids
    state = { "otp" => OtpVerification.where("email LIKE ?", "%@#{DOMAIN}").order(:id).pluck(:id) }
    [ CvAnalysis, CvImport, LinkedinImport ].each do |model|
      touched = Arel.sql(ActiveRecord::Base.sanitize_sql([ "updated_at > ?", 1.hour.ago ]))
      state[model.name] = model.where(user_id: users).order(:id).pluck(:id, :status, Arel.sql("extracted_text IS NULL"), touched)
    end
    state
  end

  def cleanup!
    users = User.where("email LIKE ?", "%@#{DOMAIN}").ids
    [ CvAnalysis, CvImport, LinkedinImport ].each { |model| model.where(user_id: users).delete_all }
    OtpVerification.where("email LIKE ?", "%@#{DOMAIN}").delete_all
    User.where(id: users).destroy_all
  end
end

WorkerCrossCheck.run
