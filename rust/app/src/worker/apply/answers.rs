//! The answers a pack gives without the AI (`ProfileAnswers`), and the rules the AI's answers
//! must keep (`Answerer.askable?`, `Answerer.clean`).
//!
//! Ruby's patterns are matched against `Sensitive.normalize(label)`; `\s`, `\w` and `\d` are
//! ASCII there (written `(?-u:\s)` and `[0-9]` here), `\b` is Unicode in both.

use serde_json::{Map, Value};

use super::text::{self, re};

/// A normalized question (`PackBuilder#normalize`), in its key order.
#[derive(Debug, Clone, PartialEq)]
pub struct Question {
    pub id: String,
    pub label: String,
    pub kind: String,
    pub options: Vec<String>,
    pub required: bool,
    pub section: String,
}

impl Question {
    /// `PackBuilder#normalize`.
    pub fn normalize(raw: &Map<String, Value>) -> Self {
        let get = |k: &str| raw.get(k).cloned().unwrap_or(Value::Null);
        let kind = text::to_s(&get("type"));
        Self {
            id: text::to_s(&get("id")),
            label: text::squish(&text::to_s(&get("label"))),
            kind: if super::questions::QUESTION_TYPES.contains(&kind.as_str()) {
                kind
            } else {
                "text".into()
            },
            options: text::array(&get("options"))
                .iter()
                .map(|o| text::squish(&text::to_s(o)))
                .collect(),
            required: text::boolean_cast(&get("required")).unwrap_or(false),
            section: if text::to_s(&get("section")) == "eeo" {
                "eeo".into()
            } else {
                "main".into()
            },
        }
    }

    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("id".into(), Value::from(self.id.as_str()));
        map.insert("label".into(), Value::from(self.label.as_str()));
        map.insert("type".into(), Value::from(self.kind.as_str()));
        map.insert(
            "options".into(),
            Value::Array(
                self.options
                    .iter()
                    .map(|o| Value::from(o.as_str()))
                    .collect(),
            ),
        );
        map.insert("required".into(), Value::Bool(self.required));
        map.insert("section".into(), Value::from(self.section.as_str()));
        Value::Object(map)
    }
}

/// The profile columns the answers read.
#[derive(Debug, Clone, Default)]
pub struct Profile {
    pub id: i64,
    pub nationality: Option<String>,
    pub visa_status: Option<String>,
    pub notice_period: Option<String>,
    pub expected_salary_sar: Option<i32>,
    pub phone: Option<String>,
    pub linkedin_url: Option<String>,
    pub state: String,
    pub consent_version: Option<String>,
    pub consented: bool,
    pub saved_answers: Map<String, Value>,
}

impl Profile {
    /// `Profile#sending?`: on, with the current consent.
    pub fn sending(&self) -> bool {
        self.state == "on"
            && self.consent_version.as_deref() == Some(super::CONSENT_VERSION)
            && self.consented
    }

    /// `Profile#saved_answer(label)`.
    pub fn saved_answer(&self, label: &str) -> Value {
        self.saved_answers
            .get(&text::answer_key(label))
            .cloned()
            .unwrap_or(Value::Null)
    }
}

/// What `ProfileAnswers.match` answers.
#[derive(Debug, Clone, PartialEq)]
pub enum Known {
    Value(String),
    /// `:sensitive`: never asked of the AI.
    Sensitive,
    /// `nil`: not known here.
    Unknown,
}

pub const CV_FILE: &str = "cv_pdf";

const NOTICE_TEXT: &[(&str, &str)] = &[
    ("immediate", "Immediately"),
    ("two_weeks", "2 weeks"),
    ("one_month", "1 month"),
    ("two_months", "2 months"),
    ("three_months", "3 months"),
];

/// `ProfileAnswers::NOTICE_TEXT[period]`.
pub fn notice_text(period: Option<&str>) -> Option<&'static str> {
    let period = period?;
    NOTICE_TEXT
        .iter()
        .find(|(k, _)| *k == period)
        .map(|(_, v)| *v)
}

fn visa_text(status: Option<&str>) -> Option<&'static str> {
    match status? {
        "saudi_citizen" => Some("Saudi citizen"),
        "gcc_citizen" => Some("GCC citizen"),
        "iqama_transferable" => Some("Iqama holder (transferable)"),
        "iqama_not_transferable" => Some("Iqama holder (not transferable)"),
        "needs_sponsorship" => Some("Requires visa sponsorship"),
        _ => None,
    }
}

