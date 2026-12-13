# frozen_string_literal: true

# The AI requests, Rails and Rust in turn (rust/README.md, AI requests): a front door is running at
# FRONT_DOOR_URL (rust/fixtures/ai-writes-cross-check starts one), and this script, run by
# `rust/rails-server --runner`, posts the builder's translation requests through it, sending each
# to Rust or to Rails on purpose (a `Sentry-Trace` header keeps a request in Rails). Then it checks,
# with Rails' own code:
#
#   A. A translation Rust queued: Rails reads its row, counter and rate-limit entry, and the job Rust
#      pushed runs in Rails' worker (AiTranslationJob, the AI reply stubbed) and completes the row.
#   B. Rails and Rust share the free counter and the rate limit: Rails takes the 5th free use, Rust
#      then answers the limit; their counts add up in one entry.
#   C. Rust refuses while Rails' breaker is open (429, `Retry-After: 60`, nothing written), deletes
#      an expired breaker entry as Rails' read does, and refuses while the queue is past the limit.
#   D. A CV generation Rust created: Rails reads its row and metadata, the counter and the
#      CvGeneratorJob Rust pushed (the worker finds the row by it); Rust's retry pushes the options
#      Rails' own `slice(*OPTION_KEYS)` gives, and Rust's cancel leaves nothing for Rails' `cancel!`.
#
# Everything it writes is under @cross.ai4b.rust.test, removed first and last.
require "net/http"

