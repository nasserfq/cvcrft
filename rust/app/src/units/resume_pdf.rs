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
//! A preview of a résumé with draft data (`preview=true`) draws the draft as Rails'
//! `ResumeDraftSync.sync!` would have saved it (`resume_update::draft_sync`: the header picked,
//! the section rows it would create), built in memory and written nowhere. Rails saved it first;
//! Rust does not, so a preview never moves `updated_at` (the next autosave's `base_updated_at`
//! stays current: no false 409) and the final submit is what persists. Past the limit already
//! (read before drawing, as Rails counts first), Rust counts and refuses whatever the résumé
//! holds. `cv_pdf` draws what `PdfText.sanitize` makes of the text (`cv_pdf::text`), and the
//! filename is transliterated as Rails does. A HEAD is drawn and counted as Rails does; hyper
//! sends no body.
//!
//! What differs from Rails by design: the PDF's bytes (and so `ETag` and `Content-Length`); its
//! pages, text, positions, font and colours are Prawn's (`cv_pdf`, `draws_what_matched_prawn`).

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde_json::Value as Json;
use sqlx::PgPool;

use super::html::{self, Site, Visit};
use super::resume_update;
use crate::cv_pdf::{self, Fonts, load};
use crate::effects::pg::Databases;
use crate::effects::solid_cache::{self, namespaced};
use crate::original::{self, Original};
use crate::rails_session::PgUsers;

/// The unit's name in the front door's log (`<name> off: <why>` when it cannot load).
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_RESUME_PDF";
pub const PATH: &str = "/resumes/{id}/generate_pdf";

/// `rate_limit_per_user to: 10, within: 1.minute, only: :generate_pdf, name: "pdf"`.
const LIMIT: i64 = 10;
const WITHIN: Duration = Duration::from_secs(60);
/// `ResumesController::ATS_TEMPLATE_FALLBACK`.
const TEMPLATE_FALLBACK: &str = "harvard_classic";
const RATE_LIMITED: &str = "ux_i18n.resumes.pdf_rate_limited";
/// More text than `cv_pdf` draws (`cv_pdf::prawn::too_long`).
const TOO_LONG: &str = "break_test_u4.pdf_too_long";
const RAILS_ENV: &str = "production";

