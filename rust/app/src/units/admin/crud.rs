//! Every Administrate resource's pages and writes besides the users and résumés lists and show
//! pages (`mod.rs`): the show pages of the other seven resources, the `new` and `edit` forms of
//! all nine, and `create`, `update` and `destroy` (Administrate::ApplicationController's actions
//! with this app's dashboards, models and their validations).
//!
//! What a write does is what Active Record does with the form's params: `require(<resource>)`,
//! `permit(<form attributes>)`, blank strings to nil (`read_param_value`), each value cast by its
//! column's type, the model's validations in their order (their full messages as Rails words
//! them), then one `INSERT` (every timestamp the same moment) or an `UPDATE` of the changed
//! columns and `updated_at`, or the form again with the errors (422). `destroy` runs the
//! `dependent:` associations as the models declare them, in one transaction.
//!
//! What Rust leaves to Rails (the request goes there whole): a param Rails might read otherwise
//! (a value that is not a string, an id list that changes a `has_many`, a non-integer number, a
//! date and time that is not the stored one, a JSON value Rust would not print as Ruby does, a
//! `belongs_to` naming a missing row, the `UserDetailField`'s own `user` key), and any database
//! error.

use std::collections::HashMap;

use serde_json::{Map, Value as Json};
use sqlx::Row as _;

use super::page::{self, Column, Kind, Value};
use super::{Admin, Dashboard, TIME_FORMAT, ruby_inspect_json};
use crate::units::html::Visit;
use crate::units::html::views::html_escape;
use crate::units::writes::{self, Stamp};

/// A `belongs_to` or `has_many` target: its table, `display_resource` prefix and admin path.
#[derive(Debug)]
pub struct Target {
    pub table: &'static str,
    pub class: &'static str,
    pub path: &'static str,
}

pub static RESUME: Target = Target {
    table: "resumes",
    class: "Resume",
    path: "/admin/resumes",
};
pub static USER: Target = Target {
    table: "users",
    class: "User",
    path: "/admin/users",
};
static AI_TRANSLATION: Target = Target {
    table: "ai_translations",
    class: "AiTranslation",
    path: "/admin/ai_translations",
};
static CV_GENERATION: Target = Target {
    table: "cv_generations",
    class: "CvGeneration",
    path: "/admin/cv_generations",
};
static SKILL: Target = Target {
    table: "skills",
    class: "Skill",
    path: "/admin/skills",
};
static WORK_EXPERIENCE: Target = Target {
    table: "work_experiences",
    class: "WorkExperience",
    path: "/admin/work_experiences",
};
static CERTIFICATION: Target = Target {
    table: "certifications",
    class: "Certification",
    path: "/admin/certifications",
};
static EDUCATION: Target = Target {
    table: "educations",
    class: "Education",
    path: "/admin/educations",
};
static LANGUAGE: Target = Target {
    table: "languages",
    class: "Language",
    path: "/admin/languages",
};

/// How a `has_many` reaches its rows from the owner's id (`$1`).
#[derive(Clone, Copy, Debug)]
pub enum Through {
    /// `<table>.<fk> = $1`.
    Own(&'static str),
    /// Through the owner's résumés (`has_many :skills, through: :resumes`).
    Resumes,
}

/// A dashboard attribute's field and column.
#[derive(Clone, Copy, Debug)]
pub enum Ty {
    /// `Field::Number` on an integer column.
    Number,
    /// `Field::String` on a string or text column.
    Str,
    /// `Field::String` on a `json` or `jsonb` column.
    Json,
    /// `Field::Text` on a text column.
    Text,
    /// `Field::Text` on a text column the model serializes as JSON (`Skill#skill_names`).
    Serialized,
    Boolean,
    /// `Field::DateTime` on a `timestamp` column.
    DateTime,
    /// `Field::Select` with its collection.
    Select(&'static [&'static str]),
    /// `Field::BelongsTo` (`<name>_id`).
    BelongsTo(&'static Target),
    /// `UserDetailField` (`user_id`).
    UserDetail,
    /// `Field::HasMany` (`<singular>_ids`).
    HasMany(&'static Target, Through),
}

impl Ty {
    fn kind(&self) -> Kind {
        match self {
            Ty::Number => Kind::Number,
            Ty::Str | Ty::Json => Kind::String,
            Ty::Text | Ty::Serialized => Kind::Text,
            Ty::Boolean => Kind::Boolean,
            Ty::DateTime => Kind::DateTime,
            Ty::Select(_) => Kind::Select,
            Ty::BelongsTo(_) => Kind::BelongsTo,
            Ty::UserDetail => Kind::UserDetail,
            Ty::HasMany(..) => Kind::HasMany,
        }
    }
}

/// An attribute: its name, field, `human_attribute_name` and whether the form marks it required
/// (`requireness`: an unconditional presence validator).
#[derive(Debug)]
pub struct Attr {
    pub name: &'static str,
    pub ty: Ty,
    pub label: &'static str,
    pub required: bool,
}

const fn attr(name: &'static str, ty: Ty, label: &'static str) -> Attr {
    Attr {
        name,
        ty,
        label,
        required: false,
    }
}

const fn req(name: &'static str, ty: Ty, label: &'static str) -> Attr {
    Attr {
        name,
        ty,
        label,
        required: true,
    }
}

impl Attr {
    /// The column the attribute reads and writes.
    fn column(&self) -> Option<&'static str> {
        match self.ty {
            Ty::BelongsTo(_) => Some(match self.name {
                "resume" => "resume_id",
                _ => "user_id",
            }),
            Ty::UserDetail => Some("user_id"),
            Ty::HasMany(..) => None,
            _ => Some(self.name),
        }
    }

    /// The param the form posts (`permitted_attribute`).
    fn param(&self) -> String {
        match self.ty {
            Ty::BelongsTo(_) => format!("{}_id", self.name),
            Ty::HasMany(..) => format!("{}_ids", self.name.trim_end_matches('s')),
            _ => self.name.to_string(),
        }
    }

    fn as_column(&self) -> Column {
        Column {
            name: self.name,
            kind: self.ty.kind(),
            title: self.label,
            label: self.label,
        }
    }
}

/// Which model's validations and callbacks a write runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Model {
    User,
    Resume,
    CvGeneration,
    AiTranslation,
    Skill,
    WorkExperience,
    Certification,
    Education,
    Language,
}

/// One Administrate resource.
pub struct Resource {
    /// The route's name (`cv_generations`).
    pub route: &'static str,
    /// `resource_name`, the form's param key (`cv_generation`).
    pub key: &'static str,
    pub table: &'static str,
    /// The class, for `display_resource` (`CvGeneration #1`).
    pub class: &'static str,
    /// `display_resource_name(resource_name, singular: true)` (`Cv Generation`).
    pub title: &'static str,
    /// `model_name.human` (`Cv generation`): the submit button and the flash.
    pub human: &'static str,
    /// The show page's attributes, in order (`SHOW_PAGE_ATTRIBUTES`); empty where `mod.rs`
    /// renders the show page itself.
    pub show: &'static [Attr],
    /// The form's attributes, in order (`FORM_ATTRIBUTES`).
    pub form: &'static [Attr],
    pub index: &'static Dashboard,
    pub model: Model,
}

impl Resource {
    pub fn path(&self) -> String {
        format!("/admin/{}", self.route)
    }
}

const ID: Attr = attr("id", Ty::Number, "Id");
const CREATED_AT: Attr = attr("created_at", Ty::DateTime, "Created at");
const UPDATED_AT: Attr = attr("updated_at", Ty::DateTime, "Updated at");
const CV_STATUSES: &[&str] = &["processing", "completed", "failed", "cancelled", "draft"];
const AI_STATUSES: &[&str] = &["pending", "processing", "completed", "failed"];

pub static USERS: Resource = Resource {
    route: "users",
    key: "user",
    table: "users",
    class: "User",
    title: "User",
    human: "User",
    show: &[],
    form: &[
        attr(
            "ai_translations",
            Ty::HasMany(&AI_TRANSLATION, Through::Own("user_id")),
            "Ai translations",
        ),
        attr(
            "cv_generations",
            Ty::HasMany(&CV_GENERATION, Through::Own("user_id")),
            "Cv generations",
        ),
        req("email", Ty::Str, "Email"),
        attr("encrypted_password", Ty::Str, "Encrypted password"),
        req("name", Ty::Str, "Name"),
        attr("remember_created_at", Ty::DateTime, "Remember created at"),
        attr(
            "reset_password_sent_at",
            Ty::DateTime,
            "Reset password sent at",
        ),
        attr("reset_password_token", Ty::Str, "Reset password token"),
        attr(
            "resumes",
            Ty::HasMany(&RESUME, Through::Own("user_id")),
            "Resumes",
        ),
        attr("skills", Ty::HasMany(&SKILL, Through::Resumes), "Skills"),
        attr(
            "work_experiences",
            Ty::HasMany(&WORK_EXPERIENCE, Through::Resumes),
            "Work experiences",
        ),
    ],
    index: &super::USERS,
    model: Model::User,
};

