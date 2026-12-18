//! The text rules Seera Apply's Ruby applies, as Ruby applies them: ActiveSupport's `squish`,
//! `first`, `blank?`; `JobApplications::Sensitive`, `GulfLocation`, `ApplyEmail`, `WebUrl`,
//! `TitleTokens`, `Profile.answer_key`; the fetchers' `CGI.escape`, `CGI.unescapeHTML` and
//! Nokogiri's text of an HTML fragment.
//!
//! Ruby's regexps here: `\s`, `\d` and `\w` are ASCII (`(?-u:..)` below), `\b` is Unicode (as
//! Onigmo's), `/i` folds Unicode case. Lookarounds Rust's regex lacks are written out by hand.

use serde_json::Value;
use unicode_normalization::UnicodeNormalization;

/// A regex compiled once.
macro_rules! re {
    ($pattern:expr) => {{
        static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        RE.get_or_init(|| regex::Regex::new($pattern).expect("regex"))
    }};
}
pub(crate) use re;

/// ActiveSupport's `String#squish`: Unicode whitespace runs as one space, ends stripped.
pub fn squish(text: &str) -> String {
    text.split(char::is_whitespace)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// `String#first(n)`: the first `n` characters.
pub fn first(text: &str, n: usize) -> String {
    text.chars().take(n).collect()
}

/// `blank?` of a string: only Unicode whitespace.
pub fn blank(text: &str) -> bool {
    text.chars().all(char::is_whitespace)
}

/// `presence` of a string.
pub fn presence(text: &str) -> Option<&str> {
    (!blank(text)).then_some(text)
}

/// `presence` of an optional string.
pub fn present(text: Option<&str>) -> Option<&str> {
    text.and_then(presence)
}

/// Ruby's `String#strip`: ASCII whitespace and NUL off both ends.
pub fn strip(text: &str) -> &str {
    text.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | '\0'))
}

/// Ruby's `to_s` of a parsed JSON value (`nil` is empty; arrays and hashes as Ruby 3.3 inspects
/// them).
pub fn to_s(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => inspect(other),
    }
}

/// Ruby 3.3's `inspect` of a parsed JSON value.
pub fn inspect(value: &Value) -> String {
    match value {
        Value::Null => "nil".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) if n.is_f64() => {
            crate::effects::as_json::ruby_float(n.as_f64().unwrap_or(0.0))
        }
        Value::Number(n) => n.to_string(),
        Value::String(s) => {
            let mut out = String::from("\"");
            for c in s.chars() {
                match c {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    '\t' => out.push_str("\\t"),
                    '\r' => out.push_str("\\r"),
                    '\u{1b}' => out.push_str("\\e"),
                    c if (c as u32) < 0x20 || c == '\u{7f}' => {
                        out.push_str(&format!("\\x{:02X}", c as u32));
                    }
                    c => out.push(c),
                }
            }
            out.push('"');
            out
        }
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(inspect).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(k, v)| format!("{}=>{}", inspect(&Value::from(k.as_str())), inspect(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// `value.to_i` of a parsed JSON value; `None` where Ruby raises `NoMethodError` (true, false,
/// arrays, hashes).
pub fn to_i(value: &Value) -> Option<i64> {
    match value {
        Value::Null => Some(0),
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f.trunc() as i64)),
        Value::String(s) => Some(super::super::bedrock::ruby_to_i(s)),
        _ => None,
    }
}

/// `Array(value)`: nil is empty, an array itself, a hash its pairs, anything else one item.
pub fn array(value: &Value) -> Vec<Value> {
    match value {
        Value::Null => Vec::new(),
        Value::Array(items) => items.clone(),
        Value::Object(map) => map
            .iter()
            .map(|(k, v)| Value::Array(vec![Value::from(k.as_str()), v.clone()]))
            .collect(),
        other => vec![other.clone()],
    }
}

/// `present?` of a parsed JSON value.
pub fn value_present(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => false,
        Value::String(s) => !blank(s),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
        _ => true,
    }
}

