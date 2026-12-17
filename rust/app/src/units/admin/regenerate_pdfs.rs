//! `POST /admin/cv_generations/regenerate_all_pdfs` (`RUST_ANYTHING_UNIT_ADMIN_REGENERATE_PDFS`):
//! `Admin::CvGenerationsController#regenerate_all_pdfs`, which runs `CvGenerationPdfRegenerator.call`
//! in the request and redirects to the index with its counts in the notice.
//!
//! The request is read as the admin writes read it (`write::read`: the form, the CSRF check, then
//! the Basic auth). The redraw runs in two passes over the same rows (`find_each`: id order,
//! batches of 1000). The first writes nothing: every row must be one Rust redraws as Rails does
//! (its generated data, its metadata as Ruby reads it back, a PDF `cv_pdf` draws), or the whole
//! request goes to Rails before any row changes. The second redraws and stores each row as
//! `redraw` does: the PDF file, then under the row lock the metadata without `pdf_error`, merged
//! with the new PDF's keys, and `updated_at`. A row that changed in between into one Rust does not
//! redraw counts as failed (Rails' `rescue`).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::response::Response;
use serde_json::{Map, Value as Json};
use sqlx::Row as _;

use super::write::{self, AdminWrite};
use super::{Admin, html};
use crate::cv_pdf::templates::{Certification, Education, Language, Skill};
use crate::cv_pdf::{self, Data, Fonts, Resume};
use crate::effects::as_json;
use crate::effects::pg::timestamp;
use crate::original::{self, Original};
use crate::units::html::Visit;
use crate::units::writes;
use crate::worker::generation::{PDF_VERSION, encode64, pdf_filename, saved_resume, write_pdf};

/// The notice's text (`t("admin.cv_generations.regenerate_all_pdfs.done", ...)`, `en`).
pub const DONE: &str = "admin.cv_generations.regenerate_all_pdfs.done";
/// `find_each`'s batch size.
const BATCH: i64 = 1000;
/// `JSON.parse`'s `max_nesting`.
const MAX_NESTING: usize = 100;

/// What the redraw needs besides the database: the fonts, and the app root the PDF files go under.
pub struct Redraw {
    fonts: Fonts,
    root: PathBuf,
}

impl Redraw {
    pub fn load(root: &std::path::Path, site: &html::Site) -> Result<Self, String> {
        site.views.text_with(
            "en",
            DONE,
            &[
                ("success", "0".into()),
                ("total", "0".into()),
                ("failed", "0".into()),
            ],
        )?;
        Ok(Self {
            fonts: Fonts::load(root)?,
            root: root.to_path_buf(),
        })
    }
}

pub async fn serve(admin: Arc<Admin>, State(original): State<Original>, req: Request) -> Response {
    let started = std::time::Instant::now();
    if req.method() != Method::POST {
        // `GET .../regenerate_all_pdfs` is `show` with that id: Rails answers it.
        return original::fallback("admin", "declined", State(original), req).await;
    }
    let visit = Visit::read_admin_write(&req, admin.site.keys())
        .and_then(|(visit, old)| old.is_empty().then_some(visit));
    let base_url = html::base_url(req.headers());
    let (parts, body) = req.into_parts();
    let Ok(body) = axum::body::to_bytes(body, writes::MAX_BODY).await else {
        eprintln!("front door: admin: request body too large or unreadable");
        let mut response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::PAYLOAD_TOO_LARGE;
        return response;
    };
    let rebuilt = |parts, body| Request::from_parts(parts, Body::from(body));
    let read = match (visit, base_url) {
        (Some(visit), Some(base_url)) => write::read(&parts, &body, visit, base_url, None),
        _ => None,
    };
    // `_method=patch` and the like route elsewhere (`update` with this id): Rails answers.
    let Some(write) = read.filter(|w| w.method == Method::POST) else {
        return original::fallback("admin", "declined", State(original), rebuilt(parts, body))
            .await;
    };
    let probe = Request::from_parts(write::clone_parts(&parts), Body::empty());
    if !matches!(admin.check_auth(&probe, started), Some(Ok(()))) {
        return original::fallback("admin", "declined", State(original), rebuilt(parts, body))
            .await;
    }
    match admin.regenerate_all_pdfs(write).await {
        Ok(response) => response,
        Err(why) => {
            eprintln!("front door: admin regenerate_all_pdfs declined: {why}");
            original::fallback("admin", "declined", State(original), rebuilt(parts, body)).await
        }
    }
}

