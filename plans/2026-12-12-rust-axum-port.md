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

## Phase 3c status

- Rust answers the résumé page, `GET /resumes/:id` (`RUST_ANYTHING_UNIT_RESUME_SHOW`,
  `rust/README.md`, Résumé page): show.html.erb in the app layout, and its JSON
  (`/resumes/:id.json` or `Accept: application/json`: `as_json(only:, methods: [:pdf_url])`), for the
  same signed-in users as 3b. The page's Ruby (dates through ResumesHelper, skills grouped by
  category, the location, the LinkedIn edit link, the ATS template list read from the presets) is
  ported; a date only `Date.parse` reads, odd skill names, `?format=` or another user's résumé in
  JSON stay with Rails.
- Recording: 33 `resume-show-*` cases, two new seeded résumés (odd dates and grouped skills; a
  `Date.parse` date) and LinkedIn imports. Replay 286/286, fallback 29.0% (83/286);
  `RUST_ANYTHING_UNIT_RESUME_SHOW=original`: 286/286, 35.7%; every switch `original`: 286/286,
  97.2% (the rest Thruster cache hits).
- Left in Rails: `/resumes`, `/resumes/new`, `generate_pdf`, every write.

## Phase 3d status

- Rust answers the builder's draft endpoints and résumé deletion (`RUST_ANYTHING_UNIT_RESUME_DRAFTS`,
  `RUST_ANYTHING_UNIT_RESUME_WRITES`, `rust/README.md`, Résumé writes): `save_draft` (lock, 409 when
  stale, validations ported, `draft_data` and `updated_at` written as Active Record writes them),
  `resume_draft` (redirect with the flash, or JSON), `destroy` (sections deleted, imports let go of,
  in one transaction). `units/writes.rs` reads a write as Rails does: Rack's nested form keys and
  `_method`, a JSON body, `verified_request?`, and ResumesController's CSRF skip for every JSON
  request (its `only:` + `if:` skip is an OR).
- Left in Rails: a résumé with AI translations or generated CVs, the analytics consent cookie,
  another user's résumé in JSON, `save_draft` for `new`, a résumé the validations refuse, and
  every CSRF failure.
- Recording: `--db-reset` seeds before each run, `--db-dump` checks the rows after every request,
  cases run sorted by name (`write-NN-*` last); four seeded résumés for the deletes; the server-side
  PostHog client is off while recording (its retried exception reports landed in random cases).
  38 `write-*` cases. Replay 324/324, fallback 30.6% (99/324); both switches `original`: 324/324,
  36.7% (Rust serves 20 write cases); every switch `original`: 324/324, 97.5%.
  `fixtures/cross-check`: Rails reads a Rust redirect's flash and shows it (58 checks).
- Left in Rails: `/resumes`, `/resumes/new`, `generate_pdf` (a Prawn PDF cannot be matched byte
  for byte), `update`, `create`, the section items' writes.

## Phase 3e status

