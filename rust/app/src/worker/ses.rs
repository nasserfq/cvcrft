//! `AmazonSesService#send_email` (packs/accounts/app/services/amazon_ses_service.rb): SES's
//! `SendEmail` as aws-sdk-ses 1.x calls it, the Query protocol over HTTPS, signed with SigV4.
//!
//! - settings, as the service reads them: `credentials.aws` `region` (default `us-east-1`),
//!   `access_key_id`, `secret_access_key` and `from_email` (the `Source`). Each is read from its
//!   `AWS_SES_*` variable first when that is set (`AWS_SES_ACCESS_KEY_ID` and
//!   `AWS_SES_SECRET_ACCESS_KEY` together, `AWS_SES_FROM_EMAIL`, `AWS_SES_REGION`), so Rust can
//!   send without config/credentials.yml.enc; Rails reads only the credentials. Rust takes the job
//!   only when it has keys: without them aws-sdk looks further (environment, instance profile), so
//!   the job stays with Rails;
//! - the endpoint: `https://email.<region>.amazonaws.com`, or `AWS_ENDPOINT_URL_SES`, else
//!   `AWS_ENDPOINT_URL` (aws-sdk-core reads both, unless `AWS_IGNORE_CONFIGURED_ENDPOINT_URLS` is
//!   `true`). Tests and the cross-check point it at a local sink;
//! - the request: `Action=SendEmail`, `Version=2010-12-01`, `Source`,
//!   `Destination.ToAddresses.member.1`, `Message.Subject.{Data,Charset}`,
//!   `Message.Body.Html.{Data,Charset}` and, when the text is not blank, `Message.Body.Text.*`
//!   (UTF-8), sorted by name and form-encoded as `Aws::Query::ParamList` writes them
//!   (`Seahorse::Util.uri_escape`), signed for service `ses`;
//! - timeouts and retries as aws-sdk's defaults: 15 s to connect, 60 s to read, and up to 3
//!   retries of a throttling error, a 5xx or a lost connection, waiting `2 ** n * 0.3` s;
//! - an error answer raises `Aws::SES::Errors::<Code>`: the job fails as Rails' does (Sidekiq
//!   retries it). What differs: aws-sdk's `User-Agent`, `x-amz-content-sha256` and invocation
//!   headers (not part of the email), and the error's backtrace.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

use super::Failure;
use super::email::Email;
use crate::headers::civil_from_days;

const SERVICE: &str = "ses";

/// The environment variables that set SES without the credentials file. Not `AWS_ACCESS_KEY_ID`
/// and `AWS_SECRET_ACCESS_KEY`: those are Bedrock's (config/initializers/ruby_llm.rb).
pub const ENV_ACCESS_KEY_ID: &str = "AWS_SES_ACCESS_KEY_ID";
pub const ENV_SECRET_ACCESS_KEY: &str = "AWS_SES_SECRET_ACCESS_KEY";
pub const ENV_FROM_EMAIL: &str = "AWS_SES_FROM_EMAIL";
pub const ENV_REGION: &str = "AWS_SES_REGION";
const RETRY_LIMIT: u32 = 3;

pub struct Ses {
    endpoint: String,
    host: String,
    region: String,
    access_key_id: String,
    secret_access_key: String,
    source: String,
    client: reqwest::Client,
}

