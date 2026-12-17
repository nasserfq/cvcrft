//! `AiModel.complete` (config/initializers/ruby_llm.rb) on Amazon Bedrock, as RubyLLM 2.1.1 makes
//! it, for the AI jobs the Rust worker runs:
//!
//! - The call: `POST /model/<model id>/converse` (Converse API), the body RubyLLM renders for one
//!   system and one user text (`messages`, `system`, `inferenceConfig` with `temperature` and
//!   `maxTokens`), signed with SigV4 as `RubyLLM::Providers::Bedrock::Auth#sign_headers` signs it
//!   (service `bedrock`, `host;x-amz-content-sha256;x-amz-date`, each path segment escaped as
//!   `URI.encode_www_form_component`). The reply's text blocks joined, its `inputTokens` and
//!   `outputTokens`. Same environment: `AI_PROVIDER=bedrock`, `AI_MODEL`, `AI_STRONG_MODEL`,
//!   `AWS_REGION` (default us-east-1), `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AI_TIMEOUT`
//!   (default 120 s), and `AWS_ENDPOINT_URL_BEDROCK_RUNTIME` (a local fake in the cross-checks;
//!   the initializer passes the same to RubyLLM).
//! - Errors and retries: `RubyLLM::Transport::ErrorMiddleware`'s classes by status (and message
//!   patterns), Faraday's retry (3 more attempts for timeouts, lost connections, 429, 500,
//!   502-504, 529; 0.1 s doubling, up to 50% more at random, `Retry-After` honoured up to 30 s).
//! - `AiCircuit.call` around every model call: refused while `ai_circuit:open_until` is present in
//!   Solid Cache, a success deletes both keys, a provider failure counts in
//!   `ai_circuit:failures` (60 s) and the fifth opens the breaker for 60 s.
//! - `check:`: with `AI_STRONG_MODEL` and `JEV_API_KEY` set, TypeSafe's Jev (`POST /v1/systemone`,
//!   `JEV_API_BASE` or https://api.typesafe.ai) judges the reply with the emails and phone numbers
//!   redacted; a probability under 0.5 asks again on the strong model. Any Jev failure keeps the
//!   reply, as `AiModel.passes?` does (Rails also tells Sentry; Rust logs it).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;

use super::Failure;
use super::ses::{hex, hmac, tls_config};
use crate::effects::solid_cache::{self, Read, namespaced};
use crate::headers::civil_from_days;

/// `RubyLLM.config.max_retries`, `retry_interval`, `retry_backoff_factor`,
/// `retry_interval_randomness`, `retry_max_interval`.
const MAX_RETRIES: u32 = 3;
const RETRY_INTERVAL: f64 = 0.1;
const RETRY_RANDOMNESS: f64 = 0.5;
const RETRY_MAX_INTERVAL: f64 = 30.0;
/// `AiCircuit::FAILURE_LIMIT`, `WINDOW`, `OPEN_FOR`, `FAILURES_KEY`, `OPEN_KEY`.
const FAILURE_LIMIT: i64 = 5;
const WINDOW: Duration = Duration::from_secs(60);
pub const OPEN_FOR: i64 = 60;
const FAILURES_KEY: &str = "ai_circuit:failures";
const OPEN_KEY: &str = "ai_circuit:open_until";
/// `AiCircuit::OpenError`'s class and default message.
pub const OPEN_ERROR: &str = "AiCircuit::OpenError";
const OPEN_MESSAGE: &str = "AI provider unavailable (circuit open)";

/// One reply: `message.content` (nil when the reply had no text) and its token counts.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub content: Option<String>,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
}

struct Jev {
    base: String,
    key: String,
}

/// Bedrock as `AiModel` reaches it, with the breaker in Solid Cache.
pub struct AiModel {
    client: reqwest::Client,
    /// For ConverseStream: no total timeout; `AI_TIMEOUT` bounds each read, as Net::HTTP's
    /// `read_timeout` does.
    stream_client: reqwest::Client,
    read_timeout: Option<Duration>,
    base: String,
    host: String,
    region: String,
    access_key_id: String,
    secret_access_key: String,
    pub default_model: String,
    strong_model: Option<String>,
    jev: Option<Jev>,
    cache: PgPool,
    namespace: String,
    email: Regex,
    phone: Regex,
}

/// What Rust reproduces of an environment, or why Rails keeps the AI jobs.
impl AiModel {
    pub fn from_env(env: &impl Fn(&str) -> Option<String>, cache: PgPool) -> Result<Self, String> {
        let present = |name: &str| env(name).filter(|v| !v.trim().is_empty());
        if env("AI_PROVIDER").as_deref() != Some("bedrock") {
            return Err("AI_PROVIDER is not bedrock (Rust speaks only Bedrock)".into());
        }
        let rails_env = env("RAILS_ENV").unwrap_or_else(|| "development".into());
        if rails_env != "production" {
            // Only production keeps Rails.cache (the breaker) in Solid Cache (config/cache.yml).
            return Err(format!(
                "RAILS_ENV {rails_env}: the breaker is not in Solid Cache"
            ));
        }
        let access_key_id = present("AWS_ACCESS_KEY_ID").ok_or("no AWS_ACCESS_KEY_ID")?;
        let secret_access_key = env("AWS_SECRET_ACCESS_KEY").ok_or("no AWS_SECRET_ACCESS_KEY")?;
        if env("AWS_SESSION_TOKEN").is_some() {
            // RubyLLM is given no session token; Rust would have to leave it out the same way.
            eprintln!("worker: AWS_SESSION_TOKEN is set; Bedrock calls go without it, as Rails'");
        }
        let region = env("AWS_REGION").unwrap_or_else(|| "us-east-1".into());
        let base = present("AWS_ENDPOINT_URL_BEDROCK_RUNTIME")
            .unwrap_or_else(|| format!("https://bedrock-runtime.{region}.amazonaws.com"));
        let base = base.trim_end_matches('/').to_string();
        let host = base
            .split_once("://")
            .map(|(_, rest)| rest)
            .ok_or_else(|| format!("{base}: not a URL"))?
            .split(['/', ':'])
            .next()
            .unwrap_or_default()
            .to_string();
        let timeout = env("AI_TIMEOUT").map(|v| ruby_to_i(&v)).unwrap_or(120);
        let builder = || {
            reqwest::Client::builder()
                .use_preconfigured_tls(tls_config())
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
        };
        let read_timeout = (timeout > 0).then(|| Duration::from_secs(timeout.unsigned_abs()));
        let (mut plain, mut stream) = (builder(), builder());
        if let Some(timeout) = read_timeout {
            plain = plain.timeout(timeout).connect_timeout(timeout);
            stream = stream.connect_timeout(timeout);
        }
        let client = plain.build().map_err(|e| e.to_string())?;
        let stream_client = stream.build().map_err(|e| e.to_string())?;
        let jev = present("JEV_API_KEY").map(|key| Jev {
            base: present("JEV_API_BASE")
                .unwrap_or_else(|| "https://api.typesafe.ai".into())
                .trim_end_matches('/')
                .to_string(),
            key,
        });
        Ok(Self {
            client,
            stream_client,
            read_timeout,
            base,
            host,
            region,
            access_key_id,
            secret_access_key,
            default_model: env("AI_MODEL").unwrap_or_else(|| "gpt-4.1-mini".into()),
            strong_model: present("AI_STRONG_MODEL"),
            jev,
            cache,
            namespace: rails_env,
            email: Regex::new(r"(?-u:[\w.+-])+@(?-u:[\w-])+(?:\.(?-u:[\w-])+)+").expect("regex"),
            phone: Regex::new(
                r"(?:\+|00)(?-u:\d)(?-u:[\d\s-]){7,}(?-u:\d)|(?-u:\b)05(?-u:\d){8}(?-u:\b)",
            )
            .expect("regex"),
        })
    }

