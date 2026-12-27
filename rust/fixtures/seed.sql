-- rust/fixtures/seed-snapshot write: the recording's rows after the Rails seeds.
-- seeded_at 2026-12-27T06:00:14Z
--
-- PostgreSQL database dump
--



SET statement_timeout = 0;
SET lock_timeout = 0;
SET idle_in_transaction_session_timeout = 0;
SET client_encoding = 'UTF8';
SET standard_conforming_strings = on;
SELECT pg_catalog.set_config('search_path', '', false);
SET check_function_bodies = false;
SET xmloption = content;
SET client_min_messages = warning;
SET row_security = off;

--
-- Data for Name: users; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.users (id, email, name, created_at, updated_at, encrypted_password, reset_password_token, reset_password_sent_at, remember_created_at, locale, summary_translations_count, jobs_translations_count, job_based_generations_count, document_ai_count, credit_balance, privacy_accepted_at, privacy_policy_version, job_applications_count) FROM stdin;
3000000001	rust-cv-ar@example.test	Rust CV	2026-11-01 09:30:15.123456	2026-11-01 09:30:15.123456	$2a$04$Mmb4uL7.3i.F9llQbC4uaO09QoCE7wwwnq8JYfrqkSUCWYTUShBN.	\N	\N	\N	ar	0	0	0	0	0	\N	\N	0
3000000002	rust-cv-en@example.test	Rust CV English	2026-11-01 09:30:15.123456	2026-11-01 09:30:15.123456	$2a$04$672Kk.CJF1D0cUTeopvR1uUOkB3iPCaeKuhmhOnCx2POVlObkm5Iq	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000000003	rust-cv-empty@example.test	Rust CV Empty	2026-11-01 09:30:15.123456	2026-11-01 09:30:15.123456	$2a$04$xOomVLuKKZKhr/tutlpm7u7MA7LXe4acTLFw5ei3C9NtRirbhd6GG	\N	\N	2026-11-01 09:31:15.123456	ar	0	0	0	0	0	\N	\N	0
3000000611	rust-admin-611@example.test	Admin User 611	2026-11-01 20:41:15.123456	2026-11-01 20:41:15.123456	$2a$04$xOomVLuKKZKhr/tutlpm7u7MA7LXe4acTLFw5ei3C9NtRirbhd6GG	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000000612	rust-admin-612@example.test	Admin User 612	2026-11-01 20:42:15.123456	2026-11-01 20:42:15.123456	$2a$04$xOomVLuKKZKhr/tutlpm7u7MA7LXe4acTLFw5ei3C9NtRirbhd6GG	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000000613	rust-admin-613@example.test	Admin User 613	2026-11-01 20:43:15.123456	2026-11-01 20:43:15.123456	$2a$04$xOomVLuKKZKhr/tutlpm7u7MA7LXe4acTLFw5ei3C9NtRirbhd6GG	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000000614	rust-admin-614@example.test	Admin User 614	2026-11-01 20:44:15.123456	2026-11-01 20:44:15.123456	$2a$04$xOomVLuKKZKhr/tutlpm7u7MA7LXe4acTLFw5ei3C9NtRirbhd6GG	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000000615	rust-admin-615@example.test	Admin User 615	2026-11-01 20:45:15.123456	2026-11-01 20:45:15.123456	$2a$04$xOomVLuKKZKhr/tutlpm7u7MA7LXe4acTLFw5ei3C9NtRirbhd6GG	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000000616	rust-admin-616@example.test	Admin User 616	2026-11-01 20:46:15.123456	2026-11-01 20:46:15.123456	$2a$04$xOomVLuKKZKhr/tutlpm7u7MA7LXe4acTLFw5ei3C9NtRirbhd6GG	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000000617	rust-admin-617@example.test	Admin User 617	2026-11-01 20:47:15.123456	2026-11-01 20:47:15.123456	$2a$04$xOomVLuKKZKhr/tutlpm7u7MA7LXe4acTLFw5ei3C9NtRirbhd6GG	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000000618	rust-admin-618@example.test	Admin User 618	2026-11-01 20:48:15.123456	2026-11-01 20:48:15.123456	$2a$04$xOomVLuKKZKhr/tutlpm7u7MA7LXe4acTLFw5ei3C9NtRirbhd6GG	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000000619	rust-admin-619@example.test	Admin User 619	2026-11-01 20:49:15.123456	2026-11-01 20:49:15.123456	$2a$04$xOomVLuKKZKhr/tutlpm7u7MA7LXe4acTLFw5ei3C9NtRirbhd6GG	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000000620	rust-admin-620@example.test	Admin User 620	2026-11-01 20:50:15.123456	2026-11-01 20:50:15.123456	$2a$04$xOomVLuKKZKhr/tutlpm7u7MA7LXe4acTLFw5ei3C9NtRirbhd6GG	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000000621	rust-admin-621@example.test	Admin User 621	2026-11-01 20:51:15.123456	2026-11-01 20:51:15.123456	$2a$04$xOomVLuKKZKhr/tutlpm7u7MA7LXe4acTLFw5ei3C9NtRirbhd6GG	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000000622	rust-admin-622@example.test	Admin User 622	2026-11-01 20:52:15.123456	2026-11-01 20:52:15.123456	$2a$04$xOomVLuKKZKhr/tutlpm7u7MA7LXe4acTLFw5ei3C9NtRirbhd6GG	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000000623	rust-admin-623@example.test	Admin User 623	2026-11-01 20:53:15.123456	2026-11-01 20:53:15.123456	$2a$04$xOomVLuKKZKhr/tutlpm7u7MA7LXe4acTLFw5ei3C9NtRirbhd6GG	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000000624	rust-admin-624@example.test	Admin User 624	2026-11-01 20:54:15.123456	2026-11-01 20:54:15.123456	$2a$04$xOomVLuKKZKhr/tutlpm7u7MA7LXe4acTLFw5ei3C9NtRirbhd6GG	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000000625	rust-admin-625@example.test	Admin User 625	2026-11-01 20:55:15.123456	2026-11-01 20:55:15.123456	$2a$04$xOomVLuKKZKhr/tutlpm7u7MA7LXe4acTLFw5ei3C9NtRirbhd6GG	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000000626	rust-admin-626@example.test	Admin User 626	2026-11-01 20:56:15.123456	2026-11-01 20:56:15.123456	$2a$04$xOomVLuKKZKhr/tutlpm7u7MA7LXe4acTLFw5ei3C9NtRirbhd6GG	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000000627	rust-admin-627@example.test	Admin User 627	2026-11-01 20:57:15.123456	2026-11-01 20:57:15.123456	$2a$04$xOomVLuKKZKhr/tutlpm7u7MA7LXe4acTLFw5ei3C9NtRirbhd6GG	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000000628	rust-admin-628@example.test	Admin User 628	2026-11-01 20:58:15.123456	2026-11-01 20:58:15.123456	$2a$04$xOomVLuKKZKhr/tutlpm7u7MA7LXe4acTLFw5ei3C9NtRirbhd6GG	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000000629	rust-admin-629@example.test	Admin User 629	2026-11-01 20:59:15.123456	2026-11-01 20:59:15.123456	$2a$04$xOomVLuKKZKhr/tutlpm7u7MA7LXe4acTLFw5ei3C9NtRirbhd6GG	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000000630	rust-admin-630@example.test	Admin User 630	2026-11-01 21:00:15.123456	2026-11-01 21:00:15.123456	$2a$04$xOomVLuKKZKhr/tutlpm7u7MA7LXe4acTLFw5ei3C9NtRirbhd6GG	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000000631	rust-admin-631@example.test	Admin User 631	2026-11-01 21:01:15.123456	2026-11-01 21:01:15.123456	$2a$04$xOomVLuKKZKhr/tutlpm7u7MA7LXe4acTLFw5ei3C9NtRirbhd6GG	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000000632	rust-admin-632@example.test	Admin User 632	2026-11-01 21:02:15.123456	2026-11-01 21:02:15.123456	$2a$04$xOomVLuKKZKhr/tutlpm7u7MA7LXe4acTLFw5ei3C9NtRirbhd6GG	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000000011	rust-billing-new@example.test	Rust Billing New	2026-11-01 09:30:15.123456	2026-11-01 09:30:15.123456	$2a$04$Mmb4uL7.3i.F9llQbC4uaO09QoCE7wwwnq8JYfrqkSUCWYTUShBN.	\N	\N	\N	ar	0	0	0	0	0	\N	\N	0
3000000012	rust-billing-en@example.test	Rust Billing	2026-11-01 09:30:15.123456	2026-11-01 09:30:15.123456	$2a$04$672Kk.CJF1D0cUTeopvR1uUOkB3iPCaeKuhmhOnCx2POVlObkm5Iq	\N	\N	\N	en	0	0	0	0	1234	\N	\N	0
3000000013	rust-billing-zero@example.test	Rust Billing Zero	2026-11-01 09:30:15.123456	2026-11-01 09:30:15.123456	$2a$04$Mmb4uL7.3i.F9llQbC4uaO09QoCE7wwwnq8JYfrqkSUCWYTUShBN.	\N	\N	\N	ar	0	0	0	0	0	\N	\N	0
3000000014	rust-billing-switch@example.test	Rust Billing Switch	2026-11-01 09:30:15.123456	2026-11-01 09:30:15.123456	$2a$04$672Kk.CJF1D0cUTeopvR1uUOkB3iPCaeKuhmhOnCx2POVlObkm5Iq	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000000015	rust-billing-edit@example.test	Rust Billing Edit	2026-11-01 09:30:15.123456	2026-11-01 09:30:15.123456	$2a$04$672Kk.CJF1D0cUTeopvR1uUOkB3iPCaeKuhmhOnCx2POVlObkm5Iq	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000000016	rust-billing-coupon@example.test	Rust Coupon	2026-11-01 09:30:15.123456	2026-11-01 09:30:15.123456	$2a$04$Mmb4uL7.3i.F9llQbC4uaO09QoCE7wwwnq8JYfrqkSUCWYTUShBN.	\N	\N	\N	ar	0	0	0	0	0	\N	\N	0
3000000017	rust-billing-coupon-en@example.test	Rust Coupon En	2026-11-01 09:30:15.123456	2026-11-01 09:30:15.123456	$2a$04$672Kk.CJF1D0cUTeopvR1uUOkB3iPCaeKuhmhOnCx2POVlObkm5Iq	\N	\N	\N	en	0	0	0	0	3	\N	\N	0
3000000018	rust-billing-limit@example.test	Rust Limit	2026-11-01 09:30:15.123456	2026-11-01 09:30:15.123456	$2a$04$672Kk.CJF1D0cUTeopvR1uUOkB3iPCaeKuhmhOnCx2POVlObkm5Iq	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000000019	rust-billing-coupon-ar@example.test	Rust Coupon Ar	2026-11-01 09:30:15.123456	2026-11-01 09:30:15.123456	$2a$04$Mmb4uL7.3i.F9llQbC4uaO09QoCE7wwwnq8JYfrqkSUCWYTUShBN.	\N	\N	\N	ar	0	0	0	0	0	\N	\N	0
3000000021	rust-ai-ar@example.test	Rust AI	2026-11-02 08:15:30.654321	2026-11-02 08:15:30.654321	$2a$04$Mmb4uL7.3i.F9llQbC4uaO09QoCE7wwwnq8JYfrqkSUCWYTUShBN.	\N	\N	\N	ar	1	7	2	3	0	\N	\N	0
3000000022	rust-ai-en@example.test	Rust AI English	2026-11-02 08:15:30.654321	2026-11-02 08:15:30.654321	$2a$04$672Kk.CJF1D0cUTeopvR1uUOkB3iPCaeKuhmhOnCx2POVlObkm5Iq	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000000023	rust-ai-coupon@example.test	Rust AI Coupon	2026-11-02 08:15:30.654321	2026-11-02 08:15:30.654321	$2a$04$xOomVLuKKZKhr/tutlpm7u7MA7LXe4acTLFw5ei3C9NtRirbhd6GG	\N	\N	\N	ar	0	0	0	0	0	\N	\N	0
3000000301	rust-coach@example.test	Rust Coach	2026-11-02 08:15:30.654321	2026-11-02 08:15:30.654321	$2a$04$Mmb4uL7.3i.F9llQbC4uaO09QoCE7wwwnq8JYfrqkSUCWYTUShBN.	\N	\N	\N	ar	0	0	0	0	0	\N	\N	0
3000000302	rust-coach-en@example.test	Rust Coach English	2026-11-02 08:15:30.654321	2026-11-02 08:15:30.654321	$2a$04$672Kk.CJF1D0cUTeopvR1uUOkB3iPCaeKuhmhOnCx2POVlObkm5Iq	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000000303	rust-coach-jobs@example.test	Rust Jobs	2026-11-02 08:15:30.654321	2026-11-02 08:15:30.654321	$2a$04$672Kk.CJF1D0cUTeopvR1uUOkB3iPCaeKuhmhOnCx2POVlObkm5Iq	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000008001	rust-pdf-en@example.test	Rust PDF	2026-12-01 09:00:00	2026-12-01 09:00:00	$2a$04$672Kk.CJF1D0cUTeopvR1uUOkB3iPCaeKuhmhOnCx2POVlObkm5Iq	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
3000008002	rust-pdf-ar@example.test	Rust PDF Arabic	2026-12-01 09:00:00	2026-12-01 09:00:00	$2a$04$672Kk.CJF1D0cUTeopvR1uUOkB3iPCaeKuhmhOnCx2POVlObkm5Iq	\N	\N	\N	ar	0	0	0	0	0	\N	\N	0
3000008003	rust-pdf-limited@example.test	Rust PDF Limited	2026-12-01 09:00:00	2026-12-01 09:00:00	$2a$04$672Kk.CJF1D0cUTeopvR1uUOkB3iPCaeKuhmhOnCx2POVlObkm5Iq	\N	\N	\N	en	0	0	0	0	0	\N	\N	0
\.