fn first_name(l: &str) -> bool {
    re!(r"first(?-u:\s)+name|given(?-u:\s)+name|preferred(?-u:\s)+(first(?-u:\s)+)?name|الاسم(?-u:\s)+الاول").is_match(l)
}
fn last_name(l: &str) -> bool {
    re!(r"last(?-u:\s)+name|surname|family(?-u:\s)+name|اسم(?-u:\s)+العائله|الاسم(?-u:\s)+الاخير|اسم(?-u:\s)+الاسره|اللقب").is_match(l)
}
fn full_name(l: &str) -> bool {
    re!(r"\A(your(?-u:\s)+)?(full(?-u:\s)+|legal(?-u:\s)+)?name\z|full(?-u:\s)+name|legal(?-u:\s)+name|الاسم(?-u:\s)+الكامل|\Aالاسم\z").is_match(l)
}
fn email(l: &str) -> bool {
    re!(r"e-?mail|البريد").is_match(l)
}
fn phone(l: &str) -> bool {
    re!(r"phone|mobile|telephone|\bcell\b|الجوال|جوال|الهاتف|هاتف").is_match(l)
}
fn linkedin(l: &str) -> bool {
    re!(r"linked(?-u:\s)?in|لينكد").is_match(l)
}
fn city(l: &str) -> bool {
    re!(r"\bcity\b|current(?-u:\s)+location|where(?-u:\s)+are(?-u:\s)+you(?-u:\s)+(based|located)|\Alocation\z|المدينه").is_match(l)
}
fn residence_city(l: &str) -> bool {
    re!(r"(مكان|محل|مدينه)(?-u:\s)+الاقامه").is_match(l)
}
fn residence_country(l: &str) -> bool {
    re!(r"country(?-u:\s)+of(?-u:\s)+residen|(بلد|دوله)(?-u:\s)+الاقامه|\Acountry\z|\Aالدوله\z")
        .is_match(l)
}
fn resume(l: &str) -> bool {
    re!(r"resume|\bcv\b|curriculum|السيره(?-u:\s)+الذاتيه").is_match(l)
}
fn cover_letter_label(l: &str) -> bool {
    re!(r"cover(?-u:\s)+letter|motivation(?-u:\s)+letter|خطاب(?-u:\s)+(التقديم|تعريفي|التغطيه)|رساله(?-u:\s)+(التغطيه|تعريفيه)").is_match(l)
}
fn nationality_label(l: &str) -> bool {
    re!(r"nationalit|citizenship|citizen|\bnational\b|الجنسيه|مواطن").is_match(l)
}
fn saudi(l: &str) -> bool {
    re!(r"saudi|\bksa\b|سعودي|المملكه(?-u:\s)+العربيه").is_match(l)
}
fn gcc(l: &str) -> bool {
    re!(r"\bgcc\b|gulf|الخليج").is_match(l)
}
fn visa_label(l: &str) -> bool {
    re!(r"visa|sponsor|work(?-u:\s)+permit|right(?-u:\s)+to(?-u:\s)+work|authori[sz]ed(?-u:\s)+to(?-u:\s)+work|eligib[0-9A-Za-z_]*(?-u:\s)+to(?-u:\s)+work|legally(?-u:\s)+(able|allowed|permitted|entitled)|iqama|residen(cy|ce)(?-u:\s)+permit|تاشير|كفال|اقامه|تصريح(?-u:\s)+(عمل|العمل)|يحق(?-u:\s)+لك(?-u:\s)+العمل").is_match(l)
}
fn iqama(l: &str) -> bool {
    re!(r"iqama|residen(cy|ce)(?-u:\s)+permit|اقامه").is_match(l)
}
fn sponsorship(l: &str) -> bool {
    re!(r"sponsor|require[0-9A-Za-z_]*(?-u:\s)+(a(?-u:\s)+)?(work(?-u:\s)+)?visa|need[0-9A-Za-z_]*(?-u:\s)+(a(?-u:\s)+)?(work(?-u:\s)+)?visa|كفال|رعايه").is_match(l)
}
fn transferable(l: &str) -> bool {
    re!(r"transfer|نقل").is_match(l)
}
fn authorized(l: &str) -> bool {
    re!(r"authori[sz]ed|eligib|right(?-u:\s)+to(?-u:\s)+work|legally|permit|يحق|مصرح|تصريح")
        .is_match(l)
}
fn other_country(l: &str) -> bool {
    re!(r"\buae\b|emirat|dubai|abu(?-u:\s)+dhabi|qatar|kuwait|bahrain|oman|egypt|jordan|lebanon|\busa?\b|united(?-u:\s)+states|america|\buk\b|united(?-u:\s)+kingdom|britain|england|canada|europe|\beu\b|germany|france|ireland|netherlands|australia|india|pakistan|singapore|الامارات|دبي|قطر|الكويت|البحرين|عمان|مصر|الاردن|لبنان|امريكا|الولايات(?-u:\s)+المتحده|بريطانيا|المملكه(?-u:\s)+المتحده|كندا|اوروبا").is_match(l)
}
fn notice_label(l: &str) -> bool {
    re!(r"notice(?-u:\s)+period|\bnotice\b|when(?-u:\s)+can(?-u:\s)+you(?-u:\s)+start|earliest(?-u:\s)+start|availability(?-u:\s)+to(?-u:\s)+start|available(?-u:\s)+to(?-u:\s)+start|start(?-u:\s)+date|فتره(?-u:\s)+الاشعار|مده(?-u:\s)+الاشعار|متي(?-u:\s)+يمكنك(?-u:\s)+البدء|تاريخ(?-u:\s)+البدء").is_match(l)
}
fn salary_label(l: &str) -> bool {
    re!(r"salary|compensation|remuneration|pay(?-u:\s)+expectation|expected(?-u:\s)+pay|desired(?-u:\s)+pay|الراتب|راتب|الاجر").is_match(l)
}
fn sar(l: &str) -> bool {
    re!(r"\bsar\b|riyal|ريال|ر\.?(?-u:\s)?س").is_match(l)
}
fn other_currency(l: &str) -> bool {
    re!(r"\busd\b|\$|dollar|\baed\b|dirham|\beur\b|€|euro|\bgbp\b|£|pound|\bqar\b|\bkwd\b|دولار|درهم|يورو|جنيه").is_match(l)
}
fn yearly(l: &str) -> bool {
    re!(r"year|annual|annum|\bpa\b|سنوي|سنه|السنه").is_match(l)
}
fn monthly(l: &str) -> bool {
    re!(r"month|شهري|شهر").is_match(l)
}
fn other_period(l: &str) -> bool {
    re!(r"hour|week|\bday\b|daily|ساعه|اسبوع|يومي").is_match(l)
}
fn question_form(l: &str) -> bool {
    re!(r"\A(are|do|does|will|would|is|have|has|can)\b|\Aهل\b").is_match(l)
}
fn yes(l: &str) -> bool {
    re!(r"\A(yes|y|true|نعم)\b").is_match(l)
}
fn no(l: &str) -> bool {
    re!(r"\A(no|n|false|لا)\b").is_match(l)
}
fn notice_option(period: &str, l: &str) -> bool {
    match period {
        "immediate" => re!(r"immediate|right(?-u:\s)+away|\Anow\b|\A0\b|no(?-u:\s)+notice|فوري|حالا").is_match(l),
        "two_weeks" => re!(r"\A(2|two)(?-u:\s)+weeks?|14(?-u:\s)+days|اسبوعين").is_match(l),
        "one_month" => re!(r"\A(1|one)(?-u:\s)+month|\A30(?-u:\s)+days|\A(4|four)(?-u:\s)+weeks|\Aشهر\z|شهر(?-u:\s)+واحد").is_match(l),
        "two_months" => re!(r"\A(2|two)(?-u:\s)+months|60(?-u:\s)+days|شهرين").is_match(l),
        "three_months" => re!(r"\A(3|three)(?-u:\s)+months|90(?-u:\s)+days|ثلاثه(?-u:\s)+اشهر").is_match(l),
        _ => false,
    }
}

