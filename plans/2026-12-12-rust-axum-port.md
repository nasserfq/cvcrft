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

## Phase 9 status

- Rust answers the admin panel's read pages behind the same HTTP Basic auth (`rust/README.md`,
  Admin): `ADMIN_USERNAME`/`ADMIN_PASSWORD` read at start, SHA-256 compared in constant time, Rails'
  401 for none or wrong ones; credentials Rails might read otherwise go to Rails.
- Users (`RUST_ANYTHING_UNIT_ADMIN_USERS`): `/admin`, `/admin/users` (pages and column orders as
  Administrate and kaminari write them), `/admin/users/:id` with its five association tables. The
  known N+1 is gone in Rust: one grouped count each for résumés and CV generations per page instead
  of two counts per user; the HTML is the same.
- Résumés (`RUST_ANYTHING_UNIT_ADMIN_RESUMES`): `/admin/resumes`, `/admin/resumes/:id` with its seven
  association tables; the list's users in one query.
- Health (`RUST_ANYTHING_UNIT_ADMIN_HEALTH`): `/admin/health` (HTML, not JSON): Postgres, Redis
  `PING`, the AI work SLIs as `ServiceLevels` counts them, Sidekiq's counts over RESP. Anything down
  or slow, a `rediss://` URL, or queue sizes whose order Ruby's unstable sort decides go to Rails.
- Rails keeps: search, `per_page`, a show page's table params, flashes, JSON, `new`, `edit`, every
  write (`regenerate_all_pdfs` included), the other resources, the email load test, `/sidekiq`.
- Recording: `rust/fixtures/seed.rb` adds 22 users (a second page), a titled résumé, CV generations,
  translations and the Health page's analyses; 44 `admin-*` cases in `rust/inputs/admin.jsonl`.
  Replay 297/297, fallback 26.9% (80/297); each admin switch `original`: 297/297 (users 35.4%,
  résumés 29.0%, health 27.6%); every switch `original`: 297/297, 97.3%; Thruster -> Puma: 297/297.
- Production: off until `SECRET_KEY_BASE` is a deploy secret (the pages write the session and CSRF
  tokens), as the other page units; then admins on any browser get Rust's pages.

## Phase 4a status

- Rust answers the imports and AI tools polling endpoints for a signed-in user (`rust/README.md`,
  Imports and AI tools), read-only: `RUST_ANYTHING_UNIT_IMPORTS` (`GET /cv-import/:id/status`,
  `GET /cv-import/:id`, `GET /linkedin-import/:id/status.json`) and `RUST_ANYTHING_UNIT_AI_TOOLS`
  (`GET /cv-analysis/:id/status`, `GET /api/translation_status/:job_id`,
  `GET /cv_generations/:id/status.json`, `/cv_generations/count`, `/cv_generations/stats.json`).
  Formats as each action's `respond_to` picks them; another user's CV import and a missing
  translation get Rails' JSON 404 from Rust, the redirects and PublicExceptions' 404 stay in Rails.