/// A row as `find_each` loads it.
struct GenerationRow {
    id: i64,
    user_id: i64,
    resume_id: Option<i64>,
    metadata: Option<String>,
}

/// What `redraw` does with a row.
enum Verdict {
    /// `false`: no generated data, no résumé, or another user's.
    Skip,
    /// The PDF to draw, and the metadata it is merged into.
    Draw(Box<Drawing>),
}

struct Drawing {
    resume: Resume,
    data: Data,
    template: &'static str,
    filename: String,
}

/// `CvGeneration.ai_generated.where(status: "completed").where("metadata->>'pdf_generated' = 'true'")`.
const SCOPE: &str = "FROM cv_generations WHERE (cv_generations.ai_model IS DISTINCT FROM 'cv_builder') \
     AND cv_generations.status = 'completed' AND (metadata->>'pdf_generated' = 'true')";

impl Admin {
    async fn regenerate_all_pdfs(&self, write: AdminWrite) -> Result<Response, String> {
        let redraw = self.redraw.as_ref().ok_or("the redraw is not loaded")?;
        // The first pass: nothing is written unless every row is one Rust redraws.
        let mut after = 0;
        loop {
            let rows = self.batch(after).await.map_err(|e| e.to_string())?;
            let Some(last) = rows.last() else { break };
            after = last.id;
            for row in &rows {
                if let Verdict::Draw(drawing) = self.verdict(row).await? {
                    cv_pdf::render(
                        &redraw.fonts,
                        drawing.template,
                        &drawing.resume,
                        &drawing.data,
                    )
                    .map_err(|why| format!("CvGeneration {}: {}", row.id, why.0))?;
                }
            }
        }

        // `call`.
        let total: i64 =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) {SCOPE}")))
                .fetch_one(&self.writer)
                .await
                .map_err(|e| e.to_string())?;
        let (mut success, mut failed) = (0_i64, 0_i64);
        let mut after = 0;
        loop {
            let rows = match self.batch(after).await {
                Ok(rows) => rows,
                Err(e) => {
                    eprintln!("front door: admin regenerate_all_pdfs: {e}");
                    return Err("a batch the second pass could not read".into());
                }
            };
            let Some(last) = rows.last() else { break };
            after = last.id;
            for row in &rows {
                match self.redraw_row(redraw, row).await {
                    Ok(true) => success += 1,
                    Ok(false) => failed += 1,
                    Err(why) => {
                        failed += 1;
                        eprintln!("Failed to regenerate PDF for CV #{}: {why}", row.id);
                    }
                }
            }
        }
        eprintln!("PDF regeneration complete: {success}/{total} successful, {failed} failed");

