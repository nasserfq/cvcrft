# frozen_string_literal: true

# Reads rust/fixtures/rust.json, written by the Rust tests (rails_session::fixture_tests), and
# checks that this app's Rails accepts it: the session cookies decode to the same hashes, the
# Set-Cookie lines are the ones Rails writes, Devise accepts the remember-me cookie, every CSRF
# token gets the verdict Rust gave it, and real requests with Rust's cookies and tokens sign in
# and pass forgery protection. Run through rust/fixtures/write-session-fixtures. Exits 1 on any
# difference.
require "json"
require "action_dispatch/testing/integration"
require "action_controller/test_case"
require_relative "support"

input = ARGV.fetch(0) { abort "usage: verify.rb RUST.json" }
RustFixtures.check_secret!
rust = JSON.parse(File.read(input))
written_at = Time.iso8601(rust.fetch("written_at"))
failures = []
checked = 0
check = lambda do |ok, what|
  checked += 1
  failures << what unless ok
end

# The envelope's exp, read with the key Rails derives (MessageEncryptor keeps it to itself).
envelope_expiry = lambda do |raw|
  data, iv, tag = raw.split("--").map { |part| Base64.strict_decode64(part) }
  cipher = OpenSSL::Cipher.new("aes-256-gcm").decrypt
  cipher.key = Rails.application.key_generator.generate_key("authenticated encrypted cookie", 32)
  cipher.iv = iv
  cipher.auth_tag = tag
  cipher.auth_data = ""
  Time.iso8601(JSON.parse(cipher.update(data) + cipher.final).dig("_rails", "exp"))
end

pair = ->(line) { line[/\A[^;]*/] }
raw_value = ->(line) { Rack::Utils.unescape(pair.(line).split("=", 2).last) }
cookie_time = ->(line) { Time.httpdate(line[/expires=([^;]+)/, 1]) }

rust.fetch("sessions").each do |session|
  name, line = session.values_at("name", "set_cookie")
  raw = raw_value.(line)
  read = RustFixtures.read("_cvcraft_session", raw)
  check.(read == session["session"], "session #{name}: Rails read #{read.inspect}")
  expires = cookie_time.(line)
  check.(envelope_expiry.(raw).to_i == expires.to_i, "session #{name}: exp is not the cookie's expires")
  check.((expires - written_at - 30.days).abs < 60, "session #{name}: not expire_after 30 days")
  expected = Rack::Utils.set_cookie_header("_cvcraft_session", { value: raw, path: "/", expires: expires, secure: true,
                                                                  httponly: true, same_site: :lax })
  check.(line == expected, "session #{name}: Set-Cookie #{line} is not Rack's #{expected}")
end

