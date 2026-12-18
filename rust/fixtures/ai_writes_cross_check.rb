# frozen_string_literal: true

# The AI requests, Rails and Rust in turn (rust/README.md, AI requests): a front door is running at
# FRONT_DOOR_URL (rust/fixtures/ai-writes-cross-check starts one), and this script, run by
# `rust/rails-server --runner`, posts the builder's translation requests through it, sending each
# to Rust or to Rails on purpose (an `X-HTTP-Method-Override: POST` header keeps a request in
# Rails). Then it checks,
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
#   F. LinkedIn import writes Rust answered: for each payload, the `parsed_data` Rails reads is what
#      the controller's own `parsed_data_params` permits; an unchanged payload keeps `updated_at`;
#      `save_to_cv` gives the import's résumé; `destroy` leaves nothing for Rails to find.
#   G. CV uploads Rust answered: Rails decrypts the `extracted_text` Rust encrypted (deflated, as
#      a CV is) and it is the text its own CvPdfImportService / LinkedinPdfParserService gives the file;
#      the rows are valid, the counter and rate limit are Rails' to read, the jobs find their rows and
#      CvImportJob completes Rust's import (the AI reply stubbed); the same upload through Rails
#      (the override header keeps it there) writes the same row and job but for ids and ciphertext.
#   H. CV generation drafts and deletes Rust answered: the same draft saved by Rust and by Rails
#      (the override header) leaves the same `draft_data`; the same draft resumed by each gives the
#      same row, metadata and CvGeneratorJob options, and one free use each; past the last free use
#      Rust refuses and puts the row back to its draft with nothing charged; Rust's delete of a
#      running generation leaves nothing for Rails to find or cancel.
#   E. Only with Sentry on (AI_WRITES_CROSS_CHECK_SENTRY_ENVELOPES, the sink's file): the jobs'
#      `trace_propagation_headers` Rust and Rails write for the same requests both equal what
#      sentry-ruby's own `Transaction` gives for their trace id (sampled, and sampled out for `oha/`);
#      Rails' worker, through sentry-sidekiq's server middleware, continues Rust's trace; Rails' own
#      job names its request's controller span; no request transaction carries Rust's trace (Rust
#      answered).
#
# Everything it writes is under @cross.ai4b.rust.test, removed first and last.
require "net/http"

