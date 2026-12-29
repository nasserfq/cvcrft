# Break-test fixes: no decline or hand-back reachable without Rails

Date: 2026-12-29. Branch: a new one off `claude/project-thread-h8goej` (do not touch
`config/deploy.yml` or `.github/workflows/`: another thread owns them).

## 1. Goal

Whatever a user types, pastes, uploads, double-clicks, or does with two tabs or a dropped
connection, the app gives a real answer: the page or JSON Rails gave, or a friendly 4xx in Arabic
and English. No user ever sees `front door: no original to answer this` (the plain 503). An AI job
the worker cannot run fails and gives the credit back, so no chat sits on "Thinking…" and no
translation stays pending for 30 minutes.

## 2. Approach

**Root cause.** Every unit was written to *decline* (`None` → `original::fallback` /
`original::declined` → `original::proxy`, `rust/app/src/original.rs:58-231`) whenever input fell
outside what Rust had ported, because Rails stood behind it. Rails was removed on 2026-12-28
(`707d00f`). A decline is now a 503, and a worker `Outcome::Rails` / `hand_back`
(`worker/mod.rs:286, 309, 368-394`) pushes the job to a Sidekiq queue nobody reads.

**Rule from now on.** A decline is legitimate only where no route exists (Rails' 404 page via
`units::not_found`) or the signed-out / forgery / `allow_browser` answers `proxy` already gives.
Everything else gets the real answer, taken in this order:

1. what the recording answered (`rust/app-cases/http`, `rust/inputs/*.jsonl`);
2. what the Rails code did: `git show 707d00f^:<path>`. Controllers and models are under
   `packs/*/app/...`, `ai_tools/app/...` and `app/...`. Find a file with
   `git ls-tree -r --name-only 707d00f^ | grep <name>`;
3. otherwise a friendly 4xx that the page already knows how to show: the JSON `{errors: …}` /
   `{success:false,error:…}` shape or the flash `alert` the same action already uses.

**Worker.** There is one change at the center instead of 60 edits across the job files.
`Outcome::Rails(why)` and the pre-run hand-back reasons (class not Rust's, not ready, payload
unread) become a terminal failure: `Failure::new("Seera::NotRunnable", why)` runs through the
existing dead path (`Jobs::retries_exhausted` → `dead_job` Sentry report → dead set), never
`lpush queue:<base>`. `retries_exhausted` already fails and refunds imports, translations,
analyses and generations, as `docs/state-machines.md` requires. The plan adds the missing
`Coach::TurnJob` (`end_turn!` + `Coach.refund!`, state-machines.md:350) and `CvBuilderPdfJob`
hooks, and adds coach turns and builder PDFs to the sweeper as a backstop.

*Why this beats the obvious alternative.* The obvious fix is to make `original::proxy` answer
a generic 500 or 422 page. That hides 40+ distinct bugs behind one wrong answer: a 422 with no
field errors, or a 500 for "your file is too big". It would also break the replay's fallback
count, which is the only gate that sees declines. We keep `proxy`'s 503 as the tripwire, report
every hit to Sentry, and remove the paths users can reach. A new front-door test fires the whole
break-test battery and fails on any 503.

## 3. Work units

