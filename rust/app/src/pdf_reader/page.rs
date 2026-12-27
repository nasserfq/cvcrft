//! `PDF::Reader::Page#text` (page.rb): the page's attributes and boxes, the content stream walked
//! through `ValidatingReceiver` into `PageTextReceiver` and `PageState` (with `FormXObject`s and
//! `TransformationMatrix`), the run filters, `merge_runs` and `PageLayout`.
//!
//! Ruby sorts with an unstable sort; where two elements compare equal and differ in what the text
//! would show, the order Ruby picks is not knowable, so Rust answers [`Unsupported`].

use std::cmp::Ordering;
use std::collections::HashMap;
use std::rc::Rc;

use super::buffer::{Buffer, is_strip_space};
use super::font::Font;
use super::num::Num;
use super::objects::{Objects, StreamOr};
use super::parser::{Dict, Name, Obj, Parser, Ref};
use super::{R, Unsupported};

use Num::{Float, Int};

/// `PagesStrategy::OPERATORS`' keys.
pub const OPERATORS: [&[u8]; 73] = [
    b"b", b"B", b"b*", b"B*", b"BDC", b"BI", b"BMC", b"BT", b"BX", b"c", b"cm", b"CS", b"cs", b"d",
    b"d0", b"d1", b"Do", b"DP", b"EI", b"EMC", b"ET", b"EX", b"f", b"F", b"f*", b"G", b"g", b"gs",
    b"h", b"i", b"ID", b"j", b"J", b"K", b"k", b"l", b"m", b"M", b"MP", b"n", b"q", b"Q", b"re",
    b"RG", b"rg", b"ri", b"s", b"S", b"SC", b"sc", b"SCN", b"scn", b"sh", b"T*", b"Tc", b"Td",
    b"TD", b"Tf", b"Tj", b"TJ", b"TL", b"Tm", b"Tr", b"Ts", b"Tw", b"Tz", b"v", b"w", b"W", b"W*",
    b"y", b"'", b"\"",
];

/// The deepest form XObject nesting Rust follows.
const MAX_FORMS: usize = 32;
/// The largest page grid (`row_count * col_count`) Rust lays out.
const MAX_GRID: i64 = 20_000_000;

#[derive(Clone, Copy, Debug)]
struct Matrix {
    a: Num,
    b: Num,
    c: Num,
    d: Num,
    e: Num,
    f: Num,
}

fn is1(n: Num) -> R<bool> {
    n.eq(Int(1))
}

fn is0(n: Num) -> R<bool> {
    n.eq(Int(0))
}

impl Matrix {
    fn identity() -> Self {
        Matrix::new([Int(1), Int(0), Int(0), Int(1), Int(0), Int(0)])
    }

    fn new(v: [Num; 6]) -> Self {
        Matrix {
            a: v[0],
            b: v[1],
            c: v[2],
            d: v[3],
            e: v[4],
            f: v[5],
        }
    }

    fn prepend_translation(&mut self, tx: Num, ty: Num) -> R<()> {
        let new_e = tx.mul(self.a)?.add(ty.mul(self.c)?)?.add(self.e)?;
        let new_f = tx.mul(self.b)?.add(ty.mul(self.d)?)?.add(self.f)?;
        self.e = new_e;
        self.f = new_f;
        Ok(())
    }

    /// `multiply!`, branch for branch.
    fn multiply(&mut self, o: Matrix) -> R<()> {
        let s = *self;
        if is1(o.a)? && is0(o.b)? && is0(o.c)? && is1(o.d)? && is0(o.e)? && is0(o.f)? {
        } else if is1(s.a)? && is0(s.b)? && is0(s.c)? && is1(s.d)? && is0(s.e)? && is0(s.f)? {
            *self = o;
        } else if is1(o.a)? && is0(o.b)? && is0(o.c)? && is1(o.d)? && is0(o.f)? {
            self.e = s.e.add(o.e)?;
        } else if is1(s.a)? && is0(s.b)? && is0(s.c)? && is1(s.d)? && is0(s.f)? {
            *self = Matrix {
                a: o.a,
                b: o.b,
                c: o.c,
                d: o.d,
                e: s.e.mul(o.a)?.add(o.e)?,
                f: s.e.mul(o.b)?.add(o.f)?,
            };
        } else if !is1(s.a)? && is0(s.b)? && is0(s.c)? && !is1(s.d)? && is0(s.e)? && is0(s.f)? {
            // xy_scaling_multiply_reversed!
            *self = Matrix {
                a: s.a.mul(o.a)?,
                b: s.a.mul(o.b)?,
                c: s.d.mul(o.c)?,
                d: s.d.mul(o.d)?,
                e: o.e,
                f: o.f,
            };
        } else if !is1(o.a)? && is0(o.b)? && is0(o.c)? && !is1(o.d)? && is0(o.e)? && is0(o.f)? {
            // xy_scaling_multiply!
            *self = Matrix {
                a: s.a.mul(o.a)?,
                b: s.b.mul(o.d)?,
                c: s.c.mul(o.a)?,
                d: s.d.mul(o.d)?,
                e: s.e.mul(o.a)?,
                f: s.f.mul(o.d)?,
            };
        } else {
            // faster_multiply!
            *self = Matrix {
                a: s.a.mul(o.a)?.add(s.b.mul(o.c)?)?,
                b: s.a.mul(o.b)?.add(s.b.mul(o.d)?)?,
                c: s.c.mul(o.a)?.add(s.d.mul(o.c)?)?,
                d: s.c.mul(o.b)?.add(s.d.mul(o.d)?)?,
                e: s.e.mul(o.a)?.add(s.f.mul(o.c)?)?.add(o.e)?,
                f: s.e.mul(o.b)?.add(s.f.mul(o.d)?)?.add(o.f)?,
            };
        }
        Ok(())
    }
}

