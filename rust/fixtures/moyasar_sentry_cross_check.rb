# frozen_string_literal: true

# Buying with SENTRY_DSN set, Rails and Rust in turn (rust/README.md, Buying with Sentry): run by
# rust/fixtures/moyasar-sentry-cross-check, which starts a TLS Moyasar (MOYASAR_API_URL, answering
# as MOYASAR_MODE_FILE says), a local Sentry (SENTRY_SINK_OUT) and the front door at FRONT_DOOR_URL,
# with its units on (`rust`) or `original` (`rails`). As that side's user this script makes the
# requests below, each with Moyasar answering as the mode says, and waits for what reaches Sentry:
#
#   1. purchase credits_100, ok:        the checkout redirect; Sentry: the request's transaction
#   2. complete, Moyasar drops:         500 (EOFError); Sentry: the error event
#   3. complete, ok:                    paid, the notice
#   4. purchase credits_300, 503:       the alert (rescued); Sentry: the `[billing]` error log
#   5. purchase credits_100, not JSON:  the alert (rescued); Sentry: the log
#   6. purchase credits_100, 500 [..]:  500 (TypeError); Sentry: the error event
#   7. purchase credits_100, drops:     500 (EOFError); Sentry: the error event
#
# `compare RUST_OUT RAILS_OUT` then checks that both sides sent Moyasar the same requests (and an
# `http.client` span's `sentry-trace` with its transaction's baggage), answered the same and
# reported the same failures to Sentry: per request, the same error events (exception classes and
# messages, cause chain order, level, transaction, request URL and method, tags, release,
# environment, user, the trace the event belongs to) and the same log lines (body, level,
# severity, the release and environment attributes); what each side's envelopes hold beyond that
# is listed in rust/README.md. Everything it writes is under @cross.sentry.rust.test.
require "net/http"

