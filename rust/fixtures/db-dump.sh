#!/usr/bin/env bash
# Prints the seeded users' rows (fixtures/db-dump.sql: the résumé users and the billing
# wallets), then each recording state's (`seera fixtures dump NAME`, rust/app/src/fixtures/): the
# replay's db_dump (rust/app-cases/rust-anything.json), run after every request, so replay checks
# that Rust leaves the database as Rails did. The parts read only, so they run at once (each is mostly waiting on
# psql), and print in this order. SEERA_BIN picks the binary (default the release build).
set -euo pipefail
cd "$(dirname "$0")/../.."
: "${DATABASE_URL:?set DATABASE_URL, e.g. postgres://postgres:postgres@localhost:5432}"
seera="${SEERA_BIN:-rust/app/target/release/seera}"
[ -x "$seera" ] || { echo "$seera: no build; run (cd rust/app && cargo build --release)" >&2; exit 1; }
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
# The email code cases' rows, cache entries and jobs (rust/app/src/fixtures/otp.rs).
part "$seera" fixtures dump otp
# The AI requests' users, rows, rate limits and jobs (rust/app/src/fixtures/ai_writes.rs).
part "$seera" fixtures dump ai_writes
# The buying cases' coupon redemptions and rate limits (rust/app/src/fixtures/buy.rs).
part "$seera" fixtures dump buy
# The LinkedIn import writes' imports and résumés (rust/app/src/fixtures/linkedin_writes.rs).
part "$seera" fixtures dump linkedin_writes
# The LinkedIn import pages' and upload's users, rows with their decrypted text, rate limits and jobs (rust/app/src/fixtures/linkedin_import.rs).
part "$seera" fixtures dump linkedin_import
# The CV uploads' users, rows with their decrypted text, rate limits and jobs (rust/app/src/fixtures/upload_writes.rs).
part "$seera" fixtures dump upload_writes
# The Coach and Seera Apply writes' rows with their decrypted text, rate limits and jobs (rust/app/src/fixtures/coach_writes.rs).
part "$seera" fixtures dump coach_writes
# The account routes' users, the rows their deletion leaves, OTP codes and coupon API rate limits
# (rust/app/src/fixtures/account.rs).
part "$seera" fixtures dump account
part "$seera" fixtures dump admin
# The CV generation draft and delete writes, ATS optimization and PDF export cases (rust/app/src/fixtures/cvgen_writes.rs).
part "$seera" fixtures dump cvgen_writes
# The AI pages' generations, résumés, usage counters, rate limits and jobs (rust/app/src/fixtures/ai_pages.rs).
part "$seera" fixtures dump ai_pages
for i in "${!pids[@]}"; do
  wait "${pids[$i]}"
  cat "$dir/$i"
done