    /// `AiModel.complete(system:, user:, temperature:, max_tokens:, check:)`.
    pub async fn complete(
        &self,
        system: &str,
        user: &str,
        temperature: f64,
        max_tokens: i64,
        check: Option<&str>,
    ) -> Result<Reply, Failure> {
        let reply = self
            .ask(system, user, temperature, max_tokens, &self.default_model)
            .await?;
        let (Some(question), Some(strong)) = (check, &self.strong_model) else {
            return Ok(reply);
        };
        let output = reply.content.clone().unwrap_or_default();
        if self.passes(question, user, &output).await != Some(false) {
            return Ok(reply);
        }
        eprintln!(
            "worker: [AiModel] Jev rejected {} reply, regenerating on {strong}",
            self.default_model
        );
        self.ask(system, user, temperature, max_tokens, strong)
            .await
    }

    /// `AiModel.ask`: one model call through `AiCircuit.call`.
    async fn ask(
        &self,
        system: &str,
        user: &str,
        temperature: f64,
        max_tokens: i64,
        model: &str,
    ) -> Result<Reply, Failure> {
        if self.open().await? {
            return Err(Failure::new(OPEN_ERROR, OPEN_MESSAGE));
        }
        let body = json!({
            "messages": [{"role": "user", "content": [{"text": user}]}],
            "system": [{"text": system}],
            "inferenceConfig": {"temperature": temperature, "maxTokens": max_tokens},
        })
        .to_string();
        let path = format!("/model/{}/converse", model.replace('/', "%2F"));
        match self.post_with_retries(&path, &body, true).await {
            Ok(answer) => {
                self.record_success().await?;
                Ok(parse_converse(&answer))
            }
            Err(failure) => {
                if provider_failure(&failure.class) {
                    self.record_failure().await?;
                }
                Err(failure)
            }
        }
    }

    /// `AiModel.complete` with a block: the default model's reply streamed (ConverseStream), the
    /// character count of every chunk's text sent to `progress` (0 for a chunk without text, as
    /// `chunk.content.to_s.length`). A Jev rejection asks the strong model without streaming, as
    /// `complete` does.
    pub async fn complete_streaming(
        &self,
        system: &str,
        user: &str,
        temperature: f64,
        max_tokens: i64,
        check: Option<&str>,
        progress: &tokio::sync::mpsc::UnboundedSender<usize>,
    ) -> Result<Reply, Failure> {
        let reply = self
            .ask_streaming(system, user, temperature, max_tokens, progress)
            .await?;
        let (Some(question), Some(strong)) = (check, &self.strong_model) else {
            return Ok(reply);
        };
        let output = reply.content.clone().unwrap_or_default();
        if self.passes(question, user, &output).await != Some(false) {
            return Ok(reply);
        }
        eprintln!(
            "worker: [AiModel] Jev rejected {} reply, regenerating on {strong}",
            self.default_model
        );
        self.ask(system, user, temperature, max_tokens, strong)
            .await
    }

    /// `AiModel.ask` with a block, on the default model, through `AiCircuit.call`.
    async fn ask_streaming(
        &self,
        system: &str,
        user: &str,
        temperature: f64,
        max_tokens: i64,
        progress: &tokio::sync::mpsc::UnboundedSender<usize>,
    ) -> Result<Reply, Failure> {
        if self.open().await? {
            return Err(Failure::new(OPEN_ERROR, OPEN_MESSAGE));
        }
        let body = Self::converse_body(system, user, temperature, max_tokens);
        let path = format!(
            "/model/{}/converse-stream",
            self.default_model.replace('/', "%2F")
        );
        let mut attempt = 0;
        let outcome = loop {
            let mut started = false;
            match self.stream_once(&path, &body, progress, &mut started).await {
                Ok(reply) => break Ok(reply),
                Err((failure, retry_after)) => {
                    // Faraday::Retry's `retry_if`: never once a chunk was delivered.
                    if started || !retryable(&failure.class) || attempt >= MAX_RETRIES {
                        break Err(failure);
                    }
                    if !self.sleep_before_retry(attempt, retry_after).await {
                        break Err(failure);
                    }
                    attempt += 1;
                }
            }
        };
        match outcome {
            Ok(reply) => {
                self.record_success().await?;
                Ok(reply)
            }
            Err(failure) => {
                if provider_failure(&failure.class) {
                    self.record_failure().await?;
                }
                Err(failure)
            }
        }
    }

    fn converse_body(system: &str, user: &str, temperature: f64, max_tokens: i64) -> String {
        json!({
            "messages": [{"role": "user", "content": [{"text": user}]}],
            "system": [{"text": system}],
            "inferenceConfig": {"temperature": temperature, "maxTokens": max_tokens},
        })
        .to_string()
    }