        let AdminWrite {
            mut visit,
            base_url,
            ..
        } = write;
        let notice = self
            .site
            .views
            .text_with(
                "en",
                DONE,
                &[
                    ("success", success.to_string()),
                    ("total", total.to_string()),
                    ("failed", failed.to_string()),
                ],
            )
            .map_err(|why| why.to_string())?;
        visit.set_flash("notice", notice);
        visit
            .redirect(&self.site, &format!("{base_url}/admin/cv_generations"))
            .ok_or_else(|| "redirect".to_string())
    }

    /// One `find_each` batch: the rows past `after`, in id order.
    async fn batch(&self, after: i64) -> Result<Vec<GenerationRow>, sqlx::Error> {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT id, user_id, resume_id, metadata::text AS metadata {SCOPE} \
             AND cv_generations.id > $1 ORDER BY cv_generations.id LIMIT $2"
        )))
        .bind(after)
        .bind(BATCH)
        .fetch_all(&self.writer)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| GenerationRow {
                id: r.get("id"),
                user_id: r.get("user_id"),
                resume_id: r.get("resume_id"),
                metadata: r.get("metadata"),
            })
            .collect())
    }

    /// `redraw` up to `PdfRenderer#call`, without the drawing: `Err` for a row Rust does not
    /// redraw as Rails would.
    async fn verdict(&self, row: &GenerationRow) -> Result<Verdict, String> {
        let id = row.id;
        let metadata = ruby_object(row.metadata.as_deref())
            .ok_or_else(|| format!("CvGeneration {id}: metadata Ruby may read otherwise"))?;
        let generated = match metadata.get("generated_data") {
            None => return Ok(Verdict::Skip),
            Some(value) if blank(value) => return Ok(Verdict::Skip),
            Some(Json::Object(generated)) => generated,
            Some(_) => return Err(format!("CvGeneration {id}: generated data that is no hash")),
        };
        let Some(resume_id) = row.resume_id else {
            return Ok(Verdict::Skip);
        };
        let saved = saved_resume(&self.writer, resume_id, None)
            .await
            .map_err(|f| f.message)?;
        let Some(saved) = saved else {
            return Ok(Verdict::Skip);
        };
        if saved.user_id != Some(row.user_id) {
            return Ok(Verdict::Skip);
        }
        let data = data(generated).map_err(|why| format!("CvGeneration {id}: {why}"))?;
        // `AtsTemplatePdfService.normalize_template_key(metadata["ats_template"])`: `to_s`, and
        // the default for a key no template has.
        let template = match metadata.get("ats_template") {
            Some(Json::String(key)) => cv_pdf::template(key).key,
            _ => cv_pdf::template("").key,
        };
        let filename = pdf_filename(saved.resume.complete_name.as_deref())
            .ok_or_else(|| format!("CvGeneration {id}: a name parameterize transliterates"))?;
        Ok(Verdict::Draw(Box::new(Drawing {
            resume: saved.resume,
            data,
            template,
            filename,
        })))
    }

    /// `redraw`: `Ok(true)` stored, `Ok(false)` not, `Err` what Rails' `rescue` logs.
    async fn redraw_row(&self, redraw: &Redraw, row: &GenerationRow) -> Result<bool, String> {
        let Verdict::Draw(drawing) = self.verdict(row).await? else {
            return Ok(false);
        };
        let Drawing {
            resume,
            data,
            template,
            filename,
        } = *drawing;
        let pdf = cv_pdf::render(&redraw.fonts, template, &resume, &data).map_err(|why| why.0)?;
        write_pdf(&redraw.root, &pdf).map_err(|f| f.message)?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let pdf_metadata = [
            ("ats_template", Json::from(template)),
            ("pdf_generated", Json::Bool(true)),
            ("pdf_filename", Json::from(filename)),
            ("pdf_size", Json::from(pdf.len())),
            ("pdf_data", Json::from(encode64(&pdf))),
            ("pdf_version", Json::from(PDF_VERSION)),
            ("pdf_generated_at", Json::from(now)),
        ];

        // `with_lock`: the row again, locked; `next false unless cv_gen.completed?`.
        let mut tx = self.writer.begin().await.map_err(|e| e.to_string())?;
        let locked = sqlx::query(
            "SELECT status, metadata::text AS metadata FROM cv_generations \
             WHERE cv_generations.id = $1 LIMIT 1 FOR UPDATE",
        )
        .bind(row.id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Couldn't find CvGeneration with 'id'={}", row.id))?;
        let status: Option<String> = locked.get("status");
        if status.as_deref() != Some("completed") {
            tx.commit().await.map_err(|e| e.to_string())?;
            return Ok(false);
        }
        let mut metadata = ruby_object(locked.get::<Option<String>, _>("metadata").as_deref())
            .ok_or("metadata Rust does not merge as Ruby")?;
        // `metadata.except("pdf_error").merge(pdf_metadata)`: the kept keys in place, new ones
        // appended.
        metadata.retain(|key, _| key != "pdf_error");
        for (key, value) in pdf_metadata {
            metadata.insert(key.into(), value);
        }
        sqlx::query(
            "UPDATE cv_generations SET metadata = $2::json, updated_at = $3::timestamp \
             WHERE cv_generations.id = $1",
        )
        .bind(row.id)
        .bind(json_column(&Json::Object(metadata)))
        .bind(timestamp(SystemTime::now()))
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        tx.commit().await.map_err(|e| e.to_string())?;
        Ok(true)
    }
}

