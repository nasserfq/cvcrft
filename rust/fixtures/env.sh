# The environment the recording ran with, shared by rust/rails-server (Rails, for bin/rust-record)
# and rust/front-door (the replay, no Rails): the same testers, dummy keys and database names, so
# Rust answers the committed recording as Rails did. Feature flags off, no cloud credentials.
# Sourced, not run:
#
#   . rust/fixtures/env.sh
# shellcheck shell=bash
export REDIS_URL="${REDIS_URL:-redis://localhost:6379/0}"
export SECRET_KEY_BASE="${SECRET_KEY_BASE:-rust-record-not-a-secret}"
# The admin panel's Basic auth (Admin::ApplicationController): dummy, as the key above.
export ADMIN_USERNAME="${ADMIN_USERNAME:-rust-admin}" ADMIN_PASSWORD="${ADMIN_PASSWORD:-rust-record-admin}"
export BILLING_ENABLED=false COACH_ENABLED=false SEERA_APPLY_ENABLED=false
# Coach and Seera Apply on for rust/fixtures/seed_coach.rb's three testers only; everyone else
# sees them off, as before.
# rust/fixtures/coach_writes.rb's users too (`ruby rust/fixtures/coach_writes.rb testers`).
coach_writes_testers="msg-ok@cw.rust.test,msg-en@cw.rust.test,msg-stale@cw.rust.test,msg-ended@cw.rust.test,msg-busy@cw.rust.test,msg-blank@cw.rust.test,msg-long@cw.rust.test,msg-none@cw.rust.test,msg-number@cw.rust.test,msg-cap@cw.rust.test,msg-under-cap@cw.rust.test,msg-limited@cw.rust.test,msg-limited-json@cw.rust.test,msg-under-limit@cw.rust.test,msg-other@cw.rust.test,msg-missing@cw.rust.test,msg-bad-token@cw.rust.test,msg-analytics@cw.rust.test,msg-traced@cw.rust.test,msg-html@cw.rust.test,msg-form@cw.rust.test,chat-new@cw.rust.test,chat-new-en@cw.rust.test,chat-limited@cw.rust.test,chat-under-limit@cw.rust.test,chat-import@cw.rust.test,chat-path@cw.rust.test,chat-none@cw.rust.test,prop-reject@cw.rust.test,prop-reject-dup@cw.rust.test,prop-reject-missing@cw.rust.test,prop-accept-missing@cw.rust.test,prop-accept@cw.rust.test,prop-reject-number@cw.rust.test,send-empty@cw.rust.test,send-empty-en@cw.rust.test,send-mine@cw.rust.test,send-new@cw.rust.test,send-gone@cw.rust.test,apply-pref-new@cw.rust.test,apply-pref-same@cw.rust.test,apply-pref-change@cw.rust.test,apply-pref-en@cw.rust.test,apply-pref-bad-city@cw.rust.test,apply-pref-long-title@cw.rust.test,apply-setup-new@cw.rust.test,apply-setup-edit@cw.rust.test,apply-setup-withdrawn@cw.rust.test,apply-setup-no-consent@cw.rust.test,apply-setup-bad-phone@cw.rust.test,apply-setup-limited@cw.rust.test,apply-setup-http@cw.rust.test,apply-sending-pause@cw.rust.test,apply-sending-on@cw.rust.test,apply-sending-off@cw.rust.test,apply-sending-none@cw.rust.test,apply-sending-unconsented@cw.rust.test,apply-sending-bad@cw.rust.test,apply-sending-limited@cw.rust.test,apply-approve@cw.rust.test,apply-approve-en@cw.rust.test,apply-approve-stale@cw.rust.test,apply-skip@cw.rust.test,apply-skip-stale@cw.rust.test,apply-approve-other@cw.rust.test,apply-approve-limited@cw.rust.test"
export COACH_TESTERS="${COACH_TESTERS-rust-coach@example.test,rust-coach-en@example.test,rust-coach-jobs@example.test,$coach_writes_testers}"
export SEERA_APPLY_TESTERS="${SEERA_APPLY_TESTERS-rust-coach@example.test,rust-coach-en@example.test,rust-coach-jobs@example.test,$coach_writes_testers}"
# Billing is on for the users rust/fixtures/billing.rb seeds (and no one else), or BILLING_TESTERS
# when set (rust/fixtures/moyasar-tls-cross-check).
export BILLING_TESTERS="${BILLING_TESTERS-rust-billing-new@example.test,rust-billing-en@example.test,rust-billing-zero@example.test,rust-billing-switch@example.test,rust-billing-edit@example.test,rust-billing-coupon@example.test,rust-billing-coupon-en@example.test,rust-billing-limit@example.test,rust-billing-coupon-ar@example.test}"
# The coupon cases redeem codes whose text is known (rust/fixtures/coupons.yml), never production's.
export COUPONS_FILE=rust/fixtures/coupons.yml
# A dummy key (Moyasar is the recording's HTTP sink, MOYASAR_API_URL): without one the client raises.
export MOYASAR_SECRET_KEY=sk_test_rust_record_not_a_secret
unset AWS_ACCESS_KEY_ID AWS_SECRET_ACCESS_KEY AWS_SESSION_TOKEN AWS_PROFILE \
  POSTHOG_API_KEY SENTRY_DSN AZURE_OPENAI_API_KEY JEV_API_KEY
