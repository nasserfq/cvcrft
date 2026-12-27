//! `seera migrate`: what `bin/rails db:prepare` does to the four production databases
//! (config/database.yml: primary, cache, queue, cable), without Ruby. bin/docker-entrypoint runs it
//! in place of `rails db:prepare` when `SEERA_MIGRATE=rust`.
//!
//! For each database:
//! - missing: created (`CREATE DATABASE ... ENCODING = 'unicode'`, from the `postgres` database),
//!   as Rails creates it;
//! - no `schema_migrations` table: loaded from its baseline, db/rust_migrate/baseline/<name>.sql
//!   (the schema's source of truth: pg_dump of what `db:prepare` loaded from db/schema.rb and
//!   db/{cache,queue,cable}_schema.rb when the port began), with the schema_migrations versions and
//!   ar_internal_metadata rows (`environment`, `schema_sha1`) Rails writes, in one transaction;
//! - then, primary only, the files in db/rust_migrate/ not yet in schema_migrations, in version
//!   order, each in its own transaction with its version, unless it carries
//!   `-- seera:concurrently` (statements one at a time, outside a transaction, the version last).
//!   Each must pass the lint (sql.rs, strong_migrations' checks) first.
//!
//! A database Rails prepared is left as it is when nothing is pending: today's production databases
//! hold every baseline version, so `seera migrate` writes nothing there. A database missing a
//! version of the baseline or of db/migrate (a Rails migration not run yet) is an error: Rust
//! does not run Ruby migrations, `bin/rails db:prepare` does. Each database is worked on under the
//! advisory lock Rails' migrator takes, so Rails and Rust never migrate one at the same time.

pub mod sql;
#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, Connection, PgConnection};

/// `ActiveRecord::Migrator::MIGRATOR_SALT`: the advisory lock is this times the CRC32 of the
/// database's name (`generate_migrator_advisory_lock_id`).
const MIGRATOR_SALT: i64 = 2_053_462_845;

/// One database `seera migrate` prepares.
#[derive(Clone, Debug)]
pub struct Target {
    /// config/database.yml's name for it (`primary`, `cache`, `queue`, `cable`): its baseline is
    /// db/rust_migrate/baseline/<role>.sql.
    pub role: &'static str,
    /// The database's name on the server.
    pub database: String,
    /// The plain-SQL migrations folder (db/rust_migrate) for primary; none for the others.
    pub migrations: Option<PathBuf>,
    /// Rails' migrations (db/migrate), each of which must have run, when the folder exists.
    pub rails_migrations: Option<PathBuf>,
}

/// What `seera migrate` works on: the server, the databases, and the repository the baselines are
/// read from.
#[derive(Clone, Debug)]
pub struct Settings {
    pub server: PgConnectOptions,
    pub root: PathBuf,
    pub targets: Vec<Target>,
    /// What ar_internal_metadata's `environment` row holds: `Rails.env`.
    pub environment: String,
}

impl Settings {
    /// As config/database.yml's production block names them: `DATABASE_NAME`
    /// (`cvcraft_production`), `CACHE_DATABASE_NAME`, `cvcraft_production_queue` and
    /// `CABLE_DATABASE_NAME`, on `DATABASE_HOST`/`PORT`/`USER` with `CVCRAFT_DATABASE_PASSWORD`.
    pub fn from_env(root: &Path, env: impl Fn(&str) -> Option<String>) -> Self {
        let server = crate::rails_session::connect_options(&env);
        let named = |var: &str, default: &str| env(var).unwrap_or_else(|| default.into());
        let target = |role, database| Target {
            role,
            database,
            migrations: None,
            rails_migrations: None,
        };
        let primary = Target {
            migrations: Some(root.join("db/rust_migrate")),
            rails_migrations: Some(root.join("db/migrate")),
            ..target("primary", named("DATABASE_NAME", "cvcraft_production"))
        };
        Self {
            server,
            root: root.to_path_buf(),
            targets: vec![
                primary,
                target(
                    "cache",
                    named("CACHE_DATABASE_NAME", crate::effects::pg::CACHE_DATABASE),
                ),
                // config/database.yml names the queue database outright.
                target("queue", "cvcraft_production_queue".into()),
                target(
                    "cable",
                    named("CABLE_DATABASE_NAME", crate::effects::pg::CABLE_DATABASE),
                ),
            ],
            environment: env("RAILS_ENV")
                .or_else(|| env("RACK_ENV"))
                .unwrap_or_else(|| "production".into()),
        }
    }
}

