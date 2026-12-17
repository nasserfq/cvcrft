//! LinkedinImportsController's pages (packs/imports), for a signed-in user, in the app layout
//! (`units::app_page`): `GET /linkedin-import` (`new`: the upload form and its progress card) and
//! `GET /linkedin-import/:id` or `/linkedin-import/:id/edit` (`show`: the editor's entry point
//! with the import's `parsed_data`).
//!
//! As the controller: `authenticate_user!` (Rails keeps signed-out visits), then for `show`
//! `set_linkedin_import` (`current_user.linkedin_imports.find`: none is a redirect to
//! `/linkedin-import` with the `Import not found` alert) and a redirect to the import's status page
//! until it is `completed`. The view prints `parsed_data.to_json` raw into a script; a value Rust
//! would print otherwise than Ruby (a float, nesting past `JSON.parse`'s depth) leaves the page to
//! Rails (`json_api::plain`), as does an id Rails would cast (`12abc`).
//!
//! The routes are shared: `/linkedin-import` with the upload (`ai_writes::linkedin_import`), the
//! member routes with the writes (`units::linkedin_writes`) and the status poller
//! (`units::imports`). [`routes`] puts them on one dispatcher, which each unit's switch leaves.

use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::Method;
use axum::response::Response;
use axum::routing::any;
use minijinja::Value;
use serde_json::{Value as Json, json};

use super::ai_writes::uploads::Uploads;
use super::app_page::{self, AppPage, Page, Viewer};
use super::html::assets::ViteTag;
use super::html::{self, Site, Visit};
use super::{ai_writes, imports, json_api, linkedin_writes};
use crate::original::{self, Original};
use crate::rails_session::{self, PgUsers, WardenUser};

/// Kill switch: `RUST_ANYTHING_UNIT_LINKEDIN_PAGES=original` leaves the LinkedIn import's pages
/// to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_LINKEDIN_PAGES";

/// `linkedin_import_path`.
pub const PATH: &str = "/linkedin-import";

/// The `j t(...)` texts of the upload page's script.
const JS_TEXTS: [&str; 8] = [
    "uploading",
    "upload_error",
    "ai_analysis",
    "ready",
    "preparing_editor",
    "start_import",
    "processing_failed",
    "step_ai",
];

/// The progress card's steps: `t(...)` and where each starts.
const STEPS: [(&str, i64); 4] = [
    ("step_upload", 0),
    ("step_extract", 10),
    ("step_ai", 30),
    ("preparing_editor", 85),
];

/// `current_user.linkedin_imports.find(id)`: what `show` reads.
const IMPORT_SQL: &str = "SELECT \"status\", \"parsed_data\"::text FROM \"linkedin_imports\" \
     WHERE \"linkedin_imports\".\"user_id\" = $1 AND \"linkedin_imports\".\"id\" = $2 LIMIT 1";

pub struct LinkedinPages {
    page: AppPage,
    /// `vite_javascript_tag 'entrypoints/linkedin_import.jsx'`, the editor.
    editor: ViteTag,
}

impl LinkedinPages {
    /// The app layout, the editor's Vite entry, and every text the pages print (checked here).
    pub fn load(
        root: &Path,
        site: Arc<Site>,
        db: PgUsers,
        vars: &[(String, String)],
    ) -> Result<Self, String> {
        let page = AppPage::load(root, site, db, vars)?;
        let editor = page.vite_tag("entrypoints/linkedin_import.jsx")?;
        for locale in ["ar", "en"] {
            for key in JS_TEXTS.iter().chain(STEPS.iter().map(|(key, _)| key)) {
                page.site
                    .views
                    .text(locale, &format!("linkedin_import.{key}"))?;
            }
        }
        Ok(Self { page, editor })
    }

    async fn answer(
        &self,
        mut visit: Visit,
        user: WardenUser,
        action: Action,
        base_url: String,
        fullpath: String,
    ) -> Option<Response> {
        let viewer = self.page.viewer(SWITCH, &mut visit, &user).await?;
        match action {
            Action::New => {
                visit.print_tokens()?;
                self.upload_page(visit, viewer, base_url, fullpath)
            }
            Action::Show(id) => self.show(visit, viewer, id, base_url, fullpath).await,
        }
    }