/// `PDF::Reader::Rectangle`.
#[derive(Clone, Copy, Debug)]
pub struct Rect {
    x1: Num,
    y1: Num,
    x2: Num,
    y2: Num,
}

fn min(a: Num, b: Num) -> R<Num> {
    Ok(if b.lt(a)? { b } else { a })
}

fn max(a: Num, b: Num) -> R<Num> {
    Ok(if b.gt(a)? { b } else { a })
}

impl Rect {
    fn from_array(arr: &[Num]) -> R<Self> {
        if arr.len() != 4 {
            return Err(Unsupported(
                "Only 4-element Arrays can be converted to a Rectangle",
            ));
        }
        Rect::new(
            arr[0].to_f()?,
            arr[1].to_f()?,
            arr[2].to_f()?,
            arr[3].to_f()?,
        )
    }

    fn new(x1: Num, y1: Num, x2: Num, y2: Num) -> R<Self> {
        Ok(Rect {
            x1: min(x1, x2)?,
            y1: min(y1, y2)?,
            x2: max(x1, x2)?,
            y2: max(y1, y2)?,
        })
    }

    fn width(&self) -> R<Num> {
        self.x2.sub(self.x1)
    }

    fn height(&self) -> R<Num> {
        self.y2.sub(self.y1)
    }

    fn contains_xy(&self, x: Num, y: Num) -> R<bool> {
        Ok(x.ge(self.x1)? && x.le(self.x2)? && y.ge(self.y1)? && y.le(self.y2)?)
    }

    fn apply_rotation(&mut self, degrees: i64) -> R<()> {
        let (x, y, w, h) = (self.x1, self.y1, self.width()?, self.height()?);
        let (nx1, ny1, nx2, ny2) = match degrees {
            90 => (x, y.sub(w)?, x.add(h)?, y),
            180 => (x.sub(w)?, y.sub(h)?, x, y),
            270 => (x.sub(h)?, y, x, y.add(w)?),
            _ => return Ok(()),
        };
        *self = Rect::new(nx1, ny1, nx2, ny2)?;
        Ok(())
    }
}

/// `PDF::Reader::TextRun`.
#[derive(Clone, Debug)]
struct Run {
    x: Num,
    y: Num,
    width: Num,
    font_size: Num,
    text: Vec<char>,
}

fn same(a: Num, b: Num) -> bool {
    match (a, b) {
        (Int(x), Int(y)) => x == y,
        (Float(x), Float(y)) => x.to_bits() == y.to_bits(),
        _ => false,
    }
}

impl Run {
    fn endx(&self) -> R<Num> {
        self.x.add(self.width)
    }

    fn endy(&self) -> R<Num> {
        self.y.add(self.font_size)
    }

    /// Two runs nothing downstream can tell apart.
    fn identical(&self, o: &Run) -> bool {
        same(self.x, o.x)
            && same(self.y, o.y)
            && same(self.width, o.width)
            && same(self.font_size, o.font_size)
            && self.text == o.text
    }

    /// `<=>`: top to bottom, then left to right.
    #[allow(clippy::if_same_then_else)] // branch-for-branch with the gem
    fn cmp(&self, o: &Run) -> R<Ordering> {
        if self.x.eq(o.x)? && self.y.eq(o.y)? {
            Ok(Ordering::Equal)
        } else if self.y.lt(o.y)? {
            Ok(Ordering::Greater)
        } else if self.y.gt(o.y)? {
            Ok(Ordering::Less)
        } else if self.x.lt(o.x)? {
            Ok(Ordering::Less)
        } else if self.x.gt(o.x)? {
            Ok(Ordering::Greater)
        } else {
            Ok(Ordering::Equal)
        }
    }

    fn mergable(&self, o: &Run) -> R<bool> {
        let endx = self.endx()?;
        Ok(self.y.to_i()? == o.y.to_i()?
            && self.font_size.eq(o.font_size)?
            && o.x.ge(endx.sub(Int(3))?)?
            && o.x.le(endx.add(self.font_size)?)?)
    }

    fn plus(&self, o: &Run) -> R<Run> {
        let mut text = self.text.clone();
        if !o.x.sub(self.endx()?)?.lt(self.font_size.mul(Float(0.2))?)? {
            text.push(' ');
        }
        text.extend_from_slice(&o.text);
        Ok(Run {
            x: self.x,
            y: self.y,
            width: o.endx()?.sub(self.x)?,
            font_size: self.font_size,
            text,
        })
    }

    fn intersect(&self, o: &Run) -> R<bool> {
        Ok(self.x.le(o.endx()?)?
            && self.endx()?.ge(o.x)?
            && self.endy()?.ge(o.y)?
            && self.y.le(o.endy()?)?)
    }

    /// `intersection_area_percent`; a NaN (an empty run) is never `>= 0.5`.
    fn overlaps_half(&self, o: &Run) -> R<bool> {
        if !self.intersect(o)? {
            return Ok(false);
        }
        let dx = min(self.endx()?, o.endx()?)?.sub(max(self.x, o.x)?)?;
        let dy = min(self.endy()?, o.endy()?)?.sub(max(self.y, o.y)?)?;
        let area = self.endx()?.sub(self.x)?.mul(self.endy()?.sub(self.y)?)?;
        let percent = dx.mul(dy)?.to_f()?.f64() / area.to_f()?.f64();
        Ok(percent >= 0.5)
    }
}

