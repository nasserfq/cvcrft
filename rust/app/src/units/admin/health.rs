//! `/admin/health` (`Admin::HealthController#show`, packs/admin/app/views/admin/health/show.html.erb):
//! `HealthProbe.call` (Postgres `SELECT 1`, Redis `PING`), `ServiceLevels.ai_work` (the AI work
//! counted in SQL over the last 24 hours and 7 days, as app/services/service_levels.rb counts it)
//! and `ServiceLevels.sidekiq` (`Sidekiq::Stats`: the queues' lengths, the retry and dead sets).
//!
//! Rust answers only when every part answers: a database or Redis that is down or slow, which
//! Rails shows as `Down` or `Unavailable`, goes to Rails, as does a Redis URL Rust does not read
//! (TLS, a socket). Sidekiq sorts its queues by size with an unstable sort, so queues of equal size
//! in a mixed list (Ruby's order is not reproducible) go to Rails too.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

use super::super::html::views::html_escape;
use super::Admin;

/// `ServiceLevels::WINDOWS`.
pub(crate) const WINDOWS: [(&str, f64); 2] = [("24h", 24.0 * 3600.0), ("7d", 7.0 * 24.0 * 3600.0)];
/// `ServiceLevels::AI_SUCCESS_TARGET`, `AI_SUCCESS_WINDOW`, `AI_SUCCESS_MIN_FINISHED`.
pub(crate) const AI_SUCCESS_TARGET: f64 = 0.98;
pub(crate) const AI_SUCCESS_WINDOW: &str = "24h";
pub(crate) const AI_SUCCESS_MIN_FINISHED: i64 = 20;
/// `ServiceLevels::UPTIME_TARGET`.
const UPTIME_TARGET: f64 = 0.995;
/// `Coach::Chat::TURN_TIMEOUT`, in seconds.
const TURN_TIMEOUT: f64 = 120.0;
/// `HealthProbe::TIMEOUT`.
const TIMEOUT: Duration = Duration::from_millis(500);

/// `ServiceLevels::STATUS_KINDS` (name, table, whether `ai_generated` applies), then Coach.
const STATUS_KINDS: [(&str, bool); 5] = [
    ("cv_generations", true),
    ("cv_analyses", false),
    ("ai_translations", false),
    ("cv_imports", false),
    ("linkedin_imports", false),
];
const COACH_KIND: &str = "coach_turns";

/// `ServiceLevels::STATUS_COLUMNS`.
const STATUS_COLUMNS: &str = "COUNT(*) FILTER (WHERE status = 'completed'), \
     COUNT(*) FILTER (WHERE status = 'failed'), \
     PERCENTILE_CONT(0.5) WITHIN GROUP (ORDER BY EXTRACT(EPOCH FROM updated_at - created_at)) \
     FILTER (WHERE status = 'completed'), \
     PERCENTILE_CONT(0.95) WITHIN GROUP (ORDER BY EXTRACT(EPOCH FROM updated_at - created_at)) \
     FILTER (WHERE status = 'completed')";

/// `ServiceLevels::COACH_SQL`, `$1` the window's start and `$2` the turn timeout's.
const COACH_SQL: &str = "SELECT COUNT(reply.created_at), COUNT(*) FILTER (WHERE reply.created_at IS NULL \
     AND (turn.updated_at > turn.created_at OR turn.created_at < (to_timestamp($2) AT TIME ZONE 'UTC'))), \
     PERCENTILE_CONT(0.5) WITHIN GROUP (ORDER BY EXTRACT(EPOCH FROM reply.created_at - turn.created_at)), \
     PERCENTILE_CONT(0.95) WITHIN GROUP (ORDER BY EXTRACT(EPOCH FROM reply.created_at - turn.created_at)) \
     FROM coach_messages turn LEFT JOIN LATERAL ( SELECT answer.created_at FROM coach_messages answer \
     WHERE answer.coach_chat_id = turn.coach_chat_id AND answer.role = 'assistant' \
     AND answer.created_at >= turn.created_at AND NOT EXISTS ( SELECT 1 FROM coach_messages later \
     WHERE later.coach_chat_id = turn.coach_chat_id AND later.role = 'user' \
     AND later.created_at > turn.created_at AND later.created_at < answer.created_at ) \
     ORDER BY answer.created_at LIMIT 1 ) reply ON TRUE \
     WHERE turn.role = 'user' AND turn.created_at >= (to_timestamp($1) AT TIME ZONE 'UTC')";