    fn upload_page(
        &self,
        visit: Visit,
        viewer: Viewer,
        base_url: String,
        fullpath: String,
    ) -> Option<Response> {
        let views = &self.page.site.views;
        let text = |key: &str| views.text(visit.locale, &format!("linkedin_import.{key}"));
        let mut js = serde_json::Map::new();
        for key in JS_TEXTS {
            js.insert(
                key.into(),
                Json::String(escape_javascript(&text(key).ok()?)),
            );
        }
        let steps: Vec<Json> = STEPS
            .iter()
            .map(|(key, at)| Some(json!({ "label": text(key).ok()?, "at": at })))
            .collect::<Option<_>>()?;
        let content = views
            .render(
                "linkedin_imports/new.html",
                visit.context(minijinja::context! {
                    js => Value::from_serialize(&js),
                    progress_steps => Value::from_serialize(&steps),
                    upload_token => visit.form_token(PATH, "post"),
                }),
            )
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .ok()?;
        let page = Page {
            route: "LinkedinImportsController#new",
            title: String::new(),
            content,
            base_url,
            fullpath,
            view_links: &[],
        };
        self.page.respond(visit, viewer, page)
    }

    async fn show(
        &self,
        mut visit: Visit,
        viewer: Viewer,
        id: i64,
        base_url: String,
        fullpath: String,
    ) -> Option<Response> {
        let row: Option<(String, Option<String>)> = sqlx::query_as(IMPORT_SQL)
            .bind(viewer.user.id)
            .bind(id)
            .fetch_optional(self.page.db.pool())
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: the import: {why}"))
            .ok()?;
        let Some((status, parsed_data)) = row else {
            visit.set_flash("alert", "Import not found".into());
            return visit.redirect(&self.page.site, &format!("{base_url}{PATH}"));
        };
        if status != "completed" {
            return visit.redirect(&self.page.site, &format!("{base_url}{PATH}/{id}/status"));
        }
        let data = match parsed_data {
            None => Json::Null,
            Some(text) => serde_json::from_str(&text)
                .map_err(|why| eprintln!("front door: {SWITCH}: parsed_data: {why}"))
                .ok()?,
        };
        let data = json_api::plain(data).ok()?;
        visit.print_tokens()?;
        let head = format!(
            "  {editor}\n  <script>\n    window.linkedinImportId = '{id}';\n    \
             window.linkedinImportData = {data};\n    \
             window.linkedinImportUpdateUrl = '{PATH}/{id}';\n    \
             window.linkedinImportSaveToResumeUrl = '{PATH}/{id}/save-to-cv';\n  </script>\n",
            editor = self.editor.html,
            data = rails_session::as_json_encode(&data),
        );
        let content = self
            .page
            .site
            .views
            .render(
                "linkedin_imports/show.html",
                visit.context(minijinja::context! {}),
            )
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .ok()?;
        let page = Page {
            route: "LinkedinImportsController#show",
            title: String::new(),
            content,
            base_url,
            fullpath,
            view_links: &[self.editor.link.as_str()],
        };
        self.page.respond_with_head(visit, viewer, page, Some(head))
    }
}

/// Which page a GET asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    New,
    Show(i64),
}

/// The page of a GET or HEAD path, `None` for any other (or an id Rails would cast).
fn action(path: &str) -> Option<Action> {
    if path == PATH {
        return Some(Action::New);
    }
    let rest = path.strip_prefix("/linkedin-import/")?;
    let id = match rest.split_once('/') {
        None => rest,
        Some((id, "edit")) => id,
        Some(_) => return None,
    };
    app_page::plain_id(id).map(Action::Show)
}

pub async fn serve(
    pages: Arc<LinkedinPages>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let read = Visit::read_signed_in(&req, pages.page.site.keys());
    let base_url = html::base_url(req.headers());
    if let (Some(action), Some((visit, user)), Some(base_url)) =
        (action(req.uri().path()), read, base_url)
    {
        let fullpath = app_page::original_fullpath(req.uri());
        if let Some(response) = pages.answer(visit, user, action, base_url, fullpath).await {
            return response;
        }
    }
    original::proxy(State(original), req).await
}

/// ActionView's `escape_javascript` (`j`), before ERB's HTML escape.
fn escape_javascript(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.push_str("\\\\"),
            '<' if chars.peek() == Some(&'/') => {
                chars.next();
                out.push_str("<\\/");
            }
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str("\\n");
            }
            '\n' => out.push_str("\\n"),
            '"' => out.push_str("\\\""),
            '\'' => out.push_str("\\'"),
            '`' => out.push_str("\\`"),
            '$' => out.push_str("\\$"),
            '\u{2028}' => out.push_str("&#x2028;"),
            '\u{2029}' => out.push_str("&#x2029;"),
            c => out.push(c),
        }
    }
    out
}

/// The LinkedIn import's units that are on, for [`routes`].
#[derive(Default)]
pub struct Units {
    pub pages: Option<Arc<LinkedinPages>>,
    pub create: Option<Arc<Uploads>>,
    pub imports: Option<Arc<imports::Imports>>,
    pub writes: Option<Arc<linkedin_writes::LinkedinWrites>>,
}

