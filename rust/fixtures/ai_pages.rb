# frozen_string_literal: true

# The recording state of the CV analysis pages, the job-tailored CV pages and their writes, the
# résumé list page, optimize_ats and /api/export_pdf (rust/README.md, AI pages): their users,
# résumés, generations and analyses, reset before every server start and printed after every
# request, so record and replay compare Rust's pages with Rails' (the writes, optimize_ats and
# export_pdf stay with Rails: their cases check that the front door leaves them alone).
#
#   ruby rust/fixtures/ai_pages.rb reset                                   fixtures/db-reset.sh
#   ruby rust/fixtures/ai_pages.rb dump                                    fixtures/db-dump.sh
#   rust/rails-server --runner rust/fixtures/ai_pages.rb --inputs FILE     write the requests
#
# reset and dump are plain Ruby (psql) and read DATABASE_URL and DATABASE_NAME (cvcraft_rust_record
# or a cvcraft_rust_record_<suffix> copy; anything else is refused). They touch only the users under
# @aip5.rust.test (ids 3_000_001_301..), their résumés, generations, analyses, rate limits and jobs.
# Every write case has a user of its own, so the cases never share a row.
require "base64"
require "digest"
require "json"
require "open3"
require "openssl"
require "securerandom"
require "socket"
require "uri"