pub struct ResumePdf {
    site: Arc<Site>,
    db: PgUsers,
    cache: PgPool,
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
            site.views.text(locale, TOO_LONG)?;
        }
        let not_found = html::NotFoundPages::load(root)?;
        Ok(Self {
            fonts: Arc::new(Fonts::load(root)?),
            site,
            db,
            cache: databases.cache().clone(),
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
        let user = match self.db.session_user(&user).await {
            Ok(user) => user?,
            Err(why) => {
                eprintln!("front door: {SWITCH}: finding the user: {why}");
                return Some(server_error(&visit, "database"));
            }
        };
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
            Err(load::LoadError::Database(why)) => {
                eprintln!("front door: {SWITCH}: reading résumé {id}: {why}");
                return Some(server_error(&visit, "database"));
            }
        };
        // `set_resume`: the English summary, when present, is the one drawn.
        if let Some(english) =
            cv_pdf::text::presence(saved.resume.professional_summary_english.as_deref())
        {
            let english = english.to_string();
            saved.resume.professional_summary = Some(english.clone());
            saved.data.professional_summary = Some(english);
        }
        let preview = visit.param("preview") == Some(Some("true"));
        // A preview of a draft: drawn as `ResumeDraftSync.sync!` and `reload` would leave it,
        // written nowhere.
        if preview && saved.has_draft_data {
            let draft: Option<String> = match sqlx::query_scalar(
                "SELECT \"draft_data\"::text FROM \"resumes\" WHERE \"id\" = $1",
            )
            .bind(id)
            .fetch_one(self.db.pool())
            .await
            {
                Ok(draft) => draft,
                Err(why) => {
                    eprintln!("front door: {SWITCH}: reading résumé {id}: {why}");
                    return Some(server_error(&visit, "database"));
                }
            };
            let draft = draft
                .and_then(|text| serde_json::from_str::<Json>(&text).ok())
                .unwrap_or(Json::Null);
            let (resume, data) = draft_preview(&draft);
            saved.resume = resume;
            saved.data = data;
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
        let disposition =
            content_disposition(if preview { "inline" } else { "attachment" }, &filename)?;

        let limit_key = namespaced(RAILS_ENV, &format!("rate-limit:resumes:pdf:{}", user.id))?;
        // Already past the limit: Rails counts and refuses before drawing, so Rust does too, also
        // for a résumé it would not draw.
        let past = match self.peek(&limit_key, SystemTime::now()).await {
            Ok(Some(count)) => count >= LIMIT,
            Ok(None) => {
                eprintln!("front door: {SWITCH}: rate limit: an entry Rust does not read");
                return Some(server_error(&visit, "rate-limit"));
            }
            Err(why) => {
                eprintln!("front door: {SWITCH}: rate limit: {why}");
                return Some(server_error(&visit, "database"));
            }
        };
        let pdf = if past {
            None
        } else {
            let fonts = self.fonts.clone();
            let drawn = tokio::task::spawn_blocking(move || {
                cv_pdf::render(&fonts, &key, &saved.resume, &saved.data)
            })
            .await;
            match drawn {
                Ok(Ok(pdf)) => Some(pdf),
                // More text than `cv_pdf` draws: the user's language says so (422), nothing counted.
                Ok(Err(why)) if cv_pdf::prawn::too_long(&why.0) => {
                    eprintln!("front door: {SWITCH}: résumé {id}: {}", why.0);
                    let text = self.site.views.text(visit.locale, TOO_LONG).ok()?;
                    return visit.render_plain_status(
                        &self.site,
                        text,
                        StatusCode::UNPROCESSABLE_ENTITY,
                    );
                }
                // What Prawn raises (`CannotFit`), or a panic: Rails' 500.
                Ok(Err(why)) => {
                    eprintln!("front door: {SWITCH}: résumé {id} not drawn: {}", why.0);
                    return Some(server_error(&visit, "render"));
                }
                Err(why) => {
                    eprintln!("front door: {SWITCH}: résumé {id} not drawn: {why}");
                    return Some(server_error(&visit, "render"));
                }
            }
        };

        let key = limit_key;
        let count = match self.count(&key, SystemTime::now()).await {
            Ok(Some(count)) => count,
            Ok(None) => {
                eprintln!("front door: {SWITCH}: rate limit: an entry Rust does not read");
                return Some(server_error(&visit, "rate-limit"));
            }
            Err(why) => {
                eprintln!("front door: {SWITCH}: rate limit: {why}");
                return Some(server_error(&visit, "database"));
            }
        };
        match pdf {
            Some(pdf) if count <= LIMIT => {
                visit.send_data(&self.site, pdf, "application/pdf", &disposition)
            }
            _ => {
                let text = self.site.views.text(visit.locale, RATE_LIMITED).ok()?;
                visit.render_plain_status(&self.site, text, StatusCode::TOO_MANY_REQUESTS)
            }
        }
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

/// Rails' 500 page for a database, cache or drawing error (and a Sentry report).
fn server_error(visit: &Visit, what: &'static str) -> Response {
    super::not_found::server_error(
        "resume_pdf",
        what,
        visit.head(),
        Some(visit.request_id()),
        visit.started(),
    )
}

/// The résumé and `data` a preview draws: `sync!`'s header and rows (`draft_sync`) as
/// `reload` and `ResumePdfService` read them. The summary drawn is the one `sync!` picked.
/// With no education rows, the draft's own `education` list, as `ResumePdfService` falls back
/// on it for a saved résumé (`load::draft_educations`).
fn draft_preview(draft: &Json) -> (cv_pdf::templates::Resume, cv_pdf::templates::Data) {
    use cv_pdf::templates::{Certification, Data, Education, Experience, Language, Resume, Skill};
    let synced = resume_update::draft_sync(draft);
    let [name, email, phone, city, country, summary, english] = synced.header;
    let mut resume = Resume {
        complete_name: name,
        email,
        phone_number: phone,
        city,
        country,
        professional_summary: summary.clone(),
        professional_summary_english: english,
        work_experiences: Vec::new(),
    };
    let mut data = Data {
        professional_summary: summary,
        ..Default::default()
    };
    for row in &synced.rows {
        let text = |name: &str| row.text(name).map(str::to_string);
        match row.section {
            0 => resume.work_experiences.push(Experience {
                job_title: text("job_title"),
                company: text("company"),
                start_date: text("start_date"),
                end_date: text("end_date"),
                is_current: row.boolean("is_current").flatten(),
                responsibilities: text("responsibilities"),
            }),
            // A skill's details: `Array(skill_names).join(", ")`, every name present.
            1 => {
                let names: Vec<String> = row
                    .text("skill_names")
                    .and_then(|names| serde_json::from_str(names).ok())
                    .unwrap_or_default();
                data.skills.push(Skill {
                    category: text("category"),
                    details: Some(names.join(", ")),
                });
            }
            2 => data.educations.push(Education {
                degree: text("degree"),
                institution: text("institution"),
                start_date: text("start_date"),
                end_date: text("end_date"),
            }),
            3 => data.certifications.push(Certification {
                name: text("name"),
                organization: text("organization"),
                date: text("date"),
            }),
            _ => data.languages.push(Language {
                language: text("language"),
                proficiency: text("proficiency"),
            }),
        }
    }
    if data.educations.is_empty() {
        data.educations = load::draft_educations(draft);
    }
    (resume, data)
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

    /// A preview of a draft with work, education and skills draws them (Rails' `sync!` would
    /// have created the rows) from memory: there is no write left to make.
    #[test]
    fn previews_the_drafts_education_when_it_syncs_no_rows() {
        // Keys `sync!` does not save as a row (`qualification`, `school`): `ResumePdfService`
        // still draws the draft's own list, as it does for a saved résumé.
        let draft = serde_json::json!({
            "complete_name": "Sara",
            "education": [{"qualification": "MSc", "school": "Uni", "from": "2012"}]
        });
        let (_, data) = draft_preview(&draft);
        assert_eq!(data.educations.len(), 1, "{:?}", data.educations);
        assert_eq!(data.educations[0].degree.as_deref(), Some("MSc"));
        assert_eq!(data.educations[0].institution.as_deref(), Some("Uni"));
        let (_, none) = draft_preview(&serde_json::json!({"complete_name": "Sara"}));
        assert!(none.educations.is_empty());
    }

    #[test]
    fn previews_a_draft_with_rows_in_memory() {
        let draft = serde_json::json!({
            "complete_name": "Sara",
            "email": "sara@example.com",
            "professional_summary": "Builds things.",
            "work_experience": "[{\"job_title\": \"Dev\", \"company\": \"Co\", \"start_date\": \"2020-01\", \"responsibilities\": [\"Led a team\", \"Shipped\"]}]",
            "education": "[{\"degree\": \"BSc\", \"institution\": \"Uni\", \"start_date\": \"2010\"}]",
            "skills": "[{\"category\": \"Tools\", \"skill_names\": [\"Go\", \"Rust\"]}]",
            "certifications": "[]",
            "languages": "[{\"language\": \"Arabic\", \"proficiency\": \"Native\"}]"
        });
        let (resume, data) = draft_preview(&draft);
        assert_eq!(resume.complete_name.as_deref(), Some("Sara"));
        assert_eq!(resume.work_experiences.len(), 1);
        assert_eq!(
            resume.work_experiences[0].responsibilities.as_deref(),
            Some(r#"["Led a team", "Shipped"]"#)
        );
        assert_eq!(data.educations[0].degree.as_deref(), Some("BSc"));
        assert_eq!(data.skills[0].details.as_deref(), Some("Go, Rust"));
        assert_eq!(data.languages.len(), 1);
        assert_eq!(data.professional_summary.as_deref(), Some("Builds things."));
        let fonts = Fonts::load(Path::new(crate::original::ROOT)).expect("the fonts");
        let pdf = cv_pdf::render(&fonts, TEMPLATE_FALLBACK, &resume, &data).expect("drawn");
        assert!(pdf.starts_with(b"%PDF"));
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
    fn reads_the_route() {
        assert_eq!(
            route("/resumes/3000008101/generate_pdf"),
            Some(3_000_008_101)
        );
        assert_eq!(route("/resumes/012/generate_pdf"), None);
        assert_eq!(route("/resumes/12abc/generate_pdf"), None);
    }
}
