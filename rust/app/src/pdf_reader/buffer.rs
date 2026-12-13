//! `PDF::Reader::Buffer` (buffer.rb), line by line: the tokenizer, with its queue of up to ten
//! prepared tokens, its states (`literal_string`, `hex_string`, `stream`, `inline`), the merge of
//! `<digits> <digits> R` into a reference, and `read` for a stream's bytes. Rust keeps the IO
//! position in the buffer: every Ruby method that reads first seeks the shared IO to `@pos`, so a
//! position of its own behaves the same.

use std::collections::VecDeque;

use super::{R, Unsupported};

/// A token as the buffer hands it out: a string (frozen when Ruby pushes a literal or the inline
/// image data, which `Parser#parse_token` reads differently) or a reference.
#[derive(Clone, Debug, PartialEq)]
pub enum Raw {
    Str { bytes: Vec<u8>, frozen: bool },
    Ref(i64, i64),
}

impl Raw {
    fn lit(bytes: &[u8]) -> Raw {
        Raw::Str {
            bytes: bytes.to_vec(),
            frozen: true,
        }
    }

    fn owned(bytes: Vec<u8>) -> Raw {
        Raw::Str {
            bytes,
            frozen: false,
        }
    }

    pub fn is(&self, text: &[u8]) -> bool {
        matches!(self, Raw::Str { bytes, .. } if bytes == text)
    }
}

const TOKEN_WHITESPACE: [u8; 6] = [0x00, 0x09, 0x0A, 0x0C, 0x0D, 0x20];
const TOKEN_DELIMITER: [u8; 10] = [0x25, 0x3C, 0x3E, 0x28, 0x5B, 0x7B, 0x29, 0x5D, 0x7D, 0x2F];
const WHITE_SPACE: [u8; 3] = *b"\n\r ";
const TRAILING_BYTECOUNT: usize = 5000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Literal,
    Hex,
    Regular,
    Inline,
    Stream,
}

pub struct Buffer<'a> {
    data: &'a [u8],
    /// The IO's position.
    io: usize,
    /// `@pos`.
    pos: usize,
    tokens: VecDeque<Raw>,
    in_content_stream: bool,
}

impl<'a> Buffer<'a> {
    pub fn new(data: &'a [u8], seek: usize, content_stream: bool) -> R<Self> {
        // `StringIO#seek` past the end is allowed; reads there find nothing.
        Ok(Buffer {
            data,
            io: seek,
            pos: seek,
            tokens: VecDeque::new(),
            in_content_stream: content_stream,
        })
    }

    pub fn is_empty(&mut self) -> R<bool> {
        if self.tokens.len() < 3 {
            self.prepare_tokens()?;
        }
        Ok(self.tokens.is_empty())
    }

    /// `read(bytes, skip_eol: true)` (the only way pdf-reader calls it). `None` is Ruby's `nil`.
    pub fn read_skip_eol(&mut self, bytes: usize) -> R<Option<Vec<u8>>> {
        self.io = self.pos;
        self.seek_cur(-1)?;
        let two = self.io_read(2);
        let Some(two) = two else {
            return Ok(None);
        };
        if two == b"\r\n" {
        } else if two[0] == b'\n' || two[0] == b'\r' {
            self.seek_cur(-1)?;
        } else {
            self.seek_cur(-2)?;
        }
        let read = self.io_read(bytes);
        self.pos = self.io;
        Ok(read)
    }

    pub fn token(&mut self) -> R<Option<Raw>> {
        self.io = self.pos;
        if self.tokens.len() < 3 {
            self.prepare_tokens()?;
        }
        self.merge_indirect_reference()?;
        if self.tokens.len() < 3 {
            self.prepare_tokens()?;
        }
        Ok(self.tokens.pop_front())
    }