# The test login is on with dummy values (rust/fixtures/seed.rb's test-login cases), for an account
# under @otp.rust.test that no other case uses (rust/fixtures/otp_state.rb removes it), so the
# recording is the same everywhere.
export TEST_LOGIN_TOKEN=rust-record-test-login-not-a-secret TEST_USER_EMAIL=test-login@otp.rust.test
# Sentry stays off, except for rust/fixtures/otp-cross-check's Sentry pass, which points a dummy
# DSN at its own local sink (RUST_RECORD_SENTRY_DSN) so nothing leaves the machine.
if [ -n "${RUST_RECORD_SENTRY_DSN:-}" ]; then
  export SENTRY_DSN="$RUST_RECORD_SENTRY_DSN"
fi
# Social sign-in stays off (no provider variables), except for rust/fixtures/google-cross-check,
# which turns Google on with dummy credentials and points it at its local fake Google
# (RUST_RECORD_GOOGLE_URL, read as GOOGLE_OAUTH_URL by packs/accounts/lib/social_auth.rb and the
# front door), so nothing leaves the machine.
unset GOOGLE_OAUTH_URL GOOGLE_CLIENT_ID GOOGLE_CLIENT_SECRET
if [ -n "${RUST_RECORD_GOOGLE_URL:-}" ]; then
  export GOOGLE_OAUTH_URL="$RUST_RECORD_GOOGLE_URL"
  export GOOGLE_CLIENT_ID=rust-record.apps.googleusercontent.test GOOGLE_CLIENT_SECRET=rust-record-not-a-secret
fi
# A blank key turns the server-side PostHog client off (posthog-ruby trims it, then disables
# itself; unset, config/initializers/posthog.rb falls back on a built-in key). Left on, it reports
# every exception Rails rescues (404, 422) from a background thread with retries, so its CONNECTs
# land in whichever recorded case happens to be running.
export POSTHOG_API_KEY=" "

# The production block of config/database.yml, which Rails and the front door both read
# (production only: the test environment reads DATABASE_URL as is).
rust_record_database_env() {
  # postgres://USER:PASSWORD@HOST:PORT[/...] -> the variables database.yml reads.
  # DATABASE_URL itself is dropped: Rails would merge it into every database.
  if [ -n "${DATABASE_URL:-}" ]; then
    rest="${DATABASE_URL#*://}"
    rest="${rest%%/*}"
    if [[ "$rest" == *@* ]]; then
      credentials="${rest%@*}"
      rest="${rest##*@}"
      export DATABASE_USER="${DATABASE_USER:-${credentials%%:*}}"
      [[ "$credentials" == *:* ]] && export CVCRAFT_DATABASE_PASSWORD="${CVCRAFT_DATABASE_PASSWORD:-${credentials#*:}}"
    fi
    export DATABASE_HOST="${DATABASE_HOST:-${rest%%:*}}"
    [[ "$rest" == *:* ]] && export DATABASE_PORT="${DATABASE_PORT:-${rest##*:}}"
    unset DATABASE_URL
  fi
  export DATABASE_NAME="${DATABASE_NAME:-cvcraft_rust_record}"
}
