# State machines

Every status in this app is a plain string column (no Rails `enum`, no gem). The allowed values are a
`STATUSES` constant with an `inclusion` validation, but `update_all` and `update_columns` skip it, so
code that uses them must only write values from the constant. Read this page before you change a
status, a job that writes one, a charge or a poller.

Rails is gone (plans/2026-12-26-remove-ruby.md, step D). The Ruby names below (models, jobs, services,
paths under `packs/`, `app/` and `lib/`) say which Rails code each rule was ported from; the rules now
live only in `rust/app/src/` (rust/README.md), so "a change to X must change it too" means: change the
Rust code that ports X. Where a request "goes to Rails" or "stays in Rails", the front door now
answers it with the logged 503 (`front door: fallback ... status=503`). A job that "goes back to Rails"
(or "stays in Rails", "is handed back") now fails and refunds: the worker fails it terminally as
`Seera::NotRunnable` (`rust/app/src/worker/mod.rs`), runs the class's `sidekiq_retries_exhausted`
port (the row failed and its charge refunded, as below), reports it to Sentry as `DeadJobReporter`
does and puts it in the `dead` set. No job is ever pushed to a queue nobody reads: while the worker
is on, every class is routed to its `rust_` queue (`worker/routing.rs`), and one it does not run dies
the same way.

## Rules for every machine

1. **Pass the record id to the job** and load the row by id (`cv_generation_id`, `translation_id`,
   `cv_analysis_id`, import id). Never find "the user's processing row" by content.
2. **Claim with a conditional update**: `where(id:, status: from).update_all(status: to) == 1`, or
   `with_lock` plus a status check. Only the caller that gets `1` goes on (and charges).
3. **Return early on a terminal row** at the start of `perform`. Retries and duplicate jobs must not
   call the AI again or flip `completed` back to `processing`.
4. **Write `failed` only when retries are exhausted** (`sidekiq_retries_exhausted`) or for an error
   a retry can't fix. Between attempts the row stays `processing`, so the page keeps polling.
5. **Charge after the cheap checks** (validation, PDF readable, row saved), through
   `Billing::UsageGate.allow!(user, kind, key:)`. Every charge has a key unique to the request; refund
   with the same key (`UsageGate.refund!`). Both are idempotent. Free uses are never given back.
6. **Every failure path that charged refunds**: enqueue error in the controller, final job failure,
   cancel, and the sweeper. A model's `fail_*!` method does the status write and the refund together.
7. **Pollers never show a client timeout as a failure.** Past the limit they show "taking longer" with
   "Check again"; limits are derived from `StaleWorkSweeperJob::STALE_AFTER`.
8. **Status JSON never carries backtraces, raw AI replies or PDF bytes** (see
   `CvGeneration::CLIENT_METADATA_KEYS`).
9. A new async model joins `StaleWorkSweeperJob::MODEL_NAMES` and implements `fail_stale!(older_than:)`.
10. **AI calls go through `AiCircuit.call`** (`AiModel.ask`, `Coach::TurnJob`), and every action that starts
    AI work declares `refuse_when_ai_busy` (`AiCapacity`), which runs before any charge. See below.

Status endpoints read rows only and never change them. The Rust front door may answer some of
them (`cv-import`/`linkedin-import`/`cv-analysis` status, `translation_status`, a CV generation's
status, count and stats; `rust/README.md`, Imports and AI tools) with the same JSON: when a status
or the JSON a poller reads changes here, change `rust/app/src/units/imports.rs` or `ai_tools.rs`
too.

## AI breaker and backpressure

`app/services/ai_circuit.rb`, state in `Rails.cache` (Solid Cache in prod, shared by web and Sidekiq).
States: closed → open (5 provider failures — throttling, 5xx, timeouts, lost connections — within
60 s) → closed (after 60 s, or at once on any success). Our own errors (bad request, keys, bugs) never count.

- Controllers: `AiCapacity#refuse_when_ai_busy` (`app/controllers/concerns/ai_capacity.rb`) is a
  before_action on CV generation create/retry/regenerate/resume_draft, CV analysis, both translations,
  CV and LinkedIn import, coach message and coach import. While `AiCircuit.busy?` (open, or the job's
  Sidekiq queue holds more than `AI_QUEUE_LIMIT`, default 200) it answers 429 JSON or redirects back
  with `ux_i18n.ai_busy` and `Retry-After`. Nothing is saved or charged.
- Jobs: while open, `AiModel.ask` raises `AiCircuit::OpenError` without calling the provider (the
  Rust worker's import, translation, analysis and CV generation jobs too, `rust/app/src/worker/bedrock.rs`, which also counts failures and
  opens the breaker on the same Solid Cache rows). It is
  retryable everywhere: rows stay `processing` (translation gets `error_code: ai_unavailable`), nothing
  is charged or refunded, and `sidekiq_retry_in` waits `AiCircuit.retry_delay` (60–90 s) so the retry
  lands after the breaker closes. Retries exhausted → the usual `failed` + refund.
- Coach: `TurnJob` never re-raises, so an `OpenError` ends the turn and refunds it like any other error
  (not sent to Sentry).
- Regenerate runs inline: an `OpenError` refunds, releases the claim and shows `ux_i18n.ai_busy`.
- The Rust front door's AI requests (`rust/app/src/units/ai_writes/`) read the same state before
  answering: the `ai_circuit:open_until` Solid Cache row (an expired one deleted, as `Rails.cache.read`
  does) and `LLEN queue:<queue>` plus `LLEN queue:rust_<queue>` (the Rust worker's twin, which
  `AiCircuit.queue_size` counts too) against `AI_QUEUE_LIMIT`. They never write the breaker. A change to
  `OPEN_KEY`, the cache format or `busy?` must change them too.

## StaleWorkSweeperJob