--
-- Data for Name: resumes; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.resumes (id, user_id, title, target_position, summary, ats_score, ats_keywords, created_at, updated_at, professional_summary, complete_name, email, phone_number, city, country, professional_summary_english, is_draft, draft_data, source) FROM stdin;
3000000101	3000000001	\N	\N	\N	\N	\N	2026-11-01 09:31:15.123456	2026-11-01 09:32:15.123456	ملخص قديم	Sara <Dev> & Co	sara@example.test	+966 50 000 0000	Riyadh	Saudi Arabia	Builds "fast" Rails & Rust apps.\nLine two 	f	\N	manual
3000000102	3000000001	\N	\N	\N	\N	\N	2026-11-01 09:33:15.123456	2026-11-01 09:34:15.123456	مطورة برمجيات بخبرة عشر سنوات	سارة	\N	\N	\N	\N	\N	t	\N	manual
3000000103	3000000001	\N	\N	\N	\N	\N	2026-11-01 09:35:15.123456	2026-11-01 09:35:15.123456	\N	Empty	\N	\N	\N	\N	\N	f	\N	manual
3000000104	3000000001	\N	\N	\N	\N	\N	2026-11-01 09:36:15.123456	2026-11-01 09:36:15.123456	\N	Float	\N	\N	\N	\N	\N	f	\N	manual
3000000105	3000000001	\N	Senior <Dev>	\N	\N	\N	2026-11-01 09:38:15.123456	2026-11-01 09:39:15.123456	\N	  Nora   Al-Saud\t	 	+966 <1>		KSA & Co	\N	f	\N	linkedin
3000000106	3000000001	\N	\N	\N	\N	\N	2026-11-01 09:38:15.123456	2026-11-01 09:38:15.123456	\N	Parse Date	\N	\N	\N	\N	\N	f	\N	manual
3000000107	3000000001	\N	\N	\N	\N	\N	2026-11-01 09:39:15.123456	2026-11-01 09:40:15.123456	\N	Draft Two	draft@example.test	\N	\N	\N	\N	t	{"current_step":"2","saved_at":"2026-11-01T09:00:00Z"}	manual
3000000108	3000000001	\N	\N	\N	\N	\N	2026-11-01 09:41:15.123456	2026-11-01 09:41:15.123456	\N	Doomed	\N	\N	\N	\N	\N	f	\N	manual
3000000109	3000000001	\N	\N	\N	\N	\N	2026-11-01 09:41:15.123456	2026-11-01 09:41:15.123456	\N	Doomed JSON	\N	\N	\N	\N	\N	f	\N	manual
3000000110	3000000001	\N	\N	\N	\N	\N	2026-11-01 09:41:15.123456	2026-11-01 09:41:15.123456	\N	Translated	\N	\N	\N	\N	\N	f	\N	manual
3000000111	3000000001	\N	\N	\N	\N	\N	2026-11-01 09:41:15.123456	2026-11-01 09:41:15.123456	\N	No Token	\N	\N	\N	\N	\N	f	\N	manual
3000000112	3000000001	\N	\N	\N	\N	\N	2026-11-01 09:41:15.123456	2026-11-01 09:41:15.123456	\N	Items	items@example.test	\N	\N	\N	\N	f	\N	manual
3000000113	3000000001	\N	\N	\N	\N	\N	2026-11-01 09:42:15.123456	2026-11-01 09:42:15.123456	\N	Finish Me	finish@example.test	\N	\N	\N	\N	t	{"current_step":"5"}	manual
3000000114	3000000001	\N	\N	\N	\N	\N	2026-11-01 09:42:15.123456	2026-11-01 09:42:15.123456	ملخص	Edited	edited@example.test	\N	\N	\N	Edits & ships.	f	\N	manual
3000000201	3000000002	\N	\N	\N	\N	\N	2026-11-01 09:37:15.123456	2026-11-01 09:37:15.123456	\N	John Smith	\N	\N	\N	\N	Engineer.	f	\N	manual
3000000301	3000000611	Senior Engineer & Lead of a team with a title over fifty characters	\N	\N	87	\N	2026-11-01 10:40:15.123456	2026-11-01 10:41:15.123456	\N	Nameless <Owner>	owner@example.test	\N	\N	\N	\N	f	\N	manual
3000030001	3000000012	\N	\N	\N	\N	\N	2026-11-01 16:10:15.123456	2026-11-01 16:10:15.123456	\N	Billing en	\N	\N	\N	\N	\N	f	\N	manual
3000030002	3000000013	\N	\N	\N	\N	\N	2026-11-01 16:11:15.123456	2026-11-01 16:11:15.123456	\N	Billing zero	\N	\N	\N	\N	\N	f	\N	manual
3000030003	3000000015	\N	\N	\N	\N	\N	2026-11-01 16:12:15.123456	2026-11-01 16:12:15.123456	\N	Billing edit	\N	\N	\N	\N	\N	f	\N	manual
3000000121	3000000021	\N	\N	\N	\N	\N	2026-11-02 08:16:30.654321	2026-11-02 08:16:30.654321	\N	Rust AI	\N	\N	\N	\N	\N	f	{}	manual
3000000311	3000000301	Backend <Engineer> & Co	\N	\N	\N	\N	2026-11-02 08:16:30.654321	2026-11-02 08:17:30.654321	\N	Sara	\N	 +966 50 123 4567 	\N	\N	\N	f	{}	manual
3000000312	3000000301		\N	\N	\N	\N	2026-11-02 08:18:30.654321	2026-11-05 08:15:30.654321	\N	سارة	\N	\N	\N	\N	\N	t	{}	manual
3000000313	3000000301	\N	\N	\N	\N	\N	2026-11-02 08:19:30.654321	2026-11-02 08:20:30.654321	\N	\N	\N	\N	\N	\N	\N	t	{}	manual
3000000314	3000000303	Jobs	\N	\N	\N	\N	2026-11-02 08:21:30.654321	2026-11-02 08:21:30.654321	\N	\N	\N	05-1234	\N	\N	\N	f	{}	manual
3000008101	3000008001	\N	\N	\N	\N	\N	2026-12-01 09:00:00	2026-12-01 09:00:00	Operations and product leader with 12+ years of experience scaling digital services across fintech and logistics. Led cross-functional teams of up to 40 people, launched platforms used by over two million customers, and cut operating costs by 18% through process automation and data-driven planning. Known for turning strategy into measurable delivery.	Sara Al-Ahmad	sara@example.com	+966 50 123 4567	Riyadh	Saudi Arabia	\N	f	{}	manual
3000008102	3000008001	\N	\N	\N	\N	\N	2026-12-01 09:01:00	2026-12-01 09:01:00	Operations and product leader with 12+ years of experience scaling digital services across fintech and logistics. Led cross-functional teams of up to 40 people, launched platforms used by over two million customers, and cut operating costs by 18% through process automation and data-driven planning. Known for turning strategy into measurable delivery. Operations and product leader with 12+ years of experience scaling digital services across fintech and logistics. Led cross-functional teams of up to 40 people, launched platforms used by over two million customers, and cut operating costs by 18% through process automation and data-driven planning. Known for turning strategy into measurable delivery. Operations and product leader with 12+ years of experience scaling digital services across fintech and logistics. Led cross-functional teams of up to 40 people, launched platforms used by over two million customers, and cut operating costs by 18% through process automation and data-driven planning. Known for turning strategy into measurable delivery.	Abdulrahman Mohammed Al-Qahtani	abdulrahman.alqahtani@example.com	+966 55 987 6543	Dammam	Saudi Arabia	Unused: the stored summary comes first.	f	{}	manual
3000008103	3000008001	\N	\N	\N	\N	\N	2026-12-01 09:02:00	2026-12-01 09:02:00	\N	Solo	\N	\N	\N	\N	\N	f	{}	manual
3000008104	3000008001	\N	\N	\N	\N	\N	2026-12-01 09:03:00	2026-12-01 09:03:00	  “Quoted” summary — with €100, 50% more, naïve café, résumé.\n\nSecond paragraph\twith a tab, a no-break space and   spaces.\nAveryveryveryverylongunbreakablewordthatcannotfitonasinglelineatallbecauseitisfartoolongtofit and well-known hyphenated-words-that-wrap ends here.	  José Müller-Øberg  	jose@example.com	\N	São Paulo	\N	\N	f	{}	manual
3000008105	3000008001	\N	\N	\N	\N	\N	2026-12-01 09:04:00	2026-12-01 09:04:00	Short summary.	Side Bar	side@example.com	+1 555 0100	Austin	USA	\N	f	{}	manual
3000008106	3000008001	\N	\N	\N	\N	\N	2026-12-01 09:05:00	2026-12-01 09:05:00	Has its education in the draft only.	Draft Education	draft@example.com	1	Jeddah	Saudi Arabia	\N	f	{"education":[{"qualification":"Diploma","school":"Old School","from":"2001","to":"2003"},{"degree":"","qualification":"Ignored","university":"Uni","start_date":"2004","end_date":null},"not a hash"]}	manual
3000008107	3000008001	\N	\N	\N	\N	\N	2026-12-01 09:06:00	2026-12-01 09:06:00	```json\nFenced summary text.\n```	Date Formats	dates@example.com	2	Doha	Qatar	\N	f	{}	manual
3000008108	3000008001	\N	\N	\N	\N	\N	2026-12-01 09:07:00	2026-12-01 09:07:00	ملخص بالعربية	Arabic Summary	\N	\N	\N	\N	\N	f	{}	manual
3000008109	3000008001	\N	\N	\N	\N	\N	2026-12-01 09:08:00	2026-12-01 09:08:00	Plain.	Parse Date	\N	\N	\N	\N	\N	f	{}	manual
3000008110	3000008001	\N	\N	\N	\N	\N	2026-12-01 09:09:00	2026-12-01 09:09:00	Plain.	Float Skills	\N	\N	\N	\N	\N	f	{}	manual
3000008111	3000008002	\N	\N	\N	\N	\N	2026-12-01 09:10:00	2026-12-01 09:10:00	Not yours.	Someone Else	\N	\N	\N	\N	\N	f	{}	manual
3000008112	3000008003	\N	\N	\N	\N	\N	2026-12-01 09:11:00	2026-12-01 09:11:00	Operations and product leader with 12+ years of experience scaling digital services across fintech and logistics. Led cross-functional teams of up to 40 people, launched platforms used by over two million customers, and cut operating costs by 18% through process automation and data-driven planning. Known for turning strategy into measurable delivery.	Sara Al-Ahmad	sara@example.com	+966 50 123 4567	Riyadh	Saudi Arabia	\N	f	{}	manual
3000008113	3000008003	\N	\N	\N	\N	\N	2026-12-01 09:12:00	2026-12-01 09:12:00	ملخص بالعربية	Arabic Summary	\N	\N	\N	\N	\N	f	{}	manual
\.


--
-- Data for Name: ai_translations; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.ai_translations (id, user_id, resume_id, arabic_text, english_text, translation_quality, ai_model, tokens_used, status, created_at, updated_at, metadata) FROM stdin;
3000007010	3000000001	3000000110	نص للترجمة	\N	\N	test	\N	completed	2026-11-01 10:40:15.123456	2026-11-01 10:40:15.123456	{}
3000007001	3000000001	3000000101	نص عربي طويل نص عربي طويل نص عربي طويل نص عربي طويل نص عربي طويل نص عربي طويل 	Long English text <with tags> & more, past the fifty character cut	\N	claude-sonnet	321	completed	2026-11-01 11:00:15.123456	2026-11-01 11:00:15.123456	{}
3000007002	3000000001	\N	\N	Short	\N	\N	\N	failed	2026-11-01 11:01:15.123456	2026-11-01 11:01:15.123456	{}
3000013001	3000000021	3000000121	مطورة برمجيات بخبرة	A software developer	high	claude	120	completed	2026-11-02 08:35:30.654321	2026-11-02 08:36:30.654321	{"job_id": "aaaaaaaaaaaaaaaaaaaaaaa1", "skills_extracted": ["Ruby"], "resume_updated_at": "2026-11-02T08:20:30.654321Z", "translation_notes": "Fine", "professional_summary": true}
3000013002	3000000021	3000000121	[مهندس - أكمي]\nقاد الفريق	{"jobs":[{"index":0,"english":"Led the <team> & shipped"},{"index":2,"english":"Wrote code"}],"translation_notes":"ok"}	\N	claude	300	completed	2026-11-02 08:37:30.654321	2026-11-02 08:37:30.654321	{"job_id": "aaaaaaaaaaaaaaaaaaaaaaa2", "job_indices": [0, 2], "job_descriptions": true}
3000013003	3000000021	\N	[مهندس - أكمي]\nقاد الفريق	Translation failed: boom	\N	claude	\N	failed	2026-11-02 08:38:30.654321	2026-11-02 08:38:30.654321	{"job_id": "aaaaaaaaaaaaaaaaaaaaaaa3", "error_code": "timeout", "job_indices": [1], "job_descriptions": true}
3000013004	3000000021	\N	نص عربي طويل	\N	\N	claude	\N	pending	2026-11-02 08:39:30.654321	2026-11-02 08:39:30.654321	{"job_id": "aaaaaaaaaaaaaaaaaaaaaaa4", "professional_summary": true}
3000013005	3000000022	\N	نص عربي	Text	\N	claude	\N	completed	2026-11-02 08:40:30.654321	2026-11-02 08:40:30.654321	{"job_id": "aaaaaaaaaaaaaaaaaaaaaaa5", "professional_summary": true}
3000013006	3000000021	\N	نص	x	\N	claude	\N	completed	2026-11-02 08:41:30.654321	2026-11-02 08:41:30.654321	{"job_id": "aaaaaaaaaaaaaaaaaaaaaaa6", "temperature": 0.7}
3000013007	3000000023	\N	نص	x	\N	claude	\N	completed	2026-11-02 08:42:30.654321	2026-11-02 08:42:30.654321	{"job_id": "aaaaaaaaaaaaaaaaaaaaaaa7"}
\.


