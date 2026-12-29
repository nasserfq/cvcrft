//! The Ruby string handling the PDF services apply before drawing: `PdfText.sanitize`,
//! `blank?`/`presence`, `ProfessionalSummaryText.normalize` and the responsibility lists.
//!
//! Rust draws Windows-1252 characters (what the embedded font is asked to draw). Anything else
//! (Arabic, emoji, `Ł`) `sanitize` folds or drops through Unicode tables and
//! `I18n.transliterate`; what is left that Prawn would not draw as itself (a soft hyphen, `\r`,
//! form feeds, other control characters) `drawable` folds as Prawn shows it.

use serde_json::Value as Json;

use super::prawn::{Result, ruby_strip};

/// The Windows-1252 characters above Latin-1's ASCII range that are not in Latin-1.
const CP1252_EXTRA: &str = "€‚ƒ„…†‡ˆ‰Š‹ŒŽ‘’“”•–—˜™š›œžŸ";

/// A character Prawn draws as itself here: printable Windows-1252, or a newline. Soft hyphens
/// (Prawn hyphenates at them) and control characters are not.
fn drawable_char(ch: char) -> bool {
    matches!(ch, '\n' | ' '..='~' | '\u{a0}'..='\u{ff}') && ch != '\u{ad}'
        || CP1252_EXTRA.contains(ch)
}

/// `PdfText.sanitize(value)`, then what Prawn shows of the rest: `\r\n` and `\r` break the line,
/// a form feed or vertical tab is a space, a soft hyphen (an invisible break point) and any
/// other control character draw nothing. Never `Err`.
pub fn drawable(text: &str) -> Result<String> {
    let text = sanitize(text);
    if text.chars().all(drawable_char) {
        return Ok(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                chars.next_if_eq(&'\n');
                out.push('\n');
            }
            '\u{b}' | '\u{c}' => out.push(' '),
            ch if drawable_char(ch) => out.push(ch),
            _ => {}
        }
    }
    Ok(out)
}

/// `PdfText::REPLACEMENTS`, for characters Windows-1252 lacks.
const REPLACEMENTS: [(char, &str); 40] = [
    ('Ł', "L"),
    ('ł', "l"),
    ('ı', "i"),
    ('İ', "I"),
    ('ß', "ss"),
    ('→', "->"),
    ('⇒', "=>"),
    ('⟶', "->"),
    ('←', "<-"),
    ('⇐', "<="),
    ('↔', "<->"),
    ('✓', "-"),
    ('✔', "-"),
    ('☑', "-"),
    ('✗', "-"),
    ('✘', "-"),
    ('◦', "-"),
    ('▪', "-"),
    ('▫', "-"),
    ('▸', "-"),
    ('►', "-"),
    ('▶', "-"),
    ('●', "-"),
    ('○', "-"),
    ('■', "-"),
    ('□', "-"),
    ('◆', "-"),
    ('◇', "-"),
    ('⁃', "-"),
    ('∙', "-"),
    ('‐', "-"),
    ('‑', "-"),
    ('‒', "-"),
    ('―', "-"),
    ('−', "-"),
    ('′', "'"),
    ('″', "\""),
    ('‛', "'"),
    ('‟', "\""),
    ('\u{2028}', "\n"),
];

/// `PdfText.encodable?` of one character: Ruby's Windows-1252 has it (ASCII, Latin-1's upper
/// half, the 27 extra punctuation and letters).
fn encodable(ch: char) -> bool {
    ch.is_ascii() || ('\u{a0}'..='\u{ff}').contains(&ch) || CP1252_EXTRA.contains(ch)
}

/// `PdfText.sanitize(value)`: NFC, tabs as spaces, and when Windows-1252 cannot hold it all, the
/// spaces it lacks as plain ones and each character through `replace`.
pub fn sanitize(text: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let text: String = text.nfc().collect::<String>().replace('\t', " ");
    if text.chars().all(encodable) {
        return text;
    }
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        let ch = if matches!(
            ch,
            '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
        ) {
            ' '
        } else {
            ch
        };
        replace(ch, &mut out);
    }
    out
}