/// `seera migrate` (apply) or `seera migrate lint` (check every file in db/rust_migrate, no
/// database).
pub async fn run(args: &[String]) -> ExitCode {
    let root = Path::new(crate::original::ROOT);
    let result = match args.first().map(String::as_str) {
        None => {
            let settings = Settings::from_env(root, |name| std::env::var(name).ok());
            migrate(&settings).await.map(|_| {
                let names: Vec<&str> = settings
                    .targets
                    .iter()
                    .map(|t| t.database.as_str())
                    .collect();
                println!("seera migrate: up to date: {}", names.join(", "));
            })
        }
        Some("lint") => lint_folder(
            &root.join("db/rust_migrate"),
            &root.join("db/rust_migrate/baseline/primary.sql"),
        )
        .map(|count| println!("seera migrate lint: {count} files pass")),
        Some(other) => Err(format!("unknown argument {other:?}: seera migrate [lint]")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("seera migrate: {why}");
            ExitCode::FAILURE
        }
    }
}

/// Every database in `settings`, in order; what was done, one line each.
pub async fn migrate(settings: &Settings) -> Result<Vec<String>, String> {
    let mut log = Vec::new();
    for target in &settings.targets {
        for line in migrate_one(settings, target).await? {
            println!("{line}");
            log.push(line);
        }
    }
    Ok(log)
}

/// A db/rust_migrate/baseline file: its SQL and its header (`schema_sha1`, `versions`).
#[derive(Clone, Debug)]
pub struct Baseline {
    pub sql: String,
    pub schema_sha1: String,
    pub versions: Vec<String>,
}

impl Baseline {
    pub fn read(path: &Path) -> Result<Self, String> {
        let sql = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let header = |key: &str| {
            sql.lines()
                .take_while(|line| line.starts_with("--"))
                .find_map(|line| line.strip_prefix(&format!("-- {key}: ")))
                .map(str::to_string)
                .ok_or_else(|| format!("{}: no `-- {key}:` line", path.display()))
        };
        let schema_sha1 = header("schema_sha1")?;
        let versions: Vec<String> = header("versions")?
            .split_whitespace()
            .map(str::to_string)
            .collect();
        if versions.is_empty()
            || !versions
                .iter()
                .all(|v| v.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err(format!("{}: versions must be numbers", path.display()));
        }
        Ok(Self {
            sql,
            schema_sha1,
            versions,
        })
    }

    fn latest(&self) -> u64 {
        self.versions
            .iter()
            .filter_map(|v| v.parse().ok())
            .max()
            .unwrap_or(0)
    }
}

/// A db/rust_migrate file: `<14-digit version>_<name>.sql`.
#[derive(Clone, Debug)]
pub struct Migration {
    pub version: String,
    pub name: String,
    pub path: PathBuf,
    pub sql: String,
}

impl Migration {
    fn label(&self) -> String {
        format!("{}_{}", self.version, self.name)
    }
}

/// The folder's migrations, in version order. Every `*.sql` file directly in it must be named
/// `YYYYMMDDHHMMSS_snake_case.sql`, with a version of its own, after the baseline's latest.
pub fn migrations(dir: &Path, baseline: &Baseline) -> Result<Vec<Migration>, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    };
    let mut out = Vec::new();
    for entry in entries {
        let path = entry.map_err(|e| e.to_string())?.path();
        let Some(file) = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string)
        else {
            continue;
        };
        if !path.is_file() || !file.ends_with(".sql") {
            continue;
        }
        let stem = &file[..file.len() - 4];
        let named = stem.split_once('_').filter(|(version, name)| {
            version.len() == 14
                && version.bytes().all(|b| b.is_ascii_digit())
                && !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        });
        let Some((version, name)) = named else {
            return Err(format!(
                "{}: name it YYYYMMDDHHMMSS_snake_case.sql",
                path.display()
            ));
        };
        if version.parse::<u64>().unwrap_or(0) <= baseline.latest() {
            return Err(format!(
                "{}: its version must come after the baseline's latest, {}",
                path.display(),
                baseline.latest()
            ));
        }
        let sql = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        out.push(Migration {
            version: version.to_string(),
            name: name.to_string(),
            path,
            sql,
        });
    }
    out.sort_by(|a, b| a.version.cmp(&b.version));
    if let Some(pair) = out.windows(2).find(|w| w[0].version == w[1].version) {
        return Err(format!(
            "{} and {} share a version",
            pair[0].path.display(),
            pair[1].path.display()
        ));
    }
    Ok(out)
}

