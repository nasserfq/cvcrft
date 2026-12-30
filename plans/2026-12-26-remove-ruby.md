# Remove Ruby: the steps after the Rust port

Date: 2026-12-26. Status: A and B are open as PRs; C is open as a PR stacked on B (see "C: what landed"). D is done (see "D: what landed"). E is done (see "E: what landed"); the deploy that ships it and the week of watching the fallback log are left.

Production has run the image without Ruby (`SEERA_RUBY=none`, `SEERA_ASSETS=node`, `SEERA_ORIGINAL=none`) since Deploy #113. Nasser asked to "remove rails completely". This plan lists what still ties the repository to Ruby, and the order in which to cut each tie without breaking deploys.

## Done

- **A, `/login` fallbacks.** Without Rails, Rust answers every `GET`/`HEAD /login` through `html::public::Door`, the same way it answers the public pages. Every `front door: fallback` line now carries `why=`.
- **B, runtime files.** The front door and the worker no longer read any file under `app/`, `packs/`, `lib/` or `Gemfile.lock`, or any `.rb` file under `config/` or `db/`.
  - What they used to read from those files is in `rust/app/src/ported.json`, which is compiled into the binary.
  - The SHA-256 pins on Ruby files and the mirrored-line checks run only in `cargo test`.
  - `employers.yml` moved to `config/`.
  - The `final-none` image copies only `config/ db/ public/ vendor/`. CI's `docker_boot_no_ruby` boots that image, so it would catch any file still missing.
  - The same check passed locally: both roles booted against a copy of the repository with all Ruby removed, and no unit or job was off.

## What still needs Ruby