/// `PdfText.replace(char)`: itself, a replacement, its NFKC fold (each part replaced),
/// `I18n.transliterate(char, replacement: "")`, or itself without combining marks, else nothing.
fn replace(ch: char, out: &mut String) {
    use unicode_normalization::UnicodeNormalization;
    use unicode_normalization::char::is_combining_mark;
    if encodable(ch) {
        out.push(ch);
        return;
    }
    if ch == '\u{2029}' {
        out.push('\n');
        return;
    }
    if let Some((_, to)) = REPLACEMENTS.iter().find(|(from, _)| *from == ch) {
        out.push_str(to);
        return;
    }
    let one = ch.to_string();
    let folded: String = one.nfkc().collect();
    if folded != one {
        for part in folded.chars() {
            replace(part, out);
        }
        return;
    }
    let transliterated = crate::units::resume_pdf::transliterate_or_nothing(ch);
    if !blank(transliterated) && transliterated.chars().all(encodable) {
        out.push_str(transliterated);
        return;
    }
    let stripped: String = one.nfd().filter(|c| !is_combining_mark(*c)).collect();
    if !blank(&stripped) && stripped != one && stripped.chars().all(encodable) {
        out.push_str(&stripped);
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
    if (value.starts_with('{') || value.starts_with('['))
        && let Some(Json::Object(fields)) = ruby_json(&value)
    {
        // `extract_from_json_object`: the first present of these keys, else the text as it is.
        let picked = ["english_text", "professional_summary", "summary"]
            .iter()
            .find_map(|key| match fields.get(*key) {
                Some(Json::String(text)) if !blank(text) => Some(text.clone()),
                Some(Json::Null | Json::Bool(false) | Json::String(_)) | None => None,
                Some(Json::Array(items)) if items.is_empty() => None,
                Some(Json::Object(map)) if map.is_empty() => None,
                Some(other) => Some(ruby_to_s(other)),
            });
        if let Some(picked) = picked {
            return Ok(Some(picked));
        }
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

/// What `JSON.parse(text)` gives, as serde reads it; `None` when it is not JSON.
fn ruby_json(text: &str) -> Option<Json> {
    serde_json::from_str::<Json>(text).ok()
}

/// `value.to_s` of a parsed JSON value, close to Ruby's: strings as they are, `nil` empty,
/// numbers and booleans printed, arrays and hashes as JSON text.
pub(crate) fn ruby_to_s(value: &Json) -> String {
    match value {
        Json::String(text) => text.clone(),
        Json::Null => String::new(),
        Json::Bool(flag) => flag.to_string(),
        Json::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

/// `Array(parsed).map(&:to_s)` of a JSON array.
fn strings(items: &[Json]) -> Vec<String> {
    items.iter().map(ruby_to_s).collect()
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
    if let Some(Json::Array(items)) = ruby_json(raw) {
        return Ok(strings(&items)
            .iter()
            .map(|item| ruby_strip(item).to_string())
            .filter(|item| !blank(item))
            .collect());
    }
    Ok(lines(raw))
}

/// The legacy generator's list (`AtsPdfGenerator`): the parsed array as it is, or the lines when
/// it is not JSON. JSON that is not an array made Ruby raise; it is read as lines.
pub fn legacy_responsibilities(raw: Option<&str>) -> Result<Vec<String>> {
    let Some(raw) = raw.filter(|raw| !blank(raw)) else {
        return Ok(Vec::new());
    };
    match ruby_json(raw) {
        Some(Json::Array(items)) => Ok(strings(&items)),
        _ => Ok(lines(raw)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_windows_1252_only() {
        assert_eq!(drawable("a\tb • é €").unwrap(), "a b • é €");
        assert_eq!(drawable("مرحبا Sara").unwrap(), " Sara");
        assert_eq!(drawable("soft\u{ad}hyphen").unwrap(), "softhyphen");
        assert_eq!(drawable("مرحبا").unwrap(), "");
        assert_eq!(drawable("cr\r\nlf\rcr").unwrap(), "cr\nlf\ncr");
        assert_eq!(
            drawable("form\u{c}feed\u{b}tab\u{1}").unwrap(),
            "form feed tab"
        );
        assert_eq!(drawable("Ł").unwrap(), "L");
    }

    #[test]
    fn sanitizes_as_pdf_text_does() {
        // What PdfText.sanitize printed for these (Ruby 3.3.6, i18n 1.14.8).
        assert_eq!(
            sanitize("سيرة Ahmed ﬁ Ｊ ✓ x\u{ad} y\u{1} Łódź\tq — ǅ ① ẞ ő ⁂ ﷺ \u{301}a ᾅ"),
            " Ahmed fi J - x\u{ad} y\u{1} Lódz q — Dž 1 SS o      a "
        );
        assert_eq!(sanitize("a\u{2003}b\u{2029}c ″"), "a b\nc \"");
        assert_eq!(sanitize("plain\ttext é"), "plain text é");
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
        assert_eq!(
            normalize_summary(Some("{\"summary\": \"x\"}"))
                .unwrap()
                .as_deref(),
            Some("x")
        );
        assert_eq!(
            normalize_summary(Some("{\"english_text\": \"\", \"summary\": \"a/b\"}"))
                .unwrap()
                .as_deref(),
            Some("a/b")
        );
        for plain in ["[draft] text", "[1, 2]", "{\"other\": 1}", "{broken"] {
            assert_eq!(
                normalize_summary(Some(plain)).unwrap().as_deref(),
                Some(plain)
            );
        }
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
        assert_eq!(
            legacy_responsibilities(Some("\"just text\"")).unwrap(),
            ["\"just text\""]
        );
        assert_eq!(
            legacy_responsibilities(Some("[\" a \", null]")).unwrap(),
            [" a ", ""]
        );
        assert_eq!(
            responsibilities(Some("[1, 2.5, true, \"a/b\"]")).unwrap(),
            ["1", "2.5", "true", "a/b"]
        );
        assert_eq!(responsibilities(Some("[\"\\u0041\"]")).unwrap(), ["A"]);
    }
}
