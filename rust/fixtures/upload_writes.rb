# frozen_string_literal: true

# The recording state of the PDF uploads that start AI work (rust/README.md, AI requests: CV
# uploads): POST /cv-import and POST /cv-analysis(.json). Their users, rate limits, rows and jobs
# are reset before every server start and printed after every request, so record and replay compare
# Rust's writes with Rails' (free counters, rows with their decrypted text, rate-limit entries,
# queued jobs).
#
#   ruby rust/fixtures/upload_writes.rb reset                                   fixtures/db-reset.sh
#   ruby rust/fixtures/upload_writes.rb dump                                    fixtures/db-dump.sh
#   rust/rails-server --runner rust/fixtures/upload_writes.rb --inputs FILE     write the requests
#
# reset and dump are plain Ruby (psql for Postgres, a socket for Redis) and read DATABASE_URL,
# DATABASE_NAME (cvcraft_rust_record or a cvcraft_rust_record_<suffix> copy; anything else is
# refused), CACHE_DATABASE_NAME and REDIS_URL. They touch only the users under @up4b.rust.test
# (ids 3_000_000_751..), their imports and analyses, one ledger entry, the cache's
# `production:rate-limit:cv_imports:` and `production:rate-limit:cv_analyses:` entries, CvImportJob
# and CvAnalysisJob jobs for rows past FIRST_ROW_ID, and the next ids of cv_imports and cv_analyses
# (the answers name the new rows, so record and replay start the sequences at the same number).
# The dump decrypts `extracted_text` with rust/rails-server's dummy SECRET_KEY_BASE.
require "base64"
require "digest"
require "json"
require "open3"
require "openssl"
require "securerandom"
require "socket"
require "uri"
require "zlib"
AI_WRITES_HELPERS_ONLY = true
require_relative "ai_writes"

