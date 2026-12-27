-- The primary database as `bin/rails db:prepare` creates it from db/schema.rb.
-- The schema's source of truth: change it only with db/rust_migrate/*.sql files (seera migrate lint).
-- schema_sha1: a15cf8b53f328a493b1c518a05096bdb92ae6f09
-- versions: 20250823225337 20250823225348 20250823225401 20250823225412 20250823225423 20250827214646 20250827215025 20250905190712 20250905200749 20250905200811 20250905200834 20250905201022 20250905201031 20250905201043 20250905202317 20250905202621 20250905202632 20250905205418 20250912140457 20250912140517 20250913132147 20251004103104 20251010105719 20251010110744 20260130105212 20260130105337 20260130111637 20260130191645 20260220190830 20260305233447 20260615120000 20260615130000 20261010230000 20261012220000 20261012220100 20261013210000 20261015000000 20261015000100 20261015000200 20261017000100 20261018000100 20261019000100 20261020000100 20261109000300 20261127000100 20261128000100 20261128000200 20261130000100

CREATE TABLE public.ai_translations (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    resume_id bigint,
    arabic_text text,
    english_text text,
    translation_quality character varying,
    ai_model character varying,
    tokens_used integer,
    status character varying DEFAULT 'pending'::character varying,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL,
    metadata jsonb DEFAULT '{}'::jsonb
);

CREATE SEQUENCE public.ai_translations_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.ai_translations_id_seq OWNED BY public.ai_translations.id;

CREATE TABLE public.apply_ai_usages (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    day date NOT NULL,
    scores integer DEFAULT 0 NOT NULL,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL,
    packs integer DEFAULT 0 NOT NULL
);

CREATE SEQUENCE public.apply_ai_usages_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.apply_ai_usages_id_seq OWNED BY public.apply_ai_usages.id;

CREATE TABLE public.apply_applications (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    posting_id bigint NOT NULL,
    status character varying DEFAULT 'preparing'::character varying NOT NULL,
    channel character varying NOT NULL,
    approval_required boolean DEFAULT false NOT NULL,
    approved_at timestamp(6) without time zone,
    questions jsonb DEFAULT '[]'::jsonb NOT NULL,
    answers jsonb DEFAULT '{}'::jsonb NOT NULL,
    missing jsonb DEFAULT '[]'::jsonb NOT NULL,
    summary text,
    cover_letter text,
    hold character varying,
    error_code character varying,
    attempts integer DEFAULT 0 NOT NULL,
    claimed_at timestamp(6) without time zone,
    submit_clicked_at timestamp(6) without time zone,
    sent_at timestamp(6) without time zone,
    charge character varying,
    confirmation jsonb DEFAULT '{}'::jsonb NOT NULL,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL
);

CREATE SEQUENCE public.apply_applications_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.apply_applications_id_seq OWNED BY public.apply_applications.id;

CREATE TABLE public.apply_disclosures (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    application_id bigint,
    employer_name character varying NOT NULL,
    channel character varying NOT NULL,
    recipient character varying NOT NULL,
    data_categories character varying[] DEFAULT '{}'::character varying[] NOT NULL,
    consent_version character varying NOT NULL,
    outcome character varying,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL
);

CREATE SEQUENCE public.apply_disclosures_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.apply_disclosures_id_seq OWNED BY public.apply_disclosures.id;

CREATE TABLE public.apply_documents (
    id bigint NOT NULL,
    application_id bigint NOT NULL,
    kind character varying NOT NULL,
    content_type character varying NOT NULL,
    filename character varying NOT NULL,
    byte_size integer NOT NULL,
    data bytea NOT NULL,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL
);

CREATE SEQUENCE public.apply_documents_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.apply_documents_id_seq OWNED BY public.apply_documents.id;

CREATE TABLE public.apply_employers (
    id bigint NOT NULL,
    name character varying NOT NULL,
    ats character varying NOT NULL,
    identifier character varying NOT NULL,
    host character varying,
    site character varying,
    country character varying,
    verified boolean DEFAULT false NOT NULL,
    active boolean DEFAULT true NOT NULL,
    last_fetched_at timestamp(6) without time zone,
    last_error text,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL
);

CREATE SEQUENCE public.apply_employers_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.apply_employers_id_seq OWNED BY public.apply_employers.id;

CREATE TABLE public.apply_matches (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    posting_id bigint NOT NULL,
    score integer NOT NULL,
    score_reason text,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL
);