/// Ruby's `sort` on runs, where the order it gives equal elements cannot matter (with Rails behind
/// the front door) or is the order they came in (glibc's stable merge sort, with no Rails).
fn sort_runs(runs: &mut [Run]) -> R<()> {
    let mut failed = None;
    runs.sort_by(|a, b| match a.cmp(b) {
        Ok(o) => o,
        Err(e) => {
            failed = Some(e);
            Ordering::Equal
        }
    });
    if let Some(e) = failed {
        return Err(e);
    }
    // Ruby's `sort` is glibc's `qsort_r`, a merge sort: stable, as `sort_by`. Rust relies on that
    // only with no Rails behind the front door; with Rails, such runs are left to it.
    if crate::units::not_found::no_original() {
        return Ok(());
    }
    for pair in runs.windows(2) {
        if pair[0].cmp(&pair[1])? == Ordering::Equal && !pair[0].identical(&pair[1]) {
            return Err(Unsupported("two runs Ruby's sort orders unknowably"));
        }
    }
    Ok(())
}

/// `OverlappingRunsFilter.exclude_redundant_runs`.
fn exclude_redundant_runs(runs: Vec<Run>) -> R<Vec<Run>> {
    // (x, run index, start?)
    let mut events: Vec<(Num, usize, bool)> = Vec::with_capacity(runs.len() * 2);
    for (i, run) in runs.iter().enumerate() {
        // A run whose end is its start (a width lost to rounding) is two starts in Ruby.
        if !run.width.gt(Int(0))? || run.endx()?.eq(run.x)? {
            return Err(Unsupported("a run of no positive width"));
        }
        events.push((run.x, i, true));
        events.push((run.endx()?, i, false));
    }
    // `start?` is `@x == @run.x`: the end of a run is never its start once widths are positive.
    let mut failed = None;
    events.sort_by(|a, b| match a.0.cmp(b.0) {
        Ok(Some(o)) => o,
        _ => {
            failed = Some(Unsupported("a NaN position"));
            Ordering::Equal
        }
    });
    if let Some(e) = failed {
        return Err(e);
    }
    // Equal positions: two starts of the same text, one of which would drop the other, must
    // be the same run whichever Ruby takes first. With no Rails, Rust takes them in the order
    // Ruby's stable `sort!` leaves them (`sort_runs`).
    let mut group_start = if crate::units::not_found::no_original() {
        events.len()
    } else {
        0
    };
    while group_start < events.len() {
        let mut end = group_start + 1;
        while end < events.len() && events[end].0.eq(events[group_start].0)? {
            end += 1;
        }
        let starts: Vec<usize> = events[group_start..end]
            .iter()
            .filter(|e| e.2)
            .map(|e| e.1)
            .collect();
        for (n, &i) in starts.iter().enumerate() {
            for &j in &starts[n + 1..] {
                let (a, b) = (&runs[i], &runs[j]);
                if a.text == b.text
                    && (a.overlaps_half(b)? || b.overlaps_half(a)?)
                    && !a.identical(b)
                {
                    return Err(Unsupported(
                        "overlapping runs Ruby's sort orders unknowably",
                    ));
                }
            }
        }
        group_start = end;
    }
    let mut open: Vec<usize> = Vec::new();
    let mut excluded = vec![false; runs.len()];
    for (x, i, start) in events {
        let run = &runs[i];
        if start {
            for &o in &open {
                let open_run = &runs[o];
                if open_run.text == run.text
                    && x.ge(open_run.x)?
                    && x.le(open_run.endx()?)?
                    && open_run.overlaps_half(run)?
                {
                    excluded[i] = true;
                    break;
                }
            }
            open.push(i);
        } else {
            // `Array#delete` drops every open run that `==` this one (same x and y).
            let mut kept = Vec::with_capacity(open.len());
            for &o in &open {
                if !(runs[o].x.eq(run.x)? && runs[o].y.eq(run.y)?) {
                    kept.push(o);
                }
            }
            open = kept;
        }
    }
    Ok(runs
        .into_iter()
        .zip(excluded)
        .filter(|(_, e)| !e)
        .map(|(r, _)| r)
        .collect())
}

/// `merge_runs`.
fn merge_runs(runs: Vec<Run>) -> R<Vec<Run>> {
    let mut groups: Vec<(i64, Vec<Run>)> = Vec::new();
    let mut index: HashMap<i64, usize> = HashMap::new();
    for run in runs {
        let key = run.y.to_i()?;
        match index.get(&key) {
            Some(&g) => groups[g].1.push(run),
            None => {
                index.insert(key, groups.len());
                groups.push((key, vec![run]));
            }
        }
    }
    let mut out = Vec::new();
    for (_, mut chars) in groups {
        sort_runs(&mut chars)?;
        let mut merged: Vec<Run> = Vec::new();
        for c in chars {
            match merged.last_mut() {
                Some(last) if last.mergable(&c)? => *last = last.plus(&c)?,
                _ => merged.push(c),
            }
        }
        out.extend(merged);
    }
    sort_runs(&mut out)?;
    Ok(out)
}

