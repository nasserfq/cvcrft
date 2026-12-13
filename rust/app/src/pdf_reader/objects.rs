//! `PDF::Reader::XRef` (xref.rb), `PDF::Reader::ObjectHash` (object_hash.rb) and
//! `PDF::Reader::ObjectStream`: the cross-reference tables and streams, objects by reference
//! (cached as `ObjectCache` does, which changes no answer), the `deref_*` helpers and the page
//! tree. The `deref_*` helpers are stricter than Ruby's: where Ruby converts an odd type
//! (`to_f`, `to_i`, `to_sym`), Rust answers [`Unsupported`].

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use super::buffer::{Buffer, Raw, ruby_to_i};
use super::num::Num;
use super::parser::{Dict, Name, Obj, Parser, Ref, Stream};
use super::{R, Unsupported};

#[derive(Clone, Copy, Debug)]
enum Entry {
    Offset(i64),
    InStream(Ref),
}

/// Deepest `/Prev` chain, page tree or nested object Rust follows (Ruby would recurse on).
const MAX_DEPTH: usize = 200;

pub struct Objects<'a> {
    data: &'a [u8],
    junk_offset: i64,
    xref: HashMap<i64, HashMap<i64, Entry>>,
    pub trailer: Dict,
    cache: RefCell<HashMap<Ref, Obj>>,
    object_streams: RefCell<HashMap<Ref, Rc<ObjectStream>>>,
    page_references: RefCell<Option<Rc<Vec<Obj>>>>,
}

/// `deref_stream`'s answer, keeping apart the one error `Font` rescues.
pub enum StreamOr {
    Nil,
    Stream(Rc<Stream>),
    /// "expected object to be a Stream or nil".
    NotStream,
}

impl<'a> Objects<'a> {
    /// `ObjectHash.new(io)`: the xref, the trailer, and the security handler (Rust reads no
    /// encrypted PDF).
    pub fn new(data: &'a [u8]) -> R<Self> {
        let mut objects = Objects {
            data,
            junk_offset: calc_junk_offset(data),
            xref: HashMap::new(),
            trailer: Dict::default(),
            cache: RefCell::new(HashMap::new()),
            object_streams: RefCell::new(HashMap::new()),
            page_references: RefCell::new(None),
        };
        objects.trailer = objects.load_offsets(None, 0)?;
        let encrypt = objects.deref(&objects.trailer.at(b"Encrypt"))?;
        objects.deref(&objects.trailer.at(b"ID"))?;
        if !matches!(encrypt, Obj::Null) {
            return Err(Unsupported("an encrypted PDF"));
        }
        Ok(objects)
    }

    fn load_offsets(&mut self, offset: Option<i64>, depth: usize) -> R<Dict> {
        if depth > MAX_DEPTH {
            return Err(Unsupported("xref chain too deep"));
        }
        let offset = match offset {
            Some(offset) => offset,
            None => Buffer::find_first_xref_offset(self.data)?,
        }
        .checked_add(self.junk_offset)
        .ok_or(Unsupported("Bignum"))?;
        if offset < 0 {
            return Err(Unsupported("Errno::EINVAL"));
        }
        let mut buf = Buffer::new(self.data, offset as usize, false)?;
        let tok_one = buf.token()?;
        if tok_one
            .as_ref()
            .is_some_and(|t| t.is(b"xref") || t.is(b"ref"))
        {
            return self.load_xref_table(buf, depth);
        }
        let tok_two = buf.token()?;
        let tok_three = buf.token()?;
        let (Some(Raw::Str { bytes: one, .. }), Some(Raw::Str { bytes: two, .. })) =
            (&tok_one, &tok_two)
        else {
            return Err(Unsupported("xref table not found"));
        };
        let (one, two) = (ruby_to_i(one)?, ruby_to_i(two)?);
        if one >= 0 && two >= 0 && tok_three.as_ref().is_some_and(|t| t.is(b"obj")) {
            let buf = Buffer::new(self.data, offset as usize, false)?;
            let stream = Parser::new(buf, &[], None, false).object(one, two)?;
            if let Obj::Stream(stream) = stream {
                return self.load_xref_stream(&stream, depth);
            }
        }
        Err(Unsupported("xref table not found"))
    }