impl Ses {
    /// The service as Rails' credentials and environment set it up; `Err` says why Rust leaves
    /// the mail to Rails.
    pub fn from_credentials(
        root: &Path,
        rails_env: &str,
        env: &impl Fn(&str) -> Option<String>,
    ) -> Result<Self, String> {
        let present = |value: Option<String>| value.filter(|v| !v.trim().is_empty());
        // Each setting from its `AWS_SES_*` variable when set, else from the credentials (read
        // only then, so with every variable set no RAILS_MASTER_KEY is needed).
        let setting = |var: &str, key: &str| -> Result<Option<String>, String> {
            match present(env(var)) {
                Some(value) => Ok(Some(value)),
                None => Ok(present(crate::rails_session::credentials_string(
                    root, rails_env, env, "aws", key,
                )?)),
            }
        };
        // The two keys come as a pair: both from the environment, or both from the credentials.
        let (access_key_id, secret_access_key) = match (
            present(env(ENV_ACCESS_KEY_ID)),
            present(env(ENV_SECRET_ACCESS_KEY)),
        ) {
            (Some(id), Some(secret)) => (id, secret),
            (None, None) => {
                let aws = |key: &str| {
                    crate::rails_session::credentials_string(root, rails_env, env, "aws", key)
                        .map(present)
                };
                let (Some(id), Some(secret)) = (aws("access_key_id")?, aws("secret_access_key")?)
                else {
                    return Err(format!(
                        "no SES keys: neither {ENV_ACCESS_KEY_ID} and {ENV_SECRET_ACCESS_KEY} \
                         nor credentials.aws access_key_id and secret_access_key"
                    ));
                };
                (id, secret)
            }
            _ => {
                return Err(format!(
                    "{ENV_ACCESS_KEY_ID} and {ENV_SECRET_ACCESS_KEY} must be set together"
                ));
            }
        };
        let source = setting(ENV_FROM_EMAIL, "from_email")?.ok_or_else(|| {
            format!("no SES sender: neither {ENV_FROM_EMAIL} nor credentials.aws.from_email")
        })?;
        let region = setting(ENV_REGION, "region")?.unwrap_or_else(|| "us-east-1".into());
        if !region
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(format!("credentials.aws.region {region:?}: not a region"));
        }
        let configured = env("AWS_IGNORE_CONFIGURED_ENDPOINT_URLS").as_deref() != Some("true");
        let endpoint = configured
            .then(|| env("AWS_ENDPOINT_URL_SES").or_else(|| env("AWS_ENDPOINT_URL")))
            .flatten()
            .filter(|url| !url.is_empty())
            .unwrap_or_else(|| format!("https://email.{region}.amazonaws.com"));
        let endpoint = endpoint.trim_end_matches('/').to_string();
        let (scheme_default, rest) = if let Some(rest) = endpoint.strip_prefix("https://") {
            (443, rest)
        } else if let Some(rest) = endpoint.strip_prefix("http://") {
            (80, rest)
        } else {
            return Err(format!(
                "SES endpoint {endpoint:?}: not http:// or https://"
            ));
        };
        if rest.contains('/') || rest.contains('@') || rest.is_empty() {
            return Err(format!("SES endpoint {endpoint:?}: not a plain host"));
        }
        let host = match rest.rsplit_once(':') {
            Some((host, port)) if port.parse::<u16>().ok() == Some(scheme_default) => {
                host.to_string()
            }
            _ => rest.to_string(),
        };
        let client = reqwest::Client::builder()
            .use_preconfigured_tls(tls_config())
            .no_proxy()
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            endpoint,
            host,
            region,
            access_key_id,
            secret_access_key,
            source,
            client,
        })
    }

    /// `send_email(to:, subject:, body: html, text:)`; the SES MessageId.
    pub async fn send_email(&self, to: &str, email: &Email) -> Result<String, Failure> {
        self.call(&self.body(to, email)).await
    }

    /// `AmazonSesService#send_raw(mail)`: `SendRawEmail` with the whole message
    /// (`RawMessage.Data`, base64 as the Query protocol sends a blob); the SES MessageId.
    pub async fn send_raw_email(&self, raw: &[u8]) -> Result<String, Failure> {
        use base64::Engine as _;
        let data = base64::engine::general_purpose::STANDARD.encode(raw);
        let body = query_string(vec![
            ("Action", "SendRawEmail"),
            ("Version", "2010-12-01"),
            ("RawMessage.Data", &data),
        ]);
        self.call(&body).await
    }

    /// `credentials.aws.from_email`.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// One action, with aws-sdk's retries.
    async fn call(&self, body: &str) -> Result<String, Failure> {
        let mut attempt = 0;
        loop {
            let error = match self.post(body, SystemTime::now()).await {
                Ok(message_id) => return Ok(message_id),
                Err(error) => error,
            };
            if !error.retryable || attempt >= RETRY_LIMIT {
                return Err(error.failure);
            }
            tokio::time::sleep(Duration::from_millis(300 * 2u64.pow(attempt))).await;
            attempt += 1;
        }
    }

    /// The form body: `Aws::Query::ParamList#to_s`, the params sorted by name.
    fn body(&self, to: &str, email: &Email) -> String {
        let mut params: Vec<(&str, &str)> = vec![
            ("Action", "SendEmail"),
            ("Version", "2010-12-01"),
            ("Source", &self.source),
            ("Destination.ToAddresses.member.1", to),
            ("Message.Subject.Data", &email.subject),
            ("Message.Subject.Charset", "UTF-8"),
            ("Message.Body.Html.Data", &email.html),
            ("Message.Body.Html.Charset", "UTF-8"),
        ];
        // `text.present?`
        if !email.text.chars().all(char::is_whitespace) {
            params.push(("Message.Body.Text.Data", &email.text));
            params.push(("Message.Body.Text.Charset", "UTF-8"));
        }
        query_string(params)
    }

    async fn post(&self, body: &str, now: SystemTime) -> Result<String, Attempt> {
        let content_type = "application/x-www-form-urlencoded; charset=utf-8";
        let (amz_date, authorization) = self.sign(body, content_type, now);
        let answer = self
            .client
            .post(format!("{}/", self.endpoint))
            .header("Content-Type", content_type)
            .header("Host", &self.host)
            .header("X-Amz-Date", &amz_date)
            .header("Authorization", authorization)
            .body(body.to_string())
            .send()
            .await;
        let answer = match answer {
            Ok(answer) => answer,
            Err(e) => {
                return Err(Attempt {
                    retryable: true,
                    failure: Failure::new("Seahorse::Client::NetworkingError", e.to_string()),
                });
            }
        };
        let status = answer.status().as_u16();
        let text = answer.text().await.unwrap_or_default();
        if (200..300).contains(&status) {
            return Ok(xml_text(&text, "MessageId").unwrap_or_default());
        }
        let code = xml_text(&text, "Code").unwrap_or_else(|| format!("Http{status}Error"));
        let message = xml_text(&text, "Message").unwrap_or_default();
        let retryable = status >= 500
            || matches!(
                code.as_str(),
                "Throttling"
                    | "ThrottlingException"
                    | "RequestThrottled"
                    | "TooManyRequestsException"
            );
        Err(Attempt {
            retryable,
            failure: Failure::new(&format!("Aws::SES::Errors::{code}"), message),
        })
    }

    /// SigV4: `X-Amz-Date` and `Authorization` for a POST to `/` with these headers.
    fn sign(&self, body: &str, content_type: &str, now: SystemTime) -> (String, String) {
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
        let signed_headers = "content-type;host;x-amz-date";
        let canonical = format!(
            "POST\n/\n\ncontent-type:{content_type}\nhost:{}\nx-amz-date:{amz_date}\n\n{signed_headers}\n{}",
            self.host,
            hex(&Sha256::digest(body.as_bytes()))
        );
        let scope = format!("{date}/{}/{SERVICE}/aws4_request", self.region);
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
            hex(&Sha256::digest(canonical.as_bytes()))
        );
        let key = [date.as_str(), &self.region, SERVICE, "aws4_request"]
            .iter()
            .fold(
                format!("AWS4{}", self.secret_access_key).into_bytes(),
                |key, part| hmac(&key, part.as_bytes()),
            );
        let signature = hex(&hmac(&key, to_sign.as_bytes()));
        (
            amz_date,
            format!(
                "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
                self.access_key_id
            ),
        )
    }
}