/// The lint for one migration: `Err` lists what it flags.
pub fn lint_migration(migration: &Migration) -> Result<(), String> {
    let findings =
        sql::lint(&migration.sql).map_err(|e| format!("{}: {e}", migration.path.display()))?;
    if sql::statements(&migration.sql)
        .map_err(|e| format!("{}: {e}", migration.path.display()))?
        .is_empty()
    {
        return Err(format!("{}: no statements", migration.path.display()));
    }
    if findings.is_empty() {
        return Ok(());
    }
    Err(findings
        .iter()
        .map(|f| {
            format!(
                "{}:{}: {}: {}. When it is safe, put `-- safety_assured: <why>` before it.",
                migration.path.display(),
                f.line,
                f.check,
                f.message
            )
        })
        .collect::<Vec<_>>()
        .join("\n"))
}

/// `seera migrate lint`: every file in the folder; how many there are.
pub fn lint_folder(dir: &Path, baseline: &Path) -> Result<usize, String> {
    let all = migrations(dir, &Baseline::read(baseline)?)?;
    let failures: Vec<String> = all.iter().filter_map(|m| lint_migration(m).err()).collect();
    if failures.is_empty() {
        Ok(all.len())
    } else {
        Err(failures.join("\n"))
    }
}

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn db_error(database: &str, e: impl std::fmt::Display) -> String {
    format!("{database}: {e}")
}

/// `INSERT` time as Active Record writes `created_at`: UTC, `timestamp(6)`.
const NOW: &str = "(now() AT TIME ZONE 'UTC')";

async fn migrate_one(settings: &Settings, target: &Target) -> Result<Vec<String>, String> {
    let database = target.database.as_str();
    let mut log = Vec::new();
    let baseline = Baseline::read(
        &settings
            .root
            .join(format!("db/rust_migrate/baseline/{}.sql", target.role)),
    )?;
    let pending_files = match &target.migrations {
        Some(dir) => migrations(dir, &baseline)?,
        None => Vec::new(),
    };

    // ActiveRecord::Tasks::DatabaseTasks#create, from the `postgres` database.
    let mut server = PgConnection::connect_with(&settings.server.clone().database("postgres"))
        .await
        .map_err(|e| db_error("postgres", e))?;
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)")
            .bind(database)
            .fetch_one(&mut server)
            .await
            .map_err(|e| db_error("postgres", e))?;
    if !exists {
        let create = format!(
            "CREATE DATABASE {} ENCODING = 'unicode'",
            quote_ident(database)
        );
        match sqlx::raw_sql(AssertSqlSafe(create))
            .execute(&mut server)
            .await
        {
            Ok(_) => log.push(format!("Created database '{database}'")),
            // Another process created it first.
            Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("42P04") => {}
            Err(e) => return Err(db_error(database, e)),
        }
    }
    let _ = server.close().await;

    let mut conn = PgConnection::connect_with(&settings.server.clone().database(database))
        .await
        .map_err(|e| db_error(database, e))?;
    let lock_id = MIGRATOR_SALT * i64::from(crc32fast::hash(database.as_bytes()));
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(lock_id)
        .execute(&mut conn)
        .await
        .map_err(|e| db_error(database, e))?;
    let result = migrate_locked(
        settings,
        target,
        &baseline,
        &pending_files,
        &mut conn,
        &mut log,
    )
    .await;
    let _ = sqlx::query("SELECT pg_advisory_unlock($1)")
        .bind(lock_id)
        .execute(&mut conn)
        .await;
    let _ = conn.close().await;
    result.map(|()| log)
}

