# frozen_string_literal: true

# Google sign-in, Rails and Rust in turn (rust/README.md, Google sign-in): run by
# rust/fixtures/google-cross-check, which starts a fake Google (fake_google.rb, GOOGLE_OAUTH_URL,
# appending what it reads to FAKE_GOOGLE_OUT) and the front door at FRONT_DOOR_URL with its Google
# units on (`rust`) or `original` (`rails`). As that side's visitor this script signs in through each
# scenario below: the login form's POST to /users/auth/google_oauth2 (the request phase), the
# redirect to Google read for its `state`, then the callback Google would send the browser to.
#
# Each side writes what it saw to OUT; `compare RUST_OUT RAILS_OUT` checks that both answered the
# same (status, Location with the state masked, flash), left the same session (its keys; the
# Warden user, the return path, consent and state as values; a new session id after a sign-in),
# made the same rows (users, identities, consent) and sent Google the same requests, and that the
# journal holds Rails' requests only. Everything it writes is under @google.rust.test.
require "net/http"

module GoogleCrossCheck
  DOMAIN = "google.rust.test"
  AGENT = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36"
  # name, consent, return_to, locale, what the callback carries (default: the state and a code).
  SCENARIOS = [
    [ "new", "1", "/resumes", "ar" ],
    [ "new-en", "1", nil, "en" ],
    [ "no-consent-new", "0", "/resumes", "ar" ],
    [ "linked", "0", nil, "ar" ],
    [ "by-email", "1", "//evil.test/x", "ar" ],
    [ "unconsented", "0", nil, "en" ],
    [ "unverified", "1", nil, "ar" ],
    [ "no-email", "1", nil, "ar" ],
    [ "short-name", "1", nil, "ar" ],
    [ "refused", "1", "/resumes", "ar" ],
    [ "bad-state", "1", "/x", "ar", :bad_state ],
    [ "no-state", "1", nil, "ar", :no_state ],
    [ "denied", "1", "/resumes", "en", :denied ],
    [ "tokeninfo-fails", "1", nil, "ar" ],
    [ "userinfo-fails", "1", nil, "ar" ],
    [ "expired", "1", nil, "ar" ]
  ].freeze

  module_function

  def run(side, *paths)
    if side == "compare"
      rust, rails = paths.map { |path| JSON.parse(File.read(path)) }
      compare(rust, rails)
      ActiveRecord::Base.uncached { clean! }
      puts "google cross-check: ok (#{rust['scenarios'].size} sign-ins, #{rust['google'].size} requests to Google each)"
      return
    end
    @side = side
    # A browser sends no Sentry trace: keep sentry-ruby's Net::HTTP patch off this script's requests.
    Sentry.configuration.propagate_traces = false
    @base = URI(ENV.fetch("FRONT_DOOR_URL"))
    @journal = ENV.fetch("FRONT_DOOR_JOURNAL")
    @google = ENV.fetch("FAKE_GOOGLE_OUT")
    @http = Net::HTTP.start(@base.host, @base.port)
    ActiveRecord::Base.uncached do
      clean!
      seed!
      journal = File.exist?(@journal) ? File.size(@journal) : 0
      sent = lines(@google).size
      scenarios = SCENARIOS.map { |scenario| sign_in(*scenario) }
      fallbacks = journal_paths(journal)
      if side == "rails"
        check fallbacks.size == SCENARIOS.size * 2, "Rails' journal: #{fallbacks.inspect}"
      else
        # Rust answers what reaches Google; a callback that fails before (a wrong or missing state,
        # Google's `error`) is Rails' own.
        expected = SCENARIOS.count { |scenario| scenario[4] }
        check fallbacks == [ "/users/auth/google_oauth2/callback" ] * expected, "Rust left #{fallbacks.inspect} to Rails"
      end
      out = { "scenarios" => scenarios, "google" => lines(@google).drop(sent).map { |l| normalize_google(l) },
              "rows" => rows }
      File.write(paths.fetch(0), JSON.generate(out))
    end
  ensure
    @http&.finish
  end

  def email(name) = "#{@side}-#{name}@#{DOMAIN}"

  def users = User.where("email LIKE ?", "%@#{DOMAIN}")

  def clean!
    UserIdentity.where(user_id: users.select(:id)).delete_all
    users.delete_all
  end

  # The accounts some scenarios find: linked to Google with consent; the same email, never linked
  # and never consented; linked but never consented.
  def seed!
    pw = SecureRandom.hex(16)
    linked = User.create!(email: email("linked"), name: "Linked One", password: pw, locale: "ar",
                          privacy_accepted_at: 2.days.ago, privacy_policy_version: "2026-01-01")
    linked.identities.create!(provider: "google_oauth2", uid: "g-#{@side}-linked", email: linked.email)
    User.create!(email: email("by-email").upcase, name: "By Email", password: pw, locale: "en")
    unconsented = User.create!(email: email("unconsented"), name: "No Consent", password: pw, locale: "en")
    unconsented.identities.create!(provider: "google_oauth2", uid: "g-#{@side}-unconsented", email: unconsented.email)
  end

  def check(ok, what)
    return if ok

    abort "google cross-check (#{@side}): #{what}"
  end

  def real_token(name) = Digest::SHA256.digest("google-#{@side}-#{name}")

  def cookie_for(session)
    env = Rack::MockRequest.env_for("https://example.test/")
    jar = ActionDispatch::Request.new(Rails.application.env_config.merge(env)).cookie_jar
    jar.encrypted["_cvcraft_session"] = { value: session }
    "_cvcraft_session=#{Rack::Utils.escape(jar['_cvcraft_session'])}"
  end

  def token(name)
    raw = OpenSSL::HMAC.digest("SHA256", real_token(name), "!real_csrf_token")
    pad = SecureRandom.random_bytes(32)
    Base64.urlsafe_encode64(pad + pad.bytes.zip(raw.bytes).map { |a, b| (a ^ b).chr }.join, padding: false)
  end

  def read_session(res)
    cookie = Array(res.get_fields("Set-Cookie")).find { |c| c.start_with?("_cvcraft_session=") } or return [ nil, nil ]
    pair = cookie.split(";").first
    env = Rack::MockRequest.env_for("https://example.test/", "HTTP_COOKIE" => pair)
    [ ActionDispatch::Request.new(Rails.application.env_config.merge(env)).cookie_jar.encrypted["_cvcraft_session"], pair ]
  end

  # --- one sign-in ---

  def sign_in(name, consent, return_to, locale, twist = nil)
    session_id = Digest::MD5.hexdigest("google-#{@side}-#{name}")
    csrf = Base64.urlsafe_encode64(real_token(name), padding: false)
    session = { "session_id" => session_id, "_csrf_token" => csrf }
    cookies = "#{cookie_for(session)}; locale=#{locale}"
    form = { authenticity_token: token(name), privacy_consent: consent }
    form[:return_to] = return_to.to_s
    req = Net::HTTP::Post.new("/users/auth/google_oauth2", {
      "Content-Type" => "application/x-www-form-urlencoded", "Cookie" => cookies, "Accept" => "text/html",
      "User-Agent" => AGENT, "Referer" => "https://#{@base.host}:#{@base.port}/login",
      "Origin" => "https://#{@base.host}:#{@base.port}"
    })
    req.body = URI.encode_www_form(form)
    started = @http.request(req)
    check started.code == "302", "#{name}: request phase #{started.code} #{started.body.to_s[0, 300]}"
    location = URI(started["Location"])
    params = URI.decode_www_form(location.query).to_h
    state = params.fetch("state")
    check state.match?(/\A\h{48}\z/), "#{name}: state #{state.inspect}"
    after_request, pair = read_session(started)
    check after_request && after_request["omniauth.state"] == state, "#{name}: no state in the session"
    query = { "state" => state, "code" => "code-#{@side}-#{name}", "scope" => "email profile openid", "authuser" => "0",
              "prompt" => "consent" }
    case twist
    when :bad_state then query["state"] = "0" * 48
    when :no_state then query.delete("state")
    when :denied then query = { "error" => "access_denied", "state" => state }
    end
    back = @http.request(Net::HTTP::Get.new("/users/auth/google_oauth2/callback?#{URI.encode_www_form(query)}", {
      "Cookie" => "#{pair}; locale=#{locale}", "Accept" => "text/html", "User-Agent" => AGENT,
      "Referer" => "https://accounts.google.com/"
    }))
    after_callback, = read_session(back)
    {
      "name" => name,
      "headers" => [ headers(started), headers(back) ],
      "request_phase" => [ started.code, started["Location"].sub(state, "<state>").gsub(/127\.0\.0\.1(:|%3A)\d+/, "<host>"),
                           started.body.to_s.sub(state, "<state>").gsub(/127\.0\.0\.1(:|%3A)\d+/, "<host>"),
                           normalize_session(after_request, session_id, state, csrf) ],
      "callback" => [ back.code, back["Location"].to_s.sub("127.0.0.1:#{@base.port}", "<front door>"),
                      back["Content-Type"].to_s.split(";").first,
                      normalize_session(after_callback, session_id, state, csrf) ]
    }
  end

  # The answer's headers but the ones that change every time; cookies by name and attributes.
  def headers(res)
    res.to_hash.except("date", "x-request-id", "x-runtime", "content-length", "location", "etag").to_h do |name, values|
      values = values.map { |v| v.sub(/\A([^=]+)=[^;]*/, "\\1=<value>").sub(/expires=[^;]+/i, "expires=<time>") } if name == "set-cookie"
      [ name, values.sort ]
    end.sort.to_h
  end

  def normalize_session(session, session_id, state, csrf)
    return nil unless session

    session.to_h do |key, value|
      value = case key
      when "session_id" then value == session_id ? "<same>" : (value.to_s.match?(/\A\h{32}\z/) ? "<new>" : value)
      when "_csrf_token" then value == csrf ? "<same>" : "<new #{value.to_s.length}>"
      when "omniauth.state" then value == state ? "<state>" : value
      when "omniauth.origin" then value.to_s.sub(/127\.0\.0\.1:\d+/, "<host>")
      when "warden.user.user.key"
        user = User.find_by(id: value[0][0])
        [ user&.email&.sub(/\A(rust|rails)-/, ""), value[1] == user&.authenticatable_salt ]
      else value
      end
      [ key, value ]
    end.sort.to_h
  end

  # --- what is compared ---

  def rows
    users.order(:email).map do |u|
      ids = u.identities.order(:id).map { |i| [ i.provider, i.uid.sub(/\Ag-(rust|rails)-/, "g-"), i.email.to_s.sub(/\A(rust|rails)-/, "") ] }
      [ u.email.sub(/\A(rust|rails)-/i, ""), u.name.sub(/(rust|rails)-/, ""), u.locale, u.privacy_accepted_at.present?,
        u.privacy_policy_version, u.encrypted_password.start_with?("$2a$12$"), u.credit_balance, ids ]
    end
  end

  def journal_paths(since)
    lines = File.exist?(@journal) ? File.read(@journal).byteslice(since..).to_s.lines : []
    lines.map { |line| JSON.parse(line)["path"].split("?").first }
  end

  def lines(path) = File.exist?(path) ? File.readlines(path).map { |line| JSON.parse(line) } : []

  # The request line and headers Google read (names down-cased, the fake's port and each side's
  # name masked), and the body's fields.
  def normalize_google(line)
    request_line, *headers = line.fetch("head").split("\r\n")
    mask = ->(text) { text.gsub(/\b(rust|rails)-/, "<side>-").gsub(/127\.0\.0\.1:\d+/, "<host>") }
    headers = headers.map do |header|
      name, value = header.split(": ", 2)
      name = name.downcase
      value = "<length>" if name == "content-length"
      # No DSN: the propagation context's ids, checked for their shape.
      value = value.sub(/\A\h{32}-\h{16}\z/, "<trace>-<span>") if name == "sentry-trace"
      value = value.gsub(/(sentry-trace_id=)\h{32}/, "\\1<trace>").gsub(/(sentry-sample_rand=)0\.\d{6}/, "\\1<rand>") if name == "baggage"
      "#{name}: #{mask.(value)}"
    end
    body = URI.decode_www_form(line.fetch("body")).sort.to_h.transform_values { |v| mask.(v) }
    [ mask.(request_line), headers, body ]
  end

  def compare(rust, rails)
    rust["scenarios"].zip(rails["scenarios"]).each do |ours, theirs|
      next if ours == theirs

      abort "google cross-check: #{ours['name']} differs\nRust:  #{ours.pretty_inspect}\nRails: #{theirs.pretty_inspect}"
    end
    %w[google rows].each do |part|
      next if rust[part] == rails[part]

      abort "google cross-check: #{part} differ\nRust:  #{rust[part].pretty_inspect}\nRails: #{rails[part].pretty_inspect}"
    end
  end
end

GoogleCrossCheck.run(*ARGV)
