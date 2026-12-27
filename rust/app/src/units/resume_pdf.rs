//! `GET /resumes/:id/generate_pdf`: ResumesController#generate_pdf for a signed-in user, the CV
//! builder's PDF (download, or `preview=true` inline in the builder), drawn by `cv_pdf` as
//! `ResumePdfService` and Prawn draw it.
//!
//! In Rails' order: the user (`authenticate_user!`, `switch_locale`), `set_resume`
//! (`current_user.resumes.find`: Rails' 404 page; the English summary, when present, replaces the
//! stored one), then `rate_limit_per_user` `pdf` (10 a minute per user in Solid Cache, past it a
//! plain-text 429 in the user's language), then the PDF: `template` (`presence`, else
//! `harvard_classic`; an unknown key is the catalog's first style), `send_data` with
//! `attachment`, or `inline` for `preview=true`, and the filename
//! `"#{complete_name || title || 'resume'}_CV.pdf"`.
//!
//! Rails answers, before anything is counted: a preview of a résumé with draft data (Rails saves
//! the draft into the résumé first, `ResumeDraftSync`; with no Rails, Rust does for a draft whose
//! sections make no row: the header picked, the sections emptied, written once drawn), a HEAD of a résumé of one's own, a filename that is not ASCII
//! while Rails is behind the front door (with no Rails, `SEERA_ORIGINAL=none`, Rust answers it,
//! the filename transliterated as Rails does), and anything `cv_pdf` does not draw as Prawn would
//! (text `PdfText.sanitize` changes, dates only `Date.parse` reads, ...). Past the limit already
//! (read before drawing, as Rails counts first), Rust counts and refuses whatever the résumé holds.
//! With no Rails, `cv_pdf` draws what `PdfText.sanitize` makes of the text (`cv_pdf::text`).
//!
//! The non-ASCII filename stays with Rails because the replay's `pdf-resume-special-filename`
//! (rust/inputs/resume_pdf.jsonl) compares the PDF byte for byte, and Rust's bytes are never
//! Prawn's (see below): the same pages and text, but another object layout, font subset and
//! compression.
//!
//! What differs from Rails by design: the PDF's bytes (and so `ETag` and `Content-Length`); its
//! pages, text, positions, font and colours are Prawn's (rust/fixtures/pdf-render-cross-check).

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde_json::Value as Json;
use sqlx::PgPool;

use super::html::views::ruby_strip;
use super::html::{self, Site, Visit};
use super::writes::blank;
use crate::cv_pdf::{self, Fonts, load};
use crate::effects::pg::Databases;
use crate::effects::solid_cache::{self, namespaced};
use crate::original::{self, Original};
use crate::rails_session::PgUsers;

/// Kill switch: `RUST_ANYTHING_UNIT_RESUME_PDF=original` leaves the builder's PDF to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_RESUME_PDF";
pub const PATH: &str = "/resumes/{id}/generate_pdf";

/// `rate_limit_per_user to: 10, within: 1.minute, only: :generate_pdf, name: "pdf"`.
const LIMIT: i64 = 10;
const WITHIN: Duration = Duration::from_secs(60);
/// `ResumesController::ATS_TEMPLATE_FALLBACK`.
const TEMPLATE_FALLBACK: &str = "harvard_classic";
const RATE_LIMITED: &str = "ux_i18n.resumes.pdf_rate_limited";
const RAILS_ENV: &str = "production";

pub struct ResumePdf {
    site: Arc<Site>,
    db: PgUsers,
    cache: PgPool,
    /// The primary database, for `ResumeDraftSync`'s writes (no Rails).
    primary: PgPool,
    fonts: Arc<Fonts>,
    not_found: html::NotFoundPages,
}

impl ResumePdf {
    /// `Err` (the unit stays off) for another `RAILS_ENV` (the rate limit would count in another
    /// cache), or a font, text or page that cannot be read.
    pub fn load(
        root: &Path,
        site: Arc<Site>,
        db: PgUsers,
        databases: &Databases,
        env: &impl Fn(&str) -> Option<String>,
    ) -> Result<Self, String> {
        let rails_env = env("RAILS_ENV").unwrap_or_default();
        if rails_env != RAILS_ENV {
            return Err(format!(
                "RAILS_ENV is {rails_env:?}: the rate limit counts in production's Solid Cache"
            ));
        }
        for locale in ["ar", "en"] {
            site.views.text(locale, RATE_LIMITED)?;
        }
        let not_found = html::NotFoundPages::load(root)?;
        Ok(Self {
            fonts: Arc::new(Fonts::load(root)?),
            site,
            db,
            cache: databases.cache().clone(),
            primary: databases.primary().clone(),
            not_found,
        })
    }