/// `PageLayout#to_s`.
fn layout(runs: &[Run], mediabox: &Rect) -> R<String> {
    if runs.is_empty() {
        return Ok(String::new());
    }
    let mut sum = Int(0);
    for run in runs {
        sum = sum.add(run.font_size)?;
    }
    let mut mean_font_size = sum.div(Float(runs.len() as f64))?;
    if mean_font_size.eq(Int(0))? {
        mean_font_size = Int(12);
    }
    let mut widths: Vec<Num> = runs
        .iter()
        .map(|r| r.width.div(Float(r.text.len() as f64)))
        .collect::<R<_>>()?;
    sort_nums(&mut widths)?;
    let median_glyph_width = widths[widths.len() / 2];
    let mut xs: Vec<Num> = runs.iter().map(|r| r.x).collect();
    sort_nums(&mut xs)?;
    let x_offset = xs[0];
    let mut ys: Vec<Num> = runs.iter().map(|r| r.y).collect();
    sort_nums(&mut ys)?;
    let lowest_y = ys[0];
    let y_offset = if lowest_y.gt(Int(0))? {
        Int(0)
    } else {
        lowest_y
    };
    let page_width = mediabox.width()?;
    let page_height = mediabox.height()?;
    let row_count = page_height.div(mean_font_size)?.floor()?;
    if row_count == 0 {
        return Ok(String::new());
    }
    let col_count = page_width
        .div(median_glyph_width)?
        .mul(Float(1.05))?
        .floor()?;
    if row_count < 0 || col_count < 0 || row_count.saturating_mul(col_count) > MAX_GRID {
        return Err(Unsupported("a page grid Rust does not lay out"));
    }
    let row_multiplier = page_height.to_f()?.div(Int(row_count).to_f()?)?;
    let col_multiplier = page_width.to_f()?.div(Int(col_count).to_f()?)?;
    let mut page: Vec<Vec<char>> = vec![vec![' '; col_count as usize]; row_count as usize];
    for run in runs {
        let x_pos = run.x.sub(x_offset)?.div(col_multiplier)?.round()?;
        let y_pos = row_count - run.y.sub(y_offset)?.div(row_multiplier)?.round()?;
        if y_pos <= row_count && y_pos >= 0 && x_pos <= col_count && x_pos >= 0 {
            let row = if y_pos == 0 {
                page.len() - 1
            } else {
                (y_pos - 1) as usize
            };
            let haystack = &mut page[row];
            let index = x_pos as usize;
            let end = (index + run.text.len()).min(haystack.len());
            haystack.splice(index..end, run.text.iter().copied());
        }
    }
    let lengths: Vec<usize> = page.iter().map(|l| strip_chars(l).len()).collect();
    let Some(first) = lengths.iter().position(|l| *l > 0) else {
        return Ok(String::new());
    };
    let last = lengths.iter().rposition(|l| *l > 0).map_or(0, |i| i + 1);
    Ok(page[first..last]
        .iter()
        .map(|row| rstrip_chars(row).iter().collect::<String>())
        .collect::<Vec<_>>()
        .join("\n"))
}

fn sort_nums(v: &mut [Num]) -> R<()> {
    let mut failed = false;
    v.sort_by(|a, b| match a.cmp(*b) {
        Ok(Some(o)) => o,
        _ => {
            failed = true;
            Ordering::Equal
        }
    });
    if failed {
        return Err(Unsupported("a NaN sorted"));
    }
    Ok(())
}

fn char_strip_space(c: &char) -> bool {
    u8::try_from(u32::from(*c)).is_ok_and(is_strip_space)
}

fn strip_chars(row: &[char]) -> &[char] {
    let start = row
        .iter()
        .position(|c| !char_strip_space(c))
        .unwrap_or(row.len());
    let end = row
        .iter()
        .rposition(|c| !char_strip_space(c))
        .map_or(start, |i| i + 1);
    &row[start..end.max(start)]
}

fn rstrip_chars(row: &[char]) -> &[char] {
    let end = row
        .iter()
        .rposition(|c| !char_strip_space(c))
        .map_or(0, |i| i + 1);
    &row[..end]
}

/// `EncodingUtils.string_to_utf8` for the `ActualText` of marked content.
fn string_to_utf8(s: &[u8]) -> R<Vec<char>> {
    if s.starts_with(&[0xFE, 0xFF]) {
        let units: Vec<u16> = s[2..]
            .chunks(2)
            .map(|p| {
                if p.len() == 2 {
                    Ok(u16::from_be_bytes([p[0], p[1]]))
                } else {
                    Err(Unsupported("an odd UTF-16 ActualText"))
                }
            })
            .collect::<R<_>>()?;
        return char::decode_utf16(units)
            .collect::<Result<Vec<char>, _>>()
            .map_err(|_| Unsupported("an invalid UTF-16 ActualText"));
    }
    Ok(s.iter()
        .map(|b| {
            let cp = pdfdoc(*b).unwrap_or(u32::from(*b));
            char::from_u32(cp).unwrap_or('\u{FFFD}')
        })
        .collect())
}

fn pdfdoc(b: u8) -> Option<u32> {
    Some(match b {
        0x18 => 0x02D8,
        0x19 => 0x02C7,
        0x1A => 0x02C6,
        0x1B => 0x02D9,
        0x1C => 0x02DD,
        0x1D => 0x02DB,
        0x1E => 0x02DA,
        0x1F => 0x02DC,
        0x80 => 0x2022,
        0x81 => 0x2020,
        0x82 => 0x2021,
        0x83 => 0x2026,
        0x84 => 0x2014,
        0x85 => 0x2013,
        0x86 => 0x0192,
        0x87 => 0x2044,
        0x88 => 0x2039,
        0x89 => 0x203A,
        0x8A => 0x2212,
        0x8B => 0x2030,
        0x8C => 0x201E,
        0x8D => 0x201C,
        0x8E => 0x201D,
        0x8F => 0x2018,
        0x90 => 0x2019,
        0x91 => 0x201A,
        0x92 => 0x2122,
        0x93 => 0xFB01,
        0x94 => 0xFB02,
        0x95 => 0x0141,
        0x96 => 0x0152,
        0x97 => 0x0160,
        0x98 => 0x0178,
        0x99 => 0x017D,
        0x9A => 0x0131,
        0x9B => 0x0142,
        0x9C => 0x0153,
        0x9D => 0x0161,
        0x9E => 0x017E,
        0xA0 => 0x20AC,
        _ => return None,
    })
}

/// One `PDF::Reader::Page`.
pub struct Page<'d, 'a> {
    objects: &'d Objects<'a>,
    page_ref: Obj,
    page_object: Rc<Dict>,
}

#[derive(Clone)]
struct GState {
    char_spacing: Num,
    word_spacing: Num,
    h_scaling: Num,
    text_leading: Num,
    text_font: Option<Name>,
    text_font_size: Num,
    text_rise: Num,
    ctm: Matrix,
}

impl GState {
    fn default() -> Self {
        GState {
            char_spacing: Int(0),
            word_spacing: Int(0),
            h_scaling: Float(1.0),
            text_leading: Int(0),
            text_font: None,
            text_font_size: Int(0),
            text_rise: Int(0),
            ctm: Matrix::identity(),
        }
    }
}

