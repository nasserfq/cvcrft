//! `Submitters::<Ats>.questions(posting)`: an apply form's questions read over HTTP before any
//! browser starts, as Greenhouse's Job Board API, Ashby's GraphQL, Lever's HTML and Workable's
//! form JSON give them. A non-2xx answer or a body that is not JSON raises `QuestionsError`.

use std::sync::LazyLock;

use regex::Regex;
use scraper::{ElementRef, Html, Selector};
use serde_json::{Value, json};

use super::Apply;
use super::text;
use crate::worker::Failure;

/// Regexes used inside loops, compiled once (clippy's regex-in-loop).
static ASHBY_EEO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)eeo|voluntary|demographic|diversity").expect("regex"));
static REQUIRED_MARK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[✱*]").expect("regex"));
static SELECT_PROMPT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\Aselect\b").expect("regex"));
static LEVER_EEO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)eeo|voluntary|diversity").expect("regex"));

/// A question hash: `{"id", "label", "type", "options", "required", "section"}`.
pub type Question = serde_json::Map<String, Value>;

pub const QUESTION_TYPES: &[&str] = &[
    "text", "textarea", "select", "radio", "checkbox", "file", "email", "tel", "url", "number",
];

/// What the question readers need of the posting.
pub struct PostingRef<'a> {
    pub identifier: &'a str,
    pub site: Option<&'a str>,
    pub external_id: &'a str,
    pub apply_url: &'a str,
}

/// `Base.question(id:, label:, type:, required:, options:, section:)`.
fn question(
    id: &Value,
    label: &Value,
    kind: &str,
    required: bool,
    options: Vec<Value>,
    section: &str,
) -> Question {
    let options: Vec<Value> = options
        .iter()
        .map(text::to_s)
        .filter(|o| !text::blank(o))
        .map(Value::from)
        .collect();
    let mut q = Question::new();
    q.insert("id".into(), Value::from(text::to_s(id)));
    q.insert(
        "label".into(),
        Value::from(text::squish(&text::to_s(label))),
    );
    q.insert("type".into(), Value::from(kind));
    q.insert("options".into(), Value::Array(options));
    q.insert("required".into(), Value::Bool(required));
    q.insert("section".into(), Value::from(section));
    q
}

fn host_of(url: &str) -> String {
    text::uri_host(url).ok().flatten().unwrap_or_default()
}

fn questions_error(message: String) -> Failure {
    Failure::new("JobApplications::Submitters::Base::QuestionsError", message)
}

async fn request(
    apply: &Apply,
    method: reqwest::Method,
    url: &str,
    accept: &str,
    body: Option<Value>,
) -> Result<String, Failure> {
    let (status, text) = apply
        .request(method, url, accept, body.map(|b| b.to_string()))
        .await?;
    if !(200..300).contains(&status) {
        return Err(questions_error(format!("{}: HTTP {status}", host_of(url))));
    }
    Ok(text)
}

fn parse_json(body: &str, url: &str) -> Result<Value, Failure> {
    serde_json::from_str(body).map_err(|e| {
        questions_error(format!(
            "{}: bad JSON ({})",
            host_of(url),
            text::first(&e.to_string(), 80)
        ))
    })
}

/// The questions of a browser application's form, by ATS; `None` for an ATS with no submitter.
pub async fn questions(
    apply: &Apply,
    ats: &str,
    posting: &PostingRef<'_>,
) -> Result<Option<Vec<Question>>, Failure> {
    Ok(Some(match ats {
        "greenhouse" => greenhouse(apply, posting).await?,
        "ashby" => ashby(apply, posting).await?,
        "lever" => lever(apply, posting).await?,
        "workable" => workable(apply, posting).await?,
        _ => return Ok(None),
    }))
}

async fn greenhouse(apply: &Apply, posting: &PostingRef<'_>) -> Result<Vec<Question>, Failure> {
    let url = format!(
        "https://boards-api.greenhouse.io/v1/boards/{}/jobs/{}?questions=true",
        text::cgi_escape(posting.identifier),
        text::cgi_escape(posting.external_id)
    );
    let data = parse_json(
        &request(apply, reqwest::Method::GET, &url, "application/json", None).await?,
        &url,
    )?;
    Ok(greenhouse_questions(&data))
}