    /// One ConverseStream request: `Converse::Streaming#stream_response`. `started` turns true
    /// with the first chunk built, after which Faraday does not retry.
    async fn stream_once(
        &self,
        path: &str,
        body: &str,
        progress: &tokio::sync::mpsc::UnboundedSender<usize>,
        started: &mut bool,
    ) -> Result<Reply, (Failure, Option<f64>)> {
        let mut request = self
            .stream_client
            .post(format!("{}{path}", self.base))
            .header("Content-Type", "application/json")
            .header("Accept", "application/vnd.amazon.eventstream");
        for (name, value) in self.sign(path, body, SystemTime::now()) {
            request = request.header(name, value);
        }
        let sent = self.within(request.body(body.to_string()).send()).await?;
        let mut answer = sent.map_err(|e| (transport_failure(&e), None))?;
        let status = answer.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(classify(Ok(answer), bedrock_error_message)
                .await
                .err()
                .unwrap_or_else(|| (error_for(status, ""), None)));
        }
        let mut decoder = EventStream::default();
        let mut text = String::new();
        let (mut input_tokens, mut output_tokens) = (None, None);
        loop {
            let chunk = self.within(answer.chunk()).await?;
            let Some(chunk) = chunk.map_err(|e| (transport_failure(&e), None))? else {
                break;
            };
            if let Some(failure) = non_eventstream_error(&chunk) {
                return Err((failure, None));
            }
            decoder.push(&chunk);
            while let Some(frame) = decoder.next().map_err(|f| (f, None))? {
                let Some(event) = decode_event(&frame) else {
                    continue;
                };
                if let Some(failure) = stream_error(&event) {
                    return Err((failure, None));
                }
                let delta = delta_text(&event);
                let (input, output) = event_tokens(&event);
                input_tokens = input.or(input_tokens);
                output_tokens = output.or(output_tokens);
                *started = true;
                let chars = delta.as_deref().map_or(0, |t| t.chars().count());
                if let Some(delta) = delta {
                    text.push_str(&delta);
                }
                let _ = progress.send(chars);
            }
        }
        Ok(Reply {
            content: (!text.is_empty()).then_some(text),
            input_tokens,
            output_tokens,
        })
    }

    /// `future` under `AI_TIMEOUT`, as one Net::HTTP read: `Faraday::TimeoutError` past it.
    async fn within<T>(
        &self,
        future: impl std::future::Future<Output = T>,
    ) -> Result<T, (Failure, Option<f64>)> {
        match self.read_timeout {
            None => Ok(future.await),
            Some(limit) => tokio::time::timeout(limit, future).await.map_err(|_| {
                (
                    Failure::new("Faraday::TimeoutError", "Net::ReadTimeout"),
                    None,
                )
            }),
        }
    }

    /// `AiModel.passes?`: Jev's verdict, or `None` when it is not configured or fails.
    async fn passes(&self, question: &str, input: &str, output: &str) -> Option<bool> {
        let jev = self.jev.as_ref()?;
        let body = json!({
            "model": "jev-latest",
            "state": {"input": self.redact(input), "output": self.redact(output)},
            "questions": {"good": {"type": "noul", "instructions": question}},
        })
        .to_string();
        let url = format!("{}/v1/systemone", jev.base);
        let mut attempt = 0;
        let answer = loop {
            let sent = self
                .client
                .post(&url)
                .header("Authorization", format!("Bearer {}", jev.key))
                .header("Content-Type", "application/json")
                .body(body.clone())
                .send()
                .await;
            let outcome = classify(sent, |_| None).await;
            match outcome {
                Ok(answer) => break answer,
                Err((failure, retry_after)) => {
                    if !retryable(&failure.class) || attempt >= MAX_RETRIES {
                        eprintln!(
                            "worker: [AiModel] Jev failed ({}: {}); the reply is kept",
                            failure.class, failure.message
                        );
                        return None;
                    }
                    if !self.sleep_before_retry(attempt, retry_after).await {
                        return None;
                    }
                    attempt += 1;
                }
            }
        };
        let probability = answer
            .get("answers")
            .and_then(|a| a.get("good"))
            .and_then(|g| g.get("noul"));
        match probability {
            Some(Value::Number(n)) => Some(n.as_f64().unwrap_or(0.0) >= 0.5),
            Some(Value::String(s)) => Some(ruby_to_f(s) >= 0.5),
            Some(Value::Null) => Some(false),
            _ => {
                eprintln!("worker: [AiModel] Jev returned an invalid judgment; the reply is kept");
                None
            }
        }
    }

    /// `AiModel.redact`: emails, then phone numbers.
    pub fn redact(&self, text: &str) -> String {
        let text = self.email.replace_all(text, "[email]");
        self.phone.replace_all(&text, "[phone]").into_owned()
    }

    /// One signed POST with Faraday's retries; the JSON answer, or the error RubyLLM raises.
    async fn post_with_retries(
        &self,
        path: &str,
        body: &str,
        signed: bool,
    ) -> Result<Value, Failure> {
        let mut attempt = 0;
        loop {
            let mut request = self
                .client
                .post(format!("{}{path}", self.base))
                .header("Content-Type", "application/json");
            if signed {
                for (name, value) in self.sign(path, body, SystemTime::now()) {
                    request = request.header(name, value);
                }
            }
            let sent = request.body(body.to_string()).send().await;
            match classify(sent, bedrock_error_message).await {
                Ok(answer) => return Ok(answer),
                Err((failure, retry_after)) => {
                    if !retryable(&failure.class) || attempt >= MAX_RETRIES {
                        return Err(failure);
                    }
                    if !self.sleep_before_retry(attempt, retry_after).await {
                        return Err(failure);
                    }
                    attempt += 1;
                }
            }
        }
    }

    /// Faraday::Retry's `calculate_sleep_amount`; false when `Retry-After` is past the cap (no
    /// retry).
    async fn sleep_before_retry(&self, attempt: u32, retry_after: Option<f64>) -> bool {
        let base = (RETRY_INTERVAL * 2f64.powi(attempt as i32)).min(RETRY_MAX_INTERVAL);
        let mut random = [0u8; 4];
        getrandom::fill(&mut random).expect("the system's random numbers");
        let fraction = f64::from(u32::from_le_bytes(random)) / f64::from(u32::MAX);
        let interval = base + fraction * RETRY_RANDOMNESS * base;
        let wait = match retry_after {
            Some(after) if after > RETRY_MAX_INTERVAL => return false,
            Some(after) if after >= interval => after,
            _ => interval,
        };
        tokio::time::sleep(Duration::from_secs_f64(wait)).await;
        true
    }

    /// `sign_headers("POST", path, body)`: the headers RubyLLM adds.
    fn sign(&self, path: &str, body: &str, now: SystemTime) -> Vec<(&'static str, String)> {
        let secs = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
        let (year, month, day) = civil_from_days(secs.div_euclid(86_400));
        let of_day = secs.rem_euclid(86_400);
        let date = format!("{year:04}{month:02}{day:02}");
        let amz_date = format!(
            "{date}T{:02}{:02}{:02}Z",
            of_day / 3600,
            of_day % 3600 / 60,
            of_day % 60
        );
        let payload_hash = hex(&Sha256::digest(body.as_bytes()));
        let signed_headers = "host;x-amz-content-sha256;x-amz-date";
        let canonical = format!(
            "POST\n{}\n\nhost:{}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n\n{signed_headers}\n{payload_hash}",
            canonical_uri(path),
            self.host,
        );
        let scope = format!("{date}/{}/bedrock/aws4_request", self.region);
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
            hex(&Sha256::digest(canonical.as_bytes()))
        );
        let key = [date.as_str(), &self.region, "bedrock", "aws4_request"]
            .iter()
            .fold(
                format!("AWS4{}", self.secret_access_key).into_bytes(),
                |key, part| hmac(&key, part.as_bytes()),
            );
        let signature = hex(&hmac(&key, to_sign.as_bytes()));
        vec![
            ("X-Amz-Date", amz_date),
            ("X-Amz-Content-Sha256", payload_hash),
            (
                "Authorization",
                format!(
                    "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
                    self.access_key_id
                ),
            ),
        ]
    }

    fn key(&self, name: &str) -> Result<String, Failure> {
        namespaced(&self.namespace, name)
            .ok_or_else(|| Failure::new("ArgumentError", "cache key too long"))
    }

    /// `AiCircuit.open?`: `Rails.cache.read(OPEN_KEY).present?` (an expired entry is deleted).
    async fn open(&self) -> Result<bool, Failure> {
        let key = self.key(OPEN_KEY)?;
        let read = solid_cache::read(&self.cache, &key, SystemTime::now())
            .await
            .map_err(Failure::pg)?;
        match read {
            Read::Missing => Ok(false),
            Read::Expired => {
                solid_cache::delete(&self.cache, &key)
                    .await
                    .map_err(Failure::pg)?;
                Ok(false)
            }
            // An integer, or a value Rust does not read: either is `present?`.
            Read::Live | Read::Unknown => Ok(true),
        }
    }

    /// `AiCircuit.record_success!`: `delete_multi([FAILURES_KEY, OPEN_KEY])`.
    async fn record_success(&self) -> Result<(), Failure> {
        for name in [FAILURES_KEY, OPEN_KEY] {
            solid_cache::delete(&self.cache, &self.key(name)?)
                .await
                .map_err(Failure::pg)?;
        }
        Ok(())
    }

    /// `AiCircuit.record_failure!`.
    async fn record_failure(&self) -> Result<(), Failure> {
        let now = SystemTime::now();
        let failures = self.key(FAILURES_KEY)?;
        let mut tx = self.cache.begin().await.map_err(Failure::pg)?;
        let count = solid_cache::increment(&mut tx, &failures, WINDOW, now)
            .await
            .map_err(Failure::pg)?;
        tx.commit().await.map_err(Failure::pg)?;
        if count.is_some() {
            solid_cache::track_writes(&self.cache, 1);
        }
        // `cache.increment(...).to_i`: an entry Rust cannot read counts as Rails would not
        // either; leave it.
        let Some(count) = count else {
            return Ok(());
        };
        if count < FAILURE_LIMIT {
            return Ok(());
        }
        solid_cache::delete(&self.cache, &failures)
            .await
            .map_err(Failure::pg)?;
        let open_until =
            now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64 + OPEN_FOR;
        let mut tx = self.cache.begin().await.map_err(Failure::pg)?;
        let opened = solid_cache::write_unless_exist(
            &mut tx,
            &self.key(OPEN_KEY)?,
            open_until,
            Duration::from_secs(OPEN_FOR.unsigned_abs()),
            now,
        )
        .await
        .map_err(Failure::pg)?;
        tx.commit().await.map_err(Failure::pg)?;
        if opened {
            solid_cache::track_writes(&self.cache, 1);
            eprintln!("worker: [AiCircuit] open for {OPEN_FOR}s after {count} provider failures");
        }
        Ok(())
    }
}