module MoyasarSentryCrossCheck
  DOMAIN = "cross.sentry.rust.test"
  STEPS = [
    [ :purchase, "credits_100", "" ],
    [ :complete, 0, "drop" ],
    [ :complete, 0, "" ],
    [ :purchase, "credits_300", "" ],
    [ :purchase, "credits_100", "garbage" ],
    [ :purchase, "credits_100", "list" ],
    [ :purchase, "credits_100", "drop" ]
  ].freeze

  module_function

  def run(side, *paths)
    if side == "compare"
      rust, rails = paths.map { |path| JSON.parse(File.read(path)) }
      compare(rust, rails)
      ActiveRecord::Base.uncached { clean! }
      puts "moyasar sentry cross-check: ok (#{rust['steps'].size} requests, " \
           "#{rust['steps'].sum { |s| s['events'].size + s['logs'].size }} Sentry items each)"
      return
    end
    # This runner's own Sentry (the same DSN) must not post into the sink.
    Sentry.close if Sentry.initialized?
    @base = URI(ENV.fetch("FRONT_DOOR_URL"))
    @journal = ENV.fetch("FRONT_DOOR_JOURNAL")
    @sink = ENV.fetch("MOYASAR_TLS_SINK_OUT")
    @mode = ENV.fetch("MOYASAR_MODE_FILE")
    @sentry = ENV.fetch("SENTRY_SINK_OUT")
    @http = Net::HTTP.start(@base.host, @base.port)
    ActiveRecord::Base.uncached do
      clean! if side == "rust"
      File.write(paths.fetch(0), JSON.generate(buy(user(side), rails: side == "rails")))
    end
  ensure
    @http&.finish
  end

  def users = User.where("email LIKE ?", "%@#{DOMAIN}")

  def clean!
    ids = users.pluck(:id)
    ids.each { |id| Rails.cache.delete("rate-limit:credits:purchase:#{id}") }
    CreditLedgerEntry.where(user_id: ids).delete_all
    CreditPurchase.where(user_id: ids).delete_all
    users.delete_all
  end

  def user(name)
    User.create!(email: "#{name}@#{DOMAIN}", name: "Cross #{name}", password: SecureRandom.hex(16), locale: "ar")
  end

  def check(ok, what)
    return if ok

    abort "moyasar sentry cross-check: #{what}"
  end

  # --- one user's requests ---

  def buy(user, rails:)
    journal = File.exist?(@journal) ? File.size(@journal) : 0
    steps = STEPS.map do |kind, what, mode|
      File.write(@mode, mode)
      sent = lines(@sink).size
      reported = envelopes.size
      res =
        if kind == :purchase
          post(user, "/credits/purchase", pack: what)
        else
          get(user, "/credits/complete?purchase_id=#{user.credit_purchases.order(:id).to_a.fetch(what).id}")
        end
      File.write(@mode, "")
      purchases = user.credit_purchases.order(:id).to_a
      items = settle(reported)
      {
        "request" => "#{kind} #{what} #{mode}".strip,
        "answer" => [ res.code, ids(res["Location"].to_s, purchases), read_session(res)&.dig("flash") ],
        "moyasar" => lines(@sink).drop(sent).map { |line| normalize_request(line, purchases) },
        "events" => items.select { |i| i[:type] == "event" }.map { |i| normalize_event(i[:payload], user, purchases) },
        "logs" => items.select { |i| i[:type] == "log" }.flat_map { |i| i[:payload]["items"] }
                       .select { |log| log["body"].start_with?("[billing]") }
                       .map { |log| normalize_log(log, purchases) },
        "transactions" => items.count { |i| i[:type] == "transaction" }
      }
    end
    paths = journal_lines(journal)
    if rails
      check paths.size == STEPS.size, "Rails' journal: #{paths.inspect}"
    else
      check paths.empty?, "Rust left #{paths.inspect} to Rails"
    end
    statuses = user.credit_purchases.order(:id).pluck(:status)
    check statuses == %w[paid failed failed failed failed], "statuses #{statuses.inspect}"
    { "steps" => steps, "statuses" => statuses, "balance" => Billing::Credits.balance(user) }
  end

  # The Sentry items a request led to: what the sink got in the 6.5 s after the answer (the SDKs
  # send from background threads; sentry-ruby sends its log batch every 5 s).
  def settle(from)
    sleep 6.5
    envelopes.drop(from).flat_map { |envelope| envelope[:items] }
  end

  def real_token(user) = Digest::SHA256.digest("cross-sentry-#{user.id}")

  def cookie(user)
    session = { "session_id" => Digest::MD5.hexdigest("cross-sentry-#{user.id}"),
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

  def post(user, path, form)
    req = Net::HTTP::Post.new(path, { "Content-Type" => "application/x-www-form-urlencoded",
                                      "Cookie" => cookie(user), "Accept" => "text/html",
                                      "User-Agent" => "Mozilla/5.0 (X11; Linux x86_64) Chrome/130.0.0.0 Safari/537.36" })
    req.body = URI.encode_www_form(form.merge(authenticity_token: token(user)))
    @http.request(req)
  end

  def get(user, path)
    @http.request(Net::HTTP::Get.new(path, { "Cookie" => cookie(user), "Accept" => "text/html",
                                             "User-Agent" => "Mozilla/5.0 (X11; Linux x86_64) Chrome/130.0.0.0 Safari/537.36" }))
  end

  def journal_lines(since)
    lines = File.exist?(@journal) ? File.read(@journal).byteslice(since..).to_s.lines : []
    lines.map { |line| JSON.parse(line)["path"].split("?").first }
  end

  def lines(path) = File.exist?(path) ? File.readlines(path).map { |line| JSON.parse(line) } : []

  # The sink's file: `POST /api/42/envelope/ HTTP/1.1` and the envelope, one after another. Each
  # envelope: its header line, then per item a header line and a payload line (or `length` bytes).
  def envelopes
    return [] unless File.exist?(@sentry)

    File.read(@sentry).split(/^(?=POST \S+ HTTP\/1\.1\n)/).filter_map do |chunk|
      request_line, rest = chunk.split("\n", 2)
      next unless rest && request_line.include?("/envelope/")

      _header, rest = rest.split("\n", 2)
      items = []
      while rest && !rest.strip.empty?
        item_header, rest = rest.split("\n", 2)
        item = JSON.parse(item_header)
        if item["length"]
          payload = rest.byteslice(0, item["length"])
          rest = rest.byteslice(item["length"] + 1..)
        else
          payload, rest = rest.split("\n", 2)
        end
        items << { type: item["type"], payload: JSON.parse(payload) }
      end
      { items: }
    end
  end

  # --- what is compared ---

  def ids(text, purchases)
    text = text.gsub("127.0.0.1:#{@base.port}", "<front door>")
    purchases.each_with_index do |p, i|
      text = text.gsub(/purchase_id=#{p.id}\b/, "purchase_id=<#{i}>")
      text = text.gsub(p.moyasar_invoice_id, "<invoice #{i}>") if p.moyasar_invoice_id
    end
    text
  end

  def read_session(res)
    cookie = Array(res.get_fields("Set-Cookie")).find { |c| c.start_with?("_cvcraft_session=") } or return nil
    env = Rack::MockRequest.env_for("https://example.test/", "HTTP_COOKIE" => cookie.split(";").first)
    ActionDispatch::Request.new(Rails.application.env_config.merge(env)).cookie_jar.encrypted["_cvcraft_session"]
  end

  # The request line and headers as Moyasar read them, names down-cased; `sentry-trace` must name
  # a sampled span (`-1`), and `baggage` be the head baggage sentry-ruby gives that trace.
  def normalize_request(line, purchases)
    request_line, *headers = line.fetch("head").split("\r\n")
    trace_id = nil
    headers = headers.map do |header|
      name, value = header.split(": ", 2)
      name = name.downcase
      case name
      when "sentry-trace"
        check value.match?(/\A\h{32}-\h{16}-1\z/), "sentry-trace #{value.inspect}"
        trace_id = value[0, 32]
        value = "<trace>-<span>-1"
      when "baggage"
        check trace_id, "baggage before sentry-trace"
        sample_rand = Sentry::Utils::SampleRand.format(Sentry::Utils::SampleRand.new(trace_id:).generate_from_trace_id)
        prefix = "sentry-trace_id=#{trace_id},sentry-sample_rate=1.0,sentry-sample_rand=#{sample_rand},"
        check value.start_with?(prefix), "baggage #{value.inspect} for #{trace_id}"
        value = "<trace>,#{value.delete_prefix(prefix)}"
      when "content-length"
        # The body's purchase ids differ in length between the sides; the body itself is compared.
        value = "<length>"
      end
      "#{name}: #{ids(value, purchases)}"
    end
    [ ids(request_line, purchases), headers, ids(line.fetch("body"), purchases) ]
  end

  # An error event, as Sentry shows and groups it apart from the stack trace: the exceptions
  # (outermost last, as sent), the level, the transaction, the request (URL, method, headers and
  # env as filtered), tags, user, release, environment and the trace's ids' shape. Not compared:
  # `platform` (`ruby` from Rails, `other` from Rust) and what only Rails sends (backtrace,
  # breadcrumbs, modules, threads, OS and runtime contexts).
  def normalize_event(event, user, purchases)
    trace = event.dig("contexts", "trace") || {}
    {
      "exceptions" => event.dig("exception", "values").map do |value|
        [ value["type"], ids(value["value"].to_s, purchases), value.dig("mechanism", "type"), value.dig("mechanism", "handled") ]
      end,
      "level" => event["level"],
      "transaction" => event["transaction"],
      "transaction_info" => event["transaction_info"],
      "request" => {
        "url" => ids(event.dig("request", "url").to_s, purchases), "method" => event.dig("request", "method"),
        "headers" => event.dig("request", "headers").to_h.to_h do |name, value|
          [ name, case name
                  when "X-Request-Start" then value.to_s.sub(/\d+/, "<ms>")
                  when "X-Request-Id" then value == event.dig("tags", "request_id") ? "<request_id>" : value
                  when "Host", "Content-Length" then value.to_s.sub(/\d+\z/, "<n>")
                  else value
                  end ]
        end.sort.to_h,
        "env" => event.dig("request", "env").to_h.transform_values { |v| v.to_s.sub(/\A\d+\z/, "<port>") },
        "cookies" => event.dig("request", "cookies")
      },
      "tags" => event["tags"]&.except("request_id")&.sort.to_h,
      "request_id_tag" => event.dig("tags", "request_id").to_s.match?(/\A\h{8}-\h{4}-\h{4}-\h{4}-\h{12}\z/),
      "user" => event["user"].presence && event["user"].transform_values { |v| v == user.id ? "<user>" : v },
      "release" => event["release"],
      "environment" => event["environment"],
      "trace" => [ trace["trace_id"].to_s.match?(/\A\h{32}\z/), trace["span_id"].to_s.match?(/\A\h{16}\z/), trace["op"] ]
    }
  end

  def normalize_log(log, purchases)
    attributes = log["attributes"].to_h
    [ ids(log["body"], purchases), log["level"], log["severity_number"],
      %w[sentry.release sentry.environment].map { |key| attributes.dig(key, "value") },
      log["trace_id"].to_s.match?(/\A\h{32}\z/) ]
  end

  def compare(rust, rails)
    pp rust if ENV["MOYASAR_SENTRY_SHOW"]
    pp rails if ENV["MOYASAR_SENTRY_SHOW"]
    %w[statuses balance].each do |part|
      check rust[part] == rails[part], "#{part}: Rust #{rust[part].inspect}, Rails #{rails[part].inspect}"
    end
    rust["steps"].zip(rails["steps"]).each do |ours, theirs|
      %w[answer moyasar events logs].each do |part|
        next if ours[part] == theirs[part]

        abort "moyasar sentry cross-check: #{ours['request']}: #{part} differ\n" \
              "Rust:  #{ours[part].pretty_inspect}\nRails: #{theirs[part].pretty_inspect}"
      end
    end
    reported = rails["steps"].map { |s| [ s["events"].size, s["logs"].size ] }
    check reported == [ [ 0, 0 ], [ 1, 0 ], [ 0, 0 ], [ 0, 1 ], [ 0, 1 ], [ 1, 0 ], [ 1, 0 ] ],
          "Rails reported #{reported.inspect}"
  end
end

MoyasarSentryCrossCheck.run(*ARGV)
