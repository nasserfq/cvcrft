//! The page templates and the Rails view helpers they call.
//!
//! The templates are this app's ERB views (app/views) turned into minijinja, kept under
//! `src/templates/` with the same paths (`shared/_ambient.html` is `shared/_ambient.html.erb`) and
//! built into the binary. They are parsed once at start, so a broken one keeps its unit off.
//! Erubi's trimming is kept with `trim_blocks` and `lstrip_blocks` (a `<% %>` line alone leaves
//! nothing) and `{%+`/`+%}` where Erubi keeps the whitespace; files keep their last newline as
//! a partial does.
//!
//! Output is escaped as ERB does (`ERB::Util.html_escape`: `& < > " '`), and printed as Ruby's
//! `to_s` would print it. Helpers return safe strings where Rails' return `html_safe` ones:
//! `t` for `_html` keys (its values escaped), `seera_icon`, `stylesheet_link_tag`, `link_to`,
//! `csrf_meta_tags`, `csp_meta_tag`. A missing translation, an unknown variable or anything else
//! Rails would print differently is an error, and the unit leaves the request to Rails.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use minijinja::value::{Kwargs, ValueKind};
use minijinja::{Environment, Error, ErrorKind, State, UndefinedBehavior, Value};
use serde_json::Value as Json;

use super::i18n::{I18n, Translation};

/// Every template, by its path under `src/templates/`.
const TEMPLATES: &[(&str, &str)] = &[
    (
        "auth/_consent.html",
        include_str!("../../templates/auth/_consent.html"),
    ),
    (
        "auth/login.html",
        include_str!("../../templates/auth/login.html"),
    ),
    (
        "coach/chats/index.html",
        include_str!("../../templates/coach/chats/index.html"),
    ),
    (
        "coach/chats/show.html",
        include_str!("../../templates/coach/chats/show.html"),
    ),
    (
        "job_applications/dashboard/_preferences.html",
        include_str!("../../templates/job_applications/dashboard/_preferences.html"),
    ),
    (
        "job_applications/dashboard/show.html",
        include_str!("../../templates/job_applications/dashboard/show.html"),
    ),
    (
        "job_applications/dashboard/_tracker.html",
        include_str!("../../templates/job_applications/dashboard/_tracker.html"),
    ),
    (
        "job_applications/dashboard/_application_card.html",
        include_str!("../../templates/job_applications/dashboard/_application_card.html"),
    ),
    (
        "job_applications/dashboard/_question_field.html",
        include_str!("../../templates/job_applications/dashboard/_question_field.html"),
    ),
    (
        "job_applications/dashboard/_match_row.html",
        include_str!("../../templates/job_applications/dashboard/_match_row.html"),
    ),
    (
        "job_applications/profiles/edit.html",
        include_str!("../../templates/job_applications/profiles/edit.html"),
    ),
    (
        "credits/index.html",
        include_str!("../../templates/credits/index.html"),
    ),
    (
        "home/index.html",
        include_str!("../../templates/home/index.html"),
    ),
    (
        "layouts/_footer.html",
        include_str!("../../templates/layouts/_footer.html"),
    ),
    (
        "layouts/_header.html",
        include_str!("../../templates/layouts/_header.html"),
    ),
    (
        "layouts/application.html",
        include_str!("../../templates/layouts/application.html"),
    ),
    (
        "linkedin_imports/new.html",
        include_str!("../../templates/linkedin_imports/new.html"),
    ),
    (
        "linkedin_imports/show.html",
        include_str!("../../templates/linkedin_imports/show.html"),
    ),
    (
        "linkedin_imports/status.html",
        include_str!("../../templates/linkedin_imports/status.html"),
    ),
    (
        "pages/privacy.html",
        include_str!("../../templates/pages/privacy.html"),
    ),
    (
        "pages/privacy/_body_ar.html",
        include_str!("../../templates/pages/privacy/_body_ar.html"),
    ),
    (
        "pages/privacy/_body_en.html",
        include_str!("../../templates/pages/privacy/_body_en.html"),
    ),
    (
        "pages/terms.html",
        include_str!("../../templates/pages/terms.html"),
    ),
    (
        "pages/terms/_body_ar.html",
        include_str!("../../templates/pages/terms/_body_ar.html"),
    ),
    (
        "pages/terms/_body_en.html",
        include_str!("../../templates/pages/terms/_body_en.html"),
    ),
    (
        "profiles/show.html",
        include_str!("../../templates/profiles/show.html"),
    ),
    (
        "shared/_confirm_dialog.html",
        include_str!("../../templates/shared/_confirm_dialog.html"),
    ),
    (
        "resumes/new.html",
        include_str!("../../templates/resumes/new.html"),
    ),
    (
        "resumes/show.html",
        include_str!("../../templates/resumes/show.html"),
    ),
    (
        "seo/cities_index.html",
        include_str!("../../templates/seo/cities_index.html"),
    ),
    (
        "seo/city_jobs.html",
        include_str!("../../templates/seo/city_jobs.html"),
    ),
    (
        "seo/cv_template.html",
        include_str!("../../templates/seo/cv_template.html"),
    ),
    (
        "seo/cv_template_location.html",
        include_str!("../../templates/seo/cv_template_location.html"),
    ),
    (
        "seo/cv_templates_index.html",
        include_str!("../../templates/seo/cv_templates_index.html"),
    ),
    (
        "shared/_ai_progress.html",
        include_str!("../../templates/shared/_ai_progress.html"),
    ),
    (
        "shared/_ambient.html",
        include_str!("../../templates/shared/_ambient.html"),
    ),
    (
        "shared/_consent_banner.html",
        include_str!("../../templates/shared/_consent_banner.html"),
    ),
    (
        "shared/_cookie_settings.html",
        include_str!("../../templates/shared/_cookie_settings.html"),
    ),
    (
        "shared/_logo_mark.html",
        include_str!("../../templates/shared/_logo_mark.html"),
    ),
    (
        "shared/_flash_alert.html",
        include_str!("../../templates/shared/_flash_alert.html"),
    ),
    (
        "shared/_posthog.html",
        include_str!("../../templates/shared/_posthog.html"),
    ),
    (
        "shared/_seo_links.html",
        include_str!("../../templates/shared/_seo_links.html"),
    ),
    (
        "shared/_site_footer.html",
        include_str!("../../templates/shared/_site_footer.html"),
    ),
    (
        "shared/_site_header.html",
        include_str!("../../templates/shared/_site_header.html"),
    ),
    (
        "shared/_site_scripts.html",
        include_str!("../../templates/shared/_site_scripts.html"),
    ),
    (
        "shared/_theme_boot.html",
        include_str!("../../templates/shared/_theme_boot.html"),
    ),
    (
        "test_logins/show.html",
        include_str!("../../templates/test_logins/show.html"),
    ),
];