module AiWritesCrossCheck
  DOMAIN = "cross.ai4b.rust.test"
  # `X-HTTP-Method-Override: POST` keeps a request in Rails (the front door's writes leave every
  # override to Rails; Rack::MethodOverride reads it as the POST it is) without touching the trace.
  RAILS = { "X-HTTP-Method-Override" => "POST" }.freeze
  LOAD_TEST = "oha/1.4.5"
  TEXT = "مطور برمجيات بخبرة عشر سنوات"
  Reply = Struct.new(:content, :tokens)
  Tokens = Struct.new(:input, :output)

  module_function

  def run
    base = URI(ENV.fetch("FRONT_DOOR_URL"))
    @http = Net::HTTP.start(base.host, base.port)
    ActiveRecord::Base.uncached do
      # seed.rb restarts these sequences below rows a replay's db-reset left (ai_writes.rb's legacy
      # translations): start them past every row, as the created ids are not checked here.
      %w[ai_translations cv_generations cv_imports cv_analyses].each { |t| ActiveRecord::Base.connection.reset_pk_sequence!(t) }
      clean!
      queued_by_rust
      shared_counters
      busy
      clean!
      generation_by_rust
      clean!
      linkedin_by_rust
      clean!
      uploads_by_rust
      clean!
      drafts_by_rust
      clean!
      if sentry?
        traced
        clean!
      end
    end
    puts "ai writes cross-check#{" (Sentry on)" if sentry?}: ok"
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
    ids.each do |id|
      Rails.cache.delete("rate-limit:cv_imports:cv-import:#{id}")
      Rails.cache.delete("rate-limit:cv_analyses:cv-analysis:#{id}")
    end
    Sidekiq.redis do |r|
      r.call("LRANGE", "queue:default", 0, -1).each do |raw|
        job = JSON.parse(raw) rescue {}
        mine = (job["class"] == "CvImportJob" && CvImport.where(id: job.dig("args", 0), user_id: ids).exists?) ||
               (job["class"] == "CvAnalysisJob" && CvAnalysis.where(id: job.dig("args", 0), user_id: ids).exists?)
        r.call("LREM", "queue:default", 0, raw) if mine
      end
    end
    CvImport.where(user_id: ids).delete_all
    CvAnalysis.where(user_id: ids).delete_all
    LinkedinImport.where(user_id: ids).delete_all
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
    run_translation(job)
    translation.reload
    check translation.completed? && translation.english_text.start_with?("Software developer"), "A: the worker completed Rust's row: #{translation.status}"
  end

  # B. One free counter and one rate limit between them.
  def shared_counters
    user, = user("b", summary_translations_count: 3)
    res = translate(user, { arabic_text: TEXT }, headers: RAILS)
    check res.code == "200" && JSON.parse(res.body)["remaining_summary"] == 1, "B: Rails' 4th: #{res.code} #{res.body}"
    res = translate(user, { arabic_text: TEXT })
    check res.code == "200" && JSON.parse(res.body)["remaining_summary"] == 0, "B: Rust's 5th: #{res.code} #{res.body}"
    res = translate(user, { arabic_text: TEXT })
    check res.code == "429" && JSON.parse(res.body)["limit_reached"] == true, "B: Rust's 6th is refused: #{res.code} #{res.body}"
    res = translate(user, { arabic_text: TEXT }, headers: RAILS)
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

  # H. Drafts saved, resumed and refused, and a running generation deleted: Rust and Rails side by side.
  def drafts_by_rust
    user, resume = user("h", job_based_generations_count: 17)
    resume.update_columns(is_draft: false)
    twins = Array.new(3) do |n|
      CvGeneration.create!(user: user, resume: resume, job_description: "Earlier <draft> & #{n}: senior backend engineer for a payments platform\nfive years of Ruby, Rails and Postgres",
                           ai_model: AiModel.default, status: "failed")
    end
    fields = { job_description: "Senior <Rails> & Rust engineer\nfive years building platforms", resume_id: resume.id,
               complete_name: "Cross <H>", email: "h@example.test", temperature: "0.35", max_tokens: "8000" }
    saved = twins.first(2).each_with_index.map do |generation, n|
      res = post(user, "/cv_generations/#{generation.id}/save_draft", URI.encode_www_form(fields),
                 accept: "application/json", headers: n.zero? ? {} : RAILS)
      check res.code == "200" && JSON.parse(res.body)["success"] == true, "H: #{n.zero? ? 'Rust' : 'Rails'}'s save_draft: #{res.code} #{res.body}"
      generation.reload
    end
    rust, rails = saved
    check rust.is_draft && rust.status == "draft" && rust.valid?, "H: Rails reads Rust's draft #{rust.attributes}"
    strip = ->(g) { g.draft_data.except("saved_at") }
    check strip.(rust) == strip.(rails) && rust.draft_data.keys == rails.draft_data.keys, "H: the same draft_data #{rust.draft_data} #{rails.draft_data}"
    check rust.read_attribute_before_type_cast(:draft_data).sub(/"saved_at":"[^"]*"/, "") ==
          rails.read_attribute_before_type_cast(:draft_data).sub(/"saved_at":"[^"]*"/, ""), "H: the json column's text"
    check Time.iso8601(rust.draft_data["saved_at"]).utc? && rust.draft_data["saved_at"].end_with?("Z"), "H: saved_at as Time.current.iso8601"

    jobs = saved.each_with_index.map do |generation, n|
      res = post(user, "/cv_generations/#{generation.id}/resume_draft", "", accept: "application/json", headers: n.zero? ? {} : RAILS)
      check res.code == "200" && JSON.parse(res.body)["redirect_url"] == "/cv_generations/#{generation.id}",
            "H: #{n.zero? ? 'Rust' : 'Rails'}'s resume_draft: #{res.code} #{res.body}"
      generation.reload
      generator_job(generation) or check(false, "H: no job for #{n}")
    end
    check user.reload.job_based_generations_count == 19, "H: one free use each: #{user.job_based_generations_count}"
    rust.reload
    rails.reload
    same = %w[status is_draft job_description resume_id ai_model metadata draft_data]
    check same.all? { |a| rust.public_send(a) == rails.public_send(a) }, "H: the same resumed row #{rust.attributes} #{rails.attributes}"
    check rust.read_attribute_before_type_cast(:metadata) == rails.read_attribute_before_type_cast(:metadata), "H: the metadata's text"
    rust_job, rails_job = jobs
    check rust_job["args"][0..2] == rails_job["args"][0..2] &&
          rust_job["args"][3].except("cv_generation_id") == rails_job["args"][3].except("cv_generation_id") &&
          rust_job["args"][3].keys == rails_job["args"][3].keys, "H: the same job #{rust_job['args']} #{rails_job['args']}"
    check CvGeneratorJob.find_generation(*rust_job["args"].values_at(1, 0, 3)) == rust, "H: the worker finds Rust's row"

    # No free use left: Rust refuses and puts the row back to its draft, nothing charged.
    last = twins.last
    last.update_columns(is_draft: true, status: "draft", draft_data: rails.draft_data)
    user.update_columns(job_based_generations_count: 20)
    res = post(user, "/cv_generations/#{last.id}/resume_draft", "", accept: "application/json")
    check res.code == "429" && JSON.parse(res.body)["limit_reached"] == true, "H: Rust's refusal: #{res.code} #{res.body}"
    last.reload
    check last.status == "draft" && last.is_draft && user.reload.job_based_generations_count == 20 && generator_job(last).nil?,
          "H: back to its draft, nothing charged #{last.attributes}"

    # Rust deletes a running generation: Rails finds nothing to cancel.
    res = post(user, "/cv_generations/#{rust.id}", "_method=delete")
    check res.code == "302" && res["Location"].end_with?("/resumes"), "H: Rust's delete: #{res.code}"
    check !CvGeneration.exists?(rust.id) && user.reload.job_based_generations_count == 20, "H: deleted, no use given back"
  end

  # F. The LinkedIn editor's writes by Rust, read by Rails.
  def linkedin_by_rust
    user, resume = user("f")
    import = LinkedinImport.create!(user: user, status: "completed", original_filename: "p.pdf", parsed_data: { "city" => "Riyadh" })
    payloads = [
      { "complete_name" => "Sara <A> & Co", "id" => 1, "email" => nil, "phone_number" => { "a" => 1 }, "country" => true,
        "work_experiences" => [ { "job_title" => "Dev", "responsibilities" => [ "a", 2, true, nil.to_s ], "x" => 1 }, "s", [ 1 ],
                                { "responsibilities" => [ [ "n" ] ], "is_current" => false } ],
        "educations" => [], "skills" => [ { "category" => "c", "skill_names" => [] } ], "certifications" => "text",
        "languages" => nil },
      { "professional_summary" => "سطر\nسطر", "skills" => false, "educations" => [ { "gpa" => 4, "degree" => { "x" => 1 } } ] }
    ]
    payloads.each_with_index do |payload, n|
      res = patch(user, "/linkedin-import/#{import.id}", JSON.generate(parsed_data: payload))
      check res.code == "200" && JSON.parse(res.body) == { "success" => true, "message" => "CV updated successfully" }, "F#{n}: #{res.code} #{res.body}"
      controller = LinkedinImportsController.new
      controller.params = ActionController::Parameters.new(parsed_data: payload)
      expected = controller.send(:parsed_data_params).to_h
      check import.reload.parsed_data == expected, "F#{n}: Rails reads #{import.parsed_data.inspect}, permits #{expected.inspect}"
    end
    before = import.reload.updated_at
    res = patch(user, "/linkedin-import/#{import.id}", JSON.generate(parsed_data: import.parsed_data))
    check res.code == "200" && import.reload.updated_at == before, "F: an unchanged payload writes nothing"

    import.update_columns(resume_id: resume.id)
    res = post(user, "/linkedin-import/#{import.id}/save-to-cv", "", accept: "*/*", type: "application/json")
    check res.code == "200" && JSON.parse(res.body) == { "success" => true, "resume_id" => resume.id, "redirect_url" => "/resumes/#{resume.id}" },
          "F: save_to_cv #{res.code} #{res.body}"
    res = post(user, "/linkedin-import/#{import.id}", URI.encode_www_form(_method: "delete"))
    check res.code == "302" && res["Location"].end_with?("/linkedin-import") && !LinkedinImport.exists?(import.id), "F: destroy #{res.code}"
  end

  def patch(user, path, body)
    post(user, path, body, type: "application/json", accept: "*/*", method: Net::HTTP::Patch)
  end

  # E. Rust's and Rails' trace headers, both sentry-ruby's; Rails' worker continues Rust's trace.
  def traced
    check Sentry.configuration.tracing_enabled?, "E: Sentry traces in this runner"
    user, = user("e")
    path = "/api/translate_professional_summary"
    send = lambda do |name, headers|
      res = translate(user, { arabic_text: TEXT }, headers: headers)
      check res.code == "200", "E: #{name}: #{res.code} #{res.body}"
      id = AiTranslation.where(user_id: user.id).find_by!("metadata->>'job_id' = ?", JSON.parse(res.body)["job_id"]).id
      queued_jobs.find { |j| j["class"] == "AiTranslationJob" && j.dig("args", 3, "translation_id") == id } or check(false, "E: no job for #{name}")
    end
    rust = send.("Rust", {})
    rails = send.("Rails", RAILS)
    rust_out = send.("Rust, oha", { "User-Agent" => LOAD_TEST })
    rails_out = send.("Rails, oha", RAILS.merge("User-Agent" => LOAD_TEST))
    check_trace_headers(rust, path, nil, "E: Rust, sampled")
    check_trace_headers(rails, path, nil, "E: Rails, sampled")
    check_trace_headers(rust_out, path, LOAD_TEST, "E: Rust, sampled out")
    check_trace_headers(rails_out, path, LOAD_TEST, "E: Rails, sampled out")
    [ rust, rails ].each { |job| check job["trace_propagation_headers"]["sentry-trace"].end_with?("-1"), "E: sampled" }
    [ rust_out, rails_out ].each { |job| check job["trace_propagation_headers"]["sentry-trace"].end_with?("-0"), "E: sampled out" }

    generating, resume = user("e2")
    resume.update_columns(is_draft: false)
    res = post(generating, "/cv_generations", URI.encode_www_form("cv_generation[job_description]" => "Senior Rails and Rust engineer, five years",
                                                                   "cv_generation[resume_id]" => resume.id), accept: "application/json")
    check res.code == "201", "E: Rust's create: #{res.code} #{res.body}"
    generated = generator_job(CvGeneration.find(JSON.parse(res.body)["cv_generation_id"])) or check(false, "E: no generation job")
    check_trace_headers(generated, "/cv_generations", nil, "E: Rust's generation")

    trace, span = rust["trace_propagation_headers"]["sentry-trace"].split("-")
    transaction = run_translation(rust)
    check transaction && transaction.trace_id == trace && transaction.parent_span_id == span && transaction.sampled == true &&
          transaction.get_baggage.serialize == rust["trace_propagation_headers"]["baggage"] && transaction.status == "ok",
          "E: the worker's transaction continues Rust's trace: #{transaction&.to_h.inspect}"
    check AiTranslation.find(rust.dig("args", 3, "translation_id")).completed?, "E: the worker completed Rust's row"

    rust_traces = [ rust, rust_out, generated ].map { |job| job["trace_propagation_headers"]["sentry-trace"].split("-").first }
    rails_trace, rails_span = rails["trace_propagation_headers"]["sentry-trace"].split("-")
    sent = wait_for_transactions { |events| events.any? { |e| e.dig("contexts", "trace", "trace_id") == trace && e.dig("contexts", "trace", "op") == "queue.process" } &&
                                            events.any? { |e| e.dig("contexts", "trace", "trace_id") == rails_trace } }
    request = sent.find { |e| e.dig("contexts", "trace", "trace_id") == rails_trace }
    check request.dig("contexts", "trace", "op") == "http.server" &&
          request["spans"].any? { |sp| sp["span_id"] == rails_span && sp["op"] == "view.process_action.action_controller" },
          "E: Rails' job names its request's controller span"
    check sent.none? { |e| rust_traces.include?(e.dig("contexts", "trace", "trace_id")) && e.dig("contexts", "trace", "op") == "http.server" },
          "E: Rust answered (no request transaction for its traces)"
  end

  # G. The uploads: Rails reads what Rust wrote, and writes the same itself.
  def uploads_by_rust
    files = Rails.root.join("rust/fixtures/pdf_text/files")
    user, = user("g", document_ai_count: 1)
    [ [ "prawn-helvetica.pdf", nil ], [ "reportlab-forms.pdf", RAILS ] ].each do |name, headers|
      path = files.join(name)
      res = upload(user, "/cv-import", path, headers: headers || {})
      check res.code == "200", "G: import #{name}: #{res.code} #{res.body}"
      import = CvImport.find(JSON.parse(res.body)["id"])
      expected = CvPdfImportService.new(path.to_s).parse
      check import.extracted_text == expected[:text] && import.detected_language == expected[:language] && import.pending? &&
            import.original_filename == "سيرة #{name}" && import.valid?, "G: Rails reads the import #{import.attributes.except('extracted_text')}"
      job = queued_jobs.find { |j| j["class"] == "CvImportJob" && j["args"] == [ import.id ] } or check(false, "G: no CvImportJob for #{name}")
      check Sidekiq::Client.new.send(:normalize_item, job.merge("class" => CvImportJob)).keys - %w[trace_propagation_headers enqueued_at] ==
            job.keys - %w[trace_propagation_headers enqueued_at], "G: the import job's keys"
    end
    stored = CvImport.where(user_id: user.id).order(:id).map { |i| JSON.parse(i.extracted_text_before_type_cast)["h"].keys }
    check stored == [ %w[iv at c] ] * 2, "G: the stored messages (deflated) #{stored}"
    check user.reload.document_ai_count == 3 && Rails.cache.read("rate-limit:cv_imports:cv-import:#{user.id}") == 2, "G: counter and limit"
    rust, rails = CvImport.where(user_id: user.id).order(:id).to_a
    same = ->(row) { row.attributes.except("id", "extracted_text", "created_at", "updated_at", "original_filename", "detected_language") }
    check same.(rust) == same.(rails), "G: Rust's and Rails' imports #{same.(rust)} / #{same.(rails)}"

    # CvImportJob completes Rust's import.
    AiModel.singleton_class.alias_method(:cross_check_import_complete, :complete)
    AiModel.define_singleton_method(:complete) { |**| Reply.new({ complete_name: "Khalid" }.to_json, Tokens.new(1, 1)) }
    CvImportJob.new.perform(rust.id)
    check rust.reload.completed?, "G: CvImportJob on Rust's import: #{rust.status} #{rust.error_message}"
    AiModel.singleton_class.alias_method(:complete, :cross_check_import_complete)

    [ [ "chrome-cv_en.pdf", nil ], [ "reportlab-helvetica.pdf", RAILS ] ].each do |name, headers|
      path = files.join(name)
      res = upload(user, "/cv-analysis.json", path, fields: { "target_job" => "Data <Eng>", "target_industry" => "", "language" => "en" },
                                                     headers: headers || {})
      check res.code == "200", "G: analysis #{name}: #{res.code} #{res.body}"
      analysis = CvAnalysis.find(JSON.parse(res.body)["analysis_id"])
      check analysis.extracted_text == LinkedinPdfParserService.new(path.to_s).parse && analysis.pending? && analysis.valid? &&
            analysis.target_job == "Data <Eng>" && analysis.target_industry.nil? && analysis.language == "en",
            "G: Rails reads the analysis #{analysis.attributes.except('extracted_text')}"
      queued_jobs.find { |j| j["class"] == "CvAnalysisJob" && j["args"] == [ analysis.id ] } or check(false, "G: no CvAnalysisJob for #{name}")
    end
    rust, rails = CvAnalysis.where(user_id: user.id).order(:id).to_a
    same = ->(row) { row.attributes.except("id", "extracted_text", "created_at", "updated_at", "original_filename") }
    check same.(rust) == same.(rails), "G: Rust's and Rails' analyses #{same.(rust)} / #{same.(rails)}"
    check user.reload.document_ai_count == 5, "G: the counter after the analyses"
  end

  def upload(user, path, file, fields: {}, headers: {})
    boundary = "----WebKitFormBoundary#{SecureRandom.hex(8)}"
    body = +"".b
    fields.each { |k, v| body << "--#{boundary}\r\nContent-Disposition: form-data; name=\"#{k}\"\r\n\r\n#{v}\r\n".b }
    body << "--#{boundary}\r\nContent-Disposition: form-data; name=\"pdf_file\"; filename=\"سيرة #{file.basename}\"\r\n".b
    body << "Content-Type: application/pdf\r\n\r\n".b << File.binread(file) << "\r\n--#{boundary}--\r\n".b
    post(user, path, body, headers: headers, accept: path.end_with?(".json") ? "application/json" : "*/*",
                           type: "multipart/form-data; boundary=#{boundary}")
  end

  def sentry?
    ENV["AI_WRITES_CROSS_CHECK_SENTRY_ENVELOPES"].present?
  end

  # The job's `trace_propagation_headers` must be what sentry-ruby gives a request transaction with
  # the job's trace id, as CaptureExceptions starts it (the path, source url, this sampler).
  def check_trace_headers(job, path, user_agent, what)
    headers = job["trace_propagation_headers"]
    trace, span, = headers["sentry-trace"].to_s.split("-")
    check trace.to_s.match?(/\A\h{12}4\h{3}[89ab]\h{15}\z/) && span.to_s.match?(/\A\h{16}\z/), "#{what}: trace ids #{headers.inspect}"
    transaction = Sentry::Transaction.new(trace_id: trace, name: path, source: :url, op: "http.server")
    transaction.set_initial_sample_decision(sampling_context: { parent_sampled: nil, env: { "PATH_INFO" => path, "HTTP_USER_AGENT" => user_agent } })
    expected = { "sentry-trace" => "#{trace}-#{span}-#{transaction.sampled ? 1 : 0}", "baggage" => transaction.get_baggage.serialize }
    check headers.to_a == expected.to_a, "#{what}: #{headers.inspect}, sentry-ruby gives #{expected.inspect}"
  end

  # The transactions the sink has received once `ready` holds (10 seconds at most).
  def wait_for_transactions(&ready)
    events = []
    file = ENV["AI_WRITES_CROSS_CHECK_SENTRY_ENVELOPES"]
    50.times do
      events = File.exist?(file) ? File.read(file).each_line.filter_map { |line| JSON.parse(line) rescue nil } : []
      events = events.select { |e| e.is_a?(Hash) && e["type"] == "transaction" }
      return events if ready.(events)
      sleep 0.2
    end
    check false, "E: the sink got #{events.map { |e| e["contexts"]&.dig("trace")&.values_at("op", "trace_id") }.inspect}"
  end

  # AiTranslationJob as Rails' Sidekiq worker runs it (with sentry-sidekiq's server middleware when
  # Sentry is on), the AI reply stubbed. Returns the worker's transaction, if any.
  def run_translation(job)
    reply = Reply.new({ english_text: "Software developer with ten years of experience.", skills_extracted: [], translation_notes: "" }.to_json,
                      Tokens.new(10, 20))
    AiModel.singleton_class.alias_method(:cross_check_complete, :complete)
    AiModel.define_singleton_method(:complete) { |**| reply }
    worker = AiTranslationJob.new
    worker.jid = job["jid"]
    unless sentry?
      worker.perform(*job["args"])
      return nil
    end

    transaction = nil
    Sentry::Sidekiq::SentryContextServerMiddleware.new.call(worker, job, "default") do
      transaction = Sentry.get_current_scope.get_span
      worker.perform(*job["args"])
    end
    transaction
  ensure
    AiModel.singleton_class.alias_method(:complete, :cross_check_complete)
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

  def post(user, path, body, headers: {}, accept: "text/html", type: "application/x-www-form-urlencoded", method: Net::HTTP::Post)
    session = { "session_id" => SecureRandom.hex(16), "warden.user.user.key" => [ [ user.id ], user.authenticatable_salt ],
                "_csrf_token" => Base64.urlsafe_encode64(SecureRandom.random_bytes(32), padding: false) }
    real = Base64.urlsafe_decode64(session["_csrf_token"])
    raw = OpenSSL::HMAC.digest("SHA256", real, "!real_csrf_token")
    pad = SecureRandom.random_bytes(32)
    token = Base64.urlsafe_encode64(pad + pad.bytes.zip(raw.bytes).map { |a, b| (a ^ b).chr }.join, padding: false)
    req = method.new(path)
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