CREATE SEQUENCE public.apply_matches_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.apply_matches_id_seq OWNED BY public.apply_matches.id;

CREATE TABLE public.apply_postings (
    id bigint NOT NULL,
    employer_id bigint NOT NULL,
    external_id character varying NOT NULL,
    title character varying NOT NULL,
    url character varying NOT NULL,
    apply_url character varying NOT NULL,
    location character varying,
    country character varying,
    city character varying,
    description text,
    posted_at timestamp(6) without time zone,
    fetched_at timestamp(6) without time zone NOT NULL,
    closed_at timestamp(6) without time zone,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL,
    apply_email character varying
);

CREATE SEQUENCE public.apply_postings_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.apply_postings_id_seq OWNED BY public.apply_postings.id;

CREATE TABLE public.apply_preferences (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    titles character varying[] DEFAULT '{}'::character varying[] NOT NULL,
    cities character varying[] DEFAULT '{}'::character varying[] NOT NULL,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL
);

CREATE SEQUENCE public.apply_preferences_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.apply_preferences_id_seq OWNED BY public.apply_preferences.id;

CREATE TABLE public.apply_profiles (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    nationality character varying,
    visa_status character varying,
    notice_period character varying,
    expected_salary_sar integer,
    phone character varying,
    linkedin_url character varying,
    state character varying DEFAULT 'off'::character varying NOT NULL,
    consent_version character varying,
    consented_at timestamp(6) without time zone,
    saved_answers jsonb DEFAULT '{}'::jsonb NOT NULL,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL
);

CREATE SEQUENCE public.apply_profiles_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.apply_profiles_id_seq OWNED BY public.apply_profiles.id;

CREATE TABLE public.ar_internal_metadata (
    key character varying NOT NULL,
    value character varying,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL
);

CREATE TABLE public.certifications (
    id bigint NOT NULL,
    resume_id bigint NOT NULL,
    name character varying,
    organization character varying,
    date text,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL
);

CREATE SEQUENCE public.certifications_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.certifications_id_seq OWNED BY public.certifications.id;

CREATE TABLE public.coach_chats (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    path character varying NOT NULL,
    draft jsonb DEFAULT '{}'::jsonb NOT NULL,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL,
    proposals jsonb DEFAULT '[]'::jsonb NOT NULL,
    resume_id bigint
);

CREATE SEQUENCE public.coach_chats_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.coach_chats_id_seq OWNED BY public.coach_chats.id;

CREATE TABLE public.coach_messages (
    id bigint NOT NULL,
    coach_chat_id bigint NOT NULL,
    role character varying NOT NULL,
    content text NOT NULL,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL,
    fields jsonb DEFAULT '[]'::jsonb NOT NULL
);

CREATE SEQUENCE public.coach_messages_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.coach_messages_id_seq OWNED BY public.coach_messages.id;

CREATE TABLE public.coupon_redemptions (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    coupon_id bigint NOT NULL,
    redeemed_at timestamp(6) without time zone NOT NULL,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL
);

CREATE SEQUENCE public.coupon_redemptions_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.coupon_redemptions_id_seq OWNED BY public.coupon_redemptions.id;

CREATE TABLE public.coupons (
    id bigint NOT NULL,
    code character varying NOT NULL,
    description text,
    bonus_summary_translations integer DEFAULT 0 NOT NULL,
    bonus_jobs_translations integer DEFAULT 0 NOT NULL,
    bonus_cv_builder_generations integer DEFAULT 0 NOT NULL,
    bonus_job_based_generations integer DEFAULT 0 NOT NULL,
    expires_at timestamp(6) without time zone,
    max_redemptions integer,
    redemptions_count integer DEFAULT 0 NOT NULL,
    active boolean DEFAULT true NOT NULL,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL,
    unlimited boolean DEFAULT false NOT NULL
);

CREATE SEQUENCE public.coupons_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.coupons_id_seq OWNED BY public.coupons.id;

CREATE TABLE public.credit_ledger_entries (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    amount integer NOT NULL,
    balance_after integer NOT NULL,
    reason character varying NOT NULL,
    idempotency_key character varying NOT NULL,
    metadata jsonb DEFAULT '{}'::jsonb NOT NULL,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL
);

CREATE SEQUENCE public.credit_ledger_entries_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.credit_ledger_entries_id_seq OWNED BY public.credit_ledger_entries.id;

