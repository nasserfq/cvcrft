//! The AI tools pack's polling endpoints, read-only, for a signed-in user (packs/ai_tools):
//! - CvAnalysesController#status (`GET /cv-analysis/:id/status`), which SeeraProgress polls;
//! - Api::TranslationsController#translation_status (`GET /api/translation_status/:job_id`),
//!   which the résumé builder polls (`pollTranslation`);
//! - CvGenerationsController#status, #count and #stats as JSON (`GET /cv_generations/:id/status`,
//!   `/cv_generations/count`, `/cv_generations/stats`); with no Rails behind the front door also
//!   #show as JSON (`CvGeneration#as_json`), #index with `recent_with_pdf=true` (the newest
//!   completed AI CV with a PDF, else its 404; `ensure_user_has_resume` first) and #index as JSON
//!   (`/cv_generations.json`, by a plain `resume_id` or none).
//!
//! Who Rust serves is who the résumé sections serve (`Visit::read_signed_in_json`). Each action's
//! `respond_to` decides which formats get JSON: `status` of an analysis for JSON and `*/*`
//! (HTML redirects), `translation_status` for any (it renders JSON without `respond_to`),
//! a generation's `status` and `stats` for JSON only (their HTML comes first, so `*/*` is the
//! page), `count` for JSON and `*/*` (anything else is a 406, which Rust answers for an HTML `Accept`
//! only with no Rails behind it). An analysis' `status` in HTML redirects to it; one that is not
//! the user's redirects to the upload page with the alert, a generation that is not the user's is
//! PublicExceptions' JSON 404. Anything else goes to Rails, as do a JSON value the answer prints
//! that Ruby might read otherwise (`json_api::plain`), and two translations with the same job id
//! and creation time (Postgres may order them either way).
//!
//! `translation_status` prints the user's remaining free translations (`UserUsageLimits`): Rust
//! counts them as Rails does, the bonuses of the coupons the user redeemed (config/coupons.yml,
//! CouponRedemptionStore's Redis sets) added and `nil` for an unlimited coupon
//! (`units::account::usage`). Only when Rust cannot read the coupons file as Psych does is a user
//! who redeemed any coupon left to Rails. A Redis error leaves the request to Rails too.
//!
//! The POSTs that start AI work stay in Rails (rust/README.md, Imports and AI tools), and so do
//! the background jobs that call the AI provider.

use std::path::Path;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde_json::{Map, Value as Json};
use tokio::sync::Mutex;
use yaml_rust2::{Yaml, YamlLoader};

use super::html::{Format, Site, Visit};
use super::json_api::{self, object};
use crate::original::{self, Original};
use crate::rails_session::{self, PgUsers};
use crate::units::account::usage::Usage;
use crate::units::buy::coupon::Registry;

/// Kill switch: `RUST_ANYTHING_UNIT_AI_TOOLS=original` leaves these endpoints to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_AI_TOOLS";

/// The routes; the handler picks the actions it answers and sends the rest to Rails.
pub const PATHS: [&str; 4] = [
    "/cv-analysis/{id}/{action}",
    "/api/translation_status/{id}",
    "/cv_generations/{id}",
    "/cv_generations/{id}/{action}",
];

/// `UserUsageLimits::BASE_SUMMARY_TRANSLATIONS`, `BASE_JOBS_TRANSLATIONS`.
const BASE_SUMMARY_TRANSLATIONS: i64 = 5;
const BASE_JOBS_TRANSLATIONS: i64 = 5;
/// `CvGenerationsController::MAX_CV_GENERATIONS`.
const MAX_CV_GENERATIONS: i64 = 150;
/// `CvGeneration::CLIENT_METADATA_KEYS`, in order (`Hash#slice` keeps the order asked for).
const CLIENT_METADATA_KEYS: [&str; 7] = [
    "pdf_generated",
    "pdf_size",
    "pdf_filename",
    "pdf_path",
    "pdf_error",
    "complete_name",
    "email",
];

#[derive(Clone, Debug, PartialEq, Eq)]
enum Endpoint {
    AnalysisStatus(i64),
    TranslationStatus(String),
    GenerationStatus(i64),
    GenerationCount,
    GenerationStats,
    /// `show` as JSON (no Rails behind the front door only).
    GenerationShow(i64),
    /// `index` with `recent_with_pdf=true` (no Rails behind the front door only).
    GenerationRecent,
    /// `index` as JSON, filtered by a `resume_id` (no Rails behind the front door only).
    GenerationIndex(Option<i64>),
}

impl Endpoint {
    /// Whether the action renders JSON for this format.
    fn renders_json(&self, format: Format) -> bool {
        match self {
            // `format.html` redirects to the analysis (`html_status`).
            Endpoint::TranslationStatus(_) | Endpoint::AnalysisStatus(_) => true,
            Endpoint::GenerationCount => {
                matches!(format, Format::Json | Format::Any)
            }
            Endpoint::GenerationStatus(_)
            | Endpoint::GenerationStats
            | Endpoint::GenerationShow(_)
            | Endpoint::GenerationIndex(_) => format == Format::Json,
            // `render json:` with no `respond_to` (only `ensure_user_has_resume` has one).
            Endpoint::GenerationRecent => true,
        }
    }
}

