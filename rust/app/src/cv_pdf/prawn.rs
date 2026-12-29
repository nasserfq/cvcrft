//! The part of Prawn 2.5 the CV PDFs use, measured and laid out as Prawn does: a LETTER document
//! with one margin, its margin box and stretchy bounding boxes, `text` and `formatted_text` (Prawn's
//! `Text::Formatted::Box`, `LineWrap` and `Arranger`, line by line), `float`, `indent`,
//! `move_down`, `stroke_horizontal_rule`, `fill_rectangle`, page breaks and `go_to_page`.
//!
//! Every position is computed in Ruby's order of operations on the same `f64`s, so lines break
//! where Prawn breaks them and land where Prawn draws them. What Prawn would do that this port
//! does not (a character that cannot fit a line at all: Prawn raises `CannotFit`) is an
//! `Err(Unsupported)`, and so is a document past `MAX_DRAWN_CHARS`.

use super::font::{Fonts, Style};

/// LETTER, Prawn's default page size, in points.
pub const PAGE_WIDTH: f64 = 612.0;
pub const PAGE_HEIGHT: f64 = 792.0;

/// Something Prawn would draw differently, or raise on: the caller leaves the PDF to Rails.
#[derive(Debug, PartialEq, Eq)]
pub struct Unsupported(pub String);

/// The most characters one document draws (every `text` and `formatted_text` together): a bound
/// on the work a résumé can ask for, far above any real one.
pub const MAX_DRAWN_CHARS: usize = 200_000;

/// The reason a document past `MAX_DRAWN_CHARS` gives, at the end of any message wrapping it.
const TOO_LONG: &str = "text too long to draw";

/// Whether a reason (an `Unsupported`'s, or a message ending in one) is a document that asked
/// to draw more than `MAX_DRAWN_CHARS`.
pub fn too_long(why: &str) -> bool {
    why.ends_with(TOO_LONG)
}

pub type Result<T> = std::result::Result<T, Unsupported>;

/// What a page holds, in drawing order.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    /// A fragment of text: its baseline's start, as `draw_text!` places it.
    Text {
        x: f64,
        y: f64,
        style: Style,
        size: f64,
        text: String,
        color: [u8; 3],
    },
    /// `stroke_horizontal_rule` (line width 1).
    Rule {
        x1: f64,
        x2: f64,
        y: f64,
        color: [u8; 3],
    },
    /// `fill_rectangle`: lower-left corner, width, height.
    Rect {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        color: [u8; 3],
    },
}

/// One piece of formatted text (`{ text:, size:, styles: [:bold] }`).
#[derive(Clone, Debug, PartialEq)]
pub struct Piece {
    pub text: String,
    pub size: Option<f64>,
    pub bold: bool,
}

impl Piece {
    pub fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            size: None,
            bold: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// `text`'s options.
#[derive(Clone, Copy, Debug)]
pub struct TextOptions {
    pub size: f64,
    pub bold: bool,
    pub align: Align,
    pub leading: f64,
}

impl TextOptions {
    pub fn size(size: f64) -> Self {
        Self {
            size,
            bold: false,
            align: Align::Left,
            leading: 0.0,
        }
    }

    pub fn bold(mut self) -> Self {
        self.bold = true;
        self
    }

    pub fn align(mut self, align: Align) -> Self {
        self.align = align;
        self
    }

    pub fn leading(mut self, leading: f64) -> Self {
        self.leading = leading;
        self
    }
}

/// A bounding box: the margin box, or a stretchy one (`bounding_box([x, top], width:)`).
#[derive(Clone, Debug)]
struct Bounds {
    /// Absolute left, padding included (`@x`).
    x: f64,
    /// Absolute top (`@y`).
    top: f64,
    /// Width, padding taken off.
    width: f64,
    /// `flow_from_page_top`: on every page it moves past, its top becomes this.
    page_top: Option<f64>,
}

pub struct Document<'f> {
    fonts: &'f Fonts,
    margin: f64,
    pages: Vec<Vec<Op>>,
    /// 1-based, as Prawn counts.
    page_number: usize,
    pub y: f64,
    margin_box: Bounds,
    /// Open bounding boxes, innermost last.
    boxes: Vec<Bounds>,
    fill: [u8; 3],
    stroke: [u8; 3],
    style: Style,
    /// Characters drawn so far, bounded by `MAX_DRAWN_CHARS`.
    drawn: usize,
}

