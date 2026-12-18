# frozen_string_literal: true

# Moyasar's callback, Rails and Rust in turn (rust/README.md, Moyasar callback): run by
# rust/fixtures/moyasar-callback-cross-check, which starts a TLS Moyasar (MOYASAR_API_URL, answering
# as MOYASAR_MODE_FILE says), a local Sentry (SENTRY_SINK_OUT) and the front door at FRONT_DOOR_URL
# with RUST_ANYTHING_UNIT_MOYASAR_CALLBACK on (`rust`) or `original` (`rails`). As Moyasar's server
# would (no cookie, no CSRF token), this script posts the callbacks of STEPS for that side's own
# purchases (made here, pending, credits_100 for 1900 SAR, invoice ids of their own), each with
# Moyasar answering the invoice fetch as the step's mode says, and waits for what reaches Sentry.
#
# `compare RUST_OUT RAILS_OUT` then checks, step by step, that both sides gave the same answer
# (status, type, body, no cookie), read the same invoices from Moyasar (request line, headers in
# order, the `http.client` span's trace), reported the same failures to Sentry (error events and
# `[billing]` logs, as moyasar_sentry_cross_check.rb compares them), and left the same rows:
# every purchase's status and `paid_at`, every ledger entry (amount, balance, reason, key,
# metadata) and the balance. So Rails and Rust credit the same amounts and refuse the same forged,
# tampered and replayed callbacks: only an invoice Moyasar itself calls paid, for the purchase's
# id, amount and currency, grants anything, and only once (a replay, a burst of five at once).
# Everything it writes is under @cross.callback.rust.test, removed first and last.
require "net/http"

