#!/usr/bin/env bash
# Seeds the recording database again (fixtures/seed.rb with billing.rb, seed_ai.rb,
# seed_coach.rb, seed_pdf.rb, as bin/rust-record does): bin/rust-record's --db-reset, run before every start of
# Rails in record and replay, so the write cases always start from the same rows. All three:
# seed.rb deletes and inserts its users again, which takes the Coach chats of its Arabic user with
# them (cascade). The landing is rendered again once the users are reset (seed.rb --warm-home), as
# seed_coach.rb clears Rails.cache. Then the tables pages read with no ORDER BY (the admin lists,
# the résumé sections) are rewritten in id order, so every run finds its rows in the same places,
# and analyzed, so the planner joins them the same way every run (an admin page's `through`
# association has no order) and autovacuum has no reason to analyze them mid-run.
set -euo pipefail
cd "$(dirname "$0")/../.."
: "${DATABASE_URL:?set DATABASE_URL, e.g. postgres://postgres:postgres@localhost:5432}"
for seed in seed seed_ai seed_coach seed_pdf; do
  RAILS_LOG_LEVEL=error rust/rails-server --runner "rust/fixtures/$seed.rb"
done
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
# seed_coach.rb clears Rails.cache, which takes the landing's fragments seed.rb rendered with it.
RAILS_LOG_LEVEL=error rust/rails-server --runner rust/fixtures/seed.rb --warm-home
url="${DATABASE_URL%/}"
[[ "${url#*://}" == */* ]] || url="$url/${DATABASE_NAME:-cvcraft_rust_record}"
tables="users resumes work_experiences skills educations certifications languages cv_generations
  ai_translations linkedin_imports cv_imports cv_analyses coach_chats coach_messages
  credit_ledger_entries credit_purchases"
for table in $tables; do
  echo "CLUSTER $table USING ${table}_pkey; ANALYZE $table;"
done | psql "$url" -X -q -v ON_ERROR_STOP=1
