# frozen_string_literal: true

# The recording state of the LinkedIn import's pages and upload (rust/README.md, LinkedIn import):
# GET /linkedin-import (new), GET /linkedin-import/:id and /linkedin-import/:id/edit (show), and
# POST /linkedin-import (create: the PDF read, the encrypted row, the free use, LinkedinImportJob).
# Their users, imports, rate limits and jobs are reset before every server start and printed after
# every request, so record and replay compare Rust's pages and writes with Rails'.
#
#   ruby rust/fixtures/linkedin_import.rb reset                                   fixtures/db-reset.sh
#   ruby rust/fixtures/linkedin_import.rb dump                                    fixtures/db-dump.sh
#   rust/rails-server --runner rust/fixtures/linkedin_import.rb --inputs FILE     write the requests
#
# reset and dump are plain Ruby (psql for Postgres, a socket for Redis) and read DATABASE_URL,
# DATABASE_NAME (cvcraft_rust_record or a cvcraft_rust_record_<suffix> copy; anything else is
# refused), CACHE_DATABASE_NAME and REDIS_URL. They touch only the users under @li5.rust.test
# (ids 3_000_000_351..), their LinkedIn imports and ledger entries, the cache's
# `production:rate-limit:linkedin_imports:` entries, LinkedinImportJob jobs for rows past
# FIRST_ROW_ID, and the next id of linkedin_imports (the answers name the new rows, so record and
# replay start the sequence at the same number). The dump decrypts `extracted_text` with
# rust/rails-server's dummy SECRET_KEY_BASE.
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

