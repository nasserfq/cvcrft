#!/usr/bin/env bash
# Seeds the recording database again (fixtures/seed.rb): bin/rust-record's --db-reset, run before
# every start of Rails in record and replay, so the write cases always start from the same rows.
set -euo pipefail
cd "$(dirname "$0")/../.."
RAILS_LOG_LEVEL=error exec rust/rails-server --runner rust/fixtures/seed.rb