/// The questions of Greenhouse's job JSON (`?questions=true`).
pub fn greenhouse_questions(data: &Value) -> Vec<Question> {
    let mut main = text::array(&data["questions"]);
    main.extend(text::array(&data["location_questions"]));
    let eeo: Vec<Value> = text::array(&data["compliance"])
        .iter()
        .flat_map(|group| text::array(&group["questions"]))
        .collect();
    let types = |t: &str| match t {
        "input_text" => Some("text"),
        "textarea" => Some("textarea"),
        "input_file" => Some("file"),
        "multi_value_single_select" => Some("select"),
        "multi_value_multi_select" => Some("checkbox"),
        _ => None,
    };
    let from_api = |raw: &Value, section: &str| -> Option<Question> {
        let fields: Vec<Value> = text::array(&raw["fields"])
            .into_iter()
            .filter(|f| f["type"] != "input_hidden")
            .collect();
        let field = fields
            .iter()
            .find(|f| f["type"] == "input_file")
            .or(fields.first())?;
        let base = types(field["type"].as_str()?)?;
        let kind = match field["name"].as_str() {
            Some("email") => "email",
            Some("phone") => "tel",
            _ => base,
        };
        let options = text::array(&field["values"])
            .iter()
            .map(|v| v["label"].clone())
            .collect();
        Some(question(
            &field["name"],
            &raw["label"],
            kind,
            text::truthy(&raw["required"]),
            options,
            section,
        ))
    };
    let mut out: Vec<Question> = main.iter().filter_map(|q| from_api(q, "main")).collect();
    out.extend(eeo.iter().filter_map(|q| from_api(q, "eeo")));
    for raw in text::array(&data["demographic_questions"]["questions"]) {
        let kind = if raw["type"] == "multi_value_multi_select" {
            "checkbox"
        } else {
            "select"
        };
        let options = text::array(&raw["answer_options"])
            .iter()
            .map(|o| o["label"].clone())
            .collect();
        out.push(question(
            &Value::from(format!("demographic_{}", text::to_s(&raw["id"]))),
            &raw["label"],
            kind,
            text::truthy(&raw["required"]),
            options,
            "eeo",
        ));
    }
    out
}

const ASHBY_QUERY: &str = "query ApiJobPosting($organizationHostedJobsPageName: String!, $jobPostingId: String!) {\n  jobPosting(organizationHostedJobsPageName: $organizationHostedJobsPageName, jobPostingId: $jobPostingId) {\n    id\n    title\n    applicationForm {\n      sections { title fieldEntries { ... on FormFieldEntry { id field isRequired } } }\n    }\n  }\n}\n";

async fn ashby(apply: &Apply, posting: &PostingRef<'_>) -> Result<Vec<Question>, Failure> {
    let url = "https://jobs.ashbyhq.com/api/non-user-graphql?op=ApiJobPosting";
    let body = json!({
        "operationName": "ApiJobPosting",
        "query": ASHBY_QUERY,
        "variables": {"organizationHostedJobsPageName": posting.identifier, "jobPostingId": posting.external_id},
    });
    let data = parse_json(
        &request(
            apply,
            reqwest::Method::POST,
            url,
            "application/json",
            Some(body),
        )
        .await?,
        url,
    )?;
    Ok(ashby_questions(&data))
}

/// The questions of Ashby's `ApiJobPosting` answer.
pub fn ashby_questions(data: &Value) -> Vec<Question> {
    let types = |t: &str| match t {
        "String" | "Date" | "Location" => Some("text"),
        "Email" => Some("email"),
        "Phone" => Some("tel"),
        "LongText" => Some("textarea"),
        "File" => Some("file"),
        "Number" => Some("number"),
        "Boolean" => Some("radio"),
        "ValueSelect" => Some("select"),
        "MultiValueSelect" => Some("checkbox"),
        "SocialLink" | "Url" => Some("url"),
        _ => None,
    };
    let sections = text::array(&data["data"]["jobPosting"]["applicationForm"]["sections"]);
    let mut out = Vec::new();
    for section in sections {
        let eeo = ASHBY_EEO.is_match(&text::to_s(&section["title"]));
        for entry in text::array(&section["fieldEntries"]) {
            let field = &entry["field"];
            if !field.is_object() || !text::value_present(&field["path"]) {
                continue;
            }
            let Some(kind) = field["type"].as_str().and_then(types) else {
                continue;
            };
            let required = match entry.as_object().and_then(|e| e.get("isRequired")) {
                Some(value) => text::truthy(value),
                None => !text::truthy(&field["isNullable"]),
            };
            let options = if field["type"] == "Boolean" {
                vec![json!("Yes"), json!("No")]
            } else {
                text::array(&field["selectableValues"])
                    .iter()
                    .map(|v| v["label"].clone())
                    .collect()
            };
            let section = if text::to_s(&field["path"]).contains("eeoc") || eeo {
                "eeo"
            } else {
                "main"
            };
            out.push(question(
                &field["path"],
                &field["title"],
                kind,
                required,
                options,
                section,
            ));
        }
    }
    out
}