/// One consumed or unconsumed hash of the arranger.
#[derive(Clone, Debug, PartialEq)]
struct Hash {
    text: String,
    size: f64,
    style: Style,
    exclude_trailing: bool,
}

/// A fragment of a finished line (`Prawn::Text::Formatted::Fragment`).
#[derive(Clone, Debug)]
struct Fragment {
    original: String,
    text: String,
    size: f64,
    style: Style,
    width: f64,
    line_height: f64,
    descender: f64,
    ascender: f64,
}

fn is_break(ch: char) -> bool {
    // `break_chars`: space, tab, zero-width space, soft hyphen, hyphen. Tabs, zero-width spaces
    // and soft hyphens never reach here (`text::drawable`).
    ch == ' ' || ch == '-'
}

/// `LineWrap#tokenize`: Prawn's `scan_pattern` without the soft-hyphen alternatives.
fn tokenize(text: &str) -> Vec<&str> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let end_of = |i: usize| chars.get(i).map_or(text.len(), |(at, _)| *at);
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let start = i;
        let ch = chars[i].1;
        if !is_break(ch) {
            // `[^bc]+-+` or `[^bc]+`.
            while i < chars.len() && !is_break(chars[i].1) {
                i += 1;
            }
            while i < chars.len() && chars[i].1 == '-' {
                i += 1;
            }
        } else if ch == ' ' {
            while i < chars.len() && chars[i].1 == ' ' {
                i += 1;
            }
        } else {
            // `-+[^bc]*`.
            while i < chars.len() && chars[i].1 == '-' {
                i += 1;
            }
            while i < chars.len() && !is_break(chars[i].1) {
                i += 1;
            }
        }
        out.push(&text[end_of(start)..end_of(i)]);
    }
    out
}

/// Ruby's `lstrip`/`rstrip`/`strip` set (NUL, `\t\n\v\f\r`, space), never Unicode spaces.
pub fn ruby_space(ch: char) -> bool {
    matches!(ch, '\0' | '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ')
}

pub fn ruby_strip(text: &str) -> &str {
    text.trim_matches(ruby_space)
}

fn ruby_rstrip(text: &str) -> &str {
    text.trim_end_matches(ruby_space)
}

fn ruby_lstrip(text: &str) -> &str {
    text.trim_start_matches(ruby_space)
}

/// `Arranger`.
struct Arranger {
    unconsumed: Vec<Hash>,
    consumed: Vec<Hash>,
    fragments: Vec<Fragment>,
    current: (f64, Style),
    finalized: bool,
    max_line_height: f64,
    max_descender: f64,
    max_ascender: f64,
}

impl Arranger {
    fn new(array: Vec<Hash>) -> Self {
        // `format_array=`: each hash split into its lines and the newlines between them.
        let mut unconsumed = Vec::new();
        for hash in array {
            let mut rest = hash.text.as_str();
            while !rest.is_empty() {
                let piece = if let Some(after) = rest.strip_prefix('\n') {
                    let piece = "\n";
                    rest = after;
                    piece
                } else {
                    let end = rest.find('\n').unwrap_or(rest.len());
                    let piece = &rest[..end];
                    rest = &rest[end..];
                    piece
                };
                unconsumed.push(Hash {
                    text: piece.to_string(),
                    ..hash.clone()
                });
            }
        }
        Self {
            unconsumed,
            consumed: Vec::new(),
            fragments: Vec::new(),
            current: (0.0, Style::Normal),
            finalized: false,
            max_line_height: 0.0,
            max_descender: 0.0,
            max_ascender: 0.0,
        }
    }

    fn initialize_line(&mut self) {
        self.finalized = false;
        self.max_line_height = 0.0;
        self.max_descender = 0.0;
        self.max_ascender = 0.0;
        self.consumed.clear();
        self.fragments.clear();
    }

    fn finished(&self) -> bool {
        self.unconsumed.is_empty()
    }

    fn next_string(&mut self) -> Option<String> {
        if self.unconsumed.is_empty() {
            return None;
        }
        let hash = self.unconsumed.remove(0);
        self.current = (hash.size, hash.style);
        let text = hash.text.clone();
        self.consumed.push(hash);
        Some(text)
    }

    fn preview_next_string(&self) -> Option<&str> {
        self.unconsumed.first().map(|hash| hash.text.as_str())
    }

