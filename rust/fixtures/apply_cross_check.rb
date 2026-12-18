# frozen_string_literal: true

# Seera Apply's jobs in the Rust worker (`seera worker`, rust/app/src/worker/apply/) against
# Rails', run by rust/fixtures/apply-cross-check through `rust/rails-server --runner`. Every job
# board is a local fake (start_board): Rails' fetchers and question readers are pointed at it here,
# the worker through SEERA_APPLY_BOARD_URL; no real board is ever asked. The model is a local fake
# Bedrock (never AWS) answering by system prompt.
#
# Each step runs twice on the same rows: Rails' perform_now inside a transaction that is rolled
# back (its perform_laters caught, not pushed), then the Rust worker's run of the same job, started
# with the next class's switch at `original` so its follow-on job lands in Rails' queue (and is
# compared) instead of running. Both must leave the same rows, ask the boards and the model the
# same requests and enqueue the same jobs:
#
#   1. FetchPostingsJob: employers.yml (a test copy) seeded, each feed read (one answers 404),
#      postings upserted with city, country and apply email, MatchJob enqueued.
#   2. MatchJob: the user's candidates scored in one batch, matches and AI counters written,
#      QueueJob enqueued.
#   3. QueueJob: preparing applications for the good matches (browser first, the manual one last),
#      one PrepareJob each.
#   4. PrepareJob: questions read from the board, the tailored summary, answers, the CV PDF (as a
#      reader sees it), needs_approval for a first application, unsupported for a manual one.
#   5. DispatchJob: one SendJob per user, approved first, none for a user already sending.
#   6. SendJob: an approved Greenhouse application sent through headless Chromium (CHROMIUM_PATH, or
#      Playwright's under /opt/pw-browsers; skipped without one) on the fake board's copy of the
#      form: the same claim, disclosure, click mark, confirmation, proof (a JPEG) and free-use charge,
#      and the same fields submitted (the confirmation page's query).
#
# Everything it writes is under @apply.rust.test and the test employers, removed first and last.
require "socket"
require "tmpdir"

