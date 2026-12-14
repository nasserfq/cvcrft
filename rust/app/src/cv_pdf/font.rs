//! Liberation Sans as Prawn measures it (`Prawn::Fonts::TTF` over ttfunk 1.8): the font PdfFonts
//! registers for every CV PDF (vendor/fonts/liberation-sans, regular and bold).
//!
//! Prawn scales the font's units to 1000 per em and keeps whole numbers where ttfunk does:
//! - ascender, descender, line gap: `Integer(value * 1000 / units_per_em)` (truncated) of OS/2's
//!   typographic values (`ttf.ascent`, nonzero, else hhea's);
//! - a character's width: `Integer(advance * scale)`, truncated; a character the font has no glyph
//!   for measures as glyph 0, and `\n` as 0;
//! - kerning: the first `kern` subtable's pairs, by glyph, scaled but not truncated.

use std::collections::HashMap;
use std::path::Path;

/// The two styles the CV PDFs draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Style {
    Normal,
    Bold,
}

pub const FILES: [(Style, &str); 2] = [
    (
        Style::Normal,
        "vendor/fonts/liberation-sans/LiberationSans-Regular.ttf",
    ),
    (
        Style::Bold,
        "vendor/fonts/liberation-sans/LiberationSans-Bold.ttf",
    ),
];

/// One font file and what Prawn reads from it.
pub struct Font {
    pub data: Vec<u8>,
    /// Glyph id per character (`cmap.unicode.first`), 0 when the font has none.
    glyphs: HashMap<char, u16>,
    /// `Integer(advance * scale)` per glyph.
    widths: Vec<i64>,
    kerning: HashMap<(u16, u16), f64>,
    /// In 1000ths of the size, as Prawn keeps them (`@ascender`, `@descender`, `@line_gap`).
    pub ascender: i64,
    pub descender: i64,
    pub line_gap: i64,
    pub bbox: [i64; 4],
    pub italic_angle: f64,
    pub cap_height: i64,
    pub postscript_name: String,
}

impl Font {
    pub fn load(root: &Path, file: &str) -> Result<Self, String> {
        let path = root.join(file);
        let data = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::parse(data).map_err(|why| format!("{}: {why}", path.display()))
    }

    pub fn parse(data: Vec<u8>) -> Result<Self, String> {
        let face = ttf_parser::Face::parse(&data, 0).map_err(|e| format!("font: {e}"))?;
        let units_per_em = face.units_per_em();
        let scale = 1000.0 / f64::from(units_per_em);
        let tables = face.tables();
        let os2 = tables.os2.ok_or("no OS/2 table")?;
        let pick = |os2: i16, hhea: i16| if os2 != 0 { os2 } else { hhea };
        let ascent = pick(os2.typographic_ascender(), tables.hhea.ascender);
        let descent = pick(os2.typographic_descender(), tables.hhea.descender);
        let line_gap = pick(os2.typographic_line_gap(), tables.hhea.line_gap);
        // `Integer(float)` truncates toward zero.
        let whole = |units: i16| (f64::from(units) * scale).trunc() as i64;

        let count = face.number_of_glyphs();
        let advances: Vec<u16> = (0..count)
            .map(|gid| {
                face.glyph_hor_advance(ttf_parser::GlyphId(gid))
                    .unwrap_or(0)
            })
            .collect();
        let widths = advances
            .into_iter()
            .map(|advance| (f64::from(advance) * scale).trunc() as i64)
            .collect();

        let mut glyphs = HashMap::new();
        let subtable = tables
            .cmap
            .and_then(|cmap| cmap.subtables.into_iter().find(|s| s.is_unicode()))
            .ok_or("no unicode cmap")?;
        subtable.codepoints(|code| {
            if let (Some(ch), Some(gid)) = (char::from_u32(code), subtable.glyph_index(code)) {
                glyphs.insert(ch, gid.0);
            }
        });

        let mut kerning = HashMap::new();
        if let Some(kern) = tables.kern
            && let Some(first) = kern.subtables.into_iter().next()
            && let ttf_parser::kern::Format::Format0(pairs) = first.format
        {
            for pair in pairs.pairs {
                kerning.insert(
                    (pair.left().0, pair.right().0),
                    f64::from(pair.value) * scale,
                );
            }
        }

        let rect = face.global_bounding_box();
        let bbox = [rect.x_min, rect.y_min, rect.x_max, rect.y_max].map(whole);
        let postscript_name = face
            .names()
            .into_iter()
            .find(|name| name.name_id == ttf_parser::name_id::POST_SCRIPT_NAME && name.is_unicode())
            .and_then(|name| name.to_string())
            .ok_or("no PostScript name")?;
        Ok(Self {
            glyphs,
            widths,
            kerning,
            ascender: whole(ascent),
            descender: whole(descent),
            line_gap: whole(line_gap),
            bbox,
            italic_angle: f64::from(face.italic_angle()),
            cap_height: whole(face.capital_height().unwrap_or(ascent)),
            postscript_name,
            data,
        })
    }