pub static RESUMES: Resource = Resource {
    route: "resumes",
    key: "resume",
    table: "resumes",
    class: "Resume",
    title: "Resume",
    human: "Resume",
    show: &[],
    form: &[
        attr(
            "ai_translations",
            Ty::HasMany(&AI_TRANSLATION, Through::Own("resume_id")),
            "Ai translations",
        ),
        attr("ats_keywords", Ty::Json, "Ats keywords"),
        attr("ats_score", Ty::Number, "Ats score"),
        attr(
            "certifications",
            Ty::HasMany(&CERTIFICATION, Through::Own("resume_id")),
            "Certifications",
        ),
        attr("city", Ty::Str, "City"),
        attr("complete_name", Ty::Str, "Complete name"),
        attr("country", Ty::Str, "Country"),
        attr(
            "cv_generations",
            Ty::HasMany(&CV_GENERATION, Through::Own("resume_id")),
            "Cv generations",
        ),
        attr(
            "educations",
            Ty::HasMany(&EDUCATION, Through::Own("resume_id")),
            "Educations",
        ),
        attr("email", Ty::Str, "Email"),
        attr(
            "languages",
            Ty::HasMany(&LANGUAGE, Through::Own("resume_id")),
            "Languages",
        ),
        attr("phone_number", Ty::Str, "Phone number"),
        attr("professional_summary", Ty::Text, "Professional summary"),
        attr(
            "professional_summary_english",
            Ty::Text,
            "Professional summary english",
        ),
        attr(
            "skills",
            Ty::HasMany(&SKILL, Through::Own("resume_id")),
            "Skills",
        ),
        attr("summary", Ty::Text, "Summary"),
        attr("target_position", Ty::Str, "Target position"),
        attr("title", Ty::Str, "Title"),
        attr("user", Ty::UserDetail, "User"),
        attr(
            "work_experiences",
            Ty::HasMany(&WORK_EXPERIENCE, Through::Own("resume_id")),
            "Work experiences",
        ),
    ],
    index: &super::RESUMES,
    model: Model::Resume,
};

pub static CV_GENERATIONS: Resource = Resource {
    route: "cv_generations",
    key: "cv_generation",
    table: "cv_generations",
    class: "CvGeneration",
    title: "Cv Generation",
    human: "Cv generation",
    show: &[
        ID,
        attr("ai_model", Ty::Str, "Ai model"),
        attr("generated_content", Ty::Text, "Generated content"),
        attr("job_description", Ty::Text, "Job description"),
        attr("metadata", Ty::Json, "Metadata"),
        attr("resume", Ty::BelongsTo(&RESUME), "Resume"),
        attr("status", Ty::Select(CV_STATUSES), "Status"),
        attr("tokens_used", Ty::Number, "Tokens used"),
        attr("user", Ty::UserDetail, "User"),
        CREATED_AT,
        UPDATED_AT,
    ],
    form: &[
        req("ai_model", Ty::Str, "Ai model"),
        attr("generated_content", Ty::Text, "Generated content"),
        req("job_description", Ty::Text, "Job description"),
        attr("metadata", Ty::Json, "Metadata"),
        attr("resume", Ty::BelongsTo(&RESUME), "Resume"),
        req("status", Ty::Select(CV_STATUSES), "Status"),
        attr("tokens_used", Ty::Number, "Tokens used"),
        attr("user", Ty::UserDetail, "User"),
    ],
    index: &super::CV_GENERATIONS,
    model: Model::CvGeneration,
};

pub static AI_TRANSLATIONS: Resource = Resource {
    route: "ai_translations",
    key: "ai_translation",
    table: "ai_translations",
    class: "AiTranslation",
    title: "Ai Translation",
    human: "Ai translation",
    show: &[
        ID,
        attr("ai_model", Ty::Str, "Ai model"),
        attr("arabic_text", Ty::Text, "Arabic text"),
        attr("english_text", Ty::Text, "English text"),
        attr("metadata", Ty::Json, "Metadata"),
        attr("resume", Ty::BelongsTo(&RESUME), "Resume"),
        attr("status", Ty::Select(AI_STATUSES), "Status"),
        attr("tokens_used", Ty::Number, "Tokens used"),
        attr("translation_quality", Ty::Str, "Translation quality"),
        attr("user", Ty::BelongsTo(&USER), "User"),
        CREATED_AT,
        UPDATED_AT,
    ],
    form: &[
        req("ai_model", Ty::Str, "Ai model"),
        req("arabic_text", Ty::Text, "Arabic text"),
        attr("english_text", Ty::Text, "English text"),
        attr("metadata", Ty::Json, "Metadata"),
        attr("resume", Ty::BelongsTo(&RESUME), "Resume"),
        attr("status", Ty::Select(AI_STATUSES), "Status"),
        attr("tokens_used", Ty::Number, "Tokens used"),
        attr("translation_quality", Ty::Str, "Translation quality"),
        attr("user", Ty::BelongsTo(&USER), "User"),
    ],
    index: &super::AI_TRANSLATIONS,
    model: Model::AiTranslation,
};

pub static SKILLS: Resource = Resource {
    route: "skills",
    key: "skill",
    table: "skills",
    class: "Skill",
    title: "Skill",
    human: "Skill",
    show: &[
        ID,
        attr("category", Ty::Str, "Category"),
        attr("level", Ty::Str, "Level"),
        attr("name", Ty::Str, "Name"),
        attr("resume", Ty::BelongsTo(&RESUME), "Resume"),
        attr("skill_names", Ty::Serialized, "Skill names"),
        CREATED_AT,
        UPDATED_AT,
    ],
    form: &[
        req("category", Ty::Str, "Category"),
        attr("level", Ty::Str, "Level"),
        req("name", Ty::Str, "Name"),
        attr("resume", Ty::BelongsTo(&RESUME), "Resume"),
        req("skill_names", Ty::Serialized, "Skill names"),
    ],
    index: &super::SKILLS,
    model: Model::Skill,
};

pub static WORK_EXPERIENCES: Resource = Resource {
    route: "work_experiences",
    key: "work_experience",
    table: "work_experiences",
    class: "WorkExperience",
    title: "Work Experience",
    human: "Work experience",
    show: &[
        ID,
        attr("arabic_description", Ty::Text, "Arabic description"),
        attr("ats_keywords", Ty::Json, "Ats keywords"),
        attr("company", Ty::Str, "Company"),
        attr("end_date", Ty::Text, "End date"),
        attr("english_description", Ty::Text, "English description"),
        attr("is_current", Ty::Boolean, "Is current"),
        attr("job_title", Ty::Str, "Job title"),
        attr("position", Ty::Str, "Position"),
        attr("responsibilities", Ty::Text, "Responsibilities"),
        attr("resume", Ty::BelongsTo(&RESUME), "Resume"),
        attr("start_date", Ty::Text, "Start date"),
        CREATED_AT,
        UPDATED_AT,
    ],
    form: &[
        req("arabic_description", Ty::Text, "Arabic description"),
        req("ats_keywords", Ty::Json, "Ats keywords"),
        attr("company", Ty::Str, "Company"),
        attr("end_date", Ty::Text, "End date"),
        attr("english_description", Ty::Text, "English description"),
        attr("is_current", Ty::Boolean, "Is current"),
        attr("job_title", Ty::Str, "Job title"),
        req("position", Ty::Str, "Position"),
        attr("responsibilities", Ty::Text, "Responsibilities"),
        attr("resume", Ty::BelongsTo(&RESUME), "Resume"),
        attr("start_date", Ty::Text, "Start date"),
    ],
    index: &super::WORK_EXPERIENCES,
    model: Model::WorkExperience,
};

pub static CERTIFICATIONS: Resource = Resource {
    route: "certifications",
    key: "certification",
    table: "certifications",
    class: "Certification",
    title: "Certification",
    human: "Certification",
    show: &[
        ID,
        attr("date", Ty::Text, "Date"),
        attr("name", Ty::Str, "Name"),
        attr("organization", Ty::Str, "Organization"),
        attr("resume", Ty::BelongsTo(&RESUME), "Resume"),
        CREATED_AT,
        UPDATED_AT,
    ],
    form: &[
        attr("date", Ty::Text, "Date"),
        req("name", Ty::Str, "Name"),
        req("organization", Ty::Str, "Organization"),
        attr("resume", Ty::BelongsTo(&RESUME), "Resume"),
    ],
    index: &super::CERTIFICATIONS,
    model: Model::Certification,
};

