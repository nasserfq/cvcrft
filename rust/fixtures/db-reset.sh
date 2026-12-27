#!/usr/bin/env bash
# Puts the recording database back as every run starts from: bin/rust-record's --db-reset, run
# before every start of the app in record (Rails) and replay (the front door, no Rails), so the
# write cases always start from the same rows. First the rows the Rails seeds wrote
# (rust/fixtures/seed.sql through seed-snapshot load: seed.rb with billing.rb, seed_ai.rb,
# seed_coach.rb, seed_pdf.rb), then each recording state script's own rows, rate limits and jobs.
# When recording (RUST_RECORD_RAILS=1, bin/rust-record), the landing is rendered once more with
# Rails (seed.rb --warm-home), so every recorded visit finds Rails' fragments cached; the front
# door keeps no such cache. Then the tables pages read with no ORDER BY (the admin lists, the
# résumé sections) are rewritten in id order, so every run finds its rows in the same places,
# and analyzed, so the planner joins them the same way every run (an admin page's `through`
# association has no order) and autovacuum has no reason to analyze them mid-run.
set -euo pipefail
cd "$(dirname "$0")/../.."
: "${DATABASE_URL:?set DATABASE_URL, e.g. postgres://postgres:postgres@localhost:5432}"
rust/fixtures/seed-snapshot load
# Sidekiq's queues, sets and counters (fixtures/admin_state.rb), emptied first: the ones below only
# take out their own jobs, and the admin email load test page prints the counts.
ruby rust/fixtures/admin_state.rb reset
# The email code cases' users, codes, rate limits and jobs (fixtures/otp_state.rb), after the seeds
# (seed_coach.rb clears the cache it writes the rate limits into). Before the landing: it removes the
# users the last run's verify cases created, which the landing's cached user count would keep.
ruby rust/fixtures/otp_state.rb reset
# The AI requests' users, rows, rate limits and jobs (fixtures/ai_writes.rb), also before the landing.
ruby rust/fixtures/ai_writes.rb reset
# The buying cases' coupon redemptions and rate limits (fixtures/buy_state.rb).
ruby rust/fixtures/buy_state.rb reset
# The LinkedIn import writes' users, imports and résumés (fixtures/linkedin_writes.rb), before the landing.
ruby rust/fixtures/linkedin_writes.rb reset
# The LinkedIn import pages' and upload's users, imports, rate limits and jobs (fixtures/linkedin_import.rb).
ruby rust/fixtures/linkedin_import.rb reset
# The CV uploads' users, rate limits, rows and jobs (fixtures/upload_writes.rb).
ruby rust/fixtures/upload_writes.rb reset
# The Coach and Seera Apply writes' users, chats, messages, rate limits and jobs (fixtures/coach_writes.rb).
ruby rust/fixtures/coach_writes.rb reset
# The account routes' users, rows, OTP codes and coupon API rate limits (fixtures/account.rb), before
# the landing: its cached user count would keep the users the last run's deletion case removed.
ruby rust/fixtures/account.rb reset
# The CV generation draft and delete writes, ATS optimization and PDF export cases (fixtures/cvgen_writes.rb).
ruby rust/fixtures/cvgen_writes.rb reset
# The AI pages' users, résumés, generations, analyses, rate limits and jobs (fixtures/ai_pages.rb).
ruby rust/fixtures/ai_pages.rb reset
# The landing's fragments in Rails.cache, for Rails only (the seeds' Rails.cache.clear took them).
if [ "${RUST_RECORD_RAILS:-}" = 1 ]; then
  RAILS_LOG_LEVEL=error rust/rails-server --runner rust/fixtures/seed.rb --warm-home
fi
url="${DATABASE_URL%/}"
[[ "${url#*://}" == */* ]] || url="$url/${DATABASE_NAME:-cvcraft_rust_record}"
tables="users resumes work_experiences skills educations certifications languages cv_generations
  ai_translations linkedin_imports cv_imports cv_analyses coach_chats coach_messages
  credit_ledger_entries credit_purchases"
for table in $tables; do
  echo "CLUSTER $table USING ${table}_pkey; ANALYZE $table;"
done | psql "$url" -X -q -v ON_ERROR_STOP=1