ActiveRecord::Base.transaction do
  user = RustFixtures.insert_user!
  check.(rust.dig("user", "id") == user.id, "the fixture user")

  remember = rust.dig("remember_user_token", "set_cookie")
  raw = raw_value.(remember)
  value = RustFixtures.read("remember_user_token", raw)
  check.(value.is_a?(Array) && value[0] == [ user.id ] && value[1] == user.authenticatable_salt,
         "remember_user_token: Rails read #{value.inspect}")
  expires = cookie_time.(remember)
  expected = Rack::Utils.set_cookie_header("remember_user_token", { value: raw, path: "/", expires: expires,
                                                                     httponly: true, same_site: :lax }) + "; secure"
  check.(remember == expected, "remember_user_token: Set-Cookie #{remember} is not #{expected}")
  check.((expires - written_at - User.remember_for).abs < 60, "remember_user_token: not remember_for")
  user.update_columns(remember_created_at: written_at - 60)
  check.(User.serialize_from_cookie(*value) == user, "remember_user_token: Devise does not accept it")

  csrf = rust.fetch("csrf")
  csrf.fetch("cases").each do |c|
    rails = RustFixtures.valid?(csrf["session_token"], c["token"], path: c["path"], method: c["method"])
    check.(rails == c["rust_valid"], "CSRF #{c['kind']} on #{c['method']} #{c['path']}: Rails #{rails}, Rust #{c['rust_valid']}")
    if c["path"] == "/locale/en" && c["method"] == "PATCH" && c["kind"] != "another session's global"
      check.(rails, "CSRF #{c['kind']}: Rails refuses it")
    end
  end

  # Whole requests through the middleware, with Rust's cookies and tokens.
  requests = rust.fetch("requests")
  app = RustFixtures.session
  send = lambda do |method, path, cookie, token = nil|
    app.reset!
    params = token ? { authenticity_token: token } : {}
    app.public_send(method, path, params: params, headers: RustFixtures::BROWSER.merge("Cookie" => pair.(cookie)))
    app.response.status
  end
  status = send.(:get, "/profile", requests["signed_in"])
  check.(status == 200, "GET /profile signed in with Rust's cookie: #{status}")
  status = send.(:patch, "/locale/en", requests["signed_in"], requests["signed_in_token"])
  check.(status == 302 && user.reload.locale == "en", "PATCH /locale/en signed in with Rust's token: #{status}")
  status = send.(:patch, "/locale/en", requests["signed_in"], requests["anonymous_token"])
  check.(status == 422, "PATCH /locale/en with another session's token: #{status}")
  status = send.(:patch, "/locale/en", requests["anonymous"], requests["anonymous_token"])
  check.(status == 302, "PATCH /locale/en anonymous with Rust's per-form token: #{status}")
  status = send.(:get, "/profile", requests["anonymous"])
  check.(status == 302, "GET /profile anonymous: #{status}")

  # A redirect a Rust write unit answered (units::writes): Rails reads its flash, shows the alert
  # on the page it leads to, and drops it after.
  flash = requests.fetch("flash")
  session = RustFixtures.read("_cvcraft_session", raw_value.(flash["set_cookie"]))
  signed_in = RustFixtures.read("_cvcraft_session", raw_value.(requests["signed_in"]))
  check.(session == signed_in.merge("flash" => { "discard" => [], "flashes" => { "alert" => flash["alert"] } }),
         "the redirect's session: Rails read #{session.inspect}")
  status = send.(:get, "/resumes", flash["set_cookie"])
  shown = %(<p class="m-0 text-[15px] leading-relaxed">#{ERB::Util.html_escape(flash['alert'])}</p>)
  check.(status == 200 && app.response.body.include?(shown), "GET /resumes after Rust's redirect: #{status}, the alert not shown")
  after = Array(app.response.headers["set-cookie"]).join("\n")[/_cvcraft_session=[^;]*/]
  after = after && RustFixtures.read("_cvcraft_session", Rack::Utils.unescape(after.split("=", 2).last))
  check.(after.is_a?(Hash) && !after.key?("flash") && after["warden.user.user.key"] == signed_in["warden.user.user.key"],
         "GET /resumes after Rust's redirect: the session after is #{after.inspect}")

  # A page Rust rendered (units::pages): its new session and the tokens on it.
  page = requests.fetch("page")
  session = RustFixtures.read("_cvcraft_session", raw_value.(page["set_cookie"]))
  check.(session.is_a?(Hash) && session.keys.sort == %w[_csrf_token session_id] && session["session_id"].size == 32,
         "#{page['path']}: Rails read the session as #{session.inspect}")
  expected = Rack::Utils.set_cookie_header("_cvcraft_session", { value: raw_value.(page["set_cookie"]), path: "/",
                                                                  expires: cookie_time.(page["set_cookie"]), secure: true,
                                                                  httponly: true, same_site: :lax })
  check.(page["set_cookie"] == expected, "#{page['path']}: Set-Cookie #{page['set_cookie']} is not Rack's #{expected}")
  status = send.(:patch, "/locale/en", page["set_cookie"], page["form_token"])
  check.(status == 302, "PATCH /locale/en with the language switch form #{page['path']} carries: #{status}")
  status = send.(:patch, "/locale/en", page["set_cookie"], page["meta_token"])
  check.(status == 302, "PATCH /locale/en with the csrf-token meta tag #{page['path']} carries: #{status}")
  status = send.(:patch, "/locale/ar", page["set_cookie"], page["form_token"])
  check.(status == 422, "PATCH /locale/ar with the /locale/en form's token: #{status}")

  # The login page Rust rendered (units::login) for a session with a flash and a return path:
  # Rails reads it without the flash, and the forms' tokens pass forgery protection (verify_otp
  # with no code answers "email and code required", a refused token "page expired"; nothing is
  # sent or written either way).
  login = requests.fetch("login")
  session = RustFixtures.read("_cvcraft_session", raw_value.(login["set_cookie"]))
  check.(session.is_a?(Hash) && session.keys.sort == %w[_csrf_token session_id user_return_to] &&
         session["user_return_to"] == "/resumes", "/login: Rails read the session as #{session.inspect}")
  check.(login["shows_flash"], "/login: the page shows the flash")
  expected_alert = I18n.with_locale(:ar) { I18n.t("ux_i18n.auth.email_and_code_required") }
  %w[email_form_token otp_form_token].each do |form|
    send.(:post, "/auth/verify_otp", login["set_cookie"], login[form])
    alert = app.flash[:alert]
    check.(app.response.status == 302 && alert == expected_alert,
           "POST /auth/verify_otp with the login page's #{form}: #{app.response.status}, #{alert.inspect}")
  end

  # Logout as Rust signs the user out (units::logout): the same redirect, Rails finds nobody
  # signed in, the session keeps its CSRF token.
  logout = requests.fetch("logout")
  check.(logout["location"] == "https://#{RustFixtures::HOST}/?signed_out=true", "logout: Location #{logout['location']}")
  session = RustFixtures.read("_cvcraft_session", raw_value.(logout["set_cookie"]))
  check.(session.is_a?(Hash) && session.keys.sort == %w[_csrf_token session_id],
         "logout: Rails read the session as #{session.inspect}")
  status = send.(:get, "/profile", logout["set_cookie"])
  check.(status == 302 && app.response.location.include?("/login"), "GET /profile after Rust's logout: #{status}")
  status = send.(:patch, "/locale/en", logout["set_cookie"], logout["token"])
  check.(status == 302, "PATCH /locale/en after Rust's logout with the session's token: #{status}")

  # And Rails' own logout of the same session leaves what Rust leaves.
  signed_in_cookie = requests["signed_in"]
  app.reset!
  app.host! RustFixtures::HOST
  app.https!
  app.delete("/auth/logout", headers: RustFixtures::BROWSER.merge("Cookie" => pair.(signed_in_cookie)))
  rails_logout = RustFixtures.session_cookie(app)["rails_reads"]
  before = RustFixtures.read("_cvcraft_session", raw_value.(signed_in_cookie))
  check.(app.response.status == 302 && app.response.location == logout["location"],
         "Rails' logout: #{app.response.status} to #{app.response.location}")
  check.(rails_logout == before.except("warden.user.user.key"),
         "Rails' logout left #{rails_logout.inspect}, Rust's #{session.inspect}")

  raise ActiveRecord::Rollback
end

if failures.any?
  warn failures.map { |f| "FAIL #{f}" }
  abort "#{input}: #{failures.size} of #{checked} checks failed"
end
puts "#{input}: Rails accepts all #{checked} checks"
