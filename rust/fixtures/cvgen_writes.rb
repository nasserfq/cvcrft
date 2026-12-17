# frozen_string_literal: true

# The recording state of the CV generation draft and delete writes, the résumé's ATS optimization
# and the builder's PDF export refusals (rust/README.md: AI requests, CV generation writes): their
# users, résumés, generations, rate limits and jobs, reset before every server start and printed
# after every request, so record and replay compare Rust's writes with Rails'.
#
#   ruby rust/fixtures/cvgen_writes.rb reset                                   fixtures/db-reset.sh
#   ruby rust/fixtures/cvgen_writes.rb dump                                    fixtures/db-dump.sh
#   rust/rails-server --runner rust/fixtures/cvgen_writes.rb --inputs FILE     write the requests
#
# reset and dump are plain Ruby (ai_writes.rb's psql and Redis helpers) and read DATABASE_URL,
# DATABASE_NAME (cvcraft_rust_record or a cvcraft_rust_record_<suffix> copy; anything else is
# refused), CACHE_DATABASE_NAME and REDIS_URL. They touch only the users under @cg4b.rust.test
# (ids 3_000_001_101..), their résumés, sections and generations, their
# `production:rate-limit:api/translations:pdf:` entries and their CvGeneratorJob jobs.
# The cases are named write-9N-… so they run after every read; the deletes are write-99-….
require "base64"
require "digest"
require "json"
require "open3"
require "openssl"
require "securerandom"
require "socket"
require "time"
require "uri"
AI_WRITES_HELPERS_ONLY = true unless defined?(AI_WRITES_HELPERS_ONLY)
require_relative "ai_writes"

