//! The browser submitters (`Submitters::Base`, `Browser`, `Greenhouse`, `Ashby`, `Lever`,
//! `Workable`): one headless Chromium per run, driven over CDP with chromiumoxide as Ferrum drives
//! it in Rails.
//!
//! - The browser: Chromium at `CHROMIUM_PATH` (default `/rails/bin/chromium-clean`) when it is
//!   executable, else the one found on the machine; new headless mode, a fresh user-data dir,
//!   `--no-sandbox --disable-dev-shm-usage --disable-gpu`, a 1280x2000 window and page, 20 s to
//!   start, 30 s per command, 120 s for the whole run (`RUN_LIMIT`).
//! - The network allowlist: every request is paused; one to `data:`, `blob:`, `about:` or a host
//!   of the ATS (`HOSTS`, as `Browser.allowlist` writes them) goes on, any other fails
//!   (`BlockedByClient`). Tests add `SEERA_APPLY_BOARD_URL`'s local server.
//! - The run (`Base#submit`): the form, the captcha check, the required fields without an answer,
//!   the fill (text through the native value setter and input/change/blur events, a native
//!   `<select>` by option text, a combobox by click, typing and Enter, radios and checkboxes by
//!   label, files through `DOM.setFileInputFiles`), the dry-run stop with its screenshot,
//!   `mark_submit_clicked!` just before the click, then the confirmation (45 s) and its full-page
//!   JPEG (quality 60; the viewport when the page is over the 1 MB proof cap).
//! - Errors: a browser failure (start, navigation, a timeout, a lost connection) before the click
//!   is `Retryable`; after it, it is left to the Sender (`unconfirmed`).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chromiumoxide::cdp::browser_protocol::dom::SetFileInputFilesParams;
use chromiumoxide::cdp::browser_protocol::fetch::{
    ContinueRequestParams, EventRequestPaused, FailRequestParams,
};
use chromiumoxide::cdp::browser_protocol::network::ErrorReason;
use chromiumoxide::cdp::browser_protocol::page::CaptureScreenshotFormat;
use chromiumoxide::cdp::js_protocol::runtime::EvaluateParams;
use chromiumoxide::error::CdpError;
use chromiumoxide::handler::viewport::Viewport;
use chromiumoxide::page::ScreenshotParams;
use chromiumoxide::{Browser, BrowserConfig, Element, Page};
use futures_util::StreamExt;
use regex::Regex;
use serde_json::{Map, Value, json};

use super::answers::Question;
use super::prepare::PROOF_MAX;
use super::text::{self, re};
use crate::worker::Failure;

const RUN_LIMIT: Duration = Duration::from_secs(120);
const FORM_WAIT: Duration = Duration::from_secs(20);
const CONFIRM_WAIT: Duration = Duration::from_secs(45);
const POLL: Duration = Duration::from_millis(500);
const CV_ANSWER: &str = "cv_pdf";
const CAPTCHA_MARKERS: &[&str] = &[
    "hcaptcha.com",
    "google.com/recaptcha/api2/bframe",
    "challenges.cloudflare.com",
];

const REQUIRED_FIELDS_JS: &str = r#"Array.from(document.querySelectorAll("input, textarea, select"))
  .filter((el) => (el.required || el.getAttribute("aria-required") === "true") && el.type !== "hidden" && !el.disabled)
  .map((el) => ({ id: el.id || "", name: el.getAttribute("name") || "", type: el.type || el.tagName.toLowerCase() }))"#;
const CAPTCHA_JS: &str = r#"Array.from(document.querySelectorAll("iframe")).some((frame) => {
  const src = frame.src || "";
  if (!markers.some((marker) => src.includes(marker))) return false;
  const rect = frame.getBoundingClientRect();
  const style = getComputedStyle(frame);
  return rect.width > 30 && rect.height > 30 && rect.bottom > 0 && rect.right > 0 &&
    style.visibility !== "hidden" && style.display !== "none" && style.opacity !== "0";
})"#;
const TEXT_JS: &str = r#"document.body ? document.body.innerText : """#;
const SET_VALUE_JS: &str = r#"const proto = this instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
Object.getOwnPropertyDescriptor(proto, "value").set.call(this, value);
this.dispatchEvent(new Event("input", { bubbles: true }));
this.dispatchEvent(new Event("change", { bubbles: true }));
this.dispatchEvent(new Event("blur", { bubbles: true }));"#;
const CHECK_JS: &str = r#"(() => {
  const wanted = labels.map((label) => String(label).trim().toLowerCase());
  const inputs = Array.from(document.querySelectorAll("input[type=radio], input[type=checkbox]"))
    .filter((el) => [key, `${key}[]`].includes(el.getAttribute("name")) || el.id === key || el.id.startsWith(`${key}[`));
  let matched = 0;
  for (const el of inputs) {
    const label = el.labels && el.labels[0] ? el.labels[0].innerText : (el.closest("label") ? el.closest("label").innerText : "");
    const names = [label, el.value].map((text) => String(text || "").trim().toLowerCase());
    if (!names.some((name) => wanted.includes(name))) continue;
    matched += 1;
    if (!el.checked) el.click();
  }
  return matched;
})()"#;
/// Ferrum's `Node#select(*values, by: :text)`.
const SELECT_JS: &str = r#"function(values, by) {
  if (this.nodeName.toLowerCase() !== 'select') {
    throw new Error('Element is not a <select> element.');
  }
  const options = Array.from(this.options);
  this.value = undefined;
  for (const option of options) {
    option.selected = values.some((value) => option[by] === value);
    if (option.selected && !this.multiple) break;
  }
  this.dispatchEvent(new Event('input', { bubbles: true }));
  this.dispatchEvent(new Event('change', { bubbles: true }));
}"#;