    fn update_last_string(&mut self, printed: &str, unprinted: &str) {
        if printed.is_empty() {
            self.consumed.pop();
        } else if let Some(last) = self.consumed.last_mut() {
            last.text = printed.to_string();
        }
        if !unprinted.is_empty() {
            self.unconsumed.insert(
                0,
                Hash {
                    text: unprinted.to_string(),
                    size: self.current.0,
                    style: self.current.1,
                    exclude_trailing: false,
                },
            );
        }
        if printed.is_empty() {
            // `load_previous_format_state`.
            self.current = self
                .consumed
                .last()
                .map_or((0.0, Style::Normal), |hash| (hash.size, hash.style));
        }
    }

    fn finalize_line(&mut self, fonts: &Fonts) {
        self.finalized = true;
        // `omit_trailing_whitespace_from_line_width`.
        let count = self.consumed.len();
        for hash in self.consumed.iter_mut().rev() {
            if hash.text == "\n" {
                break;
            } else if ruby_strip(&hash.text).is_empty() && count > 1 {
                hash.exclude_trailing = true;
            } else {
                hash.exclude_trailing = true;
                break;
            }
        }
        self.fragments.clear();
        for hash in &self.consumed {
            let font = fonts.get(hash.style);
            let text = if hash.exclude_trailing {
                ruby_rstrip(&hash.text).to_string()
            } else {
                hash.text.clone()
            };
            let fragment = Fragment {
                original: hash.text.clone(),
                width: font.width_of(&text, hash.size, true),
                text,
                size: hash.size,
                style: hash.style,
                line_height: font.height_at(hash.size),
                descender: font.descender_at(hash.size),
                ascender: font.ascender_at(hash.size),
            };
            self.max_line_height = self.max_line_height.max(fragment.line_height);
            self.max_descender = self.max_descender.max(fragment.descender);
            self.max_ascender = self.max_ascender.max(fragment.ascender);
            self.fragments.push(fragment);
        }
    }

    fn line_width(&self) -> f64 {
        self.fragments.iter().fold(0.0, |sum, f| sum + f.width)
    }

    fn repack_unretrieved(&mut self) {
        let mut back: Vec<Hash> = self
            .fragments
            .drain(..)
            .map(|fragment| Hash {
                text: fragment.original,
                size: fragment.size,
                style: fragment.style,
                exclude_trailing: false,
            })
            .collect();
        back.append(&mut self.unconsumed);
        self.unconsumed = back;
    }
}

/// `LineWrap`, one line at a time.
struct LineWrap {
    width: f64,
    accumulated: f64,
    line_empty: bool,
    more_than_one_word: bool,
    newline: bool,
    line_full: bool,
    fragment_output: String,
    previous_fragment: String,
    previous_ended_with_breakable: bool,
    previous_without_last_word: String,
}

impl LineWrap {
    fn new() -> Self {
        Self {
            width: 0.0,
            accumulated: 0.0,
            line_empty: true,
            more_than_one_word: false,
            newline: false,
            line_full: false,
            fragment_output: String::new(),
            previous_fragment: String::new(),
            previous_ended_with_breakable: false,
            previous_without_last_word: String::new(),
        }
    }

    fn line_is_empty(&self) -> bool {
        self.line_empty && self.accumulated == 0.0
    }

    fn paragraph_finished(&self, arranger: &Arranger) -> bool {
        self.newline || arranger.preview_next_string() == Some("\n") || arranger.finished()
    }

    fn wrap_line(&mut self, fonts: &Fonts, arranger: &mut Arranger, width: f64) -> Result<()> {
        self.width = width;
        self.accumulated = 0.0;
        self.line_empty = true;
        self.more_than_one_word = false;
        arranger.initialize_line();
        self.newline = false;
        self.line_full = false;
        while let Some(mut fragment) = arranger.next_string() {
            self.fragment_output.clear();
            if self.line_is_empty() && fragment != "\n" {
                fragment = ruby_lstrip(&fragment).to_string();
                if let Some(last) = arranger.consumed.last_mut() {
                    last.text = fragment.clone();
                }
            }
            // `empty_line?`
            if self.line_is_empty()
                && fragment.is_empty()
                && arranger.preview_next_string() == Some("\n")
            {
                arranger.update_last_string("", "");
                continue;
            }
            if !self.add_fragment_to_line(fonts, arranger, &fragment)? {
                break;
            }
        }
        arranger.finalize_line(fonts);
        self.accumulated = arranger.line_width();
        Ok(())
    }