`ai_tools/app/jobs/stale_work_sweeper_job.rb`, every 10 minutes (`config/schedule.yml`).
Calls `fail_stale!(older_than: 30.minutes.ago)` on CvGeneration, CvAnalysis, AiTranslation, CvImport,
LinkedinImport, JobApplications::Application. Each skips rows that finished meanwhile and refunds credits where one was charged.
CvGeneration and AiTranslation have partial `updated_at` indexes whose `WHERE` matches their stale
query (`status = 'processing'`, `status IN UNFINISHED_STATUSES`); change both together.
`CvGeneration::MAX_PROCESSING_TIME` = `STALE_AFTER + 10.minutes` (40 min) is the longest a row can stay
unfinished; pollers use it.
- The Rust worker can run it (`rust/app/src/worker/sweeper.rs`, switch
  `RUST_ANYTHING_JOB_STALE_WORK_SWEEPER_JOB`, only with `SEERA_RUST_WORKER=on`; rust/README.md Worker):
  the same queries, row locks, conditional updates and `fail_*!` writes in the same order, and
  `UsageGate.refund!` as Rails makes it (the charge found by its ledger key, `Credits.grant!` of its
  amount under `refund:<ledger key>`, user row lock). A `sent` application waiting for its charge is
  charged as `Sender#charge!` does (`rust/app/src/worker/apply/send.rs`, below); only when the worker
  could not load Seera Apply are those applications left for a later run (logged); the rest is swept.
  It also sweeps two things Rails' `MODEL_NAMES` did not have (below). A change to
  any model's `fail_stale!`/`fail_*!`, `refund_overage`, `refund!` or
  `MODEL_NAMES` must change it too.

Rows the Rust sweeper adds (no Rails model had them):

| Row | Stale when | Moved by |
|---|---|---|
| Coach turn (a `coach_messages` user row) | created 30 min to 7 days ago, not ended (`updated_at <= created_at`), next message in the chat not the assistant's | `sweep_coach_turns` → `end_unanswered_turn`: chat row lock, `touch`, `Coach.refund!` (`refund:coach_message:<id>`) |
| Builder PDF (`CvBuilderPdfJob`) | never: the job has no row, no status and no charge (`export_pdf` draws inline) | nothing; a job that cannot run only logs, as its `rescue` does |

## Recurring jobs (who schedules)

`config/schedule.yml` (all UTC): `DataRetentionJob` 03:15 daily, `StaleWorkSweeperJob` every 10
minutes, `SloCheckJob` at :05 hourly, `JobApplications::FetchPostingsJob` 04:30 daily,
`JobApplications::DispatchJob` every 15 minutes. The Rust worker schedules them
(`rust/app/src/worker/cron.rs`, its own copy of the table; a test compares it with the YAML;
`SEERA_RUST_CRON=on`, which the image always sets).

A run is claimed once in Redis before it is enqueued (`ZADD cron_job:default:<name>:enqueued`, the
key sidekiq-cron used), at most 60 s late, so two worker containers or a deploy's overlap never
enqueue it twice. A change to an entry changes `cron.rs` and the YAML together. The enqueued job then
goes to the Rust worker's `rust_<queue>` when its class is ported (`rust/app/src/worker/routing.rs`),
otherwise to its own queue, which no worker runs.

## CV generation

`ai_tools/app/models/cv_generation.rb` — `cv_generations.status` (no DB default), `is_draft`,
`draft_data`, `metadata` (`overage_key`, `error`, `pdf_generated`, `pdf_error`, `regenerating_at`).
States: `processing | completed | failed | cancelled | draft`. `draft?` is `is_draft || status == "draft"`.

| From → to | Method |
|---|---|
| new → processing | `CvGenerationService#generate_cv` (`ai_tools/app/services/cv_generation_service.rb`); charge in `CvGenerationsController#create` first |
| processing → completed | `CvGeneratorJob#mark_completed` (conditional on `processing`); content via `CvGenerator::ResultPersister#record!` (skips a cancelled row) |
| processing → failed | `CvGeneration#fail_processing!` (lock, refunds) from `sidekiq_retries_exhausted`, a non-retryable error, or the sweeper |
| processing → cancelled | `CvGeneration#cancel!` (conditional, refunds); also `destroy` cancels first |
| failed → processing | `CvGenerationService#retry_cv_generation` (conditional; block charges; back to failed if blocked) |
| draft → processing | `CvGenerationService#resume_draft` (conditional; back to draft if blocked or enqueue fails) |
| failed/cancelled/draft → draft | `CvGeneration#save_draft` (refuses processing and completed) |
| completed → completed | Regenerate: `CvGenerationsController#regenerate` (POST, rate-limited) claims with `claim_regeneration!` (10 min TTL), runs the job inline with `regenerate: true`; new summary and PDF are written together only on success, otherwise the old ones stay and the credit is refunded |

- The job only runs a `processing` row (or a `completed` one with `regenerate: true`). `failed` leaves
  via retry; `failed`/`cancelled` can be saved as a draft.
- Job: `CvGeneratorJob`, `retry: 3`; `ArgumentError`/`RecordNotFound` are killed at once. Retry and
  regenerate pass only `CvGeneratorJob::OPTION_KEYS` plus `cv_generation_id`.
- Refund key: `metadata["overage_key"]`, set only when the run cost credits.
- Rows with `ai_model == "cv_builder"` are legacy builder-export rows: excluded by `scope :ai_generated`
  from lists, the 150 cap and `CvGenerationPdfRegenerator` (which redraws PDFs from stored data, no AI).
- Stale PDFs: `download_pdf`/`view_pdf` call `CvGenerationPdfRegenerator.refresh_if_stale`, which redraws a
  completed generation whose `metadata["pdf_version"]` isn't `CvGenerator::PdfRenderer::VERSION` (no AI, no
  charge, status unchanged); a failed redraw keeps serving the old PDF.
- The admin redraw (`POST /admin/cv_generations/regenerate_all_pdfs`, `CvGenerationPdfRegenerator.call`)
  rewrites the PDF keys of every completed AI generation with generated data and its own user's
  résumé: under the row lock, only while still `completed`, `metadata.except("pdf_error")` merged with
  the new PDF's keys, `updated_at`. No status changes, nothing is charged. The Rust front door does the
  same (`rust/app/src/units/admin/regenerate_pdfs.rs`, switch `RUST_ANYTHING_UNIT_ADMIN_REGENERATE_PDFS`)
  only when it can redraw every row, decided before the first write; otherwise Rails runs it. Change
  both together.
- The Rust front door (`rust/app/src/units/cv_generation_pdf.rs`, `RUST_ANYTHING_UNIT_CV_GENERATION_PDF`
  in its log) sends the stored PDF as it is, whatever layout drew it: Rails' `refresh_if_stale` redrew
  a stale one (the only write on these routes); Rust does not. It writes nothing, charges nothing and
  changes no status. A change to the metadata keys must change it too (rust/README.md, CV PDFs).
