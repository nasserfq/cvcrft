//! `SeeraEmail` (packs/accounts/app/services/seera_email.rb): the bilingual email, Arabic then
//! English, with both subjects in the subject line. Its frame is `emails/message.{html,text}.erb`
//! and each kind's body `emails/_<kind>.{html,text}.erb` (packs/accounts/app/views/emails/),
//! written out here as Erubi renders them (its trimming: a `<% %>` line alone leaves nothing), with
//! the copy read from config/locales/emails.{ar,en}.yml, built into the binary.
//!
//! The HTML is escaped as ERB escapes it (`ERB::Util.html_escape`); the text part is not (Rails
//! does not escape a `text` template). `rust/fixtures/emails/` holds what Rails renders
//! (`rust/fixtures/emails.rb`), and the tests compare the bytes: a change to the views or the copy
//! fails them until this file follows.
//!
//! Only `otp` is ported (`SendOtpEmailJob`); `welcome` and `notification` (the admin's batch
//! emails) stay in Rails.

use std::sync::OnceLock;

use yaml_rust2::{Yaml, YamlLoader};

use crate::units::html::views::html_escape;

const LOCALES: [&str; 2] = ["ar", "en"];
const SITE_URL: &str = "https://cvcrft.com";
const LOGO_URL: &str = "https://cvcrft.com/email-logo.png";
const FONT: &str = "'Bricolage Grotesque', 'Readex Pro', 'Segoe UI', Tahoma, Arial, sans-serif";

/// `SeeraEmail::STYLES`, with `FONT` in place.
fn style(name: &str) -> String {
    match name {
        "h1" => format!(
            "margin:0 0 12px;font-family:{FONT};font-size:24px;line-height:1.35;font-weight:600;color:#eef3ee;"
        ),
        "p" => format!(
            "margin:0 0 16px;font-family:{FONT};font-size:16px;line-height:1.75;color:rgba(238,243,238,0.82);"
        ),
        "muted" => format!(
            "margin:0 0 16px;font-family:{FONT};font-size:14px;line-height:1.7;color:rgba(238,243,238,0.55);"
        ),
        "code" => "margin:8px 0 20px;padding:18px 12px;font-family:'JetBrains Mono', Menlo, Consolas, monospace;font-size:34px;line-height:1;font-weight:700;letter-spacing:10px;text-align:center;color:#d6b877;background:#0b1a12;border:1px solid rgba(214,184,119,0.45);border-radius:16px;".to_string(),
        _ => unreachable!("no SeeraEmail::STYLES[:{name}]"),
    }
}

/// One email: what `AmazonSesService#send_email` gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Email {
    pub subject: String,
    pub html: String,
    pub text: String,
}

/// The `emails` copy of both locales.
struct Copy {
    ar: Yaml,
    en: Yaml,
}

fn copy() -> &'static Copy {
    static COPY: OnceLock<Copy> = OnceLock::new();
    COPY.get_or_init(|| {
        // Read from the repository at first use, as other units read config/: the image's
        // front-door build stage has only rust/app.
        let read = |name: &str| {
            let path = std::path::Path::new(crate::original::ROOT)
                .join("config/locales")
                .join(name);
            std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        };
        let load = |text: &str, locale: &str| {
            let docs = YamlLoader::load_from_str(text).expect("config/locales/emails.*.yml");
            docs[0][locale]["emails"].clone()
        };
        Copy {
            ar: load(&read("emails.ar.yml"), "ar"),
            en: load(&read("emails.en.yml"), "en"),
        }
    })
}

/// `I18n.t("emails.<key>", locale:)`. Every key used here is in both files (a test renders them).
fn t(locale: &str, key: &str) -> String {
    let mut node = match locale {
        "ar" => &copy().ar,
        _ => &copy().en,
    };
    for part in key.split('.') {
        node = &node[part];
    }
    node.as_str()
        .unwrap_or_else(|| panic!("no emails.{key} in {locale}"))
        .to_string()
}