/// Ruby truthiness: everything but nil and false.
pub fn truthy(value: &Value) -> bool {
    !matches!(value, Value::Null | Value::Bool(false))
}

/// `ActiveModel::Type::Boolean.new.cast(value)`: nil for nil and "", false for its false values.
pub fn boolean_cast(value: &Value) -> Option<bool> {
    match value {
        Value::Null => None,
        Value::Bool(b) => Some(*b),
        Value::String(s) if s.is_empty() => None,
        Value::String(s) => Some(!matches!(
            s.as_str(),
            "0" | "f" | "F" | "false" | "FALSE" | "off" | "OFF"
        )),
        Value::Number(n) => Some(!(n.as_f64() == Some(0.0))),
        _ => Some(true),
    }
}

/// `CGI.escape`: form encoding (space as `+`), `a-zA-Z0-9_.-~` kept.
pub fn cgi_escape(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        match b {
            b' ' => out.push('+'),
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                out.push(b as char)
            }
            b => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// `CGI.unescapeHTML`: `&amp; &lt; &gt; &quot; &#39; &apos;` and numeric references.
pub fn cgi_unescape_html(text: &str) -> String {
    let pattern = re!(r"&(apos|amp|quot|gt|lt|#[0-9]+|#[xX][0-9A-Fa-f]+);");
    pattern
        .replace_all(text, |caps: &regex::Captures| {
            let name = &caps[1];
            let decoded = match name {
                "apos" => Some('\''),
                "amp" => Some('&'),
                "quot" => Some('"'),
                "gt" => Some('>'),
                "lt" => Some('<'),
                _ => {
                    let number =
                        if let Some(hex) = name.strip_prefix("#x").or(name.strip_prefix("#X")) {
                            u32::from_str_radix(hex, 16).ok()
                        } else {
                            name[1..].parse::<u32>().ok()
                        };
                    number.and_then(char::from_u32)
                }
            };
            decoded.map_or_else(|| caps[0].to_string(), |c| c.to_string())
        })
        .into_owned()
}

/// `Nokogiri::HTML.fragment(html).text`: every text node in document order.
pub fn fragment_text(html: &str) -> String {
    let fragment = scraper::Html::parse_fragment(html);
    fragment.root_element().text().collect::<String>()
}

/// `JobApplications::Sensitive.normalize`: NFKC, downcased, Arabic diacritics and tatweel
/// dropped, alef forms folded, ة as ه and ى as ي, squished.
pub fn sensitive_normalize(label: &str) -> String {
    let text: String = label.nfkc().collect::<String>().to_lowercase();
    let text: String = text
        .chars()
        .filter(|c| !('\u{64b}'..='\u{652}').contains(c) && *c != '\u{640}')
        .map(|c| match c {
            'أ' | 'إ' | 'آ' => 'ا',
            'ة' => 'ه',
            'ى' => 'ي',
            c => c,
        })
        .collect();
    squish(&text)
}

/// `JobApplications::Sensitive.match?(label)`.
pub fn sensitive(label: &str) -> bool {
    let text = sensitive_normalize(label);
    let english = re!(r"(?x)
        \beeo\b|equal(?-u:\s)+(employment|opportunit)|demographic|self[\t\n\x0B\x0C\r\x20-]?identif|
        gender|\bsex\b|sexual|pronoun|transgender|lgbt|
        \brace\b|racial|ethnic|hispanic|latin[oax]|
        religio|\bfaith\b|
        disabilit|disabled|handicap|impairment|
        veteran|military(?-u:\s)+status|
        criminal|convict|felon|arrest|offen[cs]e|
        marital|married|pregnan|date(?-u:\s)+of(?-u:\s)+birth|\bage\b|how(?-u:\s)+old|
        consent|\bagree|acknowledg|\bcertify|\bdeclare|attest|
        \bterms\b|privacy|gdpr|signature|true(?-u:\s)+and(?-u:\s)+(accurate|correct|complete)");
    // `الجنس(?!يه)` is checked by hand below (no lookahead in Rust's regex).
    let arabic = re!(r"(?x)
        النوع(?-u:\s)+الاجتماعي|العرق|عرقي|الديانه|الدين|المذهب|
        اعاقه|الاعاقه|ذوي(?-u:\s)+الاحتياجات|محارب|
        سوابق|جنائي|جريمه|ادانه|
        الحاله(?-u:\s)+الاجتماعيه|متزوج|تاريخ(?-u:\s)+الميلاد|العمر|
        موافق|اوافق|الموافقه|الشروط|الاحكام|الخصوصيه|اقر\b|اقرار|اتعهد|تعهد");
    english.is_match(&text) || arabic.is_match(&text) || not_followed_by(&text, "الجنس", "يه")
}

/// Whether `word` occurs in `text` without `next` right after it.
fn not_followed_by(text: &str, word: &str, next: &str) -> bool {
    text.match_indices(word)
        .any(|(at, _)| !text[at + word.len()..].starts_with(next))
}

/// `JobApplications::Profile.answer_key(label)`: NFKC, downcased, punctuation as spaces,
/// squished. Ruby's `[[:punct:]]` is Unicode punctuation and the ASCII symbols.
pub fn answer_key(label: &str) -> String {
    let punct = re!(r"^\p{P}$");
    let text: String = label.nfkc().collect::<String>().to_lowercase();
    let mut buf = [0u8; 4];
    let text: String = text
        .chars()
        .map(|c| {
            if c.is_ascii_punctuation() || punct.is_match(c.encode_utf8(&mut buf)) {
                ' '
            } else {
                c
            }
        })
        .collect();
    squish(&text)
}

/// `GulfLocation.normalize`: alef forms folded, ة as ه, no tatweel, downcased.
pub fn gulf_normalize(text: &str) -> String {
    text.chars()
        .filter(|c| *c != 'ـ')
        .map(|c| match c {
            'أ' | 'إ' | 'آ' => 'ا',
            'ة' => 'ه',
            c => c,
        })
        .collect::<String>()
        .to_lowercase()
}

/// `/(?<![\p{L}\p{N}])#{word}(?![\p{L}\p{N}])/`: the word with no letter or digit beside it.
fn whole_word(text: &str, word: &str) -> bool {
    let letter = re!(r"^[\p{L}\p{N}]$");
    let mut buf = [0u8; 4];
    let mut is_letter =
        |c: Option<char>| c.is_some_and(|c| letter.is_match(c.encode_utf8(&mut buf)));
    for (at, _) in text.match_indices(word) {
        let before = text[..at].chars().next_back();
        let after = text[at + word.len()..].chars().next();
        if !is_letter(before) && !is_letter(after) {
            return true;
        }
    }
    false
}

const LATIN: &[(&str, &[&str])] = &[
    (
        "SA",
        &[
            "saudi",
            "saudi arabia",
            "ksa",
            "riyadh",
            "jeddah",
            "jiddah",
            "dammam",
            "khobar",
            "al khobar",
            "dhahran",
            "mecca",
            "makkah",
            "medina",
            "madinah",
            "tabuk",
            "abha",
            "jubail",
            "yanbu",
            "neom",
            "qassim",
            "buraidah",
            "taif",
            "hail",
            "kingdom of saudi arabia",
            "kaec",
            "king abdullah economic city",
            "jazan",
            "jizan",
            "najran",
            "alula",
            "al ula",
        ],
    ),
    (
        "AE",
        &[
            "uae",
            "u.a.e",
            "united arab emirates",
            "emirates",
            "dubai",
            "abu dhabi",
            "sharjah",
            "ajman",
        ],
    ),
    ("QA", &["qatar", "doha"]),
    ("KW", &["kuwait"]),
    ("BH", &["bahrain", "manama"]),
    ("OM", &["oman", "muscat"]),
];

const ARABIC: &[(&str, &[&str])] = &[
    (
        "SA",
        &[
            "السعودية",
            "الرياض",
            "جدة",
            "الدمام",
            "الخبر",
            "الظهران",
            "مكة",
            "المدينة",
            "تبوك",
            "أبها",
            "الجبيل",
            "ينبع",
            "نيوم",
            "القصيم",
            "الطائف",
            "حائل",
        ],
    ),
    ("AE", &["الإمارات", "دبي", "أبوظبي", "الشارقة"]),
    ("QA", &["قطر", "الدوحة"]),
    ("KW", &["الكويت"]),
    ("BH", &["البحرين", "المنامة"]),
    ("OM", &["عمان", "مسقط"]),
];

const ISO: &[(&str, &str)] = &[
    ("SA", "SA"),
    ("SAU", "SA"),
    ("AE", "AE"),
    ("ARE", "AE"),
    ("QA", "QA"),
    ("QAT", "QA"),
    ("KW", "KW"),
    ("KWT", "KW"),
    ("BH", "BH"),
    ("BHR", "BH"),
    ("OM", "OM"),
    ("OMN", "OM"),
];

const CITY_LATIN: &[(&str, &[&str])] = &[
    ("riyadh", &["riyadh"]),
    ("jeddah", &["jeddah", "jiddah"]),
    (
        "dammam",
        &[
            "dammam",
            "khobar",
            "al khobar",
            "dhahran",
            "eastern province",
        ],
    ),
];

const CITY_ARABIC: &[(&str, &[&str])] = &[
    ("riyadh", &["الرياض"]),
    ("jeddah", &["جدة"]),
    ("dammam", &["الدمام", "الخبر", "الظهران"]),
];

fn iso(code: &str) -> Option<&'static str> {
    ISO.iter().find(|(k, _)| *k == code).map(|(_, v)| *v)
}

/// `GulfLocation.city_for(location)`: "riyadh", "jeddah", "dammam", "remote" or nil. A named
/// city wins over remote.
pub fn city_for(location: Option<&str>) -> Option<&'static str> {
    let text = location.unwrap_or("");
    if strip(text).is_empty() {
        return None;
    }
    let latin = text.to_lowercase();
    for (city, words) in CITY_LATIN {
        if words.iter().any(|w| whole_word(&latin, w)) {
            return Some(city);
        }
    }
    let arabic = gulf_normalize(text);
    for (city, words) in CITY_ARABIC {
        if words.iter().any(|w| arabic.contains(&gulf_normalize(w))) {
            return Some(city);
        }
    }
    re!(r"(?i)\bremote\b|عن ?بعد")
        .is_match(text)
        .then_some("remote")
}

/// `GulfLocation.country_for(*strings)`: the first string that names a Gulf country wins.
pub fn country_for(strings: &[&str]) -> Option<&'static str> {
    strings.iter().find_map(|s| country_match(s))
}

