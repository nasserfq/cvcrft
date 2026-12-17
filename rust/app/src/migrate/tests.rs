//! `seera migrate` against Rails' `db:prepare`. The database tests need Postgres at
//! `DATABASE_URL` (as CI and rust/README.md set it), `pg_dump` (left out when older than the
//! server; the catalog comparison stays) and `dropdb`, and for the
//! comparison with Rails, Ruby with the bundle (`bin/rails runner rust/fixtures/rails_db_prepare.rb`).
//! Without `DATABASE_URL` they print that they did not run.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use sha1::{Digest, Sha1};
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection};

use super::*;

const ROLES: [&str; 4] = ["primary", "cache", "queue", "cable"];

fn root() -> PathBuf {
    PathBuf::from(crate::original::ROOT)
}

/// `postgres://user:password@host:port[/db]` as its parts.
#[derive(Clone)]
struct Server {
    host: String,
    port: u16,
    user: String,
    password: Option<String>,
}

impl Server {
    fn from_env() -> Option<Self> {
        let url = std::env::var("DATABASE_URL")
            .ok()
            .filter(|u| !u.is_empty())?;
        let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
        let rest = rest.split('/').next().unwrap_or(rest);
        let (credentials, address) = rest.rsplit_once('@').unwrap_or(("", rest));
        let (user, password) = match credentials.split_once(':') {
            Some((u, p)) => (u.to_string(), Some(p.to_string())),
            None if credentials.is_empty() => ("postgres".to_string(), None),
            None => (credentials.to_string(), None),
        };
        let (host, port) = match address.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), p.parse().unwrap_or(5432)),
            None => (address.to_string(), 5432),
        };
        Some(Self {
            host,
            port,
            user,
            password,
        })
    }

    fn options(&self) -> PgConnectOptions {
        let options = PgConnectOptions::new_without_pgpass()
            .host(&self.host)
            .port(self.port)
            .username(&self.user);
        match &self.password {
            Some(p) => options.password(p),
            None => options,
        }
    }

    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .env("PGHOST", &self.host)
            .env("PGPORT", self.port.to_string())
            .env("PGUSER", &self.user)
            .env_remove("DATABASE_URL");
        if let Some(p) = &self.password {
            command.env("PGPASSWORD", p);
        }
        command
    }
}

fn server_or_skip(test: &str) -> Option<Server> {
    let server = Server::from_env();
    if server.is_none() {
        eprintln!("{test}: DATABASE_URL is not set, not run");
    }
    server
}

/// Database names of their own for each test (and each run), dropped when the test ends.
struct Names {
    server: Server,
    prefix: String,
}

