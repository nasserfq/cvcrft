# frozen_string_literal: true

# The Coach and Seera Apply fixtures of the Rust port's recording (rust/README.md, Coach and
# Seera Apply): three testers (COACH_TESTERS and SEERA_APPLY_TESTERS name them in
# rust/rails-server, so the flags stay off for everyone else), their résumés, coach chats with
# encrypted messages, a Seera Apply profile and preference, all with fixed ids and timestamps.
#
#   rust/rails-server --runner rust/fixtures/seed_coach.rb                 seed (bin/rust-record does)
#   rust/rails-server --runner rust/fixtures/seed_coach.rb --inputs FILE   write the requests
#
# Runs after rust/fixtures/seed.rb, whose Arabic user (not a tester) gets Rails' 404 on these
# pages. Seeding again replaces the same rows. Messages go through the model, so `content` is
# encrypted as Rails encrypts it (a new IV each time; the text is the same).
module RustCoachSeed
  RECORD_SECRET_KEY_BASE = "rust-record-not-a-secret"

  # BCrypt of "rust-record" at cost 4; the first 29 characters are Devise's authenticatable_salt.
  PASSWORDS = {
    ar: "$2a$04$Mmb4uL7.3i.F9llQbC4uaO09QoCE7wwwnq8JYfrqkSUCWYTUShBN.",
    en: "$2a$04$672Kk.CJF1D0cUTeopvR1uUOkB3iPCaeKuhmhOnCx2POVlObkm5Iq",
    jobs: "$2a$04$672Kk.CJF1D0cUTeopvR1uUOkB3iPCaeKuhmhOnCx2POVlObkm5Iq",
    # seed.rb's Arabic user, who is no tester.
    plain: "$2a$04$Mmb4uL7.3i.F9llQbC4uaO09QoCE7wwwnq8JYfrqkSUCWYTUShBN."
  }.freeze

  TESTERS = {
    ar: { id: 3_000_000_301, email: "rust-coach@example.test", name: "Rust Coach", locale: "ar" },
    en: { id: 3_000_000_302, email: "rust-coach-en@example.test", name: "Rust Coach English", locale: "en" },
    jobs: { id: 3_000_000_303, email: "rust-coach-jobs@example.test", name: "Rust Jobs", locale: "en" }
  }.freeze
  PLAIN_USER_ID = 3_000_000_001

  RESUMES = {
    done: 3_000_000_311, # finished, with a phone Seera Apply's setup takes
    draft: 3_000_000_312, # a newer draft, listed first by the coach's picker
    untitled: 3_000_000_313, # no title and no name: the picker prints a dash
    jobs: 3_000_000_314 # the jobs tester's, with a phone setup cannot take
  }.freeze

  CHATS = {
    scratch: 3_000_000_401, # every kind of message, a draft and a proposal
    import: 3_000_000_402, # an import that ended without a reply
    plain: 3_000_000_403, # a message saved before encryption: Rust leaves it to Rails
    english: 3_000_000_404 # the English tester's
  }.freeze

  MESSAGES = (3_000_000_501..3_000_000_509).to_a.freeze

  T0 = Time.utc(2026, 11, 2, 8, 15, 30.654321r)

  LONG_REPLY = "Great start, Sara! Here is what I'd change:\n\n1. Lead with impact: \"Cut deploy time by 40%\".\n" \
               "2. Keep <b>tags</b> & symbols as written.\n3. Arabic too: خبرة عشر سنوات في تطوير الأنظمة.\n" \
               "Line separator:   done."

  module_function

  def at(minutes) = T0 + (minutes * 60)

  def seed!
    database = ActiveRecord::Base.connection.current_database
    abort "#{database}: seed only a recording's database (cvcraft_rust_record*)" unless database.start_with?("cvcraft_rust_record")

    ids = TESTERS.values.map { |u| u[:id] }
    ActiveRecord::Base.transaction do
      Coach::Message.where(coach_chat_id: Coach::Chat.where(user_id: ids + [ PLAIN_USER_ID ]).select(:id)).delete_all
      Coach::Chat.where(user_id: ids + [ PLAIN_USER_ID ]).delete_all
      JobApplications::Profile.where(user_id: ids).delete_all
      JobApplications::Preference.where(user_id: ids).delete_all
      Resume.where(id: RESUMES.values).or(Resume.where(user_id: ids)).delete_all
      User.where(id: ids).delete_all

      TESTERS.each do |key, user|
        User.insert!(user.merge(encrypted_password: PASSWORDS.fetch(key), created_at: at(0), updated_at: at(0)))
      end
      ar = TESTERS[:ar][:id]
      Resume.insert_all!([
        resume(RESUMES[:done], ar, title: "Backend <Engineer> & Co", complete_name: "Sara", phone_number: " +966 50 123 4567 ",
               created_at: at(1), updated_at: at(2)),
        resume(RESUMES[:draft], ar, title: "", complete_name: "سارة", is_draft: true, created_at: at(3), updated_at: at(1440 * 3)),
        resume(RESUMES[:untitled], ar, title: nil, complete_name: nil, is_draft: true, created_at: at(4), updated_at: at(5)),
        resume(RESUMES[:jobs], TESTERS[:jobs][:id], title: "Jobs", phone_number: "05-1234", created_at: at(6), updated_at: at(6))
      ])

      Coach::Chat.insert_all!([
        chat(CHATS[:scratch], ar, "scratch",
             draft: { "complete_name" => "Sara <Dev>", "skills" => [ { "category" => "Tech", "skill_names" => [ "Ruby", "Rust" ] } ],
                      "work_experience" => [ { "job_title" => "Engineer", "company" => "Acme & Sons", "start_date" => "2022-03" } ] },
             proposals: [ { "id" => "p1", "section" => "work_experience", "index" => 0,
                            "before" => "Engineer", "after" => "Lead \"Engineer\" 'Rust'" } ]),
        chat(CHATS[:import], ar, "import", draft: {}, proposals: []),
        chat(CHATS[:plain], ar, "scratch", draft: {}, proposals: []),
        chat(CHATS[:english], TESTERS[:en][:id], "scratch", draft: {}, proposals: [])
      ])

      fields = [ { "label" => "الاسم الأول", "type" => "text" }, { "label" => "Last <name>", "type" => "text" } ]
      message(MESSAGES[0], CHATS[:scratch], "assistant", "ما اسمك الكامل؟", fields:, minutes: 10)
      message(MESSAGES[1], CHATS[:scratch], "user", "Sara <Dev> & \"Co\"", minutes: 11)
      message(MESSAGES[2], CHATS[:scratch], "assistant", LONG_REPLY, minutes: 12)
      message(MESSAGES[3], CHATS[:scratch], "user", "Thanks!", minutes: 13)
      message(MESSAGES[4], CHATS[:scratch], "assistant", "Short reply.", fields: [ { "label" => "City", "type" => "text", "n" => 1 } ], minutes: 14)
      # An import whose turn ended without a reply (end_turn! touched it).
      message(MESSAGES[5], CHATS[:import], "user", "CV text " * 30, minutes: 20, ended: true)
      message(MESSAGES[6], CHATS[:english], "assistant", "What's your name?", minutes: 30)
      message(MESSAGES[7], CHATS[:plain], "assistant", "Hello", minutes: 40)
    end
    # Saved before `encrypts :content`: plain text, which support_unencrypted_data still reads.
    Coach::Message.where(id: MESSAGES[7]).update_all("content = 'Plain text from before encryption'")

    # Preferences not ready yet: titles without cities, cities without titles.
    JobApplications::Preference.insert_all!([
      { user_id: TESTERS[:ar][:id], titles: [ "Backend <Engineer>", "مطور \"Rails\"" ], cities: [], created_at: at(60), updated_at: at(60) },
      { user_id: TESTERS[:jobs][:id], titles: [], cities: %w[jeddah remote], created_at: at(61), updated_at: at(61) }
    ])
    en = TESTERS[:en][:id]
    JobApplications::Profile.insert!(
      { user_id: en, nationality: "Saudi", visa_status: "saudi_citizen", notice_period: "one_month",
        expected_salary_sar: 25_000, phone: "+966501234567", linkedin_url: "https://www.linkedin.com/in/rust-coach",
        state: "on", consent_version: JobApplications::CONSENT_VERSION, consented_at: at(50),
        created_at: at(50), updated_at: at(50) }
    )
    Rails.cache.clear
  end

  def resume(id, user_id, **attrs)
    { id:, user_id:, title: nil, complete_name: nil, phone_number: nil, is_draft: false, source: "manual" }.merge(attrs)
  end

  def chat(id, user_id, path, draft:, proposals:)
    { id:, user_id:, path:, draft:, proposals:, resume_id: nil, created_at: at(9), updated_at: at(9) }
  end

  def message(id, chat_id, role, content, minutes:, fields: [], ended: false)
    record = Coach::Message.new(id:, coach_chat_id: chat_id, role:, content:, fields:,
                                created_at: at(minutes), updated_at: at(minutes + (ended ? 1 : 0)))
    record.save!(validate: false)
  end

  # A `_cvcraft_session=` cookie (escaped, as a browser sends it) holding `data`, with no
  # expiry, encrypted as the cookie store encrypts it.
  def session_cookie(data)
    env = Rack::MockRequest.env_for("https://example.test/")
    jar = ActionDispatch::Request.new(Rails.application.env_config.merge(env)).cookie_jar
    jar.encrypted["_cvcraft_session"] = { value: data }
    "_cvcraft_session=#{Rack::Utils.escape(jar["_cvcraft_session"])}"
  end

  def signed_in(user, csrf: true, **extra)
    password = PASSWORDS.fetch(user)
    id = user == :plain ? PLAIN_USER_ID : TESTERS.fetch(user)[:id]
    data = { "session_id" => Digest::MD5.hexdigest("rust-coach-#{user}"),
             "warden.user.user.key" => [ [ id ], password[0, 29] ] }
    data["_csrf_token"] = Base64.urlsafe_encode64(Digest::SHA256.digest("rust-coach-#{user}"), padding: false) if csrf
    session_cookie(data.merge(extra))
  end

  def inputs
    abort "run with rust/rails-server's SECRET_KEY_BASE" unless Rails.application.secret_key_base == RECORD_SECRET_KEY_BASE

    ar, en, plain = signed_in(:ar), signed_in(:en, csrf: false), signed_in(:plain)
    jobs = signed_in(:jobs)
    page = { "Accept" => "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8" }
    chrome = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"
    old_safari = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/15.6 Safari/605.1.15"
    cases = []
    add = lambda do |name, path, cookie: nil, method: "GET", headers: page|
      headers = headers.merge("Cookie" => cookie) if cookie
      cases << { "name" => name, "method" => method, "path" => path }.merge(headers.empty? ? {} : { "headers" => headers })
    end
    chat = ->(key) { "/coach/chats/#{CHATS.fetch(key)}" }

    # GET /coach: the two ways to start, the résumé picker.
    add.("coach-index-ar", "/coach", cookie: ar)
    add.("coach-index-ar-cookie", "/coach", cookie: "#{ar}; locale=ar")
    add.("coach-index-en", "/coach", cookie: "locale=en; #{en}") # no résumés, no CSRF token yet
    add.("coach-index-en-param", "/coach?locale=en", cookie: en)
    add.("coach-index-head", "/coach", cookie: ar, method: "HEAD")
    add.("coach-index-chrome", "/coach", cookie: ar, headers: page.merge("User-Agent" => chrome))
    # GET /coach/chats/:id: the chat and its decrypted messages.
    add.("coach-chat-ar", chat.(:scratch), cookie: ar)
    add.("coach-chat-ar-param", "#{chat.(:scratch)}?locale=ar", cookie: "#{ar}; locale=ar")
    add.("coach-chat-import", chat.(:import), cookie: ar)
    add.("coach-chat-en", chat.(:english), cookie: "locale=en; #{en}")
    add.("coach-chat-other-user", chat.(:english), cookie: ar)
    add.("coach-chat-missing", "/coach/chats/3000000499", cookie: ar)
    add.("coach-chat-head", chat.(:scratch), cookie: ar, method: "HEAD")
    # Rails keeps these.
    add.("coach-chat-plain-text", chat.(:plain), cookie: ar)
    add.("coach-index-not-tester", "/coach", cookie: plain)
    add.("coach-index-signed-out", "/coach")
    add.("coach-index-flash", "/coach",
         cookie: signed_in(:ar, "flash" => { "discard" => [], "flashes" => { "alert" => "No credits" } }))
    add.("coach-chat-id-suffix", "#{chat.(:scratch)}abc", cookie: ar)
    add.("coach-chat-json", chat.(:scratch), cookie: ar, headers: { "Accept" => "application/json" })
    add.("coach-index-query", "/coach?tab=2", cookie: ar)
    add.("coach-index-old-safari", "/coach", cookie: ar, headers: page.merge("User-Agent" => old_safari))

    # GET /my-jobs/setup: a new profile (phone from the newest finished CV) and a saved one.
    add.("my-jobs-setup-ar", "/my-jobs/setup", cookie: ar)
    add.("my-jobs-setup-en", "/my-jobs/setup", cookie: "locale=en; #{en}")
    add.("my-jobs-setup-en-param", "/my-jobs/setup?locale=en", cookie: en)
    add.("my-jobs-setup-head", "/my-jobs/setup", cookie: ar, method: "HEAD")
    add.("my-jobs-setup-not-tester", "/my-jobs/setup", cookie: plain)
    add.("my-jobs-setup-signed-out", "/my-jobs/setup")
    add.("my-jobs-setup-query", "/my-jobs/setup?consent=1", cookie: ar)
    add.("my-jobs-setup-phone-unfit", "/my-jobs/setup", cookie: "#{jobs}; locale=en")
    # GET /my-jobs: no CV yet, and the first preferences.
    add.("my-jobs-ar", "/my-jobs", cookie: ar)
    add.("my-jobs-cities", "/my-jobs", cookie: "#{jobs}; locale=en")
    add.("my-jobs-en", "/my-jobs", cookie: "locale=en; #{en}")
    add.("my-jobs-head", "/my-jobs", cookie: ar, method: "HEAD")
    add.("my-jobs-not-tester", "/my-jobs", cookie: plain)
    add.("my-jobs-signed-out", "/my-jobs")
    add.("my-jobs-tab", "/my-jobs?tab=sent", cookie: ar)
    add.("my-jobs-flash", "/my-jobs",
         cookie: signed_in(:ar, "flash" => { "discard" => [], "flashes" => { "notice" => "Saved" } }))
    cases
  end
end

case ARGV.first
when "--inputs"
  out = ARGV.fetch(1)
  File.write(out, RustCoachSeed.inputs.map { |c| JSON.generate(c) }.join("\n") + "\n")
  puts "#{out}: #{File.readlines(out).size} requests"
else
  RustCoachSeed.seed!
end