/// `Lever.apply_url(posting)`.
pub fn lever_apply_url(posting: &PostingRef<'_>) -> String {
    let url = posting.apply_url;
    match text::uri_host(url) {
        Ok(Some(host)) if host == "jobs.lever.co" && url.ends_with("/apply") => url.to_string(),
        Ok(_) => {
            let site = text::present(posting.site).unwrap_or(posting.identifier);
            format!(
                "https://jobs.lever.co/{}/{}/apply",
                text::cgi_escape(site),
                text::cgi_escape(posting.external_id)
            )
        }
        Err(()) => format!(
            "https://jobs.lever.co/{}/{}/apply",
            text::cgi_escape(posting.identifier),
            text::cgi_escape(posting.external_id)
        ),
    }
}

async fn lever(apply: &Apply, posting: &PostingRef<'_>) -> Result<Vec<Question>, Failure> {
    let html = request(
        apply,
        reqwest::Method::GET,
        &lever_apply_url(posting),
        "text/html",
        None,
    )
    .await?;
    Ok(lever_questions(&html))
}

/// Lever's questions from its apply page's HTML.
pub fn lever_questions(html: &str) -> Vec<Question> {
    let doc = Html::parse_document(html);
    let sel = |s: &str| Selector::parse(s).expect("selector");
    let form = doc
        .select(&sel("form#application-form, form"))
        .next()
        .unwrap_or_else(|| doc.root_element());
    let inputs_sel =
        sel("input:not([type=hidden]):not([type=submit]):not([type=button]), textarea, select");
    let mut out: Vec<Question> = Vec::new();
    for node in form.select(&sel(".application-question")) {
        let inputs: Vec<ElementRef> = node.select(&inputs_sel).collect();
        let Some(input) = inputs.first() else {
            continue;
        };
        let Some(name) = input.value().attr("name").filter(|n| !text::blank(n)) else {
            continue;
        };
        let label_node = node
            .select(&sel(".application-label"))
            .next()
            .or_else(|| node.select(&sel("label")).next())
            .unwrap_or(node);
        let label_text: String = label_node.text().collect();
        let label = REQUIRED_MARK.replace_all(&label_text, " ").into_owned();
        let required = node.select(&sel(".required")).next().is_some()
            || inputs.iter().any(|i| i.value().attr("required").is_some());
        let tag = input.value().name();
        let kind = match tag {
            "textarea" => "textarea".to_string(),
            "select" => "select".to_string(),
            _ => {
                let t = input.value().attr("type").unwrap_or("").to_lowercase();
                if QUESTION_TYPES.contains(&t.as_str()) {
                    t
                } else {
                    "text".into()
                }
            }
        };
        let input_type = input.value().attr("type").unwrap_or("");
        let options: Vec<Value> = if tag == "select" {
            input
                .select(&sel("option"))
                .map(|o| text::squish(&o.text().collect::<String>()))
                .filter(|t| !text::blank(t) && !SELECT_PROMPT.is_match(t))
                .map(Value::from)
                .collect()
        } else if matches!(input_type, "radio" | "checkbox") {
            inputs
                .iter()
                .map(|i| match i.parent().and_then(ElementRef::wrap) {
                    Some(parent) if parent.value().name() == "label" => {
                        text::squish(&parent.text().collect::<String>())
                    }
                    _ => i.value().attr("value").unwrap_or("").to_string(),
                })
                .filter(|t| !text::blank(t))
                .map(Value::from)
                .collect()
        } else {
            Vec::new()
        };
        let section = if name.starts_with("eeo[") {
            "eeo"
        } else {
            "main"
        };
        let q = question(
            &Value::from(name),
            &Value::from(label),
            &kind,
            required,
            options,
            section,
        );
        if !out.iter().any(|o| o["id"] == q["id"]) {
            out.push(q);
        }
    }
    out
}

