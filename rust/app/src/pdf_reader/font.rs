//! `PDF::Reader::Font` (font.rb) with what it builds: `Encoding` (encoding.rb), `GlyphHash`
//! (glyph_hash.rb), `CMap` (cmap.rb), `FontDescriptor` (font_descriptor.rb), `CidWidths`
//! (cid_widths.rb) and the `WidthCalculator`s. The data files are the tables
//! `fixtures/pdf_reader_tables.rb` writes from the gem. A width read from an embedded TrueType
//! program (`TTFunk`) is [`Unsupported`].

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::OnceLock;

use super::buffer::Buffer;
use super::num::Num;
use super::objects::{Objects, StreamOr};
use super::parser::{Dict, Name, Obj, Parser};
use super::{R, Unsupported};

const UNKNOWN_CHAR: i64 = 0x25AF;
const CONTROL_CHARS: [i64; 29] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 11, 12, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28,
    29, 30, 31,
];

struct Tables {
    encodings: HashMap<String, HashMap<i64, i64>>,
    by_name: HashMap<Vec<u8>, i64>,
    by_codepoint: HashMap<i64, Vec<Vec<u8>>>,
    afm: HashMap<String, HashMap<Vec<u8>, i64>>,
}

fn tables() -> &'static Tables {
    static TABLES: OnceLock<Tables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let lines = |text: &'static str| text.lines().filter(|l| !l.starts_with('#'));
        let mut encodings: HashMap<String, HashMap<i64, i64>> = HashMap::new();
        let mut current = String::new();
        for line in lines(include_str!("tables/encodings.txt")) {
            if let Some(name) = line.strip_prefix("encoding ") {
                current = name.to_string();
                encodings.entry(current.clone()).or_default();
            } else {
                let (code, cp) = line.split_once(' ').expect("code and code point");
                encodings
                    .get_mut(&current)
                    .expect("an encoding")
                    .insert(code.parse().expect("code"), cp.parse().expect("code point"));
            }
        }
        let mut by_name = HashMap::new();
        let mut by_codepoint: HashMap<i64, Vec<Vec<u8>>> = HashMap::new();
        for line in lines(include_str!("tables/glyphlist.txt")) {
            let (name, cp) = line.split_once(' ').expect("name and code point");
            let cp: i64 = cp.parse().expect("code point");
            by_name.insert(name.as_bytes().to_vec(), cp);
            by_codepoint
                .entry(cp)
                .or_default()
                .push(name.as_bytes().to_vec());
        }
        let mut afm: HashMap<String, HashMap<Vec<u8>, i64>> = HashMap::new();
        for line in lines(include_str!("tables/afm.txt")) {
            if let Some(name) = line.strip_prefix("font ") {
                current = name.to_string();
                afm.entry(current.clone()).or_default();
            } else {
                let (name, wx) = line.split_once(' ').expect("name and width");
                afm.get_mut(&current)
                    .expect("a font")
                    .insert(name.as_bytes().to_vec(), wx.parse().expect("width"));
            }
        }
        Tables {
            encodings,
            by_name,
            by_codepoint,
            afm,
        }
    })
}

fn default_mapping() -> HashMap<i64, i64> {
    (0..256)
        .map(|i| {
            (
                i,
                if CONTROL_CHARS.contains(&i) {
                    UNKNOWN_CHAR
                } else {
                    i
                },
            )
        })
        .collect()
}