- Rust answers the résumé page's item forms (`RUST_ANYTHING_UNIT_RESUME_ITEMS`, `rust/README.md`,
  Résumé items): WorkExperiencesController `update`/`destroy`, SkillsController
  `create`/`update`/`destroy`, as forms (`_method`) or bare requests. Validations ported, partial
  updates (changed columns and `updated_at` only; `skill_names` rewritten when its stored text is
  not the JSON coder's), 404 page for another user's résumé or item. `units/writes.rs`: the query
  string now wins over the body key by key, and `_method` is read from a form body only, as Rack does.
- Left in Rails: a JSON body, a missing or empty item hash (400), `ats_keywords`, odd
  `skill_names`, JSON for a missing item, every CSRF failure.
- Recording: one seeded résumé with items, `CLUSTER` on the résumé tables after each seed (section
  reads have no ORDER BY, so row order must not drift between runs), 24 new `write-*` cases.
  Replay 348/348, fallback 31.0% (108/348); `RUST_ANYTHING_UNIT_RESUME_ITEMS=original`: 348/348,
  35.9% (Rust serves 17 item cases); every switch `original`: 348/348, 97.7%.
  `fixtures/flash-check.rb`: 62 write cases, the same status and flash from Rails and Rust.

## Phase 3f status

- Rust answers the résumé list in JSON and `/resumes/new` (`RUST_ANYTHING_UNIT_RESUME_INDEX`,
  `rust/README.md`, Résumé list and new) for a user with none or one draft (so
  `ResumeDraftDeduplicator` has nothing to delete): the index JSON, the empty starter draft's
  redirect, or a new draft (committed only after its page renders) and new.html.erb, as the edit
  page renders it. `empty_starter_draft?` and `current_draft_step` ported; drafts Ruby would read
  differently go to Rails.
- Left in Rails: the HTML index, two drafts or more, HEAD on `new`, a flash, the flag testers.
- Recording: 13 new `write-*` cases. Replay 361/361, fallback 31.3% (113/361);
  `RUST_ANYTHING_UNIT_RESUME_INDEX=original`: 361/361, 33.2%; every switch `original`: 361/361,
  97.8%. `fixtures/flash-check.rb`: 75 write cases, the same status and flash. After merging
  Phase 7 (login, logout): 410/410, 32.2% (132/410); `RESUME_INDEX=original` 33.9%; every switch
  `original` 98.0%; cross-check 68 checks.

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

## Phase 3g status

- Rust answers `update` (`PATCH`/`PUT /resumes/:id`, JSON `finish_resume` and the HTML form) and
  `create` (`POST /resumes`) with nested section attributes (`RUST_ANYTHING_UNIT_RESUME_UPDATE`,
  `rust/README.md`, Résumé update and create): `resume_params` permitted and cast as Active Record
  does, every model validation ported, rows replaced (finish) or added, in one transaction, and
  `as_json` in the attribute order Active Record keeps for a found record.
- Left in Rails: what the models refuse (422 / the form), PostHog consent on finish of a draft and
  create, non-ASCII `responsibilities` (Ruby's `inspect`), odd types, a wrapped JSON body, another
  user's résumé, every CSRF failure. Also left: `optimize_ats` (an AI call), `generate_pdf` (a Prawn
  PDF cannot be matched byte for byte), and the HTML `/resumes` page.
- Recording: two seeded résumés, 23 new `write-*` cases. Replay 433/433, fallback 34.4%
  (149/433); `RUST_ANYTHING_UNIT_RESUME_UPDATE=original`: 433/433, 35.8% (Rust serves 6 cases);
  every switch `original`: 433/433, 98.2%. `fixtures/flash-check.rb`: 98 write cases, the same
  status and flash.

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
  database reset before each server start (`fixtures/db-reset.sh`, every seed) and the testers' users, ledger and
  purchases dumped after every case (`fixtures/db-dump.sql`), so replay compares wallet writes row for row;
  replay 344/344, fallback 32.6% (112/344, the 19 callbacks included: Rails answers them);
  `RUST_ANYTHING_UNIT_CREDITS=original`: 36.0%; `RUST_ANYTHING_UNIT_MOYASAR_SHADOW=original`: 344/344;
  every switch `original`: 97.7%. The shadow logged `ok` for all 19 callbacks (checked by hand).
- Production: as the other page units, off until `SECRET_KEY_BASE` is a deploy secret; the unit needs a
  writable database connection (the read-only `PgUsers` pool is not used for the wallet).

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
  Rails keeps answering until Rust can carry the request's Sentry transaction into the job
  (lifted: see Sentry status).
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
- Combined with Phases 3c-3g (résumé page and writes) and 5 (billing): one `--db-reset`
  (`fixtures/db-reset.sh`: every seed, then `otp_state.rb reset`) and one `--db-dump`
  (`fixtures/db-dump.sh`: `db-dump.sql`, then `otp_state.rb dump`); `Visit` keeps one `set_flash`,
  `redirect` and `respond_json_status`. Replay 678/678, fallback 33.5% (227/678); both OTP switches
  `original` 678/678, 39.2%; every switch `original` 678/678, 98.8% (670/678, the rest Thruster
  cache hits); Thruster -> Puma 678/678; `fixtures/cross-check` 68 checks and the OTP cross-check
  pass. `otp_state.rb` reads the cached rate-limit count by hand instead of `Marshal.load`
  (Brakeman). Billing's `POST /credits/purchase` and coupons stay in Rails; when ported they use
  `effects/solid_cache.rs`.

## Phase 4b status

- Rust answers the POSTs that start AI work, for a signed-in user billing is off for with no
  redeemed coupon (`rust/README.md`, AI requests; `rust/app/src/units/ai_writes/`): the two
  translation requests (`RUST_ANYTHING_UNIT_AI_TRANSLATE`) and job-based CV generation `create`
  (JSON), `retry` and `cancel` (`RUST_ANYTHING_UNIT_AI_GENERATE`). Each does what Rails does before
  its worker takes over: `rate_limit_per_user` in Solid Cache, `AiCircuit.busy?` (the breaker row,
  an expired one deleted as `Rails.cache.read` deletes it, and `LLEN` against `AI_QUEUE_LIMIT`),
  `UserUsageLimits#consume!` under the user row lock, the row (`ai_translations` jsonb metadata;
  `cv_generations` metadata as the `json` column stores it, `encode_without_escape`), and the native
  Sidekiq push (`AiTranslationJob`, `CvGeneratorJob`) that Rails' worker runs against Bedrock.
  `docs/state-machines.md` notes each transition Rust makes. None of these columns is encrypted; the
  one encrypted column on these paths, `cv_analyses.extracted_text`, belongs to an upload.
- Stay in Rails: the LinkedIn upload and the uploads Rust cannot read exactly (CV import and CV
  analysis: see the last bullet; `pdf-extract` 0.12.1 does not give `pdf-reader`'s text, so the gem
  is ported), `regenerate` (the AI call runs
  in the request), `resume_draft`, HTML `create`, a charged `cancel` (refund through the ledger),
  billing testers and coupon users, analytics consent, an incoming Sentry trace, other users' rows.
- With `SENTRY_DSN` set, as production sets it, the units stay in Rust: the jobs carry the trace
  headers Rails' traced request gives them (`effects::sentry`, from the email code's Sentry port),
  checked by the second pass of `fixtures/ai-writes-cross-check` (E: Rust's and Rails' headers
  equal sentry-ruby's for translations sampled and sampled out and for a generation; Rails' worker
  continues Rust's trace; no request transaction for Rust's traces).
