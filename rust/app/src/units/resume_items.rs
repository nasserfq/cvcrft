//! The résumé page's item forms, for a signed-in user: WorkExperiencesController#update and
//! #destroy (`PATCH`/`PUT`/`DELETE /resumes/:resume_id/work_experiences/:id`) and
//! SkillsController#create, #update and #destroy (`POST /resumes/:resume_id/skills`,
//! `PATCH`/`PUT`/`DELETE /resumes/:resume_id/skills/:id`), forms sending `_method` included.
//!
//! Who Rust serves is who `units::writes` reads (session, user, locale, CSRF: these controllers
//! skip no check), with a form body, none, or a JSON body that has the item's key (ParamsWrapper
//! leaves it alone; another JSON body, whose keys it would wrap, goes to Rails). Every answer is `redirect_to @resume` with an English
//! `notice` or `alert` in the flash, whatever the format.
//!
//! - `params.require(:work_experience)` / `(:skill)` must be a non-empty hash (none or an empty
//!   value is `ParameterMissing`: public/400.html, or PublicExceptions' JSON); the permitted keys
//!   (`work_experience_params`, `skill_params`) must hold text, the others are dropped as
//!   `permit` drops them. Anything else (500, a value `permit` drops) goes to Rails. Text in
//!   `ats_keywords` is stored as a JSON string, as the `json` column casts it.
//! - update: the attributes assigned, the model's validations run on the whole row (ported below),
//!   then only the columns whose value changed and `updated_at` are written, as partial updates
//!   do; nothing at all when nothing changed. A skill's `skill_names` is `serialize ..., coder:
//!   JSON`: when the stored text is not what the coder would write for its value, Active Record
//!   counts it as changed in place and writes it again. Rust serves text that is a list of
//!   strings (or none, or blank); anything else goes to Rails.
//! - destroy: the row (the models have no callbacks).
//! - create (skills): `skill_names` is not permitted, so `validates :skill_names, presence: true`
//!   always fails: the alert, and nothing is written.
//!
//! Another user's résumé, an item of another résumé or none: Rails' 404 page for HTML; JSON goes
//! to Rails.

use std::path::Path;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value as Json};
use sqlx::PgPool;

use super::html::{self, Format, Site};
use super::resume_show::plain_id;
use super::writes::{self, Csrf, Stamp, Write, blank};
use crate::original::{self, Original};
use crate::rails_session::PgUsers;

/// Kill switch: `RUST_ANYTHING_UNIT_RESUME_ITEMS=original` leaves the item forms to Rails.
pub const SWITCH: &str = "RUST_ANYTHING_UNIT_RESUME_ITEMS";

pub const PATHS: [&str; 3] = [
    "/resumes/{resume_id}/work_experiences/{id}",
    "/resumes/{resume_id}/skills",
    "/resumes/{resume_id}/skills/{id}",
];

/// `work_experience_params`, without `ats_keywords` (`ats_keywords` reads it).
const EXPERIENCE_FIELDS: [&str; 6] = [
    "company",
    "position",
    "start_date",
    "end_date",
    "arabic_description",
    "english_description",
];

/// `skill_params`.
const SKILL_FIELDS: [&str; 3] = ["name", "level", "category"];

/// `validates :level, inclusion: { in: ... }`.
const LEVELS: [&str; 4] = ["beginner", "intermediate", "advanced", "expert"];

const FIND_RESUME: &str = "SELECT \"resumes\".\"id\" FROM \"resumes\" WHERE \"resumes\".\"user_id\" = $1 \
     AND \"resumes\".\"id\" = $2 LIMIT 1";

const FIND_EXPERIENCE: &str = "SELECT \"company\", \"position\", \"job_title\", \"start_date\", \
     \"end_date\", \"arabic_description\", \"english_description\", \"ats_keywords\"::text \
     FROM \"work_experiences\" \
     WHERE \"work_experiences\".\"resume_id\" = $1 AND \"work_experiences\".\"id\" = $2 LIMIT 1 \
     FOR UPDATE";

