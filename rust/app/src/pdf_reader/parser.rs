//! `PDF::Reader::Parser` (parser.rb) and the values it makes: Ruby's `nil`, `true`/`false`,
//! `Integer`/`Float`, binary `String`, `PDF::Reader::Token`, `Symbol` (a PDF name), `Array`,
//! `Hash`, `PDF::Reader::Stream` and `PDF::Reader::Reference`.

use std::cell::OnceCell;
use std::rc::Rc;

use super::buffer::{Buffer, Raw, ruby_to_i};
use super::num::Num;
use super::objects::Objects;
use super::{R, Unsupported};

pub type Name = Rc<[u8]>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Ref {
    pub id: i64,
    pub generation: i64,
}

#[derive(Clone, Debug)]
pub enum Obj {
    /// `nil` (also what `parse_token` answers at the end).
    Null,
    Bool(bool),
    Num(Num),
    /// A `String` that is not a `Token`.
    Str(Rc<[u8]>),
    /// `PDF::Reader::Token`.
    Token(Rc<[u8]>),
    Name(Name),
    Array(Rc<Vec<Obj>>),
    Dict(Rc<Dict>),
    Stream(Rc<Stream>),
    Ref(Ref),
}

impl Obj {
    /// `obj == "text"`: a `String` or a `Token` with these bytes.
    pub fn is_text(&self, text: &[u8]) -> bool {
        match self {
            Obj::Str(s) | Obj::Token(s) => &**s == text,
            _ => false,
        }
    }

    pub fn is_token(&self, text: &[u8]) -> bool {
        matches!(self, Obj::Token(s) if &**s == text)
    }

    pub fn is_name(&self, name: &[u8]) -> bool {
        matches!(self, Obj::Name(n) if &**n == name)
    }

    /// Ruby truthiness.
    pub fn truthy(&self) -> bool {
        !matches!(self, Obj::Null | Obj::Bool(false))
    }

    /// `obj == integer`.
    pub fn eq_int(&self, i: i64) -> R<bool> {
        match self {
            Obj::Num(n) => n.eq(Num::Int(i)),
            _ => Ok(false),
        }
    }

    pub fn as_num(&self) -> Option<Num> {
        match self {
            Obj::Num(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Obj::Num(Num::Int(i)) => Some(*i),
            _ => None,
        }
    }

    pub fn as_dict(&self) -> Option<&Rc<Dict>> {
        match self {
            Obj::Dict(d) => Some(d),
            _ => None,
        }
    }

    /// A `String` (a `Token` is one too).
    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Obj::Str(s) | Obj::Token(s) => Some(s),
            _ => None,
        }
    }
}

/// A Ruby `Hash` with `Symbol` keys: insertion order, a repeated key keeps its first place.
#[derive(Clone, Debug, Default)]
pub struct Dict(pub Vec<(Name, Obj)>);

impl Dict {
    pub fn get(&self, key: &[u8]) -> Option<&Obj> {
        self.0.iter().find(|(k, _)| &**k == key).map(|(_, v)| v)
    }

    /// `hash[key]`: `nil` when missing.
    pub fn at(&self, key: &[u8]) -> Obj {
        self.get(key).cloned().unwrap_or(Obj::Null)
    }

    pub fn has(&self, key: &[u8]) -> bool {
        self.get(key).is_some()
    }

    pub fn insert(&mut self, key: Name, value: Obj) {
        if let Some(slot) = self.0.iter_mut().find(|(k, _)| *k == key) {
            slot.1 = value;
        } else {
            self.0.push((key, value));
        }
    }
}

/// `PDF::Reader::Stream`: the dictionary and the bytes as read; `unfiltered_data` memoized.
#[derive(Debug)]
pub struct Stream {
    pub dict: Dict,
    pub data: Vec<u8>,
    pub udata: OnceCell<Rc<Vec<u8>>>,
}

impl Stream {
    pub fn new(dict: Dict, data: Vec<u8>) -> Self {
        Stream {
            dict,
            data,
            udata: OnceCell::new(),
        }
    }

