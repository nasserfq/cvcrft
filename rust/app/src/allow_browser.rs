//! ApplicationController's `allow_browser` in Rust: which `User-Agent`s Rails lets through and
//! which it turns away with `public/406-unsupported-browser.html`.
//!
//! A port of the code that decides, not a guess at it:
//!
//! - app/controllers/application_controller.rb: `SUPPORTED_BROWSERS` and `LINK_PREVIEW_CRAWLER`
//!   (the `unless:`; `health_check` is `/up`, which no unit answers).
//! - actionpack 8.1.4, lib/action_controller/metal/allow_browser.rb: `BrowserBlocker#blocked?`
//!   is "a `User-Agent` is present, the parsed version is not blank, the browser is in the list,
//!   its version is below the minimum (always, for `ie: false`) and it is not a bot".
//! - useragent 0.16.11, lib/user_agent.rb (`UserAgent.parse`, its `MATCHER`),
//!   lib/user_agent/version.rb (`Version#<=>`), lib/user_agent/browsers.rb (the order the browser
//!   classes are tried in), lib/user_agent/browsers/*.rb (each class's `extend?`, `browser`,
//!   `version`, `application`), lib/user_agent/browsers/base.rb (`bot?`) and
//!   lib/user_agent/operating_systems.rb (`normalize_os`, for Safari's iOS version).
//!
//! `rust/fixtures/user_agents.json` holds Rails' verdict for every `User-Agent` in
//! `rust/fixtures/user_agents.txt` (`rust/fixtures/user_agents.rb`, run by
//! `rust/fixtures/write-session-fixtures`); the tests below must agree with every one of them.
//!
//! Where Rust is unsure it says "blocked" and Rails decides, which is always safe: a
//! `User-Agent` with a byte that is not printable ASCII (Ruby's regexps and `downcase` then
//! depend on its encoding), more than one `User-Agent` header (Puma joins them), and the two
//! useragent classes that can raise instead of answering (`PlayStation`, and `WechatBrowser`
//! without a `MicroMessenger` product).

use std::borrow::Cow;

/// `ApplicationController::SUPPORTED_BROWSERS`: the browsers checked and their oldest version.
/// `ie: false` turns every Internet Explorer away.
const SUPPORTED_BROWSERS: [(&str, Minimum); 5] = [
    ("safari", Minimum::Version(&[16, 4])),
    ("chrome", Minimum::Version(&[111])),
    ("firefox", Minimum::Version(&[121])),
    ("opera", Minimum::Version(&[97])),
    ("ie", Minimum::Never),
];

/// `ApplicationController::LINK_PREVIEW_CRAWLER` (`/facebookexternalhit|Facebot/i`): never checked.
const LINK_PREVIEW_CRAWLERS: [&str; 2] = ["facebookexternalhit", "facebot"];

#[derive(Clone, Copy)]
enum Minimum {
    Version(&'static [u64]),
    Never,
}

/// True when Rails lets a request with this `User-Agent` value through `allow_browser`; false
/// when it answers 406, raises, or Rust cannot be sure which.
pub fn allows(agent: &[u8]) -> bool {
    if !agent
        .iter()
        .all(|&b| b == b'\t' || (b' '..=b'~').contains(&b))
    {
        return false;
    }
    let Ok(agent) = std::str::from_utf8(agent) else {
        return false;
    };
    // `request.user_agent.present?`
    if agent.bytes().all(is_space) {
        return true;
    }
    let lower = agent.to_ascii_lowercase();
    if LINK_PREVIEW_CRAWLERS.iter().any(|c| lower.contains(c)) {
        return true;
    }
    match blocked(&parse(agent)) {
        Some(blocked) => !blocked,
        None => false,
    }
}

/// True only when Rails surely turns a request with this `User-Agent` value away with 406: the
/// opposite of `allows` where Rust is sure, false where it is not.
pub fn refuses(agent: &[u8]) -> bool {
    if !agent
        .iter()
        .all(|&b| b == b'\t' || (b' '..=b'~').contains(&b))
    {
        return false;
    }
    let Ok(agent) = std::str::from_utf8(agent) else {
        return false;
    };
    if agent.bytes().all(is_space) {
        return false;
    }
    let lower = agent.to_ascii_lowercase();
    if LINK_PREVIEW_CRAWLERS.iter().any(|c| lower.contains(c)) {
        return false;
    }
    blocked(&parse(agent)) == Some(true)
}

/// `BrowserBlocker#blocked?`, or `None` when Rails would raise or Rust is unsure.
fn blocked(agents: &[Agent<'_>]) -> Option<bool> {
    let Some(browser) = Browser::of(agents)? else {
        return Some(false);
    };
    // `user_agent_version_reported?`: blank versions are never blocked.
    if browser.version.is_empty() {
        return Some(false);
    }
    let name = browser.name.to_ascii_lowercase();
    let name = if name == "internet explorer" {
        "ie"
    } else {
        &name
    };
    let Some(&(_, minimum)) = SUPPORTED_BROWSERS.iter().find(|(n, _)| *n == name) else {
        return Some(false);
    };
    let below = match minimum {
        Minimum::Never => true,
        Minimum::Version(minimum) => below(&browser.version, minimum),
    };
    Some(below && !bot(agents, browser.application))
}

// UserAgent.parse

/// One product of a `User-Agent`: `Product/version (comment; parts)`.
struct Agent<'a> {
    product: &'a str,
    version: &'a str,
    comment: Option<Vec<&'a str>>,
}

/// Ruby's `\s`.
fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r')
}

