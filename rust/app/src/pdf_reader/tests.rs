use super::*;

#[test]
fn cleans_text_as_the_services() {
    assert_eq!(clean_text("  a \t b\n\n\n\n c  \n\0d "), "a b\n\nc\nd");
    assert_eq!(detect_language("abc"), "en");
    assert_eq!(detect_language("  "), "unknown");
    assert_eq!(detect_language("123"), "unknown");
}

/// The repository root, from rust/app.
fn root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// What Rust gives a PDF, as `fixtures/pdf_text/expected.rb` writes Ruby's: the import's text and
/// language, the analysis' text, or `rails` where Rust leaves it to Rails.
fn outcome(data: &[u8]) -> serde_json::Value {
    let import = match import_text(data) {
        Ok(Some(i)) => serde_json::json!({"ok": {"text": i.text, "language": i.language}}),
        Ok(None) => serde_json::json!({"rails": "CorruptedFileError"}),
        Err(why) => serde_json::json!({"rails": why.0}),
    };
    let analysis = match analysis_text(data) {
        Ok(text) => serde_json::json!({"ok": text}),
        Err(why) => serde_json::json!({"rails": why.0}),
    };
    serde_json::json!({"import": import, "analysis": analysis})
}

/// The fixtures Rust leaves to Rails, and why.
const RAILS_READS: [(&str, &str); 1] = [(
    // Rotated 90 degrees: the same letter stacked in one column, where which copy Ruby's
    // `sort!` keeps cannot be known.
    "rust/fixtures/pdf_text/files/reportlab-rotated.pdf",
    "overlapping runs Ruby's sort orders unknowably",
)];

/// Every fixture PDF: Rust gives pdf-reader's text through both services, or leaves the ones
/// listed to Rails.
#[test]
fn reads_every_fixture_as_pdf_reader() {
    let expected: serde_json::Map<String, serde_json::Value> = serde_json::from_str(
        &std::fs::read_to_string(root().join("rust/fixtures/pdf_text/expected.json")).unwrap(),
    )
    .unwrap();
    assert!(expected.len() >= 18);
    let mut failures = Vec::new();
    for (path, ruby) in &expected {
        let rust = outcome(&std::fs::read(root().join(path)).unwrap());
        if let Some((_, why)) = RAILS_READS.iter().find(|(p, _)| p == path) {
            assert_eq!(rust["import"]["rails"], *why, "{path}");
            assert_eq!(rust["analysis"]["rails"], *why, "{path}");
            continue;
        }
        for service in ["import", "analysis"] {
            // Where Ruby raises, Rails answers: Rust must leave it.
            let same = match (rust[service].get("ok"), ruby[service].get("ok")) {
                (Some(rust), Some(ruby)) => rust == ruby,
                (None, None) => true,
                _ => false,
            };
            if !same {
                failures.push(format!(
                    "{path} {service}: Rust {} / Ruby {}",
                    rust[service], ruby[service]
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// With no Rails, the fixtures Rust leaves to Rails otherwise read as Ruby read them: Ruby's
/// `sort!` is stable (glibc's `qsort_r`), so equal runs stay in the order they came in.
#[test]
fn reads_the_rails_fixtures_with_no_rails() {
    crate::units::not_found::without_original_on_this_thread();
    let expected: serde_json::Map<String, serde_json::Value> = serde_json::from_str(
        &std::fs::read_to_string(root().join("rust/fixtures/pdf_text/expected.json")).unwrap(),
    )
    .unwrap();
    for (path, _) in RAILS_READS {
        let rust = outcome(&std::fs::read(root().join(path)).unwrap());
        assert_eq!(rust, expected[path], "{path}");
    }
}

/// For `fixtures/pdf-text-cross-check`: Rust's outcome for every PDF in `PDF_TEXT_DIR`, as JSON
/// in `PDF_TEXT_OUT`.
#[test]
#[ignore]
fn dump_outcomes() {
    let dir = std::env::var("PDF_TEXT_DIR").unwrap();
    let mut out = serde_json::Map::new();
    let mut paths: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "pdf"))
        .collect();
    paths.sort();
    for path in paths {
        let data = std::fs::read(&path).unwrap();
        out.insert(path.display().to_string(), outcome(&data));
    }
    std::fs::write(
        std::env::var("PDF_TEXT_OUT").unwrap(),
        serde_json::to_string_pretty(&out).unwrap(),
    )
    .unwrap();
}