/// Where `HealthProbe` and Sidekiq reach Redis: `REDIS_URL` (default `redis://localhost:6379/0`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedisConfig {
    host: String,
    port: u16,
    db: u32,
    username: Option<String>,
    password: Option<String>,
}

impl RedisConfig {
    /// `None` (Health stays with Rails) for a URL Rust does not read: `rediss`, a socket, a
    /// query, escapes in the credentials.
    pub fn from_env(var: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let url = var("REDIS_URL").unwrap_or_else(|| "redis://localhost:6379/0".into());
        Self::parse(&url)
    }

    fn parse(url: &str) -> Option<Self> {
        let rest = url.strip_prefix("redis://")?;
        if rest.contains(['?', '#', '%']) {
            return None;
        }
        let (authority, path) = match rest.split_once('/') {
            Some((authority, path)) => (authority, path),
            None => (rest, ""),
        };
        let (userinfo, hostport) = match authority.rsplit_once('@') {
            Some((userinfo, hostport)) => (Some(userinfo), hostport),
            None => (None, authority),
        };
        let (host, port) = match hostport.rsplit_once(':') {
            Some((host, port)) => (host, port.parse().ok()?),
            None => (hostport, 6379),
        };
        if host.is_empty() || host.contains(['[', ']']) {
            return None;
        }
        let db = if path.is_empty() {
            0
        } else {
            path.parse().ok()?
        };
        let (username, password) = match userinfo {
            None => (None, None),
            Some(info) => match info.split_once(':') {
                Some((user, password)) => (
                    (!user.is_empty()).then(|| user.to_string()),
                    Some(password.to_string()),
                ),
                None => (None, Some(info.to_string())),
            },
        };
        Some(Self {
            host: host.to_string(),
            port,
            db,
            username,
            password,
        })
    }
}

/// A RESP reply, as far as these commands need.
#[derive(Debug, PartialEq)]
enum Reply {
    Simple(String),
    Integer(i64),
    Bulk(Option<String>),
    Array(Vec<Reply>),
}

struct Redis {
    stream: BufReader<TcpStream>,
}

impl Redis {
    async fn connect(config: &RedisConfig) -> Option<Self> {
        let stream = tokio::time::timeout(
            TIMEOUT,
            TcpStream::connect((config.host.as_str(), config.port)),
        )
        .await
        .ok()?
        .ok()?;
        let mut redis = Self {
            stream: BufReader::new(stream),
        };
        if let Some(password) = &config.password {
            let reply = match &config.username {
                Some(user) => redis.call(&["AUTH", user, password]).await?,
                None => redis.call(&["AUTH", password]).await?,
            };
            if reply != Reply::Simple("OK".into()) {
                return None;
            }
        }
        if config.db != 0 {
            let db = config.db.to_string();
            if redis.call(&["SELECT", &db]).await? != Reply::Simple("OK".into()) {
                return None;
            }
        }
        Some(redis)
    }

    async fn call(&mut self, args: &[&str]) -> Option<Reply> {
        let mut command = format!("*{}\r\n", args.len());
        for arg in args {
            command.push_str(&format!("${}\r\n{arg}\r\n", arg.len()));
        }
        tokio::time::timeout(TIMEOUT, async {
            self.stream
                .get_mut()
                .write_all(command.as_bytes())
                .await
                .ok()?;
            Box::pin(read_reply(&mut self.stream)).await
        })
        .await
        .ok()?
    }

