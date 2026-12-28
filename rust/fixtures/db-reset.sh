#!/usr/bin/env bash
# Puts the recording database back as every run starts from: bin/rust-record's --db-reset, run
# before every start of the app in record (Rails) and replay (the front door, no Rails), so the
# write cases always start from the same rows. First the rows the Rails seeds wrote
# (rust/fixtures/seed.sql through seed-snapshot load: seed.rb with billing.rb, seed_ai.rb,
# seed_coach.rb, seed_pdf.rb), then each recording state's own rows, rate limits and jobs
# (`seera fixtures reset NAME`, rust/app/src/fixtures/: no Ruby). SEERA_BIN picks the binary
# (default the release build: cd rust/app && cargo build --release).
# When recording (RUST_RECORD_RAILS=1, bin/rust-record), the landing is rendered once more with
# Rails (seed.rb --warm-home), so every recorded visit finds Rails' fragments cached; the front
# door keeps no such cache. Then the tables pages read with no ORDER BY (the admin lists, the
# résumé sections) are rewritten in id order, so every run finds its rows in the same places,
# and analyzed, so the planner joins them the same way every run (an admin page's `through`
# association has no order) and autovacuum has no reason to analyze them mid-run.
set -euo pipefail
cd "$(dirname "$0")/../.."
: "${DATABASE_URL:?set DATABASE_URL, e.g. postgres://postgres:postgres@localhost:5432}"
seera="${SEERA_BIN:-rust/app/target/release/seera}"
[ -x "$seera" ] || { echo "$seera: no build; run (cd rust/app && cargo build --release)" >&2; exit 1; }
rust/fixtures/seed-snapshot load
# Sidekiq's queues, sets and counters (rust/app/src/fixtures/admin.rs), emptied first: the ones below only
# take out their own jobs, and the admin email load test page prints the counts.
"$seera" fixtures reset admin
# The email code cases' users, codes, rate limits and jobs (rust/app/src/fixtures/otp.rs), after the seeds
# (seed_coach.rb clears the cache it writes the rate limits into). Before the landing: it removes the
# users the last run's verify cases created, which the landing's cached user count would keep.
"$seera" fixtures reset otp
# The AI requests' users, rows, rate limits and jobs (rust/app/src/fixtures/ai_writes.rs), also before the landing.
"$seera" fixtures reset ai_writes
# The buying cases' coupon redemptions and rate limits (rust/app/src/fixtures/buy.rs).
"$seera" fixtures reset buy
# The LinkedIn import writes' users, imports and résumés (rust/app/src/fixtures/linkedin_writes.rs), before the landing.
"$seera" fixtures reset linkedin_writes
# The LinkedIn import pages' and upload's users, imports, rate limits and jobs (rust/app/src/fixtures/linkedin_import.rs).
"$seera" fixtures reset linkedin_import
# The CV uploads' users, rate limits, rows and jobs (rust/app/src/fixtures/upload_writes.rs).
"$seera" fixtures reset upload_writes
# The Coach and Seera Apply writes' users, chats, messages, rate limits and jobs (rust/app/src/fixtures/coach_writes.rs).
"$seera" fixtures reset coach_writes
# The account routes' users, rows, OTP codes and coupon API rate limits (rust/app/src/fixtures/account.rs), before
# the landing: its cached user count would keep the users the last run's deletion case removed.
"$seera" fixtures reset account
# The CV generation draft and delete writes, ATS optimization and PDF export cases (rust/app/src/fixtures/cvgen_writes.rs).
"$seera" fixtures reset cvgen_writes
# The AI pages' users, résumés, generations, analyses, rate limits and jobs (rust/app/src/fixtures/ai_pages.rs).
"$seera" fixtures reset ai_pages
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