/// `ApplicationHelper::SITE_URL`.
pub const SITE_URL: &str = "https://cvcrft.com";

/// `IconHelper::BASE_CLASS`.
const ICON_BASE_CLASS: &str = "inline-block align-middle";

/// The route helpers the pages print, as `bin/rails routes` has them. A visitor who is not
/// signed in is sent to the login page first (`build_cv_path`).
const PATHS: [(&str, &str); 15] = [
    ("root_path", "/"),
    ("coach_root_path", "/coach"),
    ("coach_chats_path", "/coach/chats"),
    ("my_jobs_root_path", "/my-jobs"),
    ("my_jobs_setup_path", "/my-jobs/setup"),
    ("my_jobs_preferences_path", "/my-jobs/preferences"),
    ("privacy_path", "/privacy"),
    ("terms_path", "/terms"),
    ("cv_templates_path", "/cv-templates"),
    ("cities_path", "/jobs"),
    ("login_path", "/login"),
    ("new_resume_path", "/resumes/new"),
    ("build_cv_path", "/login?return_to=%2Fresumes%2Fnew"),
    ("profile_path", "/profile"),
    ("resumes_path", "/resumes"),
];

/// What the templates need from the Rails app, read once at start.
pub struct Views {
    env: Environment<'static>,
    i18n: Arc<I18n>,
    /// `stylesheet_link_tag "application"`'s `Link` header.
    pub preload_link: String,
}

impl Views {
    /// Locale files, icons and the Propshaft manifest under the Rails root, and every template.
    pub fn load(root: &Path, env_var: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let stylesheet = asset_path(&load_manifest(root)?, "application.css")?;
        Self::with_stylesheet(root, env_var, stylesheet)
    }