/// `PageTextReceiver` with its `PageState`.
/// A page's (or form's) fonts by resource name.
type Fonts = Rc<Vec<(Name, Rc<Font>)>>;

struct Receiver<'d, 'a> {
    objects: &'d Objects<'a>,
    rotate: i64,
    font_stack: Vec<Fonts>,
    xobject_stack: Vec<Rc<Dict>>,
    stack: Vec<GState>,
    text_matrix: Matrix,
    text_line_matrix: Matrix,
    font_size: Option<Num>,
    trm: Option<Matrix>,
    characters: Vec<Run>,
    actual_text: Option<Obj>,
    actual_text_consumed: bool,
    forms: usize,
}

impl<'d, 'a> Page<'d, 'a> {
    /// `Page.new(objects, pagenum)`.
    pub fn new(objects: &'d Objects<'a>, pagenum: usize) -> R<Self> {
        let refs = objects.page_references()?;
        let page_ref = refs.get(pagenum - 1).cloned().unwrap_or(Obj::Null);
        let page_object = objects.deref_hash(&page_ref)?.unwrap_or_default();
        if page_object.0.is_empty() {
            return Err(Unsupported("Missing data for page"));
        }
        Ok(Page {
            objects,
            page_ref,
            page_object,
        })
    }

    fn attributes(&self) -> R<Dict> {
        let mut chain: Vec<Rc<Dict>> = vec![self.page_object.clone()];
        let mut seen: Vec<Ref> = Vec::new();
        match &self.page_ref {
            Obj::Ref(r) => seen.push(*r),
            Obj::Dict(_) => {}
            _ => return Err(Unsupported("a page reference Rust does not follow")),
        }
        let mut origin = self.page_object.at(b"Parent");
        loop {
            let r = match origin {
                Obj::Null => break,
                Obj::Ref(r) => r,
                _ => return Err(Unsupported("a Parent that is not a reference")),
            };
            if r.generation > 0xFFFF || seen.contains(&r) {
                return Err(Unsupported("loop found in ancestor path"));
            }
            let obj = self
                .objects
                .deref_hash(&Obj::Ref(r))?
                .ok_or(Unsupported("parent must not be nil"))?;
            let mut inheritable = Dict::default();
            for (k, v) in &obj.0 {
                if [
                    &b"Resources"[..],
                    b"MediaBox",
                    b"CropBox",
                    b"Rotate",
                    b"Parent",
                ]
                .contains(&&**k)
                {
                    inheritable.insert(k.clone(), v.clone());
                }
            }
            seen.push(r);
            origin = obj.at(b"Parent");
            chain.push(Rc::new(inheritable));
            if chain.len() > 200 {
                return Err(Unsupported("page tree too deep"));
            }
        }
        let mut attributes = Dict::default();
        for d in chain.iter().rev() {
            for (k, v) in &d.0 {
                attributes.insert(k.clone(), v.clone());
            }
        }
        if !attributes.at(b"MediaBox").truthy() {
            attributes.insert(
                Rc::from(&b"MediaBox"[..]),
                Obj::Array(Rc::new(
                    [0, 0, 612, 792].iter().map(|v| Obj::Num(Int(*v))).collect(),
                )),
            );
        }
        Ok(attributes)
    }

    fn rotate(&self, attributes: &Dict) -> R<i64> {
        let value = match attributes.at(b"Rotate") {
            Obj::Null => 0,
            Obj::Num(n) => n.to_i()?,
            _ => return Err(Unsupported("Rotate")),
        };
        Ok(if [0, 90, 180, 270].contains(&value) {
            value
        } else {
            0
        })
    }

    /// `rectangles`: the media box and the crop box.
    fn rectangles(&self) -> R<(Rect, Rect)> {
        let attributes = self.attributes()?;
        let o = self.objects;
        let mediabox = o
            .deref_array_of_numbers(&attributes.at(b"MediaBox"))?
            .unwrap_or_default();
        let cropbox = o
            .deref_array_of_numbers(&attributes.at(b"CropBox"))?
            .unwrap_or_else(|| mediabox.clone());
        let mut others = Vec::new();
        for key in [&b"BleedBox"[..], b"TrimBox", b"ArtBox"] {
            others.push(
                o.deref_array_of_numbers(&attributes.at(key))?
                    .unwrap_or_else(|| cropbox.clone()),
            );
        }
        let mut media = Rect::from_array(&mediabox)?;
        let mut crop = Rect::from_array(&cropbox)?;
        for other in &others {
            Rect::from_array(other)?;
        }
        let rotate = self.rotate(&self.attributes()?)?;
        if rotate > 0 {
            media.apply_rotation(rotate)?;
            crop.apply_rotation(rotate)?;
        }
        Ok((media, crop))
    }

    fn resources(&self, attributes: &Dict) -> R<Rc<Dict>> {
        Ok(self
            .objects
            .deref_hash(&attributes.at(b"Resources"))?
            .unwrap_or_default())
    }

