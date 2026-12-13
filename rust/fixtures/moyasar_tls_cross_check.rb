# frozen_string_literal: true

# Buying over HTTPS, Rails and Rust in turn (rust/README.md, Buying over HTTPS): a front door is
# running at FRONT_DOOR_URL with its fallback journal at FRONT_DOOR_JOURNAL, Moyasar is
# rust/fixtures/moyasar_tls_sink.rb (TLS, a certificate from a CA only SSL_CERT_FILE trusts) at
# MOYASAR_API_URL, appending what it reads to MOYASAR_TLS_SINK_OUT
# (rust/fixtures/moyasar-tls-cross-check starts all three, the front door twice: units on, then
# RUST_ANYTHING_UNIT_CREDITS_PURCHASE and _COMPLETE `original`). Run by `rust/rails-server --runner`
# with `rust` or `rails` (which of the two answers) and OUT, this script buys as that side's user:
#
#   1. POST /credits/purchase credits_100: Moyasar's invoice, the redirect to its checkout;
#   2. GET /credits/complete: the invoice read back paid, the credits granted, the notice;
#   3. POST /credits/purchase credits_300: Moyasar answers 503, the purchase failed, the alert.
#
# Then it checks that Moyasar read the same requests from both over TLS (request line, headers in
# order, names case aside, the Basic auth, the JSON body; the `sentry-trace` and `baggage` each
# what sentry-ruby gives for its trace id), the same answers (status, location, flash), the same
# rows (purchases, ledger entries, balance), and that the journal has Rails' requests only. Each
# side writes what it saw to its OUT; `compare RUST_OUT RAILS_OUT` compares them and cleans up.
# Everything it writes is under @cross.tls.rust.test, removed first and last.
require "net/http"

