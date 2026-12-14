//! Writes the laid-out pages as a PDF file. Not Prawn's bytes (the owner's equivalence rule): the
//! same pages, text, positions, sizes and colours, in the same embedded font.
//!
//! Each font is embedded as a subset (`subsetter`) in a Type 0 font with Identity-H encoding:
//! every distinct character drawn gets its own CID, mapped to its glyph (`CIDToGIDMap`) and back
//! to the character (`ToUnicode`), so text extraction gives the characters Prawn's simple fonts
//! give, a no-break space included. Glyph widths (`W`) are Prawn's whole thousandths, the widths
//! it lays lines out with, so viewers advance exactly where Prawn measured.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write as _;

use flate2::Compression;
use flate2::write::ZlibEncoder;

use super::font::{Font, Fonts, Style};
use super::prawn::{Op, PAGE_HEIGHT, PAGE_WIDTH};

/// A number as a PDF writes it: at most 4 decimals, no trailing zeros.
fn num(value: f64) -> String {
    let rounded = (value * 10_000.0).round() / 10_000.0;
    let mut text = format!("{rounded:.4}");
    while text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.pop();
    }
    if text == "-0" {
        text = "0".into();
    }
    text
}

fn color(rgb: [u8; 3]) -> String {
    rgb.map(|c| num(f64::from(c) / 255.0)).join(" ")
}

fn deflate(data: &[u8]) -> Vec<u8> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(data).expect("writing to memory");
    encoder.finish().expect("writing to memory")
}

/// The characters one font draws, each with its CID (1, 2, ... in character order).
struct Embedded<'f> {
    font: &'f Font,
    style: Style,
    cids: BTreeMap<char, u16>,
}

impl Embedded<'_> {
    fn hex(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len() * 4 + 2);
        out.push('<');
        for ch in text.chars() {
            let _ = write!(out, "{:04X}", self.cids[&ch]);
        }
        out.push('>');
        out
    }
}

struct Objects {
    out: Vec<u8>,
    offsets: Vec<usize>,
}

impl Objects {
    /// Reserves the next object number.
    fn reserve(&mut self) -> usize {
        self.offsets.push(0);
        self.offsets.len()
    }

    fn write(&mut self, id: usize, body: &[u8]) {
        self.offsets[id - 1] = self.out.len();
        self.out
            .extend_from_slice(format!("{id} 0 obj\n").as_bytes());
        self.out.extend_from_slice(body);
        self.out.extend_from_slice(b"\nendobj\n");
    }

    fn stream(&mut self, id: usize, dict: &str, data: &[u8]) {
        let compressed = deflate(data);
        let mut body = format!(
            "<< {dict} /Filter /FlateDecode /Length {} >>\nstream\n",
            compressed.len()
        )
        .into_bytes();
        body.extend_from_slice(&compressed);
        body.extend_from_slice(b"\nendstream");
        self.write(id, &body);
    }
}

/// The PDF of `pages`.
pub fn write(fonts: &Fonts, pages: &[Vec<Op>]) -> Result<Vec<u8>, String> {
    let mut used: BTreeMap<Style, BTreeMap<char, u16>> = BTreeMap::new();
    for op in pages.iter().flatten() {
        if let Op::Text { style, text, .. } = op {
            let chars = used.entry(*style).or_default();
            for ch in text.chars() {
                chars.insert(ch, 0);
            }
        }
    }
    let embedded: Vec<Embedded> = used
        .into_iter()
        .map(|(style, chars)| Embedded {
            font: fonts.get(style),
            style,
            cids: chars
                .into_keys()
                .enumerate()
                .map(|(i, ch)| (ch, (i + 1) as u16))
                .collect(),
        })
        .collect();

    let mut pdf = Objects {
        out: b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n".to_vec(),
        offsets: Vec::new(),
    };
    let catalog = pdf.reserve();
    let pages_id = pdf.reserve();
    let info = pdf.reserve();
    let font_ids: Vec<usize> = embedded.iter().map(|_| pdf.reserve()).collect();
    let page_ids: Vec<(usize, usize)> = pages
        .iter()
        .map(|_| (pdf.reserve(), pdf.reserve()))
        .collect();

    pdf.write(
        catalog,
        format!("<< /Type /Catalog /Pages {pages_id} 0 R >>").as_bytes(),
    );
    let kids: Vec<String> = page_ids
        .iter()
        .map(|(page, _)| format!("{page} 0 R"))
        .collect();
    pdf.write(
        pages_id,
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            pages.len()
        )
        .as_bytes(),
    );
    pdf.write(info, b"<< /Creator (Seera) /Producer (Seera) >>");

    for (embedded, &id) in embedded.iter().zip(&font_ids) {
        write_font(&mut pdf, id, embedded)?;
    }

    let resources: Vec<String> = embedded
        .iter()
        .zip(&font_ids)
        .map(|(e, id)| format!("/{} {id} 0 R", resource_name(e.style)))
        .collect();
    for (ops, &(page, contents)) in pages.iter().zip(&page_ids) {
        pdf.write(
            page,
            format!(
                "<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 {} {}] /Contents {contents} 0 R \
                 /Resources << /ProcSet [/PDF /Text] /Font << {} >> >> >>",
                num(PAGE_WIDTH),
                num(PAGE_HEIGHT),
                resources.join(" ")
            )
            .as_bytes(),
        );
        let content = page_content(ops, &embedded);
        pdf.stream(contents, "", content.as_bytes());
    }

    let xref = pdf.out.len();
    let mut tail = format!("xref\n0 {}\n0000000000 65535 f \n", pdf.offsets.len() + 1);
    for offset in &pdf.offsets {
        let _ = writeln!(tail, "{offset:010} 00000 n ");
    }
    let _ = write!(
        tail,
        "trailer\n<< /Size {} /Root {catalog} 0 R /Info {info} 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        pdf.offsets.len() + 1
    );
    pdf.out.extend_from_slice(tail.as_bytes());
    Ok(pdf.out)
}

