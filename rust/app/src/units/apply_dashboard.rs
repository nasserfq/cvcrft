//! Seera Apply's dashboard once the preferences are `ready?` (`units::my_jobs` serves its first
//! two states): `DashboardController#show`'s `load_tracker`, the shown matches and their count, as
//! packs/job_applications/app/views/job_applications/dashboard/ prints them (`_tracker`,
//! `_application_card`, `_question_field`, `_match_row`).
//!
//! The queries are the controller's: the profile (`Profile.find_by`), the applications counted by
//! status and summed per tab (`TABS`), the tab (`params[:tab]` when it names one, else the first of
//! `DEFAULT_TABS` then `TABS` with any, else `queued`), that tab's applications newest first with
//! their posting and employer (`LIMIT` 100), the kinds of documents each has, and `Match.shown`
//! (score at least `MIN_SCORE`, posting not closed) counted and listed best first.
//!
//! What a row holds that the view would print in a way Rust does not (a city with no name in the
//! locale, an error code or hold with no text, a question id Ruby's `parameterize` transliterates,
//! an answer or option that is a float, a list in a hash) leaves the page to Rails: `None`.

use std::collections::HashMap;

use serde_json::Value as Json;
use sqlx::PgPool;

use super::html::Visit;
use super::html::views::Views;

/// `DashboardController::LIMIT`.
const LIMIT: i64 = 100;

/// `DashboardController::TABS`, in order.
const TABS: [(&str, &[&str]); 5] = [
    ("queued", &["preparing", "queued", "sending"]),
    ("approval", &["needs_approval"]),
    ("answer", &["needs_answer"]),
    ("sent", &["sent"]),
    ("failed", &["failed_fallback"]),
];

/// `DashboardController::DEFAULT_TABS`.
const DEFAULT_TABS: [&str; 3] = ["answer", "approval", "queued"];

/// `_tracker`'s `dots`, in the switch's order.
const STATES: [(&str, &str); 3] = [
    ("on", "var(--sr-ok)"),
    ("paused", "var(--sr-warn)"),
    ("off", "var(--sr-ink-3)"),
];

/// `[0.06 * index, 0.36].min.round(2)`, as Ruby prints the float.
const DELAYS: [&str; 7] = ["0.0", "0.06", "0.12", "0.18", "0.24", "0.3", "0.36"];

const PROFILE_SQL: &str = "SELECT \"state\", \"consent_version\", \"consented_at\" IS NOT NULL \
     FROM \"apply_profiles\" WHERE \"apply_profiles\".\"user_id\" = $1 LIMIT 1";

const COUNTS_SQL: &str = "SELECT \"status\", COUNT(*) FROM \"apply_applications\" \
     WHERE \"apply_applications\".\"user_id\" = $1 GROUP BY \"status\"";

const APPLICATIONS_SQL: &str = "SELECT a.\"id\", a.\"status\", a.\"hold\", a.\"error_code\", \
     a.\"questions\"::text, a.\"answers\"::text, a.\"missing\"::text, \
     to_char(a.\"sent_at\" AT TIME ZONE 'UTC' AT TIME ZONE $3, 'YYYY-MM-DD'), \
     p.\"title\", p.\"url\", p.\"apply_url\", e.\"name\" \
     FROM \"apply_applications\" a \
     JOIN \"apply_postings\" p ON p.\"id\" = a.\"posting_id\" \
     JOIN \"apply_employers\" e ON e.\"id\" = p.\"employer_id\" \
     WHERE a.\"user_id\" = $1 AND a.\"status\" = ANY($2) \
     ORDER BY a.\"updated_at\" DESC, a.\"id\" DESC LIMIT $4";

const DOCUMENTS_SQL: &str = "SELECT \"application_id\", \"kind\" FROM \"apply_documents\" \
     WHERE \"apply_documents\".\"application_id\" = ANY($1)";

const MATCH_COUNT_SQL: &str = "SELECT COUNT(*) FROM \"apply_matches\" \
     INNER JOIN \"apply_postings\" ON \"apply_postings\".\"id\" = \"apply_matches\".\"posting_id\" \
     WHERE \"apply_matches\".\"score\" >= $2 AND \"apply_postings\".\"closed_at\" IS NULL \
     AND \"apply_matches\".\"user_id\" = $1";