    fn load_xref_table(&mut self, mut buf: Buffer<'a>, depth: usize) -> R<Dict> {
        let mut params: Vec<Option<Raw>> = Vec::new();
        let to_i = |t: Option<Raw>| -> R<i64> {
            match t {
                None => Ok(0),
                Some(Raw::Ref(id, _)) => Ok(id),
                Some(Raw::Str { bytes, .. }) => ruby_to_i(&bytes),
            }
        };
        while !params
            .iter()
            .any(|p| p.as_ref().is_some_and(|t| t.is(b"trailer")))
            && !params.iter().any(Option::is_none)
        {
            if params.len() == 2 {
                let objid = match &params[0] {
                    Some(Raw::Str { bytes, .. })
                        if !bytes.is_empty() && bytes.iter().all(u8::is_ascii_digit) =>
                    {
                        ruby_to_i(bytes)?
                    }
                    _ => return Err(Unsupported("invalid xref table, expected object ID")),
                };
                let count = to_i(params[1].clone())?;
                if count > self.data.len() as i64 {
                    return Err(Unsupported("xref subsection too long"));
                }
                let mut objid = objid;
                for entry_index in 0..count.max(0) {
                    let offset = to_i(buf.token()?)?;
                    let generation = to_i(buf.token()?)?;
                    let state = buf.token()?;
                    let is = |text: &[u8]| state.as_ref().is_some_and(|t| t.is(text));
                    if entry_index == 0
                        && objid == 1
                        && offset == 0
                        && generation == 65535
                        && is(b"f")
                    {
                        objid = 0;
                    }
                    if is(b"n") && offset > 0 {
                        let offset = offset
                            .checked_add(self.junk_offset)
                            .ok_or(Unsupported("Bignum"))?;
                        self.store(objid, generation, Entry::Offset(offset));
                    }
                    objid = objid.checked_add(1).ok_or(Unsupported("Bignum"))?;
                    params.clear();
                }
            }
            params.push(buf.token()?);
        }
        let mut parser = Parser::new(buf, &[], None, false);
        let Obj::Dict(trailer) = parser.parse_token()? else {
            return Err(Unsupported("PDF malformed, trailer should be a dictionary"));
        };
        if let Some(xref_stm) = trailer.get(b"XRefStm") {
            match xref_stm {
                Obj::Num(Num::Int(offset)) => {
                    self.load_offsets(Some(*offset), depth + 1)?;
                }
                _ => return Err(Unsupported("XRefStm")),
            }
        }
        if let Some(prev) = trailer.get(b"Prev") {
            let prev = match prev {
                Obj::Null => 0,
                Obj::Num(n) => n.to_i()?,
                _ => return Err(Unsupported("Prev")),
            };
            if prev != 0 {
                self.load_offsets(Some(prev), depth + 1)?;
            }
        }
        Ok(Rc::unwrap_or_clone(trailer))
    }

    fn load_xref_stream(&mut self, stream: &Rc<Stream>, depth: usize) -> R<Dict> {
        if !stream.dict.at(b"Type").is_name(b"XRef") {
            return Err(Unsupported("xref stream not found when expected"));
        }
        let mut trailer = Dict::default();
        for (key, value) in &stream.dict.0 {
            if [&b"Size"[..], b"Prev", b"Root", b"Encrypt", b"Info", b"ID"].contains(&&**key) {
                trailer.insert(key.clone(), value.clone());
            }
        }
        let Obj::Array(widths) = stream.dict.at(b"W") else {
            return Err(Unsupported("xref stream widths must be an Array"));
        };
        let entry_length: i64 = widths.iter().map(|w| w.as_int().unwrap_or(0)).sum();
        let w: Vec<usize> = widths
            .iter()
            .take(3)
            .map(|w| match w.as_int() {
                Some(i) if (0..=8).contains(&i) => Ok(i as usize),
                _ => Err(Unsupported("xref stream widths")),
            })
            .collect::<R<_>>()?;
        if w.len() != 3 || entry_length < 0 {
            return Err(Unsupported("xref stream widths"));
        }
        let raw = stream.unfiltered_data()?;
        let index: Vec<Obj> = match stream.dict.at(b"Index") {
            Obj::Null | Obj::Bool(false) => vec![Obj::Num(Num::Int(0)), stream.dict.at(b"Size")],
            Obj::Array(a) => a.to_vec(),
            _ => return Err(Unsupported("xref stream Index")),
        };
        let mut pos = 0usize;
        for pair in index.chunks(2) {
            let (Some(start), Some(size)) = (pair[0].as_int(), pair.get(1).and_then(Obj::as_int))
            else {
                return Err(Unsupported("xref stream Index"));
            };
            if size > 10_000_000 {
                return Err(Unsupported("xref stream too long"));
            }
            for objid in start..start.checked_add(size).ok_or(Unsupported("Bignum"))? {
                // `raw_data.read(entry_length) || ""`.
                let end = pos.saturating_add(entry_length as usize).min(raw.len());
                let entry: &[u8] = if entry_length == 0 || pos < raw.len() {
                    &raw[pos.min(raw.len())..end]
                } else {
                    &[]
                };
                pos = end.max(pos);
                let f1 = unpack_bytes(ruby_slice(entry, 0, w[0]))?;
                let f2 = unpack_bytes(ruby_slice(entry, w[0], w[1]))?;
                let f3 = unpack_bytes(ruby_slice(entry, w[0] + w[1], w[2]))?;
                if f1 == 1 && f2 > 0 {
                    let offset = f2
                        .checked_add(self.junk_offset)
                        .ok_or(Unsupported("Bignum"))?;
                    self.store(objid, f3, Entry::Offset(offset));
                } else if f1 == 2 && f2 > 0 {
                    self.store(
                        objid,
                        0,
                        Entry::InStream(Ref {
                            id: f2,
                            generation: 0,
                        }),
                    );
                }
            }
        }
        if let Some(prev) = trailer.get(b"Prev") {
            let prev = match prev {
                Obj::Null => 0,
                Obj::Num(n) => n.to_i()?,
                _ => return Err(Unsupported("Prev")),
            };
            self.load_offsets(Some(prev), depth + 1)?;
        }
        Ok(trailer)
    }