/// The endpoint and whether the path named `.json`. `None` for any other path.
fn route(path: &str) -> Option<(Endpoint, bool)> {
    if let Some(rest) = path.strip_prefix("/cv-analysis/") {
        let (id, action) = rest.split_once('/')?;
        let id = json_api::plain_id(id)?;
        return Some((
            Endpoint::AnalysisStatus(id),
            json_api::action(action, "status")?,
        ));
    }
    if let Some(rest) = path.strip_prefix("/api/translation_status/") {
        let (id, json) = match rest.strip_suffix(".json") {
            Some(id) => (id, true),
            None => (rest, false),
        };
        // Rails reads the id percent-decoded and up to a `.`: printable ASCII ids here.
        let id = percent_decoded(id)?;
        let plain = !id.is_empty()
            && id.len() <= 64
            && id
                .bytes()
                .all(|b| b.is_ascii_graphic() && b != b'.' && b != b'/');
        return plain.then_some((Endpoint::TranslationStatus(id), json));
    }
    let rest = path.strip_prefix("/cv_generations/")?;
    match rest.split_once('/') {
        None => match rest {
            "count.json" => Some((Endpoint::GenerationCount, true)),
            "count" => Some((Endpoint::GenerationCount, false)),
            "stats.json" => Some((Endpoint::GenerationStats, true)),
            "stats" => Some((Endpoint::GenerationStats, false)),
            _ if super::not_found::no_original() => {
                json_api::record_id(rest).map(|(id, json)| (Endpoint::GenerationShow(id), json))
            }
            _ => None,
        },
        Some((id, action)) => {
            let id = json_api::plain_id(id)?;
            Some((
                Endpoint::GenerationStatus(id),
                json_api::action(action, "status")?,
            ))
        }
    }
}

/// `/cv_generations(.json)`, for `index` with `recent_with_pdf=true`, with no Rails behind the
/// front door: whether the path named `.json`.
fn recent_path(path: &str) -> Option<bool> {
    if !super::not_found::no_original() {
        return None;
    }
    match path {
        "/cv_generations" => Some(false),
        "/cv_generations.json" => Some(true),
        _ => None,
    }
}

/// `index`'s query when it is not `recent_with_pdf`: none, or only `resume_id` (blank, which
/// `present?` skips, or plain digits), with the request without it. `None` for any other query.
fn index_query(req: &Request) -> Option<(Option<i64>, Option<Request>)> {
    if req.uri().query().is_none_or(str::is_empty) {
        return Some((None, None));
    }
    let (value, rest) = super::html::take_query_key(req, "resume_id")?;
    if rest.uri().query().is_some() {
        return None;
    }
    let value = value.unwrap_or_default();
    let resume_id = if super::app_page::blank(&value) {
        None
    } else {
        Some(json_api::plain_id(&value)?)
    };
    Some((resume_id, Some(rest)))
}