/// `GlyphHash#name_to_unicode`.
fn name_to_unicode(name: &[u8]) -> R<Option<i64>> {
    let s: Vec<u8> = name.iter().copied().filter(|b| *b != b'_').collect();
    if s.contains(&b'\n') {
        return Err(Unsupported("a glyph name with a line break"));
    }
    if let Some(cp) = tables().by_name.get(&s) {
        return Ok(Some(*cp));
    }
    let hex = |digits: &[u8]| {
        i64::from_str_radix(std::str::from_utf8(digits).unwrap_or("0"), 16).unwrap_or(0)
    };
    let dec = |digits: &[u8]| {
        std::str::from_utf8(digits)
            .unwrap_or("0")
            .parse::<i64>()
            .unwrap_or(0)
    };
    let upper_hex = |b: &u8| b.is_ascii_digit() || (b'A'..=b'F').contains(b);
    let n = s.len();
    if s.first() == Some(&b'X') && (3..=5).contains(&n) && s[1..].iter().all(u8::is_ascii_hexdigit)
    {
        return Ok(Some(hex(&s[1..])));
    }
    if s.starts_with(b"uni") && n == 7 && s[3..].iter().all(upper_hex) {
        return Ok(Some(hex(&s[3..7])));
    }
    if s.first() == Some(&b'u') && (5..=7).contains(&n) && s[1..].iter().all(upper_hex) {
        return Ok(Some(hex(&s[1..])));
    }
    if n >= 2
        && s[0].is_ascii_alphabetic()
        && (2..=6).contains(&n)
        && s[1..].iter().all(u8::is_ascii_digit)
    {
        return Ok(Some(dec(&s[1..])));
    }
    if n >= 4
        && s[0].is_ascii_alphabetic()
        && s[1].is_ascii_alphabetic()
        && (4..=7).contains(&n)
        && s[2..].iter().all(u8::is_ascii_digit)
    {
        return Ok(Some(dec(&s[2..])));
    }
    Ok(None)
}

fn valid_unicode_scalar(cp: i64) -> bool {
    (0..=0xD7FF).contains(&cp) || (0xE000..=0x10FFFF).contains(&cp)
}

/// `[codepoints].pack("U*")` for code points Rust can write as UTF-8.
fn pack_u(codepoints: &[i64]) -> R<String> {
    codepoints
        .iter()
        .map(|cp| {
            u32::try_from(*cp)
                .ok()
                .and_then(char::from_u32)
                .ok_or(Unsupported("a code point pack(U) writes as invalid UTF-8"))
        })
        .collect()
}

/// What `Encoding.new` was given.
pub enum EncArg<'d> {
    Name(Name),
    Dict(&'d Dict),
    /// A stream (`respond_to?(:to_sym)` is false): `StandardEncoding`.
    Other,
}

pub struct Encoding {
    /// `@enc_name`: a name, or anything else (`nil`, ...), which reads as `StandardEncoding`.
    enc_name: Option<Name>,
    pub two_byte: bool,
    mapping: HashMap<i64, i64>,
    differences: HashMap<i64, Name>,
    string_cache: RefCell<HashMap<i64, String>>,
}

impl Encoding {
    pub fn new(enc: EncArg) -> R<Self> {
        let enc_name: Option<Name> = match &enc {
            EncArg::Name(n) => Some(n.clone()),
            EncArg::Other => Some(Rc::from(&b"StandardEncoding"[..])),
            EncArg::Dict(d) => {
                let value = match d.at(b"Encoding") {
                    v if v.truthy() => v,
                    _ => d.at(b"BaseEncoding"),
                };
                match value {
                    Obj::Name(n) => Some(n),
                    Obj::Null | Obj::Bool(false) => None,
                    // A reference or another type: compared with nothing, read as standard.
                    _ => return Err(Unsupported("an odd BaseEncoding")),
                }
            }
        };
        let name = enc_name.as_deref().unwrap_or(b"");
        let two_byte = matches!(name, b"Identity-H" | b"Identity-V" | b"UTF16Encoding");
        let file = match name {
            b"Identity-H" | b"Identity-V" | b"UTF16Encoding" => None,
            b"MacRomanEncoding"
            | b"MacExpertEncoding"
            | b"PDFDocEncoding"
            | b"SymbolEncoding"
            | b"WinAnsiEncoding"
            | b"ZapfDingbatsEncoding" => Some(String::from_utf8_lossy(name).into_owned()),
            _ => Some("StandardEncoding".to_string()),
        };
        let mapping = match file {
            Some(file) => tables().encodings[&file].clone(),
            None => default_mapping(),
        };
        let mut encoding = Encoding {
            enc_name,
            two_byte,
            mapping,
            differences: HashMap::new(),
            string_cache: RefCell::new(HashMap::new()),
        };
        if let EncArg::Dict(d) = enc {
            let diff = d.at(b"Differences");
            if diff.truthy() {
                let Obj::Array(diff) = diff else {
                    return Err(Unsupported("diff must be an Array"));
                };
                let mut byte: i64 = 0;
                for val in diff.iter() {
                    match val {
                        Obj::Num(n) => byte = n.to_i()?,
                        Obj::Name(name) => {
                            if let Some(cp) = name_to_unicode(name)? {
                                encoding.differences.insert(byte, name.clone());
                                encoding.mapping.insert(byte, cp);
                                byte = byte.checked_add(1).ok_or(Unsupported("Bignum"))?;
                            }
                        }
                        // `name_to_unicode` answers nil for anything but a Symbol.
                        _ => {}
                    }
                }
            }
        }
        Ok(encoding)
    }

