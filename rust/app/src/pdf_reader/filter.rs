//! `Stream#unfiltered_data` and the filters pdf-reader decodes (filter.rb, filter/flate.rb,
//! filter/depredict.rb). Rust decodes a zlib stream that ends cleanly (Ruby's first
//! `Zlib::Inflate` gives the same bytes then; trailing bytes after the end are ignored by both),
//! PNG predictors, ASCII85 (the `Ascii85` gem, 2.0.1), and passes the image filters through as
//! `Filter::Null` does. ASCIIHex, LZW, RunLength, TIFF predictors, gzip or raw deflate, a truncated or damaged stream
//! are [`Unsupported`].

use flate2::{Decompress, FlushDecompress, Status};

use super::num::Num;
use super::parser::{Dict, Obj};
use super::{R, Unsupported};

pub fn unfilter(dict: &Dict, data: &[u8]) -> R<Vec<u8>> {
    let Some(filter) = dict.get(b"Filter") else {
        return Ok(data.to_vec());
    };
    let options: Vec<Obj> = match dict.get(b"DecodeParms") {
        None => Vec::new(),
        Some(Obj::Dict(d)) => vec![Obj::Dict(d.clone())],
        Some(Obj::Array(a)) => a.to_vec(),
        Some(_) => return Err(Unsupported("DecodeParms")),
    };
    // `Array(hash[:Filter])`.
    let filters: Vec<Obj> = match filter {
        Obj::Null => Vec::new(),
        Obj::Array(a) => a.to_vec(),
        other => vec![other.clone()],
    };
    let mut out = data.to_vec();
    for (index, filter) in filters.iter().enumerate() {
        let empty = Dict::default();
        let options = match options.get(index) {
            None | Some(Obj::Null) | Some(Obj::Bool(false)) => &empty,
            Some(Obj::Dict(d)) => &**d,
            Some(_) => return Err(Unsupported("filter options")),
        };
        let Obj::Name(name) = filter else {
            return Err(Unsupported("Unknown filter"));
        };
        out = match &**name {
            b"FlateDecode" | b"Fl" => depredict(options, inflate(&out)?)?,
            b"ASCII85Decode" | b"A85" => ascii85(&out)?,
            b"CCITTFaxDecode" | b"CCF" | b"DCTDecode" | b"DCT" | b"JBIG2Decode" | b"JPXDecode" => {
                out
            }
            _ => return Err(Unsupported("a filter Rust does not decode")),
        };
    }
    Ok(out)
}

/// `Filter::Ascii85#filter`: `<~` put in front unless there, then `Ascii85.decode`, which reads
/// what is between the first `<~` and the next `~>` (nothing when there is none).
fn ascii85(data: &[u8]) -> R<Vec<u8>> {
    let mut input = Vec::with_capacity(data.len() + 2);
    if !data.starts_with(b"<~") {
        input.extend_from_slice(b"<~");
    }
    input.extend_from_slice(data);
    let find = |from: usize, needle: &[u8]| {
        input[from..]
            .windows(2)
            .position(|w| w == needle)
            .map(|i| i + from)
    };
    let Some(start) = find(0, b"<~") else {
        return Ok(Vec::new());
    };
    let Some(end) = find(start + 2, b"~>") else {
        return Ok(Vec::new());
    };
    let lut: [u64; 5] = [85u64.pow(4), 85u64.pow(3), 85u64.pow(2), 85, 1];
    let mut out = Vec::with_capacity((end - start) * 4 / 5 + 4);
    let (mut word, mut count) = (0u64, 0usize);
    for &c in &input[start + 2..end] {
        match c {
            b' ' | b'\t' | b'\r' | b'\n' | 0x0C | 0 => {}
            b'z' => {
                if count != 0 {
                    return Err(Unsupported("Found 'z' inside Ascii85 5-tuple"));
                }
                out.extend_from_slice(&[0, 0, 0, 0]);
            }
            b'!'..=b'u' => {
                word += u64::from(c - 33) * lut[count];
                count += 1;
                if count == 5 {
                    if word > 0xffff_ffff {
                        return Err(Unsupported("Invalid Ascii85 5-tuple"));
                    }
                    out.extend_from_slice(&(word as u32).to_be_bytes());
                    word = 0;
                    count = 0;
                }
            }
            _ => return Err(Unsupported("Illegal character inside Ascii85")),
        }
    }
    if count == 0 {
        return Ok(out);
    }
    if count == 1 {
        return Err(Unsupported("Last 5-tuple consists of single character"));
    }
    count -= 1;
    word += lut[count];
    if count >= 1 {
        out.push((word >> 24) as u8);
    }
    if count >= 2 {
        out.push(((word >> 16) & 0xff) as u8);
    }
    if count == 3 {
        out.push(((word >> 8) & 0xff) as u8);
    }
    Ok(out)
}