/// One ATS's form, as its submitter class describes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ats {
    Greenhouse,
    Ashby,
    Lever,
    Workable,
}

impl Ats {
    /// `Submitters::REGISTRY` for a browser application.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "greenhouse" => Some(Self::Greenhouse),
            "ashby" => Some(Self::Ashby),
            "lever" => Some(Self::Lever),
            "workable" => Some(Self::Workable),
            _ => None,
        }
    }

    /// `HOSTS`.
    fn hosts(self) -> &'static [&'static str] {
        match self {
            Self::Greenhouse => &[
                "greenhouse.io",
                "www.google.com/recaptcha/",
                "www.gstatic.com/recaptcha/",
                "www.recaptcha.net/recaptcha/",
            ],
            Self::Ashby => &[
                "jobs.ashbyhq.com",
                "app.ashbyhq.com",
                "ashbyprd.com",
                "www.google.com/recaptcha/",
                "www.gstatic.com/recaptcha/",
                "www.recaptcha.net/recaptcha/",
            ],
            Self::Lever => &["jobs.lever.co", "lever.co"],
            Self::Workable => &["apply.workable.com", "workable.com", "workablecdn.com"],
        }
    }

    /// `Browser.allowlist(HOSTS)` (and Greenhouse's resume-upload bucket).
    pub fn allowlist(self) -> Vec<Regex> {
        let mut list: Vec<Regex> = self.hosts().iter().map(|h| host_pattern(h)).collect();
        if self == Self::Greenhouse {
            list.insert(
                1,
                Regex::new(r"\Ahttps://grnhse[a-z0-9.-]*\.s3[a-z0-9.-]*\.amazonaws\.com/")
                    .expect("regex"),
            );
        }
        list
    }

    fn form_selector(self) -> &'static str {
        match self {
            Self::Greenhouse => "form#application-form, form#application_form, form",
            Self::Ashby => "form, .ashby-application-form-container",
            Self::Lever => "form#application-form, form",
            Self::Workable => "form",
        }
    }

    fn submit_selector(self) -> &'static str {
        match self {
            Self::Greenhouse => r#"form button[type="submit"], form input[type="submit"]"#,
            Self::Ashby => {
                r#"button.ashby-application-form-submit-button, form button[type="submit"]"#
            }
            Self::Lever => r##"#btn-submit, form button[type="submit"]"##,
            Self::Workable => {
                r#"button[type="submit"][data-ui="apply-button"], form button[type="submit"]"#
            }
        }
    }

    fn field_selector(self, id: &str) -> String {
        let id = css(id);
        match self {
            Self::Greenhouse => format!(r#"[id="{id}"]"#),
            Self::Workable => format!(r#"[name="{id}"], [id="{id}"]"#),
            _ => format!(r#"[name="{id}"]"#),
        }
    }

    fn file_selector(self, id: &str) -> String {
        let id = css(id);
        match self {
            Self::Greenhouse => format!(r#"input[type="file"][id="{id}"]"#),
            _ => format!(r#"input[type="file"][name="{id}"], input[type="file"][id="{id}"]"#),
        }
    }

    /// `field_key(field)`: the page field a required input stands for.
    fn field_key(self, field: &Map<String, Value>) -> String {
        let get = |k: &str| text::to_s(field.get(k).unwrap_or(&Value::Null));
        let (name, id) = (get("name"), get("id"));
        let name_first = |name: String, id: String| if text::blank(&name) { id } else { name };
        match self {
            Self::Greenhouse => {
                if matches!(get("type").as_str(), "radio" | "checkbox") {
                    name_first(name, id)
                } else if text::blank(&id) {
                    name
                } else {
                    id
                }
            }
            _ => name_first(name, id),
        }
    }
}

/// `%r{\Ahttps://#{Regexp.escape(entry)}}` for a host with a path, else the host and its
/// subdomains on any port.
fn host_pattern(entry: &str) -> Regex {
    let escaped = regex::escape(entry);
    let pattern = if entry.contains('/') {
        format!(r"\Ahttps://{escaped}")
    } else {
        format!(r"\Ahttps://(?:[a-z0-9-]+\.)*{escaped}(?::[0-9]+)?(?:[/?#]|\z)")
    };
    Regex::new(&pattern).expect("an escaped host")
}

/// `css(value)`: `"` and `\` escaped for an attribute selector.
fn css(value: &str) -> String {
    let mut out = String::new();
    for c in value.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// A directory removed when dropped (`Dir.mktmpdir` with a block).
struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Result<Self, Failure> {
        let mut raw = [0u8; 8];
        getrandom::fill(&mut raw).expect("the system's random numbers");
        let suffix: String = raw.iter().map(|b| format!("{b:02x}")).collect();
        let path = std::env::temp_dir().join(format!("{prefix}{suffix}"));
        std::fs::create_dir(&path).map_err(|e| Failure::new("SystemCallError", e.to_string()))?;
        Ok(Self(path))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What the submitter needs from the application.
pub struct Form {
    pub ats: Ats,
    pub form_url: String,
    pub questions: Vec<Question>,
    pub answers: Map<String, Value>,
    pub cv_pdf: Vec<u8>,
    /// `application.cv_pdf&.filename`.
    pub cv_document_name: String,
    pub dry_run: bool,
    pub chromium: Option<PathBuf>,
    /// The test board (`SEERA_APPLY_BOARD_URL`), allowed besides the ATS hosts.
    pub board: Option<String>,
}

/// `Submitters::Result`.
#[derive(Debug, Clone)]
pub struct Submitted {
    pub sent: bool,
    pub proof: Option<Vec<u8>>,
    pub proof_type: Option<String>,
    pub confirmation: Map<String, Value>,
}

impl Submitted {
    pub fn fallback(code: &str) -> Self {
        let mut confirmation = Map::new();
        confirmation.insert("error_code".into(), Value::from(code));
        Self {
            sent: false,
            proof: None,
            proof_type: None,
            confirmation,
        }
    }

    pub fn error_code(&self) -> Option<String> {
        self.confirmation
            .get("error_code")
            .and_then(Value::as_str)
            .map(str::to_string)
    }
}

/// How a submit stopped short of a result.
#[derive(Debug)]
pub enum Stop {
    /// `Submitters::Retryable`: before the click, safe to try again.
    Retryable(String),
    /// Anything else: the Sender's `fail_after_error`.
    Failed(Failure),
}

/// A browser failure as Ferrum would raise it: `Ferrum::TimeoutError` and the like
/// (`BROWSER_ERRORS`) or another `Ferrum::BrowserError`.
#[derive(Debug)]
enum Fault {
    Browser(String),
    Other(Failure),
    Stop(Stop),
}

impl From<CdpError> for Fault {
    fn from(e: CdpError) -> Self {
        match e {
            CdpError::Timeout => {
                Fault::Browser("Ferrum::TimeoutError: Timed out waiting for response".into())
            }
            CdpError::LaunchExit(..) | CdpError::LaunchTimeout(..) | CdpError::LaunchIo(..) => {
                Fault::Browser(format!("Ferrum::ProcessTimeoutError: {e}"))
            }
            CdpError::Ws(..)
            | CdpError::Io(..)
            | CdpError::NoResponse
            | CdpError::ChannelSendError(..) => {
                Fault::Browser(format!("Ferrum::DeadBrowserError: {e}"))
            }
            CdpError::ChromeMessage(m) => Fault::Browser(format!("Ferrum::StatusError: {m}")),
            CdpError::JavascriptException(d) => Fault::Other(Failure::new(
                "Ferrum::JavaScriptError",
                d.exception
                    .as_ref()
                    .and_then(|x| x.description.clone())
                    .unwrap_or_else(|| d.text.clone()),
            )),
            other => Fault::Other(Failure::new("Ferrum::BrowserError", other.to_string())),
        }
    }
}

/// Ferrum's `DEFAULT_OPTIONS` switches missing from chromiumoxide's `DEFAULT_ARGS`.
const FERRUM_ARGS: [&str; 17] = [
    "allow-pre-commit-input",
    "disable-component-update",
    "disable-crash-reporter",
    "disable-extensions",
    "disable-field-trial-config",
    "disable-infobars",
    "disable-search-engine-choice-screen",
    "disable-session-crashed-bubble",
    "disable-site-isolation-trials",
    "disable-smooth-scrolling",
    "disable-translate",
    "hide-scrollbars",
    "mute-audio",
    "no-crash-upload",
    "no-default-browser-check",
    "no-startup-window",
    "safebrowsing-disable-auto-update",
];
const FERRUM_DISABLED_FEATURES: &str = "site-per-process,IsolateOrigins,TranslateUI,Translate,\
     MacAppCodeSignClone,InterestFeedContentSuggestion,OptimizationHints,AcceptCHFrame,MediaRouter";

/// `Base#call`: the run in a fresh browser, `mark_clicked` called just before Submit.
pub async fn submit(
    form: &Form,
    db: &sqlx::PgPool,
    application_id: i64,
) -> Result<Submitted, Stop> {
    let clicker = Clicker {
        db: Some(db),
        application_id,
    };
    submit_with(form, &clicker).await
}

async fn submit_with(form: &Form, clicker: &Clicker<'_>) -> Result<Submitted, Stop> {
    let files = TempDir::new("seera-apply-files-").map_err(Stop::Failed)?;
    let mut clicked = false;
    let run = open(form, &files.0, &mut clicked, clicker);
    let result = match tokio::time::timeout(RUN_LIMIT, run).await {
        Ok(result) => result,
        Err(_) => Err(Fault::Browser("Timeout::Error: execution expired".into())),
    };
    match result {
        Ok(submitted) => Ok(submitted),
        Err(Fault::Stop(stop)) => Err(stop),
        Err(Fault::Other(failure)) => Err(Stop::Failed(failure)),
        Err(Fault::Browser(message)) => {
            let (class, message) = message
                .split_once(": ")
                .unwrap_or(("Ferrum::BrowserError", &message));
            if clicked {
                Err(Stop::Failed(Failure::new(class, message)))
            } else {
                Err(Stop::Retryable(format!(
                    "{class}: {}",
                    text::first(message, 200)
                )))
            }
        }
    }
}

/// `Browser.open(allow:)`: the browser, its page and the allowlist, then `submit(page)`; the
/// browser quit and its directory removed whatever happens.
async fn open(
    form: &Form,
    files: &Path,
    clicked: &mut bool,
    mark_clicked: &Clicker<'_>,
) -> Result<Submitted, Fault> {
    let data_dir = TempDir::new("seera-apply-chrome-").map_err(Fault::Other)?;
    let mut builder = BrowserConfig::builder()
        .new_headless_mode()
        .user_data_dir(&data_dir.0)
        .no_sandbox()
        .arg("disable-dev-shm-usage")
        .arg("disable-gpu")
        // Ferrum's own defaults that chromiumoxide's lack (its `disable-features` list replaces
        // chromiumoxide's `TranslateUI`), so Chromium starts as quiet as Rails' does.
        .args(FERRUM_ARGS)
        .arg(("disable-features", FERRUM_DISABLED_FEATURES))
        .arg(("disable-blink-features", "AutomationControlled"))
        .window_size(1280, 2000)
        .viewport(Viewport {
            width: 1280,
            height: 2000,
            ..Viewport::default()
        })
        .respect_https_errors()
        .launch_timeout(Duration::from_secs(20))
        .request_timeout(Duration::from_secs(30))
        .enable_request_intercept();
    if let Some(path) = &form.chromium {
        builder = builder.chrome_executable(path);
    }
    let config = builder
        .build()
        .map_err(|e| Fault::Browser(format!("Ferrum::BinaryNotFoundError: {e}")))?;
    let (mut browser, mut handler) = Browser::launch(config).await?;
    let pump = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let result = run_page(&browser, form, files, clicked, mark_clicked).await;
    // `quit`: failures only logged.
    if let Err(e) = browser.close().await {
        eprintln!("worker: [seera_apply] chromium quit failed: {e}");
    }
    let _ = tokio::time::timeout(Duration::from_secs(5), browser.wait()).await;
    let _ = browser.kill().await;
    pump.abort();
    drop(data_dir);
    result
}

async fn run_page(
    browser: &Browser,
    form: &Form,
    files: &Path,
    clicked: &mut bool,
    mark_clicked: &Clicker<'_>,
) -> Result<Submitted, Fault> {
    let page = browser.new_page("about:blank").await?;
    let mut allow = vec![Regex::new(r"\A(?:data|blob|about):").expect("regex")];
    allow.extend(form.ats.allowlist());
    if let Some(board) = &form.board {
        allow.push(Regex::new(&format!(r"\A{}/", regex::escape(board))).expect("an escaped URL"));
    }
    let mut paused = page.event_listener::<EventRequestPaused>().await?;
    let gate = page.clone();
    let filter = tokio::spawn(async move {
        while let Some(event) = paused.next().await {
            let id = event.request_id.clone();
            if allow.iter().any(|re| re.is_match(&event.request.url)) {
                let _ = gate.execute(ContinueRequestParams::new(id)).await;
            } else {
                let _ = gate
                    .execute(FailRequestParams::new(id, ErrorReason::BlockedByClient))
                    .await;
            }
        }
    });
    let run = Run {
        page: &page,
        form,
        files,
    };
    let result = run.submit(clicked, mark_clicked).await;
    filter.abort();
    result
}

/// `application.mark_submit_clicked!`; with no database (the browser tests) always marked.
struct Clicker<'a> {
    db: Option<&'a sqlx::PgPool>,
    application_id: i64,
}

impl Clicker<'_> {
    async fn mark(&self) -> Result<bool, Failure> {
        match self.db {
            Some(db) => super::send::mark_submit_clicked(db, self.application_id).await,
            None => Ok(true),
        }
    }
}

struct Run<'a> {
    page: &'a Page,
    form: &'a Form,
    files: &'a Path,
}

impl Run<'_> {
    /// `Base#submit(page)`.
    async fn submit(
        &self,
        clicked: &mut bool,
        mark_clicked: &Clicker<'_>,
    ) -> Result<Submitted, Fault> {
        let ats = self.form.ats;
        self.page.goto(self.form.form_url.as_str()).await?;
        // `wait_for(form_wait) { page.at_css(form_selector) }`.
        let deadline = Instant::now() + FORM_WAIT;
        let found = loop {
            match self.at_css(ats.form_selector()).await {
                Ok(Some(_)) => break true,
                Ok(None) | Err(Fault::Other(_)) => {}
                Err(fault) => return Err(fault),
            }
            if Instant::now() >= deadline {
                break false;
            }
            tokio::time::sleep(POLL).await;
        };
        if !found {
            let code = if self.captcha().await {
                "captcha"
            } else {
                "no_form"
            };
            return Ok(Submitted::fallback(code));
        }
        if self.captcha().await {
            return Ok(Submitted::fallback("captcha"));
        }
        if !self.unknown_required().await?.is_empty() {
            return Ok(Submitted::fallback("unknown_field"));
        }
        if !self.fill_form().await?.is_empty() {
            return Ok(Submitted::fallback("unknown_field"));
        }
        if self.form.dry_run {
            let mut result = self.proof().await?;
            result
                .confirmation
                .insert("error_code".into(), Value::from("dry_run"));
            return Ok(result);
        }
        let Some(button) = self.at_css(ats.submit_selector()).await? else {
            return Ok(Submitted::fallback("no_form"));
        };
        if !mark_clicked.mark().await.map_err(Fault::Other)? {
            return Err(Fault::Stop(Stop::Retryable(
                "the application is no longer sending".into(),
            )));
        }
        *clicked = true;
        button.click().await?;
        self.wait_for_outcome().await
    }

    /// `page.at_css(selector)`: the first match, or `None`.
    async fn at_css(&self, selector: &str) -> Result<Option<Element>, Fault> {
        let exists = self
            .evaluate(&format!(
                "document.querySelector({}) !== null",
                json!(selector)
            ))
            .await?;
        if exists != Value::Bool(true) {
            return Ok(None);
        }
        match self.page.find_element(selector).await {
            Ok(element) => Ok(Some(element)),
            Err(CdpError::NotFound) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// `page.evaluate(expression)`: the value, by value.
    async fn evaluate(&self, expression: &str) -> Result<Value, Fault> {
        let params = EvaluateParams::builder()
            .expression(expression)
            .return_by_value(true)
            .await_promise(true)
            .build()
            .map_err(|e| Fault::Other(Failure::new("Ferrum::BrowserError", e)))?;
        let result = self.page.evaluate(params).await?;
        Ok(result.value().cloned().unwrap_or(Value::Null))
    }

    /// `page.evaluate(js, **keywords)`: the keywords as named variables.
    async fn evaluate_with(&self, js: &str, names: &[(&str, Value)]) -> Result<Value, Fault> {
        let params: Vec<&str> = names.iter().map(|(n, _)| *n).collect();
        let values: Vec<String> = names.iter().map(|(_, v)| v.to_string()).collect();
        self.evaluate(&format!(
            "(function({}) {{ return ({js}); }})({})",
            params.join(", "),
            values.join(", ")
        ))
        .await
    }

    /// `captcha?(page)`.
    async fn captcha(&self) -> bool {
        matches!(
            self.evaluate_with(CAPTCHA_JS, &[("markers", json!(CAPTCHA_MARKERS))]).await,
            Ok(v) if text::truthy(&v)
        )
    }

    /// `page_text(page)`.
    async fn page_text(&self) -> String {
        match self.evaluate(TEXT_JS).await {
            Ok(v) => text::to_s(&v),
            Err(_) => String::new(),
        }
    }

    /// `unknown_required(page)`: required page fields without an answer that are not the CV.
    async fn unknown_required(&self) -> Result<Vec<String>, Fault> {
        let fields = self.evaluate(REQUIRED_FIELDS_JS).await?;
        let mut present: Vec<String> = Vec::new();
        for field in text::array(&fields) {
            let Value::Object(field) = field else {
                continue;
            };
            if let Some(key) = normalize_key(&self.form.ats.field_key(&field))
                && !present.contains(&key)
            {
                present.push(key);
            }
        }
        let known = self.known_keys();
        Ok(present.into_iter().filter(|k| !known.contains(k)).collect())
    }

    fn answer(&self, question: &Question) -> &Value {
        self.form.answers.get(&question.id).unwrap_or(&Value::Null)
    }

    fn known_keys(&self) -> Vec<String> {
        self.form
            .questions
            .iter()
            .filter(|q| text::value_present(self.answer(q)) || self.cv_field(q))
            .filter_map(|q| normalize_key(&q.id))
            .collect()
    }

    /// `fill_form(page)`: the ids of required questions whose field was not found.
    async fn fill_form(&self) -> Result<Vec<String>, Fault> {
        let mut missed = Vec::new();
        for q in &self.form.questions {
            let filled = if q.kind == "file" {
                let Some(path) = self.file_for(q)? else {
                    continue;
                };
                self.attach(q, &path).await?
            } else {
                let value = self.answer(q);
                if !text::value_present(value) {
                    continue;
                }
                self.fill(q, value).await?
            };
            if !filled && q.required {
                missed.push(q.id.clone());
            }
        }
        Ok(missed)
    }

    async fn fill(&self, question: &Question, value: &Value) -> Result<bool, Fault> {
        match question.kind.as_str() {
            "select" => {
                let first = text::array(value).into_iter().next().unwrap_or(Value::Null);
                self.choose(question, &text::to_s(&first)).await
            }
            "radio" | "checkbox" => {
                let options: Vec<String> = text::array(value).iter().map(text::to_s).collect();
                self.check(question, &options).await
            }
            _ => self.type_text(question, &text::to_s(value)).await,
        }
    }

    async fn type_text(&self, question: &Question, value: &str) -> Result<bool, Fault> {
        let Some(node) = self
            .at_css(&self.form.ats.field_selector(&question.id))
            .await?
        else {
            return Ok(false);
        };
        node.call_js_fn(
            format!(
                "function() {{ const value = {}; {SET_VALUE_JS} }}",
                json!(value)
            ),
            false,
        )
        .await?;
        Ok(true)
    }

    /// A native `<select>`, or a combobox: click, type, Enter.
    async fn choose(&self, question: &Question, option: &str) -> Result<bool, Fault> {
        let Some(node) = self
            .at_css(&self.form.ats.field_selector(&question.id))
            .await?
        else {
            return Ok(false);
        };
        let tag = node
            .call_js_fn("function() { return this.tagName.toLowerCase(); }", false)
            .await?
            .result
            .value
            .unwrap_or(Value::Null);
        if tag == "select" {
            node.call_js_fn(
                format!(
                    "function() {{ return ({SELECT_JS}).call(this, {}, \"text\"); }}",
                    json!([option])
                ),
                false,
            )
            .await?;
        } else if matches!(
            node.attribute("type").await?.as_deref(),
            Some("radio" | "checkbox")
        ) {
            return self.check(question, &[option.to_string()]).await;
        } else {
            node.click().await?;
            node.type_str(option).await?;
            node.press_key("Enter").await?;
        }
        Ok(true)
    }

    async fn check(&self, question: &Question, options: &[String]) -> Result<bool, Fault> {
        let matched = self
            .evaluate_with(
                CHECK_JS,
                &[("key", json!(question.id)), ("labels", json!(options))],
            )
            .await?;
        Ok(text::to_i(&matched).is_some_and(|n| n > 0))
    }

    async fn attach(&self, question: &Question, path: &Path) -> Result<bool, Fault> {
        let Some(node) = self
            .at_css(&self.form.ats.file_selector(&question.id))
            .await?
        else {
            return Ok(false);
        };
        let mut params = SetFileInputFilesParams::new(vec![path.display().to_string()]);
        params.backend_node_id = Some(node.backend_node_id);
        self.page.execute(params).await?;
        Ok(true)
    }

    /// `file_for(question)`: the CV, or a cover letter answer as a text file.
    fn file_for(&self, question: &Question) -> Result<Option<PathBuf>, Fault> {
        if self.cv_field(question) {
            let name = cv_filename(&self.form.cv_document_name);
            return self.write_file(&name, &self.form.cv_pdf).map(Some);
        }
        match self.answer(question) {
            Value::String(s) if !text::blank(s) => {
                self.write_file("Cover letter.txt", s.as_bytes()).map(Some)
            }
            _ => Ok(None),
        }
    }

    fn write_file(&self, name: &str, data: &[u8]) -> Result<PathBuf, Fault> {
        let path = self.files.join(name);
        std::fs::write(&path, data)
            .map_err(|e| Fault::Other(Failure::new("SystemCallError", e.to_string())))?;
        Ok(path)
    }

    /// `cv_field?(question)`.
    fn cv_field(&self, question: &Question) -> bool {
        if question.kind != "file" {
            return false;
        }
        let answer = self.answer(question);
        answer.as_str() == Some(CV_ANSWER)
            || (!text::value_present(answer)
                && re!(r"(?i)resume|\bcv\b|curriculum|السيرة").is_match(&question.label)
                && !re!(r"(?i)cover").is_match(&question.label))
    }

    /// `confirmed?(page)` of each submitter.
    async fn confirmed(&self) -> Result<bool, Fault> {
        let url = self.page.url().await?.unwrap_or_default();
        Ok(match self.form.ats {
            Ats::Greenhouse => {
                url.contains("/confirmation")
                    || re!(r"(?i)thank you for applying").is_match(&self.page_text().await)
            }
            Ats::Ashby => {
                self.at_css(".ashby-application-form-success-container")
                    .await?
                    .is_some()
                    || re!(
                        r"(?i)thank you for applying|application (?:was|has been) (?:successfully )?submitted"
                    )
                    .is_match(&self.page_text().await)
            }
            Ats::Lever => {
                re!(r"/thanks\b").is_match(&url)
                    || re!(r"(?i)application submitted|thanks for applying|thank you for applying")
                        .is_match(&self.page_text().await)
            }
            Ats::Workable => re!(
                r"(?i)thank you for applying|application (?:has been )?(?:submitted|received)|successfully submitted"
            )
            .is_match(&self.page_text().await),
        })
    }

    /// `wait_for_outcome(page)`.
    async fn wait_for_outcome(&self) -> Result<Submitted, Fault> {
        // `wait_for(confirm_wait) { confirmed? ... captcha? ... }`; errors while the page
        // navigates count as nothing yet.
        let deadline = Instant::now() + CONFIRM_WAIT;
        let outcome = loop {
            match self.confirmed().await {
                Ok(true) => break Some("sent"),
                Ok(false) => {
                    if self.captcha().await {
                        break Some("captcha");
                    }
                }
                Err(Fault::Other(_)) => {}
                Err(fault) => return Err(fault),
            }
            if Instant::now() >= deadline {
                break None;
            }
            tokio::time::sleep(POLL).await;
        };
        match outcome {
            Some("sent") => {
                let mut result = self.proof().await?;
                result.sent = true;
                let page_text = text::first(&text::squish(&self.page_text().await), 500);
                result
                    .confirmation
                    .insert("text".into(), Value::from(page_text));
                Ok(result)
            }
            Some(_) => Ok(Submitted::fallback("captcha")),
            None => Ok(Submitted::fallback("timeout")),
        }
    }

    /// `proof(page)`: a full-page JPEG, or the viewport when that is over the proof cap.
    async fn proof(&self) -> Result<Submitted, Fault> {
        let shot = |full: bool| {
            ScreenshotParams::builder()
                .format(CaptureScreenshotFormat::Jpeg)
                .quality(60)
                .full_page(full)
                .build()
        };
        let mut bytes = self.page.screenshot(shot(true)).await?;
        if bytes.len() > PROOF_MAX {
            bytes = self.page.screenshot(shot(false)).await?;
        }
        let url = self.page.url().await?.map_or(Value::Null, Value::from);
        let mut confirmation = Map::new();
        confirmation.insert("url".into(), url);
        Ok(Submitted {
            sent: false,
            proof: Some(bytes),
            proof_type: Some("image/jpeg".into()),
            confirmation,
        })
    }
}

/// `normalize_key(key)`: no trailing `[]`, `nil` when blank.
fn normalize_key(key: &str) -> Option<String> {
    let key = key.strip_suffix("[]").unwrap_or(key);
    text::presence(key).map(str::to_string)
}

/// `cv_filename`: the stored PDF's name without path or odd characters, else `CV.pdf`.
pub fn cv_filename(stored: &str) -> String {
    let base = stored.rsplit('/').next().unwrap_or("");
    let kept: String = base
        .chars()
        .filter(|c| c.is_alphabetic() || c.is_numeric() || matches!(c, ' ' | '.' | '_' | '-'))
        .collect();
    let name = text::squish(&kept);
    match name.strip_suffix(".pdf") {
        Some(stem) if !text::blank(stem) => name,
        _ => "CV.pdf".into(),
    }
}

/// `form_url` of each submitter.
pub fn form_url(ats: Ats, posting: &super::questions::PostingRef<'_>) -> String {
    match ats {
        Ats::Greenhouse => format!(
            "https://job-boards.greenhouse.io/embed/job_app?for={}&token={}",
            text::cgi_escape(posting.identifier),
            text::cgi_escape(posting.external_id)
        ),
        Ats::Ashby => format!(
            "https://jobs.ashbyhq.com/{}/{}/application",
            text::cgi_escape(posting.identifier),
            text::cgi_escape(posting.external_id)
        ),
        Ats::Lever => super::questions::lever_apply_url(posting),
        Ats::Workable => format!(
            "https://apply.workable.com/{}/j/{}/apply/",
            text::cgi_escape(posting.identifier),
            text::cgi_escape(posting.external_id)
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_the_ats_hosts_only() {
        let list = Ats::Greenhouse.allowlist();
        let allowed = |url: &str| list.iter().any(|re| re.is_match(url));
        assert!(allowed(
            "https://job-boards.greenhouse.io/embed/job_app?for=x"
        ));
        assert!(allowed("https://boards.greenhouse.io:443/x"));
        assert!(allowed("https://grnhse-use1-prod.s3.amazonaws.com/x"));
        assert!(allowed("https://www.google.com/recaptcha/api.js"));
        assert!(!allowed("https://www.google.com/search"));
        assert!(!allowed("https://greenhouse.io.evil.com/"));
        assert!(!allowed("http://boards.greenhouse.io/"));
    }

    #[test]
    fn names_the_cv_file() {
        assert_eq!(cv_filename("sara_ali_resume.pdf"), "sara_ali_resume.pdf");
        assert_eq!(cv_filename("../x/<b>.pdf"), "b.pdf");
        assert_eq!(cv_filename(".pdf"), "CV.pdf");
        assert_eq!(cv_filename("cv.doc"), "CV.pdf");
    }

    #[test]
    fn keys_fields_as_the_submitters() {
        let field = |id: &str, name: &str, kind: &str| {
            json!({"id": id, "name": name, "type": kind})
                .as_object()
                .unwrap()
                .clone()
        };
        assert_eq!(
            Ats::Greenhouse.field_key(&field("first_name", "x", "text")),
            "first_name"
        );
        assert_eq!(
            Ats::Greenhouse.field_key(&field("q[]_1", "q[]", "checkbox")),
            "q[]"
        );
        assert_eq!(Ats::Lever.field_key(&field("a", "", "text")), "a");
        assert_eq!(normalize_key("q[]"), Some("q".into()));
        assert_eq!(css(r#"a"b\c"#), r#"a\"b\\c"#);
    }
}

/// Headless Chromium on local copies of each ATS form (test/fixtures/files/ats_forms, as Rails'
/// browser_fill_test): each form submits (GET) to its confirmation page, so the confirmation URL
/// carries what was filled. Chromium at `CHROMIUM_PATH`, else Playwright's under /opt/pw-browsers,
/// else the system's Chrome (GitHub's runners have one); skipped when there is none, except on CI.
#[cfg(test)]
mod fill_tests {
    use super::*;
    use crate::worker::apply::questions;

    const P: &str = "8c1d2e3f-aaaa-4bbb-8ccc-00000000000";

    fn forms() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test/fixtures/files/ats_forms")
    }

    fn chromium() -> Option<PathBuf> {
        if let Some(path) = std::env::var_os("CHROMIUM_PATH") {
            return Some(PathBuf::from(path));
        }
        let mut found: Vec<PathBuf> = std::fs::read_dir("/opt/pw-browsers")
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path().join("chrome-linux64/chrome"))
            .filter(|p| p.is_file())
            .collect();
        found.sort();
        let found = found.pop().or_else(|| {
            [
                "/usr/bin/google-chrome",
                "/usr/bin/chromium",
                "/usr/bin/chromium-browser",
            ]
            .into_iter()
            .map(PathBuf::from)
            .find(|p| p.is_file())
        });
        assert!(
            found.is_some() || std::env::var_os("CI").is_none(),
            "no Chromium on CI: set CHROMIUM_PATH"
        );
        found
    }

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(forms().join(name)).unwrap()
    }

    /// Runs the submitter on the local form: the submitted fields, each name with all its values.
    async fn fill(
        ats: Ats,
        name: &str,
        questions: Vec<Map<String, Value>>,
        answers: Value,
    ) -> Option<Vec<(String, String)>> {
        let chromium = chromium()?;
        let dir = std::fs::canonicalize(forms()).unwrap();
        let form = Form {
            ats,
            form_url: format!("file://{}/{name}_form.html", dir.display()),
            questions: questions.iter().map(Question::normalize).collect(),
            answers: answers.as_object().unwrap().clone(),
            cv_pdf: b"%PDF-1.4 tailored".to_vec(),
            cv_document_name: "cv.pdf".into(),
            dry_run: false,
            chromium: Some(chromium),
            board: Some(format!("file://{}", dir.display())),
        };
        let clicker = Clicker {
            db: None,
            application_id: 0,
        };
        let result = submit_with(&form, &clicker)
            .await
            .unwrap_or_else(|_| panic!("{name}: the run stopped"));
        assert!(
            result.sent,
            "{name}: expected a confirmed send, got {:?}",
            result.error_code()
        );
        assert_eq!(result.proof_type.as_deref(), Some("image/jpeg"));
        assert!(result.proof.as_ref().unwrap().starts_with(&[0xFF, 0xD8]));
        let url = result.confirmation["url"].as_str().unwrap().to_string();
        assert!(url.contains(&format!("{name}_confirmation.html")), "{url}");
        let url = reqwest::Url::parse(&url).unwrap();
        Some(
            url.query_pairs()
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect(),
        )
    }

    fn values(filled: &[(String, String)], key: &str) -> Vec<String> {
        filled
            .iter()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
            .collect()
    }

    fn one(filled: &[(String, String)], key: &str) -> String {
        values(filled, key).join(",")
    }

    #[tokio::test]
    async fn greenhouse() {
        let data: Value = serde_json::from_str(&fixture("greenhouse_questions.json")).unwrap();
        let answers = json!({"first_name": "Sara", "last_name": "Ali", "email": "sara@example.com",
            "phone": "+966 500000000", "resume": "cv_pdf", "question_30001": "https://www.linkedin.com/in/sara",
            "question_30002": "Yes", "question_30003[]": ["Jira", "SQL"], "question_30004": "Line one\nLine two"});
        let Some(filled) = fill(
            Ats::Greenhouse,
            "greenhouse",
            questions::greenhouse_questions(&data),
            answers,
        )
        .await
        else {
            return;
        };
        for (key, want) in [
            ("first_name", "Sara"),
            ("last_name", "Ali"),
            ("email", "sara@example.com"),
            ("phone", "+966 500000000"),
            ("question_30001", "https://www.linkedin.com/in/sara"),
            ("question_30002", "Yes"),
            ("question_30004", "Line one\r\nLine two"),
            ("resume", "cv.pdf"),
            ("cover_letter", ""),
            ("gender", ""),
        ] {
            assert_eq!(one(&filled, key), want, "{key}");
        }
        assert_eq!(values(&filled, "question_30003[]"), ["11", "13"]);
    }

    #[tokio::test]
    async fn ashby() {
        let data: Value = serde_json::from_str(&fixture("ashby_questions.json")).unwrap();
        let answers = json!({"_systemfield_name": "Sara Ali", "_systemfield_email": "sara@example.com",
            "_systemfield_resume": "cv_pdf", format!("{P}5"): "https://www.linkedin.com/in/sara",
            format!("{P}6"): "No", format!("{P}7"): "1 month", format!("{P}9"): "6"});
        let Some(filled) = fill(
            Ats::Ashby,
            "ashby",
            questions::ashby_questions(&data),
            answers,
        )
        .await
        else {
            return;
        };
        for (key, want) in [
            ("_systemfield_name".to_string(), "Sara Ali"),
            ("_systemfield_email".into(), "sara@example.com"),
            ("_systemfield_resume".into(), "cv.pdf"),
            (format!("{P}5"), "https://www.linkedin.com/in/sara"),
            (format!("{P}6"), "No"),
            (format!("{P}7"), "1m"),
            (format!("{P}9"), "6"),
        ] {
            assert_eq!(one(&filled, &key), want, "{key}");
        }
    }

    #[tokio::test]
    async fn lever() {
        let answers = json!({"resume": "cv_pdf", "name": "Sara Ali", "email": "sara@example.com",
            "urls[LinkedIn]": "https://www.linkedin.com/in/sara", "cards[5a7b9c][field0]": "Yes",
            "cards[5a7b9c][field1]": ["Paid social", "Events"]});
        let Some(filled) = fill(
            Ats::Lever,
            "lever",
            questions::lever_questions(&fixture("lever_form.html")),
            answers,
        )
        .await
        else {
            return;
        };
        for (key, want) in [
            ("name", "Sara Ali"),
            ("email", "sara@example.com"),
            ("resume", "cv.pdf"),
            ("urls[LinkedIn]", "https://www.linkedin.com/in/sara"),
            ("cards[5a7b9c][field0]", "Yes"),
            ("eeo[gender]", ""),
        ] {
            assert_eq!(one(&filled, key), want, "{key}");
        }
        assert_eq!(
            values(&filled, "cards[5a7b9c][field1]"),
            ["Paid social", "Events"]
        );
    }

    #[tokio::test]
    async fn workable() {
        let data: Value = serde_json::from_str(&fixture("workable_questions.json")).unwrap();
        let answers = json!({"firstname": "Sara", "lastname": "Ali", "email": "sara@example.com",
            "resume": "cv_pdf", "QA_6170001": "Yes", "QA_6170002": "Jeddah", "QA_6170003": ["Arabic", "English"]});
        let Some(filled) = fill(
            Ats::Workable,
            "workable",
            questions::workable_questions(&data),
            answers,
        )
        .await
        else {
            return;
        };
        for (key, want) in [
            ("firstname", "Sara"),
            ("lastname", "Ali"),
            ("email", "sara@example.com"),
            ("resume", "cv.pdf"),
            ("QA_6170001", "true"),
            ("QA_6170002", "2"),
        ] {
            assert_eq!(one(&filled, key), want, "{key}");
        }
        assert_eq!(values(&filled, "QA_6170003"), ["1", "2"]);
    }
}