struct Attempt {
    retryable: bool,
    failure: Failure,
}

pub(super) fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("HMAC takes any key");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

pub(super) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `Seahorse::Util.uri_escape`: every byte but RFC 3986's unreserved ones as `%XX`.
fn aws_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The text of the first `<name>…</name>` in an XML answer, entities decoded.
fn xml_text(xml: &str, name: &str) -> Option<String> {
    let open = format!("<{name}>");
    let start = xml.find(&open)? + open.len();
    let end = start + xml[start..].find(&format!("</{name}>"))?;
    Some(
        xml[start..end]
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&"),
    )
}

/// TLS 1.2 and 1.3 through rustls and ring, trusting the system's CA store (`SSL_CERT_FILE`,
/// `SSL_CERT_DIR`, else the system bundle), as OpenSSL does for Net::HTTP.
pub(super) fn tls_config() -> rustls::ClientConfig {
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(cert);
    }
    // ring, not aws-lc (no cmake, no C toolchain in the image's build).
    #[allow(deprecated)]
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("ring supports TLS 1.2 and 1.3")
        .with_root_certificates(roots)
        .with_no_client_auth()
}

/// `Aws::Query::ParamList#to_s`: the params sorted by name, form-encoded.
fn query_string(mut params: Vec<(&str, &str)>) -> String {
    params.sort_by(|a, b| a.0.cmp(b.0));
    params
        .iter()
        .map(|(k, v)| format!("{}={}", aws_escape(k), aws_escape(v)))
        .collect::<Vec<_>>()
        .join("&")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ses(endpoint: &str) -> Ses {
        Ses {
            endpoint: endpoint.into(),
            host: "email.us-east-1.amazonaws.com".into(),
            region: "us-east-1".into(),
            access_key_id: "AKIDEXAMPLE".into(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".into(),
            source: "Seera <no-reply@cvcrft.com>".into(),
            client: reqwest::Client::new(),
        }
    }

    /// `AWS_SES_*` first, the credentials (rust/fixtures/credentials/plain: `aws.bucket` only)
    /// for what they leave unset.
    #[test]
    fn reads_the_settings_from_the_environment_first() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/credentials/plain");
        let vars = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == name)
                    .map(|(_, v)| v.to_string())
            }
        };
        const MASTER: (&str, &str) = ("RAILS_MASTER_KEY", "00112233445566778899aabbccddeeff");
        let ses = Ses::from_credentials(
            &fixtures,
            "production",
            &vars(&[
                MASTER,
                ("AWS_SES_ACCESS_KEY_ID", "AKIDENV"),
                ("AWS_SES_SECRET_ACCESS_KEY", "secret"),
                ("AWS_SES_FROM_EMAIL", "Seera <no-reply@example.com>"),
            ]),
        )
        .expect("set from the environment");
        assert_eq!(ses.access_key_id, "AKIDENV");
        assert_eq!(ses.secret_access_key, "secret");
        assert_eq!(ses.source, "Seera <no-reply@example.com>");
        assert_eq!(ses.region, "us-east-1");
        assert_eq!(ses.host, "email.us-east-1.amazonaws.com");
        // No credentials file at all: the environment is enough.
        let ses = Ses::from_credentials(
            Path::new("/nonexistent"),
            "production",
            &vars(&[
                ("AWS_SES_ACCESS_KEY_ID", "AKIDENV"),
                ("AWS_SES_SECRET_ACCESS_KEY", "secret"),
                ("AWS_SES_FROM_EMAIL", "a@example.com"),
                ("AWS_SES_REGION", "eu-west-1"),
            ]),
        )
        .expect("set from the environment");
        assert_eq!(ses.host, "email.eu-west-1.amazonaws.com");
        // One key alone, no sender, no keys anywhere: Rails keeps the job.
        let one = Ses::from_credentials(
            &fixtures,
            "production",
            &vars(&[MASTER, ("AWS_SES_ACCESS_KEY_ID", "AKIDENV")]),
        );
        assert!(one.err().expect("refused").contains("together"));
        let no_sender = Ses::from_credentials(
            &fixtures,
            "production",
            &vars(&[
                MASTER,
                ("AWS_SES_ACCESS_KEY_ID", "AKIDENV"),
                ("AWS_SES_SECRET_ACCESS_KEY", "secret"),
            ]),
        );
        assert!(
            no_sender
                .err()
                .expect("refused")
                .contains("AWS_SES_FROM_EMAIL")
        );
        assert!(Ses::from_credentials(&fixtures, "production", &vars(&[MASTER])).is_err());
    }

    #[test]
    fn encodes_the_query_as_aws_sdk_does() {
        let email = Email {
            subject: "رمز | Code".into(),
            html: "<p>a & b</p>".into(),
            text: "a b~".into(),
        };
        let body = ses("https://email.us-east-1.amazonaws.com").body("x+y@example.com", &email);
        assert_eq!(
            body,
            "Action=SendEmail&Destination.ToAddresses.member.1=x%2By%40example.com\
             &Message.Body.Html.Charset=UTF-8&Message.Body.Html.Data=%3Cp%3Ea%20%26%20b%3C%2Fp%3E\
             &Message.Body.Text.Charset=UTF-8&Message.Body.Text.Data=a%20b~\
             &Message.Subject.Charset=UTF-8&Message.Subject.Data=%D8%B1%D9%85%D8%B2%20%7C%20Code\
             &Source=Seera%20%3Cno-reply%40cvcrft.com%3E&Version=2010-12-01"
        );
    }

    /// AWS's SigV4 example key and date; the signature computed independently with Python's
    /// `hmac` and `hashlib` from the same canonical request.
    #[test]
    fn signs_as_sigv4() {
        let now = UNIX_EPOCH + Duration::from_secs(1_440_938_160); // 2015-08-30T12:36:00Z
        let (date, authorization) = ses("x").sign("Action=SendEmail", "text/plain", now);
        assert_eq!(date, "20150830T123600Z");
        assert!(authorization.eq(
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/ses/aws4_request, \
             SignedHeaders=content-type;host;x-amz-date, \
             Signature=1a3c9d80d50ebb283fca2cbdb5ca24572f4c7e77f6d4a3c38f64e255dee6478d"
        ));
    }

    #[test]
    fn reads_xml_answers() {
        let ok = "<SendEmailResponse><SendEmailResult><MessageId>0100-abc</MessageId></SendEmailResult></SendEmailResponse>";
        assert_eq!(xml_text(ok, "MessageId").as_deref(), Some("0100-abc"));
        let error = "<ErrorResponse><Error><Code>MessageRejected</Code><Message>Email address is not verified: a&amp;b</Message></Error></ErrorResponse>";
        assert_eq!(xml_text(error, "Code").as_deref(), Some("MessageRejected"));
        assert_eq!(
            xml_text(error, "Message").as_deref(),
            Some("Email address is not verified: a&b")
        );
    }
}