/// `UserAgent.parse`: `MATCHER` applied again and again, the rest stripped each time.
/// `string` is never blank here (`request.user_agent.present?` came first).
fn parse(string: &str) -> Vec<Agent<'_>> {
    let mut agents = Vec::new();
    let mut rest = string;
    loop {
        let b = rest.as_bytes();
        let product_byte = |i: usize| i < b.len() && b[i] != b'/' && !is_space(b[i]);
        // ^['"]*([^/\s]+): the quotes give one back when nothing else follows them.
        let quotes = b.iter().take_while(|&&c| c == b'\'' || c == b'"').count();
        let start = if product_byte(quotes) {
            quotes
        } else if quotes > 0 {
            quotes - 1
        } else {
            break;
        };
        let mut i = start + 1;
        while product_byte(i) {
            i += 1;
        }
        let product = &rest[start..i];
        // /?([^\s,]*)
        if i < b.len() && b[i] == b'/' {
            i += 1;
        }
        let version_start = i;
        while i < b.len() && !is_space(b[i]) && b[i] != b',' {
            i += 1;
        }
        let version = &rest[version_start..i];
        // (\s\(([^\)]*)\)|,gzip\(gfe\))?
        let mut comment = None;
        if i + 1 < b.len() && is_space(b[i]) && b[i + 1] == b'(' {
            if let Some(len) = b[i + 2..].iter().position(|&c| c == b')') {
                comment = Some(split_comment(&rest[i + 2..i + 2 + len]));
                i += 2 + len + 1;
            }
        } else if rest[i..].starts_with(",gzip(gfe)") {
            i += ",gzip(gfe)".len();
        }
        agents.push(Agent {
            product,
            version,
            comment,
        });
        rest = rest[i..].trim_matches(|c: char| c.is_ascii() && is_space(c as u8));
    }
    agents
}

/// `comment.split("; ")`: Ruby drops the empty strings at the end.
fn split_comment(comment: &str) -> Vec<&str> {
    let mut parts: Vec<&str> = comment.split("; ").collect();
    while parts.last() == Some(&"") {
        parts.pop();
    }
    parts
}

/// `Browsers::Base#detect_product`: the first product named so, in any case.
fn product<'a, 'b>(agents: &'b [Agent<'a>], name: &str) -> Option<&'b Agent<'a>> {
    agents.iter().find(|a| a.product.eq_ignore_ascii_case(name))
}

fn has_product(agents: &[Agent<'_>], name: &str) -> bool {
    agents.iter().any(|a| a.product == name)
}

/// The first product with a non-empty comment: `application` in Chrome, Webkit and the others
/// that override it.
fn commented<'a, 'b>(agents: &'b [Agent<'a>]) -> Option<&'b Agent<'a>> {
    agents
        .iter()
        .find(|a| a.comment.as_ref().is_some_and(|c| !c.is_empty()))
}

