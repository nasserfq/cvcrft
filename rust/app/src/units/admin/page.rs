//! Administrate 1.0's views as this app renders them (the gem's `app/views`, kaminari-core
//! 1.2.2's default paginator, the app's `packs/admin/app/views` overrides), built as strings: the
//! output is one fixed layout around tables whose whitespace comes from Erubi's trimming, which
//! is easier to keep byte for byte in code than in a template.
//!
//! Every value is printed as the field partial prints it (`fields/<type>/_index` or `_show`),
//! escaped as ERB escapes (`views::html_escape`).

use super::super::html::views::html_escape;

/// `Administrate::Field::*.html_class` (the field type, dasherized), as the cells print it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Number,
    String,
    Text,
    DateTime,
    Select,
    BelongsTo,
    HasMany,
    UserDetail,
    Boolean,
}

impl Kind {
    pub fn html_class(self) -> &'static str {
        match self {
            Kind::Number => "number",
            Kind::String => "string",
            Kind::Text => "text",
            Kind::DateTime => "date-time",
            Kind::Select => "select",
            Kind::BelongsTo => "belongs-to",
            Kind::HasMany => "has-many",
            Kind::UserDetail => "user-detail-field",
            Kind::Boolean => "boolean",
        }
    }
}

/// A dashboard attribute: its name, field type and the label the table header prints
/// (`human_attribute_name(name).titleize`) and the show page prints (`human_attribute_name`).
#[derive(Clone, Copy, Debug)]
pub struct Column {
    pub name: &'static str,
    pub kind: Kind,
    pub title: &'static str,
    pub label: &'static str,
}

pub const fn column(
    name: &'static str,
    kind: Kind,
    title: &'static str,
    label: &'static str,
) -> Column {
    Column {
        name,
        kind,
        title,
        label,
    }
}

/// A field's value, ready for its partial.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// `Field::Number#to_s` of an integer, or nil (`-`).
    Integer(Option<i64>),
    /// Text (`Field::String`, `Field::Text`), cut to 50 characters on an index: nil prints
    /// nothing.
    Text(Option<String>),
    /// `Field::Select`: printed whole.
    Plain(Option<String>),
    /// `Field::DateTime#datetime`, already formatted (`%a, %d %b %Y %H:%M:%S %z`), or nil.
    DateTime(Option<String>),
    /// `UserDetailField`: the user's id, name and email, or none.
    User(Option<(i64, Option<String>, String)>),
    /// `Field::BelongsTo`: the record's admin path and `display_resource`, or none.
    BelongsTo(Option<(String, String)>),
}

/// `ERB` output of `<%= field.to_s %>` for an integer `Field::Number` with no options:
/// `format("%.0f", data)`.
fn number(value: Option<i64>) -> String {
    match value {
        Some(n) => n.to_string(),
        None => "-".into(),
    }
}

/// `data.to_s[0...50]`: the first 50 characters.
fn truncate(text: &str) -> String {
    text.chars().take(50).collect()
}

/// What `render_field attribute` prints for `field` on an index table (`_index` partials).
pub fn index_field(value: &Value) -> String {
    match value {
        Value::Integer(n) => format!("\n{}\n", number(*n)),
        Value::Text(text) => format!(
            "\n{}\n",
            html_escape(&truncate(text.as_deref().unwrap_or("")))
        ),
        Value::Plain(text) => format!("\n{}\n", html_escape(text.as_deref().unwrap_or(""))),
        Value::DateTime(Some(at)) => format!("\n  {}\n", html_escape(at)),
        Value::DateTime(None) => "\n".into(),
        Value::User(Some((_, name, email))) => format!(
            "  {} ({})\n",
            html_escape(name.as_deref().unwrap_or("")),
            html_escape(email)
        ),
        Value::User(None) => "  <span class=\"text-muted\">No user</span>\n".into(),
        Value::BelongsTo(Some((path, display))) => format!(
            "\n    <a href=\"{}\">{}</a>\n",
            html_escape(path),
            html_escape(display)
        ),
        Value::BelongsTo(None) => "\n".into(),
    }
}