pub static EDUCATIONS: Resource = Resource {
    route: "educations",
    key: "education",
    table: "educations",
    class: "Education",
    title: "Education",
    human: "Education",
    show: &[
        ID,
        attr("degree", Ty::Str, "Degree"),
        attr("end_date", Ty::Text, "End date"),
        attr("gpa", Ty::Str, "Gpa"),
        attr("institution", Ty::Str, "Institution"),
        attr("is_current", Ty::Boolean, "Is current"),
        attr("resume", Ty::BelongsTo(&RESUME), "Resume"),
        attr("start_date", Ty::Text, "Start date"),
        CREATED_AT,
        UPDATED_AT,
    ],
    form: &[
        req("degree", Ty::Str, "Degree"),
        attr("end_date", Ty::Text, "End date"),
        attr("gpa", Ty::Str, "Gpa"),
        req("institution", Ty::Str, "Institution"),
        attr("is_current", Ty::Boolean, "Is current"),
        attr("resume", Ty::BelongsTo(&RESUME), "Resume"),
        req("start_date", Ty::Text, "Start date"),
    ],
    index: &super::EDUCATIONS,
    model: Model::Education,
};

pub static LANGUAGES: Resource = Resource {
    route: "languages",
    key: "language",
    table: "languages",
    class: "Language",
    title: "Language",
    human: "Language",
    show: &[
        ID,
        attr("language", Ty::Str, "Language"),
        attr("proficiency", Ty::Str, "Proficiency"),
        attr("resume", Ty::BelongsTo(&RESUME), "Resume"),
        CREATED_AT,
        UPDATED_AT,
    ],
    form: &[
        req("language", Ty::Str, "Language"),
        req("proficiency", Ty::Str, "Proficiency"),
        attr("resume", Ty::BelongsTo(&RESUME), "Resume"),
    ],
    index: &super::LANGUAGES,
    model: Model::Language,
};

/// Every resource, in the routes' order.
pub static ALL: [&Resource; 9] = [
    &USERS,
    &RESUMES,
    &CV_GENERATIONS,
    &AI_TRANSLATIONS,
    &SKILLS,
    &WORK_EXPERIENCES,
    &CERTIFICATIONS,
    &EDUCATIONS,
    &LANGUAGES,
];

pub fn by_route(route: &str) -> Option<&'static Resource> {
    ALL.iter().copied().find(|r| r.route == route)
}

/// A stored row, each column read as text (`None` for NULL), keyed by column name; a
/// `timestamp` also as `<name>@show` (`I18n.l`) and `<name>@form` (`%Y-%m-%dT%T`).
pub type Record = HashMap<String, Option<String>>;

/// Columns a resource's pages and writes read, as text.
fn select_list(resource: &Resource) -> String {
    let t = resource.table;
    let mut seen: Vec<&str> = Vec::new();
    let mut list = vec![format!("\"{t}\".\"id\"::text AS \"id\"")];
    let attrs = resource.show.iter().chain(resource.form.iter());
    for a in attrs {
        let Some(column) = a.column() else { continue };
        if column == "id" || seen.contains(&column) {
            continue;
        }
        seen.push(column);
        match a.ty {
            Ty::DateTime => {
                list.push(format!(
                    "to_char(\"{t}\".\"{column}\", {TIME_FORMAT}) AS \"{column}@show\""
                ));
                list.push(format!(
                    "to_char(\"{t}\".\"{column}\", 'YYYY-MM-DD\"T\"HH24:MI:SS') AS \"{column}@form\""
                ));
                list.push(format!(
                    "to_char(\"{t}\".\"{column}\", 'YYYY-MM-DD HH24:MI:SS.US') AS \"{column}\""
                ));
            }
            _ => list.push(format!("\"{t}\".\"{column}\"::text AS \"{column}\"")),
        }
    }
    list.join(", ")
}

impl Admin {
    /// The record `find(id)` loads, `Ok(None)` when there is none, `Err` on a database error.
    pub(super) async fn record(&self, resource: &Resource, id: i64) -> Result<Option<Record>, ()> {
        let sql = format!(
            "SELECT {} FROM \"{}\" WHERE \"{}\".\"id\" = $1 LIMIT 1",
            select_list(resource),
            resource.table,
            resource.table
        );
        let row = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .fetch_optional(self.db.pool())
            .await
            .map_err(|e| eprintln!("front door: admin: {e}"))?;
        let Some(row) = row else { return Ok(None) };
        let mut record = Record::new();
        for (i, column) in row.columns().iter().enumerate() {
            use sqlx::Column as _;
            let value: Option<String> = row.try_get(i).map_err(|_| ())?;
            record.insert(column.name().to_string(), value);
        }
        Ok(Some(record))
    }

    /// The ids of every row of a table, in the order `Model.all` loads them (no `ORDER BY`).
    async fn all_ids(&self, table: &str) -> Option<Vec<i64>> {
        let sql = format!("SELECT \"{table}\".\"id\" FROM \"{table}\"");
        sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql))
            .fetch_all(self.db.pool())
            .await
            .map_err(|e| eprintln!("front door: admin: {e}"))
            .ok()
    }

    /// `User.all`'s ids and emails (`UserDetailField`'s form), in table order.
    async fn all_user_emails(&self) -> Option<Vec<(i64, String)>> {
        sqlx::query_as::<_, (i64, String)>(
            "SELECT \"users\".\"id\", \"users\".\"email\" FROM \"users\"",
        )
        .fetch_all(self.db.pool())
        .await
        .map_err(|e| eprintln!("front door: admin: {e}"))
        .ok()
    }

    /// The ids a `has_many` holds for the owner, in the association's order (none).
    async fn many_ids(&self, target: &Target, through: &Through, owner: i64) -> Option<Vec<i64>> {
        let t = target.table;
        let sql = match through {
            Through::Own(fk) => {
                format!("SELECT \"{t}\".\"id\" FROM \"{t}\" WHERE \"{t}\".\"{fk}\" = $1")
            }
            Through::Resumes => format!(
                "SELECT \"{t}\".\"id\" FROM \"{t}\" INNER JOIN \"resumes\" ON \"{t}\".\"resume_id\" = \"resumes\".\"id\" \
                 WHERE \"resumes\".\"user_id\" = $1"
            ),
        };
        sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql))
            .bind(owner)
            .fetch_all(self.db.pool())
            .await
            .map_err(|e| eprintln!("front door: admin: {e}"))
            .ok()
    }

    pub(super) async fn exists(&self, table: &str, id: i64) -> Option<bool> {
        let sql =
            format!("SELECT EXISTS (SELECT 1 FROM \"{table}\" WHERE \"{table}\".\"id\" = $1)");
        sqlx::query_scalar::<_, bool>(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .fetch_one(self.db.pool())
            .await
            .map_err(|e| eprintln!("front door: admin: {e}"))
            .ok()
    }

    /// The show page of one of the seven resources `mod.rs` does not render itself.
    pub(super) async fn generic_show(
        &self,
        visit: &Visit,
        resource: &Resource,
        id: i64,
        record: &Record,
    ) -> Option<String> {
        let path = format!("{}/{id}", resource.path());
        let mut attributes = String::new();
        for a in resource.show {
            let value = self.show_value(a, record).await?;
            attributes.push_str(&page::show_attribute(
                &a.as_column(),
                &page::show_field(a.ty.kind(), &value),
            ));
        }
        let destroy = page::destroy_button(&path, "button button--danger", &|path| {
            visit.form_token(path, "delete")
        })?;
        Some(page::show_main(
            &format!("Show {} #{id}", resource.class),
            &path,
            &destroy,
            &attributes,
        ))
    }

    async fn show_value(&self, a: &Attr, record: &Record) -> Option<Value> {
        let raw = |name: &str| record.get(name).cloned().flatten();
        Some(match a.ty {
            Ty::Number => Value::Integer(match raw(a.name) {
                Some(text) => Some(super::integer(&text)?),
                None => None,
            }),
            Ty::Str | Ty::Text => Value::Text(raw(a.name)),
            Ty::Json | Ty::Serialized => Value::Text(match raw(a.name) {
                Some(text) => Some(ruby_inspect_json(&text)?),
                None => None,
            }),
            Ty::Boolean => Value::Plain(Some(match raw(a.name).as_deref() {
                Some("true") => "true".into(),
                Some("false") => "false".into(),
                _ => "-".into(),
            })),
            Ty::DateTime => Value::DateTime(raw(&format!("{}@show", a.name))),
            Ty::Select(_) => Value::Plain(raw(a.name)),
            Ty::BelongsTo(target) => Value::BelongsTo(match raw(a.column()?) {
                Some(text) => {
                    let id: i64 = text.parse().ok()?;
                    self.exists(target.table, id).await?.then(|| {
                        (
                            format!("{}/{id}", target.path),
                            format!("{} #{id}", target.class),
                        )
                    })
                }
                None => None,
            }),
            Ty::UserDetail => Value::User(match raw("user_id") {
                Some(text) => {
                    let user_id: i64 = text.parse().ok()?;
                    let users = self.users(&[user_id]).await?;
                    users
                        .get(&user_id)
                        .map(|(name, email)| (user_id, name.clone(), email.clone()))
                }
                None => None,
            }),
            Ty::HasMany(..) => return None,
        })
    }
}