/// `Browsers::Base#bot?`, with the browser class's `application`.
fn bot(agents: &[Agent<'_>], application: Option<&Agent<'_>>) -> bool {
    let Some(application) = application else {
        return true;
    };
    agents
        .iter()
        .flat_map(|a| a.comment.iter().flatten())
        .any(|c| c.to_ascii_lowercase().contains("bot"))
        || product(agents, "Chrome-Lighthouse").is_some()
        || application.product.contains("bot")
}

// Browsers.extend

/// What `allow_browser` reads off the parsed agent: `browser`, `version` and the `application`
/// `bot?` looks at.
struct Browser<'a, 'b> {
    name: &'b str,
    version: Cow<'a, str>,
    application: Option<&'b Agent<'a>>,
}

impl<'a, 'b> Browser<'a, 'b> {
    /// The first class in `Browsers::ALL` whose `extend?` takes the agents, as `allow_browser`
    /// sees it. `Some(None)` for a class whose browser is never in `SUPPORTED_BROWSERS`;
    /// `None` when Ruby would raise, or for a class not ported.
    fn of(agents: &'b [Agent<'a>]) -> Option<Option<Self>> {
        let first = agents.first();
        let last = agents.last();
        let not_checked = Some(None);
        if last.is_some_and(|a| a.product == "Edge") {
            return not_checked;
        }
        if let Some(comment) = first.and_then(|a| a.comment.as_ref())
            && (comment.get(1).is_some_and(|c| c.contains("MSIE"))
                || trident_rv(&comment.join("; ")))
        {
            return Some(Some(Self::internet_explorer(agents, comment)));
        }
        if first.is_some_and(|a| a.product == "Opera") || last.is_some_and(|a| a.product == "OPR") {
            return Some(Some(Self::opera(agents)));
        }
        if agents
            .iter()
            .any(|a| a.product.to_ascii_lowercase().contains("micromessenger"))
        {
            // `WechatBrowser#version` raises without a product named MicroMessenger.
            return product(agents, "MicroMessenger").map(|_| None);
        }
        if has_product(agents, "Vivaldi") {
            return not_checked;
        }
        if has_product(agents, "Chrome") || has_product(agents, "CriOS") {
            return Some(Self::chrome(agents));
        }
        if has_product(agents, "iTunes") {
            return not_checked;
        }
        if first
            .and_then(|a| a.comment.as_ref())
            .and_then(|c| c.first())
            .is_some_and(|c| {
                c.contains("PLAYSTATION 3")
                    || c.contains("PlayStation Vita")
                    || c.contains("PlayStation 4")
            })
        {
            // Its `browser` can be nil, which `allow_browser` calls `downcase` on.
            return None;
        }
        if agents.len() >= 3
            && agents[0].product == "Podcast"
            && agents[1].product == "Addict"
            && agents[2].product == "-"
        {
            return not_checked;
        }
        if product(agents, "AppleWebKit").is_some() || webkit_comment(agents).is_some() {
            return Some(Self::webkit(agents));
        }
        if first.is_some_and(|a| a.product == "Mozilla") {
            return Some(Self::gecko(agents));
        }
        let first_version = first.map_or("", |a| a.version);
        let media = agents.iter().any(|a| {
            (["NSPlayer", "Windows-Media-Player", "WMFSDK"].contains(&a.product)
                && !["4.1.0.3856", "7.10.0.3059", "7.0.0.1956"].contains(&first_version))
                || a.product == "AppleCoreMedia"
                || a.product == "Lavf"
                || (a.product == "NSPlayer" && first_version == "4.1.0.3856")
        });
        if media {
            return not_checked;
        }
        // Browsers::Base: the first product is the browser.
        Some(first.map(|a| Self {
            name: a.product,
            version: a.version.into(),
            application: Some(a),
        }))
    }

    /// `InternetExplorer#version`: `(MSIE\s|rv:)([\d\.]+)` in the first comment.
    fn internet_explorer(agents: &'b [Agent<'a>], comment: &[&'a str]) -> Self {
        let joined = comment.join("; ");
        let version = (0..joined.len()).find_map(|i| {
            let at = &joined[i..];
            let digits = match at.strip_prefix("MSIE") {
                Some(after) if after.bytes().next().is_some_and(is_space) => &after[1..],
                _ => at.strip_prefix("rv:")?,
            };
            let run = version_run(digits);
            (!run.is_empty()).then(|| run.to_string())
        });
        Self {
            name: "Internet Explorer",
            version: version.unwrap_or_default().into(),
            application: agents.first(),
        }
    }

    /// `Opera#version`.
    fn opera(agents: &'b [Agent<'a>]) -> Self {
        let first = agents.first();
        let mini = first
            .and_then(|a| a.comment.as_ref())
            .and_then(|c| c.iter().find(|c| c.contains("Opera Mini")));
        let version = if let Some(mini) = mini {
            find_after(mini, "Opera Mini/")
        } else if let Some(version) = product(agents, "Version") {
            version.version
        } else if let Some(opr) = product(agents, "OPR") {
            opr.version
        } else {
            first.map_or("", |a| a.version)
        };
        Self {
            name: "Opera",
            version: version.into(),
            application: first,
        }
    }

    /// `Chrome#browser` and `#version`.
    fn chrome(agents: &'b [Agent<'a>]) -> Option<Self> {
        if product(agents, "Iron").is_some() {
            return None;
        }
        let chrome = product(agents, "CriOS").or_else(|| product(agents, "Chrome"))?;
        Some(Self {
            name: "Chrome",
            version: chrome.version.into(),
            application: commented(agents),
        })
    }

    /// `Gecko#browser` and `#version`: Firefox is the only one checked.
    fn gecko(agents: &'b [Agent<'a>]) -> Option<Self> {
        let browser = ["PaleMoon", "Firefox", "Camino", "Iceweasel", "Seamonkey"]
            .into_iter()
            .find(|name| product(agents, name).is_some())?;
        if browser != "Firefox" {
            return None;
        }
        let firefox = product(agents, "Firefox")?.version;
        let first = agents.first();
        Some(Self {
            name: "Firefox",
            version: if firefox.is_empty() {
                first.map_or("", |a| a.version)
            } else {
                firefox
            }
            .into(),
            application: first,
        })
    }

    /// `Webkit#browser` and `#version`: Safari unless the OS says Android or it is a BlackBerry.
    fn webkit(agents: &'b [Agent<'a>]) -> Option<Self> {
        let application = commented(agents);
        let comment = application.and_then(|a| a.comment.as_deref());
        let os = comment.and_then(webkit_os);
        if os.as_deref().is_some_and(|os| os.contains("Android"))
            || comment.and_then(|c| c.first()) == Some(&"BB10")
        {
            return None;
        }
        let version: Cow<'a, str> = if let Some(version) = product(agents, "Version") {
            version.version.into()
        } else if let Some(ios) = os.as_deref().map(|os| find_after(os, "iOS "))
            && !ios.is_empty()
        {
            ios.to_string().into()
        } else {
            let build = product(agents, "AppleWebKit")
                .map(|a| a.version)
                .or_else(|| webkit_comment(agents))
                .unwrap_or("");
            BUILD_VERSIONS
                .iter()
                .find(|(b, _)| *b == build)
                .map_or("", |(_, v)| v)
                .into()
        };
        Some(Self {
            name: "Safari",
            version,
            application,
        })
    }
}