    async fn answer(
        &self,
        mut visit: Visit,
        user: crate::rails_session::WardenUser,
        path: &str,
    ) -> Option<Response> {
        let id = route(path)?;
        let user = self
            .db
            .session_user(&user)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding the user: {why}"))
            .ok()??;
        visit.sign_in_as(user.id, &user.locale).await?;
        let mut saved = match load::saved_resume(self.db.pool(), user.id, id).await {
            Ok(saved) => saved,
            Err(load::LoadError::NotFound) => {
                return Some(html::not_found(
                    self.not_found.page(&visit),
                    visit.head(),
                    Some(visit.request_id()),
                    visit.started(),
                ));
            }
            Err(load::LoadError::Unsupported(why)) => {
                eprintln!("front door: {SWITCH}: résumé {id} left to Rails: {}", why.0);
                return None;
            }
            Err(load::LoadError::Database(why)) => {
                eprintln!("front door: {SWITCH}: reading résumé {id}: {why}");
                return None;
            }
        };
        // A HEAD of one's own résumé: Rails draws and counts it, and its `Content-Length` is
        // Prawn's.
        if visit.head() {
            return None;
        }
        // `set_resume`: the English summary, when present, is the one drawn.
        if let Some(english) =
            cv_pdf::text::presence(saved.resume.professional_summary_english.as_deref())
        {
            let english = english.to_string();
            saved.resume.professional_summary = Some(english.clone());
            saved.data.professional_summary = Some(english);
        }
        let preview = visit.param("preview") == Some(Some("true"));
        // A preview of a draft: `ResumeDraftSync.sync!` and `reload` (with no Rails, for a draft
        // whose sections make no row), drawn from what they leave and written once it is drawn.
        let mut synced = None;
        if preview && saved.has_draft_data {
            if !super::not_found::no_original() {
                return None;
            }
            let draft: Option<String> = sqlx::query_scalar(
                "SELECT \"draft_data\"::text FROM \"resumes\" WHERE \"id\" = $1",
            )
            .bind(id)
            .fetch_one(self.db.pool())
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: reading résumé {id}: {why}"))
            .ok()?;
            let draft = serde_json::from_str::<Json>(draft.as_deref()?).ok()?;
            let header = sync_header(&draft)?;
            let [name, email, phone, city, country, summary, english] = header.clone();
            saved.resume.complete_name = name;
            saved.resume.email = email;
            saved.resume.phone_number = phone;
            saved.resume.city = city;
            saved.resume.country = country;
            saved.resume.professional_summary = summary.clone();
            saved.resume.professional_summary_english = english;
            saved.resume.work_experiences = Vec::new();
            saved.data = cv_pdf::templates::Data {
                professional_summary: summary,
                ..Default::default()
            };
            synced = Some(header);
        }
        let key = match visit.param("template") {
            Some(Some(key)) if !cv_pdf::text::blank(key) => key.to_string(),
            _ => TEMPLATE_FALLBACK.to_string(),
        };
        let filename = format!(
            "{}_CV.pdf",
            saved
                .resume
                .complete_name
                .as_deref()
                .or(saved.title.as_deref())
                .unwrap_or("resume")
        );
        if !answers_filename(&filename, super::not_found::no_original()) {
            return None;
        }
        let disposition =
            content_disposition(if preview { "inline" } else { "attachment" }, &filename)?;

        let limit_key = namespaced(RAILS_ENV, &format!("rate-limit:resumes:pdf:{}", user.id))?;
        // Already past the limit: Rails counts and refuses before drawing, so Rust does too, also
        // for a résumé it would not draw.
        let past = self
            .peek(&limit_key, SystemTime::now())
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: rate limit: {why}"))
            .ok()??
            >= LIMIT;
        let pdf = if past {
            None
        } else {
            let fonts = self.fonts.clone();
            let drawn = tokio::task::spawn_blocking(move || {
                cv_pdf::render(&fonts, &key, &saved.resume, &saved.data)
            })
            .await
            .ok()?;
            match drawn {
                Ok(pdf) => Some(pdf),
                Err(why) => {
                    eprintln!("front door: {SWITCH}: résumé {id} left to Rails: {}", why.0);
                    return None;
                }
            }
        };

        let key = limit_key;
        let count = self
            .count(&key, SystemTime::now())
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: rate limit: {why}"))
            .ok()??;
        match pdf {
            Some(pdf) if count <= LIMIT => {
                if let Some(header) = &synced
                    && let Err(why) = self.sync(id, header).await
                {
                    eprintln!("front door: {SWITCH}: syncing résumé {id}'s draft: {why}");
                    return None;
                }
                visit.send_data(&self.site, pdf, "application/pdf", &disposition)
            }
            _ => {
                let text = self.site.views.text(visit.locale, RATE_LIMITED).ok()?;
                visit.render_plain_status(&self.site, text, StatusCode::TOO_MANY_REQUESTS)
            }
        }
    }

