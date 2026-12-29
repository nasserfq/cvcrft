//! `seera fixtures reset|dump NAME`: the recording's state scripts (rust/fixtures/db-reset.sh and
//! db-dump.sh, the replay's db_reset and db_dump). Each NAME is one of the plain-Ruby scripts they
//! replaced (`otp` for the email code's state and so on, `NAMES`):
//! `reset` puts its users, rows, Solid Cache entries and Sidekiq jobs back as every run starts
//! from, `dump` prints what the recording compares after every request, line for line as the Ruby
//! printed it.
//!
//! Reads DATABASE_URL (postgres://USER:PASSWORD@HOST:PORT), DATABASE_NAME (cvcraft_rust_record or a
//! cvcraft_rust_record_<suffix> copy; anything else is refused), CACHE_DATABASE_NAME (default
//! cvcraft_production_cache) and REDIS_URL (default redis://localhost:6379/0). Postgres through
//! `psql` (its unaligned output is what the dumps print), Redis through the client.

mod account;
mod admin;
mod ai_pages;
mod ai_writes;
mod buy;
mod coach_writes;
mod cvgen_writes;
mod linkedin_import;
mod linkedin_writes;
mod otp;
mod upload_writes;

use std::io::Write;
use std::process::{Command, ExitCode, Stdio};
use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::Value;

use crate::effects::as_json::{json_gem_generate, ruby_float};
use crate::effects::solid_cache;
use crate::worker::routing::PREFIX;

type Result<T> = std::result::Result<T, String>;

/// The state scripts, by the name `seera fixtures` takes, with the Ruby each replaces.
const NAMES: [(&str, &str); 11] = [
    ("admin", "admin_state.rb"),
    ("otp", "otp_state.rb"),
    ("ai_writes", "ai_writes.rb"),
    ("buy", "buy_state.rb"),
    ("linkedin_writes", "linkedin_writes.rb"),
    ("linkedin_import", "linkedin_import.rb"),
    ("upload_writes", "upload_writes.rb"),
    ("coach_writes", "coach_writes.rb"),
    ("account", "account.rb"),
    ("cvgen_writes", "cvgen_writes.rb"),
    ("ai_pages", "ai_pages.rb"),
];