/// `GulfLocation.for_posting(location:, country:, fallback:)`: the employer's country only
/// counts when the posting gives no place at all.
pub fn for_posting(
    location: Option<&str>,
    country: Option<&str>,
    fallback: Option<&str>,
) -> Option<&'static str> {
    let location = location.unwrap_or("");
    let country_text = country.unwrap_or("");
    if let Some(code) = country_for(&[location, country_text]) {
        return Some(code);
    }
    let remote = re!(r"(?i)\A(?-u:\s)*(remote|anywhere|عن ?بعد)?(?-u:\s)*\z");
    if remote.is_match(location) && blank(country_text) {
        return country_for(&[fallback.unwrap_or("")]);
    }
    None
}

fn country_match(string: &str) -> Option<&'static str> {
    if strip(string).is_empty() {
        return None;
    }
    if let Some(code) = iso_code(string) {
        return Some(code);
    }
    let latin = string.to_lowercase();
    for (code, words) in LATIN {
        if words.iter().any(|w| whole_word(&latin, w)) {
            return Some(code);
        }
    }
    let arabic = gulf_normalize(string);
    for (code, words) in ARABIC {
        if words.iter().any(|w| arabic.contains(&gulf_normalize(w))) {
            return Some(code);
        }
    }
    None
}

/// "SA", "SAU", or an upper-case code as its own part of "Riyadh, SA".
fn iso_code(string: &str) -> Option<&'static str> {
    if let Some(code) = iso(&strip(string).to_uppercase()) {
        return Some(code);
    }
    re!(r"[(?-u:\s),;/()|-]+").split(string).find_map(iso)
}