impl Names {
    fn new(server: &Server, test: &str) -> Self {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let prefix = format!(
            "seera_migrate_{test}_{}_{}",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::SeqCst)
        );
        Self {
            server: server.clone(),
            prefix,
        }
    }

    fn name(&self, role: &str) -> String {
        match role {
            "primary" => self.prefix.clone(),
            other => format!("{}_{other}", self.prefix),
        }
    }

    /// Settings for every role, with these names (the queue's too, which production fixes).
    fn settings(&self, migrations: Option<&Path>) -> Settings {
        let targets = ROLES
            .iter()
            .map(|role| Target {
                role,
                database: self.name(role),
                migrations: (*role == "primary").then(|| {
                    migrations.map_or_else(|| root().join("db/rust_migrate"), Path::to_path_buf)
                }),
                rails_migrations: (*role == "primary").then(|| root().join("db/migrate")),
            })
            .collect();
        Settings {
            server: self.server.options(),
            root: root(),
            targets,
            environment: "production".into(),
        }
    }

    /// `bin/rails db:prepare` in production, into these names.
    fn rails_prepare(&self) {
        let mut command = self.server.command("bin/rails");
        command
            .current_dir(root())
            .args(["runner", "rust/fixtures/rails_db_prepare.rb"])
            .env("RAILS_ENV", "production")
            .env("SECRET_KEY_BASE_DUMMY", "1")
            .env("POSTHOG_API_KEY", " ")
            .env("RAILS_LOG_LEVEL", "warn")
            .env("DATABASE_HOST", &self.server.host)
            .env("DATABASE_PORT", self.server.port.to_string())
            .env("DATABASE_USER", &self.server.user)
            .env("DATABASE_NAME", self.name("primary"))
            .env("CACHE_DATABASE_NAME", self.name("cache"))
            .env("QUEUE_DATABASE_NAME", self.name("queue"))
            .env("CABLE_DATABASE_NAME", self.name("cable"));
        match &self.server.password {
            Some(p) => command.env("CVCRAFT_DATABASE_PASSWORD", p),
            None => command.env_remove("CVCRAFT_DATABASE_PASSWORD"),
        };
        let output = command.output().expect("bin/rails runs");
        assert!(
            output.status.success(),
            "bin/rails db:prepare failed:\n{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// `pg_dump --schema-only`, comments and session settings left out; `None` (said on stderr)
    /// when this pg_dump is older than the server, which it refuses to dump (CI's runner has
    /// Postgres 16's client and the `postgres` image's latest server): [`Self::catalog`] still
    /// compares the schemas then.
    fn dump(&self, role: &str) -> Option<String> {
        let output = self
            .server
            .command("pg_dump")
            .args([
                "--no-password",
                "--schema-only",
                "--no-owner",
                "--no-privileges",
                "--no-comments",
                "-d",
            ])
            .arg(self.name(role))
            .output()
            .expect("pg_dump runs");
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !output.status.success() && stderr.contains("server version mismatch") {
            eprintln!("pg_dump left out: {}", stderr.trim());
            return None;
        }
        assert!(output.status.success(), "{stderr}");
        let text = String::from_utf8(output.stdout)
            .expect("UTF-8")
            .lines()
            .filter(|line| {
                !(line.starts_with("--")
                    || line.starts_with("\\restrict")
                    || line.starts_with("\\unrestrict")
                    || line.trim().is_empty())
            })
            .collect::<Vec<_>>()
            .join("\n");
        Some(text)
    }

    /// The schema as the catalog describes it, whatever the client's version: every column (in
    /// order, with type, NOT NULL and default), index, constraint and sequence in `public`.
    async fn catalog(&self, role: &str) -> Vec<String> {
        let mut conn = self.connect(role).await;
        let rows = sqlx::query_scalar(
            "SELECT 'column ' || c.relname || ' ' || a.attnum || ' ' || a.attname || ' ' \
                    || format_type(a.atttypid, a.atttypmod) \
                    || CASE WHEN a.attnotnull THEN ' NOT NULL' ELSE '' END \
                    || coalesce(' DEFAULT ' || pg_get_expr(d.adbin, d.adrelid), '') \
             FROM pg_attribute a \
             JOIN pg_class c ON c.oid = a.attrelid \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
             WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p') AND a.attnum > 0 \
               AND NOT a.attisdropped \
             UNION ALL \
             SELECT 'index ' || pg_get_indexdef(i.indexrelid) || CASE WHEN i.indisvalid THEN '' ELSE ' INVALID' END \
             FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid \
             JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = 'public' \
             UNION ALL \
             SELECT 'constraint ' || conrelid::regclass::text || ' ' || conname || ' ' \
                    || pg_get_constraintdef(oid) \
             FROM pg_constraint WHERE connamespace = 'public'::regnamespace \
             UNION ALL \
             SELECT 'sequence ' || c.relname || ' ' || coalesce(d.refobjid::regclass::text, '') \
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
             LEFT JOIN pg_depend d ON d.objid = c.oid AND d.deptype = 'a' \
             WHERE n.nspname = 'public' AND c.relkind = 'S' \
             ORDER BY 1",
        )
        .fetch_all(&mut conn)
        .await
        .expect("the catalog");
        let _ = conn.close().await;
        rows
    }

    async fn connect(&self, role: &str) -> PgConnection {
        PgConnection::connect_with(&self.server.options().database(&self.name(role)))
            .await
            .expect("connects")
    }

    /// schema_migrations and ar_internal_metadata, with (`stamps`) or without the timestamps.
    async fn rows(&self, role: &str, stamps: bool) -> Vec<String> {
        let mut conn = self.connect(role).await;
        let mut rows: Vec<String> =
            sqlx::query_scalar("SELECT 'version ' || version FROM schema_migrations ORDER BY 1")
                .fetch_all(&mut conn)
                .await
                .expect("versions");
        let metadata = if stamps {
            "SELECT key || '=' || coalesce(value, '') || ' ' || created_at::text || ' ' || updated_at::text \
             FROM ar_internal_metadata ORDER BY key"
        } else {
            "SELECT key || '=' || coalesce(value, '') FROM ar_internal_metadata ORDER BY key"
        };
        rows.extend(
            sqlx::query_scalar::<_, String>(AssertSqlSafe(metadata))
                .fetch_all(&mut conn)
                .await
                .expect("metadata"),
        );
        let _ = conn.close().await;
        rows
    }

    #[allow(clippy::type_complexity)]
    async fn snapshot(&self) -> Vec<(Option<String>, Vec<String>, Vec<String>)> {
        let mut all = Vec::new();
        for role in ROLES {
            all.push((
                self.dump(role),
                self.catalog(role).await,
                self.rows(role, true).await,
            ));
        }
        all
    }
}

impl Drop for Names {
    fn drop(&mut self) {
        for role in ROLES {
            let _ = self
                .server
                .command("dropdb")
                .args(["--no-password", "--if-exists", "--force"])
                .arg(self.name(role))
                .output();
        }
    }
}

/// A fresh set of databases from `seera migrate` matches one from `bin/rails db:prepare`
/// (pg_dump of each, schema_migrations, ar_internal_metadata); running it again on either set,
/// as on today's production databases, changes nothing.
#[tokio::test]
async fn fresh_databases_match_rails_and_prepared_ones_are_left_alone() {
    let Some(server) = server_or_skip("fresh_databases_match_rails") else {
        return;
    };
    let rails = Names::new(&server, "rails");
    let rust = Names::new(&server, "rust");
    rails.rails_prepare();
    let log = migrate(&rust.settings(None)).await.expect("migrates");
    assert_eq!(
        log.iter()
            .filter(|l| l.starts_with("Created database"))
            .count(),
        4,
        "{log:?}"
    );
    assert_eq!(
        log.iter().filter(|l| l.contains("baseline")).count(),
        4,
        "{log:?}"
    );
    for role in ROLES {
        assert_eq!(
            rust.catalog(role).await,
            rails.catalog(role).await,
            "{role}: the schemas differ"
        );
        assert_eq!(rust.dump(role), rails.dump(role), "{role}: pg_dump differs");
        assert_eq!(
            rust.rows(role, false).await,
            rails.rows(role, false).await,
            "{role}: schema_migrations or ar_internal_metadata differ"
        );
    }

    for names in [&rust, &rails] {
        let before = names.snapshot().await;
        let log = migrate(&names.settings(None)).await.expect("migrates");
        assert!(log.is_empty(), "{log:?}");
        assert!(
            names.snapshot().await == before,
            "{}: changed",
            names.prefix
        );
    }
}

fn write(dir: &Path, file: &str, sql: &str) {
    std::fs::write(dir.join(file), sql).expect("writes");
}

/// Plain-SQL migrations: in order, each once, a transactional one all or nothing, a concurrent one
/// outside a transaction; a pending Rails migration or a flagged file stops the run.
#[tokio::test]
async fn applies_plain_sql_migrations_in_order() {
    let Some(server) = server_or_skip("applies_plain_sql_migrations") else {
        return;
    };
    let names = Names::new(&server, "sql");
    let dir = std::env::temp_dir().join(&names.prefix);
    std::fs::create_dir_all(&dir).expect("a folder");
    write(
        &dir,
        "20990101000000_add_nickname_to_users.sql",
        "ALTER TABLE users ADD COLUMN nickname text;\n",
    );
    write(
        &dir,
        "20990101000100_index_users_on_nickname.sql",
        "-- seera:concurrently\nCREATE INDEX CONCURRENTLY index_users_on_nickname ON users (nickname);\n",
    );
    let mut settings = names.settings(Some(&dir));
    settings.targets.truncate(1);

    let log = migrate(&settings).await.expect("migrates");
    assert!(
        log.iter()
            .any(|l| l.ends_with("loaded the primary baseline") || l.contains("primary baseline")),
        "{log:?}"
    );
    assert!(
        log.iter()
            .any(|l| l.contains("20990101000000_add_nickname_to_users migrated")),
        "{log:?}"
    );
    assert!(
        log.iter()
            .any(|l| l.contains("20990101000100_index_users_on_nickname migrated")),
        "{log:?}"
    );
    let mut conn = names.connect("primary").await;
    let valid: bool = sqlx::query_scalar(
        "SELECT i.indisvalid FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid \
         WHERE c.relname = 'index_users_on_nickname'",
    )
    .fetch_one(&mut conn)
    .await
    .expect("the index");
    assert!(valid);
    let rows = names.rows("primary", false).await;
    assert!(rows.contains(&"version 20990101000100".to_string()));
    assert!(rows.contains(&"environment=production".to_string()));

    // Again: nothing to do.
    assert!(migrate(&settings).await.expect("migrates").is_empty());

    // A file that fails half way leaves nothing behind.
    write(
        &dir,
        "20990101000200_half_way.sql",
        "ALTER TABLE users ADD COLUMN half text;\nSELECT 1 / 0;\n",
    );
    let error = migrate(&settings).await.expect_err("fails");
    assert!(error.contains("20990101000200_half_way"), "{error}");
    let half: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM information_schema.columns \
         WHERE table_name = 'users' AND column_name = 'half')",
    )
    .fetch_one(&mut conn)
    .await
    .expect("columns");
    assert!(!half);
    std::fs::remove_file(dir.join("20990101000200_half_way.sql")).expect("removes");

    // A file the lint flags does not run.
    write(
        &dir,
        "20990101000300_drop_nickname.sql",
        "ALTER TABLE users DROP COLUMN nickname;\n",
    );
    let error = migrate(&settings).await.expect_err("flagged");
    assert!(error.contains("remove_column"), "{error}");
    std::fs::remove_file(dir.join("20990101000300_drop_nickname.sql")).expect("removes");

    // A Rails migration that has not run: Rust leaves the database to Rails.
    sqlx::query("DELETE FROM schema_migrations WHERE version = '20261130000100'")
        .execute(&mut conn)
        .await
        .expect("deletes");
    let error = migrate(&settings)
        .await
        .expect_err("pending Rails migration");
    assert!(error.contains("20261130000100"), "{error}");
    let _ = conn.close().await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// Each baseline was dumped from the schema file as it is now (bin/seera-baseline writes the
