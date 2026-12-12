# Seera on Rust and Axum: phased port

Plan doc: https://claude.ai/artifact/1LCYRHxhDTFJ6J5BERot3x

Port the Rails app to one Rust binary (Axum + sqlx) in phases, keeping the same
PostgreSQL database and schema the whole way. A Rust front door (`rust/app`)
sits where Rails sits and forwards every route it does not own yet to Rails, so
each phase ships on its own and goes back to Rails with one env var
(`RUST_ANYTHING_UNIT_<NAME>=original`). rust-anything records what Rails answers
today (`bin/rust-record`) and a Rust route goes live only when `app replay`
passes at 100%. Phase 0 changes nothing in production: the Dockerfile and
deploy config are untouched. How to record and replay: `rust/README.md`.

## Phases

0. Prepare (no user-facing change)
1. Front door and public pages
2. Read the Rails session in Rust
3. Resume builder
4. Imports and AI tools
5. Billing
6. Coach
7. Login and accounts
8. Seera Apply
9. Admin and remaining jobs
10. Remove Rails

## Phase 0 status

- `bin/rust-record` records 35 requests on the Phase 1 public routes
  (`rust/inputs/public.jsonl`) from Rails in the test environment.
- `rust/app` forwards everything to Rails: replay 35/35, fallback 100%.
- CI job `rust`: fmt, clippy, tests, record, replay against the front door.
- Not done yet: recording every route in `bin/rails routes`, a recording
  database restored from a dump, encryption keys.

## Phase 1a status

- The image builds the front door (`bin/seera-front-door`); `bin/docker-entrypoint`
  starts it on port 80 in front of Thruster and Puma (`bin/rails-behind-front-door`).
  Process tree, signals and IP forwarding: `rust/README.md`, Production.
- Rust answers the trailing-slash redirect (`RUST_ANYTHING_UNIT_TRAILING_SLASH`):
  replay 47/47, fallback 74.5%. robots.txt, sitemap.xml and the locale switch
  stay in Rails for now (reasons in `rust/README.md`, Units).
- CI replays twice: as built (fallback under 100%) and with every switch `original` (100%).

## Phase 1b status

- The recording runs Rails as in production (`RAILS_ENV=production`, Puma behind Thruster, SSL
  and CSRF on; `rust/rails-server`), so it holds HSTS, security headers, `X-Cache` and gzip.
- Process order is now Thruster (port 80) -> front door (`TARGET_PORT`) -> Puma, so Thruster
  gzips and caches Rust's answers as it does Rails'; the units add only Rails' own headers
  (`rust/app/src/headers.rs`). Replay builds the same order (`rust/front-door`).
- Rust answers `robots.txt` (`RUST_ANYTHING_UNIT_ROBOTS`, as ActionDispatch::Static) and
  `sitemap.xml` (`RUST_ANYTHING_UNIT_SITEMAP`, from `config/seo_data.yml`), gzip or not.
  Replay 85/85, fallback 45.9%; every switch `original`: 85/85, 90.6% (the rest are Thruster
  cache hits). Next: HTML pages after Phase 2.

## Phase 2 status

- `rust/app/src/rails_session/` reads and writes the `_cvcraft_session` cookie (AES-256-GCM,
  metadata envelope, legacy CBC fallback), Devise's signed `remember_user_token`, the Warden user
  (`[[id], salt]` checked against `users.encrypted_password` through a read-only Postgres lookup)
  and CSRF tokens (masked, global and per form, origin check) as this app's Rails does.
- Found: the app's cookie keys use PBKDF2-HMAC-SHA1, not SHA256 (`rust/README.md`, Session);
  confirm in production before Phase 3.
- `rust/fixtures/cross-check` (CI `rust` job): Rails writes cookies and tokens, Rust reads them;
  Rust writes, Rails reads them and real requests with Rust's cookies sign in and pass CSRF.