- Recording: 55 `ai-write-*` cases (`fixtures/ai_writes.rb --inputs`) with `ai_writes.rb reset`/`dump`
  in `db-reset.sh`/`db-dump.sh` (counters, rows, rate-limit entries, jobs with random ids as checks;
  `cv_generations_id_seq` reset so created ids match). `db-reset.sh` now warms the landing after the
  resets, so the user count Rails caches is the one the front door counts (the email code's users
  from a previous run were in it). Replay 733/733, fallback 32.9% (241/733); both AI switches
  `original` 733/733, 38.5%; every switch `original` R3. `fixtures/ai-writes-cross-check`: Rails
  reads and completes a translation Rust queued (stubbed AI), Rails and Rust share one counter and
  one rate limit, Rust refuses on Rails' open breaker or a full queue, Rails reads a generation Rust
  created (row, `json` text, counter, job that finds it), Rust's retry pushes Rails' `OPTION_KEYS`
  slice and its cancel is final for Rails.
- Regenerate (`RUST_ANYTHING_UNIT_AI_GENERATE`): Rust answers where no AI runs (not completed, no
  résumé, a live `regenerating_at` claim, and no free use left: claimed and released under the row
  lock as Rails does); a free use left runs `CvGeneratorJob` inline in Rails, decided before the
  first write. A free use that comes back between Rust's read and its claim (a completed generation
  deleted in between) sends the request to Rails after Rust counted the rate limit once.
- LinkedIn import writes (`RUST_ANYTHING_UNIT_LINKEDIN_WRITES`, `rust/app/src/units/linkedin_writes.rs`):
  the editor's autosave (`update`, strong-parameter `permit` ported for JSON, a write only when
  the `jsonb` differs), `save_to_cv` once the résumé exists, `destroy`. `units::writes` now reads
  an empty JSON body as no parameters, as Rails does (the editor's save posts none).
  `ai-writes-cross-check` F: Rails reads what Rust wrote and its own `parsed_data_params` gives the
  same hash.
- CV uploads (`RUST_ANYTHING_UNIT_CV_IMPORT`, `RUST_ANYTHING_UNIT_CV_ANALYSIS`; rust/README.md,
  CV uploads): `POST /cv-import` and `POST /cv-analysis(.json)` with the PDF read by
  `rust/app/src/pdf_reader/` (the `pdf-reader` 2.16 text path, ported; identical to the gem on all
  fixture PDFs and on 2595 damaged/edited copies, anything else goes to Rails), `units/multipart.rs`
  (a strict subset, checked against Rack), `extracted_text` encrypted as `encrypts` does with the
  keys derived from `SECRET_KEY_BASE` (off when the credentials hold keys of their own), the
  `document_ai` free use, and `CvImportJob`/`CvAnalysisJob` pushed. Both ways: the Rust tests
  decrypt Rails' messages, `ai-writes-cross-check` G has Rails decrypt Rust's and compare with its
  own services. 27 `up-write-*` cases (`fixtures/upload_writes.rb`, 16 answered by Rust); replay
  841/841, fallback 32.2% (271/841); both upload switches `original` 841/841, 34.1% (287/841);
  every switch `original` 841/841, 833 to Rails (the rest Thruster cache hits). `cross-check`
  (both passes, G included), `multipart-cross-check` (3000 bodies, 0 different) and
  `pdf-text-cross-check` (720 PDFs, 903 reads as the gem, 537 left to Rails, 0 different) ok.
  `ai_writes_cross_check.rb` now starts the AI tables' sequences past every row: `seed.rb`
  restarts them below the legacy translations a replay's last `db-reset.sh` leaves.

## Sentry status (email code with `SENTRY_DSN`)

- The email code units run with `SENTRY_DSN` set (`rust/README.md`, Email code with Sentry):
  `effects/sentry.rs` gives the job the `trace_propagation_headers` sentry-sidekiq 7.1 gives it in
  Rails, from sentry-ruby 7.1's source: tracing on (valid DSN, environment `production`), a new
  trace with the controller span's id and the sampler's decision in `sentry-trace`, and the
  transaction's head baggage (`sample_rate`, `sample_rand`, `sampled`, environment, release,
  `public_key`, `org_id`); tracing off, the propagation context's headers as before, plus the DSN's
  key. The sampler: `oha/` agents `0.0`, else `SENTRY_TRACES_SAMPLE_RATE` (default `1.0`).
