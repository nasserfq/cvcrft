# frozen_string_literal: true

# The recording state of the POSTs that start AI work (rust/README.md, AI requests): their users,
# résumés and rows, reset before every server start and printed after every request, so record and
# replay compare Rust's writes with Rails' (free counters, rows, rate-limit entries, queued jobs).
#
#   ruby rust/fixtures/ai_writes.rb reset                                   fixtures/db-reset.sh
#   ruby rust/fixtures/ai_writes.rb dump                                    fixtures/db-dump.sh
#   rust/rails-server --runner rust/fixtures/ai_writes.rb --inputs FILE     write the requests
#
# reset and dump are plain Ruby (psql for Postgres, a socket for Redis) and read DATABASE_URL,
# DATABASE_NAME (cvcraft_rust_record or a cvcraft_rust_record_<suffix> copy; anything else is
# refused), CACHE_DATABASE_NAME and REDIS_URL. They touch only the users under @ai4b.rust.test
# (ids 3_000_000_801..), their résumés, translations and CV generations, the cache's
# `production:rate-limit:api/translations:` and `production:rate-limit:cv_generations:` entries and
# `ai_circuit:open_until`, AiTranslationJob and CvGeneratorJob jobs of those users in the `default`
# queue, one coupon redemption, and the next id of cv_generations (a created generation's id is in
# the answer, so record and replay start the sequence at the same number).
# Each case writes as a user of its own: a rate-limit entry lives a minute, so two cases on one
# user would count differently when the recording and the replay run at different speeds.
require "base64"
require "digest"
require "json"
require "open3"
require "openssl"
require "securerandom"
require "socket"
require "time"
require "uri"

