# frozen_string_literal: true

# The recording state of the Coach and Seera Apply writes (rust/README.md, Coach and Seera Apply
# writes): the coach's POSTs (a chat, a message, accept, reject, send_to_seera) and Seera Apply's
# PATCHes. Their users, chats, messages, profiles, preferences, applications, rate limits and jobs
# are reset before every server start and printed after every request, so record and replay compare
# Rust's writes with Rails' (rows with their decrypted text, rate-limit entries, queued jobs).
#
#   ruby rust/fixtures/coach_writes.rb reset                                   fixtures/db-reset.sh
#   ruby rust/fixtures/coach_writes.rb dump                                    fixtures/db-dump.sh
#   rust/rails-server --runner rust/fixtures/coach_writes.rb --inputs FILE     write the requests
#
# reset and dump are plain Ruby (psql for Postgres, a socket for Redis) and read DATABASE_URL,
# DATABASE_NAME (cvcraft_rust_record or a cvcraft_rust_record_<suffix> copy; anything else is
# refused), CACHE_DATABASE_NAME and REDIS_URL. They touch only the users under @cw.rust.test (ids
# 3_000_000_601..), their rows, the cache's `production:rate-limit:coach/chats:` and
# `production:rate-limit:job_applications/` entries, Coach::TurnJob, JobApplications::SendJob and
# JobApplications::MatchJob jobs for them, and the next ids of coach_chats and coach_messages (the
# answers name the new chats, so record and replay start the sequences at the same number).
# rust/rails-server names every user here in COACH_TESTERS and SEERA_APPLY_TESTERS, except
# `cw-not-tester`.
require "base64"
require "digest"
require "json"
require "open3"
require "openssl"
require "securerandom"
require "socket"
require "uri"
require "zlib"
AI_WRITES_HELPERS_ONLY = true
require_relative "ai_writes"