pub fn run(args: &[String]) -> ExitCode {
    let usage = || {
        let names: Vec<&str> = NAMES.iter().map(|(name, _)| *name).collect();
        eprintln!(
            "usage: seera fixtures reset|dump NAME... ({})",
            names.join(", ")
        );
        ExitCode::FAILURE
    };
    let Some((action, names)) = args.split_first() else {
        return usage();
    };
    if names.is_empty()
        || names
            .iter()
            .any(|n| !NAMES.iter().any(|(name, _)| name == n))
    {
        return usage();
    }
    for name in names {
        let result = match action.as_str() {
            "reset" => reset(name),
            "dump" => dump(name).map(|lines| {
                let mut out = std::io::stdout().lock();
                for line in lines {
                    let _ = writeln!(out, "{line}");
                }
            }),
            _ => return usage(),
        };
        if let Err(message) = result {
            eprintln!("{message}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

fn reset(name: &str) -> Result<()> {
    match name {
        "admin" => admin::reset(),
        "otp" => otp::reset(),
        "ai_writes" => ai_writes::reset(),
        "buy" => buy::reset(),
        "linkedin_writes" => linkedin_writes::reset(),
        "linkedin_import" => linkedin_import::reset(),
        "upload_writes" => upload_writes::reset(),
        "coach_writes" => coach_writes::reset(),
        "account" => account::reset(),
        "cvgen_writes" => cvgen_writes::reset(),
        "ai_pages" => ai_pages::reset(),
        _ => unreachable!("checked against NAMES"),
    }
}

fn dump(name: &str) -> Result<Vec<String>> {
    match name {
        "admin" => admin::dump(),
        "otp" => otp::dump(),
        "ai_writes" => ai_writes::dump(),
        "buy" => buy::dump(),
        "linkedin_writes" => linkedin_writes::dump(),
        "linkedin_import" => linkedin_import::dump(),
        "upload_writes" => upload_writes::dump(),
        "coach_writes" => coach_writes::dump(),
        "account" => account::dump(),
        "cvgen_writes" => cvgen_writes::dump(),
        "ai_pages" => ai_pages::dump(),
        _ => unreachable!("checked against NAMES"),
    }
}

// --- the environment ---

/// BCrypt of "rust-record" at cost 4 (the seeded users' password, seed.rb's); its first 29
/// characters are Devise's salt.
const PASSWORD: &str = "$2a$04$Mmb4uL7.3i.F9llQbC4uaO09QoCE7wwwnq8JYfrqkSUCWYTUShBN.";
/// The recording's dummy key (rust/fixtures/env.sh), which the encrypted columns are written
/// with.
const SECRET_KEY_BASE: &str = "rust-record-not-a-secret";

/// DATABASE_NAME, only the recording's database.
fn database() -> Result<String> {
    let name = std::env::var("DATABASE_NAME").unwrap_or_else(|_| "cvcraft_rust_record".into());
    let ok = name == "cvcraft_rust_record"
        || name
            .strip_prefix("cvcraft_rust_record_")
            .is_some_and(|suffix| {
                !suffix.is_empty() && suffix.chars().all(|c| c.is_alphanumeric() || c == '_')
            });
    if !ok {
        return Err(format!(
            "{name}: only the recording's database (cvcraft_rust_record or cvcraft_rust_record_*)"
        ));
    }
    Ok(name)
}

fn cache_database() -> Result<String> {
    database()?;
    Ok(std::env::var("CACHE_DATABASE_NAME").unwrap_or_else(|_| "cvcraft_production_cache".into()))
}

/// DATABASE_URL with its path set to `/name` (`URI#path=`).
fn database_url(name: &str) -> Result<String> {
    let url = std::env::var("DATABASE_URL").map_err(|_| "DATABASE_URL is not set".to_string())?;
    Ok(with_path(&url, name))
}

/// `url` naming the database `name`: its path replaced, its query kept.
fn with_path(url: &str, name: &str) -> String {
    let start = url.find("://").map_or(0, |i| i + 3);
    let rest = &url[start..];
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let after_path = rest[authority_end..]
        .find(['?', '#'])
        .map_or("", |i| &rest[authority_end + i..]);
    format!(
        "{}{}/{name}{after_path}",
        &url[..start],
        &rest[..authority_end]
    )
}

/// `psql -X -q -A -t -v ON_ERROR_STOP=1` with the SQL on stdin: its output.
fn psql(name: &str, sql: &str) -> Result<String> {
    let mut child = Command::new("psql")
        .args(["-X", "-q", "-A", "-t", "-v", "ON_ERROR_STOP=1"])
        .arg(database_url(name)?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("psql {name}: {e}"))?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let sql = sql.to_string();
    let writer = std::thread::spawn(move || stdin.write_all(sql.as_bytes()));
    let output = child
        .wait_with_output()
        .map_err(|e| format!("psql {name}: {e}"))?;
    let _ = writer.join();
    if !output.status.success() {
        return Err(format!(
            "psql {name}: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// `each_line` with each line chomped.
fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.split_inclusive('\n').map(|line| {
        let line = line.strip_suffix('\n').unwrap_or(line);
        line.strip_suffix('\r').unwrap_or(line)
    })
}

/// `String#split("|")`: trailing empty fields dropped (`split("|", -1)` keeps them: `str::split`).
fn split_fields(line: &str) -> Vec<&str> {
    let mut fields: Vec<&str> = line.split('|').collect();
    while fields.last() == Some(&"") {
        fields.pop();
    }
    fields
}

/// Each line of psql's output, indented as the dumps print it.
fn indented(out: &mut Vec<String>, text: &str) {
    out.extend(lines(text).map(|line| format!("  {line}")));
}

/// SQL's quoted text.
fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

fn join_ids(ids: &[i64]) -> String {
    ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len() / 2)
        .filter_map(|i| u8::from_str_radix(text.get(2 * i..2 * i + 2)?, 16).ok())
        .collect()
}

/// `'\x…'::bytea` of a key, as the rate-limit lists name them.
fn bytea(key: &str) -> String {
    format!("'\\x{}'::bytea", hex(key.as_bytes()))
}

// --- the clock ---

/// `Time.now` in nanoseconds (libfaketime's, under rust/fixtures/clock.sh).
fn now_nanos() -> i128 {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("a clock after 1970");
    i128::try_from(since.as_nanos()).expect("nanoseconds fit")
}

/// `Time#to_f`.
fn to_f(nanos: i128) -> f64 {
    nanos as f64 / 1e9
}

/// `strftime("%Y-%m-%d %H:%M:%S.%6N")` in UTC.
fn stamp(nanos: i128) -> String {
    let secs = i64::try_from(nanos.div_euclid(1_000_000_000)).expect("a time in range");
    let micros = nanos.rem_euclid(1_000_000_000) / 1000;
    let (year, month, day) = crate::headers::civil_from_days(secs.div_euclid(86_400));
    let day_secs = secs.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}.{micros:06}",
        day_secs / 3600,
        day_secs / 60 % 60,
        day_secs % 60
    )
}

/// `Time.iso8601` of `YYYY-MM-DDTHH:MM:SS.NNNNNNNNNZ` (checked by `ISO` first), as `to_f`.
fn iso_to_f(text: &str) -> Option<f64> {
    let num = |range: std::ops::Range<usize>| text.get(range)?.parse::<i64>().ok();
    let (year, month, day) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hour, minute, second) = (num(11..13)?, num(14..16)?, num(17..19)?);
    let nanos = num(20..29)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 24 || minute > 59 {
        return None;
    }
    let days = crate::headers::days_from_civil(year, month, day);
    let secs = days * 86_400 + hour * 3600 + minute * 60 + second;
    Some(to_f(i128::from(secs) * 1_000_000_000 + i128::from(nanos)))
}

// --- Solid Cache's rate-limit entries ---

/// The INSERT of a rate-limit count as Rails.cache writes it (`solid_cache::dump`).
fn cache_insert(key: &str, count: i64, expires_at: f64) -> Result<String> {
    let value = solid_cache::dump(count, expires_at).ok_or("a count Marshal writes as a fixnum")?;
    Ok(format!(
        "INSERT INTO solid_cache_entries (key, value, key_hash, byte_size, created_at) VALUES \
         ('\\x{}', '\\x{}', {}, {}, CURRENT_TIMESTAMP);\n",
        hex(key.as_bytes()),
        hex(&value),
        solid_cache::key_hash(key),
        key.len() + value.len() + 140
    ))
}

/// The rate-limit count Rails.cache stores: an Integer in Marshal's format ("\x04\bi", then the
/// fixnum), read by hand so the dump never loads anything else.
fn marshal_integer(bytes: &[u8]) -> Result<i64> {
    if !bytes.starts_with(b"\x04\x08i") || bytes.len() < 4 {
        return Err(format!("rate limit: not a Marshal fixnum: {}", hex(bytes)));
    }
    let c = i64::from(bytes[3] as i8);
    if c == 0 {
        return Ok(0);
    }
    if c > 4 {
        return Ok(c - 5);
    }
    if c < -4 {
        return Ok(c + 5);
    }
    let len = c.unsigned_abs() as usize;
    let n = bytes[4..]
        .iter()
        .take(len)
        .enumerate()
        .fold(0i64, |n, (i, &b)| n + (i64::from(b) << (8 * i)));
    Ok(if c > 0 { n } else { n - (1i64 << (8 * len)) })
}

/// A rate-limit row, as the dumps select it (`encode(key, 'hex')`, `encode(value, 'hex')`,
/// `key_hash`, `byte_size`) and read it.
struct RateLimit {
    key: String,
    kind: u8,
    expires_at: f64,
    version: i32,
    count: i64,
    hash_ok: bool,
    size_ok: bool,
}

impl RateLimit {
    fn parse(line: &str) -> Result<Self> {
        let fields = split_fields(line);
        let field = |i: usize| fields.get(i).copied().unwrap_or("");
        let key = String::from_utf8_lossy(&unhex(field(0))).into_owned();
        let value = unhex(field(1));
        let at = |range: std::ops::Range<usize>| value.get(range).unwrap_or(&[]).to_vec();
        let expires: [u8; 8] = at(3..11).try_into().unwrap_or([0; 8]);
        let version: [u8; 4] = at(11..15).try_into().unwrap_or([0; 4]);
        Ok(Self {
            kind: value.get(2).copied().unwrap_or(0),
            expires_at: f64::from_le_bytes(expires),
            version: i32::from_le_bytes(version),
            count: marshal_integer(value.get(15..).unwrap_or(&[]))?,
            hash_ok: field(2).parse::<i64>().ok() == Some(solid_cache::key_hash(&key)),
            size_ok: field(3).parse::<usize>().ok() == Some(key.len() + value.len() + 140),
            key,
        })
    }

    /// `KEY count=N type=T version=V`, then `extra` (` ttl<=60=true`, say), then the checks.
    fn line(&self, extra: &str) -> String {
        format!(
            "  {} count={} type={} version={}{extra} hash_ok={} size_ok={}",
            self.key, self.count, self.kind, self.version, self.hash_ok, self.size_ok
        )
    }

    fn ttl_within(&self, now: f64, within: u32) -> String {
        format!(
            " ttl<={within}={}",
            self.expires_at - now <= f64::from(within)
        )
    }
}

/// The rate-limit rows of `cache_database` that `condition` picks, in key order.
fn rate_limits(condition: &str) -> Result<Vec<RateLimit>> {
    let text = psql(
        &cache_database()?,
        &format!(
            "SELECT encode(key, 'hex'), encode(value, 'hex'), key_hash, byte_size\n\
             FROM solid_cache_entries WHERE {condition} ORDER BY key\n"
        ),
    )?;
    lines(&text).map(RateLimit::parse).collect()
}

// --- Redis ---

struct Redis(redis::Connection);

impl Redis {
    fn open() -> Result<Self> {
        let url = std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://localhost:6379/0".into());
        let client = redis::Client::open(url.as_str()).map_err(|e| format!("Redis: {e}"))?;
        client
            .get_connection()
            .map(Self)
            .map_err(|e| format!("Redis: {e}"))
    }

    fn call<T: redis::FromRedisValue>(&mut self, name: &str, args: &[&[u8]]) -> Result<T> {
        let mut cmd = redis::cmd(name);
        for arg in args {
            cmd.arg(*arg);
        }
        cmd.query(&mut self.0)
            .map_err(|e| format!("Redis {name}: {e}"))
    }

    fn lrange(&mut self, key: &str) -> Result<Vec<Vec<u8>>> {
        self.call("LRANGE", &[key.as_bytes(), b"0", b"-1"])
    }

    fn lrem(&mut self, key: &str, raw: &[u8]) -> Result<()> {
        self.call::<i64>("LREM", &[key.as_bytes(), b"0", raw])
            .map(drop)
    }

    fn smembers(&mut self, key: &str) -> Result<Vec<String>> {
        self.call("SMEMBERS", &[key.as_bytes()])
    }

    /// The jobs of `queue` (`LRANGE`, newest first), then those of its Rust worker twin
    /// (`rust_<queue>`, where every push of a class Rust runs goes: `worker::routing`), each twin
    /// job's `queue` read as `queue`. The recording was made with Rails' queues, so this lists
    /// them as it does.
    fn jobs(&mut self, queue: &str) -> Result<Vec<Vec<u8>>> {
        let mut jobs = self.lrange(&format!("queue:{queue}"))?;
        let routed = format!("\"queue\":\"{PREFIX}{queue}\"");
        let plain = format!("\"queue\":\"{queue}\"");
        for raw in self.lrange(&format!("queue:{PREFIX}{queue}"))? {
            jobs.push(match String::from_utf8(raw) {
                Ok(text) => text.replacen(&routed, &plain, 1).into_bytes(),
                Err(raw) => raw.into_bytes(),
            });
        }
        Ok(jobs)
    }

    /// `queues` (Sidekiq's set of queue names) with each Rust worker twin read as its queue,
    /// sorted, each once.
    fn queue_names(&mut self) -> Result<Vec<String>> {
        let mut names: Vec<String> = self
            .smembers("queues")?
            .into_iter()
            .map(|name| {
                name.strip_prefix(PREFIX)
                    .map(str::to_string)
                    .unwrap_or(name)
            })
            .collect();
        names.sort();
        names.dedup();
        Ok(names)
    }

    /// `LLEN` of `queue` and its Rust worker twin together.
    fn queue_length(&mut self, queue: &str) -> Result<i64> {
        let plain: i64 = self.call("LLEN", &[format!("queue:{queue}").as_bytes()])?;
        let twin: i64 = self.call("LLEN", &[format!("queue:{PREFIX}{queue}").as_bytes()])?;
        Ok(plain + twin)
    }

    /// Takes every job of `queue` and of its Rust worker twin that `ours` picks out of them
    /// (`LREM` of each, as listed).
    fn remove_jobs(&mut self, queue: &str, ours: impl Fn(&[u8]) -> bool) -> Result<()> {
        for key in [format!("queue:{queue}"), format!("queue:{PREFIX}{queue}")] {
            for raw in self.lrange(&key)? {
                if ours(&raw) {
                    self.lrem(&key, &raw)?;
                }
            }
        }
        Ok(())
    }
}

/// `JSON.parse` of a queued job; `None` when it is not JSON (`rescue`).
fn parse_job(raw: &[u8]) -> Option<Value> {
    serde_json::from_slice(raw).ok()
}

/// `JSON.parse`, failing as Ruby's dumps do when a job is not JSON.
fn parse_job_strict(raw: &[u8]) -> Result<Value> {
    serde_json::from_slice(raw).map_err(|e| format!("JSON::ParserError: {e}"))
}

// --- Ruby's view of a parsed job ---

/// `hash.dig(...)`-style lookups on a parsed value: `Null` where Ruby finds nil.
fn dig<'a>(value: &'a Value, path: &[Key]) -> &'a Value {
    let mut current = value;
    for key in path {
        current = match (current, key) {
            (Value::Object(map), Key::Name(name)) => map.get(*name).unwrap_or(&Value::Null),
            (Value::Array(items), Key::Index(i)) => items.get(*i).unwrap_or(&Value::Null),
            _ => &Value::Null,
        };
    }
    current
}

#[derive(Clone, Copy)]
enum Key {
    Name(&'static str),
    Index(usize),
}

/// `"#{value}"`: nil as nothing, strings as they are, floats as `Float#to_s`.
fn interpolate(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Number(n) if n.is_f64() => ruby_float(n.as_f64().unwrap_or(0.0)),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        other => inspect(other),
    }
}

/// `inspect` (Ruby 3.3): `["a", 1]`, `{"k"=>nil}`.
fn inspect(value: &Value) -> String {
    match value {
        Value::Null => "nil".into(),
        Value::String(s) => Value::from(s.as_str()).to_string(),
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(inspect).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(k, v)| format!("{}=>{}", Value::from(k.as_str()), inspect(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        other => interpolate(other),
    }
}

/// `to_json` (the JSON gem, compact).
fn to_json(value: &Value) -> String {
    json_gem_generate(value).unwrap_or_else(|| "null".into())
}

/// `JSON.pretty_generate`.
fn pretty_json(value: &Value) -> String {
    fn write(value: &Value, indent: usize, out: &mut String) {
        let pad = |n: usize| "  ".repeat(n);
        match value {
            Value::Array(items) if !items.is_empty() => {
                out.push_str("[\n");
                for (i, item) in items.iter().enumerate() {
                    out.push_str(&pad(indent + 1));
                    write(item, indent + 1, out);
                    out.push_str(if i + 1 < items.len() { ",\n" } else { "\n" });
                }
                out.push_str(&pad(indent));
                out.push(']');
            }
            Value::Object(map) if !map.is_empty() => {
                out.push_str("{\n");
                for (i, (k, v)) in map.iter().enumerate() {
                    out.push_str(&pad(indent + 1));
                    out.push_str(&Value::from(k.as_str()).to_string());
                    out.push_str(": ");
                    write(v, indent + 1, out);
                    out.push_str(if i + 1 < map.len() { ",\n" } else { "\n" });
                }
                out.push_str(&pad(indent));
                out.push('}');
            }
            other => out.push_str(&to_json(other)),
        }
    }
    let mut out = String::new();
    write(value, 0, &mut out);
    out
}

/// ai_writes.rb's `json_text`: JSON with floats written out in full (0.00001, not 1.0e-05), as
/// json 2.10 and later write them.
fn json_text(value: &Value) -> String {
    match value {
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(k, v)| format!("{}:{}", Value::from(k.as_str()), json_text(v)))
                .collect::<Vec<_>>()
                .join(",")
        ),
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(json_text).collect::<Vec<_>>().join(",")
        ),
        Value::Number(n) if n.is_f64() => {
            let f = n.as_f64().unwrap_or(0.0);
            let text = ruby_float(f);
            if text.contains('e') {
                let full = format!("{f:.20}");
                let full = full.trim_end_matches('0');
                match full.strip_suffix('.') {
                    Some(whole) => format!("{whole}.0"),
                    None => full.to_string(),
                }
            } else {
                text
            }
        }
        other => to_json(other),
    }
}