- Off (`off:` in the log) when Rust would read the setup otherwise than Sentry: `SENTRY_SPOTLIGHT`,
  a DSN or sample rate outside the shapes Rust reads, tracing on with no `SENTRY_RELEASE` or
  `KAMAL_VERSION` (Sentry would detect a release from git or files; production sets
  `KAMAL_VERSION`). Falls back per request: an incoming `sentry-trace` or `baggage` (as before),
  and with tracing on two `User-Agent` headers or a non-ASCII one.
- Not reproduced: Rust sends no request transaction to Sentry (no Rust unit does), so the worker's
  `queue.process` transaction has a parent span Sentry never got. Rails' worker reads the job the
  same either way.
- Checked: `cargo test` (header vectors from sentry-ruby 7.1 itself: rates 1.0, 0.5, 0.0, 2.0,
  around `sample_rand`, 0.0001; DSN, rate and release parsing); `fixtures/otp-cross-check` now
  runs a second pass with a dummy DSN on a local sink (`fixtures/sentry_sink.rb`, through
  `RUST_RECORD_SENTRY_DSN` in `rails-server`): Rust's and Rails' headers for the same request equal
  sentry-ruby's for their trace ids, sampled and sampled out; Rails' worker through
  sentry-sidekiq's server middleware continues Rust's trace, mails the code and reports its
  transaction; Rails' job names its controller span; no request transaction for Rust's trace (the
  check fails with `RUST_ANYTHING_UNIT_SEND_OTP=original`). A replay recording with a DSN is not
  feasible: one recording, replayed under one configuration, and a DSN puts random trace ids in
  every page and Sentry envelopes in random cases' effects; the cross-check is how CI covers it.
