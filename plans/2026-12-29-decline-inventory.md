# Decline inventory (U6 sweep), 2026-12-29

A decline is a unit answering `None`, which ends in `original::proxy`. With no Rails that is a
plain 503 (`front door: no original to answer this`). This file lists every path that can still
get there after U1–U6, what reaches it, and the decision taken. The tripwire is in place now:
every 503 goes to Sentry (`original::report_decline`: unit, why, route pattern, no params). The
test `front_door_tests::no_break_test_input_reaches_the_503` fires the battery below. It needs the
recording's environment (`. rust/fixtures/env.sh`, `RAILS_ENV=production`,
`VITE_RUBY_PUBLIC_OUTPUT_DIR=vite-rust-record`, `RAILS_SESSION_TEST_DATABASE_URL`) and is skipped
without `SECRET_KEY_BASE`.

Counts at the end of the sweep: 93 `original::{fallback,declined,proxy}` call sites in 60 files,
56 `Outcome::Rails` sites in the worker (all terminal now, U1), and about 620 `?` / `return None`
points inside unit handlers. The `?` points are grouped by cause below. They were not each fixed
one by one.

## Shared causes (one fix covers every unit)

| Path | Trigger | Decision |
|---|---|---|
| `html::Query::read` (`units/html/mod.rs`) | signed-in page with a query key it does not read (`?a[]=1`, `?x[y]=1`, `?b;c=1`) | **fixed**: signed-in sessions ignore unknown keys. Anonymous pages still decline to their `public::Door`, which answers as Rails does. |
| same | query Rack cannot parse (`%ff`, `%zz`, `a=1&a[]=2`) | **fixed**: `original::before_any_unit` answers public/400.html (Rails' `BadRequest`). |
| same | `?format=` on a page that does not read it | left: it changes what Rails renders. Only a hand-typed URL reaches it. |
| `html::Visit::read_why` `xhr` | `X-Requested-With` on a signed-in page | **fixed**: rendered as without it. Anonymous pages still go to `public::Door`. |
| `html::html_accept` | `Accept: text/html,application/xhtml+xml` (HTML listed first, no `*/*`) | **fixed** for signed-in pages (`html_first`). |
| same | `Accept: image/webp` or a repeated `Accept` | **fixed**: `before_any_unit` answers the empty 406 (`UnknownFormat`) after the filters. |
| `buy::back_location` | odd `Referer` (`%zz`, `#`, userinfo, IPv6, a second header) on purchase, coupon, coupon API, AI refusals, locale | **fixed**: goes to `/`, as `redirect_back` does when `URI` raises. |
| `draft_dedup::doomed` | a draft whose signature Rust cannot compute (a float, `C#` in a nested string), a tie, a draft with callbacks | **fixed**: the draft is kept and the page answers. Before, `/resumes` and `/resumes/new` declined. |
| `draft_dedup::meaningful_value`, `coach_resume::parse_responsibilities` | text that is not JSON and contains `/` (`CI/CD`) | **fixed**: read as text / lines. |
| `writes::read_params` `x-requested-with` / `x-http-method-override` | a write from rails-ujs or jQuery | left: no first-party page sends it. Administrate's jQuery does, but admin writes have their own reader. |
| `.ok()?` on `session_user` / DB queries, in about 60 handlers | database down mid-request | **partly fixed**: `resume_pdf`, `coach` (index, show), `ai_writes/coach` import, `admin` reads and `buy/purchase` rate limit now answer public/500.html plus a Sentry event (`not_found::server_error`, `original::report_error`). The rest still decline. They are now visible in Sentry through the tripwire. Next pass: one `Visit`-level helper. |
| `Visit::read_*` `remember-me`, `session-rotated`, `cookies` | an old session format, two `Cookie` headers | left: rare. The battery's remember-me case answers. Visible through the tripwire. |

## Per-unit call sites

| File:site | Trigger | Decision |
|---|---|---|
| `units/mod.rs` 433, 516, `resume_update.rs` 1530, `admin/mod.rs` 521 | `unit-off` switch | acceptable: ops kill switch, not user input |
| `resume_pdf.rs` serve | DB error, rate-limit entry it cannot read, render error, too much text | **fixed**: 500 page / 422 `break_test_u4.pdf_too_long`. Unsupported loads are gone (`LoadError::Unsupported` removed) |
| `resume_pdf.rs` `draft_preview` | draft with no education rows | **fixed**: `load::draft_educations` (now `pub(crate)`) is drawn, as for a saved résumé |
| `cv_pdf/load.rs` `skill_details`, `draft_educations` | float, hash or non-JSON `skill_names`; a non-text education value; a draft that is not a hash | **fixed**: printed as Ruby's `to_s` / `Float#to_s`, or the stored text |
| `cv_pdf/prawn.rs` `CannotFit`, `templates.rs` `half` | a glyph wider than its column; a non-integer width | acceptable: the first gives the 500 page (Rails raised too), the second is unreachable (widths come from the template config) |
| `worker/builder_pdf.rs` `Built::Rails` | the error cases above | **renamed** `Built::Undrawn`. It is still reachable: the too-long bound and `CannotFit`. The job fails terminally, `export_pdf` answers its error JSON |
| `worker/generation.rs` `Stop::Rails` | unreadable options, invalid row, undrawable PDF, odd model reply | acceptable: terminal through U1, and `generation_exhausted` refunds |
| `ai_writes/generations/inline.rs` `InlineStart::Rails` / `InlineEnd::Rails` / start DB error | free regenerate the port will not run | **fixed**: "Failed to regenerate PDF: …" alert before any charge / after the refund; DB error is the 500 page |
| `worker/apply/prepare.rs` `Stop::Rails` | no Apply settings, AI or fonts; undrawable résumé | **fixed**: the application goes `failed_fallback` / `prepare_failed` at once (it sat in `preparing` before) |
| `buy/purchase.rs` | JSON format naming a pack, JSON body, rate-limit DB error | **fixed**: the same redirects as HTML; DB error is the 500 page with the Sentry event |
| `admin/mod.rs` reads | granted, but a session or `Accept` the reader refuses | **fixed**: 500 page plus Sentry |
| `admin/mod.rs` `route` | `/admin/users/12.json` (showed the user) | **fixed**: Rails' 404 |
| `admin/{write,sidekiq,regenerate_pdfs,email_load_test}.rs` | auth unsure, odd body | left: admin only, behind Basic auth |
| `coach.rs` show | a message that does not decrypt | **fixed**: shown empty, Sentry `coach/decrypt` (Rails raised a 500 on every visit) |
| `ai_writes/coach.rs` import / `send_to_seera` | `coach_resume::read` DB error or unreadable row; `Made::Rails` | **fixed**: 500 page; `Made::Rails` gives the 422 page |
| `otp/send.rs`, `otp/verify.rs` | a form `Posted::read` refuses (repeated field, odd session, unreadable address) | **fixed**: `before_any_unit` (406/422/400), else a redirect to `/login`, plus Sentry `unread-form` |
| `resume_show.rs` | `/resumes/12.pdf` (any other extension) | **fixed**: `UnknownFormat` 406, or the 404 page |
| `resume_show.rs` | `/resumes/12.a.b`, an id `find` would not take | left: Rails' router gives 404; rare hand-typed URL |
| `moyasar_callback.rs`, `buy/callback.rs` `decline` | callback with a cookie, `locale`/`format` param, odd Accept, params `invoice_ids` cannot read, two purchases for one id | left, **risk**: Moyasar gets 503 and retries; `/credits/complete` still settles when the user returns. Next: answer `head :ok` for unread params. |
| `cable.rs` | not a WebSocket handshake, no user, no upgrade | acceptable: not a browser page; the client reconnects |
| `posthog_proxy.rs`, `up.rs`, `account/{status,limits,export,destroy,mod}.rs`, `buy/coupon_api.rs`, `linkedin_pages.rs`, `account/locale.rs` | method or body shapes the route does not take | left: visible through the tripwire |
| `google.rs`, `apple.rs`, `linkedin.rs`, `test_login.rs` | callback/state shapes the port does not read | left. U2's parse changes were checked: the unit tests pass |
| `home.rs`, `login.rs`, `pages.rs`, `seo.rs` | `Visit` refusals | acceptable: each has a `public::Door` that answers first when no Rails is behind it |
| `resumes.rs`, `resume_edit.rs`, `resume_index.rs`, `resume_items.rs`, `resume_ats.rs`, `resume_drafts.rs`, `resume_update.rs`, `imports.rs`, `my_jobs.rs`, `credits.rs`, `ai_tools.rs`, `cv_generation_pdf.rs`, `export_pdf.rs`, `account/profile.rs`, `logout.rs`, `sitemap.rs`, `buy/{coupon,complete}.rs`, `ai_writes/*` | `?` on DB errors and on values the port does not read | left: the shared fixes above cover query, Accept, XHR and Referer. DB errors are visible in Sentry. The battery's signed-in GETs all answer |
| worker `Outcome::Rails` (56) | job the worker cannot run | acceptable: terminal (`Seera::NotRunnable`), `retries_exhausted` fails and refunds (U1) |

## Battery (in `front_door_tests.rs`)

Signed out: a 200 KB email, repeated fields, a lone surrogate, `text/plain` and empty multipart
bodies, `%ZZ`, a JSON `pack` list, coach import, JSON résumé with a float, bad locale; GETs of
`/admin/users/12.json`, the PDF preview, `12abc`, a 20-digit chat id, a right-to-left-mark path, `page=-1`,
`%00`. Signed in (the first seeded user with a résumé): the PDF preview, `template=%00`, a missing
résumé, show, edit, the index, coach, credits, profile, my-jobs, nested and repeated keys,
`page=abc`, `%ff`, `.pdf`, and each page again with XHR, `Accept: image/webp`, a remember-me
cookie and HEAD. Before the fixes, 6 query cases, 1 format case and 14 XHR/Accept cases reached
the 503. After the fixes, none does.