/// What a form field shows: the stored value, or the one a failed write assigned (`came from
/// user`: printed as given, before its cast).
#[derive(Clone, Debug, PartialEq)]
pub enum Shown {
    Stored(Option<String>),
    Given(Option<String>),
}

/// The form's state: each attribute's value, the `has_many` ids selected, and the errors.
#[derive(Default, Debug)]
pub struct FormState {
    pub values: HashMap<&'static str, Shown>,
    /// The ids each `has_many` holds.
    pub many: HashMap<&'static str, Vec<i64>>,
    /// `errors.full_messages`, and the attributes that have errors.
    pub messages: Vec<String>,
    pub errored: Vec<&'static str>,
}

/// `options_for_select` and the tags around it print `value` as `html_escape(value.to_s)`.
fn opt(value: &str, text: &str, selected: bool) -> String {
    let selected = if selected {
        "selected=\"selected\" "
    } else {
        ""
    };
    format!(
        "<option {selected}value=\"{}\">{}</option>",
        html_escape(value),
        html_escape(text)
    )
}

/// The `value` attribute a `text_field` prints for a stored JSON column (`tag_option`:
/// `safe_join(value, " ")`, so an array flattened all the way, a hash one level, each element's
/// `to_s`; nil none). `None` when Rust would print otherwise.
fn json_text_field(text: &str) -> Option<Option<String>> {
    let value: Json = serde_json::from_str(text).ok()?;
    let to_s = |item: &Json| -> Option<String> {
        Some(match item {
            Json::Null => String::new(),
            Json::String(s) => s.clone(),
            other => ruby_inspect_json(&other.to_string())?,
        })
    };
    fn flatten(value: &Json, out: &mut Vec<Json>) {
        match value {
            Json::Array(items) => items.iter().for_each(|item| flatten(item, out)),
            other => out.push(other.clone()),
        }
    }
    match &value {
        Json::Null => Some(None),
        Json::Array(_) => {
            let mut items = Vec::new();
            flatten(&value, &mut items);
            let parts: Option<Vec<String>> = items.iter().map(to_s).collect();
            Some(Some(parts?.join(" ")))
        }
        Json::Object(map) => {
            let mut parts = Vec::new();
            for (key, item) in map {
                parts.push(key.clone());
                parts.push(to_s(item)?);
            }
            Some(Some(parts.join(" ")))
        }
        _ => Some(Some(ruby_inspect_json(text)?)),
    }
}

/// Wraps a tag as `field_with_errors` does when its attribute has errors.
fn wrap(errored: bool, tag: String) -> String {
    if errored {
        format!("<div class=\"field_with_errors\">{tag}</div>")
    } else {
        tag
    }
}

/// The pieces of one form, ready to print.
pub struct Choices {
    /// `Target.all`'s ids for each `belongs_to` and `has_many` target table.
    pub ids: HashMap<&'static str, Vec<i64>>,
    pub user_emails: Vec<(i64, String)>,
}

impl Admin {
    /// What the form's selects list.
    pub(super) async fn choices(&self, resource: &Resource) -> Option<Choices> {
        let mut ids = HashMap::new();
        let mut user_emails = Vec::new();
        for a in resource.form {
            match a.ty {
                Ty::BelongsTo(target) | Ty::HasMany(target, _) => {
                    if !ids.contains_key(target.table) {
                        ids.insert(target.table, self.all_ids(target.table).await?);
                    }
                }
                Ty::UserDetail => user_emails = self.all_user_emails().await?,
                _ => {}
            }
        }
        Some(Choices { ids, user_emails })
    }

    /// The form state of a stored record (`edit`), or of a new one (`new`, `record` `None`).
    pub(super) async fn stored_state(
        &self,
        resource: &Resource,
        id: Option<i64>,
        record: Option<&Record>,
    ) -> Option<FormState> {
        let mut state = FormState::default();
        for a in resource.form {
            if let Ty::HasMany(target, through) = &a.ty {
                let ids = match id {
                    Some(id) => self.many_ids(target, through, id).await?,
                    None => Vec::new(),
                };
                state.many.insert(a.name, ids);
                continue;
            }
            let column = a.column()?;
            let key = match a.ty {
                Ty::DateTime => format!("{column}@form"),
                _ => column.to_string(),
            };
            let value = match record {
                Some(r) => r.get(&key).cloned().flatten(),
                None => default(resource, column).map(str::to_string),
            };
            state.values.insert(a.name, Shown::Stored(value));
        }
        Some(state)
    }
}

/// A new record's value of a column: its schema default (db/schema.rb), as stored text.
fn default(resource: &Resource, column: &str) -> Option<&'static str> {
    match (resource.table, column) {
        ("users", "encrypted_password") => Some(""),
        ("ai_translations", "status") => Some("pending"),
        ("ai_translations", "metadata") => Some("{}"),
        ("work_experiences", "is_current") => Some("false"),
        _ => None,
    }
}

/// `_form.html.erb` with its fields. `id` is the record's (`edit`, `update`) or none.
pub fn form(
    resource: &Resource,
    id: Option<i64>,
    state: &FormState,
    choices: &Choices,
    token: &str,
) -> Option<String> {
    let key = resource.key;
    let (action, method_input, verb) = match id {
        Some(id) => (
            format!("{}/{id}", resource.path()),
            "<input type=\"hidden\" name=\"_method\" value=\"patch\" autocomplete=\"off\" />",
            "Update",
        ),
        None => (resource.path(), "", "Create"),
    };
    let mut out = format!(
        "\n<form class=\"form\" action=\"{}\" accept-charset=\"UTF-8\" method=\"post\">{method_input}<input type=\"hidden\" name=\"authenticity_token\" value=\"{}\" autocomplete=\"off\" />\n",
        html_escape(&action),
        html_escape(token)
    );
    if !state.messages.is_empty() {
        let n = state.messages.len();
        let errors = if n == 1 {
            "1 error".to_string()
        } else {
            format!("{n} errors")
        };
        out.push_str(&format!(
            "    <div id=\"error_explanation\">\n      <h2>\n        {errors} prohibited this {} from being saved:\n      </h2>\n\n      <ul>\n",
            html_escape(resource.title)
        ));
        for message in &state.messages {
            out.push_str(&format!(
                "          <li class=\"flash-error\">{}</li>\n",
                html_escape(message)
            ));
        }
        out.push_str("      </ul>\n    </div>\n");
    }
    out.push_str("\n    <fieldset class=\"\">\n\n");
    for a in resource.form {
        let field = field(resource, a, state, choices)?;
        let required = if a.required { "required" } else { "optional" };
        out.push_str(&format!(
            "        <div class=\"field-unit field-unit--{} field-unit--{required}\">\n          {field}\n\n        </div>\n",
            a.ty.kind().html_class(),
        ));
    }
    let submit = format!("{verb} {}", resource.human);
    out.push_str(&format!(
        "    </fieldset>\n\n  <div class=\"form-actions\">\n    <input type=\"submit\" name=\"commit\" value=\"{0}\" data-disable-with=\"{0}\" />\n  </div>\n</form>",
        html_escape(&submit)
    ));
    let _ = key;
    Some(out)
}