/// What `render_field attribute, page: page` prints on a show page (`_show` partials), for the
/// kinds the show pages hold besides `HasMany`.
pub fn show_field(kind: Kind, value: &Value) -> String {
    match (kind, value) {
        (Kind::String | Kind::Text, Value::Text(text)) => format!(
            "\n<div class=\"preserve-whitespace\">{}</div>\n",
            html_escape(text.as_deref().unwrap_or(""))
        ),
        (Kind::UserDetail, Value::User(user)) => user_detail_show(user.as_ref()),
        _ => index_field(value),
    }
}

/// packs/admin/app/views/fields/user_detail_field/_show.html.erb.
fn user_detail_show(user: Option<&(i64, Option<String>, String)>) -> String {
    let body = match user {
        Some((id, name, email)) => format!(
            "  <div class=\"user-detail\">\n    <strong>{}</strong><br>\n    \
             <span class=\"email\">{}</span><br>\n    \
             <small class=\"user-id\">User ID: {id}</small>\n  </div>\n",
            html_escape(name.as_deref().unwrap_or("")),
            html_escape(email)
        ),
        None => "  <div class=\"user-detail no-user\">\n    \
                 <span class=\"text-muted\">No user associated</span>\n  </div>\n"
            .into(),
    };
    format!("{body}{USER_DETAIL_STYLE}")
}

const USER_DETAIL_STYLE: &str = "<style>\n  .user-detail {\n    padding: 10px;\n    background: #f8f9fa;\n    border-radius: 6px;\n    border-left: 4px solid #007bff;\n  }\n\n  .user-detail.no-user {\n    border-left-color: #dc3545;\n    background: #f8d7da;\n  }\n\n  .user-detail .email {\n    color: #6c757d;\n    font-size: 0.9em;\n  }\n\n  .user-detail .user-id {\n    color: #6c757d;\n    font-size: 0.8em;\n  }\n\n  .text-muted {\n    color: #6c757d;\n    font-style: italic;\n  }\n</style>\n";

/// `Administrate::Order` as a table reads it: the attribute ordered by, if any, and the
/// direction (`asc` unless `desc` was asked for).
#[derive(Clone, Debug, Default)]
pub struct Order {
    pub attribute: Option<String>,
    pub descending: bool,
}

impl Order {
    fn ordered_by(&self, name: &str) -> bool {
        self.attribute.as_deref() == Some(name)
    }

    fn direction(&self) -> &'static str {
        if self.descending { "desc" } else { "asc" }
    }

    /// `order_params_for(attr)`: the opposite direction for the attribute ordered by, else `asc`.
    fn next_direction(&self, name: &str) -> &'static str {
        if self.ordered_by(name) && !self.descending {
            "desc"
        } else {
            "asc"
        }
    }
}

/// A query string as `url_for` writes a params hash (`Hash#to_query`): `key=value` pairs, each
/// CGI-escaped, sorted, joined with `&`. `pairs` are unescaped.
pub fn to_query(pairs: &[(String, String)]) -> String {
    let mut parts: Vec<String> = pairs
        .iter()
        .map(|(key, value)| format!("{}={}", cgi_escape(key), cgi_escape(value)))
        .collect();
    parts.sort();
    parts.join("&")
}

/// `path` with the query `pairs`, or the path alone when there are none.
pub fn url(path: &str, pairs: &[(String, String)]) -> String {
    if pairs.is_empty() {
        path.to_string()
    } else {
        format!("{path}?{}", to_query(pairs))
    }
}

