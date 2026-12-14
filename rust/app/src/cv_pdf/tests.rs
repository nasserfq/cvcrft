//! `dump_pdfs` (ignored; rust/fixtures/pdf-render-cross-check runs it): every résumé of
//! rust/fixtures/seed_pdf.rb in every template, read from the database as the unit reads it and
//! drawn, into `PDF_RENDER_DIR/<resume>-<template>.pdf`, or `.unsupported` with the reason Rust
//! leaves it to Rails. The script then compares them with Prawn's.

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

#[tokio::test]
#[ignore = "needs the seeded database; run by rust/fixtures/pdf-render-cross-check"]
async fn dump_pdfs() {
    let dir = std::env::var("PDF_RENDER_DIR").expect("PDF_RENDER_DIR");
    let dir = Path::new(&dir);
    std::fs::create_dir_all(dir).unwrap();
    let fonts = Fonts::load(Path::new(crate::original::ROOT)).unwrap();
    let pool = sqlx::PgPool::connect_lazy_with(crate::rails_session::connect_options_from_env());
    for (name, id, user) in RESUMES {
        let saved = match saved_resume(&pool, user, id).await {
            Ok(saved) => Some(saved),
            Err(LoadError::Unsupported(why)) => {
                for template in &TEMPLATES {
                    std::fs::write(
                        dir.join(format!("{name}-{}.unsupported", template.key)),
                        &why.0,
                    )
                    .unwrap();
                }
                None
            }
            Err(other) => panic!("{name}: {other:?}"),
        };
        let Some(saved) = saved else { continue };
        for template in &TEMPLATES {
            let base = dir.join(format!("{name}-{}", template.key));
            match render(&fonts, template.key, &saved.resume, &saved.data) {
                Ok(pdf) => std::fs::write(base.with_extension("pdf"), pdf).unwrap(),
                Err(why) => std::fs::write(base.with_extension("unsupported"), why.0).unwrap(),
            }
        }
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
