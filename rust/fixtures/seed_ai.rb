# frozen_string_literal: true

# The imports and AI tools fixtures of the Rust port's recording (rust/README.md, Imports and AI
# tools): two users with fixed ids, and their CV imports, LinkedIn imports, CV analyses, AI
# translations and CV generations in every status, written straight to the tables (no
# callbacks, no validations, no jobs).
#
#   rust/rails-server --runner rust/fixtures/seed_ai.rb                 seed (bin/rust-record does)
#   rust/rails-server --runner rust/fixtures/seed_ai.rb --inputs FILE   write the requests
#
# Seeding again replaces the same rows, so a recording always starts from the same database. It
# refuses any database but the recording's. --inputs writes rust/inputs/ai.jsonl: session cookies
# for these users, encrypted with rust/rails-server's dummy SECRET_KEY_BASE and no expiry.
module RustSeedAi
  RECORD_SECRET_KEY_BASE = "rust-record-not-a-secret"

  # BCrypt of "rust-record" at cost 4 (rust/fixtures/seed.rb's); the first 29 characters are the salt.
  PASSWORDS = {
    ar: "$2a$04$Mmb4uL7.3i.F9llQbC4uaO09QoCE7wwwnq8JYfrqkSUCWYTUShBN.",
    en: "$2a$04$672Kk.CJF1D0cUTeopvR1uUOkB3iPCaeKuhmhOnCx2POVlObkm5Iq",
    coupon: "$2a$04$xOomVLuKKZKhr/tutlpm7u7MA7LXe4acTLFw5ei3C9NtRirbhd6GG"
  }.freeze

  USERS = {
    # A finished résumé, usage counters part used.
    ar: { id: 3_000_000_021, email: "rust-ai-ar@example.test", name: "Rust AI", locale: "ar",
          summary_translations_count: 1, jobs_translations_count: 7, job_based_generations_count: 2, document_ai_count: 3 },
    # No résumé (stats asks for one), counters untouched.
    en: { id: 3_000_000_022, email: "rust-ai-en@example.test", name: "Rust AI English", locale: "en" },
    # A redeemed coupon (Redis): Rust leaves the user's usage counts to Rails.
    coupon: { id: 3_000_000_023, email: "rust-ai-coupon@example.test", name: "Rust AI Coupon", locale: "ar" }
  }.freeze

  RESUME_ID = 3_000_000_121

  T0 = Time.utc(2026, 11, 2, 8, 15, 30.654321r)

  PARSED = {
    "complete_name" => "Sara <Dev> & Co",
    "email" => "sara@example.test",
    "professional_summary" => "مطورة برمجيات\nLine \"two\"",
    "work_experiences" => [ { "job_title" => "Engineer", "company" => "Acme", "start_date" => "2020-01",
                              "end_date" => nil, "is_current" => true, "responsibilities" => [ "Led", "Shipped" ] } ],
    "skills" => [ { "category" => "Technical", "skill_names" => [ "Ruby", "Rust" ] } ],
    "years" => 10
  }.freeze

  module_function

  def at(minutes)
    T0 + (minutes * 60)
  end

  def user_ids
    USERS.values.map { |u| u[:id] }
  end

  def seed!
    database = ActiveRecord::Base.connection.current_database
    abort "#{database}: seed only the recording's database (cvcraft_rust_record*)" unless database.start_with?("cvcraft_rust_record")

    ar, en, coupon = USERS.values_at(:ar, :en, :coupon).map { |u| u[:id] }
    ActiveRecord::Base.transaction do
      [ CvImport, LinkedinImport, CvAnalysis, AiTranslation, CvGeneration ].each { |m| m.where(user_id: user_ids).delete_all }
      Resume.where(user_id: user_ids).delete_all
      User.where(id: user_ids).delete_all

      USERS.each do |key, user|
        User.insert!(user.merge(encrypted_password: PASSWORDS.fetch(key), created_at: at(0), updated_at: at(0)))
      end
      Resume.insert!({ id: RESUME_ID, user_id: ar, complete_name: "Rust AI", is_draft: false, source: "manual",
                       created_at: at(1), updated_at: at(1) })

      CvImport.insert_all!(uniform([
        { id: 3_000_010_001, user_id: ar, status: "completed", original_filename: "cv.pdf", parsed_data: PARSED,
          detected_language: "en", created_at: at(2), updated_at: at(3) },
        { id: 3_000_010_002, user_id: ar, status: "pending", original_filename: "cv.pdf", parsed_data: {},
          created_at: at(4), updated_at: at(4) },
        { id: 3_000_010_003, user_id: ar, status: "processing", original_filename: "cv.pdf", parsed_data: {},
          created_at: at(5), updated_at: at(5) },
        { id: 3_000_010_004, user_id: ar, status: "failed", original_filename: "cv.pdf", parsed_data: {},
          error_message: "timed out <after> 30 min", created_at: at(6), updated_at: at(6) },
        { id: 3_000_010_005, user_id: ar, status: "completed", original_filename: "cv.pdf", parsed_data: { "score" => 0.5 },
          created_at: at(7), updated_at: at(7) },
        { id: 3_000_010_006, user_id: en, status: "completed", original_filename: "cv.pdf", parsed_data: PARSED,
          created_at: at(8), updated_at: at(8) },
        { id: 3_000_010_007, user_id: ar, status: "completed", original_filename: "cv.pdf", parsed_data: nil,
          created_at: at(9), updated_at: at(9) }
      ]))

      LinkedinImport.insert_all!(uniform([
        { id: 3_000_011_001, user_id: ar, status: "completed", original_filename: "in.pdf", parsed_data: PARSED,
          created_at: at(10), updated_at: at(10) },
        { id: 3_000_011_002, user_id: ar, status: "processing", original_filename: "in.pdf", parsed_data: {},
          created_at: at(11), updated_at: at(11) },
        { id: 3_000_011_003, user_id: ar, status: "failed", original_filename: "in.pdf", parsed_data: {},
          error_message: "Failed", created_at: at(12), updated_at: at(12) },
        { id: 3_000_011_004, user_id: en, status: "completed", original_filename: "in.pdf", parsed_data: PARSED,
          created_at: at(13), updated_at: at(13) }
      ]))

      CvAnalysis.insert_all!(uniform([
        { id: 3_000_012_001, user_id: ar, status: "completed", progress: 100, original_filename: "cv.pdf",
          analysis_results: { "overall_score" => 80 }, language: "ar", created_at: at(14), updated_at: at(14) },
        { id: 3_000_012_002, user_id: ar, status: "processing", progress: 40, original_filename: "cv.pdf",
          language: "en", created_at: at(15), updated_at: at(15) },
        { id: 3_000_012_003, user_id: ar, status: "failed", progress: 3, original_filename: "cv.pdf",
          error_message: "تعذر التحليل", created_at: at(16), updated_at: at(16) },
        { id: 3_000_012_004, user_id: en, status: "pending", progress: 0, original_filename: "cv.pdf",
          created_at: at(17), updated_at: at(17) }
      ]))

      jobs = { "jobs" => [ { "index" => 0, "english" => "Led the <team> & shipped" }, { "index" => 2, "english" => "Wrote code" } ],
               "translation_notes" => "ok" }
      AiTranslation.insert_all!(uniform([
        { id: 3_000_013_001, user_id: ar, resume_id: RESUME_ID, arabic_text: "مطورة برمجيات بخبرة", english_text: "A software developer",
          translation_quality: "high", ai_model: "claude", tokens_used: 120, status: "completed",
          metadata: { "job_id" => "aaaaaaaaaaaaaaaaaaaaaaa1", "professional_summary" => true, "skills_extracted" => [ "Ruby" ],
                      "translation_notes" => "Fine", "resume_updated_at" => "2026-11-02T08:20:30.654321Z" },
          created_at: at(20), updated_at: at(21) },
        { id: 3_000_013_002, user_id: ar, resume_id: RESUME_ID, arabic_text: "[مهندس - أكمي]\nقاد الفريق", english_text: JSON.generate(jobs),
          ai_model: "claude", tokens_used: 300, status: "completed",
          metadata: { "job_id" => "aaaaaaaaaaaaaaaaaaaaaaa2", "job_descriptions" => true, "job_indices" => [ 0, 2 ] },
          created_at: at(22), updated_at: at(22) },
        { id: 3_000_013_003, user_id: ar, resume_id: nil, arabic_text: "[مهندس - أكمي]\nقاد الفريق", english_text: "Translation failed: boom",
          ai_model: "claude", status: "failed",
          metadata: { "job_id" => "aaaaaaaaaaaaaaaaaaaaaaa3", "job_descriptions" => true, "job_indices" => [ 1 ], "error_code" => "timeout" },
          created_at: at(23), updated_at: at(23) },
        { id: 3_000_013_004, user_id: ar, resume_id: nil, arabic_text: "نص عربي طويل", english_text: nil,
          ai_model: "claude", status: "pending", metadata: { "job_id" => "aaaaaaaaaaaaaaaaaaaaaaa4", "professional_summary" => true },
          created_at: at(24), updated_at: at(24) },
        { id: 3_000_013_005, user_id: en, resume_id: nil, arabic_text: "نص عربي", english_text: "Text",
          ai_model: "claude", status: "completed", metadata: { "job_id" => "aaaaaaaaaaaaaaaaaaaaaaa5", "professional_summary" => true },
          created_at: at(25), updated_at: at(25) },
        { id: 3_000_013_006, user_id: ar, resume_id: nil, arabic_text: "نص", english_text: "x", ai_model: "claude",
          status: "completed", metadata: { "job_id" => "aaaaaaaaaaaaaaaaaaaaaaa6", "temperature" => 0.7 },
          created_at: at(26), updated_at: at(26) },
        { id: 3_000_013_007, user_id: coupon, resume_id: nil, arabic_text: "نص", english_text: "x", ai_model: "claude",
          status: "completed", metadata: { "job_id" => "aaaaaaaaaaaaaaaaaaaaaaa7" }, created_at: at(27), updated_at: at(27) }
      ]))

      CvGeneration.insert_all!(uniform([
        { id: 3_000_014_001, user_id: ar, resume_id: RESUME_ID, job_description: "Senior <Rails> engineer & lead", generated_content: "Summary\n\"quoted\"",
          ai_model: "claude", status: "completed", tokens_used: 900, is_draft: false,
          created_at: at(30), updated_at: at(31) },
        { id: 3_000_014_002, user_id: ar, resume_id: RESUME_ID, job_description: "Data engineer", ai_model: "claude",
          status: "processing", is_draft: false, created_at: at(32), updated_at: at(32) },
        { id: 3_000_014_003, user_id: ar, resume_id: RESUME_ID, job_description: "Designer", ai_model: "claude",
          status: "failed", tokens_used: 15, is_draft: false, created_at: at(33), updated_at: at(33) },
        { id: 3_000_014_004, user_id: ar, resume_id: nil, job_description: "Builder export", ai_model: "cv_builder",
          status: "completed", tokens_used: 1000, is_draft: false, created_at: at(34), updated_at: at(34) },
        { id: 3_000_014_005, user_id: ar, resume_id: RESUME_ID, job_description: "Cancelled one", ai_model: "claude",
          status: "cancelled", is_draft: false, created_at: at(35), updated_at: at(35) },
        { id: 3_000_014_006, user_id: en, resume_id: nil, job_description: "Other user", ai_model: "claude",
          status: "completed", tokens_used: 5, is_draft: false, created_at: at(36), updated_at: at(36) },
        { id: 3_000_014_007, user_id: ar, resume_id: RESUME_ID, job_description: "Float", ai_model: "claude",
          status: "completed", is_draft: false, created_at: at(37), updated_at: at(37) }
      ]))
      # json columns keep their text as written: the PDF bytes and keys the client never sees.
      execute "UPDATE cv_generations SET metadata = $$" \
              "{\"pdf_data\": \"JVBERi0x\", \"pdf_error\": null, \"source\": \"job_description\", \"email\": \"s@example.test\", " \
              "\"pdf_generated\": true, \"pdf_size\": 12345, \"complete_name\": \"Sara <Dev>\", \"overage_key\": \"k\", \"pdf_size\": 2}" \
              "$$::json WHERE id = 3000014001"
      execute "UPDATE cv_generations SET metadata = '{\"pdf_size\": 1.5}'::json WHERE id = 3000014007"
    end
    # A redeemed coupon for the coupon user (CouponRedemptionStore's Redis set).
    code = CouponRegistry.all.first&.code or abort "config/coupons.yml lists no coupon"
    Redis.new(url: ENV.fetch("REDIS_URL", "redis://localhost:6379/1")).sadd("coupon:redemptions:#{code}", coupon.to_s)
  end

  def uniform(rows)
    keys = rows.flat_map(&:keys).uniq
    rows.map { |row| keys.to_h { |key| [ key, row[key] ] } }
  end

  def execute(sql)
    ActiveRecord::Base.connection.execute(sql)
  end

  def session_cookie(data)
    env = Rack::MockRequest.env_for("https://example.test/")
    jar = ActionDispatch::Request.new(Rails.application.env_config.merge(env)).cookie_jar
    jar.encrypted["_cvcraft_session"] = { value: data }
    "_cvcraft_session=#{Rack::Utils.escape(jar["_cvcraft_session"])}"
  end

  def signed_in(user, **extra)
    password = PASSWORDS.fetch(user)
    data = { "session_id" => Digest::MD5.hexdigest("rust-record-ai-#{user}"),
             "warden.user.user.key" => [ [ USERS.fetch(user)[:id] ], password[0, 29] ],
             "_csrf_token" => Base64.urlsafe_encode64(Digest::SHA256.digest("rust-record-ai-#{user}"), padding: false) }
    session_cookie(data.merge(extra))
  end

  def inputs
    abort "run with rust/rails-server's SECRET_KEY_BASE" unless Rails.application.secret_key_base == RECORD_SECRET_KEY_BASE

    ar = "#{signed_in(:ar)}; locale=ar"
    en = "locale=en; #{signed_in(:en)}"
    coupon = "#{signed_in(:coupon)}; locale=ar"
    cases = []
    add = lambda do |name, path, cookie: ar, method: "GET", headers: {}|
      headers = headers.merge("Cookie" => cookie) if cookie
      cases << { "name" => name, "method" => method, "path" => path }.merge(headers.empty? ? {} : { "headers" => headers })
    end
    json = { "Accept" => "application/json" } # CvImportModal, SeeraProgress
    fetch = { "Accept" => "*/*" } # a bare fetch()
    page = { "Accept" => "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8" }

    # CV import: status and show, always JSON.
    { "completed" => 3_000_010_001, "pending" => 3_000_010_002, "processing" => 3_000_010_003,
      "failed" => 3_000_010_004, "nil-data" => 3_000_010_007 }.each do |name, id|
      add.("cv-import-status-#{name}", "/cv-import/#{id}/status.json", headers: json)
      add.("cv-import-show-#{name}", "/cv-import/#{id}", headers: json)
    end
    add.("cv-import-status-fetch", "/cv-import/3000010001/status", headers: fetch)
    add.("cv-import-status-no-accept", "/cv-import/3000010001/status")
    add.("cv-import-status-browser", "/cv-import/3000010001/status", headers: page)
    add.("cv-import-status-no-locale-cookie", "/cv-import/3000010002/status.json", cookie: signed_in(:ar), headers: json)
    add.("cv-import-status-en", "/cv-import/3000010006/status.json", cookie: en, headers: json)
    add.("cv-import-status-other-user", "/cv-import/3000010001/status.json", cookie: en, headers: json)
    add.("cv-import-status-missing", "/cv-import/3000010999/status.json", headers: json)
    add.("cv-import-show-json-ext", "/cv-import/3000010001.json")
    add.("cv-import-status-head", "/cv-import/3000010001/status.json", method: "HEAD")
    add.("cv-import-status-float", "/cv-import/3000010005/status.json", headers: json)
    add.("cv-import-status-signed-out", "/cv-import/3000010001/status.json", cookie: nil, headers: json)
    add.("cv-import-status-xml", "/cv-import/3000010001/status.xml")
    add.("cv-import-status-id-suffix", "/cv-import/3000010001abc/status.json", headers: json)
    add.("cv-import-status-flash", "/cv-import/3000010001/status.json",
         cookie: signed_in(:ar, "flash" => { "discard" => [], "flashes" => { "notice" => "x" } }), headers: json)

    # LinkedIn import: status as JSON (the HTML page stays in Rails).
    { "completed" => 3_000_011_001, "processing" => 3_000_011_002, "failed" => 3_000_011_003 }.each do |name, id|
      add.("linkedin-status-#{name}", "/linkedin-import/#{id}/status.json")
    end
    add.("linkedin-status-accept-json", "/linkedin-import/3000011001/status", headers: json)
    add.("linkedin-status-fetch", "/linkedin-import/3000011001/status", headers: fetch)
    add.("linkedin-status-html", "/linkedin-import/3000011001/status", headers: page)
    add.("linkedin-status-other-user", "/linkedin-import/3000011001/status.json", cookie: en)
    add.("linkedin-status-en", "/linkedin-import/3000011004/status.json", cookie: en)

    # CV analysis: status (JSON for JSON and */*; HTML redirects).
    { "completed" => 3_000_012_001, "processing" => 3_000_012_002, "failed" => 3_000_012_003 }.each do |name, id|
      add.("cv-analysis-status-#{name}", "/cv-analysis/#{id}/status", headers: json)
    end
    add.("cv-analysis-status-json-ext", "/cv-analysis/3000012001/status.json")
    add.("cv-analysis-status-fetch", "/cv-analysis/3000012002/status", headers: fetch)
    add.("cv-analysis-status-html", "/cv-analysis/3000012002/status", headers: page)
    add.("cv-analysis-status-en", "/cv-analysis/3000012004/status.json", cookie: en)
    add.("cv-analysis-status-other-user", "/cv-analysis/3000012001/status.json", cookie: en)

    # AI translation status, as the builder polls it (a bare fetch).
    (1..4).each do |n|
      add.("translation-status-#{n}", "/api/translation_status/aaaaaaaaaaaaaaaaaaaaaaa#{n}", headers: fetch)
    end
    add.("translation-status-missing", "/api/translation_status/bbbbbbbbbbbbbbbbbbbbbbbb", headers: fetch)
    add.("translation-status-other-user", "/api/translation_status/aaaaaaaaaaaaaaaaaaaaaaa5", headers: fetch)
    add.("translation-status-en", "/api/translation_status/aaaaaaaaaaaaaaaaaaaaaaa5", cookie: en, headers: fetch)
    add.("translation-status-float", "/api/translation_status/aaaaaaaaaaaaaaaaaaaaaaa6", headers: fetch)
    add.("translation-status-coupon", "/api/translation_status/aaaaaaaaaaaaaaaaaaaaaaa7", cookie: coupon, headers: fetch)
    add.("translation-status-json-ext", "/api/translation_status/aaaaaaaaaaaaaaaaaaaaaaa1.json")
    add.("translation-status-no-accept", "/api/translation_status/aaaaaaaaaaaaaaaaaaaaaaa1")
    add.("translation-status-odd-id", "/api/translation_status/a%27b", headers: fetch)

    # CV generations: status, count and stats as JSON.
    { "completed" => 3_000_014_001, "processing" => 3_000_014_002, "failed" => 3_000_014_003,
      "cancelled" => 3_000_014_005 }.each do |name, id|
      add.("cv-generation-status-#{name}", "/cv_generations/#{id}/status.json")
    end
    add.("cv-generation-status-accept-json", "/cv_generations/3000014001/status", headers: json)
    add.("cv-generation-status-fetch", "/cv_generations/3000014001/status", headers: fetch)
    add.("cv-generation-status-float", "/cv_generations/3000014007/status.json")
    add.("cv-generation-status-other-user", "/cv_generations/3000014001/status.json", cookie: en)
    add.("cv-generation-status-en", "/cv_generations/3000014006/status.json", cookie: en)
    add.("cv-generation-count", "/cv_generations/count.json")
    add.("cv-generation-count-en", "/cv_generations/count.json", cookie: en)
    add.("cv-generation-count-accept-json", "/cv_generations/count", headers: json)
    add.("cv-generation-count-fetch", "/cv_generations/count", headers: fetch)
    add.("cv-generation-count-html", "/cv_generations/count", headers: page)
    add.("cv-generation-stats", "/cv_generations/stats.json")
    add.("cv-generation-stats-accept-json", "/cv_generations/stats", headers: json)
    add.("cv-generation-stats-no-resume", "/cv_generations/stats.json", cookie: en)
    add.("cv-generation-stats-html", "/cv_generations/stats", headers: page)
    cases
  end
end

case ARGV.first
when "--inputs"
  out = ARGV.fetch(1)
  File.write(out, RustSeedAi.inputs.map { |c| JSON.generate(c) }.join("\n") + "\n")
  puts "#{out}: #{File.readlines(out).size} requests"
else
  RustSeedAi.seed!
end