    fn identity(&self) -> bool {
        matches!(
            self.enc_name.as_deref(),
            Some(b"Identity-H" | b"Identity-V")
        )
    }

    /// `unpack`: `n*` or `C*`.
    pub fn unpack(&self, data: &[u8]) -> Vec<i64> {
        if self.two_byte {
            data.as_chunks::<2>()
                .0
                .iter()
                .map(|p| i64::from(u16::from_be_bytes(*p)))
                .collect()
        } else {
            data.iter().map(|b| i64::from(*b)).collect()
        }
    }

    pub fn int_to_utf8_string(&self, code: i64) -> R<String> {
        if let Some(s) = self.string_cache.borrow().get(&code) {
            return Ok(s.clone());
        }
        let codepoint = self.mapping.get(&code).copied().unwrap_or(code);
        let codepoint = if valid_unicode_scalar(codepoint) {
            codepoint
        } else {
            UNKNOWN_CHAR
        };
        let s = pack_u(&[codepoint])?;
        self.string_cache.borrow_mut().insert(code, s.clone());
        Ok(s)
    }

    /// `int_to_name`.
    fn int_to_name(&self, code: i64) -> Vec<Vec<u8>> {
        if self.identity() {
            Vec::new()
        } else if let Some(name) = self.differences.get(&code) {
            vec![name.to_vec()]
        } else if let Some(val) = self.mapping.get(&code) {
            tables().by_codepoint.get(val).cloned().unwrap_or_default()
        } else {
            Vec::new()
        }
    }
}

const CMAP_KEYWORDS: [&[u8]; 9] = [
    b"begincodespacerange",
    b"endcodespacerange",
    b"beginbfchar",
    b"endbfchar",
    b"beginbfrange",
    b"endbfrange",
    b"begin",
    b"begincmap",
    b"def",
];

/// `PDF::Reader::CMap`.
pub struct CMap {
    map: HashMap<i64, Vec<i64>>,
}

impl CMap {
    pub fn new(data: &[u8]) -> R<Self> {
        let mut cmap = CMap {
            map: HashMap::new(),
        };
        let mut parser = Parser::new(Buffer::new(data, 0, false)?, &CMAP_KEYWORDS, None, true);
        #[derive(PartialEq)]
        enum Mode {
            None,
            Char,
            Range,
        }
        let mut mode = Mode::None;
        let mut instructions: Vec<Obj> = Vec::new();
        loop {
            let token = parser.parse_token()?;
            if !token.truthy() {
                break;
            }
            if !matches!(token, Obj::Str(_) | Obj::Token(_) | Obj::Array(_)) {
                continue;
            }
            if token.is_text(b"beginbfchar") {
                mode = Mode::Char;
            } else if token.is_text(b"endbfchar") {
                cmap.bfchar(&instructions)?;
                instructions.clear();
                mode = Mode::None;
            } else if token.is_text(b"beginbfrange") {
                mode = Mode::Range;
            } else if token.is_text(b"endbfrange") {
                cmap.bfrange(&instructions)?;
                instructions.clear();
                mode = Mode::None;
            } else if mode == Mode::Char {
                if matches!(token, Obj::Array(_)) {
                    // `Array#to_s` is its inspect text.
                    return Err(Unsupported("an array in bfchar"));
                }
                instructions.push(token);
            } else if mode == Mode::Range {
                instructions.push(token);
            }
            if cmap.map.len() > 2_000_000 {
                return Err(Unsupported("CMap too large"));
            }
        }
        Ok(cmap)
    }