/// `Webkit::BuildVersions`: Safari's version from WebKit's build before Safari 3.
const BUILD_VERSIONS: [(&str, &str); 30] = [
    ("85.7", "1.0"),
    ("85.8.5", "1.0.3"),
    ("85.8.2", "1.0.3"),
    ("124", "1.2"),
    ("125.2", "1.2.2"),
    ("125.4", "1.2.3"),
    ("125.5.5", "1.2.4"),
    ("125.5.6", "1.2.4"),
    ("125.5.7", "1.2.4"),
    ("312.1.1", "1.3"),
    ("312.1", "1.3"),
    ("312.5", "1.3.1"),
    ("312.5.1", "1.3.1"),
    ("312.5.2", "1.3.1"),
    ("312.8", "1.3.2"),
    ("312.8.1", "1.3.2"),
    ("412", "2.0"),
    ("412.6", "2.0"),
    ("412.6.2", "2.0"),
    ("412.7", "2.0.1"),
    ("416.11", "2.0.2"),
    ("416.12", "2.0.2"),
    ("417.9", "2.0.3"),
    ("418", "2.0.3"),
    ("418.8", "2.0.4"),
    ("418.9", "2.0.4"),
    ("418.9.1", "2.0.4"),
    ("419", "2.0.4"),
    ("425.13", "2.2"),
    ("534.52.7", "5.1.2"),
];