/// A parsed number as Ruby's `Integer` (not a Float).
fn as_integer(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) if !n.is_f64() => n.as_i64(),
        _ => None,
    }
}

/// `ids.include?(value)`: Ruby's `==` takes 3.0 for 3.
fn includes(ids: &[i64], value: &Value) -> bool {
    match value {
        Value::Number(n) if n.is_f64() => {
            let f = n.as_f64().unwrap_or(f64::NAN);
            ids.iter().any(|&id| id as f64 == f)
        }
        Value::Number(n) => n.as_i64().is_some_and(|i| ids.contains(&i)),
        _ => false,
    }
}

/// `to_i` of a parsed value (nil 0, a float truncated, a string's leading digits).
fn to_i(value: &Value) -> i64 {
    match value {
        Value::Number(n) => n
            .as_i64()
            .unwrap_or_else(|| n.as_f64().unwrap_or(0.0) as i64),
        Value::String(s) => {
            let s = s.trim_start();
            let (sign, digits) = match s.strip_prefix('-') {
                Some(rest) => (-1, rest),
                None => (1, s.strip_prefix('+').unwrap_or(s)),
            };
            let digits: String = digits
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '_')
                .filter(|c| *c != '_')
                .collect();
            sign * digits.parse::<i64>().unwrap_or(0)
        }
        _ => 0,
    }
}

