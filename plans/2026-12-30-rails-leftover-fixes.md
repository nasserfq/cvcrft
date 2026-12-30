# Rails leftovers: upload filenames, worker queue order, public CV PDFs

One PR, three independent units. Out of scope: `/cable` and the old switches (PR #202).

## 1. Goal

- A PDF named `CV%20final.pdf`, `my "best" cv.pdf` or `a\b.pdf` uploads on `/cv-import`, `/cv-analysis(.json)` and `/linkedin-import` instead of a 503. Sending no file, or a blank name, gets the page's own "choose a PDF" 422.
- Sign-in codes (queue `default`) no longer wait for every other queue to empty.
- No CV is served from `/generated_cvs/` or shipped in the image.

## 2. Approach

**Filenames.** One private function in `multipart.rs`, `filename(raw: &str) -> String`, in this order:
1. basename: what follows the last `/` or `\`;
2. undo only what browsers escape: `%22` to `"`, `%0D` and `%0A` to a space. Any other `%` stays: `CV%20final.pdf` is stored as `CV%20final.pdf`. Blanket decoding would corrupt `100%25.pdf` and could bring back a NUL or `/`;
3. every control character (a raw tab, NUL) to a space, then trim.

So the result never holds a control character. `part()` must therefore check `plain_text` on the field's name only, not the whole disposition line; `MAX_DISPOSITION` stays.

- **Blank result** (`filename=""`, which browsers send when no file is chosen, or `dir/`): the part is skipped and `upload` stays `None`. The units already answer that with `pdf_required` / `NO_FILE` (422). It must not become an `Upload` with an empty name: `cv_import` and `cv_analysis` do not check the name, so the use would be spent and the job would then fail on "Original filename can't be blank".
- **Raw `"` inside**: still declined (`None`, 503), as is `filename*=`. It cannot be told from the end quote, and current browsers send `%22`. A name typed with a literal `%22` is stored with `"`; accepted.

**Consumers, traced; none needs a change.** No unit checks the extension: `cv_import` checks the part's `Content-Type`, all three check the size and `pdf_reader` reads the bytes, so validation does not depend on the name. The name goes only to `original_filename` (unlimited varchar, bound parameter). Jobs get ids, not names; the workers read it only for presence. The only HTML is `cv_analyses/show.html` and `_ai_progress_struct.html`, as autoescaped text (`{{ }}`), never in a script, attribute, header, path or log. The multipart body is never rebuilt from an `Upload`.

**Queue order.** `QUEUES` becomes `&[(&str, usize)]` with `config/sidekiq.yml`'s weights (sum 19). `fetch_order()` replaces `queue_keys()`: expand each queue by its weight, Fisher-Yates shuffle with `getrandom`, keep each key's first occurrence. `fetcher` calls it before every `BRPOP`. This is Sidekiq's own method, so the "as Sidekiq" claims become true again. Moving `default` to the front would be simpler but would let a `default` backlog starve the rest.
Known limit: `default` has weight 1, so against one busy queue it wins 1 fetch in 4 (`coach`), 1 in 3 (`mailers`) or 1 in 2 (`apply_browser`). That is parity, not priority. Raising its weight is a later one-line decision for the owner.

**Public PDFs.** All three leave `public/`. They are the only wkhtmltopdf (Qt) files the reader is tested on; the `chrome-*` fixtures are Skia. The one named `test-user` is invented data (placeholder name, `example.com`), so move it to `rust/fixtures/pdf_text/files/wkhtmltopdf-cv_en.pdf`, which the image does not contain, and delete the other two. History is not rewritten, so the deleted files remain in git.

## 3. Work units (disjoint files, no dependencies)

1. **A: uploads.** `rust/app/src/units/multipart.rs`, and tests only in `rust/app/src/units/ai_writes/cv_import.rs`. Also update the module comment's bullet on `<f>`.
2. **B: worker.** `rust/app/src/worker/mod.rs` only: `QUEUES` and its comment, the startup log's `.map(|(q, _)| ...)`, `queue_keys` (whose comment is wrong: it returns keys, not classes), the `keys` line in `fetcher`, tests. `QUEUES` has no other user (`fixtures/coach_writes.rs` has its own). PR #202 edits `run()` up to the line above the startup log, `process`, `move_due` and the `process_in` test: do not touch or reformat those.
3. **C: PDFs and docs.**
   - `public/generated_cvs/`: `git mv` one, `git rm` two.
   - `rust/fixtures/pdf_text/expected.json`: rename the moved file's key, value unchanged; delete the other two entries.
   - `rust/app/src/pdf_reader/tests.rs`: `>= 18` becomes `>= 17` (there are 16 other fixtures; 19 was the total with these three).
   - `rust/README.md`: "PDF text", Checked: 17 fixture PDFs, add wkhtmltopdf, drop `public/generated_cvs/`. "CV uploads": one sentence on the filename rule, for unit A. PR #202 does not touch these two paragraphs; leave the Worker section alone.

`docs/state-machines.md` describes neither filenames nor queue order: no change.

## 4. Data

No schema change. Existing rows are untouched.

## 5. Tests

- **A**, `multipart.rs`:
  - `reads_odd_filenames`: `CV%20final.pdf` and `100%.pdf` unchanged; `a%22b.pdf` gives `a"b.pdf`; `a%0D%0Ab.pdf` and a raw tab give no control character; `C:\cv.pdf` and `dir/cv.pdf` give `cv.pdf`.
  - `a_blank_filename_is_no_file`: `""`, `"  "`, `"dir/"` parse with `upload: None` and the other fields kept.
  - `leaves_anything_else_to_rails` becomes `refuses_anything_else`: drop the six filename cases that now parse, add `a"b.pdf`, keep `filename*=`, two files and the rest.
- **A**, `cv_import.rs`: `accepts_a_percent_in_the_filename`: a real multipart body with `chrome-cv_en.pdf` named `CV%20final.pdf`, through `multipart::parse` then `check`, gives `Checked::Parsed(_, "CV%20final.pdf")`. The same body with `filename=""` gives `pdf_required`.
- **B**:
  - `every_fetch_reads_every_queue_once`: over many draws, each order holds the 7 `queue:rust_*` keys exactly once.
  - `queues_come_first_by_weight`: 10 000 draws; `default` first about 526 times (assert 350 to 700, about 8 standard deviations, so not flaky), `cv_builder` about 2 632 (assert 2 200 to 3 100).
  - `reads_sidekiq_yml_as_the_constants_say`: compare `(name, weight)` pairs, not names only.
- **C**: `reads_every_fixture_as_pdf_reader` passes with the moved file, and `git grep generated_cvs` finds only this plan.
- **All**: `cargo fmt --check`, clippy with `-D warnings`, `cargo test`, then `rust/fixtures/replay` and `check-fallbacks`.

## 6. Risks

- A recorded answer that relied on a declined filename: the replay and `check-fallbacks` show it.
- Other multipart actions share `parse()`: a form with an empty file input now reads as its fields instead of a 503. Intended; `reads_a_multipart_form_as_the_urlencoded_one` in `writes.rs` must still pass.
- Merge with PR #202: check with `git merge-tree` against `origin/claude/deploy-env-cleanup-1798576442` before pushing.
- `/generated_cvs/*.pdf` becomes a 404 after deploy; a CDN may hold a cached copy, so check the URLs and purge if needed.
