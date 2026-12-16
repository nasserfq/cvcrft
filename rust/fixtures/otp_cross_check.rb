# frozen_string_literal: true

# The email code, Rails and Rust in turn (rust/README.md, Sign-in): a front door is running at
# FRONT_DOOR_URL (rust/fixtures/otp-cross-check starts one), and this script, run by
# `rust/rails-server --runner`, posts the login forms through it, sending each request to Rust or
# to Rails on purpose: a `Sentry-Trace` header keeps send_otp in Rails, an `analytics_consent`
# cookie keeps verify_otp in Rails. Then it checks, with Rails' own code:
#
#   A. A code Rust sent: one pending OtpVerification, the job Rust queued runs in Rails' worker
#      (Sidekiq::ActiveJob::Wrapper) and mails that code to that address, and Rails signs in with it.
#   B. A code Rails sent signs in through Rust; Rails reads Rust's session as signed in
#      (GET /auth/status), with a new session id, the CSRF token kept (as Rails keeps it) and Rails' flash.
#   C. Rails and Rust count the same send limit: two sends each, Rails reads 4, the sixth is refused.
#   D. Rails and Rust count the same wrong guesses: after 5 the code is burned for both.
#   E. Only with Sentry on (OTP_CROSS_CHECK_SENTRY_ENVELOPES, the sink's file): the job's
#      `trace_propagation_headers` Rust writes and the ones Rails writes are both what sentry-ruby
#      gives for their trace id (a new trace, the sampler's decision, the head baggage), sampled
#      and sampled out (`oha/`); Rails' worker, through sentry-sidekiq's server middleware,
#      continues Rust's trace and mails the code; Rails' own job names the controller span of the
#      request transaction Rails sent, and Rust sent none for its request. A `baggage` header with
#      no Sentry item keeps send_otp in Rails without touching the trace.
#
# Everything it writes is under @cross.otp.rust.test and TEST-NET-2 addresses, removed first.
require "net/http"

