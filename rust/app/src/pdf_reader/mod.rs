//! The text the `pdf-reader` gem (2.16.0, Gemfile.lock) gives a PDF, ported to Rust file by file,
//! for the uploads that read one before they save a row: `CvPdfImportService` (CV import) and
//! `LinkedinPdfParserService` (CV analysis).
//!
//! The port follows Ruby's code path for path, including its quirks, and answers only when it is
//! sure Ruby would give the same text: anything Ruby would raise on, convert loosely (`to_f` on a
//! name, `to_i` on a reference), leave to an unstable sort, or read with a part Rust does not
//! port (encryption, ASCII85/LZW/RunLength/TIFF filters, gzip or damaged zlib streams, widths from
//! an embedded TrueType program, a `Bignum`) is [`Unsupported`], and the upload goes to Rails.
//! The tests compare the two on every fixture PDF (rust/fixtures/pdf_text/expected.json, Ruby's).

mod buffer;
mod filter;
mod font;
mod num;
mod objects;
mod page;
mod parser;

use objects::Objects;
use page::Page;

/// Why Rust leaves a PDF to Rails (for logs and tests).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unsupported(pub &'static str);

pub type R<T> = Result<T, Unsupported>;

/// `LinkedinPdfParserService::MAX_PAGES` and `MAX_TEXT_CHARS` (shared by `CvPdfImportService`).
const MAX_PAGES: usize = 20;
const MAX_TEXT_CHARS: usize = 60_000;

/// `PDF::Reader.new(file)` and its pages.
struct Reader<'a> {
    objects: Objects<'a>,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> R<Self> {
        Ok(Reader {
            objects: Objects::new(data)?,
        })
    }

    /// `page_count`.
    fn page_count(&self) -> R<i64> {
        let root = self
            .objects
            .deref_hash(&self.objects.trailer.at(b"Root"))?
            .unwrap_or_default();
        let pages = self
            .objects
            .deref_hash(&root.at(b"Pages"))?
            .ok_or(Unsupported("Pages structure is missing"))?;
        Ok(self
            .objects
            .deref_integer(&pages.at(b"Count"))?
            .unwrap_or(0))
    }

    /// `pages`: every page built (each must be there), as Ruby builds them all.
    fn pages(&self) -> R<Vec<Page<'_, 'a>>> {
        let count = self.page_count()?;
        if count <= 0 {
            return Ok(Vec::new());
        }
        if count > 100_000 {
            return Err(Unsupported("too many pages"));
        }
        (1..=count as usize)
            .map(|num| Page::new(&self.objects, num))
            .collect()
    }
}

/// `String#blank?` (`/\A[[:space:]]*\z/`).
fn blank(text: &str) -> bool {
    text.chars().all(char::is_whitespace)
}

/// Ruby's `String#strip` (ASCII white space and NUL).
fn strip(text: &str) -> &str {
    text.trim_matches(|c: char| matches!(c, '\0' | '\t' | '\n' | '\x0b' | '\x0c' | '\r' | ' '))
}

/// `clean_text`, then `[0, MAX_TEXT_CHARS]`.
fn clean_text(text: &str) -> String {
    let text = text.replace('\0', "");
    // `gsub(/[^\S\n]+/, " ")`: Ruby's `\s` is `[ \t\n\v\f\r]`.
    let mut spaced = String::with_capacity(text.len());
    let mut in_space = false;
    for c in text.chars() {
        if matches!(c, ' ' | '\t' | '\x0b' | '\x0c' | '\r') {
            if !in_space {
                spaced.push(' ');
                in_space = true;
            }
        } else {
            spaced.push(c);
            in_space = false;
        }
    }
    // `gsub(/\n{3,}/, "\n\n")`.
    let mut squeezed = String::with_capacity(spaced.len());
    let mut newlines = 0;
    for c in spaced.chars() {
        if c == '\n' {
            newlines += 1;
            if newlines <= 2 {
                squeezed.push('\n');
            }
        } else {
            newlines = 0;
            squeezed.push(c);
        }
    }
    // `lines.map(&:strip).join("\n")`, then `strip`.
    let lines: Vec<&str> = squeezed.split_inclusive('\n').map(strip).collect();
    let joined = lines.join("\n");
    strip(&joined).chars().take(MAX_TEXT_CHARS).collect()
}

