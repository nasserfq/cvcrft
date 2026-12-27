//! `dump_pdfs` (ignored; rust/fixtures/pdf-render-cross-check runs it): every résumé of
//! rust/fixtures/seed_pdf.rb in every template, read from the database as the unit reads it and
//! drawn, into `PDF_RENDER_DIR/<resume>-<template>.pdf`, or `.unsupported` with the reason Rust
//! leaves it to Rails. The script then compares them with Prawn's. `draws_what_matched_prawn`
//! checks the same drawings, without Rails, against what last matched (pdf_render/drawn.json).

use std::path::Path;

use super::load::{LoadError, saved_resume};
use super::templates::TEMPLATES;
use super::{Fonts, render};

/// rust/fixtures/seed_pdf.rb's `RESUMES` and their owners.
const RESUMES: [(&str, i64, i64); 13] = [
    ("sample", 3_000_008_101, 3_000_008_001),
    ("long", 3_000_008_102, 3_000_008_001),
    ("minimal", 3_000_008_103, 3_000_008_001),
    ("special", 3_000_008_104, 3_000_008_001),
    ("sidebar", 3_000_008_105, 3_000_008_001),
    ("draft_education", 3_000_008_106, 3_000_008_001),
    ("dates", 3_000_008_107, 3_000_008_001),
    ("arabic", 3_000_008_108, 3_000_008_001),
    ("parse_date", 3_000_008_109, 3_000_008_001),
    ("float_skills", 3_000_008_110, 3_000_008_001),
    ("other_user", 3_000_008_111, 3_000_008_002),
    ("limited", 3_000_008_112, 3_000_008_003),
    ("limited_arabic", 3_000_008_113, 3_000_008_003),
];

/// Every résumé of `RESUMES` in every template, read from the database as the unit reads it and
/// drawn: `<resume>-<template>` and the PDF, or the reason Rust leaves it to Rails.
async fn draw_all(pool: &sqlx::PgPool) -> Vec<(String, Result<Vec<u8>, String>)> {
    let fonts = Fonts::load(Path::new(crate::original::ROOT)).unwrap();
    let mut out = Vec::new();
    for (name, id, user) in RESUMES {
        let saved = match saved_resume(pool, user, id).await {
            Ok(saved) => saved,
            Err(LoadError::Unsupported(why)) => {
                for template in &TEMPLATES {
                    out.push((format!("{name}-{}", template.key), Err(why.0.clone())));
                }
                continue;
            }
            Err(other) => panic!("{name}: {other:?}"),
        };
        for template in &TEMPLATES {
            let drawn =
                render(&fonts, template.key, &saved.resume, &saved.data).map_err(|why| why.0);
            out.push((format!("{name}-{}", template.key), drawn));
        }
    }
    out
}

#[tokio::test]
#[ignore = "needs the seeded database; run by rust/fixtures/pdf-render-cross-check"]
async fn dump_pdfs() {
    let dir = std::env::var("PDF_RENDER_DIR").expect("PDF_RENDER_DIR");
    let dir = Path::new(&dir);
    std::fs::create_dir_all(dir).unwrap();
    let pool = sqlx::PgPool::connect_lazy_with(crate::rails_session::connect_options_from_env());
    for (base, drawn) in draw_all(&pool).await {
        match drawn {
            Ok(pdf) => std::fs::write(dir.join(format!("{base}.pdf")), pdf).unwrap(),
            Err(why) => std::fs::write(dir.join(format!("{base}.unsupported")), why).unwrap(),
        }
    }
}

/// What Rust drew when rust/fixtures/pdf-render-cross-check last found it the same as Prawn's
/// (pages, text runs, positions, page 1's pixels): the SHA-256 of each PDF, or the reason Rust
/// leaves it to Rails. Against the seeded recording database (rust/fixtures/seed.sql), when
/// `RAILS_SESSION_TEST_DATABASE_URL` names it (CI's `rust` job): every drawing must be the same
/// bytes. `PDF_RENDER_WRITE=1` writes the file again; check the drawings with Prawn first.
#[tokio::test]
async fn draws_what_matched_prawn() {
    let Ok(url) = std::env::var("RAILS_SESSION_TEST_DATABASE_URL") else {
        eprintln!("RAILS_SESSION_TEST_DATABASE_URL not set: skipped");
        return;
    };
    let pool = sqlx::PgPool::connect(&url).await.expect("connects");
    let mut drawn = serde_json::Map::new();
    for (base, outcome) in draw_all(&pool).await {
        let value = match outcome {
            Ok(pdf) => {
                use sha2::Digest;
                let digest = sha2::Sha256::digest(&pdf);
                let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
                format!("sha256:{hex}")
            }
            Err(why) => format!("unsupported: {why}"),
        };
        drawn.insert(base, value.into());
    }
    let path = Path::new(crate::original::ROOT).join("rust/fixtures/pdf_render/drawn.json");
    let drawn = serde_json::Value::Object(drawn);
    if std::env::var("PDF_RENDER_WRITE").is_ok_and(|v| v == "1") {
        let text = serde_json::to_string_pretty(&drawn).expect("JSON") + "\n";
        std::fs::write(&path, text).expect("writes drawn.json");
    }
    let committed: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("drawn.json"))
            .expect("drawn.json is JSON");
    assert_eq!(
        drawn.as_object().map(|m| m.len()),
        Some(13 * TEMPLATES.len())
    );
    for (base, value) in drawn.as_object().expect("an object") {
        assert_eq!(
            Some(value),
            committed.get(base),
            "{base}: drawn differently from what matched Prawn (rust/fixtures/pdf-render-cross-check)"
        );
    }
}

#[test]
fn measures_as_prawn() {
    let fonts = Fonts::load(Path::new(crate::original::ROOT)).unwrap();
    // ttfunk's numbers for Liberation Sans (`Integer(value * 1000 / 2048)`).
    assert_eq!(
        (
            fonts.normal.ascender,
            fonts.normal.descender,
            fonts.normal.line_gap
        ),
        (728, -210, 149)
    );
    assert_eq!(fonts.normal.char_units('a'), 556);
    assert_eq!(fonts.bold.char_units('W'), 943);
}

#[test]
fn kerns_as_prawn() {
    let fonts = Fonts::load(Path::new(crate::original::ROOT)).unwrap();
    // `width_of("AVA Team", size: 10, kerning: true)` and without, from Prawn 2.5.
    assert_eq!(
        fonts.normal.width_of("AVA Team", 10.0, true),
        44.974804687500004
    );
    assert_eq!(
        fonts.normal.width_of("AVA Team", 10.0, false),
        48.300000000000004
    );
}