module OtpCrossCheck
  DOMAIN = "cross.otp.rust.test"
  IPS = %w[198.51.100.201 198.51.100.202 198.51.100.203 198.51.100.204 198.51.100.205 198.51.100.206].freeze
  RAILS_TRACE = { "Sentry-Trace" => "0123456789abcdef0123456789abcdef-0123456789abcdef" }.freeze
  RAILS_VERIFY = "analytics_consent=granted"
  RAILS_BAGGAGE = { "Baggage" => "other=1" }.freeze
  LOAD_TEST = "oha/1.4.5"

  module_function

  def run
    base = URI(ENV.fetch("FRONT_DOOR_URL"))
    @http = Net::HTTP.start(base.host, base.port)
    # The runner's executor caches queries; every check must read what the server wrote.
    ActiveRecord::Base.uncached do
      clean!
      sent_by_rust
      sent_by_rails
      shared_send_limit
      shared_attempts
      traced if sentry?
      clean!
    end
    puts "otp cross-check#{" (Sentry on)" if sentry?}: ok"
  ensure
    @http&.finish
  end

  def clean!
    OtpVerification.where("email LIKE ?", "%@#{DOMAIN}").delete_all
    User.where("email LIKE ?", "%@#{DOMAIN}").delete_all
    IPS.each do |ip|
      %w[otp-send-ip otp-verify-ip].each { |name| Rails.cache.delete("rate-limit:auth:#{name}:#{ip}") }
    end
    %w[a b d c1 c2 c3 c4 c5 c6 c7 e1 e2 e3 e4].each { |name| Rails.cache.delete("rate-limit:auth:otp-send-email:#{name}@#{DOMAIN}") }
    Sidekiq.redis do |r|
      r.call("LRANGE", "queue:default", 0, -1).each do |job|
        r.call("LREM", "queue:default", 0, job) if JSON.parse(job)["wrapped"] == "SendOtpEmailJob"
      end
    end
  end

  # A. Rust sends, Rails' worker mails, Rails signs in.
  def sent_by_rust
    email = "a@#{DOMAIN}"
    cookie, token = login_page
    res = post("/auth/send_otp", cookie, { authenticity_token: token, email: email.upcase, privacy_consent: "1" }, ip: IPS[0])
    check res.code == "302" && res["Location"].end_with?("/login?email=#{CGI.escape(email)}&otp_sent=true"), "A: Rust's send redirect: #{res.code} #{res["Location"]}"
    session = read_session(res)
    check session["flash"] == { "discard" => [], "flashes" => { "notice" => I18n.t("ux_i18n.auth.code_sent", locale: :ar) } }, "A: flash #{session["flash"].inspect}"
    otp = OtpVerification.valid.where(email: email).sole
    check otp.otp_code.match?(/\A\d{6}\z/) && (otp.expires_at - otp.created_at).round == 600, "A: the code's row"

    job = queued_jobs.find { |j| j.dig("args", 0, "arguments") == [ otp.id ] } or check(false, "A: no job for #{otp.id}")
    check job["args"][0]["locale"] == "ar", "A: job locale"
    check_trace_headers(job, nil, "A") if sentry?
    mails, = run_job(job)
    check mails.size == 1 && mails[0][:to] == email && mails[0][:body].include?(otp.otp_code) && mails[0][:text].include?(otp.otp_code),
          "A: the worker's mail"

    cookie = follow(res)
    res = post("/auth/verify_otp", "#{cookie}; #{RAILS_VERIFY}", { authenticity_token: token, email: email, otp_code: otp.otp_code, privacy_consent: "1" }, ip: IPS[0])
    check res.code == "302" && res["Location"].end_with?("/resumes/new"), "A: Rails signs in with Rust's code: #{res.code} #{res["Location"]}"
    check otp.reload.verified && User.find_by(email: email)&.privacy_policy_version == PrivacyPolicy::VERSION, "A: consumed, user with consent"
  end

  # B. Rails sends, Rust signs in, Rails reads the session.
  def sent_by_rails
    email = "b@#{DOMAIN}"
    cookie, token = login_page
    before = read_session_cookie(cookie)
    res = post("/auth/send_otp", cookie, { authenticity_token: token, email: email, privacy_consent: "1" }, ip: IPS[1], headers: RAILS_TRACE)
    check res.code == "302" && read_session(res)["flash"], "B: Rails' send"
    cookie = follow(res)
    code = OtpVerification.valid.where(email: email).sole.otp_code
    res = post("/auth/verify_otp", cookie, { authenticity_token: token, email: email, otp_code: code, privacy_consent: "1", return_to: "/resumes" }, ip: IPS[1])
    check res.code == "302" && res["Location"].end_with?("/resumes"), "B: Rust signs in with Rails' code: #{res.code} #{res["Location"]}"
    user = User.find_by!(email: email)
    check user.name == I18n.t("social_auth.default_name", locale: :ar), "B: the default name: #{user.name}"
    check user.privacy_policy_version == PrivacyPolicy::VERSION && user.encrypted_password.start_with?("$2a$04$"), "B: Rust's user row"
    check user.valid_password?("x") == false, "B: BCrypt Rails reads"
    session = read_session(res)
    check session.keys == [ "_csrf_token", "session_id", "warden.user.user.key", "flash" ], "B: session keys #{session.keys}"
    check session["session_id"] != before["session_id"], "B: a new session id"
    check session["_csrf_token"] == before["_csrf_token"], "B: the CSRF token kept, as Rails keeps it"
    check session["warden.user.user.key"] == [ [ user.id ], user.authenticatable_salt ], "B: Warden user"
    check session["flash"] == { "discard" => [], "flashes" => { "notice" => I18n.t("ux_i18n.auth.signed_in", locale: :ar) } }, "B: flash"
    status = get("/auth/status", cookie_of(res))
    check JSON.parse(status.body).dig("user", "id") == user.id, "B: Rails reads Rust's session as signed in: #{status.body}"
  end

  # C. One send limit for both.
  def shared_send_limit
    cookie, token = login_page
    ip = IPS[2]
    send = ->(n, headers = {}) { post("/auth/send_otp", cookie, { authenticity_token: token, email: "c#{n}@#{DOMAIN}", privacy_consent: "1" }, ip: ip, headers: headers) }
    send.(1)
    send.(2, RAILS_TRACE)
    send.(3)
    send.(4, RAILS_TRACE)
    count = Rails.cache.read("rate-limit:auth:otp-send-ip:#{ip}")
    check count == 4, "C: Rails reads #{count.inspect}, not 4"
    check send.(5)["Location"].include?("otp_sent=true"), "C: the fifth is sent"
    res = send.(6)
    check res["Location"].end_with?("/login"), "C: Rust refuses the sixth: #{res["Location"]}"
    check Rails.cache.read("rate-limit:auth:otp-send-ip:#{ip}") == 6, "C: Rails reads 6"
    check send.(7, RAILS_TRACE)["Location"].end_with?("/login"), "C: Rails refuses the seventh"
  end

  # D. One attempt count for both.
  def shared_attempts
    email = "d@#{DOMAIN}"
    code = OtpVerification.generate_for(email).otp_code
    wrong = code == "000000" ? "111111" : "000000"
    cookie, token = login_page
    guess = lambda do |otp_code, rails: false|
      post("/auth/verify_otp", rails ? "#{cookie}; #{RAILS_VERIFY}" : cookie,
           { authenticity_token: token, email: email, otp_code: otp_code }, ip: IPS[3])
    end
    guess.(wrong)
    guess.(wrong, rails: true)
    guess.(wrong)
    guess.(wrong, rails: true)
    check OtpVerification.find_by!(email: email).failed_attempts == 4, "D: four attempts"
    check guess.(wrong)["Location"].include?("otp_sent=true"), "D: the fifth guess"
    check OtpVerification.find_by!(email: email).failed_attempts == 5, "D: burned"
    check guess.(code, rails: true)["Location"].include?("otp_sent=true"), "D: Rails refuses the burned code"
    check guess.(code)["Location"].include?("otp_sent=true"), "D: Rust refuses the burned code"
    check !User.exists?(email: email), "D: nobody signed up"
  end

  # E. Rust's and Rails' trace headers, both sentry-ruby's; Rails' worker continues Rust's trace.
  def traced
    check Sentry.configuration.tracing_enabled?, "E: Sentry traces in this runner"
    cookie, token = login_page
    send = lambda do |name, headers|
      email = "#{name}@#{DOMAIN}"
      res = post("/auth/send_otp", cookie, { authenticity_token: token, email: email, privacy_consent: "1" }, ip: IPS[5], headers: headers)
      check res.code == "302" && res["Location"].include?("otp_sent=true"), "E: #{name}'s send: #{res.code} #{res["Location"]}"
      id = OtpVerification.valid.where(email: email).sole.id
      queued_jobs.find { |j| j.dig("args", 0, "arguments") == [ id ] } or check(false, "E: no job for #{name}")
    end
    rust = send.("e1", {})
    rails = send.("e2", RAILS_BAGGAGE)
    rust_out = send.("e3", { "User-Agent" => LOAD_TEST })
    rails_out = send.("e4", RAILS_BAGGAGE.merge("User-Agent" => LOAD_TEST))
    check_trace_headers(rust, nil, "E: Rust, sampled")
    check_trace_headers(rails, nil, "E: Rails, sampled")
    check_trace_headers(rust_out, LOAD_TEST, "E: Rust, sampled out")
    check_trace_headers(rails_out, LOAD_TEST, "E: Rails, sampled out")
    [ rust, rails ].each { |job| check job["trace_propagation_headers"]["sentry-trace"].end_with?("-1"), "E: sampled" }
    [ rust_out, rails_out ].each { |job| check job["trace_propagation_headers"]["sentry-trace"].end_with?("-0"), "E: sampled out" }

    trace, span = rust["trace_propagation_headers"]["sentry-trace"].split("-")
    mails, transaction = run_job(rust)
    check mails.size == 1 && mails[0][:to] == "e1@#{DOMAIN}", "E: the worker mails Rust's code"
    check transaction && transaction.trace_id == trace && transaction.parent_span_id == span && transaction.sampled == true &&
          transaction.get_baggage.serialize == rust["trace_propagation_headers"]["baggage"] && transaction.status == "ok",
          "E: the worker's transaction continues Rust's trace: #{transaction&.to_h.inspect}"
    _, rails_out_transaction = run_job(rails_out)
    check rails_out_transaction&.sampled == false, "E: the worker keeps Rails' sampled-out decision"

    rails_trace, rails_span = rails["trace_propagation_headers"]["sentry-trace"].split("-")
    sent = wait_for_transactions { |events| events.any? { |e| e.dig("contexts", "trace", "trace_id") == trace && e.dig("contexts", "trace", "op") == "queue.process" } &&
                                            events.any? { |e| e.dig("contexts", "trace", "trace_id") == rails_trace } }
    request = sent.find { |e| e.dig("contexts", "trace", "trace_id") == rails_trace }
    check request.dig("contexts", "trace", "op") == "http.server" &&
          request["spans"].any? { |sp| sp["span_id"] == rails_span && sp["op"] == "view.process_action.action_controller" },
          "E: Rails' job names its request's controller span"
    check sent.none? { |e| e.dig("contexts", "trace", "trace_id") == trace && e.dig("contexts", "trace", "op") == "http.server" },
          "E: Rust answered the send (no request transaction for its trace)"
    worker = sent.find { |e| e.dig("contexts", "trace", "trace_id") == trace }
    check worker.dig("contexts", "trace", "parent_span_id") == span, "E: the worker's transaction reached Sentry under Rust's span"
  end

  def sentry?
    ENV["OTP_CROSS_CHECK_SENTRY_ENVELOPES"].present?
  end

  # The job's `trace_propagation_headers` must be what sentry-ruby gives a request transaction with
  # the job's trace id, as CaptureExceptions starts it (`/auth/send_otp`, source url, this sampler).
  def check_trace_headers(job, user_agent, what)
    headers = job["trace_propagation_headers"]
    trace, span, = headers["sentry-trace"].to_s.split("-")
    check trace.to_s.match?(/\A\h{12}4\h{3}[89ab]\h{15}\z/) && span.to_s.match?(/\A\h{16}\z/), "#{what}: trace ids #{headers.inspect}"
    transaction = Sentry::Transaction.new(trace_id: trace, name: "/auth/send_otp", source: :url, op: "http.server")
    transaction.set_initial_sample_decision(sampling_context: { parent_sampled: nil, env: { "PATH_INFO" => "/auth/send_otp", "HTTP_USER_AGENT" => user_agent } })
    expected = { "sentry-trace" => "#{trace}-#{span}-#{transaction.sampled ? 1 : 0}", "baggage" => transaction.get_baggage.serialize }
    check headers.to_a == expected.to_a, "#{what}: #{headers.inspect}, sentry-ruby gives #{expected.inspect}"
  end

  # The transactions the sink has received once `ready` holds (10 seconds at most).
  def wait_for_transactions(&ready)
    events = []
    50.times do
      events = File.exist?(ENV["OTP_CROSS_CHECK_SENTRY_ENVELOPES"]) ? File.read(ENV["OTP_CROSS_CHECK_SENTRY_ENVELOPES"]).each_line.filter_map { |line| JSON.parse(line) rescue nil } : []
      events = events.select { |e| e.is_a?(Hash) && e["type"] == "transaction" }
      return events if ready.(events)
      sleep 0.2
    end
    check false, "E: the sink got #{events.map { |e| e["contexts"]&.dig("trace")&.values_at("op", "trace_id") }.inspect}"
  end

  def login_page
    res = get("/login")
    check res.code == "200", "GET /login: #{res.code}"
    token = res.body[/id="email-form".*?name="authenticity_token"[^>]*? value="([^"]+)"/m, 1] or check(false, "no token")
    [ cookie_of(res), CGI.unescapeHTML(token) ]
  end

  # The login page a send redirects to, which shows the flash and takes it out of the session.
  def follow(res)
    page = get(URI(res["Location"]).request_uri, cookie_of(res))
    check page.code == "200" && !read_session(page).key?("flash"), "the code step: #{page.code}"
    cookie_of(page)
  end

  def get(path, cookie = nil)
    req = Net::HTTP::Get.new(path)
    req["Cookie"] = cookie if cookie
    req["Accept"] = "text/html"
    @http.request(req)
  end

  def post(path, cookie, fields, ip:, headers: {})
    req = Net::HTTP::Post.new(path)
    req["Cookie"] = cookie
    req["X-Forwarded-For"] = ip
    headers.each { |k, v| req[k] = v }
    req.set_form_data(fields.transform_keys(&:to_s))
    @http.request(req)
  end

  def cookie_of(res)
    res.get_fields("Set-Cookie")&.find { |c| c.start_with?("_cvcraft_session=") }&.split(";")&.first
  end

  def read_session(res)
    cookie = cookie_of(res) or check(false, "no session cookie")
    read_session_cookie(cookie)
  end

  def read_session_cookie(cookie)
    env = Rack::MockRequest.env_for("https://example.test/", "HTTP_COOKIE" => cookie)
    ActionDispatch::Request.new(Rails.application.env_config.merge(env)).cookie_jar.encrypted["_cvcraft_session"]
  end

  def queued_jobs
    Sidekiq.redis { |r| r.call("LRANGE", "queue:default", 0, -1) }.map { |raw| JSON.parse(raw) }
  end

  # The job as Rails' Sidekiq worker runs it, with Amazon SES replaced by a recorder.
  def run_job(job)
    mails = []
    recorder = Module.new do
      define_method(:initialize) { }
      define_method(:send_email) { |to:, subject:, body:, text: nil| mails << { to: to, subject: subject, body: body, text: text } }
    end
    AmazonSesService.prepend(recorder)
    wrapper = Sidekiq::ActiveJob::Wrapper.new
    wrapper.jid = job["jid"]
    unless sentry?
      wrapper.perform(job["args"][0])
      return [ mails, nil ]
    end

    # As Sidekiq's server runs it with sentry-sidekiq: the middleware's transaction, from the job's
    # trace headers.
    transaction = nil
    Sentry::Sidekiq::SentryContextServerMiddleware.new.call(wrapper, job, "default") do
      transaction = Sentry.get_current_scope.get_span
      wrapper.perform(job["args"][0])
    end
    [ mails, transaction ]
  end

  def check(ok, what)
    abort "otp cross-check failed: #{what}" unless ok
  end
end

OtpCrossCheck.run
