# frozen_string_literal: true

# The signed-in fixtures of the Rust port's recording (rust/README.md, Resumes): three users and
# their résumés with fixed ids, texts and timestamps, written straight to the tables (no
# callbacks, no validations, as old rows and drafts may hold what the models now refuse).
#
#   rust/rails-server --runner rust/fixtures/seed.rb              seed (bin/rust-record does)
#   rust/rails-server --runner rust/fixtures/seed.rb FILE         seed, then write FILE: each
#                                                                 section as Rails renders it
#   rust/rails-server --runner rust/fixtures/seed.rb --inputs FILE  write the signed-in requests
#   rust/rails-server --runner rust/fixtures/seed.rb --admin-inputs FILE  write the admin requests
#
# Seeding again replaces the same rows and clears the recording's cache, so a recording always
# starts from the same database. It refuses any database but cvcraft_rust_record (or cvcraft_rust_record_<suffix>). FILE (rust/fixtures/resumes.json) is what ResumesController's
# section endpoints answer, byte for byte; the Rust tests compare their own answer with it
# (rust/fixtures/cross-check). --inputs writes rust/inputs/resumes.jsonl: session cookies for
# these users, encrypted with rust/rails-server's dummy SECRET_KEY_BASE and no expiry, so the
# file stays valid. Run it again only when the users or cases change, and commit the result.
module RustSeed
  # rust/rails-server's dummy key: the recorded cookies are only valid with it.
  RECORD_SECRET_KEY_BASE = "rust-record-not-a-secret"

  # BCrypt of "rust-record" at cost 4; the first 29 characters are Devise's authenticatable_salt.
  PASSWORDS = {
    ar: "$2a$04$Mmb4uL7.3i.F9llQbC4uaO09QoCE7wwwnq8JYfrqkSUCWYTUShBN.",
    en: "$2a$04$672Kk.CJF1D0cUTeopvR1uUOkB3iPCaeKuhmhOnCx2POVlObkm5Iq",
    empty: "$2a$04$xOomVLuKKZKhr/tutlpm7u7MA7LXe4acTLFw5ei3C9NtRirbhd6GG"
  }.freeze

  USERS = {
    ar: { id: 3_000_000_001, email: "rust-cv-ar@example.test", name: "Rust CV", locale: "ar" },
    en: { id: 3_000_000_002, email: "rust-cv-en@example.test", name: "Rust CV English", locale: "en" },
    empty: { id: 3_000_000_003, email: "rust-cv-empty@example.test", name: "Rust CV Empty", locale: "ar" }
  }.freeze

  # A user id no row has.
  GONE_USER_ID = 3_000_000_009

  # User agents of the browser cases (rust/app/src/allow_browser.rs).
  BROWSERS = {
    "chrome" => "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) " \
                "Chrome/131.0.0.0 Safari/537.36",
    "ios-safari" => "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 " \
                    "(KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1",
    "old-safari" => "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 " \
                    "(KHTML, like Gecko) Version/15.6 Safari/605.1.15"
  }.freeze

  RESUMES = {
    full: 3_000_000_101, # every section, English text, HTML-special characters
    arabic: 3_000_000_102, # a draft: Arabic summary and duties, as the builder keeps them before translation
    empty: 3_000_000_103, # no sections
    float: 3_000_000_104, # a float in a json column: Rust leaves it to Rails
    english: 3_000_000_201 # the English user's
  }.freeze

  SECTIONS = {
    "experiences" => :work_experiences,
    "skills_section" => :skills,
    "educations" => :educations,
    "certifications_section" => :certifications,
    "languages_section" => :languages
  }.freeze

  T0 = Time.utc(2026, 11, 1, 9, 30, 15.123456r)

  # The admin pages (rust/app/src/units/admin/): 22 more users, so the users list has a second
  # page (20 a page), among them a nameless one, one with HTML in its name, a long name, an Arabic
  # one; a résumé with a title and ATS score; six CV generations (a second page in the user's
  # table, 5 a page) and two translations for the Arabic user. The Health page's rows are made
  # an hour before seeding, with fixed durations (its windows count back from now).
  ADMIN_USERS = (611..632).map { |n| 3_000_000_000 + n }.freeze
  ADMIN_RESUME = 3_000_000_301
  CV_GENERATIONS = (1..6).map { |n| 3_000_006_000 + n }.freeze
  AI_TRANSLATIONS = [ 3_000_007_001, 3_000_007_002 ].freeze
  # The recording's dummy admin credentials (rust/rails-server).
  ADMIN_AUTH = "Basic #{Base64.strict_encode64('rust-admin:rust-record-admin')}"

  module_function

  def at(minutes)
    T0 + (minutes * 60)
  end

  def seed!
    database = ActiveRecord::Base.connection.current_database
    # cvcraft_rust_record, or a copy of it named cvcraft_rust_record_<suffix> (one per checkout).
    unless database.match?(/\Acvcraft_rust_record(_\w+)?\z/)
      abort "#{database}: seed only the recording's database (cvcraft_rust_record or cvcraft_rust_record_*)"
    end

    resume_ids = RESUMES.values + [ ADMIN_RESUME ]
    user_ids = USERS.values.map { |u| u[:id] } + [ GONE_USER_ID ] + ADMIN_USERS
    ActiveRecord::Base.transaction do
      [ CvGeneration, AiTranslation, CvAnalysis ].each { |m| m.where(user_id: user_ids).delete_all }
      [ WorkExperience, Skill, Education, Certification, Language ].each { |m| m.where(resume_id: resume_ids).delete_all }
      Resume.where(id: resume_ids).or(Resume.where(user_id: user_ids)).delete_all
      User.where(id: user_ids).delete_all

      USERS.each do |key, user|
        User.insert!(user.merge(encrypted_password: PASSWORDS.fetch(key), created_at: at(0), updated_at: at(0)))
      end
      # Signed in with "remember me" once: Devise's sign-out clears it (logout-remembered).
      User.where(id: USERS[:empty][:id]).update_all(remember_created_at: at(1))

      ar = USERS[:ar][:id]
      Resume.insert_all!(uniform([
        resume(RESUMES[:full], ar, complete_name: "Sara <Dev> & Co", email: "sara@example.test",
               phone_number: "+966 50 000 0000", city: "Riyadh", country: "Saudi Arabia",
               professional_summary: "ملخص قديم", professional_summary_english: "Builds \"fast\" Rails & Rust apps.\nLine two ",
               created_at: at(1), updated_at: at(2)),
        resume(RESUMES[:arabic], ar, complete_name: "سارة", is_draft: true,
               professional_summary: "مطورة برمجيات بخبرة عشر سنوات", professional_summary_english: nil,
               created_at: at(3), updated_at: at(4)),
        resume(RESUMES[:empty], ar, complete_name: "Empty", created_at: at(5), updated_at: at(5)),
        resume(RESUMES[:float], ar, complete_name: "Float", created_at: at(6), updated_at: at(6)),
        resume(RESUMES[:english], USERS[:en][:id], complete_name: "John Smith", professional_summary_english: "Engineer.",
               created_at: at(7), updated_at: at(7))
      ]))

      WorkExperience.insert_all!(uniform([
        # Inserted newest first: the endpoint orders by start_date.
        { id: 3_000_001_001, resume_id: RESUMES[:full], company: "Acme & Sons", job_title: "Lead <Engineer>", position: "Lead",
          start_date: "2022-03", end_date: nil, is_current: true,
          responsibilities: "Led the team.\nShipped \"v2\".", english_description: nil, arabic_description: nil,
          created_at: at(10), updated_at: at(11) },
        { id: 3_000_001_002, resume_id: RESUMES[:full], company: "Initech", job_title: "Engineer", position: nil,
          start_date: "2019-01", end_date: "2022-02", is_current: false,
          responsibilities: nil, english_description: "Wrote software.", arabic_description: nil,
          created_at: at(12), updated_at: at(12) },
        { id: 3_000_001_003, resume_id: RESUMES[:arabic], company: "شركة المثال", job_title: "مطورة", position: nil,
          start_date: "2020-05", end_date: nil, is_current: nil,
          responsibilities: "تطوير الأنظمة وصيانتها", arabic_description: "تطوير الأنظمة وصيانتها في الشركة",
          english_description: nil, created_at: at(13), updated_at: at(13) },
        { id: 3_000_001_004, resume_id: RESUMES[:float], company: "Floats Inc", job_title: "Engineer", start_date: "2021-01",
          created_at: at(14), updated_at: at(14) },
        { id: 3_000_001_005, resume_id: RESUMES[:english], company: "Globex", job_title: "Engineer", start_date: "2018-06",
          end_date: "2020-01", created_at: at(15), updated_at: at(15) }
      ]))
      # json columns keep their text as written: spacing, a repeated key, escapes.
      execute "UPDATE work_experiences SET ats_keywords = $$[ \"rails\",  \"<rust> & co\", {\"z\": 1, \"a\": null, \"z\": [2, true]}, \"\\u00e9\\/\" ]$$::json " \
              "WHERE resume_id = #{RESUMES[:full]} AND company = 'Acme & Sons'"
      execute "UPDATE work_experiences SET ats_keywords = '{\"score\": 0.5}'::json WHERE resume_id = #{RESUMES[:float]}"

      Skill.insert_all!(uniform([
        { id: 3_000_002_001, resume_id: RESUMES[:full], category: "Technical", skill_names: [ "Ruby", "Rust", "<SQL>" ],
          created_at: at(20), updated_at: at(20) },
        { id: 3_000_002_002, resume_id: RESUMES[:full], category: "Soft", skill_names: nil, name: "Leadership", level: "expert",
          created_at: at(21), updated_at: at(21) },
        { id: 3_000_002_003, resume_id: RESUMES[:arabic], category: "تقنية", skill_names: [ "روبي", "Rails" ],
          created_at: at(22), updated_at: at(22) }
      ]))
      # Blank text reads as nil through the JSON coder.
      execute "UPDATE skills SET skill_names = '  ' WHERE resume_id = #{RESUMES[:full]} AND category = 'Soft'"

      Education.insert_all!(uniform([
        { id: 3_000_003_001, resume_id: RESUMES[:full], degree: "BSc Computer Science", institution: "KSU", start_date: "2014-09",
          end_date: "2018-06", gpa: "4.5/5", is_current: false, created_at: at(30), updated_at: at(30) },
        { id: 3_000_003_002, resume_id: RESUMES[:arabic], degree: "بكالوريوس", institution: "جامعة الملك سعود", start_date: "2012",
          end_date: nil, gpa: nil, is_current: true, created_at: at(31), updated_at: at(31) }
      ]))
      Certification.insert_all!(uniform([
        { id: 3_000_004_001, resume_id: RESUMES[:full], name: "AWS SA", organization: "Amazon", date: "2023-04",
          created_at: at(40), updated_at: at(40) }
      ]))
      Language.insert_all!(uniform([
        { id: 3_000_005_001, resume_id: RESUMES[:full], language: "Arabic", proficiency: "Native", created_at: at(50), updated_at: at(50) },
        { id: 3_000_005_002, resume_id: RESUMES[:full], language: "English", proficiency: "Fluent", created_at: at(51), updated_at: at(51) },
        { id: 3_000_005_003, resume_id: RESUMES[:arabic], language: "العربية", proficiency: "اللغة الأم", created_at: at(52), updated_at: at(52) }
      ]))
      seed_admin!
    end
    # The recording's own cache: ResumesController keeps each section 10 minutes, home the user
    # count (which the seeded users change) and its fragments.
    Rails.cache.clear
  end

  def seed_admin!
    names = { 11 => nil, 12 => "<b>Bold & \"quoted\"</b> 'x'", 13 => "A very long name that goes on and on past fifty characters",
              14 => "مستخدم عربي" }
    User.insert_all!(ADMIN_USERS.map do |id|
      n = id - 3_000_000_000
      { id: id, email: "rust-admin-#{n}@example.test", name: names.fetch(n, "Admin User #{n}"), locale: "en",
        encrypted_password: PASSWORDS.fetch(:empty), created_at: at(60 + n), updated_at: at(60 + n) }
    end)
    Resume.insert_all!(uniform([
      resume(ADMIN_RESUME, ADMIN_USERS.first, complete_name: "Nameless <Owner>", email: "owner@example.test",
             title: "Senior Engineer & Lead of a team with a title over fifty characters", ats_score: 87,
             created_at: at(70), updated_at: at(71))
    ]))
    ar = USERS[:ar][:id]
    statuses = %w[completed failed processing completed cancelled draft]
    CvGeneration.insert_all!(uniform(CV_GENERATIONS.each_with_index.map do |id, i|
      { id: id, user_id: ar, resume_id: i.even? ? RESUMES[:full] : nil, status: statuses[i],
        ai_model: i == 5 ? "cv_builder" : "claude-sonnet", tokens_used: i == 2 ? nil : 1000 + i,
        job_description: "Job #{i}", created_at: at(80 + i), updated_at: at(81 + i) }
    end))
    AiTranslation.insert_all!(uniform([
      { id: AI_TRANSLATIONS[0], user_id: ar, resume_id: RESUMES[:full], arabic_text: "نص عربي طويل " * 6,
        english_text: "Long English text <with tags> & more, past the fifty character cut", ai_model: "claude-sonnet",
        status: "completed", tokens_used: 321, created_at: at(90), updated_at: at(90) },
      { id: AI_TRANSLATIONS[1], user_id: ar, resume_id: nil, arabic_text: nil, english_text: "Short", ai_model: nil,
        status: "failed", created_at: at(91), updated_at: at(91) }
    ]))
    # Health: three analyses done in 2, 4 and 10.25 seconds and one failed, an hour ago.
    hour_ago = Time.current.change(usec: 0) - 3600
    CvAnalysis.insert_all!([ 2, 4, 10.25, nil ].each_with_index.map do |seconds, i|
      { user_id: USERS[:empty][:id], status: seconds ? "completed" : "failed", original_filename: "cv-#{i}.pdf",
        created_at: hour_ago - i, updated_at: hour_ago - i + (seconds || 1) }
    end)
  end

  # insert_all! takes rows with the same keys: the missing ones are nil.
  def uniform(rows)
    keys = rows.flat_map(&:keys).uniq
    rows.map { |row| keys.to_h { |key| [ key, row[key] ] } }
  end

  def resume(id, user_id, **attrs)
    { id: id, user_id: user_id, title: nil, target_position: nil, summary: nil, ats_score: nil,
      professional_summary: nil, complete_name: nil, email: nil, phone_number: nil, city: nil, country: nil,
      professional_summary_english: nil, is_draft: false, source: "manual" }.merge(attrs)
  end

  def execute(sql)
    ActiveRecord::Base.connection.execute(sql)
  end

  # What each section endpoint answers for each seeded résumé, as ResumesController renders it
  # (`render json: relation.as_json`), and the Rack::ETag of that body.
  def sections
    RESUMES.except(:float).to_h do |name, id|
      resume = Resume.find(id)
      bodies = SECTIONS.to_h do |endpoint, association|
        relation = resume.public_send(association)
        relation = relation.order(start_date: :asc) if endpoint == "experiences"
        body = relation.as_json.to_json
        [ endpoint, { "body" => body, "etag" => "W/\"#{Digest::SHA256.hexdigest(body)[0, 32]}\"" } ]
      end
      [ name.to_s, { "id" => id, "sections" => bodies } ]
    end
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
    data = { "session_id" => Digest::MD5.hexdigest("rust-record-#{user}"),
             "warden.user.user.key" => [ [ USERS.fetch(user)[:id] ], password[0, 29] ] }
    data["_csrf_token"] = Base64.urlsafe_encode64(Digest::SHA256.digest("rust-record-#{user}"), padding: false) if csrf
    session_cookie(data.merge(extra))
  end

  def inputs
    abort "run with rust/rails-server's SECRET_KEY_BASE" unless Rails.application.secret_key_base == RECORD_SECRET_KEY_BASE

    ar, en, empty = signed_in(:ar), signed_in(:en, csrf: false), signed_in(:empty)
    full, arabic, english = RESUMES.values_at(:full, :arabic, :english)
    cases = []
    add = lambda do |name, path, cookie: nil, method: "GET", headers: {}|
      headers = headers.merge("Cookie" => cookie) if cookie
      cases << { "name" => name, "method" => method, "path" => path }.merge(headers.empty? ? {} : { "headers" => headers })
    end
    fetch = { "Accept" => "*/*" } # what the builder's fetch() sends

    SECTIONS.each_key do |endpoint|
      # The Arabic user: no locale cookie yet (Rails sets one), then with it.
      add.("resume-#{endpoint}-ar", "/resumes/#{full}/#{endpoint}", cookie: ar, headers: fetch)
      add.("resume-#{endpoint}-ar-cookie", "/resumes/#{full}/#{endpoint}", cookie: "#{ar}; locale=ar", headers: fetch)
      add.("resume-#{endpoint}-en", "/resumes/#{english}/#{endpoint}", cookie: "locale=en; #{en}", headers: fetch)
      add.("resume-#{endpoint}-arabic", "/resumes/#{arabic}/#{endpoint}", cookie: ar, headers: fetch)
      add.("resume-#{endpoint}-empty-cv", "/resumes/#{RESUMES[:empty]}/#{endpoint}", cookie: ar)
      add.("resume-#{endpoint}-other-user", "/resumes/#{full}/#{endpoint}", cookie: en, headers: fetch)
      add.("resume-#{endpoint}-signed-out", "/resumes/#{full}/#{endpoint}", headers: fetch)
    end
    add.("resume-experiences-en-param", "/resumes/#{english}/experiences?locale=en", cookie: en)
    add.("resume-experiences-browser-accept", "/resumes/#{full}/experiences", cookie: ar,
         headers: { "Accept" => "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8" })
    add.("resume-experiences-no-accept", "/resumes/#{full}/experiences", cookie: ar)
    add.("resume-experiences-head", "/resumes/#{full}/experiences", cookie: ar, method: "HEAD")
    etag = sections.dig("full", "sections", "experiences", "etag")
    add.("resume-experiences-if-none-match", "/resumes/#{full}/experiences", cookie: "#{ar}; locale=ar",
         headers: { "If-None-Match" => etag })
    add.("resume-experiences-missing", "/resumes/3000000999/experiences", cookie: ar)
    add.("resume-experiences-empty-account", "/resumes/#{full}/experiences", cookie: empty)
    add.("resume-experiences-id-suffix", "/resumes/#{full}abc/experiences", cookie: ar)
    add.("resume-experiences-id-word", "/resumes/abc/experiences", cookie: ar)
    add.("resume-experiences-float", "/resumes/#{RESUMES[:float]}/experiences", cookie: ar)
    add.("resume-experiences-return-to", "/resumes/#{full}/experiences",
         cookie: signed_in(:ar, "user_return_to" => "/resumes"))
    add.("resume-experiences-flash", "/resumes/#{full}/experiences",
         cookie: signed_in(:ar, "flash" => { "discard" => [], "flashes" => { "notice" => "Saved" } }))
    add.("resume-experiences-stale-salt", "/resumes/#{full}/experiences",
         cookie: session_cookie("warden.user.user.key" => [ [ USERS[:ar][:id] ], "$2a$04$notthesaltanymore0000000" ]))
    add.("resume-experiences-gone-user", "/resumes/#{full}/experiences",
         cookie: session_cookie("warden.user.user.key" => [ [ GONE_USER_ID ], PASSWORDS[:ar][0, 29] ]))
    add.("resume-experiences-signed-out-json", "/resumes/#{full}/experiences", headers: { "Accept" => "application/json" })
    add.("resume-experiences-xhr", "/resumes/#{full}/experiences", cookie: ar, headers: { "X-Requested-With" => "XMLHttpRequest" })
    add.("resume-experiences-post", "/resumes/#{full}/experiences", cookie: ar, method: "POST")
    add.("resume-experiences-query", "/resumes/#{full}/experiences?page=2", cookie: ar)
    add.("resume-experiences-format", "/resumes/#{full}/experiences.json", cookie: ar)
    add.("resume-experiences-remember-me", "/resumes/#{full}/experiences", cookie: "#{ar}; remember_user_token=x")
    # Real browsers: Rust answers the current ones, Rails turns Safari 15 away (406).
    BROWSERS.each do |name, agent|
      add.("resume-experiences-#{name}", "/resumes/#{full}/experiences", cookie: ar, headers: fetch.merge("User-Agent" => agent))
    end
    edit_cases(add)
    cases
  end

  # rust/inputs/admin.jsonl: the admin cases.
  def admin_inputs
    abort "run with rust/rails-server's SECRET_KEY_BASE" unless Rails.application.secret_key_base == RECORD_SECRET_KEY_BASE

    cases = []
    admin_cases(lambda do |name, path, cookie: nil, method: "GET", headers: {}|
      headers = headers.merge("Cookie" => cookie) if cookie
      cases << { "name" => name, "method" => method, "path" => path }.merge(headers.empty? ? {} : { "headers" => headers })
    end)
    cases
  end

  # The admin panel's read pages (rust/app/src/units/admin/), behind HTTP Basic auth.
  def admin_cases(add)
    auth = { "Authorization" => ADMIN_AUTH }
    page = auth.merge("Accept" => "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8")
    bad = ->(credentials) { { "Authorization" => "Basic #{Base64.strict_encode64(credentials)}" } }

    # The 401 Rust answers: no credentials, wrong ones.
    add.("admin-no-auth", "/admin")
    add.("admin-users-no-auth", "/admin/users")
    add.("admin-wrong-password", "/admin", headers: bad.("rust-admin:wrong"))
    add.("admin-wrong-user", "/admin", headers: bad.("admin:rust-record-admin"))
    add.("admin-no-colon", "/admin", headers: bad.("rust-admin"))
    add.("admin-bearer", "/admin", headers: { "Authorization" => "Bearer rust-record-admin" })
    add.("admin-health-no-auth", "/admin/health")
    add.("admin-user-no-auth", "/admin/users/#{USERS[:ar][:id]}")
    # Users: the dashboard (admin root) and its pages and orders.
    add.("admin-root", "/admin", headers: page)
    add.("admin-users", "/admin/users", headers: page)
    add.("admin-users-page-2", "/admin/users?_page=2", headers: auth)
    add.("admin-users-page-1", "/admin/users?_page=1", headers: auth)
    add.("admin-users-page-past", "/admin/users?_page=9", headers: auth)
    add.("admin-root-page-2", "/admin?_page=2", headers: auth)
    add.("admin-users-order-name", "/admin/users?user%5Border%5D=name&user%5Bdirection%5D=asc", headers: auth)
    add.("admin-users-order-email-desc", "/admin/users?user[order]=email&user[direction]=desc&_page=2", headers: auth)
    add.("admin-users-order-id-desc", "/admin?user%5Bdirection%5D=desc&user%5Border%5D=id", headers: auth)
    add.("admin-users-order-count", "/admin/users?user%5Border%5D=resume_count&user%5Bdirection%5D=desc", headers: auth)
    add.("admin-users-order-only", "/admin/users?user%5Border%5D=created_at", headers: auth)
    add.("admin-users-head", "/admin/users", method: "HEAD", headers: auth)
    add.("admin-users-accept-html", "/admin/users", headers: auth.merge("Accept" => "text/html"))
    add.("admin-users-session", "/admin/users", cookie: signed_in(:en), headers: auth)
    add.("admin-users-anonymous-session", "/admin/users",
         cookie: session_cookie("session_id" => Digest::MD5.hexdigest("rust-admin"),
                                "_csrf_token" => Base64.urlsafe_encode64(Digest::SHA256.digest("rust-admin"), padding: false)),
         headers: auth)
    # Rails keeps these.
    add.("admin-users-search", "/admin/users?search=rust", headers: auth)
    add.("admin-users-per-page", "/admin/users?per_page=5", headers: auth)
    add.("admin-users-page-word", "/admin/users?_page=two", headers: auth)
    add.("admin-users-flash", "/admin/users",
         cookie: signed_in(:en, "flash" => { "discard" => [], "flashes" => { "notice" => "User was successfully destroyed." } }),
         headers: auth)
    add.("admin-users-json", "/admin/users", headers: auth.merge("Accept" => "application/json"))
    add.("admin-users-new", "/admin/users/new", headers: auth)
    add.("admin-users-edit", "/admin/users/#{USERS[:ar][:id]}/edit", headers: auth)
    add.("admin-users-lowercase-scheme", "/admin/users", headers: { "Authorization" => ADMIN_AUTH.sub("Basic", "basic") })
    # Résumés.
    add.("admin-resumes", "/admin/resumes", headers: page)
    add.("admin-resumes-order-title", "/admin/resumes?resume%5Border%5D=title&resume%5Bdirection%5D=desc", headers: auth)
    add.("admin-resumes-order-user", "/admin/resumes?resume%5Border%5D=user", headers: auth)
    # Show pages.
    add.("admin-user-show", "/admin/users/#{USERS[:ar][:id]}", headers: page)
    add.("admin-user-show-plain", "/admin/users/#{ADMIN_USERS[1]}", headers: auth)
    add.("admin-user-show-empty", "/admin/users/#{USERS[:empty][:id]}", headers: auth)
    add.("admin-user-show-missing", "/admin/users/3000000999", headers: auth)
    add.("admin-user-show-nested-page", "/admin/users/#{USERS[:ar][:id]}?cv_generations%5Bpage%5D=2", headers: auth)
    add.("admin-user-show-id-suffix", "/admin/users/#{USERS[:ar][:id]}abc", headers: auth)
    add.("admin-resume-show", "/admin/resumes/#{RESUMES[:full]}", headers: page)
    add.("admin-resume-show-admin", "/admin/resumes/#{ADMIN_RESUME}", headers: auth)
    add.("admin-resume-show-missing", "/admin/resumes/3000000999", headers: auth)
    add.("admin-health", "/admin/health", headers: page)
  end

  # GET /resumes/:id/edit (rust/app/src/units/resume_edit.rs): the builder's page in the app layout.
  def edit_cases(add)
    ar, en = signed_in(:ar), signed_in(:en, csrf: false)
    full, arabic, english = RESUMES.values_at(:full, :arabic, :english)
    page = { "Accept" => "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8" }
    edit = ->(id) { "/resumes/#{id}/edit" }

    add.("resume-edit-ar", edit.(full), cookie: ar, headers: page)
    add.("resume-edit-ar-cookie", edit.(full), cookie: "#{ar}; locale=ar", headers: page)
    add.("resume-edit-en", edit.(english), cookie: "locale=en; #{en}", headers: page) # no CSRF token yet
    add.("resume-edit-en-param", "#{edit.(english)}?locale=en", cookie: en, headers: page)
    add.("resume-edit-draft", edit.(arabic), cookie: ar, headers: page)
    add.("resume-edit-empty-cv", edit.(RESUMES[:empty]), cookie: ar)
    add.("resume-edit-step", "#{edit.(full)}?step=2", cookie: "#{ar}; locale=ar", headers: page)
    add.("resume-edit-accept-html", edit.(full), cookie: ar, headers: { "Accept" => "text/html" })
    add.("resume-edit-head", edit.(full), cookie: ar, method: "HEAD")
    add.("resume-edit-return-to", edit.(full), cookie: signed_in(:ar, "user_return_to" => "/resumes"))
    add.("resume-edit-other-user", edit.(full), cookie: en, headers: page)
    add.("resume-edit-missing", edit.(3_000_000_999), cookie: ar)
    # Rails keeps these.
    add.("resume-edit-signed-out", edit.(full), headers: page)
    add.("resume-edit-float", edit.(RESUMES[:float]), cookie: ar)
    add.("resume-edit-flash", edit.(full),
         cookie: signed_in(:ar, "flash" => { "discard" => [], "flashes" => { "alert" => "Not yet" } }))
    add.("resume-edit-stale-salt", edit.(full),
         cookie: session_cookie("warden.user.user.key" => [ [ USERS[:ar][:id] ], "$2a$04$notthesaltanymore0000000" ]))
    add.("resume-edit-id-suffix", edit.("#{full}abc"), cookie: ar)
    add.("resume-edit-query", "#{edit.(full)}?page=2", cookie: ar)
    add.("resume-edit-json", edit.(full), cookie: ar, headers: { "Accept" => "application/json" })
    add.("resume-edit-remember-me", edit.(full), cookie: "#{ar}; remember_user_token=x")
    BROWSERS.each do |name, agent|
      add.("resume-edit-#{name}", edit.(full), cookie: ar, headers: page.merge("User-Agent" => agent))
    end
  end
  # The sign-in cases (rust/inputs/auth.jsonl, rust/README.md, Sign-in): the login page and
  # logout. Anonymous sessions carry a CSRF token, a return path or a flash, as Rails leaves them.
  def auth_inputs
    abort "run with rust/rails-server's SECRET_KEY_BASE" unless Rails.application.secret_key_base == RECORD_SECRET_KEY_BASE

    cases = []
    add = lambda do |name, path, cookie: nil, method: "GET", headers: {}, body: nil|
      headers = headers.merge("Cookie" => cookie) if cookie
      entry = { "name" => name, "method" => method, "path" => path }
      entry["headers"] = headers unless headers.empty?
      entry["body"] = body if body
      cases << entry
    end
    page = { "Accept" => "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8" }
    csrf = Base64.urlsafe_encode64(Digest::SHA256.digest("rust-record-anonymous"), padding: false)
    anonymous = ->(extra = {}) { session_cookie({ "session_id" => Digest::MD5.hexdigest("rust-record-anonymous"), "_csrf_token" => csrf }.merge(extra)) }
    flash = ->(flashes, discard: []) { anonymous.("flash" => { "discard" => discard, "flashes" => flashes }) }

    add.("login-ar", "/login", headers: page)
    add.("login-en", "/login?locale=en", headers: page)
    add.("login-locale-cookie", "/login", cookie: "locale=en", headers: page)
    add.("login-session", "/login", cookie: anonymous.(), headers: page)
    add.("login-return-to", "/login?return_to=%2Fresumes%2Fnew", headers: page)
    add.("login-return-to-escaped", "/login?return_to=%2Fx%3Fa%3D1%26b%3D%22%3E%3Cb%3E%27", headers: page)
    add.("login-return-to-empty", "/login?return_to=", headers: page)
    add.("login-user-return-to", "/login", cookie: anonymous.("user_return_to" => "/resumes"), headers: page)
    add.("login-otp-step", "/login?otp_sent=true&email=someone%40example.com", headers: page)
    add.("login-otp-step-en", "/login?locale=en&otp_sent=true&email=someone%40example.com&return_to=%2Fresumes", headers: page)
    add.("login-otp-step-escaped", "/login?otp_sent=true&email=%22%3E%3Cscript%3Ex%3C%2Fscript%3E+a%26b", headers: page)
    add.("login-otp-step-no-email", "/login?otp_sent=true", headers: page)
    add.("login-otp-sent-false", "/login?otp_sent=false&email=someone%40example.com", headers: page)
    add.("login-email-twice", "/login?otp_sent=true&email=a%40example.com&email=b%40example.com", headers: page)
    add.("login-flash-alert", "/login", cookie: flash.({ "alert" => "Code invalid <b>&</b>" }), headers: page)
    add.("login-flash-notice", "/login?locale=en", cookie: flash.({ "notice" => "Signed out" }), headers: page)
    add.("login-flash-otp-step", "/login?otp_sent=true&email=someone%40example.com",
         cookie: flash.({ "notice" => "Code sent" }), headers: page)
    add.("login-flash-both", "/login?otp_sent=true&email=someone%40example.com",
         cookie: flash.({ "notice" => "Code sent", "alert" => "Too many" }), headers: page)
    add.("login-flash-discarded", "/login", cookie: flash.({ "notice" => "Old" }, discard: [ "notice" ]), headers: page)
    add.("login-head", "/login", method: "HEAD")
    add.("login-accept-html", "/login", headers: { "Accept" => "text/html" })
    add.("login-chrome", "/login", headers: page.merge("User-Agent" => BROWSERS["chrome"]))
    add.("login-ios-safari", "/login", headers: page.merge("User-Agent" => BROWSERS["ios-safari"]))
    # Rails keeps these.
    add.("login-old-safari", "/login", headers: page.merge("User-Agent" => BROWSERS["old-safari"]))
    add.("login-signed-in", "/login", cookie: signed_in(:ar), headers: page)
    add.("login-signed-in-return-to", "/login?return_to=%2Fresumes", cookie: signed_in(:ar), headers: page)
    add.("login-flash-other", "/login", cookie: flash.({ "timedout" => true }), headers: page)
    add.("login-query-other", "/login?page=2", headers: page)
    add.("login-email-array", "/login?otp_sent=true&email%5B%5D=a%40example.com", headers: page)
    add.("login-remember-me", "/login", cookie: "remember_user_token=x", headers: page)
    add.("login-json", "/login", headers: { "Accept" => "application/json" })
    add.("login-post", "/login", method: "POST")
    logout_cases(add)
    otp_cases(add, anonymous, csrf)
    cases
  end

  # DELETE /auth/logout as the header's button_to sends it: a POST with `_method=delete`.
  def logout_cases(add)
    form = { "Content-Type" => "application/x-www-form-urlencoded", "Accept" => "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8" }
    body = "_method=delete&authenticity_token=anything"
    ar, en = signed_in(:ar), signed_in(:en, csrf: false)
    add.("logout-ar", "/auth/logout", method: "POST", cookie: ar, headers: form, body: body)
    add.("logout-ar-cookie", "/auth/logout", method: "POST", cookie: "#{ar}; locale=ar", headers: form, body: body)
    add.("logout-en", "/auth/logout", method: "POST", cookie: "locale=en; #{en}", headers: form, body: body)
    add.("logout-locale-differs", "/auth/logout", method: "POST", cookie: "#{en}; locale=en", headers: form,
         body: "_method=DELETE")
    add.("logout-return-to", "/auth/logout", method: "POST", cookie: signed_in(:ar, "user_return_to" => "/resumes"),
         headers: form, body: body)
    add.("logout-delete", "/auth/logout", method: "DELETE", cookie: ar)
    add.("logout-turbo", "/auth/logout", method: "POST", cookie: ar,
         headers: form.merge("Accept" => "text/vnd.turbo-stream.html, text/html, application/xhtml+xml"), body: body)
    add.("logout-chrome", "/auth/logout", method: "POST", cookie: ar, headers: form.merge("User-Agent" => BROWSERS["chrome"]), body: body)
    # Rails keeps these.
    add.("logout-signed-out", "/auth/logout", method: "POST", headers: form, body: body)
    add.("logout-stale-salt", "/auth/logout", method: "POST", headers: form, body: body,
         cookie: session_cookie("warden.user.user.key" => [ [ USERS[:ar][:id] ], "$2a$04$notthesaltanymore0000000" ]))
    add.("logout-remembered", "/auth/logout", method: "POST", cookie: signed_in(:empty), headers: form, body: body)
    add.("logout-remember-me", "/auth/logout", method: "POST", cookie: "#{ar}; remember_user_token=x", headers: form, body: body)
    add.("logout-analytics", "/auth/logout", method: "POST", cookie: "#{ar}; analytics_consent=granted", headers: form, body: body)
    add.("logout-flash", "/auth/logout", method: "POST", headers: form, body: body,
         cookie: signed_in(:ar, "flash" => { "discard" => [], "flashes" => { "notice" => "Saved" } }))
    add.("logout-other-param", "/auth/logout", method: "POST", cookie: ar, headers: form, body: "#{body}&locale=en")
    add.("logout-old-safari", "/auth/logout", method: "POST", cookie: ar, headers: form.merge("User-Agent" => BROWSERS["old-safari"]), body: body)
    add.("logout-get", "/auth/logout", cookie: ar, headers: { "Accept" => form["Accept"] })
  end

  # POST /auth/send_otp and /auth/verify_otp (rust/README.md, Sign-in). They run in this order in one
  # server run; rust/fixtures/otp_state.rb resets what they write before every start and prints it
  # after every request. Each case names its visitor (X-Forwarded-For, TEST-NET-2) so the per-IP
  # rate limits count as listed.
  def otp_cases(add, anonymous, csrf)
    real = Base64.urlsafe_decode64(csrf)
    pad = Digest::SHA256.digest("rust-record-pad")
    global = OpenSSL::HMAC.digest("SHA256", real, "!real_csrf_token")
    # A masked global token, as form_authenticity_token prints one (a fixed pad, so the file stays put).
    token = Base64.urlsafe_encode64(pad + pad.bytes.zip(global.bytes).map { |a, b| (a ^ b).chr }.join, padding: false)
    session = anonymous.()
    form = { "Content-Type" => "application/x-www-form-urlencoded",
             "Accept" => "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8" }
    post = lambda do |name, path, fields, ip:, cookie: session, headers: {}, query: ""|
      body = URI.encode_www_form({ "authenticity_token" => token }.merge(fields).compact)
      add.(name, "#{path}#{query}", method: "POST", cookie: cookie, body: body,
           headers: form.merge("X-Forwarded-For" => ip).merge(headers))
    end
    send = ->(name, fields, ip:, **opts) { post.(name, "/auth/send_otp", fields, ip: ip, **opts) }
    verify = ->(name, fields, ip:, **opts) { post.(name, "/auth/verify_otp", fields, ip: ip, **opts) }
    d = "otp.rust.test"

    send.("send-otp", { "email" => " Send@OTP.Rust.Test ", "return_to" => "", "privacy_consent" => "1" }, ip: "198.51.100.11")
    send.("send-otp-en", { "email" => "send-en@#{d}", "return_to" => "/resumes", "privacy_consent" => "1" },
          ip: "198.51.100.12", query: "?locale=en")
    send.("send-otp-locale-cookie", { "email" => "send-cookie@#{d}", "privacy_consent" => "1" },
          ip: "198.51.100.13", cookie: "#{session}; locale=en")
    send.("send-otp-resend", { "email" => "send@#{d}", "return_to" => "", "privacy_consent" => "1" }, ip: "198.51.100.14")
    send.("send-otp-header-token", { "authenticity_token" => nil, "email" => "send-header@#{d}", "privacy_consent" => "1" },
          ip: "198.51.100.15", headers: { "X-CSRF-Token" => token })
    send.("send-otp-return-to-session", { "email" => "send-session@#{d}", "privacy_consent" => "1" },
          ip: "198.51.100.16", cookie: anonymous.("user_return_to" => "/resumes"))
    send.("send-otp-invalid-email", { "email" => "not-an-email", "return_to" => "/x?a=1&b=2", "privacy_consent" => "1" },
          ip: "198.51.100.17")
    send.("send-otp-blank-email", { "email" => "", "privacy_consent" => "1" }, ip: "198.51.100.17")
    send.("send-otp-no-email", { "privacy_consent" => "1" }, ip: "198.51.100.17")
    send.("send-otp-no-consent", { "email" => "consent@#{d}", "return_to" => "/resumes" }, ip: "198.51.100.18")
    send.("send-otp-consent-0", { "email" => "consent@#{d}", "privacy_consent" => "0" }, ip: "198.51.100.18", query: "?locale=en")
    # The address limit (3 in 10 minutes), from four visitors; the fourth gets the code step back.
    (1..4).each do |n|
      send.("send-otp-email-limit-#{n}", { "email" => "Limit@#{d}", "privacy_consent" => "1" }, ip: "198.51.100.2#{n}")
    end
    # The visitor limit (5 in 10 minutes): the sixth is refused before the address is counted.
    (1..6).each do |n|
      send.("send-otp-ip-limit-#{n}", { "email" => "ip-#{n}@#{d}", "privacy_consent" => "1" }, ip: "198.51.100.31")
    end
    # Rails keeps these.
    send.("send-otp-bad-token", { "authenticity_token" => "x", "email" => "kept@#{d}", "privacy_consent" => "1" }, ip: "198.51.100.40")
    send.("send-otp-no-session", { "email" => "kept@#{d}", "privacy_consent" => "1" }, ip: "198.51.100.40", cookie: nil)
    send.("send-otp-signed-in", { "email" => "kept@#{d}", "privacy_consent" => "1" }, ip: "198.51.100.40", cookie: signed_in(:ar))
    send.("send-otp-flash", { "email" => "kept@#{d}", "privacy_consent" => "1" }, ip: "198.51.100.40",
          cookie: anonymous.("flash" => { "discard" => [], "flashes" => { "notice" => "Hi" } }))
    send.("send-otp-unicode-email", { "email" => "é@#{d}", "privacy_consent" => "1" }, ip: "198.51.100.41")
    send.("send-otp-ipv6", { "email" => "ipv6@#{d}", "privacy_consent" => "1" }, ip: "2001:db8::1")
    send.("send-otp-other-field", { "email" => "kept@#{d}", "privacy_consent" => "1", "commit" => "Send" }, ip: "198.51.100.42")
    send.("send-otp-sentry-trace", { "email" => "kept@#{d}", "privacy_consent" => "1" }, ip: "198.51.100.43",
          headers: { "Sentry-Trace" => "0123456789abcdef0123456789abcdef-0123456789abcdef" })
    send.("send-otp-old-safari", { "email" => "kept@#{d}", "privacy_consent" => "1" }, ip: "198.51.100.44",
          headers: { "User-Agent" => BROWSERS["old-safari"] })

    verify.("verify-otp-new-user", { "email" => "New@#{d}", "otp_code" => "123456", "return_to" => "", "privacy_consent" => "1" },
            ip: "198.51.100.51")
    verify.("verify-otp-existing", { "email" => "existing@#{d}", "otp_code" => "234567", "return_to" => "/resumes" },
            ip: "198.51.100.52")
    verify.("verify-otp-session-return", { "email" => "session-return@#{d}", "otp_code" => "345678", "privacy_consent" => "1" },
            ip: "198.51.100.53", cookie: anonymous.("user_return_to" => "/resumes/#{RESUMES[:full]}/edit"))
    verify.("verify-otp-unsafe-return", { "email" => "unsafe-return@#{d}", "otp_code" => "456789", "return_to" => "//evil.test/x" },
            ip: "198.51.100.54")
    verify.("verify-otp-wrong", { "email" => "wrong@#{d}", "otp_code" => "000000", "return_to" => "/resumes", "privacy_consent" => "1" },
            ip: "198.51.100.55")
    verify.("verify-otp-burn", { "email" => "burned@#{d}", "otp_code" => "000000", "privacy_consent" => "1" }, ip: "198.51.100.55")
    verify.("verify-otp-burned", { "email" => "burned@#{d}", "otp_code" => "678901", "privacy_consent" => "1" }, ip: "198.51.100.55")
    verify.("verify-otp-expired", { "email" => "expired@#{d}", "otp_code" => "789012", "privacy_consent" => "1" }, ip: "198.51.100.56")
    verify.("verify-otp-used", { "email" => "used@#{d}", "otp_code" => "890123", "privacy_consent" => "1" }, ip: "198.51.100.56")
    verify.("verify-otp-unknown-email", { "email" => "nobody@#{d}", "otp_code" => "123456", "privacy_consent" => "1" }, ip: "198.51.100.56")
    verify.("verify-otp-twice-1", { "email" => "twice@#{d}", "otp_code" => "901234", "privacy_consent" => "1" }, ip: "198.51.100.57")
    verify.("verify-otp-twice-2", { "email" => "twice@#{d}", "otp_code" => "901234", "privacy_consent" => "1" }, ip: "198.51.100.57")
    verify.("verify-otp-default-name", { "email" => "x@#{d}", "otp_code" => "012345", "privacy_consent" => "1" }, ip: "198.51.100.58")
    verify.("verify-otp-en", { "email" => "english@#{d}", "otp_code" => "112233", "privacy_consent" => "1" },
            ip: "198.51.100.59", query: "?locale=en")
    verify.("verify-otp-code-spaces", { "email" => "spaces@#{d}", "otp_code" => " 223344 ", "privacy_consent" => "1" },
            ip: "198.51.100.60", cookie: "locale=en; #{session}")
    verify.("verify-otp-missing-code", { "email" => "wrong@#{d}", "otp_code" => "", "return_to" => "/resumes" }, ip: "198.51.100.61")
    verify.("verify-otp-missing-email", { "otp_code" => "123456" }, ip: "198.51.100.61")
    verify.("verify-otp-ip-limit", { "email" => "wrong@#{d}", "otp_code" => "567890" }, ip: "198.51.100.30")
    # Rails keeps these.
    verify.("verify-otp-analytics", { "email" => "analytics@#{d}", "otp_code" => "334455", "privacy_consent" => "1" },
            ip: "198.51.100.62", cookie: "#{session}; analytics_consent=granted")
    verify.("verify-otp-control-return", { "email" => "control-return@#{d}", "otp_code" => "445566", "return_to" => "/a\nb" },
            ip: "198.51.100.63")
    verify.("verify-otp-bad-token", { "authenticity_token" => "x", "email" => "wrong@#{d}", "otp_code" => "1" }, ip: "198.51.100.64")
    verify.("verify-otp-signed-in", { "email" => "wrong@#{d}", "otp_code" => "1" }, ip: "198.51.100.64", cookie: signed_in(:ar))
  end
end

case ARGV.first
when "--auth-inputs"
  out = ARGV.fetch(1)
  File.write(out, RustSeed.auth_inputs.map { |c| JSON.generate(c) }.join("\n") + "\n")
  puts "#{out}: #{File.readlines(out).size} requests"
when "--inputs", "--admin-inputs"
  out = ARGV.fetch(1)
  cases = ARGV.first == "--inputs" ? RustSeed.inputs : RustSeed.admin_inputs
  File.write(out, cases.map { |c| JSON.generate(c) }.join("\n") + "\n")
  puts "#{out}: #{File.readlines(out).size} requests"
else
  RustSeed.seed!
  if (out = ARGV.first)
    File.write(out, JSON.pretty_generate(RustSeed.sections) + "\n")
    puts "#{out}: the seeded sections as Rails renders them"
  end
end
