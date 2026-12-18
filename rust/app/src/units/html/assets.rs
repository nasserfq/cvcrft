//! The script tags the app layout and the résumé builder print, built at start from the same files
//! Rails reads: `javascript_importmap_tags` (importmap-rails 2.2.3, from config/importmap.rb and
//! Propshaft's manifest), `vite_javascript_tag` (vite_rails 3.0.20 and vite_ruby 3.9.2, from
//! Vite's manifest) and the layout's Sentry meta tags. Anything these files hold that Rust does not
//! read exactly as the gems do (another `pin` option, a Vite entry with CSS, a `VITE_RUBY_*`
//! setting other than the output folder) is an error, and the unit that needs them stays off.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value as Json};

use super::views::{asset_path, html_escape};

/// `javascript_importmap_tags` with its default entry point (`application`): the inline import
/// map (`JSON.pretty_generate`), a `modulepreload` link for every pin (all preload), and the
/// entry point's import, joined by newlines. No integrity (`enable_integrity!` is not called)
/// and no nonce (no nonce generator).
pub fn importmap_tags(root: &Path, manifest: &HashMap<String, String>) -> Result<String, String> {
    let path = root.join("config/importmap.rb");
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let pins = importmap_pins(root, &text).map_err(|why| format!("{}: {why}", path.display()))?;
    let resolved = pins
        .iter()
        .map(|(name, file)| Ok((name.clone(), asset_path(manifest, file)?)))
        .collect::<Result<Vec<_>, String>>()?;
    for (name, href) in &resolved {
        if !plain_path(name) || !plain_path(href) {
            return Err(format!(
                "config/importmap.rb: {name} -> {href} needs escaping"
            ));
        }
    }
    let json = if resolved.is_empty() {
        "{\n  \"imports\": {}\n}".to_string()
    } else {
        let entries: Vec<String> = resolved
            .iter()
            .map(|(name, href)| format!("    \"{name}\": \"{href}\""))
            .collect();
        format!("{{\n  \"imports\": {{\n{}\n  }}\n}}", entries.join(",\n"))
    };
    // `preloaded_module_packages(...).to_h`: one link per resolved path, in first-seen order.
    let mut preloads: Vec<&str> = Vec::new();
    for (_, href) in &resolved {
        if !preloads.contains(&href.as_str()) {
            preloads.push(href);
        }
    }
    let preloads: Vec<String> = preloads
        .iter()
        .map(|href| format!("<link rel=\"modulepreload\" href=\"{href}\">"))
        .collect();
    Ok([
        format!("<script type=\"importmap\" data-turbo-track=\"reload\">{json}</script>"),
        preloads.join("\n"),
        "<script type=\"module\">import \"application\"</script>".to_string(),
    ]
    .join("\n"))
}

/// The pins of an importmap.rb, as `Importmap::Map#expanded_packages_and_directories` lists
/// them: each `pin`, then each `pin_all_from` directory's `**/*.js{,m}` files, sorted, a name pinned
/// again keeping its first place. Only `pin "name"`, `pin "name", to: "file"` and
/// `pin_all_from "dir"` with an optional `under: "name"` are read; any other line is an error.
fn importmap_pins(root: &Path, text: &str) -> Result<Vec<(String, String)>, String> {
    let mut pins: Vec<(String, String)> = Vec::new();
    let mut dirs: Vec<(String, Option<String>)> = Vec::new();
    let put = |pins: &mut Vec<(String, String)>, name: String, file: String| match pins
        .iter_mut()
        .find(|(n, _)| *n == name)
    {
        Some(pin) => pin.1 = file,
        None => pins.push((name, file)),
    };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (call, rest) = line
            .split_once(char::is_whitespace)
            .ok_or_else(|| format!("cannot read {line:?}"))?;
        let (first, options) = call_args(rest).ok_or_else(|| format!("cannot read {line:?}"))?;
        match (call, options.as_slice()) {
            ("pin", []) => put(&mut pins, first.clone(), format!("{first}.js")),
            ("pin", [(key, to)]) if key == "to" => put(&mut pins, first, to.clone()),
            ("pin_all_from", []) => {
                dirs.retain(|(dir, _)| *dir != first);
                dirs.push((first, None));
            }
            ("pin_all_from", [(key, under)]) if key == "under" => {
                dirs.retain(|(dir, _)| *dir != first);
                dirs.push((first, Some(under.clone())));
            }
            _ => return Err(format!("cannot read {line:?}")),
        }
    }
    for (dir, under) in dirs {
        let absolute = if Path::new(&dir).is_absolute() {
            PathBuf::from(&dir)
        } else {
            root.join(&dir)
        };
        if !absolute.exists() {
            continue;
        }
        let mut files = Vec::new();
        javascript_files(&absolute, &mut files)?;
        files.sort();
        for file in files {
            let relative = file
                .strip_prefix(&absolute)
                .ok()
                .and_then(Path::to_str)
                .ok_or_else(|| format!("{}: not a UTF-8 path", file.display()))?
                .to_string();
            let stem = match relative.rsplit_once('.') {
                Some((stem, _)) => stem,
                None => &relative,
            };
            let stem = stem
                .strip_suffix("/index")
                .or_else(|| (stem == "index").then_some(""))
                .unwrap_or(stem);
            let name = [under.as_deref(), (!stem.is_empty()).then_some(stem)]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join("/");
            let path = [under.as_deref().filter(|u| !u.is_empty()), Some(&relative)]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join("/");
            put(&mut pins, name, path);
        }
    }
    Ok(pins)
}