All units can start in parallel except where marked. Each unit owns the files it lists and
nothing else. A unit that finds a needed change in another unit's file writes it down for that
owner and does not make it. New server strings go in the unit's **own** locale pair
`config/locales/break_test_u<N>.en.yml` / `.ar.yml`, which `units/html/i18n.rs` loads, since it
reads every yml. Reuse existing keys first (`ux_i18n*`, the action's existing errors).

### U1: Worker never hands back (items B, coach part of 14)
Owns: `rust/app/src/worker/mod.rs`, `worker/jobs.rs`, `worker/coach.rs`,
`worker/builder_pdf.rs`, `worker/sweeper.rs`, `worker/routing.rs`, `docs/state-machines.md`.
- `mod.rs`: delete `hand_back`. Both call sites (`:286`, `:309`) build a non-retryable `Failure`
  and take the `Decision::Dead` branch: `retries_exhausted` then `dead_job`. Log
  `worker: {class} JID-{jid} not runnable: {why}`. Keep the `Outcome::Rails` variant name for
  now (renaming it touches 15 files), but document it as "fail terminally". Optionally rename it
  to `Outcome::Unrunnable` in a later pass.
- `jobs.rs::retries_exhausted`: add `"Coach::TurnJob"` and `"CvBuilderPdfJob"` arms.
- `coach.rs`: `turn_exhausted(arguments, failure)` saves no reply, runs `end_turn!` on the
  message, and calls `Coach.refund!` with the turn's key. It is idempotent with the job's own
  error path.
- `builder_pdf.rs`: `builder_pdf_exhausted` marks the PDF failed under the row lock, as the job's
  error path does, so the poller stops. It refunds only if a charge exists (check
  state-machines.md).
- `sweeper.rs`: add `sweep_coach_turns` (turns "running" past the cutoff → the same end-turn and
  refund) and `sweep_builder_pdfs`. These rows were not swept before.
- `routing.rs`: with no Rails, every class the app enqueues is Rust's. An unknown class goes to
  the dead set and gets a Sentry report. `rust_owns` switches that send a class "to Rails" are
  removed or made to mean "off → dead".
- `docs/state-machines.md`: replace every "handed back to Rails" with "fails and refunds", and
  add the sweeper's two new rows.

### U2: Request reading (items 3 server side, 7, 8)
Owns: `rust/app/src/units/writes.rs`, `units/multipart.rs`, `units/otp/mod.rs`, `otp/verify.rs`,
`otp/send.rs`, `units/account/locale.rs`, `units/logout.rs`.
- `writes::read` (`:157`): accept `multipart/form-data` for every action. Fields become params
  through `multipart::parse`, and a file is ignored unless `read_upload`. This makes the builder's
  FormData fallback answer as JSON does.
- One `media_type(headers)` helper in `writes.rs`: the type before `;`, trimmed, ASCII
  lowercase. It replaces the exact-match checks in `otp/mod.rs:352-357`, `account/locale.rs:172`
  and `logout.rs:217`, so `application/x-www-form-urlencoded;charset=UTF-8` works.
- OTP body limit (`otp/mod.rs:37, 461`, `verify.rs:84`): read with the same limit as
  `writes::read`. Over the limit, give the action's existing invalid-input answer (the form
  re-rendered with its error, or the JSON error), never a decline.
- JSON (`writes.rs` reader, `json_param :598-600`): a float becomes Ruby's `Float#to_s`
  (`1.5`, `1.0e+20`). A lone surrogate (or invalid JSON) gets Rails'
  `ActionDispatch::Http::Parameters::ParseError` answer, a 400. Check the recording for its body.

### U3: Résumé builder save path (items 1, 2, 11, 12, 13 caps, 16, 3 client side)
Owns: `units/resume_pdf.rs`, `units/resume_update.rs`, `units/resume_drafts.rs`,
`frontend/vite/components/MultiStepResumeForm.jsx`, `frontend/vite/lib/locales/en.json`,
`frontend/vite/lib/locales/ar.json`.
- Item 1, preview: `generate_pdf?preview=true` **no longer writes**. Today it declines on any
  section that would create a row (`sync_header` `:395-411`) and bumps `updated_at` (`:246`). The
  new preview builds the résumé in memory from `draft_data`: the header, plus the sections parsed
  the way `resume_update`'s save parses them. Share that parser as a `pub(crate) fn` in
  `resume_update.rs`. It reads `draft_data` and `updated_at` in one statement, so there is no
  unlocked read. Judgment call: Rails' `sync!` wrote on preview. We drop that write because it
  causes the false 409 on the next autosave, and the final submit persists anyway. Recorded preview
  cases will show a different `db_dump`. Accept them in the replay report.
- Item 2, `inspect()` (`:1056-1083`): port Ruby `String#inspect` for every char: `\n \t \r \e
  \0`, `\u200F`, `\u00AD`, `\uFEFF`, ZWJ (printable, kept as is), and invalid / lone surrogate as
  `\u{…}`/`\xNN`. Then remove the `None`. `ai_writes/coach_resume.rs:381` gets the fix for free.
- Item 11, stale tab: the final save (`:492-560`) takes `base_updated_at` and answers the same 409
  JSON that `save_draft` gives. The client sends it in `submitResume` and shows the existing
  stale-draft prompt on 409.
