# frozen_string_literal: true

# The recording state of the account's small routes (rust/README.md, Account): /up, /auth/status,
# the language switch, /api/translation_limit, /api/redeem_coupon, the profile page, its PDPL
# export and the account deletion. Their users and rows are reset before every server start and
# printed after every request, so record and replay compare Rust's writes with Rails'.
#
#   ruby rust/fixtures/account.rb reset                                   fixtures/db-reset.sh
#   ruby rust/fixtures/account.rb dump                                    fixtures/db-dump.sh
#   rust/rails-server --runner rust/fixtures/account.rb --inputs FILE     write the requests
#
# reset and dump are plain Ruby (psql) and read DATABASE_URL and DATABASE_NAME (the recording's
# database only, as otp_state.rb checks). They touch only the users under @acct.rust.test (ids
# 3_000_000_431..), their rows (ids 3_000_110_001..), the OTP codes sent to them and their
# coupon API rate limits. The coupon redemptions in Redis are buy_state.rb's (it clears and prints
# every code's set).
require_relative "otp_state"
require "base64"
require "openssl"
require "securerandom"

module AccountState
  DOMAIN = "acct.rust.test"
  # BCrypt of "rust-record" at cost 4 (seed.rb's); its first 29 characters are the salt.
  PASSWORD = "$2a$04$Mmb4uL7.3i.F9llQbC4uaO09QoCE7wwwnq8JYfrqkSUCWYTUShBN."
  FIRST_ID = 3_000_000_431
  FIRST_ROW_ID = 3_000_110_001
  CREATED = "2026-11-01 08:09:10.123456"
  # name => [locale, display name, rows?]
  USERS = {
    "full" => [ "ar", "سارة <أحمد> بن علي", true ],
    "empty" => [ "en", nil, false ],
    "locale" => [ "ar", "Lina", false ],
    "coupon" => [ "en", "Coupon Tester", false ],
    "delete" => [ "ar", "Delete Me", true ],
    "delete-bad" => [ "en", "Keep Me", true ]
  }.freeze

  module_function

  def id(name) = FIRST_ID + USERS.keys.index(name)
  def ids = USERS.keys.map { |name| id(name) }
  def email(name) = "#{name}@#{DOMAIN}"
  def row(name, n) = FIRST_ROW_ID + (USERS.keys.index(name) * 50) + n
  def rate_keys = ids.map { |id| "production:rate-limit:api/coupons:coupon:#{id}" }

  def q(value) = value.nil? ? "NULL" : "'#{value.to_s.gsub("'", "''")}'"

  def rows_sql(name)
    uid = id(name)
    t = "'#{CREATED}'"
    resume = row(name, 1)
    draft = row(name, 2)
    sql = +""
    sql << "INSERT INTO user_identities (id, user_id, provider, uid, created_at, updated_at) VALUES " \
           "(#{row(name, 3)}, #{uid}, 'google_oauth2', 'acct-#{name}', #{t}, #{t});\n"
    sql << "INSERT INTO resumes (id, user_id, complete_name, email, professional_summary, is_draft, created_at, updated_at) VALUES " \
           "(#{resume}, #{uid}, 'سارة & <Co>', 'sara@example.test', E'Line one\\nline \"two\" </script>', false, #{t}, #{t}), " \
           "(#{draft}, #{uid}, NULL, NULL, NULL, true, #{t}, '2026-11-02 09:10:11'), " \
           "(#{row(name, 4)}, #{uid}, '   ', NULL, NULL, false, '2026-11-01 08:09:11', #{t});\n"
    %w[work_experiences educations certifications languages].each_with_index do |table, i|
      sql << "INSERT INTO #{table} (id, resume_id, created_at, updated_at) VALUES (#{row(name, 10 + i)}, #{resume}, #{t}, #{t});\n"
    end
    sql << "INSERT INTO skills (id, resume_id, name, skill_names, created_at, updated_at) VALUES " \
           "(#{row(name, 15)}, #{resume}, 'Languages', '[\"Ruby\",\"Rust\"]', #{t}, #{t});\n"
    sql << "INSERT INTO ai_translations (id, user_id, resume_id, status, metadata, created_at, updated_at) VALUES " \
           "(#{row(name, 16)}, #{uid}, #{resume}, 'completed', '{\"professional_summary\": true}', #{t}, #{t}), " \
           "(#{row(name, 17)}, #{uid}, NULL, 'failed', NULL, #{t}, #{t});\n"
    gens = [
      [ 20, resume, "completed", "cv_builder", '{"pdf_data": "JVBERi0=", "pdf_generated": true}', "2026-11-01 10:00:00" ],
      [ 21, nil, "completed", "claude", '{"pdf_generated": "true", "source": "job_description"}', "2026-11-01 09:00:00" ],
      [ 22, nil, "completed", "claude", '{"pdf_generated": "false"}', "2026-11-01 08:30:00" ],
      [ 23, draft, "failed", "claude", nil, "2026-11-01 08:20:00" ],
      [ 24, nil, "processing", "claude", "{}", "2026-11-01 08:15:00" ],
      [ 25, nil, "completed", "claude", nil, "2026-11-01 08:10:00" ]
    ]
    gens.each do |n, rid, status, model, metadata, at|
      sql << "INSERT INTO cv_generations (id, user_id, resume_id, status, ai_model, metadata, job_description, created_at, updated_at) " \
             "VALUES (#{row(name, n)}, #{uid}, #{rid || 'NULL'}, '#{status}', '#{model}', #{q(metadata)}, 'A job description', '#{at}', '#{at}');\n"
    end
    sql << "INSERT INTO cv_analyses (id, user_id, status, created_at, updated_at) VALUES (#{row(name, 30)}, #{uid}, 'completed', #{t}, #{t});\n"
    sql << "INSERT INTO cv_imports (id, user_id, resume_id, status, created_at, updated_at) VALUES (#{row(name, 31)}, #{uid}, #{resume}, 'completed', #{t}, #{t});\n"
    sql << "INSERT INTO linkedin_imports (id, user_id, resume_id, status, created_at, updated_at) VALUES (#{row(name, 32)}, #{uid}, #{draft}, 'completed', #{t}, #{t});\n"
    sql << "INSERT INTO credit_ledger_entries (id, user_id, amount, balance_after, reason, idempotency_key, created_at, updated_at) VALUES " \
           "(#{row(name, 33)}, #{uid}, 5, 5, 'signup_bonus', 'acct-#{name}', #{t}, #{t});\n"
    sql << "INSERT INTO credit_purchases (id, user_id, credits, pack, amount_halalas, created_at, updated_at) VALUES " \
           "(#{row(name, 34)}, #{uid}, 100, 'starter', 1900, #{t}, #{t});\n"
    sql << "INSERT INTO otp_verifications (email, otp_code, expires_at, created_at, updated_at) VALUES " \
           "('#{email(name)}', '123456', '2026-11-01 08:19:10', #{t}, #{t});\n"
    sql
  end

  def reset
    list = ids.join(",")
    resumes = "SELECT id FROM resumes WHERE user_id IN (#{list})"
    sql = +"BEGIN;\n"
    sql << "DELETE FROM otp_verifications WHERE email LIKE '%@#{DOMAIN}';\n"
    %w[work_experiences skills educations certifications languages].each do |table|
      sql << "DELETE FROM #{table} WHERE resume_id IN (#{resumes});\n"
    end
    %w[user_identities ai_translations cv_generations linkedin_imports cv_imports cv_analyses credit_ledger_entries
       credit_purchases coupon_redemptions].each do |table|
      sql << "DELETE FROM #{table} WHERE user_id IN (#{list});\n"
    end
    sql << "DELETE FROM resumes WHERE user_id IN (#{list});\n"
    sql << "DELETE FROM users WHERE id IN (#{list}) OR email LIKE '%@#{DOMAIN}';\n"
    USERS.each do |name, (locale, display, rows)|
      sql << "INSERT INTO users (id, email, name, encrypted_password, locale, created_at, updated_at) VALUES " \
             "(#{id(name)}, '#{email(name)}', #{q(display)}, '#{PASSWORD}', '#{locale}', '#{CREATED}', '#{CREATED}');\n"
      sql << rows_sql(name) if rows
    end
    sql << "COMMIT;\n"
    OtpState.psql(OtpState.database, sql)
    keys = rate_keys.map { |k| "'\\x#{k.unpack1('H*')}'::bytea" }.join(", ")
    OtpState.psql(OtpState.cache_database, "DELETE FROM solid_cache_entries WHERE key IN (#{keys});\n")
  end

  def dump
    list = ids.join(",")
    out = [ "account users:" ]
    OtpState.psql(OtpState.database, <<~SQL).each_line { |l| out << "  #{l.chomp}" }
      SELECT u.email, u.locale, u.updated_at > '2026-11-02',
        (SELECT COUNT(*) FROM user_identities WHERE user_id = u.id),
        (SELECT COUNT(*) FROM resumes WHERE user_id = u.id),
        (SELECT COUNT(*) FROM ai_translations WHERE user_id = u.id),
        (SELECT COUNT(*) FROM cv_generations WHERE user_id = u.id),
        (SELECT COUNT(*) FROM cv_analyses WHERE user_id = u.id),
        (SELECT COUNT(*) FROM cv_imports WHERE user_id = u.id),
        (SELECT COUNT(*) FROM linkedin_imports WHERE user_id = u.id),
        (SELECT COUNT(*) FROM credit_ledger_entries WHERE user_id = u.id),
        (SELECT COUNT(*) FROM credit_purchases WHERE user_id = u.id),
        (SELECT COUNT(*) FROM coupon_redemptions WHERE user_id = u.id)
      FROM users u WHERE u.id IN (#{list}) OR u.email LIKE '%@#{DOMAIN}' ORDER BY u.email
    SQL
    out << "account rows left:"
    OtpState.psql(OtpState.database, <<~SQL).each_line { |l| out << "  #{l.chomp}" }
      SELECT 'resume rows', COUNT(*) FROM (
        SELECT id FROM work_experiences WHERE id BETWEEN #{FIRST_ROW_ID} AND #{FIRST_ROW_ID + 999}
        UNION ALL SELECT id FROM skills WHERE id BETWEEN #{FIRST_ROW_ID} AND #{FIRST_ROW_ID + 999}
        UNION ALL SELECT id FROM educations WHERE id BETWEEN #{FIRST_ROW_ID} AND #{FIRST_ROW_ID + 999}
        UNION ALL SELECT id FROM certifications WHERE id BETWEEN #{FIRST_ROW_ID} AND #{FIRST_ROW_ID + 999}
        UNION ALL SELECT id FROM languages WHERE id BETWEEN #{FIRST_ROW_ID} AND #{FIRST_ROW_ID + 999}) r
      UNION ALL SELECT 'otp ' || email, COUNT(*) FROM otp_verifications WHERE email LIKE '%@#{DOMAIN}' GROUP BY email
      ORDER BY 1
    SQL
    out << "account coupon rate limits:"
    keys = rate_keys.map { |k| "'\\x#{k.unpack1('H*')}'::bytea" }.join(", ")
    OtpState.psql(OtpState.cache_database, <<~SQL).each_line { |l| out << "  #{l.chomp}" }
      SELECT encode(key, 'escape'), byte_size FROM solid_cache_entries WHERE key IN (#{keys}) ORDER BY key
    SQL
    puts out
  end

  # --- the requests (Rails runner: the session cookies need the app's key) ---

  def session_cookie(data)
    env = Rack::MockRequest.env_for("https://example.test/")
    jar = ActionDispatch::Request.new(Rails.application.env_config.merge(env)).cookie_jar
    jar.encrypted["_cvcraft_session"] = { value: data }
    "_cvcraft_session=#{Rack::Utils.escape(jar["_cvcraft_session"])}"
  end

  def real_token(name) = Digest::SHA256.digest("rust-record-acct-#{name}")

  def signed_in(name)
    session_cookie("session_id" => Digest::MD5.hexdigest("rust-record-acct-#{name}"),
                   "warden.user.user.key" => [ [ id(name) ], PASSWORD[0, 29] ],
                   "_csrf_token" => Base64.urlsafe_encode64(real_token(name), padding: false))
  end

  # A visitor's session: an id and a CSRF token, nobody signed in.
  def anonymous(name)
    session_cookie("session_id" => Digest::MD5.hexdigest("rust-record-acct-anon-#{name}"),
                   "_csrf_token" => Base64.urlsafe_encode64(real_token("anon-#{name}"), padding: false))
  end

  # The global token, masked as csrf_meta_tags prints it.
  def token(name)
    raw = OpenSSL::HMAC.digest("SHA256", real_token(name), "!real_csrf_token")
    pad = SecureRandom.random_bytes(32)
    Base64.urlsafe_encode64(pad + pad.bytes.zip(raw.bytes).map { |a, b| (a ^ b).chr }.join, padding: false)
  end

  BROWSER = { "User-Agent" => "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 " \
                              "(KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
              "Accept" => "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8" }.freeze
  JSON_HEADERS = { "Accept" => "application/json" }.freeze

  def inputs
    abort "run with rust/rails-server's SECRET_KEY_BASE" unless Rails.application.secret_key_base == "rust-record-not-a-secret"

    cases = []
    add = lambda do |label, method, path, headers: {}, body: nil, user: nil, prefix: "acct-"|
      h = headers.dup
      h["Cookie"] = "#{signed_in(user)}; locale=#{USERS.fetch(user)[0]}" if user
      c = { "name" => "#{prefix}#{label}", "method" => method, "path" => path, "headers" => h }
      c["body"] = body if body
      cases << c
    end
    form = BROWSER.merge("Content-Type" => "application/x-www-form-urlencoded")
    coupon = JSON_HEADERS.merge("Content-Type" => "application/json")

    add.("up-json", "GET", "/up", headers: JSON_HEADERS)
    add.("up-browser", "HEAD", "/up", headers: BROWSER)
    add.("status-anon", "GET", "/auth/status")
    add.("status-anon-json", "GET", "/auth/status", headers: JSON_HEADERS.merge("Cookie" => "locale=en"))
    add.("status-anon-session", "GET", "/auth/status", headers: BROWSER.merge("Cookie" => anonymous("status")))
    add.("status-ar", "GET", "/auth/status", user: "full")
    add.("status-en-json", "GET", "/auth/status", headers: JSON_HEADERS, user: "empty")
    add.("limit-ar", "GET", "/api/translation_limit", user: "full")
    add.("limit-en-json", "GET", "/api/translation_limit.json", headers: JSON_HEADERS, user: "empty")
    add.("limit-anon", "GET", "/api/translation_limit", headers: JSON_HEADERS)
    add.("profile-ar", "GET", "/profile", headers: BROWSER, user: "full")
    add.("profile-en-empty", "GET", "/profile", headers: BROWSER, user: "empty")
    add.("profile-anon", "GET", "/profile", headers: BROWSER)
    add.("profile-consent", "GET", "/profile",
         headers: BROWSER.merge("Cookie" => "#{signed_in('full')}; locale=ar; analytics_consent=granted"))
    add.("export-ar", "GET", "/profile/export", headers: BROWSER, user: "full")
    add.("export-en-empty", "GET", "/profile/export", headers: BROWSER, user: "empty")
    add.("export-anon", "GET", "/profile/export", headers: BROWSER)
    add.("locale-en", "POST", "/locale/en", user: "locale",
         headers: form.merge("Referer" => "https://example.test/resumes"),
         body: URI.encode_www_form("_method" => "patch", "authenticity_token" => token("locale")))
    add.("locale-en-again", "POST", "/locale/en", user: "locale",
         headers: form, body: URI.encode_www_form("_method" => "patch", "authenticity_token" => token("locale")))
    add.("locale-anon-ar", "POST", "/locale/ar",
         headers: form.merge("Cookie" => "#{anonymous('locale')}; locale=en", "Referer" => "https://example.test/jobs"),
         body: URI.encode_www_form("_method" => "patch", "authenticity_token" => token("anon-locale")))
    add.("locale-bad-token", "POST", "/locale/en", user: "full",
         headers: form, body: URI.encode_www_form("_method" => "patch", "authenticity_token" => "nope"))
    redeem = lambda do |label, code|
      add.("coupon-#{label}", "POST", "/api/redeem_coupon", user: "coupon",
           headers: coupon.merge("X-CSRF-Token" => token("coupon")), body: JSON.generate("code" => code))
    end
    redeem.("blank", "  ")
    redeem.("unknown", "NOPE")
    redeem.("later", "rust-later")
    redeem.("again", "RUST-LATER")
    add.("coupon-no-token", "POST", "/api/redeem_coupon", user: "coupon", headers: coupon, body: JSON.generate("code" => "RUST-GIFT-100"))
    # The deletion takes a user away, so it runs after every read, as the write cases do (cases run
    # sorted by name): the landing's user count is cached at reset, and the home-* cases would find
    # one user fewer in Rust, which counts live.
    delete = ->(label, user, authenticity_token) do
      add.("delete#{label}", "POST", "/profile", user:, prefix: "write-99-acct-", headers: form,
           body: URI.encode_www_form("_method" => "delete", "authenticity_token" => authenticity_token))
    end
    delete.("-bad-token", "delete-bad", "nope")
    delete.("", "delete", token("delete"))
    delete.("-gone", "delete", token("delete"))
    cases
  end
end

case ARGV.first
when "reset" then AccountState.reset
when "dump" then AccountState.dump
when "--inputs"
  out = ARGV.fetch(1)
  File.write(out, AccountState.inputs.map { |c| JSON.generate(c) }.join("\n") + "\n")
  puts "#{out}: #{File.readlines(out).size} requests"
else abort "usage: ruby rust/fixtures/account.rb reset|dump, or --inputs FILE under rust/rails-server --runner"
end