    async fn integer(&mut self, args: &[&str]) -> Option<i64> {
        match self.call(args).await? {
            Reply::Integer(n) => Some(n),
            _ => None,
        }
    }
}

async fn read_line(stream: &mut BufReader<TcpStream>) -> Option<String> {
    let mut line = String::new();
    stream.read_line(&mut line).await.ok()?;
    Some(line.strip_suffix("\r\n")?.to_string())
}

async fn read_reply(stream: &mut BufReader<TcpStream>) -> Option<Reply> {
    let line = read_line(stream).await?;
    let (kind, rest) = line.split_at_checked(1)?;
    match kind {
        "+" => Some(Reply::Simple(rest.to_string())),
        ":" => Some(Reply::Integer(rest.parse().ok()?)),
        "$" => {
            let len: i64 = rest.parse().ok()?;
            if len < 0 {
                return Some(Reply::Bulk(None));
            }
            let mut data = vec![0u8; usize::try_from(len).ok()? + 2];
            tokio::io::AsyncReadExt::read_exact(stream, &mut data)
                .await
                .ok()?;
            data.truncate(data.len() - 2);
            Some(Reply::Bulk(Some(String::from_utf8(data).ok()?)))
        }
        "*" => {
            let len: i64 = rest.parse().ok()?;
            let mut items = Vec::new();
            for _ in 0..len.max(0) {
                items.push(Box::pin(read_reply(stream)).await?);
            }
            Some(Reply::Array(items))
        }
        _ => None,
    }
}

/// `ServiceLevels.sidekiq`: enqueued (the queues' lengths summed), the retry and dead sets'
/// sizes, and each queue's length, largest first.
struct Sidekiq {
    enqueued: i64,
    retry: i64,
    dead: i64,
    queues: Vec<(String, i64)>,
}

/// `HealthProbe.redis_ok?`: a connection and `PING` answered `PONG`, each step within
/// `HealthProbe::TIMEOUT`, no retry (`GET /up`, `units::up`).
pub async fn redis_ok(config: &RedisConfig) -> bool {
    let Some(mut redis) = Redis::connect(config).await else {
        return false;
    };
    redis.call(&["PING"]).await == Some(Reply::Simple("PONG".into()))
}

/// `HealthProbe.redis_ok?` then `Sidekiq::Stats`, on one connection. `None` when Redis does not
/// answer in time (Rails then shows it down) or the queue order is not certain.
async fn redis_parts(config: &RedisConfig) -> Option<Sidekiq> {
    let mut redis = Redis::connect(config).await?;
    if redis.call(&["PING"]).await? != Reply::Simple("PONG".into()) {
        return None;
    }
    let retry = redis.integer(&["ZCARD", "retry"]).await?;
    let dead = redis.integer(&["ZCARD", "dead"]).await?;
    // `conn.sscan("queues")`: every page of the cursor, in Redis' order.
    let mut names = Vec::new();
    let mut cursor = "0".to_string();
    loop {
        let Reply::Array(mut page) = redis.call(&["SSCAN", "queues", &cursor]).await? else {
            return None;
        };
        if page.len() != 2 {
            return None;
        }
        let Reply::Array(members) = page.pop()? else {
            return None;
        };
        let Reply::Bulk(Some(next)) = page.pop()? else {
            return None;
        };
        for member in members {
            let Reply::Bulk(Some(name)) = member else {
                return None;
            };
            names.push(name);
        }
        if next == "0" {
            break;
        }
        cursor = next;
    }
    let mut queues = Vec::with_capacity(names.len());
    for name in names {
        let length = redis.integer(&["LLEN", &format!("queue:{name}")]).await?;
        queues.push((name, length));
    }
    let enqueued = queues.iter().map(|(_, n)| n).sum();
    // `sort_by { |_, size| -size }` is not stable: certain only when every size differs or all
    // are equal (left as they are).
    let mut sizes: Vec<i64> = queues.iter().map(|(_, n)| *n).collect();
    sizes.sort_unstable();
    sizes.dedup();
    if sizes.len() > 1 && sizes.len() < queues.len() {
        return None;
    }
    queues.sort_by_key(|(_, n)| -n);
    Some(Sidekiq {
        enqueued,
        retry,
        dead,
        queues,
    })
}

