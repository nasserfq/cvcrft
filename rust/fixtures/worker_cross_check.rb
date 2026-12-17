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
#   D. StaleWorkSweeperJob: stale and fresh generations, analyses, translations, imports and Seera
#      Apply applications, some charged credits; Rails' perform_now (rolled back) and Rust's run
#      leave the same statuses, messages, metadata and touched rows, and the same refunds (ledger
#      entries and balances). A sent application waiting for its charge is charged the same in
#      both (Sender#charge!: the free use or the credits, the `charge` column).
#   E. CvImportJob and LinkedinImportJob against a local fake Bedrock and Jev (never AWS): for the
#      same rows and the same model replies, Rails' perform and Rust's run send the same Converse
#      bodies (and Jev judgments, emails and phones redacted) to the same model paths, Rust's
#      signed as RubyLLM signs, and leave the same rows (status, parsed_data, error_message); a
#      Jev rejection asks the strong model in both; a reply that is not JSON leaves Rust's job in
#      the retry set 10-20 s out (`sidekiq_retry_in`); the last retry fails the import and refunds
#      its charge as `sidekiq_retries_exhausted` does; an open breaker sends nothing and waits
#      60-90 s; a 500 counts one breaker failure in both.
#   F. AiTranslationJob against the same fake: a professional summary written to a résumé, job
#      descriptions, a Jev rejection, an empty job-descriptions reply (failed and refunded), an
#      Arabic summary the résumé refuses, a too-long english_text (saved with the failure, as
#      Rails' dirty record is), a 500 (kept processing with retryable metadata, 5-15 s retry) and
#      the last retry (failed and refunded): the same requests, rows, résumés and ledger entries.
#   G. CvAnalysisJob: both parts streamed (ConverseStream: the fake answers in AWS event stream
#      frames), side by side: the same requests, the same completed row (results, model, tokens,
#      progress 100); a Jev rejection of both parts asks the strong model (not streamed); an
#      unparseable reply waits in the retry set as Sidekiq's own backoff says; a 500 on both parts
#      counts two breaker failures; the last retry fails the row.
#   H. CvGeneratorJob: a résumé's summary rewritten for a job description: the same Converse and
#      Jev requests, the same row (status, content, tokens, metadata but the PDF's bytes, size and
#      time) and the same PDF as a reader sees it (pdf-reader's text runs, pages, positions and
#      sizes); a Jev rejection asks the strong model; an Arabic summary is translated once; a reply
#      that is not JSON becomes the summary; a cancelled row and another user's row are left alone;
#      no résumé id and another user's résumé fail and refund at once and go to the dead set
#      (`:kill`); a 500 keeps the row processing with the error noted and retries on Sidekiq's
#      backoff; an open breaker waits 60-90 s; the last retry fails and refunds.
#   I. CvBuilderPdfJob: the résumé's English summary written back and a PDF in
#      tmp/pdfs/generated with the same text runs; another user's résumé writes nothing.
#
# Everything it writes is under @worker.rust.test, removed first and last. Redis must be the
# checkout's own database (REDIS_URL): the queues and sets it reads are emptied.
require "socket"
require "tmpdir"
require "active_support/encrypted_configuration"
require "aws-eventstream"

# Unbuffered, so a run that dies shows how far it got in the CI log.
$stdout.sync = true

