# frozen_string_literal: true

# The email code's recording state (rust/README.md, Sign-in): what POST /auth/send_otp and
# /auth/verify_otp read and write, reset before every server start and printed after every request,
# so record and replay compare Rust's writes with Rails' (codes, users, consent, rate limits, jobs).
# Plain Ruby (no Rails, no gems): psql for Postgres, a socket for Redis.
#
#   ruby rust/fixtures/otp_state.rb reset   bin/rust-record's --db-reset
#   ruby rust/fixtures/otp_state.rb dump    bin/rust-record's --db-dump
#
# Reads DATABASE_URL (postgres://USER:PASSWORD@HOST:PORT), DATABASE_NAME (cvcraft_rust_record or a
# cvcraft_rust_record_<suffix> copy; anything else is refused) and REDIS_URL (redis://HOST:PORT/DB).
# Touches only users and codes under @otp.rust.test (the test login's account too), the cache's
# `production:rate-limit:auth:` and `production:rate-limit:test_logins:`
# entries (CACHE_DATABASE_NAME, default cvcraft_production_cache) and SendOtpEmailJob jobs in the
# `default` queue. Checkouts recording side by side: give each its own REDIS_URL database and its own
# CACHE_DATABASE_NAME (another checkout's seed.rb clears the whole shared cache mid-run).
require "digest"
require "json"
require "open3"
require "socket"
require "time"
require "uri"