CREATE TABLE public.credit_purchases (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    pack character varying NOT NULL,
    credits integer NOT NULL,
    amount_halalas integer NOT NULL,
    currency character varying DEFAULT 'SAR'::character varying NOT NULL,
    status character varying DEFAULT 'pending'::character varying NOT NULL,
    moyasar_invoice_id character varying,
    checkout_url character varying,
    paid_at timestamp(6) without time zone,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL
);

CREATE SEQUENCE public.credit_purchases_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.credit_purchases_id_seq OWNED BY public.credit_purchases.id;

CREATE TABLE public.cv_analyses (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    status character varying DEFAULT 'pending'::character varying NOT NULL,
    original_filename character varying,
    extracted_text text,
    analysis_results jsonb DEFAULT '{}'::jsonb,
    error_message text,
    target_job character varying,
    target_industry character varying,
    language character varying DEFAULT 'ar'::character varying,
    ai_model character varying,
    tokens_used integer,
    metadata jsonb DEFAULT '{}'::jsonb,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL,
    progress integer DEFAULT 0 NOT NULL
);

CREATE SEQUENCE public.cv_analyses_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.cv_analyses_id_seq OWNED BY public.cv_analyses.id;

CREATE TABLE public.cv_generations (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    resume_id bigint,
    job_description text,
    generated_content text,
    ai_model character varying,
    status character varying,
    tokens_used integer,
    metadata json,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL,
    is_draft boolean DEFAULT false NOT NULL,
    draft_data json DEFAULT '{}'::json
);

CREATE SEQUENCE public.cv_generations_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.cv_generations_id_seq OWNED BY public.cv_generations.id;

CREATE TABLE public.cv_imports (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    status character varying DEFAULT 'pending'::character varying NOT NULL,
    original_filename character varying,
    extracted_text text,
    parsed_data jsonb DEFAULT '{}'::jsonb,
    error_message text,
    detected_language character varying,
    resume_id bigint,
    job_id character varying,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL
);

CREATE SEQUENCE public.cv_imports_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.cv_imports_id_seq OWNED BY public.cv_imports.id;

CREATE TABLE public.educations (
    id bigint NOT NULL,
    resume_id bigint NOT NULL,
    degree character varying,
    institution character varying,
    start_date text,
    end_date text,
    gpa character varying,
    is_current boolean,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL
);

CREATE SEQUENCE public.educations_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.educations_id_seq OWNED BY public.educations.id;

CREATE TABLE public.languages (
    id bigint NOT NULL,
    resume_id bigint NOT NULL,
    language character varying,
    proficiency character varying,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL
);

CREATE SEQUENCE public.languages_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.languages_id_seq OWNED BY public.languages.id;

CREATE TABLE public.linkedin_imports (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    status character varying DEFAULT 'pending'::character varying NOT NULL,
    original_filename character varying,
    extracted_text text,
    parsed_data jsonb DEFAULT '{}'::jsonb,
    error_message text,
    resume_id bigint,
    job_id character varying,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL
);

CREATE SEQUENCE public.linkedin_imports_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.linkedin_imports_id_seq OWNED BY public.linkedin_imports.id;

CREATE TABLE public.otp_verifications (
    id bigint NOT NULL,
    email character varying NOT NULL,
    otp_code character varying NOT NULL,
    expires_at timestamp(6) without time zone NOT NULL,
    verified boolean DEFAULT false,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL,
    failed_attempts integer DEFAULT 0 NOT NULL
);

CREATE SEQUENCE public.otp_verifications_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.otp_verifications_id_seq OWNED BY public.otp_verifications.id;

CREATE TABLE public.resumes (
    id bigint NOT NULL,
    user_id bigint,
    title character varying,
    target_position character varying,
    summary text,
    ats_score integer,
    ats_keywords json,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL,
    professional_summary text,
    complete_name character varying,
    email character varying,
    phone_number character varying,
    city character varying,
    country character varying,
    professional_summary_english text,
    is_draft boolean DEFAULT false NOT NULL,
    draft_data json DEFAULT '{}'::json,
    source character varying DEFAULT 'manual'::character varying NOT NULL
);

CREATE SEQUENCE public.resumes_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.resumes_id_seq OWNED BY public.resumes.id;

CREATE TABLE public.schema_migrations (
    version character varying NOT NULL
);

CREATE TABLE public.skills (
    id bigint NOT NULL,
    resume_id bigint NOT NULL,
    name character varying,
    level character varying,
    category character varying,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL,
    skill_names text
);

CREATE SEQUENCE public.skills_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.skills_id_seq OWNED BY public.skills.id;