--
-- Data for Name: apply_ai_usages; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.apply_ai_usages (id, user_id, day, scores, created_at, updated_at, packs) FROM stdin;
\.


--
-- Data for Name: apply_employers; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.apply_employers (id, name, ats, identifier, host, site, country, verified, active, last_fetched_at, last_error, created_at, updated_at) FROM stdin;
\.


--
-- Data for Name: apply_postings; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.apply_postings (id, employer_id, external_id, title, url, apply_url, location, country, city, description, posted_at, fetched_at, closed_at, created_at, updated_at, apply_email) FROM stdin;
\.


--
-- Data for Name: apply_applications; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.apply_applications (id, user_id, posting_id, status, channel, approval_required, approved_at, questions, answers, missing, summary, cover_letter, hold, error_code, attempts, claimed_at, submit_clicked_at, sent_at, charge, confirmation, created_at, updated_at) FROM stdin;
\.


--
-- Data for Name: apply_disclosures; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.apply_disclosures (id, user_id, application_id, employer_name, channel, recipient, data_categories, consent_version, outcome, created_at, updated_at) FROM stdin;
\.


--
-- Data for Name: apply_documents; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.apply_documents (id, application_id, kind, content_type, filename, byte_size, data, created_at, updated_at) FROM stdin;
\.


--
-- Data for Name: apply_matches; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.apply_matches (id, user_id, posting_id, score, score_reason, created_at, updated_at) FROM stdin;
\.


--
-- Data for Name: apply_preferences; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.apply_preferences (id, user_id, titles, cities, created_at, updated_at) FROM stdin;
1	3000000301	{"Backend <Engineer>","مطور \\"Rails\\""}	{}	2026-11-02 09:15:30.654321	2026-11-02 09:15:30.654321
2	3000000303	{}	{jeddah,remote}	2026-11-02 09:16:30.654321	2026-11-02 09:16:30.654321
\.


--
-- Data for Name: apply_profiles; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.apply_profiles (id, user_id, nationality, visa_status, notice_period, expected_salary_sar, phone, linkedin_url, state, consent_version, consented_at, saved_answers, created_at, updated_at) FROM stdin;
1	3000000302	Saudi	saudi_citizen	one_month	25000	+966501234567	https://www.linkedin.com/in/rust-coach	on	2026-11-28	2026-11-02 09:05:30.654321	{}	2026-11-02 09:05:30.654321	2026-11-02 09:05:30.654321
\.


--
-- Data for Name: certifications; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.certifications (id, resume_id, name, organization, date, created_at, updated_at) FROM stdin;
3000004001	3000000101	AWS SA	Amazon	2023-04	2026-11-01 10:10:15.123456	2026-11-01 10:10:15.123456
3000004002	3000000105	CKA	\N	2023-04-15	2026-11-01 10:11:15.123456	2026-11-01 10:11:15.123456
3000004003	3000000105	Old	 	13/2020	2026-11-01 10:12:15.123456	2026-11-01 10:12:15.123456
3000004004	3000000108	Gone	\N	\N	2026-11-01 10:13:15.123456	2026-11-01 10:13:15.123456
3000004005	3000000113	Replaced	Old	\N	2026-11-01 10:13:15.123456	2026-11-01 10:13:15.123456
3000008000010	3000008101	Project Management Professional (PMP)	PMI	2019	2026-12-01 09:00:00	2026-12-01 09:00:00
3000008000011	3000008101	Lean Six Sigma Black Belt	ASQ	2018	2026-12-01 09:00:00	2026-12-01 09:00:00
3000008000012	3000008101	Certified Scrum Product Owner	Scrum Alliance	2021	2026-12-01 09:00:00	2026-12-01 09:00:00
3000008000039	3000008102	Certified Professional in a Very Long Certification Name Number 1	International Association for Certification Standards	2011	2026-12-01 09:01:00	2026-12-01 09:01:00
3000008000040	3000008102	Certified Professional in a Very Long Certification Name Number 2	International Association for Certification Standards	2012	2026-12-01 09:01:00	2026-12-01 09:01:00
3000008000041	3000008102	Certified Professional in a Very Long Certification Name Number 3	International Association for Certification Standards	2013	2026-12-01 09:01:00	2026-12-01 09:01:00
3000008000042	3000008102	Certified Professional in a Very Long Certification Name Number 4	International Association for Certification Standards	2014	2026-12-01 09:01:00	2026-12-01 09:01:00
3000008000043	3000008102	Certified Professional in a Very Long Certification Name Number 5	International Association for Certification Standards	2015	2026-12-01 09:01:00	2026-12-01 09:01:00
3000008000044	3000008102	Certified Professional in a Very Long Certification Name Number 6	International Association for Certification Standards	2016	2026-12-01 09:01:00	2026-12-01 09:01:00
3000008000058	3000008104	No Date Cert	Org	\N	2026-12-01 09:03:00	2026-12-01 09:03:00
3000008000059	3000008104	No Org Cert	  	2020	2026-12-01 09:03:00	2026-12-01 09:03:00
3000008000060	3000008104	  	Hidden	2021	2026-12-01 09:03:00	2026-12-01 09:03:00
3000008000061	3000008104	Long Date	Org	January 2020 to December 2023, renewed	2026-12-01 09:03:00	2026-12-01 09:03:00
3000008000062	3000008104	NNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNNN	OOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOOO	2022	2026-12-01 09:03:00	2026-12-01 09:03:00
3000008000063	3000008104	Joined	word-split mid fragment	Dec 2019 – Jan 2020	2026-12-01 09:03:00	2026-12-01 09:03:00
3000008000125	3000008112	Project Management Professional (PMP)	PMI	2019	2026-12-01 09:11:00	2026-12-01 09:11:00
3000008000126	3000008112	Lean Six Sigma Black Belt	ASQ	2018	2026-12-01 09:11:00	2026-12-01 09:11:00
3000008000127	3000008112	Certified Scrum Product Owner	Scrum Alliance	2021	2026-12-01 09:11:00	2026-12-01 09:11:00
\.


--
-- Data for Name: coach_chats; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.coach_chats (id, user_id, path, draft, created_at, updated_at, proposals, resume_id) FROM stdin;
3000000401	3000000301	scratch	{"skills": [{"category": "Tech", "skill_names": ["Ruby", "Rust"]}], "complete_name": "Sara <Dev>", "work_experience": [{"company": "Acme & Sons", "job_title": "Engineer", "start_date": "2022-03"}]}	2026-11-02 08:24:30.654321	2026-11-02 08:24:30.654321	[{"id": "p1", "after": "Lead \\"Engineer\\" 'Rust'", "index": 0, "before": "Engineer", "section": "work_experience"}]	\N
3000000402	3000000301	import	{}	2026-11-02 08:24:30.654321	2026-11-02 08:24:30.654321	[]	\N
3000000403	3000000301	scratch	{}	2026-11-02 08:24:30.654321	2026-11-02 08:24:30.654321	[]	\N
3000000404	3000000302	scratch	{}	2026-11-02 08:24:30.654321	2026-11-02 08:24:30.654321	[]	\N
\.


--
-- Data for Name: coach_messages; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.coach_messages (id, coach_chat_id, role, content, created_at, updated_at, fields) FROM stdin;
3000000501	3000000401	assistant	{"p":"/b06fmjgxYronPY1Lm7FcyNC5x7c8yi+Uzwv1A==","h":{"iv":"4CHrQWxYXsMnJlmB","at":"Tez0ovNso0yseVZrQacFuQ=="}}	2026-11-02 08:25:30.654321	2026-11-02 08:25:30.654321	[{"type": "text", "label": "الاسم الأول"}, {"type": "text", "label": "Last <name>"}]
3000000502	3000000401	user	{"p":"lB+4KFf7ptQ8f4SJLrI35cE=","h":{"iv":"GtLIYGm/DRLbhvwO","at":"+JbZ3vAp0Fl42q8g+yakwg=="}}	2026-11-02 08:26:30.654321	2026-11-02 08:26:30.654321	[]
3000000503	3000000401	assistant	{"p":"GZgEy9knF+P/a0KiOL20b+/SMaCRf3McmoskvfagoFD6USfITw7urRUPtobmAIwh8w3xcSfcgjcSwofeAy8GkgRdgsGzW8VYqVIlplVzHEIFJ5HilEh4ZEXApXM3xNROrEP3yzX/Dpmnr5DG0xmLzWNqEkcvp49Wfcze9EEG5AoJLwH7N5g4ZeE08IqY88YsAWICRPARKoNd2IoaCJwg8BcSfR2nCwjK00mhstvl7cDpAKBpxuCSpHbpkr76xyxu90rW3Pw2IQujUO8/3tChqeUwviyiAGgnpTbz","h":{"iv":"+ySnlpzjWUvFOHn2","at":"m+7MeOuhfVG9lHgl4ys+dg==","c":true}}	2026-11-02 08:27:30.654321	2026-11-02 08:27:30.654321	[]
3000000504	3000000401	user	{"p":"xoRxT0K7sw==","h":{"iv":"FmKdeqX+QvpdQaOs","at":"lvwQZZ60TLeVmd6EHGyp7A=="}}	2026-11-02 08:28:30.654321	2026-11-02 08:28:30.654321	[]
3000000505	3000000401	assistant	{"p":"MAbsKnSqpKDu2+ki","h":{"iv":"EQJmdMecEmkXTTN5","at":"LqvEnvwA0TL5JZOeRF9pdg=="}}	2026-11-02 08:29:30.654321	2026-11-02 08:29:30.654321	[{"n": 1, "type": "text", "label": "City"}]
3000000506	3000000402	user	{"p":"QTTWdE0JHtOAfM2lnUgmAsnZEg==","h":{"iv":"s71fqEXKJ0t7leyL","at":"+6KX1geypfO+s5tBuoN70Q==","c":true}}	2026-11-02 08:35:30.654321	2026-11-02 08:36:30.654321	[]
3000000507	3000000404	assistant	{"p":"Hsh/NhxRihDI7lfTHFVVlAI=","h":{"iv":"vNEYGq35z2QIbJ7S","at":"TLBD+trzR0YJEz52zHN5RA=="}}	2026-11-02 08:45:30.654321	2026-11-02 08:45:30.654321	[]
3000000508	3000000403	assistant	Plain text from before encryption	2026-11-02 08:55:30.654321	2026-11-02 08:55:30.654321	[]
\.


--
-- Data for Name: coupons; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.coupons (id, code, description, bonus_summary_translations, bonus_jobs_translations, bonus_cv_builder_generations, bonus_job_based_generations, expires_at, max_redemptions, redemptions_count, active, created_at, updated_at, unlimited) FROM stdin;
\.


--
-- Data for Name: coupon_redemptions; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.coupon_redemptions (id, user_id, coupon_id, redeemed_at, created_at, updated_at) FROM stdin;
\.