/// `Dir[dir.join("**/*.js{,m}")]`: files under `dir` named `*.js` or `*.jsm`, hidden files and
/// folders left out, as full paths (sorted by the caller, as Ruby sorts the strings).
fn javascript_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("{}: {e}", dir.display()))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            return Err(format!("{}: a file name that is not UTF-8", dir.display()));
        };
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let kind = entry
            .file_type()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if kind.is_dir() {
            javascript_files(&path, out)?;
        } else if kind.is_file() && (name.ends_with(".js") || name.ends_with(".jsm")) {
            out.push(path);
        } else if kind.is_symlink() {
            return Err(format!("{}: a link", path.display()));
        }
    }
    Ok(())
}

/// `"first"` then `, key: "value"` pairs, all double- or single-quoted without escapes.
fn call_args(text: &str) -> Option<(String, Vec<(String, String)>)> {
    fn quoted(text: &str) -> Option<(String, &str)> {
        let text = text.trim_start();
        let quote = text.chars().next().filter(|c| *c == '"' || *c == '\'')?;
        let rest = &text[1..];
        let end = rest.find(quote)?;
        let value = &rest[..end];
        if value.contains(['\\', '#']) {
            return None;
        }
        Some((value.to_string(), &rest[end + 1..]))
    }
    let (first, mut rest) = quoted(text)?;
    let mut options = Vec::new();
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            return Some((first, options));
        }
        let after_comma = rest.strip_prefix(',')?.trim_start();
        let (key, after_key) = after_comma.split_once(':')?;
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') {
            return None;
        }
        let (value, after) = quoted(after_key)?;
        options.push((key.to_string(), value));
        rest = after;
    }
}

/// A name or path printed as is in JSON, HTML and a `Link` header.
fn plain_path(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"@/._~-".contains(&b))
}

/// What `vite_javascript_tag` prints for one entry, and the `Link` header entry
/// `javascript_include_tag` sends for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViteTag {
    pub html: String,
    pub link: String,
}

/// Vite's build in production, as ViteRuby finds it: the manifests under
/// `<publicDir>/<publicOutputDir>/.vite/` merged, every path under `/<publicOutputDir>/`.
pub struct Vite {
    manifest: Map<String, Json>,
    output_dir: String,
}

/// The config/vite.json keys that change nothing this reads in production.
const VITE_KEYS: [&str; 9] = [
    "sourceCodeDir",
    "watchAdditionalPaths",
    "publicOutputDir",
    "autoBuild",
    "port",
    "host",
    "https",
    "entrypointsDir",
    "additionalEntrypoints",
];