/// `TitleTokens::STOP_WORDS`.
const STOP_WORDS: &[&str] = &[
    "senior",
    "junior",
    "lead",
    "principal",
    "head",
    "chief",
    "staff",
    "associate",
    "assistant",
    "intern",
    "trainee",
    "and",
    "the",
    "for",
    "with",
    "of",
    "in",
    "at",
    "أول",
    "اول",
    "كبير",
    "مساعد",
    "متدرب",
    "رئيس",
];

/// `TitleTokens.call(title)`: the words that say what the job is.
pub fn title_tokens(title: &str) -> Vec<String> {
    let normalized_stops: Vec<String> = STOP_WORDS.iter().map(|w| gulf_normalize(w)).collect();
    let mut out: Vec<String> = Vec::new();
    for token in re!(r"[\p{L}\p{N}+#]+").find_iter(&gulf_normalize(title)) {
        let token = gulf_normalize(token.as_str());
        if token.chars().count() < 3
            || STOP_WORDS.contains(&token.as_str())
            || normalized_stops.contains(&token)
            || out.contains(&token)
        {
            continue;
        }
        out.push(token);
    }
    out
}

/// `TitleTokens.overlap?(wanted_titles, title)`.
pub fn titles_overlap(wanted: &[String], title: &str) -> bool {
    let tokens = title_tokens(title);
    wanted
        .iter()
        .any(|w| title_tokens(w).iter().any(|t| tokens.contains(t)))
}