    pub fn decode(&self, c: i64) -> &[i64] {
        self.map.get(&c).map_or(&[], Vec::as_slice)
    }

    fn str_to_int(s: &[u8]) -> Vec<i64> {
        let mut unpacked: std::collections::VecDeque<i64> = if s.len() == 1 {
            s.iter().map(|b| i64::from(*b)).collect()
        } else {
            s.as_chunks::<2>()
                .0
                .iter()
                .map(|p| i64::from(u16::from_be_bytes(*p)))
                .collect()
        };
        let high = |v: i64| (0xD800..=0xDBFF).contains(&v);
        let mut result = Vec::new();
        while let Some(&first) = unpacked.front() {
            if unpacked.len() >= 2 && high(first) {
                let one = unpacked.pop_front().unwrap_or(0);
                let two = unpacked.pop_front().unwrap_or(0);
                result.push((one - 0xD800) * 0x400 + (two - 0xDC00) + 0x10000);
            } else if unpacked.len() == 1 && high(first) {
                unpacked.pop_front();
            } else {
                result.push(first);
                unpacked.pop_front();
            }
        }
        result
    }

    fn bfchar(&mut self, instructions: &[Obj]) -> R<()> {
        for pair in instructions.chunks(2) {
            let text = |o: Option<&Obj>| -> Vec<u8> {
                o.and_then(Obj::as_bytes)
                    .map(<[u8]>::to_vec)
                    .unwrap_or_default()
            };
            let find = Self::str_to_int(&text(pair.first()));
            let replace = Self::str_to_int(&text(pair.get(1)));
            if let (Some(first), false) = (find.first(), replace.is_empty()) {
                self.map.insert(*first, replace);
            }
        }
        Ok(())
    }

    fn bfrange(&mut self, instructions: &[Obj]) -> R<()> {
        for triple in instructions.chunks(3) {
            let (Some(start), Some(finish)) = (
                triple.first().and_then(Obj::as_bytes),
                triple.get(1).and_then(Obj::as_bytes),
            ) else {
                return Err(Unsupported("invalid bfrange section"));
            };
            let (start, finish) = (Self::str_to_int(start), Self::str_to_int(finish));
            match triple.get(2) {
                Some(Obj::Str(dst) | Obj::Token(dst)) => {
                    let dst = Self::str_to_int(dst);
                    let (Some(&s), Some(&e)) = (start.first(), finish.first()) else {
                        continue;
                    };
                    if dst.is_empty() {
                        continue;
                    }
                    for (idx, val) in (s..=e).enumerate() {
                        let idx = idx as i64;
                        let value = if dst.len() == 1 {
                            vec![dst[0] + idx]
                        } else {
                            vec![dst[0], dst[1] + 1]
                        };
                        self.map.insert(val, value);
                    }
                }
                Some(Obj::Array(dst)) => {
                    let (Some(&s), Some(&e)) = (start.first(), finish.first()) else {
                        continue;
                    };
                    for (idx, val) in (s..=e).enumerate() {
                        match dst.get(idx) {
                            None | Some(Obj::Null | Obj::Bool(false)) => {}
                            Some(Obj::Str(d) | Obj::Token(d)) => {
                                self.map.insert(val, Self::str_to_int(d));
                            }
                            Some(_) => return Err(Unsupported("bfrange destination")),
                        }
                    }
                }
                _ => return Err(Unsupported("invalid bfrange section")),
            }
        }
        Ok(())
    }
}