impl Vite {
    /// From config/vite.json and the environment (`vars`, every variable): the mode is Rails'
    /// (`RAILS_ENV`, `RACK_ENV`), which must be production with no `autoBuild`; the output folder
    /// `VITE_RUBY_PUBLIC_OUTPUT_DIR`, else the mode's or `all`'s `publicOutputDir`, else `vite`.
    pub fn load(root: &Path, vars: &[(String, String)]) -> Result<Self, String> {
        let var = |name: &str| vars.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone());
        let mode = var("RAILS_ENV")
            .or_else(|| var("RACK_ENV"))
            .unwrap_or_else(|| "development".into());
        if mode != "production" {
            return Err(format!("Vite runs in {mode} mode, not production"));
        }
        if let Some((name, _)) = vars
            .iter()
            .find(|(n, _)| n.starts_with("VITE_RUBY_") && n != "VITE_RUBY_PUBLIC_OUTPUT_DIR")
        {
            return Err(format!("{name} is set"));
        }
        let path = root.join("config/vite.json");
        let config: Json = match std::fs::read_to_string(&path) {
            Ok(text) => {
                serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Json::Object(Map::new()),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        let mut settings = Map::new();
        for section in ["all", mode.as_str()] {
            if let Some(Json::Object(values)) = config.get(section) {
                for (key, value) in values {
                    if !VITE_KEYS.contains(&key.as_str()) {
                        return Err(format!(
                            "config/vite.json: {section}.{key} is not read here"
                        ));
                    }
                    settings.insert(key.clone(), value.clone());
                }
            }
        }
        if settings
            .get("autoBuild")
            .is_some_and(|v| v != &Json::Bool(false))
        {
            return Err("config/vite.json: autoBuild in production".into());
        }
        let output_dir = match var("VITE_RUBY_PUBLIC_OUTPUT_DIR") {
            Some(dir) => dir,
            None => match settings.get("publicOutputDir") {
                Some(Json::String(dir)) => dir.clone(),
                None => "vite".into(),
                Some(other) => return Err(format!("publicOutputDir {other}")),
            },
        };
        let output_dir = output_dir.trim_matches('/').to_string();
        if !plain_path(&output_dir) || output_dir.contains("..") {
            return Err(format!("publicOutputDir {output_dir:?}"));
        }
        let mut manifest = Map::new();
        let mut found = false;
        for file in [".vite/manifest.json", ".vite/manifest-assets.json"] {
            let path = root.join("public").join(&output_dir).join(file);
            let text = match std::fs::read_to_string(&path) {
                Ok(text) => text,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(format!("{}: {e}", path.display())),
            };
            match serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))? {
                Json::Object(entries) => manifest.extend(entries),
                _ => return Err(format!("{}: not a map", path.display())),
            }
            found = true;
        }
        if !found {
            return Err(format!("public/{output_dir}/.vite: no manifest"));
        }
        Ok(Self {
            manifest,
            output_dir,
        })
    }

    /// `File.join("/", public_output_dir, path)`.
    fn asset(&self, file: &Json) -> Result<String, String> {
        let file = file.as_str().ok_or("a manifest path that is not text")?;
        let path = format!("/{}/{}", self.output_dir, file.trim_start_matches('/'));
        if plain_path(&path) {
            Ok(path)
        } else {
            Err(format!("{path}: needs escaping"))
        }
    }

    fn entry(&self, name: &str) -> Result<&Map<String, Json>, String> {
        self.manifest
            .get(name)
            .and_then(Json::as_object)
            .ok_or_else(|| format!("Vite's manifest has no {name}"))
    }

    /// `vite_javascript_tag(name)` for an entry named with its folder (`entrypoints/x.jsx`):
    /// the module script, then a `modulepreload` link for each import it lists (one level, as
    /// `resolve_entries` reads them). An entry or import with CSS is an error.
    pub fn javascript_tag(&self, name: &str) -> Result<ViteTag, String> {
        let entry = self.entry(name)?;
        let src = self.asset(entry.get("file").ok_or("an entry without a file")?)?;
        let mut imports: Vec<String> = Vec::new();
        let mut with_css = entry.contains_key("css");
        for import in entry
            .get("imports")
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
        {
            let import = self.entry(import.as_str().ok_or("an import that is not text")?)?;
            with_css |= import.contains_key("css");
            let href = self.asset(import.get("file").ok_or("an import without a file")?)?;
            if !imports.contains(&href) {
                imports.push(href);
            }
        }
        if with_css {
            return Err(format!("{name}: CSS (stylesheet tags) is not ported"));
        }
        let mut html = format!(
            "<script src=\"{}\" crossorigin=\"anonymous\" type=\"module\"></script>",
            html_escape(&src)
        );
        let preloads: Vec<String> = imports
            .iter()
            .map(|href| {
                format!(
                    "<link rel=\"modulepreload\" href=\"{}\" as=\"script\" crossorigin=\"anonymous\">",
                    html_escape(href)
                )
            })
            .collect();
        html.push_str(&preloads.join("\n"));
        Ok(ViteTag {
            html,
            link: format!("<{src}>; rel=modulepreload; as=script; crossorigin=anonymous; nopush"),
        })
    }
}

/// The layout's Sentry block, printed when `SENTRY_DSN` is present (production only, as the
/// front door runs): the DSN, the release `config/initializers/sentry.rb` sets
/// (`SENTRY_RELEASE`, else `KAMAL_VERSION`, when present) and the monitoring entry.
#[derive(Clone, Debug)]
pub struct Sentry {
    pub dsn: String,
    pub release: Option<String>,
    pub monitoring: ViteTag,
}