--
-- Data for Name: credit_ledger_entries; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.credit_ledger_entries (id, user_id, amount, balance_after, reason, idempotency_key, metadata, created_at, updated_at) FROM stdin;
3000020001	3000000012	10	1000	signup_bonus	rust-seed:3000000012:0	{}	2026-11-01 11:10:15.123456	2026-11-01 11:10:15.123456
3000020002	3000000012	20	1001	purchase	rust-seed:3000000012:1	{}	2026-11-01 11:11:15.123456	2026-11-01 11:11:15.123456
3000020003	3000000012	30	1002	coupon	rust-seed:3000000012:2	{}	2026-11-01 11:12:15.123456	2026-11-01 11:12:15.123456
3000020004	3000000012	-1	1003	coach_message	rust-seed:3000000012:3	{}	2026-11-01 11:13:15.123456	2026-11-01 11:13:15.123456
3000020005	3000000012	50	1004	refund	rust-seed:3000000012:4	{}	2026-11-01 11:14:15.123456	2026-11-01 11:14:15.123456
3000020006	3000000012	60	1005	admin_adjustment	rust-seed:3000000012:5	{}	2026-11-01 11:15:15.123456	2026-11-01 11:15:15.123456
3000020007	3000000012	-1	1006	overage_summary_translation	rust-seed:3000000012:6	{}	2026-11-01 11:16:15.123456	2026-11-01 11:16:15.123456
3000020008	3000000012	-2	1007	overage_jobs_translation	rust-seed:3000000012:7	{}	2026-11-01 11:17:15.123456	2026-11-01 11:17:15.123456
3000020009	3000000012	-3	1008	overage_job_based_generation	rust-seed:3000000012:8	{}	2026-11-01 11:18:15.123456	2026-11-01 11:18:15.123456
3000020010	3000000012	-1	1009	overage_document_ai	rust-seed:3000000012:9	{}	2026-11-01 11:19:15.123456	2026-11-01 11:19:15.123456
3000020011	3000000012	-2	1010	overage_job_application	rust-seed:3000000012:10	{}	2026-11-01 11:20:15.123456	2026-11-01 11:20:15.123456
3000020012	3000000012	120	1011	signup_bonus	rust-seed:3000000012:11	{}	2026-11-01 11:21:15.123456	2026-11-01 11:21:15.123456
3000020013	3000000012	130	1012	purchase	rust-seed:3000000012:12	{}	2026-11-01 11:22:15.123456	2026-11-01 11:22:15.123456
3000020014	3000000012	140	1013	coupon	rust-seed:3000000012:13	{}	2026-11-01 11:23:15.123456	2026-11-01 11:23:15.123456
3000020015	3000000012	-3	1014	coach_message	rust-seed:3000000012:14	{}	2026-11-01 11:24:15.123456	2026-11-01 11:24:15.123456
3000020016	3000000012	160	1015	refund	rust-seed:3000000012:15	{}	2026-11-01 11:25:15.123456	2026-11-01 11:25:15.123456
3000020017	3000000012	170	1016	admin_adjustment	rust-seed:3000000012:16	{}	2026-11-01 11:26:15.123456	2026-11-01 11:26:15.123456
3000020018	3000000012	-3	1017	overage_summary_translation	rust-seed:3000000012:17	{}	2026-11-01 11:27:15.123456	2026-11-01 11:27:15.123456
3000020019	3000000012	-1	1018	overage_jobs_translation	rust-seed:3000000012:18	{}	2026-11-01 11:28:15.123456	2026-11-01 11:28:15.123456
3000020020	3000000012	-2	1019	overage_job_based_generation	rust-seed:3000000012:19	{}	2026-11-01 11:29:15.123456	2026-11-01 11:29:15.123456
3000020021	3000000012	-3	1020	overage_document_ai	rust-seed:3000000012:20	{}	2026-11-01 11:30:15.123456	2026-11-01 11:30:15.123456
3000020022	3000000012	-1	1021	overage_job_application	rust-seed:3000000012:21	{}	2026-11-01 11:30:15.123456	2026-11-01 11:31:15.123456
3000020101	3000000013	10	10	signup_bonus	signup_bonus:3000000013	{}	2026-11-01 12:50:15.123456	2026-11-01 12:50:15.123456
3000020102	3000000013	-10	0	overage_document_ai	rust-seed:3000000013:spent	{"kind": "document_ai"}	2026-11-01 12:51:15.123456	2026-11-01 12:51:15.123456
\.


--
-- Data for Name: credit_purchases; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.credit_purchases (id, user_id, pack, credits, amount_halalas, currency, status, moyasar_invoice_id, checkout_url, paid_at, created_at, updated_at) FROM stdin;
3000010001	3000000012	credits_100	100	1900	SAR	pending	inv_rust_paid	https://checkout.moyasar.com/invoices/inv_rust_paid	\N	2026-11-01 14:30:15.123456	2026-11-01 14:30:15.123456
3000010002	3000000012	credits_100	100	1900	SAR	pending	inv_rust_expired	https://checkout.moyasar.com/invoices/inv_rust_expired	\N	2026-11-01 14:30:15.123456	2026-11-01 14:30:15.123456
3000010003	3000000012	credits_100	100	1900	SAR	pending	inv_rust_amount	https://checkout.moyasar.com/invoices/inv_rust_amount	\N	2026-11-01 14:30:15.123456	2026-11-01 14:30:15.123456
3000010004	3000000012	credits_100	100	1900	SAR	pending	inv_rust_initiated	https://checkout.moyasar.com/invoices/inv_rust_initiated	\N	2026-11-01 14:30:15.123456	2026-11-01 14:30:15.123456
3000010005	3000000012	credits_100	100	1900	SAR	paid	inv_rust_done	https://checkout.moyasar.com/invoices/inv_rust_done	2026-11-01 14:30:15.123456	2026-11-01 14:30:15.123456	2026-11-01 14:30:15.123456
3000010006	3000000012	credits_100	100	1900	SAR	pending	inv_rust_down	https://checkout.moyasar.com/invoices/inv_rust_down	\N	2026-11-01 14:30:15.123456	2026-11-01 14:30:15.123456
3000010007	3000000012	credits_100	100	1900	SAR	pending	inv_rust_currency	https://checkout.moyasar.com/invoices/inv_rust_currency	\N	2026-11-01 14:30:15.123456	2026-11-01 14:30:15.123456
3000010008	3000000012	credits_100	100	1900	SAR	pending	inv_rust_other_id	https://checkout.moyasar.com/invoices/inv_rust_other_id	\N	2026-11-01 14:30:15.123456	2026-11-01 14:30:15.123456
3000010009	3000000012	credits_100	100	1900	SAR	pending	inv_rust_failed_other	https://checkout.moyasar.com/invoices/inv_rust_failed_other	\N	2026-11-01 14:30:15.123456	2026-11-01 14:30:15.123456
3000010010	3000000012	credits_100	100	1900	SAR	pending	inv_rust_lower	https://checkout.moyasar.com/invoices/inv_rust_lower	\N	2026-11-01 14:30:15.123456	2026-11-01 14:30:15.123456
3000010011	3000000012	credits_100	100	1900	SAR	pending	4242	https://checkout.moyasar.com/invoices/4242	\N	2026-11-01 14:30:15.123456	2026-11-01 14:30:15.123456
3000010012	3000000012	credits_100	100	1900	SAR	pending	\N	\N	\N	2026-11-01 14:30:15.123456	2026-11-01 14:30:15.123456
3000010013	3000000012	credits_300	300	4900	SAR	pending	inv_rust_big	https://checkout.moyasar.com/invoices/inv_rust_big	\N	2026-11-01 14:30:15.123456	2026-11-01 14:30:15.123456
\.


--
-- Data for Name: cv_analyses; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.cv_analyses (id, user_id, status, original_filename, extracted_text, analysis_results, error_message, target_job, target_industry, language, ai_model, tokens_used, metadata, created_at, updated_at, progress) FROM stdin;
1	3000000003	completed	cv-0.pdf	\N	{}	\N	\N	\N	ar	\N	\N	{}	2026-12-27 05:00:18	2026-12-27 05:00:20	0
2	3000000003	completed	cv-1.pdf	\N	{}	\N	\N	\N	ar	\N	\N	{}	2026-12-27 05:00:17	2026-12-27 05:00:21	0
3	3000000003	completed	cv-2.pdf	\N	{}	\N	\N	\N	ar	\N	\N	{}	2026-12-27 05:00:16	2026-12-27 05:00:26.25	0
4	3000000003	failed	cv-3.pdf	\N	{}	\N	\N	\N	ar	\N	\N	{}	2026-12-27 05:00:15	2026-12-27 05:00:16	0
3000012001	3000000021	completed	cv.pdf	\N	{"overall_score": 80}	\N	\N	\N	ar	\N	\N	{}	2026-11-02 08:29:30.654321	2026-11-02 08:29:30.654321	100
3000012002	3000000021	processing	cv.pdf	\N	\N	\N	\N	\N	en	\N	\N	{}	2026-11-02 08:30:30.654321	2026-11-02 08:30:30.654321	40
3000012003	3000000021	failed	cv.pdf	\N	\N	تعذر التحليل	\N	\N	\N	\N	\N	{}	2026-11-02 08:31:30.654321	2026-11-02 08:31:30.654321	3
3000012004	3000000022	pending	cv.pdf	\N	\N	\N	\N	\N	\N	\N	\N	{}	2026-11-02 08:32:30.654321	2026-11-02 08:32:30.654321	0
\.