- The Rust front door (`rust/app/src/units/ai_writes/generations.rs`, switch
  `RUST_ANYTHING_UNIT_AI_GENERATE`) makes these transitions for every signed-in user, charging
  through `rust/app/src/units/ai_writes/charge.rs` (`UsageGate.allow!`/`refund!` with the same
  keys, rows and row locks; coupons' bonuses and `unlimited` counted): new → processing (JSON
  or HTML `create`, the same writes either way: `available?`, then `allow!` under a new UUID, the row with its `metadata` as the `json`
  column stores it and `overage_key` when a credit paid, `CvGeneratorJob`; a failed insert or push
  resets to failed and refunds), failed → processing (`retry`: the same conditional UPDATE,
  `allow!` under `retry:<id>:<uuid>` or back to failed, `metadata` without the old `overage_key`
  and with the new one when a credit paid, the job with `OPTION_KEYS`; a failed push resets to
  failed and refunds), and processing → cancelled (`cancel`: the conditional flip, then
  `refund_overage` by `metadata["overage_key"]`). It also answers `regenerate` where no AI runs
  (not completed, no résumé, a live claim, nothing to pay with: claim, `allow!` blocked, release)
  and runs it inline (`generations/inline.rs`, with Bedrock) when a free use or a credit is left:
  gate, claim, `allow!` under `regenerate:<id>:<uuid>`, the worker's port of
  `CvGeneratorJob#perform` on the completed row, release; a raised run (the breaker's
  `OpenError` included) refunds the credit. Without Bedrock, or a run the worker's port would send
  back before the model, Rails answers before the first write. A reply the port would not store
  after the model answered: the use is given back (the free count `update_counters` -1, or the
  credit refunded), the claim dropped, and Rails runs the request again. Change both together.
- The Rust front door (`rust/app/src/units/ai_writes/generation_writes.rs`) also makes, for the same
  users: failed/cancelled/draft/pending → draft (`save_draft`, switch
  `RUST_ANYTHING_UNIT_CV_GENERATION_DRAFTS`: under the row lock, refusing processing and completed with
  `Status is invalid`, the model's validations), draft → processing (`resume_draft`, same switch: the
  conditional claim, `draft_options` as `metadata`, `allow!` under `draft:<id>:<uuid>` with a
  credit's key merged into `metadata`, or `reset_to_draft` and the 429; a failed push resets to the
  draft, refunds the credit and is Rails' 500), and processing → cancelled then deleted (`destroy`,
  switch `RUST_ANYTHING_UNIT_CV_GENERATION_DESTROY`: `cancel!` and its `refund_overage`, then the
  delete). Change both together.