fn field(resource: &Resource, a: &Attr, state: &FormState, choices: &Choices) -> Option<String> {
    let key = resource.key;
    let param = a.param();
    let id = format!("{key}_{param}");
    let name = format!("{key}[{param}]");
    let errored = |attribute: &str| state.errored.contains(&attribute);
    let label = |text: &str| {
        wrap(
            errored(a.name),
            format!(
                "<label for=\"{}\">{}</label>",
                html_escape(&id),
                html_escape(text)
            ),
        )
    };
    let shown = state.values.get(a.name);
    // The text a tag prints: stored or given.
    let text = |shown: Option<&Shown>| -> Option<Option<String>> {
        Some(match shown {
            None | Some(Shown::Stored(None)) | Some(Shown::Given(None)) => None,
            Some(Shown::Given(Some(s))) => Some(s.clone()),
            Some(Shown::Stored(Some(s))) => match a.ty {
                Ty::Json => json_text_field(s)?,
                Ty::Serialized => match serde_json::from_str::<Json>(s).ok()? {
                    Json::Null => None,
                    _ => Some(ruby_inspect_json(s)?),
                },
                _ => Some(s.clone()),
            },
        })
    };
    let value_attr = |value: Option<String>| match value {
        Some(v) => format!("value=\"{}\" ", html_escape(&v)),
        None => String::new(),
    };
    let wrapped_field = |input: String| {
        format!(
            "\n<div class=\"field-unit__label\">\n  {}\n</div>\n<div class=\"field-unit__field\">\n  {input}\n</div>\n",
            label(a.label)
        )
    };
    Some(match &a.ty {
        Ty::Str | Ty::Json => wrapped_field(wrap(
            errored(a.name),
            format!(
                "<input type=\"text\" {}name=\"{}\" id=\"{}\" />",
                value_attr(text(shown)?),
                html_escape(&name),
                html_escape(&id)
            ),
        )),
        Ty::Number => wrapped_field(wrap(
            errored(a.name),
            format!(
                "<input step=\"any\" type=\"number\" {}name=\"{}\" id=\"{}\" />",
                value_attr(text(shown)?),
                html_escape(&name),
                html_escape(&id)
            ),
        )),
        Ty::DateTime => wrapped_field(wrap(
            errored(a.name),
            format!(
                "<input step=\"1\" {}type=\"datetime-local\" name=\"{}\" id=\"{}\" />",
                value_attr(text(shown)?),
                html_escape(&name),
                html_escape(&id)
            ),
        )),
        Ty::Text | Ty::Serialized => wrapped_field(wrap(
            errored(a.name),
            format!(
                "<textarea name=\"{}\" id=\"{}\">\n{}</textarea>",
                html_escape(&name),
                html_escape(&id),
                html_escape(&text(shown)?.unwrap_or_default())
            ),
        )),
        Ty::Boolean => {
            let checked = match shown {
                Some(Shown::Stored(Some(v))) => v == "true",
                Some(Shown::Given(Some(v))) => boolean(v),
                _ => false,
            };
            let checked = if checked { "checked=\"checked\" " } else { "" };
            wrapped_field(wrap(
                errored(a.name),
                format!(
                    "<input name=\"{0}\" type=\"hidden\" value=\"0\" autocomplete=\"off\" /><input type=\"checkbox\" value=\"1\" {checked}name=\"{0}\" id=\"{1}\" />",
                    html_escape(&name),
                    html_escape(&id)
                ),
            ))
        }
        Ty::Select(options) => {
            let data = text(shown)?;
            let list: Vec<String> = options
                .iter()
                .map(|o| opt(o, o, data.as_deref() == Some(*o)))
                .collect();
            wrapped_field(wrap(
                errored(a.name),
                format!(
                    "<select data-controller=\"select\" name=\"{}\" id=\"{}\">{}</select>",
                    html_escape(&name),
                    html_escape(&id),
                    list.join("\n")
                ),
            ))
        }
        Ty::BelongsTo(target) => {
            let ids = choices.ids.get(target.table)?;
            let selected: Option<i64> = text(shown)?.and_then(|v| v.parse().ok());
            let mut list = vec!["<option value=\"\" label=\" \"></option>".to_string()];
            for id in ids {
                list.push(opt(
                    &id.to_string(),
                    &format!("{} #{id}", target.class),
                    selected == Some(*id),
                ));
            }
            wrapped_field(wrap(
                errored(&param),
                format!(
                    "<select data-controller=\"select\" name=\"{}\" id=\"{}\">{}</select>",
                    html_escape(&name),
                    html_escape(&id),
                    list.join("\n")
                ),
            ))
        }
        Ty::HasMany(target, _) => {
            let ids = choices.ids.get(target.table)?;
            let selected = state.many.get(a.name)?;
            let list: Vec<String> = ids
                .iter()
                .map(|id| {
                    opt(
                        &id.to_string(),
                        &format!("{} #{id}", target.class),
                        selected.contains(id),
                    )
                })
                .collect();
            let name = format!("{key}[{param}][]");
            format!(
                "\n<div class=\"field-unit__label\">\n  {}\n</div>\n<div class=\"field-unit__field\">\n  {}</div>\n",
                label(a.label),
                wrap(
                    errored(&param),
                    format!(
                        "<input name=\"{0}\" type=\"hidden\" value=\"\" autocomplete=\"off\" /><select multiple=\"multiple\" data-controller=\"select\" name=\"{0}\" id=\"{1}\">\n    {2}\n</select>",
                        html_escape(&name),
                        html_escape(&id),
                        list.join("\n")
                    )
                )
            )
        }
        Ty::UserDetail => {
            let selected: Option<i64> = match shown {
                Some(Shown::Stored(Some(v))) => v.parse().ok(),
                _ => None,
            };
            let mut list = String::from("<option value=\"\">Select a user</option>");
            let options: Vec<String> = choices
                .user_emails
                .iter()
                .map(|(id, email)| opt(&id.to_string(), email, selected == Some(*id)))
                .collect();
            list.push_str(&options.join("\n"));
            format!(
                "<div class=\"form-group\">\n  <label class=\"form-label\" for=\"user\">user</label>\n  <select name=\"user\" id=\"user\" class=\"form-control\">{list}</select>\n</div>\n"
            )
        }
    })
}

/// Active Model's boolean cast of a given (non-blank) string.
fn boolean(text: &str) -> bool {
    !matches!(text, "0" | "f" | "F" | "false" | "FALSE" | "off" | "OFF")
}