static JID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A[0-9a-fA-F]{24}\z").expect("regex"));
static JOB_ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\A[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-4[0-9a-fA-F]{3}-[89ab][0-9a-fA-F]{3}-[0-9a-fA-F]{12}\z",
    )
    .expect("regex")
});
static ISO: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}\.[0-9]{9}Z\z")
        .expect("regex")
});
static TRACE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A[0-9a-fA-F]{32}\z").expect("regex"));
static SPAN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A[0-9a-fA-F]{16}\z").expect("regex"));

/// `job["jid"].to_s.match?(/\A\h{24}\z/)`.
fn jid_ok(job: &Value) -> bool {
    JID.is_match(&interpolate(dig(job, &[Key::Name("jid")])))
}

/// An ActiveJob payload's `job_id` is a v4 UUID.
fn job_id_ok(value: &Value) -> bool {
    JOB_ID.is_match(&interpolate(value))
}

/// The payload's ISO `enqueued_at`, within a second of Sidekiq's `created_at`.
fn iso_ok(data: &Value, job: &Value) -> bool {
    let text = interpolate(dig(data, &[Key::Name("enqueued_at")]));
    if !ISO.is_match(&text) {
        return false;
    }
    let created = match dig(job, &[Key::Name("created_at")]) {
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        _ => return false,
    };
    iso_to_f(&text).is_some_and(|at| (at * 1000.0 - created).abs() < 1000.0)
}