    fn add_fragment_to_line(
        &mut self,
        fonts: &Fonts,
        arranger: &mut Arranger,
        fragment: &str,
    ) -> Result<bool> {
        match fragment {
            "" => Ok(true),
            "\n" => {
                self.newline = true;
                Ok(false)
            }
            _ => {
                let (size, style) = arranger.current;
                let font = fonts.get(style);
                for segment in tokenize(fragment) {
                    let segment_width = font.width_of(segment, size, true);
                    if self.accumulated + segment_width <= self.width {
                        self.accumulated += segment_width;
                        self.fragment_output.push_str(segment);
                    } else {
                        if self.accumulated == 0.0 && self.more_than_one_word {
                            self.more_than_one_word = false;
                        }
                        // `end_of_the_line_reached`
                        self.update_line_status();
                        if !self.more_than_one_word {
                            for ch in segment.chars() {
                                let char_width =
                                    font.width_of(ch.encode_utf8(&mut [0; 4]), size, false);
                                if self.accumulated + char_width <= self.width {
                                    self.accumulated += char_width;
                                    self.fragment_output.push(ch);
                                } else {
                                    break;
                                }
                            }
                        }
                        self.line_full = true;
                        self.fragment_finished(arranger, fragment)?;
                        return Ok(false);
                    }
                }
                self.fragment_finished(arranger, fragment)?;
                Ok(true)
            }
        }
    }

    fn update_line_status(&mut self) {
        // `word_division_scan_pattern`: whitespace, zero-width space, soft hyphen, hyphen.
        if self
            .fragment_output
            .chars()
            .any(|ch| matches!(ch, '\t' | '\n' | '\u{b}' | '\r' | ' ' | '-'))
        {
            self.more_than_one_word = true;
        }
    }

    fn update_output(&mut self, arranger: &mut Arranger, fragment: &str) -> Result<()> {
        let printed_chars = self.fragment_output.chars().count();
        let remaining: String = fragment.chars().skip(printed_chars).collect();
        if (self.line_full || self.paragraph_finished(arranger))
            && self.line_is_empty()
            && self.fragment_output.is_empty()
            && !ruby_strip(fragment).is_empty()
        {
            return Err(Unsupported(
                "a character wider than its line (CannotFit)".into(),
            ));
        }
        let printed = self.fragment_output.clone();
        arranger.update_last_string(&printed, &remaining);
        Ok(())
    }

    fn fragment_finished(&mut self, arranger: &mut Arranger, fragment: &str) -> Result<()> {
        self.update_output(arranger, fragment)?;
        self.update_line_status();
        // `pull_preceding_fragment_to_join_this_one?`
        if self.fragment_output.is_empty()
            && !fragment.is_empty()
            && self.more_than_one_word
            && !(self.previous_ended_with_breakable || fragment.starts_with(is_break))
        {
            self.fragment_output = self.previous_without_last_word.clone();
            let previous = self.previous_fragment.clone();
            self.update_output(arranger, &previous)?;
        }
        // `remember_this_fragment_for_backward_looking_ops`
        self.previous_fragment = self.fragment_output.clone();
        self.previous_ended_with_breakable = self.previous_fragment.ends_with(is_break);
        let last_word = self
            .previous_fragment
            .rfind(is_break)
            .map_or(0, |at| at + 1);
        self.previous_without_last_word = self.previous_fragment[..last_word].to_string();
        Ok(())
    }
}

/// What one `Text::Formatted::Box#render` leaves: its height and gaps, and the text it could not
/// fit.
struct Rendered {
    height: f64,
    line_gap: f64,
    leading: f64,
    remaining: Vec<Hash>,
}

impl<'f> Document<'f> {
    /// `Prawn::Document.generate(path, margin:)` with PdfFonts applied: page 1, the font at 12.
    pub fn new(fonts: &'f Fonts, margin: f64) -> Self {
        let margin_box = Bounds {
            x: margin,
            top: PAGE_HEIGHT - margin,
            width: PAGE_WIDTH - (margin + margin),
            page_top: None,
        };
        Self {
            fonts,
            margin,
            pages: vec![Vec::new()],
            page_number: 1,
            y: margin_box.top,
            margin_box,
            boxes: Vec::new(),
            fill: [0, 0, 0],
            stroke: [0, 0, 0],
            style: Style::Normal,
            drawn: 0,
        }
    }

    pub fn pages(self) -> Vec<Vec<Op>> {
        self.pages
    }

    pub fn page_number(&self) -> usize {
        self.page_number
    }

    fn bounds(&self) -> &Bounds {
        self.boxes.last().unwrap_or(&self.margin_box)
    }

    fn bounds_mut(&mut self) -> &mut Bounds {
        self.boxes.last_mut().unwrap_or(&mut self.margin_box)
    }

