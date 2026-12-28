//! CV PDFs drawn in Rust, laid out as the Rails app's Prawn services lay them out
//! (`AtsTemplatePdfService`, `AtsPdfGenerator`): the same pages, the same text in the same
//! order at the same places, in the same embedded font (Liberation Sans, PdfFonts). The bytes
//! differ (object layout, subsetting, compression): the owner's equivalence rule, checked against
//! Prawn's (pdf-reader text runs and pixels) while Rails was there; `draws_what_matched_prawn`
//! pins what matched (rust/fixtures/pdf_render/drawn.json).
//!
//! What Rust does not draw as Prawn would (text `PdfText.sanitize` would change, a date only
//! `Date.parse` reads, roles Ruby's unstable sort may order either way) is `Unsupported`, and the
//! caller leaves the request to Rails. With no Rails, the text is what `sanitize` makes of it
//! and tied roles keep their order (a stable sort, as the recording shows MRI's).

pub mod font;
pub mod load;
pub mod prawn;
pub mod templates;
#[cfg(test)]
mod tests;
pub mod text;
pub mod writer;

pub use font::Fonts;
pub use prawn::Unsupported;
pub use templates::{Data, Resume, template};

/// The PDF of a résumé in a template (`AtsTemplatePdfService.generate_pdf`), its pages counted.
pub fn render(
    fonts: &Fonts,
    key: &str,
    resume: &Resume,
    data: &Data,
) -> Result<Vec<u8>, Unsupported> {
    let template = template(key);
    let mut pdf = prawn::Document::new(fonts, template.config.margin);
    templates::render(&mut pdf, template, resume, data)?;
    writer::write(fonts, &pdf.pages()).map_err(Unsupported)
}