--
-- Data for Name: cv_generations; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.cv_generations (id, user_id, resume_id, job_description, generated_content, ai_model, status, tokens_used, metadata, created_at, updated_at, is_draft, draft_data) FROM stdin;
3000006001	3000000001	3000000101	Job 0	\N	claude-sonnet	completed	1000	\N	2026-11-01 10:50:15.123456	2026-11-01 10:51:15.123456	f	{}
3000006002	3000000001	\N	Job 1	\N	claude-sonnet	failed	1001	\N	2026-11-01 10:51:15.123456	2026-11-01 10:52:15.123456	f	{}
3000006003	3000000001	3000000101	Job 2	\N	claude-sonnet	processing	\N	\N	2026-11-01 10:52:15.123456	2026-11-01 10:53:15.123456	f	{}
3000006004	3000000001	\N	Job 3	\N	claude-sonnet	completed	1003	\N	2026-11-01 10:53:15.123456	2026-11-01 10:54:15.123456	f	{}
3000006005	3000000001	3000000101	Job 4	\N	claude-sonnet	cancelled	1004	\N	2026-11-01 10:54:15.123456	2026-11-01 10:55:15.123456	f	{}
3000006006	3000000001	\N	Job 5	\N	cv_builder	draft	1005	\N	2026-11-01 10:55:15.123456	2026-11-01 10:56:15.123456	f	{}
3000014002	3000000021	3000000121	Data engineer	\N	claude	processing	\N	\N	2026-11-02 08:47:30.654321	2026-11-02 08:47:30.654321	f	{}
3000014003	3000000021	3000000121	Designer	\N	claude	failed	15	\N	2026-11-02 08:48:30.654321	2026-11-02 08:48:30.654321	f	{}
3000014004	3000000021	\N	Builder export	\N	cv_builder	completed	1000	\N	2026-11-02 08:49:30.654321	2026-11-02 08:49:30.654321	f	{}
3000014005	3000000021	3000000121	Cancelled one	\N	claude	cancelled	\N	\N	2026-11-02 08:50:30.654321	2026-11-02 08:50:30.654321	f	{}
3000014006	3000000022	\N	Other user	\N	claude	completed	5	\N	2026-11-02 08:51:30.654321	2026-11-02 08:51:30.654321	f	{}
3000014001	3000000021	3000000121	Senior <Rails> engineer & lead	Summary\n"quoted"	claude	completed	900	{"pdf_data": "JVBERi0x", "pdf_error": null, "source": "job_description", "email": "s@example.test", "pdf_generated": true, "pdf_size": 12345, "complete_name": "Sara <Dev>", "overage_key": "k", "pdf_size": 2}	2026-11-02 08:45:30.654321	2026-11-02 08:46:30.654321	f	{}
3000014007	3000000021	3000000121	Float	\N	claude	completed	\N	{"pdf_size": 1.5}	2026-11-02 08:52:30.654321	2026-11-02 08:52:30.654321	f	{}
3000008201	3000008001	3000008101	Rust PDF current	\N	gpt-4o-mini	completed	\N	{"pdf_generated":true,"pdf_data":"JVBERi0xLjQKMSAwIG9iago8PCAvVHlwZSAvQ2F0YWxvZyAvUGFnZXMgMiAw\\nIFIgPj4KZW5kb2JqCjIgMCBvYmoKPDwgL1R5cGUgL1BhZ2VzIC9LaWRzIFsz\\nIDAgUl0gL0NvdW50IDEgPj4KZW5kb2JqCjMgMCBvYmoKPDwgL1R5cGUgL1Bh\\nZ2UgL1BhcmVudCAyIDAgUiAvTWVkaWFCb3ggWzAgMCA2MTIgNzkyXSAvQ29u\\ndGVudHMgNCAwIFIgPj4KZW5kb2JqCjQgMCBvYmoKPDwgL0xlbmd0aCAzOCA+\\nPgpzdHJlYW0KQlQgL0YxIDEyIFRmIDcyIDcyMCBUZCAoQ3VycmVudCkgVGog\\nRVQKZW5kc3RyZWFtCmVuZG9iagp4cmVmCjAgNQowMDAwMDAwMDAwIDY1NTM1\\nIGYgCjAwMDAwMDAwMDkgMDAwMDAgbiAKMDAwMDAwMDA1OCAwMDAwMCBuIAow\\nMDAwMDAwMTE1IDAwMDAwIG4gCjAwMDAwMDAyMDIgMDAwMDAgbiAKdHJhaWxl\\ncgo8PCAvU2l6ZSA1IC9Sb290IDEgMCBSID4+CnN0YXJ0eHJlZgoyOTAKJSVF\\nT0YK\\n","pdf_filename":"Current_CV.pdf","pdf_version":"2.2","ats_template":"harvard_classic"}	2026-12-01 09:00:00	2026-12-01 09:00:00	f	{}
3000008202	3000008001	3000008101	Rust PDF stale	\N	gpt-4o-mini	completed	\N	{"pdf_generated":true,"pdf_data":"JVBERi0xLjQKMSAwIG9iago8PCAvVHlwZSAvQ2F0YWxvZyAvUGFnZXMgMiAw\\nIFIgPj4KZW5kb2JqCjIgMCBvYmoKPDwgL1R5cGUgL1BhZ2VzIC9LaWRzIFsz\\nIDAgUl0gL0NvdW50IDEgPj4KZW5kb2JqCjMgMCBvYmoKPDwgL1R5cGUgL1Bh\\nZ2UgL1BhcmVudCAyIDAgUiAvTWVkaWFCb3ggWzAgMCA2MTIgNzkyXSAvQ29u\\ndGVudHMgNCAwIFIgPj4KZW5kb2JqCjQgMCBvYmoKPDwgL0xlbmd0aCAzNiA+\\nPgpzdHJlYW0KQlQgL0YxIDEyIFRmIDcyIDcyMCBUZCAoU3RhbGUpIFRqIEVU\\nCmVuZHN0cmVhbQplbmRvYmoKeHJlZgowIDUKMDAwMDAwMDAwMCA2NTUzNSBm\\nIAowMDAwMDAwMDA5IDAwMDAwIG4gCjAwMDAwMDAwNTggMDAwMDAgbiAKMDAw\\nMDAwMDExNSAwMDAwMCBuIAowMDAwMDAwMjAyIDAwMDAwIG4gCnRyYWlsZXIK\\nPDwgL1NpemUgNSAvUm9vdCAxIDAgUiA+PgpzdGFydHhyZWYKMjg4CiUlRU9G\\nCg==\\n","pdf_filename":"Stale_CV.pdf","pdf_version":"2.1","ats_template":"harvard_classic"}	2026-12-01 09:01:00	2026-12-01 09:01:00	f	{}
3000008203	3000008001	3000008101	Rust PDF no_pdf	\N	gpt-4o-mini	completed	\N	{"pdf_generated":false,"pdf_error":"Prawn failed"}	2026-12-01 09:02:00	2026-12-01 09:02:00	f	{}
3000008204	3000008002	\N	Rust PDF other_user	\N	gpt-4o-mini	completed	\N	{"pdf_generated":true,"pdf_data":"JVBERi0xLjQKMSAwIG9iago8PCAvVHlwZSAvQ2F0YWxvZyAvUGFnZXMgMiAw\\nIFIgPj4KZW5kb2JqCjIgMCBvYmoKPDwgL1R5cGUgL1BhZ2VzIC9LaWRzIFsz\\nIDAgUl0gL0NvdW50IDEgPj4KZW5kb2JqCjMgMCBvYmoKPDwgL1R5cGUgL1Bh\\nZ2UgL1BhcmVudCAyIDAgUiAvTWVkaWFCb3ggWzAgMCA2MTIgNzkyXSAvQ29u\\ndGVudHMgNCAwIFIgPj4KZW5kb2JqCjQgMCBvYmoKPDwgL0xlbmd0aCAzNiA+\\nPgpzdHJlYW0KQlQgL0YxIDEyIFRmIDcyIDcyMCBUZCAoT3RoZXIpIFRqIEVU\\nCmVuZHN0cmVhbQplbmRvYmoKeHJlZgowIDUKMDAwMDAwMDAwMCA2NTUzNSBm\\nIAowMDAwMDAwMDA5IDAwMDAwIG4gCjAwMDAwMDAwNTggMDAwMDAgbiAKMDAw\\nMDAwMDExNSAwMDAwMCBuIAowMDAwMDAwMjAyIDAwMDAwIG4gCnRyYWlsZXIK\\nPDwgL1NpemUgNSAvUm9vdCAxIDAgUiA+PgpzdGFydHhyZWYKMjg4CiUlRU9G\\nCg==\\n","pdf_filename":"Other_CV.pdf","pdf_version":"2.2","ats_template":"harvard_classic"}	2026-12-01 09:03:00	2026-12-01 09:03:00	f	{}
3000008205	3000008001	3000008101	Rust PDF arabic_filename	\N	gpt-4o-mini	completed	\N	{"pdf_generated":true,"pdf_data":"JVBERi0xLjQKMSAwIG9iago8PCAvVHlwZSAvQ2F0YWxvZyAvUGFnZXMgMiAw\\nIFIgPj4KZW5kb2JqCjIgMCBvYmoKPDwgL1R5cGUgL1BhZ2VzIC9LaWRzIFsz\\nIDAgUl0gL0NvdW50IDEgPj4KZW5kb2JqCjMgMCBvYmoKPDwgL1R5cGUgL1Bh\\nZ2UgL1BhcmVudCAyIDAgUiAvTWVkaWFCb3ggWzAgMCA2MTIgNzkyXSAvQ29u\\ndGVudHMgNCAwIFIgPj4KZW5kb2JqCjQgMCBvYmoKPDwgL0xlbmd0aCAzNyA+\\nPgpzdHJlYW0KQlQgL0YxIDEyIFRmIDcyIDcyMCBUZCAoQXJhYmljKSBUaiBF\\nVAplbmRzdHJlYW0KZW5kb2JqCnhyZWYKMCA1CjAwMDAwMDAwMDAgNjU1MzUg\\nZiAKMDAwMDAwMDAwOSAwMDAwMCBuIAowMDAwMDAwMDU4IDAwMDAwIG4gCjAw\\nMDAwMDAxMTUgMDAwMDAgbiAKMDAwMDAwMDIwMiAwMDAwMCBuIAp0cmFpbGVy\\nCjw8IC9TaXplIDUgL1Jvb3QgMSAwIFIgPj4Kc3RhcnR4cmVmCjI4OQolJUVP\\nRgo=\\n","pdf_filename":"سيرة_CV.pdf","pdf_version":"2.2","ats_template":"harvard_classic"}	2026-12-01 09:04:00	2026-12-01 09:04:00	f	{}
3000008206	3000008001	3000008101	Rust PDF cv_builder	\N	cv_builder	completed	\N	{"pdf_generated":"true","pdf_data":"JVBERi0xLjQKMSAwIG9iago8PCAvVHlwZSAvQ2F0YWxvZyAvUGFnZXMgMiAw\\nIFIgPj4KZW5kb2JqCjIgMCBvYmoKPDwgL1R5cGUgL1BhZ2VzIC9LaWRzIFsz\\nIDAgUl0gL0NvdW50IDEgPj4KZW5kb2JqCjMgMCBvYmoKPDwgL1R5cGUgL1Bh\\nZ2UgL1BhcmVudCAyIDAgUiAvTWVkaWFCb3ggWzAgMCA2MTIgNzkyXSAvQ29u\\ndGVudHMgNCAwIFIgPj4KZW5kb2JqCjQgMCBvYmoKPDwgL0xlbmd0aCAzOCA+\\nPgpzdHJlYW0KQlQgL0YxIDEyIFRmIDcyIDcyMCBUZCAoQnVpbGRlcikgVGog\\nRVQKZW5kc3RyZWFtCmVuZG9iagp4cmVmCjAgNQowMDAwMDAwMDAwIDY1NTM1\\nIGYgCjAwMDAwMDAwMDkgMDAwMDAgbiAKMDAwMDAwMDA1OCAwMDAwMCBuIAow\\nMDAwMDAwMTE1IDAwMDAwIG4gCjAwMDAwMDAyMDIgMDAwMDAgbiAKdHJhaWxl\\ncgo8PCAvU2l6ZSA1IC9Sb290IDEgMCBSID4+CnN0YXJ0eHJlZgoyOTAKJSVF\\nT0YK\\n","ats_template":"harvard_classic"}	2026-12-01 09:05:00	2026-12-01 09:05:00	f	{}
3000008207	3000008001	3000008101	Rust PDF failed	\N	gpt-4o-mini	failed	\N	{"pdf_generated":true,"pdf_data":"JVBERi0xLjQKMSAwIG9iago8PCAvVHlwZSAvQ2F0YWxvZyAvUGFnZXMgMiAw\\nIFIgPj4KZW5kb2JqCjIgMCBvYmoKPDwgL1R5cGUgL1BhZ2VzIC9LaWRzIFsz\\nIDAgUl0gL0NvdW50IDEgPj4KZW5kb2JqCjMgMCBvYmoKPDwgL1R5cGUgL1Bh\\nZ2UgL1BhcmVudCAyIDAgUiAvTWVkaWFCb3ggWzAgMCA2MTIgNzkyXSAvQ29u\\ndGVudHMgNCAwIFIgPj4KZW5kb2JqCjQgMCBvYmoKPDwgL0xlbmd0aCAzNyA+\\nPgpzdHJlYW0KQlQgL0YxIDEyIFRmIDcyIDcyMCBUZCAoRmFpbGVkKSBUaiBF\\nVAplbmRzdHJlYW0KZW5kb2JqCnhyZWYKMCA1CjAwMDAwMDAwMDAgNjU1MzUg\\nZiAKMDAwMDAwMDAwOSAwMDAwMCBuIAowMDAwMDAwMDU4IDAwMDAwIG4gCjAw\\nMDAwMDAxMTUgMDAwMDAgbiAKMDAwMDAwMDIwMiAwMDAwMCBuIAp0cmFpbGVy\\nCjw8IC9TaXplIDUgL1Jvb3QgMSAwIFIgPj4Kc3RhcnR4cmVmCjI4OQolJUVP\\nRgo=\\n","pdf_filename":"Failed_CV.pdf","ats_template":"harvard_classic"}	2026-12-01 09:06:00	2026-12-01 09:06:00	f	{}
3000008208	3000008001	3000008101	Rust PDF null_metadata	\N	gpt-4o-mini	completed	\N	\N	2026-12-01 09:07:00	2026-12-01 09:07:00	f	{}
3000008209	3000008001	3000008101	Rust PDF strict_base64	\N	gpt-4o-mini	completed	\N	{"pdf_generated":true,"pdf_data":"JVBERi0xLjQKMSAwIG9iago8PCAvVHlwZSAvQ2F0YWxvZyAvUGFnZXMgMiAwIFIgPj4KZW5kb2JqCjIgMCBvYmoKPDwgL1R5cGUgL1BhZ2VzIC9LaWRzIFszIDAgUl0gL0NvdW50IDEgPj4KZW5kb2JqCjMgMCBvYmoKPDwgL1R5cGUgL1BhZ2UgL1BhcmVudCAyIDAgUiAvTWVkaWFCb3ggWzAgMCA2MTIgNzkyXSAvQ29udGVudHMgNCAwIFIgPj4KZW5kb2JqCjQgMCBvYmoKPDwgL0xlbmd0aCAzNyA+PgpzdHJlYW0KQlQgL0YxIDEyIFRmIDcyIDcyMCBUZCAoU3RyaWN0KSBUaiBFVAplbmRzdHJlYW0KZW5kb2JqCnhyZWYKMCA1CjAwMDAwMDAwMDAgNjU1MzUgZiAKMDAwMDAwMDAwOSAwMDAwMCBuIAowMDAwMDAwMDU4IDAwMDAwIG4gCjAwMDAwMDAxMTUgMDAwMDAgbiAKMDAwMDAwMDIwMiAwMDAwMCBuIAp0cmFpbGVyCjw8IC9TaXplIDUgL1Jvb3QgMSAwIFIgPj4Kc3RhcnR4cmVmCjI4OQolJUVPRgo=","pdf_filename":"Strict_CV.pdf","pdf_version":"2.2","ats_template":"harvard_classic"}	2026-12-01 09:08:00	2026-12-01 09:08:00	f	{}
3000008210	3000008001	3000008101	Rust PDF empty_filename	\N	gpt-4o-mini	completed	\N	{"pdf_generated":true,"pdf_data":"JVBERi0xLjQKMSAwIG9iago8PCAvVHlwZSAvQ2F0YWxvZyAvUGFnZXMgMiAw\\nIFIgPj4KZW5kb2JqCjIgMCBvYmoKPDwgL1R5cGUgL1BhZ2VzIC9LaWRzIFsz\\nIDAgUl0gL0NvdW50IDEgPj4KZW5kb2JqCjMgMCBvYmoKPDwgL1R5cGUgL1Bh\\nZ2UgL1BhcmVudCAyIDAgUiAvTWVkaWFCb3ggWzAgMCA2MTIgNzkyXSAvQ29u\\ndGVudHMgNCAwIFIgPj4KZW5kb2JqCjQgMCBvYmoKPDwgL0xlbmd0aCAzNiA+\\nPgpzdHJlYW0KQlQgL0YxIDEyIFRmIDcyIDcyMCBUZCAoRW1wdHkpIFRqIEVU\\nCmVuZHN0cmVhbQplbmRvYmoKeHJlZgowIDUKMDAwMDAwMDAwMCA2NTUzNSBm\\nIAowMDAwMDAwMDA5IDAwMDAwIG4gCjAwMDAwMDAwNTggMDAwMDAgbiAKMDAw\\nMDAwMDExNSAwMDAwMCBuIAowMDAwMDAwMjAyIDAwMDAwIG4gCnRyYWlsZXIK\\nPDwgL1NpemUgNSAvUm9vdCAxIDAgUiA+PgpzdGFydHhyZWYKMjg4CiUlRU9G\\nCg==\\n","pdf_filename":"","pdf_version":"2.2","ats_template":"harvard_classic"}	2026-12-01 09:09:00	2026-12-01 09:09:00	f	{}
3000008211	3000008001	3000008101	Rust PDF processing	\N	gpt-4o-mini	processing	\N	{"pdf_data":"JVBERi0xLjQKMSAwIG9iago8PCAvVHlwZSAvQ2F0YWxvZyAvUGFnZXMgMiAw\\nIFIgPj4KZW5kb2JqCjIgMCBvYmoKPDwgL1R5cGUgL1BhZ2VzIC9LaWRzIFsz\\nIDAgUl0gL0NvdW50IDEgPj4KZW5kb2JqCjMgMCBvYmoKPDwgL1R5cGUgL1Bh\\nZ2UgL1BhcmVudCAyIDAgUiAvTWVkaWFCb3ggWzAgMCA2MTIgNzkyXSAvQ29u\\ndGVudHMgNCAwIFIgPj4KZW5kb2JqCjQgMCBvYmoKPDwgL0xlbmd0aCA0MSA+\\nPgpzdHJlYW0KQlQgL0YxIDEyIFRmIDcyIDcyMCBUZCAoUHJvY2Vzc2luZykg\\nVGogRVQKZW5kc3RyZWFtCmVuZG9iagp4cmVmCjAgNQowMDAwMDAwMDAwIDY1\\nNTM1IGYgCjAwMDAwMDAwMDkgMDAwMDAgbiAKMDAwMDAwMDA1OCAwMDAwMCBu\\nIAowMDAwMDAwMTE1IDAwMDAwIG4gCjAwMDAwMDAyMDIgMDAwMDAgbiAKdHJh\\naWxlcgo8PCAvU2l6ZSA1IC9Sb290IDEgMCBSID4+CnN0YXJ0eHJlZgoyOTMK\\nJSVFT0YK\\n","pdf_filename":"Processing_CV.pdf","pdf_version":"2.2","ats_template":"harvard_classic"}	2026-12-01 09:10:00	2026-12-01 09:10:00	f	{}
3000008212	3000008001	3000008101	Rust PDF redraw	\N	gpt-4o-mini	completed	\N	{"pdf_generated":true,"pdf_data":"JVBERi0xLjQKMSAwIG9iago8PCAvVHlwZSAvQ2F0YWxvZyAvUGFnZXMgMiAw\\nIFIgPj4KZW5kb2JqCjIgMCBvYmoKPDwgL1R5cGUgL1BhZ2VzIC9LaWRzIFsz\\nIDAgUl0gL0NvdW50IDEgPj4KZW5kb2JqCjMgMCBvYmoKPDwgL1R5cGUgL1Bh\\nZ2UgL1BhcmVudCAyIDAgUiAvTWVkaWFCb3ggWzAgMCA2MTIgNzkyXSAvQ29u\\ndGVudHMgNCAwIFIgPj4KZW5kb2JqCjQgMCBvYmoKPDwgL0xlbmd0aCAzNyA+\\nPgpzdHJlYW0KQlQgL0YxIDEyIFRmIDcyIDcyMCBUZCAoUmVkcmF3KSBUaiBF\\nVAplbmRzdHJlYW0KZW5kb2JqCnhyZWYKMCA1CjAwMDAwMDAwMDAgNjU1MzUg\\nZiAKMDAwMDAwMDAwOSAwMDAwMCBuIAowMDAwMDAwMDU4IDAwMDAwIG4gCjAw\\nMDAwMDAxMTUgMDAwMDAgbiAKMDAwMDAwMDIwMiAwMDAwMCBuIAp0cmFpbGVy\\nCjw8IC9TaXplIDUgL1Jvb3QgMSAwIFIgPj4Kc3RhcnR4cmVmCjI4OQolJUVP\\nRgo=\\n","pdf_filename":"Redraw_CV.pdf","pdf_version":"2.1","ats_template":"harvard_classic","pdf_error":"Prawn failed","temperature":0.7,"score":12345.678,"notes":"<b>&</b>","generated_data":{"professional_summary":"Redrawn summary: operations <leader> & builder.","work_experiences":[{"job_title":"Director","description":"Led teams.\\n\\nCut costs."}],"skills":[{"category":"Leadership","details":"Coaching, Hiring"},{"category":null,"details":"Orphan"}],"educations":[{"degree":"MBA","institution":"King Saud University","start_date":"2014","end_date":"2016"}],"certifications":[{"name":"PMP","organization":"PMI","date":null}],"languages":[{"language":"Arabic","proficiency":"Native"}]}}	2026-12-01 09:11:00	2026-12-01 09:11:00	f	{}
3000008213	3000008002	\N	Rust PDF redraw_no_resume	\N	gpt-4o-mini	completed	\N	{"pdf_generated":true,"pdf_data":"JVBERi0xLjQKMSAwIG9iago8PCAvVHlwZSAvQ2F0YWxvZyAvUGFnZXMgMiAw\\nIFIgPj4KZW5kb2JqCjIgMCBvYmoKPDwgL1R5cGUgL1BhZ2VzIC9LaWRzIFsz\\nIDAgUl0gL0NvdW50IDEgPj4KZW5kb2JqCjMgMCBvYmoKPDwgL1R5cGUgL1Bh\\nZ2UgL1BhcmVudCAyIDAgUiAvTWVkaWFCb3ggWzAgMCA2MTIgNzkyXSAvQ29u\\ndGVudHMgNCAwIFIgPj4KZW5kb2JqCjQgMCBvYmoKPDwgL0xlbmd0aCAzOSA+\\nPgpzdHJlYW0KQlQgL0YxIDEyIFRmIDcyIDcyMCBUZCAoTm9SZXN1bWUpIFRq\\nIEVUCmVuZHN0cmVhbQplbmRvYmoKeHJlZgowIDUKMDAwMDAwMDAwMCA2NTUz\\nNSBmIAowMDAwMDAwMDA5IDAwMDAwIG4gCjAwMDAwMDAwNTggMDAwMDAgbiAK\\nMDAwMDAwMDExNSAwMDAwMCBuIAowMDAwMDAwMjAyIDAwMDAwIG4gCnRyYWls\\nZXIKPDwgL1NpemUgNSAvUm9vdCAxIDAgUiA+PgpzdGFydHhyZWYKMjkxCiUl\\nRU9GCg==\\n","pdf_filename":"NoResume_CV.pdf","pdf_version":"2.2","ats_template":"harvard_classic","generated_data":{"professional_summary":"Redrawn summary: operations <leader> & builder.","work_experiences":[{"job_title":"Director","description":"Led teams.\\n\\nCut costs."}],"skills":[{"category":"Leadership","details":"Coaching, Hiring"},{"category":null,"details":"Orphan"}],"educations":[{"degree":"MBA","institution":"King Saud University","start_date":"2014","end_date":"2016"}],"certifications":[{"name":"PMP","organization":"PMI","date":null}],"languages":[{"language":"Arabic","proficiency":"Native"}]}}	2026-12-01 09:12:00	2026-12-01 09:12:00	f	{}
\.


