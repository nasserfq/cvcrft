//! The signed-in user, as Warden and Devise find it in the session: `warden.user.user.key` holds
//! `[[id], salt]` (Devise's `serialize_into_session`), and the user is signed in while
//! `users.encrypted_password[0, 29]` (`authenticatable_salt`) still equals the salt, so changing
//! the password signs out every other session (`serialize_from_session`).

use std::convert::Infallible;
use std::future::Future;
use std::time::Duration;

use serde_json::{Map, Value};
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

/// Warden's session key for the `user` scope.
pub const USER_KEY: &str = "warden.user.user.key";

/// What the session says about the user: unchecked until `current_user_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WardenUser {
    pub id: i64,
    pub salt: String,
}

impl WardenUser {
    /// `[[id], salt]` from the session, `None` when absent or of another shape. Rails only ever
    /// writes an integer id and a string salt.
    pub fn from_session(session: &Map<String, Value>) -> Option<Self> {
        let [key, salt] = session.get(USER_KEY)?.as_array()?.as_slice() else {
            return None;
        };
        let [id] = key.as_array()?.as_slice() else {
            return None;
        };
        Some(Self {
            id: id.as_i64()?,
            salt: salt.as_str()?.into(),
        })
    }

    /// The value Rails stores for a user signed in with this encrypted password.
    pub fn to_value(id: i64, encrypted_password: &str) -> Value {
        serde_json::json!([[id], authenticatable_salt(encrypted_password)])
    }
}

/// Devise's `authenticatable_salt`: the first 29 characters of the BCrypt hash (its version, cost
/// and salt). An empty `encrypted_password` (the column's default) gives an empty salt.
pub fn authenticatable_salt(encrypted_password: &str) -> &str {
    encrypted_password
        .char_indices()
        .nth(29)
        .map_or(encrypted_password, |(i, _)| &encrypted_password[..i])
}

/// Where `current_user_id` finds a user's `encrypted_password`: Postgres in production
/// (`PgUsers`), a closure in tests.
pub trait UserLookup {
    type Error;
    fn encrypted_password(
        &self,
        id: i64,
    ) -> impl Future<Output = Result<Option<String>, Self::Error>> + Send;
}

impl<F> UserLookup for F
where
    F: Fn(i64) -> Option<String> + Sync,
{
    type Error = Infallible;
    fn encrypted_password(
        &self,
        id: i64,
    ) -> impl Future<Output = Result<Option<String>, Infallible>> + Send {
        std::future::ready(Ok(self(id)))
    }
}

/// Warden's `user(:user)` from the session: the id when that user exists and its salt still
/// matches. `None` means signed out; Warden then also deletes the key from the session.
pub async fn current_user_id<L: UserLookup>(
    session: &Map<String, Value>,
    users: &L,
) -> Result<Option<i64>, L::Error> {
    let Some(user) = WardenUser::from_session(session) else {
        return Ok(None);
    };
    let found = users.encrypted_password(user.id).await?;
    Ok(found
        .filter(|password| authenticatable_salt(password) == user.salt)
        .map(|_| user.id))
}

/// The signed-in user, as far as a page needs it: Warden found the session's user and its salt
/// still matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionUser {
    pub id: i64,
    /// `users.locale`, which `switch_locale` falls back on and keeps up to date.
    pub locale: String,
    /// `users.email`, which the signed-in header prints and the feature flags' tester lists name.
    pub email: String,
}

/// The app's database, read-only: every connection opens with
/// `default_transaction_read_only = on`. Named for the `users` lookup it first served; the
/// units that read other tables share its pool (`pool`).
#[derive(Clone)]
pub struct PgUsers {
    pool: PgPool,
}

impl PgUsers {
    /// The production database as config/database.yml names it, from the same variables
    /// (`DATABASE_HOST`, `DATABASE_PORT`, `DATABASE_USER`, `CVCRAFT_DATABASE_PASSWORD`,
    /// `DATABASE_NAME`) and defaults. Connects on first use.
    pub fn from_env() -> Self {
        Self::with_options(connect_options(|name| std::env::var(name).ok()))
    }