const MATCHES_SQL: &str = "SELECT m.\"id\", m.\"score\", p.\"title\", p.\"url\", p.\"city\", \
     p.\"location\", e.\"name\" FROM \"apply_matches\" m \
     INNER JOIN \"apply_postings\" p ON p.\"id\" = m.\"posting_id\" \
     JOIN \"apply_employers\" e ON e.\"id\" = p.\"employer_id\" \
     WHERE m.\"score\" >= $2 AND p.\"closed_at\" IS NULL AND m.\"user_id\" = $1 \
     ORDER BY m.\"score\" DESC, p.\"posted_at\" DESC LIMIT $3";

type ApplicationRow = (
    i64,
    String,
    Option<String>,
    Option<String>,
    String,
    String,
    String,
    Option<String>,
    String,
    String,
    String,
    String,
);

type MatchRow = (
    i64,
    i32,
    String,
    String,
    Option<String>,
    Option<String>,
    String,
);

/// What the dashboard reads from the pack's Ruby at start.
pub struct Settings {
    /// `JobApplications::MIN_SCORE`.
    pub min_score: i32,
    /// `JobApplications::CONSENT_VERSION`.
    pub consent_version: String,
    /// `JobApplications::TIME_ZONE`.
    pub time_zone: String,
}

/// The ready dashboard's context for show.html, or `None` when Rails should answer.
pub async fn context(
    pool: &PgPool,
    settings: &Settings,
    views: &Views,
    visit: &Visit,
    user_id: i64,
    billing: bool,
) -> Option<minijinja::Value> {
    let log = |what: &str, why: sqlx::Error| {
        eprintln!("front door: {}: {what}: {why}", super::my_jobs::SWITCH);
    };
    let locale = visit.locale;
    let text = |key: &str| views.text(locale, key).ok();
    let profile: Option<(String, Option<String>, bool)> = sqlx::query_as(PROFILE_SQL)
        .bind(user_id)
        .fetch_optional(pool)
        .await
        .map_err(|why| log("the profile", why))
        .ok()?;
    let mut tracker = minijinja::context! {};
    if let Some((state, version, consented_at)) = profile {
        // `profile.consented? ? profile.state : "off"`.
        let consented =
            consented_at && version.as_deref() == Some(settings.consent_version.as_str());
        let current = if consented { state } else { "off".into() };
        let by_status: Vec<(String, i64)> = sqlx::query_as(COUNTS_SQL)
            .bind(user_id)
            .fetch_all(pool)
            .await
            .map_err(|why| log("the counts", why))
            .ok()?;
        let by_status: HashMap<String, i64> = by_status.into_iter().collect();
        let tab_counts: Vec<(&str, i64)> = TABS
            .iter()
            .map(|(name, statuses)| {
                let count = statuses
                    .iter()
                    .map(|s| by_status.get(*s).copied().unwrap_or(0));
                (*name, count.sum())
            })
            .collect();
        let count_of = |tab: &str| {
            tab_counts
                .iter()
                .find(|(name, _)| *name == tab)
                .map_or(0, |(_, count)| *count)
        };
        let tab = match visit.param("tab").flatten() {
            Some(tab) if TABS.iter().any(|(name, _)| *name == tab) => tab.to_string(),
            _ => DEFAULT_TABS
                .iter()
                .chain(TABS.iter().map(|(name, _)| name))
                .find(|tab| count_of(tab) > 0)
                .map_or("queued", |tab| *tab)
                .to_string(),
        };
        let statuses: Vec<String> = TABS
            .iter()
            .find(|(name, _)| *name == tab)
            .map(|(_, statuses)| statuses.iter().map(|s| (*s).to_string()).collect())
            .unwrap_or_default();
        let rows: Vec<ApplicationRow> = sqlx::query_as(APPLICATIONS_SQL)
            .bind(user_id)
            .bind(&statuses)
            .bind(&settings.time_zone)
            .bind(LIMIT)
            .fetch_all(pool)
            .await
            .map_err(|why| log("the applications", why))
            .ok()?;
        let ids: Vec<i64> = rows.iter().map(|row| row.0).collect();
        let documents: Vec<(i64, String)> = sqlx::query_as(DOCUMENTS_SQL)
            .bind(&ids)
            .fetch_all(pool)
            .await
            .map_err(|why| log("the documents", why))
            .ok()?;
        let mut applications = Vec::with_capacity(rows.len());
        for (index, row) in rows.into_iter().enumerate() {
            let kinds: Vec<&str> = documents
                .iter()
                .filter(|(id, _)| *id == row.0)
                .map(|(_, kind)| kind.as_str())
                .collect();
            applications.push(card(visit, &text, row, &kinds, index, billing)?);
        }
        let states: Vec<minijinja::Value> = STATES
            .iter()
            .map(|(name, dot)| {
                minijinja::context! {
                    name,
                    dot,
                    token => visit.form_token("/my-jobs/sending", "patch"),
                }
            })
            .collect();
        tracker = minijinja::context! {
            profile => minijinja::context! { current },
            states,
            tab_counts,
            tab,
            applications,
        };
    }
    let count: i64 = sqlx::query_scalar(MATCH_COUNT_SQL)
        .bind(user_id)
        .bind(settings.min_score)
        .fetch_one(pool)
        .await
        .map_err(|why| log("the match count", why))
        .ok()?;
    let rows: Vec<MatchRow> = sqlx::query_as(MATCHES_SQL)
        .bind(user_id)
        .bind(settings.min_score)
        .bind(LIMIT)
        .fetch_all(pool)
        .await
        .map_err(|why| log("the matches", why))
        .ok()?;
    let mut matches = Vec::with_capacity(rows.len());
    for (index, (id, score, title, url, city, location, employer)) in rows.into_iter().enumerate() {
        // `posting.city ? t("seera_apply.cities.#{posting.city}") : posting.location`.
        let place = match city {
            Some(city) => Some(text(&format!("seera_apply.cities.{city}"))?),
            None => location,
        };
        matches.push(minijinja::context! {
            id,
            score,
            title,
            url,
            employer,
            place => place.filter(|place| !super::app_page::blank(place)),
            bar => (i64::from(score) * 10).clamp(0, 100),
            delay => DELAYS[index.min(DELAYS.len() - 1)],
        });
    }
    Some(minijinja::context! {
        ready => true,
        count,
        matches,
        ..tracker
    })
}