--
-- Data for Name: cv_imports; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.cv_imports (id, user_id, status, original_filename, extracted_text, parsed_data, error_message, detected_language, resume_id, job_id, created_at, updated_at) FROM stdin;
3000010001	3000000021	completed	cv.pdf	\N	{"email": "sara@example.test", "years": 10, "skills": [{"category": "Technical", "skill_names": ["Ruby", "Rust"]}], "complete_name": "Sara <Dev> & Co", "work_experiences": [{"company": "Acme", "end_date": null, "job_title": "Engineer", "is_current": true, "start_date": "2020-01", "responsibilities": ["Led", "Shipped"]}], "professional_summary": "مطورة برمجيات\\nLine \\"two\\""}	\N	en	\N	\N	2026-11-02 08:17:30.654321	2026-11-02 08:18:30.654321
3000010002	3000000021	pending	cv.pdf	\N	{}	\N	\N	\N	\N	2026-11-02 08:19:30.654321	2026-11-02 08:19:30.654321
3000010003	3000000021	processing	cv.pdf	\N	{}	\N	\N	\N	\N	2026-11-02 08:20:30.654321	2026-11-02 08:20:30.654321
3000010004	3000000021	failed	cv.pdf	\N	{}	timed out <after> 30 min	\N	\N	\N	2026-11-02 08:21:30.654321	2026-11-02 08:21:30.654321
3000010005	3000000021	completed	cv.pdf	\N	{"score": 0.5}	\N	\N	\N	\N	2026-11-02 08:22:30.654321	2026-11-02 08:22:30.654321
3000010006	3000000022	completed	cv.pdf	\N	{"email": "sara@example.test", "years": 10, "skills": [{"category": "Technical", "skill_names": ["Ruby", "Rust"]}], "complete_name": "Sara <Dev> & Co", "work_experiences": [{"company": "Acme", "end_date": null, "job_title": "Engineer", "is_current": true, "start_date": "2020-01", "responsibilities": ["Led", "Shipped"]}], "professional_summary": "مطورة برمجيات\\nLine \\"two\\""}	\N	\N	\N	\N	2026-11-02 08:23:30.654321	2026-11-02 08:23:30.654321
3000010007	3000000021	completed	cv.pdf	\N	\N	\N	\N	\N	\N	2026-11-02 08:24:30.654321	2026-11-02 08:24:30.654321
\.


--
-- Data for Name: educations; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.educations (id, resume_id, degree, institution, start_date, end_date, gpa, is_current, created_at, updated_at) FROM stdin;
3000003001	3000000101	BSc Computer Science	KSU	2014-09	2018-06	4.5/5	f	2026-11-01 10:00:15.123456	2026-11-01 10:00:15.123456
3000003002	3000000102	بكالوريوس	جامعة الملك سعود	2012	\N	\N	t	2026-11-01 10:01:15.123456	2026-11-01 10:01:15.123456
3000003003	3000000105	MSc	\N	2015	2019-06-31	  	f	2026-11-01 10:02:15.123456	2026-11-01 10:02:15.123456
3000003004	3000000108	Gone	\N	\N	\N	\N	\N	2026-11-01 10:03:15.123456	2026-11-01 10:03:15.123456
3000003005	3000000113	Replaced	Old U	2010	\N	\N	\N	2026-11-01 10:03:15.123456	2026-11-01 10:03:15.123456
3000008000004	3000008101	MBA, Strategy and Operations	King Saud University	2014	2016	\N	\N	2026-12-01 09:00:00	2026-12-01 09:00:00
3000008000005	3000008101	BSc Industrial Engineering	King Fahd University of Petroleum and Minerals	2009	2013	\N	\N	2026-12-01 09:00:00	2026-12-01 09:00:00
3000008000024	3000008102	Master of Science in Systems Engineering and Management, track 1	University of Example 1	2011-09	2013-06	\N	\N	2026-12-01 09:01:00	2026-12-01 09:01:00
3000008000025	3000008102	Master of Science in Systems Engineering and Management, track 2	University of Example 2	2012-09	2014-06	\N	\N	2026-12-01 09:01:00	2026-12-01 09:01:00
3000008000026	3000008102	Master of Science in Systems Engineering and Management, track 3	University of Example 3	2013-09	2015-06	\N	\N	2026-12-01 09:01:00	2026-12-01 09:01:00
3000008000053	3000008104	  BSc 	\N	\N	2015	\N	\N	2026-12-01 09:03:00	2026-12-01 09:03:00
3000008000068	3000008105	BSc	MIT	2010	2014	\N	\N	2026-12-01 09:04:00	2026-12-01 09:04:00
3000008000119	3000008112	MBA, Strategy and Operations	King Saud University	2014	2016	\N	\N	2026-12-01 09:11:00	2026-12-01 09:11:00
3000008000120	3000008112	BSc Industrial Engineering	King Fahd University of Petroleum and Minerals	2009	2013	\N	\N	2026-12-01 09:11:00	2026-12-01 09:11:00
\.


--
-- Data for Name: languages; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.languages (id, resume_id, language, proficiency, created_at, updated_at) FROM stdin;
3000005001	3000000101	Arabic	Native	2026-11-01 10:20:15.123456	2026-11-01 10:20:15.123456
3000005002	3000000101	English	Fluent	2026-11-01 10:21:15.123456	2026-11-01 10:21:15.123456
3000005003	3000000102	العربية	اللغة الأم	2026-11-01 10:22:15.123456	2026-11-01 10:22:15.123456
3000005004	3000000105	French		2026-11-01 10:23:15.123456	2026-11-01 10:23:15.123456
3000005005	3000000108	Gone	\N	2026-11-01 10:24:15.123456	2026-11-01 10:24:15.123456
3000005006	3000000113	Old	Basic	2026-11-01 10:24:15.123456	2026-11-01 10:24:15.123456
3000008000013	3000008101	Arabic	Native	2026-12-01 09:00:00	2026-12-01 09:00:00
3000008000014	3000008101	English	Fluent	2026-12-01 09:00:00	2026-12-01 09:00:00
3000008000015	3000008101	French	Intermediate	2026-12-01 09:00:00	2026-12-01 09:00:00
3000008000045	3000008102	Arabic	Native	2026-12-01 09:01:00	2026-12-01 09:01:00
3000008000046	3000008102	English	Full professional	2026-12-01 09:01:00	2026-12-01 09:01:00
3000008000047	3000008102	German	Elementary	2026-12-01 09:01:00	2026-12-01 09:01:00
3000008000048	3000008102	Spanish	Elementary	2026-12-01 09:01:00	2026-12-01 09:01:00
3000008000064	3000008104	\N	Fluent	2026-12-01 09:03:00	2026-12-01 09:03:00
3000008000065	3000008104	Ñandú	\N	2026-12-01 09:03:00	2026-12-01 09:03:00
3000008000066	3000008104	  	  	2026-12-01 09:03:00	2026-12-01 09:03:00
3000008000099	3000008105	Language 1	Level 1	2026-12-01 09:04:00	2026-12-01 09:04:00
3000008000100	3000008105	Language 2	Level 2	2026-12-01 09:04:00	2026-12-01 09:04:00
3000008000101	3000008105	Language 3	Level 3	2026-12-01 09:04:00	2026-12-01 09:04:00
3000008000102	3000008105	Language 4	Level 4	2026-12-01 09:04:00	2026-12-01 09:04:00
3000008000103	3000008105	Language 5	Level 5	2026-12-01 09:04:00	2026-12-01 09:04:00
3000008000104	3000008105	Language 6	Level 6	2026-12-01 09:04:00	2026-12-01 09:04:00
3000008000105	3000008105	Language 7	Level 7	2026-12-01 09:04:00	2026-12-01 09:04:00
3000008000106	3000008105	Language 8	Level 8	2026-12-01 09:04:00	2026-12-01 09:04:00
3000008000128	3000008112	Arabic	Native	2026-12-01 09:11:00	2026-12-01 09:11:00
3000008000129	3000008112	English	Fluent	2026-12-01 09:11:00	2026-12-01 09:11:00
3000008000130	3000008112	French	Intermediate	2026-12-01 09:11:00	2026-12-01 09:11:00
\.


