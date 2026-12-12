#!/usr/bin/env bash
# Puts the billing rows back to their seeded state (rust/fixtures/billing.rb) before every server
# start of `rust-anything app record` and `replay` (--db-reset), so the cases that write (the signup
# bonus) find the same rows each time. Only those: the full seed clears Rails' cache, which
# checkouts recording side by side share (cvcraft_production_cache).
set -euo pipefail
cd "$(dirname "$0")/../.."
exec rust/rails-server --runner rust/fixtures/seed.rb --billing-reset >/dev/null