/// `ProfileAnswers.match(question, profile:, contact:)`; `contact` is `PublicApi.read`'s hash.
pub fn known(question: &Question, profile: &Profile, contact: &Map<String, Value>) -> Known {
    let label = text::sensitive_normalize(&question.label);
    if question.section == "eeo" || text::sensitive(&label) {
        return Known::Sensitive;
    }
    if question.kind == "file" {
        if cover_letter_label(&label) {
            return Known::Unknown;
        }
        return if resume(&label) {
            Known::Value(CV_FILE.into())
        } else {
            Known::Sensitive
        };
    }
    topic_answer(question, &label, profile, contact)
}

/// `ProfileAnswers.topic?(question)`.
pub fn topic(question: &Question) -> bool {
    let l = text::sensitive_normalize(&question.label);
    nationality_label(&l)
        || visa_label(&l)
        || salary_label(&l)
        || notice_label(&l)
        || phone(&l)
        || linkedin(&l)
        || email(&l)
        || first_name(&l)
        || last_name(&l)
        || full_name(&l)
}

/// `ProfileAnswers.cover_letter?(question)`.
pub fn cover_letter(question: &Question) -> bool {
    cover_letter_label(&text::sensitive_normalize(&question.label))
}

fn contact_str<'a>(contact: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    contact.get(key).filter(|v| !v.is_null())
}

