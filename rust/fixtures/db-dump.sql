-- The seeded users' rows (rust/fixtures/seed.sql), one line each, for the recording's db_dump.
-- Timestamps the seed wrote print as they are; one a request wrote prints as "written" (the
-- moment differs from run to run), with whether created_at equals updated_at. json columns print
-- as stored text, so a write must store the same bytes Rails does.
CREATE FUNCTION pg_temp.ts(t timestamp) RETURNS text LANGUAGE sql AS $$
  SELECT CASE WHEN t IS NULL THEN NULL
              WHEN t < timestamp '2026-11-02' THEN to_char(t, 'YYYY-MM-DD"T"HH24:MI:SS.US')
              ELSE 'written' END
$$;
CREATE TEMP VIEW seeded_resumes AS
  SELECT * FROM resumes WHERE user_id BETWEEN 3000000001 AND 3000000009;

SELECT 'users ' || jsonb_build_object('id', id, 'locale', locale, 'updated_at', pg_temp.ts(updated_at))::text
  FROM users WHERE id BETWEEN 3000000001 AND 3000000009 ORDER BY id;
SELECT 'resumes ' || (to_jsonb(r) - 'draft_data' - 'ats_keywords'
         || jsonb_build_object('created_at', pg_temp.ts(created_at), 'updated_at', pg_temp.ts(updated_at),
                               'same_times', created_at = updated_at,
                               'draft_data', draft_data::text, 'ats_keywords', ats_keywords::text))::text
  FROM seeded_resumes r ORDER BY id;
SELECT 'work_experiences ' || (to_jsonb(w) - 'ats_keywords'
         || jsonb_build_object('created_at', pg_temp.ts(created_at), 'updated_at', pg_temp.ts(updated_at),
                               'same_times', created_at = updated_at, 'ats_keywords', ats_keywords::text))::text
  FROM work_experiences w WHERE resume_id IN (SELECT id FROM seeded_resumes) ORDER BY id;
SELECT 'skills ' || (to_jsonb(s)
         || jsonb_build_object('created_at', pg_temp.ts(created_at), 'updated_at', pg_temp.ts(updated_at),
                               'same_times', created_at = updated_at))::text
  FROM skills s WHERE resume_id IN (SELECT id FROM seeded_resumes) ORDER BY id;
SELECT 'educations ' || (to_jsonb(e)
         || jsonb_build_object('created_at', pg_temp.ts(created_at), 'updated_at', pg_temp.ts(updated_at),
                               'same_times', created_at = updated_at))::text
  FROM educations e WHERE resume_id IN (SELECT id FROM seeded_resumes) ORDER BY id;
SELECT 'certifications ' || (to_jsonb(c)
         || jsonb_build_object('created_at', pg_temp.ts(created_at), 'updated_at', pg_temp.ts(updated_at),
                               'same_times', created_at = updated_at))::text
  FROM certifications c WHERE resume_id IN (SELECT id FROM seeded_resumes) ORDER BY id;
SELECT 'languages ' || (to_jsonb(l)
         || jsonb_build_object('created_at', pg_temp.ts(created_at), 'updated_at', pg_temp.ts(updated_at),
                               'same_times', created_at = updated_at))::text
  FROM languages l WHERE resume_id IN (SELECT id FROM seeded_resumes) ORDER BY id;
SELECT 'linkedin_imports ' || jsonb_build_object('id', id, 'user_id', user_id, 'resume_id', resume_id,
         'status', status, 'updated_at', pg_temp.ts(updated_at))::text
  FROM linkedin_imports WHERE user_id BETWEEN 3000000001 AND 3000000009 ORDER BY id;
SELECT 'ai_translations ' || jsonb_build_object('id', id, 'resume_id', resume_id, 'status', status,
         'updated_at', pg_temp.ts(updated_at))::text
  FROM ai_translations WHERE user_id BETWEEN 3000000001 AND 3000000009 ORDER BY id;

-- The billing users' rows (rust/fixtures/seed.sql): balances and locales, ledger, purchases. Ids of
-- rows a case inserted and times a case wrote differ from run to run, so they print as what Rails
-- guarantees about them instead (set or not, equal or not).
SELECT 'user', id, locale, credit_balance FROM users
  WHERE id IN (3000000011, 3000000012, 3000000013, 3000000014, 3000000015, 3000000016, 3000000017, 3000000018, 3000000019) ORDER BY id;
SELECT 'ledger', CASE WHEN id < 3000020000 THEN 'new' ELSE id::text END, user_id, amount, balance_after, reason,
       idempotency_key, metadata::text, created_at = updated_at, created_at > now() - interval '1 hour'
  FROM credit_ledger_entries WHERE user_id IN (3000000011, 3000000012, 3000000013, 3000000014, 3000000015, 3000000016, 3000000017, 3000000018, 3000000019)
  ORDER BY user_id, created_at, idempotency_key;
SELECT 'purchase', id, user_id, pack, credits, amount_halalas, currency, status, moyasar_invoice_id, checkout_url,
       paid_at IS NOT NULL, paid_at > now() - interval '1 hour', updated_at > created_at
  FROM credit_purchases WHERE user_id IN (3000000011, 3000000012, 3000000013, 3000000014, 3000000015, 3000000016, 3000000017, 3000000018, 3000000019) ORDER BY id;