async fn workable(apply: &Apply, posting: &PostingRef<'_>) -> Result<Vec<Question>, Failure> {
    let url = format!(
        "https://apply.workable.com/api/v1/accounts/{}/jobs/{}/form",
        text::cgi_escape(posting.identifier),
        text::cgi_escape(posting.external_id)
    );
    let data = parse_json(
        &request(apply, reqwest::Method::GET, &url, "application/json", None).await?,
        &url,
    )?;
    Ok(workable_questions(&data))
}

/// Workable's questions from its form JSON.
pub fn workable_questions(data: &Value) -> Vec<Question> {
    let sections = match data {
        Value::Object(map) => match map.get("sections") {
            Some(s) if text::truthy(s) => text::array(s),
            _ => vec![data.clone()],
        },
        other => text::array(other),
    };
    let types = |t: &str| match t {
        "text" | "string" | "short_text" | "date" => Some("text"),
        "paragraph" | "free_text" | "textarea" | "long_text" => Some("textarea"),
        "email" => Some("email"),
        "phone" => Some("tel"),
        "file" => Some("file"),
        "boolean" => Some("radio"),
        "dropdown" => Some("select"),
        "number" | "numeric" | "decimal" => Some("number"),
        "url" => Some("url"),
        "multiple" | "multiple_choice" => Some("checkbox"),
        _ => None,
    };
    let mut out = Vec::new();
    for section in sections {
        let eeo = LEVER_EEO.is_match(&text::to_s(&section["name"]));
        for field in text::array(&section["fields"]) {
            let Some(mut kind) = types(&text::to_s(&field["type"])) else {
                continue;
            };
            if !text::value_present(&field["id"]) {
                continue;
            }
            if kind == "checkbox" && text::truthy(&field["singleOption"]) {
                kind = "radio";
            }
            let options = if field["type"] == "boolean" {
                vec![json!("Yes"), json!("No")]
            } else {
                let choices = if text::truthy(&field["choices"]) {
                    &field["choices"]
                } else {
                    &field["options"]
                };
                text::array(choices)
                    .iter()
                    .map(|c| match c {
                        Value::Object(_) => {
                            if text::truthy(&c["body"]) {
                                c["body"].clone()
                            } else if text::truthy(&c["name"]) {
                                c["name"].clone()
                            } else {
                                c["label"].clone()
                            }
                        }
                        other => other.clone(),
                    })
                    .collect()
            };
            out.push(question(
                &field["id"],
                &field["label"],
                kind,
                text::truthy(&field["required"]),
                options,
                if eeo { "eeo" } else { "main" },
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> String {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        std::fs::read_to_string(root.join("test/fixtures/files/ats_forms").join(name)).unwrap()
    }

    #[test]
    fn reads_lever_forms() {
        let questions = lever_questions(&fixture("lever_form.html"));
        let ids: Vec<&str> = questions
            .iter()
            .map(|q| q["id"].as_str().unwrap())
            .collect();
        assert!(ids.contains(&"resume"));
        assert!(ids.contains(&"name"));
        let eeo = questions.iter().find(|q| q["id"] == "eeo[gender]").unwrap();
        assert_eq!(eeo["section"], "eeo");
        let cards = questions
            .iter()
            .find(|q| q["id"] == "cards[5a7b9c][field1]")
            .unwrap();
        assert_eq!(cards["type"], "checkbox");
        assert!(
            cards["options"]
                .as_array()
                .unwrap()
                .contains(&json!("Events"))
        );
    }

    #[test]
    fn reads_workable_forms() {
        let data: Value = serde_json::from_str(&fixture("workable_questions.json")).unwrap();
        let questions = workable_questions(&data);
        assert!(
            questions
                .iter()
                .any(|q| q["id"] == "QA_6170001" && q["type"] == "radio")
        );
    }

    #[test]
    fn builds_lever_apply_urls() {
        let posting = PostingRef {
            identifier: "acme",
            site: None,
            external_id: "job 1",
            apply_url: "https://jobs.lever.co/acme/x/apply",
        };
        assert_eq!(
            lever_apply_url(&posting),
            "https://jobs.lever.co/acme/x/apply"
        );
        let posting = PostingRef {
            apply_url: "https://acme.com/careers",
            ..posting
        };
        assert_eq!(
            lever_apply_url(&posting),
            "https://jobs.lever.co/acme/job+1/apply"
        );
    }
}