/// One application as `_application_card` prints it.
fn card(
    visit: &Visit,
    text: &impl Fn(&str) -> Option<String>,
    row: ApplicationRow,
    kinds: &[&str],
    index: usize,
    billing: bool,
) -> Option<minijinja::Value> {
    let (
        id,
        status,
        hold,
        error_code,
        questions,
        answers,
        missing,
        sent_at,
        title,
        url,
        apply_url,
        employer,
    ) = row;
    let questions: Json = serde_json::from_str(&questions).ok()?;
    let answers: Json = serde_json::from_str(&answers).ok()?;
    let missing: Json = serde_json::from_str(&missing).ok()?;
    let questions = questions.as_array().cloned().unwrap_or_default();
    let (chip, tone) = if status == "failed_fallback" {
        let code = error_code.as_deref().unwrap_or("send_error");
        (Some(text(&format!("seera_apply.errors.{code}"))?), "err")
    } else if status == "queued"
        && let Some(hold) = &hold
    {
        (Some(text(&format!("seera_apply.hold.{hold}"))?), "warn")
    } else if ["preparing", "queued", "sending"].contains(&status.as_str()) {
        (Some(text(&format!("seera_apply.status.{status}"))?), "neu")
    } else {
        (None, "")
    };
    let chip_link =
        hold.as_deref() == Some("no_credits") && status == "queued" && billing && chip.is_some();
    let chip = chip.map(|text| minijinja::context! { text, tone });
    // `posting.apply_url.presence || posting.url`.
    let open_url = if super::app_page::blank(&apply_url) {
        url
    } else {
        apply_url
    };
    let path = format!("/my-jobs/applications/{id}");
    let mut answered = Vec::new();
    let mut fields = Vec::new();
    match status.as_str() {
        "needs_approval" => {
            for question in &questions {
                let key = ruby_to_s(question.get("id").unwrap_or(&Json::Null))?;
                let answer = answers.get(&key).unwrap_or(&Json::Null);
                if !present(answer) {
                    continue;
                }
                answered.push(minijinja::context! {
                    label => ruby_to_s(question.get("label").unwrap_or(&Json::Null))?,
                    value => answer_text(question, answer)?,
                });
            }
        }
        "needs_answer" => {
            for missing_id in missing.as_array().cloned().unwrap_or_default() {
                let missing_id = missing_id.as_str()?.to_string();
                let mut found = None;
                for question in &questions {
                    if ruby_to_s(question.get("id").unwrap_or(&Json::Null))? == missing_id {
                        found = Some(question.clone());
                        break;
                    }
                }
                let question = found.unwrap_or_else(
                    || serde_json::json!({"id": missing_id, "label": missing_id, "type": "text"}),
                );
                fields.push(field(id, &question)?);
            }
        }
        _ => {}
    }
    Some(minijinja::context! {
        id,
        status,
        title,
        employer,
        chip,
        chip_link,
        cv => kinds.contains(&"cv_pdf"),
        proof => kinds.contains(&"proof"),
        approve_token => visit.form_token(&format!("{path}/approve"), "patch"),
        skip_token => visit.form_token(&format!("{path}/skip"), "patch"),
        answer_token => visit.form_token(&format!("{path}/answer"), "patch"),
        answered,
        fields,
        sent_at,
        open_url,
        delay => DELAYS[index.min(DELAYS.len() - 1)],
    })
}