- Item 12, errors: `saveResponseError` (`MultiStepResumeForm.jsx:230`) reads both an errors array
  and an `{errors:{field:[…]}}` object and shows the field messages. Autosave
  (`resume_drafts.rs`) rejects a draft whose fields exceed the final validations (Rails model:
  name 100, phone 50, city/country 100, summary 1000, title/target 100, company/job_title 100,
  descriptions 2000) with 422 and the same field-error shape. It also enforces a body cap of
  256 KB, which answers 413 with JSON `{error}`.
- Item 13, responsibilities: new caps, a judgment call because Rails had none. Each
  responsibility is at most 1000 chars and each experience has at most 30. They apply in the
  final validation (422 field error) and in autosave. Item 16 is covered because a capped draft
  is far below the 64 KB keepalive limit. The client also skips keepalive and uses a normal
  `fetch` when the body is over 60 KB.
- Item 3, client: the FormData fallback runs only when `fetch` throws before any response
  arrives. It reuses the same idempotency (the draft or résumé id from the first create, or the
  dedup key from `units/draft_dedup.rs`, read-only) so a dropped POST does not create twice.

### U4: PDF rendering never declines (items 4, 5, 13 render bound)
Owns: `rust/app/src/cv_pdf/*` (`text.rs`, `templates.rs`, `prawn.rs`, `writer.rs`, `font.rs`,
`load.rs`, `mod.rs`, `tests.rs`), `worker/generation.rs`, `worker/apply/prepare.rs`,
`units/export_pdf.rs`.
- Item 4, `pdf_filename` (`generation.rs:218-227`): transliterate U+00C0–017F, combining marks
  and ẞ with `worker::apply::text`'s transliterator (`:666`, read-only for this unit) as
  `I18n.transliterate` does: `José` → `jose_resume.pdf`. It now returns `String`, so update the
  callers it owns (`export_pdf.rs:205`, `generation.rs:809`, `apply/prepare.rs:583`).
- Item 5, `drawable()` (`text.rs:17-28`, `:160-163`): strip the soft hyphen. Treat `\r`, FF and
  VT as Prawn does: `\r\n`/`\r` become a newline, and FF/VT become a space. A summary starting
  with `[` / `{` is plain text. In `templates.rs:751-757, :1195`, an unparseable date or a
  year < 1583 prints the stored text as is (check the old ERB/Prawn template in `707d00f^`). Keep
  the public signatures, because `worker/builder_pdf.rs` (U1) matches on `Built::Rails`. The
  variant becomes unreachable, and U1 or the sweep removes it after both merge.
- Item 13, bound: in `export_pdf.rs:209` the `spawn_blocking` render runs under
  `tokio::time::timeout(30 s)`, and a timeout gives the existing friendly `failed(...)` JSON (no
  charge kept). Also cap total drawn text per résumé inside `cv_pdf` (for example 200 k chars).
  Above the cap, the export answers a 422 with a "too long" message instead of rendering. This
  bounds résumés saved before U3's caps.

### U5: Uploads, Coach, LinkedIn, admin, buy (items 6, 9, 10, 14, 15, coach charge in B)
Owns: `units/ai_writes/cv_analysis.rs`, `ai_writes/cv_import.rs`, `ai_writes/linkedin_import.rs`,
`ai_writes/uploads.rs`, `ai_writes/coach.rs`, `units/coach.rs`, `units/linkedin_writes.rs`,
`units/admin/mod.rs`, `units/buy/purchase.rs`, `rust/app/src/templates/coach/chats/index.html`,
`frontend/vite/components/coach/CoachChat.jsx`.
- Item 6: give the existing `reject_upload`-style 422s (Rails: `packs/imports/.../*_controller.rb`,
  `CvAnalysesController`) for > 10 MB, not a PDF, empty, encrypted or unreadable
  (`cv_analysis.rs:148-151`, `cv_import.rs:138`, `linkedin_import.rs:142`, `coach.rs:~642`).
  JSON requests get `{success:false,error}` and HTML requests get the flash `alert` redirect.
- Item 9: `save_to_cv` with no `resume_id` makes the résumé as Rails'
  `create_resume_from_import` did (in `707d00f^:packs/imports/app/controllers/linkedin_imports_controller.rb`).
  It reuses the INSERT shape from `cv_import.rs`, sets `linkedin_imports.resume_id` in the same
  locked transaction, and a second click returns the same résumé. Any error is a 422
  `{success:false,error}`.