/// `url` where a value may be nil (`None`), which `to_query` writes as the key alone (kaminari's
/// link to page 1 of a nested page param).
pub fn url_with_nil(path: &str, pairs: &[(String, Option<String>)]) -> String {
    if pairs.is_empty() {
        return path.to_string();
    }
    let mut parts: Vec<String> = pairs
        .iter()
        .map(|(key, value)| match value {
            Some(value) => format!("{}={}", cgi_escape(key), cgi_escape(value)),
            None => cgi_escape(key),
        })
        .collect();
    parts.sort();
    format!("{path}?{}", parts.join("&"))
}

/// `CGI.escape`: letters, digits, `*-._` kept, space as `+`, the rest `%XX`.
fn cgi_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                out.push(byte as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// A row of a table: the record's admin path (`polymorphic_path([namespace, resource])`) and
/// its fields in the table's column order.
pub struct Row {
    pub path: String,
    pub values: Vec<Value>,
}

/// `administrate/application/_collection.html.erb` for one table.
pub struct Table<'a> {
    /// The presenter's `resource_name` (`user`, `cv_generation`).
    pub resource: &'a str,
    /// `collection_field_name`: the key of the table's order params (`user`, `cv_generations`).
    pub field_name: &'a str,
    /// `table_title`, the `aria-labelledby`.
    pub title: &'a str,
    pub columns: &'a [Column],
    pub order: &'a Order,
    /// Where the order links go (`url_for(params: ...)` on the current route).
    pub link_path: &'a str,
    /// `sanitized_order_params` without the table's own key.
    pub link_params: &'a [(String, String)],
    pub rows: &'a [Row],
}

impl Table<'_> {
    /// The table. `token(path)` is the per-form token of each row's destroy button.
    pub fn render(&self, token: &dyn Fn(&str) -> Option<String>) -> Option<String> {
        let mut out = format!(
            "\n<table aria-labelledby=\"{}\" data-controller=\"table\" \
             data-action=\"click->table#visitDataUrl keydown->table#visitDataUrl\">\n  \
             <thead>\n    <tr>\n",
            html_escape(self.title)
        );
        for column in self.columns {
            let ordered = if self.order.ordered_by(column.name) {
                self.order.direction()
            } else {
                "false"
            };
            let mut params = self.link_params.to_vec();
            params.push((
                format!("{}[direction]", self.field_name),
                self.order.next_direction(column.name).into(),
            ));
            params.push((format!("{}[order]", self.field_name), column.name.into()));
            out.push_str(&format!(
                "        <th class=\"cell-label\n          cell-label--{}\n          \
                 cell-label--{ordered}\n          cell-label--{}_{}\"\n          scope=\"col\"\n            \
                 aria-sort=\"none\"\n        >\n            <a href=\"{}\">\n              {}\n",
                column.kind.html_class(),
                self.resource,
                column.name,
                html_escape(&url(self.link_path, &params)),
                html_escape(column.title),
            ));
            if self.order.ordered_by(column.name) {
                out.push_str(&format!(
                    "                <span class=\"cell-label__sort-indicator \
                     cell-label__sort-indicator--{ordered}\">\n                  \
                     <svg aria-hidden=\"true\">\n                    \
                     <use xlink:href=\"#icon-up-caret\" />\n                  </svg>\n                \
                     </span>\n"
                ));
            }
            out.push_str("</a>        </th>\n");
        }
        out.push_str(
            "        <th scope=\"col\" class=\"cell-label--action-button\"></th>\n  \
             <th scope=\"col\" class=\"cell-label--action-button\"></th>\n\n    </tr>\n  \
             </thead>\n\n  <tbody>\n",
        );
        for row in self.rows {
            let path = html_escape(&row.path);
            out.push_str(&format!(
                "      <tr class=\"js-table-row\"\n            tabindex=0 data-url={path}\n          >\n"
            ));
            for (column, value) in self.columns.iter().zip(&row.values) {
                out.push_str(&format!(
                    "          <td class=\"cell-data cell-data--{}\">\n              \
                     <a href=\"{path}\"\n                 tabindex=\"-1\"\n                 \
                     class=\"action-show\"\n                 >\n                {}\n              \
                     </a>\n          </td>\n",
                    column.kind.html_class(),
                    index_field(value)
                ));
            }
            out.push_str(&format!(
                "\n          <td class=\"cell-label--action-button\"><a class=\"action-edit\" \
                 href=\"{path}/edit\">Edit</a></td>\n\n  <td class=\"cell-label--action-button\">{}</td>\n\n      </tr>\n",
                destroy_button(&row.path, "link link--danger", token)?
            ));
        }
        out.push_str("  </tbody>\n</table>\n");
        Some(out)
    }
}