    pub fn unfiltered_data(&self) -> R<Rc<Vec<u8>>> {
        if let Some(data) = self.udata.get() {
            return Ok(data.clone());
        }
        let data = Rc::new(super::filter::unfilter(&self.dict, &self.data)?);
        let _ = self.udata.set(data.clone());
        Ok(data)
    }
}

/// `Parser::STRATEGIES`' keys that make a `Token`.
const TOKEN_STRATEGY: [&[u8]; 8] = [
    b"obj",
    b"endobj",
    b"stream",
    b"endstream",
    b">>",
    b"]",
    b">",
    b")",
];

pub struct Parser<'a, 'o> {
    pub buffer: Buffer<'a>,
    operators: &'static [&'static [u8]],
    objects: Option<&'o Objects<'a>>,
    relaxed_dictionaries: bool,
}

impl<'a, 'o> Parser<'a, 'o> {
    pub fn new(
        buffer: Buffer<'a>,
        operators: &'static [&'static [u8]],
        objects: Option<&'o Objects<'a>>,
        relaxed_dictionaries: bool,
    ) -> Self {
        Parser {
            buffer,
            operators,
            objects,
            relaxed_dictionaries,
        }
    }

    pub fn parse_token(&mut self) -> R<Obj> {
        let token = match self.buffer.token()? {
            None => return Ok(Obj::Null),
            Some(Raw::Ref(id, generation)) => return Ok(Obj::Ref(Ref { id, generation })),
            Some(Raw::Str { bytes, frozen }) => (bytes, frozen),
        };
        let (bytes, frozen) = token;
        match bytes.as_slice() {
            b"/" => return self.pdf_name(),
            b"<<" => return self.dictionary(),
            b"[" => return self.array(),
            b"(" => return self.string(),
            b"<" => return self.hex_string(),
            b"true" => return Ok(Obj::Bool(true)),
            b"false" => return Ok(Obj::Bool(false)),
            b"null" => return Ok(Obj::Null),
            _ => {}
        }
        if TOKEN_STRATEGY.contains(&bytes.as_slice()) || self.operators.contains(&bytes.as_slice())
        {
            return Ok(Obj::Token(bytes.into()));
        }
        if frozen {
            return Ok(Obj::Str(bytes.into()));
        }
        // `match?(token, /\d*\.\d/)` then `to_f`, else `to_i`.
        if bytes
            .windows(2)
            .any(|w| w[0] == b'.' && w[1].is_ascii_digit())
        {
            return Ok(Obj::Num(Num::Float(strict_to_f(&bytes)?)));
        }
        Ok(Obj::Num(Num::Int(ruby_to_i(&bytes)?)))
    }

    /// `object(id, generation)`.
    pub fn object(&mut self, id: i64, generation: i64) -> R<Obj> {
        let id_check = self.parse_token()?;
        if !id_check.eq_int(id)? && !self.parse_token()?.eq_int(id)? {
            return Err(Unsupported("object id mismatch"));
        }
        if !self.parse_token()?.eq_int(generation)? {
            return Err(Unsupported("object generation mismatch"));
        }
        if !self.parse_token()?.is_text(b"obj") {
            return Err(Unsupported("expected obj"));
        }
        let obj = self.parse_token()?;
        let post = self.parse_token()?;
        match obj {
            Obj::Dict(dict) if post.is_text(b"stream") => self.stream(Rc::unwrap_or_clone(dict)),
            obj => Ok(obj),
        }
    }

    fn dictionary(&mut self) -> R<Obj> {
        let mut dict = Dict::default();
        loop {
            let key = self.parse_token()?;
            if key.is_token(b">>") {
                break;
            }
            if self.relaxed_dictionaries && matches!(key, Obj::Token(_)) {
                continue;
            }
            if self.buffer.is_empty()? {
                return Err(Unsupported("unterminated dict"));
            }
            let Obj::Name(key) = key else {
                return Err(Unsupported("Dictionary key must be a Symbol"));
            };
            let value = self.parse_token()?;
            if value.is_token(b">>") {
                return Err(Unsupported("dictionary value >>"));
            }
            dict.insert(key, value);
        }
        Ok(Obj::Dict(Rc::new(dict)))
    }

    fn pdf_name(&mut self) -> R<Obj> {
        match self.buffer.token()? {
            Some(Raw::Str { bytes, .. }) => {
                let bytes = if bytes.contains(&b'#') {
                    unhash(&bytes)
                } else {
                    bytes
                };
                Ok(Obj::Name(bytes.into()))
            }
            Some(Raw::Ref(..)) => Err(Unsupported("unexpected reference")),
            None => Err(Unsupported("unexpected nil PDF Name")),
        }
    }

    fn array(&mut self) -> R<Obj> {
        let mut a = Vec::new();
        loop {
            let item = self.parse_token()?;
            if item.is_token(b"]") {
                break;
            }
            if self.buffer.is_empty()? {
                return Err(Unsupported("unterminated array"));
            }
            a.push(item);
        }
        Ok(Obj::Array(Rc::new(a)))
    }

    fn hex_string(&mut self) -> R<Obj> {
        let s = self.buffer.token()?;
        if s.as_ref().is_some_and(|t| t.is(b">")) {
            return Ok(Obj::Str(Rc::from(&b""[..])));
        }
        let Some(s) = s else {
            return Err(Unsupported("unterminated hex string"));
        };
        if self.buffer.is_empty()? {
            return Err(Unsupported("unterminated hex string"));
        }
        let Raw::Str { mut bytes, .. } = s else {
            return Err(Unsupported("invalid hex string"));
        };
        self.buffer.token()?;
        if bytes.len() % 2 != 0 {
            bytes.push(b'0');
        }
        Ok(Obj::Str(pack_hex(&bytes).into()))
    }

    fn string(&mut self) -> R<Obj> {
        let s = match self.buffer.token()? {
            Some(Raw::Ref(..)) => return Err(Unsupported("unexpected reference")),
            None => return Err(Unsupported("unexpected nil PDF String")),
            Some(Raw::Str { bytes, .. }) => bytes,
        };
        if s == b")" {
            return Ok(Obj::Str(Rc::from(&b""[..])));
        }
        if !self.parse_token()?.is_text(b")") {
            return Err(Unsupported("expected )"));
        }
        Ok(Obj::Str(unescape(&s).into()))
    }

    fn stream(&mut self, mut dict: Dict) -> R<Obj> {
        if !dict.has(b"Length") {
            return Err(Unsupported("PDF malformed, missing stream length"));
        }
        let length = match self.objects {
            Some(objects) => {
                let length = objects.deref_integer(&dict.at(b"Length"))?;
                if dict.at(b"Filter").truthy() {
                    let filter = objects.deref_name_or_array(&dict.at(b"Filter"))?;
                    dict.insert(Rc::from(&b"Filter"[..]), filter);
                }
                length
            }
            None => match dict.at(b"Length") {
                Obj::Null => Some(0),
                Obj::Num(Num::Int(i)) => Some(i),
                _ => return Err(Unsupported("stream length")),
            },
        };
        let length = length.ok_or(Unsupported("length must be a Numeric"))?;
        if length < 0 {
            return Err(Unsupported("negative stream length"));
        }
        let data = self.buffer.read_skip_eol(length as usize)?;
        if !self.parse_token()?.is_text(b"endstream") {
            return Err(Unsupported("expected endstream"));
        }
        Ok(Obj::Stream(Rc::new(Stream::new(
            dict,
            data.unwrap_or_default(),
        ))))
    }
}