CREATE TABLE public.user_identities (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    provider character varying NOT NULL,
    uid character varying NOT NULL,
    email character varying,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL
);

CREATE SEQUENCE public.user_identities_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.user_identities_id_seq OWNED BY public.user_identities.id;

CREATE TABLE public.users (
    id bigint NOT NULL,
    email character varying,
    name character varying,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL,
    encrypted_password character varying DEFAULT ''::character varying NOT NULL,
    reset_password_token character varying,
    reset_password_sent_at timestamp(6) without time zone,
    remember_created_at timestamp(6) without time zone,
    locale character varying DEFAULT 'ar'::character varying NOT NULL,
    summary_translations_count integer DEFAULT 0 NOT NULL,
    jobs_translations_count integer DEFAULT 0 NOT NULL,
    job_based_generations_count integer DEFAULT 0 NOT NULL,
    document_ai_count integer DEFAULT 0 NOT NULL,
    credit_balance integer DEFAULT 0 NOT NULL,
    privacy_accepted_at timestamp(6) without time zone,
    privacy_policy_version character varying,
    job_applications_count integer DEFAULT 0 NOT NULL
);

CREATE SEQUENCE public.users_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.users_id_seq OWNED BY public.users.id;

CREATE TABLE public.work_experiences (
    id bigint NOT NULL,
    resume_id bigint NOT NULL,
    company character varying,
    "position" character varying,
    start_date text,
    end_date text,
    arabic_description text,
    english_description text,
    ats_keywords json,
    created_at timestamp(6) without time zone NOT NULL,
    updated_at timestamp(6) without time zone NOT NULL,
    job_title character varying,
    responsibilities text,
    is_current boolean DEFAULT false
);

CREATE SEQUENCE public.work_experiences_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.work_experiences_id_seq OWNED BY public.work_experiences.id;

ALTER TABLE ONLY public.ai_translations ALTER COLUMN id SET DEFAULT nextval('public.ai_translations_id_seq'::regclass);

ALTER TABLE ONLY public.apply_ai_usages ALTER COLUMN id SET DEFAULT nextval('public.apply_ai_usages_id_seq'::regclass);

ALTER TABLE ONLY public.apply_applications ALTER COLUMN id SET DEFAULT nextval('public.apply_applications_id_seq'::regclass);

ALTER TABLE ONLY public.apply_disclosures ALTER COLUMN id SET DEFAULT nextval('public.apply_disclosures_id_seq'::regclass);

ALTER TABLE ONLY public.apply_documents ALTER COLUMN id SET DEFAULT nextval('public.apply_documents_id_seq'::regclass);

ALTER TABLE ONLY public.apply_employers ALTER COLUMN id SET DEFAULT nextval('public.apply_employers_id_seq'::regclass);

ALTER TABLE ONLY public.apply_matches ALTER COLUMN id SET DEFAULT nextval('public.apply_matches_id_seq'::regclass);

ALTER TABLE ONLY public.apply_postings ALTER COLUMN id SET DEFAULT nextval('public.apply_postings_id_seq'::regclass);

ALTER TABLE ONLY public.apply_preferences ALTER COLUMN id SET DEFAULT nextval('public.apply_preferences_id_seq'::regclass);

ALTER TABLE ONLY public.apply_profiles ALTER COLUMN id SET DEFAULT nextval('public.apply_profiles_id_seq'::regclass);

ALTER TABLE ONLY public.certifications ALTER COLUMN id SET DEFAULT nextval('public.certifications_id_seq'::regclass);

ALTER TABLE ONLY public.coach_chats ALTER COLUMN id SET DEFAULT nextval('public.coach_chats_id_seq'::regclass);

ALTER TABLE ONLY public.coach_messages ALTER COLUMN id SET DEFAULT nextval('public.coach_messages_id_seq'::regclass);

ALTER TABLE ONLY public.coupon_redemptions ALTER COLUMN id SET DEFAULT nextval('public.coupon_redemptions_id_seq'::regclass);

ALTER TABLE ONLY public.coupons ALTER COLUMN id SET DEFAULT nextval('public.coupons_id_seq'::regclass);

ALTER TABLE ONLY public.credit_ledger_entries ALTER COLUMN id SET DEFAULT nextval('public.credit_ledger_entries_id_seq'::regclass);

ALTER TABLE ONLY public.credit_purchases ALTER COLUMN id SET DEFAULT nextval('public.credit_purchases_id_seq'::regclass);

