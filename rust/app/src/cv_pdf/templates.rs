//! The ATS templates, ported from `AtsTemplatePdfService` (the ten presets of
//! `AtsStylePresets::AtsStyleCatalog`) and `AtsPdfGenerator` (`original_classic`, the legacy
//! Classic 01 layout), call for call. Each `pdf.*` call of the Ruby is the same call on
//! `prawn::Document`, in the same order with the same values.

use super::prawn::{Align, Document, Piece, Result, TextOptions, Unsupported, ruby_strip};
use super::text::{blank, legacy_responsibilities, normalize_summary, presence, responsibilities};

/// The résumé columns the renderers read.
#[derive(Clone, Debug, Default)]
pub struct Resume {
    pub complete_name: Option<String>,
    pub email: Option<String>,
    pub phone_number: Option<String>,
    pub city: Option<String>,
    pub country: Option<String>,
    pub professional_summary: Option<String>,
    pub professional_summary_english: Option<String>,
    /// `resume.work_experiences`, in the association's (unordered) order.
    pub work_experiences: Vec<Experience>,
}

#[derive(Clone, Debug, Default)]
pub struct Experience {
    pub job_title: Option<String>,
    pub company: Option<String>,
    pub start_date: Option<String>,
    pub end_date: Option<String>,
    pub is_current: Option<bool>,
    pub responsibilities: Option<String>,
}

/// The `data` hash the services pass (`ResumePdfService.generate_pdf`).
#[derive(Clone, Debug, Default)]
pub struct Data {
    pub professional_summary: Option<String>,
    pub educations: Vec<Education>,
    pub skills: Vec<Skill>,
    pub certifications: Vec<Certification>,
    pub languages: Vec<Language>,
}