/// `PDF::Reader::FontDescriptor`: what the widths read, and the type checks of the rest.
pub struct FontDescriptor {
    missing_width: Num,
    is_ttf: bool,
}

impl FontDescriptor {
    fn new(ohash: &Objects, fd: &Dict) -> R<Self> {
        for key in [&b"Ascent"[..], b"Descent"] {
            ohash.deref_number(&fd.at(key))?;
        }
        let missing_width = ohash
            .deref_number(&fd.at(b"MissingWidth"))?
            .unwrap_or(Num::ZERO);
        ohash.deref_array_of_numbers(&fd.at(b"FontBBox"))?;
        for key in [&b"AvgWidth"[..], b"CapHeight"] {
            ohash.deref_number(&fd.at(key))?;
        }
        ohash.deref_integer(&fd.at(b"Flags"))?;
        ohash.deref_number(&fd.at(b"ItalicAngle"))?;
        ohash.deref_name(&fd.at(b"FontName"))?;
        for key in [&b"Leading"[..], b"MaxWidth", b"StemV", b"XHeight"] {
            ohash.deref_number(&fd.at(key))?;
        }
        ohash.deref_name(&fd.at(b"FontStretch"))?;
        ohash.deref_number(&fd.at(b"FontWeight"))?;
        ohash.deref_string(&fd.at(b"FontFamily"))?;
        let is_ttf = match ohash.deref_stream(&fd.at(b"FontFile2"))? {
            StreamOr::Nil => false,
            StreamOr::Stream(_) => true,
            StreamOr::NotStream => return Err(Unsupported("FontFile2 is not a stream")),
        };
        Ok(FontDescriptor {
            missing_width,
            is_ttf,
        })
    }

    /// `glyph_width`: `nil` without a TrueType program.
    fn glyph_width(&self) -> R<Option<Num>> {
        if self.is_ttf {
            return Err(Unsupported("a width from the embedded TrueType program"));
        }
        Ok(None)
    }
}

/// `CidWidths`: `Hash.new(default)` filled from `W`.
struct CidWidths {
    default: Num,
    widths: HashMap<i64, Obj>,
}

impl CidWidths {
    fn new(default: Num, array: &[Obj]) -> R<Self> {
        let mut widths = HashMap::new();
        let mut params: Vec<Obj> = Vec::new();
        let to_i = |o: &Obj| match o {
            Obj::Num(n) => n.to_i(),
            Obj::Null => Ok(0),
            _ => Err(Unsupported("CidWidths entry")),
        };
        for item in array {
            params.push(item.clone());
            if params.len() == 2 && matches!(params[1], Obj::Array(_)) {
                let first = to_i(&params[0])?;
                let Obj::Array(list) = &params[1] else {
                    unreachable!()
                };
                for (i, w) in list.iter().enumerate() {
                    widths.insert(first + i as i64, w.clone());
                }
                params.clear();
            } else if params.len() == 3 {
                let (first, last, width) =
                    (to_i(&params[0])?, to_i(&params[1])?, to_i(&params[2])?);
                if first > last {
                    return Err(Unsupported("CidWidths: first must be less than final"));
                }
                if last - first > 1_000_000 {
                    return Err(Unsupported("CidWidths range too long"));
                }
                for index in first..=last {
                    widths.insert(index, Obj::Num(Num::Int(width)));
                }
                params.clear();
            }
        }
        Ok(CidWidths { default, widths })
    }

    fn get(&self, code: i64) -> R<Num> {
        match self.widths.get(&code) {
            None => Ok(self.default),
            Some(Obj::Num(n)) => Ok(*n),
            Some(_) => Err(Unsupported("a CID width that is not a number")),
        }
    }
}