/// `.presence` of a contact value (a string or nil).
fn contact_presence(contact: &Map<String, Value>, key: &str) -> Option<String> {
    contact_str(contact, key)
        .filter(|v| text::value_present(v))
        .map(text::to_s)
}

fn from(value: Option<String>) -> Known {
    value.map_or(Known::Unknown, Known::Value)
}

fn topic_answer(
    question: &Question,
    label: &str,
    profile: &Profile,
    contact: &Map<String, Value>,
) -> Known {
    let choice = !question.options.is_empty();
    let contact_value = |k: &str| contact_str(contact, k).cloned().unwrap_or(Value::Null);
    if residence_city(label) {
        choose(question, &contact_value("city"))
    } else if residence_country(label) {
        choose(question, &contact_value("country"))
    } else if salary_label(label) {
        salary(question, label, profile)
    } else if visa_label(label) {
        visa(question, label, profile)
    } else if nationality_label(label) {
        nationality(question, label, profile)
    } else if notice_label(label) {
        notice(question, profile)
    } else if linkedin(label) {
        choose(question, &opt(&profile.linkedin_url))
    } else if choice {
        Known::Unknown
    } else if first_name(label) {
        from(name_parts(contact).into_iter().next())
    } else if last_name(label) {
        let rest = name_parts(contact)
            .into_iter()
            .skip(1)
            .collect::<Vec<_>>()
            .join(" ");
        from(text::presence(&rest).map(str::to_string))
    } else if full_name(label) {
        let name = text::squish(&text::to_s(&contact_value("complete_name")));
        from(text::presence(&name).map(str::to_string))
    } else if email(label) || question.kind == "email" {
        from(contact_presence(contact, "email"))
    } else if phone(label) || question.kind == "tel" {
        from(text::present(profile.phone.as_deref()).map(str::to_string))
    } else if city(label) {
        from(contact_presence(contact, "city"))
    } else {
        Known::Unknown
    }
}

fn opt(value: &Option<String>) -> Value {
    value.as_deref().map_or(Value::Null, Value::from)
}

fn name_parts(contact: &Map<String, Value>) -> Vec<String> {
    text::squish(&text::to_s(
        contact.get("complete_name").unwrap_or(&Value::Null),
    ))
    .split(' ')
    .filter(|p| !p.is_empty())
    .map(str::to_string)
    .collect()
}

fn nationality(question: &Question, label: &str, profile: &Profile) -> Known {
    if yes_no_question(question, label) {
        let status = profile.visa_status.as_deref();
        if saudi(label) {
            return yes_no(question, status == Some("saudi_citizen"));
        } else if gcc(label) {
            return yes_no(
                question,
                matches!(status, Some("saudi_citizen" | "gcc_citizen")),
            );
        }
        return Known::Sensitive;
    }
    choose(question, &opt(&profile.nationality))
}

fn visa(question: &Question, label: &str, profile: &Profile) -> Known {
    if other_country(label) && !saudi(label) && !iqama(label) {
        return Known::Sensitive;
    }
    let status = profile.visa_status.as_deref();
    if !yes_no_question(question, label) {
        return choose(
            question,
            &visa_text(status).map_or(Value::Null, Value::from),
        );
    }
    let answer = if iqama(label) && transferable(label) {
        match status {
            Some("iqama_transferable") => Some(true),
            Some("iqama_not_transferable") => Some(false),
            _ => None,
        }
    } else if sponsorship(label) {
        match status {
            Some("saudi_citizen" | "gcc_citizen") => Some(false),
            Some("iqama_not_transferable" | "needs_sponsorship") => Some(true),
            _ => None,
        }
    } else if iqama(label) {
        match status {
            Some("saudi_citizen" | "gcc_citizen" | "needs_sponsorship") => Some(false),
            Some("iqama_transferable" | "iqama_not_transferable") => Some(true),
            _ => None,
        }
    } else if authorized(label) {
        match status {
            Some("saudi_citizen" | "gcc_citizen" | "iqama_transferable") => Some(true),
            Some("iqama_not_transferable" | "needs_sponsorship") => Some(false),
            _ => None,
        }
    } else {
        None
    };
    answer.map_or(Known::Sensitive, |yes| yes_no(question, yes))
}