/// `created_at` and `enqueued_at` are integers, at most a second apart.
fn times_ok(job: &Value) -> bool {
    let created = as_integer(dig(job, &[Key::Name("created_at")]));
    let enqueued = as_integer(dig(job, &[Key::Name("enqueued_at")]));
    matches!((created, enqueued), (Some(c), Some(e)) if (0..=1000).contains(&(e - c)))
}

/// The keys of an object, joined with commas (`keys.join(",")`).
fn keys(value: &Value) -> String {
    match value {
        Value::Object(map) => map.keys().cloned().collect::<Vec<_>>().join(","),
        _ => String::new(),
    }
}

/// The trace check: the propagation headers' names, then whether the trace and span are ids and
/// the baggage is what sentry-ruby builds for the trace (`sentry-sample_rand` from its id).
fn trace_check(job: &Value) -> String {
    let tph = dig(job, &[Key::Name("trace_propagation_headers")]);
    let header = interpolate(dig(tph, &[Key::Name("sentry-trace")]));
    let mut parts = header.split('-').filter(|_| !header.is_empty());
    let trace = parts.next().unwrap_or("");
    let span = parts.next().unwrap_or("");
    let ok = TRACE.is_match(trace) && SPAN.is_match(span) && {
        let sample =
            crate::effects::sentry::format_sample_rand(crate::effects::sentry::sample_rand(trace));
        let baggage = format!(
            "sentry-trace_id={trace},sentry-sample_rand={sample},sentry-environment=production"
        );
        dig(tph, &[Key::Name("baggage")]).as_str() == Some(baggage.as_str())
    };
    format!("{}:{ok}", keys(tph))
}

