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
# (rust/fixtures/write-session-fixtures). --inputs writes rust/inputs/resumes.jsonl: session cookies for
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
    dates: 3_000_000_105, # the show page's edge cases: odd dates, skill groups, a LinkedIn source
    parse_date: 3_000_000_106, # a date only Date.parse reads: Rust leaves the show page to Rails
    draft: 3_000_000_107, # a valid draft the write cases save, reopen and read back
    doomed: 3_000_000_108, # deleted by a form (write cases), with its sections
    doomed_json: 3_000_000_109, # deleted by DELETE from JSON; lets go of a LinkedIn import
    translated: 3_000_000_110, # has an AI translation: Rust leaves its delete to Rails
    no_token: 3_000_000_111, # deleted by JSON with no CSRF token, as ResumesController allows
    items: 3_000_000_112, # its experiences and skills are edited and deleted (write cases)
    finish: 3_000_000_113, # a draft with sections the builder's final submit replaces (update cases)
    edited: 3_000_000_114, # updated by the HTML form: set_resume saves its English summary too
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

  # Where the tables' sequences restart on every seed, so the rows the write cases create get
  # the same ids in every run (record twice, replay).
  NEXT_IDS = {
    "resumes" => 3_000_000_500, "work_experiences" => 3_000_001_500, "skills" => 3_000_002_500,
    "educations" => 3_000_003_500, "certifications" => 3_000_004_500, "languages" => 3_000_005_500,
    "linkedin_imports" => 3_000_006_500, "ai_translations" => 3_000_007_500
  }.freeze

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
  # The recording's dummy test login (rust/rails-server); otp_state.rb fills the limited visitor's counter.
  TEST_LOGIN_TOKEN = "rust-record-test-login-not-a-secret"
  TEST_LOGIN_LIMITED_IP = "198.51.100.70"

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
      resume_ids |= Resume.where(user_id: user_ids).ids
      [ CvGeneration, AiTranslation, CvAnalysis ].each { |m| m.where(user_id: user_ids).delete_all }
      [ WorkExperience, Skill, Education, Certification, Language ].each { |m| m.where(resume_id: resume_ids).delete_all }
      LinkedinImport.where(resume_id: resume_ids).or(LinkedinImport.where(user_id: user_ids)).delete_all
      AiTranslation.where(resume_id: resume_ids).or(AiTranslation.where(user_id: user_ids)).delete_all
      Resume.where(id: resume_ids).delete_all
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
               created_at: at(7), updated_at: at(7)),
        resume(RESUMES[:dates], ar, complete_name: "  Nora   Al-Saud\t", email: " ", phone_number: "+966 <1>", city: "",
               country: "KSA & Co", target_position: "Senior <Dev>", source: "linkedin", created_at: at(8), updated_at: at(9)),
        resume(RESUMES[:parse_date], ar, complete_name: "Parse Date", created_at: at(8), updated_at: at(8)),
        resume(RESUMES[:draft], ar, complete_name: "Draft Two", email: "draft@example.test", is_draft: true,
               draft_data: { "current_step" => "2", "saved_at" => "2026-11-01T09:00:00Z" }, created_at: at(9), updated_at: at(10)),
        resume(RESUMES[:doomed], ar, complete_name: "Doomed", created_at: at(11), updated_at: at(11)),
        resume(RESUMES[:doomed_json], ar, complete_name: "Doomed JSON", created_at: at(11), updated_at: at(11)),
        resume(RESUMES[:translated], ar, complete_name: "Translated", created_at: at(11), updated_at: at(11)),
        resume(RESUMES[:no_token], ar, complete_name: "No Token", created_at: at(11), updated_at: at(11)),
        resume(RESUMES[:items], ar, complete_name: "Items", email: "items@example.test", created_at: at(11), updated_at: at(11)),
        resume(RESUMES[:finish], ar, complete_name: "Finish Me", email: "finish@example.test", is_draft: true,
               draft_data: { "current_step" => "5" }, created_at: at(12), updated_at: at(12)),
        resume(RESUMES[:edited], ar, complete_name: "Edited", email: "edited@example.test", professional_summary: "ملخص",
               professional_summary_english: "Edits & ships.", created_at: at(12), updated_at: at(12))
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
          end_date: "2020-01", created_at: at(15), updated_at: at(15) },
        # The show page's dates: a month past 12 and a day past the month are nil to the helper.
        { id: 3_000_001_006, resume_id: RESUMES[:dates], company: "Odd Dates", job_title: "", position: "Legacy <Pos>",
          start_date: "2020-13", end_date: "06/2021", is_current: false, arabic_description: "  ",
          english_description: "Line one\nLine 'two'", created_at: at(16), updated_at: at(16) },
        { id: 3_000_001_007, resume_id: RESUMES[:dates], company: nil, job_title: "Analyst", start_date: " 2018-02-28 ",
          end_date: "2019", is_current: nil, responsibilities: "  ", created_at: at(17), updated_at: at(17) },
        { id: 3_000_001_008, resume_id: RESUMES[:dates], company: "No Dates", job_title: "Intern", start_date: nil,
          end_date: "2019-02-29", is_current: true, created_at: at(18), updated_at: at(18) },
        { id: 3_000_001_009, resume_id: RESUMES[:parse_date], company: "Parsed", job_title: "Engineer", start_date: "March 2020",
          created_at: at(19), updated_at: at(19) },
        { id: 3_000_001_010, resume_id: RESUMES[:doomed], company: "Gone", job_title: "Engineer", start_date: "2020-01",
          created_at: at(19), updated_at: at(19) },
        # Edited (valid), deleted, and a legacy row with no job title the model refuses on any update.
        { id: 3_000_001_011, resume_id: RESUMES[:items], company: "Items Co", job_title: "Engineer", position: "Lead dev",
          start_date: "2021-01", end_date: "2022-06", created_at: at(19), updated_at: at(19) },
        { id: 3_000_001_012, resume_id: RESUMES[:items], company: "Old Co", job_title: "Intern", start_date: "2019-01",
          created_at: at(19), updated_at: at(19) },
        { id: 3_000_001_013, resume_id: RESUMES[:items], company: "Legacy Co", job_title: nil, start_date: "2018-01",
          created_at: at(19), updated_at: at(19) },
        { id: 3_000_001_014, resume_id: RESUMES[:finish], company: "Replaced Co", job_title: "Engineer", start_date: "2018-01",
          created_at: at(19), updated_at: at(19) }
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
          created_at: at(22), updated_at: at(22) },
        # Grouped by category: "Tools" twice, the locale's "uncategorized" (no heading), none, blank.
        { id: 3_000_002_004, resume_id: RESUMES[:dates], category: "Tools", skill_names: [ "Git", "<Vim>" ],
          created_at: at(23), updated_at: at(23) },
        { id: 3_000_002_005, resume_id: RESUMES[:dates], category: "غير مصنف", skill_names: [ "Excel" ],
          created_at: at(24), updated_at: at(24) },
        { id: 3_000_002_006, resume_id: RESUMES[:dates], category: nil, skill_names: [], name: "Legacy",
          created_at: at(25), updated_at: at(25) },
        { id: 3_000_002_007, resume_id: RESUMES[:dates], category: "Tools", skill_names: [ "Make" ],
          created_at: at(26), updated_at: at(26) },
        { id: 3_000_002_008, resume_id: RESUMES[:dates], category: " ", skill_names: nil, name: nil,
          created_at: at(27), updated_at: at(27) },
        { id: 3_000_002_009, resume_id: RESUMES[:doomed], category: "Tools", skill_names: [ "Git" ],
          created_at: at(28), updated_at: at(28) },
        # Edited (its names stored with spaces: Active Record writes them again), deleted, with no
        # names (the model refuses it), with a number among its names (Rust leaves it to Rails).
        { id: 3_000_002_010, resume_id: RESUMES[:items], category: "Tools", skill_names: [ "Git", "Vim" ],
          created_at: at(29), updated_at: at(29) },
        { id: 3_000_002_011, resume_id: RESUMES[:items], category: "Soft", skill_names: [ "Teamwork" ],
          created_at: at(29), updated_at: at(29) },
        { id: 3_000_002_012, resume_id: RESUMES[:items], category: "Empty", skill_names: nil,
          created_at: at(29), updated_at: at(29) },
        { id: 3_000_002_013, resume_id: RESUMES[:items], category: "Numbers", skill_names: [ "One" ],
          created_at: at(29), updated_at: at(29) },
        { id: 3_000_002_014, resume_id: RESUMES[:finish], category: "Replaced", skill_names: [ "Old" ],
          created_at: at(29), updated_at: at(29) }
      ]))
      execute "UPDATE skills SET skill_names = '[\"Git\", \"<Vim> & \\u00e9\"]' WHERE id = 3000002010"
      execute "UPDATE skills SET skill_names = '[1, \"One\"]' WHERE id = 3000002013"
      # Blank text reads as nil through the JSON coder.
      execute "UPDATE skills SET skill_names = '  ' WHERE resume_id = #{RESUMES[:full]} AND category = 'Soft'"

      Education.insert_all!(uniform([
        { id: 3_000_003_001, resume_id: RESUMES[:full], degree: "BSc Computer Science", institution: "KSU", start_date: "2014-09",
          end_date: "2018-06", gpa: "4.5/5", is_current: false, created_at: at(30), updated_at: at(30) },
        { id: 3_000_003_002, resume_id: RESUMES[:arabic], degree: "بكالوريوس", institution: "جامعة الملك سعود", start_date: "2012",
          end_date: nil, gpa: nil, is_current: true, created_at: at(31), updated_at: at(31) },
        { id: 3_000_003_003, resume_id: RESUMES[:dates], degree: "MSc", institution: nil, start_date: "2015",
          end_date: "2019-06-31", gpa: "  ", is_current: false, created_at: at(32), updated_at: at(32) },
        { id: 3_000_003_004, resume_id: RESUMES[:doomed], degree: "Gone", created_at: at(33), updated_at: at(33) },
        { id: 3_000_003_005, resume_id: RESUMES[:finish], degree: "Replaced", institution: "Old U", start_date: "2010",
          created_at: at(33), updated_at: at(33) }
      ]))
      Certification.insert_all!(uniform([
        { id: 3_000_004_001, resume_id: RESUMES[:full], name: "AWS SA", organization: "Amazon", date: "2023-04",
          created_at: at(40), updated_at: at(40) },
        { id: 3_000_004_002, resume_id: RESUMES[:dates], name: "CKA", organization: nil, date: "2023-04-15",
          created_at: at(41), updated_at: at(41) },
        { id: 3_000_004_003, resume_id: RESUMES[:dates], name: "Old", organization: " ", date: "13/2020",
          created_at: at(42), updated_at: at(42) },
        { id: 3_000_004_004, resume_id: RESUMES[:doomed], name: "Gone", created_at: at(43), updated_at: at(43) },
        { id: 3_000_004_005, resume_id: RESUMES[:finish], name: "Replaced", organization: "Old", created_at: at(43), updated_at: at(43) }
      ]))
      Language.insert_all!(uniform([
        { id: 3_000_005_001, resume_id: RESUMES[:full], language: "Arabic", proficiency: "Native", created_at: at(50), updated_at: at(50) },
        { id: 3_000_005_002, resume_id: RESUMES[:full], language: "English", proficiency: "Fluent", created_at: at(51), updated_at: at(51) },
        { id: 3_000_005_003, resume_id: RESUMES[:arabic], language: "العربية", proficiency: "اللغة الأم", created_at: at(52), updated_at: at(52) },
        { id: 3_000_005_004, resume_id: RESUMES[:dates], language: "French", proficiency: "", created_at: at(53), updated_at: at(53) },
        { id: 3_000_005_005, resume_id: RESUMES[:doomed], language: "Gone", created_at: at(54), updated_at: at(54) },
        { id: 3_000_005_006, resume_id: RESUMES[:finish], language: "Old", proficiency: "Basic", created_at: at(54), updated_at: at(54) }
      ]))
      # The edit link: the English résumé's own LinkedIn import; for the LinkedIn-sourced one the
      # user's latest completed import.
      LinkedinImport.insert_all!(uniform([
        { id: 3_000_006_001, user_id: USERS[:en][:id], resume_id: RESUMES[:english], status: "completed",
          created_at: at(60), updated_at: at(60) },
        { id: 3_000_006_002, user_id: ar, resume_id: nil, status: "completed", created_at: at(61), updated_at: at(61) },
        { id: 3_000_006_003, user_id: ar, resume_id: nil, status: "completed", created_at: at(62), updated_at: at(62) },
        { id: 3_000_006_004, user_id: ar, resume_id: nil, status: "failed", created_at: at(63), updated_at: at(63) },
        # Let go of (nullify) when the write cases delete the résumé.
        { id: 3_000_006_005, user_id: ar, resume_id: RESUMES[:doomed_json], status: "completed",
          created_at: at(64), updated_at: at(64) }
      ]))
      # A résumé with an AI translation: Rails deletes it (the translation is a model of its own).
      AiTranslation.insert!({ id: 3_000_007_010, user_id: ar, resume_id: RESUMES[:translated], arabic_text: "نص للترجمة",
                              ai_model: "test", status: "completed", created_at: at(70), updated_at: at(70) })
      seed_admin!
      NEXT_IDS.each { |table, id| execute "SELECT setval('#{table}_id_seq', #{id}, false)" }
    end
    # The sections are read with no ORDER BY, so Postgres answers in the order the rows lie in the
    # table, which every seed's deletes and inserts shuffle: rewrite the tables in id order, so each
    # run starts from the same layout (and Rust's writes then move rows as Rails' do).
    %w[resumes work_experiences skills educations certifications languages].each do |table|
      execute "CLUSTER #{table} USING #{table}_pkey"
    end
    RustBilling.seed!
    # The recording's own cache: ResumesController keeps each section 10 minutes, home the user
    # count (which the seeded users change) and its fragments.
    Rails.cache.clear
    warm_home
  end

  # Renders the landing once per locale, so every recorded visit finds its fragments cached, as
  # rust/app/src/units/home.rs assumes: Rails sends the stylesheet's preload Link only with a
  # fresh head fragment, which would otherwise go to whichever visit comes first after a seed.
  def warm_home
    [ "/", "/?locale=ar", "/?locale=en" ].each do |path|
      status, = Rails.application.call(Rack::MockRequest.env_for("https://localhost#{path}", "HTTP_ACCEPT" => "text/html"))
      abort "warming #{path}: #{status}" unless status == 200
    end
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
      professional_summary_english: nil, is_draft: false, source: "manual", draft_data: nil }.merge(attrs)
  end

  def execute(sql)
    ActiveRecord::Base.connection.execute(sql)
  end

  # What each section endpoint answers for each seeded résumé, as ResumesController renders it
  # (`render json: relation.as_json`), and the Rack::ETag of that body.
  def sections
    RESUMES.slice(:full, :arabic, :empty, :english).to_h do |name, id|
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
    add = lambda do |name, path, cookie: nil, method: "GET", headers: {}, body: nil|
      headers = headers.merge("Cookie" => cookie) if cookie
      cases << { "name" => name, "method" => method, "path" => path }
               .merge(headers.empty? ? {} : { "headers" => headers }, body ? { "body" => body } : {})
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
    show_cases(add)
    write_cases(add)
    cases
  end

  # The session token of signed_in(user), masked as a page prints it: the global one
  # (csrf_meta_tags, X-CSRF-Token) or a form's for its action and method (button_to).
  def token(user, action: nil, method: nil, seed: "rust-record-#{user}")
    real = Digest::SHA256.digest(seed)
    identifier = action ? "#{action}##{method.downcase}" : "!real_csrf_token"
    raw = OpenSSL::HMAC.digest("SHA256", real, identifier)
    pad = SecureRandom.random_bytes(32)
    Base64.urlsafe_encode64(pad + pad.bytes.zip(raw.bytes).map { |a, b| (a ^ b).chr }.join, padding: false)
  end

  # The builder's autosave body (MultiStepResumeForm runSave): URLSearchParams of the draft fields.
  def draft_body(**fields)
    URI.encode_www_form({
      complete_name: "Draft Two", email: "draft@example.test", phone_number: "+966 50 <1>", city: "Jeddah",
      country: "Saudi Arabia", professional_summary: "ملخص المسودة", professional_summary_english: "",
      education: JSON.generate([ { degree: "BSc", institution: "KAU & Co" } ]), work_experience: "[]", skills: "[]",
      certifications: "[]", languages: "[]", current_step: "3", saved_at: "2026-12-12T10:00:00.000Z"
    }.merge(fields))
  end

  # The writes (rust/app/src/units/resume_drafts.rs, resume_writes.rs). The recording runs its
  # cases sorted by name, on one database per run (bin/rust-record resets it before each start),
  # and dumps the seeded users' rows after each (fixtures/db-dump.sh): `write-NN-` sorts them after
  # every read, in the order below, each on what the ones before it left. The last ones are pages
  # Rails renders from what the writes left: Rails reads what Rust wrote.
  def write_cases(add)
    ar, en = signed_in(:ar), signed_in(:en, csrf: false)
    draft, arabic, full, english = RESUMES.values_at(:draft, :arabic, :full, :english)
    number = 0
    write = ->(name, path, **options) { add.(format("write-%02d-%s", number += 1, name), path, **{ method: "POST" }.merge(options)) }
    page = { "Accept" => "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
             "Content-Type" => "application/x-www-form-urlencoded" }
    json = ->(user = :ar) { { "Accept" => "application/json", "X-CSRF-Token" => token(user) } }
    autosave = json.().merge("Content-Type" => "application/x-www-form-urlencoded")
    form = ->(path, method, **extra) { URI.encode_www_form(extra.merge(authenticity_token: token(:ar, action: path, method: method))) }
    reopen = ->(id) { "/resumes/#{id}/resume_draft" }
    save = ->(id) { "/resumes/#{id}/save_draft" }
    resume = ->(id) { "/resumes/#{id}" }
    seeded = at(10).iso8601(6)

    # resume_draft: no write, a redirect with the flash or JSON.
    write.("draft-reopen", reopen.(draft), cookie: ar, headers: page, body: form.(reopen.(draft), "post"))
    write.("draft-reopen-json", reopen.(draft), cookie: "#{ar}; locale=ar", headers: json.())
    write.("draft-reopen-no-step", reopen.(arabic), cookie: ar, headers: json.())
    write.("draft-not-draft", reopen.(full), cookie: ar, headers: page, body: form.(reopen.(full), "post"))
    write.("draft-not-draft-json", reopen.(full), cookie: ar, headers: json.())
    write.("draft-other-user", reopen.(english), cookie: ar, headers: json.().merge(page))
    write.("draft-missing-json", reopen.(3_000_000_999), cookie: ar, headers: json.())
    # JSON skips the CSRF check in ResumesController (writes.rs, Csrf::SkippedForJson).
    write.("draft-other-origin-json", reopen.(draft), cookie: ar, headers: json.().merge("Origin" => "https://evil.example"))
    write.("draft-no-token-json", reopen.(draft), cookie: ar, headers: { "Accept" => "application/json" })
    # Rails keeps these: a form with no token, another form's token, another origin, signed out.
    write.("draft-no-token", reopen.(draft), cookie: ar, headers: page, body: "")
    write.("draft-wrong-form-token", reopen.(draft), cookie: ar, headers: page, body: form.(save.(draft), "post"))
    write.("draft-other-origin", reopen.(draft), cookie: ar, headers: page.merge("Origin" => "https://evil.example"),
                                                 body: form.(reopen.(draft), "post"))
    write.("draft-no-session-token", reopen.(english), cookie: en, headers: page, body: form.(reopen.(english), "post"))
    write.("draft-signed-out", reopen.(draft), headers: json.())

    # save_draft: the builder's autosave, under the row's lock.
    write.("save-draft", save.(draft), cookie: ar, headers: autosave, body: draft_body(base_updated_at: seeded))
    write.("save-draft-stale", save.(draft), cookie: ar, headers: autosave,
                                             body: draft_body(base_updated_at: seeded, saved_at: "2026-12-12T10:00:05.000Z"))
    write.("save-draft-unchanged", save.(draft), cookie: ar, headers: autosave, body: draft_body)
    write.("save-draft-reopen", reopen.(draft), cookie: ar, headers: json.())
    write.("save-draft-json-body", save.(draft), cookie: ar, headers: json.().merge("Content-Type" => "application/json"),
                                                 body: JSON.generate(complete_name: "Draft JSON", email: "draft@example.test",
                                                                     current_step: "4", saved_at: "2026-12-12T10:00:10.000Z"))
    # The seeded updated_at with an offset: older than the row now, so 409.
    write.("save-draft-stale-offset", save.(draft), cookie: ar, headers: autosave,
                                                    body: draft_body(base_updated_at: "2026-11-01T12:40:15.123456+03:00"))
    write.("save-draft-html", save.(full), cookie: ar, headers: page,
                                           body: form.(save.(full), "post", complete_name: "Sara", email: "sara@example.test",
                                                                            current_step: "2", saved_at: "2026-12-12T10:00:15.000Z"))
    # Rails keeps these: a résumé the model refuses (no email), a list, a base_updated_at Ruby
    # reads its own way, another user's résumé, a new draft.
    write.("save-draft-invalid", save.(arabic), cookie: ar, headers: autosave, body: draft_body)
    write.("save-draft-list", save.(draft), cookie: ar, headers: autosave,
                                            body: URI.encode_www_form("complete_name" => "Draft Two", "email" => "draft@example.test",
                                                                      "skills[]" => "Ruby", "saved_at" => "2026-12-12T10:00:20.000Z"))
    write.("save-draft-odd-base", save.(draft), cookie: ar, headers: autosave,
                                                body: draft_body(base_updated_at: "yesterday", saved_at: "2026-12-12T10:00:25.000Z"))
    write.("save-draft-other-user", save.(english), cookie: ar, headers: autosave, body: draft_body)
    write.("save-draft-new", save.("new"), cookie: ar, headers: autosave, body: draft_body(complete_name: "New Draft"))

    # destroy: a form's POST with _method=delete (button_to), and DELETE from JSON.
    doomed = resume.(RESUMES[:doomed])
    delete_form = URI.encode_www_form(_method: "delete", authenticity_token: token(:ar, action: doomed, method: "delete"))
    write.("destroy", doomed, cookie: ar, headers: page, body: delete_form)
    write.("destroy-again", doomed, cookie: ar, headers: page, body: delete_form)
    write.("destroy-json", resume.(RESUMES[:doomed_json]), cookie: ar, method: "DELETE", headers: json.())
    write.("destroy-no-token-json", resume.(RESUMES[:no_token]), cookie: ar, method: "DELETE",
                                                                 headers: { "Accept" => "application/json" })
    write.("destroy-other-user", resume.(english), cookie: ar, method: "DELETE",
                                                   headers: page.except("Content-Type").merge("X-CSRF-Token" => token(:ar)))
    # Rails keeps these: a résumé with an AI translation, JSON for a missing one, a form with no token.
    write.("destroy-ai-translation", resume.(RESUMES[:translated]), cookie: ar, method: "DELETE", headers: json.())
    write.("destroy-missing-json", resume.(3_000_000_999), cookie: ar, method: "DELETE", headers: json.())
    write.("destroy-no-token", resume.(full), cookie: ar, headers: page, body: URI.encode_www_form(_method: "delete"))

    item_cases(write, ar, page, json)
    index_cases(write, page)
    update_cases(write, ar, page, json)

    # Rails reads what the writes left (a flash keeps these pages with Rails): the edit pages and
    # the résumé page of the written résumés, the JSON of a deleted one, the list.
    flashed = signed_in(:ar, "flash" => { "discard" => [], "flashes" => { "notice" => "Read back" } })
    write.("read-draft-edit", "/resumes/#{draft}/edit", cookie: flashed, method: "GET")
    write.("read-full-edit", "/resumes/#{full}/edit", cookie: flashed, method: "GET")
    write.("read-items-show", resume.(RESUMES[:items]), cookie: flashed, method: "GET")
    write.("read-new-edit", "/resumes/#{NEW_DRAFT}/edit", method: "GET",
                            cookie: signed_in(:empty, "flash" => { "discard" => [], "flashes" => { "notice" => "Read back" } }))
    write.("read-deleted", "#{doomed}.json", cookie: ar, method: "GET", headers: { "Accept" => "application/json" })
    write.("read-list", "/resumes.json", cookie: ar, method: "GET")
  end

  # The draft the first GET /resumes/new creates (the empty user's): save-draft-new has Rails
  # create one before it.
  NEW_DRAFT = 3_000_000_501

  # GET /resumes(.json) and /resumes/new (rust/app/src/units/resume_index.rs): the index in JSON,
  # and new's draft. The English user has no draft, the Arabic one several (Rails deduplicates).
  def index_cases(write, page)
    en, empty, ar = signed_in(:en, csrf: false), signed_in(:empty), signed_in(:ar)
    browse = page.except("Content-Type")
    get = ->(name, path, cookie, headers = browse) { write.(name, path, cookie: cookie, method: "GET", headers: headers) }
    get.("index-json", "/resumes.json", en)
    get.("index-accept-json", "/resumes", en, { "Accept" => "application/json" })
    get.("index-json-empty", "/resumes.json", empty)
    # Rails keeps these: the HTML page, a user with two drafts.
    get.("index-html", "/resumes", en)
    get.("index-json-drafts", "/resumes.json", ar)
    # No draft: one is created and the builder rendered; then it is the empty starter: the redirect.
    get.("new", "/resumes/new", empty)
    get.("new-starter", "/resumes/new", empty)
    get.("new-en", "/resumes/new?locale=en", en)
    # The English draft past step 1 is no starter: another draft; with two, Rails answers.
    write.("new-en-autosave", "/resumes/#{NEW_DRAFT + 1}/save_draft", cookie: en,
                                                                       headers: { "Accept" => "application/json",
                                                                                  "Content-Type" => "application/x-www-form-urlencoded" },
                                                                       body: draft_body(complete_name: "Rust CV English",
                                                                                        email: USERS[:en][:email], current_step: "3"))
    get.("new-en-not-starter", "/resumes/new", en)
    get.("new-en-two-drafts", "/resumes/new", en)
    # Rails keeps HEAD (it would create a draft too) and a session with a flash.
    get.("new-flash", "/resumes/new", signed_in(:empty, "flash" => { "discard" => [], "flashes" => { "alert" => "Kept" } }))
  end

  # The builder's final submit (MultiStepResumeForm: JSON with X-CSRF-Token), the HTML form's
  # update and create (rust/app/src/units/resume_update.rs), and what Rails keeps.
  def update_cases(write, ar, page, json)
    finish, edited, english = RESUMES.values_at(:finish, :edited, :english)
    resume = ->(id) { "/resumes/#{id}" }
    send_json = json.().merge("Content-Type" => "application/json")
    submit = lambda do |**fields|
      JSON.generate(resume: {
        complete_name: "Finished <Dev>", email: "finish@example.test", phone_number: "", city: "Riyadh", country: "KSA",
        professional_summary: "ملخص", professional_summary_english: "Ships \"fast\" & safe.",
        educations_attributes: [ { degree: "BSc", institution: "KSU", start_date: "2014-09", end_date: "", gpa: "", is_current: false },
                                 { degree: "", institution: "", start_date: "", end_date: "", gpa: "", is_current: false } ],
        work_experiences_attributes: [ { job_title: "Engineer", company: "Acme", start_date: "2020-01", end_date: "",
                                         is_current: true, responsibilities: [ "Led \"v2\" #{1}", 'Wrote #{code} \\o/' ] } ],
        skills_attributes: [ { category: "Tech", skill_names: [ "Ruby", "<Rust> & é" ] } ],
        certifications_attributes: [ { name: "AWS", organization: "Amazon", date: "" } ],
        languages_attributes: [ { language: "Arabic", proficiency: "Native" } ]
      }.merge(fields))
    end
    form = lambda do |path, method, fields|
      URI.encode_www_form({ _method: method, authenticity_token: token(:ar, action: path, method: method) }.merge(fields).compact)
    end
    write.("update-finish", resume.(finish), cookie: ar, method: "PATCH", headers: send_json, body: submit.())
    write.("update-finish-again", resume.(finish), cookie: ar, method: "PATCH", headers: send_json, body: submit.())
    write.("update-finish-put", resume.(finish), cookie: ar, method: "PUT", headers: send_json,
                                                 body: JSON.generate(resume: {
                                                   city: nil, languages_attributes: { "1" => { language: "English", proficiency: "Fluent" },
                                                                                      "0" => { language: " ", proficiency: "" } },
                                                   work_experiences_attributes: { "0" => { job_title: "Dev", company: "Co",
                                                                                           start_date: "2019-05", is_current: "0" } }
                                                 }))
    write.("update-html", resume.(edited), cookie: ar, headers: page,
                                           body: form.(resume.(edited), "patch",
                                                       "resume[city]" => "Jeddah",
                                                       "resume[skills_attributes][0][category]" => "Tools",
                                                       "resume[skills_attributes][0][skill_names][]" => "Git",
                                                       "resume[educations_attributes][0][degree]" => "",
                                                       "resume[educations_attributes][0][is_current]" => ""))
    # "false" is not blank, so the education row is kept, and the model refuses it: Rails renders the form (422).
    write.("update-html-row-invalid", resume.(edited), cookie: ar, headers: page,
                                           body: form.(resume.(edited), "patch",
                                                       "resume[city]" => "Jeddah",
                                                       "resume[skills_attributes][0][category]" => "Tools",
                                                       "resume[skills_attributes][0][skill_names][]" => "Git",
                                                       "resume[educations_attributes][0][degree]" => "",
                                                       "resume[educations_attributes][0][is_current]" => "false"))
    write.("create-json", "/resumes", cookie: ar, headers: send_json, body: submit.(complete_name: "Created JSON"))
    write.("create-html", "/resumes", cookie: ar, headers: page,
                                      body: URI.encode_www_form("authenticity_token" => token(:ar, action: "/resumes", method: "post"),
                                                                "resume[complete_name]" => "Created Form",
                                                                "resume[email]" => "form@example.test",
                                                                "resume[languages_attributes][0][language]" => "English",
                                                                "resume[languages_attributes][0][proficiency]" => "Fluent"))
    # Rails keeps these: what the models refuse (422, or the form again), text Ruby prints its own
    # way, PostHog consent, another user's résumé, a body ParamsWrapper wraps, a form with no token.
    write.("update-invalid", resume.(edited), cookie: ar, method: "PATCH", headers: send_json,
                                              body: JSON.generate(resume: { email: "not an email" }))
    write.("update-future-start", resume.(edited), cookie: ar, method: "PATCH", headers: send_json,
                                                   body: JSON.generate(resume: { work_experiences_attributes: [
                                                     { job_title: "Dev", company: "Co", start_date: "2099-01" } ] }))
    write.("update-unicode-duties", resume.(edited), cookie: ar, method: "PATCH", headers: send_json,
                                                     body: JSON.generate(resume: { work_experiences_attributes: [
                                                       { job_title: "Dev", company: "Co", start_date: "2019-01", responsibilities: [ "Café" ] } ] }))
    write.("update-arabic-summary", resume.(edited), cookie: ar, method: "PATCH", headers: send_json,
                                                     body: JSON.generate(resume: { professional_summary_english: "ملخص" }))
    write.("update-consent", resume.(edited), cookie: "#{ar}; analytics_consent=granted", method: "PATCH", headers: send_json,
                                              body: JSON.generate(resume: { city: "Dammam" }))
    write.("update-other-user", resume.(english), cookie: ar, method: "PATCH", headers: send_json,
                                                  body: JSON.generate(resume: { city: "Dammam" }))
    write.("update-wrapped", resume.(edited), cookie: ar, method: "PATCH", headers: send_json,
                                              body: JSON.generate(city: "Dammam"))
    write.("update-html-no-token", resume.(edited), cookie: ar, headers: page,
                                                    body: URI.encode_www_form(_method: "patch", "resume[city]" => "Dammam"))
    write.("create-invalid", "/resumes", cookie: ar, headers: send_json, body: JSON.generate(resume: { complete_name: "X" }))
    # Rails reads what Rust wrote (a flash keeps these with Rails).
    flashed = signed_in(:ar, "flash" => { "discard" => [], "flashes" => { "notice" => "Read back" } })
    %w[experiences skills_section educations certifications_section languages_section].each do |section|
      write.("update-read-#{section}", "#{resume.(finish)}/#{section}", cookie: flashed, method: "GET")
    end
    # JSON: the page prints the minute of updated_at, which the recording cannot normalize.
    write.("update-read-edited", "#{resume.(edited)}.json", cookie: flashed, method: "GET")
    write.("update-read-created", "#{resume.(3_000_000_504)}.json", cookie: flashed, method: "GET")
  end

  # The résumé page's item forms (rust/app/src/units/resume_items.rs): button_to and form_with
  # send a form with `_method` and the form's own token.
  def item_cases(write, ar, page, json)
    items = RESUMES[:items]
    experience = ->(id) { "/resumes/#{items}/work_experiences/#{id}" }
    skill = ->(id) { "/resumes/#{items}/skills/#{id}" }
    skills = "/resumes/#{items}/skills"
    form = lambda do |path, method, **fields|
      URI.encode_www_form({ _method: method, authenticity_token: token(:ar, action: path, method: method) }.merge(fields))
    end
    edited = experience.(3_000_001_011)
    write.("item-experience-update", edited, cookie: ar, headers: page,
                                             body: form.(edited, "patch", "work_experience[company]" => "Items & Co",
                                                                          "work_experience[end_date]" => "2023-02",
                                                                          "work_experience[job_title]" => "Not permitted"))
    write.("item-experience-update-unchanged", edited, cookie: ar, headers: page,
                                                       body: form.(edited, "patch", "work_experience[company]" => "Items & Co"))
    write.("item-experience-update-put", edited, cookie: ar, method: "PUT",
                                                 headers: json.().merge("Content-Type" => page["Content-Type"]),
                                                 body: URI.encode_www_form("work_experience[position]" => "",
                                                                           "work_experience[arabic_description]" => "و" * 20))
    write.("item-experience-update-ends-first", edited, cookie: ar, headers: page,
                                                        body: form.(edited, "patch", "work_experience[end_date]" => "2020-12"))
    write.("item-experience-update-future", edited, cookie: ar, headers: page,
                                                    body: form.(edited, "patch", "work_experience[start_date]" => "2099-01",
                                                                                 "work_experience[end_date]" => ""))
    legacy = experience.(3_000_001_013)
    write.("item-experience-update-legacy", legacy, cookie: ar, headers: page,
                                                    body: form.(legacy, "patch", "work_experience[company]" => "Legacy Two"))
    missing = experience.(3_000_001_999)
    write.("item-experience-update-missing", missing, cookie: ar, headers: page,
                                                      body: form.(missing, "patch", "work_experience[company]" => "None"))
    elsewhere = experience.(3_000_001_001)
    write.("item-experience-update-other-resume", elsewhere, cookie: ar, headers: page,
                                                             body: form.(elsewhere, "patch", "work_experience[company]" => "Other"))
    # Rails keeps these: no item params (400), ats_keywords, a JSON body, no token.
    write.("item-experience-update-no-params", edited, cookie: ar, headers: page, body: form.(edited, "patch"))
    write.("item-experience-update-ats-keywords", edited, cookie: ar, headers: page,
                                                          body: form.(edited, "patch", "work_experience[ats_keywords]" => "[\"x\"]"))
    write.("item-experience-update-json-body", edited, cookie: ar, method: "PATCH",
                                                       headers: json.().merge("Content-Type" => "application/json"),
                                                       body: JSON.generate(work_experience: { company: "JSON Co" }))
    write.("item-experience-update-no-token", edited, cookie: ar, method: "PATCH", headers: { "Accept" => "application/json" },
                                                      body: nil)
    doomed = experience.(3_000_001_012)
    write.("item-experience-destroy", doomed, cookie: ar, headers: page, body: form.(doomed, "delete"))
    write.("item-experience-destroy-again", doomed, cookie: ar, headers: page, body: form.(doomed, "delete"))

    # Skills: create always fails (skill_names is not permitted), update, destroy.
    write.("item-skill-create", skills, cookie: ar, headers: page,
                                        body: URI.encode_www_form("skill[name]" => "Go", "skill[category]" => "Tools",
                                                                  "authenticity_token" => token(:ar, action: skills, method: "post")))
    write.("item-skill-create-no-params", skills, cookie: ar, headers: page,
                                                  body: URI.encode_www_form(authenticity_token: token(:ar, action: skills, method: "post")))
    spaced = skill.(3_000_002_010)
    write.("item-skill-update-in-place", spaced, cookie: ar, headers: page, body: form.(spaced, "patch", "skill[category]" => "Tools"))
    write.("item-skill-update", spaced, cookie: ar, headers: page,
                                        body: form.(spaced, "patch", "skill[category]" => "Dev <Tools>", "skill[level]" => "expert",
                                                                     "skill[skill_names]" => "Not permitted"))
    write.("item-skill-update-bad-level", spaced, cookie: ar, headers: page, body: form.(spaced, "patch", "skill[level]" => "guru"))
    empty = skill.(3_000_002_012)
    write.("item-skill-update-no-names", empty, cookie: ar, headers: page, body: form.(empty, "patch", "skill[name]" => "Named"))
    numbers = skill.(3_000_002_013)
    write.("item-skill-update-number-names", numbers, cookie: ar, headers: page,
                                                      body: form.(numbers, "patch", "skill[name]" => "Numbers"))
    doomed_skill = skill.(3_000_002_011)
    write.("item-skill-destroy", doomed_skill, cookie: ar, method: "DELETE",
                                               headers: page.except("Content-Type").merge("X-CSRF-Token" => token(:ar)))
    other = "/resumes/#{RESUMES[:english]}/skills/3000002011"
    write.("item-skill-destroy-other-user", other, cookie: ar, method: "DELETE",
                                                   headers: page.except("Content-Type").merge("X-CSRF-Token" => token(:ar)))
  end

  # GET /resumes/:id (rust/app/src/units/resume_show.rs): the résumé page and its JSON.
  def show_cases(add)
    ar, en = signed_in(:ar), signed_in(:en, csrf: false)
    full, arabic, english = RESUMES.values_at(:full, :arabic, :english)
    page = { "Accept" => "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8" }
    json = { "Accept" => "application/json" }
    show = ->(id) { "/resumes/#{id}" }

    add.("resume-show-ar", show.(full), cookie: ar, headers: page)
    add.("resume-show-ar-cookie", show.(full), cookie: "#{ar}; locale=ar", headers: page)
    add.("resume-show-en", show.(english), cookie: "locale=en; #{en}", headers: page) # no CSRF token yet; a LinkedIn import
    add.("resume-show-en-param", "#{show.(english)}?locale=en", cookie: en, headers: page)
    add.("resume-show-draft", show.(arabic), cookie: ar, headers: page)
    add.("resume-show-empty-cv", show.(RESUMES[:empty]), cookie: ar)
    add.("resume-show-dates", show.(RESUMES[:dates]), cookie: ar, headers: page)
    add.("resume-show-accept-html", show.(full), cookie: ar, headers: { "Accept" => "text/html" })
    add.("resume-show-head", show.(full), cookie: ar, method: "HEAD")
    add.("resume-show-return-to", show.(full), cookie: signed_in(:ar, "user_return_to" => "/resumes"))
    add.("resume-show-other-user", show.(full), cookie: en, headers: page)
    add.("resume-show-missing", show.(3_000_000_999), cookie: ar)
    add.("resume-show-json", "#{show.(full)}.json", cookie: ar)
    add.("resume-show-json-accept", show.(full), cookie: "#{ar}; locale=ar", headers: json)
    add.("resume-show-json-en", "#{show.(english)}.json", cookie: "locale=en; #{en}", headers: json)
    add.("resume-show-json-draft", "#{show.(arabic)}.json", cookie: ar)
    add.("resume-show-json-head", "#{show.(full)}.json", cookie: ar, method: "HEAD")
    # Rails keeps these.
    add.("resume-show-json-other-user", "#{show.(full)}.json", cookie: en)
    add.("resume-show-json-missing", show.(3_000_000_999), cookie: ar, headers: json)
    add.("resume-show-parse-date", show.(RESUMES[:parse_date]), cookie: ar, headers: page)
    add.("resume-show-signed-out", show.(full), headers: page)
    add.("resume-show-signed-out-json", "#{show.(full)}.json")
    add.("resume-show-float", show.(RESUMES[:float]), cookie: ar)
    add.("resume-show-flash", show.(full),
         cookie: signed_in(:ar, "flash" => { "discard" => [], "flashes" => { "notice" => "Saved" } }))
    add.("resume-show-stale-salt", show.(full),
         cookie: session_cookie("warden.user.user.key" => [ [ USERS[:ar][:id] ], "$2a$04$notthesaltanymore0000000" ]))
    add.("resume-show-id-suffix", show.("#{full}abc"), cookie: ar)
    add.("resume-show-query", "#{show.(full)}?page=2", cookie: ar)
    add.("resume-show-format-query", "#{show.(full)}?format=json", cookie: ar)
    add.("resume-show-xml", "#{show.(full)}.xml", cookie: ar)
    add.("resume-show-remember-me", show.(full), cookie: "#{ar}; remember_user_token=x")
    BROWSERS.each do |name, agent|
      add.("resume-show-#{name}", show.(full), cookie: ar, headers: page.merge("User-Agent" => agent))
    end
  end

  # rust/inputs/admin.jsonl: the admin cases.
  def admin_inputs
    abort "run with rust/rails-server's SECRET_KEY_BASE" unless Rails.application.secret_key_base == RECORD_SECRET_KEY_BASE

    cases = []
    admin_cases(lambda do |name, path, cookie: nil, method: "GET", headers: {}, body: nil|
      headers = headers.merge("Cookie" => cookie) if cookie
      cases << { "name" => name, "method" => method, "path" => path }
               .merge(headers.empty? ? {} : { "headers" => headers }, body ? { "body" => body } : {})
    end)
    cases
  end

  # The admin panel (rust/app/src/units/admin/), behind HTTP Basic auth: its pages, then its
  # writes (admin_write_cases).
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
    add.("admin-users-new", "/admin/users/new", headers: auth)
    add.("admin-users-edit", "/admin/users/#{USERS[:ar][:id]}/edit", headers: auth)
    # Rails keeps these.
    add.("admin-users-search", "/admin/users?search=rust", headers: auth)
    add.("admin-users-per-page", "/admin/users?per_page=5", headers: auth)
    add.("admin-users-page-word", "/admin/users?_page=two", headers: auth)
    add.("admin-users-flash", "/admin/users",
         cookie: signed_in(:en, "flash" => { "discard" => [], "flashes" => { "notice" => "User was successfully destroyed." } }),
         headers: auth)
    add.("admin-users-json", "/admin/users", headers: auth.merge("Accept" => "application/json"))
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
    admin_dashboard_cases(add, auth, page)
    admin_email_load_test_cases(add, auth, page)
    # /sidekiq: Rust's own page replaces Sidekiq::Web, so only the 401 (Rack::Auth::Basic) is Rails'.
    add.("admin-sidekiq-no-auth", "/sidekiq")
    add.("admin-sidekiq-wrong-password", "/sidekiq", headers: bad.("rust-admin:wrong"))
    add.("admin-sidekiq-queues-no-auth", "/sidekiq/queues")
    add.("admin-sidekiq-retry-no-auth", "/sidekiq/retry/1.5-abc/retry", method: "POST")
    admin_write_cases(add, auth, page)
  end

  # The other dashboards' pages: index (pages, orders), show, new and edit.
  def admin_dashboard_cases(add, auth, page)
    full = RESUMES[:full]
    rows = { "work_experiences" => 3_000_001_001, "skills" => 3_000_002_001, "educations" => 3_000_003_001,
             "certifications" => 3_000_004_001, "languages" => 3_000_005_001, "cv_generations" => CV_GENERATIONS.first,
             "ai_translations" => AI_TRANSLATIONS.first }
    rows.each do |table, id|
      add.("admin-#{table}", "/admin/#{table}", headers: page)
      add.("admin-#{table}-show", "/admin/#{table}/#{id}", headers: auth)
      add.("admin-#{table}-new", "/admin/#{table}/new", headers: auth)
      add.("admin-#{table}-edit", "/admin/#{table}/#{id}/edit", headers: auth)
      add.("admin-#{table}-missing", "/admin/#{table}/3000000999", headers: auth)
    end
    add.("admin-skills-page-2", "/admin/skills?_page=2", headers: auth)
    add.("admin-cv_generations-order-status", "/admin/cv_generations?cv_generation%5Border%5D=status&cv_generation%5Bdirection%5D=desc", headers: auth)
    add.("admin-cv_generations-show-plain", "/admin/cv_generations/#{CV_GENERATIONS.last}", headers: auth)
    add.("admin-ai_translations-show-nil", "/admin/ai_translations/#{AI_TRANSLATIONS.last}", headers: auth)
    add.("admin-resumes-new", "/admin/resumes/new", headers: auth)
    add.("admin-resumes-edit", "/admin/resumes/#{full}/edit", headers: auth)
    add.("admin-languages-no-auth", "/admin/languages")
  end

  # /admin/email_load_test (Admin::EmailLoadTestController): Sidekiq's counts are fixtures/admin_state.rb's.
  def admin_email_load_test_cases(add, auth, page)
    path = "/admin/email_load_test"
    json = auth.merge("Accept" => "application/json")
    flashed = session_cookie("session_id" => Digest::MD5.hexdigest("rust-admin"),
                             "_csrf_token" => Base64.urlsafe_encode64(Digest::SHA256.digest("rust-admin"), padding: false),
                             "flash" => { "discard" => [], "flashes" => { "alert" => "No test users found to clean up" } })
    add.("admin-email-load-test", path, headers: page)
    add.("admin-email-load-test-flash", path, cookie: flashed, headers: page)
    add.("admin-email-load-test-head", path, method: "HEAD", headers: auth)
    add.("admin-email-load-test-no-auth", path)
    add.("admin-email-load-test-monitor-json", "#{path}/monitor.json", headers: auth)
    add.("admin-email-load-test-monitor-accept-json", "#{path}/monitor", headers: json)
    add.("admin-email-load-test-monitor-no-auth", "#{path}/monitor.json")
    add.("admin-email-load-test-results-json", "#{path}/results.json?job_id=abc", headers: auth)
    add.("admin-email-load-test-results-accept-json", "#{path}/results", headers: json)
    # Rails keeps these: a 500 (the view calls a missing route helper), no view (406), the locale
    # cookie Rails sets, a signed-in session, an old browser.
    add.("admin-email-load-test-monitor-html", "#{path}/monitor", headers: page)
    add.("admin-email-load-test-results-html", "#{path}/results", headers: page)
    add.("admin-email-load-test-locale", "#{path}?locale=en", headers: page)
    add.("admin-email-load-test-signed-in", path, cookie: signed_in(:en), headers: page)
    add.("admin-email-load-test-old-safari", path, headers: page.merge("User-Agent" => BROWSERS["old-safari"]))
  end

  # The admin writes: after every other case (`write-90-`), each on what the ones before it left;
  # the deletes of seeded rows last (`write-99-`), the email load test's cleanup (every user whose
  # email holds "test": all the seeded ones) at the very end. fixtures/admin_state.rb dumps the rows.
  def admin_write_cases(add, auth, page)
    cookie = session_cookie("session_id" => Digest::MD5.hexdigest("rust-admin"),
                            "_csrf_token" => Base64.urlsafe_encode64(Digest::SHA256.digest("rust-admin"), padding: false))
    headers = page.merge("Content-Type" => "application/x-www-form-urlencoded")
    form = lambda do |action, method, fields = {}|
      URI.encode_www_form({ authenticity_token: token(nil, action: action, method: method, seed: "rust-admin") }.merge(fields))
    end
    number = 0
    write = lambda do |name, path, method: "post", fields: {}, group: 90, **options|
      add.(format("write-%02d-admin-%02d-%s", group, number += 1, name), path,
           method: "POST", **{ cookie: cookie, headers: headers, body: form.(path, method, fields) }.merge(options))
    end
    resume = RESUMES[:empty]
    load_test = "/admin/email_load_test"

    write.("language-create", "/admin/languages",
           fields: { "language[resume_id]" => resume, "language[language]" => "Rust & <Ruby>", "language[proficiency]" => "Native" })
    write.("language-create-blank", "/admin/languages", fields: { "language[resume_id]" => resume, "language[language]" => "" })
    write.("certification-create", "/admin/certifications",
           fields: { "certification[resume_id]" => resume, "certification[name]" => "Rust Cert", "certification[organization]" => "RF",
                     "certification[date]" => "2026" })
    write.("language-update", "/admin/languages/#{NEXT_IDS['languages']}", method: "patch",
           fields: { "_method" => "patch", "language[proficiency]" => "Fluent" })
    write.("user-update", "/admin/users/#{USERS[:empty][:id]}", method: "patch",
           fields: { "_method" => "patch", "user[name]" => "Rust CV Renamed", "user[email]" => " Rust-CV-Empty@Example.TEST " })
    write.("user-update-bad-email", "/admin/users/#{USERS[:empty][:id]}", method: "patch",
           fields: { "_method" => "patch", "user[email]" => "not an email" })
    write.("skill-create-blank", "/admin/skills", fields: { "skill[resume_id]" => resume, "skill[name]" => "" })
    write.("work-experience-create", "/admin/work_experiences",
           fields: { "work_experience[resume_id]" => resume, "work_experience[company]" => "Seera", "work_experience[position]" => "Engineer",
                     "work_experience[start_date]" => "2024-01", "work_experience[is_current]" => "1" })
    write.("resume-update", "/admin/resumes/#{resume}", method: "patch",
           fields: { "_method" => "patch", "resume[title]" => "Admin <edited> title", "resume[ats_score]" => "77" })
    write.("ai-translation-create", "/admin/ai_translations",
           fields: { "ai_translation[user_id]" => USERS[:empty][:id], "ai_translation[english_text]" => "Hello",
                     "ai_translation[metadata]" => '{"a":1}' })
    # Rails keeps these: a wrong token (422), no credentials (its 401 writes the session back).
    write.("language-create-bad-token", "/admin/languages", fields: { "language[language]" => "X" }, body: "authenticity_token=nope")
    write.("language-create-no-auth", "/admin/languages", fields: { "language[resume_id]" => resume, "language[language]" => "X" },
           headers: headers.except("Authorization"))
    write.("email-start-too-many", "#{load_test}/start_test", fields: { total_users: "60000", batch_size: "100", email_type: "otp" })
    write.("email-start-batch", "#{load_test}/start_test",
           fields: { total_users: "5", batch_size: "2", email_type: "welcome", simultaneous: "false" })
    write.("email-start-simultaneous", "#{load_test}/start_test", fields: { total_users: "3", email_type: "otp", simultaneous: "true" })
    write.("email-start-defaults", "#{load_test}/start_test")
    write.("email-stop", "#{load_test}/stop_test")
    write.("email-stop-no-auth", "#{load_test}/stop_test", headers: headers.except("Authorization"))
    # Every AI generation's PDF redrawn (seed_pdf.rb's :redraw; the rest have no generated data). Last
    # of the group: the cases after it never read seed_pdf.rb's generations. Rails keeps the first two.
    regenerate = "/admin/cv_generations/regenerate_all_pdfs"
    write.("regenerate-pdfs-no-auth", regenerate, headers: headers.except("Authorization"))
    write.("regenerate-pdfs-bad-token", regenerate, body: "authenticity_token=nope")
    write.("regenerate-pdfs", regenerate)

    write.("language-destroy", "/admin/languages/#{NEXT_IDS['languages']}", method: "delete", fields: { "_method" => "delete" }, group: 99)
    write.("cv-generation-destroy", "/admin/cv_generations/#{CV_GENERATIONS.last}", method: "delete", fields: { "_method" => "delete" },
           group: 99)
    write.("resume-destroy", "/admin/resumes/#{resume}", method: "delete", fields: { "_method" => "delete" }, group: 99)
    write.("user-destroy", "/admin/users/#{USERS[:empty][:id]}", method: "delete", fields: { "_method" => "delete" }, group: 99)
    write.("email-cleanup", "#{load_test}/cleanup", group: 99)
    write.("email-cleanup-none", "#{load_test}/cleanup", group: 99)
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
    test_login_cases(add, anonymous, csrf)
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

  # /test-login (rust/app/src/units/test_login.rs), on in the recording with rust/rails-server's dummy
  # TEST_LOGIN_TOKEN and TEST_USER_EMAIL (test-login@otp.rust.test, which rust/fixtures/otp_state.rb
  # removes before every start and prints after every request). The page is a read; the POSTs write
  # (the rate limit, the user and their consent), so they run with the writes (`write-90-`), in order,
  # each from its own visitor (X-Forwarded-For, TEST-NET-2) but the limited one, whose counter
  # otp_state.rb fills.
  def test_login_cases(add, anonymous, csrf)
    real = Base64.urlsafe_decode64(csrf)
    pad = Digest::SHA256.digest("rust-record-pad")
    global = OpenSSL::HMAC.digest("SHA256", real, "!real_csrf_token")
    token = Base64.urlsafe_encode64(pad + pad.bytes.zip(global.bytes).map { |a, b| (a ^ b).chr }.join, padding: false)
    page = { "Accept" => "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8" }
    form = page.merge("Content-Type" => "application/x-www-form-urlencoded")
    session = anonymous.()
    secret = TEST_LOGIN_TOKEN
    number = 0
    post = lambda do |name, fields, ip:, cookie: session, headers: {}|
      body = URI.encode_www_form({ "authenticity_token" => token }.merge(fields).compact)
      add.(format("write-90-test-login-%02d-%s", number += 1, name), "/test-login", method: "POST", cookie: cookie, body: body,
           headers: form.merge("X-Forwarded-For" => ip).merge(headers))
    end

    add.("test-login-page", "/test-login", cookie: session, headers: page)
    add.("test-login-page-new-session", "/test-login", headers: page)
    add.("test-login-page-en", "/test-login?locale=en", cookie: session, headers: page)
    add.("test-login-page-accept-html", "/test-login", cookie: session, headers: { "Accept" => "text/html" })
    add.("test-login-page-head", "/test-login", cookie: session, method: "HEAD")
    # Rails keeps these.
    add.("test-login-page-signed-in", "/test-login", cookie: signed_in(:ar), headers: page)
    add.("test-login-page-flash", "/test-login", cookie: anonymous.("flash" => { "discard" => [], "flashes" => { "notice" => "Hi" } }),
         headers: page)
    add.("test-login-page-query", "/test-login?token=#{secret}", cookie: session, headers: page)

    post.("wrong", { "token" => "not-the-token" }, ip: "198.51.100.71")
    post.("wrong-en", { "token" => secret[0..-2] }, ip: "198.51.100.72", cookie: "#{session}; locale=en")
    post.("no-token", {}, ip: "198.51.100.73")
    post.("ok", { "token" => secret }, ip: "198.51.100.74")
    post.("ok-again", { "token" => secret }, ip: "198.51.100.75", cookie: anonymous.("user_return_to" => "/resumes"))
    post.("limited", { "token" => secret }, ip: TEST_LOGIN_LIMITED_IP)
    post.("header-token", { "authenticity_token" => nil, "token" => "nope" }, ip: "198.51.100.76", headers: { "X-CSRF-Token" => token })
    post.("accept-html", { "token" => "nope" }, ip: "198.51.100.77", headers: { "Accept" => "text/html" })
    # Rails keeps these.
    post.("bad-csrf", { "authenticity_token" => "x", "token" => secret }, ip: "198.51.100.78")
    post.("signed-in", { "token" => secret }, ip: "198.51.100.78", cookie: signed_in(:ar))
    post.("json", { "token" => "nope" }, ip: "198.51.100.79", headers: { "Accept" => "application/json" })
    post.("other-field", { "token" => "nope", "commit" => "Go" }, ip: "198.51.100.79")
  end
end

require_relative "billing"

case ARGV.first
when "--auth-inputs"
  out = ARGV.fetch(1)
  File.write(out, RustSeed.auth_inputs.map { |c| JSON.generate(c) }.join("\n") + "\n")
  puts "#{out}: #{File.readlines(out).size} requests"
when "--warm-home"
  RustSeed.warm_home
when "--billing-inputs"
  out = ARGV.fetch(1)
  File.write(out, RustBilling.inputs.map { |c| JSON.generate(c) }.join("\n") + "\n")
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