ALTER TABLE ONLY public.cv_analyses ALTER COLUMN id SET DEFAULT nextval('public.cv_analyses_id_seq'::regclass);

ALTER TABLE ONLY public.cv_generations ALTER COLUMN id SET DEFAULT nextval('public.cv_generations_id_seq'::regclass);

ALTER TABLE ONLY public.cv_imports ALTER COLUMN id SET DEFAULT nextval('public.cv_imports_id_seq'::regclass);

ALTER TABLE ONLY public.educations ALTER COLUMN id SET DEFAULT nextval('public.educations_id_seq'::regclass);

ALTER TABLE ONLY public.languages ALTER COLUMN id SET DEFAULT nextval('public.languages_id_seq'::regclass);

ALTER TABLE ONLY public.linkedin_imports ALTER COLUMN id SET DEFAULT nextval('public.linkedin_imports_id_seq'::regclass);

ALTER TABLE ONLY public.otp_verifications ALTER COLUMN id SET DEFAULT nextval('public.otp_verifications_id_seq'::regclass);

ALTER TABLE ONLY public.resumes ALTER COLUMN id SET DEFAULT nextval('public.resumes_id_seq'::regclass);

ALTER TABLE ONLY public.skills ALTER COLUMN id SET DEFAULT nextval('public.skills_id_seq'::regclass);

ALTER TABLE ONLY public.user_identities ALTER COLUMN id SET DEFAULT nextval('public.user_identities_id_seq'::regclass);

ALTER TABLE ONLY public.users ALTER COLUMN id SET DEFAULT nextval('public.users_id_seq'::regclass);

ALTER TABLE ONLY public.work_experiences ALTER COLUMN id SET DEFAULT nextval('public.work_experiences_id_seq'::regclass);

ALTER TABLE ONLY public.ai_translations
    ADD CONSTRAINT ai_translations_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.apply_ai_usages
    ADD CONSTRAINT apply_ai_usages_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.apply_applications
    ADD CONSTRAINT apply_applications_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.apply_disclosures
    ADD CONSTRAINT apply_disclosures_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.apply_documents
    ADD CONSTRAINT apply_documents_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.apply_employers
    ADD CONSTRAINT apply_employers_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.apply_matches
    ADD CONSTRAINT apply_matches_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.apply_postings
    ADD CONSTRAINT apply_postings_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.apply_preferences
    ADD CONSTRAINT apply_preferences_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.apply_profiles
    ADD CONSTRAINT apply_profiles_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.ar_internal_metadata
    ADD CONSTRAINT ar_internal_metadata_pkey PRIMARY KEY (key);

ALTER TABLE ONLY public.certifications
    ADD CONSTRAINT certifications_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.coach_chats
    ADD CONSTRAINT coach_chats_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.coach_messages
    ADD CONSTRAINT coach_messages_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.coupon_redemptions
    ADD CONSTRAINT coupon_redemptions_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.coupons
    ADD CONSTRAINT coupons_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.credit_ledger_entries
    ADD CONSTRAINT credit_ledger_entries_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.credit_purchases
    ADD CONSTRAINT credit_purchases_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.cv_analyses
    ADD CONSTRAINT cv_analyses_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.cv_generations
    ADD CONSTRAINT cv_generations_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.cv_imports
    ADD CONSTRAINT cv_imports_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.educations
    ADD CONSTRAINT educations_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.languages
    ADD CONSTRAINT languages_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.linkedin_imports
    ADD CONSTRAINT linkedin_imports_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.otp_verifications
    ADD CONSTRAINT otp_verifications_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.resumes
    ADD CONSTRAINT resumes_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.schema_migrations
    ADD CONSTRAINT schema_migrations_pkey PRIMARY KEY (version);

ALTER TABLE ONLY public.skills
    ADD CONSTRAINT skills_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.user_identities
    ADD CONSTRAINT user_identities_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.users
    ADD CONSTRAINT users_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.work_experiences
    ADD CONSTRAINT work_experiences_pkey PRIMARY KEY (id);

CREATE INDEX index_ai_translations_on_created_at ON public.ai_translations USING btree (created_at);

CREATE INDEX index_ai_translations_on_metadata ON public.ai_translations USING gin (metadata);

CREATE INDEX index_ai_translations_on_resume_id ON public.ai_translations USING btree (resume_id);

CREATE INDEX index_ai_translations_on_user_id ON public.ai_translations USING btree (user_id);

CREATE INDEX index_ai_translations_unfinished_on_updated_at ON public.ai_translations USING btree (updated_at) WHERE ((status)::text = ANY (ARRAY[('pending'::character varying)::text, ('processing'::character varying)::text]));