    pub fn with_options(options: PgConnectOptions) -> Self {
        let pool = PgPoolOptions::new()
            .max_connections(4)
            .acquire_timeout(Duration::from_secs(5))
            .connect_lazy_with(
                options
                    .application_name("seera-front-door")
                    .options([("default_transaction_read_only", "on")]),
            );
        Self { pool }
    }

    /// A writable pool on the same database, for the units that write rows as Rails would
    /// (`units::writes`). Its own connections, at most 4, connected on first use.
    pub fn writer_from_env() -> PgPool {
        Self::writer_with_options(connect_options(|name| std::env::var(name).ok()))
    }

    pub fn writer_with_options(options: PgConnectOptions) -> PgPool {
        PgPoolOptions::new()
            .max_connections(4)
            .acquire_timeout(Duration::from_secs(5))
            .connect_lazy_with(options.application_name("seera-front-door-writes"))
    }

    /// The pool, for units that read other tables through the same read-only connections.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Warden's `user(:user)` for the session's user, as `current_user_id` checks it, with what
    /// the page reads of the user: `None` when Rails would find nobody signed in.
    pub async fn session_user(
        &self,
        user: &WardenUser,
    ) -> Result<Option<SessionUser>, sqlx::Error> {
        let row: Option<(String, String, String)> =
            sqlx::query_as("SELECT encrypted_password, locale, email FROM users WHERE id = $1")
                .bind(user.id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row
            .filter(|(password, _, _)| authenticatable_salt(password) == user.salt)
            .map(|(_, locale, email)| SessionUser {
                id: user.id,
                locale,
                email,
            }))
    }

    /// `User.count`: every row of `users` (the model has no default scope).
    pub async fn count(&self) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM \"users\"")
            .fetch_one(&self.pool)
            .await
    }
}

/// config/database.yml's production block, as `PgUsers::from_env` connects, for the units that
/// write (`units::billing`), which open their own pool without `default_transaction_read_only`.
pub fn connect_options_from_env() -> PgConnectOptions {
    connect_options(|name| std::env::var(name).ok())
}

/// config/database.yml's production block.
pub(crate) fn connect_options(env: impl Fn(&str) -> Option<String>) -> PgConnectOptions {
    let port = env("DATABASE_PORT")
        .and_then(|p| p.parse().ok())
        .unwrap_or(5432);
    let options = PgConnectOptions::new_without_pgpass()
        .host(&env("DATABASE_HOST").unwrap_or_else(|| "localhost".into()))
        .port(port)
        .username(&env("DATABASE_USER").unwrap_or_else(|| "cvcraft".into()))
        .database(&env("DATABASE_NAME").unwrap_or_else(|| "cvcraft_production".into()));
    match env("CVCRAFT_DATABASE_PASSWORD") {
        Some(password) => options.password(&password),
        None => options,
    }
}

