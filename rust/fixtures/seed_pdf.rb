# frozen_string_literal: true

# The CV PDF cases of the Rust port (rust/README.md, CV PDFs): users and résumés with fixed ids
# whose PDFs Rust draws (rust/app/src/cv_pdf/) and Rails draws (Prawn), and the stored PDFs of
# their AI generations. Written straight to the tables, as seed.rb does.
#
#   rust/rails-server --runner rust/fixtures/seed_pdf.rb                seed (db-reset.sh does)
#   rust/rails-server --runner rust/fixtures/seed_pdf.rb --rails DIR    seed, then write Prawn's
#       PDF of every résumé in every template to DIR/<resume>-<template>.pdf (or .error)
#   rust/rails-server --runner rust/fixtures/seed_pdf.rb --inputs FILE  write the replay's HTTP cases
#   rust/rails-server --runner rust/fixtures/seed_pdf.rb --drawn FILE   write the cases whose PDF Rust
#       draws (rust/fixtures/pdf-http-cross-check)
#
# rust/fixtures/pdf-render-cross-check runs the second form against Rust's drawings of the same
# rows. Refuses any database but cvcraft_rust_record(_*).
module RustSeedPdf
  RECORD_SECRET_KEY_BASE = "rust-record-not-a-secret"
  PASSWORD = "$2a$04$672Kk.CJF1D0cUTeopvR1uUOkB3iPCaeKuhmhOnCx2POVlObkm5Iq"

  USERS = {
    en: { id: 3_000_008_001, email: "rust-pdf-en@example.test", name: "Rust PDF", locale: "en" },
    ar: { id: 3_000_008_002, email: "rust-pdf-ar@example.test", name: "Rust PDF Arabic", locale: "ar" },
    limited: { id: 3_000_008_003, email: "rust-pdf-limited@example.test", name: "Rust PDF Limited", locale: "en" }
  }.freeze

  SUMMARY = "Operations and product leader with 12+ years of experience scaling digital services across " \
            "fintech and logistics. Led cross-functional teams of up to 40 people, launched platforms used by " \
            "over two million customers, and cut operating costs by 18% through process automation and " \
            "data-driven planning. Known for turning strategy into measurable delivery."

  LONG_BULLET = "Owned the end-to-end delivery of a multi-country platform migration, coordinating " \
                "engineering, finance, legal and customer support so that 1.4 million accounts moved " \
                "without a single day of downtime or a lost transaction."

  # Each résumé: its columns, then its rows. Every case draws in all eleven templates.
  RESUMES = {
    sample: 3_000_008_101,
    long: 3_000_008_102,
    minimal: 3_000_008_103,
    special: 3_000_008_104,
    sidebar: 3_000_008_105,
    draft_education: 3_000_008_106,
    dates: 3_000_008_107,
    arabic: 3_000_008_108,
    parse_date: 3_000_008_109,
    float_skills: 3_000_008_110,
    other_user: 3_000_008_111,
    limited: 3_000_008_112,
    limited_arabic: 3_000_008_113
  }.freeze

  # The AI generations whose stored PDFs GET /cv_generations/:id/download_pdf, view_pdf and preview
  # send (CvGenerator::PdfRenderer::VERSION is "2.2").
  GENERATIONS = {
    current: 3_000_008_201,
    stale: 3_000_008_202,
    no_pdf: 3_000_008_203,
    other_user: 3_000_008_204,
    arabic_filename: 3_000_008_205,
    cv_builder: 3_000_008_206,
    failed: 3_000_008_207,
    null_metadata: 3_000_008_208,
    strict_base64: 3_000_008_209,
    empty_filename: 3_000_008_210,
    processing: 3_000_008_211,
    redraw: 3_000_008_212,
    redraw_no_resume: 3_000_008_213
  }.freeze

  # What POST /admin/cv_generations/regenerate_all_pdfs redraws :redraw from (and :redraw_no_resume,
  # with no résumé, does not): the lists the templates read, a work experience normalize splits.
  REDRAW_DATA = {
    "professional_summary" => "Redrawn summary: operations <leader> & builder.",
    "work_experiences" => [ { "job_title" => "Director", "description" => "Led teams.\n\nCut costs." } ],
    "skills" => [ { "category" => "Leadership", "details" => "Coaching, Hiring" }, { "category" => nil, "details" => "Orphan" } ],
    "educations" => [ { "degree" => "MBA", "institution" => "King Saud University", "start_date" => "2014", "end_date" => "2016" } ],
    "certifications" => [ { "name" => "PMP", "organization" => "PMI", "date" => nil } ],
    "languages" => [ { "language" => "Arabic", "proficiency" => "Native" } ]
  }.freeze

  module_function

  def at(minutes)
    Time.utc(2026, 12, 1, 9, 0, 0) + (minutes * 60)
  end

  def role(job_title, company, start_date, end_date, current, responsibilities)
    { job_title:, company:, start_date:, end_date:, is_current: current,
      responsibilities: responsibilities.is_a?(Array) ? responsibilities.to_json : responsibilities }
  end

  def cvs
    {
      sample: {
        resume: { complete_name: "Sara Al-Ahmad", email: "sara@example.com", phone_number: "+966 50 123 4567",
                  city: "Riyadh", country: "Saudi Arabia", professional_summary: SUMMARY },
        work: [
          role("Business Analyst", "Crescent Consulting Group", "2013-07", "2016-12", false,
               [ "Delivered process redesign projects for banking and retail clients in the GCC region.",
                 "Produced executive dashboards that became the standard reporting pack for 9 clients." ]),
          role("Senior Operations Manager", "Bluepeak Logistics", "2017-01", "2021-02", false,
               [ "Managed last-mile delivery operations for 14 cities with a 1,200-driver network.",
                 "Built a demand forecasting model that lowered missed delivery windows by 27%.",
                 "Rolled out a warehouse management system across 6 sites with zero service downtime." ]),
          role("Director of Product Operations", "Northwind Digital Services", "2021-03", nil, true,
               [ "Lead a 40-person product operations organisation across three countries and five product lines.",
                 "Launched a self-service payments platform that reached 2.1M active customers in 18 months.",
                 "Introduced quarterly OKR planning, raising on-time roadmap delivery from 61% to 89%.",
                 "Reduced vendor and cloud spend by 18% through contract consolidation and usage reviews." ])
        ],
        educations: [
          { degree: "MBA, Strategy and Operations", institution: "King Saud University", start_date: "2014", end_date: "2016" },
          { degree: "BSc Industrial Engineering", institution: "King Fahd University of Petroleum and Minerals",
            start_date: "2009", end_date: "2013" }
        ],
        skills: [
          { category: "Leadership", skill_names: [ "Team building", "Stakeholder management", "Change management", "Coaching" ] },
          { category: "Operations", skill_names: [ "Process improvement", "Lean Six Sigma", "Supply chain", "Vendor management" ] },
          { category: "Product", skill_names: [ "Roadmapping", "OKRs", "Agile delivery", "Customer research" ] },
          { category: "Tools", skill_names: [ "SQL", "Power BI", "Jira", "Excel modelling", "SAP" ] }
        ],
        certifications: [
          { name: "Project Management Professional (PMP)", organization: "PMI", date: "2019" },
          { name: "Lean Six Sigma Black Belt", organization: "ASQ", date: "2018" },
          { name: "Certified Scrum Product Owner", organization: "Scrum Alliance", date: "2021" }
        ],
        languages: [
          { language: "Arabic", proficiency: "Native" },
          { language: "English", proficiency: "Fluent" },
          { language: "French", proficiency: "Intermediate" }
        ]
      },
      long: {
        resume: { complete_name: "Abdulrahman Mohammed Al-Qahtani", email: "abdulrahman.alqahtani@example.com",
                  phone_number: "+966 55 987 6543", city: "Dammam", country: "Saudi Arabia",
                  professional_summary: ([ SUMMARY ] * 3).join(" "),
                  professional_summary_english: "Unused: the stored summary comes first." },
        work: (1..8).map do |i|
          role("Programme Director #{i}", "Company Number #{i} for Industrial and Logistics Services",
               format("%04d-%02d", 2024 - (i * 2), (i % 12) + 1), format("%04d-%02d", 2025 - (i * 2), (i % 12) + 1), false,
               Array.new(4) { |j| "#{j + 1}. #{LONG_BULLET}" })
        end,
        educations: (1..3).map do |i|
          { degree: "Master of Science in Systems Engineering and Management, track #{i}",
            institution: "University of Example #{i}", start_date: "20#{10 + i}-09", end_date: "20#{12 + i}-06" }
        end,
        skills: (1..12).map do |i|
          { category: "Category #{i}", skill_names: Array.new(6) { |j| "Skill #{i}.#{j} with a longer name" } }
        end,
        certifications: (1..6).map do |i|
          { name: "Certified Professional in a Very Long Certification Name Number #{i}",
            organization: "International Association for Certification Standards", date: "20#{10 + i}" }
        end,
        languages: [
          { language: "Arabic", proficiency: "Native" }, { language: "English", proficiency: "Full professional" },
          { language: "German", proficiency: "Elementary" }, { language: "Spanish", proficiency: "Elementary" }
        ]
      },
      minimal: {
        resume: { complete_name: "Solo" },
        work: [], educations: [], skills: [], certifications: [], languages: []
      },
      special: {
        resume: { complete_name: "  José Müller-Øberg  ", email: "jose@example.com", phone_number: nil,
                  city: "São Paulo", country: nil,
                  professional_summary: "  “Quoted” summary — with €100, 50% more, naïve café, résumé.\n\n" \
                                        "Second paragraph\twith a tab, a no-break space and   spaces.\n" \
                                        "Averyveryveryverylongunbreakablewordthatcannotfitonasinglelineatallbecauseitisfartoolongtofit " \
                                        "and well-known hyphenated-words-that-wrap ends here." },
        work: [
          role("Senior Engineer — Platform", "Ünïcødé GmbH", "2019-05", "2021-08", false,
               " First duty line\n\n  Second duty – with en dash \n"),
          role("Engineer", "Ac'me & Co.", "2016-01", "2019-04", false,
               [ "  padded  ", "", nil, "• already bulleted", "A duty that is long enough to wrap onto a second line in every one of the templates for sure." ]),
          role("Intern", "Short", "2015-06", "2015-09", false, nil),
          role("Wrapper", "Narrow", "2014-01", "2014-12", false,
               [ "x" * 260, "a-b-c-d " * 30, "#{'w' * 80} tail", "trailing spaces     ", "--leading hyphens and dashes--" ])
        ],
        educations: [ { degree: "  BSc ", institution: nil, start_date: nil, end_date: "2015" } ],
        skills: [
          { category: nil, skill_names: [ "Orphan skill" ] },
          { category: "Legacy", name: "Ruby", level: "Expert", skill_names: nil },
          { category: "  ", name: nil, level: nil, skill_names: [] },
          { category: "Mixed", skill_names: [ "A", nil, "C" ] }
        ],
        certifications: [
          { name: "No Date Cert", organization: "Org", date: nil },
          { name: "No Org Cert", organization: "  ", date: "2020" },
          { name: "  ", organization: "Hidden", date: "2021" },
          { name: "Long Date", organization: "Org", date: "January 2020 to December 2023, renewed" },
          { name: "N" * 120, organization: "O" * 90, date: "2022" },
          { name: "Joined", organization: "word-split mid fragment", date: "Dec 2019 – Jan 2020" }
        ],
        languages: [ { language: nil, proficiency: "Fluent" }, { language: "Ñandú", proficiency: nil }, { language: "  ", proficiency: "  " } ]
      },
      sidebar: {
        resume: { complete_name: "Side Bar", email: "side@example.com", phone_number: "+1 555 0100", city: "Austin",
                  country: "USA", professional_summary: "Short summary." },
        work: [ role("Engineer", "Tiny Co", "2020-01", nil, true, [ "One duty." ]) ],
        educations: [ { degree: "BSc", institution: "MIT", start_date: "2010", end_date: "2014" } ],
        skills: (1..30).map { |i| { category: "Skill group #{i}", skill_names: [ "Alpha", "Beta", "Gamma", "Delta #{i}" ] } },
        certifications: [],
        languages: (1..8).map { |i| { language: "Language #{i}", proficiency: "Level #{i}" } }
      },
      draft_education: {
        resume: { complete_name: "Draft Education", email: "draft@example.com", phone_number: "1", city: "Jeddah",
                  country: "Saudi Arabia", professional_summary: "Has its education in the draft only.",
                  draft_data: { "education" => [
                    { "qualification" => "Diploma", "school" => "Old School", "from" => "2001", "to" => "2003" },
                    { "degree" => "", "qualification" => "Ignored", "university" => "Uni", "start_date" => "2004", "end_date" => nil },
                    "not a hash"
                  ] } },
        work: [], skills: [], certifications: [], languages: []
      },
      dates: {
        resume: { complete_name: "Date Formats", email: "dates@example.com", phone_number: "2", city: "Doha",
                  country: "Qatar", professional_summary: "```json\nFenced summary text.\n```" },
        work: [
          role("Slash Month", "A", "2021/3", "2022/1", false, [ "a" ]),
          role("Month Slash", "B", "03/2019", "2020", false, [ "b" ]),
          role("Year Only", "C", "2015", "2016", false, [ "c" ]),
          role("Current Two", "D", "2018-05-17", nil, true, [ "d" ]),
          role("Current One", "E", "2022-11", nil, true, [ "e" ]),
          role("Blank Start", "F", nil, nil, false, [ "f" ]),
          role("Bad Month", "G", "2020-13", nil, false, [ "g" ])
        ],
        educations: [], skills: [], certifications: [], languages: []
      },
      arabic: {
        resume: { complete_name: "Arabic Summary", professional_summary: "ملخص بالعربية" },
        work: [], educations: [], skills: [], certifications: [], languages: []
      },
      parse_date: {
        resume: { complete_name: "Parse Date", professional_summary: "Plain." },
        work: [ role("Engineer", "Parsed", "March 2020", nil, false, [ "x" ]) ],
        educations: [], skills: [], certifications: [], languages: []
      },
      float_skills: {
        resume: { complete_name: "Float Skills", professional_summary: "Plain." },
        work: [], educations: [],
        skills: [ { category: "Numbers", skill_names: [ 1.5, 2 ] } ],
        certifications: [], languages: []
      },
      other_user: {
        user: :ar,
        resume: { complete_name: "Someone Else", professional_summary: "Not yours." },
        work: [], educations: [], skills: [], certifications: [], languages: []
      }
    }.then do |all|
      all.merge(limited: all[:sample].merge(user: :limited), limited_arabic: all[:arabic].merge(user: :limited))
    end
  end

  # A one-page PDF with its own text: the stored PDFs are sent as they are, byte for byte.
  def tiny_pdf(text)
    stream = "BT /F1 12 Tf 72 720 Td (#{text}) Tj ET"
    objects = [ "<< /Type /Catalog /Pages 2 0 R >>",
                "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>",
                "<< /Length #{stream.bytesize} >>\nstream\n#{stream}\nendstream" ]
    pdf = +"%PDF-1.4\n"
    offsets = objects.each_with_index.map do |body, index|
      offset = pdf.bytesize
      pdf << "#{index + 1} 0 obj\n#{body}\nendobj\n"
      offset
    end
    xref = pdf.bytesize
    pdf << "xref\n0 #{objects.size + 1}\n0000000000 65535 f \n"
    offsets.each { |offset| pdf << format("%010d 00000 n \n", offset) }
    pdf << "trailer\n<< /Size #{objects.size + 1} /Root 1 0 R >>\nstartxref\n#{xref}\n%%EOF\n"
  end

  def stored(name, **extra)
    { "pdf_generated" => true, "pdf_data" => Base64.encode64(tiny_pdf(name)),
      "pdf_filename" => "#{name}_CV.pdf", "pdf_version" => "2.2", "ats_template" => "harvard_classic" }.merge(extra)
  end

  # Each generation: owner, status, ai_model and metadata (nil is SQL NULL).
  def generations
    {
      current: [ :en, "completed", "gpt-4o-mini", stored("Current") ],
      # Older layout, nothing to redraw from: Rails keeps sending the old PDF.
      stale: [ :en, "completed", "gpt-4o-mini", stored("Stale", "pdf_version" => "2.1") ],
      no_pdf: [ :en, "completed", "gpt-4o-mini", { "pdf_generated" => false, "pdf_error" => "Prawn failed" } ],
      other_user: [ :ar, "completed", "gpt-4o-mini", stored("Other") ],
      arabic_filename: [ :en, "completed", "gpt-4o-mini", stored("Arabic", "pdf_filename" => "سيرة_CV.pdf") ],
      cv_builder: [ :en, "completed", "cv_builder",
                    stored("Builder", "pdf_generated" => "true").except("pdf_filename", "pdf_version") ],
      failed: [ :en, "failed", "gpt-4o-mini", stored("Failed").except("pdf_version") ],
      null_metadata: [ :en, "completed", "gpt-4o-mini", nil ],
      strict_base64: [ :en, "completed", "gpt-4o-mini",
                       stored("Strict", "pdf_data" => Base64.strict_encode64(tiny_pdf("Strict"))) ],
      empty_filename: [ :en, "completed", "gpt-4o-mini", stored("Empty", "pdf_filename" => "") ],
      processing: [ :en, "processing", "gpt-4o-mini", stored("Processing").except("pdf_generated") ],
      # Redrawn by the admin's regenerate_all_pdfs: pdf_error goes, the PDF keys are rewritten in
      # place and the new ones appended, the floats written back as Ruby spells them.
      redraw: [ :en, "completed", "gpt-4o-mini",
                stored("Redraw", "pdf_error" => "Prawn failed", "pdf_version" => "2.1", "temperature" => 0.7,
                       "score" => 12_345.678, "notes" => "<b>&</b>", "generated_data" => REDRAW_DATA) ],
      redraw_no_resume: [ :ar, "completed", "gpt-4o-mini", stored("NoResume", "generated_data" => REDRAW_DATA) ]
    }
  end

  def check_database!
    database = ActiveRecord::Base.connection.current_database
    return if database.match?(/\Acvcraft_rust_record(_\w+)?\z/)

    abort "#{database}: seed only the recording's database (cvcraft_rust_record or cvcraft_rust_record_*)"
  end

  def seed!
    check_database!
    user_ids = USERS.values.map { |u| u[:id] }
    ActiveRecord::Base.transaction do
      resume_ids = RESUMES.values | Resume.where(user_id: user_ids).ids
      [ CvGeneration, AiTranslation, CvAnalysis ].each { |m| m.where(user_id: user_ids).delete_all }
      [ WorkExperience, Skill, Education, Certification, Language ].each { |m| m.where(resume_id: resume_ids).delete_all }
      Resume.where(id: resume_ids).delete_all
      User.where(id: user_ids).delete_all
      USERS.each_value do |user|
        User.insert!(user.merge(encrypted_password: PASSWORD, created_at: at(0), updated_at: at(0)))
      end

      row_id = 3_000_008_000_000
      cvs.each_with_index do |(key, cv), index|
        resume_id = RESUMES.fetch(key)
        user_id = USERS.fetch(cv[:user] || :en)[:id]
        Resume.insert!({ id: resume_id, user_id:, is_draft: false, source: "manual", draft_data: {},
                         created_at: at(index), updated_at: at(index) }.merge(cv[:resume]))
        stamp = { resume_id:, created_at: at(index), updated_at: at(index) }
        cv.fetch(:work, []).each { |w| WorkExperience.insert!(stamp.merge(w, id: row_id += 1)) }
        cv.fetch(:educations, []).each { |e| Education.insert!(stamp.merge(e, id: row_id += 1)) }
        # skill_names is `serialize coder: JSON`: insert! writes the list as JSON text.
        cv.fetch(:skills, []).each { |s| Skill.insert!(stamp.merge(s, id: row_id += 1)) }
        cv.fetch(:certifications, []).each { |c| Certification.insert!(stamp.merge(c, id: row_id += 1)) }
        cv.fetch(:languages, []).each { |l| Language.insert!(stamp.merge(l, id: row_id += 1)) }
      end
      generations.each_with_index do |(key, (user, status, ai_model, metadata)), index|
        CvGeneration.insert!({ id: GENERATIONS.fetch(key), user_id: USERS.fetch(user)[:id],
                               resume_id: user == :en ? RESUMES[:sample] : nil, job_description: "Rust PDF #{key}",
                               ai_model:, status:, metadata:, is_draft: false, draft_data: {},
                               created_at: at(index), updated_at: at(index) })
      end
    end
  end

  def session_cookie(data)
    env = Rack::MockRequest.env_for("https://example.test/")
    jar = ActionDispatch::Request.new(Rails.application.env_config.merge(env)).cookie_jar
    jar.encrypted["_cvcraft_session"] = { value: data }
    "_cvcraft_session=#{Rack::Utils.escape(jar["_cvcraft_session"])}"
  end

  def signed_in(user)
    { "session_id" => Digest::MD5.hexdigest("rust-record-pdf-#{user}"),
      "warden.user.user.key" => [ [ USERS.fetch(user)[:id] ], PASSWORD[0, 29] ],
      "_csrf_token" => Base64.urlsafe_encode64(Digest::SHA256.digest("rust-record-pdf-#{user}"), padding: false) }
      .then { |data| session_cookie(data) }
  end

  # The HTTP cases. The replay's (rust/inputs/resume_pdf.jsonl, `inputs`) are those whose answers are
  # the same bytes from Rails and Rust: the PDFs Rails draws, the stored ones, redirects, 404s, the 429.
  # A PDF Rust draws has other bytes than Prawn's (rust/README.md, CV PDFs), so those cases
  # (`drawn`) are checked by rust/fixtures/pdf-http-cross-check instead: status, headers, session,
  # and the PDF's pages, text runs and positions.
  def inputs
    cases = []
    add = case_adder(cases)
    resume, generation = paths
    en = cookie(:en)
    ar = cookie(:ar)
    limited = cookie(:limited)

    # The builder's PDF where Rails draws it (counted: :en makes 4 of its 10 a minute).
    add.("pdf-resume-special-filename", resume.(:special, "template=simple_clean_gray"), en) # non-ASCII name
    add.("pdf-resume-dates-original", resume.(:dates, "template=original_classic"), en) # sort ties
    add.("pdf-resume-arabic", resume.(:arabic), en) # text PdfText.sanitize changes
    add.("pdf-resume-draft-preview", resume.(:draft_education, "preview=true"), en) # draft data
    # Not counted.
    add.("pdf-resume-other-user", resume.(:other_user), en)
    add.("pdf-resume-missing", "/resumes/3000008999/generate_pdf", en)
    add.("pdf-resume-signed-out", resume.(:sample), nil)
    add.("pdf-resume-head-other-user", resume.(:other_user), en, "HEAD")
    add.("pdf-resume-ar-other", resume.(:sample), ar)
    # 10 a minute: ten PDFs Rails draws for :limited, then the 11th, one Rust would draw, is
    # refused (by Rust), and a 12th (by Rails).
    10.times { |n| add.("pdf-resume-limited-#{format("%02d", n + 1)}", resume.(:limited_arabic), limited) }
    add.("pdf-resume-limited-11-rust", resume.(:limited, "template=harvard_classic"), limited)
    add.("pdf-resume-limited-12-rails", resume.(:limited_arabic), limited)

    # The stored PDFs of AI generations.
    add.("pdf-generation-download", generation.(:current, "download_pdf"), en)
    add.("pdf-generation-view", generation.(:current, "view_pdf"), en)
    add.("pdf-generation-preview", generation.(:current, "preview"), en)
    add.("pdf-generation-regenerate", generation.(:current, "download_pdf", "regenerate=1"), en)
    add.("pdf-generation-view-blank-regenerate", generation.(:current, "view_pdf", "regenerate="), en)
    add.("pdf-generation-stale", generation.(:stale, "download_pdf"), en) # redrawn: Rails
    add.("pdf-generation-no-pdf", generation.(:no_pdf, "download_pdf"), en)
    add.("pdf-generation-no-pdf-view", generation.(:no_pdf, "view_pdf"), en)
    add.("pdf-generation-other-user", generation.(:other_user, "download_pdf"), en)
    add.("pdf-generation-arabic-filename", generation.(:arabic_filename, "download_pdf"), en) # Rails
    add.("pdf-generation-arabic-filename-view", generation.(:arabic_filename, "view_pdf"), en)
    add.("pdf-generation-cv-builder", generation.(:cv_builder, "download_pdf"), en)
    add.("pdf-generation-failed", generation.(:failed, "download_pdf"), en)
    add.("pdf-generation-null-metadata", generation.(:null_metadata, "download_pdf"), en)
    add.("pdf-generation-strict-base64", generation.(:strict_base64, "download_pdf"), en)
    add.("pdf-generation-empty-filename", generation.(:empty_filename, "download_pdf"), en)
    add.("pdf-generation-processing", generation.(:processing, "view_pdf"), en)
    add.("pdf-generation-missing", "/cv_generations/3000008999/download_pdf", en)
    add.("pdf-generation-signed-out", generation.(:current, "download_pdf"), nil)
    add.("pdf-generation-head", generation.(:current, "view_pdf"), en, "HEAD")
    add.("pdf-generation-ar", generation.(:other_user, "view_pdf"), ar)
    add.("pdf-generation-preview-resume", "/cv_generations/#{RESUMES[:sample]}/preview_resume", en)
    add.("pdf-generation-preview-resume-other-user", "/cv_generations/#{RESUMES[:other_user]}/preview_resume", en)
    cases
  end

  # The cases whose PDF Rust draws, for rust/fixtures/pdf-http-cross-check (each with the rate
  # limit cleared first): every template, the preview, the template fallbacks.
  def drawn
    cases = []
    add = case_adder(cases)
    resume, = paths
    en = cookie(:en)
    add.("drawn-default", resume.(:sample), en)
    add.("drawn-preview", resume.(:sample, "preview=true"), en)
    add.("drawn-unknown-template", resume.(:minimal, "template=no_such_style"), en)
    add.("drawn-blank-template", resume.(:long, "template="), en)
    add.("drawn-repeated-template", resume.(:sidebar, "template=original_classic&template=infographic_light"), en)
    add.("drawn-ar-locale", resume.(:sample), "#{signed_in(:en)}; locale=ar")
    %i[sample long minimal sidebar draft_education].each do |key|
      AtsStylePresets::AtsStyleCatalog.styles.map(&:key).each do |template|
        add.("drawn-#{key}-#{template}", resume.(key, "template=#{template}"), en)
      end
    end
    # The builder's download (Api::TranslationsController#export_pdf, the job run inline).
    export = ->(key, query = nil) { "/api/export_pdf?resume_id=#{RESUMES.fetch(key)}#{"&#{query}" if query}" }
    add.("drawn-export-default", export.(:sample), en)
    add.("drawn-export-sidebar", export.(:sidebar, "template=infographic_light"), en)
    add.("drawn-export-unknown-template", export.(:minimal, "template=no_such_style"), en)
    add.("drawn-export-view", export.(:long, "view_in_browser=true"), en)
    cases
  end

  def cookie(user)
    user == :ar ? "#{signed_in(:ar)}; locale=ar" : "locale=en; #{signed_in(user)}"
  end

  PAGE = { "Accept" => "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8" }.freeze

  def case_adder(cases)
    abort "run with rust/rails-server's SECRET_KEY_BASE" unless Rails.application.secret_key_base == RECORD_SECRET_KEY_BASE

    lambda do |name, path, cookie, method = "GET"|
      headers = cookie ? PAGE.merge("Cookie" => cookie) : PAGE
      cases << { "name" => name, "method" => method, "path" => path, "headers" => headers }
    end
  end

  def paths
    [ ->(key, query = nil) { "/resumes/#{RESUMES.fetch(key)}/generate_pdf#{"?#{query}" if query}" },
      ->(key, action, query = nil) { "/cv_generations/#{GENERATIONS.fetch(key)}/#{action}#{"?#{query}" if query}" } ]
  end

  # The bytes ResumePdfService wrote to its temporary file.
  def prawn_pdf(resume, key)
    Pathname(ResumePdfService.generate_pdf(resume, template: key).fetch(:path)).binread
  end

  # Prawn's PDF of every résumé in every template, as GET /resumes/:id/generate_pdf draws it.
  def write_rails(dir)
    FileUtils.mkdir_p(dir)
    keys = AtsStylePresets::AtsStyleCatalog.styles.map(&:key)
    RESUMES.each do |name, id|
      resume = Resume.find(id)
      keys.each do |key|
        base = File.join(dir, "#{name}-#{key}")
        begin
          File.binwrite("#{base}.pdf", prawn_pdf(resume, key))
        rescue => e
          File.write("#{base}.error", "#{e.class}: #{e.message}")
        end
      end
    end
  end
end

if $PROGRAM_NAME == __FILE__ || defined?(Rails::Command::RunnerCommand)
  RustSeedPdf.seed!
  case ARGV[0]
  when "--rails" then RustSeedPdf.write_rails(ARGV.fetch(1))
  when "--inputs", "--drawn"
    out = ARGV.fetch(1)
    cases = ARGV[0] == "--inputs" ? RustSeedPdf.inputs : RustSeedPdf.drawn
    File.write(out, cases.map { |c| JSON.generate(c) }.join("\n") + "\n")
    puts "#{out}: #{cases.size} requests"
  when nil then nil
  else abort "unknown option #{ARGV[0]}"
  end
end
