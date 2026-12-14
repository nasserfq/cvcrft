//! The Ruby string handling the PDF services apply before drawing: `PdfText.sanitize`,
//! `blank?`/`presence`, `ProfessionalSummaryText.normalize` and the responsibility lists.
//!
//! Rust draws only text `PdfText.sanitize` leaves as it is apart from tabs: Windows-1252
//! characters (what the embedded font is asked to draw). Anything else (Arabic, emoji, `Ł`, a
//! soft hyphen, control characters) `sanitize` folds or drops through Unicode tables and
//! `I18n.transliterate`, and the PDF is left to Rails.

use serde_json::Value as Json;

use super::prawn::{Result, Unsupported, ruby_strip};

/// The Windows-1252 characters above Latin-1's ASCII range that are not in Latin-1.
const CP1252_EXTRA: &str = "€‚ƒ„…†‡ˆ‰Š‹ŒŽ‘’“”•–—˜™š›œžŸ";

/// A character Prawn draws as itself here: printable Windows-1252, or a newline. Soft hyphens
/// (Prawn hyphenates at them) and control characters are not.
fn drawable_char(ch: char) -> bool {
    matches!(ch, '\n' | ' '..='~' | '\u{a0}'..='\u{ff}') && ch != '\u{ad}'
        || CP1252_EXTRA.contains(ch)
}

/// `PdfText.sanitize(value)` for text it keeps: tabs become spaces. `Err` for anything else.
pub fn drawable(text: &str) -> Result<String> {
    let text = text.replace('\t', " ");
    match text.chars().find(|ch| !drawable_char(*ch)) {
        None => Ok(text),
        Some(ch) => Err(Unsupported(format!("U+{:04X} in the text", u32::from(ch)))),
    }
}

/// `blank?` of a string: empty or Unicode white space only (`/\A[[:space:]]*\z/`).
pub fn blank(text: &str) -> bool {
    text.chars().all(char::is_whitespace)
}

/// `value.presence` of an optional string.
pub fn presence(text: Option<&str>) -> Option<&str> {
    text.filter(|t| !blank(t))
}

/// `ProfessionalSummaryText.normalize(text)`.
pub fn normalize_summary(text: Option<&str>) -> Result<Option<String>> {
    let Some(text) = presence(text) else {
        return Ok(None);
    };
    let mut value = ruby_strip(text).to_string();
    if let Some(inner) = markdown_fence(&value) {
        value = inner;
    }
    if value.starts_with('{') || value.starts_with('[') {
        // `extract_from_json_object`: what JSON.parse makes of it decides; left to Rails.
        return Err(Unsupported("a summary that may be JSON".into()));
    }
    Ok(Some(value))
}

/// `text.match(/\A```(?:json)?\s*(.*?)\s*```\z/m)&.[](1)&.strip`.
fn markdown_fence(text: &str) -> Option<String> {
    if text.len() < 6 || !text.starts_with("```") || !text.ends_with("```") {
        return None;
    }
    let inner = &text[3..text.len() - 3];
    let inner = inner.strip_prefix("json").unwrap_or(inner);
    let ascii_space = |ch: char| matches!(ch, ' ' | '\t' | '\n' | '\r' | '\u{b}' | '\u{c}');
    Some(ruby_strip(inner.trim_matches(ascii_space)).to_string())
}

/// What `JSON.parse(text)` gives, when serde is sure to agree with the json gem: `Ok(None)` when
/// both refuse it.
fn ruby_json(text: &str) -> Result<Option<Json>> {
    match serde_json::from_str::<Json>(text) {
        Ok(value) => Ok(Some(value)),
        // The json gem reads comments and escapes in its own ways; anything else serde refuses,
        // so does it.
        Err(_) if text.contains('/') || text.contains("\\u") => {
            Err(Unsupported("text the json gem may read otherwise".into()))
        }
        Err(_) => Ok(None),
    }
}

/// The strings of a JSON array, nulls as `""` (`to_s`). `Err` for any other element.
fn strings(items: &[Json]) -> Result<Vec<String>> {
    items
        .iter()
        .map(|item| match item {
            Json::String(text) => Ok(text.clone()),
            Json::Null => Ok(String::new()),
            _ => Err(Unsupported("a responsibility that is not a string".into())),
        })
        .collect()
}

/// `raw.split("\n").map(&:strip).reject(&:blank?)`.
pub fn lines(raw: &str) -> Vec<String> {
    raw.split('\n')
        .map(|line| ruby_strip(line).to_string())
        .filter(|line| !blank(line))
        .collect()
}

/// `AtsTemplatePdfService.normalize_responsibilities` of the `responsibilities` column.
pub fn responsibilities(raw: Option<&str>) -> Result<Vec<String>> {
    let Some(raw) = raw.filter(|raw| !blank(raw)) else {
        return Ok(Vec::new());
    };
    if let Some(Json::Array(items)) = ruby_json(raw)? {
        return Ok(strings(&items)?
            .iter()
            .map(|item| ruby_strip(item).to_string())
            .filter(|item| !blank(item))
            .collect());
    }
    Ok(lines(raw))
}

/// The legacy generator's list (`AtsPdfGenerator`): the parsed array as it is, or the lines when
/// it is not JSON. JSON that is not an array makes Ruby raise; that is left to Rails.
pub fn legacy_responsibilities(raw: Option<&str>) -> Result<Vec<String>> {
    let Some(raw) = raw.filter(|raw| !blank(raw)) else {
        return Ok(Vec::new());
    };
    match ruby_json(raw)? {
        Some(Json::Array(items)) => strings(&items),
        Some(_) => Err(Unsupported(
            "responsibilities JSON that is not a list".into(),
        )),
        None => Ok(lines(raw)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_windows_1252_only() {
        assert_eq!(drawable("a\tb • é €").unwrap(), "a b • é €");
        assert!(drawable("مرحبا").is_err());
        assert!(drawable("soft\u{ad}hyphen").is_err());
        assert!(drawable("cr\r\n").is_err());
        assert!(drawable("Ł").is_err());
    }

    #[test]
    fn reads_summaries_as_ruby() {
        assert_eq!(
            normalize_summary(Some("  hi \n")).unwrap().as_deref(),
            Some("hi")
        );
        assert_eq!(normalize_summary(Some(" \u{a0} ")).unwrap(), None);
        assert_eq!(
            normalize_summary(Some("```json\n  text here \n```"))
                .unwrap()
                .as_deref(),
            Some("text here")
        );
        assert!(normalize_summary(Some("{\"summary\": \"x\"}")).is_err());
    }

    #[test]
    fn reads_responsibilities_as_ruby() {
        assert_eq!(
            responsibilities(Some("[\" a \", null, \"\", \"b\"]")).unwrap(),
            ["a", "b"]
        );
        assert_eq!(
            responsibilities(Some(" one\n\n two \n")).unwrap(),
            ["one", "two"]
        );
        assert_eq!(
            responsibilities(Some("\"just text\"")).unwrap(),
            ["\"just text\""]
        );
        assert!(legacy_responsibilities(Some("\"just text\"")).is_err());
        assert_eq!(
            legacy_responsibilities(Some("[\" a \", null]")).unwrap(),
            [" a ", ""]
        );
        assert!(responsibilities(Some("[1, 2]")).is_err());
    }
}