/// The path segment percent-decoded as the router decodes it; `None` for a broken escape.
fn percent_decoded(segment: &str) -> Option<String> {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' {
            let hex = std::str::from_utf8(bytes.get(at + 1..at + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            at += 3;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The coupons of config/coupons.yml and their redemptions in Redis (CouponRedemptionStore).
pub struct Coupons {
    /// `ConfigCoupon#code` of each: the key, stripped and upper-cased.
    codes: Vec<String>,
    client: redis::Client,
    connection: Mutex<Option<redis::aio::MultiplexedConnection>>,
}

impl Coupons {
    /// config/coupons.yml (none when the file is missing, as CouponRegistry reads it) and
    /// `REDIS_URL` (Rails' default when unset).
    pub fn load(root: &Path, redis_url: Option<String>) -> Result<Self, String> {
        let path = root.join("config/coupons.yml");
        let codes = match std::fs::read_to_string(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(format!("{}: {e}", path.display())),
            Ok(text) => coupon_codes(&text).map_err(|e| format!("{}: {e}", path.display()))?,
        };
        let url = redis_url.unwrap_or_else(|| "redis://localhost:6379/1".into());
        let client = redis::Client::open(url).map_err(|e| format!("REDIS_URL: {e}"))?;
        Ok(Self {
            codes,
            client,
            connection: Mutex::new(None),
        })
    }

    /// Whether the user redeemed any coupon (`redeemed_codes_for(user_id).any?`).
    pub async fn any_redeemed(&self, user_id: i64) -> Result<bool, String> {
        if self.codes.is_empty() {
            return Ok(false);
        }
        let mut connection = {
            let mut slot = self.connection.lock().await;
            match slot.as_ref() {
                Some(connection) => connection.clone(),
                None => {
                    let connection = self
                        .client
                        .get_multiplexed_async_connection()
                        .await
                        .map_err(|e| e.to_string())?;
                    *slot = Some(connection.clone());
                    connection
                }
            }
        };
        let mut pipe = redis::pipe();
        for code in &self.codes {
            pipe.cmd("SISMEMBER")
                .arg(format!("coupon:redemptions:{code}"))
                .arg(user_id.to_string());
        }
        match pipe.query_async::<Vec<bool>>(&mut connection).await {
            Ok(members) => Ok(members.into_iter().any(|member| member)),
            Err(e) => {
                *self.connection.lock().await = None;
                Err(e.to_string())
            }
        }
    }
}

/// The codes of a coupons.yml: the keys under `coupons`, as `ConfigCoupon` normalizes them.
fn coupon_codes(text: &str) -> Result<Vec<String>, String> {
    let docs = YamlLoader::load_from_str(text).map_err(|e| e.to_string())?;
    let coupons = match docs.first() {
        None | Some(Yaml::Null) => return Ok(Vec::new()),
        Some(Yaml::Hash(top)) => top.get(&Yaml::String("coupons".into())),
        Some(_) => return Err("not a mapping".into()),
    };
    match coupons {
        None | Some(Yaml::Null) => Ok(Vec::new()),
        Some(Yaml::Hash(coupons)) => coupons
            .keys()
            .map(|key| match key {
                Yaml::String(code) if code.is_ascii() => Ok(code.trim().to_ascii_uppercase()),
                other => Err(format!("a coupon key Rust does not read: {other:?}")),
            })
            .collect(),
        Some(_) => Err("coupons is not a mapping".into()),
    }
}

pub struct AiTools {
    site: Arc<Site>,
    db: PgUsers,
    /// `CouponRegistry` and `CouponRedemptionStore`'s Redis, for `UserUsageLimits` with the
    /// coupons' bonuses; `Err` when Rust cannot read the file as Psych does (then a user with a
    /// redeemed coupon, `coupons`, goes to Rails).
    registry: Result<Registry, String>,
    coupon_redis: crate::effects::sidekiq::Redis,
    coupons: Coupons,
}

impl AiTools {
    pub fn load(root: &Path, site: Arc<Site>, db: PgUsers) -> Result<Self, String> {
        let env = |name: &str| std::env::var(name).ok();
        Ok(Self {
            site,
            db,
            registry: Registry::load(root, env("COUPONS_FILE").as_deref()),
            coupon_redis: crate::effects::sidekiq::Redis::from_env_or(
                env,
                "redis://localhost:6379/1",
            )?,
            coupons: Coupons::load(root, std::env::var("REDIS_URL").ok())?,
        })
    }

    async fn answer(
        &self,
        read: (Visit, rails_session::WardenUser),
        endpoint: Endpoint,
        base_url: Option<String>,
    ) -> Option<Response> {
        let (mut visit, user) = read;
        // `count`'s `respond_to` has JSON alone: an HTML `Accept` raises `UnknownFormat` after
        // `authenticate_user!`, Rails' 406 with no page (no public/406.html). Rust answers it only
        // with no Rails behind the front door.
        let not_acceptable = endpoint == Endpoint::GenerationCount
            && visit.format == Format::Html
            && super::not_found::no_original();
        if !endpoint.renders_json(visit.format) && !not_acceptable {
            return None;
        }
        let user = self
            .db
            .session_user(&user)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding the user: {why}"))
            .ok()??;
        visit.sign_in_as(user.id, &user.locale).await?;
        if not_acceptable {
            // ShowExceptions: no session or locale cookie, no controller headers.
            return Some(super::not_found::exception(
                StatusCode::NOT_ACCEPTABLE,
                super::not_found::ExceptionFormat::Html,
                visit.head(),
                Some(visit.request_id()),
                visit.started(),
            ));
        }
        let answer = match &endpoint {
            Endpoint::AnalysisStatus(id) => {
                let answer = self.analysis_status(user.id, *id).await;
                match answer {
                    // `set_cv_analysis`' rescue, whatever the format.
                    Ok(None) => {
                        let alert = self
                            .site
                            .views
                            .text(visit.locale, "ux_i18n.cv_analyses.not_found")
                            .ok()?;
                        visit.set_flash("alert", alert);
                        return visit.redirect(&self.site, &format!("{}/cv-analysis", base_url?));
                    }
                    Ok(Some(_)) if visit.format == Format::Html => {
                        return visit
                            .redirect(&self.site, &format!("{}/cv-analysis/{id}", base_url?));
                    }
                    answer => answer,
                }
            }
            Endpoint::TranslationStatus(job_id) => {
                self.translation_status(user.id, &user.email, job_id).await
            }
            Endpoint::GenerationStatus(id) | Endpoint::GenerationShow(id) => {
                match match &endpoint {
                    Endpoint::GenerationShow(_) => self.generation_show(user.id, *id).await,
                    _ => self.generation_status(user.id, *id).await,
                } {
                    // `current_user.cv_generations.find`'s `RecordNotFound`: PublicExceptions' JSON.
                    Ok(None) => {
                        return Some(super::not_found::exception(
                            StatusCode::NOT_FOUND,
                            super::not_found::ExceptionFormat::Json,
                            visit.head(),
                            Some(visit.request_id()),
                            visit.started(),
                        ));
                    }
                    answer => answer,
                }
            }
            Endpoint::GenerationCount => self.generation_count(user.id).await,
            Endpoint::GenerationStats => self.generation_stats(user.id, visit.locale).await,
            Endpoint::GenerationRecent => {
                let has_resume = self
                    .has_resume(user.id)
                    .await
                    .map_err(|why| eprintln!("front door: {SWITCH}: {endpoint:?}: {why}"))
                    .ok()?;
                if !has_resume && visit.format != Format::Json {
                    // `ensure_user_has_resume`'s `format.html` (first for `*/*`).
                    let alert = self
                        .site
                        .views
                        .text(visit.locale, "resume.need_resume_for_job")
                        .ok()?;
                    visit.set_flash("alert", alert);
                    return visit.redirect(&self.site, &format!("{}/resumes/new", base_url?));
                }
                if has_resume {
                    self.generation_recent(user.id).await
                } else {
                    self.need_resume(visit.locale)
                }
            }
            Endpoint::GenerationIndex(resume_id) => {
                // `ensure_user_has_resume` first: its `format.json` (the 422).
                let has_resume = self
                    .has_resume(user.id)
                    .await
                    .map_err(|why| eprintln!("front door: {SWITCH}: {endpoint:?}: {why}"))
                    .ok()?;
                if has_resume {
                    self.generation_index(user.id, *resume_id).await
                } else {
                    self.need_resume(visit.locale)
                }
            }
        };
        let (status, body) = answer
            .map_err(|why| eprintln!("front door: {SWITCH}: {endpoint:?}: {why}"))
            .ok()??;
        let body = rails_session::as_json_encode(&body);
        if status == StatusCode::OK {
            visit.respond_json(&self.site, body)
        } else {
            visit.respond_json_status(&self.site, body, status)
        }
    }

    async fn row(
        &self,
        sql: &'static str,
        user_id: i64,
        id: i64,
    ) -> Result<Option<Map<String, Json>>, String> {
        let row = sqlx::query_scalar::<_, String>(sql)
            .bind(user_id)
            .bind(id)
            .fetch_optional(self.db.pool())
            .await
            .map_err(|e| e.to_string())?;
        row.as_deref().map(object).transpose()
    }

    /// CvAnalysesController#status for the user's analysis; another's or none redirects (Rails).
    async fn analysis_status(&self, user_id: i64, id: i64) -> Answer {
        let Some(row) = self
            .row(
                "SELECT row_to_json(t)::text FROM (SELECT id, status, progress, error_message \
                 FROM cv_analyses WHERE user_id = $1 AND id = $2 LIMIT 1) t",
                user_id,
                id,
            )
            .await?
        else {
            return Ok(None);
        };
        let status = json_api::text_or_null(&row, "status")?;
        let completed = status.as_str() == Some("completed");
        let mut out = Map::new();
        out.insert("id".into(), json_api::integer_or_null(&row, "id")?);
        out.insert("status".into(), status.clone());
        out.insert(
            "progress".into(),
            json_api::integer_or_null(&row, "progress")?,
        );
        out.insert("completed".into(), Json::Bool(completed));
        out.insert(
            "failed".into(),
            Json::Bool(status.as_str() == Some("failed")),
        );
        out.insert(
            "error_message".into(),
            json_api::text_or_null(&row, "error_message")?,
        );
        out.insert(
            "redirect_url".into(),
            if completed {
                Json::String(format!("/cv-analysis/{id}"))
            } else {
                Json::Null
            },
        );
        Ok(Some((StatusCode::OK, Json::Object(out))))
    }

    /// Api::TranslationsController#translation_status.
    async fn translation_status(&self, user_id: i64, email: &str, job_id: &str) -> Answer {
        let rows = sqlx::query_scalar::<_, String>(
            "SELECT row_to_json(t)::text FROM (SELECT id, status, arabic_text, english_text, \
             translation_quality, tokens_used, created_at, updated_at, metadata \
             FROM ai_translations WHERE user_id = $1 AND (metadata @> $2::jsonb) \
             ORDER BY created_at DESC LIMIT 2) t",
        )
        .bind(user_id)
        .bind(serde_json::json!({ "job_id": job_id }).to_string())
        .fetch_all(self.db.pool())
        .await
        .map_err(|e| e.to_string())?;
        let rows = rows
            .iter()
            .map(|row| object(row))
            .collect::<Result<Vec<_>, _>>()?;
        let Some(row) = rows.first() else {
            let mut out = Map::new();
            out.insert("job_id".into(), Json::String(job_id.into()));
            out.insert("status".into(), Json::String("not_found".into()));
            out.insert("error".into(), Json::String("Translation not found".into()));
            return Ok(Some((StatusCode::NOT_FOUND, Json::Object(out))));
        };
        if rows
            .get(1)
            .is_some_and(|next| next.get("created_at") == row.get("created_at"))
        {
            return Err("two translations with the same job id and created_at".into());
        }
        let (remaining_summary, remaining_jobs) = match &self.registry {
            Ok(registry) => {
                let usage =
                    Usage::load(self.db.pool(), registry, &self.coupon_redis, user_id, email)
                        .await?
                        .ok_or("the user is gone")?;
                (usage.remaining_summary(), usage.remaining_jobs())
            }
            Err(_) => {
                if self.coupons.any_redeemed(user_id).await? {
                    return Ok(None);
                }
                let (summary, jobs) = self.remaining_translations(user_id).await?;
                (Some(summary), Some(jobs))
            }
        };
        translation_json(job_id, row, remaining_summary, remaining_jobs)
            .map(|body| Some((StatusCode::OK, body)))
    }

    /// `remaining_summary_translations` and `remaining_jobs_translations` for a user with no
    /// coupon: the base allowance less the counter or the legacy count of completed rows,
    /// whichever is higher, never below 0.
    async fn remaining_translations(&self, user_id: i64) -> Result<(i64, i64), String> {
        let (summary_count, jobs_count, summary_rows, jobs_rows): (i32, i32, i64, i64) =
            sqlx::query_as(
                "SELECT u.summary_translations_count, u.jobs_translations_count, \
                 (SELECT COUNT(*) FROM ai_translations WHERE user_id = u.id \
                  AND (metadata->>'professional_summary' = 'true') AND status = 'completed'), \
                 (SELECT COUNT(*) FROM ai_translations WHERE user_id = u.id \
                  AND (metadata->>'job_descriptions' = 'true') AND status = 'completed') \
                 FROM users u WHERE u.id = $1",
            )
            .bind(user_id)
            .fetch_one(self.db.pool())
            .await
            .map_err(|e| e.to_string())?;
        let remaining =
            |base: i64, counter: i32, rows: i64| (base - i64::from(counter).max(rows)).max(0);
        Ok((
            remaining(BASE_SUMMARY_TRANSLATIONS, summary_count, summary_rows),
            remaining(BASE_JOBS_TRANSLATIONS, jobs_count, jobs_rows),
        ))
    }

    /// CvGenerationsController#status as JSON (`get_cv_generation_status`). Another's or none is
    /// PublicExceptions' JSON 404 (Rails).
    async fn generation_status(&self, user_id: i64, id: i64) -> Answer {
        let Some(row) = self
            .row(
                "SELECT row_to_json(t)::text FROM (SELECT id, status, job_description, \
                 generated_content, tokens_used, created_at, updated_at, metadata \
                 FROM cv_generations WHERE user_id = $1 AND id = $2 LIMIT 1) t",
                user_id,
                id,
            )
            .await?
        else {
            return Ok(None);
        };
        let mut out = Map::new();
        out.insert("id".into(), json_api::integer_or_null(&row, "id")?);
        out.insert("status".into(), json_api::text_or_null(&row, "status")?);
        for name in ["job_description", "generated_content"] {
            out.insert(name.into(), json_api::text_or_null(&row, name)?);
        }
        out.insert(
            "tokens_used".into(),
            json_api::integer_or_null(&row, "tokens_used")?,
        );
        for name in ["created_at", "updated_at"] {
            out.insert(name.into(), json_api::timestamp(&row, name)?);
        }
        out.insert(
            "metadata".into(),
            client_metadata(json_api::field(&row, "metadata")?)?,
        );
        Ok(Some((StatusCode::OK, Json::Object(out))))
    }

    /// CvGenerationsController#count.
    async fn generation_count(&self, user_id: i64) -> Answer {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM cv_generations WHERE user_id = $1 \
             AND (cv_generations.ai_model IS DISTINCT FROM 'cv_builder') AND status = 'completed'",
        )
        .bind(user_id)
        .fetch_one(self.db.pool())
        .await
        .map_err(|e| e.to_string())?;
        Ok(Some((
            StatusCode::OK,
            serde_json::json!({ "count": count, "limit": MAX_CV_GENERATIONS }),
        )))
    }

    /// `ensure_user_has_resume`'s test: `current_user.resumes.not_drafts.exists?`.
    async fn has_resume(&self, user_id: i64) -> Result<bool, String> {
        let has_resume: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM resumes WHERE user_id = $1 AND is_draft = FALSE LIMIT 1",
        )
        .bind(user_id)
        .fetch_optional(self.db.pool())
        .await
        .map_err(|e| e.to_string())?;
        Ok(has_resume.is_some())
    }

    /// `ensure_user_has_resume`'s `format.json`.
    fn need_resume(&self, locale: &str) -> Answer {
        let error = self
            .site
            .views
            .text(locale, "ux_i18n2.cv_generations.need_resume_first")?;
        let mut out = Map::new();
        out.insert("error".into(), Json::String(error));
        out.insert("redirect_url".into(), Json::String("/resumes/new".into()));
        Ok(Some((StatusCode::UNPROCESSABLE_ENTITY, Json::Object(out))))
    }

    /// CvGenerationsController#show as JSON: `render json: @cv_generation` (`CvGeneration#as_json`).
    async fn generation_show(&self, user_id: i64, id: i64) -> Answer {
        let row = self
            .row(
                "SELECT row_to_json(t)::text FROM (SELECT id, user_id, resume_id, job_description, \
                 generated_content, ai_model, status, tokens_used, metadata, created_at, \
                 updated_at, is_draft, draft_data \
                 FROM cv_generations WHERE user_id = $1 AND id = $2 LIMIT 1) t",
                user_id,
                id,
            )
            .await?;
        row.map(|row| generation_json(&row).map(|json| (StatusCode::OK, json)))
            .transpose()
    }

    /// `index` with `recent_with_pdf=true`: the user's newest completed AI CV with a PDF, or the
    /// 404. Two with the same `created_at` (Postgres may return either) go to Rails.
    async fn generation_recent(&self, user_id: i64) -> Answer {
        let rows = sqlx::query_scalar::<_, String>(
            "SELECT row_to_json(t)::text FROM (SELECT id, user_id, resume_id, job_description, \
             generated_content, ai_model, status, tokens_used, metadata, created_at, updated_at, \
             is_draft, draft_data FROM cv_generations WHERE user_id = $1 \
             AND (cv_generations.ai_model IS DISTINCT FROM 'cv_builder') \
             AND status = 'completed' AND (metadata->>'pdf_generated' = 'true') \
             ORDER BY created_at DESC LIMIT 2) t",
        )
        .bind(user_id)
        .fetch_all(self.db.pool())
        .await
        .map_err(|e| e.to_string())?;
        let rows = rows
            .iter()
            .map(|row| object(row))
            .collect::<Result<Vec<_>, _>>()?;
        let Some(row) = rows.first() else {
            return Ok(Some((
                StatusCode::NOT_FOUND,
                serde_json::json!({ "error": "No completed CV with PDF found" }),
            )));
        };
        if rows
            .get(1)
            .is_some_and(|next| next.get("created_at") == row.get("created_at"))
        {
            return Err("two CVs with the same created_at".into());
        }
        Ok(Some((StatusCode::OK, generation_json(row)?)))
    }

    /// `index` as JSON: `render json: @cv_generations`, the user's AI generations newest first
    /// (`ai_generated.recent.without_pdf_data`, `metadata` selected last and without `pdf_data`),
    /// `.where(resume_id:)` when one is given. Generations made at the same instant come in the
    /// order Postgres returns them for the same query.
    async fn generation_index(&self, user_id: i64, resume_id: Option<i64>) -> Answer {
        let rows = sqlx::query_scalar::<_, String>(
            "SELECT row_to_json(t)::text FROM (SELECT id, user_id, resume_id, job_description, \
             generated_content, ai_model, status, tokens_used, created_at, updated_at, is_draft, \
             draft_data, (cv_generations.metadata::jsonb - 'pdf_data')::json AS metadata \
             FROM cv_generations WHERE user_id = $1 \
             AND (cv_generations.ai_model IS DISTINCT FROM 'cv_builder') \
             AND ($2::bigint IS NULL OR resume_id = $2) \
             ORDER BY created_at DESC) t",
        )
        .bind(user_id)
        .bind(resume_id)
        .fetch_all(self.db.pool())
        .await
        .map_err(|e| e.to_string())?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            let Json::Object(mut json) = generation_json(&object(row)?)? else {
                return Err("a generation that is not an object".into());
            };
            // The select puts `metadata` after the other columns.
            if let Some(metadata) = json.shift_remove("metadata") {
                json.insert("metadata".into(), metadata);
            }
            out.push(Json::Object(json));
        }
        Ok(Some((StatusCode::OK, Json::Array(out))))
    }

    /// CvGenerationsController#stats as JSON, after `ensure_user_has_resume`.
    async fn generation_stats(&self, user_id: i64, locale: &str) -> Answer {
        if !self.has_resume(user_id).await? {
            return self.need_resume(locale);
        }
        let (total, completed, failed, processing, cancelled, tokens): (
            i64,
            i64,
            i64,
            i64,
            i64,
            Option<i64>,
        ) = sqlx::query_as(
            "SELECT COUNT(*), \
             COUNT(*) FILTER (WHERE status = 'completed'), \
             COUNT(*) FILTER (WHERE status = 'failed'), \
             COUNT(*) FILTER (WHERE status = 'processing'), \
             COUNT(*) FILTER (WHERE status = 'cancelled'), \
             SUM(tokens_used)::bigint \
             FROM cv_generations WHERE user_id = $1 \
             AND (cv_generations.ai_model IS DISTINCT FROM 'cv_builder')",
        )
        .bind(user_id)
        .fetch_one(self.db.pool())
        .await
        .map_err(|e| e.to_string())?;
        let mut out = Map::new();
        out.insert("total_generations".into(), total.into());
        out.insert("completed".into(), completed.into());
        out.insert("failed".into(), failed.into());
        out.insert("processing".into(), processing.into());
        out.insert("cancelled".into(), cancelled.into());
        out.insert("total_tokens_used".into(), tokens.unwrap_or(0).into());
        Ok(Some((StatusCode::OK, Json::Object(out))))
    }
}

