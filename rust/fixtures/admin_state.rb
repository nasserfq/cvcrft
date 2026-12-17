# frozen_string_literal: true

# The admin panel's recording state (rust/README.md, Admin): what the admin write cases and the
# email load test pages read and write, reset before every server start and printed after every
# request, so record and replay compare Rust's writes with Rails'.
# Plain Ruby (no Rails, no gems), as otp_state.rb: psql for Postgres, a socket for Redis.
#
#   ruby rust/fixtures/admin_state.rb reset   bin/rust-record's --db-reset
#   ruby rust/fixtures/admin_state.rb dump    bin/rust-record's --db-dump
#
# Reset: Sidekiq's queues, counters and sets in REDIS_URL start the same every run (the email load
# test page and its monitor print them): every `queue:*` list, `queues`, `retry`, `dead`,
# `schedule`, `stat:processed` and `stat:failed` go, then `queues` lists `default` and `mailers`
# (one job in it), with fixed counters. Dump: those, the jobs the load test enqueued, and the rows the admin
# write cases touch (seed.rb's :empty user and résumé, the rows created past its NEXT_IDS, seed_pdf.rb's AI
# generations, which the PDF redraw rewrites).
require_relative "otp_state"

module AdminState
  # The user and the résumé the write cases edit (seed.rb's :empty user and résumé).
  EDITED_USER = 3_000_000_003
  EDITED_RESUME = 3_000_000_103
  # The ids each table's next row gets (seed.rb's NEXT_IDS), and the 99 after it.
  CREATED = { "resumes" => 3_000_000_500, "work_experiences" => 3_000_001_500, "skills" => 3_000_002_500,
              "educations" => 3_000_003_500, "certifications" => 3_000_004_500, "languages" => 3_000_005_500,
              "ai_translations" => 3_000_007_500 }.freeze
  # seed_pdf.rb's AI generations, which POST /admin/cv_generations/regenerate_all_pdfs redraws (those
  # with generated data): their metadata in stored order, the bytes of a redrawn PDF (Rust's differ
  # from Prawn's, rust/README.md CV PDFs), its size and time left out.
  PDF_GENERATIONS = (3_000_008_201..3_000_008_299)
  # A mail job left in the `mailers` queue (stop_test clears it).
  MAILER_JOB = JSON.generate(
    "retry" => true, "queue" => "mailers", "wrapped" => "ActionMailer::MailDeliveryJob",
    "args" => [ { "job_class" => "ActionMailer::MailDeliveryJob", "job_id" => "00000000-0000-4000-8000-000000000001",
                  "arguments" => [ "UserMailer", "welcome", "deliver_now", { "args" => [] } ] } ],
    "class" => "Sidekiq::ActiveJob::Wrapper", "jid" => "0123456789abcdef01234567",
    "created_at" => 1_797_000_000_000, "enqueued_at" => 1_797_000_000_000
  )

  module_function

  def reset
    OtpState.database
    OtpState.redis do |r|
      keys = r.call("KEYS", "queue:*")
      r.call("DEL", *keys) unless keys.empty?
      r.call("DEL", "queues", "retry", "dead", "schedule", "stat:processed", "stat:failed")
      r.call("SADD", "queues", "default", "mailers")
      r.call("LPUSH", "queue:mailers", MAILER_JOB)
      r.call("SET", "stat:processed", "12")
      r.call("SET", "stat:failed", "3")
    end
  end

  def dump
    out = [ "admin:" ]
    OtpState.redis do |r|
      names = r.call("SMEMBERS", "queues").sort
      out << "  queues: #{names.map { |name| "#{name}=#{r.call('LLEN', "queue:#{name}")}" }.join(' ')}"
      out << "  sets: #{%w[retry dead schedule].map { |set| "#{set}=#{r.call('ZCARD', set)}" }.join(' ')}"
      r.call("LRANGE", "queue:default", "0", "-1").each do |raw|
        job = JSON.parse(raw) rescue next
        next unless job["wrapped"].to_s.end_with?("EmailLoadTestJob")
        data = job["args"].first
        out << "  job: #{[ job['retry'], job['queue'], job['wrapped'], job['class'], data['job_class'], data['queue_name'],
                           data['arguments'], data['locale'], data['executions'], data['priority'] ].to_json} " \
               "job_id=#{data['job_id'].to_s.match?(/\A\h{8}-\h{4}-4\h{3}-[89ab]\h{3}-\h{12}\z/)} " \
               "jid=#{job['jid'].to_s.match?(/\A\h{24}\z/)}"
      end
    end
    OtpState.psql(OtpState.database, <<~SQL).each_line { |line| out << "  #{line.chomp}" }
      CREATE FUNCTION pg_temp.ts(t timestamp) RETURNS text LANGUAGE sql AS $$
        SELECT CASE WHEN t IS NULL THEN NULL
                    WHEN t < timestamp '2026-11-02' THEN to_char(t, 'YYYY-MM-DD"T"HH24:MI:SS.US')
                    ELSE 'written' END
      $$;
      CREATE FUNCTION pg_temp.pdf_ts(t timestamp) RETURNS text LANGUAGE sql AS $$
        SELECT CASE WHEN t < timestamp '2026-12-02' THEN to_char(t, 'YYYY-MM-DD"T"HH24:MI:SS') ELSE 'written' END
      $$;
      SELECT 'users ' || count(*) || ' test=' || count(*) FILTER (WHERE email LIKE '%test%') FROM users;
      SELECT 'user ' || (to_jsonb(u) - 'encrypted_password' - 'created_at' - 'updated_at'
               || jsonb_build_object('updated_at', pg_temp.ts(updated_at)))::text
        FROM users u WHERE id = #{EDITED_USER};
      #{CREATED.map do |table, first|
          "SELECT '#{table} ' || (to_jsonb(x) - 'created_at' - 'updated_at' || jsonb_build_object('updated_at', pg_temp.ts(updated_at)))::text " \
            "FROM #{table} x WHERE id BETWEEN #{first} AND #{first + 99}" \
            "#{table == 'resumes' ? " OR id = #{EDITED_RESUME}" : (table == 'ai_translations' ? '' : " OR resume_id = #{EDITED_RESUME}")} ORDER BY id;"
        end.join("\n")}
      SELECT 'cv_generations ' || (to_jsonb(x) - 'created_at' - 'updated_at' || jsonb_build_object('updated_at', pg_temp.ts(updated_at)))::text
        FROM cv_generations x WHERE id BETWEEN 3000006001 AND 3000006006 ORDER BY id;
      SELECT 'pdf generation ' || g.id || ' ' || coalesce(pg_temp.pdf_ts(g.updated_at), '') || ' ' || coalesce((
               SELECT string_agg(e.key || '=' || CASE
                        WHEN e.key IN ('pdf_data', 'pdf_size', 'pdf_generated_at') AND g.updated_at > timestamp '2026-12-02'
                          THEN 'redrawn'
                        WHEN e.key = 'pdf_data' THEN md5(e.value::text)
                        ELSE e.value::text END, ' ' ORDER BY e.n)
               FROM json_each(g.metadata) WITH ORDINALITY AS e(key, value, n)), 'NULL')
        FROM cv_generations g WHERE g.id BETWEEN #{PDF_GENERATIONS.begin} AND #{PDF_GENERATIONS.end} ORDER BY g.id;
    SQL
    puts out
  end
end

if $PROGRAM_NAME == __FILE__
  case ARGV.first
  when "reset" then AdminState.reset
  when "dump" then AdminState.dump
  else abort "usage: ruby rust/fixtures/admin_state.rb reset|dump"
  end
end
