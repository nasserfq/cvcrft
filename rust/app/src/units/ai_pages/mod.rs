//! The AI tools' signed-in pages and the actions around them, each unit with its own kill switch:
//!
//! - `RUST_ANYTHING_UNIT_CV_ANALYSIS_PAGES`: `GET /cv-analysis` (`CvAnalysesController#new`) and
//!   `GET /cv-analysis/:id` (`#show`, or its processing page) (`analysis`).
//! - `RUST_ANYTHING_UNIT_CV_GENERATION_PAGES`: `CvGenerationsController#index`, `#new`, `#show`,
//!   and Rails' 404 for `edit` and `update`, which the controller does not define (`generations`).
//! - `RUST_ANYTHING_UNIT_RESUME_LIST`: `GET /resumes` in HTML (`ResumesController#index`)
//!   (`resume_list`).
//!
//! Other units already route these paths (`/resumes`, `/cv_generations/{id}/{action}`, ...), so
//! these answer from one layer in front of the router (`wire`): a request they serve never reaches
//! the routes, and every other request goes on to them unchanged. What a unit leaves to Rails
//! goes on the same way.
//!
//! Still Rails': the writes these pages post to (`CvGenerationsController#destroy`, `#save_draft`,
//! `#resume_draft`, `#regenerate` with its inline AI run, `ResumesController#optimize_ats`) and
//! `GET /api/export_pdf`.

pub mod analysis;
pub mod generations;
pub mod resume_list;

use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::Response;
use minijinja::{Environment, Error, ErrorKind, Value};

use super::app_page::AppPage;
use super::html::Site;
use crate::original::Original;
use crate::rails_session::PgUsers;

/// The views these pages render, by their path under `src/templates/`.
pub const TEMPLATES: &[(&str, &str)] = &[
    (
        "cv_analyses/new.html",
        include_str!("../../templates/cv_analyses/new.html"),
    ),
    (
        "cv_analyses/processing.html",
        include_str!("../../templates/cv_analyses/processing.html"),
    ),
    (
        "cv_analyses/show.html",
        include_str!("../../templates/cv_analyses/show.html"),
    ),
    (
        "cv_generations/_status_chip.html",
        include_str!("../../templates/cv_generations/_status_chip.html"),
    ),
    (
        "cv_generations/index.html",
        include_str!("../../templates/cv_generations/index.html"),
    ),
    (
        "cv_generations/_new_head.html",
        include_str!("../../templates/cv_generations/_new_head.html"),
    ),
    (
        "cv_generations/new.html",
        include_str!("../../templates/cv_generations/new.html"),
    ),
    (
        "cv_generations/show.html",
        include_str!("../../templates/cv_generations/show.html"),
    ),
    (
        "resumes/index.html",
        include_str!("../../templates/resumes/index.html"),
    ),
    (
        "resumes/_section_title.html",
        include_str!("../../templates/resumes/_section_title.html"),
    ),
    (
        // shared/_ai_progress.html.erb with its locals in `progress` (views.rs has the locals form).
        "shared/_ai_progress_struct.html",
        include_str!("../../templates/cv_analyses/_ai_progress_struct.html"),
    ),
    (
        "shared/_confirm_dialog.html",
        include_str!("../../templates/shared/_confirm_dialog.html"),
    ),
];

/// The view helpers these pages use, added to the site's templates (`views::Views`).
pub fn register(env: &mut Environment<'static>) {
    // `j` (`escape_javascript`): the result is not `html_safe`, so `<%= %>` escapes it again.
    env.add_filter("j", |text: String| escape_javascript(&text));
    // The hero's word-by-word delay: `(0.1 + i * 0.08).round(2)`, as Ruby prints the float.
    env.add_filter("delay", |index: u32| ruby_float(delay(index)));
    // The views' `svg.call(name, size)`: one icon's paths in the shared outline.
    env.add_function("sr_svg", |paths: String, size: Option<u32>| {
        let size = size.unwrap_or(16);
        Value::from_safe_string(format!(
            "<svg class=\"shrink-0\" width=\"{size}\" height=\"{size}\" viewBox=\"0 0 24 24\" \
             fill=\"none\" stroke=\"currentColor\" stroke-width=\"1.6\" stroke-linecap=\"round\" \
             stroke-linejoin=\"round\" aria-hidden=\"true\">{paths}</svg>"
        ))
    });
    env.add_filter(
        "number_with_delimiter",
        |value: Value| -> Result<String, Error> {
            let number = integer(&value)?;
            Ok(with_delimiter(number))
        },
    );
    env.add_filter(
        "number_to_human_size",
        |value: Value| -> Result<String, Error> { Ok(human_size(integer(&value)?)) },
    );
}