/// `to_f` for what Rust reads exactly as Ruby: `[+-]?\d*\.\d+`.
fn strict_to_f(bytes: &[u8]) -> R<f64> {
    let digits = bytes
        .strip_prefix(b"-")
        .or_else(|| bytes.strip_prefix(b"+"))
        .unwrap_or(bytes);
    let dot = digits
        .iter()
        .position(|b| *b == b'.')
        .ok_or(Unsupported("odd number"))?;
    let (int, frac) = (&digits[..dot], &digits[dot + 1..]);
    if !int.iter().all(u8::is_ascii_digit)
        || frac.is_empty()
        || !frac.iter().all(u8::is_ascii_digit)
        || bytes.len() > 40
    {
        return Err(Unsupported("a number Rust does not read as Ruby's to_f"));
    }
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|s| s.parse::<f64>().ok())
        .ok_or(Unsupported("odd number"))
}

/// `tok.gsub(/#([A-Fa-f0-9]{2})/) { res.hex.chr }`.
fn unhash(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'#'
            && i + 2 < bytes.len()
            && bytes[i + 1].is_ascii_hexdigit()
            && bytes[i + 2].is_ascii_hexdigit()
        {
            out.push(hex_value(bytes[i + 1]) * 16 + hex_value(bytes[i + 2]));
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

fn hex_value(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        _ => b - b'A' + 10,
    }
}

/// `Array#pack('H*')` on an even number of alphanumeric bytes.
fn pack_hex(bytes: &[u8]) -> Vec<u8> {
    let nibble = |c: u8| {
        if c.is_ascii_alphabetic() {
            ((c & 15) + 9) & 15
        } else {
            c & 15
        }
    };
    bytes
        .chunks(2)
        .map(|pair| (nibble(pair[0]) << 4) | nibble(pair[1]))
        .collect()
}

/// `Parser#string`'s `gsub!`: `/\\(\r\n|[nrtbf()\\\n\r]|([0-7]{1,3}))?|\r\n?/m` with `MAPPING`.
fn unescape(s: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        match s[i] {
            b'\\' => {
                let rest = &s[i + 1..];
                if rest.starts_with(b"\r\n") {
                    i += 3;
                } else if let Some(&c) = rest.first().filter(|c| b"nrtbf()\\\n\r".contains(c)) {
                    match c {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0C),
                        b'(' | b')' | b'\\' => out.push(c),
                        _ => {} // `\` and a line end: nothing.
                    }
                    i += 2;
                } else {
                    let digits = rest
                        .iter()
                        .take(3)
                        .take_while(|c| (b'0'..=b'7').contains(c))
                        .count();
                    if digits > 0 {
                        let value = rest[..digits]
                            .iter()
                            .fold(0u32, |acc, d| acc * 8 + u32::from(d - b'0'));
                        out.push((value & 0xff) as u8);
                        i += 1 + digits;
                    } else {
                        // A lone `\`: `MAPPING["\\"]` is nil, so nothing.
                        i += 1;
                    }
                }
            }
            b'\r' => {
                out.push(b'\n');
                i += if s.get(i + 1) == Some(&b'\n') { 2 } else { 1 };
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(data: &[u8]) -> Vec<Obj> {
        let mut p = Parser::new(Buffer::new(data, 0, false).unwrap(), &[], None, false);
        let mut out = Vec::new();
        loop {
            let t = p.parse_token().unwrap();
            if matches!(t, Obj::Null) {
                break;
            }
            out.push(t);
        }
        out
    }

    #[test]
    fn strings_as_pdf_reader() {
        assert_eq!(unescape(b"a\\nb\\101\\\r\nc\\x\rd\r\ne"), b"a\nbAcx\nd\ne");
        assert_eq!(unescape(b"\\0053"), b"\x053");
        assert_eq!(pack_hex(b"41zz"), vec![0x41, 0x33]);
        let objs = parse(b"<41 42 4> (a\\)b) /A#42 1.5 -.5 5. abc");
        assert_eq!(objs[0].as_bytes(), Some(&b"AB@"[..]));
        assert_eq!(objs[1].as_bytes(), Some(&b"a)b"[..]));
        assert!(objs[2].is_name(b"AB"));
        assert_eq!(objs[3].as_num().unwrap().f64(), 1.5);
        assert_eq!(objs[4].as_num().unwrap().f64(), -0.5);
        assert_eq!(objs[5].as_int(), Some(5));
        assert_eq!(objs[6].as_int(), Some(0));
    }
}