/// `ApplyEmail.from(description)`: the first usable `mailto:` address, else the first address
/// with an apply keyword within 80 characters of it.
pub fn apply_email(description: Option<&str>) -> Option<String> {
    let text = description.unwrap_or("");
    if blank(text) {
        return None;
    }
    let address = r"[A-Z0-9._%+-]+@(?:[A-Z0-9-]+\.)+[A-Z]{2,24}";
    let mailto = re!(&format!(r"(?i)mailto:(?-u:\s)*({address})"));
    for caps in mailto.captures_iter(text) {
        let found = caps[1].to_lowercase();
        if usable_email(&found) {
            return Some(found);
        }
    }
    let addresses = re!(&format!("(?i){address}"));
    let keywords = re!(r"(?i)\b(?:apply|applying|applications?|cvs?|resumes?|send)\b|تقديم|السيرة");
    for found in addresses.find_iter(text) {
        let candidate = found.as_str().to_lowercase();
        if !usable_email(&candidate) {
            continue;
        }
        // Ruby's indices count characters: 80 of them before and after.
        let before: String = {
            let chars: Vec<char> = text[..found.start()].chars().collect();
            chars[chars.len().saturating_sub(80)..].iter().collect()
        };
        let after: String = text[found.end()..].chars().take(80).collect();
        if keywords.is_match(&before) || keywords.is_match(&after) {
            return Some(candidate);
        }
    }
    None
}

fn usable_email(address: &str) -> bool {
    address.chars().count() <= 254
        && !re!(r"(?i)\A(?:no-?reply|do-?not-?reply)\b").is_match(address)
        && !re!(r"(?i)\.(?:png|jpe?g|gif|svg|webp|bmp|ico)\z").is_match(address)
}

/// What `URI.parse` (RFC 3986) accepts: ASCII, no spaces, no `"<>\^`{|}`.
fn uri_chars(text: &str) -> bool {
    text.bytes().all(|b| {
        b.is_ascii_graphic()
            && !matches!(
                b,
                b'"' | b'<' | b'>' | b'\\' | b'^' | b'`' | b'{' | b'|' | b'}'
            )
    })
}