    /// As `load`, with the stylesheet's path given instead of read from the manifest.
    pub fn with_stylesheet(
        root: &Path,
        env_var: impl Fn(&str) -> Option<String>,
        stylesheet: String,
    ) -> Result<Self, String> {
        let i18n = Arc::new(I18n::load(root)?);
        let icons = Arc::new(load_icons(root)?);
        let posthog_key = env_var("VITE_PUBLIC_POSTHOG_KEY")
            .unwrap_or_else(|| "phc_hbgIlm0QjZDuhGEO7YYg2tuAQcMnLDsafnm8A0Dw5S6".into());
        let posthog_host = env_var("VITE_PUBLIC_POSTHOG_HOST")
            .unwrap_or_else(|| "https://us.i.posthog.com".into());

        let mut env = Environment::new();
        env.set_trim_blocks(true);
        env.set_lstrip_blocks(true);
        env.set_keep_trailing_newline(true);
        env.set_undefined_behavior(UndefinedBehavior::SemiStrict);
        env.set_formatter(|out, _state, value| {
            let text = to_s(value)?;
            if value.is_safe() {
                out.write_str(&text)
            } else {
                out.write_str(&html_escape(&text))
            }
            .map_err(|_| Error::new(ErrorKind::WriteFailure, "writing the page"))
        });
        for (name, source) in TEMPLATES.iter().chain(crate::units::ai_pages::TEMPLATES) {
            env.add_template(name, source)
                .map_err(|e| format!("template {name}: {e}"))?;
        }
        for (name, path) in PATHS {
            env.add_global(name, path);
        }
        env.add_global("posthog_key", posthog_key);
        env.add_global("posthog_host", posthog_host);

        let t = i18n.clone();
        env.add_function("t", move |state: &State, key: String, kwargs: Kwargs| {
            translate(&t, state, &key, &kwargs)
        });
        env.add_function(
            "seera_icon",
            move |name: String, kwargs: Kwargs| -> Result<Value, Error> {
                let width: Value = kwargs
                    .get::<Option<Value>>("width")?
                    .unwrap_or(Value::from(24));
                let class: Option<String> = kwargs.get("class")?;
                let style: Option<String> = kwargs.get("style")?;
                kwargs.assert_all_used()?;
                Ok(Value::from_safe_string(seera_icon(
                    &icons,
                    &name,
                    &to_s(&width)?,
                    class.as_deref(),
                    style.as_deref(),
                )))
            },
        );
        let link = stylesheet.clone();
        env.add_function(
            "stylesheet_link_tag",
            move |name: String, attrs: Option<Value>| -> Result<Value, Error> {
                if name != "application" {
                    return Err(fail(format!("no stylesheet {name} in the manifest")));
                }
                let mut tag = format!("<link rel=\"stylesheet\" href=\"{}\"", html_escape(&link));
                push_attributes(&mut tag, attrs.as_ref())?;
                tag.push_str(" />");
                Ok(Value::from_safe_string(tag))
            },
        );
        env.add_function(
            "link_to",
            |text: Value, href: String, attrs: Option<Value>| -> Result<Value, Error> {
                let mut tag = String::from("<a");
                push_attributes(&mut tag, attrs.as_ref())?;
                let text = if text.is_safe() {
                    to_s(&text)?
                } else {
                    html_escape(&to_s(&text)?)
                };
                tag.push_str(&format!(" href=\"{}\">{text}</a>", html_escape(&href)));
                Ok(Value::from_safe_string(tag))
            },
        );
        env.add_function("csrf_meta_tags", |state: &State| -> Result<Value, Error> {
            let token = lookup_str(state, "csrf_token")?;
            Ok(Value::from_safe_string(format!(
                "<meta name=\"csrf-param\" content=\"authenticity_token\" />\n\
                 <meta name=\"csrf-token\" content=\"{}\" />",
                html_escape(&token)
            )))
        });
        // No nonce generator: Rails leaves `content` off.
        env.add_function("csp_meta_tag", || {
            Value::from_safe_string("<meta name=\"csp-nonce\" />".into())
        });
        // shared/_site_header's `current`: "page" when the request is at `path` or under it.
        env.add_function(
            "current_page",
            |state: &State, path: String| -> Result<Value, Error> {
                let request_path = lookup_str(state, "request_path")?;
                let under = request_path
                    .strip_prefix(&path)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
                Ok(if under {
                    Value::from("page")
                } else {
                    Value::from(())
                })
            },
        );
        env.add_function(
            "seo_url",
            |state: &State, kwargs: Kwargs| -> Result<String, Error> {
                let path = match kwargs.get::<Option<String>>("path")? {
                    Some(path) => path,
                    None => lookup_str(state, "request_path")?,
                };
                let locale = match kwargs.get::<Option<String>>("locale")? {
                    Some(locale) => locale,
                    None => lookup_str(state, "locale")?,
                };
                kwargs.assert_all_used()?;
                Ok(seo_url(&path, &locale))
            },
        );
        env.add_filter("truncate", |text: String, length: usize| {
            ruby_truncate(&text, length)
        });
        env.add_filter("strip", |text: String| ruby_strip(&text).to_string());
        env.add_filter("words", |text: String| ruby_split(&text));
        env.add_filter("to_json", |items: Vec<String>| -> Result<String, Error> {
            let items = items
                .iter()
                .map(|item| json_string(item))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(format!("[{}]", items.join(",")))
        });
        crate::units::ai_pages::register(&mut env);

        Ok(Self {
            env,
            i18n,
            preload_link: format!("<{stylesheet}>; rel=preload; as=style; nopush"),
        })
    }