    /// The margin box's bottom, where every text box ends (`merge_text_box_positioning_options`).
    fn bottom(&self) -> f64 {
        self.margin
    }

    pub fn bounds_width(&self) -> f64 {
        self.bounds().width
    }

    /// `cursor`, in the margin box (the layouts only ask outside bounding boxes).
    pub fn cursor(&self) -> f64 {
        self.y - self.margin_box_bottom()
    }

    fn margin_box_bottom(&self) -> f64 {
        // `absolute_top - height`.
        self.margin_box.top - (PAGE_HEIGHT - (self.margin + self.margin))
    }

    pub fn move_down(&mut self, amount: f64) {
        self.y -= amount;
    }

    pub fn fill_color(&mut self, color: [u8; 3]) {
        self.fill = color;
    }

    /// `font(FAMILY, style: :bold) { ... }`.
    pub fn with_bold<T>(&mut self, body: impl FnOnce(&mut Self) -> T) -> T {
        let style = self.style;
        self.style = Style::Bold;
        let out = body(self);
        self.style = style;
        out
    }

    fn page(&mut self) -> &mut Vec<Op> {
        let index = self.page_number - 1;
        &mut self.pages[index]
    }

    pub fn stroke_horizontal_rule(&mut self) {
        let bounds = self.bounds().clone();
        let (x1, x2, y, color) = (bounds.x, bounds.x + bounds.width, self.y, self.stroke);
        self.page().push(Op::Rule { x1, x2, y, color });
    }

    /// `fill_rectangle([0, cursor], width, height)` at the current position.
    pub fn fill_rectangle_here(&mut self, width: f64, height: f64) {
        let x = self.bounds().x;
        let top = self.y;
        let color = self.fill;
        self.page().push(Op::Rect {
            x,
            y: top - height,
            width,
            height,
            color,
        });
    }

    pub fn indent<T>(
        &mut self,
        left: f64,
        right: f64,
        body: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        {
            let bounds = self.bounds_mut();
            bounds.x += left;
            bounds.width -= left;
            bounds.width -= right;
        }
        let out = body(self);
        let bounds = self.bounds_mut();
        bounds.x -= left;
        bounds.width += left;
        bounds.width += right;
        out
    }

    pub fn float<T>(&mut self, body: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let (page, y) = (self.page_number, self.y);
        let out = body(self);
        if self.page_number != page {
            self.go_to_page(page);
        }
        self.y = y;
        out
    }

    pub fn go_to_page(&mut self, page: usize) {
        self.page_number = page;
        self.y = self.bounds().top;
    }

    /// `bounding_box([x, top], width:)` (stretchy) whose content continues from the margin box's
    /// top on every page it spills onto (`flow_from_page_top`). `x` and `top` are in the margin
    /// box's coordinates.
    pub fn flowing_box<T>(
        &mut self,
        x: f64,
        top: f64,
        width: f64,
        body: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let parent = self.bounds().clone();
        let bottom = self.margin_box_bottom();
        let original_y = self.y;
        let made = Bounds {
            x: parent.x + x,
            top: bottom + top,
            width,
            page_top: Some(self.margin_box.top),
        };
        self.y = made.top;
        self.boxes.push(made);
        let out = body(self);
        let made = self.boxes.pop().expect("the box just opened");
        if self.y == made.top {
            self.y = original_y;
        }
        out
    }

    fn move_past_bottom(&mut self) {
        if let Some(page_top) = self.bounds().page_top {
            self.bounds_mut().top = page_top;
        }
        if self.page_number == self.pages.len() {
            self.start_new_page();
        } else {
            self.go_to_page(self.page_number + 1);
        }
    }

    fn start_new_page(&mut self) {
        self.pages.insert(self.page_number, Vec::new());
        self.page_number += 1;
        self.y = self.bounds().top;
    }

    /// `width_of(string, size:)`, in the current font, without kerning.
    pub fn width_of(&self, text: &str, size: f64) -> Result<f64> {
        let text = super::text::drawable(text)?;
        Ok(self.fonts.get(self.style).width_of(&text, size, false))
    }

    pub fn text(&mut self, text: &str, options: TextOptions) -> Result<()> {
        self.formatted_text(&[Piece::plain(text)], options)
    }