enum WidthCalc {
    TypeZero,
    BuiltIn(&'static HashMap<Vec<u8>, i64>),
    TypeOneOrThree,
    TrueType,
    Composite(CidWidths),
}

pub struct Font {
    pub subtype: Option<Name>,
    pub encoding: Encoding,
    widths: Vec<Num>,
    first_char: Option<i64>,
    tounicode: Option<CMap>,
    descendants: Vec<Font>,
    font_descriptor: Option<FontDescriptor>,
    font_matrix: Option<Vec<Num>>,
    calc: WidthCalc,
    cached_widths: RefCell<HashMap<i64, Num>>,
    utf8_cache: RefCell<HashMap<i64, String>>,
}

const BUILTINS: [&str; 14] = [
    "Courier",
    "Courier-Bold",
    "Courier-BoldOblique",
    "Courier-Oblique",
    "Helvetica",
    "Helvetica-Bold",
    "Helvetica-BoldOblique",
    "Helvetica-Oblique",
    "Symbol",
    "Times-Roman",
    "Times-Bold",
    "Times-BoldItalic",
    "Times-Italic",
    "ZapfDingbats",
];

impl Font {
    pub fn new(ohash: &Objects, obj: &Dict, depth: usize) -> R<Self> {
        if depth > 8 {
            return Err(Unsupported("fonts nested too deep"));
        }
        // extract_base_info
        let subtype = ohash.deref_name(&obj.at(b"Subtype"))?;
        let basefont = ohash.deref_name(&obj.at(b"BaseFont"))?;
        let encoding = match obj.at(b"Encoding") {
            Obj::Name(n) => Encoding::new(EncArg::Name(n))?,
            Obj::Dict(d) => Encoding::new(EncArg::Dict(&d))?,
            Obj::Stream(_) => Encoding::new(EncArg::Other)?,
            Obj::Null => {
                let name: &[u8] = match basefont.as_deref() {
                    Some(b"Symbol") => b"SymbolEncoding",
                    Some(b"ZapfDingbats") => b"ZapfDingbatsEncoding",
                    _ => b"StandardEncoding",
                };
                Encoding::new(EncArg::Name(Rc::from(name)))?
            }
            _ => return Err(Unsupported("Unexpected type for Encoding")),
        };
        let widths = ohash
            .deref_array_of_numbers(&obj.at(b"Widths"))?
            .unwrap_or_default();
        let first_char = ohash.deref_integer(&obj.at(b"FirstChar"))?;
        ohash.deref_integer(&obj.at(b"LastChar"))?;
        let cid_widths = ohash.deref_array(&obj.at(b"W"))?.unwrap_or_default();
        let cid_default_width = ohash
            .deref_number(&obj.at(b"DW"))?
            .unwrap_or(Num::Int(1000));
        let mut tounicode = None;
        if obj.at(b"ToUnicode").truthy() {
            match ohash.deref_stream(&obj.at(b"ToUnicode"))? {
                StreamOr::Stream(stream) => {
                    tounicode = Some(CMap::new(&stream.unfiltered_data()?)?);
                }
                StreamOr::Nil | StreamOr::NotStream => {}
            }
        }
        // extract_type3_info
        let is = |name: &[u8]| subtype.as_deref() == Some(name);
        let font_matrix = if is(b"Type3") {
            Some(
                ohash
                    .deref_array_of_numbers(&obj.at(b"FontMatrix"))?
                    .unwrap_or_else(|| {
                        vec![
                            Num::Float(0.001),
                            Num::Int(0),
                            Num::Int(0),
                            Num::Float(0.001),
                            Num::Int(0),
                            Num::Int(0),
                        ]
                    }),
            )
        } else {
            None
        };
        // extract_descriptor
        let font_descriptor = if obj.at(b"FontDescriptor").truthy() {
            let fd = ohash
                .deref_hash(&obj.at(b"FontDescriptor"))?
                .unwrap_or_default();
            Some(FontDescriptor::new(ohash, &fd)?)
        } else {
            None
        };
        // extract_descendants
        let mut descendants = Vec::new();
        if obj.at(b"DescendantFonts").truthy() {
            let list = ohash
                .deref_array(&obj.at(b"DescendantFonts"))?
                .unwrap_or_default();
            for desc in list.iter() {
                let dict = ohash.deref_hash(desc)?.unwrap_or_default();
                descendants.push(Font::new(ohash, &dict, depth + 1)?);
            }
        }
        // build_width_calculator
        let calc = if is(b"Type0") {
            WidthCalc::TypeZero
        } else if is(b"Type1") {
            if font_descriptor.is_none() {
                Self::built_in(basefont.as_deref())
            } else {
                WidthCalc::TypeOneOrThree
            }
        } else if is(b"Type3") {
            WidthCalc::TypeOneOrThree
        } else if is(b"TrueType") {
            if font_descriptor.is_some() {
                WidthCalc::TrueType
            } else {
                Self::built_in(basefont.as_deref())
            }
        } else if is(b"CIDFontType0") || is(b"CIDFontType2") {
            WidthCalc::Composite(CidWidths::new(cid_default_width, &cid_widths)?)
        } else {
            WidthCalc::TypeOneOrThree
        };
        Ok(Font {
            subtype,
            encoding,
            widths,
            first_char,
            tounicode,
            descendants,
            font_descriptor,
            font_matrix,
            calc,
            cached_widths: RefCell::new(HashMap::new()),
            utf8_cache: RefCell::new(HashMap::new()),
        })
    }