/// What `Coach::TurnJob` asks of Bedrock and Jev through RubyLLM directly (`Coach::Llm`), not
/// through `AiModel.complete`: a chat with tools streamed, structured replies, Jev judgments.
impl AiModel {
    /// `AiCircuit.open?`.
    pub(super) async fn circuit_open(&self) -> Result<bool, Failure> {
        self.open().await
    }

    /// `AiCircuit.call`'s bookkeeping after the block: a success closes the breaker, a provider
    /// failure counts.
    pub(super) async fn circuit_after(&self, outcome: Result<(), &Failure>) -> Result<(), Failure> {
        match outcome {
            Ok(()) => self.record_success().await,
            Err(failure) if provider_failure(&failure.class) => self.record_failure().await,
            Err(_) => Ok(()),
        }
    }

    /// One Converse request (`/model/<model>/converse`) with RubyLLM's retries: the answer's JSON.
    pub(super) async fn converse_json(&self, model: &str, body: &Value) -> Result<Value, Failure> {
        let path = format!("/model/{}/converse", model.replace('/', "%2F"));
        self.post_with_retries(&path, &body.to_string(), true).await
    }

    /// One ConverseStream request with RubyLLM's retries (none once a chunk arrived): every text
    /// delta sent to `text` as it arrives, the message as `StreamAccumulator` builds it.
    pub(super) async fn converse_stream(
        &self,
        model: &str,
        body: &Value,
        text: &tokio::sync::mpsc::UnboundedSender<String>,
    ) -> Result<Streamed, Failure> {
        let path = format!("/model/{}/converse-stream", model.replace('/', "%2F"));
        let body = body.to_string();
        let mut attempt = 0;
        loop {
            let mut started = false;
            let mut message = Streamed::default();
            let outcome = self
                .stream_events(&path, &body, &mut started, |event| {
                    message.add(event, text);
                })
                .await;
            match outcome {
                Ok(()) => return Ok(message),
                Err((failure, retry_after)) => {
                    if started || !retryable(&failure.class) || attempt >= MAX_RETRIES {
                        return Err(failure);
                    }
                    if !self.sleep_before_retry(attempt, retry_after).await {
                        return Err(failure);
                    }
                    attempt += 1;
                }
            }
        }
    }

    /// Whether `RubyLLM.config.typesafe_api_key` is set (`Coach::Llm.judge?`).
    pub(super) fn judge_configured(&self) -> bool {
        self.jev.is_some()
    }