/// `button_to(t("administrate.actions.destroy"), [namespace, resource], method: :delete, ...)`
/// with its per-form token.
pub fn destroy_button(
    path: &str,
    class: &str,
    token: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    let token = token(path)?;
    let path = html_escape(path);
    Some(format!(
        "<form class=\"button_to\" method=\"post\" action=\"{path}\"><input type=\"hidden\" \
         name=\"_method\" value=\"delete\" autocomplete=\"off\" /><button class=\"{class}\" \
         data-turbo-confirm=\"Are you sure?\" type=\"submit\">Destroy</button><input \
         type=\"hidden\" name=\"authenticity_token\" value=\"{token}\" autocomplete=\"off\" /></form>"
    ))
}

/// kaminari's `paginate` with its default theme and window (4 around the current page, no outer
/// window): nothing for a single page, else the `<nav>` with each tag's partial. `url(n)` is the
/// link to page `n`.
pub fn paginate(current: u64, total_pages: u64, url: &dyn Fn(u64) -> String) -> String {
    if total_pages <= 1 {
        return String::new();
    }
    const WINDOW: u64 = 4;
    let link = |rel: Option<&str>, page: u64, text: &str| {
        let rel = rel.map_or(String::new(), |rel| format!("rel=\"{rel}\" "));
        format!("<a {rel}href=\"{}\">{text}</a>", html_escape(&url(page)))
    };
    let mut out =
        String::from("  <nav class=\"pagination\" role=\"navigation\" aria-label=\"pager\">\n");
    let first = current == 1;
    // `@last`: whether the tag made last was a gap.
    let mut last_gap = false;
    if first {
        out.push_str("    \n    \n");
    } else {
        out.push_str(&format!(
            "    <span class=\"first\">\n  {}\n</span>\n\n",
            link(None, 1, "&laquo; First")
        ));
        out.push_str(&format!(
            "    <span class=\"prev\">\n  {}\n</span>\n\n",
            link(Some("prev"), current - 1, "&lsaquo; Prev")
        ));
    }
    // `relevant_pages`: the first, the window and one past each side, the last.
    let low = current.saturating_sub(WINDOW + 1).max(1);
    let high = (current + WINDOW + 1).min(total_pages);
    let mut pages: Vec<u64> = vec![1];
    pages.extend(low..=high);
    pages.push(total_pages);
    pages.sort_unstable();
    pages.dedup();
    for page in pages {
        let inside = current.abs_diff(page) <= WINDOW;
        let single_gap = (page + WINDOW + 1 == current && page == 1)
            || (page == current + WINDOW + 1 && page == total_pages);
        if inside || single_gap {
            let rel = if page == current + 1 {
                Some("next")
            } else if page + 1 == current {
                Some("prev")
            } else {
                None
            };
            if page == current {
                out.push_str(&format!(
                    "        <span class=\"page current\">\n  {page}\n</span>\n\n"
                ));
            } else {
                out.push_str(&format!(
                    "        <span class=\"page\">\n  {}\n</span>\n\n",
                    link(rel, page, &page.to_string())
                ));
            }
            last_gap = false;
        } else if !last_gap {
            out.push_str("        <span class=\"page gap\">&hellip;</span>\n\n");
            last_gap = true;
        }
    }
    if current <= total_pages {
        if current == total_pages {
            out.push_str("      \n      \n");
        } else {
            out.push_str(&format!(
                "      <span class=\"next\">\n  {}\n</span>\n\n",
                link(Some("next"), current + 1, "Next &rsaquo;")
            ));
            out.push_str(&format!(
                "      <span class=\"last\">\n  {}\n</span>\n\n",
                link(None, total_pages, "Last &raquo;")
            ));
        }
    }
    out.push_str("  </nav>\n");
    out
}