/// `[\d\.]*` at the start of `text`.
fn version_run(text: &str) -> &str {
    let len = text
        .bytes()
        .take_while(|b| b.is_ascii_digit() || *b == b'.')
        .count();
    &text[..len]
}

/// `text[/#{prefix}([\d\.]+)/, 1]`: the first `prefix` followed by a digit or dot, or "".
fn find_after<'t>(text: &'t str, prefix: &str) -> &'t str {
    text.match_indices(prefix)
        .map(|(i, _)| version_run(&text[i + prefix.len()..]))
        .find(|run| !run.is_empty())
        .unwrap_or("")
}

/// `WEBKIT_VERSION_REGEXP` (`\AAppleWebKit\/[\d\.]+`, any case) on the first comment that has
/// it: the build.
fn webkit_comment<'a>(agents: &[Agent<'a>]) -> Option<&'a str> {
    agents
        .iter()
        .flat_map(|a| a.comment.iter().flatten())
        .find_map(|c| {
            let after = c
                .get(..12)?
                .eq_ignore_ascii_case("applewebkit/")
                .then(|| &c[12..])?;
            let run = version_run(after);
            (!run.is_empty()).then_some(run)
        })
}

/// `/Trident.+rv:/`.
fn trident_rv(text: &str) -> bool {
    text.find("Trident")
        .is_some_and(|i| text.get(i + 8..).is_some_and(|rest| rest.contains("rv:")))
}

/// `Webkit#os`.
fn webkit_os(comment: &[&str]) -> Option<String> {
    let first = comment.first()?;
    if first.contains("Windows NT") {
        normalize_os(Some(first))
    } else if comment.get(2).is_none() {
        normalize_os(comment.get(1).copied())
    } else if comment[1].contains("Android") {
        normalize_os(Some(comment[1]))
    } else if let Some(ios) = comment.iter().find(|c| ios_version(c).is_some()) {
        normalize_os(Some(ios))
    } else {
        normalize_os(Some(comment[2]))
    }
}

/// `OperatingSystems.normalize_os`, as far as `Webkit` reads it: whether it says Android, and
/// the iOS version.
fn normalize_os(os: Option<&str>) -> Option<String> {
    const WINDOWS: [&str; 13] = [
        "Windows NT 10.0",
        "Windows NT 6.3",
        "Windows NT 6.2",
        "Windows NT 6.1",
        "Windows NT 6.0",
        "Windows NT 5.2",
        "Windows NT 5.1",
        "Windows NT 5.01",
        "Windows NT 5.0",
        "Windows NT 4.0",
        "Windows 98",
        "Windows 95",
        "Windows CE",
    ];
    let os = os?;
    Some(if WINDOWS.contains(&os) {
        "Windows".into()
    } else if os.contains("Intel Mac OS X") || os.contains("PPC Mac OS X") {
        "OS X".into()
    } else if let Some(version) = ios_version(os) {
        format!("iOS {}", version.replace('_', "."))
    } else if chrome_os(os) {
        "ChromeOS".into()
    } else {
        os.into()
    })
}

/// `IOS_VERSION_REGEX` (`CPU (?:iPhone |iPod )?OS ([\d_]+) like Mac OS X`): the version.
fn ios_version(text: &str) -> Option<&str> {
    text.match_indices("CPU ").find_map(|(i, _)| {
        let after = &text[i + 4..];
        ["iPhone ", "iPod ", ""].into_iter().find_map(|device| {
            let rest = after.strip_prefix(device)?.strip_prefix("OS ")?;
            let len = rest
                .bytes()
                .take_while(|b| b.is_ascii_digit() || *b == b'_')
                .count();
            (len > 0 && rest[len..].starts_with(" like Mac OS X")).then(|| &rest[..len])
        })
    })
}

/// `/CrOS\s([^\s]+)\s(\d+(\.\d+)*)/`.
fn chrome_os(text: &str) -> bool {
    text.match_indices("CrOS").any(|(i, _)| {
        let b = &text.as_bytes()[i + 4..];
        if b.first().is_none_or(|&c| !is_space(c)) {
            return false;
        }
        let word = b[1..].iter().take_while(|&&c| !is_space(c)).count();
        word > 0
            && b.get(1 + word).is_some_and(|&c| is_space(c))
            && b.get(2 + word).is_some_and(u8::is_ascii_digit)
    })
}