/// What the `json` column stores: `ActiveRecord::Type::Json#serialize` is
/// `ActiveSupport::JSON::Encoding.encode_without_escape` (no HTML or U+2028/U+2029 escapes, strings
/// as serde_json escapes them), floats as `Float#to_s` spells them (`numbers_read_alike` lets
/// through only those the json gem spells alike).
fn json_column(value: &Json) -> String {
    let mut out = String::new();
    write_column(value, &mut out);
    out
}

fn write_column(value: &Json, out: &mut String) {
    match value {
        Json::Number(n) if n.is_f64() => {
            out.push_str(&as_json::ruby_float(n.as_f64().unwrap_or(0.0)))
        }
        Json::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_column(item, out);
            }
            out.push(']');
        }
        Json::Object(map) => {
            out.push('{');
            for (i, (key, item)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Json::from(key.as_str()).to_string());
                out.push(':');
                write_column(item, out);
            }
            out.push('}');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// `ActiveRecord::Type::Json#deserialize` of the column as a hash Rust writes back as Ruby
/// would: `None` for one that is not a hash, nests past `max_nesting`, or holds a number serde_json
/// reads otherwise than Ruby (an integer past 64 bits, a float it rounds differently).
fn ruby_object(text: Option<&str>) -> Option<Map<String, Json>> {
    let text = text?;
    if !numbers_read_alike(text) {
        return None;
    }
    let Json::Object(map) = serde_json::from_str::<Json>(text).ok()? else {
        return None;
    };
    (depth(&Json::Object(map.clone())) <= MAX_NESTING).then_some(map)
}

fn depth(value: &Json) -> usize {
    match value {
        Json::Array(items) => 1 + items.iter().map(depth).max().unwrap_or(0),
        Json::Object(map) => 1 + map.values().map(depth).max().unwrap_or(0),
        _ => 0,
    }
}

/// Every number outside the strings of a JSON text reads and writes back as Ruby's: an integer
/// within 64 bits, a float serde_json rounds as `Float()` (the correctly rounded `str::parse`)
/// does and `Float#to_s` spells without an exponent (the json gem spells some of those otherwise:
/// `1e+15` for `1.0e+15`, `0.00001` for `1.0e-05`).
fn numbers_read_alike(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut in_string = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            match b {
                b'\\' => i += 1,
                b'"' => in_string = false,
                _ => {}
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_string = true;
            i += 1;
            continue;
        }
        if b == b'-' || b.is_ascii_digit() {
            let start = i;
            while i < bytes.len()
                && matches!(bytes[i], b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E')
            {
                i += 1;
            }
            let token = &text[start..i];
            let float = token.contains(['.', 'e', 'E']);
            let alike = if float {
                match (serde_json::from_str::<f64>(token), token.parse::<f64>()) {
                    (Ok(serde), Ok(exact)) => {
                        serde.to_bits() == exact.to_bits()
                            && !as_json::ruby_float(exact).contains('e')
                    }
                    _ => false,
                }
            } else {
                token.parse::<i64>().is_ok() || token.parse::<u64>().is_ok()
            };
            if !alike {
                return false;
            }
            continue;
        }
        i += 1;
    }
    true
}

/// `blank?` of a parsed JSON value.
fn blank(value: &Json) -> bool {
    match value {
        Json::Null | Json::Bool(false) => true,
        Json::String(s) => cv_pdf::text::blank(s),
        Json::Array(items) => items.is_empty(),
        Json::Object(map) => map.is_empty(),
        _ => false,
    }
}