/// The `new` and `edit` pages' main content (`new.html.erb`, `edit.html.erb`), and the title
/// the layout prints.
pub fn form_page(resource: &Resource, id: Option<i64>, form: &str) -> (String, String) {
    match id {
        None => {
            let title = format!("New {}", resource.title);
            (
                format!("  {title}\n"),
                format!(
                    "\n\n<header class=\"main-content__header\">\n  <h1 class=\"main-content__page-title\">\n      {}\n\n  </h1>\n\n  \n\n  <div>\n    <a class=\"button\" href=\"javascript:history.back()\">Back</a>\n  </div>\n\n  \n</header>\n\n\n\n  <section class=\"main-content__body\">\n    {form}\n  </section>\n\n\n",
                    html_escape(&title)
                ),
            )
        }
        Some(id) => {
            let name = format!("{} #{id}", resource.class);
            let title = format!("Edit {name}");
            (
                title.clone(),
                format!(
                    "\n\n<header class=\"main-content__header\">\n  <h1 class=\"main-content__page-title\">\n    {}\n  </h1>\n\n  \n\n  <div>\n    <a class=\"button\" href=\"{}/{id}\">Show {}</a>\n  </div>\n\n  \n</header>\n\n\n\n  <section class=\"main-content__body\">\n    {form}\n  </section>\n\n\n",
                    html_escape(&title),
                    resource.path(),
                    html_escape(&name)
                ),
            )
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Writes.

/// Why a write is not Rust's to answer.
#[derive(Debug)]
pub struct Decline(pub &'static str);

/// A column's new value as Active Record casts what the form gave.
#[derive(Clone, Debug, PartialEq)]
pub enum Cast {
    Null,
    Text(String),
    Int(i64),
    Bool(bool),
    /// A JSON column's decoded value.
    Json(Json),
    /// A serialized attribute's Ruby string (`Skill#skill_names` given as text).
    Ruby(String),
}

/// One attribute the params assign.
#[derive(Clone, Debug)]
pub struct Assigned {
    pub attr: &'static Attr,
    /// The param as given, after `read_param_value` (blank to nil).
    pub given: Option<String>,
    pub cast: Cast,
}

/// The assigned attributes, and the has_many ids given per association.
pub type Assignment = (Vec<Assigned>, HashMap<&'static str, Vec<i64>>);

/// `params.require(key).permit(form attributes)` and each value's cast. `Err` when Rails might
/// read the params otherwise.
pub fn assign(
    resource: &'static Resource,
    params: &Map<String, Json>,
) -> Result<Assignment, Decline> {
    let Some(Json::Object(fields)) = params.get(resource.key) else {
        // `require` raises ParameterMissing (400) for a missing or empty key, or a string.
        return Err(Decline("no resource params"));
    };
    if fields.is_empty() {
        return Err(Decline("empty resource params"));
    }
    let mut assigned = Vec::new();
    let mut many = HashMap::new();
    for (key, value) in fields {
        let Some(a) = resource.form.iter().find(|a| a.param() == *key) else {
            // Unpermitted: dropped and logged. `user` (UserDetailField) is permitted but not
            // assignable as Rails reads it; anything else is ignored.
            if key == "user" {
                return Err(Decline("user detail param"));
            }
            continue;
        };
        if let Ty::HasMany(..) = a.ty {
            let Json::Array(items) = value else {
                return Err(Decline("has_many not a list"));
            };
            let mut ids = Vec::new();
            for item in items {
                let Json::String(text) = item else {
                    return Err(Decline("has_many id not a string"));
                };
                if writes::blank(Some(text)) {
                    continue;
                }
                let id: i64 = plain_int(text).ok_or(Decline("has_many id"))?;
                ids.push(id);
            }
            many.insert(a.name, ids);
            continue;
        }
        let Json::String(text) = value else {
            return Err(Decline("param not a string"));
        };
        let given = (!writes::blank(Some(text))).then(|| text.clone());
        let cast = cast(a, given.as_deref())?;
        assigned.push(Assigned {
            attr: a,
            given,
            cast,
        });
    }
    Ok((assigned, many))
}

/// An integer as given: digits with an optional `-`, within a 4-byte column.
fn plain_int(text: &str) -> Option<i64> {
    let digits = text.strip_prefix('-').unwrap_or(text);
    if digits.is_empty() || digits.len() > 10 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: i64 = text.parse().ok()?;
    (n.abs() < 1 << 31).then_some(n)
}

fn cast(a: &Attr, given: Option<&str>) -> Result<Cast, Decline> {
    let Some(text) = given else {
        return Ok(Cast::Null);
    };
    Ok(match a.ty {
        Ty::Str | Ty::Text | Ty::Select(_) => Cast::Text(text.to_string()),
        Ty::Number => Cast::Int(plain_int(text).ok_or(Decline("not a plain integer"))?),
        Ty::BelongsTo(_) => {
            // A big id would be a `bigint` column; resume_id and user_id are bigints.
            let digits = text.bytes().all(|b| b.is_ascii_digit());
            if !digits || text.len() > 18 || text.starts_with('0') {
                return Err(Decline("belongs_to id"));
            }
            Cast::Int(text.parse().map_err(|_| Decline("belongs_to id"))?)
        }
        Ty::Boolean => Cast::Bool(boolean(text)),
        // `Type::Json` has no `cast_value`: the string is kept, and stored as a JSON string.
        Ty::Json => {
            if !plain_json(&Json::String(text.to_string())) {
                return Err(Decline("control characters"));
            }
            Cast::Json(Json::String(text.to_string()))
        }
        Ty::Serialized => {
            if text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\t' | '\r'))
            {
                return Err(Decline("control characters"));
            }
            Cast::Ruby(text.to_string())
        }
        Ty::DateTime => return Err(Decline("datetime given")),
        Ty::UserDetail | Ty::HasMany(..) => return Err(Decline("not assignable")),
    })
}

/// Strings Rust encodes as `ActiveSupport::JSON.encode` does: no control characters.
fn plain_json(value: &Json) -> bool {
    let plain = |s: &str| !s.chars().any(char::is_control);
    match value {
        Json::String(s) => plain(s),
        Json::Array(items) => items.iter().all(plain_json),
        Json::Object(map) => map.iter().all(|(k, v)| plain(k) && plain_json(v)),
        _ => true,
    }
}

/// `ActiveSupport::JSON.encode` (`escape_html_entities_in_json`): `<`, `>`, `&` and the line
/// separators as `\uXXXX`, everything else as `JSON.generate` writes it.
pub fn active_support_json(value: &Json) -> String {
    let plain = serde_json::to_string(value).unwrap_or_default();
    let mut out = String::with_capacity(plain.len());
    for c in plain.chars() {
        match c {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c => out.push(c),
        }
    }
    out
}

/// `JSON.dump` of a Ruby string (`serialize ..., coder: JSON`).
fn json_dump_string(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_default()
}

/// The stored value of a column as Active Record holds it, for change detection.
fn stored_cast(a: &Attr, stored: Option<&str>) -> Result<Cast, Decline> {
    let Some(text) = stored else {
        return Ok(Cast::Null);
    };
    Ok(match a.ty {
        Ty::Str | Ty::Text | Ty::Select(_) => Cast::Text(text.to_string()),
        Ty::Number | Ty::BelongsTo(_) => Cast::Int(text.parse().map_err(|_| Decline("int"))?),
        Ty::Boolean => Cast::Bool(text == "true"),
        Ty::Json => {
            let value: Json = serde_json::from_str(text).map_err(|_| Decline("stored json"))?;
            if value.is_null() {
                Cast::Null
            } else {
                Cast::Json(value)
            }
        }
        Ty::Serialized => match serde_json::from_str::<Json>(text) {
            Ok(Json::Null) => Cast::Null,
            Ok(Json::String(s)) => Cast::Ruby(s),
            Ok(other) => Cast::Json(other),
            Err(_) => return Err(Decline("stored serialized")),
        },
        _ => return Err(Decline("stored")),
    })
}

/// The SQL value of a cast: `(text, type)` to bind as `$n::type`.
fn sql_value(a: &Attr, cast: &Cast) -> Option<String> {
    match cast {
        Cast::Null => None,
        Cast::Text(s) => Some(s.clone()),
        Cast::Int(n) => Some(n.to_string()),
        Cast::Bool(b) => Some(b.to_string()),
        Cast::Json(v) => Some(match a.ty {
            Ty::Serialized => serde_json::to_string(v).unwrap_or_default(),
            _ => active_support_json(v),
        }),
        Cast::Ruby(s) => Some(json_dump_string(s)),
    }
}

/// The record's attributes after assignment, as the validations read them.
pub struct Draft {
    pub resource: &'static Resource,
    /// Each column's value: stored (`update`) or nil (`create`), then assigned.
    pub values: HashMap<&'static str, Cast>,
    /// The attributes whose value changed.
    pub changed: Vec<&'static str>,
    pub id: Option<i64>,
}

impl Draft {
    fn text(&self, name: &str) -> Option<&str> {
        match self.values.get(name)? {
            Cast::Text(s) | Cast::Ruby(s) => Some(s),
            _ => None,
        }
    }

    fn blank(&self, name: &str) -> bool {
        match self.values.get(name) {
            None | Some(Cast::Null) => true,
            Some(Cast::Text(s)) | Some(Cast::Ruby(s)) => writes::blank(Some(s)),
            Some(Cast::Json(Json::Array(a))) => a.is_empty(),
            Some(Cast::Json(Json::Object(o))) => o.is_empty(),
            Some(Cast::Json(Json::String(s))) => writes::blank(Some(s)),
            Some(Cast::Json(Json::Bool(b))) | Some(Cast::Bool(b)) => !b,
            _ => false,
        }
    }

    /// `value.to_s.length` as the length validator counts it (characters).
    fn length(&self, name: &str) -> usize {
        self.text(name).map_or(0, |s| s.chars().count())
    }

    fn int(&self, name: &str) -> Option<i64> {
        match self.values.get(name)? {
            Cast::Int(n) => Some(*n),
            _ => None,
        }
    }
}

/// The model's validations, in order: `(attribute, full message)`.
pub struct Errors(pub Vec<(&'static str, String)>);

impl Errors {
    /// `errors.add`: an error already on the attribute with the same message is not added
    /// twice (Devise's validations and the model's own say some things twice).
    fn add(&mut self, attr: &'static str, label: &str, message: &str) {
        let full = format!("{label} {message}");
        if !self.0.iter().any(|(a, m)| *a == attr && *m == full) {
            self.0.push((attr, full));
        }
    }

    fn presence(&mut self, d: &Draft, attr: &'static str, label: &str) {
        if d.blank(attr) {
            self.add(attr, label, "can't be blank");
        }
    }

    fn length(&mut self, d: &Draft, attr: &'static str, label: &str, min: usize, max: usize) {
        let n = d.length(attr);
        if n < min {
            self.add(
                attr,
                label,
                &format!("is too short (minimum is {min} characters)"),
            );
        } else if n > max {
            self.add(
                attr,
                label,
                &format!("is too long (maximum is {max} characters)"),
            );
        }
    }

    /// `length: ..., allow_blank: true`.
    fn length_unless_blank(
        &mut self,
        d: &Draft,
        attr: &'static str,
        label: &str,
        min: usize,
        max: usize,
    ) {
        if !d.blank(attr) {
            self.length(d, attr, label, min, max);
        }
    }
}

/// `ArabicText::PATTERN`.
fn arabic(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(c, '\u{0600}'..='\u{06FF}' | '\u{0750}'..='\u{077F}' | '\u{08A0}'..='\u{08FF}'
            | '\u{FB50}'..='\u{FDFF}' | '\u{FE70}'..='\u{FEFF}')
    })
}

/// `str.match?(/\d{4}-\d{2}/)` (unanchored, ASCII digits only as Ruby's `\d`).
fn year_month(text: &str) -> bool {
    let b = text.as_bytes();
    b.windows(7).any(|w| {
        w[..4].iter().all(u8::is_ascii_digit)
            && w[4] == b'-'
            && w[5..].iter().all(u8::is_ascii_digit)
    })
}

/// Today's `YYYY-MM` (`Date.current`, UTC).
fn this_month() -> String {
    let stamp = Stamp::now();
    stamp.iso8601(0)[..7].to_string()
}

/// What the validations need from the database.
pub struct Lookups {
    /// Whether each `belongs_to` row named exists (`resume`, `user`).
    pub resume_exists: Option<bool>,
    pub user_exists: Option<bool>,
    /// Another user with this email (`uniqueness`).
    pub email_taken: bool,
}

pub fn validate(d: &Draft, l: &Lookups) -> Errors {
    let mut e = Errors(Vec::new());
    let new = d.id.is_none();
    let changed = |name: &str| d.changed.contains(&name);
    match d.resource.model {
        Model::Certification
        | Model::Education
        | Model::Language
        | Model::Skill
        | Model::WorkExperience
            if l.resume_exists != Some(true) =>
        {
            e.add("resume", "Resume", "must exist");
        }
        _ => {}
    }
    match d.resource.model {
        Model::Certification => {
            e.presence(d, "name", "Name");
            e.presence(d, "organization", "Organization");
        }
        Model::Education => {
            e.presence(d, "degree", "Degree");
            e.presence(d, "institution", "Institution");
            e.presence(d, "start_date", "Start date");
        }
        Model::Language => {
            e.presence(d, "language", "Language");
            e.presence(d, "proficiency", "Proficiency");
        }
        Model::Skill => {
            e.presence(d, "category", "Category");
            e.presence(d, "skill_names", "Skill names");
            e.length_unless_blank(d, "name", "Name", 2, 50);
            if !d.blank("level")
                && !["beginner", "intermediate", "advanced", "expert"]
                    .contains(&d.text("level").unwrap_or(""))
            {
                e.add("level", "Level", "is not included in the list");
            }
        }
        Model::WorkExperience => {
            e.presence(d, "company", "Company");
            e.length(d, "company", "Company", 2, 100);
            e.presence(d, "job_title", "Job title");
            e.length(d, "job_title", "Job title", 2, 100);
            e.presence(d, "start_date", "Start date");
            e.length_unless_blank(d, "position", "Position", 3, 100);
            e.length_unless_blank(d, "arabic_description", "Arabic description", 20, 2000);
            e.length_unless_blank(d, "english_description", "English description", 0, 2000);
            if changed("responsibilities") && d.text("responsibilities").is_some_and(arabic) {
                e.add(
                    "responsibilities",
                    "Responsibilities",
                    "must be translated to English with AI",
                );
            }
            let start = d.text("start_date").filter(|s| !writes::blank(Some(s)));
            let end = d.text("end_date").filter(|s| !writes::blank(Some(s)));
            if let (Some(start), Some(end)) = (start, end)
                && year_month(start)
                && year_month(end)
                && end <= start
            {
                e.add("end_date", "End date", "must be after start date");
            }
            if let Some(start) = start
                && year_month(start)
                && start > this_month().as_str()
            {
                e.add("start_date", "Start date", "cannot be in the future");
            }
        }
        Model::CvGeneration => {
            if l.user_exists != Some(true) {
                e.add("user", "User", "must exist");
            }
            e.presence(d, "job_description", "Job description");
            e.length(d, "job_description", "Job description", 10, 5000);
            e.presence(d, "ai_model", "Ai model");
            e.presence(d, "status", "Status");
            if !CV_STATUSES.contains(&d.text("status").unwrap_or("\0")) {
                e.add("status", "Status", "is not included in the list");
            }
            if let Some(n) = d.int("tokens_used")
                && n < 0
            {
                e.add(
                    "tokens_used",
                    "Tokens used",
                    "must be greater than or equal to 0",
                );
            }
        }
        Model::AiTranslation => {
            if l.user_exists != Some(true) {
                e.add("user", "User", "must exist");
            }
            e.presence(d, "arabic_text", "Arabic text");
            e.length(d, "arabic_text", "Arabic text", 5, 5000);
            e.length(d, "english_text", "English text", 0, 5000);
            if let Some(q) = d.text("translation_quality")
                && !["low", "medium", "high"].contains(&q)
            {
                e.add(
                    "translation_quality",
                    "Translation quality",
                    "is not included in the list",
                );
            }
            if !AI_STATUSES.contains(&d.text("status").unwrap_or("\0")) {
                e.add("status", "Status", "is not included in the list");
            }
            e.presence(d, "ai_model", "Ai model");
            if let Some(n) = d.int("tokens_used")
                && n <= 0
            {
                e.add("tokens_used", "Tokens used", "must be greater than 0");
            }
        }
        Model::Resume => {
            if l.user_exists != Some(true) {
                e.add("user", "User", "must exist");
            }
            e.presence(d, "user_id", "User");
            e.presence(d, "complete_name", "Complete name");
            e.length(d, "complete_name", "Complete name", 2, 100);
            e.presence(d, "email", "Email");
            if !writes::mailto_email(d.text("email").unwrap_or("")) {
                e.add("email", "Email", "is invalid");
            }
            e.length_unless_blank(d, "phone_number", "Phone number", 0, 50);
            e.length_unless_blank(d, "city", "City", 0, 100);
            e.length_unless_blank(d, "country", "Country", 0, 100);
            e.length_unless_blank(d, "professional_summary", "Professional summary", 0, 1000);
            e.length_unless_blank(
                d,
                "professional_summary_english",
                "Professional summary english",
                0,
                1000,
            );
            if changed("professional_summary_english")
                && d.text("professional_summary_english").is_some_and(arabic)
            {
                e.add(
                    "professional_summary_english",
                    "Professional summary english",
                    "must be translated to English with AI",
                );
            }
            e.length_unless_blank(d, "title", "Title", 3, 100);
            e.length_unless_blank(d, "target_position", "Target position", 3, 100);
            e.length_unless_blank(d, "summary", "Summary", 0, 1000);
            if let Some(n) = d.int("ats_score") {
                if n <= 0 {
                    e.add("ats_score", "Ats score", "must be greater than 0");
                } else if n >= 101 {
                    e.add("ats_score", "Ats score", "must be less than 101");
                }
            }
        }
        Model::User => {
            let email = d.text("email").unwrap_or("");
            let email_changed = changed("email");
            // Devise's :validatable, then the model's own.
            e.presence(d, "email", "Email");
            if email_changed && !email.is_empty() && l.email_taken {
                e.add("email", "Email", "has already been taken");
            }
            if email_changed && !email.is_empty() && !devise_email(email) {
                e.add("email", "Email", "is invalid");
            }
            if new {
                e.add("password", "Password", "can't be blank");
            }
            e.presence(d, "email", "Email");
            if l.email_taken && !d.blank("email") {
                e.add("email", "Email", "has already been taken");
            }
            if !writes::mailto_email(email) {
                e.add("email", "Email", "is invalid");
            }
            e.presence(d, "name", "Name");
            e.length(d, "name", "Name", 2, 100);
        }
    }
    e
}

/// Devise's `email_regexp` (`/\A[^@\s]+@[^@\s]+\z/`).
fn devise_email(email: &str) -> bool {
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    let ok = |s: &str| !s.is_empty() && !s.contains('@') && !s.chars().any(char::is_whitespace);
    ok(local) && ok(domain)
}

/// The draft from the stored record (or none) and the assigned values; Devise's callbacks on a
/// user (`downcase_keys`, `strip_whitespace`).
pub fn draft(
    resource: &'static Resource,
    id: Option<i64>,
    record: Option<&Record>,
    assigned: &[Assigned],
) -> Result<Draft, Decline> {
    let mut values = HashMap::new();
    let mut stored = HashMap::new();
    for a in resource.form {
        let Some(column) = a.column() else { continue };
        if matches!(a.ty, Ty::UserDetail) {
            let v = record.and_then(|r| r.get("user_id").cloned().flatten());
            let cast = match v {
                Some(v) => Cast::Int(v.parse().map_err(|_| Decline("user_id"))?),
                None => Cast::Null,
            };
            values.insert("user_id", cast.clone());
            stored.insert("user_id", cast);
            continue;
        }
        let v = match record {
            Some(r) => r.get(column).cloned().flatten(),
            None => default(resource, column).map(str::to_string),
        };
        let cast = match a.ty {
            Ty::DateTime => match v {
                Some(v) => Cast::Text(v),
                None => Cast::Null,
            },
            _ => stored_cast(a, v.as_deref())?,
        };
        values.insert(a.name, cast.clone());
        stored.insert(a.name, cast);
    }
    for given in assigned {
        values.insert(given.attr.name, given.cast.clone());
    }
    if resource.model == Model::User
        && let Some(Cast::Text(email)) = values.get("email")
    {
        if !email.is_ascii() {
            return Err(Decline("non-ASCII email"));
        }
        let fixed = email.to_ascii_lowercase();
        let fixed = fixed
            .trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r' | '\0'))
            .to_string();
        values.insert("email", Cast::Text(fixed));
    }
    let changed = values
        .iter()
        .filter(|(name, value)| stored.get(*name) != Some(*value))
        .map(|(name, _)| *name)
        .collect();
    Ok(Draft {
        resource,
        values,
        changed,
        id,
    })
}

/// The `UPDATE` or `INSERT` for a valid draft: the changed columns (all assigned on create) and
/// the timestamps.
pub fn write_sql(d: &Draft, now: &str) -> (String, Vec<Option<String>>) {
    let t = d.resource.table;
    let mut columns = Vec::new();
    let mut binds: Vec<Option<String>> = Vec::new();
    let mut casts = Vec::new();
    let mut names: Vec<&'static str> = d.changed.clone();
    // In the form's order, as Active Record lists changed attributes in assignment order;
    // the order of a SET list does not change the row.
    names.sort_by_key(|name| {
        d.resource
            .form
            .iter()
            .position(|a| a.name == *name)
            .unwrap_or(usize::MAX)
    });
    for name in names {
        let Some(a) = d.resource.form.iter().find(|a| a.name == name) else {
            continue;
        };
        let Some(column) = a.column() else { continue };
        let value = d.values.get(a.name).cloned().unwrap_or(Cast::Null);
        let ty = match a.ty {
            Ty::Number => "integer",
            Ty::BelongsTo(_) | Ty::UserDetail => "bigint",
            Ty::Boolean => "boolean",
            Ty::DateTime => "timestamp",
            Ty::Json => "text",
            _ => "text",
        };
        columns.push(column);
        binds.push(sql_value(a, &value));
        casts.push(ty);
    }
    // Devise's `clear_reset_password_token` when the email or password changed.
    if d.resource.model == Model::User
        && d.id.is_some()
        && (d.changed.contains(&"email") || d.changed.contains(&"encrypted_password"))
    {
        for column in ["reset_password_token", "reset_password_sent_at"] {
            if let Some(i) = columns.iter().position(|c| *c == column) {
                binds[i] = None;
            } else {
                columns.push(column);
                binds.push(None);
                casts.push(if column == "reset_password_token" {
                    "text"
                } else {
                    "timestamp"
                });
            }
        }
    }
    let placeholder = |i: usize, ty: &str, column: &str| {
        // A json column takes text cast to its own type.
        let target = match (ty, column) {
            ("text", "metadata") if t == "ai_translations" => "::jsonb".to_string(),
            ("text", "metadata" | "ats_keywords") => "::json".to_string(),
            _ => format!("::{ty}"),
        };
        format!("${}{target}", i + 1)
    };
    match d.id {
        Some(id) => {
            let mut sets: Vec<String> = columns
                .iter()
                .zip(&casts)
                .enumerate()
                .map(|(i, (c, ty))| format!("\"{c}\" = {}", placeholder(i, ty, c)))
                .collect();
            sets.push(format!("\"updated_at\" = '{now}'"));
            (
                format!(
                    "UPDATE \"{t}\" SET {} WHERE \"{t}\".\"id\" = {id}",
                    sets.join(", ")
                ),
                binds,
            )
        }
        None => {
            let mut names: Vec<String> = columns.iter().map(|c| format!("\"{c}\"")).collect();
            let mut values: Vec<String> = columns
                .iter()
                .zip(&casts)
                .enumerate()
                .map(|(i, (c, ty))| placeholder(i, ty, c))
                .collect();
            if d.resource.model == Model::AiTranslation && !columns.contains(&"status") {
                // `before_create :set_default_status`.
                names.push("\"status\"".into());
                values.push("'pending'".into());
            }
            names.push("\"created_at\"".into());
            names.push("\"updated_at\"".into());
            values.push(format!("'{now}'"));
            values.push(format!("'{now}'"));
            (
                format!(
                    "INSERT INTO \"{t}\" ({}) VALUES ({}) RETURNING \"id\"",
                    names.join(", "),
                    values.join(", ")
                ),
                binds,
            )
        }
    }
}

/// The form state a failed write renders: the given values as given, the rest as stored.
pub fn failed_state(
    resource: &Resource,
    stored: FormState,
    d: &Draft,
    assigned: &[Assigned],
    many: &HashMap<&'static str, Vec<i64>>,
    errors: &Errors,
) -> FormState {
    let mut state = stored;
    for given in assigned {
        let shown = match given.attr.ty {
            // A select prints the cast value; Active Record keeps the string.
            Ty::Select(_) | Ty::BelongsTo(_) => Shown::Given(match &given.cast {
                Cast::Text(s) => Some(s.clone()),
                Cast::Int(n) => Some(n.to_string()),
                _ => None,
            }),
            _ => Shown::Given(given.given.clone()),
        };
        state.values.insert(given.attr.name, shown);
    }
    if resource.model == Model::User
        && let Some(Cast::Text(email)) = d.values.get("email")
    {
        state
            .values
            .insert("email", Shown::Given(Some(email.clone())));
    }
    for (name, ids) in many {
        state.many.insert(name, ids.clone());
    }
    state.messages = errors.0.iter().map(|(_, m)| m.clone()).collect();
    state.errored = errors.0.iter().map(|(a, _)| *a).collect();
    state
}

/// The `dependent:` work `destroy` does before deleting the row, in the models' order.
pub fn dependents(resource: &Resource) -> Vec<String> {
    let resume_parts = |where_: &str| -> Vec<String> {
        let mut out = Vec::new();
        for table in [
            "work_experiences",
            "skills",
            "educations",
            "certifications",
            "languages",
            "ai_translations",
            "cv_generations",
        ] {
            out.push(format!(
                "DELETE FROM \"{table}\" WHERE \"{table}\".\"resume_id\" IN ({where_})"
            ));
        }
        for table in ["linkedin_imports", "cv_imports"] {
            out.push(format!(
                "UPDATE \"{table}\" SET \"resume_id\" = NULL WHERE \"{table}\".\"resume_id\" IN ({where_})"
            ));
        }
        out
    };
    match resource.model {
        Model::Resume => resume_parts("$1"),
        Model::User => {
            let mut out = vec![
                "DELETE FROM \"user_identities\" WHERE \"user_identities\".\"user_id\" = $1".into(),
            ];
            out.extend(resume_parts(
                "SELECT \"resumes\".\"id\" FROM \"resumes\" WHERE \"resumes\".\"user_id\" = $1",
            ));
            out.push("DELETE FROM \"resumes\" WHERE \"resumes\".\"user_id\" = $1".into());
            for table in [
                "ai_translations",
                "cv_generations",
                "linkedin_imports",
                "cv_imports",
                "cv_analyses",
                "credit_ledger_entries",
                "credit_purchases",
                "coupon_redemptions",
            ] {
                out.push(format!(
                    "DELETE FROM \"{table}\" WHERE \"{table}\".\"user_id\" = $1"
                ));
            }
            out
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prints_json_in_text_fields_as_tag_option_does() {
        assert_eq!(
            json_text_field(r#"["a", 1, null, {"b": [2, true]}, ["c", "d"]]"#).unwrap(),
            Some("a 1  {\"b\"=>[2, true]} c d".into())
        );
        assert_eq!(json_text_field("null").unwrap(), None);
        assert_eq!(json_text_field(r#""x""#).unwrap(), Some("x".into()));
        assert_eq!(json_text_field("{}").unwrap(), Some(String::new()));
        assert_eq!(
            json_text_field(r#"{"a": 1, "b": [2, null], "c": null}"#).unwrap(),
            Some("a 1 b [2, nil] c ".into())
        );
    }

    #[test]
    fn encodes_json_as_active_support_does() {
        let value: Json = serde_json::from_str(r#"["<a> & b", "é", "a/b"]"#).unwrap();
        assert_eq!(
            active_support_json(&value),
            r#"["\u003ca\u003e \u0026 b","é","a/b"]"#
        );
    }

    #[test]
    fn reads_integers_as_given() {
        assert_eq!(plain_int("12"), Some(12));
        assert_eq!(plain_int("-3"), Some(-3));
        assert_eq!(plain_int("1.5"), None);
        assert_eq!(plain_int("99999999999"), None);
        assert_eq!(plain_int(""), None);
    }

    #[test]
    fn matches_year_months_and_arabic_as_ruby() {
        assert!(year_month("2024-01"));
        assert!(year_month("from 2024-01 on"));
        assert!(!year_month("2024-1"));
        assert!(arabic("مرحبا"));
        assert!(!arabic("hello"));
    }

    #[test]
    fn validates_certifications_as_the_model_does() {
        let assigned = assign(
            &CERTIFICATIONS,
            &serde_json::from_str(r#"{"certification": {"name": "", "organization": "x"}}"#)
                .unwrap(),
        )
        .unwrap()
        .0;
        let d = draft(&CERTIFICATIONS, None, None, &assigned).unwrap();
        let errors = validate(
            &d,
            &Lookups {
                resume_exists: None,
                user_exists: None,
                email_taken: false,
            },
        );
        let messages: Vec<&str> = errors.0.iter().map(|(_, m)| m.as_str()).collect();
        assert_eq!(messages, ["Resume must exist", "Name can't be blank"]);
    }
}