module AiWritesState
  DOMAIN = "ai4b.rust.test"
  # BCrypt of "rust-record" at cost 4 (seed.rb's); its first 29 characters are the salt.
  PASSWORD = "$2a$04$Mmb4uL7.3i.F9llQbC4uaO09QoCE7wwwnq8JYfrqkSUCWYTUShBN."
  FIRST_ID = 3_000_000_801
  # name => [locale, summary count, jobs count, completed summary rows, completed jobs rows, rate-limit count]
  USERS = {
    "summary-ok" => [ "ar", 1, 0, 0, 0, nil ],
    "summary-en" => [ "en", 0, 0, 0, 0, nil ],
    "summary-limit" => [ "ar", 5, 0, 0, 0, nil ],
    "summary-rows-limit" => [ "en", 1, 0, 5, 0, nil ],
    "summary-last" => [ "ar", 4, 0, 0, 0, nil ],
    "summary-blank" => [ "ar", 0, 0, 0, 0, nil ],
    "summary-form" => [ "ar", 2, 0, 0, 0, nil ],
    "summary-short" => [ "ar", 0, 0, 0, 0, nil ],
    "summary-other-resume" => [ "ar", 0, 0, 0, 0, nil ],
    "summary-analytics" => [ "ar", 0, 0, 0, 0, nil ],
    "summary-bad-token" => [ "ar", 0, 0, 0, 0, nil ],
    "summary-traced" => [ "ar", 0, 0, 0, 0, nil ],
    "summary-coupon" => [ "ar", 0, 0, 0, 0, nil ],
    "limited-fetch" => [ "ar", 0, 0, 0, 0, 20 ],
    "limited-json" => [ "en", 0, 0, 0, 0, 20 ],
    "limited-referer" => [ "ar", 0, 0, 0, 0, 20 ],
    "under-limit" => [ "ar", 0, 0, 0, 0, 19 ],
    "jobs-ok" => [ "ar", 0, 3, 0, 0, nil ],
    "jobs-en" => [ "en", 0, 0, 0, 0, nil ],
    "jobs-missing" => [ "ar", 0, 0, 0, 0, nil ],
    "jobs-empty" => [ "ar", 0, 0, 0, 0, nil ],
    "jobs-limit" => [ "ar", 0, 2, 0, 5, nil ],
    "jobs-not-objects" => [ "ar", 0, 0, 0, 0, nil ],
    "summary-long" => [ "en", 0, 0, 0, 0, nil ],
    "jobs-word" => [ "ar", 0, 0, 0, 0, nil ]
  }.freeze
  # The coupon config/coupons.yml lists first: a redemption makes the user Rails'.
  COUPON_USER = "summary-coupon"
  RESUME_TITLE = "AI4B CV"
  OTHER_RESUME_ID = 3_000_000_998

  # The CV generation users, after the translation ones:
  # name => [locale, job_based count, completed job rows, résumé (:saved, :draft, :none), rate-limit count,
  #          { generation => [status, metadata, with résumé] }]
  FAILED_METADATA = {
    "complete_name" => "سارة <أحمد>", "email" => "sara@example.test", "temperature" => 0.7, "max_tokens" => 10000,
    "ats_template" => "original_classic", "force_pdf_regeneration" => true, "source" => "job_description",
    "pdf_error" => "boom", "overage_key" => "retry:old"
  }.freeze
  REGEN_METADATA = {
    "complete_name" => "سارة <أحمد>", "temperature" => 0.7, "max_tokens" => 10000, "regenerating_at" => 1_700_000_000,
    "pdf_generated" => true, "source" => "job_description"
  }.freeze
  GEN_USERS = {
    "gen-create-ok" => [ "ar", 3, 0, :saved, nil, {} ],
    "gen-create-en" => [ "en", 0, 0, :saved, nil, {} ],
    "gen-create-clamp" => [ "ar", 0, 0, :saved, nil, {} ],
    "gen-create-no-resume" => [ "ar", 0, 0, :none, nil, {} ],
    "gen-create-draft" => [ "en", 0, 0, :draft, nil, {} ],
    "gen-create-cap" => [ "ar", 0, 0, :saved, nil, {} ],
    "gen-create-limit" => [ "ar", 20, 0, :saved, nil, {} ],
    "gen-create-rows-limit" => [ "en", 1, 20, :saved, nil, {} ],
    "gen-create-last" => [ "ar", 19, 0, :saved, nil, {} ],
    "gen-create-blank-resume" => [ "ar", 0, 0, :saved, nil, {} ],
    "gen-create-other-resume" => [ "ar", 0, 0, :saved, nil, {} ],
    "gen-create-short" => [ "en", 0, 0, :saved, nil, {} ],
    "gen-create-blank-jd" => [ "ar", 0, 0, :saved, nil, {} ],
    "gen-create-html" => [ "ar", 0, 0, :saved, nil, {} ],
    "gen-create-limited" => [ "ar", 0, 0, :saved, 5, {} ],
    "gen-create-odd-temperature" => [ "ar", 0, 0, :saved, nil, {} ],
    "gen-retry-ok" => [ "ar", 2, 0, :saved, nil, { "failed" => [ "failed", FAILED_METADATA, true ] } ],
    "gen-retry-en" => [ "en", 0, 0, :saved, nil, { "failed" => [ "failed", nil, true ] } ],
    "gen-retry-processing" => [ "ar", 0, 0, :saved, nil, { "running" => [ "processing", { "source" => "job_description" }, true ] } ],
    "gen-retry-limit" => [ "ar", 20, 0, :saved, nil, { "failed" => [ "failed", FAILED_METADATA, true ] } ],
    "gen-retry-no-resume" => [ "ar", 0, 0, :saved, nil, { "failed" => [ "failed", { "source" => "job_description" }, false ] } ],
    "gen-retry-other" => [ "ar", 0, 0, :saved, nil, {} ],
    "gen-retry-limited" => [ "ar", 0, 0, :saved, 5, { "failed" => [ "failed", FAILED_METADATA, true ] } ],
    "gen-cancel-ok" => [ "ar", 1, 0, :saved, nil, { "running" => [ "processing", { "source" => "job_description", "temperature" => 0.7 }, true ] } ],
    "gen-cancel-en" => [ "en", 1, 0, :saved, nil, { "running" => [ "processing", nil, true ] } ],
    "gen-cancel-done" => [ "ar", 0, 0, :saved, nil, { "done" => [ "completed", { "source" => "job_description" }, true ] } ],
    "gen-cancel-overage" => [ "ar", 0, 0, :saved, nil, { "running" => [ "processing", { "source" => "job_description", "overage_key" => "abc" }, true ] } ],
    "gen-cancel-bad-token" => [ "ar", 0, 0, :saved, nil, { "running" => [ "processing", nil, true ] } ],
    "gen-cancel-json" => [ "ar", 0, 0, :saved, nil, { "running" => [ "processing", nil, true ] } ],
    # Regenerate where no AI runs: no free use left (claimed and released), not completed, no
    # résumé, claimed by another regenerate (a claim far in the future stays fresh however slow the run).
    "gen-regen-blocked" => [ "ar", 20, 0, :saved, nil, { "done" => [ "completed", REGEN_METADATA, true ] } ],
    "gen-regen-blocked-en" => [ "en", 20, 0, :saved, nil, { "done" => [ "completed", nil, true ] } ],
    "gen-regen-processing" => [ "ar", 0, 0, :saved, nil, { "running" => [ "processing", { "source" => "job_description" }, true ] } ],
    "gen-regen-no-resume" => [ "en", 0, 0, :saved, nil, { "done" => [ "completed", { "source" => "job_description" }, false ] } ],
    "gen-regen-claimed" => [ "ar", 0, 0, :saved, nil,
                             { "done" => [ "completed", { "source" => "job_description", "regenerating_at" => 4_000_000_000 }, true ] } ],
    "gen-regen-limited" => [ "ar", 20, 0, :saved, 5, { "done" => [ "completed", nil, true ] } ],
    "gen-regen-json" => [ "ar", 20, 0, :saved, nil, { "done" => [ "completed", { "source" => "job_description" }, true ] } ],
    "gen-regen-odd-claim" => [ "ar", 20, 0, :saved, nil,
                               { "done" => [ "completed", { "source" => "job_description", "regenerating_at" => "1700000000" }, true ] } ],
    "gen-regen-other" => [ "ar", 0, 0, :saved, nil, {} ]
  }.freeze
  GEN_FIRST_ID = FIRST_ID + 50
  # The seeded generations' ids; the rows a create writes start after NEXT_GENERATION_ID.
  FIRST_GENERATION_ID = 3_000_020_001
  NEXT_GENERATION_ID = 3_000_030_000
  # The cap user's 150 completed rows and the rows-limit user's 20, under their own ids.
  BULK_GENERATION_ID = 3_000_025_001
  BULK_TEXT = "AI4B earlier generation"
  JOB_DESCRIPTION = "مهندس برمجيات أول <Rails> & Rust\nخبرة خمس سنوات"

  module_function

  def id(name)
    return GEN_FIRST_ID + GEN_USERS.keys.index(name) if GEN_USERS.key?(name)

    FIRST_ID + USERS.keys.index(name)
  end

  def user_name(email)
    email.delete_suffix("@#{DOMAIN}")
  end

  def generation_id(name, key)
    keys = GEN_USERS.flat_map { |user, (*, gens)| gens.keys.map { |k| [ user, k ] } }
    FIRST_GENERATION_ID + keys.index([ name, key ])
  end

  def resume_id(name)
    id(name) + 100
  end

  def ids
    (USERS.keys + GEN_USERS.keys).map { |name| id(name) }
  end

  def reset
    now = Time.now.utc
    created = "2026-11-03 10:20:30.123456"
    sql = +"BEGIN;\n"
    sql << "DELETE FROM ai_translations WHERE user_id IN (#{ids.join(',')});\n"
    sql << "DELETE FROM cv_generations WHERE user_id IN (#{ids.join(',')});\n"
    sql << "DELETE FROM resumes WHERE user_id IN (#{ids.join(',')});\n"
    sql << "DELETE FROM users WHERE id IN (#{ids.join(',')}) OR email LIKE '%@#{DOMAIN}';\n"
    USERS.each do |name, (locale, summary, jobs, summary_rows, jobs_rows, _)|
      sql << "INSERT INTO users (id, email, name, encrypted_password, locale, summary_translations_count, " \
             "jobs_translations_count, created_at, updated_at) VALUES (#{id(name)}, '#{name}@#{DOMAIN}', 'AI4B #{name}', " \
             "'#{PASSWORD}', '#{locale}', #{summary}, #{jobs}, '#{created}', '#{created}');\n"
      sql << "INSERT INTO resumes (id, user_id, title, complete_name, email, is_draft, created_at, updated_at) VALUES " \
             "(#{resume_id(name)}, #{id(name)}, '#{RESUME_TITLE}', 'AI4B #{name}', '#{name}@#{DOMAIN}', false, '#{created}', '#{created}');\n"
      { "professional_summary" => summary_rows, "job_descriptions" => jobs_rows }.each do |flag, count|
        count.times do |n|
          sql << "INSERT INTO ai_translations (user_id, arabic_text, english_text, ai_model, status, metadata, created_at, updated_at) " \
                 "VALUES (#{id(name)}, 'نص سابق #{n}', 'Earlier #{n}', 'gpt-4.1-mini', 'completed', " \
                 "'{\"#{flag}\": true, \"job_id\": \"#{format('%024x', id(name) * 10 + n)}\"}', '#{created}', '#{created}');\n"
        end
      end
    end
    GEN_USERS.each do |name, (locale, count, job_rows, resume, _, gens)|
      sql << "INSERT INTO users (id, email, name, encrypted_password, locale, job_based_generations_count, " \
             "created_at, updated_at) VALUES (#{id(name)}, '#{name}@#{DOMAIN}', 'AI4B #{name}', '#{PASSWORD}', " \
             "'#{locale}', #{count}, '#{created}', '#{created}');\n"
      unless resume == :none
        sql << "INSERT INTO resumes (id, user_id, title, complete_name, email, is_draft, created_at, updated_at) VALUES " \
               "(#{resume_id(name)}, #{id(name)}, '#{RESUME_TITLE}', 'AI4B #{name}', '#{name}@#{DOMAIN}', " \
               "#{resume == :draft}, '#{created}', '#{created}');\n"
      end
      gens.each do |key, (status, metadata, with_resume)|
        sql << "INSERT INTO cv_generations (id, user_id, resume_id, job_description, ai_model, status, metadata, " \
               "created_at, updated_at) VALUES (#{generation_id(name, key)}, #{id(name)}, " \
               "#{with_resume ? resume_id(name) : 'NULL'}, '#{JOB_DESCRIPTION} (#{key})', " \
               "'gpt-4.1-mini', '#{status}', #{metadata ? "'#{JSON.pretty_generate(metadata)}'" : 'NULL'}, " \
               "'#{created}', '#{created}');\n"
      end
    end
    { "gen-create-cap" => [ 150, "{}" ], "gen-create-rows-limit" => [ 20, '{"source": "job_description"}' ] }
      .each_with_index do |(name, (count, metadata)), n|
        sql << "INSERT INTO cv_generations (id, user_id, resume_id, job_description, ai_model, status, metadata, " \
               "created_at, updated_at) SELECT #{BULK_GENERATION_ID + n * 1000} + i, #{id(name)}, #{resume_id(name)}, " \
               "'#{BULK_TEXT}', 'gpt-4.1-mini', 'completed', '#{metadata}', '#{created}', '#{created}' " \
               "FROM generate_series(0, #{count - 1}) i;\n"
      end
    sql << "SELECT setval('cv_generations_id_seq', #{NEXT_GENERATION_ID});\n"
    # A résumé of another user (seed_ai.rb's English tester has none to lose).
    sql << "DELETE FROM resumes WHERE id = #{OTHER_RESUME_ID};\n"
    sql << "INSERT INTO resumes (id, user_id, title, is_draft, created_at, updated_at) VALUES " \
           "(#{OTHER_RESUME_ID}, #{id('summary-ok')}, 'Not yours', false, '#{created}', '#{created}');\n"
    sql << "COMMIT;\n"
    psql(database, sql)

    cache = +"BEGIN;\n"
    cache << "DELETE FROM solid_cache_entries WHERE key LIKE 'production:rate-limit:api/translations:%'::bytea " \
             "OR key LIKE 'production:rate-limit:cv_generations:%'::bytea " \
             "OR key = 'production:ai_circuit:open_until'::bytea;\n"
    limits = USERS.map { |name, (*, limited)| [ name, limited, "api/translations:translate" ] } +
             GEN_USERS.map { |name, (*, limited, _)| [ name, limited, "cv_generations:cv-generation" ] }
    limits.each do |name, limited, scope|
      next unless limited

      key = "production:rate-limit:#{scope}:#{id(name)}"
      # 3 hours, longer than a recording: the dump's ttl<=60 must not flip partway through.
      value = "\x00\x11".b + [ 1, now.to_f + 3 * 3600, -1 ].pack("CEl<") + Marshal.dump(limited)
      cache << "INSERT INTO solid_cache_entries (key, value, key_hash, byte_size, created_at) VALUES " \
               "('\\x#{key.unpack1('H*')}', '\\x#{value.unpack1('H*')}', #{key_hash(key)}, " \
               "#{key.bytesize + value.bytesize + 140}, CURRENT_TIMESTAMP);\n"
    end
    cache << "COMMIT;\n"
    psql(cache_database, cache)

    redis do |r|
      r.call("LRANGE", "queue:default", "0", "-1").each do |job|
        parsed = JSON.parse(job) rescue {}
        r.call("LREM", "queue:default", "0", job) if JOB_CLASSES.include?(parsed["class"]) && ids.include?(parsed.dig("args", 1))
      end
      coupon_codes.each { |code| r.call("SREM", "coupon:redemptions:#{code}", id(COUPON_USER).to_s) }
      r.call("SADD", "coupon:redemptions:#{coupon_codes.first}", id(COUPON_USER).to_s) if coupon_codes.any?
    end
  end

  JOB_CLASSES = %w[AiTranslationJob CvGeneratorJob].freeze

  # The keys of config/coupons.yml, as ConfigCoupon reads them (stripped, upper case).
  def coupon_codes
    File.read(File.expand_path("../../config/coupons.yml", __dir__))
        .scan(/^  ([0-9A-Za-z_-]+):\s*$/).flatten.map { |code| code.strip.upcase }
  end

  def dump
    now = Time.now.utc.to_f
    out = [ "ai writes users:" ]
    psql(database, <<~SQL).each_line { |l| out << "  #{l.chomp}" }
      SELECT email, summary_translations_count, jobs_translations_count, job_based_generations_count, credit_balance,
             updated_at = created_at
      FROM users WHERE id IN (#{ids.join(',')}) ORDER BY id
    SQL
    out << "ai writes translations:"
    rows = {}
    psql(database, <<~SQL).each_line do |line|
      SELECT t.id, u.email, t.resume_id - u.id, t.status, t.ai_model, replace(t.arabic_text, chr(10), '\\n'),
             replace(t.english_text, chr(10), '\\n'),
             t.created_at = t.updated_at, t.metadata - 'job_id', t.metadata->>'job_id', t.tokens_used IS NULL,
             t.translation_quality IS NULL
      FROM ai_translations t JOIN users u ON u.id = t.user_id
      WHERE t.user_id IN (#{ids.join(',')}) AND t.created_at > '2026-11-04' ORDER BY u.id, t.id
    SQL
      tid, email, resume, *rest, job_id, tokens, quality = line.chomp.split("|", -1)
      rows[tid.to_i] = [ email, job_id ]
      out << "  #{[ email, resume, *rest, job_id.match?(/\A\h{24}\z/), tokens, quality ].join("|")}"
    end
    out << "ai writes generations:"
    generations = {}
    psql(database, <<~SQL).each_line do |line|
      SELECT g.id, u.email, g.resume_id - u.id, g.status, g.ai_model, replace(g.job_description, chr(10), '\\n'),
             replace(g.metadata::text, chr(10), '\\n'), g.created_at = g.updated_at, g.updated_at > '2026-11-04', g.generated_content IS NULL,
             g.tokens_used IS NULL, g.is_draft, g.draft_data::text
      FROM cv_generations g JOIN users u ON u.id = g.user_id
      WHERE g.user_id IN (#{ids.join(',')}) AND g.job_description IS DISTINCT FROM '#{BULK_TEXT}' ORDER BY g.id
    SQL
      gid, email, *rest = line.chomp.split("|", -1)
      generations[gid.to_i] = email
      out << "  #{[ gid, email, *rest ].join("|")}"
    end
    # No "still live": an entry lives a minute, and the later cases run at other speeds in record and replay.
    out << "ai writes rate limits:"
    psql(cache_database, <<~SQL).each_line do |line|
      SELECT encode(key, 'hex'), encode(value, 'hex'), key_hash, byte_size
      FROM solid_cache_entries WHERE key LIKE 'production:rate-limit:api/translations:%'::bytea
         OR key LIKE 'production:rate-limit:cv_generations:%'::bytea
         OR key = 'production:ai_circuit:open_until'::bytea ORDER BY key
    SQL
      key_hex, hex, hash, size = line.chomp.split("|")
      key = [ key_hex ].pack("H*").force_encoding(Encoding::UTF_8)
      value = [ hex ].pack("H*")
      type, expires_at, version = value.unpack("@2CEl<")
      count = marshal_integer(value.byteslice(15..))
      ttl = expires_at - now
      out << "  #{key} count=#{count} type=#{type} version=#{version} " \
             "ttl<=60=#{ttl <= 60} hash_ok=#{hash.to_i == key_hash(key)} size_ok=#{size.to_i == key.bytesize + value.bytesize + 140}"
    end
    out << "ai writes jobs:"
    redis do |r|
      r.call("LRANGE", "queue:default", "0", "-1").reverse_each do |raw|
        job = JSON.parse(raw)
        next unless JOB_CLASSES.include?(job["class"]) && ids.include?(job.dig("args", 1))

        out << "  #{job['class'] == 'CvGeneratorJob' ? describe_generation(job, generations) : describe(job, rows)}"
      end
    end
    puts out
  end

  # A job as Rails' worker reads it, minus what is random (ids, times, trace ids), with checks on
  # those against the row it names.
  def describe(job, rows)
    text, user_id, resume, options = job["args"]
    email, job_id = rows[options["translation_id"]]
    checks = {
      **envelope(job),
      user: email && user_id == id(user_name(email)),
      text: text.to_json,
      resume: resume && resume - user_id,
      options: options.keys.join(","),
      values: json_text(options.except("job_id", "translation_id")),
      job_id: options["job_id"] == job_id,
      **timing(job)
    }
    checks.map { |k, v| "#{k}=#{v}" }.join(" ")
  end

  # A CvGeneratorJob: its options in order, the generation it names one of the user's.
  def describe_generation(job, generations)
    text, user_id, resume, options = job["args"]
    email = generations[options["cv_generation_id"]]
    checks = {
      **envelope(job),
      user: email && user_id == id(user_name(email)),
      text: text.to_json,
      resume: resume && resume - user_id,
      options: json_text(options.except("cv_generation_id")),
      last: options.keys.last,
      **timing(job)
    }
    checks.map { |k, v| "#{k}=#{v}" }.join(" ")
  end

  # JSON with floats written out in full (0.00001, not 1.0e-05), as json 2.10 and later write
  # them: the recording's form, whichever json gem the plain Ruby running this loads.
  def json_text(value)
    case value
    when Hash then "{" + value.map { |k, v| "#{k.to_s.to_json}:#{json_text(v)}" }.join(",") + "}"
    when Array then "[" + value.map { |v| json_text(v) }.join(",") + "]"
    when Float
      text = value.to_s
      text.include?("e") ? format("%.20f", value).sub(/0+\z/, "").sub(/\.\z/, ".0") : text
    else value.to_json
    end
  end

  def envelope(job)
    { keys: job.keys.join(","), fixed: [ job["retry"], job["queue"], job["backtrace"], job["class"] ].to_json }
  end

  def timing(job)
    tph = job["trace_propagation_headers"] || {}
    trace, span = tph["sentry-trace"].to_s.split("-")
    sample = trace && Random.new(trace[0, 16].to_i(16)).rand(1.0).then { |r| (r * 1_000_000.0).floor / 1_000_000.0 }
                                                                  .then { |r| format("%.6f", (r * 1_000_000.0).floor / 1_000_000.0) }
    baggage = "sentry-trace_id=#{trace},sentry-sample_rand=#{sample},sentry-environment=production"
    {
      jid: job["jid"].to_s.match?(/\A\h{24}\z/),
      times: job["created_at"].is_a?(Integer) && job["enqueued_at"].is_a?(Integer) &&
             (job["enqueued_at"] - job["created_at"]).between?(0, 1000),
      trace: tph.keys.join(",") + ":" + (trace.to_s.match?(/\A\h{32}\z/) && span.to_s.match?(/\A\h{16}\z/) &&
                                         tph["baggage"] == baggage).to_s
    }
  end

  # The rate-limit count Rails.cache stores: a Marshal fixnum, read by hand.
  def marshal_integer(bytes)
    abort "rate limit: not a Marshal fixnum: #{bytes.unpack1('H*')}" unless bytes.start_with?("\x04\bi".b)
    c = bytes.getbyte(3)
    c -= 256 if c > 127
    return 0 if c.zero?
    return c - 5 if c > 4
    return c + 5 if c < -4

    n = bytes.byteslice(4, c.abs).bytes.each_with_index.sum { |b, i| b << (8 * i) }
    c.positive? ? n : n - (1 << (8 * c.abs))
  end

  def key_hash(key)
    Digest::SHA256.digest(key).unpack1("q>")
  end

  def database
    name = ENV.fetch("DATABASE_NAME", "cvcraft_rust_record")
    abort "#{name}: only the recording's database (cvcraft_rust_record or cvcraft_rust_record_*)" unless name.match?(/\Acvcraft_rust_record(_\w+)?\z/)
    name
  end

  def cache_database
    database
    ENV.fetch("CACHE_DATABASE_NAME", "cvcraft_production_cache")
  end

  def psql(name, sql)
    url = URI(ENV.fetch("DATABASE_URL"))
    url.path = "/#{name}"
    out, err, status = Open3.capture3("psql", "-X", "-q", "-A", "-t", "-v", "ON_ERROR_STOP=1", url.to_s, stdin_data: sql)
    abort "psql #{name}: #{err}" unless status.success?
    out.force_encoding(Encoding::UTF_8)
  end

  # A minimal RESP client: one command at a time.
  class Redis
    def initialize(url)
      uri = URI(url)
      @socket = TCPSocket.new(uri.host || "localhost", uri.port || 6379)
      db = uri.path.to_s.delete_prefix("/")
      call("SELECT", db) unless db.empty? || db == "0"
    end

    def call(*args)
      @socket.write("*#{args.size}\r\n" + args.map { |a| "$#{a.to_s.bytesize}\r\n#{a}\r\n" }.join)
      read
    end

    def close = @socket.close

    private

    def read
      line = @socket.gets("\r\n").chomp("\r\n")
      case line[0]
      when "+" then line[1..]
      when ":" then line[1..].to_i
      when "-" then raise line
      when "$" then (n = line[1..].to_i).negative? ? nil : @socket.read(n + 2).chomp("\r\n")
      when "*" then Array.new(line[1..].to_i) { read }
      else raise "Redis: #{line.inspect}"
      end
    end
  end

  def redis
    r = Redis.new(ENV.fetch("REDIS_URL", "redis://localhost:6379/0"))
    yield r
  ensure
    r&.close
  end

  # --- the requests (Rails runner: the session cookies need the app's key) ---

  def session_cookie(data)
    env = Rack::MockRequest.env_for("https://example.test/")
    jar = ActionDispatch::Request.new(Rails.application.env_config.merge(env)).cookie_jar
    jar.encrypted["_cvcraft_session"] = { value: data }
    "_cvcraft_session=#{Rack::Utils.escape(jar["_cvcraft_session"])}"
  end

  def real_token(name)
    Digest::SHA256.digest("rust-record-ai4b-#{name}")
  end

  def signed_in(name)
    session_cookie("session_id" => Digest::MD5.hexdigest("rust-record-ai4b-#{name}"),
                   "warden.user.user.key" => [ [ id(name) ], PASSWORD[0, 29] ],
                   "_csrf_token" => Base64.urlsafe_encode64(real_token(name), padding: false))
  end

  # The global token, masked as csrf_meta_tags prints it (what the builder sends as X-CSRF-Token).
  def token(name)
    raw = OpenSSL::HMAC.digest("SHA256", real_token(name), "!real_csrf_token")
    pad = SecureRandom.random_bytes(32)
    Base64.urlsafe_encode64(pad + pad.bytes.zip(raw.bytes).map { |a, b| (a ^ b).chr }.join, padding: false)
  end

  def inputs
    abort "run with rust/rails-server's SECRET_KEY_BASE" unless Rails.application.secret_key_base == "rust-record-not-a-secret"

    cases = []
    summary = "/api/translate_professional_summary"
    jobs = "/api/translate_job_descriptions"
    fetch = { "Accept" => "*/*" } # the builder's bare fetch()
    json = { "Accept" => "application/json" }
    add = lambda do |case_name, user, path, body, accept: fetch, cookie: nil, headers: {}, csrf: true, type: "application/json"|
      h = accept.merge("Content-Type" => type)
      h["X-CSRF-Token"] = token(user) if csrf
      h["Cookie"] = cookie || "#{signed_in(user)}; locale=#{USERS.fetch(user)[0]}"
      h.merge!(headers)
      cases << { "name" => "ai-write-#{case_name}", "method" => "POST", "path" => path, "headers" => h,
                 "body" => body.is_a?(String) ? body : JSON.generate(body) }
    end
    text = "مطور برمجيات بخبرة عشر سنوات في <Ruby> & Rust"
    add.("summary-ok", "summary-ok", summary, { arabic_text: text, resume_id: resume_id("summary-ok") })
    add.("summary-en", "summary-en", summary, { arabic_text: "مهندس بيانات" }, accept: json)
    add.("summary-limit", "summary-limit", summary, { arabic_text: text, resume_id: resume_id("summary-limit") })
    add.("summary-rows-limit", "summary-rows-limit", summary, { arabic_text: text }, accept: json)
    add.("summary-last", "summary-last", summary, { arabic_text: text, resume_id: resume_id("summary-last").to_s })
    add.("summary-blank", "summary-blank", summary, { arabic_text: " \n", resume_id: "" })
    add.("summary-form", "summary-form", summary,
         URI.encode_www_form(arabic_text: "نص من نموذج", resume_id: resume_id("summary-form")),
         type: "application/x-www-form-urlencoded")
    add.("summary-short", "summary-short", summary, { arabic_text: "قصير" })
    add.("summary-other-resume", "summary-other-resume", summary, { arabic_text: text, resume_id: OTHER_RESUME_ID })
    add.("summary-analytics", "summary-analytics", summary, { arabic_text: text },
         cookie: "#{signed_in('summary-analytics')}; locale=ar; analytics_consent=granted")
    add.("summary-bad-token", "summary-bad-token", summary, { arabic_text: text }, csrf: false,
         headers: { "X-CSRF-Token" => token("summary-ok") })
    add.("summary-traced", "summary-traced", summary, { arabic_text: text },
         headers: { "Sentry-Trace" => "0123456789abcdef0123456789abcdef-0123456789abcdef-1" })
    add.("summary-coupon", "summary-coupon", summary, { arabic_text: text })
    add.("summary-signed-out", "summary-ok", summary, { arabic_text: text }, cookie: "locale=ar", csrf: false)
    add.("limited-fetch", "limited-fetch", summary, { arabic_text: text })
    add.("limited-json", "limited-json", jobs, { job_descriptions: [] }, accept: json)
    add.("limited-referer", "limited-referer", summary, { arabic_text: text },
         headers: { "Referer" => "https://elsewhere.example/resumes" })
    add.("under-limit", "under-limit", summary, { arabic_text: text })
    add.("jobs-ok", "jobs-ok", jobs, {
      resume_id: resume_id("jobs-ok"),
      job_descriptions: [
        { index: 0, job_title: "مهندس <أول>", company: "Acme & Co", responsibilities: [ "قاد الفريق", " ", "أطلق المنتج" ] },
        { index: 1, job_title: "متدرب", company: "Beta", responsibilities: [] },
        { index: 2, job_title: "مطور", responsibilities: [ "كتب الشيفرة" ] }
      ]
    })
    add.("jobs-en", "jobs-en", jobs, { job_descriptions: [ { index: "0", company: "Gamma", responsibilities: [ "Built the data platform" ] } ] },
         accept: json)
    add.("jobs-missing", "jobs-missing", jobs, { resume_id: resume_id("jobs-missing") })
    add.("jobs-empty", "jobs-empty", jobs, { job_descriptions: [ { index: 0, responsibilities: [ "", " " ] } ] })
    add.("jobs-limit", "jobs-limit", jobs, { job_descriptions: [ { index: 0, responsibilities: [ "قاد الفريق" ] } ] })
    add.("jobs-not-objects", "jobs-not-objects", jobs, { job_descriptions: [ "قاد الفريق" ] })
    add.("summary-long", "summary-long", summary, { arabic_text: "ن" * 5001 }, accept: json)
    add.("jobs-word", "jobs-word", jobs, { job_descriptions: [ "responsibilities" ] })
    cases + generation_inputs
  end

  def locale(name)
    (USERS[name] || GEN_USERS.fetch(name))[0]
  end

  # The CV generation writes: create as the new page posts it, retry and cancel as their buttons do.
  def generation_inputs
    cases = []
    page = { "Accept" => "application/json", "Content-Type" => "application/x-www-form-urlencoded" }
    button = { "Accept" => "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
               "Content-Type" => "application/x-www-form-urlencoded" }
    add = lambda do |name, path, body, headers: page, csrf: :header, cookie: nil, extra: {}|
      user = name
      h = headers.merge("Cookie" => cookie || "#{signed_in(user)}; locale=#{locale(user)}")
      h["X-CSRF-Token"] = token(user) if csrf == :header
      body = body.merge("authenticity_token" => token(user)) if csrf == :form
      cases << { "name" => "ai-write-#{name}", "method" => "POST", "path" => path, "headers" => h.merge(extra),
                 "body" => body.is_a?(String) ? body : URI.encode_www_form(body) }
    end
    form = lambda do |name, **fields|
      { "cv_generation[job_description]" => "#{JOB_DESCRIPTION} – #{name}", "cv_generation[resume_id]" => resume_id(name),
        "cv_generation[ats_template]" => "original_classic", "cv_generation[temperature]" => "0.7",
        "cv_generation[max_tokens]" => "15000", "cv_generation[complete_name]" => "", "cv_generation[email]" => "" }
        .merge(fields.transform_keys { |k| "cv_generation[#{k}]" })
    end
    template = AtsStylePresets::AtsStyleCatalog.styles[1].key
    add.("gen-create-ok", "/cv_generations",
         form.("gen-create-ok", ats_template: template, temperature: "0.35", max_tokens: "8000",
                                complete_name: "سارة <أحمد> & Co", email: "sara@example.test"))
    add.("gen-create-en", "/cv_generations",
         JSON.generate(cv_generation: { job_description: "  Senior data engineer, five years of Spark  \n",
                                        resume_id: resume_id("gen-create-en") }),
         headers: page.merge("Content-Type" => "application/json"), csrf: nil)
    add.("gen-create-clamp", "/cv_generations",
         form.("gen-create-clamp", temperature: "2", max_tokens: "50", ats_template: "nope"))
    add.("gen-create-no-resume", "/cv_generations", form.("gen-create-no-resume"))
    add.("gen-create-draft", "/cv_generations", form.("gen-create-draft"))
    add.("gen-create-cap", "/cv_generations", form.("gen-create-cap"))
    add.("gen-create-limit", "/cv_generations", form.("gen-create-limit"))
    add.("gen-create-rows-limit", "/cv_generations", form.("gen-create-rows-limit"))
    add.("gen-create-last", "/cv_generations", form.("gen-create-last", temperature: "", max_tokens: ""))
    add.("gen-create-blank-resume", "/cv_generations", form.("gen-create-blank-resume", resume_id: ""))
    add.("gen-create-other-resume", "/cv_generations", form.("gen-create-other-resume", resume_id: OTHER_RESUME_ID))
    add.("gen-create-short", "/cv_generations", form.("gen-create-short", job_description: " short "))
    add.("gen-create-blank-jd", "/cv_generations", form.("gen-create-blank-jd", job_description: " \n "))
    add.("gen-create-html", "/cv_generations", form.("gen-create-html"), headers: button)
    add.("gen-create-limited", "/cv_generations", form.("gen-create-limited"))
    add.("gen-create-odd-temperature", "/cv_generations", form.("gen-create-odd-temperature", temperature: "1e-5"))
    retry_path = ->(name, key = "failed") { "/cv_generations/#{generation_id(name, key)}/retry" }
    cancel_path = ->(name, key = "running") { "/cv_generations/#{generation_id(name, key)}/cancel" }
    add.("gen-retry-ok", retry_path.("gen-retry-ok"), {}, headers: button, csrf: :form)
    add.("gen-retry-en", retry_path.("gen-retry-en"), {}, headers: button)
    add.("gen-retry-processing", retry_path.("gen-retry-processing", "running"), {}, headers: button, csrf: :form)
    add.("gen-retry-limit", retry_path.("gen-retry-limit"), {}, headers: button, csrf: :form)
    add.("gen-retry-no-resume", retry_path.("gen-retry-no-resume"), {}, headers: button, csrf: :form)
    add.("gen-retry-other", retry_path.("gen-retry-ok"), {}, headers: button, csrf: :form,
         cookie: "#{signed_in('gen-retry-other')}; locale=ar")
    add.("gen-retry-limited", retry_path.("gen-retry-limited"), {}, headers: button, csrf: :form)
    add.("gen-cancel-ok", cancel_path.("gen-cancel-ok"), {}, headers: button, csrf: :form)
    add.("gen-cancel-en", cancel_path.("gen-cancel-en"), {}, headers: button)
    add.("gen-cancel-done", cancel_path.("gen-cancel-done", "done"), {}, headers: button, csrf: :form)
    add.("gen-cancel-overage", cancel_path.("gen-cancel-overage"), {}, headers: button, csrf: :form)
    add.("gen-cancel-bad-token", cancel_path.("gen-cancel-bad-token"), {}, headers: button, csrf: nil,
         extra: { "X-CSRF-Token" => token("gen-cancel-ok") })
    add.("gen-cancel-json", cancel_path.("gen-cancel-json"), {}, headers: page)
    regen_path = ->(name, key = "done") { "/cv_generations/#{generation_id(name, key)}/regenerate" }
    add.("gen-regen-blocked", regen_path.("gen-regen-blocked"), {}, headers: button, csrf: :form)
    add.("gen-regen-blocked-en", regen_path.("gen-regen-blocked-en"), {}, headers: button, csrf: :form)
    add.("gen-regen-processing", regen_path.("gen-regen-processing", "running"), {}, headers: button, csrf: :form)
    add.("gen-regen-no-resume", regen_path.("gen-regen-no-resume"), {}, headers: button, csrf: :form)
    add.("gen-regen-claimed", regen_path.("gen-regen-claimed"), {}, headers: button, csrf: :form)
    add.("gen-regen-limited", regen_path.("gen-regen-limited"), {}, headers: button, csrf: :form)
    add.("gen-regen-json", regen_path.("gen-regen-json"), {}, headers: page)
    add.("gen-regen-odd-claim", regen_path.("gen-regen-odd-claim"), {}, headers: button, csrf: :form)
    add.("gen-regen-other", regen_path.("gen-regen-blocked"), {}, headers: button, csrf: :form,
         cookie: "#{signed_in('gen-regen-other')}; locale=ar")
    cases
  end
end

# upload_writes.rb loads this file for its helpers only.
unless defined?(AI_WRITES_HELPERS_ONLY)
  case ARGV.first
  when "reset" then AiWritesState.reset
  when "dump" then AiWritesState.dump
  when "--inputs"
    out = ARGV.fetch(1)
    File.write(out, AiWritesState.inputs.map { |c| JSON.generate(c) }.join("\n") + "\n")
    puts "#{out}: #{File.readlines(out).size} requests"
  else abort "usage: ruby rust/fixtures/ai_writes.rb reset|dump, or --inputs FILE under rust/rails-server --runner"
  end
end