    pub fn formatted_text(&mut self, pieces: &[Piece], options: TextOptions) -> Result<()> {
        let style = if options.bold {
            Style::Bold
        } else {
            self.style
        };
        // `PdfText::Document#formatted_text` sanitizes every piece first.
        let array = pieces
            .iter()
            .map(|piece| {
                Ok(Hash {
                    text: super::text::drawable(&piece.text)?,
                    size: piece.size.unwrap_or(options.size),
                    style: if piece.bold { Style::Bold } else { style },
                    exclude_trailing: false,
                })
            })
            .collect::<Result<Vec<Hash>>>()?;
        self.drawn = array
            .iter()
            .map(|hash| hash.text.chars().count())
            .fold(self.drawn, usize::saturating_add);
        if self.drawn > MAX_DRAWN_CHARS {
            return Err(Unsupported(TOO_LONG.into()));
        }
        let mut remaining = self.fill_formatted_text_box(array, options)?;
        // `draw_remaining_formatted_text_on_new_pages`
        while !remaining.is_empty() {
            self.move_past_bottom();
            let previous = remaining.clone();
            remaining = self.fill_formatted_text_box(remaining, options)?;
            if remaining == previous {
                break;
            }
        }
        Ok(())
    }

    fn fill_formatted_text_box(
        &mut self,
        array: Vec<Hash>,
        options: TextOptions,
    ) -> Result<Vec<Hash>> {
        let height = self.y - self.bottom();
        let rendered = self.render_box(array, options, height)?;
        self.y -= rendered.height;
        // `final_gap`, on by default.
        self.y -= rendered.line_gap + rendered.leading;
        Ok(rendered.remaining)
    }

    /// `Text::Formatted::Box#render` at the current position (`Wrap#wrap`).
    fn render_box(
        &mut self,
        array: Vec<Hash>,
        options: TextOptions,
        height: f64,
    ) -> Result<Rendered> {
        let fonts = self.fonts;
        let bounds = self.bounds().clone();
        let width = bounds.width;
        let top = self.y;
        let leading = options.leading;
        let mut arranger = Arranger::new(array);
        let mut wrap = LineWrap::new();
        let (mut line_height, mut descender, mut ascender);
        let mut baseline_y: f64 = 0.0;
        loop {
            wrap.wrap_line(fonts, &mut arranger, width)?;
            // `enough_height_for_this_line?`
            line_height = arranger.max_line_height;
            descender = arranger.max_descender;
            ascender = arranger.max_ascender;
            let diff = if baseline_y == 0.0 {
                ascender + descender
            } else {
                descender + line_height + leading
            };
            if baseline_y.abs() + diff > height + 0.0001 {
                arranger.repack_unretrieved();
                break;
            }
            // `move_baseline_down`
            if baseline_y == 0.0 {
                baseline_y = -ascender;
            } else {
                baseline_y -= line_height + leading;
            }
            // `print_line`
            let line_width = wrap.accumulated;
            let mut accumulated = 0.0;
            let fragments: Vec<Fragment> = std::mem::take(&mut arranger.fragments);
            for fragment in fragments {
                if fragment.text == "\n" {
                    break;
                }
                let x = match options.align {
                    Align::Left => 0.0,
                    Align::Center => width * 0.5 - line_width * 0.5,
                    Align::Right => width - line_width,
                } + accumulated;
                // `at[1] + baseline_y`, mapped back from the bounds' bottom.
                let y = top + baseline_y;
                let color = self.fill;
                let op = Op::Text {
                    x: bounds.x + x,
                    y,
                    style: fragment.style,
                    size: fragment.size,
                    text: fragment.text.clone(),
                    color,
                };
                if !fragment.text.is_empty() {
                    self.page().push(op);
                }
                accumulated += fragment.width;
            }
            if arranger.finished() {
                break;
            }
        }
        Ok(Rendered {
            height: (baseline_y - descender).abs(),
            line_gap: line_height - (ascender + descender),
            leading,
            remaining: arranger.unconsumed,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizes_as_prawns_scan_pattern() {
        assert_eq!(
            tokenize("Lead a 40-person team"),
            ["Lead", " ", "a", " ", "40-", "person", " ", "team"]
        );
        assert_eq!(tokenize("--x  y-"), ["--x", "  ", "y-"]);
        assert_eq!(tokenize("a--b"), ["a--", "b"]);
        assert_eq!(tokenize(" é€ "), [" ", "é€", " "]);
    }

    #[test]
    fn strips_as_ruby() {
        assert_eq!(ruby_strip("\u{a0} a \n"), "\u{a0} a");
        assert_eq!(ruby_lstrip("  \u{a0}x"), "\u{a0}x");
    }
}