/// `LOCALES.map { |locale| I18n.t(key, locale:) }.join(separator)`.
fn both_languages(key: &str, separator: &str) -> String {
    LOCALES.map(|locale| t(locale, key)).join(separator)
}

/// `SeeraEmail.otp(code)`.
pub fn otp(code: &str) -> Email {
    let subject = both_languages("otp.subject", " | ");
    let preheader = both_languages("otp.preheader", " · ");
    let html = frame_html(&subject, &preheader, |locale| otp_html(locale, code));
    let text = frame_text(|locale| otp_text(locale, code));
    Email {
        subject,
        html,
        text,
    }
}

/// `emails/_otp.html.erb`.
fn otp_html(locale: &str, code: &str) -> String {
    let e = html_escape;
    format!(
        "<h1 style=\"{h1}\">{heading}</h1>\n\
         <p style=\"{p}\">{intro}</p>\n\
         <div class=\"sr-code\" dir=\"ltr\" style=\"{code_style}\">{code}</div>\n\
         <p style=\"{p}\"><strong style=\"color:#eef3ee;\">{expiry}</strong></p>\n\
         <p style=\"{muted}\">{ignore}</p>\n",
        h1 = e(&style("h1")),
        heading = e(&t(locale, "otp.heading")),
        p = e(&style("p")),
        intro = e(&t(locale, "otp.intro")),
        code_style = e(&style("code")),
        code = e(code),
        expiry = e(&t(locale, "otp.expiry")),
        muted = e(&style("muted")),
        ignore = e(&t(locale, "otp.ignore")),
    )
}

/// `emails/_otp.text.erb`.
fn otp_text(locale: &str, code: &str) -> String {
    format!(
        "{heading}\n\n{intro}\n\n    {code}\n\n{expiry}\n{ignore}\n",
        heading = t(locale, "otp.heading"),
        intro = t(locale, "otp.intro"),
        expiry = t(locale, "otp.expiry"),
        ignore = t(locale, "otp.ignore"),
    )
}