- The Rust worker can run `CvGeneratorJob` (`rust/app/src/worker/generation.rs`, switch
  `RUST_ANYTHING_JOB_CV_GENERATOR_JOB`, only with `SEERA_RUST_WORKER=on`; rust/README.md Worker): the
  same transitions in the same order. Only a `processing` row named by `cv_generation_id` (the
  user's) runs; any other is left alone. Blank `resume_id` or a résumé not the user's: processing →
  failed at once (`fail_processing!` under the row lock, refund by `metadata["overage_key"]`), then
  killed (`sidekiq_retries_exhausted` runs, refund again by the job's `overage_key`, idempotent).
  Other errors keep the row `processing` with `error`/`error_backtrace` merged (`update_columns`);
  retries as Rails (`AiCircuit.retry_delay` or Sidekiq's backoff), exhausted → failed + refund.
  Success: a row cancelled after the AI call is not written; otherwise `record!` (row lock, skips
  `cancelled`, `update!` validations) then the conditional processing → completed. A job without
  `cv_generation_id`, a `regenerate` run, and a résumé Rust cannot draw fail and refund
  (`sidekiq_retries_exhausted`) before any other write. Each Ruby file it follows is pinned by
  SHA-256 (`generation::SOURCES`): any change to the job, `CvGenerator::*` or this model makes its
  jobs fail and refund until the port is checked and the
  digest updated. Change both together.
- Pollers: `cv_generations/new.html.erb` (2 s → 5 s after 1 min → 10 s after 5 min, up to
  `MAX_PROCESSING_TIME`, then "taking longer" linking to the generation); `show.html.erb` every 4 s up
  to `MAX_PROCESSING_TIME`.

## CV analysis

`ai_tools/app/models/cv_analysis.rb` — `cv_analyses.status` (default `pending`), `progress` (0–100),
`error_message`. States: `pending → processing → completed | failed`.

- pending: `CvAnalysesController#create`, after the PDF text is read and `usage_limits.consume!(:document_ai)`
  passes (free allowance only; no credit fallback).
- processing: `CvAnalysis#mark_processing!` (resets progress to 3, clears the error) on each attempt.
- completed: `mark_completed!`. failed: `fail_unfinished!` (lock) from `sidekiq_retries_exhausted` or the sweeper.
- Job: `CvAnalysisJob.perform(cv_analysis_id)`, `retry: 3`, returns early on completed/failed.
- No refund (nothing charged in credits). `progress` is written with `update_column` from the job's threads.
- Pollers: `SeeraProgress.poll` (`app/views/shared/_ai_progress.html.erb`), default 180 s then "taking longer" + "Check again".
- The Rust front door also makes the pending row (`rust/app/src/units/ai_writes/cv_analysis.rs`, switch
  `RUST_ANYTHING_UNIT_CV_ANALYSIS`; rust/README.md, AI requests: CV uploads) for every signed-in
  user: the same rate limit, `AiCircuit.busy?` read, the PDF read by `rust/app/src/pdf_reader/` (the
  gem's text, or the request goes to Rails), `consume!(:document_ai)` under the user row lock, the row
  (`extracted_text` encrypted as `encrypts` does), then `CvAnalysisJob` pushed. A failed push fails the
  row as the action's `rescue` does (`fail_unfinished!`). A change to `create`, the model's defaults or
  validations, the job's arguments or `sidekiq_options` must change it too.
- The Rust worker can run the job (`rust/app/src/worker/analysis.rs`, switch
  `RUST_ANYTHING_JOB_CV_ANALYSIS_JOB`, only with `SEERA_RUST_WORKER=on`; rust/README.md Worker): the same
  early return, `mark_processing!`, both parts streamed side by side (ConverseStream, `bedrock.rs`),
  `progress` written as `ProgressTracker` does (5-95, only up, every 0.75 s at most), the first failure in
  `PARTS` order raised, `merge_parts`, `mark_completed!`, `sidekiq_retry_in` (the breaker's delay, else
  Sidekiq's) and `sidekiq_retries_exhausted` (`fail_unfinished!`). Intermediate `progress` values depend
  on timing in both. A change to the job, `ProgressTracker`, the model's `mark_*!`/validations or
  `AiModel` must change it too.

## AI translation

`ai_tools/app/models/ai_translation.rb` — `ai_translations.status` (default `pending`), `metadata`
(`job_id`, `translation_id`, `overage_kind`, `error_code`, `resume_updated_at`). States:
`pending → processing → completed | failed`.

- pending: `Api::TranslationsController#build_translation` + `enqueue_translation`
  (`ai_tools/app/controllers/api/translations_controller.rb`): validate the row (no charge if invalid),
  `UsageGate.allow!` with `job_id` as key, save, then `AiTranslationJob.perform_async(..., translation_id)`.
  Enqueue error → `translation_enqueue_failed` fails and refunds.
- processing: conditional `pending → processing` update at the start of `AiTranslationJob#perform`;
  retryable provider errors keep it processing (`mark_translation_retryable`).
- completed: `update_translation_success`, in one transaction with the resume/work-experience write.
  On a draft resume only the translated fields are validated (`save_translated_resume!`, then
  `save(validate: false)`); a finished resume is fully validated.
- failed: `handle_translation_error` (non-retryable, refunds), or `AiTranslation#fail_unfinished!` from
  `sidekiq_retries_exhausted` / the sweeper (refunds via `AiTranslationJob.refund_overage`).
- Terminal: completed, failed (job returns early on both).
- Job: `retry: 3`, backoff `5 * (count + 1)` s.
- The Rust front door also makes the pending row (`rust/app/src/units/ai_writes/translations.rs`, switch
  `RUST_ANYTHING_UNIT_AI_TRANSLATE`; rust/README.md, AI requests) for every signed-in user: the
  same rate limit, `AiCircuit.busy?` read, `available?`, `allow!` with the `job_id` as key (a free
  use under the user row lock, or a credit; `charge.rs`), the row with `overage_kind` when a credit
  paid, then `AiTranslationJob` pushed with Rails' arguments. A failed push fails the row as
  `translation_enqueue_failed` does, refunding by `overage_kind` (no row: by the `job_id`). A change to the request actions, `build_translation`, the job's
  arguments or `sidekiq_options` must change it too.
- Status: `GET /api/translation_status/:job_id`, answered from the row; 404 `not_found` if none.
- Pollers: `pollTranslation` in `frontend/vite/components/MultiStepResumeForm.jsx` — 1 s × 30, then 5 s,
  up to 45 min; the result is applied to form state even after the "taking longer" notice.
- The Rust worker can run the job (`rust/app/src/worker/translation.rs`, switch
  `RUST_ANYTHING_JOB_AI_TRANSLATION_JOB`, only with `SEERA_RUST_WORKER=on`; rust/README.md Worker):
  the same `pending → processing` conditional update, early return on a finished row, prompts (read
  from the Ruby file), `AiModel.complete` through the same breaker rows, retryable failures kept
  `processing` with `retryable_error`/`last_error`/`error_code`, other failures `failed` with the same
  `error_code` and refund (a failed success save keeps its assigned quality, tokens and metadata, as
  Rails' dirty record does), the résumé summary and the completed row in one transaction,
  `sidekiq_retry_in` and `sidekiq_retries_exhausted`. `metadata.backtrace` is `[]`. Jobs without
  `translation_id`, work-experience translations and a résumé that is gone or invalid fail and refund
  (`sidekiq_retries_exhausted`) before anything else is written. A change to the job, `AiTranslation`'s validations, `fail_unfinished!`,
  `ProfessionalSummaryText` or `Resume`'s summary validations must change it too.

## CV import and LinkedIn import

`imports/app/models/cv_import.rb`, `linkedin_import.rb` — `status` (default `pending`), `error_message`,
`parsed_data`, `resume_id`. States: `pending → processing → completed | failed`.

- pending: controller saves the row, then `UsageGate.allow!(:document_ai, key: import.charge_key)`
  (`"cv_import:<id>"` / `"linkedin_import:<id>"`); blocked → row destroyed and a limit error.
- processing: `mark_processing!` per attempt. completed: `mark_completed!` under `with_lock`, unless terminal.
- failed: `CvImport.fail_active!` / `LinkedinImport.fail_active!` (conditional on pending/processing,
  refunds) from `sidekiq_retries_exhausted`, controller errors and the sweeper.
- Terminal: `TERMINAL_STATUSES` (`terminal?`); the job returns early on them.
- Jobs: `retry: 3`, backoff `10 * (count + 1)` s.
- LinkedIn: `update` and `save_to_cv` only on completed; `save_to_cv` is idempotent (row lock, returns
  the resume already linked).
- The Rust front door (`rust/app/src/units/linkedin_writes.rs`, switch `RUST_ANYTHING_UNIT_LINKEDIN_WRITES`)
  answers LinkedIn `update` (writes `parsed_data` and `updated_at` only when the permitted hash differs,
  never the status), `save_to_cv` when the résumé already exists (the same row lock, no write), and
  `destroy` (the row deleted, whatever its status). Making the résumé stays in Rails. Change both together.
- The Rust front door also makes the pending CV import (`rust/app/src/units/ai_writes/cv_import.rs`, switch
  `RUST_ANYTHING_UNIT_CV_IMPORT`) for every signed-in user: the row saved (`extracted_text`
  encrypted), `allow!` under `cv_import:<id>` (a free use, a credit, or blocked: the row destroyed,
  429 with `credits_upsell`), `CvImportJob` pushed with the id (and the charge key when a credit
  paid); a failed push is `fail_active!` and its refund. The PDF is read by
  `rust/app/src/pdf_reader/` or the request goes to Rails. The action's refusals (no file, not a PDF,
  over 10 MB, `CorruptedFileError`) come after the rate limit and save no row, charge nothing. A change to `create`, `charge_key`,
  `fail_active!`, the job's arguments or `sidekiq_options` must change it too.
- The same for the pending LinkedIn import (`rust/app/src/units/ai_writes/linkedin_import.rs`, switch
  `RUST_ANYTHING_UNIT_LINKEDIN_IMPORT`): `UsageGate.available?` (a free use, or billing on and
  the balance covers 2 credits) before the row, then the row, `allow!` under
  `linkedin_import:<id>` (blocked: the row destroyed, the limit with `credits_upsell`),
  `LinkedinImportJob` with the id (and the key when a credit paid), `fail_active!` and its refund
  on a failure after the row. The pages (`new`, `show`: a redirect to the status page until
  completed) are `rust/app/src/units/linkedin_pages.rs` (`RUST_ANYTHING_UNIT_LINKEDIN_PAGES`).
- Pollers: `CvImportModal.jsx` 2 s, after 3 min "taking longer" + "Check again" and 10 s polls (never a
  false failure); LinkedIn `status.html.erb` via `SeeraProgress.poll` (180 s, then "Check again").
- The Rust worker can run both jobs (`rust/app/src/worker/imports.rs`, switches
  `RUST_ANYTHING_JOB_CV_IMPORT_JOB` / `RUST_ANYTHING_JOB_LINKEDIN_IMPORT_JOB`, only with
  `SEERA_RUST_WORKER=on`; rust/README.md Worker): the same early return on a terminal row,
  `mark_processing!`, `mark_completed!` under the row lock unless terminal, `sidekiq_retry_in` and
  `sidekiq_retries_exhausted` (`fail_active!` with the error's message, then `refund_overage`), and
  `AiModel.complete` through the same breaker rows. A change to the jobs, the models' validations,
  `fail_active!` or `AiModel` must change it too.

## Resume draft

`resume_builder/app/models/resume.rb` — `resumes.is_draft`, `draft_data` (incl. `current_step`, `saved_at`).

| Transition | Method |
|---|---|
| new draft | `ResumesController#new` / `find_or_create_draft_resume` (`save(validate: false)`; reuses an empty starter draft) |
| autosave | `POST /resumes/:id/save_draft` → `Resume#save_draft` under `with_lock`; `base_updated_at` older than the row → 409 with the current `updated_at` |
| draft → finished | `PATCH /resumes/:id` (JSON) → `finish_resume`: replaces sections, sets `is_draft: false`, full validation; idempotent on retry |
| open a draft | `resume_draft` → redirect to edit; it stays a draft (`can_be_resumed?` is `draft?`) |
| coach → finished | `ResumeBuilder::PublicApi.create_from_draft` (one transaction) |

- The Rust front door runs `ResumeDraftDeduplicator` itself before
  the résumé list and `new` (`rust/app/src/units/draft_dedup.rs`): each doomed draft destroyed as
  `destroy` does (its sections, AI translations and CV generations deleted with it: none of those
  models has a callback), in its own transaction; a group with an `updated_at` tie is left alone (503). Its `save_draft` answers the `rescue`'s 422 for
  `RecordNotFound` and `RecordInvalid`, writing nothing. No status, nothing charged.
- `save_draft` never turns a finished resume back into a draft. Saving renders no PDF; PDFs are drawn
  on request by `Api::TranslationsController#export_pdf` → `CvBuilderPdfJob#perform` (inline).
- `GET /resumes/:id/generate_pdf` draws the saved résumé's PDF (`ResumePdfService`): no row is written,
  nothing is charged; it counts in the `pdf` rate limit (10 a minute per user, Solid Cache, plain-text
  429). A preview of a résumé with draft data first saves the draft into it (`ResumeDraftSync`). The
  Rust front door (`rust/app/src/units/resume_pdf.rs`, switch `RUST_ANYTHING_UNIT_RESUME_PDF`) draws it
  too, counting the same rate limit, and leaves that preview to Rails; with no Rails it runs the sync
  itself for a draft whose sections make no row (the header picked, every section's rows deleted,
  written after the count and the drawing), and leaves any other to Rails.
- Background writers (translation job) must not fail on a draft's missing fields; see AI translation.
- The Rust front door (`rust/app/src/units/resume_drafts.rs`, switch `RUST_ANYTHING_UNIT_RESUME_DRAFTS`)
  also serves autosave and open a draft, with the same lock, 409 rule and model validations, and sends
  anything else to Rails. With no Rails it also serves `POST /resumes/new/save_draft`:
  `find_or_create_draft_resume` (the newest empty starter draft with the form's header assigned, or a
  new draft, `save(validate: false)`, written before the lock as Rails does), then the same autosave. A change to `Resume#save_draft`, its validations or `resume_draft` must change
  it too (rust/README.md, Résumé writes).
- `ResumesController#new` is served by the front door too (`rust/app/src/units/resume_index.rs`, switch
  `RUST_ANYTHING_UNIT_RESUME_INDEX`) for a user with at most one draft: the empty starter redirect or a
  new draft with the same columns. A change to `new`, `empty_starter_draft?`, `current_draft_step` or
  `ResumeDraftDeduplicator` must change it too.
- draft → finished (`finish_resume`) and the HTML `update`/`create` are served by the front door too
  (`rust/app/src/units/resume_update.rs`, switch `RUST_ANYTHING_UNIT_RESUME_UPDATE`), with the same
  validations, sections replaced in one transaction, and Rails for anything the models refuse. A change
  to `finish_resume`, `resume_params` or the section models' validations must change it too.

## Coach turn and send_to_seera

No status column. `Coach::Chat#turn_running?` (`coach/app/models/coach/chat.rb`): the newest message is
the user's, not ended (`Message#turn_ended?` = `updated_at > created_at`), and younger than
`Chat::TURN_TIMEOUT` (2 min, so a crashed job can't block the chat).

- start: `Coach::ChatsController#message` under `@chat.with_lock`: busy → 409; save message;
  `Coach.charge!` (key `coach_message:<message id>`); then `Coach::TurnJob.perform_later(chat_id, message_id)`.
- end: `TurnJob` saves the assistant message (turn over). On error it never re-raises (a retry would
  send a second reply); if no reply was saved it calls `end_turn!` on that message and `Coach.refund!`.
- Proposals: `settle_proposal` changes `proposals`/`draft` under the chat lock.
- `send_to_seera`: under the chat lock, returns `coach_chats.resume_id` if that resume still belongs to
  the user, otherwise creates one with `create_from_draft` and stores its id.
- Client: `CoachChat.jsx` watchdog, 60 s without a chunk → timeout notice with reload.
- The Rust front door (`rust/app/src/units/ai_writes/coach.rs`, switch `RUST_ANYTHING_UNIT_COACH_WRITES`)
  also starts a turn, for every signed-in user `Coach.enabled_for?` lets in: the same rate limit,
  `AiCircuit.busy?` read (queue `coach`), daily cap (none with `unlimited_coach`), chat row lock,
  `turn_running?`, the message saved with `content` encrypted as `encrypts` does, `Coach.charge!`
  in the same transaction (free with `unlimited_coach`, billing off or within
  `COACH_FREE_MESSAGES`, else `Credits.spend!` under `coach_message:<message id>`; blocked rolls
  the message back, 402), then `Coach::TurnJob` pushed as `perform_later` pushes it. It also makes a scratch chat, rejects a proposal (`proposals - [proposal]`
  under the lock, no broadcast) and answers `accept`/`reject` of a missing proposal and the
  `send_to_seera` redirects that make no résumé. It also makes an import chat (`path=import`): the
  same rate limit, `AiCircuit.busy?` and daily cap before anything is written, then in one
  transaction the chat with its draft, the user's message and `Coach.charge!` under
  `coach_message:<message id>` (blocked rolls both back, 402), then `TurnJob`; a PDF Rust cannot
  read is refused (422, `coach.import.unreadable`) before any of it. `accept` of a found proposal runs `Coach::Draft.rewrite`
  under the chat lock and writes `draft` and `proposals` (`proposals` only when the rewrite is
  refused, 422), and broadcasts the new draft when it changed. `send_to_seera` that must make the
  résumé runs `create_from_draft` (with `ResumeDraftSync`) under the chat lock in the same
  transaction that stores `coach_chats.resume_id`; nothing is charged. A draft the validations
  refuse (`RecordInvalid`) rolls it all back and answers public/422.html, as Rails' `rescue_responses` do. A change to `create`,
  `message`, `turn_running?`, `charge!`, `settle_proposal`, `Coach::Draft`, `PublicApi`,
  the job's arguments or queue must change it too.
- Rust's POST /coach/chats holds pg_advisory_xact_lock per user, and a repeat within 30 s returns
  the first chat (no second charge). A TurnJob push failure ends the turn and refunds before the
  500. A draft value `send_to_seera` cannot write (a NUL, a section that is not a list) answers
  the same 422 page as `RecordInvalid`, nothing written.
- `TurnJob` can run in the Rust worker (`rust/app/src/worker/coach.rs`, switch
  `RUST_ANYTHING_JOB_COACH_TURN_JOB`, only with `SEERA_RUST_WORKER=on`): the same end of a turn
  (the reply saved, or `end_turn!` and `Coach.refund!` with the same ledger keys), the same
  `AiCircuit.call` around the extraction and the reply, the same row locks for `save_section` and
  `propose_rewrite`, the same broadcasts as Solid Cable rows. Every Ruby file it follows is pinned
  by SHA-256: a change to the job, `Coach`, the agent, tools, draft, judge, extract, `Chat`,
  `Message`, `Credits` or `AiCircuit` makes its jobs fail and refund until the port is checked.
- A `TurnJob` the worker cannot run (not ready, arguments it does not read, a message it cannot
  decrypt), or one that dies, ends as its rescue does (`coach_turn_exhausted`): under the chat row
  lock, unless the next message after the turn is the assistant's reply, the turn's user message
  ended (`touch`, once) and `Coach.refund!` under `refund:coach_message:<id>` in one transaction, then
  `error` broadcast. Running it again, or after the job's own rescue, refunds nothing more.
- The stream can be served by the Rust front door (`rust/app/src/units/cable.rs`, switch
  `RUST_ANYTHING_UNIT_CABLE`, off unless `rust`): the same Warden user from the session, the same
  `Coach::ChatChannel` check (the user's own chat or `reject_subscription`), and the same Solid Cable
  rows polled every 0.1 s from the newest one at subscription. It changes no state. A change to the
  channel, the connection, config/cable.yml or the broadcast shapes must change it too, or keep the
  switch unset.

## Seera Apply fetch and match

No status column. `job_applications/app/jobs/job_applications/fetch_postings_job.rb`, daily 04:30
(`config/schedule.yml`), no-op unless `SEERA_APPLY_ENABLED` or `SEERA_APPLY_TESTERS`.

- Fetch: re-seeds `apply_employers` from `config/employers.yml`, then per employer upserts postings by
  `[employer_id, external_id]` and sets `closed_at` on ones the feed no longer lists. A failing feed
  writes `last_error` and never stops the run. Retention: closed > 90 days deleted (matches cascade),
  `apply_ai_usages` > 30 days deleted. Then enqueues `MatchJob`.
- Match: `MatchJob(user_id = nil)`; also enqueued by `PreferencesController#update` (skipped while
  `AiCircuit.busy?`). The Rust front door makes that enqueue too (`rust/app/src/units/ai_writes/apply.rs`,
  switch `RUST_ANYTHING_UNIT_MY_JOBS_WRITES`): the preference saved, then `MatchJob` pushed when titles or
  cities changed and the breaker and the `default` queue allow it. Change both together. A posting is scored once per user (unique `[user_id, posting_id]`, `insert_all`).
  Budget: `DAILY_SCORE_LIMIT` (40) postings per user per day in `apply_ai_usages.scores`, reserved per batch
  before each AI call under a row lock (`AiUsage.reserve!`), so concurrent runs can't exceed it; a failed call
  keeps its reservation. `AiCircuit::OpenError` gives the reservation back and ends the run. No charge.
- The Rust worker can run `FetchPostingsJob` and `MatchJob` (`rust/app/src/worker/apply/fetch.rs`,
  `matching.rs`; switches `RUST_ANYTHING_JOB_JOB_APPLICATIONS_FETCH_POSTINGS_JOB` and `..._MATCH_JOB`,
  only with `SEERA_RUST_WORKER=on`; rust/README.md Worker): the same seeding, feeds (one request per
  page, as each fetcher asks), Gulf filter, upsert, closing, `last_error`, retention, batches,
  reservations and `insert_all`, checked against Rails on fake boards before Rails was removed.

## Seera Apply applications

`job_applications/app/models/job_applications/application.rb`: `apply_applications.status` (default
`preparing`), `hold`, `error_code`, `attempts`, `claimed_at`, `submit_clicked_at`, `charge`. One row per
(user, posting). Terminal: `sent | failed_fallback | skipped`. Gate: `JobApplications.enabled_for?`.

| From → to | Where |
|---|---|
| new → preparing | `QueueJob` (score ≥ 8, `profile.sending?`, `DAILY_PACK_LIMIT`), `insert_all` unique `[user_id, posting_id]` |
| preparing → needs_answer / needs_approval / queued | `finish_pack!` (missing required answers / fewer than 3 sent / otherwise) |
| preparing → failed_fallback | `unsupported` (manual channel, pack kept) or `prepare_failed` (retries exhausted; in the Rust worker also at once for a pack it cannot build: settings missing, a résumé it does not draw) |
| needs_answer → needs_answer | `answer!` with some required answers still missing (answers merged, `missing` shrinks) |
| needs_answer → needs_approval / queued | `answer!` |
| needs_approval → queued | `approve!` (sets `approved_at`, enqueues `SendJob`) |
| needs_* / queued → skipped | `skip!` |
| queued → failed_fallback | `closed` (posting closed, found by `Sender#claim!`) |
| queued → sending | `Sender#claim!` under `profile.with_lock`; holds (`paused`, `daily_cap`, `no_credits`) keep it queued |
| sending → sent | confirmed submit or SES MessageId; then `charge!` (`UsageGate.allow!`, key `job_application:<id>`) |
| sending → queued | `Retryable` before Submit, `attempts < 3` |
| sending → failed_fallback | `captcha`, `unknown_field`, `no_form`, `timeout`, `dry_run` (proof kept), `unconfirmed` (error after the click), `send_error` (other error before it); before any disclosure: `unsupported` (no submitter, or no recipient host/email), `prepare_failed` (no CV PDF) |

- Charge only after `sent` is committed. Nothing is ever charged on a failure, so there are no refunds.
  The first 3 are free (`UserUsageLimits` `job_application`); after that it costs 5 credits, or the row is
  held as `no_credits` while billing is off for the user. `charge!` runs under the application row lock
  and only while `charge` is nil, so a free use is never consumed twice; `:blocked` after a confirmed
  send is stored as `uncollected` and reported to Sentry.
- Never resubmit after `submit_clicked_at` is set. Submitters set it with `mark_submit_clicked!`
  (conditional on `sending` and no earlier click) and don't click when it returns false.
- Claim holds: consent withdrawn or paused → `paused` (an approved row still goes while paused, owner
  decision 7); 5 sent or sending today (Asia/Riyadh, by `claimed_at`) → `daily_cap`;
  `UsageGate.available?` false → `no_credits`. Another of the user's rows `sending` leaves it queued
  with no hold. Only one row per user is `sending` at a time.
- The Rust front door also makes `approve!` and `skip!` (`rust/app/src/units/ai_writes/apply.rs`, switch
  `RUST_ANYTHING_UNIT_MY_JOBS_WRITES`): the same rate limit, the same conditional `update_all`, and
  `SendJob` pushed (`retry: false`, queue `apply_browser`) only when `approve!` moved the row. It also
  writes the profile's consent and switch (`give_consent!`, `pause!`, `turn_off!`) as
  `ProfilesController#update` and `#sending` do, and `answer!` (`needs_answer` → `needs_answer`,
  `needs_approval` or `queued` in one conditional update, `approval_required` or fewer than
  `APPROVALS_REQUIRED` sent; then the non-sensitive answers into `saved_answers` under the profile's
  lock). It refuses to load when the lines it ports change. A change to `transition!`, these
  methods, `SendJob`'s options or the profile's validations must change it too.
- Auto-queued rows (from `finish_pack!` or `answer!`) wait for `DispatchJob`, which paces sends; only
  `approve!` enqueues `SendJob` at once.
- Jobs: `PrepareJob` (`default`, AI retries as in "AI breaker", 3 attempts for other errors),
  `SendJob` (`apply_browser`, no retry, one Chromium per host through `BrowserSlot`, Redis key
  `seera_apply:browser`, 300 s TTL; busy slot → re-enqueued in 1 minute), `DispatchJob` (`*/15`, one
  `SendJob` per user per run, skipping users with a row `sending`).
- Sweeper: `Application.fail_stale!(older_than: 30.minutes.ago)`:
  - `preparing` → `failed_fallback`/`prepare_failed`;
  - `sending` with no click → `queued` (or fallback `timeout` once attempts are used up);
  - `sending` after the click → `failed_fallback`/`unconfirmed`;
  - `sent` with `charge` nil → `charge!`.
- Retention: `purge_old!` (called by the fetch job) deletes the documents of terminal rows untouched for
  90 days and clears `answers`/`cover_letter` after 180. Postings deleted by the fetch cleanup cascade.
- PDPL: one `apply_disclosures` row per send attempt that reaches a submitter, written before the submit, `outcome`
  `sent | fallback | retry | error` afterwards. Kept for the life of the account.
- The Rust worker can run `QueueJob`, `PrepareJob`, `SendJob` and `DispatchJob`
  (`rust/app/src/worker/apply/`: `queueing.rs`, `prepare.rs`, `send.rs` with `browser.rs`, `mod.rs`;
  switches `RUST_ANYTHING_JOB_JOB_APPLICATIONS_<CLASS>`, only with `SEERA_RUST_WORKER=on`; rust/README.md
  Worker) with every transition above made by the same conditional `UPDATE` (`status` in the from-set),
  the same holds, caps (Asia/Riyadh day), consent and approval checks, `SEERA_APPLY_DRY_RUN`, disclosure
  before the submit, `mark_submit_clicked!` before the click, proofs stored as `apply_documents`
  (`proof`, JPEG; `.eml` for email) and `charge!` as `UsageGate.allow!` makes it. `PrepareJob`'s
  `retry_on` is ActiveJob's (`exception_executions`, 3 attempts at 3 s with 15% jitter, 5 at 60-90 s for
  an open breaker, then `prepare_failed`); `SendJob` drives headless Chromium through chromiumoxide
  (`CHROMIUM_PATH`, Ferrum's flags, requests limited to the ATS's hosts) and never retries; a busy
  `BrowserSlot` puts it in the `schedule` set 60 s out, which the worker's poller moves back. A change to
  any of these methods, the submitters' selectors or scripts, or `emails/application.text.erb` must
  change the Rust side too (its pinned digests make the jobs fail terminally until it does).
- A Rust worker job that dies (retries used up, or `retry: false`) is reported to Sentry as
  `DeadJobReporter` does: message `Sidekiq job died: <class>`, tags `job_class`, `queue` (without
  `rust_`) and `error_class`, fingerprint `["sidekiq-dead-job", class, error_class]`.

## Credit purchase (Moyasar)

`billing/app/models/credit_purchase.rb` — `status` (default `pending`), `paid_at`, `moyasar_invoice_id`
(unique). States: `pending → paid | failed`. `billing/app/services/billing/checkout.rb`:

- pending: `Checkout#start!`; invoice creation or save error → `failed`.
- paid: `Checkout#settle!` (redirect and callback both call it) reads the invoice from Moyasar, checks
  id/amount/currency, then under `with_lock` grants credits (key `purchase:<id>`) and sets paid.
- failed: `fail!` when Moyasar says expired/failed/canceled; only from pending.
- Terminal: paid, failed. No sweeper: a pending row changes only when settle! sees a final invoice.
- The Rust front door settles Moyasar's callback itself (`POST /credits/moyasar/callback`,
  `rust/app/src/units/buy/callback.rs`, switch `RUST_ANYTHING_UNIT_MOYASAR_CALLBACK`) with the same
  `settle!` as the redirect: paid stays paid (no fetch), else the invoice fetched with the secret key,
  `failed` from pending, or the `purchase:<id>` grant and `paid` under `FOR UPDATE`; `head :ok`, 503
  on Moyasar's error. `MOYASAR_API_URL` (unset in production) points the client at the recording's sink.
  The Rust client goes through `http_proxy` (then `HTTP_PROXY`, `no_proxy`, loopback skipped) as
  Net::HTTP does, so the recorded `callback-*` and `credits-*` cases settle in Rust under the
  recorder. A `GET` callback is Rails' routing 404; no state changes.
- The Rust front door can do `start!` (`POST /credits/purchase`, switch `RUST_ANYTHING_UNIT_CREDITS_PURCHASE`)
  and the redirect's `settle!` (`GET /credits/complete`, `RUST_ANYTHING_UNIT_CREDITS_COMPLETE`) in
  `rust/app/src/units/buy/purchase.rs`: the same pending insert, `failed` on any invoice error, and
  under `FOR UPDATE` the `purchase:<id>` grant, then `paid`. Both speak HTTPS to Moyasar and run with
  `SENTRY_DSN` set: the same failures reach Sentry from Rust (the `[billing]` error logs, an error event
  for each 500; `rust/app/src/effects/sentry_report.rs`, rust/README.md, Buying with Sentry), and the
  invoice calls carry an `http.client` span's trace headers. A request with an incoming Sentry trace
  stays with Rails. A paid invoice that does not match logs `[billing] invoice ... does not match` from
  both. Change both together.

## Credit wallet and ledger

`users.credit_balance` + `credit_ledger_entries` (`idempotency_key` unique). `billing/app/services/billing/credits.rb`:
every change is `insert!` under `user.with_lock`; a repeated key is a no-op. `spend!` refuses overspend.
`ensure_signup_bonus!` (key `signup_bonus:<user id>`, skipped when `SIGNUP_BONUS_CREDITS=0`).
Refunds are `grant!` with key `refund:<charge key>`. Reasons: `CreditLedgerEntry::REASONS`.
The Rust front door (`rust/app/src/units/billing.rs`, `Ledger`) makes one of these writes too: the
signup bonus, when `GET /credits` or the résumé edit page's credit chip asks for the balance, as `record!`
does (user row `FOR UPDATE`, key looked up, `update_column` then the entry, one transaction). The
coupon and purchase grants of `rust/app/src/units/buy/` go through the same `record`, and so do the
AI requests' charges and refunds (`rust/app/src/units/ai_writes/charge.rs`: `UsageGate.allow!` with
`spend!`'s signup bonus, lock, key and balance checks, `refund!`, `Coach.charge!`). Any other wallet
change stays in Rails; change both together.

## Free-tier counters

`users.summary_translations_count`, `jobs_translations_count`, `job_based_generations_count`,
`document_ai_count`, `job_applications_count` (Seera Apply sends, consumed only after a confirmed send). Only increase, only via `UserUsageLimits#consume!` (`accounts/app/services/user_usage_limits.rb`)
under the user row lock. `UsageGate.allow!` uses them before credits. Never decremented on failure.
The Rust front door's translation requests, job-based CV generation (create, retry, resume_draft), CV import and CV
analysis take a free use the same way (row `FOR UPDATE`, the count
again, `+ 1` with no `updated_at`) for every user, the coupons' bonuses and `unlimited` read from
`CouponRedemptionStore` as `UserUsageLimits` reads them (`rust/app/src/units/ai_writes/charge.rs`);
then credits while billing is on.

## OTP

`accounts/app/models/otp_verification.rb` — `verified`, `expires_at` (10 min), `failed_attempts` (max 5).
Derived states: pending (`scope :valid`), verified, expired, burned.

- created: `OtpVerification.generate_for` (one transaction: delete old codes for the email, create).
- verify: `verify!` reserves an attempt atomically, compares, then `verified: false → true` conditionally.
- `SendOtpEmailJob` takes the id and sends only if the code is still `valid`.
- `DataRetentionJob` deletes codes after 1 day.
- The Rust worker (`seera worker`, `rust/app/src/worker/`, rust/README.md Worker) runs `SendOtpEmailJob`
  and `DataRetentionJob`: the same `valid` read before mailing, the same deletes and clears, and Sidekiq's retry
  rules (rust_ queues, `retry` set, `dead` set). A change to either job, `OtpVerification.valid`,
  `SeeraEmail`'s views or copy, `AmazonSesService` or the retention periods must change it too.
  `rust/app/src/worker/routing.rs` decides which jobs go to it.
- The Rust front door does `generate_for`, `verify!` and the enqueue too (`rust/app/src/units/otp/`, rust/README.md Email code), the job's Sentry trace headers included (`rust/app/src/effects/sentry.rs`, rust/README.md Email code with Sentry): change both together, and the Sentry setup (`config/initializers/sentry.rb`, `lib/sentry_traces_sampler.rb`, the sentry gems) with them.

## Coupons (unchanged by owner decision)

`config/coupons.yml` (`ConfigCoupon`, `CouponRegistry`) plus the Redis sets in `CouponRedemptionStore`
(memory backend in tests). `CouponService.redeem`: `redeemable?` → `allowed_for?` → `redeemed?` →
`redeem!` → `Credits.grant!` (key `coupon:<code>:<user id>`). The `coupons` / `coupon_redemptions` tables
are not used. Known gaps (no global cap, `active: false` does not revoke perks, Redis is the only record)
are left as they are on purpose; don't "fix" them without the owner.

The Rust front door redeems too (`POST /profile/redeem_coupon`, switch `RUST_ANYTHING_UNIT_REDEEM_COUPON`,
`rust/app/src/units/buy/coupon.rs`): the same `config/coupons.yml` (or `COUPONS_FILE`), the same Redis
set (`SISMEMBER`, then `SADD`) and the same `coupon:<code>:<user id>` grant. It answers only when the
file reads the same in Rust as in Psych; anything else, and `POST /api/redeem_coupon`, stays in Rails.
Change both together.

## Privacy consent

`users.privacy_accepted_at`, `privacy_policy_version`, written only by `User#record_privacy_consent!`.
OTP: `send_otp` needs the consent flag; `verify_otp` records it when the flag is sent. The Rust `verify_otp` (`rust/app/src/units/otp/verify.rs`) writes the same two columns. Social sign-in
(`accounts/app/services/social_sign_in.rb`) needs consent or an earlier `privacy_accepted_at`; for
Google the Rust front door does the same (`rust/app/src/units/google.rs`, rust/README.md Google
sign-in), new user and identity included: change both together. The
version is stored but not yet compared with `PrivacyPolicy::VERSION` (no re-consent on a policy bump).