/// The admin resources in the navigation, as `Administrate::Namespace#resources_with_index_route`
/// lists them (the routes' order), with the name `display_resource_name` gives each.
const NAVIGATION: [(&str, &str, &str); 9] = [
    ("users", "/admin", "Users"),
    ("resumes", "/admin/resumes", "Resumes"),
    ("cv_generations", "/admin/cv_generations", "Cv Generations"),
    (
        "ai_translations",
        "/admin/ai_translations",
        "Ai Translations",
    ),
    ("skills", "/admin/skills", "Skills"),
    (
        "work_experiences",
        "/admin/work_experiences",
        "Work Experiences",
    ),
    ("certifications", "/admin/certifications", "Certifications"),
    ("educations", "/admin/educations", "Educations"),
    ("languages", "/admin/languages", "Languages"),
];

/// What the layout needs besides the page: the assets' paths, the root URL and the CSRF token.
pub struct Layout<'a> {
    pub stylesheet: &'a str,
    pub javascript: &'a str,
    /// `root_url`.
    pub root_url: &'a str,
    pub csrf_token: &'a str,
    /// The controller's resources (`users`), or `health`.
    pub active: &'a str,
    /// `content_for(:title)` as captured.
    pub title: &'a str,
    /// The flash the page shows (`_flashes.html.erb`), in order: `(key, text)`, the text as is
    /// (`html_safe`).
    pub flash: &'a [(String, String)],
}

/// `layouts/administrate/application.html.erb` around `main` (the action's view, after the empty
/// flashes partial).
pub fn layout(page: &Layout, main: &str) -> String {
    let mut nav = String::new();
    for (resource, path, name) in NAVIGATION {
        let state = if resource == page.active {
            "active"
        } else {
            "inactive"
        };
        nav.push_str(&format!(
            "    <a class=\"navigation__link navigation__link--{state}\" href=\"{path}\">{name}</a>\n"
        ));
    }
    let mut flashes = String::new();
    if !page.flash.is_empty() {
        flashes.push_str("\n  <div class=\"flashes\">\n");
        for (key, text) in page.flash {
            flashes.push_str(&format!(
                "      <div class=\"flash flash-{}\">{text}</div>\n",
                html_escape(key)
            ));
        }
        flashes.push_str("  </div>");
    }
    let health = if page.active == "health" {
        "active"
    } else {
        "inactive"
    };
    format!(
        "\n<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n  <meta charset=\"utf-8\">\n  \
         <meta name=\"ROBOTS\" content=\"NOODP\">\n  <meta name=\"viewport\" content=\"initial-scale=1\">\n  \
         <title>\n    {title} - Cvcraft\n  </title>\n  \n  <link rel=\"stylesheet\" href=\"{css}\" />\n\n\n\n  \
         <meta name=\"csrf-param\" content=\"authenticity_token\" />\n<meta name=\"csrf-token\" content=\"{token}\" />\n  \
         <meta name=\"csp-nonce\" />\n  \n  <script src=\"{js}\" data-turbo-track=\"reload\" defer=\"defer\"></script>\n\n\n\n\n\
         </head>\n<body>\n  {ICONS}\n\n  <div class=\"app-container\">\n    \n<nav class=\"navigation\">\n  \
         <a class=\"button button--alt button--nav\" href=\"{root}\">Back to app</a>\n\n{nav}\n  \
         <a class=\"navigation__link navigation__link--inactive\" href=\"/admin/email_load_test\">Email load test</a>\n  \
         <a class=\"navigation__link navigation__link--{health}\" href=\"/admin/health\">Health</a>\n</nav>\n\n    \
         <main class=\"main-content\">\n      {flashes}\n      {main}\n    </main>\n  </div>\n</body>\n</html>\n",
        title = html_escape(page.title),
        css = html_escape(page.stylesheet),
        token = html_escape(page.csrf_token),
        js = html_escape(page.javascript),
        root = html_escape(page.root_url),
    )
}

