#!/usr/bin/env bash
# Seeds the recording database again (fixtures/seed.rb, seed_ai.rb, seed_coach.rb, as
# bin/rust-record does): bin/rust-record's --db-reset, run before every start of Rails in record and
# replay, so the write cases always start from the same rows. All three: seed.rb deletes and
# inserts its users again, which takes the Coach chats of its Arabic user with them (cascade).
set -euo pipefail
cd "$(dirname "$0")/../.."
for seed in seed seed_ai seed_coach; do
  RAILS_LOG_LEVEL=error rust/rails-server --runner "rust/fixtures/$seed.rb"
done