module AiPagesState
  DOMAIN = "aip5.rust.test"
  # BCrypt of "rust-record" at cost 4 (seed.rb's); its first 29 characters are the salt.
  PASSWORD = "$2a$04$Mmb4uL7.3i.F9llQbC4uaO09QoCE7wwwnq8JYfrqkSUCWYTUShBN."
  FIRST_ID = 3_000_001_301
  # Sections get ids of their own, not the sequences': cross-check reseeds with seed.rb, which sets
  # those sequences back below rows these resets leave, so a later insert would collide.
  SECTION_IDS = { experience: 3_000_093_001, skill: 3_000_094_001, education: 3_000_095_001 }.freeze
  T0 = "2026-11-05 09:10:11.123456"

  def self.stamp(minutes) = (Time.utc(2026, 11, 5, 9, 10, 11.123456r) + (minutes * 60)).strftime("%Y-%m-%d %H:%M:%S.%6N")

  RESULTS = {
    "overall_score" => 78,
    "section_scores" => { "experience" => 80, "skills" => 70, "education" => 90 },
    "strengths" => [ "Clear <structure> & layout", "خبرة قوية" ],
    "improvements" => [ "Add metrics" ],
    "ats_tips" => [ "Use standard headings" ],
    "detailed_feedback" => { "summary" => "Good \"overall\"\nnext line" }
  }.freeze
  PDF = Base64.strict_encode64("%PDF-1.4\n% rust ai pages\n")
  # A finished generation's metadata as the job writes it (the json column's text as stored).
  DONE_META = {
    "complete_name" => "Sara <Dev>", "email" => "sara@example.test", "temperature" => 0.7, "max_tokens" => 10_000,
    "ats_template" => "harvard_classic", "source" => "job_description", "pdf_generated" => true,
    "pdf_filename" => "sara_dev_tailored_cv.pdf", "pdf_size" => 123_456, "pdf_data" => PDF, "pdf_version" => 3,
    "generated_data" => { "professional_summary" => "Summary" }
  }.freeze
  OPTIONS = { "complete_name" => "Sara", "email" => "sara@example.test", "temperature" => 0.7, "max_tokens" => 10_000,
              "ats_template" => "harvard_classic", "source" => "job_description" }.freeze
  JOB = "Senior Rails engineer to lead <our> platform team & mentor developers"
  DRAFT = { "job_description" => "Backend developer with Postgres experience", "resume_id" => "RESUME",
            "complete_name" => "Sara", "email" => "sara@example.test", "temperature" => "0.5", "max_tokens" => "8000",
            "saved_at" => "2026-11-05T09:20:11Z" }.freeze

  # name => { locale:, counters (job_based_generations_count), resumes: [[key, draft, attrs]],
  #           generations: [[key, status, attrs]], analyses: [[key, status, attrs]] }
  USERS = {
    # The pages' users: everything they show, in Arabic and English, and the edge rows.
    "pg-ar" => {
      locale: "ar",
      resumes: [
        [ "done", false, { complete_name: "سارة <أحمد>", email: "sara@example.test", professional_summary: "مهندسة برمجيات & بيانات",
                           professional_summary_english: "Software engineer with ten years building Rails platforms" } ],
        [ "linkedin", false, { complete_name: "Sara LinkedIn", email: "li@example.test", source: "linkedin" } ],
        [ "draft", true, { complete_name: "Draft Sara", email: "draft@example.test", professional_summary: "ملخص",
                           draft_data: { "current_step" => 2, "saved_at" => "2026-11-05T10:00:00.000Z" } } ],
        [ "starter", true, { complete_name: nil, email: nil } ]
      ],
      generations: [
        [ "done", "completed", { resume: "done", tokens_used: 12_345, generated_content: "A tailored <summary>\n\"two\"", meta: DONE_META } ],
        [ "running", "processing", { resume: "done", meta: OPTIONS } ],
        [ "failed", "failed", { resume: "done", tokens_used: 0, meta: OPTIONS.merge("error" => "timed out") } ],
        [ "draft", "draft", { resume: "done", is_draft: true, draft: DRAFT } ],
        [ "cancelled", "cancelled", { resume: "done", meta: OPTIONS } ],
        [ "builder", "completed", { resume: "done", ai_model: "cv_builder", meta: {} } ],
        [ "pdf-error", "completed", { resume: nil, generated_content: "Summary", meta: { "pdf_error" => "Prawn <failed>", "pdf_generated" => false } } ],
        [ "long", "completed", { resume: "done", job_description: ("Long description " * 20).strip, generated_content: ("Generated text " * 30).strip,
                                 meta: { "pdf_generated" => true, "pdf_size" => 999, "pdf_filename" => "cv.pdf" } } ]
      ],
      analyses: [
        [ "done", "completed", { language: "ar", results: RESULTS, target_job: "مهندس <برمجيات>", target_industry: "Tech & IT" } ],
        [ "done-en", "completed", { language: "en", results: RESULTS, original_filename: nil } ],
        [ "running", "processing", { language: "en", progress: 40 } ],
        [ "pending", "pending", { language: "ar", progress: 0 } ],
        [ "failed", "failed", { language: "ar", progress: 3, error_message: "تعذر <التحليل>" } ],
        [ "failed-blank", "failed", { language: "en", progress: 3, error_message: "" } ],
        [ "float", "completed", { language: "ar", results: RESULTS.merge("overall_score" => 7.5) } ]
      ]
    },
    "pg-en" => {
      locale: "en",
      resumes: [ [ "done", false, { complete_name: "Sam", email: "sam@example.test", professional_summary: "Engineer" } ] ],
      generations: [ [ "done", "completed", { resume: "done", tokens_used: 999, generated_content: "Summary", meta: DONE_META } ] ],
      analyses: [ [ "done", "completed", { language: "en", results: RESULTS } ] ]
    },
    # No résumé: the generator's pages send the user to the builder; an empty list.
    "pg-none" => { locale: "ar" },
    # Only drafts: the same for the generator; the list shows them.
    "pg-drafts" => { locale: "en", resumes: [ [ "draft", true, { complete_name: "D", email: "d@example.test" } ] ] },
    # Two drafts the list's deduplicator would delete: Rails answers.
    "pg-dups" => { locale: "ar", resumes: [ [ "done", false, { complete_name: "Dup", email: "dup@example.test" } ],
                                            [ "a", true, { complete_name: nil, email: "same@example.test" } ],
                                            [ "b", true, { complete_name: nil, email: "same@example.test" } ] ] },

    # The writes: one user each.
    "w-destroy" => { locale: "ar", resumes: [ [ "done", false, {} ] ], generations: [ [ "g", "completed", { resume: "done", meta: DONE_META } ] ] },
    "w-destroy-json" => { locale: "en", resumes: [ [ "done", false, {} ] ], generations: [ [ "g", "failed", { resume: "done", meta: OPTIONS } ] ] },
    "w-destroy-running" => { locale: "ar", resumes: [ [ "done", false, {} ] ], generations: [ [ "g", "processing", { resume: "done", meta: OPTIONS } ] ] },
    "w-destroy-overage" => { locale: "ar", resumes: [ [ "done", false, {} ] ],
                             generations: [ [ "g", "processing", { resume: "done", meta: OPTIONS.merge("overage_key" => "k1") } ] ] },
    "w-destroy-other" => { locale: "ar" },
    "w-save-draft" => { locale: "ar", resumes: [ [ "done", false, {} ] ], generations: [ [ "g", "failed", { resume: "done", meta: OPTIONS } ] ] },
    "w-save-draft-html" => { locale: "en", resumes: [ [ "done", false, {} ] ], generations: [ [ "g", "cancelled", { resume: "done", meta: OPTIONS } ] ] },
    "w-save-draft-completed" => { locale: "ar", resumes: [ [ "done", false, {} ] ], generations: [ [ "g", "completed", { resume: "done", meta: DONE_META } ] ] },
    "w-resume-draft" => { locale: "ar", resumes: [ [ "done", false, {} ] ], generations: [ [ "g", "draft", { resume: "done", is_draft: true, draft: DRAFT } ] ] },
    "w-resume-draft-json" => { locale: "en", resumes: [ [ "done", false, {} ] ],
                               generations: [ [ "g", "draft", { resume: "done", is_draft: true, draft: DRAFT.merge("temperature" => "", "max_tokens" => nil) } ] ] },
    "w-resume-draft-no-resume" => { locale: "ar", generations: [ [ "g", "draft", { resume: nil, is_draft: true, draft: DRAFT } ] ] },
    "w-resume-draft-limit" => { locale: "ar", counters: 5, resumes: [ [ "done", false, {} ] ],
                                generations: [ [ "g", "draft", { resume: "done", is_draft: true, draft: DRAFT } ] ] },
    "w-resume-draft-limit-json" => { locale: "en", counters: 5, resumes: [ [ "done", false, {} ] ],
                                     generations: [ [ "g", "draft", { resume: "done", is_draft: true, draft: DRAFT } ] ] },
    "w-resume-draft-done" => { locale: "ar", resumes: [ [ "done", false, {} ] ], generations: [ [ "g", "completed", { resume: "done", meta: DONE_META } ] ] },
    "w-resume-draft-running" => { locale: "en", resumes: [ [ "done", false, {} ] ], generations: [ [ "g", "processing", { resume: "done", meta: OPTIONS } ] ] },
    "w-resume-draft-short" => { locale: "ar", resumes: [ [ "done", false, {} ] ],
                                generations: [ [ "g", "draft", { resume: "done", is_draft: true, job_description: "short", draft: DRAFT.merge("job_description" => "tiny") } ] ] },
    "w-regenerate-free" => { locale: "ar", resumes: [ [ "done", false, {} ] ], generations: [ [ "g", "completed", { resume: "done", meta: DONE_META } ] ] },
    "w-optimize" => { locale: "ar", resumes: [ [ "done", false, { summary: "Developed and managed teams; 5 projects shipped." } ] ] },
    "w-optimize-blank" => { locale: "en", resumes: [ [ "done", false, { summary: nil } ] ] },
    "w-optimize-other" => { locale: "ar" },
    "w-export-no-id" => { locale: "ar" },
    "w-export-other" => { locale: "en" },
    "w-edit-update" => { locale: "ar", resumes: [ [ "done", false, {} ] ], generations: [ [ "g", "completed", { resume: "done", meta: DONE_META } ] ] }
  }.freeze

  module_function

  def id(name) = FIRST_ID + USERS.keys.index(name)
  def ids = USERS.keys.map { |name| id(name) }
  def email(name) = "#{name}@#{DOMAIN}"

  # Rows get ids from their place: résumés 3_000_06x_xxx, generations 3_000_07x_xxx, analyses 3_000_08x_xxx.
  def row_id(base, name, kind, key)
    rows = USERS.flat_map { |user, spec| (spec[kind] || []).map { |row| [ user, row[0] ] } }
    base + rows.index([ name, key ])
  end

  def resume_id(name, key = "done") = row_id(3_000_060_001, name, :resumes, key)
  def generation_id(name, key = "g") = row_id(3_000_070_001, name, :generations, key)
  def analysis_id(name, key) = row_id(3_000_080_001, name, :analyses, key)

  def q(value)
    case value
    when nil then "NULL"
    when true, false then value.to_s
    when Integer then value.to_s
    when Hash, Array then "'#{JSON.generate(value).gsub("'", "''")}'"
    else "'#{value.to_s.gsub("'", "''")}'"
    end
  end

  def reset
    list = ids.join(",")
    sql = +"BEGIN;\n"
    sql << "DELETE FROM cv_generations WHERE user_id IN (#{list});\n"
    sql << "DELETE FROM cv_analyses WHERE user_id IN (#{list});\n"
    %w[work_experiences skills educations certifications languages].each do |table|
      sql << "DELETE FROM #{table} WHERE resume_id IN (SELECT id FROM resumes WHERE user_id IN (#{list}));\n"
    end
    sql << "DELETE FROM resumes WHERE user_id IN (#{list});\n"
    sql << "DELETE FROM users WHERE id IN (#{list}) OR email LIKE '%@#{DOMAIN}';\n"
    minute = 0
    USERS.each do |name, spec|
      sql << "INSERT INTO users (id, email, name, encrypted_password, locale, job_based_generations_count, created_at, updated_at) " \
             "VALUES (#{id(name)}, #{q(email(name))}, #{q("AIP #{name}")}, #{q(PASSWORD)}, #{q(spec[:locale])}, " \
             "#{spec[:counters] || 0}, '#{T0}', '#{T0}');\n"
      (spec[:resumes] || []).each do |key, draft, attrs|
        minute += 1
        attrs = { complete_name: "AIP #{name}", email: email(name), source: "manual" }.merge(attrs)
        cols = { id: resume_id(name, key), user_id: id(name), is_draft: draft, created_at: at(minute), updated_at: at(minute + 1) }.merge(attrs)
        sql << "INSERT INTO resumes (#{cols.keys.join(', ')}) VALUES (#{cols.values.map { |v| q(v) }.join(', ')});\n"
      end
      if name == "pg-ar"
        rid = resume_id(name, "done")
        sql << "INSERT INTO work_experiences (id, resume_id, job_title, company, created_at, updated_at) VALUES (#{SECTION_IDS[:experience]}, #{rid}, 'Engineer', 'Acme', '#{T0}', '#{T0}');\n"
        sql << "INSERT INTO skills (id, resume_id, category, skill_names, created_at, updated_at) VALUES (#{SECTION_IDS[:skill]}, #{rid}, 'technical', '[\"Ruby\"]', '#{T0}', '#{T0}');\n"
        sql << "INSERT INTO educations (id, resume_id, degree, institution, created_at, updated_at) VALUES (#{SECTION_IDS[:education]}, #{rid}, 'BSc', 'KSU', '#{T0}', '#{T0}');\n"
      end
      if name == "w-optimize"
        rid = resume_id(name, "done")
        sql << "INSERT INTO work_experiences (id, resume_id, job_title, company, english_description, created_at, updated_at) VALUES " \
               "(#{SECTION_IDS[:experience] + 1}, #{rid}, 'Lead', 'Acme Corp', #{q('Developed the billing platform and managed a team of eight engineers across three countries, ' \
                                                 'with a focus on leadership, communication and planning.')}, '#{T0}', '#{T0}');\n"
        %w[Ruby Rust Leadership].each_with_index do |skill, i|
          sql << "INSERT INTO skills (id, resume_id, name, category, created_at, updated_at) VALUES (#{SECTION_IDS[:skill] + 1 + i}, #{rid}, #{q(skill)}, " \
                 "#{q(i == 2 ? 'soft' : 'technical')}, '#{T0}', '#{T0}');\n"
        end
      end
      (spec[:generations] || []).each do |key, status, attrs|
        minute += 1
        resume = attrs[:resume] && resume_id(name, attrs[:resume])
        draft = attrs[:draft]&.transform_values { |v| v == "RESUME" ? resume.to_s : v }
        cols = { id: generation_id(name, key), user_id: id(name), resume_id: resume,
                 job_description: attrs.fetch(:job_description, JOB), generated_content: attrs[:generated_content],
                 ai_model: attrs.fetch(:ai_model, "gpt-4.1-mini"), status: status, tokens_used: attrs[:tokens_used],
                 metadata: attrs[:meta], is_draft: attrs.fetch(:is_draft, false), draft_data: draft || {},
                 created_at: at(minute), updated_at: at(minute + 1) }
        sql << "INSERT INTO cv_generations (#{cols.keys.join(', ')}) VALUES (#{cols.values.map { |v| q(v) }.join(', ')});\n"
      end
      (spec[:analyses] || []).each do |key, status, attrs|
        minute += 1
        cols = { id: analysis_id(name, key), user_id: id(name), status: status,
                 original_filename: attrs.fetch(:original_filename, "my <cv>.pdf"),
                 analysis_results: attrs[:results] || {}, error_message: attrs[:error_message],
                 target_job: attrs[:target_job], target_industry: attrs[:target_industry], language: attrs[:language],
                 progress: attrs.fetch(:progress, status == "completed" ? 100 : 0), created_at: at(minute), updated_at: at(minute + 1) }
        sql << "INSERT INTO cv_analyses (#{cols.keys.join(', ')}) VALUES (#{cols.values.map { |v| q(v) }.join(', ')});\n"
      end
    end
    sql << "COMMIT;\n"
    psql(sql)
    psql("DELETE FROM solid_cache_entries WHERE key_hash IN (#{rate_limit_hashes.join(',')});\n", cache_database)
    redis do |r|
      r.call("LRANGE", "queue:default", "0", "-1").each do |job|
        parsed = JSON.parse(job) rescue {}
        r.call("LREM", "queue:default", "0", job) if ids.include?(parsed.dig("args", 1))
      end
    end
  end

  # The Solid Cache rate-limit entries the write cases count in (`cv-generation`, `pdf`).
  def rate_limit_keys
    ids.flat_map do |user|
      [ "production:rate-limit:cv_generations:cv-generation:#{user}", "production:rate-limit:api/translations:pdf:#{user}" ]
    end
  end

  def rate_limit_hashes
    rate_limit_keys.map { |key| Digest::SHA256.digest(key).unpack1("q>") }
  end

  def dump
    out = [ "ai pages generations:" ]
    psql(<<~SQL).each_line { |l| out << "  #{l.chomp}" }
      SELECT g.id - 3000070000, u.email, g.status, g.is_draft, g.resume_id - 3000060000, g.job_description,
             (g.metadata::jsonb - 'pdf_data')::text, g.draft_data::jsonb - 'saved_at', g.draft_data->>'saved_at' IS NOT NULL,
             g.updated_at = g.created_at + interval '1 minute'
      FROM cv_generations g JOIN users u ON u.id = g.user_id
      WHERE g.user_id IN (#{ids.join(',')}) AND u.email LIKE 'w-%' ORDER BY g.id
    SQL
    out << "ai pages resumes:"
    psql(<<~SQL).each_line { |l| out << "  #{l.chomp}" }
      SELECT r.id - 3000060000, u.email, r.is_draft, r.ats_score, r.ats_keywords::text, r.summary,
             r.professional_summary_english, r.updated_at = r.created_at + interval '1 minute'
      FROM resumes r JOIN users u ON u.id = r.user_id
      WHERE r.user_id IN (#{ids.join(',')}) ORDER BY r.id
    SQL
    out << "ai pages users:"
    psql(<<~SQL).each_line { |l| out << "  #{l.chomp}" }
      SELECT email, job_based_generations_count, updated_at = '#{T0}' FROM users WHERE id IN (#{ids.join(',')}) ORDER BY id
    SQL
    out << "ai pages rate limits:"
    psql(<<~SQL, cache_database).each_line { |l| out << "  #{l.chomp}" }
      SELECT encode(key, 'escape'), length(value) FROM solid_cache_entries
      WHERE key_hash IN (#{rate_limit_hashes.join(',')}) ORDER BY 1
    SQL
    out << "ai pages jobs:"
    redis do |r|
      r.call("LRANGE", "queue:default", "0", "-1").reverse_each do |raw|
        job = JSON.parse(raw) rescue next
        args = job["args"]
        next unless args.is_a?(Array) && ids.include?(args[1])

        out << "  #{job['class']} #{job['queue']} retry=#{job['retry']} #{JSON.generate(args)}"
      end
    end
    puts out
  end

  def at(minutes) = AiPagesState.stamp(minutes)

  def database
    name = ENV.fetch("DATABASE_NAME", "cvcraft_rust_record")
    abort "#{name}: only the recording's database (cvcraft_rust_record or cvcraft_rust_record_*)" unless name.match?(/\Acvcraft_rust_record(_\w+)?\z/)
    name
  end

  def cache_database
    database
    ENV.fetch("CACHE_DATABASE_NAME", "cvcraft_production_cache")
  end

  def psql(sql, name = database)
    url = URI(ENV.fetch("DATABASE_URL"))
    url.path = "/#{name}"
    out, err, status = Open3.capture3("psql", "-X", "-q", "-A", "-t", "-v", "ON_ERROR_STOP=1", url.to_s, stdin_data: sql)
    abort "psql #{name}: #{err}" unless status.success?
    out.force_encoding(Encoding::UTF_8)
  end

  # A minimal RESP client: one command at a time (fixtures/ai_writes.rb's).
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
      when "$" then (n = line[1..].to_i).negative? ? nil : @socket.read(n + 2).chomp("\r\n").force_encoding(Encoding::UTF_8)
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

  def real_token(name) = Digest::SHA256.digest("rust-record-aip5-#{name}")

  def signed_in(name, **extra)
    session_cookie({ "session_id" => Digest::MD5.hexdigest("rust-record-aip5-#{name}"),
                     "warden.user.user.key" => [ [ id(name) ], PASSWORD[0, 29] ],
                     "_csrf_token" => Base64.urlsafe_encode64(real_token(name), padding: false) }.merge(extra))
  end

  # The global token, masked as csrf_meta_tags prints it.
  def token(name)
    raw = OpenSSL::HMAC.digest("SHA256", real_token(name), "!real_csrf_token")
    pad = SecureRandom.random_bytes(32)
    Base64.urlsafe_encode64(pad + pad.bytes.zip(raw.bytes).map { |a, b| (a ^ b).chr }.join, padding: false)
  end

  def flash(kind, text) = { "flash" => { "discard" => [], "flashes" => { kind => text } } }

  def inputs
    abort "run with rust/rails-server's SECRET_KEY_BASE" unless Rails.application.secret_key_base == "rust-record-not-a-secret"

    cases = []
    page = { "Accept" => "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8" }
    jar = ->(name, **extra) { "#{signed_in(name, **extra)}; locale=#{USERS.fetch(name)[:locale]}" }
    get = lambda do |name, path, user: "pg-ar", headers: page, cookie: nil, method: "GET"|
      c = cookie || (user && jar.(user))
      h = headers.merge(c ? { "Cookie" => c } : {})
      cases << { "name" => "aip-#{name}", "method" => method, "path" => path, "headers" => h }
    end

    # CV analysis: the upload page and the results / progress page.
    get.("analysis-new-ar", "/cv-analysis")
    get.("analysis-new-en", "/cv-analysis", user: "pg-en")
    get.("analysis-new-locale-param", "/cv-analysis?locale=en", cookie: "#{signed_in('pg-en')}; locale=en")
    get.("analysis-new-head", "/cv-analysis", method: "HEAD")
    get.("analysis-new-flash", "/cv-analysis", cookie: jar.("pg-ar", **flash("alert", "PDF required")))
    get.("analysis-new-signed-out", "/cv-analysis", cookie: "locale=ar")
    get.("analysis-new-consent", "/cv-analysis", cookie: "#{jar.('pg-ar')}; analytics_consent=granted")
    { "done" => "done", "done-en" => "done-en", "running" => "running", "pending" => "pending", "failed" => "failed",
      "failed-blank" => "failed-blank", "float" => "float" }.each do |case_name, key|
      get.("analysis-show-#{case_name}", "/cv-analysis/#{analysis_id('pg-ar', key)}")
    end
    get.("analysis-show-en-user", "/cv-analysis/#{analysis_id('pg-en', 'done')}", user: "pg-en")
    get.("analysis-show-other-user", "/cv-analysis/#{analysis_id('pg-en', 'done')}")
    get.("analysis-show-missing", "/cv-analysis/3000089999")
    get.("analysis-show-odd-id", "/cv-analysis/#{analysis_id('pg-ar', 'done')}abc")
    get.("analysis-show-flash", "/cv-analysis/#{analysis_id('pg-ar', 'done')}", cookie: jar.("pg-ar", **flash("notice", "x")))

    # Job-tailored CVs: the list, the generator, one generation, and the routes with no action.
    get.("generations-index-ar", "/cv_generations")
    get.("generations-index-en", "/cv_generations", user: "pg-en")
    get.("generations-index-resume", "/cv_generations?resume_id=#{resume_id('pg-ar', 'done')}")
    get.("generations-index-no-resume", "/cv_generations", user: "pg-none")
    get.("generations-index-drafts-only", "/cv_generations", user: "pg-drafts")
    get.("generations-index-flash", "/cv_generations", cookie: jar.("pg-ar", **flash("alert", "No <credits> left")))
    get.("generations-index-notice", "/cv_generations", cookie: jar.("pg-ar", **flash("notice", "Draft saved")))
    get.("generations-index-json", "/cv_generations.json")
    get.("generations-index-recent", "/cv_generations?recent_with_pdf=true", headers: { "Accept" => "application/json" })
    get.("generations-new-ar", "/cv_generations/new")
    get.("generations-new-en", "/cv_generations/new", user: "pg-en")
    get.("generations-new-template", "/cv_generations/new?template=modern_professional&job_title=%20Data%20%20engineer%20")
    get.("generations-new-unknown-template", "/cv_generations/new?template=nope", user: "pg-en")
    get.("generations-new-no-resume", "/cv_generations/new", user: "pg-none")
    get.("generations-new-flash", "/cv_generations/new", cookie: jar.("pg-ar", **flash("alert", "Choose a CV")))
    %w[done running failed draft cancelled builder pdf-error long].each do |key|
      get.("generations-show-#{key}", "/cv_generations/#{generation_id('pg-ar', key)}")
    end
    get.("generations-show-en", "/cv_generations/#{generation_id('pg-en', 'done')}", user: "pg-en")
    get.("generations-show-other-user", "/cv_generations/#{generation_id('pg-en', 'done')}")
    get.("generations-show-missing", "/cv_generations/3000079999")
    get.("generations-show-json", "/cv_generations/#{generation_id('pg-ar', 'done')}.json")
    get.("generations-edit", "/cv_generations/#{generation_id('pg-ar', 'done')}/edit")
    get.("generations-edit-other", "/cv_generations/#{generation_id('pg-en', 'done')}/edit")

    # The résumé list.
    get.("resumes-index-ar", "/resumes")
    get.("resumes-index-en", "/resumes", user: "pg-en")
    get.("resumes-index-none", "/resumes", user: "pg-none")
    get.("resumes-index-drafts", "/resumes", user: "pg-drafts")
    get.("resumes-index-dups", "/resumes", user: "pg-dups")
    get.("resumes-index-flash", "/resumes", cookie: jar.("pg-en", **flash("notice", "Deleted")))
    get.("resumes-index-head", "/resumes", user: "pg-en", method: "HEAD")

    # The writes, one user each.
    form = page.merge("Content-Type" => "application/x-www-form-urlencoded")
    json = { "Accept" => "application/json", "Content-Type" => "application/json" }
    write = lambda do |name, method, path, body, headers: form, csrf: :form, user: name|
      h = headers.merge("Cookie" => jar.(user))
      h["X-CSRF-Token"] = token(user) if csrf == :header
      body = body.merge("authenticity_token" => token(user)) if csrf == :form
      body = headers["Content-Type"] == "application/json" ? JSON.generate(body) : URI.encode_www_form(body) unless body.is_a?(String)
      cases << { "name" => "aip-#{name}", "method" => method, "path" => path, "headers" => h, "body" => body }
    end
    gen = ->(name) { "/cv_generations/#{generation_id(name)}" }
    write.("w-destroy", "POST", gen.("w-destroy"), { _method: "delete" })
    write.("w-destroy-json", "DELETE", gen.("w-destroy-json"), "", headers: json, csrf: :header)
    write.("w-destroy-running", "POST", gen.("w-destroy-running"), { _method: "delete" })
    write.("w-destroy-overage", "POST", gen.("w-destroy-overage"), { _method: "delete" })
    write.("w-destroy-other", "POST", gen.("w-destroy"), { _method: "delete" }, user: "w-destroy-other")
    write.("w-save-draft", "POST", "#{gen.('w-save-draft')}/save_draft",
           { job_description: "Backend <engineer> & more", resume_id: resume_id("w-save-draft").to_s, temperature: "0.4" },
           headers: json, csrf: :header)
    write.("w-save-draft-html", "POST", "#{gen.('w-save-draft-html')}/save_draft", { job_description: "Frontend developer role", email: "x@example.test" })
    write.("w-save-draft-completed", "POST", "#{gen.('w-save-draft-completed')}/save_draft", { job_description: "x" }, headers: json, csrf: :header)
    write.("w-resume-draft", "POST", "#{gen.('w-resume-draft')}/resume_draft", {})
    write.("w-resume-draft-json", "POST", "#{gen.('w-resume-draft-json')}/resume_draft", {}, headers: json, csrf: :header)
    write.("w-resume-draft-no-resume", "POST", "#{gen.('w-resume-draft-no-resume')}/resume_draft", {})
    write.("w-resume-draft-limit", "POST", "#{gen.('w-resume-draft-limit')}/resume_draft", {})
    write.("w-resume-draft-limit-json", "POST", "#{gen.('w-resume-draft-limit-json')}/resume_draft", {}, headers: json, csrf: :header)
    write.("w-resume-draft-done", "POST", "#{gen.('w-resume-draft-done')}/resume_draft", {})
    write.("w-resume-draft-running", "POST", "#{gen.('w-resume-draft-running')}/resume_draft", {}, headers: json, csrf: :header)
    write.("w-resume-draft-short", "POST", "#{gen.('w-resume-draft-short')}/resume_draft", {})
    write.("w-regenerate-free", "POST", "#{gen.('w-regenerate-free')}/regenerate", {})
    write.("w-optimize", "POST", "/resumes/#{resume_id('w-optimize')}/optimize_ats", {})
    write.("w-optimize-blank", "POST", "/resumes/#{resume_id('w-optimize-blank')}/optimize_ats", {})
    write.("w-optimize-other", "POST", "/resumes/#{resume_id('w-optimize')}/optimize_ats", {}, user: "w-optimize-other")
    write.("w-update", "PATCH", gen.("w-edit-update"), "cv_generation%5Bjob_description%5D=x",
           csrf: :none, user: "w-edit-update")
    get.("w-export-no-id", "/api/export_pdf", user: "w-export-no-id", headers: { "Accept" => "*/*" })
    get.("w-export-other", "/api/export_pdf?resume_id=#{resume_id('pg-ar')}", user: "w-export-other", headers: { "Accept" => "*/*" })
    cases
  end
end

case ARGV.first
when "reset" then AiPagesState.reset
when "dump" then AiPagesState.dump
when "--inputs"
  out = ARGV.fetch(1)
  File.write(out, AiPagesState.inputs.map { |c| JSON.generate(c) }.join("\n") + "\n")
  puts "#{out}: #{File.readlines(out).size} requests"
else abort "usage: ruby rust/fixtures/ai_pages.rb reset|dump, or --inputs FILE under rust/rails-server --runner"
end