    /// `I18n.t(key, locale:)` for a text, as the controller calls it.
    pub fn text(&self, locale: &str, key: &str) -> Result<String, String> {
        match self.i18n.translate(locale, key, &[])? {
            Translation::Text(text) => Ok(text),
            Translation::List(_) => Err(format!("{locale}.{key} is a list")),
        }
    }

    /// `I18n.t(key, locale:, **values)` for a text, as the controller calls it.
    pub fn text_with(
        &self,
        locale: &str,
        key: &str,
        values: &[(&str, String)],
    ) -> Result<String, String> {
        match self.i18n.translate(locale, key, values)? {
            Translation::Text(text) => Ok(text),
            Translation::List(_) => Err(format!("{locale}.{key} is a list")),
        }
    }

    /// Renders a template with its context.
    pub fn render(&self, name: &str, context: Value) -> Result<String, String> {
        self.env
            .get_template(name)
            .and_then(|template| template.render(context))
            .map_err(|e| {
                // An include's own error is the source: name it too.
                let mut text = format!("{name}: {e:#}");
                let mut source = std::error::Error::source(&e);
                while let Some(inner) = source {
                    text.push_str(&format!("\ncaused by: {inner}"));
                    source = inner.source();
                }
                text
            })
    }
}

fn fail(detail: String) -> Error {
    Error::new(ErrorKind::InvalidOperation, detail)
}

fn lookup_str(state: &State, name: &str) -> Result<String, Error> {
    state
        .lookup(name)
        .and_then(|v| v.as_str().map(str::to_string))
        .ok_or_else(|| fail(format!("{name} is not set")))
}

/// The view helper `t`: `locale:` picks the locale, every other keyword is interpolated. An
/// `_html` key's values are escaped unless safe and the result is safe, as ActionView's
/// `translate` does.
fn translate(i18n: &I18n, state: &State, key: &str, kwargs: &Kwargs) -> Result<Value, Error> {
    let locale = match kwargs.get::<Option<String>>("locale")? {
        Some(locale) => locale,
        None => lookup_str(state, "locale")?,
    };
    let html = key.ends_with("_html") || key.ends_with(".html");
    let mut values = Vec::new();
    for name in kwargs.args() {
        if name == "locale" {
            continue;
        }
        let value: Value = kwargs.get(name)?;
        let text = to_s(&value)?;
        values.push((
            name,
            if html && !value.is_safe() {
                html_escape(&text)
            } else {
                text
            },
        ));
    }
    match i18n.translate(&locale, key, &values).map_err(fail)? {
        Translation::Text(text) if html => Ok(Value::from_safe_string(text)),
        Translation::Text(text) => Ok(Value::from(text)),
        Translation::List(items) if !html => Ok(Value::from(items)),
        Translation::List(_) => Err(fail(format!("{key}: an _html list"))),
    }
}

/// Ruby's `to_s` for what templates print: nil is empty, numbers and booleans as Ruby writes
/// them; lists, maps and undefined values are errors.
fn to_s(value: &Value) -> Result<String, Error> {
    match value.kind() {
        ValueKind::None => Ok(String::new()),
        ValueKind::String => Ok(value.as_str().unwrap_or_default().to_string()),
        ValueKind::Bool => Ok(value.is_true().to_string()),
        ValueKind::Number => {
            let text = value.to_string();
            let plain = text
                .trim_start_matches('-')
                .bytes()
                .all(|b| b.is_ascii_digit() || b == b'.');
            if plain && text.matches('.').count() <= 1 {
                Ok(text)
            } else {
                Err(fail(format!("cannot print {text} as Ruby does")))
            }
        }
        _ => Err(fail(format!("cannot print {value:?}"))),
    }
}