// UserAgent::Version

/// `version < UserAgent::Version.new(minimum)`. A version that is not digits, or digits and a
/// dot, compares below anything else; one with a word in its first six parts too.
fn below(version: &str, minimum: &[u64]) -> bool {
    let b = version.as_bytes();
    let digits = b.iter().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 || !(digits == b.len() || b[digits] == b'.') {
        return true;
    }
    let parts = version_parts(version);
    for k in 0..6 {
        let want = minimum.get(k).copied().unwrap_or(0);
        let have = match parts.get(k) {
            None => 0,
            Some(Part::Word) => return true,
            Some(Part::Number(n)) => {
                let n = n.trim_start_matches('0');
                if n.len() > 19 {
                    return false;
                }
                n.parse::<u64>().unwrap_or(0)
            }
        };
        if have != want {
            return have < want;
        }
    }
    false
}

enum Part<'a> {
    Number(&'a str),
    Word,
}

/// `str.scan(/\d+|[A-Za-z][0-9A-Za-z-]*$/)`.
fn version_parts(version: &str) -> Vec<Part<'_>> {
    let b = version.as_bytes();
    let mut parts = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_digit() {
            let start = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            parts.push(Part::Number(&version[start..i]));
        } else if b[i].is_ascii_alphabetic()
            && b[i + 1..]
                .iter()
                .all(|c| c.is_ascii_alphanumeric() || *c == b'-')
        {
            parts.push(Part::Word);
            break;
        } else {
            i += 1;
        }
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value as Json;

    fn fixtures() -> Json {
        serde_json::from_str(
            &std::fs::read_to_string(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../fixtures/user_agents.json"
            ))
            .expect("rust/fixtures/user_agents.json"),
        )
        .expect("JSON")
    }

    /// `rust/fixtures/user_agents.txt` as `user_agents.rb` reads it.
    fn corpus() -> Vec<String> {
        std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../fixtures/user_agents.txt"
        ))
        .expect("rust/fixtures/user_agents.txt")
        .lines()
        .filter(|line| !line.starts_with('#') && !line.is_empty())
        .map(|line| match line {
            "(empty)" => String::new(),
            "(blank)" => " \t ".into(),
            line => line.into(),
        })
        .collect()
    }

    /// Where Rust may say "blocked" though Rails lets the agent through (see the module's docs).
    fn conservative(agent: &str) -> bool {
        !agent
            .bytes()
            .all(|b| b == b'\t' || (b' '..=b'~').contains(&b))
            || agent.contains("PLAYSTATION 3")
            || agent.contains("PlayStation Vita")
            || agent.contains("PlayStation 4")
            || agent.to_ascii_lowercase().contains("micromessenger")
    }

    #[test]
    fn agrees_with_rails_on_every_recorded_user_agent() {
        let fixtures = fixtures();
        let verdicts = fixtures["verdicts"].as_array().expect("verdicts");
        let corpus = corpus();
        assert!(corpus.len() >= 300, "{} user agents", corpus.len());
        assert_eq!(
            verdicts
                .iter()
                .map(|v| v["user_agent"].as_str().expect("user_agent"))
                .collect::<Vec<_>>(),
            corpus,
            "rust/fixtures/user_agents.json is stale: run rust/fixtures/write-session-fixtures"
        );
        let mut disagree = Vec::new();
        let mut counts = std::collections::BTreeMap::<(&str, bool), usize>::new();
        for verdict in verdicts {
            let agent = verdict["user_agent"].as_str().expect("user_agent");
            let rails = verdict["rails"].as_str().expect("rails");
            let rust = allows(agent.as_bytes());
            *counts.entry((rails, rust)).or_default() += 1;
            let ok = match rails {
                "allowed" => rust || conservative(agent),
                "blocked" | "error" => !rust,
                other => panic!("unknown verdict {other}"),
            };
            if !ok {
                disagree.push(format!("{rails} by Rails, Rust says {rust}: {agent:?}"));
            }
        }
        assert!(disagree.is_empty(), "{}", disagree.join("\n"));
        assert!(counts.get(&("allowed", true)).copied().unwrap_or(0) > 150);
        assert!(counts.get(&("blocked", false)).copied().unwrap_or(0) > 50);
    }

    #[test]
    fn refuses_only_what_rails_blocks() {
        let fixtures = fixtures();
        let verdicts = fixtures["verdicts"].as_array().expect("verdicts");
        let mut refused = 0;
        for verdict in verdicts {
            let agent = verdict["user_agent"].as_str().expect("user_agent");
            if refuses(agent.as_bytes()) {
                refused += 1;
                assert_eq!(verdict["rails"], "blocked", "Rust refuses {agent:?}");
                assert!(!allows(agent.as_bytes()));
            }
        }
        assert!(refused > 50, "{refused} refused");
        assert!(refuses(
            b"Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/15.6 Safari/605.1.15"
        ));
        assert!(!refuses(
            b"facebookexternalhit/1.1 Version/15.6 Safari/605.1.15"
        ));
        assert!(!refuses(b""));
    }

    #[test]
    fn hard_codes_what_application_controller_says() {
        let fixtures = fixtures();
        let supported = fixtures["supported_browsers"]
            .as_object()
            .expect("supported_browsers");
        assert_eq!(supported.len(), SUPPORTED_BROWSERS.len());
        for (name, minimum) in SUPPORTED_BROWSERS {
            let expected = match minimum {
                Minimum::Never => Json::Bool(false),
                Minimum::Version(parts) => Json::String(
                    parts
                        .iter()
                        .map(u64::to_string)
                        .collect::<Vec<_>>()
                        .join("."),
                ),
            };
            assert_eq!(supported[name], expected, "{name}");
        }
        assert_eq!(
            fixtures["link_preview_crawler"],
            "(?i-mx:facebookexternalhit|Facebot)"
        );
        assert_eq!(fixtures["gems"]["actionpack"], "8.1.4");
        assert_eq!(fixtures["gems"]["useragent"], "0.16.11");
    }

    /// Each answer checked against `UserAgent::Version#<` in Ruby.
    #[test]
    fn compares_versions_as_useragent_does() {
        assert!(below("16.3.1", &[16, 4]));
        assert!(!below("16.4", &[16, 4]));
        assert!(!below("16.4.0.0.0.0.1", &[16, 4]));
        assert!(below("16", &[16, 4]));
        assert!(!below("17", &[16, 4]));
        assert!(below("abc", &[111]));
        assert!(below("W.X.Y.Z", &[111]));
        assert!(below("110.0b1", &[111]));
        assert!(below("111.0b1", &[111]));
        assert!(!below("111.0.0.0.0.0.1", &[111]));
        assert!(!below("111.0.0.0.0.1x", &[111]));
        assert!(below("111.x", &[111, 0, 1]));
        assert!(!below("0111", &[111]));
        assert!(!below("99999999999999999999999", &[111]));
        assert!(below("1a", &[1]));
    }

    /// Checked against `UserAgent.parse` in Ruby.
    #[test]
    fn parses_as_the_matcher_does() {
        let agents = parse("\"\"/x Mozilla/5.0 (a; b; ) Foo,gzip(gfe) Bar/ (c) Baz/1,gzip(gfe) Q");
        let seen: Vec<_> = agents
            .iter()
            .map(|a| (a.product, a.version, a.comment.clone()))
            .collect();
        assert_eq!(
            seen,
            vec![
                ("\"", "x", None),
                ("Mozilla", "5.0", Some(vec!["a", "b"])),
                ("Foo,gzip(gfe)", "", None),
                ("Bar", "", Some(vec!["c"])),
                ("Baz", "1", None),
                ("Q", "", None),
            ]
        );
        assert!(parse("/x").is_empty());
    }

    #[test]
    fn real_browsers_are_answered_by_rust() {
        for agent in [
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
            "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1",
            "Mozilla/5.0 (Linux; Android 6.0.1; Nexus 5X Build/MMB29P) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.6778.69 Mobile Safari/537.36 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)",
        ] {
            assert!(allows(agent.as_bytes()), "{agent}");
        }
        assert!(!allows(
            b"Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/15.6 Safari/605.1.15"
        ));
        assert!(!allows("Mozilla/5.0 (Ä) Chrome/131.0".as_bytes()));
    }
}