/// `URI.parse(value).host` for an absolute URL, `Err` where `URI.parse` raises.
pub fn uri_host(value: &str) -> Result<Option<String>, ()> {
    if !uri_chars(value) {
        return Err(());
    }
    let Some((scheme, rest)) = value.split_once(':') else {
        return Ok(None);
    };
    if scheme.is_empty()
        || !scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return Ok(None);
    }
    let Some(rest) = rest.strip_prefix("//") else {
        return Ok(None);
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if host_port.starts_with('[') {
        host_port
            .split_once(']')
            .map_or(host_port, |(h, _)| h)
            .to_string()
            + "]"
    } else {
        host_port.split(':').next().unwrap_or("").to_string()
    };
    if let Some((_, port)) = host_port.rsplit_once(':')
        && !host_port.ends_with(']')
        && !port.chars().all(|c| c.is_ascii_digit())
    {
        return Err(());
    }
    Ok(Some(host))
}

/// `WebUrl.valid?(value)`: an absolute http(s) link with a host.
pub fn web_url(value: Option<&str>) -> bool {
    let value = strip(value.unwrap_or(""));
    let Some((scheme, _)) = value.split_once(':') else {
        return false;
    };
    if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https") {
        return false;
    }
    matches!(uri_host(value), Ok(Some(host)) if !blank(&host))
}

