# frozen_string_literal: true

# Coach::TurnJob in the Rust worker against Rails (rust/README.md, Worker), run by
# rust/fixtures/coach-turn-cross-check through `rust/rails-server --runner`. A local fake Bedrock
# and Jev answer both (never AWS). For each case, twin chats (one user each) get the same
# messages and the same model replies; Rails runs `Coach::TurnJob.perform_now`, the Rust worker
# runs the job Rails' `perform_later` routed to it. Then both must have:
#
#   - sent the same Converse, ConverseStream and Jev requests (paths and parsed bodies, the
#     structured-output schema parsed too), Rust's signed as RubyLLM signs;
#   - left the same rows: the chat's draft and proposals (proposal ids aside), the messages
#     (role, decrypted content, fields, whether the turn ended), the user's ledger entries and
#     balance, the breaker's Solid Cache entries;
#   - broadcast the same Solid Cable rows on `coach:<chat id>` (the ids aside): the same
#     `draft`, `proposal`, `done` and `error` payloads in the same order, and `chunk`s whose
#     texts only grow, each the start of the final text, the last one the whole of it.
#
# Cases: A. a scratch turn: text, save_section, ask_fields, an invalid section, review_cv judged
# by Jev, then a second round's answer, with whitespace-only deltas dropped. B. an import whose
# draft is extracted first, two proposals (the summary and a job by a string index), next_step
# with Jev's answer unusable (the fast model judges), an unknown tool and a missing argument.
# C. a 400 from the model: the turn ended, its credit refunded, `error`. D. the breaker open:
# nothing asked, refunded. E. a 500 four times (Faraday's retries): one breaker failure in each.
# F. the last message not the user's (ArgumentError). G. a reply over the content limit.
#
# Everything it writes is under @turn.rust.test, removed first and last.
require "aws-eventstream"
require "tmpdir"
require "active_support/encrypted_configuration"