/// `ServiceLevels.kind_stats`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Stats {
    pub(crate) completed: i64,
    pub(crate) failed: i64,
    pub(crate) p50: Option<f64>,
    pub(crate) p95: Option<f64>,
}

impl Stats {
    pub(crate) fn success_rate(&self) -> Option<f64> {
        let finished = self.completed + self.failed;
        (finished != 0).then_some(self.completed as f64 / finished as f64)
    }
}

/// The Health page's `main`, or `None` when Rails should answer.
pub async fn page(admin: &Admin, now: SystemTime) -> Option<String> {
    let config = admin.redis.as_ref()?;
    let database_ok = sqlx::query_scalar::<_, i32>("SELECT 1")
        .fetch_one(admin.db.pool())
        .await
        .ok()?
        == 1;
    if !database_ok {
        return None;
    }
    let now = now.duration_since(UNIX_EPOCH).ok()?.as_secs_f64();
    let mut windows = Vec::new();
    for (window, length) in WINDOWS {
        let kinds = match ai_window(admin.db.pool(), now - length, now).await {
            Ok(kinds) => kinds,
            Err(e) => {
                eprintln!("front door: admin health: {e}");
                return None;
            }
        };
        windows.push((window, kinds));
    }
    let sidekiq = tokio::time::timeout(Duration::from_secs(2), redis_parts(config))
        .await
        .ok()??;
    render(&windows, &sidekiq)
}

/// `ServiceLevels.ai_work` for one window: every kind's stats for the work created since `since`,
/// at `now` (seconds since the epoch), in `KINDS` order. The Health page and `SloCheckJob`
/// (`worker::slo_check`) both read it.
pub(crate) async fn ai_window(
    pool: &sqlx::PgPool,
    since: f64,
    now: f64,
) -> Result<Vec<(&'static str, Stats)>, sqlx::Error> {
    let mut kinds = Vec::new();
    for (table, ai_generated) in STATUS_KINDS {
        let scope = if ai_generated {
            format!("({table}.ai_model IS DISTINCT FROM 'cv_builder') AND ")
        } else {
            String::new()
        };
        let sql = format!(
            "SELECT {STATUS_COLUMNS} FROM \"{table}\" WHERE {scope}\"{table}\".\"created_at\" >= \
             (to_timestamp($1) AT TIME ZONE 'UTC') LIMIT 1"
        );
        kinds.push((table, stats(pool, &sql, &[since]).await?));
    }
    let coach = stats(pool, COACH_SQL, &[since, now - TURN_TIMEOUT]).await?;
    kinds.push((COACH_KIND, coach));
    Ok(kinds)
}

async fn stats(pool: &sqlx::PgPool, sql: &str, binds: &[f64]) -> Result<Stats, sqlx::Error> {
    let mut query = sqlx::query_as::<_, (i64, i64, Option<f64>, Option<f64>)>(sqlx::AssertSqlSafe(
        sql.to_string(),
    ));
    for bind in binds {
        query = query.bind(*bind);
    }
    let (completed, failed, p50, p95) = query
        .fetch_optional(pool)
        .await?
        .unwrap_or((0, 0, None, None));
    Ok(Stats {
        completed,
        failed,
        p50,
        p95,
    })
}