impl Sentry {
    /// `None` when `SENTRY_DSN` is blank or unset.
    pub fn load(vite: &Vite, var: impl Fn(&str) -> Option<String>) -> Result<Option<Self>, String> {
        let present =
            |name: &str| var(name).filter(|value| !value.chars().all(char::is_whitespace));
        let Some(dsn) = present("SENTRY_DSN") else {
            return Ok(None);
        };
        Ok(Some(Self {
            dsn,
            release: present("SENTRY_RELEASE").or_else(|| present("KAMAL_VERSION")),
            monitoring: vite.javascript_tag("entrypoints/monitoring.js")?,
        }))
    }

    /// `load` for the pages with no other use for Vite (home, login, privacy, terms, SEO): Vite's
    /// manifest is read only when `SENTRY_DSN` is set.
    pub fn from_env(root: &Path, vars: &[(String, String)]) -> Result<Option<Self>, String> {
        let var = |name: &str| vars.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone());
        if var("SENTRY_DSN").is_none_or(|dsn| dsn.chars().all(char::is_whitespace)) {
            return Ok(None);
        }
        Self::load(&Vite::load(root, vars)?, var)
    }

    /// A DSN, a release and a monitoring entry with one import, for the page units' tests.
    #[cfg(test)]
    pub fn for_tests() -> Self {
        Self {
            dsn: "https://key@o1.ingest.example/2".into(),
            release: Some("v1&2".into()),
            monitoring: ViteTag {
                html: "<script src=\"/vite/assets/monitoring-N.js\" crossorigin=\"anonymous\" type=\"module\"></script><link rel=\"modulepreload\" href=\"/vite/assets/p.js\" as=\"script\" crossorigin=\"anonymous\">".into(),
                link: "</vite/assets/monitoring-N.js>; rel=modulepreload; as=script; crossorigin=anonymous; nopush".into(),
            },
        }
    }

    /// The block layouts/_sentry prints for `route` with `for_tests`' settings.
    #[cfg(test)]
    pub fn block_for_tests(route: &str) -> String {
        format!(
            "    <meta name=\"sentry-dsn\" content=\"https://key@o1.ingest.example/2\">\n    <meta name=\"sentry-route\" content=\"{route}\">\n      <meta name=\"sentry-release\" content=\"v1&amp;2\">\n    {}\n",
            Self::for_tests().monitoring.html
        )
    }

    /// What layouts/_sentry.html reads as `sentry`, for `route` (`ControllerClass#action`).
    pub fn context(&self, route: &str) -> minijinja::Value {
        minijinja::context! {
            dsn => &self.dsn,
            route => route,
            release => &self.release,
            monitoring_tag => minijinja::Value::from_safe_string(self.monitoring.html.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> HashMap<String, String> {
        [
            ("application.js", "application-10fa730f.js"),
            ("stimulus.min.js", "stimulus.min-4b1e420e.js"),
            ("stimulus-loading.js", "stimulus-loading-1fc53fe7.js"),
            (
                "controllers/application.js",
                "controllers/application-3affb389.js",
            ),
            (
                "controllers/confirm_delete_controller.js",
                "controllers/confirm_delete_controller-5129eab4.js",
            ),
            (
                "controllers/hello_controller.js",
                "controllers/hello_controller-708796bd.js",
            ),
            ("controllers/index.js", "controllers/index-ee64e1f1.js"),
            (
                "controllers/submit_once_controller.js",
                "controllers/submit_once_controller-46930d31.js",
            ),
        ]
        .into_iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
    }

    /// The app's config/importmap.rb, as Rails printed it for the recording.
    #[test]
    fn importmap_as_rails_prints_it() {
        let root = Path::new(crate::original::ROOT);
        let tags = importmap_tags(root, &manifest()).expect("importmap");
        assert_eq!(
            tags,
            r#"<script type="importmap" data-turbo-track="reload">{
  "imports": {
    "application": "/assets/application-10fa730f.js",
    "@hotwired/stimulus": "/assets/stimulus.min-4b1e420e.js",
    "@hotwired/stimulus-loading": "/assets/stimulus-loading-1fc53fe7.js",
    "controllers/application": "/assets/controllers/application-3affb389.js",
    "controllers/confirm_delete_controller": "/assets/controllers/confirm_delete_controller-5129eab4.js",
    "controllers/hello_controller": "/assets/controllers/hello_controller-708796bd.js",
    "controllers": "/assets/controllers/index-ee64e1f1.js",
    "controllers/submit_once_controller": "/assets/controllers/submit_once_controller-46930d31.js"
  }
}</script>
<link rel="modulepreload" href="/assets/application-10fa730f.js">
<link rel="modulepreload" href="/assets/stimulus.min-4b1e420e.js">
<link rel="modulepreload" href="/assets/stimulus-loading-1fc53fe7.js">
<link rel="modulepreload" href="/assets/controllers/application-3affb389.js">
<link rel="modulepreload" href="/assets/controllers/confirm_delete_controller-5129eab4.js">
<link rel="modulepreload" href="/assets/controllers/hello_controller-708796bd.js">
<link rel="modulepreload" href="/assets/controllers/index-ee64e1f1.js">
<link rel="modulepreload" href="/assets/controllers/submit_once_controller-46930d31.js">
<script type="module">import "application"</script>"#
        );
    }

    #[test]
    fn reads_only_the_pin_forms_it_knows() {
        let root = Path::new("/nonexistent");
        assert_eq!(
            importmap_pins(
                root,
                "# x\npin \"a\"\npin 'b', to: 'c.js'\npin \"a\", to: \"z.js\"\n"
            )
            .expect("pins"),
            [("a".into(), "z.js".into()), ("b".into(), "c.js".into())]
        );
        for refused in [
            "pin \"a\", preload: false",
            "pin \"a\", to: \"https://cdn/x.js\", integrity: \"sha\"",
            "pin \"a\" # comment",
            "pin \"#{x}\"",
            "pin_all_from \"d\", to: \"x\"",
            "unpin \"a\"",
            "pin a",
        ] {
            assert!(importmap_pins(root, refused).is_err(), "{refused}");
        }
    }

    fn vite(manifest: Json) -> Vite {
        Vite {
            manifest: manifest.as_object().expect("a map").clone(),
            output_dir: "vite".into(),
        }
    }

    #[test]
    fn vite_tags_as_vite_rails_prints_them() {
        let vite = vite(serde_json::json!({
            "entrypoints/a.jsx": {"file": "assets/a--B1.js", "imports": ["_x.js", "_y.js", "_x.js"]},
            "_x.js": {"file": "assets/x-1.js", "imports": ["_z.js"]},
            "_y.js": {"file": "assets/y-2.js"},
            "_z.js": {"file": "assets/z-3.js"},
            "entrypoints/css.jsx": {"file": "assets/c.js", "imports": ["_s.js"]},
            "_s.js": {"file": "assets/s.js", "css": ["assets/s.css"]},
        }));
        assert_eq!(
            vite.javascript_tag("entrypoints/a.jsx").expect("a tag"),
            ViteTag {
                html: "<script src=\"/vite/assets/a--B1.js\" crossorigin=\"anonymous\" type=\"module\"></script>\
                       <link rel=\"modulepreload\" href=\"/vite/assets/x-1.js\" as=\"script\" crossorigin=\"anonymous\">\n\
                       <link rel=\"modulepreload\" href=\"/vite/assets/y-2.js\" as=\"script\" crossorigin=\"anonymous\">"
                    .into(),
                link: "</vite/assets/a--B1.js>; rel=modulepreload; as=script; crossorigin=anonymous; nopush"
                    .into(),
            }
        );
        assert!(vite.javascript_tag("entrypoints/css.jsx").is_err());
        assert!(vite.javascript_tag("entrypoints/none.jsx").is_err());
    }

    #[test]
    fn vite_settings_it_does_not_read_turn_it_off() {
        let root = Path::new(crate::original::ROOT);
        let vars = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect()
        };
        assert!(Vite::load(root, &vars(&[("RAILS_ENV", "test")])).is_err());
        assert!(
            Vite::load(
                root,
                &vars(&[("RAILS_ENV", "production"), ("VITE_RUBY_ASSET_HOST", "x")])
            )
            .is_err()
        );
    }

    #[test]
    fn sentry_only_with_a_dsn() {
        let vite = vite(serde_json::json!({
            "entrypoints/monitoring.js": {"file": "assets/monitoring-N.js", "imports": ["_p.js"]},
            "_p.js": {"file": "assets/p.js"},
        }));
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == name)
                    .map(|(_, v)| v.to_string())
            }
        };
        assert!(
            Sentry::load(&vite, env(&[("SENTRY_DSN", " ")]))
                .expect("ok")
                .is_none()
        );
        let sentry = Sentry::load(
            &vite,
            env(&[
                ("SENTRY_DSN", "https://k@o.ingest/1"),
                ("SENTRY_RELEASE", ""),
                ("KAMAL_VERSION", "abc"),
            ]),
        )
        .expect("ok")
        .expect("on");
        assert_eq!(sentry.release.as_deref(), Some("abc"));
        assert!(
            sentry
                .monitoring
                .html
                .contains("/vite/assets/monitoring-N.js")
        );
    }
}
