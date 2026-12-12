#!/usr/bin/env bash
# What the billing cases write, printed after every request of `rust-anything app record` and
# `replay` (--db-dump), so a replay compares Rust's writes with Rails' row for row: the seeded
# billing users' balances and locales, their ledger and their purchases. Ids of rows a case
# inserted and times a case wrote differ from run to run, so they print as what Rails guarantees
# about them instead (set or not, equal or not).
set -euo pipefail
: "${DATABASE_URL:?}"
url="${DATABASE_URL%/}"
[[ "${url#*://}" == */* ]] || url="$url/${DATABASE_NAME:-cvcraft_rust_record}"
users="3000000011, 3000000012, 3000000013, 3000000014, 3000000015"
exec psql "$url" -X -q -A -t -v ON_ERROR_STOP=1 <<SQL
SELECT 'user', id, locale, credit_balance FROM users WHERE id IN ($users) ORDER BY id;
SELECT 'ledger', CASE WHEN id < 3000020000 THEN 'new' ELSE id::text END, user_id, amount, balance_after, reason,
       idempotency_key, metadata::text, created_at = updated_at, created_at > now() - interval '1 hour'
  FROM credit_ledger_entries WHERE user_id IN ($users) ORDER BY user_id, created_at, idempotency_key;
SELECT 'purchase', id, user_id, pack, credits, amount_halalas, currency, status, moyasar_invoice_id, checkout_url,
       paid_at IS NOT NULL, paid_at > now() - interval '1 hour', updated_at > created_at
  FROM credit_purchases WHERE user_id IN ($users) ORDER BY id;
SQL
