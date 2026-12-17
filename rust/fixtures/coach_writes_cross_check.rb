# frozen_string_literal: true

# The Coach and Seera Apply writes, Rails and Rust in turn (rust/README.md, Coach and Seera Apply
# writes): a front door is running at FRONT_DOOR_URL (rust/fixtures/coach-writes-cross-check starts
# one, with its fallback journal at FRONT_DOOR_JOURNAL), and this script, run by
# `rust/rails-server --runner`, posts through it, then checks with Rails' own code:
#
#   A. A message Rust saved: Rails decrypts its content, sees the turn running, counts it in
#      `Coach.daily_count`, reads the rate-limit entry; a second message, through Rails (a
#      `X-HTTP-Method-Override: POST` keeps it there) and through Rust, is refused (409) while the
#      turn runs.
#   B. The Coach::TurnJob Rust pushed: Sidekiq normalizes it to the same keys; a browser's WebSocket
#      to /cable through the front door subscribes to the chat (Coach::ChatChannel), Rails' worker
#      code runs the job (the model's reply stubbed), and the socket receives its chunks and `done`
#      with the saved reply; the turn has then ended.
#   C. A chat Rust created: Rails reads it and its opening question (decrypted, in the user's
#      locale) with the two name fields; a reject Rust answered leaves the other proposal.
#   D. Seera Apply: the preference and the MatchJob Rust wrote (Rails deserializes the job to
#      MatchJob for the user), the profile Rust saved (valid, consented, sending), the switch Rust
#      paused, and an approve Rust answered (the row queued, SendJob with `retry: false` as
#      Sidekiq normalizes it, for that row).
#
# None of the checked requests may be in the fallback journal (Rust answered them). Everything it
# writes is under @cross.cw.rust.test, removed first and last.
require "net/http"
require "socket"