/// `ERB::Util.html_escape`.
pub fn html_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// ` name="value"` for each entry of a map, in order, as the tag helper writes options; a nil
/// value (`aria: { current: nil }`) writes nothing.
fn push_attributes(tag: &mut String, attrs: Option<&Value>) -> Result<(), Error> {
    let Some(attrs) = attrs else {
        return Ok(());
    };
    for name in attrs.try_iter()? {
        let value = attrs.get_item(&name)?;
        if value.is_none() {
            continue;
        }
        let name = name
            .as_str()
            .ok_or_else(|| fail("an attribute name is not a string".into()))?;
        tag.push_str(&format!(" {name}=\"{}\"", html_escape(&to_s(&value)?)));
    }
    Ok(())
}

/// `ApplicationHelper#seo_url`: the page in one locale, English with `?locale=en`.
pub fn seo_url(path: &str, locale: &str) -> String {
    if locale == "en" {
        format!("{SITE_URL}{path}?locale=en")
    } else {
        format!("{SITE_URL}{path}")
    }
}

/// ActiveSupport's `String#truncate(length)`: longer text cut to leave room for `...`.
pub fn ruby_truncate(text: &str, length: usize) -> String {
    if text.chars().count() <= length {
        return text.to_string();
    }
    let kept: String = text.chars().take(length.saturating_sub(3)).collect();
    format!("{kept}...")
}

/// Ruby's `String#strip`: ASCII whitespace and NUL at both ends.
pub fn ruby_strip(text: &str) -> &str {
    text.trim_matches(|c| matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r' | '\0'))
}

/// Ruby's `String#split` with no pattern: the words between runs of ASCII whitespace.
pub fn ruby_split(text: &str) -> Vec<String> {
    text.split([' ', '\t', '\n', '\x0b', '\x0c', '\r'])
        .filter(|word| !word.is_empty())
        .map(str::to_string)
        .collect()
}

/// A string as ActiveSupport's `to_json` writes it (`escape_html_entities_in_json`): `"` and `\`
/// escaped, `<`, `>`, `&`, U+2028 and U+2029 as `\uXXXX`, other text as is. A control character
/// is an error.
fn json_string(text: &str) -> Result<String, Error> {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if c.is_control() => return Err(fail(format!("{text:?}: a control character"))),
            c => out.push(c),
        }
    }
    out.push('"');
    Ok(out)
}

struct Icon {
    body: String,
    width: String,
    height: String,
}

/// config/icons/seera_icons.json, as `IconHelper::ICONS` reads it.
fn load_icons(root: &Path) -> Result<HashMap<String, Icon>, String> {
    let path = root.join("config/icons/seera_icons.json");
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let json: Json = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let icons = json["icons"]
        .as_object()
        .ok_or_else(|| format!("{}: no icons", path.display()))?;
    icons
        .iter()
        .map(|(name, icon)| {
            let size = |key: &str| match &icon[key] {
                Json::Number(n) if n.is_u64() => Ok(n.to_string()),
                _ => Err(format!("icon {name}: {key} is not a whole number")),
            };
            let body = icon["body"]
                .as_str()
                .ok_or_else(|| format!("icon {name}: no body"))?;
            Ok((
                name.clone(),
                Icon {
                    body: body.to_string(),
                    width: size("width")?,
                    height: size("height")?,
                },
            ))
        })
        .collect()
}

/// `IconHelper#seera_icon`: the icon as an inline `<svg>`, empty for an unknown name (production).
/// `IconHelper#seera_icon`: `tag.svg` with its attributes in the helper's order, a `style:` (the
/// helper's `**attrs`) last.
fn seera_icon(
    icons: &HashMap<String, Icon>,
    name: &str,
    width: &str,
    class: Option<&str>,
    style: Option<&str>,
) -> String {
    let Some(icon) = icons.get(name) else {
        return String::new();
    };
    let class = match class {
        Some(class) => format!("{ICON_BASE_CLASS} {class}"),
        None => ICON_BASE_CLASS.to_string(),
    };
    let width = html_escape(width);
    let style = style.map_or_else(String::new, |style| {
        format!(" style=\"{}\"", html_escape(style))
    });
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{width}\" \
         viewBox=\"0 0 {} {}\" class=\"{}\" aria-hidden=\"true\" focusable=\"false\"{style}>{}</svg>",
        icon.width,
        icon.height,
        html_escape(&class),
        icon.body
    )
}