/// An action's answer: `Ok(None)` when Rails answers, `Err` when Rust cannot tell (logged, then
/// Rails answers).
type Answer = Result<Option<(StatusCode, Json)>, String>;

/// `translation_status`'s JSON for a found translation.
fn translation_json(
    job_id: &str,
    row: &Map<String, Json>,
    remaining_summary: Option<i64>,
    remaining_jobs: Option<i64>,
) -> Result<Json, String> {
    let metadata = match json_api::field(row, "metadata")? {
        Json::Null => Map::new(),
        Json::Object(metadata) => metadata.clone(),
        // `metadata["..."]` on anything else raises: Rails answers its 500.
        other => return Err(format!("metadata {other}")),
    };
    let key = |name: &str| -> Result<Json, String> {
        json_api::plain(metadata.get(name).cloned().unwrap_or(Json::Null))
            .map_err(|why| format!("metadata {name}: {why}"))
    };
    // `metadata[name] || default`: nil and false give the default.
    let or = |name: &str, default: Json| -> Result<Json, String> {
        Ok(match key(name)? {
            Json::Null | Json::Bool(false) => default,
            value => value,
        })
    };
    let status = json_api::text_or_null(row, "status")?;
    let english_text = json_api::text_or_null(row, "english_text")?;
    let job_descriptions = metadata.get("job_descriptions") == Some(&Json::Bool(true));
    let mut out = Map::new();
    out.insert("id".into(), json_api::integer_or_null(row, "id")?);
    out.insert("job_id".into(), Json::String(job_id.into()));
    out.insert("status".into(), status.clone());
    out.insert(
        "arabic_text".into(),
        json_api::text_or_null(row, "arabic_text")?,
    );
    out.insert("english_text".into(), english_text.clone());
    out.insert(
        "translation_quality".into(),
        json_api::text_or_null(row, "translation_quality")?,
    );
    out.insert(
        "tokens_used".into(),
        json_api::integer_or_null(row, "tokens_used")?,
    );
    out.insert("created_at".into(), json_api::timestamp(row, "created_at")?);
    out.insert("updated_at".into(), json_api::timestamp(row, "updated_at")?);
    out.insert(
        "skills_extracted".into(),
        or("skills_extracted", Json::Array(vec![]))?,
    );
    out.insert(
        "translation_notes".into(),
        or("translation_notes", Json::String(String::new()))?,
    );
    out.insert("job_descriptions".into(), Json::Bool(job_descriptions));
    out.insert(
        "job_indices".into(),
        or("job_indices", Json::Array(vec![]))?,
    );
    out.insert(
        "error_code".into(),
        if status.as_str() == Some("failed") {
            key("error_code")?
        } else {
            Json::Null
        },
    );
    out.insert("resume_updated_at".into(), key("resume_updated_at")?);
    // `nil` when unlimited.
    out.insert("remaining_summary".into(), remaining_summary.into());
    out.insert("remaining_jobs".into(), remaining_jobs.into());
    if let Some(text) = english_text.as_str().filter(|_| job_descriptions)
        && !json_api::blank(text)
    {
        out.insert("jobs".into(), parsed_jobs(text)?);
    }
    Ok(Json::Object(out))
}