fn notice(question: &Question, profile: &Profile) -> Known {
    let period = profile.notice_period.as_deref().unwrap_or("");
    let Some(text) = notice_text(Some(period)) else {
        return Known::Sensitive;
    };
    if question.options.is_empty() {
        return Known::Value(text.into());
    }
    question
        .options
        .iter()
        .find(|o| notice_option(period, &text::sensitive_normalize(o)))
        .map_or(Known::Sensitive, |o| Known::Value(o.clone()))
}

fn salary(question: &Question, label: &str, profile: &Profile) -> Known {
    let Some(monthly_sar) = profile.expected_salary_sar else {
        return Known::Sensitive;
    };
    if !question.options.is_empty() {
        return Known::Sensitive;
    }
    if other_currency(label) && !sar(label) {
        return Known::Sensitive;
    }
    if other_period(label) && !monthly(label) && !yearly(label) {
        return Known::Sensitive;
    }
    let per_year = yearly(label) && !monthly(label);
    let amount = if per_year {
        i64::from(monthly_sar) * 12
    } else {
        i64::from(monthly_sar)
    };
    Known::Value(amount.to_string())
}

/// `ProfileAnswers.text(question, value)`.
fn choose(question: &Question, value: &Value) -> Known {
    if !text::value_present(value) {
        return Known::Unknown;
    }
    let value = text::to_s(value);
    if question.options.is_empty() {
        return Known::Value(value);
    }
    let wanted = text::sensitive_normalize(&value);
    question
        .options
        .iter()
        .find(|o| text::sensitive_normalize(o) == wanted)
        .map_or(Known::Sensitive, |o| Known::Value(o.clone()))
}

fn yes_no_question(question: &Question, label: &str) -> bool {
    let options: Vec<String> = question
        .options
        .iter()
        .map(|o| text::sensitive_normalize(o))
        .collect();
    if options.is_empty() {
        return matches!(question.kind.as_str(), "text" | "textarea") && question_form(label);
    }
    options.iter().any(|o| yes(o)) && options.iter().any(|o| no(o))
}

fn yes_no(question: &Question, answer: bool) -> Known {
    if question.options.is_empty() {
        return Known::Value(if answer { "Yes" } else { "No" }.into());
    }
    question
        .options
        .iter()
        .find(|o| {
            let o = text::sensitive_normalize(o);
            if answer { yes(&o) } else { no(&o) }
        })
        .map_or(Known::Sensitive, |o| Known::Value(o.clone()))
}

/// `Answerer::TYPES`.
const ASKABLE_TYPES: &[&str] = &[
    "text", "textarea", "select", "radio", "checkbox", "email", "tel", "url", "number",
];
pub const MAX_QUESTIONS: usize = 40;
const MAX_LABEL: usize = 300;
const MAX_OPTIONS: usize = 50;
const MAX_VALUE: usize = 2_000;

/// `Answerer.askable?(question)`.
pub fn askable(question: &Question) -> bool {
    ASKABLE_TYPES.contains(&question.kind.as_str())
        && question.section != "eeo"
        && !text::blank(&question.id)
        && question.label.chars().count() <= MAX_LABEL
        && question.options.len() <= MAX_OPTIONS
        && !text::sensitive(&question.label)
        && !topic(question)
}

/// `Answerer.clean(question, value)`: the value if it fits the question.
pub fn clean(question: &Question, value: &Value) -> Option<Value> {
    if value.is_null() {
        return None;
    }
    let options = &question.options;
    match question.kind.as_str() {
        "checkbox" => {
            if options.is_empty() {
                return None;
            }
            let mut picked: Vec<Value> = Vec::new();
            for v in text::array(value) {
                let v = text::to_s(&v);
                if options.contains(&v) && !picked.iter().any(|p| p.as_str() == Some(v.as_str())) {
                    picked.push(Value::from(v));
                }
            }
            (!picked.is_empty()).then_some(Value::Array(picked))
        }
        "select" | "radio" => match value {
            Value::String(s) if options.contains(s) => Some(value.clone()),
            _ => None,
        },
        "number" => {
            let s = text::to_s(value);
            let s = text::strip(&s);
            re!(r"\A[0-9]+(\.[0-9]+)?\z")
                .is_match(s)
                .then(|| Value::from(s))
        }
        _ => {
            if !matches!(value, Value::String(_) | Value::Number(_)) {
                return None;
            }
            let s = text::first(text::strip(&text::to_s(value)), MAX_VALUE);
            text::presence(&s).map(Value::from)
        }
    }
}