    fn built_in(basefont: Option<&[u8]>) -> WidthCalc {
        let name = basefont
            .and_then(|b| std::str::from_utf8(b).ok())
            .filter(|b| BUILTINS.contains(b))
            .unwrap_or("Times-Roman");
        WidthCalc::BuiltIn(&tables().afm[name])
    }

    pub fn unpack(&self, data: &[u8]) -> Vec<i64> {
        self.encoding.unpack(data)
    }

    /// `to_utf8(glyph_code)`.
    pub fn to_utf8(&self, code: i64) -> R<String> {
        match &self.tounicode {
            Some(cmap) => {
                if let Some(s) = self.utf8_cache.borrow().get(&code) {
                    return Ok(s.clone());
                }
                let s = pack_u(cmap.decode(code))?;
                self.utf8_cache.borrow_mut().insert(code, s.clone());
                Ok(s)
            }
            None => self.encoding.int_to_utf8_string(code),
        }
    }

    /// `glyph_width(code_point)`, cached.
    fn glyph_width(&self, code: i64) -> R<Num> {
        if let Some(w) = self.cached_widths.borrow().get(&code) {
            return Ok(*w);
        }
        let w = self.calc_width(code)?;
        self.cached_widths.borrow_mut().insert(code, w);
        Ok(w)
    }

    fn missing_width(&self) -> Num {
        self.font_descriptor
            .as_ref()
            .map_or(Num::ZERO, |fd| fd.missing_width)
    }

    /// `widths.fetch(code - first_char, missing_width.to_i).to_f` or `missing_width.to_f`.
    fn simple_width(&self, code: i64) -> R<Num> {
        match self.first_char {
            Some(first) if first <= code => match self.widths.get((code - first) as usize) {
                Some(w) => w.to_f(),
                None => Num::Int(self.missing_width().to_i()?).to_f(),
            },
            _ => self.missing_width().to_f(),
        }
    }