--
-- Data for Name: linkedin_imports; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.linkedin_imports (id, user_id, status, original_filename, extracted_text, parsed_data, error_message, resume_id, job_id, created_at, updated_at) FROM stdin;
3000006001	3000000002	completed	\N	\N	{}	\N	3000000201	\N	2026-11-01 10:30:15.123456	2026-11-01 10:30:15.123456
3000006002	3000000001	completed	\N	\N	{}	\N	\N	\N	2026-11-01 10:31:15.123456	2026-11-01 10:31:15.123456
3000006003	3000000001	completed	\N	\N	{}	\N	\N	\N	2026-11-01 10:32:15.123456	2026-11-01 10:32:15.123456
3000006004	3000000001	failed	\N	\N	{}	\N	\N	\N	2026-11-01 10:33:15.123456	2026-11-01 10:33:15.123456
3000006005	3000000001	completed	\N	\N	{}	\N	3000000109	\N	2026-11-01 10:34:15.123456	2026-11-01 10:34:15.123456
3000011001	3000000021	completed	in.pdf	\N	{"email": "sara@example.test", "years": 10, "skills": [{"category": "Technical", "skill_names": ["Ruby", "Rust"]}], "complete_name": "Sara <Dev> & Co", "work_experiences": [{"company": "Acme", "end_date": null, "job_title": "Engineer", "is_current": true, "start_date": "2020-01", "responsibilities": ["Led", "Shipped"]}], "professional_summary": "مطورة برمجيات\\nLine \\"two\\""}	\N	\N	\N	2026-11-02 08:25:30.654321	2026-11-02 08:25:30.654321
3000011002	3000000021	processing	in.pdf	\N	{}	\N	\N	\N	2026-11-02 08:26:30.654321	2026-11-02 08:26:30.654321
3000011003	3000000021	failed	in.pdf	\N	{}	Failed	\N	\N	2026-11-02 08:27:30.654321	2026-11-02 08:27:30.654321
3000011004	3000000022	completed	in.pdf	\N	{"email": "sara@example.test", "years": 10, "skills": [{"category": "Technical", "skill_names": ["Ruby", "Rust"]}], "complete_name": "Sara <Dev> & Co", "work_experiences": [{"company": "Acme", "end_date": null, "job_title": "Engineer", "is_current": true, "start_date": "2020-01", "responsibilities": ["Led", "Shipped"]}], "professional_summary": "مطورة برمجيات\\nLine \\"two\\""}	\N	\N	\N	2026-11-02 08:28:30.654321	2026-11-02 08:28:30.654321
\.


--
-- Data for Name: otp_verifications; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.otp_verifications (id, email, otp_code, expires_at, verified, created_at, updated_at, failed_attempts) FROM stdin;
\.


--
-- Data for Name: skills; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.skills (id, resume_id, name, level, category, created_at, updated_at, skill_names) FROM stdin;
3000002001	3000000101	\N	\N	Technical	2026-11-01 09:50:15.123456	2026-11-01 09:50:15.123456	["Ruby","Rust","<SQL>"]
3000002002	3000000101	Leadership	expert	Soft	2026-11-01 09:51:15.123456	2026-11-01 09:51:15.123456	  
3000002003	3000000102	\N	\N	تقنية	2026-11-01 09:52:15.123456	2026-11-01 09:52:15.123456	["روبي","Rails"]
3000002004	3000000105	\N	\N	Tools	2026-11-01 09:53:15.123456	2026-11-01 09:53:15.123456	["Git","<Vim>"]
3000002005	3000000105	\N	\N	غير مصنف	2026-11-01 09:54:15.123456	2026-11-01 09:54:15.123456	["Excel"]
3000002006	3000000105	Legacy	\N	\N	2026-11-01 09:55:15.123456	2026-11-01 09:55:15.123456	[]
3000002007	3000000105	\N	\N	Tools	2026-11-01 09:56:15.123456	2026-11-01 09:56:15.123456	["Make"]
3000002008	3000000105	\N	\N	 	2026-11-01 09:57:15.123456	2026-11-01 09:57:15.123456	\N
3000002009	3000000108	\N	\N	Tools	2026-11-01 09:58:15.123456	2026-11-01 09:58:15.123456	["Git"]
3000002010	3000000112	\N	\N	Tools	2026-11-01 09:59:15.123456	2026-11-01 09:59:15.123456	["Git", "<Vim> & \\u00e9"]
3000002011	3000000112	\N	\N	Soft	2026-11-01 09:59:15.123456	2026-11-01 09:59:15.123456	["Teamwork"]
3000002012	3000000112	\N	\N	Empty	2026-11-01 09:59:15.123456	2026-11-01 09:59:15.123456	\N
3000002013	3000000112	\N	\N	Numbers	2026-11-01 09:59:15.123456	2026-11-01 09:59:15.123456	[1, "One"]
3000002014	3000000113	\N	\N	Replaced	2026-11-01 09:59:15.123456	2026-11-01 09:59:15.123456	["Old"]
3000008000006	3000008101	\N	\N	Leadership	2026-12-01 09:00:00	2026-12-01 09:00:00	["Team building","Stakeholder management","Change management","Coaching"]
3000008000007	3000008101	\N	\N	Operations	2026-12-01 09:00:00	2026-12-01 09:00:00	["Process improvement","Lean Six Sigma","Supply chain","Vendor management"]
3000008000008	3000008101	\N	\N	Product	2026-12-01 09:00:00	2026-12-01 09:00:00	["Roadmapping","OKRs","Agile delivery","Customer research"]
3000008000009	3000008101	\N	\N	Tools	2026-12-01 09:00:00	2026-12-01 09:00:00	["SQL","Power BI","Jira","Excel modelling","SAP"]
3000008000027	3000008102	\N	\N	Category 1	2026-12-01 09:01:00	2026-12-01 09:01:00	["Skill 1.0 with a longer name","Skill 1.1 with a longer name","Skill 1.2 with a longer name","Skill 1.3 with a longer name","Skill 1.4 with a longer name","Skill 1.5 with a longer name"]
3000008000028	3000008102	\N	\N	Category 2	2026-12-01 09:01:00	2026-12-01 09:01:00	["Skill 2.0 with a longer name","Skill 2.1 with a longer name","Skill 2.2 with a longer name","Skill 2.3 with a longer name","Skill 2.4 with a longer name","Skill 2.5 with a longer name"]
3000008000029	3000008102	\N	\N	Category 3	2026-12-01 09:01:00	2026-12-01 09:01:00	["Skill 3.0 with a longer name","Skill 3.1 with a longer name","Skill 3.2 with a longer name","Skill 3.3 with a longer name","Skill 3.4 with a longer name","Skill 3.5 with a longer name"]
3000008000030	3000008102	\N	\N	Category 4	2026-12-01 09:01:00	2026-12-01 09:01:00	["Skill 4.0 with a longer name","Skill 4.1 with a longer name","Skill 4.2 with a longer name","Skill 4.3 with a longer name","Skill 4.4 with a longer name","Skill 4.5 with a longer name"]
3000008000031	3000008102	\N	\N	Category 5	2026-12-01 09:01:00	2026-12-01 09:01:00	["Skill 5.0 with a longer name","Skill 5.1 with a longer name","Skill 5.2 with a longer name","Skill 5.3 with a longer name","Skill 5.4 with a longer name","Skill 5.5 with a longer name"]
3000008000032	3000008102	\N	\N	Category 6	2026-12-01 09:01:00	2026-12-01 09:01:00	["Skill 6.0 with a longer name","Skill 6.1 with a longer name","Skill 6.2 with a longer name","Skill 6.3 with a longer name","Skill 6.4 with a longer name","Skill 6.5 with a longer name"]
3000008000033	3000008102	\N	\N	Category 7	2026-12-01 09:01:00	2026-12-01 09:01:00	["Skill 7.0 with a longer name","Skill 7.1 with a longer name","Skill 7.2 with a longer name","Skill 7.3 with a longer name","Skill 7.4 with a longer name","Skill 7.5 with a longer name"]
3000008000034	3000008102	\N	\N	Category 8	2026-12-01 09:01:00	2026-12-01 09:01:00	["Skill 8.0 with a longer name","Skill 8.1 with a longer name","Skill 8.2 with a longer name","Skill 8.3 with a longer name","Skill 8.4 with a longer name","Skill 8.5 with a longer name"]
3000008000035	3000008102	\N	\N	Category 9	2026-12-01 09:01:00	2026-12-01 09:01:00	["Skill 9.0 with a longer name","Skill 9.1 with a longer name","Skill 9.2 with a longer name","Skill 9.3 with a longer name","Skill 9.4 with a longer name","Skill 9.5 with a longer name"]
3000008000036	3000008102	\N	\N	Category 10	2026-12-01 09:01:00	2026-12-01 09:01:00	["Skill 10.0 with a longer name","Skill 10.1 with a longer name","Skill 10.2 with a longer name","Skill 10.3 with a longer name","Skill 10.4 with a longer name","Skill 10.5 with a longer name"]
3000008000037	3000008102	\N	\N	Category 11	2026-12-01 09:01:00	2026-12-01 09:01:00	["Skill 11.0 with a longer name","Skill 11.1 with a longer name","Skill 11.2 with a longer name","Skill 11.3 with a longer name","Skill 11.4 with a longer name","Skill 11.5 with a longer name"]
3000008000038	3000008102	\N	\N	Category 12	2026-12-01 09:01:00	2026-12-01 09:01:00	["Skill 12.0 with a longer name","Skill 12.1 with a longer name","Skill 12.2 with a longer name","Skill 12.3 with a longer name","Skill 12.4 with a longer name","Skill 12.5 with a longer name"]
3000008000054	3000008104	\N	\N	\N	2026-12-01 09:03:00	2026-12-01 09:03:00	["Orphan skill"]
3000008000055	3000008104	Ruby	Expert	Legacy	2026-12-01 09:03:00	2026-12-01 09:03:00	\N
3000008000056	3000008104	\N	\N	  	2026-12-01 09:03:00	2026-12-01 09:03:00	[]
3000008000057	3000008104	\N	\N	Mixed	2026-12-01 09:03:00	2026-12-01 09:03:00	["A",null,"C"]
3000008000069	3000008105	\N	\N	Skill group 1	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 1"]
3000008000070	3000008105	\N	\N	Skill group 2	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 2"]
3000008000071	3000008105	\N	\N	Skill group 3	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 3"]
3000008000072	3000008105	\N	\N	Skill group 4	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 4"]
3000008000073	3000008105	\N	\N	Skill group 5	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 5"]
3000008000074	3000008105	\N	\N	Skill group 6	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 6"]
3000008000075	3000008105	\N	\N	Skill group 7	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 7"]
3000008000076	3000008105	\N	\N	Skill group 8	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 8"]
3000008000077	3000008105	\N	\N	Skill group 9	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 9"]
3000008000078	3000008105	\N	\N	Skill group 10	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 10"]
3000008000079	3000008105	\N	\N	Skill group 11	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 11"]
3000008000080	3000008105	\N	\N	Skill group 12	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 12"]
3000008000081	3000008105	\N	\N	Skill group 13	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 13"]
3000008000082	3000008105	\N	\N	Skill group 14	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 14"]
3000008000083	3000008105	\N	\N	Skill group 15	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 15"]
3000008000084	3000008105	\N	\N	Skill group 16	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 16"]
3000008000085	3000008105	\N	\N	Skill group 17	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 17"]
3000008000086	3000008105	\N	\N	Skill group 18	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 18"]
3000008000087	3000008105	\N	\N	Skill group 19	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 19"]
3000008000088	3000008105	\N	\N	Skill group 20	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 20"]
3000008000089	3000008105	\N	\N	Skill group 21	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 21"]
3000008000090	3000008105	\N	\N	Skill group 22	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 22"]
3000008000091	3000008105	\N	\N	Skill group 23	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 23"]
3000008000092	3000008105	\N	\N	Skill group 24	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 24"]
3000008000093	3000008105	\N	\N	Skill group 25	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 25"]
3000008000094	3000008105	\N	\N	Skill group 26	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 26"]
3000008000095	3000008105	\N	\N	Skill group 27	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 27"]
3000008000096	3000008105	\N	\N	Skill group 28	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 28"]
3000008000097	3000008105	\N	\N	Skill group 29	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 29"]
3000008000098	3000008105	\N	\N	Skill group 30	2026-12-01 09:04:00	2026-12-01 09:04:00	["Alpha","Beta","Gamma","Delta 30"]
3000008000115	3000008110	\N	\N	Numbers	2026-12-01 09:09:00	2026-12-01 09:09:00	[1.5,2]
3000008000121	3000008112	\N	\N	Leadership	2026-12-01 09:11:00	2026-12-01 09:11:00	["Team building","Stakeholder management","Change management","Coaching"]
3000008000122	3000008112	\N	\N	Operations	2026-12-01 09:11:00	2026-12-01 09:11:00	["Process improvement","Lean Six Sigma","Supply chain","Vendor management"]
3000008000123	3000008112	\N	\N	Product	2026-12-01 09:11:00	2026-12-01 09:11:00	["Roadmapping","OKRs","Agile delivery","Customer research"]
3000008000124	3000008112	\N	\N	Tools	2026-12-01 09:11:00	2026-12-01 09:11:00	["SQL","Power BI","Jira","Excel modelling","SAP"]
\.


--
-- Data for Name: user_identities; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.user_identities (id, user_id, provider, uid, email, created_at, updated_at) FROM stdin;
\.