/// One missing question as `_question_field` prints it.
fn field(application_id: i64, question: &Json) -> Option<minijinja::Value> {
    let get = |key: &str| question.get(key).unwrap_or(&Json::Null);
    let id = ruby_to_s(get("id"))?;
    let kind_of = ruby_to_s(get("type"))?;
    let required = get("required") == &Json::Bool(true);
    let dom = format!("answer_{application_id}_{}", parameterize(&id)?);
    // `Array(question["options"]).map { |o| o.is_a?(Hash) ? [label || value, value || label] : [o, o] }`.
    let options: Vec<(String, String)> = match get("options") {
        Json::Null => Vec::new(),
        Json::Array(list) => list
            .iter()
            .map(|option| match option {
                Json::Object(option) => {
                    let truthy = |key: &str| {
                        option
                            .get(key)
                            .filter(|v| !matches!(v, Json::Null | Json::Bool(false)))
                    };
                    let label = truthy("label").or_else(|| truthy("value"));
                    let value = truthy("value").or_else(|| truthy("label"));
                    Some((
                        ruby_to_s(label.unwrap_or(&Json::Null))?,
                        ruby_to_s(value.unwrap_or(&Json::Null))?,
                    ))
                }
                other => {
                    let text = ruby_to_s(other)?;
                    Some((text.clone(), text))
                }
            })
            .collect::<Option<_>>()?,
        Json::Object(_) => return None,
        other => {
            let text = ruby_to_s(other)?;
            vec![(text.clone(), text)]
        }
    };
    // `question["label"].to_s.presence || id`.
    let label = Some(ruby_to_s(get("label"))?)
        .filter(|label| !super::app_page::blank(label))
        .unwrap_or_else(|| id.clone());
    let choice = kind_of == "radio" || kind_of == "checkbox";
    let kind = if choice && !options.is_empty() {
        "choices"
    } else if choice {
        "agree"
    } else if kind_of == "file" {
        "file"
    } else {
        "field"
    };
    let tag = match kind_of.as_str() {
        "select" => "select",
        "textarea" => "textarea",
        _ => "input",
    };
    let input_type = match kind_of.as_str() {
        "email" | "tel" | "url" | "number" => kind_of.as_str(),
        _ => "text",
    };
    let dir = (input_type != "text").then_some("ltr");
    Some(minijinja::context! {
        id => id.clone(),
        name => format!("answers[{id}]"),
        dom,
        required,
        options,
        label,
        kind,
        type_name => kind_of.clone(),
        tag,
        input_type,
        dir,
    })
}