#[derive(Clone, Debug, Default)]
pub struct Education {
    pub degree: Option<String>,
    pub institution: Option<String>,
    pub start_date: Option<String>,
    pub end_date: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Skill {
    pub category: Option<String>,
    pub details: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Certification {
    pub name: Option<String>,
    pub organization: Option<String>,
    pub date: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Language {
    pub language: Option<String>,
    pub proficiency: Option<String>,
}

/// `AtsStylePresets::Base.config` and each preset's changes (`AtsTemplates::Base.config` is the
/// same).
#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub margin: f64,
    pub name_size: f64,
    pub contact_size: f64,
    pub section_title_size: f64,
    pub subheading_size: f64,
    pub body_size: f64,
    pub meta_size: f64,
    pub header_gap: f64,
    pub title_gap: f64,
    pub section_gap: f64,
    pub item_gap: f64,
    pub title_company_gap: f64,
    pub company_bullet_gap: f64,
    pub bullet_block_gap: f64,
    pub bullet_gap: f64,
    pub experience_gap: f64,
    pub details_indent: f64,
    pub bullet_indent: f64,
    pub detail_gap: f64,
    pub body_leading: f64,
}

pub const BASE: Config = Config {
    margin: 36.0,
    name_size: 20.0,
    contact_size: 10.0,
    section_title_size: 13.0,
    subheading_size: 11.0,
    body_size: 10.0,
    meta_size: 10.0,
    header_gap: 20.0,
    title_gap: 10.0,
    section_gap: 15.0,
    item_gap: 5.0,
    title_company_gap: 2.0,
    company_bullet_gap: 4.0,
    bullet_block_gap: 5.0,
    bullet_gap: 4.0,
    experience_gap: 12.0,
    details_indent: 15.0,
    bullet_indent: 6.0,
    detail_gap: 2.0,
    body_leading: 2.0,
};

/// Which renderer draws a style, with its keyword options.
#[derive(Clone, Copy, Debug)]
pub enum Layout {
    /// `AtsPdfGenerator` with Classic 01.
    Legacy,
    SingleColumn,
    ProfileBand {
        band_color: [u8; 3],
    },
    TwoColumn {
        left_width_ratio: f64,
        sidebar_title: &'static str,
        sidebar: &'static [Side],
        main: &'static [Main],
    },
    Corporate,
    Infographic,
    Clean,
    BusinessAdmin,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Contact,
    Languages,
    Skills,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Main {
    Summary,
    Education,
    Skills,
    WorkExperience,
    Certifications,
}

pub struct Template {
    pub key: &'static str,
    pub layout: Layout,
    pub config: Config,
}

/// `AtsStyleCatalog.styles`, in order (the first is the default).
pub const TEMPLATES: [Template; 11] = [
    Template {
        key: "original_classic",
        layout: Layout::Legacy,
        config: BASE,
    },
    Template {
        key: "harvard_classic",
        layout: Layout::SingleColumn,
        config: BASE,
    },
    Template {
        key: "white_black_engineering",
        layout: Layout::TwoColumn {
            left_width_ratio: 0.28,
            sidebar_title: "TECH PROFILE",
            sidebar: &[Side::Contact, Side::Skills, Side::Languages],
            main: &[
                Main::Summary,
                Main::Education,
                Main::WorkExperience,
                Main::Certifications,
            ],
        },
        config: Config {
            margin: 32.0,
            name_size: 19.0,
            section_title_size: 12.0,
            body_size: 9.0,
            meta_size: 9.0,
            header_gap: 14.0,
            section_gap: 10.0,
            item_gap: 3.0,
            ..BASE
        },
    },
    Template {
        key: "simple_clean_gray",
        layout: Layout::ProfileBand {
            band_color: [0x6B, 0x72, 0x80],
        },
        config: BASE,
    },
    Template {
        key: "minimalist_real_estate",
        layout: Layout::TwoColumn {
            left_width_ratio: 0.24,
            sidebar_title: "PROFILE SNAPSHOT",
            sidebar: &[Side::Contact, Side::Languages],
            main: &[
                Main::Summary,
                Main::Education,
                Main::Skills,
                Main::WorkExperience,
                Main::Certifications,
            ],
        },
        config: Config {
            name_size: 21.0,
            section_title_size: 12.0,
            header_gap: 18.0,
            section_gap: 12.0,
            ..BASE
        },
    },
    Template {
        key: "two_column_corporate",
        layout: Layout::TwoColumn {
            left_width_ratio: 0.32,
            sidebar_title: "CORPORATE PROFILE",
            sidebar: &[Side::Contact, Side::Languages, Side::Skills],
            main: &[
                Main::Summary,
                Main::Education,
                Main::WorkExperience,
                Main::Certifications,
            ],
        },
        config: Config {
            margin: 34.0,
            section_title_size: 12.0,
            body_size: 9.0,
            details_indent: 12.0,
            ..BASE
        },
    },
    Template {
        key: "blue_minimal_professional",
        layout: Layout::ProfileBand {
            band_color: [0x1E, 0x3A, 0x8A],
        },
        config: Config {
            margin: 35.0,
            section_title_size: 13.0,
            header_gap: 16.0,
            section_gap: 14.0,
            ..BASE
        },
    },
    Template {
        key: "black_white_corporate",
        layout: Layout::Corporate,
        config: Config {
            margin: 38.0,
            section_title_size: 14.0,
            header_gap: 22.0,
            section_gap: 16.0,
            ..BASE
        },
    },
    Template {
        key: "infographic_light",
        layout: Layout::Infographic,
        config: Config {
            margin: 33.0,
            body_size: 9.0,
            meta_size: 9.0,
            section_gap: 11.0,
            item_gap: 3.0,
            ..BASE
        },
    },
    Template {
        key: "clean_single_column",
        layout: Layout::Clean,
        config: BASE,
    },
    Template {
        key: "business_admin_modern",
        layout: Layout::BusinessAdmin,
        config: Config {
            margin: 40.0,
            name_size: 22.0,
            section_title_size: 13.0,
            header_gap: 22.0,
            ..BASE
        },
    },
];

/// `AtsTemplatePdfService.normalize_template_key`: a known key, else the first style's.
pub fn template(key: &str) -> &'static Template {
    TEMPLATES
        .iter()
        .find(|template| template.key == key)
        .unwrap_or(&TEMPLATES[0])
}

/// `to_s`.
fn s(value: &Option<String>) -> &str {
    value.as_deref().unwrap_or("")
}

/// `to_s.strip`.
fn st(value: &Option<String>) -> &str {
    ruby_strip(s(value))
}

/// `"#{email} | #{phone} | #{[city, country].compact.join(', ')}"`.
fn contact_line(resume: &Resume) -> String {
    let place: Vec<&str> = [&resume.city, &resume.country]
        .into_iter()
        .filter_map(|v| v.as_deref())
        .collect();
    format!(
        "{} | {} | {}",
        s(&resume.email),
        s(&resume.phone_number),
        place.join(", ")
    )
}

/// The summary every layout draws: the data's, else the English one, else the stored one.
fn summary(resume: &Resume, data: &Data) -> Result<String> {
    let data_summary = ruby_strip(s(&data.professional_summary));
    let chosen = presence(Some(data_summary))
        .or_else(|| presence(resume.professional_summary_english.as_deref()))
        .or_else(|| presence(resume.professional_summary.as_deref()));
    Ok(normalize_summary(chosen)?.unwrap_or_else(|| "No professional summary available".into()))
}

/// `bounds.width / 2` on the Integer Ruby holds.
fn half(width: f64) -> Result<f64> {
    if width.fract() != 0.0 {
        return Err(Unsupported(format!("a width of {width}")));
    }
    Ok((width / 2.0).floor())
}

pub fn render(pdf: &mut Document, template: &Template, resume: &Resume, data: &Data) -> Result<()> {
    let config = &template.config;
    match template.layout {
        Layout::Legacy => legacy(pdf, resume, data, config),
        Layout::SingleColumn => {
            header(pdf, resume, config, Align::Center)?;
            main_sections(pdf, resume, data, config)
        }
        Layout::ProfileBand { band_color } => {
            pdf.fill_color(band_color);
            let width = pdf.bounds_width();
            pdf.fill_rectangle_here(width, 46.0);
            pdf.fill_color([0xFF, 0xFF, 0xFF]);
            pdf.move_down(8.0);
            let name = st(&resume.complete_name).to_string();
            pdf.text(
                &name,
                TextOptions::size(config.name_size)
                    .bold()
                    .align(Align::Center),
            )?;
            pdf.text(
                &contact_line(resume),
                TextOptions::size(config.contact_size).align(Align::Center),
            )?;
            pdf.move_down(18.0);
            pdf.fill_color([0, 0, 0]);
            main_sections(pdf, resume, data, config)
        }
        Layout::TwoColumn {
            left_width_ratio,
            sidebar_title,
            sidebar,
            main,
        } => two_column(
            pdf,
            resume,
            data,
            config,
            left_width_ratio,
            sidebar_title,
            sidebar,
            main,
        ),
        Layout::Corporate => {
            header(pdf, resume, config, Align::Left)?;
            pdf.move_down(2.0);
            pdf.stroke_horizontal_rule();
            pdf.move_down(10.0);
            main_sections(pdf, resume, data, config)
        }
        Layout::Infographic => infographic(pdf, resume, data, config),
        Layout::Clean => {
            header(pdf, resume, config, Align::Center)?;
            summary_clean(pdf, resume, data, config)?;
            education_clean(pdf, data, config)?;
            work_experience_clean(pdf, resume, config)?;
            skills_clean(pdf, data, config)?;
            certifications_clean(pdf, data, config)?;
            languages_clean(pdf, data, config)
        }
        Layout::BusinessAdmin => {
            header(pdf, resume, config, Align::Center)?;
            render_summary(pdf, resume, data, config)?;
            work_experience(pdf, resume, config)?;
            education(pdf, data, config)?;
            certifications(pdf, data, config)?;
            skills(pdf, data, config)?;
            languages(pdf, data, config)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn two_column(
    pdf: &mut Document,
    resume: &Resume,
    data: &Data,
    config: &Config,
    left_width_ratio: f64,
    sidebar_title: &str,
    sidebar: &[Side],
    main: &[Main],
) -> Result<()> {
    header(pdf, resume, config, Align::Left)?;
    pdf.move_down(8.0);
    let width = pdf.bounds_width();
    let left_width = (width * left_width_ratio).trunc();
    let right_width = width - left_width - 14.0;
    side_by_side(
        pdf,
        (0.0, left_width),
        (left_width + 14.0, right_width),
        |pdf| {
            section_title(pdf, sidebar_title, config)?;
            pdf.move_down(2.0);
            if sidebar.contains(&Side::Contact) {
                section_subtitle(pdf, "Contact")?;
                pdf.text(s(&resume.email), TextOptions::size(config.body_size))?;
                pdf.text(s(&resume.phone_number), TextOptions::size(config.body_size))?;
                let place: Vec<&str> = [&resume.city, &resume.country]
                    .into_iter()
                    .filter_map(|v| v.as_deref())
                    .collect();
                pdf.text(&place.join(", "), TextOptions::size(config.body_size))?;
                pdf.move_down(8.0);
            }
            if sidebar.contains(&Side::Languages) {
                languages_sidebar(pdf, data, config)?;
                pdf.move_down(8.0);
            }
            if sidebar.contains(&Side::Skills) {
                skills_sidebar(pdf, data, config)?;
            }
            Ok(())
        },
        |pdf| {
            for section in main {
                match section {
                    Main::Summary => render_summary(pdf, resume, data, config)?,
                    Main::Education => education(pdf, data, config)?,
                    Main::Skills => skills(pdf, data, config)?,
                    Main::WorkExperience => work_experience(pdf, resume, config)?,
                    Main::Certifications => certifications(pdf, data, config)?,
                }
            }
            Ok(())
        },
    )
}

fn infographic(pdf: &mut Document, resume: &Resume, data: &Data, config: &Config) -> Result<()> {
    header(pdf, resume, config, Align::Center)?;
    pdf.move_down(10.0);
    render_summary(pdf, resume, data, config)?;
    let width = pdf.bounds_width();
    let left_width = (width * 0.50).trunc();
    let right_width = width - left_width - 10.0;
    side_by_side(
        pdf,
        (0.0, left_width),
        (left_width + 10.0, right_width),
        |pdf| {
            education(pdf, data, config)?;
            certifications(pdf, data, config)
        },
        |pdf| {
            skills(pdf, data, config)?;
            languages(pdf, data, config)
        },
    )?;
    pdf.move_down(8.0);
    work_experience(pdf, resume, config)
}

/// `render_side_by_side`: both columns from the same place, then on below the one that ended
/// lower.
fn side_by_side(
    pdf: &mut Document,
    left_column: (f64, f64),
    right_column: (f64, f64),
    left: impl FnOnce(&mut Document) -> Result<()>,
    right: impl FnOnce(&mut Document) -> Result<()>,
) -> Result<()> {
    let start_page = pdf.page_number();
    let top = pdf.cursor();
    let mut ends = Vec::with_capacity(2);
    pdf.go_to_page(start_page);
    pdf.flowing_box(left_column.0, top, left_column.1, left)?;
    ends.push((pdf.page_number(), pdf.y));
    pdf.go_to_page(start_page);
    pdf.flowing_box(right_column.0, top, right_column.1, right)?;
    ends.push((pdf.page_number(), pdf.y));
    // `ends.max_by { |page, y| [page, -y] }`: the first of equals.
    let mut best = ends[0];
    if (ends[1].0, -ends[1].1) > (best.0, -best.1) {
        best = ends[1];
    }
    pdf.go_to_page(best.0);
    pdf.y = best.1;
    Ok(())
}

fn header(pdf: &mut Document, resume: &Resume, config: &Config, align: Align) -> Result<()> {
    pdf.text(
        st(&resume.complete_name),
        TextOptions::size(config.name_size).bold().align(align),
    )?;
    pdf.text(
        &contact_line(resume),
        TextOptions::size(config.contact_size).align(align),
    )?;
    pdf.move_down(config.header_gap);
    Ok(())
}

fn section_title(pdf: &mut Document, title: &str, config: &Config) -> Result<()> {
    pdf.text(title, TextOptions::size(config.section_title_size).bold())?;
    pdf.stroke_horizontal_rule();
    pdf.move_down(config.title_gap);
    Ok(())
}

fn section_subtitle(pdf: &mut Document, title: &str) -> Result<()> {
    pdf.text(&title.to_uppercase(), TextOptions::size(9.0).bold())?;
    pdf.move_down(2.0);
    Ok(())
}

fn main_sections(pdf: &mut Document, resume: &Resume, data: &Data, config: &Config) -> Result<()> {
    render_summary(pdf, resume, data, config)?;
    education(pdf, data, config)?;
    work_experience(pdf, resume, config)?;
    skills(pdf, data, config)?;
    certifications(pdf, data, config)?;
    languages(pdf, data, config)
}

fn languages_sidebar(pdf: &mut Document, data: &Data, config: &Config) -> Result<()> {
    if data.languages.is_empty() {
        return Ok(());
    }
    section_subtitle(pdf, "Languages")?;
    for language in &data.languages {
        if blank(st(&language.language)) && blank(st(&language.proficiency)) {
            continue;
        }
        let proficiency = st(&language.proficiency).to_string();
        pdf.float(|pdf| {
            pdf.text(
                &proficiency,
                TextOptions::size(config.meta_size).align(Align::Right),
            )
        })?;
        pdf.text(
            st(&language.language),
            TextOptions::size(config.body_size).bold(),
        )?;
        pdf.move_down(1.0);
    }
    Ok(())
}

fn skills_sidebar(pdf: &mut Document, data: &Data, config: &Config) -> Result<()> {
    if data.skills.is_empty() {
        return Ok(());
    }
    section_subtitle(pdf, "Skills")?;
    for skill in &data.skills {
        if blank(st(&skill.category)) && blank(st(&skill.details)) {
            continue;
        }
        pdf.text(
            &format!("{}:", s(&skill.category)),
            TextOptions::size(config.body_size).bold(),
        )?;
        let details = st(&skill.details).to_string();
        pdf.indent(8.0, 0.0, |pdf| {
            pdf.text(&details, TextOptions::size(config.body_size))
        })?;
        pdf.move_down(2.0);
    }
    Ok(())
}

fn render_summary(pdf: &mut Document, resume: &Resume, data: &Data, config: &Config) -> Result<()> {
    section_title(pdf, "PROFESSIONAL SUMMARY", config)?;
    let summary = summary(resume, data)?;
    pdf.text(
        &summary,
        TextOptions::size(config.body_size).leading(config.body_leading),
    )?;
    pdf.move_down(config.section_gap);
    Ok(())
}

fn education(pdf: &mut Document, data: &Data, config: &Config) -> Result<()> {
    section_title(pdf, "EDUCATION", config)?;
    for education in &data.educations {
        let date_text = format!("{} - {}", s(&education.start_date), s(&education.end_date));
        pdf.float(|pdf| {
            pdf.text(
                &date_text,
                TextOptions::size(config.meta_size).align(Align::Right),
            )
        })?;
        pdf.text(
            st(&education.degree),
            TextOptions::size(config.subheading_size).bold(),
        )?;
        pdf.text(
            st(&education.institution),
            TextOptions::size(config.body_size),
        )?;
        pdf.move_down(config.item_gap);
    }
    pdf.move_down(config.section_gap);
    Ok(())
}

fn date_line(experience: &Experience) -> String {
    let end = if experience.is_current == Some(true) {
        "Present"
    } else {
        s(&experience.end_date)
    };
    format!("{} - {}", s(&experience.start_date), end)
}

fn work_experience(pdf: &mut Document, resume: &Resume, config: &Config) -> Result<()> {
    if resume.work_experiences.is_empty() {
        return Ok(());
    }
    section_title(pdf, "WORK EXPERIENCE", config)?;
    for experience in newest_first(&resume.work_experiences)? {
        let date_text = date_line(experience);
        pdf.float(|pdf| {
            pdf.text(
                &date_text,
                TextOptions::size(config.meta_size).align(Align::Right),
            )
        })?;
        pdf.text(
            st(&experience.job_title),
            TextOptions::size(config.subheading_size).bold(),
        )?;
        pdf.text(st(&experience.company), TextOptions::size(config.body_size))?;
        pdf.move_down(config.company_bullet_gap);
        for item in responsibilities(experience.responsibilities.as_deref())? {
            if blank(&item) {
                continue;
            }
            let line = format!("• {}", ruby_strip(&item));
            pdf.indent(config.bullet_indent, 0.0, |pdf| {
                pdf.text(&line, TextOptions::size(config.body_size))
            })?;
        }
        pdf.move_down(config.experience_gap);
    }
    Ok(())
}

/// A date as `parse_resume_date` reads it, as a Julian day; `None` for blank or unreadable.
/// Text none of its patterns match goes to `date_parse`. Never `Err`.
fn resume_date(value: Option<&str>, today: i64) -> Result<Option<i64>> {
    let text = ruby_strip(value.unwrap_or(""));
    if blank(text) {
        return Ok(None);
    }
    let lower = text.to_ascii_lowercase();
    if lower == "present" || lower == "current" || lower == "now" {
        return Ok(Some(today));
    }
    let digits = |part: &str, min: usize, max: usize| {
        (min..=max).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit())
    };
    let parts: Option<(&str, &str, &str)> = {
        let b = text.as_bytes();
        if b.len() >= 8 && text.get(..4).is_some_and(|y| digits(y, 4, 4)) && b[4] == b'-' {
            // `\A(\d{4})-(\d{1,2})-(\d{1,2})`, then anything.
            let rest = &text[5..];
            let month_len = rest.bytes().take_while(u8::is_ascii_digit).count();
            let after = &rest[month_len..];
            let day_len = after
                .strip_prefix('-')
                .map(|d| d.bytes().take_while(u8::is_ascii_digit).count())
                .unwrap_or(0);
            if (1..=2).contains(&month_len) && after.starts_with('-') && day_len >= 1 {
                // Greedy `\d{1,2}` backtracks: two digits when there are two or more.
                let day = &after[1..1 + day_len.min(2)];
                Some((&text[..4], &rest[..month_len], day))
            } else {
                None
            }
        } else {
            None
        }
    }
    .or_else(|| {
        // `\A(\d{4})[-\/](\d{1,2})\z`
        let (year, month) = text.split_at_checked(4)?;
        let month = month.strip_prefix(['-', '/'])?;
        (digits(year, 4, 4) && digits(month, 1, 2)).then_some((year, month, "1"))
    })
    .or_else(|| {
        // `\A(\d{1,2})\/(\d{4})\z`
        let (month, year) = text.split_once('/')?;
        (digits(month, 1, 2) && digits(year, 4, 4)).then_some((year, month, "1"))
    })
    .or_else(|| digits(text, 4, 4).then_some((text, "1", "1")));
    match parts {
        Some((year, month, day)) => {
            let (year, month, day) = (
                year.parse::<i64>().unwrap_or(0),
                month.parse::<i64>().unwrap_or(0),
                day.parse::<i64>().unwrap_or(0),
            );
            Ok(julian_day(year, month, day))
        }
        None => Ok(date_parse(text)),
    }
}

/// The part of `Date.parse` résumé dates use: an English month name (or its first three
/// letters) with a four-digit year, and a day when one is there (`March 2020`, `5 Mar 2020`).
/// `None` for anything else, which `parse_resume_date` rescues as `nil` or Rust cannot read: the
/// role sorts last.
fn date_parse(text: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let (mut year, mut month, mut day) = (None, None, None);
    for word in text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        let lower = word.to_ascii_lowercase();
        if word.bytes().all(|b| b.is_ascii_alphabetic()) && word.len() >= 3 {
            if month.is_none() {
                month = MONTHS
                    .iter()
                    .position(|m| lower.starts_with(m))
                    .map(|i| i as i64 + 1);
            }
        } else if word.bytes().all(|b| b.is_ascii_digit()) {
            match word.len() {
                4 if year.is_none() => year = word.parse().ok(),
                1 | 2 if day.is_none() => day = word.parse().ok(),
                _ => {}
            }
        }
    }
    julian_day(year?, month?, day.unwrap_or(1))
}

/// `Date.new(y, m, d).jd` when `Date.valid_date?`, with Ruby's default start (`Date::ITALY`):
/// the Julian calendar before 1582-10-15, the ten days before it missing.
fn julian_day(year: i64, month: i64, day: i64) -> Option<i64> {
    if !(1..=12).contains(&month) || day < 1 {
        return None;
    }
    let julian = (year, month, day) < (1582, 10, 15);
    if julian && (year, month) == (1582, 10) && day > 4 {
        return None;
    }
    let leap = if julian {
        year.rem_euclid(4) == 0
    } else {
        year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
    };
    let days = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if day > days[(month - 1) as usize] {
        return None;
    }
    let a = (14 - month) / 12;
    let y = year + 4800 - a;
    let m = month + 12 * a - 3;
    if julian {
        return Some(day + (153 * m + 2) / 5 + 365 * y + y.div_euclid(4) - 32083);
    }
    Some(
        day + (153 * m + 2) / 5 + 365 * y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400)
            - 32045,
    )
}

/// Today's Julian day (`Date.current`, UTC).
fn today() -> i64 {
    let days = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| (d.as_secs() / 86_400) as i64);
    2_440_588 + days
}

/// `sort_experiences_newest_first`: current roles first, then by start date, newest first,
/// unreadable dates last, ties in input order.
fn newest_first(experiences: &[Experience]) -> Result<Vec<&Experience>> {
    let today = today();
    let oldest = julian_day(1, 1, 1).unwrap_or(0);
    let mut keyed = experiences
        .iter()
        .enumerate()
        .map(|(index, experience)| {
            let start = resume_date(experience.start_date.as_deref(), today)?.unwrap_or(oldest);
            let current = if experience.is_current == Some(true) {
                0
            } else {
                1
            };
            Ok(((current, -start, index), experience))
        })
        .collect::<Result<Vec<_>>>()?;
    keyed.sort_by_key(|(key, _)| *key);
    Ok(keyed
        .into_iter()
        .map(|(_, experience)| experience)
        .collect())
}

fn skills(pdf: &mut Document, data: &Data, config: &Config) -> Result<()> {
    section_title(pdf, "SKILLS", config)?;
    for skill in &data.skills {
        if blank(st(&skill.category)) && blank(st(&skill.details)) {
            continue;
        }
        pdf.text(
            &format!("{}:", s(&skill.category)),
            TextOptions::size(config.body_size).bold(),
        )?;
        let details = st(&skill.details).to_string();
        pdf.indent(config.details_indent, 0.0, |pdf| {
            pdf.text(&details, TextOptions::size(config.body_size))
        })?;
        pdf.move_down(config.item_gap);
    }
    pdf.move_down(config.section_gap);
    Ok(())
}

fn certifications(pdf: &mut Document, data: &Data, config: &Config) -> Result<()> {
    if data.certifications.is_empty() {
        return Ok(());
    }
    section_title(pdf, "CERTIFICATIONS", config)?;
    for cert in &data.certifications {
        let (name, org, date) = (st(&cert.name), st(&cert.organization), st(&cert.date));
        if blank(name) {
            continue;
        }
        certification_line(pdf, name, org, date, config.body_size, config.meta_size)?;
        pdf.move_down(config.item_gap);
    }
    pdf.move_down(config.section_gap);
    Ok(())
}

/// `render_certification_line`.
fn certification_line(
    pdf: &mut Document,
    name: &str,
    org: &str,
    date: &str,
    size: f64,
    meta_size: f64,
) -> Result<()> {
    let mut date_room = 0.0;
    if !blank(date) {
        pdf.float(|pdf| pdf.text(date, TextOptions::size(meta_size).align(Align::Right)))?;
        let room = pdf.width_of(date, meta_size)? + 10.0;
        date_room = room.min(half(pdf.bounds_width())?);
    }
    let mut pieces = vec![Piece {
        text: name.to_string(),
        size: None,
        bold: true,
    }];
    if !blank(org) {
        pieces.push(Piece::plain(format!("  {org}")));
    }
    pdf.indent(0.0, date_room, |pdf| {
        pdf.formatted_text(&pieces, TextOptions::size(size))
    })
}

fn languages(pdf: &mut Document, data: &Data, config: &Config) -> Result<()> {
    if data.languages.is_empty() {
        return Ok(());
    }
    section_title(pdf, "LANGUAGES", config)?;
    for language in &data.languages {
        if blank(st(&language.language)) && blank(st(&language.proficiency)) {
            continue;
        }
        let proficiency = st(&language.proficiency).to_string();
        pdf.float(|pdf| {
            pdf.text(
                &proficiency,
                TextOptions::size(config.meta_size).align(Align::Right),
            )
        })?;
        pdf.text(
            st(&language.language),
            TextOptions::size(config.body_size).bold(),
        )?;
        pdf.move_down(config.detail_gap);
    }
    Ok(())
}

fn section_title_clean(pdf: &mut Document, title: &str, config: &Config) -> Result<()> {
    pdf.text(title, TextOptions::size(config.section_title_size).bold())?;
    pdf.move_down(4.0);
    Ok(())
}

fn summary_clean(pdf: &mut Document, resume: &Resume, data: &Data, config: &Config) -> Result<()> {
    section_title_clean(pdf, "Professional Summary", config)?;
    let summary = summary(resume, data)?;
    pdf.text(
        &summary,
        TextOptions::size(config.body_size).leading(config.body_leading),
    )?;
    pdf.move_down(10.0);
    Ok(())
}

fn education_clean(pdf: &mut Document, data: &Data, config: &Config) -> Result<()> {
    section_title_clean(pdf, "Education", config)?;
    for education in &data.educations {
        pdf.text(
            st(&education.degree),
            TextOptions::size(config.subheading_size).bold(),
        )?;
        pdf.text(
            st(&education.institution),
            TextOptions::size(config.body_size),
        )?;
        pdf.text(
            &format!("{} - {}", s(&education.start_date), s(&education.end_date)),
            TextOptions::size(config.meta_size),
        )?;
        pdf.move_down(6.0);
    }
    pdf.move_down(6.0);
    Ok(())
}

fn work_experience_clean(pdf: &mut Document, resume: &Resume, config: &Config) -> Result<()> {
    if resume.work_experiences.is_empty() {
        return Ok(());
    }
    section_title_clean(pdf, "Work Experience", config)?;
    for experience in newest_first(&resume.work_experiences)? {
        pdf.text(
            &format!("{} - {}", s(&experience.job_title), s(&experience.company)),
            TextOptions::size(config.subheading_size).bold(),
        )?;
        pdf.text(&date_line(experience), TextOptions::size(config.meta_size))?;
        for item in responsibilities(experience.responsibilities.as_deref())? {
            let line = format!("- {item}");
            pdf.indent(8.0, 0.0, |pdf| {
                pdf.text(&line, TextOptions::size(config.body_size))
            })?;
        }
        pdf.move_down(8.0);
    }
    Ok(())
}

fn skills_clean(pdf: &mut Document, data: &Data, config: &Config) -> Result<()> {
    section_title_clean(pdf, "Skills", config)?;
    for skill in &data.skills {
        if blank(st(&skill.category)) && blank(st(&skill.details)) {
            continue;
        }
        pdf.text(
            &format!("{}: {}", s(&skill.category), s(&skill.details)),
            TextOptions::size(config.body_size),
        )?;
        pdf.move_down(3.0);
    }
    pdf.move_down(6.0);
    Ok(())
}

fn certifications_clean(pdf: &mut Document, data: &Data, config: &Config) -> Result<()> {
    if data.certifications.is_empty() {
        return Ok(());
    }
    section_title_clean(pdf, "Certifications", config)?;
    for cert in &data.certifications {
        if blank(s(&cert.name)) {
            continue;
        }
        let parts: Vec<&str> = [&cert.name, &cert.organization]
            .into_iter()
            .filter_map(|v| v.as_deref())
            .collect();
        let mut line = parts.join(" - ");
        if !blank(s(&cert.date)) {
            line = format!("{line} ({})", s(&cert.date));
        }
        pdf.text(&line, TextOptions::size(config.body_size))?;
        pdf.move_down(3.0);
    }
    pdf.move_down(6.0);
    Ok(())
}

fn languages_clean(pdf: &mut Document, data: &Data, config: &Config) -> Result<()> {
    if data.languages.is_empty() {
        return Ok(());
    }
    section_title_clean(pdf, "Languages", config)?;
    for language in &data.languages {
        if blank(s(&language.language)) {
            continue;
        }
        let parts: Vec<&str> = [&language.language, &language.proficiency]
            .into_iter()
            .filter_map(|v| v.as_deref())
            .collect();
        pdf.text(&parts.join(" - "), TextOptions::size(config.body_size))?;
        pdf.move_down(2.0);
    }
    Ok(())
}

/// `AtsPdfGenerator.generate_pdf` (Classic 01), call for call.
fn legacy(pdf: &mut Document, resume: &Resume, data: &Data, t: &Config) -> Result<()> {
    pdf.text(
        st(&resume.complete_name),
        TextOptions::size(t.name_size).bold().align(Align::Center),
    )?;
    pdf.text(
        &contact_line(resume),
        TextOptions::size(t.contact_size).align(Align::Center),
    )?;
    pdf.move_down(t.header_gap);

    pdf.text(
        "PROFESSIONAL SUMMARY",
        TextOptions::size(t.section_title_size).bold(),
    )?;
    pdf.stroke_horizontal_rule();
    pdf.move_down(t.title_gap);
    let summary = summary(resume, data)?;
    pdf.text(
        &summary,
        TextOptions::size(t.body_size).leading(t.body_leading),
    )?;
    pdf.move_down(t.section_gap);

    pdf.text("EDUCATION", TextOptions::size(t.section_title_size).bold())?;
    pdf.stroke_horizontal_rule();
    pdf.move_down(t.title_gap);
    for education in &data.educations {
        let degree = st(&education.degree).to_string();
        let date_text = format!("{} - {}", s(&education.start_date), s(&education.end_date));
        pdf.float(|pdf| {
            pdf.text(
                &date_text,
                TextOptions::size(t.meta_size).align(Align::Right),
            )
        })?;
        pdf.text(&degree, TextOptions::size(t.subheading_size).bold())?;
        pdf.text(st(&education.institution), TextOptions::size(t.body_size))?;
        pdf.move_down(t.item_gap);
    }

    if !resume.work_experiences.is_empty() {
        pdf.text(
            "WORK EXPERIENCE",
            TextOptions::size(t.section_title_size).bold(),
        )?;
        pdf.stroke_horizontal_rule();
        pdf.move_down(t.title_gap);
        for experience in legacy_order(&resume.work_experiences)? {
            let date_text = date_line(experience);
            pdf.float(|pdf| {
                pdf.text(
                    &date_text,
                    TextOptions::size(t.meta_size).align(Align::Right),
                )
            })?;
            pdf.text(
                st(&experience.job_title),
                TextOptions::size(t.subheading_size).bold(),
            )?;
            pdf.move_down(t.title_company_gap);
            pdf.text(st(&experience.company), TextOptions::size(t.body_size))?;
            pdf.move_down(t.company_bullet_gap);
            let items = legacy_responsibilities(experience.responsibilities.as_deref())?;
            pdf.move_down(t.bullet_block_gap);
            for item in items {
                if blank(&item) {
                    continue;
                }
                let pieces = [
                    Piece {
                        text: "• ".into(),
                        size: Some(t.body_size),
                        bold: false,
                    },
                    Piece {
                        text: ruby_strip(&item).to_string(),
                        size: Some(t.body_size),
                        bold: false,
                    },
                ];
                // No options: every piece carries its own size.
                pdf.indent(t.bullet_indent, 0.0, |pdf| {
                    pdf.formatted_text(&pieces, TextOptions::size(12.0))
                })?;
                pdf.move_down(t.bullet_gap);
            }
            pdf.move_down(t.experience_gap);
        }
    }

    pdf.move_down(t.section_gap);
    pdf.text("SKILLS", TextOptions::size(t.section_title_size).bold())?;
    pdf.stroke_horizontal_rule();
    pdf.move_down(t.title_gap);
    for skill in &data.skills {
        let (category, details) = (st(&skill.category), st(&skill.details));
        if category.is_empty() && details.is_empty() {
            continue;
        }
        let label = format!("{category}:");
        pdf.with_bold(|pdf| pdf.text(&label, TextOptions::size(t.body_size)))?;
        pdf.move_down(t.detail_gap);
        pdf.indent(t.details_indent, 0.0, |pdf| {
            pdf.text(
                details,
                TextOptions::size(t.body_size).leading(t.body_leading),
            )
        })?;
        pdf.move_down(t.item_gap);
    }

    pdf.move_down(t.section_gap);
    pdf.text(
        "CERTIFICATIONS",
        TextOptions::size(t.section_title_size).bold(),
    )?;
    pdf.stroke_horizontal_rule();
    pdf.move_down(t.title_gap);
    for cert in &data.certifications {
        let (name, org, date) = (st(&cert.name), st(&cert.organization), st(&cert.date));
        if name.is_empty() {
            continue;
        }
        certification_line(pdf, name, org, date, t.body_size, t.meta_size)?;
        pdf.move_down(t.item_gap);
    }
    pdf.move_down(t.section_gap);
    pdf.text("LANGUAGES", TextOptions::size(t.section_title_size).bold())?;
    pdf.stroke_horizontal_rule();
    pdf.move_down(t.title_gap);
    for language in &data.languages {
        let (lang, prof) = (st(&language.language), st(&language.proficiency));
        if !(lang.is_empty() && prof.is_empty()) {
            pdf.float(|pdf| pdf.text(prof, TextOptions::size(t.meta_size).align(Align::Right)))?;
            pdf.with_bold(|pdf| pdf.text(lang, TextOptions::size(t.body_size)))?;
        }
        pdf.move_down(t.detail_gap);
    }
    Ok(())
}

/// The legacy generator's order: `sort_by` start (current roles at now, `YYYY-MM` at that month,
/// anything else 1900-01), then reversed. Ruby's `sort_by` is not stable, so equal keys are left
/// to Rails when it is there; without it they keep the association's order.
fn legacy_order(experiences: &[Experience]) -> Result<Vec<&Experience>> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let fallback = month_start(1900, 1);
    let mut keyed: Vec<(i64, &Experience)> = Vec::with_capacity(experiences.len());
    for experience in experiences {
        if experience.is_current == Some(true) {
            keyed.push((now, experience));
            continue;
        }
        let date = s(&experience.start_date);
        // `/^\d{4}-\d{2}$/` anchors at lines, but `strptime` then leaves the rest over and
        // raises: a date with a newline is rescued as 1900-01, as is any other shape.
        let b = date.as_bytes();
        let shaped = b.len() == 7
            && b[..4].iter().all(u8::is_ascii_digit)
            && b[4] == b'-'
            && b[5..].iter().all(u8::is_ascii_digit);
        let mut key = fallback;
        if shaped {
            let year: i64 = date[..4].parse().unwrap_or(0);
            let month: i64 = date[5..].parse().unwrap_or(0);
            if (1..=12).contains(&month) {
                key = month_start(year, month);
            }
        }
        keyed.push((key, experience));
    }
    // Stable, as MRI's `sort_by` (glibc's `qsort_r`) ordered the recorded ties
    // (`pdf-resume-dates-original`).
    keyed.sort_by_key(|(key, _)| *key);
    Ok(keyed
        .into_iter()
        .rev()
        .map(|(_, experience)| experience)
        .collect())
}