- Item 10, admin (`admin/mod.rs:466-505`): Basic auth runs **first** for every `/admin*` path
  (401 with `WWW-Authenticate`, as Administrate did). Once authenticated, an unknown route,
  `POST /admin`, an unported dashboard (`credit_purchases`, `coupons/new`) or `.json` gets Rails'
  404 page through `units::not_found`. `?page=-1` and `page=abc` clamp to 1 (Kaminari).
- Item 14, coach: `POST /coach/chats` takes a per-user advisory lock (or the request's
  idempotency key) so a double submit makes one chat and one charge. The template's form gets the
  submit-once attribute the other forms use. If the Redis push fails, it refunds
  (`ai_writes/coach.rs:430-441, :772-782`). Offline mid-send: on a network error,
  `CoachChat.jsx:135-150` re-polls the chat before it shows Retry, and a 409 "turn running" on
  Retry resumes polling instead of erroring. New client strings reuse `coach.*` keys. If one is
  missing, ask U3 to add it to `locales/*.json`, because U3 owns those files.
- Item 15: a Moyasar connect or timeout error in `purchase.rs` gives the existing "couldn't open
  the payment page" alert redirect (`:249-296`), not the 500. Keep it behind `BILLING_ENABLED`
  as today.

### U6: Sweep, tripwire and replay (depends on U1–U5 for its last step)
Owns: `rust/app/src/original.rs`, `rust/app/src/front_door_tests.rs`,
`rust/fixtures/fallbacks.txt`, the Fallbacks/Replay sections of `rust/README.md`, a new
inventory `plans/2026-12-29-decline-inventory.md`, and **every file under `rust/app/src` that
U1–U5 do not list**. That includes `units/resume_items.rs`, `resume_index.rs`, `resume_show.rs`,
`resume_edit.rs`, `resume_ats.rs`, `ai_writes/{apply,generations,generation_writes,translations,charge}.rs`,
`ai_tools.rs`, `credits.rs`, `cv_generation_pdf.rs`, `imports.rs`, `my_jobs.rs`, `linkedin.rs`,
`linkedin_pages.rs`, `google.rs`, `apple.rs`, `cable.rs`, `moyasar_callback.rs`, `buy/{coupon,complete,callback,coupon_api}.rs`,
`account/*` (but `locale.rs`), `admin/{write,sidekiq,regenerate_pdfs,email_load_test}.rs`,
`sitemap.rs`, `resumes.rs`, `test_login.rs`, and `worker/{analysis,imports,translation,jobs/load_test}.rs`
and `worker/apply/{mod,fetch,send}.rs`.
1. **Inventory (start at once, read-only).** List every reachable decline with file:line, the
   input that reaches it, and a decision (real answer / legit 404 / unreachable). The ways to
   reach one are: callers of `original::fallback`, `original::declined` and `original::proxy`
   (44 sites in 44 files today); every `?` on an `Option` and every `return None` inside a unit
   handler that returns `Option<Response>`, where `None` falls back; `.ok()?` on DB errors, which
   should be a 500 page with a Sentry report and not a 503; and every `Outcome::Rails` (60 sites).
   Use `npx -y @colbymchenry/codegraph@1.6.2 callers fallback` / `callers declined`, and `grep -rn
   "original::\(fallback\|declined\|proxy\)\|Outcome::Rails\|\.ok()?" rust/app/src`. Hand items in
   U1–U5 files to their owners.
2. **Fix** the inventory items in U6-owned files with the same rules. A DB or Redis error is
   Rails' 500 page (the one `buy/purchase.rs` already renders) plus Sentry, never a decline.
   `unit-off` switches stay as they are: they are ops kill switches, not user input.
3. **Tripwire.** In `original::proxy`, every 503 sends a Sentry message naming unit, reason, why
   and route (no params), so a decline in production gets noticed. In `front_door_tests.rs`, add
   `no_break_test_input_reaches_the_503`: the seeded user fires the break-test battery (items
   1–16 as requests) and asserts that no answer contains `no original to answer this`.
4. **Replay (after U1–U5 merge).** Run `rust/fixtures/prepare-replay`, `db-reset.sh`, `replay`
   and `check-fallbacks`. Every case whose answer changed on purpose (preview's `db_dump`, the
   admin 401/404, the coach and worker logs) gets a review in `app-cases/replay-report.md`,
   listed in the PR body. Then run `check-fallbacks --write` once. The pass count must not go
   down (today `passed 1168/1226`) and no new fallback line may appear. Do not edit recordings
   in `rust/app-cases/http`. Rails' answers stay as recorded, and new behaviour is covered by Rust
   tests.

