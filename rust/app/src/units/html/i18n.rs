//! Rails' `I18n.t` over config/locales/*.yml, read once at start: the app's own files in the order
//! `I18n.load_path` has them (sorted, later files winning key by key), with `fallbacks = [:en]`
//! (config/application.rb) and the i18n gem's default pluralization (`one` when the count is 1,
//! else `other`; no rails-i18n rules).
//!
//! Gems put their own files before the app's; no page these units render uses one of their keys,
//! and a key missing here is an error, so the page goes to Rails instead of rendering differently.
//! Psych reads YAML 1.1 and this parser YAML 1.2: a plain (unquoted) value the two might read
//! differently (`yes`, `off`, `010`, a date, a merge key, anything not a string), a tagged one or an
//! alias is kept as `Unsure`, and asking for it is an error too. A quoted scalar (`"on": "On"`) is a
//! string to both.

use std::collections::BTreeMap;
use std::path::Path;

use yaml_rust2::parser::{Event, MarkedEventReceiver, Parser};
use yaml_rust2::scanner::{Marker, TScalarStyle};

/// `config.i18n.available_locales`.
pub const LOCALES: [&str; 2] = ["ar", "en"];

/// `config.i18n.fallbacks`.
const FALLBACK: &str = "en";

#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    Text(String),
    List(Vec<Entry>),
    Tree(BTreeMap<String, Entry>),
    /// A value Psych might read differently.
    Unsure,
}

/// What a lookup gives: text, or a list of texts (`t('home_landing.hero_samples')`).
#[derive(Debug, Clone, PartialEq)]
pub enum Translation {
    Text(String),
    List(Vec<String>),
}

pub struct I18n {
    root: BTreeMap<String, Entry>,
}