/// file's SHA1, which Rails stores as `schema_sha1`), and lists db/migrate's versions.
#[test]
fn the_baselines_are_up_to_date() {
    let schemas = [
        ("primary", "db/schema.rb"),
        ("cache", "db/cache_schema.rb"),
        ("queue", "db/queue_schema.rb"),
        ("cable", "db/cable_schema.rb"),
    ];
    for (role, schema) in schemas {
        let baseline = Baseline::read(&root().join(format!("db/rust_migrate/baseline/{role}.sql")))
            .expect("reads");
        let bytes = std::fs::read(root().join(schema)).expect("the schema file");
        let sha1: String = Sha1::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(
            baseline.schema_sha1, sha1,
            "{schema} changed: run bin/seera-baseline"
        );
    }
    let primary =
        Baseline::read(&root().join("db/rust_migrate/baseline/primary.sql")).expect("reads");
    assert_eq!(
        primary.versions,
        rails_versions(&root().join("db/migrate")).expect("db/migrate"),
        "db/migrate changed: run bin/seera-baseline"
    );
}

/// The committed db/rust_migrate files pass the lint.
#[test]
fn the_committed_migrations_pass_the_lint() {
    lint_folder(
        &root().join("db/rust_migrate"),
        &root().join("db/rust_migrate/baseline/primary.sql"),
    )
    .expect("db/rust_migrate passes the lint");
}