/// `PdfRenderer#normalize` and what the templates read of it, for data Ruby reads without
/// raising: each list `nil` or a list of hashes, each text `nil` or a string. Anything else (a
/// `TypeError` in the renderer, a number's `to_s`) is left to Rails.
fn data(generated: &Map<String, Json>) -> Result<Data, String> {
    // `normalize` reads each work experience as a hash; the templates draw the résumé's own.
    list(generated, "work_experiences")?;
    let text = |item: &Map<String, Json>, key: &str| -> Result<Option<String>, String> {
        match item.get(key) {
            None | Some(Json::Null) => Ok(None),
            Some(Json::String(s)) => Ok(Some(s.clone())),
            Some(_) => Err(format!("a {key} that is not a string")),
        }
    };
    Ok(Data {
        professional_summary: text(generated, "professional_summary")?,
        educations: list(generated, "educations")?
            .iter()
            .map(|e| {
                Ok(Education {
                    degree: text(e, "degree")?,
                    institution: text(e, "institution")?,
                    start_date: text(e, "start_date")?,
                    end_date: text(e, "end_date")?,
                })
            })
            .collect::<Result<_, String>>()?,
        skills: list(generated, "skills")?
            .iter()
            .map(|s| {
                Ok(Skill {
                    category: text(s, "category")?,
                    details: text(s, "details")?,
                })
            })
            .collect::<Result<_, String>>()?,
        certifications: list(generated, "certifications")?
            .iter()
            .map(|c| {
                Ok(Certification {
                    name: text(c, "name")?,
                    organization: text(c, "organization")?,
                    date: text(c, "date")?,
                })
            })
            .collect::<Result<_, String>>()?,
        languages: list(generated, "languages")?
            .iter()
            .map(|l| {
                Ok(Language {
                    language: text(l, "language")?,
                    proficiency: text(l, "proficiency")?,
                })
            })
            .collect::<Result<_, String>>()?,
    })
}