/// `administrate/application/_icons.html.erb`, as rendered (its last line keeps no newline in
/// the layout's `<%= render "icons" %>`).
const ICONS: &str = "<svg hidden xmlns=\"http://www.w3.org/2000/svg\">\n  <symbol id=\"icon-cancel\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\">\n    <circle cx=\"12\" cy=\"12\" r=\"10\"></circle>\n    <line x1=\"15\" y1=\"9\" x2=\"9\" y2=\"15\"></line><line x1=\"9\" y1=\"9\" x2=\"15\" y2=\"15\"></line>\n  </symbol>\n\n  <symbol id=\"icon-eyeglass\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\">\n    <circle cx=\"11\" cy=\"11\" r=\"8\"></circle>\n    <line x1=\"21\" y1=\"21\" x2=\"16.65\" y2=\"16.65\"></line>\n  </symbol>\n\n  <symbol id=\"icon-up-caret\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\">\n    <polyline points=\"18 15 12 9 6 15\"></polyline>\n  </symbol>\n\n  <symbol id=\"icon-question-mark\" viewBox=\"0 0 24 24\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\">\n    <circle cx=\"12\" cy=\"12\" r=\"10\"></circle>\n    <path d=\"M9.09 9a3 3 0 0 1 5.83 1c0 2-3 3-3 3\"></path>\n    <line x1=\"12\" y1=\"17\" x2=\"12.01\" y2=\"17\"></line>\n  <symbol>\n</svg>\n";

/// An index page's header (`_index_header.html.erb` with the search bar, no filters).
/// `plural` is `display_resource_name` (`Users`), `singular` its singular, downcased (`user`).
pub fn index_header(
    plural: &str,
    singular: &str,
    new_path: &str,
    clear_search_url: &str,
    search_term: &str,
) -> String {
    format!(
        "\n<header class=\"main-content__header\">\n  <h1 class=\"main-content__page-title\" id=\"page-title\">\n      {plural}\n\n  </h1>\n\n  \n\n    \
         <form class=\"search\" role=\"search\">\n  <label class=\"search__label\" for=\"search\">\n    \
         <svg class=\"search__eyeglass-icon\" role=\"img\">\n      <title>\n        Search {plural}\n      </title>\n      \
         <use xlink:href=\"#icon-eyeglass\" />\n    </svg>\n  </label>\n\n  <input class=\"search__input\"\n         \
         id=\"search\"\n         type=\"search\"\n         name=\"search\"\n         placeholder=\"Search {plural}\"\n         \
         value=\"{term}\">\n\n  <a class=\"search__clear-link\" href=\"{clear}\">\n    <svg class=\"search__clear-icon\" role=\"img\">\n      \
         <title>Clear search</title>\n      <use xlink:href=\"#icon-cancel\" />\n    </svg>\n</a></form>\n\n\n\n  <div>\n    \
         <a class=\"button\" href=\"{new_path}\">New {singular}</a>\n  </div>\n\n  \n</header>\n",
        clear = html_escape(clear_search_url),
        term = html_escape(search_term),
    )
}

/// `administrate/application/index.html.erb`: the header, then the table and its pagination.
pub fn index_main(header: &str, table: &str, pagination: &str) -> String {
    format!(
        "\n{header}\n\n\n\n  <section class=\"main-content__body main-content__body--flush\">\n    {table}\n\n    {pagination}\n\n  </section>\n\n\n"
    )
}