--
-- Data for Name: work_experiences; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.work_experiences (id, resume_id, company, "position", start_date, end_date, arabic_description, english_description, ats_keywords, created_at, updated_at, job_title, responsibilities, is_current) FROM stdin;
3000001001	3000000101	Acme & Sons	Lead	2022-03	\N	\N	\N	[ "rails",  "<rust> & co", {"z": 1, "a": null, "z": [2, true]}, "\\u00e9\\/" ]	2026-11-01 09:40:15.123456	2026-11-01 09:41:15.123456	Lead <Engineer>	Led the team.\nShipped "v2".	t
3000001002	3000000101	Initech	\N	2019-01	2022-02	\N	Wrote software.	\N	2026-11-01 09:42:15.123456	2026-11-01 09:42:15.123456	Engineer	\N	f
3000001003	3000000102	شركة المثال	\N	2020-05	\N	تطوير الأنظمة وصيانتها في الشركة	\N	\N	2026-11-01 09:43:15.123456	2026-11-01 09:43:15.123456	مطورة	تطوير الأنظمة وصيانتها	\N
3000001004	3000000104	Floats Inc	\N	2021-01	\N	\N	\N	{"score": 0.5}	2026-11-01 09:44:15.123456	2026-11-01 09:44:15.123456	Engineer	\N	\N
3000001005	3000000201	Globex	\N	2018-06	2020-01	\N	\N	\N	2026-11-01 09:45:15.123456	2026-11-01 09:45:15.123456	Engineer	\N	\N
3000001006	3000000105	Odd Dates	Legacy <Pos>	2020-13	06/2021	  	Line one\nLine 'two'	\N	2026-11-01 09:46:15.123456	2026-11-01 09:46:15.123456		\N	f
3000001007	3000000105	\N	\N	 2018-02-28 	2019	\N	\N	\N	2026-11-01 09:47:15.123456	2026-11-01 09:47:15.123456	Analyst	  	\N
3000001008	3000000105	No Dates	\N	\N	2019-02-29	\N	\N	\N	2026-11-01 09:48:15.123456	2026-11-01 09:48:15.123456	Intern	\N	t
3000001009	3000000106	Parsed	\N	March 2020	\N	\N	\N	\N	2026-11-01 09:49:15.123456	2026-11-01 09:49:15.123456	Engineer	\N	\N
3000001010	3000000108	Gone	\N	2020-01	\N	\N	\N	\N	2026-11-01 09:49:15.123456	2026-11-01 09:49:15.123456	Engineer	\N	\N
3000001011	3000000112	Items Co	Lead dev	2021-01	2022-06	\N	\N	\N	2026-11-01 09:49:15.123456	2026-11-01 09:49:15.123456	Engineer	\N	\N
3000001012	3000000112	Old Co	\N	2019-01	\N	\N	\N	\N	2026-11-01 09:49:15.123456	2026-11-01 09:49:15.123456	Intern	\N	\N
3000001013	3000000112	Legacy Co	\N	2018-01	\N	\N	\N	\N	2026-11-01 09:49:15.123456	2026-11-01 09:49:15.123456	\N	\N	\N
3000001014	3000000113	Replaced Co	\N	2018-01	\N	\N	\N	\N	2026-11-01 09:49:15.123456	2026-11-01 09:49:15.123456	Engineer	\N	\N
3000008000001	3000008101	Crescent Consulting Group	\N	2013-07	2016-12	\N	\N	\N	2026-12-01 09:00:00	2026-12-01 09:00:00	Business Analyst	["Delivered process redesign projects for banking and retail clients in the GCC region.","Produced executive dashboards that became the standard reporting pack for 9 clients."]	f
3000008000002	3000008101	Bluepeak Logistics	\N	2017-01	2021-02	\N	\N	\N	2026-12-01 09:00:00	2026-12-01 09:00:00	Senior Operations Manager	["Managed last-mile delivery operations for 14 cities with a 1,200-driver network.","Built a demand forecasting model that lowered missed delivery windows by 27%.","Rolled out a warehouse management system across 6 sites with zero service downtime."]	f
3000008000003	3000008101	Northwind Digital Services	\N	2021-03	\N	\N	\N	\N	2026-12-01 09:00:00	2026-12-01 09:00:00	Director of Product Operations	["Lead a 40-person product operations organisation across three countries and five product lines.","Launched a self-service payments platform that reached 2.1M active customers in 18 months.","Introduced quarterly OKR planning, raising on-time roadmap delivery from 61% to 89%.","Reduced vendor and cloud spend by 18% through contract consolidation and usage reviews."]	t
3000008000016	3000008102	Company Number 1 for Industrial and Logistics Services	\N	2022-02	2023-02	\N	\N	\N	2026-12-01 09:01:00	2026-12-01 09:01:00	Programme Director 1	["1. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction.","2. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction.","3. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction.","4. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction."]	f
3000008000017	3000008102	Company Number 2 for Industrial and Logistics Services	\N	2020-03	2021-03	\N	\N	\N	2026-12-01 09:01:00	2026-12-01 09:01:00	Programme Director 2	["1. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction.","2. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction.","3. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction.","4. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction."]	f
3000008000018	3000008102	Company Number 3 for Industrial and Logistics Services	\N	2018-04	2019-04	\N	\N	\N	2026-12-01 09:01:00	2026-12-01 09:01:00	Programme Director 3	["1. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction.","2. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction.","3. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction.","4. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction."]	f
3000008000019	3000008102	Company Number 4 for Industrial and Logistics Services	\N	2016-05	2017-05	\N	\N	\N	2026-12-01 09:01:00	2026-12-01 09:01:00	Programme Director 4	["1. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction.","2. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction.","3. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction.","4. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction."]	f
3000008000020	3000008102	Company Number 5 for Industrial and Logistics Services	\N	2014-06	2015-06	\N	\N	\N	2026-12-01 09:01:00	2026-12-01 09:01:00	Programme Director 5	["1. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction.","2. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction.","3. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction.","4. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction."]	f
3000008000021	3000008102	Company Number 6 for Industrial and Logistics Services	\N	2012-07	2013-07	\N	\N	\N	2026-12-01 09:01:00	2026-12-01 09:01:00	Programme Director 6	["1. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction.","2. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction.","3. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction.","4. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction."]	f
3000008000022	3000008102	Company Number 7 for Industrial and Logistics Services	\N	2010-08	2011-08	\N	\N	\N	2026-12-01 09:01:00	2026-12-01 09:01:00	Programme Director 7	["1. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction.","2. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction.","3. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction.","4. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction."]	f
3000008000023	3000008102	Company Number 8 for Industrial and Logistics Services	\N	2008-09	2009-09	\N	\N	\N	2026-12-01 09:01:00	2026-12-01 09:01:00	Programme Director 8	["1. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction.","2. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction.","3. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction.","4. Owned the end-to-end delivery of a multi-country platform migration, coordinating engineering, finance, legal and customer support so that 1.4 million accounts moved without a single day of downtime or a lost transaction."]	f
3000008000049	3000008104	Ünïcødé GmbH	\N	2019-05	2021-08	\N	\N	\N	2026-12-01 09:03:00	2026-12-01 09:03:00	Senior Engineer — Platform	 First duty line\n\n  Second duty – with en dash \n	f
3000008000050	3000008104	Ac'me & Co.	\N	2016-01	2019-04	\N	\N	\N	2026-12-01 09:03:00	2026-12-01 09:03:00	Engineer	["  padded  ","",null,"• already bulleted","A duty that is long enough to wrap onto a second line in every one of the templates for sure."]	f
3000008000051	3000008104	Short	\N	2015-06	2015-09	\N	\N	\N	2026-12-01 09:03:00	2026-12-01 09:03:00	Intern	\N	f
3000008000052	3000008104	Narrow	\N	2014-01	2014-12	\N	\N	\N	2026-12-01 09:03:00	2026-12-01 09:03:00	Wrapper	["xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx","a-b-c-d a-b-c-d a-b-c-d a-b-c-d a-b-c-d a-b-c-d a-b-c-d a-b-c-d a-b-c-d a-b-c-d a-b-c-d a-b-c-d a-b-c-d a-b-c-d a-b-c-d a-b-c-d a-b-c-d a-b-c-d a-b-c-d a-b-c-d a-b-c-d a-b-c-d a-b-c-d a-b-c-d a-b-c-d a-b-c-d a-b-c-d a-b-c-d a-b-c-d a-b-c-d ","wwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwww tail","trailing spaces     ","--leading hyphens and dashes--"]	f
3000008000067	3000008105	Tiny Co	\N	2020-01	\N	\N	\N	\N	2026-12-01 09:04:00	2026-12-01 09:04:00	Engineer	["One duty."]	t
3000008000107	3000008107	A	\N	2021/3	2022/1	\N	\N	\N	2026-12-01 09:06:00	2026-12-01 09:06:00	Slash Month	["a"]	f
3000008000108	3000008107	B	\N	03/2019	2020	\N	\N	\N	2026-12-01 09:06:00	2026-12-01 09:06:00	Month Slash	["b"]	f
3000008000109	3000008107	C	\N	2015	2016	\N	\N	\N	2026-12-01 09:06:00	2026-12-01 09:06:00	Year Only	["c"]	f
3000008000110	3000008107	D	\N	2018-05-17	\N	\N	\N	\N	2026-12-01 09:06:00	2026-12-01 09:06:00	Current Two	["d"]	t
3000008000111	3000008107	E	\N	2022-11	\N	\N	\N	\N	2026-12-01 09:06:00	2026-12-01 09:06:00	Current One	["e"]	t
3000008000112	3000008107	F	\N	\N	\N	\N	\N	\N	2026-12-01 09:06:00	2026-12-01 09:06:00	Blank Start	["f"]	f
3000008000113	3000008107	G	\N	2020-13	\N	\N	\N	\N	2026-12-01 09:06:00	2026-12-01 09:06:00	Bad Month	["g"]	f
3000008000114	3000008109	Parsed	\N	March 2020	\N	\N	\N	\N	2026-12-01 09:08:00	2026-12-01 09:08:00	Engineer	["x"]	f
3000008000116	3000008112	Crescent Consulting Group	\N	2013-07	2016-12	\N	\N	\N	2026-12-01 09:11:00	2026-12-01 09:11:00	Business Analyst	["Delivered process redesign projects for banking and retail clients in the GCC region.","Produced executive dashboards that became the standard reporting pack for 9 clients."]	f
3000008000117	3000008112	Bluepeak Logistics	\N	2017-01	2021-02	\N	\N	\N	2026-12-01 09:11:00	2026-12-01 09:11:00	Senior Operations Manager	["Managed last-mile delivery operations for 14 cities with a 1,200-driver network.","Built a demand forecasting model that lowered missed delivery windows by 27%.","Rolled out a warehouse management system across 6 sites with zero service downtime."]	f
3000008000118	3000008112	Northwind Digital Services	\N	2021-03	\N	\N	\N	\N	2026-12-01 09:11:00	2026-12-01 09:11:00	Director of Product Operations	["Lead a 40-person product operations organisation across three countries and five product lines.","Launched a self-service payments platform that reached 2.1M active customers in 18 months.","Introduced quarterly OKR planning, raising on-time roadmap delivery from 61% to 89%.","Reduced vendor and cloud spend by 18% through contract consolidation and usage reviews."]	t
\.


--
-- Name: ai_translations_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.ai_translations_id_seq', 3000007500, false);


--
-- Name: apply_ai_usages_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.apply_ai_usages_id_seq', 1, false);


--
-- Name: apply_applications_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.apply_applications_id_seq', 1, false);


--
-- Name: apply_disclosures_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.apply_disclosures_id_seq', 1, false);


--
-- Name: apply_documents_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.apply_documents_id_seq', 1, false);


--
-- Name: apply_employers_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.apply_employers_id_seq', 1, false);


--
-- Name: apply_matches_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.apply_matches_id_seq', 1, false);


--
-- Name: apply_postings_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.apply_postings_id_seq', 1, false);


--
-- Name: apply_preferences_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.apply_preferences_id_seq', 2, true);


--
-- Name: apply_profiles_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.apply_profiles_id_seq', 1, true);


--
-- Name: certifications_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.certifications_id_seq', 3000004500, false);


--
-- Name: coach_chats_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.coach_chats_id_seq', 1, false);


--
-- Name: coach_messages_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.coach_messages_id_seq', 1, false);


--
-- Name: coupon_redemptions_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.coupon_redemptions_id_seq', 1, false);


--
-- Name: coupons_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.coupons_id_seq', 1, false);


--
-- Name: credit_ledger_entries_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.credit_ledger_entries_id_seq', 1, false);


--
-- Name: credit_purchases_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.credit_purchases_id_seq', 3000010500, false);


--
-- Name: cv_analyses_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.cv_analyses_id_seq', 4, true);


--
-- Name: cv_generations_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.cv_generations_id_seq', 1, false);


--
-- Name: cv_imports_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.cv_imports_id_seq', 1, false);


--
-- Name: educations_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.educations_id_seq', 3000003500, false);


--
-- Name: languages_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.languages_id_seq', 3000005500, false);


--
-- Name: linkedin_imports_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.linkedin_imports_id_seq', 3000006500, false);


--
-- Name: otp_verifications_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.otp_verifications_id_seq', 1, false);


--
-- Name: resumes_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.resumes_id_seq', 3000000500, false);


--
-- Name: skills_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.skills_id_seq', 3000002500, false);


--
-- Name: user_identities_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.user_identities_id_seq', 1, false);


--
-- Name: users_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.users_id_seq', 1, false);


--
-- Name: work_experiences_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.work_experiences_id_seq', 3000001500, false);


--
-- PostgreSQL database dump complete
--