/// The answers line: `Array(answer).map { |v| labels[v.to_s] || v }.join(", ")`, the labels from
/// the question's hash options (`value.to_s` to `label`).
fn answer_text(question: &Json, answer: &Json) -> Option<String> {
    let mut labels: HashMap<String, &Json> = HashMap::new();
    if let Some(Json::Array(options)) = question.get("options") {
        for option in options {
            if let Json::Object(option) = option {
                let value = ruby_to_s(option.get("value").unwrap_or(&Json::Null))?;
                labels.insert(value, option.get("label").unwrap_or(&Json::Null));
            }
        }
    } else if let Some(Json::Object(_)) = question.get("options") {
        return None;
    }
    let values: Vec<&Json> = match answer {
        Json::Array(list) => list.iter().collect(),
        Json::Object(_) => return None,
        other => vec![other],
    };
    let mut parts = Vec::with_capacity(values.len());
    for value in values {
        let key = ruby_to_s(value)?;
        let shown = match labels.get(&key) {
            Some(label) if !matches!(label, Json::Null | Json::Bool(false)) => ruby_to_s(label)?,
            _ => key,
        };
        parts.push(shown);
    }
    Some(parts.join(", "))
}

/// Ruby's `to_s` of a JSON value, where Rust spells it the same: `None` for a float, a list or a
/// hash.
fn ruby_to_s(value: &Json) -> Option<String> {
    match value {
        Json::Null => Some(String::new()),
        Json::Bool(b) => Some(b.to_string()),
        Json::String(text) => Some(text.clone()),
        Json::Number(n) if n.is_i64() || n.is_u64() => Some(n.to_string()),
        _ => None,
    }
}

/// `present?`: not nil, not false, not a blank string, not an empty list or hash.
fn present(value: &Json) -> bool {
    match value {
        Json::Null | Json::Bool(false) => false,
        Json::String(text) => !super::app_page::blank(text),
        Json::Array(list) => !list.is_empty(),
        Json::Object(map) => !map.is_empty(),
        _ => true,
    }
}