/// `Array(data[key])` of hashes.
fn list<'a>(data: &'a Map<String, Json>, key: &str) -> Result<Vec<&'a Map<String, Json>>, String> {
    match data.get(key) {
        None | Some(Json::Null) => Ok(Vec::new()),
        Some(Json::Array(items)) => items
            .iter()
            .map(|item| match item {
                Json::Object(map) => Ok(map),
                _ => Err(format!("{key} holding something other than hashes")),
            })
            .collect(),
        Some(_) => Err(format!("{key} that is not a list")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_numbers_as_ruby_or_declines() {
        assert!(numbers_read_alike(
            r#"{"a":1,"b":-2.5,"c":"1e999","d":[0.1,1e14,0.0001]}"#
        ));
        assert!(!numbers_read_alike(r#"{"a":1e15}"#));
        assert!(!numbers_read_alike(r#"{"a":0.00001}"#));
        assert!(!numbers_read_alike(r#"{"a":123456789012345678901234}"#));
        assert!(!numbers_read_alike(r#"{"a":1e999}"#));
        assert!(numbers_read_alike(r#"{"a":"\"12345678901234567890123\""}"#));
        assert!(ruby_object(Some(r#"[1]"#)).is_none());
        assert!(
            ruby_object(Some(&format!(
                "{{\"a\":{}1{}}}",
                "[".repeat(100),
                "]".repeat(100)
            )))
            .is_none()
        );
        assert!(
            ruby_object(Some(&format!(
                "{{\"a\":{}1{}}}",
                "[".repeat(99),
                "]".repeat(99)
            )))
            .is_some()
        );
    }

    #[test]
    fn writes_the_column_as_active_record_does() {
        // `encode_without_escape`, checked against Rails 8.1 and json 2.18.
        let value: Json = serde_json::from_str(
            r#"{"notes":"<b>&</b> \u2028 \n \u0001","t":0.7,"n":100.0,"i":12,"big":123456789012345.0,"x":[null,true,{}]}"#,
        )
        .unwrap();
        assert_eq!(
            json_column(&value),
            "{\"notes\":\"<b>&</b> \u{2028} \\n \\u0001\",\"t\":0.7,\"n\":100.0,\"i\":12,\"big\":123456789012345.0,\"x\":[null,true,{}]}"
        );
    }

    #[test]
    fn reads_generated_data_as_the_renderer_does() {
        let generated: Map<String, Json> = serde_json::from_str(
            r#"{"professional_summary":"Hi","work_experiences":[{"description":"a"}],
                "skills":[{"category":"Tech","details":"Rust","names":["Rust"]}],
                "educations":null,"languages":[{"language":"Arabic","proficiency":null}]}"#,
        )
        .unwrap();
        let data = data(&generated).unwrap();
        assert_eq!(data.professional_summary.as_deref(), Some("Hi"));
        assert_eq!(data.skills[0].details.as_deref(), Some("Rust"));
        assert!(data.educations.is_empty() && data.certifications.is_empty());
        assert_eq!(data.languages[0].proficiency, None);
        for bad in [
            r#"{"skills":{"category":"x"}}"#,
            r#"{"skills":["Rust"]}"#,
            r#"{"work_experiences":["x"]}"#,
            r#"{"educations":[{"degree":5}]}"#,
            r#"{"professional_summary":["x"]}"#,
        ] {
            let generated: Map<String, Json> = serde_json::from_str(bad).unwrap();
            assert!(data_fails(&generated), "{bad}");
        }
        assert!(blank(&Json::from("  ")) && blank(&Json::Object(Map::new())));
        assert!(!blank(&Json::from(0)));
    }

    fn data_fails(generated: &Map<String, Json>) -> bool {
        data(generated).is_err()
    }

    #[test]
    fn copies_what_rails_declares() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
        let read = |path: &str| {
            std::fs::read_to_string(format!("{root}/{path}")).expect("the Rails source")
        };
        let controller = read("packs/admin/app/controllers/admin/cv_generations_controller.rb");
        for line in [
            "result = CvGenerationPdfRegenerator.call",
            "redirect_to admin_cv_generations_path,",
            "notice: t(\"admin.cv_generations.regenerate_all_pdfs.done\",",
            "**result.slice(:success, :total, :failed), locale: I18n.default_locale)",
        ] {
            assert!(
                controller.contains(line),
                "cv_generations_controller.rb: {line}"
            );
        }
        let regenerator = read("packs/ai_tools/app/services/cv_generation_pdf_regenerator.rb");
        for line in [
            "cv_generations = CvGeneration.ai_generated",
            ".where(status: \"completed\")",
            ".where(\"metadata->>'pdf_generated' = 'true'\")",
            "total = cv_generations.count",
            "cv_generations.find_each do |cv_gen|",
            "generated_data = cv_gen.metadata&.dig(\"generated_data\")",
            "return false if generated_data.blank? || resume.nil? || resume.user_id != cv_gen.user_id",
            "pdf_metadata = CvGenerator::PdfRenderer.new(resume, cv_gen.metadata[\"ats_template\"]).call(generated_data)",
            "next false unless cv_gen.completed?",
            "cv_gen.update_columns(metadata: cv_gen.metadata.except(\"pdf_error\").merge(pdf_metadata), updated_at: Time.current)",
            "{ total: total, success: success, failed: failed }",
        ] {
            assert!(
                regenerator.contains(line),
                "cv_generation_pdf_regenerator.rb: {line}"
            );
        }
        let renderer = read("packs/ai_tools/app/services/cv_generator/pdf_renderer.rb");
        for line in [
            "VERSION = \"2.2\"",
            "\"ats_template\" => @template_key,",
            "\"pdf_generated\" => true,",
            "\"pdf_filename\" => result[:filename],",
            "\"pdf_size\" => pdf.bytesize,",
            "\"pdf_data\" => Base64.encode64(pdf),",
            "\"pdf_version\" => VERSION,",
            "\"pdf_generated_at\" => Time.now.to_i",
            "Array(data[:work_experiences]).each do |exp|",
        ] {
            assert!(renderer.contains(line), "pdf_renderer.rb: {line}");
        }
        let routes = read("config/routes.rb");
        assert!(routes.contains("    resources :cv_generations do\n      collection do\n        post :regenerate_all_pdfs"));
    }
}