fn resource_name(style: Style) -> &'static str {
    match style {
        Style::Normal => "F1",
        Style::Bold => "F2",
    }
}

fn page_content(ops: &[Op], embedded: &[Embedded]) -> String {
    let mut out = String::new();
    for op in ops {
        match op {
            Op::Text {
                x,
                y,
                style,
                size,
                text,
                color: rgb,
            } => {
                let Some(font) = embedded.iter().find(|e| e.style == *style) else {
                    continue;
                };
                let mut array = String::new();
                for (run, kern) in font.font.kerned_runs(text) {
                    array.push_str(&font.hex(&run));
                    if let Some(kern) = kern {
                        let _ = write!(array, " {} ", num(kern));
                    }
                }
                let _ = write!(
                    out,
                    "{} rg\nBT\n/{} {} Tf\n{} {} Td\n[{array}] TJ\nET\n",
                    color(*rgb),
                    resource_name(*style),
                    num(*size),
                    num(*x),
                    num(*y)
                );
            }
            Op::Rule {
                x1,
                x2,
                y,
                color: rgb,
            } => {
                let _ = write!(
                    out,
                    "{} RG\n1 w\n{} {} m\n{} {} l\nS\n",
                    color(*rgb),
                    num(*x1),
                    num(*y),
                    num(*x2),
                    num(*y)
                );
            }
            Op::Rect {
                x,
                y,
                width,
                height,
                color: rgb,
            } => {
                let _ = write!(
                    out,
                    "{} rg\n{} {} {} {} re\nf\n",
                    color(*rgb),
                    num(*x),
                    num(*y),
                    num(*width),
                    num(*height)
                );
            }
        }
    }
    out
}

/// A subset tag from the characters drawn: six capitals, the same for the same text.
fn subset_tag(cids: &BTreeMap<char, u16>) -> String {
    let mut hash: u32 = 2_166_136_261;
    for ch in cids.keys() {
        hash ^= u32::from(*ch);
        hash = hash.wrapping_mul(16_777_619);
    }
    (0..6)
        .map(|i| char::from(b'A' + ((hash >> (i * 5)) % 26) as u8))
        .collect()
}

fn write_font(pdf: &mut Objects, type0: usize, embedded: &Embedded) -> Result<(), String> {
    let font = embedded.font;
    let mut remapper = subsetter::GlyphRemapper::new();
    let mut cid_to_gid = vec![0u8; 2 * (embedded.cids.len() + 1)];
    let mut widths = Vec::with_capacity(embedded.cids.len());
    for (&ch, &cid) in &embedded.cids {
        let new_gid = remapper.remap(font.glyph(ch));
        cid_to_gid[2 * usize::from(cid)..2 * usize::from(cid) + 2]
            .copy_from_slice(&new_gid.to_be_bytes());
        widths.push(font.char_units(ch).to_string());
    }
    let subset = subsetter::subset(&font.data, 0, &remapper)
        .map_err(|e| format!("subsetting {}: {e:?}", font.postscript_name))?;
    let name = format!("{}+{}", subset_tag(&embedded.cids), font.postscript_name);

    let cid_font = pdf.reserve();
    let descriptor = pdf.reserve();
    let file = pdf.reserve();
    let to_unicode = pdf.reserve();
    let map = pdf.reserve();
    pdf.write(
        type0,
        format!(
            "<< /Type /Font /Subtype /Type0 /BaseFont /{name} /Encoding /Identity-H \
             /DescendantFonts [{cid_font} 0 R] /ToUnicode {to_unicode} 0 R >>"
        )
        .as_bytes(),
    );
    pdf.write(
        cid_font,
        format!(
            "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /{name} \
             /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> \
             /FontDescriptor {descriptor} 0 R /DW 0 /W [1 [{}]] /CIDToGIDMap {map} 0 R >>",
            widths.join(" ")
        )
        .as_bytes(),
    );
    let [x0, y0, x1, y1] = font.bbox;
    pdf.write(
        descriptor,
        format!(
            "<< /Type /FontDescriptor /FontName /{name} /Flags 32 /FontBBox [{x0} {y0} {x1} {y1}] \
             /ItalicAngle {} /Ascent {} /Descent {} /CapHeight {} /StemV 80 /FontFile2 {file} 0 R >>",
            num(font.italic_angle),
            font.ascender,
            font.descender,
            font.cap_height
        )
        .as_bytes(),
    );
    pdf.stream(file, "", &subset);
    pdf.stream(to_unicode, "", to_unicode_cmap(&embedded.cids).as_bytes());
    pdf.stream(map, "", &cid_to_gid);
    Ok(())
}

fn to_unicode_cmap(cids: &BTreeMap<char, u16>) -> String {
    let mut out = String::from(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
         /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
         /CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n\
         1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n",
    );
    let entries: Vec<(&char, &u16)> = cids.iter().collect();
    for chunk in entries.chunks(100) {
        let _ = writeln!(out, "{} beginbfchar", chunk.len());
        for (ch, cid) in chunk {
            let mut units = [0u16; 2];
            let hex: String = ch
                .encode_utf16(&mut units)
                .iter()
                .map(|u| format!("{u:04X}"))
                .collect();
            let _ = writeln!(out, "<{cid:04X}> <{hex}>");
        }
        out.push_str("endbfchar\n");
    }
    out.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
    out
}