module WorkerCrossCheck
  DOMAIN = "worker.rust.test"
  MASTER_KEY = "00112233445566778899aabbccddeeff" # dummy, as rust/fixtures/credentials
  AWS = { region: "me-south-1", access_key_id: "AKIDWORKERCHECK", secret_access_key: "not-a-secret",
          from_email: "Seera <no-reply@#{DOMAIN}>" }.freeze
  REJECTED = "rejected@#{DOMAIN}"
  # A local fake Bedrock and Jev (start_bedrock), never AWS: dummy keys.
  AI_ENV = { "AI_PROVIDER" => "bedrock", "AI_MODEL" => "us.amazon.nova-lite-v1:0",
             "AI_STRONG_MODEL" => "us.anthropic.claude-haiku-4-5-20251001-v1:0", "AWS_REGION" => "us-east-1",
             "AWS_ACCESS_KEY_ID" => "AKIDBEDROCKCHECK", "AWS_SECRET_ACCESS_KEY" => "not-a-secret",
             "JEV_API_KEY" => "jev-not-a-secret" } # rubocop:disable Style/MutableConstant

  module_function

  def run
    @failures = []
    redis_flush!
    cleanup!
    @requests = Queue.new
    sink_port = start_sink
    ENV["AWS_ENDPOINT_URL_SES"] = "http://127.0.0.1:#{sink_port}"
    @bedrock = Queue.new
    @bedrock_replies = Queue.new
    @jev_replies = Queue.new
    @part_replies = { scores: Queue.new, details: Queue.new }
    bedrock_port = start_bedrock
    AI_ENV.merge!("AWS_ENDPOINT_URL_BEDROCK_RUNTIME" => "http://127.0.0.1:#{bedrock_port}",
                  "JEV_API_BASE" => "http://127.0.0.1:#{bedrock_port}")
    AI_ENV.each { |k, v| ENV[k] = v }
    RubyLLM.configure do |config|
      config.bedrock_api_key = AI_ENV["AWS_ACCESS_KEY_ID"]
      config.bedrock_secret_key = AI_ENV["AWS_SECRET_ACCESS_KEY"]
      config.bedrock_region = AI_ENV["AWS_REGION"]
      config.bedrock_api_base = AI_ENV["AWS_ENDPOINT_URL_BEDROCK_RUNTIME"]
      config.typesafe_api_key = AI_ENV["JEV_API_KEY"]
      config.typesafe_api_base = AI_ENV["JEV_API_BASE"]
    end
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
          check_stale_work_sweeper
          check_imports
          check_translations
          check_analyses
          check_generations
          check_builder_pdf(root)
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
    # The AI jobs' prompts, which the worker reads from the Ruby files under SEERA_ROOT.
    File.symlink(Rails.root.join("packs").to_s, File.join(root, "packs"))
    # The PDF font (PdfFonts) the PDF jobs embed.
    File.symlink(Rails.root.join("vendor").to_s, File.join(root, "vendor"))
    # DeadJobReporter, which Seera Apply's pinned sources include (the sweeper's charge).
    File.symlink(Rails.root.join("app").to_s, File.join(root, "app"))
  end

  def start_worker(root)
    bin = ENV.fetch("SEERA_BIN", Rails.root.join("rust/app/target/release/seera").to_s)
    env = { "SEERA_RUST_WORKER" => "on", "SEERA_ROOT" => root, "RAILS_MASTER_KEY" => MASTER_KEY,
            "SIDEKIQ_CONCURRENCY" => "2" }.merge(AI_ENV)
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
    expect("A: Coach::TurnJob routes to rust_coach", RustJobRouting.queue_for("Coach::TurnJob", "coach", stopped) == "rust_coach")
    expect("A: MatchJob routes to rust_default", RustJobRouting.queue_for("JobApplications::MatchJob", "default", stopped) == "rust_default")
    expect("A: an unported class stays in its queue", RustJobRouting.queue_for("EmailLoadTestJob", "default", stopped) == "default")
    expect("A: CvGeneratorJob routes to rust_default", RustJobRouting.queue_for("CvGeneratorJob", "default", stopped) == "rust_default")
    expect("A: off by default", RustJobRouting.queue_for("SendOtpEmailJob", "default", {}) == "default")
    expect("A: the switch's original", RustJobRouting.queue_for("SendOtpEmailJob", "rust_default",
                                                                 stopped.merge("RUST_ANYTHING_JOB_SEND_OTP_EMAIL_JOB" => "original")) == "default")

    # A Rails job pushed by hand into rust_default (as if its switch went back to original):
    # the worker hands it back to default unchanged but for queue.
    payload = { "retry" => true, "queue" => "rust_default", "wrapped" => "EmailLoadTestJob",
                "args" => [ { "job_class" => "EmailLoadTestJob", "arguments" => [] } ],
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

  # D. The sweeper.
  def check_stale_work_sweeper
    seed_stale!
    before = sweeper_state
    expected = nil
    ActiveRecord::Base.transaction do
      StaleWorkSweeperJob.perform_now
      expected = sweeper_state
      raise ActiveRecord::Rollback
    end
    expect("D: Rails' run changes something", expected != before)
    expect("D: Rails refunds something", expected["ledger"].size > before["ledger"].size)
    with_worker_on do
      StaleWorkSweeperJob.perform_later
      expect("D: perform_later never lands in default", queue("default").none? { |j| j["wrapped"] == "StaleWorkSweeperJob" })
    end
    wait_until { sweeper_state != before }
    sleep 0.5 # the last rows
    after = sweeper_state
    expect("D: Rust leaves the rows and refunds Rails leaves", after == expected, diff(expected, after))

    # A sent application waiting for its charge: Sender#charge! (UsageGate.allow!) in both.
    user = User.find_by!(email: "sweeper@#{DOMAIN}")
    sent = JobApplications::Application.create!(user: user, posting: stale_posting, status: "sent", channel: "browser")
    sent.update_columns(sent_at: 2.hours.ago)
    unchanged = charge_state
    charged = nil
    ActiveRecord::Base.transaction do
      StaleWorkSweeperJob.perform_now
      charged = charge_state
      raise ActiveRecord::Rollback
    end
    expect("D: Rails charges the sent application", charged != unchanged && charged["applications"].last[5].present?, charged.inspect)
    with_worker_on { StaleWorkSweeperJob.perform_later }
    wait_until { charge_state != unchanged }
    sleep 0.5
    after = charge_state
    expect("D: Rust charges it as Rails does", after == charged, diff(charged, after))
  end

  # A fake Bedrock Converse and Jev: records every request; answers each from the queued replies
  # (a Converse reply: [status, JSON]; Jev: the probability), the defaults when none is queued.
  def start_bedrock
    server = TCPServer.new("127.0.0.1", 0)
    Thread.new do
      loop do
        client = server.accept
        line = client.gets
        headers = {}
        while (h = client.gets) && h != "\r\n"
          name, value = h.split(":", 2)
          headers[name.downcase] = value.strip
        end
        body = client.read(headers["content-length"].to_i)
        path = line.split[1]
        @bedrock << { path: path, headers: headers, body: body }
        part = @part_replies.keys.find { |key| body.include?(PART_MARKERS.fetch(key)) && !@part_replies[key].empty? }
        status, reply =
          if path == "/v1/systemone"
            noul = @jev_replies.empty? ? 0.9 : @jev_replies.pop
            [ 200, { "answers" => { "good" => { "noul" => noul } }, "model" => "jev-1" }.to_json ]
          elsif part
            @part_replies[part].pop
          elsif @bedrock_replies.empty?
            [ 200, converse("{}") ]
          else
            @bedrock_replies.pop
          end
        type = "application/json"
        if path.end_with?("/converse-stream") && status == 200
          reply = event_stream(reply)
          type = "application/vnd.amazon.eventstream"
        end
        client.write("HTTP/1.1 #{status} X\r\nContent-Type: #{type}\r\nContent-Length: #{reply.bytesize}\r\nConnection: close\r\n\r\n")
        client.write(reply)
        client.close
      rescue StandardError => e
        warn "bedrock: #{e.class}: #{e.message}"
      end
    end
    server.addr[1]
  end

  # Which analysis part a Converse request is for, by its system prompt.
  PART_MARKERS = { scores: "section_scores", details: "detailed_feedback" }.freeze

  # A Converse reply as ConverseStream sends it: messageStart, the text in deltas of 40
  # characters, messageStop and the usage, each an AWS event stream frame.
  def event_stream(converse_json)
    reply = JSON.parse(converse_json)
    text = reply.dig("output", "message", "content", 0, "text").to_s
    events = [ [ "messageStart", { "role" => "assistant" } ] ]
    text.scan(/.{1,40}/m).each { |piece| events << [ "contentBlockDelta", { "contentBlockIndex" => 0, "delta" => { "text" => piece } } ] }
    events << [ "contentBlockStop", { "contentBlockIndex" => 0 } ]
    events << [ "messageStop", { "stopReason" => "end_turn" } ]
    events << [ "metadata", { "usage" => reply["usage"], "metrics" => { "latencyMs" => 10 } } ]
    encoder = Aws::EventStream::Encoder.new
    events.map do |type, payload|
      headers = { ":event-type" => type, ":message-type" => "event", ":content-type" => "application/json" }
                .transform_values { |v| Aws::EventStream::HeaderValue.new(value: v, type: "string") }
      encoder.encode(Aws::EventStream::Message.new(headers: headers, payload: StringIO.new(payload.to_json)))
    end.join.b
  end

  def converse(text)
    { "output" => { "message" => { "role" => "assistant", "content" => [ { "text" => text } ] } },
      "stopReason" => "end_turn", "usage" => { "inputTokens" => 100, "outputTokens" => 50, "totalTokens" => 150 } }.to_json
  end

  def drain_bedrock
    requests = []
    requests << @bedrock.pop until @bedrock.empty?
    requests
  end

  # The requests as compared: path, and the parsed body.
  def comparable(requests)
    requests.map { |r| [ r[:path], JSON.parse(r[:body]) ] }
  end

  # Rust's Authorization is RubyLLM's for the same request at its X-Amz-Date.
  def signed_as_ruby_llm?(request)
    return true if request[:path] == "/v1/systemone"

    at = Time.strptime(request[:headers]["x-amz-date"], "%Y%m%dT%H%M%S%z")
    provider = RubyLLM::Providers::Bedrock.new(RubyLLM.config)
    expected = travel_to(at) do
      provider.sign_headers("POST", request[:path], request[:body], base_url: "http://127.0.0.1")["Authorization"]
    end
    expected == request[:headers]["authorization"]
  end

  def travel_to(time)
    singleton = Time.singleton_class
    singleton.alias_method(:__cross_check_now, :now)
    singleton.define_method(:now) { time }
    yield
  ensure
    singleton.alias_method(:now, :__cross_check_now)
    singleton.remove_method(:__cross_check_now)
  end

  def import_state(record)
    record.reload
    [ record.status, record.parsed_data, record.error_message ]
  end

  def new_import(model, user, text, status: "pending")
    model.create!(user: user, status: status, original_filename: "cv.pdf", extracted_text: text)
  end

  def run_rails(job, *args)
    job.new.perform(*args)
    nil
  rescue StandardError => e
    e
  end

  def run_rust(job, *args)
    with_worker_on { job.perform_async(*args) }
  end

  def retry_job(jid)
    payload = wait_until { Sidekiq.redis { |r| r.zrange("retry", 0, -1, withscores: true) }.find { |p, _| Sidekiq.load_json(p)["jid"] == jid } }
    payload && [ Sidekiq.load_json(payload[0]), payload[1] ]
  end

  # E. The import jobs.
  def check_imports
    user = User.create!(email: "imports@#{DOMAIN}", password: SecureRandom.hex(16), name: "Imports")
    text = "Sara Ali\nProduct Manager at Acme 2020-2024\nsara@example.com +966 50 123 4567\nRiyadh"
    reply = "```json\n" + {
      complete_name: "Sara Ali", email: "sara@example.com", city: "Riyadh", professional_summary: "PM.",
      work_experiences: [ { job_title: "Product Manager", company: "Acme", start_date: "2020-01", end_date: "2024-01",
                            is_current: true, responsibilities: [ "Roadmap", " " ] }, { job_title: "", company: "" } ],
      educations: [ { degree: "BSc", institution: "KSU" } ], skills: [ { category: "Tech", skill_names: [ "SQL", "" ] }, { category: "", skill_names: [ "x" ] } ],
      certifications: [ { name: "" } ], languages: [ { language: "Arabic", proficiency: "Native" } ]
    }.to_json + "\n```"

    [ [ CvImport, CvImportJob ], [ LinkedinImport, LinkedinImportJob ] ].each do |model, job|
      name = job.name
      # E1. A good reply, Jev content.
      a = new_import(model, user, text)
      b = new_import(model, user, text)
      drain_bedrock
      @bedrock_replies << [ 200, converse(reply) ]
      error = run_rails(job, a.id)
      rails = drain_bedrock
      @bedrock_replies << [ 200, converse(reply) ]
      run_rust(job, b.id)
      wait_until { b.reload.status == "completed" }
      sleep 0.2
      rust = drain_bedrock
      expect("E: #{name}: Rails completes", error.nil? && a.reload.status == "completed", error.inspect)
      expect("E: #{name}: the same Converse and Jev requests", comparable(rust) == comparable(rails),
             [ comparable(rails), comparable(rust) ].inspect[0, 600])
      expect("E: #{name}: Jev sees no email or phone", rust.any? { |r| r[:path] == "/v1/systemone" && !r[:body].include?("sara@example.com") && r[:body].include?("[phone]") })
      expect("E: #{name}: signed as RubyLLM signs", rust.any? && rust.all? { |r| signed_as_ruby_llm?(r) })
      expect("E: #{name}: the same row", import_state(b) == import_state(a), [ import_state(a), import_state(b) ].inspect)

      # E2. Jev rejects the cheap model's reply: the strong model answers.
      a = new_import(model, user, text)
      b = new_import(model, user, text)
      drain_bedrock
      strong = reply.sub("Sara Ali", "Sara A. Ali")
      @bedrock_replies << [ 200, converse(reply) ] << [ 200, converse(strong) ]
      @jev_replies << 0.2
      run_rails(job, a.id)
      rails = drain_bedrock
      @bedrock_replies << [ 200, converse(reply) ] << [ 200, converse(strong) ]
      @jev_replies << 0.2
      run_rust(job, b.id)
      wait_until { b.reload.status == "completed" }
      sleep 0.2
      rust = drain_bedrock
      expect("E: #{name}: a Jev rejection asks the strong model in both",
             comparable(rust) == comparable(rails) && rails.last[:path].include?("anthropic"), rails.map { |r| r[:path] }.inspect)
      expect("E: #{name}: the strong reply kept", import_state(b) == import_state(a) && a.parsed_data["complete_name"] == "Sara A. Ali")

      # E3. Not JSON: Rails raises, Rust's job waits in the retry set 10-20 s out.
      b = new_import(model, user, text)
      @bedrock_replies << [ 200, converse("Sorry, I cannot.") ]
      jid = run_rust(job, b.id)
      found, score = retry_job(jid)
      delay = score && score - Time.now.to_f
      expect("E: #{name}: an unparseable reply retries as sidekiq_retry_in says",
             found && found["retry_count"].zero? && found["error_class"] == "RuntimeError" && found["queue"] == "rust_default" &&
               delay.between?(5, 21) && b.reload.status == "processing",
             [ found&.slice("retry_count", "error_class", "error_message", "queue"), delay, b.status ].inspect)
      Sidekiq.redis { |r| r.del("retry") }

      # E4. The last retry: fail_active! and the refunds, as sidekiq_retries_exhausted does.
      prefix = model == CvImport ? "cv_import" : "linkedin_import"
      a = new_import(model, user, text, status: "processing")
      b = new_import(model, user, text, status: "processing")
      [ a, b ].each do |import|
        Billing::Credits.grant!(user, 10, reason: "admin_adjustment", key: "imports-grant-#{import.id}")
        Billing::Credits.spend!(user, 2, reason: "overage_document_ai", key: "overage:document_ai:#{user.id}:#{prefix}:#{import.id}")
      end
      bad = [ 400, { "message" => "Malformed input request: missing field" }.to_json ]
      @bedrock_replies << bad
      rails_error = run_rails(job, a.id)
      job.sidekiq_retries_exhausted_block.call({ "args" => [ a.id ] }, rails_error) if rails_error
      ledger = ->(import) { CreditLedgerEntry.where(idempotency_key: "refund:overage:document_ai:#{user.id}:#{prefix}:#{import.id}").pluck(:amount) }
      @bedrock_replies << bad
      payload = { "class" => name, "args" => [ b.id ], "queue" => "rust_default", "retry" => 3, "retry_count" => 2,
                  "backtrace" => true, "jid" => SecureRandom.hex(12), "created_at" => Time.now.to_f, "enqueued_at" => Time.now.to_f }
      Sidekiq.redis { |r| r.lpush("queue:rust_default", Sidekiq.dump_json(payload)) }
      dead = wait_until { Sidekiq.redis { |r| r.zrange("dead", 0, -1) }.map { |j| Sidekiq.load_json(j) }.find { |j| j["jid"] == payload["jid"] } }
      expect("E: #{name}: Rails raises BadRequestError", rails_error.is_a?(RubyLLM::BadRequestError), rails_error.inspect)
      expect("E: #{name}: the last retry ends in the dead set", dead && dead["retry_count"] == 3 && dead["error_class"] == "RubyLLM::BadRequestError", dead.inspect)
      expect("E: #{name}: and fails the row as Rails does", import_state(b) == import_state(a) && a.status == "failed",
             [ import_state(a), import_state(b) ].inspect)
      expect("E: #{name}: and refunds its charge as Rails does", ledger.call(b) == ledger.call(a) && ledger.call(a) == [ 2 ],
             [ ledger.call(a), ledger.call(b) ].inspect)
      Sidekiq.redis { |r| r.del("dead") }

      # E5. An open breaker: nothing sent, the row stays processing, the retry waits it out.
      Rails.cache.write(AiCircuit::OPEN_KEY, 60.seconds.from_now.to_i, expires_in: 60.seconds)
      a = new_import(model, user, text)
      b = new_import(model, user, text)
      drain_bedrock
      rails_error = run_rails(job, a.id)
      jid = run_rust(job, b.id)
      found, score = retry_job(jid)
      delay = score && score - Time.now.to_f
      expect("E: #{name}: an open breaker sends nothing", drain_bedrock.empty? && rails_error.is_a?(AiCircuit::OpenError))
      expect("E: #{name}: and waits 60-90 s", found && found["error_class"] == "AiCircuit::OpenError" && delay.between?(55, 101) &&
                                                import_state(b) == import_state(a), [ found&.slice("error_class"), delay ].inspect)
      Rails.cache.delete(AiCircuit::OPEN_KEY)
      Sidekiq.redis { |r| r.del("retry") }

      # E6. A 500 (after RubyLLM's retries) counts one breaker failure, in both.
      a = new_import(model, user, text)
      b = new_import(model, user, text)
      4.times { @bedrock_replies << [ 500, { "message" => "Internal" }.to_json ] }
      run_rails(job, a.id)
      rails_failures = Rails.cache.read(AiCircuit::FAILURES_KEY)
      rails_attempts = drain_bedrock.size
      Rails.cache.delete(AiCircuit::FAILURES_KEY)
      4.times { @bedrock_replies << [ 500, { "message" => "Internal" }.to_json ] }
      jid = run_rust(job, b.id)
      retry_job(jid)
      rust_attempts = drain_bedrock.size
      expect("E: #{name}: a 500 counts one breaker failure in both",
             rails_failures.to_i == 1 && Rails.cache.read(AiCircuit::FAILURES_KEY).to_i == 1 && rust_attempts == rails_attempts,
             [ rails_failures, Rails.cache.read(AiCircuit::FAILURES_KEY), rails_attempts, rust_attempts ].inspect)
      Rails.cache.delete(AiCircuit::FAILURES_KEY)
      Sidekiq.redis { |r| r.del("retry") }
    end
  end

  def new_resume(user, draft: false)
    Resume.create!(user: user, complete_name: "Sara Ali", email: "sara@example.com", is_draft: draft,
                   professional_summary: "ملخص", professional_summary_english: nil, summary: nil)
  end

  # A translation as the controller saves it; the options its job gets.
  def new_translation(user, arabic, resume, kind, extra = {})
    metadata = { "temperature" => 0.7, "max_tokens" => kind == :jobs_translation ? 2000 : 500,
                 (kind == :jobs_translation ? "job_descriptions" : "professional_summary") => true,
                 "job_id" => SecureRandom.hex(12), "overage_kind" => kind.to_s }.merge(extra)
    translation = AiTranslation.create!(user: user, arabic_text: arabic, resume: resume, ai_model: AiModel.default,
                                        status: "pending", metadata: metadata)
    Billing::Credits.grant!(user, 5, reason: "admin_adjustment", key: "translations-grant-#{translation.id}")
    Billing::Credits.spend!(user, 1, reason: Billing::UsageGate::REASONS.fetch(kind),
                                     key: "overage:#{kind}:#{user.id}:#{metadata['job_id']}")
    [ translation, metadata.merge("translation_id" => translation.id) ]
  end

  # What the two runs must agree on: the row, the metadata without its own ids (a résumé time is
  # compared by presence) and the refund.
  def translation_state(translation)
    translation.reload
    metadata = translation.metadata.except("job_id", "translation_id")
    metadata["resume_updated_at"] = metadata.key?("resume_updated_at") if metadata.key?("resume_updated_at")
    # Rust has no Ruby backtrace to keep (rust/README.md Worker): compared as an Array.
    metadata["backtrace"] = metadata["backtrace"].is_a?(Array) if metadata.key?("backtrace")
    refund = CreditLedgerEntry.where(idempotency_key: "refund:overage:#{translation.metadata['overage_kind']}:" \
                                                      "#{translation.user_id}:#{translation.metadata['job_id']}").pluck(:amount)
    [ translation.status, translation.english_text, translation.translation_quality, translation.tokens_used, metadata, refund ]
  end

  def resume_state(resume)
    resume.reload
    [ resume.professional_summary_english, resume.summary ]
  end

  # Rails' perform and Rust's run of the same translation, each answered by `replies` (and Jev by
  # `jev`); the Bedrock requests of both.
  def translate_both(user, arabic, kind, replies, jev: [], resume: nil, draft: false, extra: {})
    ra = resume && new_resume(user, draft: draft)
    rb = resume && new_resume(user, draft: draft)
    a, oa = new_translation(user, arabic, ra, kind, extra)
    b, ob = new_translation(user, arabic, rb, kind, extra)
    drain_bedrock
    replies.each { |r| @bedrock_replies << r }
    jev.each { |j| @jev_replies << j }
    error = run_rails(AiTranslationJob, arabic, user.id, ra&.id, oa)
    rails = drain_bedrock
    replies.each { |r| @bedrock_replies << r }
    jev.each { |j| @jev_replies << j }
    jid = run_rust(AiTranslationJob, arabic, user.id, rb&.id, ob)
    wait_until { b.reload.status != "pending" && (b.status != "processing" || b.metadata["retryable_error"]) }
    sleep 0.3
    { a: a, b: b, ra: ra, rb: rb, error: error, rails: rails, rust: drain_bedrock, jid: jid }
  end

  # F. AiTranslationJob.
  def check_translations
    user = User.create!(email: "translations@#{DOMAIN}", password: SecureRandom.hex(16), name: "Translations")
    arabic = "مدير منتجات في شركة أكمي، أقود فريقاً من عشرة مهندسين. البريد sara@example.com والهاتف 0501234567"
    summary = converse("```json\n" + { english_text: "Product manager leading a team of ten engineers.",
                                         skills_extracted: [ { name: "Leadership", level: "expert", category: "soft" }, "Roadmaps", { name: " " } ],
                                         translation_notes: "Expanded." }.to_json + "\n```")
    same = lambda do |label, run, resume: false|
      expect("F: #{label}: Rails runs", run[:error].nil?, run[:error].inspect)
      expect("F: #{label}: the same Converse and Jev requests", comparable(run[:rust]) == comparable(run[:rails]),
             [ comparable(run[:rails]), comparable(run[:rust]) ].inspect[0, 800])
      expect("F: #{label}: signed as RubyLLM signs", run[:rust].any? && run[:rust].all? { |r| signed_as_ruby_llm?(r) })
      expect("F: #{label}: the same row", translation_state(run[:b]) == translation_state(run[:a]),
             [ translation_state(run[:a]), translation_state(run[:b]) ].inspect[0, 1500])
      if resume
        expect("F: #{label}: the same résumé", resume_state(run[:rb]) == resume_state(run[:ra]),
               [ resume_state(run[:ra]), resume_state(run[:rb]) ].inspect)
      end
    end

    # F1. A professional summary, written to the résumé (and to a draft's).
    run = translate_both(user, arabic, :summary_translation, [ [ 200, summary ] ], resume: true)
    same.call("summary to a résumé", run, resume: true)
    expect("F: summary to a résumé: completed", run[:a].status == "completed" && run[:ra].summary.start_with?("Product manager"))
    run = translate_both(user, arabic, :summary_translation, [ [ 200, summary ] ], resume: true, draft: true)
    same.call("summary to a draft", run, resume: true)
    run = translate_both(user, arabic, :summary_translation, [ [ 200, converse("Plain English text, no JSON.") ] ])
    same.call("a reply that is not JSON", run)

    # F2. Job descriptions.
    jobs = converse({ jobs: [ { job_title: "مدير", company: "أكمي", responsibilities_english: [ "Led <product> & roadmap" ] } ],
                      skills_extracted: [ { name: "Product" } ], translation_notes: nil }.to_json)
    run = translate_both(user, "[مدير - أكمي]\nقيادة المنتج", :jobs_translation, [ [ 200, jobs ] ])
    same.call("job descriptions", run)

    # F3. A Jev rejection: the strong model's reply is kept.
    strong = converse({ english_text: "Senior product manager." }.to_json)
    run = translate_both(user, arabic, :summary_translation, [ [ 200, summary ], [ 200, strong ] ], jev: [ 0.1 ])
    same.call("a Jev rejection", run)
    expect("F: a Jev rejection: the strong model answers", run[:rails].last[:path].include?("anthropic") &&
                                                           run[:a].english_text == "Senior product manager.")

    # F4. No translated duties: failed, refunded.
    empty = converse({ jobs: [ { job_title: "x", responsibilities_english: [ " " ] } ] }.to_json)
    run = translate_both(user, "[مدير - أكمي]\nقيادة", :jobs_translation, [ [ 200, empty ] ])
    same.call("an empty jobs reply", run)
    expect("F: an empty jobs reply: failed and refunded", translation_state(run[:a]).then { |s| s[0] == "failed" && s[5] == [ 1 ] })

    # F5. An Arabic summary the résumé refuses: failed, the résumé untouched.
    arabic_reply = converse({ english_text: "مدير منتجات" }.to_json)
    run = translate_both(user, arabic, :summary_translation, [ [ 200, arabic_reply ] ], resume: true)
    same.call("an Arabic summary", run, resume: true)
    expect("F: an Arabic summary: failed", run[:a].reload.status == "failed" && run[:ra].reload.summary.nil?)

    # F6. An english_text over 5000 characters: the failure keeps the assigned quality and tokens.
    long = converse({ jobs: [ { job_title: "x", responsibilities_english: [ "Led " * 1400 ] } ] }.to_json)
    run = translate_both(user, "[مدير - أكمي]\nقيادة", :jobs_translation, [ [ 200, long ] ])
    same.call("a too-long english_text", run)
    expect("F: a too-long english_text: failed with its tokens", run[:a].reload.status == "failed" && run[:a].tokens_used == 150)

    # F7. A 500 after RubyLLM's retries: processing, retryable metadata, the retry 5-15 s out.
    run = translate_both(user, arabic, :summary_translation, Array.new(4) { [ 500, { "message" => "Internal" }.to_json ] })
    found, score = retry_job(run[:jid])
    delay = score && score - Time.now.to_f
    expect("F: a 500: Rails raises ServerError", run[:error].is_a?(RubyLLM::ServerError), run[:error].inspect)
    expect("F: a 500: the same row", translation_state(run[:b]) == translation_state(run[:a]),
           [ translation_state(run[:a]), translation_state(run[:b]) ].inspect)
    expect("F: a 500: the retry as sidekiq_retry_in says", found && found["error_class"] == "RubyLLM::ServerError" && delay.between?(3, 16),
           [ found&.slice("error_class", "retry_count"), delay ].inspect)
    Rails.cache.delete(AiCircuit::FAILURES_KEY)
    Sidekiq.redis { |r| r.del("retry") }

    # F8. The last retry: failed with the error's code, refunded.
    a, oa = new_translation(user, arabic, nil, :summary_translation)
    b, ob = new_translation(user, arabic, nil, :summary_translation)
    AiTranslation.where(id: [ a.id, b.id ]).update_all(status: "processing")
    @bedrock_replies << [ 500, { "message" => "Internal" }.to_json ] << [ 500, { "message" => "Internal" }.to_json ] <<
      [ 500, { "message" => "Internal" }.to_json ] << [ 500, { "message" => "Internal" }.to_json ]
    rails_error = run_rails(AiTranslationJob, arabic, user.id, nil, oa)
    AiTranslationJob.sidekiq_retries_exhausted_block.call({ "args" => [ arabic, user.id, nil, oa ] }, rails_error) if rails_error
    Rails.cache.delete(AiCircuit::FAILURES_KEY)
    drain_bedrock
    4.times { @bedrock_replies << [ 500, { "message" => "Internal" }.to_json ] }
    payload = { "class" => "AiTranslationJob", "args" => [ arabic, user.id, nil, ob ], "queue" => "rust_default", "retry" => 3,
                "retry_count" => 2, "backtrace" => true, "jid" => SecureRandom.hex(12), "created_at" => Time.now.to_f,
                "enqueued_at" => Time.now.to_f }
    Sidekiq.redis { |r| r.lpush("queue:rust_default", Sidekiq.dump_json(payload)) }
    dead = wait_until { Sidekiq.redis { |r| r.zrange("dead", 0, -1) }.map { |j| Sidekiq.load_json(j) }.find { |j| j["jid"] == payload["jid"] } }
    expect("F: the last retry ends in the dead set", dead && dead["error_class"] == "RubyLLM::ServerError", dead.inspect)
    expect("F: the last retry fails and refunds as Rails does", translation_state(b) == translation_state(a) &&
                                                               translation_state(a).then { |s| s[0] == "failed" && s[4]["error_code"] == "ai_unavailable" && s[5] == [ 1 ] },
           [ translation_state(a), translation_state(b) ].inspect)
    Rails.cache.delete(AiCircuit::FAILURES_KEY)
    Sidekiq.redis { |r| r.del("dead") }
    drain_bedrock
  end

  def new_analysis(user, text, language: "en", target_job: nil)
    CvAnalysis.create!(user: user, status: "pending", original_filename: "cv.pdf", extracted_text: text,
                       language: language, target_job: target_job)
  end

  def analysis_state(analysis)
    analysis.reload
    [ analysis.status, analysis.progress, analysis.analysis_results, analysis.ai_model, analysis.tokens_used, analysis.error_message ]
  end

  # The requests of a parallel run, in a stable order.
  def sorted(requests)
    comparable(requests).sort_by(&:inspect)
  end

  def queue_parts(scores, details)
    Array(scores).each { |r| @part_replies[:scores] << r }
    Array(details).each { |r| @part_replies[:details] << r }
  end

  # G. CvAnalysisJob.
  def check_analyses
    user = User.create!(email: "analyses@#{DOMAIN}", password: SecureRandom.hex(16), name: "Analyses")
    text = "Sara Ali\nProduct Manager at Acme 2020-2024\nsara@example.com 0501234567\nRiyadh"
    scores = converse({ overall_score: 72, section_scores: { ats_compatibility: { score: 80, feedback: "Good." } },
                        strengths: [ "Clear roles" ], improvements: [ { issue: "No numbers", suggestion: "Add metrics", priority: "high" } ],
                        ats_tips: [] }.to_json)
    details = converse("```json\n" + { detailed_feedback: { work_experience: "Solid." },
                                         keyword_analysis: { found_keywords: [ "roadmap" ], missing_keywords: [ "SQL" ] } }.to_json + "\n```")

    # G1. Both parts streamed, side by side.
    [ [ "en", "Product Manager" ], [ "ar", nil ] ].each do |language, job|
      a = new_analysis(user, text, language: language, target_job: job)
      b = new_analysis(user, text, language: language, target_job: job)
      drain_bedrock
      queue_parts([ [ 200, scores ] ], [ [ 200, details ] ])
      error = run_rails(CvAnalysisJob, a.id)
      rails = drain_bedrock
      queue_parts([ [ 200, scores ] ], [ [ 200, details ] ])
      run_rust(CvAnalysisJob, b.id)
      wait_until { b.reload.status == "completed" }
      sleep 0.2
      rust = drain_bedrock
      label = "G: #{language}"
      expect("#{label}: Rails completes", error.nil? && a.reload.status == "completed", error.inspect)
      expect("#{label}: streamed", rust.count { |r| r[:path].end_with?("/converse-stream") } == 2)
      expect("#{label}: the same ConverseStream and Jev requests", sorted(rust) == sorted(rails),
             [ sorted(rails), sorted(rust) ].inspect[0, 800])
      expect("#{label}: signed as RubyLLM signs", rust.all? { |r| signed_as_ruby_llm?(r) })
      expect("#{label}: the same row", analysis_state(b) == analysis_state(a), [ analysis_state(a), analysis_state(b) ].inspect[0, 1200])
    end

    # G2. Jev rejects both parts: each asks the strong model, not streamed.
    a = new_analysis(user, text)
    b = new_analysis(user, text)
    strong_scores = scores.sub("72", "75")
    drain_bedrock
    queue_parts([ [ 200, scores ], [ 200, strong_scores ] ], [ [ 200, details ], [ 200, details ] ])
    2.times { @jev_replies << 0.1 }
    run_rails(CvAnalysisJob, a.id)
    rails = drain_bedrock
    queue_parts([ [ 200, scores ], [ 200, strong_scores ] ], [ [ 200, details ], [ 200, details ] ])
    2.times { @jev_replies << 0.1 }
    run_rust(CvAnalysisJob, b.id)
    wait_until { b.reload.status == "completed" }
    sleep 0.2
    rust = drain_bedrock
    expect("G: a Jev rejection asks the strong model in both", sorted(rust) == sorted(rails) &&
                                                               rails.count { |r| r[:path].include?("anthropic") && r[:path].end_with?("/converse") } == 2,
           rails.map { |r| r[:path] }.inspect)
    expect("G: a Jev rejection: the same row", analysis_state(b) == analysis_state(a) && a.analysis_results["overall_score"] == 75,
           [ analysis_state(a), analysis_state(b) ].inspect[0, 600])

    # G3. Not JSON: processing, the retry as Sidekiq's own backoff says (15-25 s).
    b = new_analysis(user, text)
    queue_parts([ [ 200, converse("Sorry.") ] ], [ [ 200, details ] ])
    jid = run_rust(CvAnalysisJob, b.id)
    found, score = retry_job(jid)
    delay = score && score - Time.now.to_f
    expect("G: an unparseable reply retries with Sidekiq's backoff",
           found && found["error_class"] == "RuntimeError" && found["queue"] == "rust_default" && delay.between?(13, 26) &&
             b.reload.status == "processing",
           [ found&.slice("error_class", "error_message"), delay, b.status ].inspect)
    Sidekiq.redis { |r| r.del("retry") }

    # G4. A 500 on both parts (after RubyLLM's retries): two breaker failures, in both.
    a = new_analysis(user, text)
    b = new_analysis(user, text)
    failing = Array.new(4) { [ 500, { "message" => "Internal" }.to_json ] }
    drain_bedrock
    queue_parts(failing, failing)
    # The two parts fail at once; Solid Cache's increment locks an existing row but two first
    # increments both insert, so one is lost. Start from a stored 0, as a warm breaker would.
    Rails.cache.write(AiCircuit::FAILURES_KEY, 0, expires_in: AiCircuit::WINDOW)
    rails_error = run_rails(CvAnalysisJob, a.id)
    rails_failures = Rails.cache.read(AiCircuit::FAILURES_KEY)
    rails_attempts = drain_bedrock.size
    Rails.cache.write(AiCircuit::FAILURES_KEY, 0, expires_in: AiCircuit::WINDOW)
    queue_parts(failing, failing)
    jid = run_rust(CvAnalysisJob, b.id)
    found, = retry_job(jid)
    rust_attempts = drain_bedrock.size
    expect("G: a 500 on both parts counts two breaker failures in both",
           rails_error.is_a?(RubyLLM::ServerError) && rails_failures.to_i == 2 && Rails.cache.read(AiCircuit::FAILURES_KEY).to_i == 2 &&
             rust_attempts == rails_attempts && found && found["error_class"] == "RubyLLM::ServerError",
           [ rails_error.class, rails_failures, Rails.cache.read(AiCircuit::FAILURES_KEY), rails_attempts, rust_attempts, found&.slice("error_class") ].inspect)
    Rails.cache.delete(AiCircuit::FAILURES_KEY)
    Sidekiq.redis { |r| r.del("retry") }

    # G5. The last retry fails the row with the error's message.
    a = new_analysis(user, text)
    b = new_analysis(user, text)
    queue_parts([ [ 200, converse("Sorry.") ] ], [ [ 200, details ] ])
    rails_error = run_rails(CvAnalysisJob, a.id)
    CvAnalysisJob.sidekiq_retries_exhausted_block.call({ "args" => [ a.id ] }, rails_error) if rails_error
    queue_parts([ [ 200, converse("Sorry.") ] ], [ [ 200, details ] ])
    payload = { "class" => "CvAnalysisJob", "args" => [ b.id ], "queue" => "rust_default", "retry" => 3, "retry_count" => 2,
                "jid" => SecureRandom.hex(12), "created_at" => Time.now.to_f, "enqueued_at" => Time.now.to_f }
    Sidekiq.redis { |r| r.lpush("queue:rust_default", Sidekiq.dump_json(payload)) }
    dead = wait_until { Sidekiq.redis { |r| r.zrange("dead", 0, -1) }.map { |j| Sidekiq.load_json(j) }.find { |j| j["jid"] == payload["jid"] } }
    # The JSON parser's wording differs on purpose (rust/README.md Worker): compared by its prefix.
    state = ->(x) { analysis_state(x).tap { |s| s[5] = s[5].to_s[/\AFailed to parse AI response as JSON: /] } }
    expect("G: the last retry ends in the dead set and fails the row",
           dead && b.reload.status == "failed" && state.call(b) == state.call(a) && a.status == "failed",
           [ dead&.slice("error_class"), analysis_state(a), analysis_state(b) ].inspect[0, 600])
    Sidekiq.redis { |r| r.del("dead") }
    drain_bedrock
  end

  def new_cv(user, name: "Sara Ali", summary: "Product manager.")
    resume = Resume.create!(user: user, complete_name: name, email: "sara@example.com", phone_number: "0501234567",
                            city: "Riyadh", country: "Saudi Arabia", professional_summary: summary)
    resume.work_experiences.create!(job_title: "Product Manager", company: "Acme & Co", start_date: "2021-03",
                                    is_current: true, responsibilities: "Owned the <roadmap>\nShipped payments\n")
    resume.work_experiences.create!(job_title: "Analyst", company: "Beta", start_date: "2018-01", end_date: "2021-02",
                                    responsibilities: "Built reports")
    resume.skills.create!(category: "Technical", skill_names: [ "SQL", "Python" ])
    resume.skills.create!(category: "Soft", skill_names: [ "Leadership" ])
    resume.skills.create!(category: "Technical", skill_names: [ "Excel", "" ])
    resume.educations.create!(degree: "BSc", institution: "KSU", start_date: "2014-09", end_date: "2018-06", gpa: "4.5")
    resume.certifications.create!(name: "PMP", organization: "PMI", date: "2022")
    resume.languages.create!(language: "Arabic", proficiency: "Native")
    resume
  end

  JOB = "Senior product manager for a payments platform in Riyadh. SQL and stakeholder management."

  # A generation as CvGenerationService saves it, optionally paid with a credit; the job's options.
  def new_generation(user, resume, charged: false, template: nil, status: "processing")
    key = SecureRandom.hex(8) if charged
    metadata = { "complete_name" => "Sara Ali", "ats_template" => template, "overage_key" => key }.compact
    generation = CvGeneration.create!(user: user, resume_id: resume&.id, job_description: JOB, ai_model: AiModel.default,
                                      status: status, metadata: metadata)
    if key
      Billing::Credits.grant!(user, 10, reason: "admin_adjustment", key: "gen-grant-#{generation.id}")
      Billing::Credits.spend!(user, 1, reason: "overage_job_based_generation", key: "overage:job_based_generation:#{user.id}:#{key}")
    end
    [ generation, metadata.merge("force_pdf_regeneration" => true, "cv_generation_id" => generation.id) ]
  end

  def generation_state(generation)
    generation.reload
    # The PDF's bytes and time differ by design, Rust has no Ruby backtrace, the credit keys are each row's own.
    meta = (generation.metadata || {}).except("pdf_data", "pdf_size", "pdf_generated_at", "error_backtrace", "overage_key")
    [ generation.status, generation.generated_content, generation.tokens_used, meta ]
  end

  # The stored PDF as a reader sees it: per page, each run's text, position and size.
  def pdf_runs(generation)
    data = generation.reload.metadata&.dig("pdf_data")
    return nil unless data

    PDF::Reader.new(StringIO.new(Base64.decode64(data))).pages.map do |page|
      page.runs.map { |r| [ r.text, r.x.round(2), r.y.round(2), r.font_size.round(2) ] }
    end
  end

  def refunds(user, metadata)
    key = metadata["overage_key"]
    CreditLedgerEntry.where(user: user, idempotency_key: "refund:overage:job_based_generation:#{user.id}:#{key}").pluck(:amount)
  end

  # Rails' job and Rust's on twin rows; the Rust run waits until the row leaves processing.
  def generate_both(user, resume, replies, jev: [], template: nil, &wait)
    a, a_options = new_generation(user, resume, template: template)
    b, b_options = new_generation(user, resume, template: template)
    drain_bedrock
    replies.each { |r| @bedrock_replies << r }
    jev.each { |j| @jev_replies << j }
    error = run_rails(CvGeneratorJob, JOB, user.id, resume.id, a_options)
    rails = drain_bedrock
    replies.each { |r| @bedrock_replies << r }
    jev.each { |j| @jev_replies << j }
    jid = run_rust(CvGeneratorJob, JOB, user.id, resume.id, b_options)
    (wait || ->(_) { wait_until { b.reload.status != "processing" } }).call(jid)
    sleep 0.2
    [ a, b, error, rails, drain_bedrock, jid ]
  end

  # H. CvGeneratorJob.
  def check_generations
    user = User.create!(email: "generations@#{DOMAIN}", password: SecureRandom.hex(16), name: "Generations")
    resume = new_cv(user)
    good = converse("```json\n" + { professional_summary: "Payments product leader with 5 years shipping <fintech> & SQL-driven roadmaps.",
                                     work_experiences: [ { job_title: "Invented" } ] }.to_json + "\n```")

    # H1. A good reply, in two templates.
    [ nil, "harvard_classic", "original_classic" ].each do |template|
      a, b, error, rails, rust, = generate_both(user, resume, [ [ 200, good ] ], template: template)
      label = "H: #{template || 'default'}"
      expect("#{label}: Rails completes", error.nil? && a.reload.status == "completed", error.inspect)
      expect("#{label}: the same Converse and Jev requests", comparable(rust) == comparable(rails),
             [ comparable(rails), comparable(rust) ].inspect[0, 800])
      expect("#{label}: signed as RubyLLM signs", rust.any? && rust.all? { |r| signed_as_ruby_llm?(r) })
      expect("#{label}: the same row", generation_state(b) == generation_state(a),
             [ generation_state(a), generation_state(b) ].inspect[0, 1500])
      expect("#{label}: the same PDF text runs", pdf_runs(a).present? && pdf_runs(b) == pdf_runs(a),
             [ pdf_runs(a)&.first&.first(8), pdf_runs(b)&.first&.first(8) ].inspect)
    end

    # H2. Jev rejects the cheap reply: the strong model's summary is kept.
    strong = good.sub("Payments product leader", "Payments product executive")
    a, b, _, rails, rust, = generate_both(user, resume, [ [ 200, good ], [ 200, strong ] ], jev: [ 0.2 ])
    expect("H: a Jev rejection asks the strong model in both",
           comparable(rust) == comparable(rails) && rails.last[:path].include?("anthropic"), rails.map { |r| r[:path] }.inspect)
    expect("H: the strong summary kept", generation_state(b) == generation_state(a) && a.generated_content.include?("executive"),
           [ generation_state(a), generation_state(b) ].inspect[0, 600])

    # H3. An Arabic summary is translated once (EnglishSummary).
    arabic = converse({ professional_summary: "قائد منتجات مدفوعات" }.to_json)
    a, b, _, rails, rust, = generate_both(user, resume, [ [ 200, arabic ], [ 200, converse("  Payments product leader.  ") ] ])
    expect("H: an Arabic summary is translated in both", comparable(rust) == comparable(rails) && rails.size == 3,
           comparable(rails).inspect[0, 600])
    expect("H: the translated summary kept", generation_state(b) == generation_state(a) && a.generated_content == "Payments product leader.",
           [ generation_state(a), generation_state(b) ].inspect[0, 600])

    # H4. Not JSON: the reply is the summary.
    a, b, = generate_both(user, resume, [ [ 200, converse("Seasoned payments PM. // no JSON") ] ])
    expect("H: a reply that is not JSON is the summary", generation_state(b) == generation_state(a) && a.status == "completed",
           [ generation_state(a), generation_state(b) ].inspect[0, 600])

    # H4b. JSON with the comments the json gem skips (the system prompt shows them).
    commented = converse("{\n  \"professional_summary\": \"Payments PM.\", // the summary\n  \"skills\": [] /* kept */\n}")
    a, b, = generate_both(user, resume, [ [ 200, commented ] ])
    expect("H: JSON with comments parses as the json gem", generation_state(b) == generation_state(a) && a.generated_content == "Payments PM.",
           [ generation_state(a), generation_state(b) ].inspect[0, 600])

    # H4c. A résumé the PDF port does not draw (an Arabic name): back to Rails before anything.
    arabic_cv = new_cv(user, name: "سارة علي")
    _, options = new_generation(user, arabic_cv)
    drain_bedrock
    jid = with_worker_on { CvGeneratorJob.perform_async(JOB, user.id, arabic_cv.id, options) }
    back = wait_until { queue("default").find { |job| job["jid"] == jid } }
    expect("H: a résumé Rust does not draw goes back to Rails untouched", back && back["args"] == [ JOB, user.id, arabic_cv.id, options.as_json ] &&
                                                                           drain_bedrock.empty?, back.inspect)
    Sidekiq.redis { |r| r.del("queue:default") }

    # H5. A cancelled row, and another user's: nothing asked, nothing written.
    other = User.create!(email: "generations-other@#{DOMAIN}", password: SecureRandom.hex(16), name: "Other")
    cancelled, cancelled_options = new_generation(user, resume, status: "cancelled")
    theirs, theirs_options = new_generation(other, resume)
    drain_bedrock
    before = [ generation_state(cancelled), generation_state(theirs) ]
    jids = [ run_rust(CvGeneratorJob, JOB, user.id, resume.id, cancelled_options),
             run_rust(CvGeneratorJob, JOB, user.id, resume.id, theirs_options) ]
    wait_until { queue("rust_default").empty? }
    sleep 1
    expect("H: a cancelled row and another user's are left alone",
           drain_bedrock.empty? && [ generation_state(cancelled), generation_state(theirs) ] == before && retry_or_dead(jids).empty?)

    # H6. No résumé id, and another user's résumé: failed and refunded at once, killed.
    [ [ "no résumé id", nil, "ArgumentError" ], [ "another user's résumé", new_cv(other).id, "ActiveRecord::RecordNotFound" ] ].each do |label, resume_id, klass|
      a, a_options = new_generation(user, resume, charged: true)
      b, b_options = new_generation(user, resume, charged: true)
      rails_error = run_rails(CvGeneratorJob, JOB, user.id, resume_id, a_options)
      CvGeneratorJob.sidekiq_retries_exhausted_block.call({ "args" => [ JOB, user.id, resume_id, a_options ] }, rails_error) if rails_error
      jid = run_rust(CvGeneratorJob, JOB, user.id, resume_id, b_options)
      dead = wait_until { Sidekiq.redis { |r| r.zrange("dead", 0, -1) }.map { |j| Sidekiq.load_json(j) }.find { |j| j["jid"] == jid } }
      expect("H: #{label}: Rails raises #{klass}", rails_error.class.name == klass, rails_error.inspect)
      expect("H: #{label}: killed at once", dead && dead["retry_count"].zero? && dead["error_class"] == klass &&
                                              dead["error_message"] == rails_error.message, dead.inspect)
      expect("H: #{label}: failed and refunded as Rails", generation_state(b).values_at(0, 1, 2) == generation_state(a).values_at(0, 1, 2) &&
                                                         b.metadata["error"] == a.metadata["error"] && a.status == "failed" &&
                                                         refunds(user, b_options) == refunds(user, a_options) && refunds(user, a_options) == [ 1 ],
             [ generation_state(a), generation_state(b), refunds(user, a_options), refunds(user, b_options) ].inspect[0, 800])
      Sidekiq.redis { |r| r.del("dead") }
    end

    # H7. A 500 (after RubyLLM's retries): processing, the error noted, Sidekiq's backoff.
    failing = Array.new(4) { [ 500, { "message" => "Internal" }.to_json ] }
    a, b, rails_error, rails, rust, jid = generate_both(user, resume, failing) { |id| retry_job(id) }
    found, score = retry_job(jid)
    delay = score && score - Time.now.to_f
    expect("H: a 500 keeps the row processing with the error, as Rails",
           rails_error.is_a?(RubyLLM::ServerError) && generation_state(b) == generation_state(a) && a.status == "processing" &&
             a.metadata["error"].present? && b.metadata["error_backtrace"].is_a?(Array),
           [ generation_state(a), generation_state(b) ].inspect[0, 600])
    expect("H: and retries on Sidekiq's backoff", found && found["error_class"] == "RubyLLM::ServerError" &&
                                                  delay.between?(13, 26) && rust.size == rails.size,
           [ found&.slice("error_class"), delay, rails.size, rust.size ].inspect)
    Sidekiq.redis { |r| r.del("retry") }
    Rails.cache.delete(AiCircuit::FAILURES_KEY)

    # H8. An open breaker: nothing sent, 60-90 s.
    Rails.cache.write(AiCircuit::OPEN_KEY, 60.seconds.from_now.to_i, expires_in: 60.seconds)
    _, b_options = new_generation(user, resume)
    drain_bedrock
    jid = run_rust(CvGeneratorJob, JOB, user.id, resume.id, b_options)
    found, score = retry_job(jid)
    delay = score && score - Time.now.to_f
    expect("H: an open breaker sends nothing and waits 60-90 s",
           drain_bedrock.empty? && found && found["error_class"] == "AiCircuit::OpenError" && delay.between?(55, 101),
           [ found&.slice("error_class"), delay ].inspect)
    Rails.cache.delete(AiCircuit::OPEN_KEY)
    Sidekiq.redis { |r| r.del("retry") }

    # H9. The last retry: failed and refunded, as sidekiq_retries_exhausted does.
    a, a_options = new_generation(user, resume, charged: true)
    b, b_options = new_generation(user, resume, charged: true)
    bad = [ 400, { "message" => "Malformed input request: missing field" }.to_json ]
    @bedrock_replies << bad
    rails_error = run_rails(CvGeneratorJob, JOB, user.id, resume.id, a_options)
    CvGeneratorJob.sidekiq_retries_exhausted_block.call({ "args" => [ JOB, user.id, resume.id, a_options ] }, rails_error) if rails_error
    @bedrock_replies << bad
    payload = { "class" => "CvGeneratorJob", "args" => [ JOB, user.id, resume.id, b_options ], "queue" => "rust_default", "retry" => 3,
                "retry_count" => 2, "backtrace" => true, "jid" => SecureRandom.hex(12), "created_at" => Time.now.to_f,
                "enqueued_at" => Time.now.to_f }
    Sidekiq.redis { |r| r.lpush("queue:rust_default", Sidekiq.dump_json(payload)) }
    dead = wait_until { Sidekiq.redis { |r| r.zrange("dead", 0, -1) }.map { |j| Sidekiq.load_json(j) }.find { |j| j["jid"] == payload["jid"] } }
    expect("H: the last retry ends in the dead set", dead && dead["retry_count"] == 3 && dead["error_class"] == "RubyLLM::BadRequestError", dead.inspect)
    expect("H: and fails and refunds as Rails", generation_state(b) == generation_state(a) && a.status == "failed" &&
                                                refunds(user, b_options) == refunds(user, a_options) && refunds(user, a_options) == [ 1 ],
           [ generation_state(a), generation_state(b), refunds(user, a_options), refunds(user, b_options) ].inspect[0, 800])
    Sidekiq.redis { |r| r.del("dead") }
    drain_bedrock
  end

  def retry_or_dead(jids)
    Sidekiq.redis { |r| r.zrange("retry", 0, -1) + r.zrange("dead", 0, -1) }.map { |j| Sidekiq.load_json(j) }.select { |j| jids.include?(j["jid"]) }
  end

  # I. CvBuilderPdfJob: Rails' run, then Rust's on a twin résumé.
  def check_builder_pdf(root)
    user = User.create!(email: "builder@#{DOMAIN}", password: SecureRandom.hex(16), name: "Builder")
    other = User.create!(email: "builder-other@#{DOMAIN}", password: SecureRandom.hex(16), name: "Other")
    a = new_cv(user, summary: "```Product manager who ships.```")
    b = new_cv(user, summary: "```Product manager who ships.```")
    rails_dir = Rails.root.join("tmp/pdfs/generated")
    rust_dir = File.join(root, "tmp/pdfs/generated")
    result = CvBuilderPdfJob.new.perform({ "resume_id" => a.id, "user_id" => user.id, "template" => "harvard_classic" })
    before = Dir[File.join(rust_dir, "*.pdf")]
    with_worker_on { CvBuilderPdfJob.perform_async({ "resume_id" => b.id, "user_id" => user.id, "template" => "harvard_classic" }) }
    written = wait_until { (Dir[File.join(rust_dir, "*.pdf")] - before).first }
    runs = ->(path) { PDF::Reader.new(path).pages.map { |page| page.runs.map { |r| [ r.text, r.x.round(2), r.y.round(2), r.font_size.round(2) ] } } }
    expect("I: Rails renders", result[:status] == "success" && File.exist?(result[:file_path]), result.inspect)
    expect("I: the same English summary written back", b.reload.professional_summary_english == a.reload.professional_summary_english &&
                                                       a.professional_summary_english == "Product manager who ships.",
           [ a.professional_summary_english, b.professional_summary_english ].inspect)
    expect("I: the same PDF text runs in tmp/pdfs/generated", written && runs.call(written) == runs.call(result[:file_path]))
    theirs = new_cv(other)
    before = Dir[File.join(rust_dir, "*.pdf")]
    jid = with_worker_on { CvBuilderPdfJob.perform_async({ "resume_id" => theirs.id, "user_id" => user.id }) }
    wait_until { queue("rust_cv_builder").empty? }
    sleep 1
    expect("I: another user's résumé writes nothing", theirs.reload.professional_summary_english.nil? &&
                                                       Dir[File.join(rust_dir, "*.pdf")] == before && retry_or_dead([ jid ]).empty?)
  end

  def stale_posting
    @stale_employer ||= JobApplications::Employer.create!(name: "Sweeper", ats: "greenhouse", identifier: "sweeper-#{SecureRandom.hex(3)}")
    id = SecureRandom.hex(4)
    JobApplications::Posting.create!(employer: @stale_employer, external_id: id, title: "PM", url: "https://example.com/#{id}",
                                     apply_url: "https://example.com/#{id}", fetched_at: Time.current)
  end

  # Rows of every kind the sweeper reads, stale (2 hours) and fresh (1 minute), some charged.
  def seed_stale!
    user = User.create!(email: "sweeper@#{DOMAIN}", password: SecureRandom.hex(16), name: "Sweeper")
    Billing::Credits.grant!(user, 50, reason: "admin_adjustment", key: "sweeper-grant-#{user.id}")
    charge = lambda do |kind, key|
      Billing::Credits.spend!(user, Billing::UsageGate.cost(kind), reason: Billing::UsageGate::REASONS.fetch(kind),
                                                                   key: "overage:#{kind}:#{user.id}:#{key}", metadata: { "kind" => kind.to_s, "request_key" => key })
    end
    stale = 2.hours.ago
    fresh = 1.minute.ago
    at = ->(record, time) { record.update_columns(created_at: time, updated_at: time) }

    [ [ "processing", stale, { "overage_key" => "gen-paid", "job_description" => "x" } ],
      [ "processing", stale, nil ], [ "processing", fresh, { "overage_key" => "gen-fresh" } ],
      [ "completed", stale, { "overage_key" => "gen-done" } ], [ "processing", stale, { "error" => "old", "overage_key" => "gen-free" } ] ]
      .each do |status, time, metadata|
        generation = CvGeneration.new(user: user, status: status, job_description: "PM", ai_model: "m", metadata: metadata)
        generation.save!(validate: false)
        at.call(generation, time)
      end
    charge.call(:job_based_generation, "gen-paid")
    charge.call(:job_based_generation, "gen-fresh")

    [ [ "pending", stale ], [ "processing", stale ], [ "processing", fresh ], [ "completed", stale ] ].each do |status, time|
      analysis = CvAnalysis.new(user: user, status: status, original_filename: "cv.pdf", error_message: "earlier")
      analysis.save!(validate: false)
      at.call(analysis, time)
    end

    [ [ "pending", stale, { "job_id" => "tr-paid", "overage_kind" => "summary_translation" } ],
      [ "processing", stale, { "job_id" => "tr-free" } ],
      [ "processing", stale, { "job_id" => "tr-uncharged", "overage_kind" => "jobs_translation" } ],
      [ "processing", fresh, { "job_id" => "tr-fresh", "overage_kind" => "summary_translation" } ],
      [ "failed", stale, { "job_id" => "tr-failed" } ] ].each do |status, time, metadata|
        translation = AiTranslation.new(user: user, status: status, arabic_text: "نص عربي طويل", ai_model: "m", metadata: metadata)
        translation.save!(validate: false)
        at.call(translation, time)
      end
    charge.call(:summary_translation, "tr-paid")
    charge.call(:summary_translation, "tr-fresh")

    [ CvImport, LinkedinImport ].each do |model|
      prefix = model == CvImport ? "cv_import" : "linkedin_import"
      [ [ "pending", stale, true ], [ "processing", stale, false ], [ "processing", fresh, true ], [ "completed", stale, true ] ]
        .each do |status, time, paid|
          import = model.new(user: user, status: status, original_filename: "cv.pdf")
          import.save!(validate: false)
          at.call(import, time)
          charge.call(:document_ai, "#{prefix}:#{import.id}") if paid
        end
    end

    [ [ "preparing", stale, {} ], [ "preparing", fresh, {} ], [ "queued", stale, { hold: "paused" } ],
      [ "sending", stale, { claimed_at: stale, attempts: 1 } ], [ "sending", stale, { claimed_at: stale, attempts: 3 } ],
      [ "sending", stale, { claimed_at: stale, attempts: 1, submit_clicked_at: stale } ],
      [ "sending", fresh, { claimed_at: fresh, attempts: 1 } ] ].each do |status, time, attrs|
        app = JobApplications::Application.create!(user: user, posting: stale_posting, status: status, channel: "browser")
        app.update_columns(attrs.merge(created_at: time, updated_at: time))
      end
  end

  def sweeper_state
    users = User.where("email LIKE ?", "%@#{DOMAIN}").ids
    touched = Arel.sql(ActiveRecord::Base.sanitize_sql([ "updated_at > ?", 10.minutes.ago ]))
    {
      "generations" => CvGeneration.where(user_id: users).order(:id).pluck(:id, :status, :metadata, touched),
      "analyses" => CvAnalysis.where(user_id: users).order(:id).pluck(:id, :status, :error_message, :progress, touched),
      "translations" => AiTranslation.where(user_id: users).order(:id).pluck(:id, :status, :english_text, :metadata, touched),
      "cv_imports" => CvImport.where(user_id: users).order(:id).pluck(:id, :status, :error_message, touched),
      "linkedin_imports" => LinkedinImport.where(user_id: users).order(:id).pluck(:id, :status, :error_message, touched),
      "applications" => JobApplications::Application.where(user_id: users).order(:id)
                                                    .pluck(:id, :status, :error_code, :hold, :claimed_at, :charge, touched),
      "ledger" => CreditLedgerEntry.where(user_id: users).order(:id).pluck(:amount, :balance_after, :reason, :idempotency_key, :metadata),
      "balances" => User.where(id: users).order(:id).pluck(:credit_balance)
    }
  end

  # The sweeper's state with the users' free uses (`job_applications_count`, which `UsageGate.allow!` consumes).
  def charge_state
    users = User.where("email LIKE ?", "%@#{DOMAIN}").ids
    sweeper_state.merge("free uses" => User.where(id: users).order(:id).pluck(:job_applications_count))
  end

  def cleanup!
    users = User.where("email LIKE ?", "%@#{DOMAIN}").ids
    [ CvAnalysis, CvImport, LinkedinImport, CvGeneration, AiTranslation, JobApplications::Application,
      CreditLedgerEntry ].each { |model| model.where(user_id: users).delete_all }
    Resume.where(user_id: users).destroy_all
    JobApplications::Employer.where("identifier LIKE ?", "sweeper-%").find_each do |employer|
      JobApplications::Posting.where(employer_id: employer.id).delete_all
      employer.delete
    end
    OtpVerification.where("email LIKE ?", "%@#{DOMAIN}").delete_all
    User.where(id: users).destroy_all
  end
end

WorkerCrossCheck.run