module CvgenWritesState
  DOMAIN = "cg4b.rust.test"
  PASSWORD = AiWritesState::PASSWORD
  FIRST_ID = 3_000_001_101
  FIRST_GENERATION_ID = 3_000_090_001
  # Sections get ids of their own, not the sequences': cross-check reseeds with seed.rb, which sets
  # those sequences back below rows these resets leave, so a later insert would collide.
  FIRST_EXPERIENCE_ID = 3_000_091_001
  FIRST_SKILL_ID = 3_000_092_001
  CREATED = "2026-11-03 10:20:30.123456"
  JOB_DESCRIPTION = "مهندس برمجيات أول <Rails> & Rust\nخبرة خمس سنوات في بناء الأنظمة"
  DRAFT = {
    "job_description" => "#{JOB_DESCRIPTION} (مسودة)", "resume_id" => nil, "complete_name" => "سارة <أحمد>",
    "email" => "", "temperature" => "0.5", "max_tokens" => "9000", "saved_at" => "2026-11-03T10:20:30Z"
  }.freeze
  # name => [locale, job_based count, résumé (:saved, :none), pdf rate-limit count,
  #          { generation => [status, is_draft, metadata, draft_data (resume_id filled in)] }]
  USERS = {
    "sd-json" => [ "ar", 0, :saved, nil, { "a" => [ "failed", false, { "source" => "job_description" }, {} ] } ],
    "sd-html" => [ "en", 0, :saved, nil, { "a" => [ "pending", false, nil, {} ] } ],
    "sd-processing" => [ "ar", 0, :saved, nil, { "a" => [ "processing", false, nil, {} ] } ],
    "sd-short" => [ "en", 0, :saved, nil, { "a" => [ "failed", false, nil, {} ] } ],
    "rd-json" => [ "ar", 3, :saved, nil, { "a" => [ "draft", true, nil, DRAFT ] } ],
    "rd-html" => [ "en", 0, :saved, nil, { "a" => [ "draft", true, { "source" => "job_description" }, DRAFT ] } ],
    "rd-limit" => [ "ar", 20, :saved, nil, { "a" => [ "draft", true, nil, DRAFT ] } ],
    "rd-not-draft" => [ "ar", 0, :saved, nil, { "a" => [ "completed", false, nil, {} ] } ],
    "rd-running" => [ "en", 0, :saved, nil, { "a" => [ "processing", true, nil, DRAFT ] } ],
    "rd-no-resume" => [ "ar", 0, :none, nil, { "a" => [ "draft", true, nil, DRAFT ] } ],
    "del-html" => [ "ar", 0, :saved, nil, { "a" => [ "failed", false, nil, {} ] } ],
    "del-json" => [ "en", 0, :saved, nil, { "a" => [ "completed", false, nil, {} ] } ],
    "del-processing" => [ "ar", 2, :saved, nil, { "a" => [ "processing", false, { "source" => "job_description" }, {} ] } ],
    "del-other" => [ "ar", 0, :saved, nil, {} ],
    "ats-ok" => [ "ar", 0, :saved, nil, {} ],
    "ats-nil-skill" => [ "en", 0, :saved, nil, {} ],
    "pdf-limited" => [ "ar", 0, :saved, 10, {} ],
    "pdf-blank" => [ "ar", 0, :saved, 9, {} ],
    "pdf-other" => [ "en", 0, :saved, nil, {} ]
  }.freeze
  JOB_CLASSES = %w[CvGeneratorJob].freeze

  module_function

  def id(name) = FIRST_ID + USERS.keys.index(name)
  def resume_id(name) = id(name) + 1000
  def ids = USERS.keys.map { |name| id(name) }
  def user_name(email) = email.delete_suffix("@#{DOMAIN}")

  def generation_id(name, key = "a")
    keys = USERS.flat_map { |user, (*, gens)| gens.keys.map { |k| [ user, k ] } }
    FIRST_GENERATION_ID + keys.index([ name, key ])
  end

  def quote(text) = "'#{text.gsub("'", "''")}'"

  def reset
    now = Time.now.utc
    resumes = USERS.keys.map { |name| resume_id(name) }
    sql = +"BEGIN;\n"
    sql << "DELETE FROM cv_generations WHERE user_id IN (#{ids.join(',')});\n"
    sql << "DELETE FROM work_experiences WHERE resume_id IN (#{resumes.join(',')});\n"
    sql << "DELETE FROM skills WHERE resume_id IN (#{resumes.join(',')});\n"
    sql << "DELETE FROM resumes WHERE user_id IN (#{ids.join(',')});\n"
    sql << "DELETE FROM users WHERE id IN (#{ids.join(',')}) OR email LIKE '%@#{DOMAIN}';\n"
    USERS.each do |name, (locale, count, resume, _, gens)|
      sql << "INSERT INTO users (id, email, name, encrypted_password, locale, job_based_generations_count, " \
             "created_at, updated_at) VALUES (#{id(name)}, '#{name}@#{DOMAIN}', 'CG4B #{name}', '#{PASSWORD}', " \
             "'#{locale}', #{count}, '#{CREATED}', '#{CREATED}');\n"
      if resume == :saved
        sql << "INSERT INTO resumes (id, user_id, title, complete_name, email, summary, professional_summary, " \
               "professional_summary_english, is_draft, created_at, updated_at) VALUES (#{resume_id(name)}, #{id(name)}, " \
               "'CG4B CV', 'CG4B #{name}', '#{name}@#{DOMAIN}', 'Senior engineer who leads teams and ships Rails products', " \
               "'Senior engineer', #{name == 'ats-ok' ? "'Senior engineer focused on Ruby and Rust'" : 'NULL'}, false, " \
               "'#{CREATED}', '#{CREATED}');\n"
      end
      gens.each do |key, (status, draft, metadata, data)|
        data = data.empty? ? data : data.merge("resume_id" => (resume == :saved ? resume_id(name).to_s : ""))
        sql << "INSERT INTO cv_generations (id, user_id, resume_id, job_description, ai_model, status, metadata, is_draft, " \
               "draft_data, created_at, updated_at) VALUES (#{generation_id(name, key)}, #{id(name)}, " \
               "#{resume == :saved ? resume_id(name) : 'NULL'}, #{quote("#{JOB_DESCRIPTION} (#{key})")}, 'gpt-4.1-mini', " \
               "'#{status}', #{metadata ? quote(JSON.generate(metadata)) : 'NULL'}, #{draft}, " \
               "#{quote(JSON.generate(data))}, '#{CREATED}', '#{CREATED}');\n"
      end
    end
    experience_id = FIRST_EXPERIENCE_ID
    skill_id = FIRST_SKILL_ID
    { "ats-ok" => [ "Ruby", "Rails" ], "ats-nil-skill" => [ "Leadership", nil ] }.each do |name, skills|
      rid = resume_id(name)
      sql << "INSERT INTO work_experiences (id, resume_id, company, job_title, english_description, created_at, updated_at) " \
             "VALUES (#{experience_id}, #{rid}, 'Acme', 'Engineer', 'Developed scalable APIs with Python, Docker and AWS; managed " \
             "agile delivery and improved performance', '#{CREATED}', '#{CREATED}');\n"
      skills.each do |skill|
        sql << "INSERT INTO skills (id, resume_id, name, category, created_at, updated_at) VALUES " \
               "(#{skill_id}, #{rid}, #{skill ? quote(skill) : 'NULL'}, 'Technical', '#{CREATED}', '#{CREATED}');\n"
        skill_id += 1
      end
      experience_id += 1
    end
    sql << "COMMIT;\n"
    AiWritesState.psql(AiWritesState.database, sql)

    cache = +"BEGIN;\n"
    keys = ids.map { |uid| "'\\x#{"production:rate-limit:api/translations:pdf:#{uid}".unpack1('H*')}'" }
    cache << "DELETE FROM solid_cache_entries WHERE key IN (#{keys.join(',')});\n"
    USERS.each do |name, (*, limited, _)|
      next unless limited

      key = "production:rate-limit:api/translations:pdf:#{id(name)}"
      # 3 hours, longer than a recording: the dump's ttl<=60 must not flip partway through.
      value = "\x00\x11".b + [ 1, now.to_f + 3 * 3600, -1 ].pack("CEl<") + Marshal.dump(limited)
      cache << "INSERT INTO solid_cache_entries (key, value, key_hash, byte_size, created_at) VALUES " \
               "('\\x#{key.unpack1('H*')}', '\\x#{value.unpack1('H*')}', #{AiWritesState.key_hash(key)}, " \
               "#{key.bytesize + value.bytesize + 140}, CURRENT_TIMESTAMP);\n"
    end
    cache << "COMMIT;\n"
    AiWritesState.psql(AiWritesState.cache_database, cache)

    AiWritesState.redis do |r|
      r.call("LRANGE", "queue:default", "0", "-1").each do |job|
        parsed = JSON.parse(job) rescue {}
        r.call("LREM", "queue:default", "0", job) if JOB_CLASSES.include?(parsed["class"]) && ids.include?(parsed.dig("args", 1))
      end
    end
  end

  def dump
    now = Time.now.utc.to_f
    db = AiWritesState.database
    out = [ "cvgen writes users:" ]
    AiWritesState.psql(db, <<~SQL).each_line { |l| out << "  #{l.chomp}" }
      SELECT email, job_based_generations_count, credit_balance, updated_at = created_at
      FROM users WHERE id IN (#{ids.join(',')}) ORDER BY id
    SQL
    out << "cvgen writes generations:"
    generations = {}
    AiWritesState.psql(db, <<~SQL).each_line do |line|
      SELECT g.id, u.email, g.resume_id - u.id, g.status, g.is_draft, replace(g.job_description, chr(10), '\\n'),
             replace(g.metadata::text, chr(10), '\\n'),
             regexp_replace(replace(g.draft_data::text, chr(10), '\\n'), '"saved_at":"[^"]*"', '"saved_at":"T"'),
             g.draft_data::text ~ '"saved_at":"\\d{4}-\\d\\d-\\d\\dT\\d\\d:\\d\\d:\\d\\dZ"',
             g.updated_at = g.created_at, g.updated_at > '2026-11-04'
      FROM cv_generations g JOIN users u ON u.id = g.user_id
      WHERE g.user_id IN (#{ids.join(',')}) ORDER BY g.id
    SQL
      gid, email, *rest = line.chomp.split("|", -1)
      generations[gid.to_i] = email
      out << "  #{[ gid.to_i - FIRST_GENERATION_ID, email, *rest ].join("|")}"
    end
    out << "cvgen writes resumes:"
    AiWritesState.psql(db, <<~SQL).each_line { |l| out << "  #{l.chomp}" }
      SELECT r.id - u.id, u.email, r.professional_summary, r.ats_score, r.ats_keywords::text,
             r.updated_at = r.created_at, r.updated_at > '2026-11-04'
      FROM resumes r JOIN users u ON u.id = r.user_id
      WHERE r.user_id IN (#{ids.join(',')}) ORDER BY r.id
    SQL
    out << "cvgen writes rate limits:"
    AiWritesState.psql(AiWritesState.cache_database, <<~SQL).each_line do |line|
      SELECT encode(key, 'hex'), encode(value, 'hex')
      FROM solid_cache_entries WHERE key LIKE 'production:rate-limit:api/translations:pdf:30000011%'::bytea ORDER BY key
    SQL
      key_hex, hex = line.chomp.split("|")
      key = [ key_hex ].pack("H*")
      value = [ hex ].pack("H*")
      uid = key.split(":").last.to_i
      next unless ids.include?(uid)

      _, expires_at = value.unpack("@2CE")
      out << "  #{USERS.keys[uid - FIRST_ID]} count=#{AiWritesState.marshal_integer(value.byteslice(15..))} " \
             "ttl<=60=#{expires_at - now <= 60}"
    end
    out << "cvgen writes jobs:"
    AiWritesState.redis do |r|
      r.call("LRANGE", "queue:default", "0", "-1").reverse_each do |raw|
        job = JSON.parse(raw)
        next unless JOB_CLASSES.include?(job["class"]) && ids.include?(job.dig("args", 1))

        text, user_id, resume, options = job["args"]
        email = generations[options["cv_generation_id"]]
        checks = {
          **AiWritesState.envelope(job),
          user: email && user_id == id(user_name(email)),
          text: text.to_json,
          resume: resume && resume - user_id,
          options: options.except("cv_generation_id").to_json,
          last: options.keys.last,
          **AiWritesState.timing(job)
        }
        out << "  #{checks.map { |k, v| "#{k}=#{v}" }.join(' ')}"
      end
    end
    puts out
  end

  # --- the requests (Rails runner: the session cookies need the app's key) ---

  def real_token(name) = Digest::SHA256.digest("rust-record-cg4b-#{name}")

  def signed_in(name)
    AiWritesState.session_cookie("session_id" => Digest::MD5.hexdigest("rust-record-cg4b-#{name}"),
                                 "warden.user.user.key" => [ [ id(name) ], PASSWORD[0, 29] ],
                                 "_csrf_token" => Base64.urlsafe_encode64(real_token(name), padding: false))
  end

  def token(name)
    raw = OpenSSL::HMAC.digest("SHA256", real_token(name), "!real_csrf_token")
    pad = SecureRandom.random_bytes(32)
    Base64.urlsafe_encode64(pad + pad.bytes.zip(raw.bytes).map { |a, b| (a ^ b).chr }.join, padding: false)
  end

  def inputs
    abort "run with rust/rails-server's SECRET_KEY_BASE" unless Rails.application.secret_key_base == "rust-record-not-a-secret"

    cases = []
    page = { "Accept" => "application/json", "Content-Type" => "application/x-www-form-urlencoded" }
    button = { "Accept" => "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
               "Content-Type" => "application/x-www-form-urlencoded" }
    add = lambda do |order, name, method, path, body, headers: page, csrf: :header, user: name|
      h = headers.merge("Cookie" => "#{signed_in(user)}; locale=#{USERS.fetch(user)[0]}")
      h["X-CSRF-Token"] = token(user) if csrf == :header
      body = body.merge("authenticity_token" => token(user)) if csrf == :form
      cases << { "name" => "write-#{order}-cvgen-#{name}", "method" => method, "path" => path, "headers" => h,
                 "body" => body.is_a?(String) ? body : URI.encode_www_form(body) }
    end
    member = ->(name, action = nil) { "/cv_generations/#{generation_id(name)}#{action && "/#{action}"}" }
    draft = lambda do |name, **fields|
      { job_description: "#{JOB_DESCRIPTION} – #{name}", resume_id: resume_id(name), complete_name: "سارة <أحمد> & Co",
        email: "sara@example.test", temperature: "0.35", max_tokens: "8000" }.merge(fields)
    end
    add.(90, "save-draft-json", "POST", member.("sd-json", "save_draft"), draft.("sd-json"), user: "sd-json")
    add.(90, "save-draft-html", "POST", member.("sd-html", "save_draft"), draft.("sd-html", temperature: ""),
         headers: button, csrf: :form, user: "sd-html")
    add.(90, "save-draft-processing", "POST", member.("sd-processing", "save_draft"), draft.("sd-processing"),
         user: "sd-processing")
    add.(90, "save-draft-short", "POST", member.("sd-short", "save_draft"), draft.("sd-short", job_description: "short"),
         user: "sd-short")
    add.(91, "resume-draft-json", "POST", member.("rd-json", "resume_draft"), {}, user: "rd-json")
    add.(91, "resume-draft-html", "POST", member.("rd-html", "resume_draft"), {}, headers: button, csrf: :form,
         user: "rd-html")
    add.(91, "resume-draft-limit", "POST", member.("rd-limit", "resume_draft"), {}, user: "rd-limit")
    add.(91, "resume-draft-not-draft", "POST", member.("rd-not-draft", "resume_draft"), {}, user: "rd-not-draft")
    add.(91, "resume-draft-running", "POST", member.("rd-running", "resume_draft"), {}, user: "rd-running")
    add.(91, "resume-draft-no-resume", "POST", member.("rd-no-resume", "resume_draft"), {}, headers: button,
         csrf: :form, user: "rd-no-resume")
    add.(92, "ats-ok", "POST", "/resumes/#{resume_id('ats-ok')}/optimize_ats", {}, headers: button, csrf: :form,
         user: "ats-ok")
    add.(92, "ats-nil-skill", "POST", "/resumes/#{resume_id('ats-nil-skill')}/optimize_ats", {}, headers: button,
         csrf: :form, user: "ats-nil-skill")
    get = lambda do |name, query|
      h = button.except("Content-Type").merge("Cookie" => "#{signed_in(name)}; locale=#{USERS.fetch(name)[0]}")
      cases << { "name" => "write-93-cvgen-#{name}", "method" => "GET", "path" => "/api/export_pdf?#{query}",
                 "headers" => h, "body" => "" }
    end
    get.("pdf-limited", "resume_id=#{resume_id('pdf-limited')}")
    get.("pdf-blank", "resume_id=")
    get.("pdf-other", "resume_id=#{resume_id('pdf-blank')}")
    add.(99, "delete-html", "POST", member.("del-html"), { _method: "delete" }, headers: button, csrf: :form,
         user: "del-html")
    add.(99, "delete-json", "DELETE", member.("del-json"), "", user: "del-json")
    add.(99, "delete-processing", "POST", member.("del-processing"), { _method: "delete" }, headers: button,
         csrf: :form, user: "del-processing")
    add.(99, "delete-other", "POST", member.("del-processing"), { _method: "delete" }, headers: button, csrf: :form,
         user: "del-other")
    cases
  end
end

case ARGV.first
when "reset" then CvgenWritesState.reset
when "dump" then CvgenWritesState.dump
when "--inputs"
  out = ARGV.fetch(1)
  File.write(out, CvgenWritesState.inputs.map { |c| JSON.generate(c) }.join("\n") + "\n")
  puts "#{out}: #{File.readlines(out).size} requests"
else abort "usage: ruby rust/fixtures/cvgen_writes.rb reset|dump, or --inputs FILE under rust/rails-server --runner"
end
