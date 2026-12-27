# frozen_string_literal: true

# Shared by generate.rb and verify.rb: the dummy key, the fixture user, and the
# requests, cookie jars and controllers they use to ask Rails.
module RustFixtures
  # Not a secret: the fixtures are committed. Never point these scripts at a real key.
  SECRET_KEY_BASE = "rust-fixtures-not-a-secret-" + ("0123456789abcdef" * 6)
  HOST = "example.test"
  BASE_URL = "https://#{HOST}"
  BROWSER = {
    "User-Agent" => "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 " \
                    "(KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"
  }.freeze
  # Fixed, so both scripts and the Rust tests agree without sharing a database row.
  USER_ID = 2_000_000_001
  # BCrypt of "rust-fixture" at cost 4: its first 29 characters are Devise's authenticatable_salt.
  ENCRYPTED_PASSWORD = "$2a$04$ouq69kCgj.vX6TJBAu/gaeOIi8RtV7NHyxDKNytNKuCdnnNoeiQkG"

  module_function

  def check_secret!
    return if Rails.application.secret_key_base == SECRET_KEY_BASE

    abort "SECRET_KEY_BASE is not the fixtures' dummy key; run rust/fixtures/write-session-fixtures"
  end

  # Inserted without callbacks (no signup credits, no mail), inside the caller's transaction.
  def insert_user!
    now = Time.current
    User.insert!({ id: USER_ID, email: "rust-fixture@#{HOST}", encrypted_password: ENCRYPTED_PASSWORD,
                   created_at: now, updated_at: now })
    User.find(USER_ID)
  end

  # The settings the Rust port hard-codes, as this app's Rails has them at run time, and the keys
  # its key generator derives. rails_session's tests fail when one of them changes.
  def config
    ad = Rails.application.config.action_dispatch
    keys = Rails.application.key_generator
    generator = keys.instance_variable_get(:@key_generator)
    salts = [ [ ad.authenticated_encrypted_cookie_salt, 32 ], [ ad.encrypted_cookie_salt, 32 ],
              [ ad.encrypted_signed_cookie_salt, 64 ], [ ad.signed_cookie_salt, 64 ] ]
    options = Rails.application.config.session_options
    {
      # The digest the app's key generator was built with. Not always the configured class:
      # config/initializers/active_record_encryption.rb builds it before after_initialize sets
      # SHA256 (when credentials hold no active_record_encryption keys), so it keeps SHA1.
      "key_generator_digest" => generator.instance_variable_get(:@hash_digest_class).name,
      "key_generator_hash_digest_class (configured)" => ActiveSupport::KeyGenerator.hash_digest_class.name,
      "key_generator_iterations" => generator.instance_variable_get(:@iterations),
      "derived_keys" => salts.to_h { |salt, len| [ "#{salt} (#{len})", keys.generate_key(salt, len).unpack1("H*") ] },
      "use_authenticated_cookie_encryption" => ad.use_authenticated_cookie_encryption,
      "encrypted_cookie_cipher" => ad.encrypted_cookie_cipher,
      "signed_cookie_digest" => ad.signed_cookie_digest,
      "cookies_digest" => ad.cookies_digest,
      "cookies_serializer" => ad.cookies_serializer.to_s,
      "use_cookies_with_metadata" => ad.use_cookies_with_metadata,
      "use_message_serializer_for_metadata" => ActiveSupport::Messages::Metadata.use_message_serializer_for_metadata,
      "cookies_rotations" => { "encrypted" => ad.cookies_rotations.encrypted.size,
                               "signed" => ad.cookies_rotations.signed.size },
      "session_store" => Rails.application.config.session_store.name,
      "session_options" => { "key" => options[:key], "same_site" => options[:same_site].to_s,
                             "secure" => options[:secure], "expire_after" => options[:expire_after].to_i },
      "remember_for" => User.remember_for.to_i,
      "allow_forgery_protection" => ActionController::Base.allow_forgery_protection,
      "per_form_csrf_tokens" => ActionController::Base.per_form_csrf_tokens,
      "forgery_protection_origin_check" => ActionController::Base.forgery_protection_origin_check,
      "csrf_token_storage_strategy" => ApplicationController.csrf_token_storage_strategy.class.name
    }
  end

  def session
    ActionDispatch::Integration::Session.new(Rails.application).tap do |app|
      app.host! HOST
      app.https!
    end
  end

  # The _cvcraft_session Set-Cookie line of the last response, and what Rails reads from it.
  def session_cookie(app)
    lines = Array(app.response.headers["set-cookie"]).flat_map { |h| h.split("\n") }
    line = lines.find { |l| l.start_with?("_cvcraft_session=") } or
      abort "#{app.request.path} set no session cookie: #{lines.inspect}"
    raw = Rack::Utils.unescape(line[/\A_cvcraft_session=([^;]*)/, 1])
    { "set_cookie" => line, "value" => raw, "rails_reads" => read("_cvcraft_session", raw) }
  end

  def request(path = "/", method: "GET", cookie: nil, headers: {})
    env = Rack::MockRequest.env_for("#{BASE_URL}#{path}", method: method)
    env["HTTP_COOKIE"] = cookie if cookie
    headers.each { |name, value| env["HTTP_#{name.upcase.tr('-', '_')}"] = value }
    ActionDispatch::Request.new(Rails.application.env_config.merge(env))
  end

  def jar
    request.cookie_jar
  end

  # What Rails' cookie jar reads from a cookie sent with this raw (unescaped) value:
  # the session store reads _cvcraft_session encrypted, Devise reads remember_user_token signed.
  def read(name, raw)
    jar = request(cookie: "#{name}=#{Rack::Utils.escape(raw)}").cookie_jar
    name == "remember_user_token" ? jar.signed[name] : jar.encrypted[name]
  end

  def crafted(raw, made_from, name: "_cvcraft_session", jar: nil)
    fixture = { "value" => raw, "made_from" => made_from, "rails_reads" => read(name, raw) }
    if jar
      response = ActionDispatch::Response.new
      jar.write(response)
      fixture["set_cookie"] = Array(response.headers["set-cookie"]).join("\n")
    end
    fixture
  end

  # ActionDispatch's fallback for cookies written before authenticated encryption: AES-256-CBC,
  # then HMAC-SHA1, keys from the "encrypted cookie" and "signed encrypted cookie" salts.
  def legacy_cbc(json, expires_at)
    keys = Rails.application.key_generator
    encryptor = ActiveSupport::MessageEncryptor.new(
      keys.generate_key("encrypted cookie", 32), keys.generate_key("signed encrypted cookie"),
      cipher: "aes-256-cbc", serializer: ActiveSupport::MessageEncryptor::NullSerializer
    )
    encryptor.encrypt_and_sign(json, purpose: "cookie._cvcraft_session", expires_at: expires_at)
  end

  def csrf_token
    SecureRandom.urlsafe_base64(32)
  end

  # An ApplicationController on a request for path, its session holding session_token.
  def controller(session_token, path: "/locale/en", method: "PATCH", origin: nil)
    request = request(path, method: method, headers: origin ? { "Origin" => origin } : {})
    request.session = ActionController::TestSession.new(session_token ? { "_csrf_token" => session_token } : {})
    ApplicationController.new.tap { |c| c.set_request!(request) }
  end

  def valid?(session_token, token, path:, method:)
    c = controller(session_token, path: path, method: method)
    c.send(:valid_authenticity_token?, c.session, token)
  end

  def csrf_cases
    session_token = csrf_token
    other_session = csrf_token
    c = controller(session_token)
    global = c.send(:form_authenticity_token)
    per_form = c.send(:form_authenticity_token, form_options: { action: "/locale/en", method: "patch" })
    relative = controller(session_token, path: "/locale", method: "GET")
                 .send(:form_authenticity_token, form_options: { action: "en/", method: "PATCH" })
    real_masked = c.send(:mask_token, c.send(:real_csrf_token))
    flipped = global.dup.tap { |t| t[10] = t[10] == "A" ? "B" : "A" }

    tokens = {
      "global" => global,
      "global padded" => global + "=" * (-global.length % 4),
      "global standard alphabet" => global.tr("-_", "+/"),
      "global tampered" => flipped,
      "global of another session" => controller(other_session).send(:form_authenticity_token),
      "per-form" => per_form,
      "per-form, relative action" => relative,
      "real token, masked" => real_masked,
      "real token, unmasked" => session_token,
      "real token, unmasked, padded" => session_token + "=",
      "empty" => "",
      "not base64" => "not base64!",
      "48 bytes" => Base64.urlsafe_encode64("x" * 48, padding: false)
    }
    requests = [ [ "/locale/en", "PATCH" ], [ "/locale/en/", "PATCH" ], [ "/locale/ar", "PATCH" ], [ "/locale/en", "POST" ] ]
    cases = tokens.flat_map do |kind, token|
      requests.map do |path, method|
        { "kind" => kind, "token" => token, "path" => path, "method" => method,
          "valid" => valid?(session_token, token, path: path, method: method) }
      end
    end
    no_session = { "kind" => "global, session has no _csrf_token", "token" => global, "path" => "/locale/en",
                   "method" => "PATCH", "valid" => valid?(nil, global, path: "/locale/en", method: "PATCH") }

    origins = [ nil, BASE_URL, "https://evil.test", "http://#{HOST}", "https://#{HOST}:8443", "null" ].map do |origin|
      ok = begin
        controller(session_token, origin: origin).send(:valid_request_origin?)
      rescue ActionController::InvalidAuthenticityToken
        "raises"
      end
      { "origin" => origin, "valid" => ok }
    end

    { "session_token" => session_token, "base_url" => BASE_URL, "cases" => cases, "no_session" => no_session,
      "origins" => origins }
  end
end