impl I18n {
    /// Every `*.yml` directly under `config/locales`, in file name order.
    pub fn load(rails_root: &Path) -> Result<Self, String> {
        let dir = rails_root.join("config/locales");
        let mut files: Vec<_> = std::fs::read_dir(&dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .filter(|path| path.extension().is_some_and(|ext| ext == "yml"))
            .collect();
        files.sort();
        let mut root = BTreeMap::new();
        for path in files {
            let text =
                std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let docs = documents(&text).map_err(|e| format!("{}: {e}", path.display()))?;
            for doc in &docs {
                match entry(doc) {
                    Entry::Tree(tree) => merge(&mut root, tree),
                    _ if doc.is_empty() => {}
                    _ => return Err(format!("{}: not a map of locales", path.display())),
                }
            }
        }
        for locale in LOCALES {
            if !matches!(root.get(locale), Some(Entry::Tree(_))) {
                return Err(format!("config/locales: no {locale} translations"));
            }
        }
        Ok(Self { root })
    }

    #[cfg(test)]
    pub fn from_yaml(yaml: &str) -> Self {
        let mut root = BTreeMap::new();
        for doc in documents(yaml).expect("YAML") {
            if let Entry::Tree(tree) = entry(&doc) {
                merge(&mut root, tree);
            }
        }
        Self { root }
    }

    /// `I18n.t(key, locale:)`, falling back to English, with `%{name}` taken from `values`.
    /// `count` picks `one` or `other` when the entry is a map of them, and is interpolated too.
    /// Values are put in as given: the caller escapes them for an `_html` key.
    pub fn translate(
        &self,
        locale: &str,
        key: &str,
        values: &[(&str, String)],
    ) -> Result<Translation, String> {
        let found = std::iter::once(locale)
            .chain((locale != FALLBACK).then_some(FALLBACK))
            .find_map(|locale| self.lookup(locale, key))
            .ok_or_else(|| format!("translation missing: {locale}.{key}"))?;
        let count = values.iter().find(|(name, _)| *name == "count");
        let found = match (found, count) {
            (Entry::Tree(forms), Some((_, count))) => {
                let form = if count == "1" { "one" } else { "other" };
                forms
                    .get(form)
                    .ok_or_else(|| format!("{locale}.{key} has no {form}"))?
            }
            (found, _) => found,
        };
        match found {
            Entry::Text(text) => interpolate(text, values).map(Translation::Text),
            Entry::List(items) if values.is_empty() => items
                .iter()
                .map(|item| match item {
                    Entry::Text(text) => Ok(text.clone()),
                    _ => Err(format!("{locale}.{key}: not a list of texts")),
                })
                .collect::<Result<_, _>>()
                .map(Translation::List),
            _ => Err(format!(
                "{locale}.{key}: not a text Rails would read the same"
            )),
        }
    }

    fn lookup(&self, locale: &str, key: &str) -> Option<&Entry> {
        let mut entry = self.root.get(locale)?;
        for part in key.split('.') {
            match entry {
                Entry::Tree(tree) => entry = tree.get(part)?,
                _ => return None,
            }
        }
        Some(entry)
    }
}

/// The i18n gem's interpolation for the forms these pages use: `%{name}`. With no values the text
/// is returned as it is (as the gem does); `%%` and `%<name>…` are errors.
fn interpolate(text: &str, values: &[(&str, String)]) -> Result<String, String> {
    if values.is_empty() {
        return Ok(text.to_string());
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('%') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        if let Some(named) = after.strip_prefix('{') {
            let end = named
                .find('}')
                .ok_or_else(|| format!("unclosed %{{ in {text:?}"))?;
            let name = &named[..end];
            let (_, value) = values
                .iter()
                .find(|(n, _)| *n == name)
                .ok_or_else(|| format!("missing interpolation argument {name} in {text:?}"))?;
            out.push_str(value);
            rest = &named[end + 1..];
        } else if after.starts_with(['%', '<']) {
            return Err(format!("unsupported interpolation in {text:?}"));
        } else {
            out.push('%');
            rest = after;
        }
    }
    out.push_str(rest);
    Ok(out)
}

/// I18n's `deep_merge`: maps merge key by key, anything else is replaced by the later file's.
fn merge(into: &mut BTreeMap<String, Entry>, from: BTreeMap<String, Entry>) {
    for (key, value) in from {
        match (into.get_mut(&key), value) {
            (Some(Entry::Tree(old)), Entry::Tree(new)) => merge(old, new),
            (_, value) => {
                into.insert(key, value);
            }
        }
    }
}

/// A YAML node as the parser gave it, with how each scalar was written.
#[derive(Debug)]
enum Node {
    /// The text, and whether it was plain (unquoted, untagged): only then may Psych read it as
    /// something else. `None` for a tagged scalar.
    Scalar(String, Option<bool>),
    Seq(Vec<Node>),
    /// The pairs, and a key still waiting for its value.
    Map(Vec<(Node, Node)>, Option<Box<Node>>),
    /// An alias, or a tagged collection.
    Other,
}

impl Node {
    fn is_empty(&self) -> bool {
        matches!(self, Node::Scalar(text, Some(true)) if text.is_empty() || text == "~" || text == "null")
    }
}

/// The parser's events, folded into one `Node` per document.
#[derive(Default)]
struct Builder {
    stack: Vec<Node>,
    docs: Vec<Node>,
}

impl Builder {
    fn add(&mut self, node: Node) {
        match self.stack.last_mut() {
            None => self.docs.push(node),
            Some(Node::Seq(items)) => items.push(node),
            Some(Node::Map(pairs, pending)) => match pending.take() {
                None => *pending = Some(Box::new(node)),
                Some(key) => pairs.push((*key, node)),
            },
            Some(_) => {}
        }
    }
}

impl MarkedEventReceiver for Builder {
    fn on_event(&mut self, event: Event, _mark: Marker) {
        match event {
            Event::Scalar(text, style, _, tag) => {
                let plain = tag.is_none().then_some(style == TScalarStyle::Plain);
                self.add(Node::Scalar(text, plain));
            }
            Event::SequenceStart(_, None) => self.stack.push(Node::Seq(Vec::new())),
            Event::MappingStart(_, None) => self.stack.push(Node::Map(Vec::new(), None)),
            Event::SequenceStart(_, Some(_)) | Event::MappingStart(_, Some(_)) => {
                self.stack.push(Node::Other);
            }
            Event::SequenceEnd | Event::MappingEnd => {
                if let Some(node) = self.stack.pop() {
                    self.add(node);
                }
            }
            Event::Alias(_) => self.add(Node::Other),
            _ => {}
        }
    }
}

/// Every document of a YAML text.
fn documents(text: &str) -> Result<Vec<Node>, String> {
    let mut builder = Builder::default();
    Parser::new_from_str(text)
        .load(&mut builder, true)
        .map_err(|e| e.to_string())?;
    Ok(builder.docs)
}

fn entry(node: &Node) -> Entry {
    match node {
        Node::Scalar(text, Some(false)) => Entry::Text(text.clone()),
        Node::Scalar(text, Some(true)) if !yaml11_differs(text) => Entry::Text(text.clone()),
        Node::Seq(items) => Entry::List(items.iter().map(entry).collect()),
        Node::Map(pairs, _) => {
            let mut tree = BTreeMap::new();
            for (key, value) in pairs {
                match key {
                    Node::Scalar(key, Some(false)) => {
                        tree.insert(key.clone(), entry(value));
                    }
                    Node::Scalar(key, Some(true)) if key != "<<" && !yaml11_differs(key) => {
                        tree.insert(key.clone(), entry(value));
                    }
                    Node::Scalar(key, _) => {
                        tree.insert(key.clone(), Entry::Unsure);
                    }
                    _ => {}
                }
            }
            Entry::Tree(tree)
        }
        _ => Entry::Unsure,
    }
}

/// True for a plain scalar Psych (YAML 1.1) would not read as this string: booleans, null,
/// numbers (with `_`, sexagesimal, octal, hex, binary) and timestamps. A quoted string of that
/// form counts too: this parser does not say which it was.
pub fn yaml11_differs(text: &str) -> bool {
    const WORDS: [&str; 24] = [
        "y", "Y", "yes", "Yes", "YES", "n", "N", "no", "No", "NO", "true", "True", "TRUE", "false",
        "False", "FALSE", "on", "On", "ON", "off", "Off", "OFF", "~", "=",
    ];
    if WORDS.contains(&text) || matches!(text, "" | "null" | "Null" | "NULL" | "<<") {
        return true;
    }
    let body = text.trim_start_matches(['+', '-']);
    let first = body.chars().next();
    (first.is_some_and(|c| c.is_ascii_digit() || c == '.')
        && body
            .chars()
            .all(|c| c.is_ascii_hexdigit() || "_:.-+ xXoOtTzZ".contains(c)))
        || matches!(body, ".inf" | ".Inf" | ".INF" | ".nan" | ".NaN" | ".NAN")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(t: Result<Translation, String>) -> String {
        match t {
            Ok(Translation::Text(text)) => text,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn looks_up_with_english_fallback_and_later_files_winning() {
        let i18n = I18n::from_yaml(
            "ar:\n  a:\n    b: \"عربي\"\n  only: x\nen:\n  a:\n    b: English\n    c: 'Only %{who}'\n---\nar:\n  only: later\n",
        );
        assert_eq!(text(i18n.translate("ar", "a.b", &[])), "عربي");
        assert_eq!(text(i18n.translate("ar", "only", &[])), "later");
        assert_eq!(
            text(i18n.translate("ar", "a.c", &[("who", "<b>".into())])),
            "Only <b>"
        );
        assert!(i18n.translate("ar", "a.c", &[("x", "1".into())]).is_err());
        assert!(i18n.translate("ar", "a.missing", &[]).is_err());
        assert!(i18n.translate("ar", "a", &[]).is_err(), "a map");
    }

    #[test]
    fn counts_pick_one_or_other() {
        let i18n = I18n::from_yaml(
            "en:\n  items:\n    one: one %{count}\n    other: '%{count} many'\n  s: 'Trusted by %{count}+'\n",
        );
        assert_eq!(
            text(i18n.translate("en", "items", &[("count", "1".into())])),
            "one 1"
        );
        assert_eq!(
            text(i18n.translate("en", "items", &[("count", "1,234".into())])),
            "1,234 many"
        );
        assert_eq!(
            text(i18n.translate("en", "s", &[("count", "0".into())])),
            "Trusted by 0+"
        );
    }

    #[test]
    fn what_yaml_1_1_reads_otherwise_is_unsure() {
        let i18n = I18n::from_yaml(
            "en:\n  a: yes\n  b: 010\n  c: 2026-01-01\n  d: 1_000\n  e: 'ok'\n  f: 12\n  off: x\n  g: [x, z]\n",
        );
        for key in ["a", "b", "c", "d", "f", "off"] {
            assert!(i18n.translate("en", key, &[]).is_err(), "{key}");
        }
        assert_eq!(text(i18n.translate("en", "e", &[])), "ok");
        assert_eq!(
            i18n.translate("en", "g", &[]),
            Ok(Translation::List(vec!["x".into(), "z".into()]))
        );
        // Quoted, Psych reads them as strings too.
        let quoted = I18n::from_yaml(
            "en:\n  s:\n    \"on\": \"On\"\n    'off': '010'\n    n: !ruby/sym x\n    m: &a x\n    k: *a\n",
        );
        assert_eq!(text(quoted.translate("en", "s.on", &[])), "On");
        assert_eq!(text(quoted.translate("en", "s.off", &[])), "010");
        assert_eq!(text(quoted.translate("en", "s.m", &[])), "x");
        for key in ["s.n", "s.k"] {
            assert!(quoted.translate("en", key, &[]).is_err(), "{key}");
        }
        assert!(!yaml11_differs("Software Engineer"));
        assert!(!yaml11_differs("3D Artist"));
        assert!(yaml11_differs("1:20"));
    }

    #[test]
    fn reads_the_apps_locale_files() {
        let i18n = I18n::load(Path::new(crate::original::ROOT)).expect("config/locales");
        assert_eq!(text(i18n.translate("ar", "nav.features", &[])), "المميزات");
        assert_eq!(
            text(i18n.translate("en", "seera_apply.apply.states.on", &[])),
            "On"
        );
        assert_eq!(
            text(i18n.translate("ar", "seera_apply.apply.states.off", &[])),
            "متوقف"
        );
        assert!(matches!(
            i18n.translate("en", "home_landing.hero_samples", &[]),
            Ok(Translation::List(_))
        ));
    }
}