- No route moved. Before one reads the session in production, `SECRET_KEY_BASE` becomes its own
  deploy secret (`rust/README.md`, Production secret).

## Phase 1c status

- Rust renders the public HTML pages for anonymous visitors (`rust/README.md`, HTML pages): the
  app's ERB views as minijinja templates, text from `config/locales`, the stylesheet from
  Propshaft's manifest, the session cookie and CSRF tokens through `rails_session`. Signed-in,
  flashed or unreadable sessions, odd queries, other methods and browsers `allow_browser` might
  refuse stay with Rails.
- Pages (`RUST_ANYTHING_UNIT_PAGES`): `/privacy`, `/terms`.
- SEO (`RUST_ANYTHING_UNIT_SEO`): `/cv-templates`, `/cv-templates/:slug`,
  `/cv-templates/:city_slug/:job_slug`, `/jobs`, `/jobs/:city_slug`, from `config/seo_data.yml`; an
  unknown plain slug gets Rails' 404 page from Rust, any other slug goes to Rails.
- Home (`RUST_ANYTHING_UNIT_HOME`): `/`, including the first-visit page Cloudflare keeps (public,
  `s-maxage=60`, no cookie, no CSRF tags) and its ETag/304; `User.count` from Postgres (read-only,
  kept 10 minutes as Rails does).
- Replay 157/157, fallback 24.8%; every switch `original`: 94.9% (the rest are Thruster cache hits);
  each switch `original` on its own: 157/157.
- `rust/fixtures/cross-check` has Rails accept a page Rust rendered: its session cookie and both
  CSRF tokens on it.
- Production: the page units stay off (`off: SECRET_KEY_BASE is not set`) until
  `SECRET_KEY_BASE` is a deploy secret and the key generator digest is confirmed (`rust/README.md`,
  Session).

## Phase 3a status

- Rust answers the résumé builder's section endpoints for a signed-in user
  (`RUST_ANYTHING_UNIT_RESUMES`): `GET /resumes/:id/experiences`, `skills_section`, `educations`,
  `certifications_section`, `languages_section`, the JSON the builder fetches when it opens a
  résumé (`rust/README.md`, Résumés). Auth as Rails: the session's Warden user checked against
  `users` (salt), only the user's own résumés (another's or none: Rails' 404 page), the locale as
  `switch_locale` picks it; Rails keeps signed-out visits (redirect with flash and return path),
  stale sessions, flashes, a locale Rails would save on the user, odd ids and floats in JSON.
- Rows read with sqlx (read-only pool shared with home), as `row_to_json` in table column order,
  printed as Active Record's `as_json` and ActiveSupport's encoder print them.
- Recording: `rust/fixtures/seed.rb` seeds three users and five résumés (Arabic, English, empty,
  another user's) with fixed ids; their session cookies (dummy key, no expiry) are in
  `rust/inputs/resumes.jsonl`. 55 signed-in cases; replay 212/212, fallback 26.4%; every switch
  `original`: 96.2% (204/212, the rest Thruster cache hits); each switch `original` on its own:
  212/212. `rust/fixtures/cross-check` compares every seeded section with Rails byte for byte.
- Left in Rails: `GET /resumes` (deletes duplicate drafts), `/resumes/new` (creates a draft),
  `/resumes/:id/edit` and `/resumes/:id` (need the app layout and its signed-in header; next,
  3b), `generate_pdf` (PDF), every write.
- Production: Rust serves these only to user agents `allow_browser` does not guard (as for the
  public pages), so real browsers stay with Rails until `allow_browser`'s version check is
  ported; and only once `SECRET_KEY_BASE` is a deploy secret. Rails caches each section for 10
  minutes without clearing it on edits; Rust answers fresh rows.

## Phase 3b status

- Rust answers the résumé builder's page, `GET /resumes/:id/edit` (`RUST_ANYTHING_UNIT_RESUME_EDIT`,
  `rust/README.md`, Résumé edit page): `new.html.erb` in the app layout with the signed-in header,
  for the same signed-in users as 3a. The résumé and its rows print as Rails' `to_json` does (the
  `only` subset in its order, the English summary swapped in, `updated_at` as `iso8601(6)`); the
  import map and Vite tags are built at start from the same manifests; the logout and language
  forms carry per-form CSRF tokens; `og:url` is the request's host as Rails reads it; Sentry's
  meta tags print when `SENTRY_DSN` is set (compared with Rails by hand, as the recording runs
  without it).
