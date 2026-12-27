#!/usr/bin/env bash
# Prints the seeded users' rows (fixtures/db-dump.sql: seed.rb's résumé users, billing.rb's
# wallets): bin/rust-record's --db-dump, run after every request, so replay checks that Rust leaves
# the database as Rails does. The parts read only, so they run at once (each is mostly waiting on
# psql), and print in this order.
set -euo pipefail
cd "$(dirname "$0")/../.."
: "${DATABASE_URL:?set DATABASE_URL, e.g. postgres://postgres:postgres@localhost:5432}"
url="${DATABASE_URL%/}"
[[ "${url#*://}" == */* ]] || url="$url/${DATABASE_NAME:-cvcraft_rust_record}"
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
pids=()
part() {
  "$@" >"$dir/${#pids[@]}" &
  pids+=("$!")
}
part psql "$url" -X -q -A -t -v ON_ERROR_STOP=1 -f rust/fixtures/db-dump.sql
# The email code cases' rows, cache entries and jobs (fixtures/otp_state.rb).
part ruby rust/fixtures/otp_state.rb dump
# The AI requests' users, rows, rate limits and jobs (fixtures/ai_writes.rb).
part ruby rust/fixtures/ai_writes.rb dump
# The buying cases' coupon redemptions and rate limits (fixtures/buy_state.rb).
part ruby rust/fixtures/buy_state.rb dump
# The LinkedIn import writes' imports and résumés (fixtures/linkedin_writes.rb).
part ruby rust/fixtures/linkedin_writes.rb dump
# The LinkedIn import pages' and upload's users, rows with their decrypted text, rate limits and jobs (fixtures/linkedin_import.rb).
part ruby rust/fixtures/linkedin_import.rb dump
# The CV uploads' users, rows with their decrypted text, rate limits and jobs (fixtures/upload_writes.rb).
part ruby rust/fixtures/upload_writes.rb dump
# The Coach and Seera Apply writes' rows with their decrypted text, rate limits and jobs (fixtures/coach_writes.rb).
part ruby rust/fixtures/coach_writes.rb dump
# The account routes' users, the rows their deletion leaves, OTP codes and coupon API rate limits
# (fixtures/account.rb).
part ruby rust/fixtures/account.rb dump
part ruby rust/fixtures/admin_state.rb dump
# The CV generation draft and delete writes, ATS optimization and PDF export cases (fixtures/cvgen_writes.rb).
part ruby rust/fixtures/cvgen_writes.rb dump
# The AI pages' generations, résumés, usage counters, rate limits and jobs (fixtures/ai_pages.rb).
part ruby rust/fixtures/ai_pages.rb dump
for i in "${!pids[@]}"; do
  wait "${pids[$i]}"
  cat "$dir/$i"
done