- Replay (recorded without a DSN, as before): 677/678, fallback 33.5% (227/678); both OTP
  switches `original` 677/678, 39.2%; every switch `original` 677/678, 98.8% (670/678). The miss
  is the same in all three, a recording flake: `login-email-array`'s two recording runs drew CSRF
  tokens that both began with `_` (the form's `id=` attribute keeps the normalizer off it), so
  the recording wants a token starting with `_`. `fixtures/otp-cross-check`, both passes, ok.

## Phase 5c status

- Rust answers the three writes that buy credits (`rust/README.md`, Buying; `units/buy/`), each with
  Rails' effects: `POST /profile/redeem_coupon` (`RUST_ANYTHING_UNIT_REDEEM_COUPON`: the coupon rate
  limit in Solid Cache through `effects/solid_cache.rs`, `redirect_back` past it, config/coupons.yml
  with `emails:` digests, `unlimited`/`unlimited_coach` through the same Redis redemption set,
  the bonus through `Ledger`), `POST /credits/purchase` (`RUST_ANYTHING_UNIT_CREDITS_PURCHASE`: the
  rate limit, the pending purchase, Moyasar's invoice, `failed` on errors, the checkout redirect)
  and `GET /credits/complete` (`RUST_ANYTHING_UNIT_CREDITS_COMPLETE`: `settle!` with the invoice
  fetch, the `purchase:<id>` grant under the row lock, paid or failed, the flash).
  `docs/state-machines.md` says so.
- Production: the coupon unit can run (no outbound call). Purchase and complete stay off (Rails
  answers) unless `MOYASAR_API_URL` is plain `http://` and `SENTRY_DSN` unset: Rust has no TLS
  client for Moyasar and cannot send Rails' Sentry transaction headers. Production sets neither,
  so Rails keeps both until those are ported.
- Stay in Rails: JSON and XHR, a failed token, a flash, `analytics_consent=granted` (PostHog),
  `code[]`, referers Rust does not parse, a locale cookie that is not the user's, `purchase_id`
  that is not plain digits, `POST /api/redeem_coupon`, the Moyasar callback (shadow). Not exact,
  so Rust answers 500 and logs `DIFF` where Rails would store Ruby's `inspect`: an invoice `id` or
  `url` Moyasar sends as a float, list or object.
- Rails change: `CouponRegistry.path` reads `COUPONS_FILE` (unset in production) for the
  recording's `rust/fixtures/coupons.yml`.
- Recording: 24 `coupon-*`, 14 `credits-purchase-*`, 21 `credits-settle-*` cases in
  `inputs/billing.jsonl`, `fixtures/buy_state.rb` in `db-reset.sh`/`db-dump.sh` (redemption
  sets, rate-limit rows). Replay 737/737, fallback 32.6% (240/737); the three switches `original`
  737/737, 38.8%; every switch `original` 737/737, 98.9%. Cross-reads: Rails completes a purchase
  Rust created and the other way (one switch `original` at a time, 101/101 on the billing cases);
  Rust sees a Rails redemption as used (`coupon-23`) and Rails a Rust one (`coupon-24`).

## Combined status (email code with Sentry + buying)

- One branch with both on top of the résumé writes (8a2628a): `db-reset.sh` runs `otp_state.rb
  reset`, then `buy_state.rb reset`, then warms the landing (its cached user count after the OTP
  reset); `db-dump.sh` prints both states. The two status sections above stand as written.
- The Moyasar client keeps its `SENTRY_DSN` guard, now its own (`Sentry::has_dsn`): with a DSN,
  Rails reports these actions' exceptions and `Rails.logger.error` lines to Sentry and Net::HTTP's
  `sentry-trace` names an `http.client` span; Rust sends Sentry nothing, so a failed checkout would
  go unreported. With no DSN it takes the headers through `Sentry::request`. New: purchase and
  complete leave a request with an incoming `sentry-trace` or `baggage` to Rails, which continues
  that trace to Moyasar even with no DSN (as the email code units already did).
- Replay 737/737, fallback 32.6% (240/737); the five OTP and buying switches `original` 737/737,
  44.1% (325/737); every switch `original` 737/737, 98.9% (729/737, the rest Thruster cache
  hits). `fixtures/cross-check` 68 checks, the OTP cross-check and its Sentry pass ok; `cargo
  test` 229; billing, coupon and OTP Rails tests 98 + 151 runs, no failures; packwerk, rubocop,
  brakeman clean.

## Phase 3h status (CV PDFs)

- Rust draws the builder's PDF (`GET /resumes/:id/generate_pdf`, `RUST_ANYTHING_UNIT_RESUME_PDF`) in
  all eleven ATS styles as Prawn does (`rust/app/src/cv_pdf/`: Prawn's text layout and the
  templates ported, Liberation Sans embedded as a subset as `PdfFonts` embeds it), with the `pdf`
  rate limit in Solid Cache and the plain-text 429. It sends AI generations' stored PDFs
  (`download_pdf`, `view_pdf`, `preview`, `preview_resume`, `RUST_ANYTHING_UNIT_CV_GENERATION_PDF`).
  Nothing on these routes is charged; `docs/state-machines.md` says so (`rust/README.md`, CV PDFs).
- Behaviourally equivalent, not byte-equal: a PDF Rust draws has other bytes (so `ETag`,
  `Content-Length`); pages, text runs, positions, font and colours are Prawn's.
  `fixtures/pdf-render-cross-check`: 143 résumé × style cases, 104 drawn by Rust, 39 left to Rails,
  0 different (dx/dy 0.0000, pixels 0.00000). `fixtures/pdf-http-cross-check`: 61 drawn requests,
  status, headers, cookies and session the same, PDFs the same by those measures.
- Stay in Rails: HEAD, a draft preview (writes), stale stored PDFs (`refresh_if_stale` writes),
  non-ASCII filenames, text `PdfText.sanitize` changes (Arabic and anything outside Windows-1252),
  `Date.parse`-only dates, sort ties, odd `skill_names`, metadata or Base64.
- Recording: `fixtures/seed_pdf.rb` in `bin/rust-record` and `db-reset.sh`; 44 cases in
  `inputs/resume_pdf.jsonl`, only answers that are byte-equal from both (the replay compares binary bodies
  byte for byte); the drawn ones are the HTTP cross-check's.

## Worker status (jobs in Rust)

- `seera worker` (rust/app/src/worker/, rust/README.md Worker): a Sidekiq-compatible worker beside
  Rails' Sidekiq. Handoff by queue: a class Rust owns (`SEERA_RUST_WORKER=on`, default off, and its
  `RUST_ANYTHING_JOB_<CLASS>` not `original`) is pushed to `rust_<queue>` by Rails' client
  middleware (`lib/rust_job_routing.rb`) and by the front door; Rails' Sidekiq never reads those
  queues; what the worker cannot run goes back to the Rails queue untouched.