/// The pages' texts as both services gather them: the first `MAX_PAGES`, stopping once past
/// `MAX_TEXT_CHARS`; `present_only` keeps only pages with text (`CvPdfImportService`).
fn page_texts(data: &[u8], present_only: bool) -> R<Option<String>> {
    let reader = Reader::new(data)?;
    let pages = reader.pages()?;
    if present_only && pages.is_empty() {
        // `CorruptedFileError`: Rails answers.
        return Ok(None);
    }
    let mut texts: Vec<String> = Vec::new();
    let mut length = 0;
    for page in pages.iter().take(MAX_PAGES) {
        let text = page.text()?;
        if !present_only || !blank(&text) {
            length += text.chars().count();
            texts.push(text);
        }
        if length > MAX_TEXT_CHARS {
            break;
        }
    }
    Ok(Some(texts.join("\n\n")))
}

/// `LinkedinPdfParserService#parse`.
pub fn analysis_text(data: &[u8]) -> R<String> {
    analysis(data).map(|analysis| analysis.text)
}

/// `LinkedinPdfParserService#parse`'s text, and its encoding.
pub struct Analysis {
    pub text: String,
    /// The text is `US-ASCII`, not UTF-8: `clean_text`'s `text.lines.map(&:strip).join("\n")`
    /// joins no lines when nothing but NULs came out of the pages.
    pub us_ascii: bool,
}

/// `LinkedinPdfParserService#parse`, with the text's encoding.
pub fn analysis(data: &[u8]) -> R<Analysis> {
    let raw = page_texts(data, false)?.unwrap_or_default();
    Ok(Analysis {
        us_ascii: raw.chars().all(|c| c == '\0'),
        text: clean_text(&raw),
    })
}

/// `CvPdfImportService#parse`'s answer when it raises nothing.
pub struct Import {
    pub text: String,
    /// `en`, `ar`, `mixed` or `unknown`.
    pub language: &'static str,
}

/// `CvPdfImportService#parse`. `Ok(None)` where it raises `CorruptedFileError` (no pages, no
/// text), which Rails answers.
pub fn import_text(data: &[u8]) -> R<Option<Import>> {
    let Some(raw) = page_texts(data, true)? else {
        return Ok(None);
    };
    if strip(&raw).is_empty() {
        return Ok(None);
    }
    let text = clean_text(&raw);
    let language = detect_language(&text);
    Ok(Some(Import { text, language }))
}

/// The `PDF::Reader::MalformedPDFError` messages Rust raises where pdf-reader raises them, with
/// the same text (`Buffer#find_first_xref_offset`, the first thing `PDF::Reader.new` reads): what
/// the services' `rescue PDF::Reader::MalformedPDFError => e` print as `e.message`. Any other
/// `Unsupported` is Rust's own word, not Ruby's message.
pub fn malformed_message(why: Unsupported) -> Option<&'static str> {
    const MALFORMED: [&str; 2] = [
        "PDF does not contain EOF marker",
        "PDF EOF marker does not follow offset",
    ];
    MALFORMED.contains(&why.0).then_some(why.0)
}

/// What `CvPdfImportService#parse` ends with: the text, or the `CorruptedFileError` it raises.
pub enum ImportOutcome {
    Parsed(Import),
    /// `reader.pages.empty?`: "الملف فارغ أو تالف".
    NoPages,
    /// No page has text: "لم نتمكن من استخراج النص من الملف...".
    NoText,
    /// `MalformedPDFError` (`malformed_message`): "الملف تالف أو محمي: #{e.message}".
    Malformed(&'static str),
}

/// `CvPdfImportService#parse`, also where it raises `CorruptedFileError`. `Err` for what Rust does
/// not read as Ruby does.
pub fn import_outcome(data: &[u8]) -> R<ImportOutcome> {
    let raw = match page_texts(data, true) {
        Ok(Some(raw)) => raw,
        Ok(None) => return Ok(ImportOutcome::NoPages),
        Err(why) => {
            return malformed_message(why)
                .map(ImportOutcome::Malformed)
                .ok_or(why);
        }
    };
    if strip(&raw).is_empty() {
        return Ok(ImportOutcome::NoText);
    }
    let text = clean_text(&raw);
    let language = detect_language(&text);
    Ok(ImportOutcome::Parsed(Import { text, language }))
}

/// `CvPdfImportService#detect_language`.
fn detect_language(text: &str) -> &'static str {
    if blank(text) {
        return "unknown";
    }
    let arabic = text
        .chars()
        .filter(|c| matches!(u32::from(*c), 0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF))
        .count();
    let latin = text.chars().filter(char::is_ascii_alphabetic).count();
    let total = arabic + latin;
    if total == 0 {
        return "unknown";
    }
    let ratio = arabic as f64 / total as f64;
    if ratio > 0.3 {
        "ar"
    } else if ratio > 0.1 {
        "mixed"
    } else {
        "en"
    }
}

#[cfg(test)]
mod tests;