    /// `text`.
    pub fn text(&self) -> R<String> {
        let attributes = self.attributes()?;
        let resources = self.resources(&attributes)?;
        // `page=`: PageState.new.
        let fonts = build_fonts(self.objects, &resources)?;
        let xobjects = xobjects(self.objects, &resources)?;
        self.objects.deref_hash_deep(&resources.at(b"ColorSpace"))?;
        let mut receiver = Receiver {
            objects: self.objects,
            rotate: self.rotate(&attributes)?,
            font_stack: vec![fonts],
            xobject_stack: vec![xobjects],
            stack: vec![GState::default()],
            text_matrix: Matrix::identity(),
            text_line_matrix: Matrix::identity(),
            font_size: None,
            trm: None,
            characters: Vec::new(),
            actual_text: None,
            actual_text_consumed: false,
            forms: 0,
        };
        let content = self.raw_content()?;
        let mut parser = Parser::new(
            Buffer::new(&content, 0, true)?,
            &OPERATORS,
            Some(self.objects),
            false,
        );
        let mut params: Vec<Obj> = Vec::new();
        loop {
            let token = parser.parse_token()?;
            if !token.truthy() {
                break;
            }
            match token {
                Obj::Token(op) if OPERATORS.contains(&&*op) => {
                    receiver.operator(&op, &params)?;
                    params.clear();
                }
                other => params.push(other),
            }
        }
        // `runs`.
        let (media, crop) = self.rectangles()?;
        let mut runs = Vec::new();
        for run in std::mem::take(&mut receiver.characters) {
            if crop.contains_xy(run.x, run.y)? {
                runs.push(run);
            }
        }
        let mut nonzero = Vec::new();
        for run in runs {
            if !run.width.eq(Int(0))? {
                nonzero.push(run);
            }
        }
        let runs: Vec<Run> = exclude_redundant_runs(nonzero)?
            .into_iter()
            .filter(|r| !r.text.is_empty())
            .collect();
        let runs = merge_runs(runs)?;
        // `PageLayout.new(runs, rectangles[:MediaBox])`: the same boxes again.
        layout(&runs, &media)
    }

    fn raw_content(&self) -> R<Vec<u8>> {
        let contents = self
            .objects
            .deref_stream_or_array(&self.page_object.at(b"Contents"))?;
        let mut flat = Vec::new();
        flatten(&contents, &mut flat, 0)?;
        let mut parts: Vec<Rc<Vec<u8>>> = Vec::new();
        for obj in flat {
            if matches!(obj, Obj::Null) {
                continue;
            }
            match self.objects.deref_stream(&obj)? {
                StreamOr::Nil => {}
                StreamOr::Stream(s) => parts.push(s.unfiltered_data()?),
                StreamOr::NotStream => {
                    return Err(Unsupported("expected object to be a Stream or nil"));
                }
            }
        }
        Ok(parts
            .iter()
            .map(|p| p.as_slice())
            .collect::<Vec<_>>()
            .join(&b' '))
    }
}

/// `[contents].flatten`.
fn flatten(obj: &Obj, out: &mut Vec<Obj>, depth: usize) -> R<()> {
    if depth > 50 {
        return Err(Unsupported("nested contents"));
    }
    match obj {
        Obj::Array(a) => {
            for o in a.iter() {
                flatten(o, out, depth + 1)?;
            }
        }
        o => out.push(o.clone()),
    }
    Ok(())
}

/// `build_fonts(resources.fonts)` (and `FormXObject#font_objects`).
fn build_fonts(objects: &Objects, resources: &Dict) -> R<Fonts> {
    let fonts = objects
        .deref_hash_deep(&resources.at(b"Font"))?
        .unwrap_or_default();
    let mut out = Vec::new();
    for (label, font) in &fonts.0 {
        let dict = objects.deref_hash(font)?.unwrap_or_default();
        out.push((label.clone(), Rc::new(Font::new(objects, &dict, 0)?)));
    }
    Ok(Rc::new(out))
}

/// `Resources#xobjects`: every value a stream.
fn xobjects(objects: &Objects, resources: &Dict) -> R<Rc<Dict>> {
    let dict = objects
        .deref_hash_deep(&resources.at(b"XObject"))?
        .unwrap_or_default();
    if dict.0.iter().any(|(_, v)| !matches!(v, Obj::Stream(_))) {
        return Err(Unsupported("Expected a stream"));
    }
    Ok(dict)
}

/// `TypeCheck.cast_to_numeric!`, for what Rust reads as Ruby.
fn numeric(params: &[Obj], i: usize) -> R<Num> {
    match params.get(i) {
        None | Some(Obj::Null) => Ok(Int(0)),
        Some(Obj::Num(n)) => Ok(*n),
        Some(_) => Err(Unsupported("an operand Rust does not cast as Ruby")),
    }
}

/// `TypeCheck.cast_to_string!`.
fn string(params: &[Obj], i: usize) -> R<Rc<[u8]>> {
    match params.get(i) {
        None | Some(Obj::Null) => Ok(Rc::from(&b""[..])),
        Some(Obj::Str(s) | Obj::Token(s)) => Ok(s.clone()),
        Some(_) => Err(Unsupported("a text operand that is not a string")),
    }
}

/// `TypeCheck.cast_to_symbol`.
fn symbol(params: &[Obj], i: usize) -> R<Option<Name>> {
    match params.get(i) {
        None | Some(Obj::Null) => Ok(None),
        Some(Obj::Name(n) | Obj::Str(n) | Obj::Token(n)) => Ok(Some(n.clone())),
        Some(_) => Err(Unsupported("Unable to cast to symbol")),
    }
}

impl<'d, 'a> Receiver<'d, 'a> {
    fn state(&mut self) -> R<&mut GState> {
        self.stack
            .last_mut()
            .ok_or(Unsupported("the graphics state stack is empty"))
    }