module UploadWritesState
  DOMAIN = "up4b.rust.test"
  PASSWORD = AiWritesState::PASSWORD
  FIRST_ID = 3_000_000_751
  # The rows the requests create start here (both tables); reset deletes past it.
  FIRST_ROW_ID = 3_000_060_000
  CREATED = "2026-11-03 10:20:30.123456"
  # name => [locale, document_ai_count, rate-limit count (import, analysis)]
  USERS = {
    "imp-ok" => [ "ar", 2, nil ],
    "imp-en" => [ "en", 0, nil ],
    "imp-arabic" => [ "ar", 0, nil ],
    "imp-mixed" => [ "en", 0, nil ],
    "imp-last" => [ "ar", 19, nil ],
    "imp-limit" => [ "en", 20, nil ],
    "imp-limited" => [ "ar", 0, 5 ],
    "imp-under-limit" => [ "ar", 0, 4 ],
    "imp-type" => [ "ar", 0, nil ],
    "imp-rotated" => [ "ar", 0, nil ],
    "imp-corrupt" => [ "ar", 0, nil ],
    "imp-blank" => [ "ar", 0, nil ],
    "imp-no-file" => [ "ar", 0, nil ],
    "imp-ledger" => [ "ar", 20, nil ],
    "imp-bad-token" => [ "ar", 0, nil ],
    "imp-analytics" => [ "ar", 0, nil ],
    "imp-traced" => [ "ar", 0, nil ],
    "an-ok" => [ "en", 3, nil ],
    "an-ar" => [ "ar", 0, nil ],
    "an-html" => [ "ar", 0, nil ],
    "an-blank" => [ "en", 0, nil ],
    "an-blank-html" => [ "ar", 0, nil ],
    "an-limit" => [ "en", 20, nil ],
    "an-limit-html" => [ "ar", 20, nil ],
    "an-limited" => [ "ar", 0, 5 ],
    "an-language" => [ "ar", 0, nil ],
    "an-rotated" => [ "en", 0, nil ]
  }.freeze
  # The user whose earlier import was charged a credit: Rails keeps their uploads.
  LEDGER_USER = "imp-ledger"
  SECRET_KEY_BASE = "rust-record-not-a-secret"
  JOB_CLASSES = %w[CvImportJob CvAnalysisJob].freeze
  PDFS = File.expand_path("pdf_text/files", __dir__)

  module_function

  def id(name) = FIRST_ID + USERS.keys.index(name)
  def ids = USERS.keys.map { |name| id(name) }

  def reset
    sql = +"BEGIN;\n"
    sql << "DELETE FROM cv_imports WHERE user_id IN (#{ids.join(',')}) OR id >= #{FIRST_ROW_ID};\n"
    sql << "DELETE FROM cv_analyses WHERE user_id IN (#{ids.join(',')}) OR id >= #{FIRST_ROW_ID};\n"
    sql << "DELETE FROM credit_ledger_entries WHERE user_id IN (#{ids.join(',')});\n"
    sql << "DELETE FROM users WHERE id IN (#{ids.join(',')}) OR email LIKE '%@#{DOMAIN}';\n"
    USERS.each do |name, (locale, count, _)|
      sql << "INSERT INTO users (id, email, name, encrypted_password, locale, document_ai_count, created_at, updated_at) " \
             "VALUES (#{id(name)}, '#{name}@#{DOMAIN}', 'UP4B #{name}', '#{PASSWORD}', '#{locale}', #{count}, " \
             "'#{CREATED}', '#{CREATED}');\n"
    end
    sql << "INSERT INTO credit_ledger_entries (user_id, amount, balance_after, reason, idempotency_key, metadata, " \
           "created_at, updated_at) VALUES (#{id(LEDGER_USER)}, -2, 0, 'overage_document_ai', " \
           "'overage:document_ai:#{id(LEDGER_USER)}:cv_import:1', '{}', '#{CREATED}', '#{CREATED}');\n"
    sql << "SELECT setval('cv_imports_id_seq', #{FIRST_ROW_ID}, false);\n"
    sql << "SELECT setval('cv_analyses_id_seq', #{FIRST_ROW_ID}, false);\n"
    sql << "COMMIT;\n"
    psql(database, sql)

    now = Time.now.utc
    cache = +"BEGIN;\n"
    cache << "DELETE FROM solid_cache_entries WHERE key LIKE 'production:rate-limit:cv_imports:%'::bytea " \
             "OR key LIKE 'production:rate-limit:cv_analyses:%'::bytea;\n"
    USERS.each do |name, (*, limited)|
      next unless limited

      scope = name.start_with?("imp-") ? "cv_imports:cv-import" : "cv_analyses:cv-analysis"
      key = "production:rate-limit:#{scope}:#{id(name)}"
      value = "\x00\x11".b + [ 1, now.to_f + 3600, -1 ].pack("CEl<") + Marshal.dump(limited)
      cache << "INSERT INTO solid_cache_entries (key, value, key_hash, byte_size, created_at) VALUES " \
               "('\\x#{key.unpack1('H*')}', '\\x#{value.unpack1('H*')}', #{AiWritesState.key_hash(key)}, " \
               "#{key.bytesize + value.bytesize + 140}, CURRENT_TIMESTAMP);\n"
    end
    cache << "COMMIT;\n"
    psql(cache_database, cache)

    AiWritesState.redis do |r|
      r.call("LRANGE", "queue:default", "0", "-1").each do |job|
        parsed = JSON.parse(job) rescue {}
        r.call("LREM", "queue:default", "0", job) if JOB_CLASSES.include?(parsed["class"]) && parsed.dig("args", 0).to_i >= FIRST_ROW_ID
      end
    end
  end

  def dump
    out = [ "upload writes users:" ]
    psql(database, <<~SQL).each_line { |l| out << "  #{l.chomp}" }
      SELECT email, document_ai_count, updated_at = created_at FROM users WHERE id IN (#{ids.join(',')}) ORDER BY id
    SQL
    out << "upload writes imports:"
    psql(database, <<~SQL).each_line { |l| out << "  #{row(l)}" }
      SELECT i.id - #{FIRST_ROW_ID}, u.email, i.status, i.original_filename, i.detected_language, i.parsed_data::text,
             i.error_message, i.resume_id, i.job_id, i.created_at = i.updated_at, i.extracted_text
      FROM cv_imports i JOIN users u ON u.id = i.user_id WHERE i.user_id IN (#{ids.join(',')}) ORDER BY i.id
    SQL
    out << "upload writes analyses:"
    psql(database, <<~SQL).each_line { |l| out << "  #{row(l)}" }
      SELECT a.id - #{FIRST_ROW_ID}, u.email, a.status, a.original_filename, a.target_job, a.target_industry, a.language,
             a.analysis_results::text, a.metadata::text, a.progress, a.ai_model, a.tokens_used, a.error_message,
             a.created_at = a.updated_at, a.extracted_text
      FROM cv_analyses a JOIN users u ON u.id = a.user_id WHERE a.user_id IN (#{ids.join(',')}) ORDER BY a.id
    SQL
    # No "still live": an entry lives a minute, and the later cases run at other speeds in record and replay.
    out << "upload writes rate limits:"
    psql(cache_database, <<~SQL).each_line do |line|
      SELECT encode(key, 'hex'), encode(value, 'hex'), key_hash, byte_size
      FROM solid_cache_entries WHERE key LIKE 'production:rate-limit:cv_imports:%'::bytea
         OR key LIKE 'production:rate-limit:cv_analyses:%'::bytea ORDER BY key
    SQL
      key_hex, hex, hash, size = line.chomp.split("|")
      key = [ key_hex ].pack("H*").force_encoding(Encoding::UTF_8)
      value = [ hex ].pack("H*")
      type, _, version = value.unpack("@2CEl<")
      count = AiWritesState.marshal_integer(value.byteslice(15..))
      out << "  #{key} count=#{count} type=#{type} version=#{version} " \
             "hash_ok=#{hash.to_i == AiWritesState.key_hash(key)} size_ok=#{size.to_i == key.bytesize + value.bytesize + 140}"
    end
    out << "upload writes jobs:"
    AiWritesState.redis do |r|
      r.call("LRANGE", "queue:default", "0", "-1").reverse_each do |raw|
        job = JSON.parse(raw)
        next unless JOB_CLASSES.include?(job["class"]) && job.dig("args", 0).to_i >= FIRST_ROW_ID

        checks = {
          keys: job.keys.join(","),
          fixed: [ job["retry"], job["queue"], job["backtrace"], job["class"] ].to_json,
          args: [ job["args"][0] - FIRST_ROW_ID, *job["args"][1..] ].to_json,
          **AiWritesState.timing(job)
        }
        out << "  #{checks.map { |k, v| "#{k}=#{v}" }.join(' ')}"
      end
    end
    puts out
  end

  # A row with its encrypted text replaced by what it holds: the text's length and digest, and the
  # message's headers (`c` when deflated).
  def row(line)
    *fields, stored = line.chomp.split("|", -1)
    fields << describe_text(stored)
    fields.join("|")
  end

  def describe_text(stored)
    return "text=nil" if stored.empty?

    message = JSON.parse(stored)
    text = decrypt(message)
    "text=#{text.length}:#{Digest::SHA256.hexdigest(text)[0, 16]} headers=#{message['h'].keys.join(',')}"
  rescue StandardError => e
    "text=unreadable(#{e.class})"
  end

  # Active Record encryption's decrypt with the keys config/initializers/active_record_encryption.rb
  # derives from SECRET_KEY_BASE (the app's key generator: PBKDF2-SHA1, 1000 rounds), then
  # DerivedSecretKeyProvider's PBKDF2-SHA256, 65536 rounds.
  def decrypt(message)
    derive = ->(salt) { OpenSSL::KDF.pbkdf2_hmac(SECRET_KEY_BASE, salt: "active_record_encryption.#{salt}", iterations: 1000, length: 32, hash: "sha1").unpack1("H*") }
    @key ||= OpenSSL::KDF.pbkdf2_hmac(derive.("primary_key"), salt: derive.("key_derivation_salt"), iterations: 65_536,
                                                              length: 32, hash: "sha256")
    cipher = OpenSSL::Cipher.new("aes-256-gcm").decrypt
    cipher.key = @key
    cipher.iv = Base64.strict_decode64(message["h"]["iv"])
    cipher.auth_tag = Base64.strict_decode64(message["h"]["at"])
    cipher.auth_data = ""
    plain = cipher.update(Base64.strict_decode64(message["p"])) + cipher.final
    plain = Zlib::Inflate.inflate(plain) if message["h"]["c"]
    plain.force_encoding(Encoding::UTF_8)
  end

  def database = AiWritesState.database
  def cache_database = AiWritesState.cache_database
  def psql(name, sql) = AiWritesState.psql(name, sql)

  # --- the requests (Rails runner: the session cookies need the app's key) ---

  def real_token(name)
    Digest::SHA256.digest("rust-record-up4b-#{name}")
  end

  def signed_in(name)
    AiWritesState.session_cookie("session_id" => Digest::MD5.hexdigest("rust-record-up4b-#{name}"),
                                 "warden.user.user.key" => [ [ id(name) ], PASSWORD[0, 29] ],
                                 "_csrf_token" => Base64.urlsafe_encode64(real_token(name), padding: false))
  end

  def token(name)
    raw = OpenSSL::HMAC.digest("SHA256", real_token(name), "!real_csrf_token")
    pad = SecureRandom.random_bytes(32)
    Base64.urlsafe_encode64(pad + pad.bytes.zip(raw.bytes).map { |a, b| (a ^ b).chr }.join, padding: false)
  end

  # A FormData body as Chrome sends it: fields in order, the file with its type.
  def multipart(boundary, fields, file)
    body = +"".b
    fields.each do |name, value|
      body << "--#{boundary}\r\nContent-Disposition: form-data; name=\"#{name}\"\r\n\r\n#{value}\r\n".b
    end
    if file
      name, filename, type, data = file
      body << "--#{boundary}\r\nContent-Disposition: form-data; name=\"#{name}\"; filename=\"#{filename}\"\r\n".b
      body << "Content-Type: #{type}\r\n".b if type
      body << "\r\n".b << data.b << "\r\n".b
    end
    body << "--#{boundary}--\r\n".b
  end

  def pdf(name) = File.binread(File.join(PDFS, name))

  def inputs
    abort "run with rust/rails-server's SECRET_KEY_BASE" unless Rails.application.secret_key_base == SECRET_KEY_BASE

    cases = []
    browser = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"
    add = lambda do |name, path, fields, file, accept: nil, csrf: :header, cookie: nil, headers: {}|
      boundary = "----WebKitFormBoundary#{Digest::MD5.hexdigest(name)[0, 16]}"
      h = { "Content-Type" => "multipart/form-data; boundary=#{boundary}" }
      h["Accept"] = accept if accept
      h["X-CSRF-Token"] = token(name) if csrf == :header
      fields = { "authenticity_token" => token(name) }.merge(fields) if csrf == :form
      h["Cookie"] = cookie || "#{signed_in(name)}; locale=#{USERS.fetch(name)[0]}"
      h.merge!(headers)
      cases << { "name" => "up-write-#{name}", "method" => "POST", "path" => path, "headers" => h,
                 "body_base64" => Base64.strict_encode64(multipart(boundary, fields, file)) }
    end
    file = ->(pdf_name, filename = "سيرة ذاتية - CV.pdf", type = "application/pdf") { [ "pdf_file", filename, type, pdf(pdf_name) ] }

    # The builder's import dialog: fetch() with FormData and X-CSRF-Token, no Accept (`*/*`).
    fetch = "*/*"
    add.("imp-ok", "/cv-import", {}, file.("prawn-helvetica.pdf"), accept: fetch)
    add.("imp-en", "/cv-import", {}, file.("reportlab-times.pdf", "cv.pdf"), accept: fetch)
    add.("imp-arabic", "/cv-import", {}, file.("chrome-cv_ar.pdf"), accept: fetch)
    add.("imp-mixed", "/cv-import", {}, file.("chrome-cv_mixed.pdf", "mixed <cv> & co.pdf"), accept: fetch)
    add.("imp-last", "/cv-import", {}, file.("reportlab-forms.pdf"), accept: fetch)
    add.("imp-limit", "/cv-import", {}, file.("reportlab-helvetica.pdf"), accept: "application/json")
    add.("imp-limited", "/cv-import", {}, file.("reportlab-helvetica.pdf"), accept: fetch)
    add.("imp-under-limit", "/cv-import", {}, file.("reportlab-courier-plain.pdf"), accept: fetch)
    add.("imp-type", "/cv-import", {}, file.("reportlab-helvetica.pdf", "cv.pdf", "application/octet-stream"), accept: fetch)
    add.("imp-rotated", "/cv-import", {}, file.("reportlab-rotated.pdf"), accept: fetch)
    add.("imp-corrupt", "/cv-import", {}, [ "pdf_file", "cv.pdf", "application/pdf", "%PDF-1.4\nnot really a PDF\n" ], accept: fetch)
    add.("imp-blank", "/cv-import", {}, file.("prawn-blank.pdf"), accept: fetch)
    add.("imp-no-file", "/cv-import", { "note" => "no file" }, nil, accept: fetch)
    add.("imp-ledger", "/cv-import", {}, file.("reportlab-helvetica.pdf"), accept: fetch)
    add.("imp-bad-token", "/cv-import", {}, file.("reportlab-helvetica.pdf"), accept: fetch, csrf: nil,
         headers: { "X-CSRF-Token" => token("imp-ok") })
    add.("imp-analytics", "/cv-import", {}, file.("reportlab-helvetica.pdf"), accept: fetch,
         cookie: "#{signed_in('imp-analytics')}; locale=ar; analytics_consent=granted")
    add.("imp-traced", "/cv-import", {}, file.("reportlab-helvetica.pdf"), accept: fetch,
         headers: { "Sentry-Trace" => "0123456789abcdef0123456789abcdef-0123456789abcdef-1" })

    # The analysis page: its script posts the form's FormData to the .json path; without
    # JavaScript the form itself posts to /cv-analysis.
    page = ->(job, industry, language) { { "target_job" => job, "target_industry" => industry, "language" => language } }
    add.("an-ok", "/cv-analysis.json", page.("Data <Engineer> & Co", "Tech", "en"), file.("chrome-cv_en.pdf", "cv.pdf"),
         accept: "application/json", csrf: :form)
    add.("an-ar", "/cv-analysis.json", page.("", " ", "ar"), file.("chrome-cv_ar.pdf"), accept: "application/json", csrf: :form)
    add.("an-html", "/cv-analysis", page.("مهندس", "", ""), file.("reportlab-dejavu.pdf"), accept: browser, csrf: :form)
    add.("an-blank", "/cv-analysis.json", page.("", "", "en"), file.("prawn-blank.pdf"), accept: "application/json", csrf: :form)
    add.("an-blank-html", "/cv-analysis", page.("", "", "ar"), file.("prawn-blank.pdf"), accept: browser, csrf: :form)
    add.("an-limit", "/cv-analysis.json", page.("", "", "en"), file.("reportlab-helvetica.pdf"), accept: "application/json",
                                                                                                    csrf: :form)
    add.("an-limit-html", "/cv-analysis", page.("", "", "ar"), file.("reportlab-helvetica.pdf"), accept: browser, csrf: :form)
    add.("an-limited", "/cv-analysis.json", page.("", "", "ar"), file.("reportlab-helvetica.pdf"), accept: "application/json",
                                                                                                     csrf: :form)
    add.("an-language", "/cv-analysis.json", page.("", "", "fr"), file.("reportlab-helvetica.pdf"), accept: "application/json",
                                                                                                      csrf: :form)
    add.("an-rotated", "/cv-analysis.json", page.("", "", "en"), file.("reportlab-rotated.pdf"), accept: "application/json",
                                                                                                   csrf: :form)
    cases
  end
end

case ARGV.first
when "reset" then UploadWritesState.reset
when "dump" then UploadWritesState.dump
when "--inputs"
  out = ARGV.fetch(1)
  File.write(out, UploadWritesState.inputs.map { |c| JSON.generate(c) }.join("\n") + "\n")
  puts "#{out}: #{File.readlines(out).size} requests"
else abort "usage: ruby rust/fixtures/upload_writes.rb reset|dump, or --inputs FILE under rust/rails-server --runner"
end