module MoyasarTlsCrossCheck
  DOMAIN = "cross.tls.rust.test"

  module_function

  def run(side, *paths)
    if side == "compare"
      rust, rails = paths.map { |path| JSON.parse(File.read(path), symbolize_names: true) }
      compare(rust, rails)
      ActiveRecord::Base.uncached { clean! }
      pp rust[:requests] if ENV["MOYASAR_TLS_SHOW"]
      puts "moyasar tls cross-check: ok (#{rust[:requests].size} requests to Moyasar each)"
      return
    end
    @base = URI(ENV.fetch("FRONT_DOOR_URL"))
    @journal = ENV.fetch("FRONT_DOOR_JOURNAL")
    @sink = ENV.fetch("MOYASAR_TLS_SINK_OUT")
    check ENV.fetch("MOYASAR_API_URL").start_with?("https://"), "MOYASAR_API_URL is not https"
    # sentry-ruby's Net::HTTP patch would add `Sentry-Trace` and `Baggage` to the requests below.
    Sentry.configuration.propagate_traces = false if Sentry.initialized?
    @http = Net::HTTP.start(@base.host, @base.port)
    ActiveRecord::Base.uncached do
      clean! if side == "rust"
      seen = buy(user(side), rails: side == "rails")
      File.write(paths.fetch(0), seen.except(:user, :purchases).merge(statuses: seen[:purchases].map(&:status)).to_json)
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

    journal = File.exist?(@journal.to_s) ? File.read(@journal).lines.last(3).join : ""
    abort "moyasar tls cross-check: #{what}\n#{journal}"
  end

  # --- one user's purchases ---

  def buy(user, rails:)
    sent = sink_lines.size
    journal = mark
    answers = []
    answers << purchase(user, "credits_100")
    paid = user.credit_purchases.order(:id).last or check(false, "#{user.email}: no purchase")
    answers << get(user, "/credits/complete?purchase_id=#{paid.id}")
    answers << purchase(user, "credits_300")
    paths = journal_paths(journal)
    if rails
      check paths == %w[/credits/purchase /credits/complete /credits/purchase], "Rails' journal: #{paths.inspect}"
    else
      check paths.empty?, "Rust left #{paths.inspect} to Rails"
    end
    purchases = user.credit_purchases.order(:id).to_a
    {
      user:, purchases:,
      answers: answers.map { |res| normalize_answer(res, purchases) },
      requests: sink_lines.drop(sent).map { |line| normalize_request(line, purchases) },
      rows: rows(user, purchases),
      balance: Billing::Credits.balance(user)
    }
  end

  def real_token(user) = Digest::SHA256.digest("cross-tls-#{user.id}")

  def cookie(user)
    session = { "session_id" => Digest::MD5.hexdigest("cross-tls-#{user.id}"),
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

  def purchase(user, pack)
    req = Net::HTTP::Post.new("/credits/purchase", { "Content-Type" => "application/x-www-form-urlencoded",
                                                     "Cookie" => cookie(user), "Accept" => "text/html" })
    req.body = URI.encode_www_form(authenticity_token: token(user), pack:)
    @http.request(req)
  end

  def get(user, path)
    @http.request(Net::HTTP::Get.new(path, { "Cookie" => cookie(user), "Accept" => "text/html" }))
  end

  def mark = File.exist?(@journal) ? File.size(@journal) : 0

  def journal_paths(since)
    lines = File.exist?(@journal) ? File.read(@journal).byteslice(since..).to_s.lines : []
    lines.map { |line| JSON.parse(line)["path"].split("?").first }
  end

  def sink_lines = File.exist?(@sink) ? File.readlines(@sink).map { |line| JSON.parse(line) } : []

  # --- what is compared ---

  # The purchase ids and invoice ids as their place in the user's list, the front door's port
  # (each side has its own) masked.
  def ids(text, purchases)
    text = text.gsub("127.0.0.1:#{@base.port}", "<front door>")
    purchases.each_with_index do |p, i|
      text.gsub!("purchase_id=#{p.id}", "purchase_id=<#{i}>")
      text.gsub!(p.moyasar_invoice_id, "<invoice #{i}>") if p.moyasar_invoice_id
    end
    text
  end

  def normalize_answer(res, purchases)
    session = read_session(res)
    [ res.code, ids(res["Location"].to_s, purchases), session && session["flash"] ]
  end

  def read_session(res)
    cookie = Array(res.get_fields("Set-Cookie")).find { |c| c.start_with?("_cvcraft_session=") } or return nil
    env = Rack::MockRequest.env_for("https://example.test/", "HTTP_COOKIE" => cookie.split(";").first)
    ActionDispatch::Request.new(Rails.application.env_config.merge(env)).cookie_jar.encrypted["_cvcraft_session"]
  end

  # The request line and headers as Moyasar read them (names down-cased: Net::HTTP capitalizes,
  # hyper writes them lower-case, HTTP reads both the same), Sentry's trace checked against
  # sentry-ruby's own sample_rand for its trace id and then masked, the body's ids masked.
  def normalize_request(line, purchases)
    request_line, *headers = line.fetch("head").split("\r\n")
    trace_id = nil
    headers = headers.map do |header|
      name, value = header.split(": ", 2)
      name = name.downcase
      case name
      when "sentry-trace"
        check value.match?(/\A\h{32}-\h{16}\z/), "sentry-trace #{value.inspect}"
        trace_id = value[0, 32]
        value = "<trace>-<span>"
      when "baggage"
        check trace_id, "baggage before sentry-trace"
        sample_rand = Sentry::Utils::SampleRand.format(Sentry::Utils::SampleRand.new(trace_id:).generate_from_trace_id)
        prefix = "sentry-trace_id=#{trace_id},sentry-sample_rand=#{sample_rand},"
        check value.start_with?(prefix), "baggage #{value.inspect} for #{trace_id}"
        value = "<trace>,#{value.delete_prefix(prefix)}"
      end
      "#{name}: #{ids(value, purchases)}"
    end
    [ ids(request_line, purchases), headers, ids(line.fetch("body"), purchases) ]
  end

  def rows(user, purchases)
    purchases.map do |p|
      [ p.pack, p.credits, p.amount_halalas, p.currency, p.status, ids(p.moyasar_invoice_id.to_s, purchases),
        ids(p.checkout_url.to_s, purchases), p.paid_at.present? ]
    end + user.credit_ledger_entries.order(:id).map do |e|
      [ e.amount, e.balance_after, e.reason, ids(e.idempotency_key.sub("purchase:#{purchases.first.id}", "purchase:<0>"), purchases),
        ids(e.metadata.to_json, purchases) ]
    end
  end

  def compare(rust, rails)
    check rust[:requests].size == 3, "Moyasar read #{rust[:requests].size} requests from Rust"
    %i[answers requests rows balance].each do |part|
      next if rust[part] == rails[part]

      abort "moyasar tls cross-check: #{part} differ\nRust:  #{rust[part].pretty_inspect}\nRails: #{rails[part].pretty_inspect}"
    end
    check rust[:rows].count { |row| row[2] == "purchase" && row[0] == 100 } == 1, "no grant of 100: #{rust[:rows].inspect}"
    check rust[:statuses] == %w[paid failed], "statuses #{rust[:statuses]}"
  end
end

MoyasarTlsCrossCheck.run(*ARGV)