/// `PackBuilder#rememberable?`.
pub fn rememberable(question: &Question) -> bool {
    question.kind != "file" && question.section != "eeo" && !text::sensitive(&question.label)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn q(label: &str, kind: &str, options: &[&str]) -> Question {
        Question {
            id: "q".into(),
            label: label.into(),
            kind: kind.into(),
            options: options.iter().map(|o| o.to_string()).collect(),
            required: true,
            section: "main".into(),
        }
    }

    fn profile() -> Profile {
        Profile {
            nationality: Some("Saudi".into()),
            visa_status: Some("saudi_citizen".into()),
            notice_period: Some("one_month".into()),
            expected_salary_sar: Some(15_000),
            phone: Some("+966500000000".into()),
            linkedin_url: Some("https://www.linkedin.com/in/x".into()),
            state: "on".into(),
            ..Profile::default()
        }
    }

    #[test]
    fn answers_from_the_profile_and_the_cv() {
        let contact = json!({"complete_name": " Sara  Al Harbi ", "email": "s@example.com", "city": "Riyadh", "country": "Saudi Arabia"});
        let contact = contact.as_object().unwrap();
        let p = profile();
        let ask = |label: &str, kind: &str, options: &[&str]| {
            known(&q(label, kind, options), &p, contact)
        };
        assert_eq!(ask("First Name", "text", &[]), Known::Value("Sara".into()));
        assert_eq!(
            ask("Last Name", "text", &[]),
            Known::Value("Al Harbi".into())
        );
        assert_eq!(
            ask("Email", "text", &[]),
            Known::Value("s@example.com".into())
        );
        assert_eq!(
            ask("Phone", "tel", &[]),
            Known::Value("+966500000000".into())
        );
        assert_eq!(ask("Resume/CV", "file", &[]), Known::Value("cv_pdf".into()));
        assert_eq!(ask("Cover Letter", "file", &[]), Known::Unknown);
        assert_eq!(
            ask("Expected annual salary (SAR)", "text", &[]),
            Known::Value("180000".into())
        );
        assert_eq!(ask("Expected salary in USD", "text", &[]), Known::Sensitive);
        assert_eq!(
            ask("Do you require visa sponsorship?", "select", &["Yes", "No"]),
            Known::Value("No".into())
        );
        assert_eq!(
            ask(
                "Are you authorized to work in the UAE?",
                "select",
                &["Yes", "No"]
            ),
            Known::Sensitive
        );
        assert_eq!(
            ask(
                "Notice period",
                "select",
                &["Immediately", "1 month", "3 months"]
            ),
            Known::Value("1 month".into())
        );
        assert_eq!(
            ask("Gender", "select", &["Male", "Female"]),
            Known::Sensitive
        );
        assert_eq!(
            ask("هل أنت سعودي الجنسية؟", "select", &["نعم", "لا"]),
            Known::Value("نعم".into())
        );
        assert_eq!(ask("Favourite colour", "text", &[]), Known::Unknown);
        assert!(topic(&q("LinkedIn Profile", "url", &[])));
        assert!(!askable(&q("LinkedIn Profile", "url", &[])));
        assert!(askable(&q("Why this role?", "textarea", &[])));
    }

    #[test]
    fn cleans_values_as_the_answerer() {
        let select = q("Pick", "select", &["A", "B"]);
        assert_eq!(clean(&select, &json!("A")), Some(json!("A")));
        assert_eq!(clean(&select, &json!("C")), None);
        let boxes = q("Pick", "checkbox", &["A", "B"]);
        assert_eq!(
            clean(&boxes, &json!(["B", "A", "B", "Z"])),
            Some(json!(["B", "A"]))
        );
        let number = q("Years", "number", &[]);
        assert_eq!(clean(&number, &json!(" 4.5 ")), Some(json!("4.5")));
        assert_eq!(clean(&number, &json!("four")), None);
        let free = q("Why", "text", &[]);
        assert_eq!(clean(&free, &json!(12)), Some(json!("12")));
        assert_eq!(clean(&free, &json!(true)), None);
        assert_eq!(clean(&free, &json!("  ")), None);
    }
}