const UPDATE_EXPERIENCE: &str = "UPDATE \"work_experiences\" SET \
     \"company\" = CASE WHEN $2 THEN $3 ELSE \"company\" END, \
     \"position\" = CASE WHEN $4 THEN $5 ELSE \"position\" END, \
     \"start_date\" = CASE WHEN $6 THEN $7 ELSE \"start_date\" END, \
     \"end_date\" = CASE WHEN $8 THEN $9 ELSE \"end_date\" END, \
     \"arabic_description\" = CASE WHEN $10 THEN $11 ELSE \"arabic_description\" END, \
     \"english_description\" = CASE WHEN $12 THEN $13 ELSE \"english_description\" END, \
     \"ats_keywords\" = CASE WHEN $14 THEN $15::json ELSE \"ats_keywords\" END, \
     \"updated_at\" = $16::timestamp WHERE \"work_experiences\".\"id\" = $1";

const DELETE_EXPERIENCE: &str =
    "DELETE FROM \"work_experiences\" WHERE \"work_experiences\".\"id\" = $1";

const FIND_SKILL: &str = "SELECT \"name\", \"level\", \"category\", \"skill_names\" FROM \"skills\" \
     WHERE \"skills\".\"resume_id\" = $1 AND \"skills\".\"id\" = $2 LIMIT 1 FOR UPDATE";

const UPDATE_SKILL: &str = "UPDATE \"skills\" SET \
     \"name\" = CASE WHEN $2 THEN $3 ELSE \"name\" END, \
     \"level\" = CASE WHEN $4 THEN $5 ELSE \"level\" END, \
     \"category\" = CASE WHEN $6 THEN $7 ELSE \"category\" END, \
     \"skill_names\" = CASE WHEN $8 THEN $9 ELSE \"skill_names\" END, \
     \"updated_at\" = $10::timestamp WHERE \"skills\".\"id\" = $1";

const DELETE_SKILL: &str = "DELETE FROM \"skills\" WHERE \"skills\".\"id\" = $1";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Item {
    Experience,
    Skill,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Create,
    Update(i64),
    Destroy(i64),
}

/// The route Rails matches for `path` and the method after Rack::MethodOverride.
fn route(path: &str, method: &Method) -> Option<(i64, Item, Action)> {
    let mut parts = path.strip_prefix("/resumes/")?.split('/');
    let resume = plain_id(parts.next()?)?;
    let item = match parts.next()? {
        "work_experiences" => Item::Experience,
        "skills" => Item::Skill,
        _ => return None,
    };
    let id = parts.next();
    if parts.next().is_some() {
        return None;
    }
    let action = match (id, method) {
        (None, &Method::POST) if item == Item::Skill => Action::Create,
        (Some(id), &Method::PATCH | &Method::PUT) => Action::Update(plain_id(id)?),
        (Some(id), &Method::DELETE) => Action::Destroy(plain_id(id)?),
        _ => return None,
    };
    Some((resume, item, action))
}