module CoachWritesCrossCheck
  DOMAIN = "cross.cw.rust.test"
  # `X-HTTP-Method-Override: POST` keeps a request in Rails (the front door's writes leave every
  # override to Rails; Rack::MethodOverride reads it as the POST it is) without touching the trace.
  RAILS = { "X-HTTP-Method-Override" => "POST" }.freeze

  module_function

  def run
    @base = URI(ENV.fetch("FRONT_DOOR_URL"))
    @journal = ENV.fetch("FRONT_DOOR_JOURNAL")
    # sentry-ruby's Net::HTTP patch would add `Sentry-Trace` and `Baggage` (Rails' answer).
    Sentry.configuration.propagate_traces = false if Sentry.initialized?
    @http = Net::HTTP.start(@base.host, @base.port)
    ActiveRecord::Base.uncached do
      %w[coach_chats coach_messages].each { |t| ActiveRecord::Base.connection.reset_pk_sequence!(t) }
      clean!
      message_by_rust
      chat_by_rust
      clean!
      apply_by_rust
      clean!
    end
    puts "coach writes cross-check: ok"
  ensure
    @http&.finish
  end

  def users = User.where("email LIKE ?", "%@#{DOMAIN}")

  def clean!
    ids = users.pluck(:id)
    ids.each do |id|
      Rails.cache.delete("rate-limit:coach/chats:coach-message:#{id}")
      Rails.cache.delete("rate-limit:coach/chats:coach-chat:#{id}")
      Rails.cache.delete("rate-limit:job_applications/profiles:seera-apply-profile:#{id}")
      Rails.cache.delete("rate-limit:job_applications/applications:seera-apply-application:#{id}")
    end
    chats = Coach::Chat.where(user_id: ids).pluck(:id)
    apps = JobApplications::Application.where(user_id: ids).pluck(:id)
    Sidekiq.redis do |r|
      %w[coach default apply_browser].each do |queue|
        r.call("LRANGE", "queue:#{queue}", 0, -1).each do |raw|
          job = JSON.parse(raw) rescue {}
          first = job.dig("args", 0, "arguments", 0) if job["wrapped"]
          mine = (job["wrapped"] == "Coach::TurnJob" && chats.include?(first)) ||
                 (job["wrapped"] == "JobApplications::MatchJob" && ids.include?(first)) ||
                 (job["wrapped"] == "JobApplications::SendJob" && apps.include?(first))
          r.call("LREM", "queue:#{queue}", 0, raw) if mine
        end
      end
    end
    Coach::Message.where(coach_chat_id: chats).delete_all
    Coach::Chat.where(id: chats).delete_all
    JobApplications::Application.where(user_id: ids).delete_all
    posting = JobApplications::Posting.find_by(external_id: "cross-cw")
    posting&.delete
    JobApplications::Employer.where(identifier: "cross-cw").delete_all
    JobApplications::Profile.where(user_id: ids).delete_all
    JobApplications::Preference.where(user_id: ids).delete_all
    users.delete_all
  end

  def user(name, locale: "en")
    User.create!(email: "#{name}@#{DOMAIN}", name: "Cross #{name}", password: SecureRandom.hex(16), locale:)
  end

  def check(ok, what)
    return if ok

    journal = File.exist?(@journal.to_s) ? File.read(@journal).lines.last(3).join : ""
    abort "coach writes cross-check: #{what}\n#{journal}"
  end

  # --- requests ---

  def real_token(user) = Digest::SHA256.digest("cross-cw-#{user.id}")

  def cookie(user)
    session = { "session_id" => Digest::MD5.hexdigest("cross-cw-#{user.id}"),
                "warden.user.user.key" => [ [ user.id ], user.authenticatable_salt ],
                "_csrf_token" => Base64.urlsafe_encode64(real_token(user), padding: false) }
    env = Rack::MockRequest.env_for("https://example.test/")
    jar = ActionDispatch::Request.new(Rails.application.env_config.merge(env)).cookie_jar
    jar.encrypted["_cvcraft_session"] = { value: session }
    "_cvcraft_session=#{Rack::Utils.escape(jar['_cvcraft_session'])}; locale=#{user.locale}"
  end

  def token(user)
    raw = OpenSSL::HMAC.digest("SHA256", real_token(user), "!real_csrf_token")
    pad = SecureRandom.random_bytes(32)
    Base64.urlsafe_encode64(pad + pad.bytes.zip(raw.bytes).map { |a, b| (a ^ b).chr }.join, padding: false)
  end

  def post_json(user, path, body, headers = {})
    req = Net::HTTP::Post.new(path, { "Content-Type" => "application/json", "X-CSRF-Token" => token(user),
                                      "Cookie" => cookie(user) }.merge(headers))
    req.body = body.to_json
    @http.request(req)
  end

  def post_form(user, path, fields)
    req = Net::HTTP::Post.new(path, { "Content-Type" => "application/x-www-form-urlencoded", "Cookie" => cookie(user),
                                      "Accept" => "text/html" })
    req.body = URI.encode_www_form([ [ "authenticity_token", token(user) ] ] + fields.to_a)
    @http.request(req)
  end

  # Rust answered: the front door's fallback journal has no line for the path since `mark`.
  def mark = File.exist?(@journal) ? File.size(@journal) : 0

  def by_rust(path, since)
    lines = File.exist?(@journal) ? File.read(@journal).byteslice(since..).to_s.lines : []
    lines.none? { |line| JSON.parse(line)["path"] == path }
  end

  def queued(queue)
    Sidekiq.redis { |r| r.call("LRANGE", "queue:#{queue}", 0, -1) }.map { |raw| JSON.parse(raw) }
  end

  def normalized_keys(job)
    item = Sidekiq::Client.new.send(:normalize_item, job.merge("class" => Sidekiq::ActiveJob::Wrapper,
                                                               "wrapped" => job["wrapped"].constantize))
    item.keys - %w[trace_propagation_headers enqueued_at]
  end

  # A and B.
  def message_by_rust
    user = user("coach", locale: "ar")
    chat = Coach::Chat.create!(user:, path: "scratch")
    chat.messages.create!(role: "assistant", content: "ما اسمك؟")
    path = "/coach/chats/#{chat.id}/message"
    since = mark
    text = "أنا سارة، مهندسة <Backend> & \"Rails\" " * 6
    res = post_json(user, path, { content: text })
    check res.code == "202" && by_rust(path, since), "A: Rust's answer #{res.code}"
    message = chat.messages.order(:id).last
    check message.role == "user" && message.content == text && message.valid?, "A: Rails decrypts Rust's message"
    check chat.reload.turn_running? && Coach.daily_count(user) == 1, "A: the turn runs and counts"
    check Rails.cache.read("rate-limit:coach/chats:coach-message:#{user.id}") == 1, "A: the rate-limit entry"
    res = post_json(user, path, { content: "again" }, RAILS)
    check res.code == "409", "A: Rails refuses the second turn: #{res.code}"
    since = mark
    res = post_json(user, path, { content: "again" })
    check res.code == "409" && by_rust(path, since), "A: Rust refuses the second turn: #{res.code}"
    check chat.messages.count == 2 && Rails.cache.read("rate-limit:coach/chats:coach-message:#{user.id}") == 3,
          "A: nothing saved for the refusals, one counter for both"

    job = queued("coach").find { |j| j["wrapped"] == "Coach::TurnJob" && j.dig("args", 0, "arguments") == [ chat.id, message.id ] }
    check job, "B: no Coach::TurnJob for Rust's message"
    check normalized_keys(job) == job.keys - %w[trace_propagation_headers enqueued_at], "B: the job's keys as Sidekiq normalizes them"
    check job.dig("args", 0, "locale") == "ar", "B: the job's locale"
    socket = cable(user, chat)
    fake = Object.new
    def fake.reply
      yield "مرحبًا "
      sleep 0.3
      yield "سارة"
      "مرحبًا سارة"
    end
    def fake.fields = []
    original = Coach::Agent.method(:new)
    Coach::Agent.define_singleton_method(:new) { |*_args, **_kwargs| fake }
    begin
      Sidekiq::ActiveJob::Wrapper.new.perform(job["args"][0])
    ensure
      Coach::Agent.define_singleton_method(:new, original)
    end
    received = []
    deadline = Time.now + 15
    # Action Cable may deliver `done` before the last chunk (the job says so), so wait for both.
    until (received.any? { |m| m["type"] == "done" } && received.any? { |m| m["type"] == "chunk" }) || Time.now > deadline
      frame = read_frame(socket, deadline)
      next unless frame

      data = JSON.parse(frame)
      received << data["message"] if data["message"]
    end
    socket.close
    reply = chat.messages.order(:id).last
    check reply.role == "assistant" && reply.content == "مرحبًا سارة", "B: the worker saved the reply"
    done = received.find { |m| m["type"] == "done" }
    check done && done["message_id"] == reply.id && done["text"] == "مرحبًا سارة", "B: the socket got `done`: #{received}"
    check received.any? { |m| m["type"] == "chunk" && "مرحبًا سارة".start_with?(m["text"]) }, "B: the socket got the chunks: #{received}"
    check !chat.reload.turn_running?, "B: the turn ended"
  end

  # A browser's WebSocket to /cable through the front door, subscribed to the chat.
  def cable(user, chat)
    socket = TCPSocket.new(@base.host, @base.port)
    key = SecureRandom.base64(16)
    socket.write("GET /cable HTTP/1.1\r\nHost: #{@base.host}:#{@base.port}\r\nUpgrade: websocket\r\n" \
                 "Connection: Upgrade\r\nSec-WebSocket-Key: #{key}\r\nSec-WebSocket-Version: 13\r\n" \
                 "Sec-WebSocket-Protocol: actioncable-v1-json\r\nOrigin: https://#{@base.host}:#{@base.port}\r\n" \
                 "Cookie: #{cookie(user)}\r\n\r\n")
    head = +""
    head << socket.readpartial(1) until head.end_with?("\r\n\r\n")
    check head.start_with?("HTTP/1.1 101"), "B: /cable through the front door: #{head.lines.first}"
    deadline = Time.now + 10
    welcome = JSON.parse(read_frame(socket, deadline) || "{}")
    check welcome["type"] == "welcome", "B: no welcome: #{welcome}"
    identifier = { channel: "Coach::ChatChannel", chat_id: chat.id }.to_json
    write_frame(socket, { command: "subscribe", identifier: }.to_json)
    loop do
      frame = read_frame(socket, deadline)
      check frame, "B: no subscription confirmed"
      data = JSON.parse(frame)
      break if data["type"] == "confirm_subscription"
      check data["type"] != "reject_subscription", "B: subscription rejected"
    end
    socket
  end

  # One text frame's payload (pings skipped by the caller), or nil past the deadline.
  def read_frame(socket, deadline)
    loop do
      return nil unless IO.select([ socket ], nil, nil, [ deadline - Time.now, 0 ].max)

      first, second = socket.read(2).bytes
      length = second & 0x7f
      length = socket.read(2).unpack1("n") if length == 126
      length = socket.read(8).unpack1("Q>") if length == 127
      payload = socket.read(length).force_encoding(Encoding::UTF_8)
      opcode = first & 0x0f
      return nil if opcode == 0x8
      next unless opcode == 0x1

      return payload unless JSON.parse(payload)["type"] == "ping"
    end
  end

  def write_frame(socket, text)
    bytes = text.b
    mask = SecureRandom.random_bytes(4).bytes
    header = [ 0x81 ].pack("C")
    header << (bytes.bytesize < 126 ? [ 0x80 | bytes.bytesize ].pack("C") : [ 0x80 | 126, bytes.bytesize ].pack("Cn"))
    socket.write(header + mask.pack("C*") + bytes.bytes.each_with_index.map { |b, i| b ^ mask[i % 4] }.pack("C*"))
  end

  # C.
  def chat_by_rust
    user = user("chat", locale: "en")
    since = mark
    res = post_form(user, "/coach/chats", { "path" => "scratch" })
    chat = Coach::Chat.where(user:).sole
    check res.code == "302" && res["location"].end_with?("/coach/chats/#{chat.id}") && by_rust("/coach/chats", since),
          "C: Rust's answer #{res.code} #{res['location']}"
    opening = chat.messages.sole
    check chat.valid? && opening.role == "assistant" && opening.content == I18n.t("coach.first_question", locale: :en) &&
          opening.fields == [ { "label" => I18n.t("coach.first_name", locale: :en), "type" => "text" },
                              { "label" => I18n.t("coach.last_name", locale: :en), "type" => "text" } ],
          "C: Rails reads Rust's chat"
    chat.update!(proposals: [ { "id" => "a", "section" => "professional_summary", "after" => "x" },
                              { "id" => "b", "section" => "professional_summary", "after" => "y" } ])
    path = "/coach/chats/#{chat.id}/reject"
    since = mark
    res = post_json(user, path, { proposal_id: "a" })
    check res.code == "200" && by_rust(path, since), "C: Rust's reject #{res.code}"
    check chat.reload.proposals.map { |p| p["id"] } == [ "b" ] && chat.draft == {}, "C: Rails reads the proposals left"
  end

  # D.
  def apply_by_rust
    user = user("apply", locale: "ar")
    since = mark
    res = post_form(user, "/my-jobs/preferences", [ [ "_method", "patch" ], [ "preference[titles]", "Backend Engineer, مطور" ],
                                                    [ "preference[cities][]", "" ], [ "preference[cities][]", "riyadh" ] ])
    check res.code == "302" && by_rust("/my-jobs/preferences", since), "D: Rust's preferences #{res.code}"
    preference = JobApplications::Preference.find_by!(user:)
    check preference.valid? && preference.ready? && preference.titles == [ "Backend Engineer", "مطور" ], "D: Rails reads the preference"
    job = queued("default").find { |j| j["wrapped"] == "JobApplications::MatchJob" && j.dig("args", 0, "arguments") == [ user.id ] }
    check job && normalized_keys(job) == job.keys - %w[trace_propagation_headers enqueued_at], "D: MatchJob"
    check ActiveJob::Arguments.deserialize(job.dig("args", 0, "arguments")) == [ user.id ] &&
          job.dig("args", 0, "job_class") == "JobApplications::MatchJob", "D: MatchJob's arguments"

    since = mark
    res = post_form(user, "/my-jobs/setup", { "_method" => "patch", "profile[nationality]" => "Saudi",
                                              "profile[visa_status]" => "saudi_citizen", "profile[notice_period]" => "one_month",
                                              "profile[expected_salary_sar]" => "12,000", "profile[phone]" => "+966 50 000 0000",
                                              "profile[linkedin_url]" => "https://www.linkedin.com/in/cross", "consent" => "1" })
    check res.code == "302" && by_rust("/my-jobs/setup", since), "D: Rust's setup #{res.code}"
    profile = JobApplications::Profile.find_by!(user:)
    check profile.valid? && profile.consented? && profile.sending? && profile.expected_salary_sar == 12_000, "D: Rails reads the profile"
    since = mark
    res = post_form(user, "/my-jobs/sending", { "_method" => "patch", "state" => "paused" })
    check res.code == "302" && by_rust("/my-jobs/sending", since) && profile.reload.paused? && profile.consented?, "D: the switch"

    employer = JobApplications::Employer.create!(name: "Cross", ats: "greenhouse", identifier: "cross-cw")
    posting = JobApplications::Posting.create!(employer:, external_id: "cross-cw", title: "Engineer", url: "https://example.test/j",
                                               apply_url: "https://example.test/j/apply", fetched_at: Time.current)
    application = JobApplications::Application.create!(user:, posting:, status: "needs_approval", channel: "browser")
    path = "/my-jobs/applications/#{application.id}/approve"
    since = mark
    res = post_form(user, path, { "_method" => "patch" })
    check res.code == "302" && by_rust(path, since), "D: Rust's approve #{res.code}"
    application.reload
    check application.status == "queued" && application.hold.nil? && application.approved_at.present?, "D: Rails reads the approval"
    job = queued("apply_browser").find { |j| j["wrapped"] == "JobApplications::SendJob" && j.dig("args", 0, "arguments") == [ application.id ] }
    check job && job["retry"] == false && normalized_keys(job) == job.keys - %w[trace_propagation_headers enqueued_at], "D: SendJob #{job}"
  end
end

CoachWritesCrossCheck.run