impl UserLookup for PgUsers {
    type Error = sqlx::Error;
    fn encrypted_password(
        &self,
        id: i64,
    ) -> impl Future<Output = Result<Option<String>, sqlx::Error>> + Send {
        let pool = self.pool.clone();
        async move {
            sqlx::query_scalar::<_, String>("SELECT encrypted_password FROM users WHERE id = $1")
                .bind(id)
                .fetch_optional(&pool)
                .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn salts() {
        let hash = "$2a$04$ouq69kCgj.vX6TJBAu/gaeOIi8RtV7NHyxDKNytNKuCdnnNoeiQkG";
        assert_eq!(authenticatable_salt(hash), "$2a$04$ouq69kCgj.vX6TJBAu/gae");
        assert_eq!(authenticatable_salt(""), "");
    }

    #[tokio::test]
    async fn the_salt_must_still_match() {
        let hash = "$2a$04$ouq69kCgj.vX6TJBAu/gaeOIi8RtV7NHyxDKNytNKuCdnnNoeiQkG";
        let mut session = Map::new();
        session.insert(USER_KEY.into(), WardenUser::to_value(5, hash));
        let users = |id: i64| (id == 5).then(|| hash.to_string());
        assert_eq!(current_user_id(&session, &users).await, Ok(Some(5)));
        let changed = |_| Some("$2a$04$another-salt-entirely-xxxxxxxxxxxxxxxxxxxxx".to_string());
        assert_eq!(current_user_id(&session, &changed).await, Ok(None));
        let gone = |_| None;
        assert_eq!(current_user_id(&session, &gone).await, Ok(None));
        session.insert(USER_KEY.into(), serde_json::json!([5, "x"]));
        assert_eq!(current_user_id(&session, &users).await, Ok(None));
        assert_eq!(current_user_id(&Map::new(), &users).await, Ok(None));
    }

    #[test]
    fn database_yml_production() {
        let o = connect_options(|_| None);
        assert_eq!(
            (
                o.get_host(),
                o.get_port(),
                o.get_username(),
                o.get_database()
            ),
            ("localhost", 5432, "cvcraft", Some("cvcraft_production"))
        );
        let env = |name: &str| {
            Some(String::from(match name {
                "DATABASE_HOST" => "cvcraft-db",
                "DATABASE_PORT" => "6543",
                "DATABASE_USER" => "u",
                "DATABASE_NAME" => "d",
                _ => "secret",
            }))
        };
        let o = connect_options(env);
        assert_eq!(
            (
                o.get_host(),
                o.get_port(),
                o.get_username(),
                o.get_database()
            ),
            ("cvcraft-db", 6543, "u", Some("d"))
        );
    }

    /// Against a real database, when `RAILS_SESSION_TEST_DATABASE_URL` names one with the users
    /// table (`rust/fixtures/cross-check` sets it): finds a user, finds none, cannot write.
    #[tokio::test]
    async fn postgres() {
        let Ok(url) = std::env::var("RAILS_SESSION_TEST_DATABASE_URL") else {
            eprintln!("RAILS_SESSION_TEST_DATABASE_URL not set: skipped");
            return;
        };
        let options: PgConnectOptions = url.parse().expect("a Postgres URL");
        let writer = PgPool::connect_with(options.clone())
            .await
            .expect("connects");
        let id: i64 = 2_000_000_002;
        let hash = "$2a$04$ouq69kCgj.vX6TJBAu/gaeOIi8RtV7NHyxDKNytNKuCdnnNoeiQkG";
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&writer)
            .await
            .expect("delete");
        sqlx::query(
            "INSERT INTO users (id, email, encrypted_password, created_at, updated_at) \
             VALUES ($1, 'rust-postgres-test@example.test', $2, now(), now())",
        )
        .bind(id)
        .bind(hash)
        .execute(&writer)
        .await
        .expect("insert");

        let users = PgUsers::with_options(options);
        let found = users.encrypted_password(id).await;
        let missing = users.encrypted_password(id + 1).await;
        let salt = authenticatable_salt(hash).to_string();
        let session_user = users
            .session_user(&WardenUser {
                id,
                salt: salt.clone(),
            })
            .await;
        let stale = users
            .session_user(&WardenUser {
                id,
                salt: "$2a$04$another".into(),
            })
            .await;
        let write = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&users.pool)
            .await;
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&writer)
            .await
            .expect("clean up");

        assert_eq!(found.expect("query"), Some(hash.to_string()));
        assert_eq!(missing.expect("query"), None);
        assert_eq!(
            session_user.expect("query"),
            Some(SessionUser {
                id,
                locale: "ar".into(),
                email: "rust-postgres-test@example.test".into(),
            })
        );
        assert_eq!(stale.expect("query"), None);
        assert!(write.is_err(), "the lookup's connections are read-only");
    }
}