fn integer(value: &Value) -> Result<i64, Error> {
    i64::try_from(value.clone()).map_err(|_| {
        Error::new(
            ErrorKind::InvalidOperation,
            format!("not an integer: {value}"),
        )
    })
}

/// The units that answer from the layer, as their kill switches set them.
pub struct AiPages {
    page: AppPage,
    analysis: Option<analysis::Analysis>,
    generations: Option<generations::Generations>,
    resume_list: bool,
}

/// Adds the layer to `router` (after its fallback, before `trailing_slash`) with each unit on as
/// `on(<its switch>)` says. Units whose files or settings cannot be read stay off, and say why.
pub fn wire(
    router: Router<Original>,
    root: &Path,
    site: Result<Arc<Site>, String>,
    db: PgUsers,
    on: &dyn Fn(&str) -> bool,
) -> Router<Original> {
    let switches = [analysis::SWITCH, generations::SWITCH, resume_list::SWITCH];
    let wanted: Vec<bool> = switches.iter().map(|switch| on(switch)).collect();
    if !wanted.iter().any(|on| *on) {
        return router;
    }
    let vars: Vec<(String, String)> = std::env::vars().collect();
    let loaded = site.and_then(|site| AiPages::load(root, site, db, &vars, &wanted));
    match loaded {
        Ok(pages) => router.layer(axum::middleware::from_fn_with_state(
            Arc::new(pages),
            answer,
        )),
        Err(why) => {
            for (switch, on) in switches.iter().zip(wanted) {
                if on {
                    eprintln!("front door: {switch} off: {why}");
                }
            }
            router
        }
    }
}

impl AiPages {
    fn load(
        root: &Path,
        site: Arc<Site>,
        db: PgUsers,
        vars: &[(String, String)],
        on: &[bool],
    ) -> Result<Self, String> {
        let page = AppPage::load(root, site, db, vars)?;
        let var = |name: &str| vars.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone());
        let analysis = if on[0] {
            Some(analysis::Analysis::load(&page)?)
        } else {
            None
        };
        let generations = if on[1] {
            Some(generations::Generations::load(root, &page, &var)?)
        } else {
            None
        };
        Ok(Self {
            page,
            analysis,
            generations,
            resume_list: on[2],
        })
    }

    /// The response of the unit the request is for, or Rails' when there is none or it leaves
    /// the request to Rails.
    async fn route(&self, req: Request, next: Next) -> Response {
        let path = req.uri().path().to_string();
        let segments: Vec<&str> = path.split('/').skip(1).collect();
        match segments.as_slice() {
            ["cv-analysis"] | ["cv-analysis", _] => match &self.analysis {
                Some(analysis) => analysis.serve(&self.page, req, next).await,
                None => next.run(req).await,
            },
            ["cv_generations", ..] => match &self.generations {
                Some(generations) => generations.serve(&self.page, req, next).await,
                None => next.run(req).await,
            },
            ["resumes"] if self.resume_list => resume_list::serve(&self.page, req, next).await,
            _ => next.run(req).await,
        }
    }
}

async fn answer(State(pages): State<Arc<AiPages>>, req: Request, next: Next) -> Response {
    pages.route(req, next).await
}

/// A Ruby constant's integer as its source writes it: the one line in `file` (under `root`) that
/// holds `before`, the digits right after it, then `after`. Rust reads the value at start so a
/// change in Rails moves both; anything else keeps the unit off.
#[cfg(test)]
pub(crate) fn read_constant(
    root: &Path,
    file: &str,
    before: &str,
    after: &str,
) -> Result<i64, String> {
    let path = root.join(file);
    let source = std::fs::read_to_string(&path).map_err(|e| format!("{file}: {e}"))?;
    let mut found = source.lines().filter_map(|line| {
        let rest = line.split_once(before)?.1;
        let digits = rest.strip_suffix(after).or_else(|| {
            let (value, tail) = rest.split_once(after)?;
            tail.trim_start().starts_with('#').then_some(value)
        })?;
        digits.parse::<i64>().ok()
    });
    match (found.next(), found.next()) {
        (Some(value), None) => Ok(value),
        _ => Err(format!("{file}: no single `{before}<integer>{after}`")),
    }
}

