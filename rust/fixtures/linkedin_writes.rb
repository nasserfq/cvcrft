# frozen_string_literal: true

# The recording state of the LinkedIn import writes that read no PDF (rust/README.md, AI
# requests: LinkedIn import writes): their users, imports and résumés, reset before every server
# start and printed after every request, so record and replay compare Rust's writes with Rails'.
#
#   ruby rust/fixtures/linkedin_writes.rb reset                                   fixtures/db-reset.sh
#   ruby rust/fixtures/linkedin_writes.rb dump                                    fixtures/db-dump.sh
#   rust/rails-server --runner rust/fixtures/linkedin_writes.rb --inputs FILE     write the requests
#
# reset and dump are plain Ruby (psql) and read DATABASE_URL and DATABASE_NAME (cvcraft_rust_record
# or a cvcraft_rust_record_<suffix> copy; anything else is refused). They touch only the users under
# @li4b.rust.test (ids 3_000_000_951..), their résumés and LinkedIn imports.
require "base64"
require "digest"
require "json"
require "open3"
require "openssl"
require "securerandom"
require "uri"

module LinkedinWritesState
  DOMAIN = "li4b.rust.test"
  # BCrypt of "rust-record" at cost 4 (seed.rb's); its first 29 characters are the salt.
  PASSWORD = "$2a$04$Mmb4uL7.3i.F9llQbC4uaO09QoCE7wwwnq8JYfrqkSUCWYTUShBN."
  FIRST_ID = 3_000_000_951
  FIRST_IMPORT_ID = 3_000_040_001
  CREATED = "2026-11-03 10:20:30.123456"
  DATA = {
    "complete_name" => "سارة أحمد", "email" => "sara@example.test", "phone_number" => "+966500000000",
    "city" => "الرياض", "country" => "SA", "professional_summary" => "مهندسة <برمجيات> & بيانات",
    "work_experiences" => [
      { "job_title" => "Engineer", "company" => "Acme", "start_date" => "2020-01", "end_date" => "", "is_current" => true,
        "responsibilities" => [ "Built the API", "Led the team" ] }
    ],
    "educations" => [ { "degree" => "BSc", "institution" => "KSU", "start_date" => "2014", "end_date" => "2018", "gpa" => "4.5",
                        "is_current" => false } ],
    "skills" => [ { "category" => "Languages", "skill_names" => [ "Ruby", "Rust" ] } ],
    "certifications" => [],
    "languages" => [ { "language" => "Arabic", "proficiency" => "Native" } ]
  }.freeze
  # name => [locale, { import => [status, parsed_data, original_filename, with résumé] }]
  USERS = {
    "li-update" => [ "ar", { "a" => [ "completed", DATA, "profile.pdf", false ] } ],
    "li-update-en" => [ "en", { "a" => [ "completed", {}, "profile.pdf", false ] } ],
    "li-update-same" => [ "ar", { "a" => [ "completed", DATA, "profile.pdf", false ] } ],
    "li-update-pending" => [ "ar", { "a" => [ "processing", {}, "profile.pdf", false ] } ],
    "li-update-float" => [ "ar", { "a" => [ "completed", DATA.merge("score" => 3.5), "profile.pdf", false ] } ],
    "li-update-missing" => [ "ar", { "a" => [ "completed", DATA, "profile.pdf", false ] } ],
    "li-update-hash" => [ "ar", { "a" => [ "completed", DATA, "profile.pdf", false ] } ],
    "li-update-no-filename" => [ "ar", { "a" => [ "completed", DATA, nil, false ] } ],
    "li-update-other" => [ "ar", {} ],
    "li-save-existing" => [ "ar", { "a" => [ "completed", DATA, "profile.pdf", true ] } ],
    "li-save-pending" => [ "en", { "a" => [ "pending", {}, "profile.pdf", false ] } ],
    "li-destroy" => [ "ar", { "a" => [ "failed", {}, "profile.pdf", false ] } ],
    "li-destroy-other" => [ "en", {} ]
  }.freeze

  module_function

  def id(name) = FIRST_ID + USERS.keys.index(name)
  def resume_id(name) = id(name) + 100
  def ids = USERS.keys.map { |name| id(name) }

  def import_id(name, key = "a")
    keys = USERS.flat_map { |user, (_, imports)| imports.keys.map { |k| [ user, k ] } }
    FIRST_IMPORT_ID + keys.index([ name, key ])
  end

  def reset
    sql = +"BEGIN;\n"
    sql << "DELETE FROM linkedin_imports WHERE user_id IN (#{ids.join(',')});\n"
    sql << "DELETE FROM resumes WHERE user_id IN (#{ids.join(',')});\n"
    sql << "DELETE FROM users WHERE id IN (#{ids.join(',')}) OR email LIKE '%@#{DOMAIN}';\n"
    USERS.each do |name, (locale, imports)|
      sql << "INSERT INTO users (id, email, name, encrypted_password, locale, created_at, updated_at) VALUES " \
             "(#{id(name)}, '#{name}@#{DOMAIN}', 'LI4B #{name}', '#{PASSWORD}', '#{locale}', '#{CREATED}', '#{CREATED}');\n"
      imports.each do |key, (status, data, filename, with_resume)|
        if with_resume
          sql << "INSERT INTO resumes (id, user_id, title, complete_name, email, is_draft, source, created_at, updated_at) VALUES " \
                 "(#{resume_id(name)}, #{id(name)}, 'LI4B CV', 'LI4B #{name}', '#{name}@#{DOMAIN}', false, 'linkedin', " \
                 "'#{CREATED}', '#{CREATED}');\n"
        end
        sql << "INSERT INTO linkedin_imports (id, user_id, status, original_filename, parsed_data, resume_id, created_at, " \
               "updated_at) VALUES (#{import_id(name, key)}, #{id(name)}, '#{status}', " \
               "#{filename ? "'#{filename}'" : 'NULL'}, '#{JSON.generate(data).gsub("'", "''")}', " \
               "#{with_resume ? resume_id(name) : 'NULL'}, '#{CREATED}', '#{CREATED}');\n"
      end
    end
    sql << "COMMIT;\n"
    psql(sql)
  end

  def dump
    out = [ "linkedin writes imports:" ]
    psql(<<~SQL).each_line { |l| out << "  #{l.chomp}" }
      SELECT i.id - #{FIRST_IMPORT_ID}, u.email, i.status, i.original_filename, i.parsed_data::text,
             i.resume_id - u.id, i.extracted_text IS NULL, i.updated_at = i.created_at, i.updated_at > '2026-11-04'
      FROM linkedin_imports i JOIN users u ON u.id = i.user_id
      WHERE i.user_id IN (#{ids.join(',')}) ORDER BY i.id
    SQL
    out << "linkedin writes resumes:"
    psql(<<~SQL).each_line { |l| out << "  #{l.chomp}" }
      SELECT r.id - u.id, u.email, r.title, r.source FROM resumes r JOIN users u ON u.id = r.user_id
      WHERE r.user_id IN (#{ids.join(',')}) ORDER BY r.id
    SQL
    puts out
  end

  def database
    name = ENV.fetch("DATABASE_NAME", "cvcraft_rust_record")
    abort "#{name}: only the recording's database (cvcraft_rust_record or cvcraft_rust_record_*)" unless name.match?(/\Acvcraft_rust_record(_\w+)?\z/)
    name
  end

  def psql(sql)
    url = URI(ENV.fetch("DATABASE_URL"))
    url.path = "/#{database}"
    out, err, status = Open3.capture3("psql", "-X", "-q", "-A", "-t", "-v", "ON_ERROR_STOP=1", url.to_s, stdin_data: sql)
    abort "psql: #{err}" unless status.success?
    out.force_encoding(Encoding::UTF_8)
  end

  # --- the requests (Rails runner: the session cookies need the app's key) ---

  def session_cookie(data)
    env = Rack::MockRequest.env_for("https://example.test/")
    jar = ActionDispatch::Request.new(Rails.application.env_config.merge(env)).cookie_jar
    jar.encrypted["_cvcraft_session"] = { value: data }
    "_cvcraft_session=#{Rack::Utils.escape(jar["_cvcraft_session"])}"
  end

  def real_token(name)
    Digest::SHA256.digest("rust-record-li4b-#{name}")
  end

  def signed_in(name)
    session_cookie("session_id" => Digest::MD5.hexdigest("rust-record-li4b-#{name}"),
                   "warden.user.user.key" => [ [ id(name) ], PASSWORD[0, 29] ],
                   "_csrf_token" => Base64.urlsafe_encode64(real_token(name), padding: false))
  end

  # The global token, masked as csrf_meta_tags prints it (what the editor sends as X-CSRF-Token).
  def token(name)
    raw = OpenSSL::HMAC.digest("SHA256", real_token(name), "!real_csrf_token")
    pad = SecureRandom.random_bytes(32)
    Base64.urlsafe_encode64(pad + pad.bytes.zip(raw.bytes).map { |a, b| (a ^ b).chr }.join, padding: false)
  end

  def inputs
    abort "run with rust/rails-server's SECRET_KEY_BASE" unless Rails.application.secret_key_base == "rust-record-not-a-secret"

    cases = []
    # The editor's fetch(): JSON, the token in X-CSRF-Token, no Accept.
    editor = { "Content-Type" => "application/json" }
    form = { "Accept" => "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
             "Content-Type" => "application/x-www-form-urlencoded" }
    add = lambda do |name, method, path, body, headers: editor, csrf: :header|
      h = headers.merge("Cookie" => "#{signed_in(name)}; locale=#{USERS.fetch(name)[0]}")
      h["X-CSRF-Token"] = token(name) if csrf == :header
      body = body.merge("authenticity_token" => token(name)) if csrf == :form
      body = headers["Content-Type"] == "application/json" ? JSON.generate(body) : URI.encode_www_form(body) unless body.is_a?(String)
      cases << { "name" => "li-write-#{name}", "method" => method, "path" => path, "headers" => h, "body" => body }
    end
    member = ->(name) { "/linkedin-import/#{import_id(name)}" }
    edited = DATA.merge(
      "complete_name" => "سارة <أحمد> & Co", "id" => 7, "phone_number" => [ "+1" ],
      "work_experiences" => [ DATA["work_experiences"][0].merge("company" => "Beta", "extra" => "x"), "dropped",
                              { "job_title" => "Intern", "responsibilities" => [ "a", [ "nested" ] ] } ],
      "skills" => nil, "certifications" => false
    )
    add.("li-update", "PATCH", member.("li-update"), { parsed_data: edited })
    add.("li-update-en", "PATCH", member.("li-update-en"), { parsed_data: { complete_name: "Sara", city: nil, languages: [] } },
         headers: editor.merge("Accept" => "application/json"))
    add.("li-update-same", "PATCH", member.("li-update-same"), { parsed_data: DATA.to_a.reverse.to_h })
    add.("li-update-pending", "PATCH", member.("li-update-pending"), { parsed_data: DATA })
    add.("li-update-float", "PATCH", member.("li-update-float"), { parsed_data: DATA })
    add.("li-update-missing", "PATCH", member.("li-update-missing"), { parsed_data: {} })
    add.("li-update-hash", "PATCH", member.("li-update-hash"), { parsed_data: DATA.merge("educations" => { "0" => { "degree" => "MSc" } }) })
    add.("li-update-no-filename", "PATCH", member.("li-update-no-filename"), { parsed_data: DATA })
    add.("li-update-other", "PATCH", member.("li-update"), { parsed_data: DATA })
    # The editor's save posts no body.
    add.("li-save-existing", "POST", "#{member.('li-save-existing')}/save-to-cv", "")
    add.("li-save-pending", "POST", "#{member.('li-save-pending')}/save-to-cv", "")
    add.("li-destroy", "POST", member.("li-destroy"), { _method: "delete" }, headers: form, csrf: :form)
    add.("li-destroy-other", "POST", member.("li-save-pending"), { _method: "delete" }, headers: form, csrf: :form)
    cases
  end
end

case ARGV.first
when "reset" then LinkedinWritesState.reset
when "dump" then LinkedinWritesState.dump
when "--inputs"
  out = ARGV.fetch(1)
  File.write(out, LinkedinWritesState.inputs.map { |c| JSON.generate(c) }.join("\n") + "\n")
  puts "#{out}: #{File.readlines(out).size} requests"
else abort "usage: ruby rust/fixtures/linkedin_writes.rb reset|dump, or --inputs FILE under rust/rails-server --runner"
end