async fn migrate_locked(
    settings: &Settings,
    target: &Target,
    baseline: &Baseline,
    files: &[Migration],
    conn: &mut PgConnection,
    log: &mut Vec<String>,
) -> Result<(), String> {
    let database = target.database.as_str();
    let fail = |e: sqlx::Error| db_error(database, e);
    let initialized: bool =
        sqlx::query_scalar("SELECT to_regclass('schema_migrations') IS NOT NULL")
            .fetch_one(&mut *conn)
            .await
            .map_err(fail)?;
    if !initialized {
        // DatabaseTasks#load_schema: the schema, its versions and ar_internal_metadata at once.
        let started = Instant::now();
        let mut tx = conn.begin().await.map_err(fail)?;
        sqlx::raw_sql(AssertSqlSafe(baseline.sql.clone()))
            .execute(&mut *tx)
            .await
            .map_err(|e| format!("{database}: loading the {} baseline: {e}", target.role))?;
        sqlx::query("INSERT INTO schema_migrations (version) SELECT unnest($1::text[])")
            .bind(&baseline.versions)
            .execute(&mut *tx)
            .await
            .map_err(fail)?;
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO ar_internal_metadata (key, value, created_at, updated_at) \
             VALUES ('environment', $1, {NOW}, {NOW}), ('schema_sha1', $2, {NOW}, {NOW})"
        )))
        .bind(&settings.environment)
        .bind(&baseline.schema_sha1)
        .execute(&mut *tx)
        .await
        .map_err(fail)?;
        tx.commit().await.map_err(fail)?;
        log.push(format!(
            "{database}: loaded the {} baseline ({:.2}s)",
            target.role,
            started.elapsed().as_secs_f64()
        ));
    }

    let ran: BTreeSet<String> = sqlx::query_scalar("SELECT version FROM schema_migrations")
        .fetch_all(&mut *conn)
        .await
        .map_err(fail)?
        .into_iter()
        .collect();
    let mut missing: Vec<String> = baseline
        .versions
        .iter()
        .filter(|v| !ran.contains(*v))
        .cloned()
        .collect();
    if let Some(dir) = &target.rails_migrations {
        for version in rails_versions(dir)? {
            if !ran.contains(&version) && !missing.contains(&version) {
                missing.push(version);
            }
        }
    }
    if !missing.is_empty() {
        missing.sort();
        return Err(format!(
            "{database}: Rails migrations have not run: {}. Run `bin/rails db:prepare` \
             (SEERA_MIGRATE unset) first",
            missing.join(" ")
        ));
    }

    let pending: Vec<&Migration> = files.iter().filter(|m| !ran.contains(&m.version)).collect();
    // Every pending file passes the lint before any runs.
    let failures: Vec<String> = pending
        .iter()
        .filter_map(|m| lint_migration(m).err())
        .collect();
    if !failures.is_empty() {
        return Err(failures.join("\n"));
    }
    for migration in &pending {
        let started = Instant::now();
        let record = |version: String| {
            sqlx::query("INSERT INTO schema_migrations (version) VALUES ($1)").bind(version)
        };
        let failed = |e: sqlx::Error| format!("{}: {}: {e}", database, migration.label());
        if sql::concurrent(&migration.sql) {
            // disable_ddl_transaction!: each statement on its own, the version once all ran.
            let statements = sql::statements(&migration.sql)?;
            for statement in statements {
                sqlx::raw_sql(AssertSqlSafe(statement.text))
                    .execute(&mut *conn)
                    .await
                    .map_err(failed)?;
            }
            record(migration.version.clone())
                .execute(&mut *conn)
                .await
                .map_err(failed)?;
        } else {
            let mut tx = conn.begin().await.map_err(failed)?;
            sqlx::raw_sql(AssertSqlSafe(migration.sql.clone()))
                .execute(&mut *tx)
                .await
                .map_err(failed)?;
            record(migration.version.clone())
                .execute(&mut *tx)
                .await
                .map_err(failed)?;
            tx.commit().await.map_err(failed)?;
        }
        log.push(format!(
            "{database}: {} migrated ({:.2}s)",
            migration.label(),
            started.elapsed().as_secs_f64()
        ));
    }
    if !pending.is_empty() {
        // Migrator#record_environment, after a run.
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO ar_internal_metadata (key, value, created_at, updated_at) \
             VALUES ('environment', $1, {NOW}, {NOW}) \
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, updated_at = EXCLUDED.updated_at \
             WHERE ar_internal_metadata.value IS DISTINCT FROM EXCLUDED.value"
        )))
        .bind(&settings.environment)
        .execute(&mut *conn)
        .await
        .map_err(fail)?;
    }
    Ok(())
}

/// The versions of db/migrate's `<version>_<name>.rb` files; none when the folder is gone.
fn rails_versions(dir: &Path) -> Result<Vec<String>, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    };
    let mut versions = Vec::new();
    for entry in entries {
        let name = entry.map_err(|e| e.to_string())?.file_name();
        let Some(name) = name.to_str() else { continue };
        if let Some((version, _)) = name.strip_suffix(".rb").and_then(|n| n.split_once('_'))
            && !version.is_empty()
            && version.bytes().all(|b| b.is_ascii_digit())
        {
            versions.push(version.to_string());
        }
    }
    versions.sort();
    Ok(versions)
}