module AiWritesCrossCheck
  DOMAIN = "cross.ai4b.rust.test"
  RAILS_TRACE = { "Sentry-Trace" => "0123456789abcdef0123456789abcdef-0123456789abcdef" }.freeze
  TEXT = "مطور برمجيات بخبرة عشر سنوات"
  Reply = Struct.new(:content, :tokens)
  Tokens = Struct.new(:input, :output)

  module_function

  def run
    base = URI(ENV.fetch("FRONT_DOOR_URL"))
    @http = Net::HTTP.start(base.host, base.port)
    ActiveRecord::Base.uncached do
      clean!
      queued_by_rust
      shared_counters
      busy
      clean!
      generation_by_rust
      clean!
    end
    puts "ai writes cross-check: ok"
  ensure
    @http&.finish
  end

  def users
    User.where("email LIKE ?", "%@#{DOMAIN}")
  end

  def clean!
    ids = users.pluck(:id)
    ids.each do |id|
      Rails.cache.delete("rate-limit:api/translations:translate:#{id}")
      Rails.cache.delete("rate-limit:cv_generations:cv-generation:#{id}")
    end
    Rails.cache.delete(AiCircuit::OPEN_KEY)
    Sidekiq.redis do |r|
      r.call("LRANGE", "queue:default", 0, -1).each do |raw|
        job = JSON.parse(raw) rescue {}
        stale = (%w[AiTranslationJob CvGeneratorJob].include?(job["class"]) && ids.include?(job.dig("args", 1))) ||
                job["class"] == "AiWritesCrossCheckFiller"
        r.call("LREM", "queue:default", 0, raw) if stale
      end
    end
    AiTranslation.where(user_id: ids).delete_all
    CvGeneration.where(user_id: ids).delete_all
    Resume.where(user_id: ids).delete_all
    users.delete_all
  end

  def user(name, **counters)
    user = User.create!(email: "#{name}@#{DOMAIN}", name: "Cross #{name}", password: SecureRandom.hex(16), locale: "en", **counters)
    resume = Resume.new(user: user, title: "Cross", complete_name: "Cross #{name}", email: user.email, is_draft: true)
    resume.save!(validate: false)
    [ user, resume ]
  end

  # A. Rust queues, Rails reads the row, the counter and the limit, and its worker runs the job.
  def queued_by_rust
    user, resume = user("a")
    res = translate(user, { arabic_text: TEXT, resume_id: resume.id })
    check res.code == "200", "A: Rust's answer #{res.code} #{res.body}"
    body = JSON.parse(res.body)
    translation = AiTranslation.where(user_id: user.id).sole
    check translation.pending? && translation.metadata["job_id"] == body["job_id"] && translation.resume_id == resume.id &&
          translation.ai_model == AiModel.default && translation.valid?, "A: Rails reads Rust's row #{translation.attributes}"
    check user.reload.summary_translations_count == 1 && user.usage_limits.remaining_summary_translations == 4, "A: the counter"
    check Rails.cache.read("rate-limit:api/translations:translate:#{user.id}") == 1, "A: the rate-limit entry"
    job = queued_jobs.find { |j| j["class"] == "AiTranslationJob" && j.dig("args", 3, "translation_id") == translation.id } or check(false, "A: no job")
    check Sidekiq::Client.new.send(:normalize_item, job.merge("class" => AiTranslationJob)).keys - %w[trace_propagation_headers enqueued_at] ==
          job.keys - %w[trace_propagation_headers enqueued_at], "A: the job's keys as Sidekiq normalizes them"
    reply = Reply.new({ english_text: "Software developer with ten years of experience.", skills_extracted: [], translation_notes: "" }.to_json,
                      Tokens.new(10, 20))
    AiModel.singleton_class.alias_method(:cross_check_complete, :complete)
    AiModel.define_singleton_method(:complete) { |**| reply }
    begin
      worker = AiTranslationJob.new
      worker.jid = job["jid"]
      worker.perform(*job["args"])
    ensure
      AiModel.singleton_class.alias_method(:complete, :cross_check_complete)
    end
    translation.reload
    check translation.completed? && translation.english_text.start_with?("Software developer"), "A: the worker completed Rust's row: #{translation.status}"
  end

  # B. One free counter and one rate limit between them.
  def shared_counters
    user, = user("b", summary_translations_count: 3)
    res = translate(user, { arabic_text: TEXT }, headers: RAILS_TRACE)
    check res.code == "200" && JSON.parse(res.body)["remaining_summary"] == 1, "B: Rails' 4th: #{res.code} #{res.body}"
    res = translate(user, { arabic_text: TEXT })
    check res.code == "200" && JSON.parse(res.body)["remaining_summary"] == 0, "B: Rust's 5th: #{res.code} #{res.body}"
    res = translate(user, { arabic_text: TEXT })
    check res.code == "429" && JSON.parse(res.body)["limit_reached"] == true, "B: Rust's 6th is refused: #{res.code} #{res.body}"
    res = translate(user, { arabic_text: TEXT }, headers: RAILS_TRACE)
    check res.code == "429", "B: Rails' 7th is refused: #{res.code}"
    check user.reload.summary_translations_count == 5 && AiTranslation.where(user_id: user.id).count == 2, "B: two uses, two rows"
    check Rails.cache.read("rate-limit:api/translations:translate:#{user.id}") == 4, "B: one rate-limit count"
  end

  # C. The breaker and the queue's length.
  def busy
    user, = user("c")
    Rails.cache.write(AiCircuit::OPEN_KEY, AiCircuit::OPEN_FOR.from_now.to_i, expires_in: AiCircuit::OPEN_FOR)
    res = translate(user, { arabic_text: TEXT })
    check res.code == "429" && res["Retry-After"] == "60" && JSON.parse(res.body)["error"] == I18n.t("ux_i18n.ai_busy", locale: :en),
          "C: open breaker: #{res.code} #{res["Retry-After"]} #{res.body}"
    check AiTranslation.where(user_id: user.id).none? && user.reload.summary_translations_count.zero?, "C: nothing saved or charged"

    Rails.cache.write(AiCircuit::OPEN_KEY, 1.second.from_now.to_i, expires_in: 0.5)
    sleep 0.6
    check breaker_entry?, "C: expired entry present"
    res = translate(user, { arabic_text: TEXT })
    check res.code == "200", "C: expired breaker: #{res.code} #{res.body}"
    check !breaker_entry?, "C: Rust deleted the expired entry as Rails' read does"

    waiting = AiCircuit.queue_size("default")
    filler = (waiting..AiCircuit.queue_limit).map { |n| { class: "AiWritesCrossCheckFiller", n: n }.to_json }
    Sidekiq.redis { |r| r.call("LPUSH", "queue:default", *filler) } if filler.any?
    check AiCircuit.busy?, "C: Rails sees the queue full"
    res = translate(user, { arabic_text: TEXT })
    check res.code == "429" && res["Retry-After"] == "60", "C: full queue: #{res.code}"
  end

  # D. Create, retry and cancel by Rust, read by Rails.
  def generation_by_rust
    user, resume = user("d", job_based_generations_count: 4)
    resume.update_columns(is_draft: false)
    description = "Senior <Rails> & Rust engineer\nfive years"
    res = post(user, "/cv_generations", URI.encode_www_form(
      "cv_generation[job_description]" => description, "cv_generation[resume_id]" => resume.id,
      "cv_generation[complete_name]" => "Cross <D>", "cv_generation[temperature]" => "0.35", "cv_generation[max_tokens]" => "8000"
    ), accept: "application/json")
    check res.code == "201", "D: Rust's create: #{res.code} #{res.body}"
    generation = CvGeneration.find(JSON.parse(res.body)["cv_generation_id"])
    expected = { "complete_name" => "Cross <D>", "temperature" => 0.35, "max_tokens" => 8000, "ats_template" => AtsTemplatePdfService.normalize_template_key(nil),
                 "force_pdf_regeneration" => true, "source" => "job_description" }
    check generation.processing? && generation.valid? && generation.user_id == user.id && generation.resume_id == resume.id &&
          generation.job_description == description && generation.ai_model == AiModel.default && generation.metadata == expected,
          "D: Rails reads Rust's generation #{generation.attributes}"
    check generation.read_attribute_before_type_cast(:metadata) == ActiveRecord::Type::Json.new.serialize(expected), "D: the json column's text"
    check user.reload.job_based_generations_count == 5 && user.usage_limits.remaining_job_based_generations == 15, "D: the counter"
    check Rails.cache.read("rate-limit:cv_generations:cv-generation:#{user.id}") == 1, "D: the rate-limit entry"
    job = generator_job(generation) or check(false, "D: no job")
    check job["args"] == [ description, user.id, resume.id, expected.merge("cv_generation_id" => generation.id) ], "D: the job's args #{job['args']}"
    check CvGeneratorJob.find_generation(*job["args"].values_at(1, 0, 3)) == generation, "D: the worker finds the row"
    check Sidekiq::Client.new.send(:normalize_item, job.merge("class" => CvGeneratorJob)).keys - %w[trace_propagation_headers enqueued_at] ==
          job.keys - %w[trace_propagation_headers enqueued_at], "D: the job's keys as Sidekiq normalizes them"

    generation.update_columns(status: "failed", metadata: generation.metadata.merge("pdf_error" => "x", "overage_key" => "old"))
    res = post(user, "/cv_generations/#{generation.id}/retry", "")
    check res.code == "302" && res["Location"].end_with?("/cv_generations/#{generation.id}"), "D: Rust's retry: #{res.code}"
    generation.reload
    check generation.processing? && !generation.metadata.key?("overage_key"), "D: retried row #{generation.attributes}"
    retried = generator_job(generation, skip: job["jid"]) or check(false, "D: no retry job")
    check retried["args"][3] == generation.metadata.slice(*CvGeneratorJob::OPTION_KEYS).merge("cv_generation_id" => generation.id),
          "D: the retry's options #{retried['args'][3]}"
    check user.reload.job_based_generations_count == 6, "D: the retry's use"

    res = post(user, "/cv_generations/#{generation.id}/cancel", "")
    check res.code == "302", "D: Rust's cancel: #{res.code}"
    check generation.reload.status == "cancelled" && !generation.cancel!, "D: cancelled for Rails too"
  end

  def generator_job(generation, skip: nil)
    queued_jobs.find { |j| j["class"] == "CvGeneratorJob" && j.dig("args", 3, "cv_generation_id") == generation.id && j["jid"] != skip }
  end

  # The breaker's row, read past the query cache (Solid Cache has its own connection).
  def breaker_entry?
    key = Rails.cache.send(:normalize_key, AiCircuit::OPEN_KEY, {})
    SolidCache::Record.uncached { SolidCache::Entry.where(key_hash: SolidCache::Entry.send(:key_hash_for, key)).exists? }
  end

  def translate(user, body, headers: {})
    post(user, "/api/translate_professional_summary", JSON.generate(body), headers: headers, type: "application/json")
  end

  def post(user, path, body, headers: {}, accept: "text/html", type: "application/x-www-form-urlencoded")
    session = { "session_id" => SecureRandom.hex(16), "warden.user.user.key" => [ [ user.id ], user.authenticatable_salt ],
                "_csrf_token" => Base64.urlsafe_encode64(SecureRandom.random_bytes(32), padding: false) }
    real = Base64.urlsafe_decode64(session["_csrf_token"])
    raw = OpenSSL::HMAC.digest("SHA256", real, "!real_csrf_token")
    pad = SecureRandom.random_bytes(32)
    token = Base64.urlsafe_encode64(pad + pad.bytes.zip(raw.bytes).map { |a, b| (a ^ b).chr }.join, padding: false)
    req = Net::HTTP::Post.new(path)
    req["Cookie"] = "#{session_cookie(session)}; locale=en"
    req["Accept"] = path.start_with?("/api/") ? "application/json" : accept
    req["Content-Type"] = type
    req["X-CSRF-Token"] = token
    headers.each { |k, v| req[k] = v }
    req.body = body
    @http.request(req)
  end

  def session_cookie(data)
    env = Rack::MockRequest.env_for("https://example.test/")
    jar = ActionDispatch::Request.new(Rails.application.env_config.merge(env)).cookie_jar
    jar.encrypted["_cvcraft_session"] = { value: data }
    "_cvcraft_session=#{Rack::Utils.escape(jar["_cvcraft_session"])}"
  end

  def queued_jobs
    Sidekiq.redis { |r| r.call("LRANGE", "queue:default", 0, -1) }.map { |raw| JSON.parse(raw) rescue {} }
  end

  def check(ok, what)
    abort "ai writes cross-check failed: #{what}" unless ok
  end
end

AiWritesCrossCheck.run