## 4. Data

There are no schema changes and no `seera migrate`. Existing columns cover all of this:
`linkedin_imports.resume_id`, the coach message and turn status, the builder PDF status, and the
`resumes.updated_at` used for 409. The caps apply to new writes only. Rows that already hold
large drafts still load, and U4's render bound covers them. No production data is touched, and
the replay runs on the local `cvcraft_rust_record` database only.

## 5. Tests (each one written first and seen failing)

- **U1** (`worker/mod.rs`, `jobs.rs`, `coach.rs`, `sweeper.rs` tests): an `Outcome::Rails` job is
  never pushed to `queue:*` and lands in `dead` with `retries_exhausted` run. A charged
  `AiTranslationJob` and `Coach::TurnJob` that cannot run are refunded once, the message turn is
  ended, and running it twice refunds nothing more. A stuck coach turn and builder PDF get swept.
- **U2** (`writes.rs`, `otp/*`, `locale.rs`, `logout.rs`): a multipart non-upload form reads like
  the urlencoded one. `;charset=UTF-8` with no space verifies the code. A 5 KB OTP body gets the
  invalid-input answer. `{"n":1.5}` → `"1.5"`. `"\ud800"` → 400.
- **U3** (`resume_pdf.rs`, `resume_update.rs`, `resume_drafts.rs`): preview with work, education
  and skills rows renders 200, writes nothing, and keeps `updated_at`. `inspect` matches Ruby for
  each listed char (table test). The final save with an old `base_updated_at` gives 409. An
  autosave with a 1001-char summary, 2 MB responsibility or 300 KB body gives 422 or 413 with
  field errors. The client is covered by the E2E (`docker_boot_no_ruby`), plus a manual check of
  the summary error, the stale tab, and offline then submit.
- **U4** (`cv_pdf/tests.rs`, `generation.rs`, `export_pdf.rs`): `pdf_filename("José Ñúñez")` →
  `jose_nunez_resume.pdf`. Soft hyphen, `\r`, FF, VT, a `[`-summary, date `0999-01` and garbage
  dates all render. A 2 MB responsibility returns within the bound with the friendly error.
- **U5** (each file's tests): 11 MB, non-PDF, empty and encrypted uploads give 422 with the
  message in both locales. `save_to_cv` with no résumé gives 200 and a new `resume_id`, and a
  second call returns the same id. Admin `/admin/xyz` gives 401 when unauthenticated and 404 when
  authenticated, and `page=-1` gives 200. Two parallel chat creates make one chat and one
  charge. A Redis push failure refunds. Moyasar unreachable gives the alert redirect.
- **U6**: the front-door battery test, a `proxy` test asserting the Sentry event, and one test per
  inventory fix. CI runs `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test`, replay plus `check-fallbacks`, and `npm audit`.

## 6. Risks and checks

- **Replay drift.** Changing declines into answers can change recorded cases. Check:
  `check-fallbacks` must show no new fallback line and no lower pass count, and the report diff is
  reviewed in the PR. Only U6 writes `fallbacks.txt`.
- **Worker change kills jobs that used to "wait" for Rails.** With no Rails they were already
  lost. Check: dead-set entries get a Sentry report, and the refunds are idempotent (same ledger
  key, `refund:<key>`).
- **Preview no longer persisting.** Code that relied on preview creating rows (the step-4 to
  final-submit hand-off) is checked by the E2E builder flow and the U3 preview test.
- **New caps reject drafts users have in progress.** Caps match the final validation, so those
  drafts could never be submitted anyway. Responsibilities (new cap): check on the dev database
  only (`cvcraft_development`, read-only) that the cap is far above typical lengths.
- **Admin auth order.** Unauthenticated probing now gets 401 everywhere. This matches
  Administrate, and the replay's admin cases check it.
- **Shared signatures across units.** `pdf_filename` (U4 updates all its callers) and
  `Built::Rails` (it stays until both merge) are the only cross-unit APIs. `writes::read` keeps
  its signature, so multipart support is internal.
- **Paid paths** (coach charge, translations, Moyasar) stay behind `BILLING_ENABLED` and their
  existing switches. Nothing touches secrets or deploy config.