    /// `sync!`'s writes, in one transaction: `save!(validate: false)` of the picked header (the
    /// changed columns, `updated_at` when one changed), then each section's `destroy_all` (no
    /// callbacks or dependents).
    async fn sync(&self, id: i64, header: &[Option<String>; 7]) -> Result<(), sqlx::Error> {
        let mut tx = self.primary.begin().await?;
        sqlx::query(
            "UPDATE \"resumes\" SET \"complete_name\" = $2, \"email\" = $3, \
             \"phone_number\" = $4, \"city\" = $5, \"country\" = $6, \
             \"professional_summary\" = $7, \"professional_summary_english\" = $8, \
             \"updated_at\" = CASE WHEN (\"complete_name\", \"email\", \"phone_number\", \
             \"city\", \"country\", \"professional_summary\", \"professional_summary_english\") \
             IS DISTINCT FROM ($2, $3, $4, $5, $6, $7, $8) THEN $9::timestamp \
             ELSE \"updated_at\" END WHERE \"resumes\".\"id\" = $1",
        )
        .bind(id)
        .bind(&header[0])
        .bind(&header[1])
        .bind(&header[2])
        .bind(&header[3])
        .bind(&header[4])
        .bind(&header[5])
        .bind(&header[6])
        .bind(crate::effects::pg::timestamp(SystemTime::now()))
        .execute(&mut *tx)
        .await?;
        for table in SECTIONS {
            let sql = format!("DELETE FROM \"{table}\" WHERE \"{table}\".\"resume_id\" = $1");
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await
    }

    /// The count `rate_limit` would raise, read without writing: `Ok(Some(0))` for no entry or an
    /// expired one, `Ok(None)` for one Rust does not read.
    async fn peek(&self, key: &str, now: SystemTime) -> Result<Option<i64>, sqlx::Error> {
        let row: Option<(Vec<u8>, Vec<u8>)> = sqlx::query_as(
            "SELECT \"solid_cache_entries\".\"key\", \"solid_cache_entries\".\"value\" \
             FROM \"solid_cache_entries\" WHERE \"solid_cache_entries\".\"key_hash\" = $1",
        )
        .bind(solid_cache::key_hash(key))
        .fetch_optional(&self.cache)
        .await?;
        let Some((_, value)) = row.filter(|(stored, _)| stored.as_slice() == key.as_bytes()) else {
            return Ok(Some(0));
        };
        let now = now
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64();
        Ok(match solid_cache::load(&value) {
            solid_cache::Stored::Count {
                expires_at: Some(at),
                ..
            } if at <= now => Some(0),
            solid_cache::Stored::Count { value, .. } => Some(value),
            solid_cache::Stored::Missing => Some(0),
            solid_cache::Stored::Unknown => None,
        })
    }

    /// One `rate_limit` increment, in its own transaction. `Ok(None)` when the entry holds what
    /// Rust cannot read (nothing written).
    async fn count(&self, key: &str, now: SystemTime) -> Result<Option<i64>, sqlx::Error> {
        let mut tx = self.cache.begin().await?;
        match solid_cache::increment(&mut tx, key, WITHIN, now).await? {
            Some(count) => {
                tx.commit().await?;
                solid_cache::track_writes(&self.cache, 1);
                Ok(Some(count))
            }
            None => {
                tx.rollback().await?;
                Ok(None)
            }
        }
    }
}

/// The tables `sync!` empties, in its order.
const SECTIONS: [&str; 5] = [
    "work_experiences",
    "educations",
    "skills",
    "certifications",
    "languages",
];

/// `ResumeDraftSync`'s header for a draft (`draft_data`) whose sections create no row:
/// `complete_name`, `email`, `phone_number`, `city`, `country`, then the two summaries, each
/// `pick`ed (the first `present?` value). `None` (Rails) for a value Rust does not read as Ruby
/// would, or an entry `sync!` would create a row for (with its models' validations).
fn sync_header(draft: &Json) -> Option<[Option<String>; 7]> {
    let Json::Object(data) = draft else {
        return None;
    };
    let pick = |keys: &[&str]| -> Option<Option<String>> {
        for key in keys {
            match data.get(*key) {
                None | Some(Json::Null | Json::Bool(false)) => {}
                Some(Json::String(text)) if text.contains('\0') => return None,
                Some(Json::String(text)) if !blank(Some(text)) => return Some(Some(text.clone())),
                Some(Json::String(_)) => {}
                Some(_) => return None,
            }
        }
        Some(None)
    };
    let header = [
        pick(&["complete_name"])?,
        pick(&["email"])?,
        pick(&["phone_number"])?,
        pick(&["city"])?,
        pick(&["country"])?,
        pick(&["professional_summary", "professional_summary_english"])?,
        pick(&["professional_summary_english", "professional_summary"])?,
    ];
    let sections: [(&str, &[&str]); 5] = [
        ("work_experience", &["job_title", "company", "start_date"]),
        ("education", &["degree", "institution", "start_date"]),
        ("skills", &[]),
        ("certifications", &["name", "organization"]),
        ("languages", &["language", "proficiency"]),
    ];
    for (key, required) in sections {
        for item in collection(data.get(key))? {
            let Json::Object(item) = item else {
                // `read_value` on what is not a hash raises in `sync_skills`.
                if key == "skills" {
                    return None;
                }
                continue;
            };
            let present = |value: Option<&Json>| -> Option<bool> {
                match value {
                    None | Some(Json::Null) => Some(false),
                    Some(Json::String(text)) => Some(!blank(Some(ruby_strip(text)))),
                    // `to_s` of anything else is present: a row Rust does not make.
                    Some(_) => None,
                }
            };
            if key == "skills" {
                // `sync_skills`: a blank category makes no row; else the names decide.
                if !present(item.get("category"))? {
                    continue;
                }
                let names = match item.get("skill_names") {
                    None | Some(Json::Null) => Vec::new(),
                    Some(Json::Array(items)) => items.iter().collect(),
                    Some(other) => vec![other],
                };
                for name in names {
                    if present(Some(name))? {
                        return None;
                    }
                }
                continue;
            }
            // `meaningful_entry?`: every required key present makes a row.
            let mut all = true;
            for name in required {
                all &= present(item.get(*name))?;
            }
            if all {
                return None;
            }
        }
    }
    Some(header)
}

/// `parse_collection`: text through `JSON.parse` (a parse error is none), then `Array(...)`.
/// `None` for what Rust does not read as Ruby would (text serde refuses that is not blank).
fn collection(value: Option<&Json>) -> Option<Vec<Json>> {
    let parsed = match value {
        Some(Json::String(text)) => {
            if text.trim_matches([' ', '\t', '\n', '\r']).is_empty() {
                return Some(Vec::new());
            }
            serde_json::from_str::<Json>(text).ok()?
        }
        Some(other) => other.clone(),
        None => Json::Null,
    };
    Some(match parsed {
        Json::Null => Vec::new(),
        Json::Array(items) => items,
        // `Hash#to_a`: pairs, none of them a hash.
        Json::Object(fields) => fields
            .into_iter()
            .map(|(k, v)| Json::Array(vec![Json::String(k), v]))
            .collect(),
        other => vec![other],
    })
}

pub async fn serve(
    pdf: Arc<ResumePdf>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let read = Visit::read_signed_in_with(&req, pdf.site.keys(), &["preview", "template"]);
    if let Some((visit, user)) = read {
        let path = req.uri().path().to_string();
        if let Some(response) = pdf.answer(visit, user, &path).await {
            return response;
        }
    }
    original::fallback("resume_pdf", "declined", State(original), req).await
}

/// The résumé id of `/resumes/<id>/generate_pdf`. `None` for an id that is not plain digits,
/// which Rails reads its own way (`12abc` is 12), or one past `bigint`.
fn route(path: &str) -> Option<i64> {
    let id = path
        .strip_prefix("/resumes/")?
        .strip_suffix("/generate_pdf")?;
    let plain = !id.is_empty()
        && id.len() <= 18
        && id.bytes().all(|b| b.is_ascii_digit())
        && !id.starts_with('0');
    plain.then(|| id.parse().ok()).flatten()
}

/// Whether Rust sends a PDF under this filename: an ASCII one always; another only with no Rails
/// behind the front door (`no_original`), where nothing else could.
fn answers_filename(filename: &str, no_original: bool) -> bool {
    filename.is_ascii() || no_original
}

/// `ActionDispatch::Http::ContentDisposition.format(disposition:, filename:)`. Its ASCII
/// `filename=` is `I18n.transliterate(filename)`: each non-ASCII character as I18n's table spells
/// it, else `?`. `Option` for the callers' `?`: every filename has one.
pub fn content_disposition(disposition: &str, filename: &str) -> Option<String> {
    let mut transliterated = String::with_capacity(filename.len());
    for c in filename.chars() {
        if c.is_ascii() {
            transliterated.push(c);
        } else {
            transliterated.push_str(transliterate(c));
        }
    }
    let escape = |text: &str, keep: &dyn Fn(u8) -> bool| -> String {
        text.bytes()
            .map(|b| {
                if keep(b) {
                    char::from(b).to_string()
                } else {
                    format!("%{b:02X}")
                }
            })
            .collect()
    };
    let token = |b: u8| b.is_ascii_alphanumeric() || b"!#$+.^_`|~-".contains(&b);
    // TRADITIONAL_ESCAPED_CHAR keeps spaces; RFC_5987_ESCAPED_CHAR keeps `&`.
    let ascii = escape(&transliterated, &|b| b == b' ' || token(b));
    let utf8 = escape(filename, &|b| b == b'&' || token(b));
    Some(format!(
        "{disposition}; filename=\"{ascii}\"; filename*=UTF-8''{utf8}"
    ))
}

/// `I18n::Backend::Transliterator::HashTransliterator`'s replacement of a non-ASCII character
/// (the app sets no `i18n.transliterate.rule`).
fn transliterate(c: char) -> &'static str {
    match transliterate_or_nothing(c) {
        "" => "?",
        known => known,
    }
}