#[test]
fn reads_migration_names() {
    let baseline = Baseline {
        sql: String::new(),
        schema_sha1: String::new(),
        versions: vec!["20261130000100".into()],
    };
    let dir = std::env::temp_dir().join(format!("seera_migrate_names_{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a folder");
    write(&dir, "20990101000001_b.sql", "SELECT 1;");
    write(&dir, "20990101000000_a.sql", "SELECT 1;");
    write(&dir, "notes.txt", "not SQL");
    let found = migrations(&dir, &baseline).expect("reads");
    assert_eq!(
        found.iter().map(Migration::label).collect::<Vec<_>>(),
        ["20990101000000_a", "20990101000001_b"]
    );
    write(&dir, "20990101000001_c.sql", "SELECT 1;");
    assert!(
        migrations(&dir, &baseline)
            .expect_err("shared")
            .contains("share a version")
    );
    std::fs::remove_file(dir.join("20990101000001_c.sql")).expect("removes");
    write(&dir, "20200101000000_old.sql", "SELECT 1;");
    assert!(
        migrations(&dir, &baseline)
            .expect_err("old")
            .contains("after the baseline")
    );
    std::fs::remove_file(dir.join("20200101000000_old.sql")).expect("removes");
    write(&dir, "add_thing.sql", "SELECT 1;");
    assert!(
        migrations(&dir, &baseline)
            .expect_err("unnamed")
            .contains("YYYYMMDDHHMMSS")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn takes_rails_advisory_lock() {
    // Ruby: `2053462845 * Zlib.crc32("cvcraft_production")`.
    assert_eq!(
        MIGRATOR_SALT * i64::from(crc32fast::hash(b"cvcraft_production")),
        2_899_947_638_005_702_515
    );
}
