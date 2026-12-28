//! The design rules the files must keep (docs/design-system.md), checked over the files the site is
//! made of: the frontend, public/ and the Rust app's own templates and code.
//!
//! Seera is green with gold accents. Gold comes from the `--sr-gold*` variables or the gold
//! utilities; the hex and rgb values live only in those token definitions and in public/*.html,
//! which are served without the app's CSS. The retired golds and the old forced-dark colours must
//! not come back. Emails and PDF CVs are printed or mailed, not themed, so they keep their own
//! palette. public/*.html carry their own copy of the theme boot and the palette.

use std::path::{Path, PathBuf};

use regex::Regex;

const ROOTS: [&str; 3] = ["frontend", "public", "rust/app/src"];
const EXTENSIONS: [&str; 8] = ["html", "erb", "css", "js", "jsx", "rs", "json", "yml"];
/// Built or vendored files, the emails (their own palette, `SeeraEmail`'s), and this file (the
/// patterns).
const SKIPPED: [&str; 6] = [
    r"^frontend/assets/builds/",
    r"^frontend/vendor/",
    r"^public/(vite|assets)",
    r"/emails/",
    r"^rust/app/src/worker/email\.rs$",
    r"^rust/app/src/design_tests\.rs$",
];
const TOKENS_FILE: &str = "frontend/assets/stylesheets/application.tailwind.css";
const GOLD: &str = r"(?i)d6b877|f1dfae|9a7a2e|e3c98a|b8923f|214, ?184, ?119|241, ?223, ?174|227, ?201, ?138|184, ?146, ?63|154, ?122, ?46";
const GOLD_TOKEN: &str = r"^\s*--sr-gold(-[a-z0-9]+)?:\s*#[0-9a-fA-F]{6};\s*$";
const RETIRED: &str = r"(?i)c9a65e|a8842f|6f5418|c8a96a|200, ?169, ?106|238, ?243, ?238|#eef3ee";
const FORCED_DARK: [&str; 2] = [
    r#"<html[^>]*class="[^"]*\bdark\b"#,
    r##"theme-color" content="#07"##,
];

fn root() -> &'static Path {
    Path::new(crate::original::ROOT)
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// Every line of every file under `ROOTS` with one of `EXTENSIONS`, but `SKIPPED`: (path from the
/// repository root, line number, line).
fn lines() -> Vec<(String, usize, String)> {
    let skipped: Vec<Regex> = SKIPPED.iter().map(|p| Regex::new(p).unwrap()).collect();
    let mut files = Vec::new();
    for dir in ROOTS {
        walk(&root().join(dir), &mut files);
    }
    files.sort();
    let mut out = Vec::new();
    for file in files {
        let extension = file.extension().and_then(|e| e.to_str()).unwrap_or("");
        if !EXTENSIONS.contains(&extension) {
            continue;
        }
        let path = file
            .strip_prefix(root())
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if skipped.iter().any(|p| p.is_match(&path)) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        for (number, line) in text.lines().enumerate() {
            out.push((path.clone(), number + 1, line.to_string()));
        }
    }
    assert!(out.len() > 10_000, "found the site's files under {ROOTS:?}");
    out
}

#[test]
fn gold_is_hard_coded_only_in_the_tokens_and_the_public_pages() {
    let gold = Regex::new(GOLD).unwrap();
    let token = Regex::new(GOLD_TOKEN).unwrap();
    let public_page = Regex::new(r"^public/[^/]+\.html$").unwrap();
    let hits: Vec<String> = lines()
        .into_iter()
        .filter(|(path, _, line)| {
            gold.is_match(line)
                && !(path == TOKENS_FILE && token.is_match(line))
                && !public_page.is_match(path)
        })
        .map(|(path, number, line)| format!("{path}:{number}: {}", line.trim()))
        .collect();
    assert!(
        hits.is_empty(),
        "Use var(--sr-gold*) or the gold utilities instead (docs/design-system.md):\n{}",
        hits.join("\n")
    );
}