/// `I18n.transliterate(char, replacement: "")` of a non-ASCII character: its approximation, or
/// nothing.
pub fn transliterate_or_nothing(c: char) -> &'static str {
    APPROXIMATIONS
        .binary_search_by_key(&c, |(key, _)| *key)
        .map_or("", |at| APPROXIMATIONS[at].1)
}

/// `I18n::Backend::Transliterator::HashTransliterator::DEFAULT_APPROXIMATIONS` (i18n 1.14.8, as
/// Gemfile.lock pins it), by code point.
const APPROXIMATIONS: [(char, &str); 191] = [
    ('\u{c0}', "A"),
    ('\u{c1}', "A"),
    ('\u{c2}', "A"),
    ('\u{c3}', "A"),
    ('\u{c4}', "A"),
    ('\u{c5}', "A"),
    ('\u{c6}', "AE"),
    ('\u{c7}', "C"),
    ('\u{c8}', "E"),
    ('\u{c9}', "E"),
    ('\u{ca}', "E"),
    ('\u{cb}', "E"),
    ('\u{cc}', "I"),
    ('\u{cd}', "I"),
    ('\u{ce}', "I"),
    ('\u{cf}', "I"),
    ('\u{d0}', "D"),
    ('\u{d1}', "N"),
    ('\u{d2}', "O"),
    ('\u{d3}', "O"),
    ('\u{d4}', "O"),
    ('\u{d5}', "O"),
    ('\u{d6}', "O"),
    ('\u{d7}', "x"),
    ('\u{d8}', "O"),
    ('\u{d9}', "U"),
    ('\u{da}', "U"),
    ('\u{db}', "U"),
    ('\u{dc}', "U"),
    ('\u{dd}', "Y"),
    ('\u{de}', "Th"),
    ('\u{df}', "ss"),
    ('\u{e0}', "a"),
    ('\u{e1}', "a"),
    ('\u{e2}', "a"),
    ('\u{e3}', "a"),
    ('\u{e4}', "a"),
    ('\u{e5}', "a"),
    ('\u{e6}', "ae"),
    ('\u{e7}', "c"),
    ('\u{e8}', "e"),
    ('\u{e9}', "e"),
    ('\u{ea}', "e"),
    ('\u{eb}', "e"),
    ('\u{ec}', "i"),
    ('\u{ed}', "i"),
    ('\u{ee}', "i"),
    ('\u{ef}', "i"),
    ('\u{f0}', "d"),
    ('\u{f1}', "n"),
    ('\u{f2}', "o"),
    ('\u{f3}', "o"),
    ('\u{f4}', "o"),
    ('\u{f5}', "o"),
    ('\u{f6}', "o"),
    ('\u{f8}', "o"),
    ('\u{f9}', "u"),
    ('\u{fa}', "u"),
    ('\u{fb}', "u"),
    ('\u{fc}', "u"),
    ('\u{fd}', "y"),
    ('\u{fe}', "th"),
    ('\u{ff}', "y"),
    ('\u{100}', "A"),
    ('\u{101}', "a"),
    ('\u{102}', "A"),
    ('\u{103}', "a"),
    ('\u{104}', "A"),
    ('\u{105}', "a"),
    ('\u{106}', "C"),
    ('\u{107}', "c"),
    ('\u{108}', "C"),
    ('\u{109}', "c"),
    ('\u{10a}', "C"),
    ('\u{10b}', "c"),
    ('\u{10c}', "C"),
    ('\u{10d}', "c"),
    ('\u{10e}', "D"),
    ('\u{10f}', "d"),
    ('\u{110}', "D"),
    ('\u{111}', "d"),
    ('\u{112}', "E"),
    ('\u{113}', "e"),
    ('\u{114}', "E"),
    ('\u{115}', "e"),
    ('\u{116}', "E"),
    ('\u{117}', "e"),
    ('\u{118}', "E"),
    ('\u{119}', "e"),
    ('\u{11a}', "E"),
    ('\u{11b}', "e"),
    ('\u{11c}', "G"),
    ('\u{11d}', "g"),
    ('\u{11e}', "G"),
    ('\u{11f}', "g"),
    ('\u{120}', "G"),
    ('\u{121}', "g"),
    ('\u{122}', "G"),
    ('\u{123}', "g"),
    ('\u{124}', "H"),
    ('\u{125}', "h"),
    ('\u{126}', "H"),
    ('\u{127}', "h"),
    ('\u{128}', "I"),
    ('\u{129}', "i"),
    ('\u{12a}', "I"),
    ('\u{12b}', "i"),
    ('\u{12c}', "I"),
    ('\u{12d}', "i"),
    ('\u{12e}', "I"),
    ('\u{12f}', "i"),
    ('\u{130}', "I"),
    ('\u{131}', "i"),
    ('\u{132}', "IJ"),
    ('\u{133}', "ij"),
    ('\u{134}', "J"),
    ('\u{135}', "j"),
    ('\u{136}', "K"),
    ('\u{137}', "k"),
    ('\u{138}', "k"),
    ('\u{139}', "L"),
    ('\u{13a}', "l"),
    ('\u{13b}', "L"),
    ('\u{13c}', "l"),
    ('\u{13d}', "L"),
    ('\u{13e}', "l"),
    ('\u{13f}', "L"),
    ('\u{140}', "l"),
    ('\u{141}', "L"),
    ('\u{142}', "l"),
    ('\u{143}', "N"),
    ('\u{144}', "n"),
    ('\u{145}', "N"),
    ('\u{146}', "n"),
    ('\u{147}', "N"),
    ('\u{148}', "n"),
    ('\u{149}', "'n"),
    ('\u{14a}', "NG"),
    ('\u{14b}', "ng"),
    ('\u{14c}', "O"),
    ('\u{14d}', "o"),
    ('\u{14e}', "O"),
    ('\u{14f}', "o"),
    ('\u{150}', "O"),
    ('\u{151}', "o"),
    ('\u{152}', "OE"),
    ('\u{153}', "oe"),
    ('\u{154}', "R"),
    ('\u{155}', "r"),
    ('\u{156}', "R"),
    ('\u{157}', "r"),
    ('\u{158}', "R"),
    ('\u{159}', "r"),
    ('\u{15a}', "S"),
    ('\u{15b}', "s"),
    ('\u{15c}', "S"),
    ('\u{15d}', "s"),
    ('\u{15e}', "S"),
    ('\u{15f}', "s"),
    ('\u{160}', "S"),
    ('\u{161}', "s"),
    ('\u{162}', "T"),
    ('\u{163}', "t"),
    ('\u{164}', "T"),
    ('\u{165}', "t"),
    ('\u{166}', "T"),
    ('\u{167}', "t"),
    ('\u{168}', "U"),
    ('\u{169}', "u"),
    ('\u{16a}', "U"),
    ('\u{16b}', "u"),
    ('\u{16c}', "U"),
    ('\u{16d}', "u"),
    ('\u{16e}', "U"),
    ('\u{16f}', "u"),
    ('\u{170}', "U"),
    ('\u{171}', "u"),
    ('\u{172}', "U"),
    ('\u{173}', "u"),
    ('\u{174}', "W"),
    ('\u{175}', "w"),
    ('\u{176}', "Y"),
    ('\u{177}', "y"),
    ('\u{178}', "Y"),
    ('\u{179}', "Z"),
    ('\u{17a}', "z"),
    ('\u{17b}', "Z"),
    ('\u{17c}', "z"),
    ('\u{17d}', "Z"),
    ('\u{17e}', "z"),
    ('\u{1e9e}', "SS"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syncs_a_draft_whose_sections_make_no_row() {
        let draft = serde_json::json!({
            "city": "  ",
            "professional_summary_english": "English",
            "education": [
                { "qualification": "Diploma", "school": "Old School" },
                { "degree": "", "university": "Uni", "start_date": "2004" },
                "not a hash"
            ],
            "skills": "[{\"category\": \"Tools\", \"skill_names\": [\" \"]}]",
            "languages": { "language": "Arabic" }
        });
        assert_eq!(
            sync_header(&draft),
            Some([
                None,
                None,
                None,
                None,
                None,
                Some("English".into()),
                Some("English".into())
            ])
        );
        let rows = serde_json::json!({
            "certifications": [{ "name": "AWS", "organization": "Amazon" }]
        });
        assert_eq!(sync_header(&rows), None);
        assert_eq!(sync_header(&serde_json::json!({ "skills": ["x"] })), None);
        assert_eq!(sync_header(&serde_json::json!({ "city": 3 })), None);
        assert_eq!(collection(Some(&Json::String("{bad".into()))), None);
        assert_eq!(
            collection(Some(&Json::String(" ".into()))),
            Some(Vec::new())
        );
    }

    #[test]
    fn formats_content_disposition_as_rails() {
        assert_eq!(
            content_disposition("attachment", "Sara Al-Ahmad_CV.pdf").unwrap(),
            "attachment; filename=\"Sara Al-Ahmad_CV.pdf\"; filename*=UTF-8''Sara%20Al-Ahmad_CV.pdf"
        );
        assert_eq!(
            content_disposition("inline", "A&B \"q\"/x_CV.pdf").unwrap(),
            "inline; filename=\"A%26B %22q%22%2Fx_CV.pdf\"; filename*=UTF-8''A&B%20%22q%22%2Fx_CV.pdf"
        );
        assert_eq!(
            content_disposition("inline", "José Æble_CV.pdf").unwrap(),
            "inline; filename=\"Jose AEble_CV.pdf\"; filename*=UTF-8''Jos%C3%A9%20%C3%86ble_CV.pdf"
        );
        assert_eq!(transliterate('\u{1e9e}'), "SS");
        assert_eq!(transliterate('\u{24f}'), "?");
        assert_eq!(
            content_disposition("inline", "سارة_CV.pdf").unwrap(),
            "inline; filename=\"%3F%3F%3F%3F_CV.pdf\"; \
             filename*=UTF-8''%D8%B3%D8%A7%D8%B1%D8%A9_CV.pdf"
        );
    }

    #[test]
    fn leaves_non_ascii_filenames_to_rails_while_rails_is_there() {
        assert!(answers_filename("Sara Al-Ahmad_CV.pdf", false));
        assert!(!answers_filename("José Müller-Øberg_CV.pdf", false));
        assert!(answers_filename("José Müller-Øberg_CV.pdf", true));
        assert!(answers_filename("سارة_CV.pdf", true));
    }

    #[test]
    fn reads_the_route() {
        assert_eq!(
            route("/resumes/3000008101/generate_pdf"),
            Some(3_000_008_101)
        );
        assert_eq!(route("/resumes/012/generate_pdf"), None);
        assert_eq!(route("/resumes/12abc/generate_pdf"), None);
    }
}
