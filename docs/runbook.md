# Runbook: when production breaks

## 1. Where to look

| Question | Look at |
|---|---|
| Is the site up? | UptimeRobot, or open `https://cvcrft.com/up` (it reports `database` and `redis`) |
| What is erroring? | Sentry › Issues (project ruby-rails), newest first; the release tag is the git SHA |
| Are AI jobs succeeding? | `/admin/health` (success rate, p95 time, queues, dead jobs) |
| Stuck or dead jobs? | `/sidekiq` › Retries / Dead |
| Raw logs | Mac: `bin/kamal app logs -f` (web) and `bin/kamal app logs -r worker -f` |
| Server busy? | `ssh -i ~/.ssh/cvcraft_netcup root@159.195.9.248 'uptime; free -m; df -h /'` |

## 2. Known problems and their fix

**Deploy says "Deploy lock found".** The workflow releases it on failure now. If it still happens:

```
ssh -i ~/.ssh/cvcraft_netcup root@159.195.9.248 'rm -rf .kamal/lock-cvcraft'
```

**A release broke something.** Actions › Rollback › Run workflow (leave the version empty for the previous
one). Rollback does not undo migrations; if data must go back too, follow `docs/restore.md`.

**A route answers wrongly or 503s** (`front door:` lines in `bin/kamal app logs`; a request no unit answers
logs `front door: fallback ... status=503`). There is no Rails to hand it back to, and no switch turns one
route or job off: roll back (above) and fix the unit in `rust/app/src/units/` (names in `rust/README.md`) or
the job in `rust/app/src/worker/`.

**Boot fails with `seera migrate:` lines.** The web role runs `seera migrate` before it starts
(bin/docker-entrypoint). A file in db/rust_migrate/ that fails: fix it and Deploy, or roll back. To see what
the lint says without booting: `bin/kamal app exec --reuse "./bin/seera-front-door migrate lint"`.
"Rails migrations have not run" means the database lacks a version the primary baseline
(db/rust_migrate/baseline/primary.sql) lists, which only a database from before the baseline can: restore
it (`docs/restore.md`).

**`/up` says redis or database is down** (often after a netcup reboot). Mac:

```
bin/kamal accessory reboot redis
bin/kamal accessory reboot db
bin/kamal app boot
```

**"AI is busy" for everyone.** The AI circuit breaker is open after repeated Bedrock failures; it closes by
itself after a minute. Check Sentry for the Bedrock error (throttling, model access, max_tokens) and the
AWS Health dashboard.

**AI replies cut off / Bedrock validation error.** A `max_tokens` above the model's limit (Nova Lite: 10,000).

**Jobs piling up.** `/admin/health` queue sizes. New AI work is refused above the queue limit, so users see
"busy" instead of waiting forever. Restart the worker: `bin/kamal app boot -r worker`.

**Seera Apply sends failing with `unknown_field`.** An ATS changed its form markup; the test fixtures are
snapshots, so this shows as a rise in `unknown_field` fallbacks (`apply_applications.error_code`), not a
test failure. Refresh `rust/fixtures/ats_forms/` from the live form and update that submitter.

## Test user

`https://cvcrft.com/test-login` signs one dedicated account in with a token instead of an emailed code,
so the owner or a browser agent can test every feature on the live site. It counts as a tester for
billing, the coach and Seera Apply, with normal quotas and credits.

- `TEST_LOGIN_TOKEN`: the token, 32+ characters (`openssl rand -hex 32`). GitHub repo secret.
- `TEST_USER_EMAIL`: the account it signs in as; created on first use. GitHub repo secret.
- Off (the page is a 404) while either is unset or the token is shorter than 32.
- To turn it off: delete the `TEST_LOGIN_TOKEN` secret and run Deploy. Each sign-in logs `[test-login]`.
- Actions › E2E › Run workflow (`.github/workflows/e2e.yml`, `e2e/live.mjs`) signs in with it and checks the main pages,
  autosave, the PDF, credits, the coach and profile in Chromium, then deletes its draft and signs out. No credits, no AI.
  Screenshots and the summary are the run's `e2e-live` artifact. One run is one of the 5 sign-ins allowed per 10 minutes.

## 3. Service levels

| SLI | SLO | Where |
|---|---|---|
| Site uptime | 99.5% per month | UptimeRobot |
| AI jobs completed vs failed (24 h, at least 20 finished) | 98% | `/admin/health`; `SloCheckJob` reports to Sentry hourly when below |

When an SLO is missed two weeks running, fix reliability before new features.

Recurring jobs (config/schedule.yml) run from the Rust worker (`seera worker`, the worker role; it logs
`worker: cron: <name> ... to <queue>` per run). A run missing: check the worker role is up
(`bin/kamal app logs -r worker`), then the `cron_job:default:<name>:enqueued` set in Redis
(docs/state-machines.md).

## 4. After an incident

Add five lines to `docs/incidents.md`.