/// `String#humanize` of a kind: the first letter up, underscores as spaces.
fn humanize(kind: &str) -> String {
    let text = kind.replace('_', " ");
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// `number_to_percentage(x, precision: 1)`: `x.to_s` as a BigDecimal, rounded half up to one
/// place.
pub fn percentage(x: f64) -> Option<String> {
    if !x.is_finite() || x < 0.0 {
        return None;
    }
    let text = format!("{x}");
    let (int, frac) = text.split_once('.').unwrap_or((&text, ""));
    let mut digits: Vec<u8> = int.bytes().map(|b| b - b'0').collect();
    digits.push(frac.bytes().next().map_or(0, |b| b - b'0'));
    if frac.as_bytes().get(1).is_some_and(|&b| b >= b'5') {
        let mut i = digits.len();
        loop {
            if i == 0 {
                digits.insert(0, 1);
                break;
            }
            i -= 1;
            if digits[i] == 9 {
                digits[i] = 0;
            } else {
                digits[i] += 1;
                break;
            }
        }
    }
    let (whole, tenth) = digits.split_at(digits.len() - 1);
    let whole: String = whole.iter().map(|d| char::from(b'0' + d)).collect();
    Some(format!("{whole}.{}%", tenth[0]))
}

/// `Float#round(1)` (`round_half_up(x, 10.0) / 10.0`, ruby 3.3's float.c), as `to_s` prints it.
pub fn round1(x: f64) -> Option<String> {
    let s = 10.0;
    let xs = x * s;
    let mut f = xs.round();
    if x > 0.0 {
        if (f + 0.5) / s <= x {
            f += 1.0;
        }
    } else if (f - 0.5) / s >= x {
        f -= 1.0;
    }
    super::ruby_float(f / s)
}

fn render(windows: &[(&str, Vec<(&str, Stats)>)], sidekiq: &Sidekiq) -> Option<String> {
    let mut out = String::from(
        "\n<header class=\"main-content__header\">\n  <h1 class=\"main-content__page-title\" id=\"page-title\">Health</h1>\n  \
         <a class=\"button\" href=\"/sidekiq\">Sidekiq</a>\n</header>\n\n<section class=\"main-content__body\">\n  <dl>\n",
    );
    for (part, label) in [("database", "Database"), ("redis", "Redis")] {
        out.push_str(&format!(
            "      <dt class=\"attribute-label\">{label}</dt>\n      \
             <dd class=\"attribute-data\" data-health-check=\"{part}\">OK</dd>\n"
        ));
    }
    out.push_str(&format!(
        "    <dt class=\"attribute-label\">AI success SLO</dt>\n    <dd class=\"attribute-data\">\n      {}\n      \
         / {AI_SUCCESS_WINDOW}, ≥ {AI_SUCCESS_MIN_FINISHED} finished\n    </dd>\n    \
         <dt class=\"attribute-label\">Uptime SLO</dt>\n    <dd class=\"attribute-data\">{} (UptimeRobot)</dd>\n  </dl>\n</section>\n\n",
        percentage(AI_SUCCESS_TARGET * 100.0)?,
        percentage(UPTIME_TARGET * 100.0)?,
    ));
    for (window, kinds) in windows {
        out.push_str(&format!(
            "  <section class=\"main-content__body\">\n    <h2>{window}</h2>\n    <table aria-label=\"AI work {window}\">\n      \
             <thead>\n        <tr>\n          <th class=\"cell-label\" scope=\"col\">Kind</th>\n          \
             <th class=\"cell-label\" scope=\"col\">Completed</th>\n          <th class=\"cell-label\" scope=\"col\">Failed</th>\n          \
             <th class=\"cell-label\" scope=\"col\">Success</th>\n          <th class=\"cell-label\" scope=\"col\">p50 (s)</th>\n          \
             <th class=\"cell-label\" scope=\"col\">p95 (s)</th>\n        </tr>\n      </thead>\n      <tbody>\n"
        ));
        for (kind, stats) in kinds {
            let finished = stats.completed + stats.failed;
            let rate = stats.success_rate();
            // `ai_breaches`: judged in the 24 h window on enough finished work.
            let missed = *window == AI_SUCCESS_WINDOW
                && finished >= AI_SUCCESS_MIN_FINISHED
                && rate.is_some_and(|r| r < AI_SUCCESS_TARGET);
            let success = match rate {
                Some(rate) => format!(
                    "{}{}",
                    percentage(rate * 100.0)?,
                    if missed { " (below SLO)" } else { "" }
                ),
                None => "–".into(),
            };
            let seconds = |p: Option<f64>| match p {
                Some(p) => round1(p),
                None => Some("–".into()),
            };
            out.push_str(&format!(
                "          <tr data-kind=\"{kind}\">\n            <td class=\"cell-data\">{}</td>\n            \
                 <td class=\"cell-data\">{}</td>\n            <td class=\"cell-data\">{}</td>\n            \
                 <td class=\"cell-data\">\n                {success}\n            </td>\n            \
                 <td class=\"cell-data\">{}</td>\n            <td class=\"cell-data\">{}</td>\n          </tr>\n",
                humanize(kind),
                stats.completed,
                stats.failed,
                seconds(stats.p50)?,
                seconds(stats.p95)?,
            ));
        }
        out.push_str("      </tbody>\n    </table>\n  </section>\n");
    }
    out.push_str(&format!(
        "\n<section class=\"main-content__body\">\n  <h2>Sidekiq</h2>\n    <dl>\n      \
         <dt class=\"attribute-label\">Enqueued</dt>\n      <dd class=\"attribute-data\">{}</dd>\n      \
         <dt class=\"attribute-label\">Retry</dt>\n      <dd class=\"attribute-data\">{}</dd>\n      \
         <dt class=\"attribute-label\">Dead</dt>\n      <dd class=\"attribute-data\">{}</dd>\n",
        sidekiq.enqueued, sidekiq.retry, sidekiq.dead
    ));
    for (queue, size) in &sidekiq.queues {
        out.push_str(&format!(
            "        <dt class=\"attribute-label\">{}</dt>\n        <dd class=\"attribute-data\">{size}</dd>\n",
            html_escape(queue)
        ));
    }
    out.push_str("    </dl>\n</section>\n");
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_percentages_as_active_support() {
        assert_eq!(percentage(98.0).as_deref(), Some("98.0%"));
        assert_eq!(percentage(0.995 * 100.0).as_deref(), Some("99.5%"));
        assert_eq!(percentage(75.0).as_deref(), Some("75.0%"));
        assert_eq!(percentage(2.0 / 3.0 * 100.0).as_deref(), Some("66.7%"));
        assert_eq!(percentage(6.25).as_deref(), Some("6.3%"));
        assert_eq!(percentage(99.96).as_deref(), Some("100.0%"));
        assert_eq!(percentage(0.0).as_deref(), Some("0.0%"));
    }

    #[test]
    fn rounds_seconds_as_ruby() {
        assert_eq!(round1(4.0).as_deref(), Some("4.0"));
        assert_eq!(round1(9.625).as_deref(), Some("9.6"));
        assert_eq!(round1(0.25).as_deref(), Some("0.3"));
        assert_eq!(round1(2.675).as_deref(), Some("2.7"));
        assert_eq!(round1(12.34).as_deref(), Some("12.3"));
    }

    #[test]
    fn reads_redis_urls() {
        let url = RedisConfig::parse("redis://localhost:6379/0").expect("a url");
        assert_eq!(
            (url.host.as_str(), url.port, url.db),
            ("localhost", 6379, 0)
        );
        let url = RedisConfig::parse("redis://:secret@redis:6380/2").expect("a url");
        assert_eq!(url.password.as_deref(), Some("secret"));
        assert_eq!(url.username, None);
        assert_eq!((url.port, url.db), (6380, 2));
        assert_eq!(
            RedisConfig::parse("redis://seera-redis")
                .expect("a url")
                .port,
            6379
        );
        assert!(RedisConfig::parse("rediss://redis:6379/0").is_none());
        assert!(RedisConfig::parse("redis://redis:6379/0?timeout=1").is_none());
        assert!(RedisConfig::parse("unix:///tmp/redis.sock").is_none());
    }

    #[test]
    fn humanizes_kinds() {
        assert_eq!(humanize("cv_generations"), "Cv generations");
        assert_eq!(humanize("coach_turns"), "Coach turns");
    }
}