    /// `RubyLLM.judge` on TypeSafe (`POST /v1/systemone`) with RubyLLM's retries: the answer's
    /// JSON, or the failure RubyLLM or Faraday would raise.
    pub(super) async fn judge(&self, body: &Value) -> Result<Value, Failure> {
        let Some(jev) = &self.jev else {
            return Err(Failure::new(
                "RubyLLM::ConfigurationError",
                "no JEV_API_KEY",
            ));
        };
        let url = format!("{}/v1/systemone", jev.base);
        let body = body.to_string();
        let mut attempt = 0;
        loop {
            let sent = self
                .client
                .post(&url)
                .header("Authorization", format!("Bearer {}", jev.key))
                .header("Content-Type", "application/json")
                .body(body.clone())
                .send()
                .await;
            match classify(sent, |_| None).await {
                Ok(answer) => return Ok(answer),
                Err((failure, retry_after)) => {
                    if !retryable(&failure.class) || attempt >= MAX_RETRIES {
                        return Err(failure);
                    }
                    if !self.sleep_before_retry(attempt, retry_after).await {
                        return Err(failure);
                    }
                    attempt += 1;
                }
            }
        }
    }

    /// One ConverseStream request: each decoded event to `on_event`. `started` turns true with
    /// the first event, after which Faraday does not retry.
    async fn stream_events(
        &self,
        path: &str,
        body: &str,
        started: &mut bool,
        mut on_event: impl FnMut(&Value),
    ) -> Result<(), (Failure, Option<f64>)> {
        let mut request = self
            .stream_client
            .post(format!("{}{path}", self.base))
            .header("Content-Type", "application/json")
            .header("Accept", "application/vnd.amazon.eventstream");
        for (name, value) in self.sign(path, body, SystemTime::now()) {
            request = request.header(name, value);
        }
        let sent = self.within(request.body(body.to_string()).send()).await?;
        let mut answer = sent.map_err(|e| (transport_failure(&e), None))?;
        let status = answer.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(classify(Ok(answer), bedrock_error_message)
                .await
                .err()
                .unwrap_or_else(|| (error_for(status, ""), None)));
        }
        let mut decoder = EventStream::default();
        loop {
            let chunk = self.within(answer.chunk()).await?;
            let Some(chunk) = chunk.map_err(|e| (transport_failure(&e), None))? else {
                return Ok(());
            };
            if let Some(failure) = non_eventstream_error(&chunk) {
                return Err((failure, None));
            }
            decoder.push(&chunk);
            while let Some(frame) = decoder.next().map_err(|f| (f, None))? {
                let Some(event) = decode_event(&frame) else {
                    continue;
                };
                if let Some(failure) = stream_error(&event) {
                    return Err((failure, None));
                }
                *started = true;
                on_event(&event);
            }
        }
    }
}

/// A streamed assistant message as `RubyLLM::Protocol::StreamAccumulator` keeps it.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Streamed {
    /// Every text delta, joined.
    pub text: String,
    pub tool_calls: Vec<StreamedToolCall>,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    /// Content blocks of provider-run tools, whose deltas are not the tool call's.
    server_blocks: Vec<i64>,
}

/// One tool call: the input as the start event gave it, or the JSON text of its deltas.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamedToolCall {
    pub id: String,
    pub name: Option<String>,
    pub input: ToolInput,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ToolInput {
    Text(String),
    Value(Value),
}

impl Streamed {
    /// `build_chunk` and `StreamAccumulator#add` for one event; its text, if any, to `text`.
    fn add(&mut self, event: &Value, text: &tokio::sync::mpsc::UnboundedSender<String>) {
        if let Some(delta) = delta_text(event) {
            self.text.push_str(&delta);
            let _ = text.send(delta);
        }
        let (input, output) = event_tokens(event);
        self.input_tokens = input.or(self.input_tokens);
        self.output_tokens = output.or(self.output_tokens);
        let index = event
            .get("contentBlockIndex")
            .or_else(|| event.pointer("/contentBlockStart/contentBlockIndex"))
            .or_else(|| event.pointer("/contentBlockDelta/contentBlockIndex"))
            .and_then(Value::as_i64);
        let start = event
            .get("contentBlockStart")
            .or_else(|| event.get("start"));
        if start.is_some_and(|s| !s.is_null() && s != &Value::Bool(false)) {
            let tool_use = event
                .pointer("/contentBlockStart/start/toolUse")
                .or_else(|| event.pointer("/start/toolUse"));
            let Some(tool_use) = tool_use.filter(|t| !t.is_null()) else {
                return;
            };
            let kind = tool_use.get("type");
            if kind.is_some_and(|k| !k.is_null() && k.as_str() != Some("tool_use")) {
                if let Some(index) = index {
                    self.server_blocks.push(index);
                }
                return;
            }
            let id = match tool_use.get("toolUseId") {
                Some(Value::String(id)) if !id.is_empty() => id.clone(),
                Some(Value::String(_)) | None | Some(Value::Null) => uuid(),
                Some(other) => other.to_string(),
            };
            let input = match tool_use.get("input") {
                None | Some(Value::Null) => ToolInput::Text(String::new()),
                Some(Value::String(s)) => ToolInput::Text(s.clone()),
                Some(Value::Object(o)) if o.is_empty() => ToolInput::Text(String::new()),
                Some(Value::Array(a)) if a.is_empty() => ToolInput::Text(String::new()),
                Some(other) => ToolInput::Value(other.clone()),
            };
            self.tool_calls.retain(|call| call.id != id);
            self.tool_calls.push(StreamedToolCall {
                id,
                name: tool_use
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                input,
            });
            return;
        }
        let delta_event = event.get("contentBlockDelta").is_some_and(|d| !d.is_null())
            || event
                .pointer("/delta/toolUse")
                .is_some_and(|d| !d.is_null());
        if !delta_event || index.is_some_and(|i| self.server_blocks.contains(&i)) {
            return;
        }
        let delta = event
            .pointer("/contentBlockDelta/delta")
            .or_else(|| event.get("delta"));
        let delta = match delta {
            Some(Value::String(s)) if !s.is_empty() => serde_json::from_str::<Value>(s).ok(),
            Some(other @ Value::Object(_)) => Some(other.clone()),
            _ => None,
        };
        let Some(input) = delta
            .as_ref()
            .and_then(|d| d.pointer("/toolUse/input"))
            .filter(|i| !i.is_null())
        else {
            return;
        };
        if let Some(call) = self.tool_calls.last_mut()
            && let ToolInput::Text(buffer) = &mut call.input
        {
            match input {
                Value::String(fragment) => buffer.push_str(fragment),
                other => buffer.push_str(&other.to_string()),
            }
        }
    }
}

/// `SecureRandom.uuid`.
fn uuid() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("the system's random numbers");
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = hex(&bytes);
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// A transport error as Faraday names it.
fn transport_failure(e: &reqwest::Error) -> Failure {
    if e.is_timeout() {
        Failure::new("Faraday::TimeoutError", e.to_string())
    } else {
        Failure::new("Faraday::ConnectionFailed", e.to_string())
    }
}

