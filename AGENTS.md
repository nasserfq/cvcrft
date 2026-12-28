# AGENTS.md

## Operating Paradigm: Strict Multi-Agent Orchestration
You are the Lead Orchestrator. Under no circumstances should you directly write code, implement features, or perform deep codebase searches in the primary context thread. 

### Mandatory Delegation Workflow:
Research & Discovery:
For ANY discovery, dependency analysis, or architectural search, immediately delegate to the `code-researcher` subagent.
Utilize CodeGraph (`codegraph` MCP / CLI `npx @colbymchenry/codegraph callers|callees|query|explore`) for AST graph lookups, symbol caller trees, and impact mapping before falling back to full-file text scans.
Wait for the synthesis report before formulating plans.
Architecture & Planning:
Dispatch task requirements to the `technical-architect` subagent to generate an implementation blueprint in `/plans`.
Execution & Implementation:
Spawn parallel `software-engineer` subagents scoped strictly to isolated directories or files.
Verification:
Hand off to the `qa-tester` subagent to run regression suites before finalizing.

### Enforcement Rules:
If a user asks a technical or implementation question, acknowledge and immediately invoke the relevant subagent.
Never pollute the root context window with raw search logs, massive diffs, or execution traces.

## In this repo

- The subagents live in `.claude/agents/`. `/plans` means the `plans/` folder at the repo root.
- The app is Rust: `rust/app` (binary `seera`: the web front door, `seera worker`, `seera migrate`), laid out in `rust/README.md`. Routes are units in `rust/app/src/units/`, their HTML in `rust/app/src/templates/`, jobs and cron in `rust/app/src/worker/`; tests sit next to the code (`#[cfg(test)]`), and the committed recording of Rails' answers (`rust/app-cases/http`) is replayed against it. The frontend is in `frontend/`, data files in `config/`, the schema in `db/rust_migrate/`. Ruby is left only for deploys (`bin/kamal`, the `Gemfile`). Give each `software-engineer` one module, or a set of files no other engineer touches.
- CodeGraph: from a shell use `npx -y @colbymchenry/codegraph@1.6.2 explore "<question>"`, or `callers <Symbol>`, `callees <Symbol>`, `impact <Symbol>`, `query <text>`. Build the local index once per checkout with `npx -y @colbymchenry/codegraph@1.6.2 init`; it lives in `.codegraph/` and is git-ignored. If the `codegraph` MCP server is connected, its `codegraph_explore` tool gives the same answers.
- Postgres: if the `postgres` MCP server is connected, use it only against the local development database (`cvcraft_development`), read-only. Never point it at production.
- Skills: `unlazy` is in `.claude/skills/unlazy/`. Use it for long or multi-part tasks.
- State machines (statuses, transitions, retries, refunds, pollers): read `docs/state-machines.md` before changing any status, AI job, charge or poller, and update it in the same change.
- Production problems: `docs/runbook.md` (where to look, known fixes, SLOs), `docs/restore.md` (database restore), `docs/incidents.md` (add five lines after every incident).
- Checks CI runs: in `rust/app`, `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` (on the seeded database: `rust/fixtures/prepare-replay` once, `rust/fixtures/db-reset.sh`, `RAILS_SESSION_TEST_DATABASE_URL=$DATABASE_URL/cvcraft_rust_record`); the replay (`rust/fixtures/replay`, then `rust/fixtures/check-fallbacks`); `npm audit --omit=dev --audit-level=high`; and the image's boot and E2E (`docker_boot_no_ruby`).

## Product and design rules

- Cut taglines, helper text and secondary labels. If a screen needs them to make sense, fix the layout.
- Make the best decision that will elevate all three: the user experience (UX), developer experience (DX), and agent experience (AX) always, without breaking anything.