module OtpState
  DOMAIN = "otp.rust.test"
  # BCrypt of "rust-record" at cost 4 (the seeded users' password in seed.rb).
  PASSWORD = "$2a$04$Mmb4uL7.3i.F9llQbC4uaO09QoCE7wwwnq8JYfrqkSUCWYTUShBN."
  # Clear of the ids seed.rb, seed_ai.rb and seed_coach.rb use.
  EXISTING_USER_ID = 3_000_000_701
  # A visitor who has used up the verify limit (20 in 10 minutes) when the recording starts.
  VERIFY_LIMITED_IP = "198.51.100.30"
  # The test login's visitor already at its limit (seed.rb's TEST_LOGIN_LIMITED_IP).
  TEST_LOGIN_LIMITED_IP = "198.51.100.70"
  # The rate-limit entries the email code and the test login write.
  RATE_LIMITS = "(key LIKE 'production:rate-limit:auth:%'::bytea OR key LIKE 'production:rate-limit:test_logins:%'::bytea)"
  # Codes the verify cases post, by email (`<name>@otp.rust.test`): [code, failed attempts, state].
  CODES = {
    "new" => [ "123456", 0, :pending ],
    "existing" => [ "234567", 0, :pending ],
    "session-return" => [ "345678", 0, :pending ],
    "unsafe-return" => [ "456789", 0, :pending ],
    "wrong" => [ "567890", 0, :pending ],
    "burned" => [ "678901", 4, :pending ],
    "expired" => [ "789012", 0, :expired ],
    "used" => [ "890123", 0, :verified ],
    "twice" => [ "901234", 0, :pending ],
    "x" => [ "012345", 0, :pending ],
    "english" => [ "112233", 0, :pending ],
    "spaces" => [ "223344", 0, :pending ],
    "analytics" => [ "334455", 0, :pending ],
    "control-return" => [ "445566", 0, :pending ]
  }.freeze

  module_function

  # The rate-limit count Rails.cache stores: an Integer in Marshal's format ("\x04\bi", then the
  # fixnum), read by hand so the dump never loads anything else.
  def marshal_integer(bytes)
    abort "rate limit: not a Marshal fixnum: #{bytes.unpack1('H*')}" unless bytes.start_with?("\x04\bi".b)
    c = bytes.getbyte(3)
    c -= 256 if c > 127
    return 0 if c.zero?
    return c - 5 if c > 4
    return c + 5 if c < -4

    n = bytes.byteslice(4, c.abs).bytes.each_with_index.sum { |b, i| b << (8 * i) }
    c.positive? ? n : n - (1 << (8 * c.abs))
  end

  def reset
    now = Time.now.utc
    sql = +"BEGIN;\n"
    sql << "DELETE FROM otp_verifications WHERE email LIKE '%@#{DOMAIN}';\n"
    sql << "DELETE FROM users WHERE email LIKE '%@#{DOMAIN}';\n"
    sql << "INSERT INTO users (id, email, name, encrypted_password, locale, created_at, updated_at) VALUES " \
           "(#{EXISTING_USER_ID}, 'existing@#{DOMAIN}', 'Existing OTP', '#{PASSWORD}', 'ar', '2026-11-01 09:30:15', '2026-11-01 09:30:15');\n"
    CODES.each do |name, (code, failed, state)|
      expires = state == :expired ? now - 60 : now + 3600
      sql << "INSERT INTO otp_verifications (email, otp_code, expires_at, verified, failed_attempts, created_at, updated_at) VALUES " \
             "('#{name}@#{DOMAIN}', '#{code}', '#{stamp(expires)}', #{state == :verified}, #{failed}, '#{stamp(now - 120)}', '#{stamp(now - 120)}');\n"
    end
    sql << "COMMIT;\n"
    psql(database, sql)

    # A visitor at each limit: the code check's 20 and the test login's 5 (seed.rb's test-login cases).
    limited = { "production:rate-limit:auth:otp-verify-ip:#{VERIFY_LIMITED_IP}" => 20,
                "production:rate-limit:test_logins:test-login-ip:#{TEST_LOGIN_LIMITED_IP}" => 5 }
    inserts = limited.map do |key, count|
      value = "\x00\x11".b + [ 1, now.to_f + 600, -1 ].pack("CEl<") + Marshal.dump(count)
      "INSERT INTO solid_cache_entries (key, value, key_hash, byte_size, created_at) " \
        "VALUES ('\\x#{key.unpack1("H*")}', '\\x#{value.unpack1("H*")}', #{key_hash(key)}, #{key.bytesize + value.bytesize + 140}, CURRENT_TIMESTAMP);"
    end
    psql(cache_database, <<~SQL)
      BEGIN;
      DELETE FROM solid_cache_entries WHERE #{RATE_LIMITS};
      #{inserts.join("\n")}
      COMMIT;
    SQL

    redis do |r|
      r.call("LRANGE", "queue:default", "0", "-1").each do |job|
        r.call("LREM", "queue:default", "0", job) if (JSON.parse(job)["wrapped"] rescue nil) == "SendOtpEmailJob"
      end
    end
  end

  def dump
    now = Time.now.utc.to_f
    out = []
    out << "users:"
    psql(database, <<~SQL).each_line { |l| out << "  #{l.chomp}" }
      SELECT email, name, locale, privacy_policy_version,
             privacy_accepted_at IS NOT NULL, created_at = updated_at,
             CASE WHEN encrypted_password = '#{PASSWORD}' THEN 'fixture'
                  WHEN encrypted_password ~ '^\\$2a\\$12\\$[./A-Za-z0-9]{53}$' THEN 'bcrypt-12' ELSE encrypted_password END,
             remember_created_at IS NULL, credit_balance
      FROM users WHERE email LIKE '%@#{DOMAIN}' ORDER BY email
    SQL
    out << "codes:"
    fixtures = CODES.values.map(&:first)
    # The code's lifetime, not `expires_at > now()`: a slow replay outlives a 10-minute code.
    psql(database, <<~SQL).each_line do |line|
      SELECT email, otp_code, failed_attempts, verified,
             round(extract(epoch FROM expires_at - created_at)), created_at = updated_at
      FROM otp_verifications WHERE email LIKE '%@#{DOMAIN}' ORDER BY email, created_at
    SQL
      email, code, *rest = line.chomp.split("|")
      code = fixtures.include?(code) ? code : (code.match?(/\A\d{6}\z/) ? "new-6-digit" : "bad:#{code}")
      out << "  #{[ email, code, *rest ].join("|")}"
    end
    out << "rate limits:"
    psql(cache_database, <<~SQL).each_line do |line|
      SELECT encode(key, 'hex'), encode(value, 'hex'), key_hash, byte_size
      FROM solid_cache_entries WHERE #{RATE_LIMITS} ORDER BY key
    SQL
      key_hex, hex, hash, size = line.chomp.split("|")
      key = [ key_hex ].pack("H*").force_encoding(Encoding::UTF_8)
      value = [ hex ].pack("H*")
      type, expires_at, version = value.unpack("@2CEl<")
      count = marshal_integer(value.byteslice(15..))
      ttl = expires_at - now
      # No "live": an entry lives 10 minutes, and a slow replay reaches the later cases after that.
      out << "  #{key} count=#{count} type=#{type} version=#{version} " \
             "ttl<=600=#{ttl <= 600} hash_ok=#{hash.to_i == key_hash(key)} size_ok=#{size.to_i == key.bytesize + value.bytesize + 140}"
    end
    out << "jobs:"
    emails = psql(database, "SELECT id, email FROM otp_verifications WHERE email LIKE '%@#{DOMAIN}'")
               .each_line.to_h { |l| l.chomp.split("|").then { |id, email| [ id.to_i, email ] } }
    redis do |r|
      r.call("LRANGE", "queue:default", "0", "-1").each do |raw|
        job = JSON.parse(raw)
        next unless job["wrapped"] == "SendOtpEmailJob"

        out << "  #{describe(job, emails)}" if emails.key?(job.dig("args", 0, "arguments", 0))
      end
      out << "  queues: #{r.call("SMEMBERS", "queues").include?("default")}"
    end
    puts out
  end

  # A job as Rails' worker reads it, minus what is random (ids, times, trace ids), with checks
  # on those.
  def describe(job, emails)
    data = job["args"][0]
    tph = job["trace_propagation_headers"] || {}
    trace, span = tph["sentry-trace"].to_s.split("-")
    # Sentry::Utils::SampleRand: cut to 6 decimals twice (generate_from_trace_id, then format).
    sample = trace && Random.new(trace[0, 16].to_i(16)).rand(1.0).then { |r| (r * 1_000_000.0).floor / 1_000_000.0 }
                                                                  .then { |r| format("%.6f", (r * 1_000_000.0).floor / 1_000_000.0) }
    baggage = "sentry-trace_id=#{trace},sentry-sample_rand=#{sample},sentry-environment=production"
    checks = {
      keys: job.keys.join(","),
      job_keys: data.keys.join(","),
      email: emails[data["arguments"][0]],
      arguments: data["arguments"].size,
      locale: data["locale"],
      fixed: [ job["retry"], job["queue"], job["wrapped"], job["class"], data["job_class"], data["provider_job_id"],
               data["queue_name"], data["priority"], data["executions"], data["exception_executions"],
               data["timezone"], data["scheduled_at"] ].to_json,
      jid: job["jid"].to_s.match?(/\A\h{24}\z/),
      job_id: data["job_id"].to_s.match?(/\A\h{8}-\h{4}-4\h{3}-[89ab]\h{3}-\h{12}\z/),
      times: job["created_at"].is_a?(Integer) && job["enqueued_at"].is_a?(Integer) &&
             (job["enqueued_at"] - job["created_at"]).between?(0, 1000),
      iso: data["enqueued_at"].to_s.match?(/\A\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{9}Z\z/) &&
           ((Time.iso8601(data["enqueued_at"]).to_f * 1000) - job["created_at"]).abs < 1000,
      trace: tph.keys.join(",") + ":" + (trace.to_s.match?(/\A\h{32}\z/) && span.to_s.match?(/\A\h{16}\z/) &&
                                         tph["baggage"] == baggage).to_s
    }
    checks.map { |k, v| "#{k}=#{v}" }.join(" ")
  end

  def stamp(time)
    time.strftime("%Y-%m-%d %H:%M:%S.%6N")
  end

  def key_hash(key)
    Digest::SHA256.digest(key).unpack1("q>")
  end

  def database
    name = ENV.fetch("DATABASE_NAME", "cvcraft_rust_record")
    abort "#{name}: only the recording's database (cvcraft_rust_record or cvcraft_rust_record_*)" unless name.match?(/\Acvcraft_rust_record(_\w+)?\z/)
    name
  end

  def cache_database
    database
    ENV.fetch("CACHE_DATABASE_NAME", "cvcraft_production_cache")
  end

  def psql(name, sql)
    url = URI(ENV.fetch("DATABASE_URL"))
    url.path = "/#{name}"
    out, err, status = Open3.capture3("psql", "-X", "-q", "-A", "-t", "-v", "ON_ERROR_STOP=1", url.to_s, stdin_data: sql)
    abort "psql #{name}: #{err}" unless status.success?
    out
  end

  # A minimal RESP client: one command at a time.
  class Redis
    def initialize(url)
      uri = URI(url)
      @socket = TCPSocket.new(uri.host || "localhost", uri.port || 6379)
      db = uri.path.to_s.delete_prefix("/")
      call("SELECT", db) unless db.empty? || db == "0"
    end

    def call(*args)
      @socket.write("*#{args.size}\r\n" + args.map { |a| "$#{a.to_s.bytesize}\r\n#{a}\r\n" }.join)
      read
    end

    def close = @socket.close

    private

    def read
      line = @socket.gets("\r\n").chomp("\r\n")
      case line[0]
      when "+" then line[1..]
      when ":" then line[1..].to_i
      when "-" then raise line
      when "$" then (n = line[1..].to_i).negative? ? nil : @socket.read(n + 2).chomp("\r\n")
      when "*" then Array.new(line[1..].to_i) { read }
      else raise "Redis: #{line.inspect}"
      end
    end
  end

  def redis
    r = Redis.new(ENV.fetch("REDIS_URL", "redis://localhost:6379/0"))
    yield r
  ensure
    r&.close
  end
end

if $PROGRAM_NAME == __FILE__
  case ARGV.first
  when "reset" then OtpState.reset
  when "dump" then OtpState.dump
  else abort "usage: ruby rust/fixtures/otp_state.rb reset|dump"
  end
end