/// ActionView's `escape_javascript`.
pub fn escape_javascript(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.push_str("\\\\"),
            '<' if chars.peek() == Some(&'/') => {
                chars.next();
                out.push_str("<\\/");
            }
            '\r' if chars.peek() == Some(&'\n') => {
                chars.next();
                out.push_str("\\n");
            }
            '\r' | '\n' => out.push_str("\\n"),
            '"' => out.push_str("\\\""),
            '\'' => out.push_str("\\'"),
            '`' => out.push_str("\\`"),
            '$' => out.push_str("\\$"),
            '\u{2028}' => out.push_str("&#x2028;"),
            '\u{2029}' => out.push_str("&#x2029;"),
            c => out.push(c),
        }
    }
    out
}

fn delay(index: u32) -> f64 {
    ((0.1 + f64::from(index) * 0.08) * 100.0).round() / 100.0
}

/// A float as Ruby's `Float#to_s` prints one this size: the shortest digits, and `.0` when whole.
pub fn ruby_float(value: f64) -> String {
    let text = format!("{value}");
    if text.contains('.') {
        text
    } else {
        format!("{text}.0")
    }
}

/// `number_with_delimiter`: `,` between each three digits.
pub fn with_delimiter(number: i64) -> String {
    let digits = number.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    if number < 0 { format!("-{out}") } else { out }
}

/// `number_to_human_size` with Rails' defaults (base 1024, 3 significant digits rounded half up,
/// insignificant zeros stripped) and its English units: the locales here define no
/// `number.human.storage_units`, so Rails falls back to English in both.
pub fn human_size(bytes: i64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if !(1024..i64::MAX).contains(&bytes) {
        let unit = if bytes == 1 { "Byte" } else { "Bytes" };
        return format!("{bytes} {unit}");
    }
    let mut exponent = 0;
    let mut divisor = 1f64;
    while exponent < UNITS.len() && bytes as f64 >= divisor * 1024.0 {
        divisor *= 1024.0;
        exponent += 1;
    }
    let size = bytes as f64 / divisor;
    let digits = size.log10().floor() as i32 + 1;
    let decimals = (3 - digits).max(0) as usize;
    let scale = 10f64.powi(3 - digits);
    let rounded = (size * scale + 1e-9).round() / scale;
    let mut text = format!("{rounded:.decimals$}");
    if text.contains('.') {
        text = text.trim_end_matches('0').trim_end_matches('.').to_string();
    }
    format!("{text} {}", UNITS[exponent - 1])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn javascript_escaped_as_rails_escapes_it() {
        assert_eq!(
            escape_javascript("a'b\"c</d>\r\ne\n$`\\"),
            "a\\'b\\\"c<\\/d>\\ne\\n\\$\\`\\\\"
        );
    }

    #[test]
    fn delays_as_ruby_prints_them() {
        let delays: Vec<String> = (0..7).map(|i| ruby_float(delay(i))).collect();
        assert_eq!(
            delays,
            ["0.1", "0.18", "0.26", "0.34", "0.42", "0.5", "0.58"]
        );
        assert_eq!(ruby_float(1.0), "1.0");
    }

    #[test]
    fn numbers_as_rails_prints_them() {
        assert_eq!(with_delimiter(12_345), "12,345");
        assert_eq!(with_delimiter(999), "999");
        assert_eq!(with_delimiter(1_234_567), "1,234,567");
        assert_eq!(human_size(1), "1 Byte");
        assert_eq!(human_size(999), "999 Bytes");
        assert_eq!(human_size(1024), "1 KB");
        assert_eq!(human_size(123_456), "121 KB");
        assert_eq!(human_size(1_536), "1.5 KB");
        assert_eq!(human_size(2_500_000), "2.38 MB");
        assert_eq!(human_size(1_048_000), "1020 KB");
        assert_eq!(human_size(1_023_999), "1000 KB");
        assert_eq!(human_size(10_239_999), "9.77 MB");
        assert_eq!(human_size(5_000), "4.88 KB");
    }
}