module CoachWritesState
  DOMAIN = "cw.rust.test"
  PASSWORD = AiWritesState::PASSWORD
  FIRST_ID = 3_000_000_601
  # Seeded chats and messages start here; reset deletes everything past FIRST_CHAT_ID.
  FIRST_CHAT_ID = 3_000_070_001
  NEXT_CHAT_ID = 3_000_071_000
  FIRST_MESSAGE_ID = 3_000_072_001
  NEXT_MESSAGE_ID = 3_000_079_000
  FIRST_APPLICATION_ID = 3_000_080_001
  FIRST_POSTING_ID = 3_000_081_001
  FIRST_EMPLOYER_ID = 3_000_082_001
  CREATED = "2026-11-03 10:20:30.123456"
  # A turn still running whatever the clock says: a user message from the future, not ended.
  FUTURE = "2099-01-01 00:00:00"
  SECRET_KEY_BASE = "rust-record-not-a-secret"

  # name => locale. Users whose names start with `msg-`, `chat-`, `prop-` and `send-` each get one
  # chat (see #chats); `apply-` users get Seera Apply rows.
  USERS = {
    "msg-ok" => "ar", "msg-en" => "en", "msg-stale" => "ar", "msg-ended" => "en", "msg-busy" => "ar",
    "msg-blank" => "ar", "msg-long" => "en", "msg-none" => "ar", "msg-number" => "ar",
    "msg-cap" => "en", "msg-under-cap" => "ar", "msg-limited" => "ar", "msg-limited-json" => "en",
    "msg-under-limit" => "ar", "msg-other" => "ar", "msg-missing" => "ar", "msg-bad-token" => "ar",
    "msg-analytics" => "ar", "msg-traced" => "ar", "msg-html" => "ar", "msg-form" => "en",
    "chat-new" => "ar", "chat-new-en" => "en", "chat-limited" => "ar", "chat-under-limit" => "en",
    "chat-import" => "ar", "chat-path" => "ar", "chat-none" => "en",
    "prop-reject" => "ar", "prop-reject-dup" => "en", "prop-reject-missing" => "ar",
    "prop-accept-missing" => "ar", "prop-accept" => "ar", "prop-reject-number" => "ar",
    "send-empty" => "ar", "send-empty-en" => "en", "send-mine" => "ar", "send-new" => "ar", "send-gone" => "en",
    "cw-not-tester" => "ar",
    "apply-pref-new" => "ar", "apply-pref-same" => "en", "apply-pref-change" => "ar", "apply-pref-en" => "en",
    "apply-pref-bad-city" => "ar", "apply-pref-long-title" => "ar",
    "apply-setup-new" => "ar", "apply-setup-edit" => "en", "apply-setup-withdrawn" => "ar",
    "apply-setup-no-consent" => "ar", "apply-setup-bad-phone" => "en", "apply-setup-limited" => "ar",
    "apply-setup-http" => "ar",
    "apply-sending-pause" => "ar", "apply-sending-on" => "en", "apply-sending-off" => "ar",
    "apply-sending-none" => "ar", "apply-sending-unconsented" => "en", "apply-sending-bad" => "ar",
    "apply-sending-limited" => "ar",
    "apply-approve" => "ar", "apply-approve-en" => "en", "apply-approve-stale" => "ar", "apply-skip" => "ar",
    "apply-skip-stale" => "en", "apply-approve-other" => "ar", "apply-approve-limited" => "ar"
  }.freeze
  # Seera Apply rows: name => [preference titles, cities], [profile state, consented], application status.
  PREFERENCES = {
    "apply-pref-same" => [ [ "Backend Engineer", "مطور" ], %w[riyadh remote] ],
    "apply-pref-change" => [ [ "Backend Engineer" ], %w[riyadh] ],
    "apply-pref-en" => [ [], %w[jeddah] ]
  }.freeze
  PROFILES = {
    "apply-setup-edit" => [ "on", true ], "apply-setup-withdrawn" => [ "off", false ],
    "apply-setup-limited" => [ "on", true ],
    "apply-sending-pause" => [ "on", true ], "apply-sending-on" => [ "paused", true ],
    "apply-sending-off" => [ "on", true ], "apply-sending-unconsented" => [ "off", false ],
    "apply-sending-bad" => [ "on", true ], "apply-sending-limited" => [ "on", true ]
  }.freeze
  APPLICATIONS = {
    "apply-approve" => "needs_approval", "apply-approve-en" => "needs_approval", "apply-approve-stale" => "queued",
    "apply-skip" => "needs_answer", "apply-skip-stale" => "sent", "apply-approve-other" => "needs_approval",
    "apply-approve-limited" => "needs_approval"
  }.freeze
  CONSENT_VERSION = "2026-11-28"
  # Pre-filled rate limits: name => [controller path:name, count].
  LIMITED = {
    "msg-limited" => [ "coach/chats:coach-message", 20 ],
    "msg-limited-json" => [ "coach/chats:coach-message", 20 ],
    "msg-under-limit" => [ "coach/chats:coach-message", 19 ],
    "chat-limited" => [ "coach/chats:coach-chat", 10 ],
    "chat-under-limit" => [ "coach/chats:coach-chat", 9 ],
    "apply-setup-limited" => [ "job_applications/profiles:seera-apply-profile", 30 ],
    "apply-sending-limited" => [ "job_applications/profiles:seera-apply-profile", 30 ],
    "apply-approve-limited" => [ "job_applications/applications:seera-apply-application", 30 ]
  }.freeze
  NOT_TESTER = "cw-not-tester"
  # The proposals every proposal chat holds.
  PROPOSALS = [
    { "id" => "p1", "section" => "professional_summary", "index" => nil, "before" => "Old", "after" => "New <summary> & \"more\"" },
    { "id" => "p2", "section" => "work_experience", "index" => 0, "before" => "Built", "after" => [ "Led", "Shipped" ] }
  ].freeze
  DRAFT = {
    "complete_name" => "Sara <Dev>", "professional_summary" => "Old",
    "work_experience" => [ { "job_title" => "Engineer", "company" => "Acme & Sons", "start_date" => "2022-03",
                             "responsibilities" => [ "Built" ] } ]
  }.freeze
  COACH_QUEUE = "coach"
  JOB_CLASSES = %w[Coach::TurnJob JobApplications::MatchJob JobApplications::SendJob].freeze

  module_function

  def id(name) = FIRST_ID + USERS.keys.index(name)
  def ids = USERS.keys.map { |name| id(name) }
  def email(name) = "#{name}@#{DOMAIN}"
  def chat_id(name) = FIRST_CHAT_ID + USERS.keys.index(name)
  def testers = USERS.keys.reject { |name| name == NOT_TESTER }.map { |name| email(name) }
  def resume_id(name) = 3_000_090_001 + USERS.keys.index(name)
  def application_id(name) = FIRST_APPLICATION_ID + USERS.keys.index(name)

  # The message rows every chat starts with: [role, text, created_at, updated_at].
  def messages_for(name, now)
    opening = [ [ "assistant", "ما اسمك الكامل؟", CREATED, CREATED ] ]
    case name
    when "msg-stale" then opening + [ [ "user", "Hello?", CREATED, CREATED ] ]
    when "msg-ended" then opening + [ [ "user", "Sara", CREATED, "2026-11-03 10:21:00" ] ]
    when "msg-busy" then opening + [ [ "user", "Still thinking", FUTURE, FUTURE ] ]
    when "msg-cap", "msg-under-cap"
      # The day's user messages (Coach.daily_count), then the coach's reply.
      today = now.strftime("%Y-%m-%d %H:%M:%S.%6N")
      count = name == "msg-cap" ? 60 : 59
      opening + Array.new(count) { |i| [ "user", "Message #{i}", today, today ] } + [ [ "assistant", "Reply", today, today ] ]
    else opening
    end
  end

  def reset
    now = Time.now.utc
    sql = +"BEGIN;\n"
    sql << "DELETE FROM coach_messages WHERE id >= #{FIRST_MESSAGE_ID} OR coach_chat_id IN " \
           "(SELECT id FROM coach_chats WHERE user_id IN (#{ids.join(',')}) OR id >= #{FIRST_CHAT_ID});\n"
    sql << "DELETE FROM coach_chats WHERE user_id IN (#{ids.join(',')}) OR id >= #{FIRST_CHAT_ID};\n"
    sql << "DELETE FROM resumes WHERE user_id IN (#{ids.join(',')});\n"
    sql << "DELETE FROM apply_applications WHERE user_id IN (#{ids.join(',')}) OR id >= #{FIRST_APPLICATION_ID};\n"
    sql << "DELETE FROM apply_postings WHERE id >= #{FIRST_POSTING_ID} AND id < #{FIRST_EMPLOYER_ID};\n"
    sql << "DELETE FROM apply_employers WHERE id >= #{FIRST_EMPLOYER_ID} AND id < #{FIRST_EMPLOYER_ID + 1000};\n"
    sql << "DELETE FROM apply_profiles WHERE user_id IN (#{ids.join(',')});\n"
    sql << "DELETE FROM apply_preferences WHERE user_id IN (#{ids.join(',')});\n"
    sql << "DELETE FROM users WHERE id IN (#{ids.join(',')}) OR email LIKE '%@#{DOMAIN}';\n"
    USERS.each do |name, locale|
      sql << "INSERT INTO users (id, email, name, encrypted_password, locale, created_at, updated_at) " \
             "VALUES (#{id(name)}, '#{email(name)}', 'CW #{name}', '#{PASSWORD}', '#{locale}', '#{CREATED}', '#{CREATED}');\n"
    end
    # send-mine's chat names its résumé; send-gone's names send-new's (not the user's).
    %w[send-mine send-new].each do |name|
      sql << "INSERT INTO resumes (id, user_id, title, complete_name, is_draft, source, created_at, updated_at) " \
             "VALUES (#{resume_id(name)}, #{id(name)}, 'CV', 'Sara', false, 'manual', '#{CREATED}', '#{CREATED}');\n"
    end
    PREFERENCES.each do |name, (titles, cities)|
      sql << "INSERT INTO apply_preferences (user_id, titles, cities, created_at, updated_at) VALUES (#{id(name)}, " \
             "#{array(titles)}, #{array(cities)}, '#{CREATED}', '#{CREATED}');\n"
    end
    PROFILES.each do |name, (state, consented)|
      sql << "INSERT INTO apply_profiles (user_id, nationality, visa_status, notice_period, expected_salary_sar, phone, " \
             "linkedin_url, state, consent_version, consented_at, saved_answers, created_at, updated_at) VALUES " \
             "(#{id(name)}, 'Saudi', 'saudi_citizen', 'one_month', 25000, '+966501234567', " \
             "'https://www.linkedin.com/in/rust-cw', '#{state}', #{consented ? "'#{CONSENT_VERSION}'" : 'NULL'}, " \
             "#{consented ? "'#{CREATED}'" : 'NULL'}, '{}', '#{CREATED}', '#{CREATED}');\n"
    end
    sql << "INSERT INTO apply_employers (id, name, ats, identifier, created_at, updated_at) VALUES " \
           "(#{FIRST_EMPLOYER_ID}, 'CW Employer', 'greenhouse', 'cw-rust-test', '#{CREATED}', '#{CREATED}');\n"
    sql << "INSERT INTO apply_postings (id, employer_id, external_id, title, url, apply_url, fetched_at, created_at, " \
           "updated_at) VALUES (#{FIRST_POSTING_ID}, #{FIRST_EMPLOYER_ID}, 'cw-1', 'Backend Engineer', " \
           "'https://example.test/jobs/1', 'https://example.test/jobs/1/apply', '#{CREATED}', '#{CREATED}', '#{CREATED}');\n"
    APPLICATIONS.each do |name, status|
      owner = name == "apply-approve-other" ? id("apply-approve") : id(name)
      # apply-approve-other's row belongs to apply-approve, who has one for this posting already.
      next if name == "apply-approve-other"

      sql << "INSERT INTO apply_applications (id, user_id, posting_id, status, channel, hold, created_at, updated_at) " \
             "VALUES (#{application_id(name)}, #{owner}, #{FIRST_POSTING_ID}, '#{status}', 'greenhouse', " \
             "#{status == 'needs_approval' ? "'paused'" : 'NULL'}, '#{CREATED}', '#{CREATED}');\n"
    end
    message_id = FIRST_MESSAGE_ID
    USERS.each_key do |name|
      next unless name.start_with?("msg-", "prop-", "send-")
      next if name == "msg-missing"

      owner = name == "msg-other" ? id("msg-ok") : id(name)
      draft = name.start_with?("prop-", "send-") && !name.start_with?("send-empty") ? DRAFT : {}
      proposals = name.start_with?("prop-") ? PROPOSALS : []
      proposals += [ PROPOSALS[0] ] if name == "prop-reject-dup"
      proposals = [ PROPOSALS[0].merge("id" => 7) ] if name == "prop-reject-number"
      resume = { "send-mine" => resume_id("send-mine"), "send-gone" => resume_id("send-new") }[name]
      sql << "INSERT INTO coach_chats (id, user_id, path, draft, proposals, resume_id, created_at, updated_at) " \
             "VALUES (#{chat_id(name)}, #{owner}, 'scratch', #{quote(draft.to_json)}, #{quote(proposals.to_json)}, " \
             "#{resume || 'NULL'}, '#{CREATED}', '#{CREATED}');\n"
      messages_for(name, now).each do |role, text, created, updated|
        sql << "INSERT INTO coach_messages (id, coach_chat_id, role, content, fields, created_at, updated_at) " \
               "VALUES (#{message_id}, #{chat_id(name)}, '#{role}', #{quote(encrypt(text))}, '[]', '#{created}', '#{updated}');\n"
        message_id += 1
      end
    end
    sql << "SELECT setval('coach_chats_id_seq', #{NEXT_CHAT_ID}, false);\n"
    sql << "SELECT setval('coach_messages_id_seq', #{NEXT_MESSAGE_ID}, false);\n"
    sql << "COMMIT;\n"
    psql(database, sql)

    cache = +"BEGIN;\n"
    cache << "DELETE FROM solid_cache_entries WHERE key LIKE 'production:rate-limit:coach/chats:%'::bytea " \
             "OR key LIKE 'production:rate-limit:job_applications/%'::bytea;\n"
    LIMITED.each do |name, (scope, count)|
      key = "production:rate-limit:#{scope}:#{id(name)}"
      value = "\x00\x11".b + [ 1, now.to_f + 3600, -1 ].pack("CEl<") + Marshal.dump(count)
      cache << "INSERT INTO solid_cache_entries (key, value, key_hash, byte_size, created_at) VALUES " \
               "('\\x#{key.unpack1('H*')}', '\\x#{value.unpack1('H*')}', #{AiWritesState.key_hash(key)}, " \
               "#{key.bytesize + value.bytesize + 140}, CURRENT_TIMESTAMP);\n"
    end
    cache << "COMMIT;\n"
    psql(cache_database, cache)

    AiWritesState.redis do |r|
      [ COACH_QUEUE, "default", "apply_browser" ].each do |queue|
        r.call("LRANGE", "queue:#{queue}", "0", "-1").each do |raw|
          r.call("LREM", "queue:#{queue}", "0", raw) if ours?(JSON.parse(raw)) rescue nil
        end
      end
    end
  end

  def ours?(job)
    return false unless JOB_CLASSES.include?(job["wrapped"])

    argument = job.dig("args", 0, "arguments", 0).to_i
    case job["wrapped"]
    when "Coach::TurnJob" then argument >= FIRST_CHAT_ID
    when "JobApplications::MatchJob" then ids.include?(argument)
    when "JobApplications::SendJob" then argument >= FIRST_APPLICATION_ID
    else false
    end
  end

  def quote(text) = "'#{text.gsub("'", "''")}'"
  def array(items) = "ARRAY[#{items.map { |i| quote(i) }.join(',')}]::varchar[]"

  def dump
    out = [ "coach writes chats:" ]
    psql(database, <<~SQL).each_line { |l| out << "  #{l.chomp}" }
      SELECT c.id - #{FIRST_CHAT_ID}, u.email, c.path, c.draft::text, c.proposals::text, c.resume_id,
             c.created_at = c.updated_at, c.updated_at > '#{CREATED}'
      FROM coach_chats c JOIN users u ON u.id = c.user_id WHERE c.user_id IN (#{ids.join(',')}) ORDER BY c.id
    SQL
    out << "coach writes messages:"
    psql(database, <<~SQL).each_line { |l| out << "  #{row(l)}" }
      SELECT m.id - #{FIRST_MESSAGE_ID}, m.coach_chat_id - #{FIRST_CHAT_ID}, m.role, m.fields::text,
             m.created_at = m.updated_at, m.content
      FROM coach_messages m JOIN coach_chats c ON c.id = m.coach_chat_id
      WHERE c.user_id IN (#{ids.join(',')}) AND m.id >= #{NEXT_MESSAGE_ID}
      ORDER BY m.id
    SQL
    out << "coach writes message counts:"
    psql(database, <<~SQL).each_line { |l| out << "  #{l.chomp}" }
      SELECT u.email, count(m.id) FROM users u JOIN coach_chats c ON c.user_id = u.id
      JOIN coach_messages m ON m.coach_chat_id = c.id WHERE u.id IN (#{ids.join(',')}) GROUP BY u.email ORDER BY u.email
    SQL
    out << "apply writes preferences:"
    psql(database, <<~SQL).each_line { |l| out << "  #{l.chomp}" }
      SELECT u.email, p.titles, p.cities, p.created_at = p.updated_at, p.updated_at > '#{CREATED}'
      FROM apply_preferences p JOIN users u ON u.id = p.user_id WHERE p.user_id IN (#{ids.join(',')}) ORDER BY u.id
    SQL
    out << "apply writes profiles:"
    psql(database, <<~SQL).each_line { |l| out << "  #{l.chomp}" }
      SELECT u.email, p.nationality, p.visa_status, p.notice_period, p.expected_salary_sar, p.phone, p.linkedin_url,
             p.state, p.consent_version, p.consented_at IS NOT NULL, p.consented_at > '#{CREATED}', p.saved_answers::text,
             p.created_at = p.updated_at, p.updated_at > '#{CREATED}'
      FROM apply_profiles p JOIN users u ON u.id = p.user_id WHERE p.user_id IN (#{ids.join(',')}) ORDER BY u.id
    SQL
    out << "apply writes applications:"
    psql(database, <<~SQL).each_line { |l| out << "  #{l.chomp}" }
      SELECT a.id - #{FIRST_APPLICATION_ID}, u.email, a.status, a.hold, a.approved_at IS NOT NULL,
             a.updated_at > '#{CREATED}'
      FROM apply_applications a JOIN users u ON u.id = a.user_id WHERE a.user_id IN (#{ids.join(',')}) ORDER BY a.id
    SQL
    out << "coach writes rate limits:"
    psql(cache_database, <<~SQL).each_line do |line|
      SELECT encode(key, 'hex'), encode(value, 'hex'), key_hash, byte_size
      FROM solid_cache_entries WHERE key LIKE 'production:rate-limit:coach/chats:%'::bytea
         OR key LIKE 'production:rate-limit:job_applications/%'::bytea ORDER BY key
    SQL
      key_hex, hex, hash, size = line.chomp.split("|")
      key = [ key_hex ].pack("H*").force_encoding(Encoding::UTF_8)
      value = [ hex ].pack("H*")
      type, _, version = value.unpack("@2CEl<")
      count = AiWritesState.marshal_integer(value.byteslice(15..))
      out << "  #{key} count=#{count} type=#{type} version=#{version} " \
             "hash_ok=#{hash.to_i == AiWritesState.key_hash(key)} size_ok=#{size.to_i == key.bytesize + value.bytesize + 140}"
    end
    out << "coach writes jobs:"
    AiWritesState.redis do |r|
      [ COACH_QUEUE, "default", "apply_browser" ].each do |queue|
        r.call("LRANGE", "queue:#{queue}", "0", "-1").reverse_each do |raw|
          job = JSON.parse(raw)
          out << "  #{describe(job)}" if ours?(job)
        end
      end
      out << "  queues: #{(r.call('SMEMBERS', 'queues') & [ COACH_QUEUE, 'apply_browser' ]).sort.inspect}"
    end
    puts out
  end

  # A job as Rails' worker reads it, minus what is random (ids, times, trace ids), with checks.
  def describe(job)
    data = job["args"][0]
    checks = {
      keys: job.keys.join(","),
      job_keys: data.keys.join(","),
      arguments: arguments(job["wrapped"], data["arguments"]).to_json,
      locale: data["locale"],
      fixed: [ job["retry"], job["queue"], job["wrapped"], job["class"], data["job_class"], data["provider_job_id"],
               data["queue_name"], data["priority"], data["executions"], data["exception_executions"],
               data["timezone"], data["scheduled_at"] ].to_json,
      job_id: data["job_id"].to_s.match?(/\A\h{8}-\h{4}-4\h{3}-[89ab]\h{3}-\h{12}\z/),
      iso: data["enqueued_at"].to_s.match?(/\A\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{9}Z\z/) &&
           ((Time.iso8601(data["enqueued_at"]).to_f * 1000) - job["created_at"]).abs < 1000,
      **AiWritesState.timing(job)
    }
    checks.map { |k, v| "#{k}=#{v}" }.join(" ")
  end

  def arguments(job_class, args)
    case job_class
    when "Coach::TurnJob" then [ args[0] - FIRST_CHAT_ID, args[1] - NEXT_MESSAGE_ID ]
    when "JobApplications::MatchJob" then [ email(USERS.keys[args[0] - FIRST_ID]) ]
    else [ args[0] - FIRST_APPLICATION_ID ]
    end
  end

  # A row with its encrypted text replaced by what it holds.
  def row(line)
    *fields, stored = line.chomp.split("|", -1)
    fields << describe_text(stored)
    fields.join("|")
  end

  def describe_text(stored)
    message = JSON.parse(stored)
    text = decrypt(message)
    "text=#{text.length}:#{Digest::SHA256.hexdigest(text)[0, 16]} headers=#{message['h'].keys.join(',')}"
  rescue StandardError => e
    "text=unreadable(#{e.class})"
  end

  # Active Record encryption's key: the initializer's keys derived from SECRET_KEY_BASE (the app's
  # key generator: PBKDF2-SHA1, 1000 rounds), then DerivedSecretKeyProvider's PBKDF2-SHA256.
  def key
    derive = ->(salt) { OpenSSL::KDF.pbkdf2_hmac(SECRET_KEY_BASE, salt: "active_record_encryption.#{salt}", iterations: 1000, length: 32, hash: "sha1").unpack1("H*") }
    @key ||= OpenSSL::KDF.pbkdf2_hmac(derive.("primary_key"), salt: derive.("key_derivation_salt"), iterations: 65_536,
                                                              length: 32, hash: "sha256")
  end

  def decrypt(message)
    cipher = OpenSSL::Cipher.new("aes-256-gcm").decrypt
    cipher.key = key
    cipher.iv = Base64.strict_decode64(message["h"]["iv"])
    cipher.auth_tag = Base64.strict_decode64(message["h"]["at"])
    cipher.auth_data = ""
    plain = cipher.update(Base64.strict_decode64(message["p"])) + cipher.final
    plain = Zlib::Inflate.inflate(plain) if message["h"]["c"]
    plain.force_encoding(Encoding::UTF_8)
  end

  # `encrypts :content` for the seeded rows (short texts: never compressed).
  def encrypt(text)
    cipher = OpenSSL::Cipher.new("aes-256-gcm").encrypt
    cipher.key = key
    iv = cipher.random_iv
    cipher.auth_data = ""
    payload = cipher.update(text.b) + cipher.final
    { "p" => Base64.strict_encode64(payload),
      "h" => { "iv" => Base64.strict_encode64(iv), "at" => Base64.strict_encode64(cipher.auth_tag) } }.to_json
  end

  def database = AiWritesState.database
  def cache_database = AiWritesState.cache_database
  def psql(name, sql) = AiWritesState.psql(name, sql)

  # --- the requests (Rails runner: the session cookies need the app's key) ---

  def real_token(name)
    Digest::SHA256.digest("rust-record-cw-#{name}")
  end

  def signed_in(name)
    AiWritesState.session_cookie("session_id" => Digest::MD5.hexdigest("rust-record-cw-#{name}"),
                                 "warden.user.user.key" => [ [ id(name) ], PASSWORD[0, 29] ],
                                 "_csrf_token" => Base64.urlsafe_encode64(real_token(name), padding: false))
  end

  def token(name)
    raw = OpenSSL::HMAC.digest("SHA256", real_token(name), "!real_csrf_token")
    pad = SecureRandom.random_bytes(32)
    Base64.urlsafe_encode64(pad + pad.bytes.zip(raw.bytes).map { |a, b| (a ^ b).chr }.join, padding: false)
  end

  def inputs
    abort "run with rust/rails-server's SECRET_KEY_BASE" unless Rails.application.secret_key_base == SECRET_KEY_BASE

    cases = []
    browser = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"
    chat = ->(name) { "/coach/chats/#{chat_id(name)}" }
    # CoachChat.jsx and ProposalCard.jsx: fetch() with a JSON body and X-CSRF-Token, no Accept.
    json = lambda do |name, path, body, accept: nil, cookie: nil, headers: {}, csrf: :header|
      h = { "Content-Type" => "application/json" }
      h["Accept"] = accept if accept
      h["X-CSRF-Token"] = token(name) if csrf == :header
      h["Cookie"] = cookie || "#{signed_in(name)}; locale=#{USERS.fetch(name)}"
      h.merge!(headers)
      cases << { "name" => "cw-#{name}", "method" => "POST", "path" => path, "headers" => h, "body" => body }
    end
    # button_to and form_with: a form post with authenticity_token, a browser's Accept.
    form = lambda do |name, path, fields, method: "POST", headers: {}|
      h = { "Content-Type" => "application/x-www-form-urlencoded", "Accept" => browser,
            "Cookie" => "#{signed_in(name)}; locale=#{USERS.fetch(name)}" }.merge(headers)
      body = URI.encode_www_form([ [ "authenticity_token", token(name) ] ] + fields.to_a)
      cases << { "name" => "cw-#{name}", "method" => method, "path" => path, "headers" => h, "body" => body }
    end
    message = ->(name) { "#{chat.(name)}/message" }

    json.("msg-ok", message.("msg-ok"), { content: "أريد سيرة ذاتية لوظيفة مهندس <Backend> & \"Rails\"" }.to_json)
    json.("msg-en", message.("msg-en"), { content: "I led a team of five engineers. " * 8 }.to_json)
    json.("msg-stale", message.("msg-stale"), { content: "Are you there?" }.to_json)
    json.("msg-ended", message.("msg-ended"), { content: "Try again" }.to_json)
    json.("msg-busy", message.("msg-busy"), { content: "Hurry" }.to_json)
    json.("msg-blank", message.("msg-blank"), { content: " \n\u3000" }.to_json)
    json.("msg-long", message.("msg-long"), { content: "x" * 20_001 }.to_json)
    json.("msg-none", message.("msg-none"), {}.to_json)
    json.("msg-number", message.("msg-number"), { content: 5 }.to_json)
    json.("msg-cap", message.("msg-cap"), { content: "One more" }.to_json)
    json.("msg-under-cap", message.("msg-under-cap"), { content: "The 60th" }.to_json)
    json.("msg-limited", message.("msg-limited"), { content: "Too fast" }.to_json)
    json.("msg-limited-json", message.("msg-limited-json"), { content: "Too fast" }.to_json, accept: "application/json")
    json.("msg-under-limit", message.("msg-under-limit"), { content: "Just in time" }.to_json)
    json.("msg-other", message.("msg-other"), { content: "Not mine" }.to_json)
    json.("msg-missing", "/coach/chats/#{chat_id('msg-missing')}/message", { content: "Nobody" }.to_json)
    json.("msg-bad-token", message.("msg-bad-token"), { content: "Hi" }.to_json, csrf: nil,
                                                                                 headers: { "X-CSRF-Token" => token("msg-ok") })
    json.("msg-analytics", message.("msg-analytics"), { content: "Hi" }.to_json,
          cookie: "#{signed_in('msg-analytics')}; locale=ar; analytics_consent=granted")
    json.("msg-traced", message.("msg-traced"), { content: "Hi" }.to_json,
          headers: { "Sentry-Trace" => "0123456789abcdef0123456789abcdef-0123456789abcdef-1" })
    json.("msg-html", message.("msg-html"), { content: "From a page" }.to_json, accept: browser)
    form.("msg-form", message.("msg-form"), { "content" => "From a form" })
    json.("not-tester", "/coach/chats/#{FIRST_CHAT_ID}/message", { content: "Hi" }.to_json,
          cookie: "#{signed_in(NOT_TESTER)}; locale=ar", headers: { "X-CSRF-Token" => token(NOT_TESTER) }, csrf: nil)

    form.("chat-new", "/coach/chats", { "path" => "scratch" })
    form.("chat-new-en", "/coach/chats", { "path" => "scratch" })
    form.("chat-limited", "/coach/chats", { "path" => "scratch" })
    form.("chat-under-limit", "/coach/chats", { "path" => "scratch" })
    form.("chat-import", "/coach/chats", { "path" => "import" })
    form.("chat-path", "/coach/chats", { "path" => "other" })
    form.("chat-none", "/coach/chats", {})

    json.("prop-reject", "#{chat.('prop-reject')}/reject", { proposal_id: "p1" }.to_json)
    json.("prop-reject-dup", "#{chat.('prop-reject-dup')}/reject", { proposal_id: "p1" }.to_json)
    json.("prop-reject-missing", "#{chat.('prop-reject-missing')}/reject", { proposal_id: "p9" }.to_json)
    json.("prop-reject-number", "#{chat.('prop-reject-number')}/reject", { proposal_id: 7 }.to_json)
    json.("prop-accept-missing", "#{chat.('prop-accept-missing')}/accept", { proposal_id: "nope" }.to_json)
    json.("prop-accept", "#{chat.('prop-accept')}/accept", { proposal_id: "p2" }.to_json)

    form.("send-empty", "#{chat.('send-empty')}/send_to_seera", {})
    form.("send-empty-en", "#{chat.('send-empty-en')}/send_to_seera", {})
    form.("send-mine", "#{chat.('send-mine')}/send_to_seera", {})
    form.("send-new", "#{chat.('send-new')}/send_to_seera", {})
    form.("send-gone", "#{chat.('send-gone')}/send_to_seera", {})
    # Seera Apply: the dashboard's and the setup page's forms (button_to and form_with, `_method=patch`).
    patch = ->(name, path, fields) { form.(name, path, [ [ "_method", "patch" ] ] + fields.to_a) }
    preference = lambda do |titles, cities|
      [ [ "preference[titles]", titles ], [ "preference[cities][]", "" ], *cities.map { |c| [ "preference[cities][]", c ] },
        [ "button", "" ] ]
    end
    patch.("apply-pref-new", "/my-jobs/preferences", preference.("Backend  Engineer ,مطور، Backend Engineer\nData <Lead>", %w[riyadh remote riyadh]))
    patch.("apply-pref-same", "/my-jobs/preferences", preference.("Backend Engineer, مطور", %w[riyadh remote]))
    patch.("apply-pref-change", "/my-jobs/preferences", preference.("Backend Engineer", %w[riyadh jeddah]))
    patch.("apply-pref-en", "/my-jobs/preferences", preference.("Designer", %w[jeddah]))
    patch.("apply-pref-bad-city", "/my-jobs/preferences", preference.("Designer", %w[cairo]))
    patch.("apply-pref-long-title", "/my-jobs/preferences", preference.("x" * 81, %w[riyadh]))
    setup = lambda do |overrides = {}, consent: true|
      fields = { "profile[nationality]" => " Saudi ", "profile[visa_status]" => "saudi_citizen",
                 "profile[notice_period]" => "two_weeks", "profile[expected_salary_sar]" => "18,500",
                 "profile[phone]" => "+966 55 123 4567", "profile[linkedin_url]" => "https://linkedin.com/in/cw-sara" }
      fields = fields.merge(overrides)
      fields["consent"] = "1" if consent
      fields.merge("button" => "")
    end
    patch.("apply-setup-new", "/my-jobs/setup", setup.())
    patch.("apply-setup-edit", "/my-jobs/setup", setup.({ "profile[expected_salary_sar]" => "25000",
                                                         "profile[nationality]" => "Saudi", "profile[notice_period]" => "one_month",
                                                         "profile[visa_status]" => "saudi_citizen", "profile[phone]" => "0501234567",
                                                         "profile[linkedin_url]" => "https://www.linkedin.com/in/rust-cw" }))
    patch.("apply-setup-withdrawn", "/my-jobs/setup", setup.({ "profile[expected_salary_sar]" => "" }))
    patch.("apply-setup-no-consent", "/my-jobs/setup", setup.({}, consent: false))
    patch.("apply-setup-bad-phone", "/my-jobs/setup", setup.({ "profile[phone]" => "12-34" }))
    patch.("apply-setup-limited", "/my-jobs/setup", setup.())
    patch.("apply-setup-http", "/my-jobs/setup", setup.({ "profile[linkedin_url]" => "http://linkedin.com/in/x" }))
    patch.("apply-sending-pause", "/my-jobs/sending", { "state" => "paused" })
    patch.("apply-sending-on", "/my-jobs/sending", { "state" => "on" })
    patch.("apply-sending-off", "/my-jobs/sending", { "state" => "off" })
    patch.("apply-sending-none", "/my-jobs/sending", { "state" => "on" })
    patch.("apply-sending-unconsented", "/my-jobs/sending", { "state" => "paused" })
    patch.("apply-sending-bad", "/my-jobs/sending", { "state" => "maybe" })
    patch.("apply-sending-limited", "/my-jobs/sending", { "state" => "off" })
    application = ->(name, action) { "/my-jobs/applications/#{application_id(name == 'apply-approve-other' ? 'apply-approve' : name)}/#{action}" }
    patch.("apply-approve", application.("apply-approve", "approve"), {})
    patch.("apply-approve-en", application.("apply-approve-en", "approve"), {})
    patch.("apply-approve-stale", application.("apply-approve-stale", "approve"), {})
    patch.("apply-skip", application.("apply-skip", "skip"), {})
    patch.("apply-skip-stale", application.("apply-skip-stale", "skip"), {})
    patch.("apply-approve-other", application.("apply-approve-other", "approve"), {})
    patch.("apply-approve-limited", application.("apply-approve-limited", "approve"), {})
    cases
  end
end

case ARGV.first
when "reset" then CoachWritesState.reset
when "dump" then CoachWritesState.dump
when "testers" then puts CoachWritesState.testers.join(",")
when "--inputs"
  out = ARGV.fetch(1)
  File.write(out, CoachWritesState.inputs.map { |c| JSON.generate(c) }.join("\n") + "\n")
  puts "#{out}: #{File.readlines(out).size} requests"
else abort "usage: ruby rust/fixtures/coach_writes.rb reset|dump|testers, or --inputs FILE under rust/rails-server --runner"
end