module CoachTurnCrossCheck
  DOMAIN = "turn.rust.test"
  MASTER_KEY = "00112233445566778899aabbccddeeff" # dummy, as rust/fixtures/credentials
  AI_ENV = { "AI_PROVIDER" => "bedrock", "AI_MODEL" => "us.amazon.nova-lite-v1:0", "AWS_REGION" => "us-east-1",
             "AWS_ACCESS_KEY_ID" => "AKIDCOACHCHECK", "AWS_SECRET_ACCESS_KEY" => "not-a-secret",
             "JEV_API_KEY" => "jev-not-a-secret" } # rubocop:disable Style/MutableConstant

  module_function

  def run
    @failures = []
    cleanup!
    @requests = Queue.new
    @replies = Queue.new
    @jev = Queue.new
    port = start_fake
    AI_ENV.merge!("AWS_ENDPOINT_URL_BEDROCK_RUNTIME" => "http://127.0.0.1:#{port}", "JEV_API_BASE" => "http://127.0.0.1:#{port}")
    AI_ENV.each { |k, v| ENV[k] = v }
    RubyLLM.configure do |config|
      config.bedrock_api_key = AI_ENV["AWS_ACCESS_KEY_ID"]
      config.bedrock_secret_key = AI_ENV["AWS_SECRET_ACCESS_KEY"]
      config.bedrock_region = AI_ENV["AWS_REGION"]
      config.bedrock_api_base = AI_ENV["AWS_ENDPOINT_URL_BEDROCK_RUNTIME"]
      config.typesafe_api_key = AI_ENV["JEV_API_KEY"]
      config.typesafe_api_base = AI_ENV["JEV_API_BASE"]
    end
    Dir.mktmpdir("coach-turn-cross-check") do |root|
      write_root(root)
      worker = start_worker(root)
      begin
        ActiveRecord::Base.uncached do
          case_scratch
          case_import
          case_bad_request
          case_open_breaker
          case_server_error
          case_not_the_users
          case_too_long
        end
      ensure
        Process.kill("TERM", worker)
        Process.wait(worker)
      end
    end
    cleanup!
    if @failures.empty?
      puts "coach turn cross-check: ok"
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

  def users = User.where("email LIKE ?", "%@#{DOMAIN}")

  def cleanup!
    ids = users.pluck(:id)
    chats = Coach::Chat.where(user_id: ids).pluck(:id)
    SolidCable::Message.where(channel: chats.map { |id| "coach:#{id}" }).delete_all
    CreditLedgerEntry.where(user_id: ids).delete_all
    Coach::Message.where(coach_chat_id: chats).delete_all
    Coach::Chat.where(id: chats).delete_all
    users.delete_all
    breaker_reset!
    Sidekiq.redis do |r|
      %w[coach rust_coach].each { |q| r.del("queue:#{q}") }
      r.del("retry", "dead")
    end
  end

  def breaker_reset! = Rails.cache.delete_multi([ AiCircuit::FAILURES_KEY, AiCircuit::OPEN_KEY ])

  # --- the Rust worker ---

  def write_root(root)
    config = File.join(root, "config")
    FileUtils.mkdir_p(config)
    File.write(File.join(config, "master.key"), MASTER_KEY)
    ActiveSupport::EncryptedConfiguration.new(
      config_path: File.join(config, "credentials.yml.enc"), key_path: File.join(config, "master.key"),
      env_key: "COACH_TURN_CROSS_CHECK_UNUSED", raise_if_missing_key: true
    ).write({ "unused" => true }.to_yaml)
    File.delete(File.join(config, "master.key"))
    %w[packs app vendor].each { |dir| File.symlink(Rails.root.join(dir).to_s, File.join(root, dir)) }
    File.symlink(Rails.root.join("config/initializers").to_s, File.join(config, "initializers"))
    File.symlink(Rails.root.join("config/cable.yml").to_s, File.join(config, "cable.yml"))
  end

  def start_worker(root)
    bin = ENV.fetch("SEERA_BIN", Rails.root.join("rust/app/target/release/seera").to_s)
    env = { "SEERA_RUST_WORKER" => "on", "SEERA_ROOT" => root, "RAILS_MASTER_KEY" => MASTER_KEY,
            "SIDEKIQ_CONCURRENCY" => "2" }.merge(AI_ENV)
    log = ENV.fetch("COACH_TURN_CROSS_CHECK_LOG", File::NULL)
    pid = Process.spawn(env, bin, "worker", out: log, err: log)
    sleep 1
    abort "the Rust worker did not start (#{log})" unless Process.waitpid(pid, Process::WNOHANG).nil?
    abort "Coach::TurnJob is not on in the Rust worker (#{log})" unless File.read(log).include?("RUST_ANYTHING_JOB_COACH_TURN_JOB on")
    pid
  end

  # --- the fake Bedrock and Jev ---

  # Records every request; answers each from @replies (Bedrock) or @jev (Jev). A reply is
  # [status, body] or [:stream, events]; an event is [type, payload] or a number of seconds to
  # wait before the next.
  def start_fake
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
        @requests << { path:, headers:, body: }
        if path == "/v1/systemone"
          reply = @jev.empty? ? { "answers" => {} } : @jev.pop
          write(client, 200, "application/json", reply.to_json)
        elsif @replies.empty?
          write(client, 500, "application/json", { message: "no reply queued" }.to_json)
        else
          status, payload = @replies.pop
          if status == :stream
            client.write("HTTP/1.1 200 OK\r\nContent-Type: application/vnd.amazon.eventstream\r\nConnection: close\r\n\r\n")
            payload.each { |event| event.is_a?(Numeric) ? sleep(event) : client.write(frame(*event)) }
          else
            write(client, status, "application/json", payload.to_json)
          end
        end
        client.close
      rescue StandardError => e
        warn "fake: #{e.class}: #{e.message}"
      end
    end
    server.addr[1]
  end

  def write(client, status, type, body)
    client.write("HTTP/1.1 #{status} X\r\nContent-Type: #{type}\r\nContent-Length: #{body.bytesize}\r\nConnection: close\r\n\r\n#{body}")
  end

  def frame(type, payload)
    headers = { ":event-type" => type, ":message-type" => "event", ":content-type" => "application/json" }
              .transform_values { |v| Aws::EventStream::HeaderValue.new(value: v, type: "string") }
    Aws::EventStream::Encoder.new.encode(Aws::EventStream::Message.new(headers:, payload: StringIO.new(payload.to_json))).b
  end

  # A streamed reply: text deltas (a pause after the first), then the tool calls, each input in
  # pieces of 9 characters.
  def stream(texts: [], tools: [])
    events = [ [ "messageStart", { "role" => "assistant" } ] ]
    texts.each_with_index do |text, i|
      events << [ "contentBlockDelta", { "contentBlockIndex" => 0, "delta" => { "text" => text } } ]
      events << 0.2 if i.zero?
    end
    events << [ "contentBlockStop", { "contentBlockIndex" => 0 } ] unless texts.empty?
    tools.each_with_index do |(id, name, input), i|
      events << [ "contentBlockStart", { "contentBlockIndex" => i + 1, "start" => { "toolUse" => { "toolUseId" => id, "name" => name } } } ]
      input.to_json.scan(/.{1,9}/m).each do |piece|
        events << [ "contentBlockDelta", { "contentBlockIndex" => i + 1, "delta" => { "toolUse" => { "input" => piece } } } ]
      end
      events << [ "contentBlockStop", { "contentBlockIndex" => i + 1 } ]
    end
    events << [ "messageStop", { "stopReason" => tools.empty? ? "end_turn" : "tool_use" } ]
    events << [ "metadata", { "usage" => { "inputTokens" => 10, "outputTokens" => 5, "totalTokens" => 15 } } ]
    [ :stream, events ]
  end

  def converse(text)
    [ 200, { "output" => { "message" => { "role" => "assistant", "content" => [ { "text" => text } ] } },
             "stopReason" => "end_turn", "usage" => { "inputTokens" => 10, "outputTokens" => 5 } } ]
  end

  def jev_judgment(choice, score)
    sections = Coach::Draft::SECTIONS
    levels = (0...Coach::Judge::LEVELS.size).to_h { |i| [ i.to_s, 0.25 ] }
    legend = (0...Coach::Judge::LEVELS.size).to_h { |i| [ i.to_s, Coach::Judge::LEVELS[i] ] }
    answers = sections.to_h { |s| [ s, { "score" => score, "legend" => legend, "probabilities" => levels, "confidence" => 0.8 } ] }
    answers["next_step"] = { "choice" => choice, "probabilities" => sections.to_h { |s| [ s, 0.125 ] }, "confidence" => 0.7 }
    { "answers" => answers, "model" => "jev-1" }
  end

  def drain
    out = []
    out << @requests.pop until @requests.empty?
    out
  end

  # The requests as compared: path and body, the schema string parsed.
  def comparable(requests)
    requests.map do |r|
      body = JSON.parse(r[:body])
      if (schema = body.dig("outputConfig", "textFormat", "structure", "jsonSchema"))
        schema["schema"] = JSON.parse(schema["schema"])
      end
      [ r[:path], body ]
    end
  end

  def signed_as_ruby_llm?(request)
    return true if request[:path] == "/v1/systemone"

    at = Time.strptime(request[:headers]["x-amz-date"], "%Y%m%dT%H%M%S%z")
    provider = RubyLLM::Providers::Bedrock.new(RubyLLM.config)
    singleton = Time.singleton_class
    singleton.alias_method(:__cross_check_now, :now)
    singleton.define_method(:now) { at }
    expected = provider.sign_headers("POST", request[:path], request[:body], base_url: "http://127.0.0.1")["Authorization"]
    singleton.alias_method(:now, :__cross_check_now)
    singleton.remove_method(:__cross_check_now)
    expected == request[:headers]["authorization"]
  end

  # --- the runs ---

  # A user, a chat and its messages ([role, content] pairs), the last user message charged a
  # credit when `charged`.
  def setup(name, path, messages, charged: false, draft: {})
    user = User.create!(email: "#{name}@#{DOMAIN}", password: SecureRandom.hex(16), name: "Turn #{name}")
    chat = Coach::Chat.create!(user:, path:, draft:)
    # Earlier checks may have left rows on a channel of the same name (the cable database outlives theirs).
    SolidCable::Message.where(channel: "coach:#{chat.id}").delete_all
    created = messages.map { |role, content| chat.messages.create!(role:, content:) }
    turn = created.reverse.find { |m| m.role == "user" }
    if charged && turn
      Billing::Credits.grant!(user, 3, reason: "purchase", key: "turn-cross-#{user.id}")
      Billing::Credits.spend!(user, 1, reason: "coach_message", key: Coach.charge_key(turn))
    end
    [ user, chat, turn ]
  end

  def run_rails(chat, turn)
    Coach::TurnJob.perform_now(chat.id, turn&.id)
  end

  def run_rust(chat, turn)
    previous = ENV["SEERA_RUST_WORKER"]
    ENV["SEERA_RUST_WORKER"] = "on"
    Coach::TurnJob.perform_later(chat.id, turn&.id)
    ENV["SEERA_RUST_WORKER"] = previous
    deadline = Time.now + 30
    until broadcasts(chat).any? { |m| %w[done error].include?(m["type"]) }
      return false if Time.now > deadline

      sleep 0.1
    end
    sleep 0.3
    true
  end

  def broadcasts(chat)
    SolidCable::Message.where(channel: "coach:#{chat.id}").order(:id).map { |m| JSON.parse(m.payload) }
  end

  # The chat's broadcasts, chunks checked and taken out, ids replaced by stand-ins.
  def broadcast_state(chat)
    rows = SolidCable::Message.where(channel: "coach:#{chat.id}").order(:id).to_a
    payloads = rows.map { |m| JSON.parse(m.payload) }
    chunks = payloads.select { |p| p["type"] == "chunk" }.map { |p| p["text"] }
    done = payloads.find { |p| p["type"] == "done" }
    final = done && done["text"]
    grows = chunks.each_cons(2).all? { |a, b| b.start_with?(a) && b.size > a.size }
    prefix = chunks.all? { |c| final.nil? || final.start_with?(c) }
    events = payloads.reject { |p| p["type"] == "chunk" }.map do |p|
      p = p.deep_dup
      p["message_id"] = "id" if p.key?("message_id")
      p["proposal"]["id"] = "id" if p["proposal"].is_a?(Hash)
      p
    end
    { events:, chunks_grow: grows, chunks_prefix: prefix, last_chunk: chunks.last,
      channel_hashes: rows.map(&:channel_hash).uniq == [ SolidCable::Message.channel_hash_for("coach:#{chat.id}") ] }
  end

  def row_state(user, chat)
    chat.reload
    { draft: chat.draft, proposals: chat.proposals.map { |p| p.merge("id" => p["id"].to_s.match?(/\A\h{8}\z/) ? "hex" : p["id"]) },
      messages: chat.messages.order(:id).map { |m| [ m.role, m.content, m.fields, m.turn_ended? ] },
      ledger: CreditLedgerEntry.where(user_id: user.id).order(:id).map { |e| [ e.amount, e.reason, e.idempotency_key.sub(/\d+\z/, "N"), e.metadata.keys ] },
      balance: user.reload.credit_balance }
  end

  def breaker_state
    [ Rails.cache.read(AiCircuit::FAILURES_KEY), Rails.cache.read(AiCircuit::OPEN_KEY).present? ]
  end

  # One case: `prepare` queues the replies (and sets the breaker) before each run.
  def both(name, path, messages, charged: false, draft: {}, prepare: -> { })
    states = %w[rails rust].map do |side|
      user, chat, turn = setup("#{name}-#{side}", path, messages, charged:, draft:)
      breaker_reset!
      drain
      prepare.call
      if side == "rails"
        run_rails(chat, turn)
      else
        expect("#{name}: Rust ran the job", run_rust(chat, turn))
      end
      requests = drain
      leftover = @replies.size
      @replies.pop until @replies.empty?
      @jev.pop until @jev.empty?
      { requests: comparable(requests), signed: requests.all? { |r| signed_as_ruby_llm?(r) }, rows: row_state(user, chat),
        cable: broadcast_state(chat), breaker: breaker_state, leftover: }
    end
    rails, rust = states
    expect("#{name}: the same requests", rails[:requests] == rust[:requests], diff(rails[:requests], rust[:requests]))
    expect("#{name}: Rust's requests signed as RubyLLM signs", rust[:signed])
    expect("#{name}: the same rows", rails[:rows] == rust[:rows], diff(rails[:rows], rust[:rows]))
    expect("#{name}: the same broadcasts", rails[:cable] == rust[:cable], diff(rails[:cable], rust[:cable]))
    expect("#{name}: the same breaker", rails[:breaker] == rust[:breaker], [ rails[:breaker], rust[:breaker] ].inspect)
    expect("#{name}: every reply used", rails[:leftover].zero? && rust[:leftover].zero?, [ rails[:leftover], rust[:leftover] ].inspect)
    breaker_reset!
    if ENV["COACH_TURN_CROSS_CHECK_VERBOSE"]
      puts "     #{name}: #{rails[:requests].size} requests, #{rails[:cable][:events].map { |e| e['type'] }.join(' ')}, #{rails[:rows].inspect[0, 600]}"
    end
    rails
  end

  def diff(a, b)
    return nil if a == b

    "rails=#{a.inspect[0, 1500]}\n     rust=#{b.inspect[0, 1500]}"
  end

  # A. A scratch turn.
  def case_scratch
    messages = [ [ "assistant", "What is your first and last name?" ], [ "user", "Sara <Ali> & \"co\"" ] ]
    state = both("A", "scratch", messages, charged: true, prepare: lambda {
      @replies << stream(texts: [ "Nice to meet you, ", "Sara!", " ", "\n\n" ],
                         tools: [ [ "t1", "save_section", { section: "header", json: { complete_name: "Sara Ali", city: "Riyadh", extra: 1 }.to_json } ],
                                  [ "t2", "ask_fields", { fields: [ { label: "  Email (in English) ", type: "email" }, "Phone", { label: "", type: "x" }, { label: 5, type: "date_range" } ].to_json } ],
                                  [ "t3", "save_section", { section: "education", json: "[{\"degree\":\"BSc\"}]" } ],
                                  [ "t4", "review_cv", {} ] ])
      @jev << jev_judgment("skills", 1.5)
      @replies << stream(texts: [ "What is ", "your email?" ])
    })
    expect("A: the reply", state[:rows][:messages].last == [ "assistant", "Nice to meet you, Sara!What is your email?",
                                                             [ { "label" => "Email (in English)", "type" => "email" },
                                                               { "label" => "Phone", "type" => "text" },
                                                               { "label" => "5", "type" => "date_range" } ], false ],
           state[:rows][:messages].last.inspect)
    expect("A: chunks", state[:cable][:chunks_grow] && state[:cable][:chunks_prefix] &&
                        state[:cable][:last_chunk] == "Nice to meet you, Sara!What is your email?")
  end

  # B. An import, extracted first.
  def case_import
    cv = "Sara Ali\nProduct Manager at Acme, 2020-01 to now\nBSc, KSU 2016\n" * 3
    extracted = { complete_name: "Sara Ali", email: " ", professional_summary: "Product manager.",
                  work_experience: [ { job_title: "PM", company: "Acme", start_date: "2020-01", is_current: true, responsibilities: [ "Ran <things>" ] },
                                     { job_title: "Dev" } ],
                  education: [ { degree: "BSc", institution: "KSU", start_date: "2016-09", gpa: "4.5" } ],
                  skills: [ { category: "Tools", skill_names: "Jira" } ], languages: "Arabic" }
    both("B", "import", [ [ "user", cv ], [ "assistant", "I read your CV." ], [ "user", "Improve it" ] ], prepare: lambda {
      @replies << converse(extracted.to_json)
      @replies << stream(texts: [ "Here are two ideas." ],
                         tools: [ [ "p1", "propose_rewrite", { section: "professional_summary", after: "Product manager who ships." } ],
                                  [ "p2", "propose_rewrite", { section: "work_experience", index: "0", after: "Led <a> team\n\n  Shipped & grew  \n" } ],
                                  [ "p3", "propose_rewrite", { section: "work_experience", index: 3, after: "x" } ],
                                  [ "p4", "propose_rewrite", { section: "skills", after: "x" } ],
                                  [ "n1", "next_step", {} ],
                                  [ "u1", "delete_cv", {} ],
                                  [ "m1", "save_section", { section: "header" } ],
                                  [ "k1", "ask_fields", { fields: "[]", extra: 1 } ] ])
      @jev << { "answers" => { "next_step" => { "choice" => "nowhere" } } }
      @replies << converse({ next_step: "nowhere", scores: { header: 0.9, professional_summary: "0.2", work_experience: 2 } }.to_json)
      @replies << stream(texts: [ "Accept or reject them." ])
    })
  end

  # C. The model refuses the request.
  def case_bad_request
    both("C", "scratch", [ [ "user", "Hello" ] ], charged: true, prepare: lambda {
      @replies << [ 400, { message: "Malformed input request" } ]
    })
  end

  # D. The breaker is open.
  def case_open_breaker
    both("D", "scratch", [ [ "user", "Hello" ] ], charged: true, prepare: lambda {
      Rails.cache.write(AiCircuit::OPEN_KEY, 1.minute.from_now.to_i, expires_in: 1.minute)
    })
  end

  # E. A 500 every time: Faraday's retries, one breaker failure.
  def case_server_error
    both("E", "scratch", [ [ "user", "Hello" ] ], charged: true, prepare: lambda {
      4.times { @replies << [ 500, { message: "Internal" } ] }
    })
  end

  # F. The last message is the coach's.
  def case_not_the_users
    both("F", "scratch", [ [ "user", "Hello" ], [ "assistant", "Hi" ] ], charged: true)
  end

  # G. A reply past the content limit.
  def case_too_long
    both("G", "scratch", [ [ "user", "Hello" ] ], charged: true, prepare: lambda {
      @replies << stream(texts: [ "a" * 10_000, "b" * 10_001 ])
    })
  end
end

CoachTurnCrossCheck.run