CREATE UNIQUE INDEX index_apply_ai_usages_on_user_id_and_day ON public.apply_ai_usages USING btree (user_id, day);

CREATE INDEX index_apply_applications_on_posting_id ON public.apply_applications USING btree (posting_id);

CREATE INDEX index_apply_applications_on_status_and_updated_at ON public.apply_applications USING btree (status, updated_at);

CREATE UNIQUE INDEX index_apply_applications_on_user_id_and_posting_id ON public.apply_applications USING btree (user_id, posting_id);

CREATE INDEX index_apply_applications_on_user_id_and_status ON public.apply_applications USING btree (user_id, status);

CREATE INDEX index_apply_disclosures_on_user_id_and_created_at ON public.apply_disclosures USING btree (user_id, created_at);

CREATE UNIQUE INDEX index_apply_documents_on_application_id_and_kind ON public.apply_documents USING btree (application_id, kind);

CREATE UNIQUE INDEX index_apply_employers_on_ats_and_identifier ON public.apply_employers USING btree (ats, identifier);

CREATE INDEX index_apply_matches_on_posting_id ON public.apply_matches USING btree (posting_id);

CREATE UNIQUE INDEX index_apply_matches_on_user_id_and_posting_id ON public.apply_matches USING btree (user_id, posting_id);

CREATE INDEX index_apply_matches_on_user_id_and_score ON public.apply_matches USING btree (user_id, score);

CREATE INDEX index_apply_postings_closed_on_closed_at ON public.apply_postings USING btree (closed_at) WHERE (closed_at IS NOT NULL);

CREATE INDEX index_apply_postings_on_city_and_closed_at ON public.apply_postings USING btree (city, closed_at);

CREATE INDEX index_apply_postings_on_employer_id ON public.apply_postings USING btree (employer_id);

CREATE UNIQUE INDEX index_apply_postings_on_employer_id_and_external_id ON public.apply_postings USING btree (employer_id, external_id);

CREATE INDEX index_apply_postings_on_posted_at ON public.apply_postings USING btree (posted_at);

CREATE UNIQUE INDEX index_apply_preferences_on_user_id ON public.apply_preferences USING btree (user_id);

CREATE UNIQUE INDEX index_apply_profiles_on_user_id ON public.apply_profiles USING btree (user_id);

CREATE INDEX index_certifications_on_resume_id ON public.certifications USING btree (resume_id);

CREATE INDEX index_coach_chats_on_resume_id ON public.coach_chats USING btree (resume_id);

CREATE INDEX index_coach_chats_on_user_id ON public.coach_chats USING btree (user_id);

CREATE INDEX index_coach_messages_on_coach_chat_id ON public.coach_messages USING btree (coach_chat_id);

CREATE INDEX index_coach_messages_on_coach_chat_id_and_created_at ON public.coach_messages USING btree (coach_chat_id, created_at);

CREATE INDEX index_coach_messages_user_on_created_at ON public.coach_messages USING btree (created_at) WHERE ((role)::text = 'user'::text);

CREATE INDEX index_coupon_redemptions_on_coupon_id ON public.coupon_redemptions USING btree (coupon_id);

CREATE INDEX index_coupon_redemptions_on_user_id ON public.coupon_redemptions USING btree (user_id);

CREATE UNIQUE INDEX index_coupon_redemptions_on_user_id_and_coupon_id ON public.coupon_redemptions USING btree (user_id, coupon_id);

CREATE UNIQUE INDEX index_coupons_on_lower_code ON public.coupons USING btree (lower((code)::text));

CREATE UNIQUE INDEX index_credit_ledger_entries_on_idempotency_key ON public.credit_ledger_entries USING btree (idempotency_key);

CREATE INDEX index_credit_ledger_entries_on_user_id ON public.credit_ledger_entries USING btree (user_id);

CREATE INDEX index_credit_ledger_entries_on_user_id_and_created_at ON public.credit_ledger_entries USING btree (user_id, created_at);

CREATE UNIQUE INDEX index_credit_purchases_on_moyasar_invoice_id ON public.credit_purchases USING btree (moyasar_invoice_id);

CREATE INDEX index_credit_purchases_on_user_id ON public.credit_purchases USING btree (user_id);

CREATE INDEX index_cv_analyses_on_created_at ON public.cv_analyses USING btree (created_at);

CREATE INDEX index_cv_analyses_on_status ON public.cv_analyses USING btree (status);