- `translation_status` counts the free translations left as `UserUsageLimits` does; a user with a
  redeemed coupon (CouponRedemptionStore's Redis sets, read with the `redis` crate) stays in Rails.
- Recording: `rust/fixtures/seed_ai.rb` seeds three users and rows in every status;
  70 cases in `rust/inputs/ai.jsonl`. Replay 323/323, fallback 26.6% (86/323, 17 of them the new
  cases Rails keeps); each new switch `original`: 323/323; every switch `original`: 323/323, 97.5%.
- Left in Rails, and why: every POST that starts AI work (`/cv-import`, `/linkedin-import`,
  `/cv-analysis`, both translations, `/cv_generations` and its retry/regenerate/resume_draft):
  they extract PDF text with pdf-reader (no Rust crate is known to give identical text), encrypt
  it with Active Record encryption, throttle through Solid Cache (`rate_limit`), check
  `AiCircuit.busy?`, charge through `Billing::UsageGate` (coupons, credits ledger) and send
  PostHog events; porting them exactly is Phase 4b. The HTML pages (`/cv-analysis`,
  `/linkedin-import`, `/cv_generations` and their show pages), `translation_limit` (billing quote),
  `download_pdf`/`view_pdf`/`preview` (PDF rendering and regeneration) stay too. The background
  jobs (Bedrock/Jev calls) stay in Rails' Sidekiq.

## Phase 6 and 8 status (pages)

- Rust renders the Coach and Seera Apply pages for a signed-in user (`rust/README.md`, Coach and Seera
  Apply): `GET /coach` and `GET /coach/chats/:id` (`RUST_ANYTHING_UNIT_COACH`), `GET /my-jobs` before
  the preferences are ready and `GET /my-jobs/setup` (`RUST_ANYTHING_UNIT_MY_JOBS`), in the app layout
  whose header now prints the coach and jobs links. A user the pack is off for gets Rails' 404 page.
- Chat messages are decrypted in Rust (`rails_session::ArEncryption`, Active Record encryption with
  this app's derived keys); anything it cannot read (plain text from before encryption) goes to Rails.
- Recording: three testers named in `COACH_TESTERS` and `SEERA_APPLY_TESTERS` by `rust/rails-server`
  (`rust/fixtures/seed_coach.rb`); 37 `coach-*` and `my-jobs-*` cases. Replay 290/290 apart from the
  shared Solid Cache's user count on `home-*` (re-record); fallback 27.9% (81/290); the two switches
  `original`: 36.6%; every switch `original`: 290/290, 97.2%.
- Left in Rails: every write (rate limits and `AiCircuit.busy?` read and write Solid Cache and Redis,
  not ported), the ready dashboard (tracker, matches), the documents, and `/cable` with
  `Coach::TurnJob`'s stream (the front door tunnels the WebSocket).
- Production: as 3b, off until `SECRET_KEY_BASE` is a deploy secret; Billing testers stay with Rails.

## Combined status (Phases 7, 9, 4a, 6 and 8 together)

- One branch carries all units; `Visit::read_as` takes one `Accepts` (`Html`, `Json`, `Form`), so
  the page, JSON and form readers share one path. The admin seed's 22 users moved to ids
  `3_000_000_611..632` (they collided with `seed_ai.rb`'s testers).
- Recording: 453 cases (`public`, `resumes`, `auth`, `admin`, `ai`, `coach`). Replay 453/453,
  fallback 28.0% (127/453); each switch `original`: 453/453 (admin health 28.5%, admin résumés
  29.4%, admin users 33.6%, AI tools 34.4%, Coach 31.1%, home 32.9%, imports 33.3%, login 33.1%,
  logout 30.0%, Seera Apply 30.5%, pages 32.0%, résumés 36.6%, résumé edit 31.1%, robots 29.4%,
  SEO 37.1%, sitemap 32.7%, trailing slash 31.1%); every switch `original`: 453/453, 98.2% (the rest
  Thruster cache hits); Thruster -> Puma: 453/453. `home-*` cases still flake when another
  checkout's seed clears the shared `cvcraft_production_cache` mid-run; replay again.

## Phase 7b status

- Rust answers the email code's POSTs for a visitor who is not signed in (`rust/README.md`, Email
  code): `POST /auth/send_otp` (`RUST_ANYTHING_UNIT_SEND_OTP`) and `POST /auth/verify_otp`
  (`RUST_ANYTHING_UNIT_VERIFY_OTP`), with Rails' effects: the three `rate_limit` counters as Solid
  Cache rows (cache coder 7.1, `key_hash`, locked upsert, a live entry keeps its expiry), `generate_for`'s
  transaction, `SendOtpEmailJob` as ActiveJob-on-Sidekiq JSON in Redis (Rails' worker sends the
  mail), `verify!` (attempt reserved first, constant-time compare, conditional consume, burned
  after 5), `find_or_create_by!` (BCrypt cost 12) and the PDPL consent columns, Devise's sign-in on
  the session (new session id, Warden user, CSRF token kept as Rails keeps it). Codes are never
  logged.
- Stay in Rails: verify with analytics consent (PostHog), a failed forgery check, signed-in
  visitors, a flash in the session, non-ASCII emails, other fields, an incoming Sentry trace, and
  both routes whenever `SENTRY_DSN` is set. Production sets it, so the units log `off` there and
  Rails keeps answering until Rust can carry the request's Sentry transaction into the job.
  OmniAuth (Google, Apple, LinkedIn) stays in Rails: its state, nonce and token exchange are not
  ported.
- Recording: 52 `send-otp-*` and `verify-otp-*` cases (`seed.rb --auth-inputs`) with
  `fixtures/otp_state.rb` as `--db-reset`/`--db-dump`, so replay compares Rust's writes (codes,
  users, consent, rate-limit rows, queued jobs) with Rails'. After merging Phase 9: replay 505/505,
  fallback 27.7% (140/505); both OTP switches `original` 502/505 and every switch `original`
  503/505, the misses Rails to Rails: `admin-users-order-only` and `admin-users-per-page` order
  seed.rb's users, which share a `created_at`, in heap order, and a Rails-answered case updates one
  of them mid-replay; `home-session-signed-in` is the fragment-cache flake. `fixtures/otp-cross-check` (run by `fixtures/cross-check`): Rails'
  worker mails a code Rust queued and Rails signs in with it; Rust signs in with a code Rails sent
  and Rails reads the session as signed in; one send limit and one attempt count between them.
- Checkouts recording side by side: `CACHE_DATABASE_NAME` (config/database.yml, default
  `cvcraft_production_cache`) gives a checkout its own Solid Cache, since another checkout's
  `seed.rb` clears the shared one mid-run. PostHog batches leave Rails 5 s after an event, in
  whatever case runs then: the `posthog-flush` normalizer drops their effect line.

## Rollback (every phase)

1. One route group: `RUST_ANYTHING_UNIT_<NAME>=original` in config/deploy.yml env.clear, then Deploy.
2. Whole release: the existing Rollback workflow (previous image).
3. Rust off: `SEERA_FRONT_DOOR: "off"` in config/deploy.yml env.clear, then Deploy: the container starts Thruster and Puma on port 80 as before, with no Rust process. Or the last pre-Phase-1 image (kept tagged).

The database never needs rolling back: Rust runs no migrations before Phase 10, Rails migrations stay additive, and Rust writes only Rails-readable formats (session cookie, encrypted columns, ledger rows). Rust job queues drain on rollback; Rails job code stays until Phase 10. Before Phase 1 takes traffic, flip its switch to `original` once in production and back. CI replays with every switch set to `original`.
