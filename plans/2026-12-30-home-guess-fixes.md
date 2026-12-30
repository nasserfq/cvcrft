# Home page: four approved fixes (one start button, true free line, whole job posting, honest Generate by Job)

Owner approved exactly these four changes. Nothing else on the page or on other pages changes.

## 1. Goal

A visitor to `/` (Arabic RTL by default, English too, light and dark) sees:

1. One green filled start button above the fold, on phone and laptop: "ابنِ سيرتك الآن" / "Build Your CV Now". The job box, "Analyze Resume" and "Import from LinkedIn" are plainly secondary.
2. One short, true statement of what is free, with the real numbers (20 job CVs, 10 translations, 20 CV analyses and imports combined). The page shows no prices, no "trial", no credits, no coach.
3. A hero box that takes a whole job posting. The posting survives sign-in (email OTP, Google, Apple) and the "make a CV first" detour, and is waiting in the job description field on `/cv_generations/new`.
4. Copy that says Generate by Job needs a saved CV and rewrites only the professional summary.

## 2. Approach

**One primary.** The hero gets a single `sr-btn sr-primary` link (`nav.build_cv`, `build_href`), placed right under the subtitle and above the job box. That puts it on the first phone screen without opening the menu, and the label matches the header's, so the whole site uses one wording. The hero "Resume Builder" `sr-dark` link is removed. The job box's submit changes from `sr-primary` to `sr-outline`. "Analyze Resume" and "Import from LinkedIn" change from `sr-outline` to `sr-ghost sr-sm` and move to a quiet row under the job box. The template side panel keeps its `sr-primary` button (a dialog, not above the fold) and is relabelled `nav.build_cv`.

The shared header's `sr-primary sr-sm` "Build Your CV Now" would be a second green button above the fold on laptop. `_site_header.html` is not edited. Instead, page-scoped CSS in `home/index.html` hides the bar's button (`.lp-page:not(.lp-go-out) .sr-nav-act > a.sr-primary { display: none }`) until the hero button scrolls out of view. An IntersectionObserver on `[data-lp-go]` then adds `lp-go-out` to `.lp-page`. Without IntersectionObserver, the class is added at once. Without JS, the header button stays hidden on the home page only, and the hero button is the start. This beats the obvious "leave both" option: that option breaks the owner's "exactly one". It also beats changing the header, because SEO pages, which use the same header, stay byte-identical. The mobile menu's full-width button is a separate element and is untouched.

**Free line from the enforced numbers.** `ai_writes::Usage::base()` holds the limits the AI writes actually enforce (5 + 5 translations, 20 job generations, 20 document AI). It is made `pub const fn`, and `home.rs` drops its four copied `BASE_*` constants and reads `Usage::*.base()` for both the pricing table and a new `free` context (`job`, `translations`, `document`). One locale key, `home_landing.free_line`, takes those as `%{job}`, `%{translations}` and `%{document}`. It is used in two places, FAQ a1 and the final CTA's `<small>`, which replaces `cta_no_card`. The page then says the same thing everywhere, and the numbers cannot drift from the gate. The tester-only pricing section is untouched (its values come from the same source, so they are unchanged).