/// `name.parameterize(separator: "_", preserve_case: true)`: Latin letters transliterated as
/// `I18n.transliterate` does (accents dropped), anything else a separator.
pub fn parameterize(name: &str) -> String {
    let mut ascii = String::new();
    for c in name.chars() {
        if c.is_ascii() {
            ascii.push(c);
            continue;
        }
        let special = match c {
            'ß' => Some("ss"),
            'Æ' => Some("AE"),
            'æ' => Some("ae"),
            'Ø' => Some("O"),
            'ø' => Some("o"),
            'Đ' | 'Ð' => Some("D"),
            'đ' | 'ð' => Some("d"),
            'Ł' => Some("L"),
            'ł' => Some("l"),
            'Œ' => Some("OE"),
            'œ' => Some("oe"),
            'Þ' => Some("Th"),
            'þ' => Some("th"),
            'ı' => Some("i"),
            _ => None,
        };
        if let Some(s) = special {
            ascii.push_str(s);
            continue;
        }
        let base: String = c
            .to_string()
            .nfd()
            .filter(|d| d.is_ascii_alphanumeric())
            .collect();
        if base.is_empty() || !('\u{c0}'..='\u{17f}').contains(&c) {
            ascii.push('?');
        } else {
            ascii.push_str(&base);
        }
    }
    let replaced = re!(r"(?i)[^a-z0-9\-_]+").replace_all(&ascii, "_");
    let collapsed = re!(r"_{2,}").replace_all(&replaced, "_");
    collapsed.trim_matches('_').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn squishes_and_firsts_as_active_support() {
        assert_eq!(squish("  a \u{a0}\n b  "), "a b");
        assert_eq!(first("سيرة", 2), "سي");
        assert!(blank(" \u{3000}"));
        assert_eq!(strip("\0 a \n"), "a");
    }

    #[test]
    fn reads_values_as_ruby() {
        assert_eq!(to_i(&json!("8/10")), Some(8));
        assert_eq!(to_i(&json!(7.9)), Some(7));
        assert_eq!(to_i(&Value::Null), Some(0));
        assert_eq!(to_i(&json!(true)), None);
        assert_eq!(to_s(&json!(["a", 1])), "[\"a\", 1]");
        assert_eq!(to_s(&json!({"a": 1})), "{\"a\"=>1}");
        assert_eq!(array(&json!("x")), vec![json!("x")]);
        assert_eq!(boolean_cast(&json!("false")), Some(false));
        assert_eq!(boolean_cast(&json!("")), None);
        assert_eq!(boolean_cast(&json!("yes")), Some(true));
    }

    #[test]
    fn escapes_as_cgi() {
        assert_eq!(cgi_escape("a b/c~"), "a+b%2Fc~");
        assert_eq!(
            cgi_unescape_html("&lt;p&gt;Tom &amp; &#39;Jerry&#x27;&nbsp;"),
            "<p>Tom & 'Jerry'&nbsp;"
        );
        assert_eq!(
            fragment_text("<p>Hi <b>there</b></p><ul><li>x</li></ul>"),
            "Hi therex"
        );
    }

    #[test]
    fn finds_sensitive_labels() {
        assert!(sensitive("Gender"));
        assert!(sensitive("Do you agree to the terms?"));
        assert!(sensitive("الجنس"));
        assert!(!sensitive("الجنسية"));
        assert!(sensitive("أقر بصحة البيانات"));
        assert!(!sensitive("Years of experience"));
        assert!(!sensitive("Average order value"));
        assert_eq!(sensitive_normalize("  مدينة  الإقامة "), "مدينه الاقامه");
    }

    #[test]
    fn keys_answers_as_the_profile() {
        assert_eq!(
            answer_key("What's your  NOTICE period?"),
            "what s your notice period"
        );
        assert_eq!(answer_key("Ｓalary (SAR)+"), "salary sar");
    }

    #[test]
    fn places_postings_in_the_gulf() {
        assert_eq!(city_for(Some("Riyadh, Saudi Arabia")), Some("riyadh"));
        assert_eq!(city_for(Some("Al Khobar")), Some("dammam"));
        assert_eq!(city_for(Some("جدة")), Some("jeddah"));
        assert_eq!(city_for(Some("Remote - KSA")), Some("remote"));
        assert_eq!(city_for(Some("Dubai")), None);
        assert_eq!(city_for(Some("  ")), None);
        assert_eq!(country_for(&["Dubai, UAE"]), Some("AE"));
        assert_eq!(country_for(&["Riyadh, SA"]), Some("SA"));
        assert_eq!(country_for(&["sau"]), Some("SA"));
        assert_eq!(country_for(&["Hailey, Idaho"]), None);
        assert_eq!(country_for(&["الرياض"]), Some("SA"));
        assert_eq!(for_posting(Some("Remote"), None, Some("SA")), Some("SA"));
        assert_eq!(for_posting(Some("Remote"), Some("US"), Some("SA")), None);
        assert_eq!(for_posting(Some("London"), None, Some("SA")), None);
    }

    #[test]
    fn tokens_titles() {
        assert_eq!(
            title_tokens("Senior Product Manager"),
            vec!["product", "manager"]
        );
        assert!(titles_overlap(
            &["Product Owner".into()],
            "Lead Product Manager"
        ));
        assert!(!titles_overlap(
            &["Data Engineer".into()],
            "Product Manager"
        ));
        assert_eq!(title_tokens("C# and C++ dev"), vec!["c++", "dev"]);
    }

    #[test]
    fn reads_apply_emails() {
        assert_eq!(
            apply_email(Some("Write to mailto:Jobs@Acme.com today")).as_deref(),
            Some("jobs@acme.com")
        );
        assert_eq!(
            apply_email(Some("Please send your CV to hr@acme.sa.")).as_deref(),
            Some("hr@acme.sa")
        );
        assert_eq!(
            apply_email(Some("Contact info@acme.com for anything")),
            None
        );
        assert_eq!(apply_email(Some("apply: noreply@acme.com")), None);
        assert_eq!(apply_email(Some("apply logo@2x.png")), None);
    }

    #[test]
    fn checks_web_urls() {
        assert!(web_url(Some(" https://acme.com/jobs/1 ")));
        assert!(web_url(Some("HTTP://acme.com")));
        assert!(!web_url(Some("mailto:a@b.com")));
        assert!(!web_url(Some("https://acme.com/a b")));
        assert!(!web_url(Some("/jobs/1")));
        assert!(!web_url(None));
        assert_eq!(
            uri_host("https://u@jobs.acme.com:8443/x"),
            Ok(Some("jobs.acme.com".into()))
        );
    }

    #[test]
    fn parameterizes_names() {
        assert_eq!(parameterize("Sara Ali"), "Sara_Ali");
        assert_eq!(parameterize("José  Núñez"), "Jose_Nunez");
        assert_eq!(parameterize("سارة"), "");
        assert_eq!(parameterize("-a--b-"), "-a--b-");
        assert_eq!(parameterize("a  b"), "a_b");
    }
}