- Ported: `SendOtpEmailJob` (SES `SendEmail` with SigV4, the email byte for byte Rails') and
  `DataRetentionJob`. Equivalence (owner decision 2026-12-13): the same SES form body byte for
  byte, the same rows, the same retry/dead entries; what differs is listed in the README (no
  heartbeat, no Sentry event, no backtrace).
- Docker: `bin/docker-entrypoint` runs it beside `bundle exec sidekiq` only with
  `SEERA_RUST_WORKER=on`. config/deploy.yml untouched: off in production until that is set.
- Not yet: StaleWorkSweeperJob (refunds, Seera Apply charges), the AI jobs (Bedrock, Jev),
  Coach::TurnJob and its Action Cable stream.
- Checks: `fixtures/worker-cross-check` 21 checks ok (in `fixtures/cross-check`, all of which pass);
  `cargo test` 283; `test/lib/rust_job_routing_test.rb` 7 runs, test/jobs + lib + services 577 runs,
  no failures; rubocop, packwerk, brakeman clean. Replay (worker off, as recorded) 905/908,
  fallback 31.5% (286/908): the 3 failures are `home-accept-html`, `home-en`,
  `home-session-signed-in` (`Link` preload header, the head-fragment cache flake), the same 3 a
  parallel checkout of main gets; every switch `original` 908/908, 99.1% (900/908).

## Phase 5d status (buying over HTTPS)

- `units/buy/moyasar.rs` speaks HTTPS: reqwest with rustls and ring (no OpenSSL, no aws-lc), the
  system CA store read as OpenSSL reads it (`SSL_CERT_FILE`, `SSL_CERT_DIR`, the bundle) through
  `rustls-native-certs`, host name verified, no ALPN, no resumption, `Host` without the scheme's
  port, Net::HTTP's 5 s connect (handshake included) and 15 s read. `MOYASAR_API_URL` unset now
  means Moyasar itself, as in Rails; `http://` stays for the recording. New `off:`: `http_proxy` or
  `HTTP_PROXY` set (Net::HTTP would use it); CI's docker boot sets neither.
- Kept: the `SENTRY_DSN` guard. Captured from Rails with the Sentry sink, a refused connection's
  error event carries 106 Ruby frames with source context, the cause chain, 37 breadcrumbs (29 SQL),
  246 modules: Rust could match class, message, tags, user and request, not the backtrace that
  Sentry groups by, so its events would be other, poorer issues. Production sets a DSN, so Rails
  still answers purchase and complete there; this removes the TLS blocker only.
- Checked: `cargo test` (a TLS Moyasar with a CA made in the test: the request bytes, an untrusted
  peer refused; the base and proxy rules), `fixtures/moyasar-tls-cross-check` (HTTPS sink, CA
  trusted through `SSL_CERT_FILE` only; Rust and Rails send Moyasar the same three requests, answer
  the same and write the same purchase and ledger rows), replay and the switch runs below.

## Phase 5e status (buying with Sentry)

- The `SENTRY_DSN` guard is gone: `POST /credits/purchase` and `GET /credits/complete` run in Rust with
  a DSN (production). `effects/sentry_report.rs` sends what sentry-rails sends for the same failures,
  through the DSN's envelope endpoint, in the background: the `[billing]` error lines as log items, and
  for each exception the action does not rescue (Rails' 500) an error event with the exception chain
  as Ruby names it (`detailed_message`, error_highlight's snippet), mechanism `rails` unhandled, the
  transaction, the request filtered as `send_default_pii: false` filters it, the `request_id` tag,
  release, environment and the trace. The Moyasar calls carry an `http.client` span's headers.
- Differs by design (rust/README.md, Buying with Sentry): no Ruby backtrace, breadcrumbs or modules,
  so Sentry groups Rust's events as issues of their own; no transaction or per-request log from Rust.
- Net::HTTP's one retry of a GET after an EOF, reset or read timeout is reproduced (Rails reads the
  invoice twice after a dropped connection, so does Rust).
- Checked: `cargo test`, `fixtures/moyasar-sentry-cross-check` (seven requests, each side's events and
  logs compared field by field at a local Sentry sink: ok, 5 Sentry items each),
  `fixtures/moyasar-tls-cross-check` (ok).

## Phase 7c status (Google sign-in)

- `RUST_ANYTHING_UNIT_GOOGLE_SIGN_IN` (`units/google.rs`): OmniAuth's request phase
  (`POST /users/auth/google_oauth2`: forgery check, the session keys, the authorize redirect) and the
  callback (`GET /users/auth/google_oauth2/callback`: state, code grant, `tokeninfo`, ID token claims,
  `userinfo`, SocialSignIn, Devise's sign-in, the flash and redirects, `fail!` with its error log).
  On only when Rails has Google on (`GOOGLE_CLIENT_ID` and `GOOGLE_CLIENT_SECRET`). Everything Rails
  decides before calling Google (a bad state, Google's `error`, analytics consent, odd sessions or
  queries) stays with Rails; once the code is sent Rust answers.
- Apple and LinkedIn stay in Rails: Apple's `form_post` bounce, ES256 client secret and nonce, and
  LinkedIn's OpenID strategy do not follow Google's pattern.
- `GOOGLE_OAUTH_URL` (packs/accounts/lib/social_auth.rb, set only by `rust/rails-server` from
  `RUST_RECORD_GOOGLE_URL`) points OmniAuth and Rust at a local fake Google; production leaves it unset.
- Differs by design (rust/README.md, Google sign-in): a 3xx from Google, a token answer without
  `access_token` or with a negative `expires_in` fail instead of being followed or refreshed; some
  exception messages are approximate; a proxy for Google's scheme keeps the unit off.
- Checked: `cargo test`, `fixtures/google-cross-check` (16 sign-ins per side against `fake_google.rb`:
  answers, headers, bodies, sessions, users and identities, and all 35 requests Google read are the
  same).

## Worker status (AI jobs in Rust)

- `AiCircuit.queue_size` and the front door's backpressure read count `rust_<queue>` with
  `<queue>`, first, so a job that moves to the Rust worker stays under `AI_QUEUE_LIMIT`.
- `StaleWorkSweeperJob` (`worker/sweeper.rs`): all six models' `fail_stale!`, the same locks,
  conditional updates and `UsageGate.refund!`; a sent application waiting for its charge
  (`UsageGate.allow!`) sends the job back to Rails untouched. Switch
  `RUST_ANYTHING_JOB_STALE_WORK_SWEEPER_JOB`, off with `SEERA_RUST_WORKER` (default off).
- `CvImportJob`, `LinkedinImportJob` (`worker/imports.rs`) on Bedrock (`worker/bedrock.rs`: the
  Converse body and SigV4 RubyLLM makes, its error classes and retries, `AiCircuit` on the same
  Solid Cache rows, the Jev check and the strong-model retry), plain Sidekiq payloads,
  `sidekiq_retry_in` and `sidekiq_retries_exhausted`. Prompts read at start from the Ruby job files
  under `SEERA_ROOT` (the front-door image stage has no packs/). What differs (a JSON parse error's
  wording, no backtrace, no Sentry) is in the README.
- `AiTranslationJob` (`worker/translation.rs`): summary and job-description translations, the
  résumé summary write, retryable/final failures with the same `error_code`, refunds, dirty-record
  failure saves; no `translation_id`, work experiences and invalid résumés go back to Rails.
- `CvAnalysisJob` (`worker/analysis.rs`): both parts streamed over ConverseStream (event stream
  frames decoded in `bedrock.rs`), the progress tracker, Jev and the strong model, retries.
- Checks: rust/fixtures/worker-cross-check 117/117 (A-G), cargo fmt/clippy/test, rubocop.
- Every switch off by default (`SEERA_RUST_WORKER`); config/deploy.yml untouched.
- Not yet: `CvGeneratorJob`/`CvGenerator::*` and `CvBuilderPdfJob` (both render the PDF; the Rust
  renderer, PR #159, is not on main), `Coach::TurnJob` (left in Rails on purpose). The front-door
  replay was not re-run for these commits: `bin/rust-record` did not finish in 50 minutes on the
  shared machine (no HTTP unit changed; the only front-door change is the backpressure `LLEN`).

## Worker status (CV generation and builder PDF jobs in Rust)

- `CvGeneratorJob` and `CvGenerator::*` (`worker/generation.rs`): the generation by
  `cv_generation_id`, the snapshot, the prompts (system prompt read at start, user prompt checked
  against `test/fixtures/files/cv_generator/`), Bedrock with the Jev check and one strong-model
  retry, the json gem's parse (comments, nesting), `EnglishSummary`, the PDF through `crate::cv_pdf`
  (PR #159), `record!` under the row lock, the conditional completion, the immediate fail and
  refund for `ArgumentError`/`RecordNotFound` (`:kill`, new in `worker/mod.rs`), the noted error and
  retries otherwise, `sidekiq_retries_exhausted`. docs/state-machines.md updated.
- `CvBuilderPdfJob` (`worker/builder_pdf.rs`): nothing enqueues it today (Rails calls it inline);
  a pushed one writes the English summary back and the PDF to `tmp/pdfs/generated` as Rails does.
- Each Ruby file the two follow is pinned by SHA-256: a change keeps the job in Rails and fails
  `cargo test` until the port is checked. Switches `RUST_ANYTHING_JOB_CV_GENERATOR_JOB`,
  `RUST_ANYTHING_JOB_CV_BUILDER_PDF_JOB`, both under `SEERA_RUST_WORKER` (default off).
- Checks: rust/fixtures/worker-cross-check 156/156 (A-I; H and I new, 38 checks), cargo
  fmt/clippy/test, rubocop, packwerk, test/lib/rust_job_routing_test.rb.
- Differs by design: PDF bytes (so `pdf_data`, `pdf_size`), `error_backtrace` `[]`, as in the
  README. Not ported: `Coach::TurnJob` (Action Cable), Seera Apply jobs.

## Worker status (coach turn in Rust)

- `Coach::TurnJob` (`worker/coach.rs`): the extraction for an import, the agent's tool loop over
  ConverseStream (`bedrock.rs` now reads tool calls from the stream), the five tools, Jev or the
  fast model as judge, the 0.15 s chunk flushes, the reply or the refund, every broadcast written
  to Solid Cable (`effects/solid_cable.rs`) for Rails' Action Cable to deliver. Switch
  `RUST_ANYTHING_JOB_COACH_TURN_JOB` under `SEERA_RUST_WORKER` (default off). docs/state-machines.md
  updated.
- `CABLE_DATABASE_NAME` (default `cvcraft_production_cable`) in config/database.yml and the front
  door, so a checkout's cross-checks use their own cable database.
- Checks: rust/fixtures/coach-turn-cross-check 51/51 (A-G, Rails' `perform_now` against the Rust
  worker on twin chats, fake Bedrock and Jev), cargo fmt/clippy/test, rubocop, packwerk,
  test/lib/rust_job_routing_test.rb.
- Differs by design (README, Worker): chunk timing, a tool JSON parse error's wording, float
  spelling and key order in broadcasts, no Sentry.

## Action Cable status (/cable in Rust)

- `/cable` (`units/cable.rs`, with `cable/websocket.rs` and `cable/listener.rs`): the handshake and
  frames as websocket-driver 0.8 speaks them, `ApplicationCable::Connection`'s Warden user,
  `welcome`, 3 s pings, `Coach::ChatChannel` and `ApplicationCable::Channel` subscriptions (confirm,
  reject), unsubscribe, and Solid Cable rows streamed by one listener per front door. Switch
  `RUST_ANYTHING_UNIT_CABLE`, off unless `rust`. Another origin, a plain request, a session Rust
  cannot read or a database error go to Rails. docs/state-machines.md updated.
- `effects/as_json.rs`: `ActiveSupport::JSON.encode` and Ruby's float spelling, shared by the coach
  job and the stream.
- Checks: rust/fixtures/cable-cross-check 47/47 steps with identical frames (Rails' /cable and
  Rust's, through two front doors), rust/fixtures/coach-writes-cross-check with the unit on and off,
  cargo fmt/clippy/test (374 passed), rubocop, packwerk; bin/rust-record then replay 952/952 by
  default, with every switch `original` and with `RUST_ANYTHING_UNIT_CABLE=rust` (the recording has
  no WebSocket case).
- Differs by design (README, Action Cable): ping timing, commands answered in order, an array
  `chat_id`, exotic constant spellings, a `message` re-running `subscribed`, the internal
  remote-disconnect channel.

## Rollback (every phase)

1. One route group: `RUST_ANYTHING_UNIT_<NAME>=original` in config/deploy.yml env.clear, then Deploy. One job class: `RUST_ANYTHING_JOB_<CLASS>=original`; every job: `SEERA_RUST_WORKER=off`.
2. Whole release: the existing Rollback workflow (previous image).
3. Rust off: `SEERA_FRONT_DOOR: "off"` in config/deploy.yml env.clear, then Deploy: the container starts Thruster and Puma on port 80 as before, with no Rust process. Or the last pre-Phase-1 image (kept tagged).

The database never needs rolling back: Rust runs no migrations before Phase 10, Rails migrations stay additive, and Rust writes only Rails-readable formats (session cookie, encrypted columns, ledger rows). Rust job queues drain on rollback; Rails job code stays until Phase 10. Before Phase 1 takes traffic, flip its switch to `original` once in production and back. CI replays with every switch set to `original`.
