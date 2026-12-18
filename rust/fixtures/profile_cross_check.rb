# frozen_string_literal: true

# The PDPL export and erasure, Rails and Rust in turn (rust/README.md, Account): a front door is
# running at FRONT_DOOR_URL (rust/fixtures/profile-cross-check starts one, with its fallback journal
# at FRONT_DOOR_JOURNAL), and this script, run by `rust/rails-server --runner`, seeds twin users
# with a row in every table the export reads and the erasure touches, then:
#
#   A. GET /profile/export for one twin from Rails (this process, Rails.application.call) and from
#      Rust (through the front door): the same status, type, file name and JSON, `exported_at`
#      aside (encrypted texts decrypted, the PDF bytes left out, every table in its order).
#   B. DELETE /profile (the page's form: POST with `_method=delete` and its token) for one twin
#      through Rails and for the other through Rust: the same redirect and notice, the session
#      signed out, and the same rows left behind: none of the twin's own, the cascaded Coach and
#      Seera Apply rows gone, the OTP codes sent to the email gone, a bystander's import of the
#      twin's résumé kept with no résumé, the coupon redemptions forgotten in Redis (CouponRedemptionStore), the bystander
#      untouched.
#
# None of the Rust requests may be in the fallback journal. Everything it writes is under
# @cross.profile.rust.test, removed first and last.
require "net/http"