/// One AWS event stream message: its string headers and payload.
#[derive(Debug, Default)]
struct Frame {
    headers: Vec<(String, Option<String>)>,
    payload: Vec<u8>,
}

impl Frame {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .and_then(|(_, v)| v.as_deref())
    }
}

/// `Aws::EventStream::Decoder`: frames out of the bytes as they arrive (prelude: total and
/// headers length, CRC32; headers; payload; CRC32 of the whole).
#[derive(Default)]
struct EventStream {
    buffer: Vec<u8>,
}

impl EventStream {
    fn push(&mut self, bytes: &[u8]) {
        self.buffer.extend_from_slice(bytes);
    }

    fn next(&mut self) -> Result<Option<Frame>, Failure> {
        let b = &self.buffer;
        if b.len() < 12 {
            return Ok(None);
        }
        let word = |at: usize| u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
        let total = word(0) as usize;
        let headers_len = word(4) as usize;
        if crc32fast::hash(&b[..8]) != word(8) {
            return Err(Failure::new(
                "Aws::EventStream::Errors::PreludeChecksumError",
                "Prelude checksum mismatch",
            ));
        }
        if total < 16 + headers_len {
            return Err(Failure::new(
                "Aws::EventStream::Errors::PreludeChecksumError",
                "Prelude checksum mismatch",
            ));
        }
        if b.len() < total {
            return Ok(None);
        }
        if crc32fast::hash(&b[..total - 4]) != word(total - 4) {
            return Err(Failure::new(
                "Aws::EventStream::Errors::MessageChecksumError",
                "Message checksum mismatch",
            ));
        }
        let mut frame = Frame::default();
        let headers = &b[12..12 + headers_len];
        let mut at = 0;
        while at < headers.len() {
            let name_len = headers[at] as usize;
            let name =
                String::from_utf8_lossy(headers.get(at + 1..at + 1 + name_len).unwrap_or_default())
                    .into_owned();
            at += 1 + name_len;
            let Some(&kind) = headers.get(at) else { break };
            at += 1;
            let fixed = |n: usize| (None, n);
            let (value, used) = match kind {
                0 | 1 => fixed(0),
                2 => fixed(1),
                3 => fixed(2),
                4 => fixed(4),
                5 | 8 => fixed(8),
                9 => fixed(16),
                6 | 7 => {
                    let len = headers
                        .get(at..at + 2)
                        .map_or(0, |l| u16::from_be_bytes([l[0], l[1]]) as usize);
                    let bytes = headers.get(at + 2..at + 2 + len).unwrap_or_default();
                    let value = (kind == 7).then(|| String::from_utf8_lossy(bytes).into_owned());
                    (value, 2 + len)
                }
                _ => break,
            };
            at += used;
            frame.headers.push((name, value));
        }
        frame.payload = b[12 + headers_len..total - 4].to_vec();
        self.buffer.drain(..total);
        Ok(Some(frame))
    }
}

/// `decode_event`: an error frame, an exception under its type, or the event's JSON (`bytes`
/// unwrapped); `None` for a payload that is not JSON.
fn decode_event(frame: &Frame) -> Option<Value> {
    if frame.header(":message-type") == Some("error") {
        let detail: Vec<&str> = [frame.header(":error-code"), frame.header(":error-message")]
            .into_iter()
            .flatten()
            .collect();
        let mut event = json!({"type": "error"});
        if !detail.is_empty() {
            event["error"] = json!({"message": detail.join(": ")});
        }
        return Some(event);
    }
    let exception = (frame.header(":message-type") == Some("exception")).then(|| {
        frame
            .header(":exception-type")
            .unwrap_or("streamingException")
    });
    let event = serde_json::from_slice::<Value>(&frame.payload)
        .ok()
        .and_then(|outer| match outer.get("bytes") {
            Some(Value::String(bytes)) => {
                use base64::Engine as _;
                base64::engine::general_purpose::STANDARD
                    .decode(bytes)
                    .ok()
                    .and_then(|raw| serde_json::from_slice(&raw).ok())
            }
            _ => Some(outer),
        });
    match exception {
        None => event,
        Some(kind) => {
            let payload = event.unwrap_or_else(
                || json!({"message": String::from_utf8_lossy(&frame.payload).into_owned()}),
            );
            Some(json!({ kind: payload }))
        }
    }
}

/// `raise_stream_error` for an error or exception event.
fn stream_error(event: &Value) -> Option<Failure> {
    let map = event.as_object()?;
    if map.get("type").and_then(Value::as_str) == Some("error") {
        let message = event
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("Bedrock streaming error");
        return Some(error_for(500, message));
    }
    let key = map.keys().find(|k| k.ends_with("Exception"))?;
    let message = match map[key].get("message") {
        Some(Value::String(m)) => m.clone(),
        Some(Value::Null) | None => key.clone(),
        Some(other) => other.to_string(),
    };
    let status = match key.as_str() {
        "throttlingException" => 429,
        "validationException" => 400,
        "accessDeniedException" | "unrecognizedClientException" => 401,
        "serviceUnavailableException" => 503,
        _ => 500,
    };
    Some(error_for(status, &message))
}

/// `handle_non_eventstream_error_chunk`: an SSE or JSON error where frames were expected.
fn non_eventstream_error(chunk: &[u8]) -> Option<Failure> {
    let text = String::from_utf8_lossy(chunk);
    let payload = if text.starts_with("event: error") {
        text.lines()
            .find(|l| l.starts_with("data:"))?
            .trim_start_matches("data:")
            .trim()
            .to_string()
    } else if text.trim_start().starts_with('{') && text.contains("\"error\"") {
        text.into_owned()
    } else {
        return None;
    };
    let parsed: Value = serde_json::from_str(&payload).ok()?;
    let message = parsed
        .pointer("/error/message")
        .and_then(Value::as_str)
        .or_else(|| parsed.get("message").and_then(Value::as_str))
        .unwrap_or("Bedrock streaming error");
    Some(error_for(500, message))
}