    /// The glyph Prawn draws for `ch` (0, `.notdef`, when the font has none).
    pub fn glyph(&self, ch: char) -> u16 {
        self.glyphs.get(&ch).copied().unwrap_or(0)
    }

    /// `character_width_by_code`, in 1000ths of the size.
    fn char_width(&self, ch: char) -> f64 {
        if ch == '\n' {
            return 0.0;
        }
        self.widths
            .get(usize::from(self.glyph(ch)))
            .copied()
            .unwrap_or(0) as f64
    }

    /// A character's width in 1000ths of the size, as Prawn lays it out (the PDF's `/W`).
    pub fn char_units(&self, ch: char) -> i64 {
        self.char_width(ch) as i64
    }

    /// The kerning Prawn applies between two characters, in 1000ths (`kern_pairs_table`, scaled).
    pub fn kern(&self, left: char, right: char) -> Option<f64> {
        self.kerning
            .get(&(self.glyph(left), self.glyph(right)))
            .copied()
    }

    /// `compute_width_of(string, size:, kerning:)`, summed in Ruby's order.
    pub fn width_of(&self, text: &str, size: f64, kerning: bool) -> f64 {
        let scale = size / 1000.0;
        let mut sum = 0.0;
        let mut previous: Option<char> = None;
        for ch in text.chars() {
            if kerning
                && let Some(left) = previous
                && let Some(kern) = self.kern(left, ch)
            {
                // `kern` holds `-kern`, and `compute_width_of` subtracts it.
                sum += kern;
            }
            sum += self.char_width(ch);
            previous = Some(ch);
        }
        sum * scale
    }

    /// The `TJ` array Prawn writes for a string (`kern`): runs of characters and the kerning
    /// between them, negated (in 1000ths of the size).
    pub fn kerned_runs(&self, text: &str) -> Vec<(String, Option<f64>)> {
        let mut runs: Vec<(String, Option<f64>)> = Vec::new();
        let mut previous: Option<char> = None;
        for ch in text.chars() {
            match (previous, runs.last_mut()) {
                (Some(left), Some(last)) => {
                    if let Some(kern) = self.kern(left, ch) {
                        last.1 = Some(-kern);
                        runs.push((ch.to_string(), None));
                    } else {
                        last.0.push(ch);
                    }
                }
                _ => runs.push((ch.to_string(), None)),
            }
            previous = Some(ch);
        }
        runs
    }

    /// `height_at(size)`: ascender, descender and line gap.
    pub fn height_at(&self, size: f64) -> f64 {
        (self.ascender - self.descender + self.line_gap) as f64 / 1000.0 * size
    }

    pub fn ascender_at(&self, size: f64) -> f64 {
        self.ascender as f64 / 1000.0 * size
    }

    /// Positive, as `Prawn::Font#descender` returns it.
    pub fn descender_at(&self, size: f64) -> f64 {
        -self.descender as f64 / 1000.0 * size
    }
}

/// The regular and bold fonts, loaded once.
pub struct Fonts {
    pub normal: Font,
    pub bold: Font,
}

impl Fonts {
    pub fn load(root: &Path) -> Result<Self, String> {
        Ok(Self {
            normal: Font::load(root, FILES[0].1)?,
            bold: Font::load(root, FILES[1].1)?,
        })
    }

    pub fn get(&self, style: Style) -> &Font {
        match style {
            Style::Normal => &self.normal,
            Style::Bold => &self.bold,
        }
    }
}