module ApplyCrossCheck
  DOMAIN = "apply.rust.test"
  EMPLOYERS = Rails.root.join("rust/fixtures/apply_employers.yml")
  ATS = Rails.root.join("test/fixtures/files/ats")
  FORMS = Rails.root.join("test/fixtures/files/ats_forms")
  IDENTIFIERS = %w[acme gone gulflever dunes oasis khobar desert paused-co].freeze
  AI_ENV = { "AI_PROVIDER" => "bedrock", "AI_MODEL" => "us.amazon.nova-lite-v1:0",
             "AI_STRONG_MODEL" => "us.anthropic.claude-haiku-4-5-20251001-v1:0", "AWS_REGION" => "us-east-1",
             "AWS_ACCESS_KEY_ID" => "AKIDAPPLYCHECK", "AWS_SECRET_ACCESS_KEY" => "not-a-secret",
             "JEV_API_KEY" => "jev-not-a-secret" } # rubocop:disable Style/MutableConstant
  SWITCH = ->(job) { RustJobRouting.switch("JobApplications::#{job}") }

  module_function

  def run
    @failures = []
    @captured = nil
    redis_flush!
    cleanup!
    @active_before = JobApplications::Employer.where(active: true).ids
    @board = Queue.new
    board = "http://127.0.0.1:#{start_board}"
    @bedrock = Queue.new
    bedrock = "http://127.0.0.1:#{start_bedrock}"
    AI_ENV.merge!("AWS_ENDPOINT_URL_BEDROCK_RUNTIME" => bedrock, "JEV_API_BASE" => bedrock, "SEERA_APPLY_BOARD_URL" => board)
    AI_ENV.each { |k, v| ENV[k] = v }
    RubyLLM.configure do |config|
      config.bedrock_api_key = AI_ENV["AWS_ACCESS_KEY_ID"]
      config.bedrock_secret_key = AI_ENV["AWS_SECRET_ACCESS_KEY"]
      config.bedrock_region = AI_ENV["AWS_REGION"]
      config.bedrock_api_base = bedrock
      config.typesafe_api_key = AI_ENV["JEV_API_KEY"]
      config.typesafe_api_base = bedrock
    end
    point_rails_at(board)
    seed!
    ENV["SEERA_APPLY_TESTERS"] = "#{user.email},other@#{DOMAIN}"
    begin
      Dir.mktmpdir("apply-cross-check") do |root|
        write_root(root)
        ActiveRecord::Base.uncached do
          check_fetch(root)
          check_match(root)
          check_queue(root)
          check_prepare(root)
          check_dispatch(root)
          check_send(root)
        end
      end
    ensure
      cleanup!
      # The seeder deactivated every employer not in the test file.
      JobApplications::Employer.where(id: @active_before).update_all(active: true)
      redis_flush!
    end
    if @failures.empty?
      puts "apply cross-check: ok"
    else
      puts @failures.map { |f| "FAIL #{f}" }
      exit 1
    end
  end

  def expect(name, ok, detail = nil)
    if ok
      puts "ok   #{name}"
    else
      @failures << "#{name}#{" (#{detail.to_s[0, 1500]})" if detail}"
    end
  end

  def redis_flush!
    Sidekiq.redis do |r|
      r.del("queues", "retry", "dead", "schedule", "seera_apply:browser")
      r.keys("queue:*").each { |key| r.del(key) }
    end
  end

  # Rails' fetchers and question readers ask the fake board: https://<host>/<path> becomes
  # <board>/<host>/<path>, as the worker's SEERA_APPLY_BOARD_URL does. The seeder reads the test
  # employers.yml, as the worker does from its root. Its perform_laters are caught while @captured is set.
  def point_rails_at(board)
    rewrite = lambda do |req|
      uri = req.uri
      moved = req.class.new(URI("#{board}/#{uri.host}#{uri.request_uri}"))
      req.each_header { |k, v| moved[k] = v unless k == "host" }
      moved.body = req.body
      moved
    end
    JobApplications::Fetchers::Base.prepend(Module.new do
      private define_method(:request) { |req| super(rewrite.call(req)) }
    end)
    JobApplications::Submitters::Base.singleton_class.prepend(Module.new do
      private define_method(:request) { |req, accept:| super(rewrite.call(req), accept:) }
    end)
    JobApplications::Submitters::Greenhouse.prepend(Module.new do
      define_method(:form_url) { URI(super()).then { |uri| "#{board}/#{uri.host}#{uri.request_uri}" } }
      define_method(:allowlist) { super() + [ %r{\A#{Regexp.escape(board)}/} ] }
    end)
    JobApplications::EmployerSeeder.singleton_class.prepend(Module.new do
      def call(_path = nil) = super(EMPLOYERS)
    end)
    check = self
    ActiveJob::Base.singleton_class.prepend(Module.new do
      define_method(:perform_later) do |*args|
        captured = check.instance_variable_get(:@captured)
        return super(*args) unless captured

        captured << [ name, args ]
        true
      end
    end)
  end

  # The worker's root: the code it pins and reads (packs with the test employers.yml, the
  # dead-job reporter, the PDF fonts), no credentials.
  def write_root(root)
    FileUtils.mkdir_p(File.join(root, "packs/job_applications/config"))
    Dir.children(Rails.root.join("packs")).each do |pack|
      next if pack == "job_applications"

      File.symlink(Rails.root.join("packs", pack).to_s, File.join(root, "packs", pack))
    end
    File.symlink(Rails.root.join("packs/job_applications/app").to_s, File.join(root, "packs/job_applications/app"))
    FileUtils.cp(EMPLOYERS, File.join(root, "packs/job_applications/config/employers.yml"))
    File.symlink(Rails.root.join("app").to_s, File.join(root, "app"))
    File.symlink(Rails.root.join("vendor").to_s, File.join(root, "vendor"))
  end

  # The worker with the given classes' switches at original, for one step.
  def with_worker(root, original: [], chromium: "/nonexistent")
    bin = ENV.fetch("SEERA_BIN", Rails.root.join("rust/app/target/release/seera").to_s)
    env = { "SEERA_RUST_WORKER" => "on", "SEERA_ROOT" => root, "SIDEKIQ_CONCURRENCY" => "2",
            "SEERA_APPLY_TESTERS" => ENV["SEERA_APPLY_TESTERS"], "SEERA_APPLY_ENABLED" => "false",
            "CHROMIUM_PATH" => chromium }.merge(AI_ENV)
    original.each { |job| env[SWITCH.call(job)] = "original" }
    log = ENV.fetch("APPLY_CROSS_CHECK_LOG", File::NULL)
    pid = Process.spawn(env, bin, "worker", out: [ log, "a" ], err: [ log, "a" ])
    sleep 1
    abort "the Rust worker did not start (#{log})" unless Process.waitpid(pid, Process::WNOHANG).nil?
    begin
      yield
    ensure
      Process.kill("TERM", pid)
      Process.wait(pid)
    end
  end

  def with_worker_on
    previous = ENV["SEERA_RUST_WORKER"]
    ENV["SEERA_RUST_WORKER"] = "on"
    yield
  ensure
    ENV["SEERA_RUST_WORKER"] = previous
  end

  def wait_until(timeout: 30)
    deadline = Time.now + timeout
    until (value = yield)
      return nil if Time.now > deadline

      sleep 0.1
    end
    value
  end

  def drain(queue)
    items = []
    items << queue.pop until queue.empty?
    items
  end

  # Rails' run, rolled back: [state, jobs it enqueued, board requests, model requests].
  def rails_run(state)
    drain(@board)
    drain(@bedrock)
    result = nil
    ActiveRecord::Base.transaction do
      @captured = []
      begin
        yield
      ensure
        jobs = @captured
        @captured = nil
      end
      result = [ state.call, described(jobs) ]
      raise ActiveRecord::Rollback
    end
    result + [ requests(drain(@board)), requests(drain(@bedrock)) ]
  end

  # The worker's run: [state, jobs it left in Rails' queues, board requests, model requests].
  def rust_run(state, done)
    drain(@board)
    drain(@bedrock)
    with_worker_on { yield }
    ok = wait_until(timeout: 60) { done.call }
    sleep 0.5
    jobs = Sidekiq.redis { |r| r.smembers("queues") }.reject { |q| q.start_with?("rust_") }.flat_map do |q|
      Sidekiq.redis { |r| r.lrange("queue:#{q}", 0, -1) }.map { |json| Sidekiq.load_json(json) }
    end
    left = Sidekiq.redis { |r| r.smembers("queues") }.select { |q| q.start_with?("rust_") }.sum { |q| Sidekiq.redis { |r| r.llen("queue:#{q}") } }
    failed = Sidekiq.redis { |r| r.zrange("retry", 0, -1) + r.zrange("dead", 0, -1) }
    redis_flush!
    [ state.call, described(jobs.map { |j| [ j["wrapped"], j["args"][0]["arguments"], j["queue"] ] }),
      requests(drain(@board)), requests(drain(@bedrock)), ok && left.zero? && failed.empty?, failed ]
  end

  # Jobs as compared: class, arguments with application ids as their postings' external ids, queue.
  def described(jobs)
    jobs.map do |klass, args, queue|
      klass = klass.to_s
      queue ||= klass.constantize.queue_name
      args = args.map { |a| a.is_a?(Integer) && klass.end_with?("PrepareJob", "SendJob") ? external_id(a) : a }
      [ klass, args, queue.to_s.delete_prefix("rust_") ]
    end.sort_by(&:inspect)
  end

  def external_id(application_id)
    JobApplications::Application.find_by(id: application_id)&.posting&.external_id || "missing #{application_id}"
  end

  def requests(list)
    list.reject { |r| r[:path].end_with?("/favicon.ico") }.map { |r| [ r[:method], r[:path], r[:body].to_s.empty? ? nil : JSON.parse(r[:body]) ] }.sort_by(&:inspect)
  end

  def compare(step, rails, rust)
    state, jobs, board, model = rails
    expect("#{step}: Rails' run changes something", state != @before, state.inspect)
    expect("#{step}: the Rust worker ran it without failing", rust[4], rust[5].inspect)
    expect("#{step}: the same rows", rust[0] == state, diff(state, rust[0]))
    expect("#{step}: the same jobs enqueued", rust[1] == jobs, [ jobs, rust[1] ].inspect)
    expect("#{step}: the same board requests", rust[2] == board, [ board, rust[2] ].inspect)
    expect("#{step}: the same model requests", rust[3] == model, [ model, rust[3] ].inspect)
  end

  def diff(a, b)
    return [ a, b ].inspect unless a.is_a?(Hash) && b.is_a?(Hash)

    (a.keys | b.keys).reject { |k| a[k] == b[k] }.map { |k| "#{k}: #{a[k].inspect[0, 600]} vs #{b[k].inspect[0, 600]}" }.join("; ")
  end

  # The seeded user, the other user (dispatch only) and their CV, preference and profile.
  def user = User.find_by!(email: "seeker@#{DOMAIN}")

  def seed!
    seeker = User.create!(email: "seeker@#{DOMAIN}", password: SecureRandom.hex(16), name: "Sara Ali")
    # Explicit ids: the recording's seeded résumé rows sit above these tables' sequences.
    id = 4_200_000_000
    resume = Resume.create!(id:, user: seeker, complete_name: "Sara Ali", email: "sara@example.com", phone_number: "0501234567",
                            city: "Riyadh", country: "Saudi Arabia", professional_summary: "Product manager.", is_draft: false)
    resume.work_experiences.create!(id:, job_title: "Product Manager", company: "Acme & Co", start_date: "2021-03",
                                    is_current: true, responsibilities: "Owned the roadmap\nShipped payments\n")
    resume.skills.create!(id:, category: "Technical", skill_names: [ "SQL", "Python" ])
    resume.educations.create!(id:, degree: "BSc", institution: "KSU", start_date: "2014-09", end_date: "2018-06")
    resume.languages.create!(id:, language: "Arabic", proficiency: "Native")
    JobApplications::Preference.create!(user: seeker, titles: [ "Product Manager", "Engineer", "Business Partner", "Accountant" ],
                                        cities: %w[riyadh dammam])
    profile(seeker)
    other = User.create!(email: "other@#{DOMAIN}", password: SecureRandom.hex(16), name: "Omar")
    profile(other)
  end

  def profile(user)
    JobApplications::Profile.create!(user:, nationality: "Saudi", visa_status: "saudi_citizen", notice_period: "one_month",
                                     phone: "+966 500000000", linkedin_url: "https://www.linkedin.com/in/sara", state: "on",
                                     consent_version: JobApplications::CONSENT_VERSION, consented_at: Time.current)
  end

  def users = User.where("email LIKE ?", "%@#{DOMAIN}").ids

  def employers = JobApplications::Employer.where(identifier: IDENTIFIERS)

  # 1. FetchPostingsJob.
  def fetch_state
    {
      "employers" => employers.order(:ats, :identifier).map do |e|
        [ e.ats, e.identifier, e.name, e.host, e.site, e.country, e.verified, e.active, e.last_error, e.last_fetched_at.present? ]
      end,
      "others active" => JobApplications::Employer.where.not(identifier: IDENTIFIERS).where(active: true).ids.sort,
      "postings" => JobApplications::Posting.where(employer_id: employers.select(:id)).includes(:employer)
        .sort_by { |p| [ p.employer.identifier, p.external_id ] }.map do |p|
          [ p.employer.identifier, p.external_id, p.title, p.location, p.country, p.city, p.url, p.apply_url, p.apply_email,
            p.description, p.posted_at&.to_i&./(600), p.fetched_at.present?, p.closed_at.present? ]
        end
    }
  end

  def check_fetch(root)
    @before = fetch_state
    rails = rails_run(method(:fetch_state)) { JobApplications::FetchPostingsJob.perform_now }
    rust = nil
    with_worker(root, original: %w[MatchJob]) do
      rust = rust_run(method(:fetch_state), -> { queue_has?("default", "JobApplications::MatchJob") }) do
        JobApplications::FetchPostingsJob.perform_later
      end
    end
    compare("1 fetch", rails, rust)
    expect("1 fetch: Gulf postings kept", rust[0]["postings"].size >= 5, rust[0]["postings"].size)
    expect("1 fetch: a 404 feed noted on its employer", rust[0]["employers"].any? { |e| e[1] == "gone" && e[8].to_s.include?("HTTP 404") })
  end

  def queue_has?(queue, klass)
    Sidekiq.redis { |r| r.lrange("queue:#{queue}", 0, -1) }.any? { |json| Sidekiq.load_json(json)["wrapped"] == klass }
  end

  # 2. MatchJob.
  def match_state
    {
      "matches" => JobApplications::Match.where(user_id: users).includes(:posting).map { |m| [ m.posting.external_id, m.score, m.score_reason ] }.sort,
      "usage" => JobApplications::AiUsage.where(user_id: users).order(:day).pluck(:day, :scores, :packs)
    }
  end

  def check_match(root)
    @before = match_state
    rails = rails_run(method(:match_state)) { JobApplications::MatchJob.perform_now }
    rust = nil
    with_worker(root, original: %w[QueueJob]) do
      rust = rust_run(method(:match_state), -> { queue_has?("default", "JobApplications::QueueJob") }) do
        JobApplications::MatchJob.perform_later
      end
    end
    compare("2 match", rails, rust)
  end

  # 3. QueueJob.
  def applications_state
    JobApplications::Application.where(user_id: users).includes(:posting, :documents).map do |a|
      [ a.user.email, a.posting.external_id, a.status, a.channel, a.approval_required, a.approved_at.present?, a.questions, a.answers,
        a.missing, a.summary, a.cover_letter, a.hold, a.error_code, a.attempts,
        a.documents.sort_by(&:kind).map { |d| [ d.kind, d.content_type, d.filename, d.kind == "cv_pdf" ? pdf_runs(d.data) : d.byte_size ] } ]
    end.sort_by(&:inspect)
  end

  def queue_state = { "applications" => applications_state, "usage" => match_state["usage"] }

  def check_queue(root)
    @before = queue_state
    rails = rails_run(method(:queue_state)) { JobApplications::QueueJob.perform_now(user.id) }
    rust = nil
    with_worker(root, original: %w[PrepareJob]) do
      rust = rust_run(method(:queue_state), -> { queue_has?("default", "JobApplications::PrepareJob") }) do
        JobApplications::QueueJob.perform_later(user.id)
      end
    end
    compare("3 queue", rails, rust)
    channels = rust[0]["applications"].map { |a| a[3] }
    expect("3 queue: browser and manual applications", channels.sort == %w[browser manual manual], channels.inspect)
  end

  # 4. PrepareJob, for every preparing application.
  def check_prepare(root)
    @before = queue_state
    ids = JobApplications::Application.where(user_id: users, status: "preparing").order(:id).ids
    rails = rails_run(method(:queue_state)) { ids.each { |id| JobApplications::PrepareJob.perform_now(id) } }
    rust = nil
    with_worker(root, original: %w[SendJob]) do
      rust = rust_run(method(:queue_state), -> { !JobApplications::Application.exists?(id: ids, status: "preparing") }) do
        ids.each { |id| JobApplications::PrepareJob.perform_later(id) }
      end
    end
    compare("4 prepare", rails, rust)
    statuses = rust[0]["applications"].map { |a| a[2] }
    expect("4 prepare: first applications wait for approval, the manual one is unsupported",
           statuses.include?("needs_approval") && rust[0]["applications"].any? { |a| a[12] == "unsupported" }, statuses.inspect)
    expect("4 prepare: a CV PDF a reader can read", rust[0]["applications"].any? { |a| a[14].any? { |d| d[0] == "cv_pdf" && d[3].present? } })
  end

  def pdf_runs(data)
    PDF::Reader.new(StringIO.new(data)).pages.map do |page|
      page.runs.map { |r| [ r.text, r.x.round(2), r.y.round(2), r.font_size.round(2) ] }
    end
  rescue StandardError => e
    "#{e.class}: #{e.message}"
  end

  # 5. DispatchJob: the seeker's rows queued, all but the first approved; the other user
  # already sending one and with another queued.
  def check_dispatch(root)
    seeker = JobApplications::Application.where(user: user).order(:id).to_a
    seeker.each_with_index do |a, i|
      a.update_columns(status: "queued", approved_at: (i.zero? ? nil : Time.current - i.minutes))
    end
    other = User.find_by!(email: "other@#{DOMAIN}")
    posting = JobApplications::Posting.where(employer_id: employers.select(:id)).order(:id).first
    second = JobApplications::Posting.where(employer_id: employers.select(:id)).order(:id).second
    JobApplications::Application.create!(user: other, posting:, status: "sending", channel: "browser")
    JobApplications::Application.create!(user: other, posting: second, status: "queued", channel: "browser")
    @before = queue_state
    rails = rails_run(method(:queue_state)) { JobApplications::DispatchJob.perform_now }
    rust = nil
    with_worker(root, original: %w[SendJob]) do
      rust = rust_run(method(:queue_state), -> { queue_has?("apply_browser", "JobApplications::SendJob") }) do
        JobApplications::DispatchJob.perform_later
      end
    end
    # Dispatch writes no rows: Rails' run leaves the state as it was.
    @before = nil
    compare("5 dispatch", rails, rust)
    expect("5 dispatch: one SendJob, the seeker's approved row", rust[1].size == 1, rust[1].inspect)
  end

  # 6. SendJob.
  def send_state(id)
    a = JobApplications::Application.find(id)
    {
      "application" => [ a.status, a.hold, a.error_code, a.attempts, a.claimed_at.present?, a.submit_clicked_at.present?,
                         a.sent_at.present?, a.charge, a.confirmation ],
      "documents" => a.documents.order(:kind).map { |d| [ d.kind, d.content_type, d.filename, d.data.to_s.b[0, 2] ] },
      "disclosures" => JobApplications::Disclosure.where(application_id: id).order(:id)
        .pluck(:employer_name, :channel, :recipient, :data_categories, :consent_version, :outcome),
      "free uses" => User.where(id: users).order(:id).pluck(:job_applications_count),
      "ledger" => CreditLedgerEntry.where(user_id: users).order(:id).pluck(:amount, :reason, :idempotency_key)
    }
  end

  def check_send(root)
    chromium = ENV["CHROMIUM_PATH"].presence || Dir["/opt/pw-browsers/chromium-*/chrome-linux64/chrome"].max
    unless chromium && File.executable?(chromium)
      puts "skip 6 send: no Chromium (set CHROMIUM_PATH)"
      return
    end
    ENV["CHROMIUM_PATH"] = chromium
    app = JobApplications::Application.where(user: user, channel: "browser").order(:id).first
    JobApplications::Application.where(user: user).where.not(id: app.id).update_all(status: "skipped")
    app.update_columns(status: "queued", approved_at: Time.current, hold: nil, error_code: nil)
    state = -> { send_state(app.id) }
    @before = state.call
    rails = rails_run(state) { JobApplications::SendJob.perform_now(app.id) }
    rust = nil
    with_worker(root, chromium:) do
      rust = rust_run(state, -> { !%w[queued sending].include?(app.reload.status) }) do
        JobApplications::SendJob.perform_later(app.id)
      end
    end
    compare("6 send", rails, rust)
    sent = rust[0]
    expect("6 send: sent, charged as a free use, with a JPEG proof",
           sent["application"][0] == "sent" && sent["application"][7] == "free" &&
             sent["documents"].any? { |d| d[0] == "proof" && d[3] == "\xFF\xD8".b }, sent.inspect)
  end

  # A fake job board: records each request; answers from the ATS fixtures by host and path.
  def start_board
    server = TCPServer.new("127.0.0.1", 0)
    Thread.new do
      loop do
        client = server.accept
        Thread.new(client) do |c|
          line = c.gets
          headers = {}
          while (h = c.gets) && h != "\r\n"
            name, value = h.split(":", 2)
            headers[name.downcase] = value.strip
          end
          body = c.read(headers["content-length"].to_i)
          method, path = line.split
          @board << { method:, path:, body: }
          status, type, reply = board_reply(path, body)
          c.write("HTTP/1.1 #{status} X\r\nContent-Type: #{type}\r\nContent-Length: #{reply.bytesize}\r\nConnection: close\r\n\r\n#{reply}")
          c.close
        rescue StandardError => e
          warn "board: #{e.class}: #{e.message}"
        end
      end
    end
    server.addr[1]
  end

  def board_reply(path, body)
    json = ->(name) { [ 200, "application/json", ATS.join("#{name}.json").read ] }
    form = ->(name) { [ 200, name.end_with?(".html") ? "text/html" : "application/json", FORMS.join(name).read ] }
    case path
    when %r{\A/boards-api\.greenhouse\.io/v1/boards/acme/jobs\?content=true\z} then json.call("greenhouse")
    when %r{\A/job-boards\.greenhouse\.io/embed/job_app\?for=acme&token=[^&]+\z} then form.call("greenhouse_form.html")
    when %r{\A/job-boards\.greenhouse\.io/embed/greenhouse_confirmation\.html(\?|\z)} then form.call("greenhouse_confirmation.html")
    when %r{\A/boards-api\.greenhouse\.io/v1/boards/acme/jobs/[^/?]+\?questions=true\z} then form.call("greenhouse_questions.json")
    when %r{\A/api\.lever\.co/v0/postings/gulflever\?mode=json\z} then json.call("lever")
    when %r{\A/jobs\.lever\.co/gulflever/[^/]+/apply\z} then form.call("lever_form.html")
    when %r{\A/api\.ashbyhq\.com/posting-api/job-board/dunes\?} then json.call("ashby")
    when %r{\A/jobs\.ashbyhq\.com/api/non-user-graphql} then form.call("ashby_questions.json")
    when %r{\A/apply\.workable\.com/api/v1/widget/accounts/oasis\?details=true\z} then json.call("workable_widget")
    when %r{\A/apply\.workable\.com/api/v1/accounts/oasis/jobs/[^/]+/form\z} then form.call("workable_questions.json")
    when %r{\A/api\.smartrecruiters\.com/v1/companies/khobar/postings\?limit=100&offset=0\z} then json.call("smartrecruiters_page1")
    when %r{\A/api\.smartrecruiters\.com/v1/companies/khobar/postings\?limit=100&offset=100\z} then json.call("smartrecruiters_page2")
    when %r{\A/desert\.wd3\.myworkdayjobs\.com/wday/cxs/desert/Careers/jobs\z}
      JSON.parse(body.to_s)["offset"].to_i.zero? ? json.call("workday_page1") : json.call("workday_page2")
    else [ 404, "text/plain", "not found" ]
    end
  end

  # A fake Bedrock Converse (and Jev): records every request, answers by the system prompt.
  def start_bedrock
    server = TCPServer.new("127.0.0.1", 0)
    Thread.new do
      loop do
        client = server.accept
        Thread.new(client) do |c|
          line = c.gets
          headers = {}
          while (h = c.gets) && h != "\r\n"
            name, value = h.split(":", 2)
            headers[name.downcase] = value.strip
          end
          body = c.read(headers["content-length"].to_i)
          path = line.split[1]
          @bedrock << { method: "POST", path:, body: }
          jev = { "answers" => { "good" => { "noul" => 0.9 } }, "model" => "jev-1" }.to_json
          reply = path == "/v1/systemone" ? jev : converse(model_reply(JSON.parse(body)))
          c.write("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: #{reply.bytesize}\r\nConnection: close\r\n\r\n#{reply}")
          c.close
        rescue StandardError => e
          warn "bedrock: #{e.class}: #{e.message}"
        end
      end
    end
    server.addr[1]
  end

  SCORES = { "Senior Product Manager" => 9, "HR Business Partner" => 8, "Accountant" => 8, "Process Engineer" => 5 }.freeze

  def model_reply(request)
    system = Array(request["system"]).map { |s| s["text"] }.join
    user = request.dig("messages", 0, "content", 0, "text").to_s
    if system.include?("You rate how well")
      jobs = JSON.parse(user[/Jobs:\n(.*)\z/m, 1])
      { scores: jobs.map { |j| { posting_id: j["posting_id"], score: SCORES.fetch(j["title"], 3), reason: "Fits  #{j['title']}." } } }.to_json
    elsif system.include?('{"answers"')
      questions = JSON.parse(user[/Questions:\n(.*)\z/m, 1])
      { answers: questions.map { |q| { id: q["id"], value: q["options"].first || "Yes" } } }.to_json
    elsif system.include?("cover letter")
      "I would like to join the team. I have owned product roadmaps and shipped payments."
    else
      "Product manager who owns roadmaps and ships payments."
    end
  end

  def converse(text)
    { "output" => { "message" => { "role" => "assistant", "content" => [ { "text" => text } ] } },
      "stopReason" => "end_turn", "usage" => { "inputTokens" => 100, "outputTokens" => 50, "totalTokens" => 150 } }.to_json
  end

  def cleanup!
    ids = users
    JobApplications::Application.where(user_id: ids).find_each(&:destroy)
    [ JobApplications::Match, JobApplications::AiUsage, JobApplications::Preference, JobApplications::Profile ].each do |model|
      model.where(user_id: ids).delete_all
    end
    Resume.where(user_id: ids).destroy_all
    employers.find_each do |employer|
      postings = JobApplications::Posting.where(employer_id: employer.id)
      JobApplications::Application.where(posting_id: postings.select(:id)).find_each(&:destroy)
      JobApplications::Match.where(posting_id: postings.select(:id)).delete_all
      postings.delete_all
      employer.delete
    end
    User.where(id: ids).destroy_all
  end
end

ApplyCrossCheck.run