/// `extract_content_delta`: the delta's `text`.
fn delta_text(event: &Value) -> Option<String> {
    let delta = event
        .pointer("/contentBlockDelta/delta")
        .or_else(|| event.get("delta"))?;
    let delta = match delta {
        Value::String(s) if !s.is_empty() => serde_json::from_str::<Value>(s).ok()?,
        other => other.clone(),
    };
    delta
        .get("text")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// `extract_input_tokens` and `extract_output_tokens` of an event.
fn event_tokens(event: &Value) -> (Option<i64>, Option<i64>) {
    let metadata = event.pointer("/metadata/usage");
    let usage = event.get("usage");
    let get = |u: Option<&Value>, k: &str| u.and_then(|u| u.get(k)).and_then(Value::as_i64);
    let input = get(metadata, "inputTokens").or_else(|| get(usage, "inputTokens"));
    let output = get(metadata, "outputTokens").or_else(|| get(usage, "outputTokens"));
    (input, output)
}

/// `AiCircuit::PROVIDER_FAILURES`.
fn provider_failure(class: &str) -> bool {
    matches!(
        class,
        "RubyLLM::RateLimitError"
            | "RubyLLM::OverloadedError"
            | "RubyLLM::ServerError"
            | "RubyLLM::ServiceUnavailableError"
            | "Faraday::TimeoutError"
            | "Faraday::ConnectionFailed"
    )
}

/// `Transport::Connection.retry_exceptions`.
fn retryable(class: &str) -> bool {
    provider_failure(class)
}

/// The answer's JSON, or the error RubyLLM raises for it and its `Retry-After` in seconds.
async fn classify(
    sent: Result<reqwest::Response, reqwest::Error>,
    message_of: impl Fn(&Value) -> Option<String>,
) -> Result<Value, (Failure, Option<f64>)> {
    let answer = match sent {
        Ok(answer) => answer,
        Err(e) if e.is_timeout() => {
            return Err((Failure::new("Faraday::TimeoutError", e.to_string()), None));
        }
        Err(e) => {
            return Err((
                Failure::new("Faraday::ConnectionFailed", e.to_string()),
                None,
            ));
        }
    };
    let status = answer.status().as_u16();
    let retry_after = answer
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<f64>().ok())
        .or_else(|| {
            answer
                .headers()
                .get("retry-after-ms")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<f64>().ok())
                .filter(|v| v.is_finite() && *v >= 0.0)
                .map(|ms| ms / 1000.0)
        });
    let text = match answer.text().await {
        Ok(text) => text,
        Err(e) if e.is_timeout() => {
            return Err((Failure::new("Faraday::TimeoutError", e.to_string()), None));
        }
        Err(e) => {
            return Err((
                Failure::new("Faraday::ConnectionFailed", e.to_string()),
                None,
            ));
        }
    };
    let body: Option<Value> = serde_json::from_str(&text).ok();
    if (200..400).contains(&status) {
        return body.ok_or_else(|| {
            (
                Failure::new("Faraday::ParsingError", "the answer is not JSON"),
                None,
            )
        });
    }
    let message = body
        .as_ref()
        .and_then(&message_of)
        .unwrap_or_else(|| text.clone());
    Err((error_for(status, &message), retry_after))
}

/// `Bedrock#parse_error`: `message`, `Message`, `error.message`, then `__type`.
fn bedrock_error_message(body: &Value) -> Option<String> {
    let text = |v: Option<&Value>| match v {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Null) | None => None,
        Some(other) => Some(other.to_string()),
    };
    text(body.get("message"))
        .or_else(|| text(body.get("Message")))
        .or_else(|| match body.get("error") {
            Some(Value::Object(e)) => {
                text(e.get("message")).or_else(|| Some(Value::Object(e.clone()).to_string()))
            }
            other => text(other),
        })
        .or_else(|| text(body.get("__type")))
}

/// `ErrorMiddleware.parse_error`: the RubyLLM error class for a status and message.
fn error_for(status: u16, message: &str) -> Failure {
    let any = |patterns: &[&str]| {
        let lower = message.to_lowercase();
        patterns.iter().any(|p| lower.contains(p))
    };
    let rate_limited = || {
        any(&[
            "rate limit",
            "per minute",
            "per hour",
            "per day",
            "quota exceeded",
            "wait before trying again",
        ])
    };
    let context = || {
        any(&[
            "context length",
            "context window",
            "maximum context",
            "too many tokens",
            "token count exceeds",
            "prompt is too long",
            "context limit",
            "reduce the length of messages",
        ]) || context_regex(message)
    };
    let auth = || {
        any(&["api key not valid", "incorrect api key"])
            || (message
                .to_lowercase()
                .contains("security token included in the request is invalid")
                || message
                    .to_lowercase()
                    .contains("security token included in the request is expired"))
    };
    let class = match status {
        400 if auth() => "RubyLLM::UnauthorizedError",
        400 if context() => "RubyLLM::ContextLengthExceededError",
        400 if rate_limited() => "RubyLLM::RateLimitError",
        400 if any(&["currently overloaded"]) => "RubyLLM::OverloadedError",
        400 if any(&["credit balance is too low"]) => "RubyLLM::PaymentRequiredError",
        400 => "RubyLLM::BadRequestError",
        401 => "RubyLLM::UnauthorizedError",
        402 => "RubyLLM::PaymentRequiredError",
        403 if auth() => "RubyLLM::UnauthorizedError",
        403 => "RubyLLM::ForbiddenError",
        413 if context() => "RubyLLM::ContextLengthExceededError",
        429 if rate_limited() => "RubyLLM::RateLimitError",
        429 if context() => "RubyLLM::ContextLengthExceededError",
        429 => "RubyLLM::RateLimitError",
        500 => "RubyLLM::ServerError",
        502..=504 => "RubyLLM::ServiceUnavailableError",
        529 => "RubyLLM::OverloadedError",
        _ => "RubyLLM::Error",
    };
    Failure::new(class, message)
}

/// The three `CONTEXT_LENGTH_PATTERNS` that are patterns, not plain text.
fn context_regex(message: &str) -> bool {
    let lower = message.to_lowercase();
    let exceeds = lower
        .find("exceed")
        .is_some_and(|at| lower[at..].contains("context size"));
    let too_large = lower.contains("request too large") || lower.contains("request was too large");
    let input_token = ["input_token", "input token", "input-token", "inputtoken"]
        .iter()
        .any(|p| lower.contains(p));
    let reduced = lower.contains("input or output token must be reduced")
        || lower.contains("input or output tokens must be reduced");
    exceeds || too_large || input_token || reduced
}

/// `parse_completion_body`: the text blocks joined (nil when none), and the usage.
fn parse_converse(answer: &Value) -> Reply {
    let mut text = String::new();
    if let Some(Value::Array(blocks)) = answer.pointer("/output/message/content") {
        for block in blocks {
            if let Some(Value::String(t)) = block.get("text") {
                text.push_str(t);
            } else if let Some(Value::Object(cited)) = block.get("citationsContent")
                && let Some(Value::Array(parts)) = cited.get("content")
            {
                for part in parts {
                    if let Some(Value::String(t)) = part.get("text") {
                        text.push_str(t);
                    }
                }
            }
        }
    }
    let usage = |name: &str| {
        answer
            .get("usage")
            .and_then(|u| u.get(name))
            .and_then(Value::as_i64)
    };
    Reply {
        content: (!text.is_empty()).then_some(text),
        input_tokens: usage("inputTokens"),
        output_tokens: usage("outputTokens"),
    }
}