    fn operator(&mut self, op: &[u8], p: &[Obj]) -> R<()> {
        match op {
            b"q" => {
                let top = self.state()?.clone();
                self.stack.push(top);
                if self.stack.len() > 10_000 {
                    return Err(Unsupported("graphics state stack too deep"));
                }
            }
            b"Q" => {
                self.stack.pop();
            }
            b"cm" => {
                let m = [
                    numeric(p, 0)?,
                    numeric(p, 1)?,
                    numeric(p, 2)?,
                    numeric(p, 3)?,
                    numeric(p, 4)?,
                    numeric(p, 5)?,
                ];
                self.concatenate_matrix(m)?;
            }
            b"BT" => {
                self.text_matrix = Matrix::identity();
                self.text_line_matrix = Matrix::identity();
                self.font_size = None;
            }
            b"ET" => {}
            b"Tc" => {
                let v = numeric(p, 0)?;
                self.state()?.char_spacing = v;
            }
            b"Tz" => {
                let v = numeric(p, 0)?.div(Float(100.0))?;
                self.state()?.h_scaling = v;
            }
            b"Tf" => {
                let label = symbol(p, 0)?;
                let size = numeric(p, 1)?;
                let state = self.state()?;
                state.text_font = label;
                state.text_font_size = size;
            }
            b"TL" => {
                let v = numeric(p, 0)?;
                self.state()?.text_leading = v;
            }
            b"Tr" => {
                numeric(p, 0)?;
                self.state()?;
            }
            b"Ts" => {
                let v = numeric(p, 0)?;
                self.state()?.text_rise = v;
            }
            b"Tw" => {
                let v = numeric(p, 0)?;
                self.state()?.word_spacing = v;
            }
            b"Td" => {
                let (x, y) = (numeric(p, 0)?, numeric(p, 1)?);
                self.move_text_position(x, y)?;
            }
            b"TD" => {
                let (x, y) = (numeric(p, 0)?, numeric(p, 1)?);
                let leading = Int(-1).mul(y)?;
                self.state()?.text_leading = leading;
                self.move_text_position(x, y)?;
            }
            b"Tm" => {
                let m = Matrix::new([
                    numeric(p, 0)?,
                    numeric(p, 1)?,
                    numeric(p, 2)?,
                    numeric(p, 3)?,
                    numeric(p, 4)?,
                    numeric(p, 5)?,
                ]);
                self.text_matrix = m;
                self.text_line_matrix = m;
                self.font_size = None;
                self.trm = None;
            }
            b"T*" => self.move_to_start_of_next_line()?,
            b"Tj" => {
                let s = string(p, 0)?;
                self.internal_show_text(&s)?;
            }
            b"TJ" => {
                let Some(Obj::Array(items)) = p.first() else {
                    return Err(Unsupported("TJ operator expects a single Array argument"));
                };
                for item in items.iter() {
                    match item {
                        Obj::Str(s) | Obj::Token(s) => self.internal_show_text(s)?,
                        Obj::Num(n) => self.process_glyph_displacement(Int(0), *n, false)?,
                        _ => {}
                    }
                }
            }
            b"'" => {
                let s = string(p, 0)?;
                self.move_to_start_of_next_line()?;
                self.internal_show_text(&s)?;
            }
            b"\"" => {
                let (aw, ac, s) = (numeric(p, 0)?, numeric(p, 1)?, string(p, 2)?);
                self.state()?.word_spacing = aw;
                self.state()?.char_spacing = ac;
                self.move_to_start_of_next_line()?;
                self.internal_show_text(&s)?;
            }
            b"Do" => {
                let label = symbol(p, 0)?;
                self.invoke_xobject(label)?;
            }
            b"BDC" => {
                if p.len() != 2 {
                    return Err(Unsupported("BDC arity"));
                }
                if let Obj::Dict(properties) = &p[1] {
                    let actual = properties.at(b"ActualText");
                    if actual.truthy() {
                        self.actual_text = Some(actual);
                        self.actual_text_consumed = false;
                    }
                }
            }
            b"EMC" => {
                if !p.is_empty() {
                    return Err(Unsupported("EMC arity"));
                }
                self.actual_text = None;
                self.actual_text_consumed = false;
            }
            _ => {}
        }
        Ok(())
    }

    fn concatenate_matrix(&mut self, m: [Num; 6]) -> R<()> {
        let ctm = self.state()?.ctm;
        let mut new = Matrix::new(m);
        new.multiply(ctm)?;
        self.state()?.ctm = new;
        self.trm = None;
        Ok(())
    }

    fn move_text_position(&mut self, x: Num, y: Num) -> R<()> {
        self.text_line_matrix.prepend_translation(x, y)?;
        self.text_matrix = self.text_line_matrix;
        self.font_size = None;
        self.trm = None;
        Ok(())
    }

    fn move_to_start_of_next_line(&mut self) -> R<()> {
        let leading = self.state()?.text_leading.neg()?;
        self.move_text_position(Int(0), leading)
    }

    fn text_rendering_matrix(&mut self) -> R<Matrix> {
        if let Some(trm) = self.trm {
            return Ok(trm);
        }
        let state = self.state()?.clone();
        let mut m = Matrix::new([
            state.text_font_size.mul(state.h_scaling)?,
            Int(0),
            Int(0),
            state.text_font_size,
            Int(0),
            state.text_rise,
        ]);
        m.multiply(self.text_matrix)?;
        m.multiply(state.ctm)?;
        self.trm = Some(m);
        Ok(m)
    }

    fn state_font_size(&mut self) -> R<Num> {
        if let Some(fs) = self.font_size {
            return Ok(fs);
        }
        let trm = self.text_rendering_matrix()?;
        let bl_y = trm.f;
        let tr_y = trm.b.mul(Int(1))?.add(trm.d.mul(Int(1))?)?.add(trm.f)?;
        let fs = bl_y.sub(tr_y)?.abs()?.round_digits(10)?;
        self.font_size = Some(fs);
        Ok(fs)
    }

    fn current_font(&mut self) -> R<Rc<Font>> {
        let label = self.state()?.text_font.clone();
        let Some(label) = label else {
            return Err(Unsupported("current font is invalid"));
        };
        for fonts in &self.font_stack {
            if let Some((_, font)) = fonts.iter().find(|(l, _)| *l == label) {
                return Ok(font.clone());
            }
        }
        Err(Unsupported("current font is invalid"))
    }