    fn store(&mut self, id: i64, generation: i64, entry: Entry) {
        self.xref
            .entry(id)
            .or_default()
            .entry(generation)
            .or_insert(entry);
    }

    fn xref(&self, key: Ref) -> Option<Entry> {
        self.xref.get(&key.id)?.get(&key.generation).copied()
    }

    /// `ObjectHash#[]`.
    pub fn get(&self, key: Ref) -> R<Obj> {
        if key.id <= 0 {
            return Ok(Obj::Null);
        }
        if let Some(obj) = self.cache.borrow().get(&key) {
            return Ok(obj.clone());
        }
        let obj = match self.xref(key) {
            None => return Ok(Obj::Null),
            Some(Entry::Offset(offset)) => {
                if offset < 0 {
                    return Err(Unsupported("Errno::EINVAL"));
                }
                let buf = Buffer::new(self.data, offset as usize, false)?;
                Parser::new(buf, &[], Some(self), false).object(key.id, key.generation)?
            }
            Some(Entry::InStream(container)) => {
                let stream = match self.deref_stream(&Obj::Ref(container))? {
                    StreamOr::Stream(stream) => stream,
                    StreamOr::Nil => return Err(Unsupported("Object Stream cannot be nil")),
                    StreamOr::NotStream => return Err(Unsupported("expected a Stream")),
                };
                let objstream = {
                    let existing = self.object_streams.borrow().get(&container).cloned();
                    match existing {
                        Some(o) => o,
                        None => {
                            let o = Rc::new(ObjectStream::new(&stream)?);
                            self.object_streams
                                .borrow_mut()
                                .insert(container, o.clone());
                            o
                        }
                    }
                };
                objstream.get(key.id)?
            }
        };
        if obj.truthy() {
            self.cache.borrow_mut().insert(key, obj.clone());
        }
        Ok(obj)
    }

    /// `deref`.
    pub fn deref(&self, obj: &Obj) -> R<Obj> {
        match obj {
            Obj::Ref(r) => self.get(*r),
            other => Ok(other.clone()),
        }
    }

    pub fn deref_hash(&self, obj: &Obj) -> R<Option<Rc<Dict>>> {
        match self.deref(obj)? {
            Obj::Null => Ok(None),
            Obj::Dict(d) => Ok(Some(d)),
            _ => Err(Unsupported("expected object to be a Hash or nil")),
        }
    }

    pub fn deref_array(&self, obj: &Obj) -> R<Option<Rc<Vec<Obj>>>> {
        match self.deref(obj)? {
            Obj::Null => Ok(None),
            Obj::Array(a) => Ok(Some(a)),
            _ => Err(Unsupported("expected object to be an Array or nil")),
        }
    }

    pub fn deref_array_of_numbers(&self, obj: &Obj) -> R<Option<Vec<Num>>> {
        match self.deref(obj)? {
            Obj::Null => Ok(None),
            Obj::Array(a) => a
                .iter()
                .map(|item| item.as_num().ok_or(Unsupported("expected a number")))
                .collect::<R<Vec<_>>>()
                .map(Some),
            _ => Err(Unsupported("expected object to be an Array")),
        }
    }

    pub fn deref_name(&self, obj: &Obj) -> R<Option<Name>> {
        match self.deref(obj)? {
            Obj::Null => Ok(None),
            Obj::Name(n) => Ok(Some(n)),
            Obj::Str(s) | Obj::Token(s) => Ok(Some(s)),
            _ => Err(Unsupported("expected object to be a Name")),
        }
    }