/// What `params.require(key).permit(*fields)` gives.
#[derive(Debug, PartialEq)]
enum Permitted {
    /// The permitted fields given, as text.
    Fields(Vec<(&'static str, String)>),
    /// `ActionController::ParameterMissing`: no `key`, or an empty value. Rails' 400.
    Missing,
    /// Rust leaves it to Rails: a value `require` returns but `permit` cannot take (text), a
    /// permitted key holding anything but text, a NUL Postgres refuses.
    Rails,
}

fn permitted(params: &Map<String, Json>, key: &str, fields: &[&'static str]) -> Permitted {
    let given = match params.get(key) {
        None | Some(Json::Null) => return Permitted::Missing,
        Some(Json::String(text)) if blank(Some(text)) => return Permitted::Missing,
        Some(Json::Array(items)) if items.is_empty() => return Permitted::Missing,
        Some(Json::Object(given)) if given.is_empty() => return Permitted::Missing,
        Some(Json::Object(given)) => given,
        Some(_) => return Permitted::Rails,
    };
    let mut out = Vec::new();
    for field in fields {
        match given.get(*field) {
            None => {}
            Some(Json::String(text)) if !text.contains('\0') => {
                out.push((*field, text.clone()));
            }
            Some(_) => return Permitted::Rails,
        }
    }
    Permitted::Fields(out)
}

/// One column: what the row holds and what the form assigns.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Column {
    pub(super) stored: Option<String>,
    pub(super) assigned: Option<String>,
}

impl Column {
    /// The attribute's value after the assignment.
    fn value(&self) -> Option<&str> {
        self.assigned.as_deref().or(self.stored.as_deref())
    }

    /// `attribute_changed?`: text assigned that differs from the row's.
    fn changed(&self) -> bool {
        self.assigned.is_some() && self.assigned != self.stored
    }
}

fn chars(text: &str) -> usize {
    text.chars().count()
}

/// `presence: true, length: { minimum:, maximum: }`.
fn present_within(value: Option<&str>, min: usize, max: usize) -> bool {
    !blank(value) && value.is_some_and(|t| (min..=max).contains(&chars(t)))
}

/// `length: { minimum:, maximum: }, allow_blank: true`.
fn blank_or_within(value: Option<&str>, min: usize, max: usize) -> bool {
    blank(value) || value.is_some_and(|t| (min..=max).contains(&chars(t)))
}

/// Ruby's `/\d{4}-\d{2}/` anywhere in the text (`\d` is ASCII).
pub(crate) fn has_year_month(text: &str) -> bool {
    text.as_bytes().windows(7).any(|w| {
        w[..4].iter().all(u8::is_ascii_digit)
            && w[4] == b'-'
            && w[5..].iter().all(u8::is_ascii_digit)
    })
}

/// `WorkExperience#valid?` for the row's values after the assignment; `this_month` is
/// `Date.current.strftime("%Y-%m")` (UTC).
pub(super) fn experience_valid(columns: &[(&str, Column)], this_month: &str) -> bool {
    let value = |name: &str| {
        columns
            .iter()
            .find(|(n, _)| *n == name)
            .and_then(|(_, c)| c.value())
    };
    let start = value("start_date");
    let end = value("end_date");
    let dates_ok = match (start, end) {
        (Some(start), Some(end)) if !blank(Some(start)) && !blank(Some(end)) => {
            !(has_year_month(start) && has_year_month(end) && end.as_bytes() <= start.as_bytes())
        }
        _ => true,
    };
    let not_future = match start {
        Some(start) if !blank(Some(start)) && has_year_month(start) => {
            start.as_bytes() <= this_month.as_bytes()
        }
        _ => true,
    };
    present_within(value("company"), 2, 100)
        && present_within(value("job_title"), 2, 100)
        && !blank(start)
        && blank_or_within(value("position"), 3, 100)
        && blank_or_within(value("arabic_description"), 20, 2000)
        && blank_or_within(value("english_description"), 0, 2000)
        && dates_ok
        && not_future
}

/// A skill's names, and the text Active Record writes back when the stored text is not what the
/// coder writes for them (`None` when it is).
type Names = (Vec<Json>, Option<String>);

/// `skill_names` as the JSON coder reads it: `Ok(None)` for none or blank text (nil), the list
/// and its rewrite, or `Err` for any other value (Rust leaves it to Rails).
fn skill_names(raw: Option<&str>) -> Result<Option<Names>, ()> {
    let Some(raw) = raw.filter(|raw| !blank(Some(raw))) else {
        return Ok(None);
    };
    let Ok(Json::Array(items)) = serde_json::from_str::<Json>(raw) else {
        return Err(());
    };
    // Text, whole numbers, booleans and nil, which the JSON gem writes as serde_json does.
    let names = items
        .into_iter()
        .map(|item| match item {
            Json::String(_) | Json::Bool(_) | Json::Null => Ok(item),
            Json::Number(ref n) if n.is_i64() || n.is_u64() => Ok(item),
            _ => Err(()),
        })
        .collect::<Result<Vec<_>, _>>()?;
    // `ActiveRecord::Coders::JSON#dump`: the JSON gem with `escape: false`, as serde_json writes.
    let encoded = serde_json::to_string(&names).map_err(|_| ())?;
    let rewrite = (encoded != raw).then_some(encoded);
    Ok(Some((names, rewrite)))
}

/// `Skill#valid?` after the assignment.
fn skill_valid(name: &Column, level: &Column, category: &Column, names: &[Json]) -> bool {
    !blank(category.value())
        && !names.is_empty()
        && blank_or_within(name.value(), 2, 50)
        && (blank(level.value()) || level.value().is_some_and(|l| LEVELS.contains(&l)))
}

/// What the controller does, before the redirect.
enum Outcome {
    /// `redirect_to @resume` with this flash.
    Redirect(&'static str, &'static str),
    NotFound,
    /// `ParameterMissing`: public/400.html, or PublicExceptions' JSON.
    BadRequest,
    /// Rails answers.
    Rails,
}

pub struct ResumeItems {
    site: Arc<Site>,
    db: PgUsers,
    writer: PgPool,
    /// public/404.html, Rails' answer to `RecordNotFound`.
    not_found: html::NotFoundPages,
    /// public/400.html, Rails' answer to `ParameterMissing`.
    bad_request: axum::body::Bytes,
}

impl ResumeItems {
    pub fn load(root: &Path, site: Arc<Site>, db: PgUsers, writer: PgPool) -> Result<Self, String> {
        let not_found = html::NotFoundPages::load(root)?;
        let path = root.join("public/400.html");
        let bad_request = std::fs::read(&path)
            .map(axum::body::Bytes::from)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Self {
            site,
            db,
            writer,
            not_found,
            bad_request,
        })
    }

    async fn answer(&self, mut write: Write, path: &str) -> Option<Response> {
        let (resume, item, action) = route(path, &write.method)?;
        // ParamsWrapper leaves a JSON body alone when it already has the item's key.
        let key = match item {
            Item::Experience => "work_experience",
            Item::Skill => "skill",
        };
        if write.json_body && !matches!(write.params.get(key), Some(Json::Object(_))) {
            return None;
        }
        let user = self
            .db
            .session_user(&write.user)
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: finding the user: {why}"))
            .ok()??;
        write.visit.sign_in_as(user.id, &user.locale).await?;
        let mut tx = self
            .writer
            .begin()
            .await
            .map_err(|why| eprintln!("front door: {SWITCH}: {why}"))
            .ok()?;
        let outcome = act(&mut tx, &write.params, user.id, resume, item, action).await;
        let outcome = match outcome {
            Ok(Outcome::Redirect(name, text)) => match tx.commit().await {
                Ok(()) => Outcome::Redirect(name, text),
                Err(why) => {
                    eprintln!("front door: {SWITCH}: {path}: {why}");
                    return None;
                }
            },
            Ok(other) => {
                let _ = tx.rollback().await;
                other
            }
            Err(why) => {
                eprintln!("front door: {SWITCH}: {path}: {why}");
                let _ = tx.rollback().await;
                return None;
            }
        };
        let Write {
            mut visit,
            base_url,
            ..
        } = write;
        match outcome {
            Outcome::Redirect(name, text) => {
                visit.set_flash(name, text.to_string());
                visit.redirect(&self.site, &format!("{base_url}/resumes/{resume}"))
            }
            Outcome::NotFound => (visit.format == Format::Html).then(|| {
                html::not_found(
                    self.not_found.page(&visit),
                    false,
                    Some(visit.request_id()),
                    visit.started(),
                )
            }),
            Outcome::BadRequest => Some(match visit.format {
                Format::Json => super::not_found::exception(
                    StatusCode::BAD_REQUEST,
                    super::not_found::ExceptionFormat::Json,
                    false,
                    Some(visit.request_id()),
                    visit.started(),
                ),
                Format::Html | Format::Any => html::public_exception(
                    StatusCode::BAD_REQUEST,
                    &self.bad_request,
                    false,
                    Some(visit.request_id()),
                    visit.started(),
                ),
            }),
            Outcome::Rails => None,
        }
    }
}

/// `set_resume`, the item's `set_*`, then the action, in one transaction.
async fn act(
    tx: &mut sqlx::PgConnection,
    params: &Map<String, Json>,
    user_id: i64,
    resume: i64,
    item: Item,
    action: Action,
) -> Result<Outcome, sqlx::Error> {
    let found = sqlx::query_scalar::<_, i64>(FIND_RESUME)
        .bind(user_id)
        .bind(resume)
        .fetch_optional(&mut *tx)
        .await?;
    if found.is_none() {
        return Ok(Outcome::NotFound);
    }
    match (item, action) {
        (Item::Skill, Action::Create) => Ok(match permitted(params, "skill", &SKILL_FIELDS) {
            Permitted::Fields(_) => Outcome::Redirect("alert", "Failed to add skill."),
            Permitted::Missing => Outcome::BadRequest,
            Permitted::Rails => Outcome::Rails,
        }),
        (Item::Experience, Action::Update(id)) => update_experience(tx, params, resume, id).await,
        (Item::Skill, Action::Update(id)) => update_skill(tx, params, resume, id).await,
        (Item::Experience, Action::Destroy(id)) => {
            let deleted = sqlx::query_scalar::<_, i64>(
                "SELECT \"id\" FROM \"work_experiences\" WHERE \"work_experiences\".\"resume_id\" = $1 \
                 AND \"work_experiences\".\"id\" = $2 LIMIT 1 FOR UPDATE",
            )
            .bind(resume)
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
            if deleted.is_none() {
                return Ok(Outcome::NotFound);
            }
            sqlx::query(DELETE_EXPERIENCE)
                .bind(id)
                .execute(&mut *tx)
                .await?;
            Ok(Outcome::Redirect(
                "notice",
                "Work experience deleted successfully!",
            ))
        }
        (Item::Skill, Action::Destroy(id)) => {
            let deleted = sqlx::query_scalar::<_, i64>(
                "SELECT \"id\" FROM \"skills\" WHERE \"skills\".\"resume_id\" = $1 \
                 AND \"skills\".\"id\" = $2 LIMIT 1 FOR UPDATE",
            )
            .bind(resume)
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
            if deleted.is_none() {
                return Ok(Outcome::NotFound);
            }
            sqlx::query(DELETE_SKILL).bind(id).execute(&mut *tx).await?;
            Ok(Outcome::Redirect("notice", "Skill deleted successfully!"))
        }
        (Item::Experience, Action::Create) => Ok(Outcome::Rails),
    }
}

type ExperienceRow = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// `ats_keywords` assigned as text: the `json` type casts it to itself (`deserialize(serialize)`),
/// so it is stored as a JSON string (`ActiveSupport::JSON.encode`), and changed unless the row
/// already holds that string. `Ok(None)` when not given; `Err` for another value (Rails).
fn ats_keywords(
    params: &Map<String, Json>,
    stored: Option<&str>,
) -> Result<Option<(bool, String)>, ()> {
    let Some(Json::Object(given)) = params.get("work_experience") else {
        return Ok(None);
    };
    match given.get("ats_keywords") {
        None => Ok(None),
        Some(Json::String(text)) if !text.contains('\0') => {
            let changed = stored.and_then(|t| serde_json::from_str::<Json>(t).ok())
                != Some(Json::String(text.clone()));
            Ok(Some((
                changed,
                crate::rails_session::as_json_encode(&Json::String(text.clone())),
            )))
        }
        Some(_) => Err(()),
    }
}

async fn update_experience(
    tx: &mut sqlx::PgConnection,
    params: &Map<String, Json>,
    resume: i64,
    id: i64,
) -> Result<Outcome, sqlx::Error> {
    let row = sqlx::query_as::<_, ExperienceRow>(FIND_EXPERIENCE)
        .bind(resume)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
    let Some((company, position, job_title, start_date, end_date, arabic, english, ats)) = row
    else {
        return Ok(Outcome::NotFound);
    };
    let assigned = match permitted(params, "work_experience", &EXPERIENCE_FIELDS) {
        Permitted::Fields(assigned) => assigned,
        Permitted::Missing => return Ok(Outcome::BadRequest),
        Permitted::Rails => return Ok(Outcome::Rails),
    };
    let Ok(ats) = ats_keywords(params, ats.as_deref()) else {
        return Ok(Outcome::Rails);
    };
    let ats_changed = ats.as_ref().is_some_and(|(changed, _)| *changed);
    let column = |name: &str, stored: Option<String>| {
        let assigned = assigned
            .iter()
            .find(|(field, _)| *field == name)
            .map(|(_, text)| text.clone());
        (name.to_string(), Column { stored, assigned })
    };
    let columns: Vec<(String, Column)> = vec![
        column("company", company),
        column("position", position),
        column("start_date", start_date),
        column("end_date", end_date),
        column("arabic_description", arabic),
        column("english_description", english),
        column("job_title", job_title),
    ];
    let named: Vec<(&str, Column)> = columns
        .iter()
        .map(|(name, c)| (name.as_str(), c.clone()))
        .collect();
    let now = Stamp::now();
    let this_month = &now.iso8601(0)[..7];
    if !experience_valid(&named, this_month) {
        return Ok(Outcome::Redirect(
            "alert",
            "Failed to update work experience.",
        ));
    }
    if ats_changed || named.iter().any(|(_, c)| c.changed()) {
        let mut query = sqlx::query(UPDATE_EXPERIENCE).bind(id);
        for field in EXPERIENCE_FIELDS {
            let (_, c) = named
                .iter()
                .find(|(name, _)| *name == field)
                .expect("every permitted field has a column");
            query = query.bind(c.changed()).bind(c.assigned.clone());
        }
        query
            .bind(ats_changed)
            .bind(ats.map(|(_, encoded)| encoded))
            .bind(now.column())
            .execute(&mut *tx)
            .await?;
    }
    Ok(Outcome::Redirect(
        "notice",
        "Work experience updated successfully!",
    ))
}

type SkillRow = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

async fn update_skill(
    tx: &mut sqlx::PgConnection,
    params: &Map<String, Json>,
    resume: i64,
    id: i64,
) -> Result<Outcome, sqlx::Error> {
    let row = sqlx::query_as::<_, SkillRow>(FIND_SKILL)
        .bind(resume)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
    let Some((name, level, category, raw_names)) = row else {
        return Ok(Outcome::NotFound);
    };
    let assigned = match permitted(params, "skill", &SKILL_FIELDS) {
        Permitted::Fields(assigned) => assigned,
        Permitted::Missing => return Ok(Outcome::BadRequest),
        Permitted::Rails => return Ok(Outcome::Rails),
    };
    let Ok(names) = skill_names(raw_names.as_deref()) else {
        return Ok(Outcome::Rails);
    };
    let column = |field: &str, stored: Option<String>| Column {
        stored,
        assigned: assigned
            .iter()
            .find(|(f, _)| *f == field)
            .map(|(_, text)| text.clone()),
    };
    let (name, level, category) = (
        column("name", name),
        column("level", level),
        column("category", category),
    );
    let (list, rewrite) = names.unwrap_or_default();
    if !skill_valid(&name, &level, &category, &list) {
        return Ok(Outcome::Redirect("alert", "Failed to update skill."));
    }
    if name.changed() || level.changed() || category.changed() || rewrite.is_some() {
        sqlx::query(UPDATE_SKILL)
            .bind(id)
            .bind(name.changed())
            .bind(name.assigned)
            .bind(level.changed())
            .bind(level.assigned)
            .bind(category.changed())
            .bind(category.assigned)
            .bind(rewrite.is_some())
            .bind(rewrite)
            .bind(Stamp::now().column())
            .execute(&mut *tx)
            .await?;
    }
    Ok(Outcome::Redirect("notice", "Skill updated successfully!"))
}

pub async fn serve(
    items: Arc<ResumeItems>,
    State(original): State<Original>,
    req: Request,
) -> Response {
    let path = req.uri().path().to_string();
    let (write, sent) = match writes::read(req, items.site.keys(), Csrf::Always).await {
        Ok(read) => read,
        Err(why) => return (StatusCode::PAYLOAD_TOO_LARGE, why).into_response(),
    };
    if let Some(write) = write
        && let Some(response) = items.answer(write, &path).await
    {
        return response;
    }
    original::fallback(
        "resume_items",
        "declined",
        State(original),
        sent.into_request(),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn routes_as_rails_does() {
        let r = |path, method| route(path, &method);
        assert_eq!(
            r("/resumes/1/work_experiences/2", Method::PATCH),
            Some((1, Item::Experience, Action::Update(2)))
        );
        assert_eq!(
            r("/resumes/1/work_experiences/2", Method::PUT),
            Some((1, Item::Experience, Action::Update(2)))
        );
        assert_eq!(
            r("/resumes/1/skills/2", Method::DELETE),
            Some((1, Item::Skill, Action::Destroy(2)))
        );
        assert_eq!(
            r("/resumes/1/skills", Method::POST),
            Some((1, Item::Skill, Action::Create))
        );
        for (path, method) in [
            ("/resumes/1/work_experiences", Method::POST),
            ("/resumes/1/skills/2", Method::POST),
            ("/resumes/1/skills/2", Method::GET),
            ("/resumes/1/skills/2.json", Method::PATCH),
            ("/resumes/1/skills/02", Method::PATCH),
            ("/resumes/x/skills/2", Method::PATCH),
            ("/resumes/1/educations/2", Method::PATCH),
            ("/resumes/1/skills/2/x", Method::PATCH),
        ] {
            assert_eq!(r(path, method.clone()), None, "{method} {path}");
        }
    }

    #[test]
    fn permits_as_strong_parameters_do() {
        let params = |v: Json| v.as_object().expect("a map").clone();
        assert_eq!(
            permitted(
                &params(
                    serde_json::json!({"skill": {"name": "Go", "other": "x", "skill_names": ["a"]}})
                ),
                "skill",
                &SKILL_FIELDS
            ),
            Permitted::Fields(vec![("name", "Go".to_string())])
        );
        assert_eq!(
            permitted(
                &params(serde_json::json!({"skill": {"other": "x"}})),
                "skill",
                &SKILL_FIELDS
            ),
            Permitted::Fields(vec![])
        );
        for missing in [
            serde_json::json!({}),
            serde_json::json!({"skill": ""}),
            serde_json::json!({"skill": " "}),
            serde_json::json!({"skill": []}),
            serde_json::json!({"skill": {}}),
        ] {
            assert_eq!(
                permitted(&params(missing.clone()), "skill", &SKILL_FIELDS),
                Permitted::Missing,
                "{missing}"
            );
        }
        for refused in [
            serde_json::json!({"skill": "Go"}),
            serde_json::json!({"skill": {"name": ["Go"]}}),
            serde_json::json!({"skill": {"name": {"a": "b"}}}),
            serde_json::json!({"skill": {"name": null}}),
            serde_json::json!({"skill": {"name": "a\u{0}b"}}),
        ] {
            assert_eq!(
                permitted(&params(refused.clone()), "skill", &SKILL_FIELDS),
                Permitted::Rails,
                "{refused}"
            );
        }
        let given = params(serde_json::json!({"work_experience": {"ats_keywords": "[\"x\"] <a>"}}));
        assert_eq!(
            ats_keywords(&given, None),
            Ok(Some((true, r#""[\"x\"] \u003ca\u003e""#.to_string())))
        );
        assert_eq!(
            ats_keywords(&given, Some(r#""[\"x\"] <a>""#)),
            Ok(Some((false, r#""[\"x\"] \u003ca\u003e""#.to_string())))
        );
        assert_eq!(
            ats_keywords(
                &params(serde_json::json!({"work_experience": {"ats_keywords": ["x"]}})),
                None
            ),
            Err(())
        );
    }

    fn experience(fields: &[(&'static str, &str)]) -> Vec<(&'static str, Column)> {
        let mut columns: Vec<(&'static str, Column)> = [
            ("company", "Acme & Sons"),
            ("job_title", "Lead"),
            ("start_date", "2022-03"),
        ]
        .into_iter()
        .map(|(name, stored)| {
            (
                name,
                Column {
                    stored: Some(stored.into()),
                    assigned: None,
                },
            )
        })
        .collect();
        for (name, text) in fields {
            match columns.iter_mut().find(|(n, _)| n == name) {
                Some((_, column)) => column.assigned = Some((*text).into()),
                None => columns.push((
                    name,
                    Column {
                        stored: None,
                        assigned: Some((*text).into()),
                    },
                )),
            }
        }
        columns
    }

    #[test]
    fn validates_experiences_as_the_model_does() {
        let month = "2026-12";
        let valid = |fields: &[(&'static str, &str)]| experience_valid(&experience(fields), month);
        assert!(valid(&[]));
        assert!(valid(&[("company", "سا"), ("position", "")]));
        assert!(!valid(&[("company", "A")]));
        assert!(!valid(&[("company", "  ")]));
        assert!(!valid(&[("company", &"x".repeat(101))]));
        assert!(!valid(&[("position", "ab")]));
        assert!(valid(&[("position", "   ")]));
        assert!(!valid(&[("arabic_description", "قصير")]));
        assert!(valid(&[("arabic_description", &"و".repeat(20))]));
        assert!(!valid(&[("english_description", &"e".repeat(2001))]));
        assert!(!valid(&[("start_date", " ")]));
        // Dates: compared as text when both hold a `\d{4}-\d{2}` anywhere.
        assert!(!valid(&[("end_date", "2022-03")]));
        assert!(!valid(&[("end_date", "2021-12")]));
        assert!(valid(&[("end_date", "2022-04")]));
        assert!(valid(&[("end_date", "Present")]));
        assert!(!valid(&[("start_date", "from 2027-01"), ("end_date", "x")]));
        assert!(!valid(&[("start_date", "2027-01")]));
        assert!(valid(&[("start_date", "2026-12")]));
        assert!(valid(&[("start_date", "2027")]));
        assert!(valid(&[("start_date", "٢٠٢٧-٠١")]), "\\d is ASCII");
        assert!(!has_year_month("2026-1"));
        assert!(has_year_month("x2026-12y"));
    }

    #[test]
    fn reads_skill_names_as_the_json_coder_does() {
        assert_eq!(skill_names(None), Ok(None));
        assert_eq!(skill_names(Some("  ")), Ok(None));
        assert_eq!(
            skill_names(Some("[\"Ruby\",\"<SQL> & \\\"x\\\"\"]")),
            Ok(Some((vec![json!("Ruby"), json!("<SQL> & \"x\"")], None)))
        );
        // Spacing or escapes the coder would not write: rewritten in place.
        assert_eq!(
            skill_names(Some("[\"Ruby\", \"Rust\"]")),
            Ok(Some((
                vec![json!("Ruby"), json!("Rust")],
                Some("[\"Ruby\",\"Rust\"]".into())
            )))
        );
        assert_eq!(
            skill_names(Some("[\"\\u00e9\\/\"]")),
            Ok(Some((vec![json!("é/")], Some("[\"é/\"]".into()))))
        );
        assert_eq!(skill_names(Some("[]")), Ok(Some((vec![], None))));
        // A stored list of numbers and text (the recording's `[1, "One"]`): rewritten compact.
        assert_eq!(
            skill_names(Some("[1, \"One\", null, true]")),
            Ok(Some((
                vec![json!(1), json!("One"), json!(null), json!(true)],
                Some("[1,\"One\",null,true]".into())
            )))
        );
        for refused in ["\"Ruby\"", "[1.5]", "[[1]]", "{}", "[\"a\"", "nil"] {
            assert_eq!(skill_names(Some(refused)), Err(()), "{refused}");
        }
        let column = |stored: Option<&str>, assigned: Option<&str>| Column {
            stored: stored.map(Into::into),
            assigned: assigned.map(Into::into),
        };
        let names = vec![json!("Ruby")];
        let ok = column(None, Some("Tools"));
        assert!(skill_valid(
            &column(None, None),
            &column(None, None),
            &ok,
            &names
        ));
        assert!(!skill_valid(
            &column(None, None),
            &column(None, None),
            &ok,
            &[]
        ));
        assert!(!skill_valid(
            &column(None, None),
            &column(None, None),
            &column(Some("x"), Some(" ")),
            &names
        ));
        assert!(!skill_valid(
            &column(None, Some("G")),
            &column(None, None),
            &ok,
            &names
        ));
        assert!(skill_valid(
            &column(None, Some(" ")),
            &column(None, None),
            &ok,
            &names
        ));
        assert!(!skill_valid(
            &column(None, None),
            &column(None, Some("guru")),
            &ok,
            &names
        ));
        assert!(skill_valid(
            &column(None, None),
            &column(None, Some("expert")),
            &ok,
            &names
        ));
        assert!(!column(Some("a"), Some("a")).changed());
        assert!(column(None, Some("")).changed());
        assert!(!column(Some("a"), None).changed());
    }
}