/// ai_writes.rb's `timing`: `jid=… times=… trace=…`.
fn timing(job: &Value) -> Vec<(&'static str, String)> {
    vec![
        ("jid", jid_ok(job).to_string()),
        ("times", times_ok(job).to_string()),
        ("trace", trace_check(job)),
    ]
}

/// ai_writes.rb's `envelope`: the job's keys and its fixed Sidekiq fields.
fn envelope(job: &Value) -> Vec<(&'static str, String)> {
    let field = |name| dig(job, &[Key::Name(name)]).clone();
    vec![
        ("keys", keys(job)),
        (
            "fixed",
            to_json(&Value::Array(vec![
                field("retry"),
                field("queue"),
                field("backtrace"),
                field("class"),
            ])),
        ),
    ]
}

/// The ActiveJob wrapper's fixed fields (`fixed=` of otp_state.rb and coach_writes.rb).
fn active_job_fixed(job: &Value, data: &Value) -> String {
    let job_field = |name| dig(job, &[Key::Name(name)]).clone();
    let data_field = |name| dig(data, &[Key::Name(name)]).clone();
    to_json(&Value::Array(vec![
        job_field("retry"),
        job_field("queue"),
        job_field("wrapped"),
        job_field("class"),
        data_field("job_class"),
        data_field("provider_job_id"),
        data_field("queue_name"),
        data_field("priority"),
        data_field("executions"),
        data_field("exception_executions"),
        data_field("timezone"),
        data_field("scheduled_at"),
    ]))
}