    pub fn deref_integer(&self, obj: &Obj) -> R<Option<i64>> {
        match self.deref(obj)? {
            Obj::Null => Ok(None),
            Obj::Num(n) => Ok(Some(n.to_i()?)),
            _ => Err(Unsupported("expected object to be an Integer")),
        }
    }

    pub fn deref_number(&self, obj: &Obj) -> R<Option<Num>> {
        match self.deref(obj)? {
            Obj::Null => Ok(None),
            Obj::Num(n) => Ok(Some(n)),
            _ => Err(Unsupported("expected object to be a number")),
        }
    }

    pub fn deref_stream(&self, obj: &Obj) -> R<StreamOr> {
        Ok(match self.deref(obj)? {
            Obj::Null => StreamOr::Nil,
            Obj::Stream(s) => StreamOr::Stream(s),
            _ => StreamOr::NotStream,
        })
    }

    pub fn deref_string(&self, obj: &Obj) -> R<Option<Rc<[u8]>>> {
        match self.deref(obj)? {
            Obj::Null => Ok(None),
            Obj::Str(s) | Obj::Token(s) => Ok(Some(s)),
            _ => Err(Unsupported("expected object to be a string")),
        }
    }

    pub fn deref_name_or_array(&self, obj: &Obj) -> R<Obj> {
        match self.deref(obj)? {
            o @ (Obj::Null | Obj::Name(_) | Obj::Array(_)) => Ok(o),
            _ => Err(Unsupported("expected object to be an Array or Name")),
        }
    }

    pub fn deref_stream_or_array(&self, obj: &Obj) -> R<Obj> {
        match self.deref(obj)? {
            o @ (Obj::Null | Obj::Stream(_) | Obj::Array(_)) => Ok(o),
            _ => Err(Unsupported("expected object to be an Array or Stream")),
        }
    }

    /// `deref!`: every reference inside resolved. A cycle is [`Unsupported`] (Ruby shares the
    /// half-built object).
    pub fn deref_deep(&self, obj: &Obj) -> R<Obj> {
        self.deref_internal(obj, &mut HashSet::new(), 0)
    }

    fn deref_internal(&self, key: &Obj, open: &mut HashSet<Ref>, depth: usize) -> R<Obj> {
        if depth > MAX_DEPTH {
            return Err(Unsupported("objects nested too deep"));
        }
        let reference = match key {
            Obj::Ref(r) => {
                if !open.insert(*r) {
                    return Err(Unsupported("a cycle of references"));
                }
                Some(*r)
            }
            _ => None,
        };
        let out = match self.deref(key)? {
            Obj::Dict(d) => {
                let mut out = Dict::default();
                for (k, v) in &d.0 {
                    out.insert(k.clone(), self.deref_internal(v, open, depth + 1)?);
                }
                Obj::Dict(Rc::new(out))
            }
            Obj::Stream(s) => {
                let mut out = Dict::default();
                for (k, v) in &s.dict.0 {
                    out.insert(k.clone(), self.deref_internal(v, open, depth + 1)?);
                }
                Obj::Stream(Rc::new(Stream::new(out, s.data.clone())))
            }
            Obj::Array(a) => Obj::Array(Rc::new(
                a.iter()
                    .map(|v| self.deref_internal(v, open, depth + 1))
                    .collect::<R<_>>()?,
            )),
            other => other,
        };
        if let Some(r) = reference {
            open.remove(&r);
        }
        Ok(out)
    }

    /// `deref_hash!`.
    pub fn deref_hash_deep(&self, obj: &Obj) -> R<Option<Rc<Dict>>> {
        match self.deref_deep(obj)? {
            Obj::Null => Ok(None),
            Obj::Dict(d) => Ok(Some(d)),
            _ => Err(Unsupported("expected object to be a Hash or nil")),
        }
    }

    /// `page_references`.
    pub fn page_references(&self) -> R<Rc<Vec<Obj>>> {
        // `root = fetch(trailer[:Root])` runs on every call.
        let Obj::Ref(root) = self.trailer.at(b"Root") else {
            return Err(Unsupported("Root is not a reference"));
        };
        let Obj::Dict(root) = self.get(root)? else {
            return Err(Unsupported("Root is not a dictionary"));
        };
        if let Some(refs) = self.page_references.borrow().as_ref() {
            return Ok(refs.clone());
        }
        let pages_root = match self.deref_hash(&root.at(b"Pages"))? {
            Some(d) => Obj::Dict(d),
            None => Obj::Dict(Rc::new(Dict::default())),
        };
        let mut out = Vec::new();
        self.get_page_objects(&pages_root, &mut out, 0)?;
        let out = Rc::new(out);
        *self.page_references.borrow_mut() = Some(out.clone());
        Ok(out)
    }