- Rails keeps: signed-out, flashed, stale or remember-me sessions, a locale Rails would save on the
  user, testers or everyone once Coach, Seera Apply or Billing is on (their header links, credit
  chip and `data-billing-enabled` are not ported), query keys other than `step` and the harmless
  ones, odd ids, floats in `draft_data` or `json` columns, hosts it would have to escape,
  browsers `allow_browser` refuses. Another user's résumé or none: Rails' 404 page from Rust.
- Recording: 23 `resume-edit-*` cases in `rust/inputs/resumes.jsonl`; replay 253/253, fallback
  27.3% (69/253); `RUST_ANYTHING_UNIT_RESUME_EDIT=original`: 253/253, 32.8%; every switch
  `original`: 253/253, 96.8% (the rest Thruster cache hits); Thruster -> Puma: 253/253.
- Left in Rails: `GET /resumes/:id` (its own view; the layout is ready), `/resumes`, `/resumes/new`,
  `generate_pdf`, every write.
- Production: as 3a, off until `SECRET_KEY_BASE` is a deploy secret; with `BILLING_TESTERS`,
  `COACH_TESTERS` and `SEERA_APPLY_TESTERS` naming one tester, that tester's edits stay with Rails.

## Phase 7 status

- Rust answers the login page, `GET /login` (`RUST_ANYTHING_UNIT_LOGIN`, `rust/README.md`, Sign-in): the
  email step and the code step (`otp_sent=true`) for a visitor who is not signed in, with the flash
  `send_otp` and `verify_otp` leave (shown once, then taken out of the session), `return_to` and
  `email` escaped, a masked token per form, and the Google, Apple and LinkedIn buttons whose
  variables are set (per-form tokens; compared with Rails by hand, as the recording has none on).
- Rust answers logout, `DELETE /auth/logout` (`RUST_ANYTHING_UNIT_LOGOUT`): the header's
  `_method=delete` form or a plain DELETE, for a signed-in user found with the session's salt whose
  `remember_created_at` is nil and who has not granted analytics consent: the session loses the Warden
  key and keeps its id, CSRF token and return path, then Rails' 302 to `/?signed_out=true`. No
  database write (`forget_me!` saves nothing then); the rest goes to Rails.
- Stay in Rails: `POST /auth/send_otp` and `/auth/verify_otp` (their rate limits count in Solid
  Cache, not Redis; the Sidekiq job, the code's transaction, user creation, consent, the session
  renewal and PostHog are not reproduced and cross-checked yet), OmniAuth's request and callback
  phases (state and nonce in the session, the provider's token exchange), `GET /auth/status`.
- Recording: 49 `login-*` and `logout-*` cases in `rust/inputs/auth.jsonl` (`seed.rb --auth-inputs`);
  replay 302/302, fallback 28.8% (87/302); `RUST_ANYTHING_UNIT_LOGIN=original`: 302/302, 36.4%;
  `RUST_ANYTHING_UNIT_LOGOUT=original`: 302/302, 31.8%; every switch `original`: 302/302, 97.4% (the
  rest Thruster cache hits). `rust/fixtures/cross-check` has Rails read the sessions Rust leaves on
  the login page and after logout, accept the login forms' tokens, and match its own logout.
- `seed.rb` now seeds a `cvcraft_rust_record_<suffix>` copy too (`DATABASE_NAME`), so checkouts can
  record side by side; they still share `cvcraft_production_cache`, so one checkout's seed can clear
  another's Rails cache mid-recording (home's `Link` header then differs; record again).
