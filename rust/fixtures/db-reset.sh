#!/usr/bin/env bash
# Puts the recording database back as every run starts from: the replay's db_reset
# (rust/app-cases/rust-anything.json), run before every start of the front door, so the write
# cases always start from the same rows. First the rows the Rails seeds wrote when the recording
# was made (rust/fixtures/seed.sql through seed-snapshot load), then each recording state's own
# rows, rate limits and jobs (`seera fixtures reset NAME`, rust/app/src/fixtures/). SEERA_BIN picks
# the binary (default the release build: cd rust/app && cargo build --release).
# Then the tables pages read with no ORDER BY (the admin lists, the résumé sections) are
# rewritten in id order, so every run finds its rows in the same places,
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
# The email code cases' users, codes, rate limits and jobs (rust/app/src/fixtures/otp.rs), after the seeds.
# Before the landing: it removes the users the last run's verify cases created, which the landing's
# cached user count would keep.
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
url="${DATABASE_URL%/}"
[[ "${url#*://}" == */* ]] || url="$url/${DATABASE_NAME:-cvcraft_rust_record}"
tables="users resumes work_experiences skills educations certifications languages cv_generations
  ai_translations linkedin_imports cv_imports cv_analyses coach_chats coach_messages
  credit_ledger_entries credit_purchases"
for table in $tables; do
  echo "CLUSTER $table USING ${table}_pkey; ANALYZE $table;"
done | psql "$url" -X -q -v ON_ERROR_STOP=1