/// A whole zlib stream, to its end.
fn inflate(data: &[u8]) -> R<Vec<u8>> {
    // `Zlib::Inflate.new(47)` reads gzip too; Rust leaves that to Rails.
    if data.starts_with(&[0x1f, 0x8b]) {
        return Err(Unsupported("gzip stream"));
    }
    let mut z = Decompress::new(true);
    let mut out: Vec<u8> = Vec::with_capacity(data.len() * 4 + 4096);
    loop {
        if out.capacity() - out.len() < 4096 {
            out.reserve(out.len().max(4096));
        }
        let (in_before, out_before) = (z.total_in(), z.total_out());
        let status = z
            .decompress_vec(&data[in_before as usize..], &mut out, FlushDecompress::None)
            .map_err(|_| Unsupported("a damaged zlib stream"))?;
        if status == Status::StreamEnd {
            return Ok(out);
        }
        if z.total_in() == in_before && z.total_out() == out_before {
            return Err(Unsupported("a truncated zlib stream"));
        }
        if out.len() > 256 * 1024 * 1024 {
            return Err(Unsupported("a stream past 256 MB"));
        }
    }
}

/// `Depredict#filter`.
fn depredict(options: &Dict, data: Vec<u8>) -> R<Vec<u8>> {
    let predictor = match options.at(b"Predictor") {
        Obj::Null => 0,
        Obj::Num(n) => n.to_i()?,
        _ => return Err(Unsupported("Predictor")),
    };
    match predictor {
        0 | 1 => Ok(data),
        10..=15 => png_depredict(options, data),
        _ => Err(Unsupported("predictor Rust does not decode")),
    }
}

fn int_option(options: &Dict, key: &[u8], default: Option<i64>) -> R<i64> {
    match (options.at(key), default) {
        (Obj::Num(Num::Int(i)), _) => Ok(i),
        (Obj::Null | Obj::Bool(false), Some(d)) => Ok(d),
        _ => Err(Unsupported("predictor option")),
    }
}

fn png_depredict(options: &Dict, data: Vec<u8>) -> R<Vec<u8>> {
    let pixel_bytes = int_option(options, b"Colors", Some(1))?;
    let columns = int_option(options, b"Columns", None)?;
    if pixel_bytes <= 0 || columns < 0 || pixel_bytes > 64 || columns > 1 << 20 {
        return Err(Unsupported("predictor sizes"));
    }
    let pb = pixel_bytes as usize;
    let scanline_length = pb * columns as usize + 1;
    let mut pixels: Vec<Vec<Vec<u8>>> = Vec::new();
    let mut out = Vec::with_capacity(data.len());
    for (row, chunk) in data.chunks(scanline_length).enumerate() {
        let filter = chunk[0];
        let mut row_data: Vec<u8> = chunk[1..].to_vec();
        let upper_at = |index: usize, col_back: usize| -> R<u8> {
            let col = index / pb;
            if col < col_back {
                return Ok(0);
            }
            pixels[row - 1]
                .get(col - col_back)
                .and_then(|slice| slice.get(index % pb))
                .copied()
                .ok_or(Unsupported("predictor row shorter than the one before"))
        };
        match filter {
            0 => {}
            1 => {
                for index in 0..row_data.len() {
                    let left = if index < pb { 0 } else { row_data[index - pb] };
                    row_data[index] = row_data[index].wrapping_add(left);
                }
            }
            2 => {
                for (index, byte) in row_data.iter_mut().enumerate() {
                    let upper = if row == 0 { 0 } else { upper_at(index, 0)? };
                    *byte = upper.wrapping_add(*byte);
                }
            }
            3 => {
                for index in 0..row_data.len() {
                    let upper = if row == 0 { 0 } else { upper_at(index, 0)? } as u16;
                    let left = if index < pb { 0 } else { row_data[index - pb] } as u16;
                    row_data[index] = row_data[index].wrapping_add(((left + upper) / 2) as u8);
                }
            }
            4 => {
                for index in 0..row_data.len() {
                    let left = if index < pb {
                        0
                    } else {
                        i32::from(row_data[index - pb])
                    };
                    let (upper, upper_left) = if row == 0 {
                        (0, 0)
                    } else {
                        (
                            i32::from(upper_at(index, 0)?),
                            i32::from(upper_at(index, 1)?),
                        )
                    };
                    let p = left + upper - upper_left;
                    let (pa, pb_, pc) =
                        ((p - left).abs(), (p - upper).abs(), (p - upper_left).abs());
                    let paeth = if pa <= pb_ && pa <= pc {
                        left
                    } else if pb_ <= pc {
                        upper
                    } else {
                        upper_left
                    };
                    row_data[index] = row_data[index].wrapping_add(paeth as u8);
                }
            }
            _ => return Err(Unsupported("Invalid filter algorithm")),
        }
        out.extend_from_slice(&row_data);
        pixels.push(row_data.chunks(pb).map(<[u8]>::to_vec).collect());
    }
    Ok(out)
}