- Production: as the other page units, off until `SECRET_KEY_BASE` is a deploy secret.

## Phase 5 status

- Rust answers `GET /credits` (`RUST_ANYTHING_UNIT_CREDITS`, `rust/README.md`, Billing) for a signed-in
  user: Rails' 404 page when billing is off for them (`require_billing!`); with billing on
  (`BILLING_ENABLED`, `BILLING_TESTERS`), the balance after `Billing::Credits.balance`, the packs, the
  newest 20 ledger entries, the purchase forms' per-form tokens and the header's credit chip.
- The résumé edit page (`RUST_ANYTHING_UNIT_RESUME_EDIT`) now serves billing testers too: the chip
  (`header_credit_balance`) and `data-billing-enabled="true"`.
- One wallet write in Rust: the signup bonus (`units/billing.rs`, `Ledger`), as `Credits.record!` makes it
  (user row `FOR UPDATE`, key lookup, `update_column`, ledger row, one transaction), so Rails and Rust
  writers serialize on the same lock and the unique key. `docs/state-machines.md` says so.
- Moyasar callback in SHADOW mode (`RUST_ANYTHING_UNIT_MOYASAR_SHADOW`): Rails answers and settles;
  Rust reads the invoice ids as Rails does, re-reads the purchase and its ledger entry after Rails
  answers, checks the transition against `settle!`'s rules and logs `moyasar shadow: ok|DIFF`. Taking
  the answer needs Moyasar's invoice fetch from Rust (an outbound call to record and match) first.
- Rails keeps: signed out, sessions without `session_id`, flashes, Coach or Seera Apply testers, a
  locale to save, other query keys, JSON, `GET /credits/complete`, and the rate-limited writes:
  `POST /credits/purchase` and coupon redemption (Solid Cache `rate_limit` counters, which the OTP
  port is adding to Rust; then coupons, `emails:` digests and `unlimited_coach` can follow).
- Rails change: `Billing::MoyasarClient` reads `MOYASAR_API_URL` (default Moyasar's API; unset in
  production) so the recording can answer from its HTTP sink.
- Recording: 23 `credits-*` and 19 `callback-*` cases in `rust/inputs/billing.jsonl` (`seed.rb --billing-inputs`), with the
  database reset before each server start (`fixtures/reset.sh`) and the testers' users, ledger and
  purchases dumped after every case (`fixtures/dump.sh`), so replay compares wallet writes row for row;
  replay 344/344, fallback 32.6% (112/344, the 19 callbacks included: Rails answers them);
  `RUST_ANYTHING_UNIT_CREDITS=original`: 36.0%; `RUST_ANYTHING_UNIT_MOYASAR_SHADOW=original`: 344/344;
  every switch `original`: 97.7%. The shadow logged `ok` for all 19 callbacks (checked by hand).
- Production: as the other page units, off until `SECRET_KEY_BASE` is a deploy secret; the unit needs a
  writable database connection (the read-only `PgUsers` pool is not used for the wallet).

## Rollback (every phase)

1. One route group: `RUST_ANYTHING_UNIT_<NAME>=original` in config/deploy.yml env.clear, then Deploy.
2. Whole release: the existing Rollback workflow (previous image).
3. Rust off: `SEERA_FRONT_DOOR: "off"` in config/deploy.yml env.clear, then Deploy: the container starts Thruster and Puma on port 80 as before, with no Rust process. Or the last pre-Phase-1 image (kept tagged).

The database never needs rolling back: Rust runs no migrations before Phase 10, Rails migrations stay additive, and Rust writes only Rails-readable formats (session cookie, encrypted columns, ledger rows). Rust job queues drain on rollback; Rails job code stays until Phase 10. Before Phase 1 takes traffic, flip its switch to `original` once in production and back. CI replays with every switch set to `original`.