/// `JSON.parse(english_text)["jobs"] || []`, `[]` on a `JSON::ParserError`. `Err` where Ruby and
/// serde might disagree: text serde refuses but Ruby might read (comments, deep nesting), a value
/// that is not an object (`["jobs"]` raises), floats.
fn parsed_jobs(text: &str) -> Result<Json, String> {
    match serde_json::from_str::<Json>(text) {
        Ok(Json::Object(parsed)) => {
            let jobs = json_api::plain(Json::Object(parsed))?
                .get("jobs")
                .cloned()
                .unwrap_or(Json::Null);
            Ok(match jobs {
                Json::Null | Json::Bool(false) => Json::Array(vec![]),
                jobs => jobs,
            })
        }
        Ok(other) => Err(format!("english_text parses to {other}, not an object")),
        Err(_) => {
            // Ruby reads a value only from one of these (or a comment); anything else is a
            // ParserError there too.
            let first = text
                .trim_start_matches([' ', '\t', '\n', '\r'])
                .chars()
                .next();
            match first {
                Some(c) if "{[\"-0123456789tfnNI/".contains(c) => {
                    Err("english_text serde cannot read".into())
                }
                _ => Ok(Json::Array(vec![])),
            }
        }
    }
}

/// `(metadata || {}).slice(*CLIENT_METADATA_KEYS)` of a `json` column.
/// `CvGeneration#as_json`: the columns in table order, `metadata` as `client_metadata`.
fn generation_json(row: &Map<String, Json>) -> Result<Json, String> {
    let mut out = Map::new();
    for name in ["id", "user_id", "resume_id"] {
        out.insert(name.into(), json_api::integer_or_null(row, name)?);
    }
    for name in ["job_description", "generated_content", "ai_model", "status"] {
        out.insert(name.into(), json_api::text_or_null(row, name)?);
    }
    out.insert(
        "tokens_used".into(),
        json_api::integer_or_null(row, "tokens_used")?,
    );
    out.insert(
        "metadata".into(),
        client_metadata(json_api::field(row, "metadata")?)?,
    );
    for name in ["created_at", "updated_at"] {
        out.insert(name.into(), json_api::timestamp(row, name)?);
    }
    match json_api::field(row, "is_draft")? {
        value @ Json::Bool(_) => out.insert("is_draft".into(), value.clone()),
        other => return Err(format!("is_draft: {other}")),
    };
    out.insert(
        "draft_data".into(),
        json_api::json_column(row, "draft_data")?,
    );
    Ok(Json::Object(out))
}