module MoyasarCallbackCrossCheck
  DOMAIN = "cross.callback.rust.test"
  PATH = "/credits/moyasar/callback"
  JSON_TYPE = { "Content-Type" => "application/json" }.freeze
  FORM_TYPE = { "Content-Type" => "application/x-www-form-urlencoded" }.freeze
  # name, the purchase (its place in the user's list) or nil, the body (`%{invoice}` is that
  # purchase's invoice id), the Moyasar mode, extra headers.
  STEPS = [
    [ "paid", 0, '{"id":"%{invoice}","status":"paid"}', "" ],
    [ "paid again (replay)", 0, '{"id":"%{invoice}","status":"paid"}', "" ],
    [ "forged paid, Moyasar says initiated", 1, '{"id":"%{invoice}","status":"paid","amount":1900}', 'invoice {"status":"initiated"}' ],
    [ "amount tampered", 2, '{"id":"%{invoice}"}', 'invoice {"amount":1000}' ],
    [ "currency tampered", 3, '{"id":"%{invoice}"}', 'invoice {"currency":"USD"}' ],
    [ "lowercase currency", 4, '{"id":"%{invoice}"}', 'invoice {"currency":"sar"}' ],
    [ "another invoice id", 5, '{"id":"%{invoice}"}', 'invoice {"id":"inv_cb_elsewhere"}' ],
    [ "expired", 6, '{"id":"%{invoice}"}', 'invoice {"status":"expired"}' ],
    [ "failed, another id", 7, '{"id":"%{invoice}"}', 'invoice {"status":"failed","id":"inv_cb_elsewhere"}' ],
    [ "Moyasar 503", 8, '{"id":"%{invoice}"}', "down" ],
    [ "Moyasar not JSON", 9, '{"id":"%{invoice}"}', "garbage" ],
    [ "Moyasar drops", 10, '{"id":"%{invoice}"}', "drop" ],
    [ "Moyasar list", 11, '{"id":"%{invoice}"}', "list" ],
    [ "webhook form", 12, "type=payment_paid&data%%5Bid%%5D=pay_cb&data%%5Binvoice_id%%5D=%{invoice}", "", FORM_TYPE ],
    [ "webhook numeric id", 13, '{"type":"payment_paid","data":{"invoice_id":%{invoice},"id":"pay_cb"}}', "" ],
    [ "failed then paid", 14, '{"id":"%{invoice}"}', "" ],
    [ "JSON accept, Moyasar drops", 15, '{"id":"%{invoice}"}', "drop", { "Accept" => "application/json" } ],
    [ "canceled", 16, '{"id":"%{invoice}"}', 'invoice {"status":"canceled"}' ],
    [ "unknown invoice", nil, '{"id":"inv_cb_nobody","status":"paid"}', "" ],
    [ "no id", nil, "{}", "" ],
    [ "id as a list", 17, '{"id":["%{invoice}"],"data":"x"}', "" ],
    [ "burst of five", 17, '{"id":"%{invoice}"}', "", {}, 5 ]
  ].freeze
  # Purchase 14 starts failed (a fetch that failed before); the others pending.
  FAILED = [ 14 ].freeze
  PURCHASES = 18
  # What Rails reports per step (events, logs): compare checks Rails' side against it.
  REPORTS = {
    "amount tampered" => [ 0, 1 ], "currency tampered" => [ 0, 1 ], "another invoice id" => [ 0, 1 ],
    "Moyasar 503" => [ 0, 1 ], "Moyasar not JSON" => [ 0, 1 ], "Moyasar drops" => [ 1, 0 ],
    "Moyasar list" => [ 1, 0 ], "JSON accept, Moyasar drops" => [ 1, 0 ]
  }.freeze

  module_function

  def run(side, *paths)
    if side == "compare"
      rust, rails = paths.map { |path| JSON.parse(File.read(path)) }
      compare(rust, rails)
      ActiveRecord::Base.uncached { clean! }
      puts "moyasar callback cross-check: ok (#{rust['steps'].size} steps, " \
           "#{rust['steps'].sum { |s| s['moyasar'].size }} invoice reads, " \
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
    ActiveRecord::Base.uncached do
      clean! if side == "rust"
      File.write(paths.fetch(0), JSON.generate(callbacks(side)))
    end
  end

  def users = User.where("email LIKE ?", "%@#{DOMAIN}")

  def clean!
    ids = users.pluck(:id)
    CreditLedgerEntry.where(user_id: ids).delete_all
    CreditPurchase.where(user_id: ids).delete_all
    users.delete_all
  end

  def check(ok, what)
    return if ok

    abort "moyasar callback cross-check: #{what}"
  end

  # --- one side's callbacks ---

  def callbacks(side)
    user = User.create!(email: "#{side}@#{DOMAIN}", name: "Cross #{side}", password: SecureRandom.hex(16), locale: "ar")
    # Numeric invoice ids for the webhook step: digits only, one range per side.
    base = side == "rust" ? 7_100_000 : 7_200_000
    purchases = Array.new(PURCHASES) do |i|
      invoice = i == 13 ? (base + i).to_s : "inv_cb_#{side}_#{i}"
      CreditPurchase.create!(user:, pack: "credits_100", credits: 100, amount_halalas: 1900, currency: "SAR",
                             status: FAILED.include?(i) ? "failed" : "pending", moyasar_invoice_id: invoice,
                             checkout_url: "https://checkout.moyasar.com/invoices/#{invoice}")
    end
    journal = File.exist?(@journal) ? File.size(@journal) : 0
    steps = STEPS.map do |name, index, body, mode, headers = {}, times = 1|
      File.write(@mode, mode)
      sent = lines(@sink).size
      reported = envelopes.size
      invoice = index && purchases[index].moyasar_invoice_id
      text = format(body, invoice: invoice.to_s)
      answers = Array.new(times) { Thread.new { post(text, JSON_TYPE.merge(headers)) } }.map(&:value)
      File.write(@mode, "")
      items = settle(reported)
      {
        "request" => name,
        "answers" => answers.map { |res| normalize_answer(res) }.uniq,
        # A burst reads Moyasar as many times as the callbacks that found the purchase unpaid.
        "moyasar" => times == 1 ? lines(@sink).drop(sent).map { |line| normalize_request(line, purchases) } : [],
        "events" => items.select { |i| i[:type] == "event" }.map { |i| normalize_event(i[:payload], purchases) },
        "logs" => items.select { |i| i[:type] == "log" }.flat_map { |i| i[:payload]["items"] }
                       .select { |log| log["body"].start_with?("[billing]") }
                       .map { |log| normalize_log(log, purchases) }
      }
    end
    fallbacks = journal_lines(journal)
    if side == "rails"
      check fallbacks.size == STEPS.sum { |step| step[5] || 1 }, "Rails' journal: #{fallbacks.inspect}"
    else
      check fallbacks.empty?, "Rust left #{fallbacks.inspect} to Rails"
    end
    user.reload
    {
      "steps" => steps,
      "purchases" => user.credit_purchases.order(:id).map { |p| [ p.status, p.paid_at.present? ] },
      "ledger" => user.credit_ledger_entries.order(:id).map do |e|
        [ e.amount, e.balance_after, e.reason, ids(e.idempotency_key, purchases), ids(e.metadata.to_json, purchases) ]
      end,
      "balance" => user.credit_balance
    }
  end

  def post(body, headers)
    Net::HTTP.start(@base.host, @base.port) do |http|
      req = Net::HTTP::Post.new(PATH, { "Accept" => "*/*", "User-Agent" => "Moyasar" }.merge(headers))
      req.body = body
      http.request(req)
    end
  end

  # The Sentry items a request led to: what the sink got in the 6.5 s after the answer (the SDKs
  # send from background threads; sentry-ruby sends its log batch every 5 s).
  def settle(from)
    sleep 6.5
    envelopes.drop(from).flat_map { |envelope| envelope[:items] }
  end

  def journal_lines(since)
    lines = File.exist?(@journal) ? File.read(@journal).byteslice(since..).to_s.lines : []
    lines.map { |line| JSON.parse(line)["path"].split("?").first }
  end

  def lines(path) = File.exist?(path) ? File.readlines(path).map { |line| JSON.parse(line) } : []

  # The sink's file, as moyasar_sentry_cross_check.rb reads it.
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

  # Each side's purchase and invoice ids as their place in the list, the front door's port masked.
  def ids(text, purchases)
    text = text.gsub("127.0.0.1:#{@base.port}", "<front door>")
    purchases.each_with_index.sort_by { |p, _| -p.moyasar_invoice_id.length }.each do |p, i|
      text = text.gsub(/purchase[: ]#{p.id}\b/) { |m| "#{m[0, 9]}<#{i}>" }
      text = text.gsub(p.moyasar_invoice_id, "<invoice #{i}>")
    end
    text
  end

  # Status, type, body (public/500.html as its digest), and no cookie set.
  def normalize_answer(res)
    [ res.code, res["Content-Type"], Digest::SHA256.hexdigest(res.body.to_s)[0, 16],
      res.body.to_s.bytesize, Array(res.get_fields("Set-Cookie")) ]
  end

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
      end
      "#{name}: #{ids(value, purchases)}"
    end
    [ ids(request_line, purchases), headers, ids(line.fetch("body"), purchases) ]
  end

  # As moyasar_sentry_cross_check.rb compares an error event (no user: nobody is signed in).
  def normalize_event(event, purchases)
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
      "user" => event["user"].presence,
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
    pp rust if ENV["MOYASAR_CALLBACK_SHOW"]
    pp rails if ENV["MOYASAR_CALLBACK_SHOW"]
    rust["steps"].zip(rails["steps"]).each do |ours, theirs|
      %w[answers moyasar events logs].each do |part|
        next if ours[part] == theirs[part]

        abort "moyasar callback cross-check: #{ours['request']}: #{part} differ\n" \
              "Rust:  #{ours[part].pretty_inspect}\nRails: #{theirs[part].pretty_inspect}"
      end
    end
    %w[purchases ledger balance].each do |part|
      next if rust[part] == rails[part]

      abort "moyasar callback cross-check: #{part} differ\nRust:  #{rust[part].pretty_inspect}\nRails: #{rails[part].pretty_inspect}"
    end
    reported = rails["steps"].to_h { |s| [ s["request"], [ s["events"].size, s["logs"].size ] ] }
    expected = STEPS.to_h { |step| [ step[0], REPORTS.fetch(step[0], [ 0, 0 ]) ] }
    check reported == expected, "Rails reported #{reported.inspect}"
    # Paid: the paid flow, lowercase currency, the two webhooks, failed then paid, the burst.
    granted = rails["ledger"].select { |entry| entry[2] == "purchase" }
    check granted.map { |entry| entry[0] } == [ 100 ] * 6, "grants #{granted.inspect}"
    check granted.map { |entry| entry[3] } == %w[0 4 12 13 14 17].map { |i| "purchase:<#{i}>" }, "grant keys #{granted.inspect}"
    statuses = rails["purchases"].map(&:first)
    check statuses.values_at(6, 16) == %w[failed failed], "expired and canceled: #{statuses.inspect}"
    check statuses.values_at(1, 2, 3, 5, 7, 8, 9, 10, 11, 15).uniq == %w[pending], "unchanged: #{statuses.inspect}"
  end
end

MoyasarCallbackCrossCheck.run(*ARGV)