/// `parameterize(separator: "_")`: `None` for text with Latin letters `I18n.transliterate` would
/// spell in ASCII (other non-ASCII text becomes `?`, a separator).
fn parameterize(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut separated = false;
    for c in text.chars() {
        if ('\u{c0}'..='\u{24f}').contains(&c) || ('\u{1e00}'..='\u{1eff}').contains(&c) {
            return None;
        }
        if c.is_ascii_alphanumeric() || c == '-' {
            out.push(c.to_ascii_lowercase());
            separated = false;
        } else if !separated {
            // A run of anything else, `_` included, is one separator.
            out.push('_');
            separated = true;
        }
    }
    Some(out.trim_matches('_').to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parameterizes_as_rails() {
        assert_eq!(parameterize("q_text").as_deref(), Some("q_text"));
        assert_eq!(parameterize("q.email").as_deref(), Some("q_email"));
        assert_eq!(parameterize("Q Num").as_deref(), Some("q_num"));
        assert_eq!(parameterize("__a__b--c__").as_deref(), Some("a_b--c"));
        assert_eq!(parameterize("سؤال 1").as_deref(), Some("1"));
        assert_eq!(parameterize("café"), None);
        assert_eq!(parameterize("123").as_deref(), Some("123"));
    }

    #[test]
    fn joins_answers_as_the_view() {
        let question = serde_json::json!({
            "options": [{"label": "Yes", "value": "1"}, "B", {"value": 2, "label": null}]
        });
        assert_eq!(
            answer_text(&question, &serde_json::json!("1")).unwrap(),
            "Yes"
        );
        assert_eq!(
            answer_text(&question, &serde_json::json!(["1", "B", 2])).unwrap(),
            "Yes, B, 2"
        );
        assert_eq!(
            answer_text(&question, &serde_json::json!(true)).unwrap(),
            "true"
        );
        assert_eq!(answer_text(&question, &serde_json::json!(1.5)), None);
        assert!(present(&serde_json::json!("x")));
        assert!(!present(&serde_json::json!(" ")));
        assert!(!present(&serde_json::json!([])));
        assert!(!present(&serde_json::json!(false)));
        assert!(present(&serde_json::json!(0)));
    }

    #[test]
    fn reads_a_question_as_the_partial() {
        let q = serde_json::json!({
            "id": 12, "label": " ", "type": "select", "required": true,
            "options": [{"label": "A", "value": "a"}, "B", {"value": "c"}, {"label": false, "value": "d"}]
        });
        let field = field(7, &q).unwrap();
        assert_eq!(field.get_attr("dom").unwrap().to_string(), "answer_7_12");
        assert_eq!(field.get_attr("label").unwrap().to_string(), "12");
        assert_eq!(field.get_attr("kind").unwrap().to_string(), "field");
        assert_eq!(field.get_attr("tag").unwrap().to_string(), "select");
        let options: Vec<(String, String)> = serde_json::from_value(
            serde_json::to_value(field.get_attr("options").unwrap()).unwrap(),
        )
        .unwrap();
        assert_eq!(
            options,
            [
                ("A".into(), "a".into()),
                ("B".into(), "B".into()),
                ("c".into(), "c".into()),
                ("d".into(), "d".into())
            ]
        );
        let agree = field_kind(serde_json::json!({"id": "x", "type": "checkbox"}));
        assert_eq!(agree, "agree");
        let choices = field_kind(serde_json::json!({"id": "x", "type": "radio", "options": ["a"]}));
        assert_eq!(choices, "choices");
        assert_eq!(
            field_kind(serde_json::json!({"id": "x", "type": "file"})),
            "file"
        );
        assert_eq!(field_kind(serde_json::json!({"id": "x"})), "field");
    }

    fn field_kind(question: Json) -> String {
        field(1, &question)
            .unwrap()
            .get_attr("kind")
            .unwrap()
            .to_string()
    }

    /// The card as the ERB prints it: `button_to`'s form, the chip linked to credits with Billing
    /// on, the answers form with one field per missing question.
    #[test]
    fn renders_cards_as_the_partial() {
        let site = super::super::html::Site::for_tests("dashboard-not-a-secret");
        let render = |application: minijinja::Value| {
            site.views
                .render(
                    "job_applications/dashboard/_application_card.html",
                    minijinja::context! { application, locale => "en", dir => "ltr" },
                )
                .expect("the card")
        };
        let base = |status: &str| {
            minijinja::context! {
                id => 9, status, title => "Dev & Ops", employer => "Acme",
                approve_token => "A", skip_token => "S", answer_token => "N",
                answered => Vec::<minijinja::Value>::new(), fields => Vec::<minijinja::Value>::new(),
                open_url => "https://x.example/apply", delay => "0.06",
            }
        };
        let approval = render(minijinja::context! {
            cv => true,
            answered => vec![minijinja::context! { label => "Why?", value => "Yes, B" }],
            ..base("needs_approval")
        });
        assert!(approval.contains(
            "<form data-turbo=\"false\" class=\"button_to\" method=\"post\" action=\"/my-jobs/applications/9/approve\"><input type=\"hidden\" name=\"_method\" value=\"patch\" autocomplete=\"off\" /><button class="
        ));
        assert!(approval.contains("value=\"A\" autocomplete=\"off\" /></form>      <form"));
        assert!(approval.contains("href=\"/my-jobs/applications/9/cv\""));
        assert!(approval.contains("<dd class=\"m-0 break-words\" dir=\"auto\">Yes, B</dd>"));
        assert!(approval.contains("Dev &amp; Ops"));
        let queued = render(minijinja::context! {
            chip => minijinja::context! { text => "No credits", tone => "warn" },
            chip_link => true,
            ..base("queued")
        });
        assert!(queued.contains("<a class=\"sr-st warn shrink-0 min-h-[44px] underline underline-offset-4\" data-testid=\"status\" href=\"/credits\">No credits</a>"));
        let question = field(
            9,
            &serde_json::json!({"id": "q 1", "type": "email", "required": true}),
        )
        .unwrap();
        let answer =
            render(minijinja::context! { fields => vec![question], ..base("needs_answer") });
        assert!(answer.contains("<input type=\"email\" name=\"answers[q 1]\" id=\"answer_9_q_1\" required=\"required\" maxlength=\"500\" dir=\"ltr\" class=\"sr-input text-[16px]\">"));
        assert!(answer.contains("<button type=\"submit\" form=\"answer_9\""));
    }
}