/// Propshaft's `public/assets/.manifest.json` (written by `assets:precompile`, as in the image):
/// logical path to digested path, in the current (`digested_path`) or the legacy format.
pub fn load_manifest(root: &Path) -> Result<HashMap<String, String>, String> {
    let path = root.join("public/assets/.manifest.json");
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let json: Json = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let entries = json
        .as_object()
        .ok_or_else(|| format!("{}: not a map", path.display()))?;
    Ok(entries
        .iter()
        .filter_map(|(logical, entry)| {
            let digested = entry.as_str().or_else(|| entry["digested_path"].as_str())?;
            Some((logical.clone(), digested.to_string()))
        })
        .collect())
}

/// Propshaft's static resolver: `/assets/<digested path>`.
pub(super) fn asset_path(
    manifest: &HashMap<String, String>,
    logical: &str,
) -> Result<String, String> {
    manifest
        .get(logical)
        .map(|digested| format!("/assets/{digested}"))
        .ok_or_else(|| format!("public/assets/.manifest.json has no {logical}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// shared/_flash_alert prints a redirect's alert as the partial does, and nothing without one.
    #[test]
    fn prints_the_flash_alert_as_the_partial_does() {
        let views = super::super::Site::for_tests("views-not-a-secret").views;
        let render = |alert: Option<&str>| {
            views
                .render(
                    "shared/_flash_alert.html",
                    minijinja::context! { flash_alert => alert },
                )
                .expect("the partial")
        };
        assert_eq!(render(None), "");
        let page = render(Some("<b>No credits</b>"));
        assert!(page.starts_with("  <div role=\"alert\" class=\"glass-soft sr-up mb-6 "));
        assert!(page.contains("<p class=\"m-0 text-[15px] leading-relaxed\">&lt;b&gt;No credits&lt;/b&gt;</p>\n  </div>\n"));
        assert!(page.contains("<svg"));
    }

    #[test]
    fn escapes_as_erb_does() {
        assert_eq!(
            html_escape("<a href='x'>\"&\"</a> /"),
            "&lt;a href=&#39;x&#39;&gt;&quot;&amp;&quot;&lt;/a&gt; /"
        );
    }

    #[test]
    fn truncates_and_strips_as_ruby_does() {
        assert_eq!(ruby_truncate("abcdef", 6), "abcdef");
        assert_eq!(ruby_truncate("abcdefg", 6), "abc...");
        assert_eq!(ruby_truncate("سيرة ذاتية", 7), "سيرة...");
        assert_eq!(ruby_strip("\n x \t\0"), "x");
    }

    #[test]
    fn splits_and_encodes_as_ruby_does() {
        assert_eq!(ruby_split("  a b\t\nc "), ["a", "b", "c"]);
        assert_eq!(ruby_split("سيرة\u{a0}ذاتية"), ["سيرة\u{a0}ذاتية"]);
        assert_eq!(
            json_string("a\"b\\<&>\u{2028}ع").expect("text"),
            "\"a\\\"b\\\\\\u003c\\u0026\\u003e\\u2028ع\""
        );
        assert!(json_string("a\u{1}").is_err());
    }

    #[test]
    fn prints_values_as_ruby_to_s() {
        assert_eq!(to_s(&Value::from(())).expect("nil"), "");
        assert_eq!(to_s(&Value::from(true)).expect("bool"), "true");
        assert_eq!(to_s(&Value::from(42)).expect("int"), "42");
        assert_eq!(to_s(&Value::from(0.0)).expect("float"), "0.0");
        assert_eq!(to_s(&Value::from(0.36)).expect("float"), "0.36");
        assert!(to_s(&Value::from(vec![1])).is_err());
    }

    #[test]
    fn seo_urls_put_english_in_the_query() {
        assert_eq!(seo_url("/jobs", "ar"), "https://cvcrft.com/jobs");
        assert_eq!(seo_url("/jobs", "en"), "https://cvcrft.com/jobs?locale=en");
    }
}