/// One attribute of a show page: its `<dt>` and `<dd>`.
pub fn show_attribute(column: &Column, field: &str) -> String {
    format!(
        "            <dt class=\"attribute-label\" id=\"{name}\">\n            {label}\n            </dt>\n\n            \
         <dd class=\"attribute-data attribute-data--{class}\"\n                >{field}</dd>\n",
        name = column.name,
        label = html_escape(column.label),
        class = column.kind.html_class(),
    )
}

/// A `Field::HasMany` on a show page (`fields/has_many/_show.html.erb`): the table and, past the
/// limit, its pagination, or `administrate.fields.has_many.none` (`None`) for none.
pub fn has_many_show(table: Option<&str>, pagination: Option<&str>) -> String {
    match table {
        None => "\n  None\n".into(),
        Some(table) => {
            let pagination = pagination.map_or(String::new(), |nav| format!("    {nav}\n\n"));
            format!("\n  {table}\n{pagination}\n")
        }
    }
}

/// `administrate/application/show.html.erb`: the header with the edit link and destroy button,
/// then every attribute in one fieldset.
pub fn show_main(title: &str, path: &str, destroy: &str, attributes: &str) -> String {
    let path = html_escape(path);
    format!(
        "\n\n<header class=\"main-content__header\">\n  <h1 class=\"main-content__page-title\">\n    {title}\n  </h1>\n\n  \n\n  <div>\n    \
         <a class=\"button\" href=\"{path}/edit\">Edit {name}</a>\n\n    {destroy}\n  </div>\n\n  \n</header>\n\n\n\n  \
         <section class=\"main-content__body\">\n    <dl>\n        <fieldset class=\"\">\n\n{attributes}        </fieldset>\n    </dl>\n  </section>\n\n\n",
        title = html_escape(title),
        name = html_escape(title.strip_prefix("Show ").unwrap_or(title)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_queries_as_to_query_does() {
        let pairs = vec![
            ("user[order]".to_string(), "name".to_string()),
            ("_page".to_string(), "2".to_string()),
            ("user[direction]".to_string(), "asc".to_string()),
        ];
        assert_eq!(
            url("/admin", &pairs),
            "/admin?_page=2&user%5Bdirection%5D=asc&user%5Border%5D=name"
        );
        assert_eq!(url("/admin", &[]), "/admin");
        assert_eq!(cgi_escape("a b~é"), "a+b%7E%C3%A9");
    }

    #[test]
    fn paginates_as_kaminari_does() {
        let url = |page: u64| format!("/admin?_page={page}");
        assert_eq!(paginate(1, 1, &url), "");
        let first = paginate(1, 2, &url);
        assert!(first.starts_with(
            "  <nav class=\"pagination\" role=\"navigation\" aria-label=\"pager\">\n    \n    \n"
        ));
        assert!(first.contains("<a rel=\"next\" href=\"/admin?_page=2\">2</a>"));
        assert!(first.contains("<a href=\"/admin?_page=2\">Last &raquo;</a>"));
        let last = paginate(2, 2, &url);
        assert!(last.ends_with("      \n      \n  </nav>\n"));
        let past = paginate(9, 2, &url);
        assert!(past.contains("<span class=\"page gap\">&hellip;</span>"));
        assert!(!past.contains("class=\"next\""));
        let middle = paginate(10, 20, &url);
        assert_eq!(middle.matches("page gap").count(), 2);
        assert!(middle.contains("<a href=\"/admin?_page=6\">6</a>"));
        assert!(!middle.contains(">5</a>"));
        let near = paginate(6, 20, &url);
        assert_eq!(
            near.matches("page gap").count(),
            1,
            "page 1 fills the single gap"
        );
    }

    #[test]
    fn prints_fields_as_their_partials() {
        assert_eq!(index_field(&Value::Integer(None)), "\n-\n");
        assert_eq!(
            index_field(&Value::Text(Some("<b>".repeat(20)))),
            format!("\n{}\n", "&lt;b&gt;".repeat(16) + "&lt;b")
        );
        assert_eq!(
            index_field(&Value::User(Some((1, None, "a@b".into())))),
            "   (a@b)\n"
        );
    }
}