/// `Date.strptime("YYYY-MM", "%Y-%m").to_time.to_i` in UTC.
fn month_start(year: i64, month: i64) -> i64 {
    let jd = julian_day(year, month, 1).unwrap_or(0);
    (jd - 2_440_588) * 86_400
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_resume_dates_as_ruby() {
        let today = 2_460_000;
        assert_eq!(
            resume_date(Some("2021-03"), today).unwrap(),
            julian_day(2021, 3, 1)
        );
        assert_eq!(
            resume_date(Some("2021/3"), today).unwrap(),
            julian_day(2021, 3, 1)
        );
        assert_eq!(
            resume_date(Some("03/2021"), today).unwrap(),
            julian_day(2021, 3, 1)
        );
        assert_eq!(
            resume_date(Some("2021"), today).unwrap(),
            julian_day(2021, 1, 1)
        );
        assert_eq!(
            resume_date(Some("2021-03-15xyz"), today).unwrap(),
            julian_day(2021, 3, 15)
        );
        assert_eq!(resume_date(Some("2021-13"), today).unwrap(), None);
        assert_eq!(resume_date(Some(" Present "), today).unwrap(), Some(today));
        assert_eq!(resume_date(Some(""), today).unwrap(), None);
        assert_eq!(
            resume_date(Some("March 2020"), today).unwrap(),
            julian_day(2020, 3, 1)
        );
        assert_eq!(
            resume_date(Some("jan 2019"), today).unwrap(),
            julian_day(2019, 1, 1)
        );
        assert_eq!(resume_date(Some("garbage"), today).unwrap(), None);
        assert_eq!(julian_day(2000, 1, 1), Some(2_451_545));
        // Ruby's Date: the Julian calendar before 1582-10-15, the ten days between do not exist.
        assert_eq!(julian_day(1582, 10, 15), Some(2_299_161));
        assert_eq!(julian_day(1582, 10, 4), Some(2_299_160));
        assert_eq!(julian_day(1582, 10, 10), None);
        assert_eq!(julian_day(1500, 2, 29), Some(2_268_992));
        assert_eq!(
            resume_date(Some("0999-01"), today).unwrap(),
            Some(2_085_943)
        );
    }

    #[test]
    fn orders_legacy_roles_whatever_their_dates() {
        let role = |start: &str| Experience {
            start_date: Some(start.into()),
            ..Default::default()
        };
        let roles = [role("2020-01"), role("1500-03"), role("x\n2021-01")];
        let order = legacy_order(&roles).unwrap();
        let starts: Vec<_> = order.iter().map(|r| s(&r.start_date)).collect();
        assert_eq!(starts, ["2020-01", "x\n2021-01", "1500-03"]);
    }
}