/// `canonical_uri`: each segment as `URI.encode_www_form_component`, `+` as `%20`, `%7E` as `~`.
fn canonical_uri(path: &str) -> String {
    let segments: Vec<String> = path.split('/').map(form_component).collect();
    let joined = segments.join("/");
    if joined.starts_with('/') {
        joined
    } else {
        format!("/{joined}")
    }
}

fn form_component(segment: &str) -> String {
    let mut out = String::new();
    for b in segment.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push_str("%20"),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Ruby's `String#to_i` for a setting: leading digits, else 0.
pub(super) fn ruby_to_i(value: &str) -> i64 {
    let value = value.trim_start();
    let (sign, digits) = match value.strip_prefix('-') {
        Some(rest) => (-1, rest),
        None => (1, value.strip_prefix('+').unwrap_or(value)),
    };
    let end = digits
        .find(|c: char| !c.is_ascii_digit() && c != '_')
        .unwrap_or(digits.len());
    sign * digits[..end].replace('_', "").parse::<i64>().unwrap_or(0)
}

/// Ruby's `String#to_f`, for the plain decimal forms.
pub(super) fn ruby_to_f(value: &str) -> f64 {
    let value = value.trim_start();
    let end = value
        .char_indices()
        .take_while(|(i, c)| {
            c.is_ascii_digit() || *c == '.' || (*i == 0 && (*c == '-' || *c == '+'))
        })
        .count();
    value[..end].parse().unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model() -> AiModel {
        let env = |name: &str| match name {
            "AI_PROVIDER" => Some("bedrock".to_string()),
            "RAILS_ENV" => Some("production".to_string()),
            "AWS_ACCESS_KEY_ID" => Some("AKIDX".to_string()),
            "AWS_SECRET_ACCESS_KEY" => Some("secret".to_string()),
            "AI_MODEL" => Some("us.amazon.nova-lite-v1:0".to_string()),
            _ => None,
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://localhost/none")
            .unwrap();
        AiModel::from_env(&env, pool).unwrap()
    }

    #[tokio::test]
    async fn redacts_as_ai_model_does() {
        let m = model();
        assert_eq!(
            m.redact(
                "mail a.b+c@ex-ample.co.uk or call +966 50 123 4567 / 0501234567 x05012345678"
            ),
            "mail [email] or call [phone] / [phone] x05012345678"
        );
        assert_eq!(m.redact("no@tld"), "no@tld");
        assert_eq!(m.redact("00966-501-234-567"), "[phone]");
    }

    /// The signature RubyLLM's `sign_headers` gives for this request at this time (ruby_llm 2.1.1's
    /// `sign_headers` for bedrock-runtime.us-east-1.amazonaws.com, `Time.now` 2026-12-14 08:02:55 UTC).
    #[tokio::test]
    async fn signs_as_ruby_llm_does() {
        let m = model();
        let body = r#"{"messages":[{"role":"user","content":[{"text":"USER line\n"}]}],"system":[{"text":"SYS <x> & ü"}],"inferenceConfig":{"temperature":0.3,"maxTokens":8000}}"#;
        let now = UNIX_EPOCH + Duration::from_secs(1_797_235_375);
        let headers = m.sign("/model/us.amazon.nova-lite-v1:0/converse", body, now);
        assert_eq!(headers[0], ("X-Amz-Date", "20261214T080255Z".to_string()));
        assert_eq!(
            headers[1].1,
            "166277e2e69cff9c127928d6351fe864f93cd94cf87703d503d56bf3eaa89d73"
        );
        assert_eq!(
            headers[2].1,
            "AWS4-HMAC-SHA256 Credential=AKIDX/20261214/us-east-1/bedrock/aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature=6ca7a6884b4a793599452c2eec56f41bab3dc9259fde5d47071ff1cd1306d16a"
        );
    }

    #[test]
    fn escapes_the_path_as_ruby_llm_does() {
        assert_eq!(
            canonical_uri("/model/us.amazon.nova-lite-v1:0/converse"),
            "/model/us.amazon.nova-lite-v1%3A0/converse"
        );
        assert_eq!(
            canonical_uri("/model/a%2Fb/converse"),
            "/model/a%252Fb/converse"
        );
    }

    #[test]
    fn maps_errors_as_ruby_llm_does() {
        assert_eq!(
            error_for(429, "Too many requests").class,
            "RubyLLM::RateLimitError"
        );
        assert_eq!(
            error_for(400, "Rate limit exceeded").class,
            "RubyLLM::RateLimitError"
        );
        assert_eq!(
            error_for(400, "Malformed input").class,
            "RubyLLM::BadRequestError"
        );
        assert_eq!(
            error_for(
                400,
                "Input is too long for requested model; input tokens exceed"
            )
            .class,
            "RubyLLM::ContextLengthExceededError"
        );
        assert_eq!(
            error_for(
                403,
                "The security token included in the request is invalid."
            )
            .class,
            "RubyLLM::UnauthorizedError"
        );
        assert_eq!(
            error_for(503, "x").class,
            "RubyLLM::ServiceUnavailableError"
        );
        assert_eq!(error_for(500, "x").class, "RubyLLM::ServerError");
        assert_eq!(error_for(418, "x").class, "RubyLLM::Error");
        assert_eq!(
            bedrock_error_message(&json!({"message": "slow down"})),
            Some("slow down".into())
        );
    }

    #[test]
    fn reads_replies_as_ruby_llm_does() {
        let reply = parse_converse(&json!({
            "output": {"message": {"role": "assistant", "content": [{"text": "a"}, {"text": "b"}]}},
            "usage": {"inputTokens": 10, "outputTokens": 5}
        }));
        assert_eq!(reply.content.as_deref(), Some("ab"));
        assert_eq!(
            (reply.input_tokens, reply.output_tokens),
            (Some(10), Some(5))
        );
        assert_eq!(parse_converse(&json!({"output": {}})).content, None);
    }

    #[test]
    fn reads_settings_as_ruby_does() {
        assert_eq!(ruby_to_i("120"), 120);
        assert_eq!(ruby_to_i("30s"), 30);
        assert_eq!(ruby_to_i("x"), 0);
        assert!((ruby_to_f("0.75") - 0.75).abs() < 1e-9);
    }
}