    fn internal_show_text(&mut self, s: &[u8]) -> R<()> {
        let font = self.current_font()?;
        for code in font.unpack(s) {
            let trm = self.text_rendering_matrix()?;
            let (x, y) = (trm.e, trm.f);
            let (x, y) = match self.rotate {
                90 => (y, x.mul(Int(-1))?),
                180 => (x.mul(Int(-1))?, y.mul(Int(-1))?),
                270 => (y.mul(Int(-1))?, x),
                _ => (x, y),
            };
            let mut utf8: Vec<char> = font.to_utf8(code)?.chars().collect();
            if let Some(text) = &self.actual_text {
                if !self.actual_text_consumed {
                    let Some(bytes) = text.as_bytes() else {
                        return Err(Unsupported("an ActualText that is not a string"));
                    };
                    utf8 = string_to_utf8(bytes)?;
                    self.actual_text_consumed = true;
                } else {
                    utf8 = Vec::new();
                }
            }
            let glyph_width = font.glyph_width_in_text_space(code)?;
            let font_size = self.state_font_size()?;
            let scaled = glyph_width.mul(font_size)?.mul(Int(1))?;
            let space = utf8.len() == 1 && utf8[0] == ' ';
            if !space {
                let font_size = self.state_font_size()?;
                self.characters.push(Run {
                    x,
                    y,
                    width: scaled,
                    font_size,
                    text: utf8,
                });
                if self.characters.len() > 2_000_000 {
                    return Err(Unsupported("too many glyphs"));
                }
            }
            self.process_glyph_displacement(glyph_width, Int(0), space)?;
        }
        Ok(())
    }

    fn process_glyph_displacement(&mut self, w0: Num, tj: Num, word_boundary: bool) -> R<()> {
        let state = self.state()?.clone();
        let fs = state.text_font_size;
        let tc = state.char_spacing;
        let tw = if word_boundary {
            state.word_spacing
        } else {
            Int(0)
        };
        let th = state.h_scaling;
        let tx = if is1(th)? && is0(tj)? && is0(tc)? && is0(tw)? {
            w0.mul(fs)?
        } else if !is0(tj)? {
            w0.sub(tj.div(Float(1000.0))?)?.mul(fs)?.mul(th)?
        } else {
            w0.mul(fs)?.add(tc)?.add(tw)?.mul(th)?
        };
        self.text_matrix.prepend_translation(tx, Int(0))?;
        self.trm = None;
        Ok(())
    }

    fn invoke_xobject(&mut self, label: Option<Name>) -> R<()> {
        let top = self.state()?.clone();
        self.stack.push(top);
        let xobject = label
            .and_then(|label| {
                self.xobject_stack
                    .iter()
                    .find_map(|x| x.get(&label).cloned())
            })
            .ok_or(Unsupported("XObject not found"))?;
        let Obj::Stream(xobject) = xobject else {
            return Err(Unsupported("XObject not a stream"));
        };
        let matrix = xobject.dict.at(b"Matrix");
        if matrix.truthy() {
            let Obj::Array(m) = &matrix else {
                return Err(Unsupported("Matrix"));
            };
            let nums: Vec<Num> = m
                .iter()
                .map(|v| v.as_num().ok_or(Unsupported("Matrix")))
                .collect::<R<_>>()?;
            let nums: [Num; 6] = nums.try_into().map_err(|_| Unsupported("Matrix arity"))?;
            self.concatenate_matrix(nums)?;
        }
        if xobject.dict.at(b"Subtype").is_name(b"Form") {
            self.forms += 1;
            if self.forms > MAX_FORMS {
                return Err(Unsupported("form XObjects nested too deep"));
            }
            let resources = self
                .objects
                .deref_hash(&xobject.dict.at(b"Resources"))?
                .unwrap_or_default();
            let fonts = build_fonts(self.objects, &resources)?;
            self.font_stack.insert(0, fonts);
            self.xobject_stack
                .insert(0, xobjects(self.objects, &resources)?);
            // `FormXObject#walk`: every token first, then the operators.
            let content = xobject.unfiltered_data()?;
            let mut parser = Parser::new(
                Buffer::new(&content, 0, true)?,
                &OPERATORS,
                Some(self.objects),
                false,
            );
            let mut tokens = Vec::new();
            loop {
                let token = parser.parse_token()?;
                if !token.truthy() {
                    break;
                }
                tokens.push(token);
            }
            let mut params: Vec<Obj> = Vec::new();
            for token in tokens {
                match token {
                    Obj::Token(op) if OPERATORS.contains(&&*op) => {
                        self.operator(&op, &params)?;
                        params.clear();
                    }
                    other => params.push(other),
                }
            }
            self.font_stack.remove(0);
            self.xobject_stack.remove(0);
            self.forms -= 1;
        }
        self.stack.pop();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(x: f64, y: f64, w: f64, text: &str) -> Run {
        Run {
            x: Float(x),
            y: Float(y),
            width: Float(w),
            font_size: Float(10.0),
            text: text.chars().collect(),
        }
    }

    #[test]
    fn merges_runs_as_pdf_reader() {
        let runs = vec![
            run(10.0, 700.0, 5.0, "a"),
            run(15.0, 700.0, 5.0, "b"),
            run(30.0, 700.0, 5.0, "c"),
            run(10.0, 680.0, 5.0, "d"),
        ];
        let merged = merge_runs(runs).unwrap();
        let texts: Vec<String> = merged.iter().map(|r| r.text.iter().collect()).collect();
        assert_eq!(texts, vec!["ab c", "d"]);
    }

    #[test]
    fn drops_a_run_drawn_twice() {
        let runs = vec![run(10.0, 700.0, 5.0, "a"), run(10.5, 700.0, 5.0, "a")];
        assert_eq!(exclude_redundant_runs(runs).unwrap().len(), 1);
        let runs = vec![run(10.0, 700.0, 5.0, "a"), run(10.0, 700.5, 5.0, "a")];
        assert!(exclude_redundant_runs(runs).is_err());
    }
}
