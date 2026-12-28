//! `multipart/form-data` as Rack 3.2 reads it (rack/multipart/parser.rb) and Rails turns it into
//! parameters (`ActionDispatch::Http::UploadedFile` for a file), for the bodies browsers send: a
//! `FormData` or a `multipart: true` form. Anything Rack might read otherwise is `None`, and the
//! request goes to Rails whole:
//!
//! - `Content-Type: multipart/form-data; boundary=<b>`, `<b>` letters, digits, `-` and `_` (at
//!   most 70, Rack's limit);
//! - the body starts with `--<b>\r\n` (no preamble) and ends with `--<b>--` and at most one
//!   `\r\n`; `--<b>` appears nowhere else: Rack scans for the boundary 1 MB at a time with `\A`
//!   anchored at each buffer's start, so a part holding it could end where a single scan would not;
//! - each part's head is a `Content-Disposition: form-data; name="<n>"` line, plus
//!   `; filename="<f>"` for a file, then for a file at most one `Content-Type: <v>` line: no other
//!   headers, no folding, one space after each colon. `<n>` is letters, digits and `_` (a plain
//!   key, given once); `<f>` is UTF-8 that is not blank, with no `"`, `\`, `/`, `%` or control
//!   characters, so Rack's unescaping, basename and `scrub` leave it as sent;
//! - a field's value is UTF-8 (Rails refuses others with 400); at most 16 parts, one file.

use serde_json::{Map, Value as Json};

/// The parts Rust reads in one body.
const MAX_PARTS: usize = 16;
/// `CONTENT_DISPOSITION_MAX_BYTES`: past it Rack ignores the header.
const MAX_DISPOSITION: usize = 1536;

/// A file part: `params[name]` is an `UploadedFile` with these.
#[derive(Debug, PartialEq)]
pub struct Upload {
    pub name: String,
    /// `original_filename`.
    pub filename: String,
    /// `content_type`: the part's `Content-Type` as sent, `None` without one.
    pub content_type: Option<String>,
    /// The tempfile's bytes (`size`, and what `path` holds).
    pub data: Vec<u8>,
}

/// The body's parameters: the fields as strings, and the file.
#[derive(Debug, PartialEq)]
pub struct Form {
    pub fields: Map<String, Json>,
    pub upload: Option<Upload>,
}

/// The form in `body`, sent with this `Content-Type` value; `None` when Rack might read it
/// otherwise.
pub fn parse(content_type: &str, body: &[u8]) -> Option<Form> {
    let boundary = content_type.strip_prefix("multipart/form-data; boundary=")?;
    if boundary.is_empty()
        || boundary.len() > 70
        || !boundary
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    let dash = format!("--{boundary}").into_bytes();
    let mut pos = dash.len() + 2;
    if !body.starts_with(&dash) || body.get(dash.len()..pos) != Some(b"\r\n") {
        return None;
    }
    let mut form = Form {
        fields: Map::new(),
        upload: None,
    };
    for _ in 0..MAX_PARTS {
        let head_end = pos + find(&body[pos..], b"\r\n\r\n")?;
        let data_start = head_end + 4;
        // The first `--<b>` after the head: it must close this part, after a CRLF.
        let next = pos + find(&body[pos..], &dash)?;
        if next < data_start + 2 || &body[next - 2..next] != b"\r\n" {
            return None;
        }
        let data = &body[data_start..next - 2];
        let after = next + dash.len();
        let last = match body.get(after..after + 2) {
            Some(b"\r\n") => false,
            Some(b"--") => true,
            _ => return None,
        };
        part(&body[pos..head_end], data, &mut form)?;
        if last {
            let rest = &body[after + 2..];
            return (rest.is_empty() || rest == b"\r\n").then_some(form);
        }
        pos = after + 2;
    }
    None
}