/// `emails/message.html.erb` around a kind's body.
fn frame_html(subject: &str, preheader: &str, body: impl Fn(&str) -> String) -> String {
    let e = html_escape;
    let font = e(FONT);
    let mut out = String::new();
    out.push_str(&format!(
        r##"<!DOCTYPE html>
<html lang="ar" dir="rtl">
<head>
  <meta charset="UTF-8">
  <meta name="viewport" content="width=device-width, initial-scale=1.0">
  <meta name="color-scheme" content="dark">
  <meta name="supported-color-schemes" content="dark">
  <title>{subject}</title>
  <link href="https://fonts.googleapis.com/css2?family=Bricolage+Grotesque:wght@400;600;700&family=Readex+Pro:wght@400;600&display=swap" rel="stylesheet">
  <style>
    body {{ margin: 0; padding: 0; background: #07120d; }}
    a {{ color: #d6b877; }}
    @media (max-width: 600px) {{
      .sr-card {{ padding: 26px 22px !important; }}
      .sr-code {{ font-size: 28px !important; letter-spacing: 6px !important; }}
    }}
  </style>
</head>
<body style="margin:0;padding:0;background:#07120d;color:#eef3ee;">
  <div style="display:none;max-height:0;overflow:hidden;opacity:0;">{preheader}</div>
  <table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0" bgcolor="#07120d" style="background-color:#07120d;background-image:radial-gradient(circle at 85% 0%, rgba(0,150,85,0.30), rgba(0,150,85,0) 55%), radial-gradient(circle at 0% 100%, rgba(214,184,119,0.12), rgba(214,184,119,0) 50%);">
    <tr>
      <td align="center" style="padding:36px 16px 40px;">
        <table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0" style="max-width:560px;">
          <tr>
            <td align="center" style="padding:0 0 28px;">
              <a href="{SITE_URL}" style="text-decoration:none;color:#eef3ee;">
                <img src="{LOGO_URL}" width="52" height="52" alt="Seera" style="display:block;margin:0 auto 10px;border:0;border-radius:14px;">
                <span style="font-family:{font};font-size:22px;font-weight:600;color:#eef3ee;">سيرة <span style="color:#d6b877;">·</span> Seera</span>
              </a>
            </td>
          </tr>
"##,
        subject = e(subject),
        preheader = e(preheader),
    ));
    for locale in LOCALES {
        let rtl = locale == "ar";
        out.push_str(&format!(
            r##"              <tr>
                <td class="sr-card" dir="{dir}" lang="{locale}" bgcolor="#0f1f17" style="padding:34px 36px;text-align:{align};background-color:#0f1f17;background-image:linear-gradient(155deg, rgba(255,255,255,0.08), rgba(255,255,255,0.02));border:1px solid rgba(255,255,255,0.13);border-radius:24px;">
                  <p style="margin:0 0 18px;font-family:{font};font-size:12px;font-weight:600;letter-spacing:{spacing};text-transform:uppercase;color:#d6b877;">{label}</p>
                  {body}
                  <p style="margin:24px 0 0;font-family:{font};font-size:15px;line-height:1.7;color:rgba(238,243,238,0.82);">{signoff}<br><span style="color:#eef3ee;font-weight:600;">{team}</span></p>
                </td>
              </tr>
              <tr><td style="height:16px;line-height:16px;font-size:0;">&nbsp;</td></tr>
"##,
            dir = if rtl { "rtl" } else { "ltr" },
            align = if rtl { "right" } else { "left" },
            spacing = if rtl { "0" } else { "1.5px" },
            label = e(&t(locale, "language_label")),
            body = body(locale),
            signoff = e(&t(locale, "signoff")),
            team = e(&t(locale, "team")),
        ));
    }
    out.push_str(&format!(
        r#"          <tr>
            <td align="center" style="padding:12px 8px 0;font-family:{font};font-size:13px;line-height:1.8;color:rgba(238,243,238,0.45);">
              <div dir="rtl" lang="ar">{automated_ar}</div>
              <div dir="ltr" lang="en">{automated_en}</div>
              <div style="padding-top:8px;"><a href="{SITE_URL}" style="color:#d6b877;text-decoration:none;">cvcrft.com</a></div>
            </td>
          </tr>
        </table>
      </td>
    </tr>
  </table>
</body>
</html>
"#,
        automated_ar = e(&t("ar", "automated")),
        automated_en = e(&t("en", "automated")),
    ));
    out
}

/// `emails/message.text.erb` around a kind's body.
fn frame_text(body: impl Fn(&str) -> String) -> String {
    let mut out = String::new();
    for locale in LOCALES {
        out.push_str(&format!(
            "{label}\n\n{body}\n\n{signoff}\n{team}\n\n----------------------------------------\n\n",
            label = t(locale, "language_label"),
            body = body(locale),
            signoff = t(locale, "signoff"),
            team = t(locale, "team"),
        ));
    }
    out.push_str(&format!(
        "{}\n{}\n{SITE_URL}\n",
        t("ar", "automated"),
        t("en", "automated")
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What Rails renders for `SeeraEmail.otp("042917")` (rust/fixtures/emails.rb).
    #[test]
    fn renders_the_otp_email_as_rails_does() {
        let email = otp("042917");
        assert_eq!(
            email.subject,
            include_str!("../../../fixtures/emails/otp.subject")
        );
        assert_eq!(
            email.text,
            include_str!("../../../fixtures/emails/otp.text")
        );
        let rails = include_str!("../../../fixtures/emails/otp.html");
        for (line, (ours, theirs)) in email.html.lines().zip(rails.lines()).enumerate() {
            assert_eq!(ours, theirs, "line {}", line + 1);
        }
        assert_eq!(email.html, rails);
    }
}