/// `/linkedin-import` and its member routes on one dispatcher (axum takes a path once): GET and
/// HEAD to the pages (`edit` too) or the status poller, POST `/linkedin-import` to the upload,
/// any other member request to the writes; whatever has no unit on goes to Rails. `units::imports`'
/// CV import paths are routed here too.
pub fn routes(mut router: Router<Original>, units: Units) -> Router<Original> {
    if let Some(imports_unit) = &units.imports {
        for path in imports::PATHS {
            if path.starts_with(PATH) {
                continue;
            }
            let imports_unit = imports_unit.clone();
            router = router.route(
                path,
                any(move |state, req| imports::serve(imports_unit, state, req)),
            );
        }
    }
    if units.pages.is_none()
        && units.create.is_none()
        && units.imports.is_none()
        && units.writes.is_none()
    {
        return router;
    }
    let units = Arc::new(units);
    // `linkedin_writes::PATHS` are the member routes.
    for path in std::iter::once(PATH).chain(linkedin_writes::PATHS) {
        let units = units.clone();
        router = router.route(
            path,
            any(move |state, req| dispatch(units.clone(), state, req)),
        );
    }
    router
}

async fn dispatch(units: Arc<Units>, state: State<Original>, req: Request) -> Response {
    let read = req.method() == Method::GET || req.method() == Method::HEAD;
    let path = req.uri().path();
    let collection = path == PATH;
    let edit = path.ends_with("/edit") && path.matches('/').count() == 3;
    let member = !collection && path.matches('/').count() == 2;
    match (&units.pages, &units.create, &units.imports, &units.writes) {
        (Some(pages), _, _, _) if read && (collection || member || edit) => {
            serve(pages.clone(), state, req).await
        }
        (_, Some(create), _, _) if collection && req.method() == Method::POST => {
            ai_writes::linkedin_import::serve(create.clone(), state, req).await
        }
        (_, _, Some(imports_unit), _) if read && !collection && !member => {
            imports::serve(imports_unit.clone(), state, req).await
        }
        (_, _, _, Some(writes)) if !collection && !read => {
            linkedin_writes::serve(writes.clone(), state, req).await
        }
        _ => original::proxy(state, req).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_pages_routes() {
        assert_eq!(action("/linkedin-import"), Some(Action::New));
        assert_eq!(action("/linkedin-import/12"), Some(Action::Show(12)));
        assert_eq!(action("/linkedin-import/12/edit"), Some(Action::Show(12)));
        for other in [
            "/linkedin-import/12/status",
            "/linkedin-import/12abc",
            "/linkedin-import/012",
            "/linkedin-import/12.json",
            "/linkedin-import/12/edit/x",
            "/linkedin-import/",
        ] {
            assert_eq!(action(other), None, "{other}");
        }
    }

    #[test]
    fn escapes_javascript_as_action_view() {
        assert_eq!(
            escape_javascript("a\\b</c\r\nd\re\nf\"g'h`i$j\u{2028}k\u{2029}<x"),
            "a\\\\b<\\/c\\nd\\ne\\nf\\\"g\\'h\\`i\\$j&#x2028;k&#x2029;<x"
        );
    }

    #[test]
    fn copies_the_view() {
        let erb = std::fs::read_to_string(
            Path::new(crate::original::ROOT)
                .join("packs/imports/app/views/linkedin_imports/new.html.erb"),
        )
        .unwrap();
        for key in JS_TEXTS {
            assert!(
                erb.contains(&format!("{key}: \"<%= j t('linkedin_import.{key}') %>\"")),
                "{key}"
            );
        }
        for (key, at) in STEPS {
            assert!(
                erb.contains(&format!(
                    "{{ label: t('linkedin_import.{key}'), at: {at} }}"
                )),
                "{key}"
            );
        }
    }
}

#[cfg(test)]
mod render_tests {
    use super::*;
    use crate::units::html::views::Views;

    #[test]
    fn renders_the_upload_page() {
        let views = Views::with_stylesheet(
            Path::new(crate::original::ROOT),
            |_| None,
            "/assets/application.css".into(),
        )
        .unwrap();
        let steps = vec![
            json!({"label": "a <b>", "at": 0}),
            json!({"label": "c", "at": 30}),
        ];
        let html = views
            .render(
                "linkedin_imports/new.html",
                minijinja::context! {
                    locale => "en", ar => false, dir => "ltr",
                    js => Value::from_serialize(
                        JS_TEXTS
                            .iter()
                            .map(|k| (*k, if *k == "uploading" { "x\\'y" } else { "z" }))
                            .collect::<std::collections::BTreeMap<_, _>>(),
                    ),
                    progress_steps => Value::from_serialize(&steps),
                    upload_token => "TOKEN",
                },
            )
            .unwrap();
        assert!(html.contains("<span>a &lt;b&gt;</span>"), "{html}");
        assert!(html.contains("data-at=\"30\""));
        assert!(html.contains("uploading: \"x\\&#39;y\""));
    }
}