module LinkedinImportState
  DOMAIN = "li5.rust.test"
  PASSWORD = AiWritesState::PASSWORD
  FIRST_ID = 3_000_000_351
  # The seeded imports (show cases) start here; the rows the uploads create at FIRST_ROW_ID.
  FIRST_IMPORT_ID = 3_000_069_001
  FIRST_ROW_ID = 3_000_070_000
  CREATED = "2026-11-03 10:20:30.123456"
  DATA = {
    "complete_name" => "سارة <أحمد> & Co", "email" => "sara@example.test", "phone_number" => "+966500000000",
    "city" => "الرياض", "country" => "SA", "professional_summary" => "مهندسة 'برمجيات'\nLine \"two\" </script>",
    "work_experiences" => [
      { "job_title" => "Engineer", "company" => "Acme", "start_date" => "2020-01", "end_date" => nil, "is_current" => true,
        "responsibilities" => [ "Built the API", "Led the team   ok" ] }
    ],
    "educations" => [ { "degree" => "BSc", "institution" => "KSU", "start_date" => "2014", "end_date" => "2018", "gpa" => "4.5",
                        "is_current" => false } ],
    "skills" => [ { "category" => "Languages", "skill_names" => [ "Ruby", "Rust" ] } ],
    "certifications" => [],
    "languages" => [ { "language" => "Arabic", "proficiency" => "Native" } ],
    "years" => 10
  }.freeze
  # name => [locale, document_ai_count, rate-limit count, { import => [status, parsed_data (JSON text)] }]
  USERS = {
    # The pages.
    "page-ar" => [ "ar", 0, nil, { "done" => [ "completed", JSON.generate(DATA) ], "busy" => [ "processing", "{}" ],
                                   "failed" => [ "failed", "{}" ], "pending" => [ "pending", "{}" ],
                                   "nil" => [ "completed", nil ], "float" => [ "completed", '{"score": 0.5}' ],
                                   "empty" => [ "completed", "{}" ] } ],
    "page-en" => [ "en", 0, nil, { "done" => [ "completed", JSON.generate(DATA.slice("complete_name", "skills")) ] } ],
    # The uploads.
    "up-ok" => [ "ar", 2, nil, {} ],
    "up-en" => [ "en", 0, nil, {} ],
    "up-html" => [ "ar", 0, nil, {} ],
    "up-fetch" => [ "ar", 0, nil, {} ],
    "up-arabic" => [ "ar", 0, nil, {} ],
    "up-blank" => [ "en", 0, nil, {} ],
    "up-last" => [ "ar", 19, nil, {} ],
    "up-limit" => [ "en", 20, nil, {} ],
    "up-limit-html" => [ "ar", 20, nil, {} ],
    "up-limited" => [ "ar", 0, 5, {} ],
    "up-limited-html" => [ "ar", 0, 5, {} ],
    "up-under-limit" => [ "ar", 0, 4, {} ],
    "up-rotated" => [ "ar", 0, nil, {} ],
    "up-corrupt" => [ "ar", 0, nil, {} ],
    "up-no-file" => [ "ar", 0, nil, {} ],
    "up-ledger" => [ "ar", 0, nil, {} ],
    "up-bad-token" => [ "ar", 0, nil, {} ],
    "up-analytics" => [ "ar", 0, nil, {} ],
    "up-traced" => [ "ar", 0, nil, {} ]
  }.freeze
  # The user an earlier LinkedIn import charged a credit: Rails keeps their uploads.
  LEDGER_USER = "up-ledger"
  SECRET_KEY_BASE = "rust-record-not-a-secret"
  JOB_CLASS = "LinkedinImportJob"
  PDFS = File.expand_path("pdf_text/files", __dir__)

  module_function

  def id(name) = FIRST_ID + USERS.keys.index(name)
  def ids = USERS.keys.map { |name| id(name) }

  def import_id(name, key)
    keys = USERS.flat_map { |user, (*, imports)| imports.keys.map { |k| [ user, k ] } }
    FIRST_IMPORT_ID + keys.index([ name, key ])
  end

  def reset
    sql = +"BEGIN;\n"
    sql << "DELETE FROM linkedin_imports WHERE user_id IN (#{ids.join(',')}) OR id >= #{FIRST_ROW_ID};\n"
    sql << "DELETE FROM credit_ledger_entries WHERE user_id IN (#{ids.join(',')});\n"
    sql << "DELETE FROM users WHERE id IN (#{ids.join(',')}) OR email LIKE '%@#{DOMAIN}';\n"
    USERS.each do |name, (locale, count, _, imports)|
      sql << "INSERT INTO users (id, email, name, encrypted_password, locale, document_ai_count, created_at, updated_at) " \
             "VALUES (#{id(name)}, '#{name}@#{DOMAIN}', 'LI5 #{name}', '#{PASSWORD}', '#{locale}', #{count}, " \
             "'#{CREATED}', '#{CREATED}');\n"
      imports.each do |key, (status, data)|
        sql << "INSERT INTO linkedin_imports (id, user_id, status, original_filename, parsed_data, error_message, " \
               "created_at, updated_at) VALUES (#{import_id(name, key)}, #{id(name)}, '#{status}', 'Profile.pdf', " \
               "#{data ? "'#{data.gsub("'", "''")}'" : 'NULL'}, #{status == 'failed' ? "'timed <out>'" : 'NULL'}, " \
               "'#{CREATED}', '#{CREATED}');\n"
      end
    end
    sql << "INSERT INTO credit_ledger_entries (user_id, amount, balance_after, reason, idempotency_key, metadata, " \
           "created_at, updated_at) VALUES (#{id(LEDGER_USER)}, -2, 0, 'overage_document_ai', " \
           "'overage:document_ai:#{id(LEDGER_USER)}:linkedin_import:1', '{}', '#{CREATED}', '#{CREATED}');\n"
    sql << "SELECT setval('linkedin_imports_id_seq', #{FIRST_ROW_ID}, false);\n"
    sql << "COMMIT;\n"
    psql(database, sql)

    now = Time.now.utc
    cache = +"BEGIN;\n"
    cache << "DELETE FROM solid_cache_entries WHERE key LIKE 'production:rate-limit:linkedin_imports:%'::bytea;\n"
    USERS.each do |name, (_, _, limited, _)|
      next unless limited

      key = "production:rate-limit:linkedin_imports:linkedin-import:#{id(name)}"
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
        r.call("LREM", "queue:default", "0", job) if parsed["class"] == JOB_CLASS && parsed.dig("args", 0).to_i >= FIRST_ROW_ID
      end
    end
  end

  def dump
    out = [ "linkedin import users:" ]
    psql(database, <<~SQL).each_line { |l| out << "  #{l.chomp}" }
      SELECT email, document_ai_count, credit_balance, updated_at = created_at FROM users WHERE id IN (#{ids.join(',')}) ORDER BY id
    SQL
    out << "linkedin import rows:"
    psql(database, <<~SQL).each_line { |l| out << "  #{row(l)}" }
      SELECT i.id - #{FIRST_IMPORT_ID}, u.email, i.status, i.original_filename, i.parsed_data::text, i.error_message,
             i.resume_id, i.job_id, i.created_at = i.updated_at, i.extracted_text
      FROM linkedin_imports i JOIN users u ON u.id = i.user_id WHERE i.user_id IN (#{ids.join(',')}) ORDER BY i.id
    SQL
    out << "linkedin import ledger:"
    psql(database, <<~SQL).each_line { |l| out << "  #{l.chomp}" }
      SELECT u.email, e.amount, e.balance_after, e.reason, e.idempotency_key, e.metadata::text
      FROM credit_ledger_entries e JOIN users u ON u.id = e.user_id WHERE e.user_id IN (#{ids.join(',')}) ORDER BY e.id
    SQL
    # No "still live": an entry lives a minute, and the later cases run at other speeds in record and replay.
    out << "linkedin import rate limits:"
    psql(cache_database, <<~SQL).each_line do |line|
      SELECT encode(key, 'hex'), encode(value, 'hex'), key_hash, byte_size
      FROM solid_cache_entries WHERE key LIKE 'production:rate-limit:linkedin_imports:%'::bytea ORDER BY key
    SQL
      key_hex, hex, hash, size = line.chomp.split("|")
      key = [ key_hex ].pack("H*").force_encoding(Encoding::UTF_8)
      value = [ hex ].pack("H*")
      type, _, version = value.unpack("@2CEl<")
      count = AiWritesState.marshal_integer(value.byteslice(15..))
      out << "  #{key} count=#{count} type=#{type} version=#{version} " \
             "hash_ok=#{hash.to_i == AiWritesState.key_hash(key)} size_ok=#{size.to_i == key.bytesize + value.bytesize + 140}"
    end
    out << "linkedin import jobs:"
    AiWritesState.redis do |r|
      r.call("LRANGE", "queue:default", "0", "-1").reverse_each do |raw|
        job = JSON.parse(raw)
        next unless job["class"] == JOB_CLASS && job.dig("args", 0).to_i >= FIRST_ROW_ID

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

  # Active Record encryption's decrypt with the keys derived from SECRET_KEY_BASE, as
  # upload_writes.rb decrypts.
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
    Digest::SHA256.digest("rust-record-li5-#{name}")
  end

  def signed_in(name, **extra)
    AiWritesState.session_cookie({ "session_id" => Digest::MD5.hexdigest("rust-record-li5-#{name}"),
                                   "warden.user.user.key" => [ [ id(name) ], PASSWORD[0, 29] ],
                                   "_csrf_token" => Base64.urlsafe_encode64(real_token(name), padding: false) }.merge(extra))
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

    # The pages: a browser's GET.
    page = lambda do |name, user, path, cookie: nil, method: "GET", accept: browser|
      headers = { "Accept" => accept, "Cookie" => cookie || "#{signed_in(user)}; locale=#{USERS.fetch(user)[0]}" }
      headers.delete("Accept") unless accept
      cases << { "name" => "li-page-#{name}", "method" => method, "path" => path, "headers" => headers }
    end
    show = ->(user, key) { "/linkedin-import/#{import_id(user, key)}" }
    page.("new", "page-ar", "/linkedin-import")
    page.("new-en", "page-en", "/linkedin-import")
    page.("new-no-locale-cookie", "page-ar", "/linkedin-import", cookie: signed_in("page-ar"))
    page.("new-query-locale", "page-ar", "/linkedin-import?locale=ar")
    page.("new-no-accept", "page-ar", "/linkedin-import", accept: nil)
    page.("new-head", "page-ar", "/linkedin-import", method: "HEAD")
    page.("new-signed-out", "page-ar", "/linkedin-import", cookie: "locale=ar")
    page.("new-json", "page-ar", "/linkedin-import", accept: "application/json")
    page.("new-flash", "page-ar", "/linkedin-import",
          cookie: "#{signed_in('page-ar', 'flash' => { 'discard' => [], 'flashes' => { 'alert' => 'x' } })}; locale=ar")
    page.("show", "page-ar", show.("page-ar", "done"))
    page.("show-edit", "page-ar", "#{show.('page-ar', 'done')}/edit")
    page.("show-en", "page-en", show.("page-en", "done"))
    page.("show-processing", "page-ar", show.("page-ar", "busy"))
    page.("show-pending-edit", "page-ar", "#{show.('page-ar', 'pending')}/edit")
    page.("show-failed", "page-ar", show.("page-ar", "failed"))
    page.("show-nil-data", "page-ar", show.("page-ar", "nil"))
    page.("show-empty-data", "page-ar", show.("page-ar", "empty"))
    page.("show-float", "page-ar", show.("page-ar", "float"))
    page.("show-other-user", "page-en", show.("page-ar", "done"))
    page.("show-missing", "page-ar", "/linkedin-import/#{FIRST_IMPORT_ID + 999}")
    page.("show-id-suffix", "page-ar", "#{show.('page-ar', 'done')}abc")
    page.("show-head", "page-ar", show.("page-ar", "done"), method: "HEAD")

    # The uploads: the page's fetch() posts its form's FormData (the form's token, the meta tag's in
    # X-CSRF-Token) with `Accept: application/json`; without JavaScript the form itself posts.
    upload = lambda do |name, fields, file, accept: "application/json", csrf: :both, cookie: nil, headers: {}|
      boundary = "----WebKitFormBoundary#{Digest::MD5.hexdigest(name)[0, 16]}"
      h = { "Content-Type" => "multipart/form-data; boundary=#{boundary}" }
      h["Accept"] = accept if accept
      h["X-CSRF-Token"] = token(name) if csrf == :both
      fields = { "authenticity_token" => token(name) }.merge(fields) if %i[both form].include?(csrf)
      h["Cookie"] = cookie || "#{signed_in(name)}; locale=#{USERS.fetch(name)[0]}"
      h.merge!(headers)
      cases << { "name" => "li-import-#{name}", "method" => "POST", "path" => "/linkedin-import", "headers" => h,
                 "body_base64" => Base64.strict_encode64(multipart(boundary, fields, file)) }
    end
    file = ->(pdf_name, filename = "Profile.pdf", type = "application/pdf") { [ "pdf_file", filename, type, pdf(pdf_name) ] }
    upload.("up-ok", {}, file.("chrome-cv_en.pdf"))
    upload.("up-en", {}, file.("reportlab-times.pdf", "my <cv> & co.pdf"))
    upload.("up-html", {}, file.("prawn-helvetica.pdf"), accept: browser, csrf: :form)
    upload.("up-fetch", {}, file.("reportlab-helvetica.pdf"), accept: "*/*")
    upload.("up-arabic", {}, file.("chrome-cv_ar.pdf", "سيرة ذاتية.pdf"))
    upload.("up-blank", {}, file.("prawn-blank.pdf"))
    upload.("up-last", {}, file.("reportlab-forms.pdf"))
    upload.("up-limit", {}, file.("reportlab-helvetica.pdf"))
    upload.("up-limit-html", {}, file.("reportlab-helvetica.pdf"), accept: browser, csrf: :form)
    upload.("up-limited", {}, file.("reportlab-helvetica.pdf"))
    upload.("up-limited-html", {}, file.("reportlab-helvetica.pdf"), accept: browser, csrf: :form)
    upload.("up-under-limit", {}, file.("reportlab-courier-plain.pdf"))
    upload.("up-rotated", {}, file.("reportlab-rotated.pdf"))
    upload.("up-corrupt", {}, [ "pdf_file", "cv.pdf", "application/pdf", "%PDF-1.4\nnot really a PDF\n" ])
    upload.("up-no-file", { "note" => "no file" }, nil)
    upload.("up-ledger", {}, file.("reportlab-helvetica.pdf"))
    upload.("up-bad-token", {}, file.("reportlab-helvetica.pdf"), csrf: nil, headers: { "X-CSRF-Token" => token("up-ok") })
    upload.("up-analytics", {}, file.("reportlab-helvetica.pdf"),
            cookie: "#{signed_in('up-analytics')}; locale=ar; analytics_consent=granted")
    upload.("up-traced", {}, file.("reportlab-helvetica.pdf"),
            headers: { "Sentry-Trace" => "0123456789abcdef0123456789abcdef-0123456789abcdef-1" })
    cases
  end
end

case ARGV.first
when "reset" then LinkedinImportState.reset
when "dump" then LinkedinImportState.dump
when "--inputs"
  out = ARGV.fetch(1)
  File.write(out, LinkedinImportState.inputs.map { |c| JSON.generate(c) }.join("\n") + "\n")
  puts "#{out}: #{File.readlines(out).size} requests"
else abort "usage: ruby rust/fixtures/linkedin_import.rb reset|dump, or --inputs FILE under rust/rails-server --runner"
end