    /// `find_first_xref_offset`.
    pub fn find_first_xref_offset(data: &[u8]) -> R<i64> {
        if data.is_empty() {
            return Err(Unsupported("PDF file is empty"));
        }
        // `seek(-5000, IO::SEEK_END) rescue seek(0)`, then `read(5000)`.
        let tail = if data.len() >= TRAILING_BYTECOUNT {
            &data[data.len() - TRAILING_BYTECOUNT..]
        } else {
            &data[..data.len().min(TRAILING_BYTECOUNT)]
        };
        let mut lines = split_lines(tail);
        lines.reverse();
        let eof_index = lines
            .iter()
            .position(|l| ruby_strip(l).starts_with(b"%%EOF"))
            .ok_or(Unsupported("PDF does not contain EOF marker"))?;
        if eof_index >= lines.len() - 1 {
            return Err(Unsupported("PDF EOF marker does not follow offset"));
        }
        let offset = ruby_to_i(lines[eof_index + 1])?;
        if offset < 0 {
            return Err(Unsupported("invalid xref offset"));
        }
        Ok(offset)
    }

    fn seek_cur(&mut self, delta: i64) -> R<()> {
        let to = self.io as i64 + delta;
        if to < 0 {
            return Err(Unsupported("Errno::EINVAL"));
        }
        self.io = to as usize;
        Ok(())
    }

    /// `IO#read(n)`: `nil` at the end when `n > 0`, `""` for `n == 0`.
    fn io_read(&mut self, n: usize) -> Option<Vec<u8>> {
        if n == 0 {
            return Some(Vec::new());
        }
        if self.io >= self.data.len() {
            return None;
        }
        let end = self.io.saturating_add(n).min(self.data.len());
        let out = self.data[self.io..end].to_vec();
        self.io = end;
        Some(out)
    }

    fn getbyte(&mut self) -> Option<u8> {
        let byte = self.data.get(self.io).copied();
        if byte.is_some() {
            self.io += 1;
        }
        byte
    }

    fn peek_byte(&mut self) -> Option<u8> {
        self.data.get(self.io).copied()
    }

    fn prepare_tokens(&mut self) -> R<()> {
        for _ in 0..10 {
            match self.state() {
                State::Literal => self.prepare_literal_token()?,
                State::Hex => self.prepare_hex_token(),
                State::Regular => self.prepare_regular_token(),
                State::Inline => self.prepare_inline_token()?,
                State::Stream => {}
            }
        }
        self.pos = self.io;
        Ok(())
    }

    fn state(&self) -> State {
        match self.tokens.back() {
            Some(t) if t.is(b"(") => State::Literal,
            Some(t) if t.is(b"<") => State::Hex,
            Some(t) if t.is(b"stream") => State::Stream,
            Some(t) if t.is(b"ID") => {
                let before = self.tokens.len().checked_sub(2).map(|i| &self.tokens[i]);
                if self.in_content_stream && !before.is_some_and(|t| t.is(b"/")) {
                    State::Inline
                } else {
                    State::Regular
                }
            }
            _ => State::Regular,
        }
    }

    fn merge_indirect_reference(&mut self) -> R<()> {
        if self.tokens.len() < 3 || !self.tokens[2].is(b"R") {
            return Ok(());
        }
        let digits = |t: &Raw| match t {
            Raw::Str { bytes, .. } if !bytes.is_empty() && bytes.iter().all(u8::is_ascii_digit) => {
                Some(bytes.clone())
            }
            _ => None,
        };
        if let (Some(one), Some(two)) = (digits(&self.tokens[0]), digits(&self.tokens[1])) {
            let id = ruby_to_i(&one)?;
            let generation = ruby_to_i(&two)?;
            self.tokens[0] = Raw::Ref(id, generation);
            self.tokens.remove(2);
            self.tokens.remove(1);
        }
        Ok(())
    }

    fn prepare_inline_token(&mut self) -> R<()> {
        let idstart = self.io;
        let mut prevchr: Option<u8> = None;
        let mut eisize = 0usize;
        // 'E', 'I' or done ('').
        let mut seeking = b'E';
        while let Some(chr) = self.getbyte() {
            match seeking {
                b'E' => {
                    if chr == b'E' {
                        seeking = b'I';
                        eisize = if prevchr.is_some_and(|p| WHITE_SPACE.contains(&p)) {
                            3
                        } else {
                            2
                        };
                    }
                }
                b'I' => {
                    seeking = if chr == b'I' { 0 } else { b'E' };
                }
                _ => {
                    if WHITE_SPACE.contains(&chr) {
                        eisize += 1;
                        break;
                    }
                    seeking = b'E';
                }
            }
            prevchr = Some(chr);
        }
        if seeking != 0 {
            return Err(Unsupported("EI terminator not found"));
        }
        let eiend = self.io;
        self.io = idstart;
        // `read(eiend - eisize - idstart)`: a negative length raises.
        let len = (eiend as i64) - (eisize as i64) - (idstart as i64);
        if len < 0 {
            return Err(Unsupported("negative inline image length"));
        }
        if let Some(bytes) = self.io_read(len as usize) {
            self.tokens.push_back(Raw::Str {
                bytes,
                frozen: true,
            });
        }
        Ok(())
    }