/// `checks.map { |k, v| "#{k}=#{v}" }.join(" ")`.
fn checks(items: &[(&str, String)]) -> String {
    items
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(" ")
}

// --- Active Record encryption (`encrypts`), with the recording's dummy key (fixtures/env.sh) ---

/// The AES key `encrypts` columns use under the recording's SECRET_KEY_BASE (rust/fixtures/env.sh):
/// the initializer's keys (the app's key generator, PBKDF2-SHA1), then DerivedSecretKeyProvider's
/// PBKDF2-SHA256.
fn encryption_key() -> [u8; 32] {
    use crate::rails_session::{KeyDigest, generate_key};
    let derive = |salt: &str| -> String {
        let key: [u8; 32] = generate_key(
            KeyDigest::Sha1,
            SECRET_KEY_BASE,
            &format!("active_record_encryption.{salt}"),
        );
        hex(&key)
    };
    let mut key = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<sha2::Sha256>(
        derive("primary_key").as_bytes(),
        derive("key_derivation_salt").as_bytes(),
        65_536,
        &mut key,
    );
    key
}

/// An encrypted column's text as the dumps print it: its length and digest, and the message's
/// headers (`c` when deflated); `text=unreadable(…)` as Ruby's rescue prints the error's class.
fn describe_text(key: &[u8; 32], stored: &str) -> String {
    use aes_gcm::Aes256Gcm;
    use aes_gcm::aead::{Aead, KeyInit};
    use base64::Engine;
    use sha2::Digest;
    let decode = |value: &Value| -> std::result::Result<Vec<u8>, &'static str> {
        let text = value.as_str().ok_or("TypeError")?;
        base64::engine::general_purpose::STANDARD
            .decode(text)
            .map_err(|_| "ArgumentError")
    };
    let read = || -> std::result::Result<(String, String), &'static str> {
        let message: Value = serde_json::from_str(stored).map_err(|_| "JSON::ParserError")?;
        let headers = dig(&message, &[Key::Name("h")]);
        if !headers.is_object() {
            return Err("NoMethodError");
        }
        let iv = decode(dig(headers, &[Key::Name("iv")]))?;
        let tag = decode(dig(headers, &[Key::Name("at")]))?;
        let payload = decode(dig(&message, &[Key::Name("p")]))?;
        if iv.len() != 12 {
            return Err("ArgumentError");
        }
        if tag.len() != 16 {
            return Err("OpenSSL::Cipher::CipherError");
        }
        let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| "ArgumentError")?;
        let iv: [u8; 12] = iv.try_into().map_err(|_| "ArgumentError")?;
        let plain = cipher
            .decrypt(&iv.into(), [payload, tag].concat().as_slice())
            .map_err(|_| "OpenSSL::Cipher::CipherError")?;
        let compressed = !matches!(
            dig(headers, &[Key::Name("c")]),
            Value::Null | Value::Bool(false)
        );
        let plain = if compressed {
            use std::io::Read;
            let mut out = Vec::new();
            flate2::read::ZlibDecoder::new(plain.as_slice())
                .read_to_end(&mut out)
                .map_err(|_| "Zlib::DataError")?;
            out
        } else {
            plain
        };
        let text = String::from_utf8_lossy(&plain).into_owned();
        Ok((text, keys(headers)))
    };
    match read() {
        Ok((text, headers)) => {
            let digest = hex(&sha2::Sha256::digest(text.as_bytes()));
            format!(
                "text={}:{} headers={headers}",
                text.chars().count(),
                &digest[..16]
            )
        }
        Err(class) => format!("text=unreadable({class})"),
    }
}