#[test]
fn no_retired_gold_or_old_dark_only_colours() {
    let retired = Regex::new(RETIRED).unwrap();
    let hits: Vec<String> = lines()
        .into_iter()
        .filter(|(_, _, line)| retired.is_match(line))
        .map(|(path, number, line)| format!("{path}:{number}: {}", line.trim()))
        .collect();
    assert!(
        hits.is_empty(),
        "Use the --sr-* variables instead (docs/design-system.md):\n{}",
        hits.join("\n")
    );
}

#[test]
fn no_page_forces_the_dark_theme() {
    let forced: Vec<Regex> = FORCED_DARK.iter().map(|p| Regex::new(p).unwrap()).collect();
    let hits: Vec<String> = lines()
        .into_iter()
        .filter(|(_, _, line)| forced.iter().any(|p| p.is_match(line)))
        .map(|(path, number, line)| format!("{path}:{number}: {}", line.trim()))
        .collect();
    assert!(
        hits.is_empty(),
        "Render shared/_theme_boot.html instead of forcing dark:\n{}",
        hits.join("\n")
    );
}

const PAGES: [&str; 7] = [
    "400",
    "404",
    "404.en",
    "406-unsupported-browser",
    "422",
    "500",
    "maintenance",
];
const OFF_PALETTE: &str = r"(?i)#7B2FF7|#9d5cff|#2EF2A3|123, ?47, ?247|46, ?242, ?163|#d30001|#c9a65e|#a8842f|#6f5418|#c8a96a|200, ?169, ?106";

fn public_page(name: &str) -> String {
    std::fs::read_to_string(root().join(format!("public/{name}.html"))).unwrap()
}

/// public/*.html are served as files, so each one carries its own copy of the theme boot and the
/// Seera palette (see shared/_theme_boot.html), gold spark included.
#[test]
fn public_pages_follow_the_saved_or_os_theme_in_the_seera_palette() {
    let off_palette = Regex::new(OFF_PALETTE).unwrap();
    let forced_dark = Regex::new(r#"<html[^>]*class="[^"]*dark"#).unwrap();
    for name in PAGES {
        let html = public_page(name);
        assert!(
            html.contains("localStorage.getItem('seera-theme')"),
            "{name}"
        );
        assert!(html.contains("prefers-color-scheme: dark"), "{name}");
        assert!(
            html.contains(r##"<meta name="theme-color" content="#ffffff" media="(prefers-color-scheme: light)">"##),
            "{name}"
        );
        assert!(
            html.contains(r##"<meta name="theme-color" content="#050a07" media="(prefers-color-scheme: dark)">"##),
            "{name}"
        );
        assert!(html.contains("#0b7f48"), "{name}");
        assert!(html.contains(r##"fill="#d6b877""##), "{name}");
        assert!(!off_palette.is_match(&html), "{name}");
        assert!(!forced_dark.is_match(&html), "{name}");
        let (first, second) = if name.ends_with(".en") {
            ("en", "ar")
        } else {
            ("ar", "en")
        };
        let dir = |lang| if lang == "ar" { "rtl" } else { "ltr" };
        assert!(
            html.contains(&format!(r#"<html lang="{first}" dir="{}">"#, dir(first))),
            "{name}"
        );
        assert!(
            html.contains(&format!(r#"lang="{second}" dir="{}""#, dir(second))),
            "{name}"
        );
        assert!(html.contains(r#"<a href="/" class="btn btn-p">"#), "{name}");
    }
}

#[test]
fn the_english_404_is_the_404_with_english_first() {
    let (ar, en) = (public_page("404"), public_page("404.en"));
    let part = |html: &str, open: &str, close: &str| {
        let start = html.find(open).expect(open);
        let end = html.rfind(close).expect(close) + close.len();
        html[start..end].to_string()
    };
    let (ar_main, en_main) = (
        part(&ar, "<main>", "</main>"),
        part(&en, "<main>", "</main>"),
    );
    let english = "The page you were looking for";
    let arabic = "الصفحة التي تبحث عنها";
    assert!(en_main.find(english).unwrap() < en_main.find(arabic).unwrap());
    assert!(ar_main.find(arabic).unwrap() < ar_main.find(english).unwrap());
    assert_eq!(
        part(&ar, "<style>", "</style>"),
        part(&en, "<style>", "</style>")
    );
}