/// One part's head and data into the form.
fn part(head: &[u8], data: &[u8], form: &mut Form) -> Option<()> {
    let head = std::str::from_utf8(head).ok()?;
    let mut lines = head.split("\r\n");
    let disposition = lines.next()?.strip_prefix("Content-Disposition: ")?;
    if disposition.len() > MAX_DISPOSITION || !plain_text(disposition) {
        return None;
    }
    let rest = disposition.strip_prefix("form-data; name=\"")?;
    let (name, rest) = rest.split_once('"')?;
    if name.is_empty()
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        || form.fields.contains_key(name)
        || form.upload.as_ref().is_some_and(|u| u.name == name)
    {
        return None;
    }
    let filename = match rest {
        "" => None,
        rest => {
            let filename = rest.strip_prefix("; filename=\"")?.strip_suffix('"')?;
            if filename.contains(['"', '\\', '/', '%']) || filename.chars().all(char::is_whitespace)
            {
                return None;
            }
            Some(filename)
        }
    };
    let content_type = match lines.next() {
        None => None,
        Some(line) => {
            let value = line.strip_prefix("Content-Type: ")?;
            if value.is_empty()
                || !plain_text(value)
                || value.starts_with(' ')
                || value.ends_with(' ')
            {
                return None;
            }
            Some(value.to_string())
        }
    };
    if lines.next().is_some() {
        return None;
    }
    match filename {
        None => {
            // A field: no `Content-Type` (a `text/plain; charset=` one re-encodes the value).
            if content_type.is_some() {
                return None;
            }
            let value = std::str::from_utf8(data).ok()?;
            form.fields.insert(name.into(), Json::String(value.into()));
        }
        Some(filename) => {
            if form.upload.is_some() {
                return None;
            }
            form.upload = Some(Upload {
                name: name.into(),
                filename: filename.into(),
                content_type,
                data: data.to_vec(),
            });
        }
    }
    Some(())
}