CREATE INDEX index_cv_analyses_on_user_id ON public.cv_analyses USING btree (user_id);

CREATE INDEX index_cv_generations_on_created_at ON public.cv_generations USING btree (created_at);

CREATE INDEX index_cv_generations_on_is_draft ON public.cv_generations USING btree (is_draft);

CREATE INDEX index_cv_generations_on_resume_id ON public.cv_generations USING btree (resume_id);

CREATE INDEX index_cv_generations_on_user_id ON public.cv_generations USING btree (user_id);

CREATE INDEX index_cv_generations_on_user_id_and_is_draft ON public.cv_generations USING btree (user_id, is_draft);

CREATE INDEX index_cv_generations_processing_on_updated_at ON public.cv_generations USING btree (updated_at) WHERE ((status)::text = 'processing'::text);

CREATE INDEX index_cv_imports_on_created_at ON public.cv_imports USING btree (created_at);

CREATE INDEX index_cv_imports_on_detected_language ON public.cv_imports USING btree (detected_language);

CREATE INDEX index_cv_imports_on_job_id ON public.cv_imports USING btree (job_id);

CREATE INDEX index_cv_imports_on_resume_id ON public.cv_imports USING btree (resume_id);

CREATE INDEX index_cv_imports_on_status ON public.cv_imports USING btree (status);

CREATE INDEX index_cv_imports_on_user_id ON public.cv_imports USING btree (user_id);

CREATE INDEX index_educations_on_resume_id ON public.educations USING btree (resume_id);

CREATE INDEX index_languages_on_resume_id ON public.languages USING btree (resume_id);

CREATE INDEX index_linkedin_imports_on_created_at ON public.linkedin_imports USING btree (created_at);

CREATE INDEX index_linkedin_imports_on_job_id ON public.linkedin_imports USING btree (job_id);

CREATE INDEX index_linkedin_imports_on_resume_id ON public.linkedin_imports USING btree (resume_id);

CREATE INDEX index_linkedin_imports_on_status ON public.linkedin_imports USING btree (status);

CREATE INDEX index_linkedin_imports_on_user_id ON public.linkedin_imports USING btree (user_id);

CREATE INDEX index_otp_verifications_on_created_at ON public.otp_verifications USING btree (created_at);

CREATE INDEX index_otp_verifications_on_email ON public.otp_verifications USING btree (email);

CREATE INDEX index_otp_verifications_on_expires_at ON public.otp_verifications USING btree (expires_at);

CREATE INDEX index_otp_verifications_on_otp_code ON public.otp_verifications USING btree (otp_code);

CREATE INDEX index_resumes_on_is_draft ON public.resumes USING btree (is_draft);

CREATE INDEX index_resumes_on_source ON public.resumes USING btree (source);

CREATE INDEX index_resumes_on_user_id ON public.resumes USING btree (user_id);

CREATE INDEX index_resumes_on_user_id_and_is_draft ON public.resumes USING btree (user_id, is_draft);

CREATE INDEX index_skills_on_resume_id ON public.skills USING btree (resume_id);

CREATE UNIQUE INDEX index_user_identities_on_provider_and_uid ON public.user_identities USING btree (provider, uid);

CREATE INDEX index_user_identities_on_user_id ON public.user_identities USING btree (user_id);

CREATE UNIQUE INDEX index_users_on_email ON public.users USING btree (email);

CREATE UNIQUE INDEX index_users_on_reset_password_token ON public.users USING btree (reset_password_token);

CREATE INDEX index_work_experiences_on_resume_id ON public.work_experiences USING btree (resume_id);

ALTER TABLE ONLY public.coach_chats
    ADD CONSTRAINT fk_rails_03f05d16d1 FOREIGN KEY (resume_id) REFERENCES public.resumes(id) ON DELETE SET NULL;

ALTER TABLE ONLY public.cv_imports
    ADD CONSTRAINT fk_rails_0414b0d85b FOREIGN KEY (resume_id) REFERENCES public.resumes(id);

ALTER TABLE ONLY public.apply_preferences
    ADD CONSTRAINT fk_rails_08276fef27 FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.skills
    ADD CONSTRAINT fk_rails_0a2c17c27f FOREIGN KEY (resume_id) REFERENCES public.resumes(id);