fn client_metadata(metadata: &Json) -> Result<Json, String> {
    let metadata = match metadata {
        Json::Null => return Ok(Json::Object(Map::new())),
        Json::Object(metadata) => metadata,
        other => return Err(format!("metadata {other}")),
    };
    // Ruby decodes the whole column: what it cannot read is a 500 there.
    json_api::plain(Json::Object(metadata.clone()))?;
    let mut out = Map::new();
    for key in CLIENT_METADATA_KEYS {
        if let Some(value) = metadata.get(key) {
            out.insert(key.into(), value.clone());
        }
    }
    Ok(Json::Object(out))
}

pub async fn serve(
    tools: Arc<AiTools>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    if let Some((endpoint, json)) = route(req.uri().path()) {
        // The request (its body is not `Sync`) is not borrowed across the queries' `await`.
        let base_url = super::html::base_url(req.headers());
        if let Some(read) = Visit::read_signed_in_json(&req, tools.site.keys(), json)
            && let Some(response) = tools.answer(read, endpoint, base_url).await
        {
            return response;
        }
    } else if let Some(json) = recent_path(req.uri().path())
        && let Some((resume_id, rest)) = index_query(&req)
    {
        let base_url = super::html::base_url(req.headers());
        let read =
            Visit::read_signed_in_json(rest.as_ref().unwrap_or(&req), tools.site.keys(), json);
        if let Some(read) = read
            && let Some(response) = tools
                .answer(read, Endpoint::GenerationIndex(resume_id), base_url)
                .await
        {
            return response;
        }
    } else if let Some(json) = recent_path(req.uri().path())
        && let Some((Some(value), rest)) = super::html::take_query_key(&req, "recent_with_pdf")
        && value == "true"
    {
        let base_url = super::html::base_url(req.headers());
        if let Some(read) = Visit::read_signed_in_json(&rest, tools.site.keys(), json)
            && let Some(response) = tools
                .answer(read, Endpoint::GenerationRecent, base_url)
                .await
        {
            return response;
        }
    }
    original::fallback("ai_tools", "declined", State(original), req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes() {
        assert_eq!(
            route("/cv-analysis/7/status"),
            Some((Endpoint::AnalysisStatus(7), false))
        );
        assert_eq!(
            route("/api/translation_status/ab_C-1.json"),
            Some((Endpoint::TranslationStatus("ab_C-1".into()), true))
        );
        assert_eq!(
            route("/cv_generations/9/status.json"),
            Some((Endpoint::GenerationStatus(9), true))
        );
        assert_eq!(
            route("/cv_generations/count"),
            Some((Endpoint::GenerationCount, false))
        );
        assert_eq!(
            route("/cv_generations/stats.json"),
            Some((Endpoint::GenerationStats, true))
        );
        assert_eq!(
            route("/api/translation_status/a%27b"),
            Some((Endpoint::TranslationStatus("a'b".into()), false))
        );
        for path in [
            "/api/translation_status/a%2",
            "/api/translation_status/a%20b",
            "/api/translation_status/a.b",
            "/api/translation_status/",
            "/cv_generations/9",
            "/cv_generations/9/preview",
            "/cv_generations/count.xml",
            "/cv-analysis/7",
        ] {
            assert_eq!(route(path), None, "{path}");
        }
    }

    #[test]
    fn coupon_codes_as_config_coupon() {
        assert_eq!(
            coupon_codes("coupons:\n  ab12 :\n    active: true\n  CD34:\n    unlimited: true\n"),
            Ok(vec!["AB12".into(), "CD34".into()])
        );
        assert_eq!(coupon_codes("coupons:\n"), Ok(vec![]));
        assert!(coupon_codes("coupons:\n  12: {}\n").is_err());
    }

    #[test]
    fn jobs_as_ruby_reads_them() {
        assert_eq!(
            parsed_jobs(r#"{"jobs":[{"index":0}],"x":1}"#),
            Ok(serde_json::json!([{"index": 0}]))
        );
        assert_eq!(parsed_jobs(r#"{"jobs":null}"#), Ok(serde_json::json!([])));
        assert_eq!(
            parsed_jobs("Translation failed: boom"),
            Ok(serde_json::json!([]))
        );
        assert!(parsed_jobs("[1]").is_err());
        assert!(parsed_jobs("/* c */ {\"jobs\": []}").is_err());
        assert_eq!(
            parsed_jobs(r#"{"jobs":[0.5]}"#),
            Ok(serde_json::json!([0.5]))
        );
        assert!(parsed_jobs(r#"{"jobs":[100000000000000000000]}"#).is_err());
    }

    #[test]
    fn translation_as_the_controller_prints_it() {
        let row = object(
            r#"{"id":1,"status":"failed","arabic_text":"نص","english_text":"Translation failed: x","translation_quality":null,"tokens_used":null,"created_at":"2026-11-02T08:35:30.654321","updated_at":"2026-11-02T08:35:30","metadata":{"job_id":"j","job_descriptions":true,"job_indices":[1],"error_code":"timeout","temperature":0.7,"skills_extracted":false}}"#,
        )
        .expect("row");
        assert_eq!(
            translation_json("j", &row, Some(4), Some(0)).map(|j| rails_session::as_json_encode(&j)),
            Ok(r#"{"id":1,"job_id":"j","status":"failed","arabic_text":"نص","english_text":"Translation failed: x","translation_quality":null,"tokens_used":null,"created_at":"2026-11-02T08:35:30.654Z","updated_at":"2026-11-02T08:35:30.000Z","skills_extracted":[],"translation_notes":"","job_descriptions":true,"job_indices":[1],"error_code":"timeout","resume_updated_at":null,"remaining_summary":4,"remaining_jobs":0,"jobs":[]}"#.to_string())
        );
    }

    #[test]
    fn client_metadata_slices_in_key_order() {
        let metadata: Json = serde_json::from_str(
            r#"{"pdf_data":"x","email":"e","pdf_generated":true,"pdf_size":1,"pdf_size":2}"#,
        )
        .expect("JSON");
        assert_eq!(
            client_metadata(&metadata).map(|j| rails_session::as_json_encode(&j)),
            Ok(r#"{"pdf_generated":true,"pdf_size":2,"email":"e"}"#.to_string())
        );
        assert_eq!(
            client_metadata(&Json::Null).map(|j| rails_session::as_json_encode(&j)),
            Ok("{}".to_string())
        );
        assert_eq!(
            client_metadata(&serde_json::json!({"pdf_size": 1.5}))
                .map(|j| rails_session::as_json_encode(&j)),
            Ok(r#"{"pdf_size":1.5}"#.to_string())
        );
        assert!(client_metadata(&serde_json::json!({"pdf_size": 1e19})).is_err());
        assert!(client_metadata(&serde_json::json!(["x"])).is_err());
    }
}