/// No control characters (tabs included) and no DEL.
fn plain_text(text: &str) -> bool {
    !text.chars().any(|c| c.is_control())
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    memchr::memmem::find(haystack, needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `parse` reads in every `*.body` of `MULTIPART_DIR` (with its `content-type`), as JSON
    /// in `MULTIPART_OUT` (what the cross-check with Rack read while Rails was there).
    #[test]
    #[ignore]
    fn dump_forms() {
        use sha2::Digest;
        let dir = std::path::PathBuf::from(std::env::var("MULTIPART_DIR").unwrap());
        let content_type = std::fs::read_to_string(dir.join("content-type")).unwrap();
        let mut out = Map::new();
        let mut paths: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "body"))
            .collect();
        paths.sort();
        for path in paths {
            let form = parse(&content_type, &std::fs::read(&path).unwrap()).map(|form| {
                let upload = form.upload.map(|u| {
                    let digest: String = sha2::Sha256::digest(&u.data)
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect();
                    serde_json::json!({
                        "name": u.name, "filename": u.filename,
                        "content_type": u.content_type, "data": digest,
                    })
                });
                serde_json::json!({ "fields": form.fields, "upload": upload })
            });
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            out.insert(name, form.unwrap_or(Json::Null));
        }
        std::fs::write(
            std::env::var("MULTIPART_OUT").unwrap(),
            serde_json::to_string(&out).unwrap(),
        )
        .unwrap();
    }

    const TYPE: &str = "multipart/form-data; boundary=----WebKitFormBoundaryAbC123";

    fn body(parts: &[&str]) -> Vec<u8> {
        let mut body = String::new();
        for part in parts {
            body.push_str("------WebKitFormBoundaryAbC123\r\n");
            body.push_str(part);
            body.push_str("\r\n");
        }
        body.push_str("------WebKitFormBoundaryAbC123--\r\n");
        body.into_bytes()
    }

    const TOKEN: &str = "Content-Disposition: form-data; name=\"authenticity_token\"\r\n\r\nabc";
    const FILE: &str = "Content-Disposition: form-data; name=\"pdf_file\"; filename=\"سيرة cv.pdf\"\r\nContent-Type: application/pdf\r\n\r\n%PDF-1.4\r\n\r\nbinary\r\n";

    #[test]
    fn reads_a_browser_form_as_rack() {
        let form = parse(
            TYPE,
            &body(&[
                TOKEN,
                FILE,
                "Content-Disposition: form-data; name=\"target_job\"\r\n\r\n",
            ]),
        )
        .unwrap();
        assert_eq!(form.fields.len(), 2);
        assert_eq!(form.fields["authenticity_token"], "abc");
        assert_eq!(form.fields["target_job"], "");
        let upload = form.upload.unwrap();
        assert_eq!(upload.name, "pdf_file");
        assert_eq!(upload.filename, "سيرة cv.pdf");
        assert_eq!(upload.content_type.as_deref(), Some("application/pdf"));
        assert_eq!(upload.data, b"%PDF-1.4\r\n\r\nbinary\r\n");
        // No final CRLF.
        let mut plain = body(&[FILE]);
        plain.truncate(plain.len() - 2);
        assert!(parse(TYPE, &plain).unwrap().upload.is_some());
        // No Content-Type on the file.
        let untyped = "Content-Disposition: form-data; name=\"f\"; filename=\"a.pdf\"\r\n\r\nx";
        assert_eq!(
            parse(TYPE, &body(&[untyped]))
                .unwrap()
                .upload
                .unwrap()
                .content_type,
            None
        );
    }

    #[test]
    fn leaves_anything_else_to_rails() {
        let file = |filename: &str| {
            format!(
                "Content-Disposition: form-data; name=\"f\"; filename=\"{filename}\"\r\nContent-Type: application/pdf\r\n\r\nx"
            )
        };
        let cases: Vec<Vec<u8>> = vec![
            // Preamble, epilogue, no end, a boundary inside a part.
            [b"x\r\n".as_slice(), &body(&[TOKEN])].concat(),
            [body(&[TOKEN]), b"more".to_vec()].concat(),
            body(&[TOKEN])[..40].to_vec(),
            body(&["Content-Disposition: form-data; name=\"a\"\r\n\r\nx------WebKitFormBoundaryAbC123y"]),
            body(&["Content-Disposition: form-data; name=\"a\"\r\n\r\n------WebKitFormBoundaryAbC123"]),
            // Names and filenames Rack reads otherwise.
            body(&["Content-Disposition: form-data; name=\"a[b]\"\r\n\r\nx"]),
            body(&[TOKEN, TOKEN]),
            body(&[&file("")]),
            body(&[&file("  ")]),
            body(&[&file("a%20b.pdf")]),
            body(&[&file("C:\\cv.pdf")]),
            body(&[&file("dir/cv.pdf")]),
            body(&[&file("a\tb.pdf")]),
            body(&[FILE, FILE]),
            body(&["Content-Disposition: form-data; name=\"f\"; filename*=UTF-8''a.pdf\r\n\r\nx"]),
            // Other headers, folding, a typed field, header case, spacing.
            body(&["Content-Disposition: form-data; name=\"a\"\r\nContent-ID: x\r\n\r\nx"]),
            body(&["Content-Disposition: form-data;\r\n name=\"a\"\r\n\r\nx"]),
            body(&["Content-Disposition: form-data; name=\"a\"\r\nContent-Type: text/plain; charset=latin1\r\n\r\nx"]),
            body(&["content-disposition: form-data; name=\"a\"\r\n\r\nx"]),
            body(&["Content-Disposition:  form-data; name=\"a\"\r\n\r\nx"]),
            body(&["Content-Disposition: form-data; name=a\r\n\r\nx"]),
            b"------WebKitFormBoundaryAbC123\r\nContent-Disposition: form-data; name=\"a\"\r\n\r\n\xff\r\n------WebKitFormBoundaryAbC123--".to_vec(),
            // Too many parts.
            body(&(0..17).map(|i| format!("Content-Disposition: form-data; name=\"a{i}\"\r\n\r\nx")).collect::<Vec<_>>().iter().map(String::as_str).collect::<Vec<_>>()),
        ];
        for (index, case) in cases.iter().enumerate() {
            assert_eq!(
                parse(TYPE, case),
                None,
                "case {index}: {}",
                String::from_utf8_lossy(case)
            );
        }
        for content_type in [
            "multipart/form-data; boundary=\"----WebKitFormBoundaryAbC123\"",
            "multipart/form-data;boundary=----WebKitFormBoundaryAbC123",
            "Multipart/Form-Data; boundary=----WebKitFormBoundaryAbC123",
            "multipart/form-data; boundary=----WebKitFormBoundaryAbC123; charset=utf-8",
        ] {
            assert_eq!(parse(content_type, &body(&[TOKEN])), None, "{content_type}");
        }
    }
}