    fn prepare_hex_token(&mut self) {
        let mut s = Vec::new();
        while let Some(byte) = self.getbyte() {
            if byte.is_ascii_alphanumeric() {
                s.push(byte);
            } else if byte <= 32 {
            } else {
                if !s.is_empty() {
                    self.tokens.push_back(Raw::owned(std::mem::take(&mut s)));
                }
                self.tokens.push_back(Raw::lit(b">"));
                if byte != 0x3E {
                    // `byte.chr`: a new, unfrozen string.
                    self.tokens.push_back(Raw::owned(vec![byte]));
                }
                break;
            }
        }
    }

    fn prepare_literal_token(&mut self) -> R<()> {
        let mut s = Vec::new();
        let mut count = 1;
        while count > 0 {
            match self.getbyte() {
                None => count = 0,
                Some(0x5C) => {
                    // `str << byte << @io.getbyte`: `<< nil` raises.
                    let next = self
                        .getbyte()
                        .ok_or(Unsupported("backslash at the end of a string"))?;
                    s.push(0x5C);
                    s.push(next);
                }
                Some(0x28) => {
                    s.push(b'(');
                    count += 1;
                }
                Some(0x29) => {
                    count -= 1;
                    if count != 0 {
                        s.push(b')');
                    }
                }
                Some(byte) => {
                    if count != 0 {
                        s.push(byte);
                    }
                }
            }
        }
        if !s.is_empty() {
            self.tokens.push_back(Raw::owned(s));
        }
        self.tokens.push_back(Raw::lit(b")"));
        Ok(())
    }

    fn prepare_regular_token(&mut self) {
        let mut tok: Vec<u8> = Vec::new();
        loop {
            let byte = self.getbyte();
            match byte {
                None => {
                    if !tok.is_empty() {
                        self.tokens.push_back(Raw::owned(tok));
                    }
                    break;
                }
                Some(0x25) => loop {
                    let c = self.getbyte();
                    if c.is_none() || c == Some(0x0A) || c == Some(0x0D) {
                        break;
                    }
                },
                Some(b) if TOKEN_WHITESPACE.contains(&b) => {
                    if !tok.is_empty() {
                        self.tokens.push_back(Raw::owned(tok));
                    } else {
                        while self
                            .peek_byte()
                            .is_some_and(|p| TOKEN_WHITESPACE.contains(&p))
                        {
                            self.getbyte();
                        }
                    }
                    break;
                }
                Some(0x3C) => {
                    self.push_tok(&mut tok);
                    if self.peek_byte() == Some(0x3C) {
                        self.getbyte();
                        self.tokens.push_back(Raw::lit(b"<<"));
                    } else {
                        self.tokens.push_back(Raw::lit(b"<"));
                    }
                    break;
                }
                Some(0x3E) => {
                    self.push_tok(&mut tok);
                    if self.peek_byte() == Some(0x3E) {
                        self.getbyte();
                        self.tokens.push_back(Raw::lit(b">>"));
                    } else {
                        self.tokens.push_back(Raw::lit(b">"));
                    }
                    break;
                }
                Some(b @ (0x28 | 0x5B | 0x7B | 0x29 | 0x5D | 0x7D)) => {
                    self.push_tok(&mut tok);
                    self.tokens.push_back(Raw::lit(&[b]));
                    break;
                }
                Some(0x2F) => {
                    self.push_tok(&mut tok);
                    self.tokens.push_back(Raw::lit(b"/"));
                    let peek = self.peek_byte();
                    let terminator = match peek {
                        None => true,
                        Some(p) => p == 0x20 || p == 0x0A || TOKEN_DELIMITER.contains(&p),
                    };
                    if terminator {
                        self.tokens.push_back(Raw::lit(b""));
                    }
                    break;
                }
                Some(b) => tok.push(b),
            }
        }
    }