ALTER TABLE ONLY public.apply_matches
    ADD CONSTRAINT fk_rails_1323299993 FOREIGN KEY (posting_id) REFERENCES public.apply_postings(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.work_experiences
    ADD CONSTRAINT fk_rails_1bd24576ea FOREIGN KEY (resume_id) REFERENCES public.resumes(id);

ALTER TABLE ONLY public.cv_imports
    ADD CONSTRAINT fk_rails_1df9eb31c7 FOREIGN KEY (user_id) REFERENCES public.users(id);

ALTER TABLE ONLY public.certifications
    ADD CONSTRAINT fk_rails_1ed527563f FOREIGN KEY (resume_id) REFERENCES public.resumes(id);

ALTER TABLE ONLY public.cv_analyses
    ADD CONSTRAINT fk_rails_1fd63333ff FOREIGN KEY (user_id) REFERENCES public.users(id);

ALTER TABLE ONLY public.coupon_redemptions
    ADD CONSTRAINT fk_rails_333181f6d4 FOREIGN KEY (user_id) REFERENCES public.users(id);

ALTER TABLE ONLY public.apply_postings
    ADD CONSTRAINT fk_rails_3a0f44a08b FOREIGN KEY (employer_id) REFERENCES public.apply_employers(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.credit_ledger_entries
    ADD CONSTRAINT fk_rails_3fc2e794d1 FOREIGN KEY (user_id) REFERENCES public.users(id);

ALTER TABLE ONLY public.apply_applications
    ADD CONSTRAINT fk_rails_567f748fa2 FOREIGN KEY (posting_id) REFERENCES public.apply_postings(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.user_identities
    ADD CONSTRAINT fk_rails_684b0e1ce0 FOREIGN KEY (user_id) REFERENCES public.users(id);

ALTER TABLE ONLY public.apply_matches
    ADD CONSTRAINT fk_rails_69a2129c0c FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.linkedin_imports
    ADD CONSTRAINT fk_rails_7bf2da00a4 FOREIGN KEY (resume_id) REFERENCES public.resumes(id);

ALTER TABLE ONLY public.credit_purchases
    ADD CONSTRAINT fk_rails_7dd7816c63 FOREIGN KEY (user_id) REFERENCES public.users(id);

ALTER TABLE ONLY public.cv_generations
    ADD CONSTRAINT fk_rails_8015847fbd FOREIGN KEY (resume_id) REFERENCES public.resumes(id);

ALTER TABLE ONLY public.cv_generations
    ADD CONSTRAINT fk_rails_820604a36e FOREIGN KEY (user_id) REFERENCES public.users(id);

ALTER TABLE ONLY public.linkedin_imports
    ADD CONSTRAINT fk_rails_85ec53a85b FOREIGN KEY (user_id) REFERENCES public.users(id);

ALTER TABLE ONLY public.resumes
    ADD CONSTRAINT fk_rails_867611551d FOREIGN KEY (user_id) REFERENCES public.users(id);

ALTER TABLE ONLY public.apply_documents
    ADD CONSTRAINT fk_rails_a3c29a6e7e FOREIGN KEY (application_id) REFERENCES public.apply_applications(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.apply_disclosures
    ADD CONSTRAINT fk_rails_a686d185a8 FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.apply_profiles
    ADD CONSTRAINT fk_rails_b99fda3f9d FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.apply_applications
    ADD CONSTRAINT fk_rails_c2ca8711df FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.ai_translations
    ADD CONSTRAINT fk_rails_c9e149e760 FOREIGN KEY (user_id) REFERENCES public.users(id);

ALTER TABLE ONLY public.ai_translations
    ADD CONSTRAINT fk_rails_cd15d606f8 FOREIGN KEY (resume_id) REFERENCES public.resumes(id);

ALTER TABLE ONLY public.coupon_redemptions
    ADD CONSTRAINT fk_rails_cfe6bd418f FOREIGN KEY (coupon_id) REFERENCES public.coupons(id);

ALTER TABLE ONLY public.coach_chats
    ADD CONSTRAINT fk_rails_d0b63d153e FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.educations
    ADD CONSTRAINT fk_rails_d3d2f6ce11 FOREIGN KEY (resume_id) REFERENCES public.resumes(id);

ALTER TABLE ONLY public.apply_ai_usages
    ADD CONSTRAINT fk_rails_e123767d6a FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.coach_messages
    ADD CONSTRAINT fk_rails_e6cf2e3ba6 FOREIGN KEY (coach_chat_id) REFERENCES public.coach_chats(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.languages
    ADD CONSTRAINT fk_rails_e94de7bc3c FOREIGN KEY (resume_id) REFERENCES public.resumes(id);