    fn calc_width(&self, code: i64) -> R<Num> {
        if code < 0 {
            return Ok(Num::ZERO);
        }
        match &self.calc {
            WidthCalc::TypeZero => match self.descendants.first() {
                Some(d) => d.glyph_width(code)?.to_f(),
                None => Ok(Num::ZERO),
            },
            WidthCalc::Composite(widths) => widths.get(code)?.to_f(),
            WidthCalc::TypeOneOrThree => {
                if self.widths.is_empty() {
                    Ok(Num::ZERO)
                } else {
                    self.simple_width(code)
                }
            }
            WidthCalc::TrueType => {
                if !self.widths.is_empty() {
                    return self.simple_width(code);
                }
                match self.font_descriptor.as_ref() {
                    Some(fd) => match fd.glyph_width()? {
                        Some(_) => Err(Unsupported("TrueType program widths")),
                        None => Ok(Num::ZERO),
                    },
                    None => Ok(Num::ZERO),
                }
            }
            WidthCalc::BuiltIn(metrics) => {
                let names = self.encoding.int_to_name(code);
                if let Some(wx) = names.iter().find_map(|n| metrics.get(n)) {
                    return Ok(Num::Int(*wx));
                }
                // `@font.widths[code_point - 1] || 0`: -1 is the last.
                let index = code - 1;
                let w = if index < 0 {
                    self.widths.last()
                } else {
                    self.widths.get(index as usize)
                };
                Ok(w.copied().unwrap_or(Num::ZERO))
            }
        }
    }

    /// `glyph_width_in_text_space`.
    pub fn glyph_width_in_text_space(&self, code: i64) -> R<Num> {
        let w = self.glyph_width(code)?;
        if self.subtype.as_deref() == Some(b"Type3") {
            let (x1, _) = self.font_matrix_transform(Num::ZERO, Num::ZERO)?;
            let (x2, _) = self.font_matrix_transform(w, Num::ZERO)?;
            x2.sub(x1)?.abs()?.round_digits(2)
        } else {
            w.div(Num::Float(1000.0))
        }
    }

    fn font_matrix_transform(&self, x: Num, y: Num) -> R<(Num, Num)> {
        let Some(m) = &self.font_matrix else {
            return Ok((x, y));
        };
        let at = |i: usize| m.get(i).copied().unwrap_or(Num::ZERO);
        let (a, b, c, d, e, f) = (at(0), at(1), at(2), at(3), at(4), at(5));
        if x.eq(Num::ZERO)? && y.eq(Num::ZERO)? {
            return Ok((e, f));
        }
        Ok((
            a.mul(x)?.add(c.mul(y)?)?.add(e)?,
            b.mul(x)?.add(d.mul(y)?)?.add(f)?,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glyph_names_as_pdf_reader() {
        for (name, cp) in [
            ("A", Some(65)),
            ("a_b", None),
            ("uni0041", Some(0x41)),
            ("uni004a", None),
            ("u1F600", Some(0x1F600)),
            ("X41", Some(0x41)),
            ("g123", Some(123)),
            ("gg12", Some(12)),
            ("g", Some(103)),
            ("g1", Some(1)),
            ("f_i", Some(0xFB01)),
        ] {
            assert_eq!(name_to_unicode(name.as_bytes()).unwrap(), cp, "{name}");
        }
    }

    #[test]
    fn reads_bfchar_and_bfrange() {
        let cmap = CMap::new(
            b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n\
              1 begincodespacerange <0000> <FFFF> endcodespacerange\n\
              2 beginbfchar <0003> <0020> <0024> <00410042> endbfchar\n\
              1 beginbfrange <0010> <0012> <0061> endbfrange\n\
              1 beginbfrange <0020> <0021> [<0031> <D83DDE00>] endbfrange\n\
              endcmap CMapName currentdict /CMap defineresource pop end end",
        )
        .unwrap();
        assert_eq!(cmap.decode(3), &[0x20]);
        assert_eq!(cmap.decode(0x24), &[0x41, 0x42]);
        assert_eq!(cmap.decode(0x12), &[0x63]);
        assert_eq!(cmap.decode(0x21), &[0x1F600]);
        assert_eq!(cmap.decode(0x99), &[] as &[i64]);
    }
}