/// A row whose last field is an encrypted column, that field described (`describe_text`).
fn encrypted_row(key: &[u8; 32], line: &str, nil_text: bool) -> String {
    let mut fields: Vec<&str> = line.split('|').collect();
    let stored = fields.pop().unwrap_or("");
    let text = if nil_text && stored.is_empty() {
        "text=nil".to_string()
    } else {
        describe_text(key, stored)
    };
    let mut row = fields.join("|");
    if !fields.is_empty() {
        row.push('|');
    }
    row + &text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps_as_ruby_strftime() {
        // 2026-12-27 06:00:00.1234569 UTC
        let nanos = 1_798_351_200_123_456_900i128;
        assert_eq!(stamp(nanos), "2026-12-27 06:00:00.123456");
        assert_eq!(
            stamp(nanos - 120 * 1_000_000_000),
            "2026-12-27 05:58:00.123456"
        );
    }

    #[test]
    fn reads_iso_times() {
        assert_eq!(
            iso_to_f("2026-12-27T06:00:00.500000000Z"),
            Some(1_798_351_200.5)
        );
    }

    #[test]
    fn reads_marshal_fixnums() {
        assert_eq!(marshal_integer(b"\x04\x08i\x00"), Ok(0));
        assert_eq!(marshal_integer(b"\x04\x08i\x19"), Ok(20));
        assert_eq!(marshal_integer(b"\x04\x08i\x02\xe8\x03"), Ok(1000));
        assert_eq!(marshal_integer(b"\x04\x08i\xfa"), Ok(-1));
        assert!(marshal_integer(b"\x04\x08[").is_err());
    }

    #[test]
    fn splits_as_ruby() {
        assert_eq!(split_fields("a||b||"), vec!["a", "", "b"]);
        assert_eq!(lines("a\nb\r\nc").collect::<Vec<_>>(), vec!["a", "b", "c"]);
    }

    #[test]
    fn database_urls_name_the_database() {
        assert_eq!(
            with_path("postgres://u:p@h:5432", "x"),
            "postgres://u:p@h:5432/x"
        );
        assert_eq!(
            with_path("postgres://u:p@h:5432/old?sslmode=disable", "x"),
            "postgres://u:p@h:5432/x?sslmode=disable"
        );
    }

    #[test]
    fn writes_json_as_the_gem() {
        let value: Value = serde_json::from_str(r#"{"a":0.7,"b":[1,null,"x"],"c":{}}"#).unwrap();
        assert_eq!(to_json(&value), r#"{"a":0.7,"b":[1,null,"x"],"c":{}}"#);
        assert_eq!(
            pretty_json(&value),
            "{\n  \"a\": 0.7,\n  \"b\": [\n    1,\n    null,\n    \"x\"\n  ],\n  \"c\": {}\n}"
        );
        let small: Value = serde_json::from_str("[0.00001, 0.5]").unwrap();
        assert_eq!(json_text(&small), "[0.00001,0.5]");
        assert_eq!(inspect(&serde_json::json!(["a", "b"])), r#"["a", "b"]"#);
    }

    #[test]
    fn decrypts_what_it_encrypts() {
        let key = encryption_key();
        let stored = crate::rails_session::ArEncryption::derive_with(
            crate::rails_session::KeyDigest::Sha1,
            SECRET_KEY_BASE,
        )
        .encrypt("ما اسمك الكامل؟");
        let digest = hex(&<sha2::Sha256 as sha2::Digest>::digest(
            "ما اسمك الكامل؟".as_bytes(),
        ));
        assert_eq!(
            describe_text(&key, &stored),
            format!("text=15:{} headers=iv,at", &digest[..16])
        );
        assert_eq!(
            describe_text(&key, "nope"),
            "text=unreadable(JSON::ParserError)"
        );
    }
}
