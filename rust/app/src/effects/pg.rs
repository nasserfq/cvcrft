//! The databases Rust writes to, connected as Rails connects in production (config/database.yml):
//! `primary` (`DATABASE_NAME`), `cache` (`CACHE_DATABASE_NAME`, default
//! `cvcraft_production_cache`, Solid Cache's) and `cable` (`CABLE_DATABASE_NAME`, default
//! `cvcraft_production_cable`, Solid Cable's), from the
//! same `DATABASE_HOST`, `DATABASE_PORT`, `DATABASE_USER` and `CVCRAFT_DATABASE_PASSWORD`. Unlike
//! `rails_session::PgUsers`, these connections may write. Both connect on first use.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

use crate::headers::civil_from_days;

/// config/database.yml's `cache` database in production, unless `CACHE_DATABASE_NAME` names
/// another (a recording checkout's own, so another checkout's `Rails.cache.clear` misses it).
pub const CACHE_DATABASE: &str = "cvcraft_production_cache";
/// config/database.yml's `cable` database in production, unless `CABLE_DATABASE_NAME` names another.
pub const CABLE_DATABASE: &str = "cvcraft_production_cable";

#[derive(Clone)]
pub struct Databases {
    primary: PgPool,
    cache: PgPool,
    cable: PgPool,
}

impl Databases {
    pub fn from_env() -> Self {
        Self::with_env(|name| std::env::var(name).ok())
    }

    pub fn with_env(env: impl Fn(&str) -> Option<String>) -> Self {
        let primary = crate::rails_session::connect_options(&env);
        let cache = crate::rails_session::connect_options(&env).database(&cache_database(&env));
        let cable = crate::rails_session::connect_options(&env)
            .database(&env("CABLE_DATABASE_NAME").unwrap_or_else(|| CABLE_DATABASE.into()));
        Self {
            primary: pool(primary),
            cache: pool(cache),
            cable: pool(cable),
        }
    }

    /// The app's database (`ApplicationRecord`).
    pub fn primary(&self) -> &PgPool {
        &self.primary
    }

    /// Solid Cache's database (`SolidCache::Record`).
    pub fn cache(&self) -> &PgPool {
        &self.cache
    }

    /// Solid Cable's database (`SolidCable::Record`, config/cable.yml's `connects_to`).
    pub fn cable(&self) -> &PgPool {
        &self.cable
    }
}

/// `ENV.fetch("CACHE_DATABASE_NAME", "cvcraft_production_cache")`.
fn cache_database(env: impl Fn(&str) -> Option<String>) -> String {
    env("CACHE_DATABASE_NAME").unwrap_or_else(|| CACHE_DATABASE.into())
}

fn pool(options: PgConnectOptions) -> PgPool {
    PgPoolOptions::new()
        .max_connections(4)
        .acquire_timeout(Duration::from_secs(5))
        .connect_lazy_with(options.application_name("seera-front-door"))
}

/// A time as Active Record binds a `datetime` (`timestamp(6) without time zone`, UTC):
/// `YYYY-MM-DD HH:MM:SS.ffffff`, microseconds truncated. Bind it as text and cast it
/// (`$1::timestamp`).
pub fn timestamp(time: SystemTime) -> String {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = i64::try_from(since.as_secs()).unwrap_or(i64::MAX);
    let (year, month, day) = civil_from_days(secs.div_euclid(86_400));
    let of_day = secs.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}.{:06}",
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60,
        since.subsec_micros()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_as_active_record_binds_them() {
        let time = UNIX_EPOCH + Duration::new(1_797_112_341, 251_978_834);
        assert_eq!(timestamp(time), "2026-12-12 21:52:21.251978");
        assert_eq!(timestamp(UNIX_EPOCH), "1970-01-01 00:00:00.000000");
    }

    #[test]
    fn cache_connects_to_solid_caches_database() {
        let vars = [("DATABASE_NAME", "cvcraft_rust_record_x")];
        let env = |name: &str| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, v)| v.to_string())
        };
        let primary = crate::rails_session::connect_options(env);
        assert_eq!(primary.get_database(), Some("cvcraft_rust_record_x"));
        assert_eq!(cache_database(env), CACHE_DATABASE);
        let own = |name: &str| (name == "CACHE_DATABASE_NAME").then(|| "own_cache".to_string());
        assert_eq!(cache_database(own), "own_cache");
    }
}