module ProfileCrossCheck
  DOMAIN = "cross.profile.rust.test"
  COUPON = "CROSS-PROFILE"

  module_function

  def run
    @base = URI(ENV.fetch("FRONT_DOOR_URL"))
    @journal = ENV.fetch("FRONT_DOOR_JOURNAL")
    Sentry.configuration.propagate_traces = false if Sentry.initialized?
    @http = Net::HTTP.start(@base.host, @base.port)
    ActiveRecord::Base.uncached do
      clean!
      export_check
      clean!
      erase_check
      clean!
    end
    puts "profile cross-check: ok"
  ensure
    @http&.finish
  end

  def users = User.where("email LIKE ?", "%@#{DOMAIN}")

  def clean!
    ids = users.pluck(:id)
    ids.each { |id| CouponRedemptionStore.forget_user!(id) }
    emails = users.pluck(:email)
    conn = ActiveRecord::Base.connection
    unless ids.empty?
      list = ids.join(",")
      conn.execute("DELETE FROM coach_messages WHERE coach_chat_id IN (SELECT id FROM coach_chats WHERE user_id IN (#{list}))")
      %w[coach_chats apply_applications apply_matches apply_disclosures apply_profiles apply_preferences
         user_identities ai_translations cv_generations linkedin_imports cv_imports cv_analyses
         credit_ledger_entries credit_purchases coupon_redemptions].each do |table|
        conn.execute("DELETE FROM #{table} WHERE user_id IN (#{list})")
      end
      %w[work_experiences skills educations certifications languages].each do |table|
        conn.execute("DELETE FROM #{table} WHERE resume_id IN (SELECT id FROM resumes WHERE user_id IN (#{list}))")
      end
      conn.execute("DELETE FROM resumes WHERE user_id IN (#{list})")
    end
    OtpVerification.where(email: emails + [ "a@#{DOMAIN}", "b@#{DOMAIN}" ]).delete_all
    posting = conn.select_value("SELECT id FROM apply_postings WHERE external_id = 'cross-profile'")
    conn.execute("DELETE FROM apply_postings WHERE id = #{posting}") if posting
    conn.execute("DELETE FROM apply_employers WHERE identifier = 'cross-profile'")
    conn.execute("DELETE FROM coupons WHERE code = '#{COUPON}'")
    users.delete_all
  end

  def check(ok, what)
    return if ok

    journal = File.exist?(@journal.to_s) ? File.read(@journal).lines.last(3).join : ""
    abort "profile cross-check: #{what}\n#{journal}"
  end

  def fallbacks = File.exist?(@journal.to_s) ? File.read(@journal).lines.size : 0

  # --- seeding: a row in every table the export reads and the erasure touches ---

  def twin(name, posting, coupon)
    now = Time.utc(2026, 3, 4, 5, 6, 7)
    user = User.create!(email: "#{name}@#{DOMAIN}", name: "Cross #{name}", password: SecureRandom.hex(16), locale: "en")
    user.update_columns(created_at: now, updated_at: now)
    conn = ActiveRecord::Base.connection
    ins = lambda do |table, attrs|
      attrs = { created_at: now, updated_at: now }.merge(attrs)
      cols = attrs.keys.join(", ")
      vals = attrs.values.map { |v| conn.quote(v.is_a?(Hash) || v.is_a?(Array) ? v.to_json : v) }.join(", ")
      conn.select_value("INSERT INTO #{table} (#{cols}) VALUES (#{vals}) RETURNING id")
    end
    ins.call("user_identities", user_id: user.id, provider: "google_oauth2", uid: "uid-#{name}")
    resume = ins.call("resumes", user_id: user.id, complete_name: "Cross #{name}", email: "r@#{DOMAIN}",
                                 professional_summary: "Line one\nline \"two\" </script> \u2028", is_draft: false)
    draft = ins.call("resumes", user_id: user.id, complete_name: "Draft #{name}", is_draft: true)
    %w[work_experiences educations certifications languages].each { |t| ins.call(t, resume_id: resume) }
    Skill.new(resume_id: resume, skill_names: [ "Ruby", "Rust" ]).save!(validate: false)
    ins.call("ai_translations", user_id: user.id, resume_id: resume, status: "completed")
    ins.call("ai_translations", user_id: user.id, status: "failed")
    ins.call("cv_generations", user_id: user.id, resume_id: resume, status: "completed", ai_model: "cv_builder",
                               metadata: { "pdf_data" => "JVBERi0=", "pdf_generated" => true })
    ins.call("cv_generations", user_id: user.id, resume_id: draft, status: "failed", ai_model: "x")
    CvAnalysis.new(user_id: user.id, extracted_text: "analysed #{name}", status: "completed").save!(validate: false)
    CvImport.new(user_id: user.id, resume_id: resume, extracted_text: "imported #{name}").save!(validate: false)
    LinkedinImport.new(user_id: user.id, resume_id: draft, extracted_text: "linked #{name}").save!(validate: false)
    chat = ins.call("coach_chats", user_id: user.id, path: "/resumes/#{resume}", resume_id: resume)
    Coach::Message.new(coach_chat_id: chat, role: "user", content: "hello #{name}").save!(validate: false)
    ins.call("credit_ledger_entries", user_id: user.id, amount: 5, balance_after: 5, reason: "signup_bonus",
                                      idempotency_key: "cross-profile-#{name}")
    ins.call("credit_purchases", user_id: user.id, credits: 100, pack: "starter", amount_halalas: 1900)
    ins.call("coupon_redemptions", user_id: user.id, coupon_id: coupon, redeemed_at: now)
    ins.call("apply_preferences", user_id: user.id)
    ins.call("apply_profiles", user_id: user.id)
    ins.call("apply_matches", user_id: user.id, posting_id: posting, score: 80)
    ins.call("apply_applications", user_id: user.id, posting_id: posting, channel: "email")
    ins.call("apply_disclosures", user_id: user.id, channel: "email", employer_name: "Cross", consent_version: "1",
                                  recipient: "jobs@#{DOMAIN}")
    OtpVerification.insert!({ email: user.email, otp_code: "123456", expires_at: now + 600, created_at: now, updated_at: now })
    CouponRegistry.all.each { |c| CouponRedemptionStore.redeem!(user.id, c.code) }
    [ user.reload, resume ]
  end

  def seed!
    conn = ActiveRecord::Base.connection
    now = Time.current
    employer = conn.select_value(
      "INSERT INTO apply_employers (name, identifier, ats, created_at, updated_at) " \
      "VALUES ('Cross', 'cross-profile', 'email', #{conn.quote(now)}, #{conn.quote(now)}) RETURNING id"
    )
    posting = conn.select_value(
      "INSERT INTO apply_postings (employer_id, external_id, title, url, apply_url, fetched_at, created_at, updated_at) " \
      "VALUES (#{employer}, 'cross-profile', 'Cross', 'https://#{DOMAIN}/p', 'https://#{DOMAIN}/a', " \
      "#{conn.quote(now)}, #{conn.quote(now)}, #{conn.quote(now)}) RETURNING id"
    )
    coupon = conn.select_value(
      "INSERT INTO coupons (code, created_at, updated_at) VALUES ('#{COUPON}', #{conn.quote(now)}, #{conn.quote(now)}) RETURNING id"
    )
    a, a_resume = twin("a", posting, coupon)
    b, b_resume = twin("b", posting, coupon)
    bystander = User.create!(email: "c@#{DOMAIN}", name: "Cross c", password: SecureRandom.hex(16), locale: "en")
    # Someone else's imports of the twins' résumés: `dependent: :nullify` keeps them.
    imports = [ a_resume, b_resume ].map do |resume|
      import = CvImport.new(user_id: bystander.id, resume_id: resume, extracted_text: "bystander")
      import.save!(validate: false)
      import.id
    end
    [ a, b, bystander, imports ]
  end

  # --- requests ---

  def real_token(user) = Digest::SHA256.digest("cross-profile-#{user.id}")

  def cookie(user)
    session = { "session_id" => Digest::MD5.hexdigest("cross-profile-#{user.id}"),
                "warden.user.user.key" => [ [ user.id ], user.authenticatable_salt ],
                "_csrf_token" => Base64.urlsafe_encode64(real_token(user), padding: false) }
    env = Rack::MockRequest.env_for("https://example.test/")
    jar = ActionDispatch::Request.new(Rails.application.env_config.merge(env)).cookie_jar
    jar.encrypted["_cvcraft_session"] = { value: session }
    "_cvcraft_session=#{Rack::Utils.escape(jar['_cvcraft_session'])}; locale=#{user.locale}"
  end

  def token(user)
    raw = OpenSSL::HMAC.digest("SHA256", real_token(user), "!real_csrf_token")
    pad = SecureRandom.random_bytes(32)
    Base64.urlsafe_encode64(pad + pad.bytes.zip(raw.bytes).map { |a, b| (a ^ b).chr }.join, padding: false)
  end

  BROWSER = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) " \
            "Chrome/131.0.0.0 Safari/537.36"

  # Rails itself: [status, headers, body].
  def rails(method, path, user, body = nil)
    extra = body ? { "CONTENT_TYPE" => "application/x-www-form-urlencoded" } : {}
    env = Rack::MockRequest.env_for(
      "https://#{@base.host}:#{@base.port}#{path}",
      method:, input: body.to_s, "HTTP_COOKIE" => cookie(user), "HTTP_USER_AGENT" => BROWSER, **extra
    )
    status, headers, chunks = Rails.application.call(env)
    out = +""
    chunks.each { |chunk| out << chunk }
    chunks.close if chunks.respond_to?(:close)
    [ status, headers.transform_keys(&:downcase), out.force_encoding(Encoding::UTF_8) ]
  end

  # Through the front door: [status, headers, body].
  def rust(method, path, user, body = nil)
    req = Net::HTTPGenericRequest.new(method, !body.nil?, true, path,
                                      { "Cookie" => cookie(user), "User-Agent" => BROWSER })
    if body
      req["Content-Type"] = "application/x-www-form-urlencoded"
      req.body = body
    end
    res = @http.request(req)
    [ res.code.to_i, res.each_header.to_h, res.body.to_s.dup.force_encoding(Encoding::UTF_8) ]
  end

  def export_check
    a, = seed!
    before = fallbacks
    r_status, r_headers, r_body = rails("GET", "/profile/export", a)
    s_status, s_headers, s_body = rust("GET", "/profile/export", a)
    check(fallbacks == before, "GET /profile/export went to Rails")
    check(r_status == 200 && s_status == 200, "export status: Rails #{r_status}, Rust #{s_status}")
    %w[content-type content-disposition].each do |name|
      check(r_headers[name] == s_headers[name], "export #{name}: Rails #{r_headers[name].inspect}, Rust #{s_headers[name].inspect}")
    end
    rails_doc = JSON.parse(r_body)
    rust_doc = JSON.parse(s_body)
    check(rust_doc.delete("exported_at").to_s.match?(/\A\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ\z/), "export exported_at")
    rails_doc.delete("exported_at")
    check(rails_doc.keys == rust_doc.keys, "export keys: Rails #{rails_doc.keys}, Rust #{rust_doc.keys}")
    rails_doc.each_key do |key|
      check(rails_doc[key] == rust_doc[key], "export #{key}:\nRails #{rails_doc[key].inspect}\nRust  #{rust_doc[key].inspect}")
    end
    check(s_body.include?("hello a") && s_body.include?("analysed a") && !s_body.include?("JVBERi0="),
          "export decrypts and leaves the PDF out")
    # Byte for byte too, once the time is the same.
    r_text = r_body.sub(/"exported_at": "[^"]*"/, "")
    s_text = s_body.sub(/"exported_at": "[^"]*"/, "")
    at = (0...[ r_text.size, s_text.size ].max).find { |i| r_text[i] != s_text[i] }
    check(at.nil?, "export bytes differ at #{at}:\nRails #{r_text[[ at.to_i - 80, 0 ].max, 160].inspect}\nRust  #{s_text[[ at.to_i - 80, 0 ].max, 160].inspect}")
  end

  def residue(user)
    conn = ActiveRecord::Base.connection
    counts = {}
    %w[users].each { |t| counts[t] = conn.select_value("SELECT COUNT(*) FROM #{t} WHERE id = #{user.id}") }
    %w[user_identities resumes ai_translations cv_generations linkedin_imports cv_imports cv_analyses coach_chats
       credit_ledger_entries credit_purchases coupon_redemptions apply_preferences apply_profiles apply_matches
       apply_applications apply_disclosures].each do |t|
      counts[t] = conn.select_value("SELECT COUNT(*) FROM #{t} WHERE user_id = #{user.id}")
    end
    counts["otp_verifications"] = OtpVerification.where(email: user.email).count
    counts["redis"] = CouponRegistry.all.count { |c| CouponRedemptionStore.redeemed?(user.id, c.code) }
    counts
  end

  def erase_check
    a, b, bystander, imports = seed!
    orphans = %w[work_experiences skills educations certifications languages coach_messages]
    before_rows = orphans.to_h { |t| [ t, ActiveRecord::Base.connection.select_value("SELECT COUNT(*) FROM #{t}") ] }
    form = ->(user) { URI.encode_www_form("_method" => "delete", "authenticity_token" => token(user)) }
    r_status, r_headers, = rails("POST", "/profile", a, form.call(a))
    before = fallbacks
    s_status, s_headers, = rust("POST", "/profile", b, form.call(b))
    check(fallbacks == before, "DELETE /profile went to Rails")
    check(r_status == 302 && s_status == 302, "erase status: Rails #{r_status}, Rust #{s_status}")
    check(URI(r_headers["location"]).path == "/" && URI(s_headers["location"]).path == "/",
          "erase location: Rails #{r_headers['location']}, Rust #{s_headers['location']}")
    ra = residue(a)
    rb = residue(b)
    check(ra == rb, "erase leaves different rows:\nRails #{ra}\nRust  #{rb}")
    check(ra.values.all?(&:zero?), "erase leaves rows: #{ra}")
    after_rows = orphans.to_h { |t| [ t, ActiveRecord::Base.connection.select_value("SELECT COUNT(*) FROM #{t}") ] }
    orphans.each do |t|
      check(before_rows[t] - after_rows[t] == 2,
            "erase #{t}: #{before_rows[t]} before, #{after_rows[t]} after")
    end
    kept = CvImport.where(id: imports).pluck(:resume_id)
    check(kept == [ nil, nil ], "the bystander's imports: #{kept}")
    check(User.exists?(bystander.id), "the bystander is gone")
    # Signed out, with the notice for the next page.
    [ [ "Rails", r_headers ], [ "Rust", s_headers ] ].each do |who, headers|
      set = Array(headers["set-cookie"]).join("\n")
      raw = set[/_cvcraft_session=([^;]+)/, 1]
      check(raw, "#{who} wrote no session")
      env = Rack::MockRequest.env_for("https://example.test/", "HTTP_COOKIE" => "_cvcraft_session=#{raw}")
      session = ActionDispatch::Request.new(Rails.application.env_config.merge(env)).cookie_jar.encrypted["_cvcraft_session"]
      check(session && !session.key?("warden.user.user.key"), "#{who} left the user signed in: #{session.inspect}")
      notice = session.dig("flash", "flashes", "notice")
      check(notice == I18n.t("pdpl_profile.deleted_notice", locale: :en), "#{who} notice: #{notice.inspect}")
    end
  end
end

ProfileCrossCheck.run
