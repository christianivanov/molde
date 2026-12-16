//! A small client for the Anthropic Messages API (raw HTTP: there is no official Rust SDK).

use std::fmt;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::Value;

use super::price::Usage;

/// Where requests go unless `ANTHROPIC_BASE_URL` or `ApiAgent::with_base_url` says otherwise.
pub const ANTHROPIC_API_URL: &str = "https://api.anthropic.com";
/// The `anthropic-version` header molde sends.
pub const API_VERSION: &str = "2026-10-21";

/// The longest one request may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(600);
/// Retries of a request the API could not serve (429, 5xx, 529, a dropped connection).
const RETRIES: u32 = 2;
/// The longest molde waits before a retry.
const MAX_BACKOFF: Duration = Duration::from_secs(60);

/// What molde authenticates to the API with. Never printed.
#[derive(Clone, PartialEq, Eq)]
pub enum ApiCredential {
    /// `ANTHROPIC_API_KEY`, sent as `x-api-key`.
    Key(String),
    /// `ANTHROPIC_AUTH_TOKEN`, sent as a bearer token.
    Bearer(String),
}

impl ApiCredential {
    /// From molde's environment: `ANTHROPIC_API_KEY` first, then `ANTHROPIC_AUTH_TOKEN`.
    pub fn from_env() -> Option<Self> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    pub(crate) fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let get = |name: &str| lookup(name).filter(|v| !v.trim().is_empty());
        get("ANTHROPIC_API_KEY")
            .map(ApiCredential::Key)
            .or_else(|| get("ANTHROPIC_AUTH_TOKEN").map(ApiCredential::Bearer))
    }

    fn header(&self) -> (&'static str, String) {
        match self {
            ApiCredential::Key(key) => ("x-api-key", key.clone()),
            ApiCredential::Bearer(token) => ("authorization", format!("Bearer {token}")),
        }
    }
}

impl fmt::Debug for ApiCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self {
            ApiCredential::Key(_) => "Key",
            ApiCredential::Bearer(_) => "Bearer",
        };
        write!(f, "ApiCredential::{kind}(<redacted>)")
    }
}

/// The parts of a response molde reads. `content` is kept as sent, to go back unchanged in the
/// next request (thinking blocks must not be edited).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct Response {
    pub content: Value,
    #[serde(default)]
    pub stop_reason: Option<String>,
    #[serde(default)]
    pub usage: Usage,
    #[serde(default)]
    pub model: String,
}

/// Why a request failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ApiError {
    /// 401 or 403: the credential was refused.
    Auth { status: u16, message: String },
    /// Another 4xx: the request itself is wrong.
    Rejected { status: u16, message: String },
    /// The API could not serve it, after the retries.
    Unavailable(String),
    /// The rebuild's time ran out before an answer came.
    OutOfTime,
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ApiError::Auth { status, message } => {
                write!(
                    f,
                    "the API refused the credential (HTTP {status}): {message}"
                )
            }
            ApiError::Rejected { status, message } => {
                write!(f, "the API rejected the request (HTTP {status}): {message}")
            }
            ApiError::Unavailable(message) => write!(f, "the API is unavailable: {message}"),
            ApiError::OutOfTime => f.write_str("out of time waiting for the API"),
        }
    }
}

#[derive(Debug)]
pub(crate) struct Client {
    agent: ureq::Agent,
    url: String,
    credential: ApiCredential,
}

impl Client {
    pub fn new(base: &str, credential: ApiCredential) -> Self {
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .user_agent(concat!("molde/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        Self {
            agent,
            url: format!("{}/v1/messages", base.trim_end_matches('/')),
            credential,
        }
    }

    /// Sends a Messages request, retrying what can be retried, and gives up at `deadline`.
    pub fn send(&self, body: &Value, deadline: Instant) -> Result<Response, ApiError> {
        let body = body.to_string();
        let mut attempt = 0;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(ApiError::OutOfTime);
            }
            let (retry, wait) = match self.post(&body, left.min(REQUEST_TIMEOUT)) {
                Attempt::Done(response) => return Ok(response),
                Attempt::Failed(error) => return Err(error),
                Attempt::Retry(error, after) => (error, after),
            };
            attempt += 1;
            let wait = wait
                .unwrap_or(Duration::from_secs(1 << attempt))
                .min(MAX_BACKOFF);
            if attempt > RETRIES || Instant::now() + wait >= deadline {
                return Err(retry);
            }
            std::thread::sleep(wait);
        }
    }

    fn post(&self, body: &str, timeout: Duration) -> Attempt {
        let (name, value) = self.credential.header();
        let sent = self
            .agent
            .post(&self.url)
            .config()
            .timeout_global(Some(timeout))
            .build()
            .header(name, value)
            .header("anthropic-version", API_VERSION)
            .header("content-type", "application/json")
            .send(body);
        let mut response = match sent {
            Ok(response) => response,
            Err(ureq::Error::Timeout(_)) => return Attempt::Failed(ApiError::OutOfTime),
            Err(error) => return Attempt::Retry(ApiError::Unavailable(error.to_string()), None),
        };
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(Duration::from_secs);
        let text = match response.body_mut().read_to_string() {
            Ok(text) => text,
            Err(error) => return Attempt::Retry(ApiError::Unavailable(error.to_string()), None),
        };
        match status {
            200 => match serde_json::from_str::<Response>(&text) {
                Ok(response) => Attempt::Done(response),
                Err(error) => Attempt::Failed(ApiError::Unavailable(format!(
                    "unreadable response: {error}"
                ))),
            },
            401 | 403 => Attempt::Failed(ApiError::Auth {
                status,
                message: error_message(&text),
            }),
            408 | 409 | 429 | 500..=599 => Attempt::Retry(
                ApiError::Unavailable(format!("HTTP {status}: {}", error_message(&text))),
                retry_after,
            ),
            _ => Attempt::Failed(ApiError::Rejected {
                status,
                message: error_message(&text),
            }),
        }
    }
}

enum Attempt {
    Done(Response),
    Failed(ApiError),
    Retry(ApiError, Option<Duration>),
}

/// The message in an API error body, or the start of the body.
fn error_message(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            v.pointer("/error/message")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| body.chars().take(200).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_come_from_the_environment_and_are_not_printed() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| (*v).to_owned())
            }
        };
        assert_eq!(
            ApiCredential::from_lookup(env(&[
                ("ANTHROPIC_AUTH_TOKEN", "token"),
                ("ANTHROPIC_API_KEY", "key")
            ])),
            Some(ApiCredential::Key("key".into()))
        );
        assert_eq!(
            ApiCredential::from_lookup(env(&[
                ("ANTHROPIC_AUTH_TOKEN", "token"),
                ("ANTHROPIC_API_KEY", "")
            ])),
            Some(ApiCredential::Bearer("token".into()))
        );
        // A Claude Code subscription token is not an API credential.
        assert_eq!(
            ApiCredential::from_lookup(env(&[("CLAUDE_CODE_OAUTH_TOKEN", "t")])),
            None
        );
        let shown = format!("{:?}", ApiCredential::Key("sk-ant-secret".into()));
        assert!(!shown.contains("secret"), "{shown}");
        assert_eq!(
            ApiCredential::Bearer("t".into()).header(),
            ("authorization", "Bearer t".into())
        );
    }

    #[test]
    fn error_messages_are_read_from_the_body() {
        let body = r#"{"type":"error","error":{"type":"invalid_request_error","message":"model: not found"}}"#;
        assert_eq!(error_message(body), "model: not found");
        assert_eq!(error_message("Bad Gateway"), "Bad Gateway");
    }
}