**Whole posting via localStorage.** The `<input maxlength=120>` becomes `<textarea name="job_title" rows="1" maxlength="5000">`. It stays a one-line pill on load. On focus or with content, the form gets `is-open`: it wraps, the textarea grows (`field-sizing: content`, plus a JS height fallback), `max-height: 40vh` with scroll, and the submit drops below it. The form stays GET (the edge-cached page has no CSRF). A posting cannot ride the URL or the 4 KB cookie, so on submit the inline script saves it to localStorage and sends no text. `/cv_generations/new` reads it back. There is no URL marker: the 24-hour expiry bounds staleness, and the "no saved CV" detour (`/resumes/new`) needs the text to still be there when the user comes back later without any marker. The no-JS fallback (the textarea's own `job_title` GET param, cut to 200 characters by the server as today) is kept, and `generations.rs` is not changed.

### localStorage contract (Units A and B must match exactly)

- Key: `seera-pending-jd`
- Value: `JSON.stringify({ v: 1, text: <string>, savedAt: <Date.now() ms> })`. `text` is trimmed, at most 5000 characters, never empty.
- Writer (home inline script, on submit):
  - Trimmed value non-empty: `setItem`.
  - Empty: `removeItem` and submit as today, with no text.
  - Always set `textarea.disabled = true` for the submit tick (re-enable with `setTimeout 0`), so the posting never goes into the URL.
  - Anonymous: `return_to` stays `/cv_generations/new` with no query.
  - If `setItem` throws (private mode, quota), fall back to today's behaviour with `text.slice(0, 200)`. Anonymous: `return_to = /cv_generations/new?job_title=<encoded>`. Signed in: enable a hidden `<input type="hidden" name="job_title" data-lp-short disabled>` holding the 200 characters.
- Reader (`cv_generation.jsx`): read once per page load into a module-level memo (React.StrictMode runs `useState` initializers twice). The value is valid when it parses, `v === 1`, `text` is a non-empty string, and `Date.now() - savedAt < 86_400_000` (24 h). Always `removeItem` after reading, valid or not (clear on use). A valid value wins over `data-prefill-job-title`. Otherwise fall back to `data-prefill-job-title` as today. All access is wrapped in try/catch.
- Both files carry a one-line comment naming the other as the other side of the contract.

### Exact copy

| Key (file) | en | ar |
|---|---|---|
| `home_landing.free_line` (new, home_landing.*.yml) | `CV builder and PDF downloads: free and unlimited. Free AI uses: %{job} job CVs, %{translations} translations, %{document} CV analyses and imports combined.` | `منشئ السيرة وتحميل PDF: مجاني وبلا حدود. استخدامات مجانية للذكاء الاصطناعي: %{job} سيرة حسب الوظيفة، %{translations} ترجمات، %{document} تحليلاً واستيراداً للسيرة معاً.` |
| `home_landing.faq.a1` | removed; the template renders `free_line` for n == 1 | removed |
| `home_landing.ask_label` | `Paste the job description` | `الصق الوصف الوظيفي` |
| `home_landing.ask_note` (new) | `Needs a saved CV. Rewrites your summary only.` | `يحتاج سيرة محفوظة. يعيد كتابة ملخصك المهني فقط.` |
| `home_landing.hero_samples` | `We are hiring a Senior Data Analyst in Riyadh…` / `Product Manager, Fintech. You will own the roadmap…` / `Registered Nurse, ICU. Requirements: SCFHS license…` / `Mechanical Engineer, Dammam. Responsibilities include…` | `نبحث عن محلل بيانات أول في الرياض…` / `مدير منتج، التقنية المالية. ستقود خارطة الطريق…` / `ممرض مسجل، العناية المركزة. المتطلبات…` / `مهندس ميكانيكي، الدمام. تشمل المسؤوليات…` |
| `home.feature_job_gen_desc` (en.yml:588, ar.yml:586) | `Paste the job description and pick a saved CV. AI rewrites your professional summary to match the role.` | `الصق الوصف الوظيفي واختر سيرة محفوظة. يعيد الذكاء الاصطناعي كتابة ملخصك المهني ليناسب الوظيفة.` |
| `home.cta_description` | `Join the many who have advanced their careers using Seera AI.` | `انضم للكثير ممن طوروا مسارهم المهني باستخدام سيرة.` |
| `home.cta_no_card` | deleted (only `home/index.html` used it) | deleted |

The sr-only label (`ask_label`) also becomes the textarea's `aria-describedby` target together with `ask_note`. `ask_note` renders as `<p class="lp-note" id="lp-ask-note">` directly under the job box, styled with `--sr-ink-3` at 14px, with no new colours.

## 3. Work units

**Unit A: home page (changes 1, 2, 4 and the writer side of 3).** Owns:
- `rust/app/src/templates/home/index.html`:
  - Hero markup: primary `<a data-lp-go>`, textarea, outline submit, ghost row, `ask_note`.
  - Inline `<style>`: `.lp-ask.is-open`, textarea rules replacing the `input` rules at lines 107-111, the `.lp-ask .sr-btn` phone rule, `.lp-more`, `.lp-note`, and the header-hide rule.
  - Inline `<script>`: the job box block at lines 602-634 (writer, auto-grow, `is-open`, header IntersectionObserver).
  - FAQ n == 1 renders `free_line`. The CTA `<small>` renders `free_line`. The side panel label becomes `nav.build_cv`.
- `rust/app/src/units/home.rs`: drop the local `BASE_*`, use `ai_writes::Usage::*.base()`, add `free` to `render()`'s context.
- `rust/app/src/units/ai_writes/mod.rs`: only `fn base` becomes `pub const fn base` (one line plus its doc comment).
- `config/locales/en.yml`, `config/locales/ar.yml`, `config/locales/home_landing.en.yml`, `config/locales/home_landing.ar.yml`.

**Unit B: generation page reader (the rest of 3).** Owns `frontend/vite/entrypoints/cv_generation.jsx` only:
- A module-level `takePendingJobDescription()` with a memo, following the contract above.
- The `useState` initializer at line 288 uses it first, then `dataset.prefillJobTitle`.

No server change (`units/ai_pages/generations.rs` stays as is). Unit B is independent of A.

**Unit C: replay recordings (depends on A).** Owns `rust/app-cases/http/home-*.body` (the 23 files that contain `lp-ask`) and, only if the count changes, `rust/fixtures/fallbacks.txt`.
- Apply A's final `index.html` diff to each body. The static hunks (CSS, JS, class and attribute changes) apply verbatim. The text hunks are applied per case locale: ar by default; en for `home-en`, `home-session-anonymous-en`, `home-head-en` and the locale cookie/param cases that resolve to en (read each `.toml`). `home-session-signed-in` gets the signed-in variant (form action `/cv_generations/new`, no `return_to`).
- Use a throwaway script outside the repo, and do not commit it.
- Verification is the CI replay job on GitHub, not the container (owner's rule). Read the `rust-replay-report` artifact, fix any body that differs, and push again. `fallbacks.txt` should not change because every home case keeps passing. If the pinned count moves, download the run's `replay.txt` and `front-door.log`, then run `rust/fixtures/check-fallbacks <replay.txt> <front-door.log> --write` locally. That step only reads files; producing those files is what needs a database and Thruster.

## 4. Data

None. No migration and no `db/rust_migrate` change. localStorage is per browser and holds nothing on the server. No cookie is added, so the edge page stays `Set-Cookie`-free.

## 5. Tests

**Unit A** (`#[cfg(test)]` in `units/home.rs`):
- `a_first_visit_is_the_edge_cached_page`: unchanged assertions must pass. Add: the body contains `seera-pending-jd` and `<textarea name="job_title"`, and does not contain `maxlength="120"`.
- `the_signed_in_landing_with_its_pricing`: keep the existing assertions (`/resumes/new` is still linked, now from the hero primary). The pricing cells are unchanged (`<td>33</td>` and the rest), which proves the `Usage::base()` swap kept the table. For the anonymous render, add:
  - The hero slice (`id="top"` to `id="features"`) contains exactly one `sr-primary` and it carries `data-lp-go`.
  - The hero slice does not contain `home.resume_builder`'s text "Resume Builder".
  - The body contains `format!("{} job CVs, {} translations, {} CV analyses", Usage::JobBasedGeneration.base(), Usage::SummaryTranslation.base() + Usage::JobsTranslation.base(), Usage::DocumentAi.base())`.
  - The body contains none of `trial`, `top up`, `completely free`, `credit`, `SAR` (case-insensitive, outside `<script>`/`<style>`).
- New `the_arabic_landing_says_the_same`: render with the `ar` locale anonymously. Assert it contains `مجاني وبلا حدود`, `20 سيرة حسب الوظيفة`, `يعيد كتابة ملخصك المهني فقط`, and does not contain `التجربة` or `بطاقة`.
- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test` (any locale parity or key-presence test in `units/html/i18n.rs` must still pass; `hero_samples` stays a list).

**Unit B:** there is no JS test runner in the repo. Check by hand in the browser:
- Fresh key: prefilled, then the key is gone.
- Key older than 24 h: ignored and removed.
- Bad JSON: ignored.
- No key with `?job_title=x`: today's prefill.
- StrictMode does not lose the text.

`npm audit --omit=dev --audit-level=high` is unchanged (no dependency change).

**Unit C:** the CI replay plus `check-fallbacks` pass with the fallbacks unchanged.

## 6. Risks and checks

- **Replay bodies are exact byte matches.** Every CSS, JS and whitespace change in A shows up in all 23 cases; a missed hunk fails CI. Check with the `replay-report.md` artifact. Keep A's diff free of stray reformatting.
- **Edge cache.** No new cookie, no CSRF, and the form stays GET. The `a_first_visit_is_the_edge_cached_page` test guards it.
- **Header button hidden on home.** If JS fails after load, a scrolled laptop visitor has no header button. The final CTA and the mobile menu still have it. On SEO pages nothing changes, because `_site_header.html` is untouched. Check with a `git diff --stat`, which should show no `templates/shared/` or `templates/seo/` files.
- **Long no-JS GET.** Without JS, a 5000-character Arabic posting URL-encodes to about 45 KB, which can exceed Cloudflare's 32 KB URL cap (414). Only no-JS visitors are affected. Accepted; a lower no-JS cap would cut the main path.
- **localStorage unavailable.** Covered by the 200-character fallback, which is today's behaviour.
- **Two copies of the key.** The inline script and the JSX each name `seera-pending-jd`; the Rust test pins the home side. Keep the cross-reference comments.
- **The CTA's `<small>` now holds a sentence.** It needs `max-width` and `text-wrap: balance` so it does not stretch the light `.sr-cta` box. Check at 360 px and 1440 px, ar and en, light and dark.
- **Arabic number agreement.** The Arabic wording is correct for 10 and 20. If the limits change to 3-10 or 11+, re-check the Arabic.
- **`ai_writes::Usage::base` visibility.** Making it public is the only edit in that file, and no behaviour changes. `cargo clippy` catches unused-constant leftovers in `home.rs`.
