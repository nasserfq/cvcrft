# frozen_string_literal: true

# Writes rust/fixtures/rails.json: session cookies, a remember-me cookie and CSRF
# tokens as this app's Rails makes them, for the Rust tests in
# rust/app/src/rails_session/ to read. Run through rust/fixtures/write-session-fixtures,
# which sets the dummy SECRET_KEY_BASE and the production environment:
#
#   rust/fixtures/write-session-fixtures   # this, the Rust tests, then verify.rb
#
# The fixture user is inserted inside a transaction that is rolled back, so the
# database is left as it was.
require "json"
require "action_dispatch/testing/integration"
require "action_controller/test_case"
require_relative "support"

out = ARGV.fetch(0) { abort "usage: generate.rb OUT.json" }
RustFixtures.check_secret!

fixtures = { "rails" => Rails.version, "secret_key_base" => RustFixtures::SECRET_KEY_BASE,
             "config" => RustFixtures.config }

ActiveRecord::Base.transaction do
  user = RustFixtures.insert_user!
  fixtures["user"] = { "id" => user.id, "encrypted_password" => user.encrypted_password }
  cookies = fixtures["cookies"] = {}

  # Real requests through the whole middleware stack, as a browser makes them.
  Warden.test_mode!
  app = RustFixtures.session

  # A visitor's first page: the layout's csrf_meta_tags puts a _csrf_token in the session.
  app.get "/privacy", headers: RustFixtures::BROWSER
  cookies["anonymous"] = RustFixtures.session_cookie(app)

  # A page that needs a user, signed out: a redirect with a flash alert.
  app.reset!
  app.get "/profile", headers: RustFixtures::BROWSER
  cookies["flash"] = RustFixtures.session_cookie(app)

  # Signed in: Warden keeps [[id], salt] under warden.user.user.key.
  app.reset!
  Warden.on_next_request { |proxy| proxy.set_user(user, scope: :user, event: :authentication) }
  app.get "/profile", headers: RustFixtures::BROWSER
  abort "GET /profile signed in answered #{app.response.status}" unless app.response.status == 200
  cookies["signed_in"] = RustFixtures.session_cookie(app)
  Warden.test_reset!

  # Made with the cookie jar, then read back by it: what Rails accepts and what it refuses.
  session = { "session_id" => "f" * 32, "_csrf_token" => RustFixtures.csrf_token,
              "warden.user.user.key" => [ [ user.id ], user.authenticatable_salt ] }
  jar = RustFixtures.jar
  jar.encrypted["_cvcraft_session"] = { value: session, expires: 1.hour.ago }
  cookies["expired"] = RustFixtures.crafted(jar["_cvcraft_session"], session)

  jar = RustFixtures.jar
  jar.encrypted["_other"] = { value: session, expires: 30.days.from_now }
  cookies["wrong_purpose"] = RustFixtures.crafted(jar["_other"], session)

  jar = RustFixtures.jar
  jar.encrypted["_cvcraft_session"] = { value: session, expires: 30.days.from_now }
  good = jar["_cvcraft_session"]
  cookies["valid"] = RustFixtures.crafted(good, session)

  data, iv, tag = good.split("--")
  flipped = Base64.strict_encode64(Base64.strict_decode64(data).bytes.tap { |b| b[0] ^= 1 }.pack("C*"))
  cookies["tampered"] = RustFixtures.crafted([ flipped, iv, tag ].join("--"), session)

  # Never expires: no expire_after, so the envelope's exp is null.
  jar = RustFixtures.jar
  jar.encrypted["_cvcraft_session"] = { value: session }
  cookies["no_expiry"] = RustFixtures.crafted(jar["_cvcraft_session"], session)

  # The legacy AES-256-CBC + HMAC-SHA1 format Rails still reads (and rewrites in GCM).
  cookies["legacy_cbc"] = RustFixtures.crafted(RustFixtures.legacy_cbc(session.to_json, 30.days.from_now), session)

  # Devise's remember-me cookie, signed, as Devise::Controllers::Rememberable writes it.
  jar = RustFixtures.jar
  value = User.serialize_into_cookie(user)
  jar.signed["remember_user_token"] = { value: value, expires: User.remember_for.from_now, httponly: true }
  cookies["remember_user_token"] = RustFixtures.crafted(jar["remember_user_token"], value, name: "remember_user_token",
                                                                                           jar: jar)

  fixtures["csrf"] = RustFixtures.csrf_cases
  fixtures["generated_at"] = Time.now.utc.iso8601(3)
  raise ActiveRecord::Rollback
end

File.write(out, JSON.pretty_generate(fixtures) + "\n")
puts "#{out}: #{fixtures['cookies'].size} cookies, #{fixtures['csrf']['cases'].size} CSRF cases"