| Where | What | Step |
| --- | --- | --- |
| Dockerfile `base`/`build` | `FROM ruby:3.3.14-slim`, `bundle install`, `bootsnap precompile`, `assets:precompile` (the `SEERA_ASSETS=rails` path) | D |
| `bin/build-assets` | Reads the gem asset folders (administrate, stimulus-rails, actioncable, actionview) where Bundler installed them, and gem versions from `Gemfile.lock` | D |
| `bin/thrust` in the image | Taken from the `thruster` gem's platform build | D |
| Frontend sources | `app/assets/`, `app/javascript/`, `app/frontend/` (Vite's `sourceCodeDir`), Tailwind's content globs over `app/views` and `packs/*/app/views` | D |
| `bin/kamal` in deploy.yml and rollback.yml | Kamal is a Ruby gem, run with `ruby/setup-ruby` and `bundler-cache: true` from the root `Gemfile` | D |
| CI `rust` job | Installs Ruby, records live Rails (`bin/rust-record`), replays against it, and runs `rust/fixtures/cross-check` (Rails reads and writes cookies) | C |
| CI `test`, `lint`, `scan_ruby`, `packwerk`, `docker_boot` | The Rails suite, RuboCop, Brakeman, Packwerk, and the Ruby image's boot | D |
| `cargo test` | `ported::tests::matches_the_ruby`, the `SOURCES` pin tests, and about 45 files whose tests read Ruby source (`copies_what_rails_declares`, `include_str!` of `.rb`), `db/schema.rb`, `db/migrate` and `test/fixtures/files/*` | C |
| `rust/fixtures/*.rb` and `*-cross-check` | Scripts that run Rails (`bin/rails runner`) to write fixtures and compare answers | C |
| `original.rs` | The front door can still spawn `rust/rails-server` when `SEERA_ORIGINAL` is not `none`, and the `RUST_ANYTHING_UNIT_*=original` kill switches hand routes to it | D |
| `bin/seera-baseline` | Rewrites `db/rust_migrate/baseline/*.sql` from a Rails `db:prepare` | C |
| Docs | runbook, restore and state-machines mention `bin/rails` commands | D |

## C. CI without live Rails

Goal: CI proves the Rust app is correct without starting Rails, and keeps the end-to-end proof.

1. **Freeze the recordings.** Run `bin/rust-record` once more on main and commit `rust/app-cases/http/*.toml` (today they are generated in CI). Then run `rust-anything app replay . --build rust/front-door` against the committed cases, with `SEERA_ORIGINAL=none`. A case Rust now answers differently from the recording is either a bug, or an accepted difference that gets re-recorded from the Rust answer and reviewed. Drop the "every unit switched back to Rails" replay: there is no Rails to switch back to.
2. **Freeze what cross-checks proved.** `rust/fixtures/cross-check` and the other `*-cross-check` scripts compare Rust with a running Rails: cookies, CSRF tokens, allow_browser verdicts, coupons, Moyasar, Google, cable, coach, apply, ai_writes.
   - Each one already writes committed fixtures (`user_agents.json`, `resumes.json`, the `rails_session` fixtures, `coach/prompts.json`, email fixtures). Keep the fixtures as plain Rust test data under `rust/fixtures/`.
   - Delete the Ruby scripts that write them.
   - Turn each live comparison into a Rust test on the committed fixture. A cookie Rails wrote, saved once, must still decrypt. A cookie Rust writes must still match the saved shape.
3. **Rust tests that read Ruby source.**
   - Delete `ported::tests::matches_the_ruby` and the parsers marked `#[cfg(test)]` that only it calls (`*_from_ruby`, `heredoc`, `ruby_words`, `importmap_pins`, ...). `ported.json` becomes the source of truth. Keep `ported::tests::reads_values`.
   - Delete the `SOURCES` pin tests (`worker/apply`, `worker/coach`, `worker/generation`, `worker/builder_pdf`, `units/cable`, `effects/solid_cable::CONFIG`) and the `copies_what_rails_declares` tests.
   - Where a test asserts behaviour (not "the Ruby still says X"), keep the behaviour assertion and inline the expected value.
   - Move `test/fixtures/files/cv_generator/*`, `test/fixtures/files/ats_forms/` and any other files Rust tests read into `rust/fixtures/`.
   - `migrate::tests::the_baselines_are_up_to_date` compares against `db/schema.rb`: keep the baselines, and drop the comparison.
   - Until D lands, nothing must read a Ruby path, so that D deletes cleanly. Check with `grep -rn '"\(app\|packs\|lib\)/\|\.rb"' rust/app/src`.
4. **Baselines.** `db/rust_migrate/baseline/*.sql` become the schema's source of truth. New schema changes are only `db/rust_migrate/*.sql` files, linted by `seera migrate lint` in CI. Retire `bin/seera-baseline`.
5. **Keep** `docker_boot_no_ruby` (both roles boot, no `off:` line, no `status=503` fallback) and its E2E step (`e2e/live.mjs`, all 15 steps). Make `docker_boot_no_ruby` and the new `rust` job required checks in place of `test`.

### C: what landed

- `rust/app-cases/http/*.toml` and `rust/fixtures/seed.sql` (the seeds' rows, `fixtures/seed-snapshot`) are committed. The `rust` job replays them against `rust/front-door` (Thruster and the front door, `SEERA_ORIGINAL=none`) with no Rails and no gems: `fixtures/prepare-replay` fetches the four asset gems and Thruster from rubygems.org with checked SHA-256s (`fixtures/fetch-gems`), builds the assets with `node bin/build-assets` and creates the databases with `seera migrate`.
- The front door alone does not pass every case yet: 205 requests of the recording go to Rails (units declining inputs they do not serve, routes no unit has), get production's 503 without it, and the flow's later cases see the state they did not write (132/1226 pass). `rust/fixtures/fallbacks.txt` pins both, and `fixtures/check-fallbacks` fails the `rust` job on any change. The `rails_replay` job replays the same cases with Rails behind the front door, where all must pass: it replaces recording Rails again in every run, not the Rails oracle.
- Replay runs on the recording's day (`fixtures/clock.sh`, libfaketime, one offset for the whole run), so calendar answers (daily caps, "present" in résumé dates, the footer's year, seed timestamps in "this month") do not drift.
- The "every unit switched back to Rails" replay is gone.
- The session checks are frozen: `rails_session::fixture_tests` reads `rails.json` (Rails wrote it), reads the cookies of `rust.json` back (Rails accepted them) and checks that what Rust writes now has their shape and token verdicts. `allow_browser` checks `user_agents.json`; `units::resumes` checks `resumes.json` against the seeded rows. `fixtures/write-session-fixtures` (Rails) writes them again.
- `ported::tests::matches_the_ruby`, the `*_from_ruby` parsers, the `SOURCES` pins and the `copies_what_rails_declares` tests are deleted; `ported.json` and `coach/prompts.json` are the source of truth. No Rust file reads a path under `app/`, `packs/`, `lib/`, `test/`, `Gemfile.lock` or `db/schema.rb`.
- `test/fixtures/files/cv_generator` and `ats_forms` moved to `rust/fixtures/`.
- The CV PDF cross-check is frozen: `cv_pdf::tests::draws_what_matched_prawn` checks the SHA-256 of every PDF the front door draws for the seeded résumés (13 per template) against `rust/fixtures/pdf_render/drawn.json`, written when `pdf-render-cross-check` showed 0 differences from Prawn; `PDF_RENDER_WRITE=1` writes it again.
- The baselines are the schema's source of truth; `bin/seera-baseline` and `rust/fixtures/rails_db_prepare.rb` are deleted. The migrate tests compare `seera migrate` with the baselines loaded by `psql`.

Left for D (or a follow-up before it):
- Port what `rust/fixtures/fallbacks.txt` lists (or re-record a case from the Rust answer, reviewed, where Rust's answer is the one to keep), until it lists no fallback and every case passes; then the `rails_replay` job's replay goes.
- The live cross-checks in `rust/fixtures/cross-check` (email code, AI requests, Coach writes, `/cable`, CV PDFs, the worker, Seera Apply, the coach's turn, Moyasar TLS, Sentry and callback, Google, the PDPL export) still run Rails, in their own CI job `rails_replay`. Each must become a Rust test on committed data, or be deleted with Rails on purpose (most check that Rails reads what Rust wrote, which stops mattering once Rails is gone).
- Done: `db-reset.sh` and `db-dump.sh` run `seera fixtures reset|dump NAME` (rust/app/src/fixtures/, the eleven plain-Ruby state scripts ported line for line), and the `rust` job no longer installs Ruby. The `.rb` state scripts' `reset`/`dump` modes are unused; their `--inputs` modes stay for re-recording with Rails.
- Done: `seera migrate` no longer reads db/migrate: the primary baseline's versions (db/rust_migrate/baseline/primary.sql) are every Rails migration, and a database missing one is refused as before.

## D. Delete the Rails app

Do D only after C is merged and green. Make it one PR, so that a revert is one click.

1. **Frontend sources first, in their own commit.**
   - Move `app/assets`, `app/javascript` and `app/frontend` to a neutral `frontend/` directory. Update `config/vite.json` (`sourceCodeDir`), the Tailwind content globs (keep the Rust templates under `rust/app/src/templates`, which replace the ERB views), `package.json` scripts and `bin/build-assets`' `LOAD_PATH`.
   - Copy the gem asset folders `bin/build-assets` reads into `frontend/vendor/<gem>/` at the versions `Gemfile.lock` pins today. Point `LOAD_PATH` at those folders, and replace the `Gemfile.lock` version read with the same pinned values.
   - Keep `bin/compare-assets` green until the Ruby path is gone, then delete it.
2. **Dockerfile.**
   - Replace `base`/`build`/`final-ruby` with a Node stage (`npm ci`, `node bin/build-assets`, `npm run build:css`) and the existing `front-door` Rust stage.
   - Rename `final-none` to the final stage, and default `SEERA_RUBY` away (or drop the arg; `config/deploy.yml`'s `builder.args` may keep passing it harmlessly).
   - Get Thruster from its GitHub release at the version `Gemfile.lock` pins today, with a checked SHA-256 per platform, instead of from the gem.
   - Keep `bin/docker-entrypoint-no-ruby`'s mapping of `./bin/thrust ./bin/rails server` and `bundle exec sidekiq -e production`, because `config/deploy.yml`'s role commands stay unchanged. Rename the script to `bin/docker-entrypoint`.
3. **Front door.** Remove the Rails child process from `original.rs` (`RUN`, `rust/rails-server`, the proxy). A request no unit answers keeps today's no-Rails answer, the 503 that is logged as `front door: fallback ... why=... status=503`. Remove the `original` value from the `RUST_ANYTHING_UNIT_*` and `RUST_ANYTHING_JOB_*` switches, and `SEERA_FRONT_DOOR=off`. Update `rust/README.md`.
4. **Delete:**
   - `app/` (now only Ruby and ERB), `packs/`, `lib/`, `test/` (the Ruby tests; keep anything C moved), `bin/rails`, `bin/rake`, `bin/bundle`, `bin/rubocop`, `bin/brakeman`, `bin/importmap`, `bin/dev` (if it starts Rails), `bin/rust-record`, `bin/seera-baseline`.
   - `config.ru`, `Rakefile`, `.ruby-version`, `.rubocop.yml`, `packwerk.yml`, `package.yml`, `package_todo.yml`, `packs/README.md`.
   - Under `config/`: `application.rb`, `boot.rb`, `environment.rb`, `environments/`, `initializers/`, `routes.rb`, `importmap.rb` (its pins are in `ported.json`), `puma.rb`, `brakeman.*`.
   - Under `db/`: `schema.rb`, `*_schema.rb`, `seeds.rb`, `migrate/`.
   - `rust/rails-server` and the Ruby `rust/fixtures/*.rb` scripts.
   - **Keep:** `config/credentials.yml.enc` (Rust decrypts it with `RAILS_MASTER_KEY`), `config/locales`, `config/*.yml` data (`coupons`, `seo_data`, `schedule`, `sidekiq`, `cable`, `cache`, `queue`, `database`, `deploy`, `storage`, `email_load_test`, `employers`), `config/icons`, `config/vite.json`, `db/rust_migrate`, `public/`, `vendor/fonts`, `vendor/javascript`.
5. **Gemfile and Kamal.**
   - Kamal still needs Ruby on the GitHub runner, but the app does not. Replace the root `Gemfile`/`Gemfile.lock` with a deploy-only pair that holds only `kamal` (and `thruster` only if something else still needs it), at today's locked versions.
   - deploy.yml and rollback.yml then keep working unchanged: `ruby/setup-ruby` with `bundler-cache: true` installs from the root Gemfile, and `bin/kamal` stays the binstub.
   - Do not touch those workflows' behaviour: no `permissions:` block, no approval gates, secrets loaded by name, the `SECRET_KEY_BASE` fingerprint step kept, `RAILS_MASTER_KEY` still written to `config/master.key` (Rust reads credentials with it).
   - If the deploy-only Gemfile moves elsewhere later (e.g. `deploy/Gemfile` with `BUNDLE_GEMFILE`), that is a separate, explicitly approved change to those two workflows.
6. **CI.** Delete the `test`, `lint` (RuboCop), `scan_ruby` (Brakeman), `packwerk` and `docker_boot` (Ruby image) jobs. Keep `scan_js` (`bin/importmap audit` goes with importmap: replace it with `npm audit --omit=dev` if wanted), `rust` (fmt, clippy, test, committed replay, `seera migrate lint`) and `docker_boot_no_ruby` with E2E. Update the branch protection's required checks in the same change; Nasser has to do this in GitHub settings.
7. **Docs.**
   - AGENTS.md: the pack layout and Rails rules give way to the Rust layout. The subagents in `.claude/agents/` that mention packs or RuboCop get the same update.
   - `docs/runbook.md`, `docs/restore.md` and `docs/state-machines.md`: replace `bin/rails` and `kamal app exec "bin/rails runner ..."` with the `seera` and SQL equivalents.
   - `rust/README.md`: the "Image without Ruby" section becomes "The image".

### D: what landed

- Done (D.1, D.2): the frontend sources in `frontend/`, the gem asset folders in `frontend/vendor/`, and the Dockerfile's Node, Go and Rust stages with no Ruby.
- Done (D.3): the front door starts no Rails and proxies nothing. A request no unit answers gets the logged 503 or the 404 page, as production already did. The `original` value of the `RUST_ANYTHING_UNIT_*`/`RUST_ANYTHING_JOB_*` switches and `SEERA_FRONT_DOOR=off` are gone. The code that only ran with Rails behind the front door is gone too, so the no-Rails answers are the only ones. The replay is still 1168/1226 with no fallback.
- Done (D.4): `app/`, `packs/`, `lib/` and `test/` are deleted, along with the Rails binstubs and Procfiles, `config.ru`, `Rakefile`, the RuboCop, Packwerk and Brakeman config, `config/`'s Ruby, `db/`'s Ruby schemas, seeds and migrations, `rust/rails-server`, and `rust/fixtures`' Ruby scripts with the cross-checks and writers they drove.
  - Kept: `.ruby-version`, which the deploy workflows' `ruby/setup-ruby` reads.
  - Kept: the `config/*.yml` data and every fixture the Rust tests read.
  - The two Ruby tests that checked files still in the site (brand colours, the public error pages) are now `rust/app/src/design_tests.rs`.
- Done (D.5): the root `Gemfile` holds only `kamal` 2.10.1. `Gemfile.lock` holds its dependencies at the versions that were already locked. deploy.yml and rollback.yml are unchanged.
- Done (D.6): CI keeps `scan_js`, `rust` and `docker_boot_no_ruby` (same job id). `scan_js` runs `npm audit --omit=dev --audit-level=high`. Branch protection's required checks must drop `test`, `lint`, `scan_ruby`, `packwerk`, `docker_boot` and `rails_replay` (Nasser, GitHub settings).
- Done (D.7): AGENTS.md, `.claude/agents/`, the runbook, state machines, design system, PDPL and i18n docs, and `rust/README.md` ("The image") now describe the Rust layout. The Rails-only guides are deleted: email load testing, Azure OpenAI, background CV PDFs and the ATS PDF notes.

## E. After D

- Remove `SEERA_ORIGINAL`, `SEERA_MIGRATE=rails` and `SEERA_RUST_*` from `config/deploy.yml` once the code ignores them. That is a deploy config change, so run the deploy normally afterwards.
- Watch the fallback log for a week: `docker logs ... | grep "front door: fallback" | grep -oE "route=[^ ]+|why=[^ ]+" | sort | uniq -c`. Every line now names its `why`.

### E: what landed

- The code reads none of the old switches. Every unit always answers (`units::router()`, `/cable` included), the worker always runs every class in `routing::CLASSES` and schedules the cron, and every push of those classes goes to `rust_<queue>`, as production ran with `SEERA_RUST_WORKER=on`, `SEERA_RUST_CRON=on` and `RUST_ANYTHING_UNIT_CABLE=rust`.
- Gone: `SEERA_FRONT_DOOR`, `SEERA_RUST_WORKER`, `SEERA_RUST_CRON`, `RUST_ANYTHING_UNIT_CABLE` from config/deploy.yml; `SEERA_ORIGINAL`, `SEERA_RUST_WORKER`, `SEERA_RUST_CRON` from the Dockerfile and bin/docker-entrypoint's forced settings; the `-e` flags in CI's `docker_boot_no_ruby`. The `RUST_ANYTHING_UNIT_<NAME>` strings stay as the units' names in the log. `RUST_ANYTHING_JOB_<CLASS>` was never read.
- Kept: `SEERA_MIGRATE` (`off` skips `seera migrate`), `SEERA_LOG_FALLBACKS`, `SEERA_APPLY_*`, the `SEERA_RUBY`/`SEERA_ASSETS` build arguments, and `RUST_ANYTHING_REPO` (the front-door build stage's repository root, read at compile time).
- The replay's Redis dumps read each queue together with its `rust_` twin (`seera fixtures`), since the recording was made with jobs in `<queue>`.

## Risks

- **Cookies and keys.** The cookie keys still use PBKDF2-SHA1 from `SECRET_KEY_BASE`. Never touch key derivation; the `rails_session` fixtures from C keep proving it.
- **Assets.** A frontend move that changes a digested asset name is harmless. One that drops a file breaks pages, and `docker_boot_no_ruby`'s E2E steps catch that.
- **Kamal.** Kamal is the one Ruby tool left in the deploy path. Pin it, and change it only on purpose.