    fn get_page_objects(&self, obj: &Obj, out: &mut Vec<Obj>, depth: usize) -> R<()> {
        if depth > MAX_DEPTH {
            return Err(Unsupported("page tree too deep"));
        }
        let derefed = self
            .deref_hash(obj)?
            .ok_or(Unsupported("Expected Page or Pages object, got nil"))?;
        if derefed.at(b"Type").is_name(b"Page") {
            out.push(obj.clone());
        } else if derefed.at(b"Kids").truthy() {
            let kids = self.deref_array(&derefed.at(b"Kids"))?.unwrap_or_default();
            for kid in kids.iter() {
                self.get_page_objects(kid, out, depth + 1)?;
            }
        } else {
            return Err(Unsupported("Expected Page or Pages object"));
        }
        if out.len() > 100_000 {
            return Err(Unsupported("too many pages"));
        }
        Ok(())
    }
}

/// `calc_junk_offset`: where the first `%` is, if in the first 1024 bytes.
fn calc_junk_offset(data: &[u8]) -> i64 {
    match data.iter().take(1025).position(|b| *b == b'%') {
        Some(i) if i < 1024 => i as i64,
        _ => 0,
    }
}

/// `String#[start, length]` for non-negative arguments: `nil` past the end.
fn ruby_slice(s: &[u8], start: usize, len: usize) -> Option<&[u8]> {
    if start > s.len() {
        return None;
    }
    Some(&s[start..(start + len).min(s.len())])
}

fn unpack_bytes(bytes: Option<&[u8]>) -> R<i64> {
    let Some(bytes) = bytes else { return Ok(0) };
    match bytes.len() {
        0 => Ok(0),
        1..=4 | 8 => {
            let mut v: u64 = 0;
            for b in bytes {
                v = (v << 8) | u64::from(*b);
            }
            i64::try_from(v).map_err(|_| Unsupported("Bignum"))
        }
        _ => Err(Unsupported("Unable to unpack xref stream entries")),
    }
}

/// `PDF::Reader::ObjectStream`.
struct ObjectStream {
    data: Rc<Vec<u8>>,
    n: Obj,
    first: Obj,
    offsets: RefCell<HashMap<i64, i64>>,
}

impl ObjectStream {
    fn new(stream: &Stream) -> R<Self> {
        Ok(ObjectStream {
            data: stream.unfiltered_data()?,
            n: stream.dict.at(b"N"),
            first: stream.dict.at(b"First"),
            offsets: RefCell::new(HashMap::new()),
        })
    }

    fn cast_to_int(obj: &Obj) -> R<i64> {
        match obj {
            Obj::Null => Ok(0),
            Obj::Num(n) => n.to_i(),
            _ => Err(Unsupported("Unable to cast to integer")),
        }
    }

    fn offsets(&self) -> R<HashMap<i64, i64>> {
        if !self.offsets.borrow().is_empty() {
            return Ok(self.offsets.borrow().clone());
        }
        let size = Self::cast_to_int(&self.n)?;
        if size > self.data.len() as i64 {
            return Err(Unsupported("object stream N"));
        }
        let mut buffer = Buffer::new(&self.data, 0, false)?;
        let mut offsets = HashMap::new();
        let to_i = |t: Option<Raw>| -> R<i64> {
            match t {
                None => Ok(0),
                Some(Raw::Ref(id, _)) => Ok(id),
                Some(Raw::Str { bytes, .. }) => ruby_to_i(&bytes),
            }
        };
        for _ in 0..size.max(0) {
            let key = to_i(buffer.token()?)?;
            let first = Self::cast_to_int(&self.first)?;
            let value = to_i(buffer.token()?)?;
            offsets.insert(key, first.checked_add(value).ok_or(Unsupported("Bignum"))?);
        }
        *self.offsets.borrow_mut() = offsets.clone();
        Ok(offsets)
    }

    fn get(&self, objid: i64) -> R<Obj> {
        let Some(offset) = self.offsets()?.get(&objid).copied() else {
            return Ok(Obj::Null);
        };
        if offset < 0 {
            return Err(Unsupported("Errno::EINVAL"));
        }
        let buf = Buffer::new(&self.data, offset as usize, false)?;
        Parser::new(buf, &[], None, false).parse_token()
    }
}