    fn push_tok(&mut self, tok: &mut Vec<u8>) {
        if !tok.is_empty() {
            self.tokens.push_back(Raw::owned(std::mem::take(tok)));
        }
    }
}

/// `data.split(/[\n\r]+/)`: no trailing empty fields, a leading one kept.
fn split_lines(data: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < data.len() {
        if data[i] == b'\n' || data[i] == b'\r' {
            out.push(&data[start..i]);
            while i < data.len() && (data[i] == b'\n' || data[i] == b'\r') {
                i += 1;
            }
            start = i;
        } else {
            i += 1;
        }
    }
    out.push(&data[start..]);
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    out
}

/// Ruby's `String#strip` whitespace: NUL, `\t`, `\n`, `\v`, `\f`, `\r` and space.
pub fn is_strip_space(b: u8) -> bool {
    matches!(b, 0 | b'\t' | b'\n' | 0x0B | 0x0C | b'\r' | b' ')
}

pub fn ruby_strip(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !is_strip_space(*b))
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !is_strip_space(*b))
        .map_or(start, |i| i + 1);
    &bytes[start..end.max(start)]
}

/// `String#to_i`: leading white space, a sign, digits with single `_` between them.
pub fn ruby_to_i(bytes: &[u8]) -> R<i64> {
    let mut i = 0;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n' | 0x0B | 0x0C | b'\r') {
        i += 1;
    }
    let negative = match bytes.get(i) {
        Some(b'-') => {
            i += 1;
            true
        }
        Some(b'+') => {
            i += 1;
            false
        }
        _ => false,
    };
    let mut value: i64 = 0;
    let mut previous_digit = false;
    while i < bytes.len() {
        match bytes[i] {
            d @ b'0'..=b'9' => {
                value = value
                    .checked_mul(10)
                    .and_then(|v| v.checked_add(i64::from(d - b'0')))
                    .ok_or(Unsupported("Bignum"))?;
                previous_digit = true;
            }
            b'_' if previous_digit && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) => {
                previous_digit = false;
            }
            _ => break,
        }
        i += 1;
    }
    Ok(if negative { -value } else { value })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(data: &[u8], content: bool) -> Vec<Raw> {
        let mut b = Buffer::new(data, 0, content).unwrap();
        let mut out = Vec::new();
        while let Some(t) = b.token().unwrap() {
            out.push(t);
        }
        out
    }

    fn s(t: &str) -> Raw {
        Raw::owned(t.as_bytes().to_vec())
    }

    fn l(t: &str) -> Raw {
        Raw::lit(t.as_bytes())
    }

    #[test]
    fn tokenizes_as_pdf_reader() {
        assert_eq!(
            all(b"/Ab (x(y)z) <41 4> 12 0 R [1]", false),
            vec![
                l("/"),
                s("Ab"),
                l("("),
                s("x(y)z"),
                l(")"),
                l("<"),
                s("414"),
                l(">"),
                Raw::Ref(12, 0),
                l("["),
                s("1"),
                l("]"),
            ]
        );
        assert_eq!(all(b"/ /A", false), vec![l("/"), l(""), l("/"), s("A")]);
        assert_eq!(
            all(b"BI /W 1 ID abc EI Q", true),
            vec![
                s("BI"),
                l("/"),
                s("W"),
                s("1"),
                s("ID"),
                l("abc"),
                s("EI"),
                s("Q")
            ]
        );
    }

    #[test]
    fn finds_the_xref_offset() {
        assert_eq!(
            Buffer::find_first_xref_offset(b"%PDF\nstartxref\n123\n%%EOF\n").unwrap(),
            123
        );
        assert!(Buffer::find_first_xref_offset(b"%%EOF").is_err());
    }

    #[test]
    fn to_i_as_ruby() {
        for (text, ruby) in [
            ("12", 12),
            (" -3x", -3),
            ("1_000", 1000),
            ("1__0", 1),
            ("1_", 1),
            ("abc", 0),
        ] {
            assert_eq!(ruby_to_i(text.as_bytes()).unwrap(), ruby, "{text}");
        }
    }
}
