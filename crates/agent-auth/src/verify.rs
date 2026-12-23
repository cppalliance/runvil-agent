//! Lightweight live HTTP credential verification across model, search, and
//! Gateway endpoints.

use std::time::Duration;

use reqwest::Client;
use serde::Serialize;
use url::Url;

use crate::catalog::{ProbeKind, ProviderEntry};
use crate::error::AuthError;
use crate::store::{non_empty_env, validate_secret};

const VERIFY_TIMEOUT: Duration = Duration::from_secs(10);
const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Result of probing an upstream provider endpoint with a candidate API key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum VerifyOutcome {
    /// Upstream accepted the credential (`2xx`).
    Valid {
        /// Short summary message.
        message: String,
    },
    /// Upstream accepted the credential (`429`), though the account is rate-limited.
    ValidRateLimited {
        /// Short summary message.
        message: String,
    },
    /// Upstream rejected the credential (`401` or `403`).
    InvalidCredentials {
        /// HTTP status code (`401` or `403`).
        http_status: u16,
        /// Sanitized upstream failure message.
        message: String,
    },
    /// Network, DNS, TLS, or upstream `5xx` error prevented verification.
    Unreachable {
        /// Sanitized transport or server message.
        message: String,
    },
}

impl VerifyOutcome {
    /// Returns `true` when the credential was accepted (`Valid` or `ValidRateLimited`).
    #[must_use]
    pub const fn is_valid(&self) -> bool {
        matches!(self, Self::Valid { .. } | Self::ValidRateLimited { .. })
    }
}

/// Probes `entry`'s upstream endpoint using `raw_secret` and optional
/// `base_url_override` (falling back to `entry.url_env` then `entry.base_url`).
///
/// # Errors
/// Returns [`AuthError`] if `raw_secret` is invalid or the base URL is malformed.
pub async fn verify_credential(
    entry: &ProviderEntry,
    raw_secret: &str,
    base_url_override: Option<&str>,
) -> Result<VerifyOutcome, AuthError> {
    let secret = validate_secret(raw_secret)?;
    let env_url = non_empty_env(&entry.url_env);
    let raw_base = base_url_override
        .filter(|val| !val.trim().is_empty())
        .or(env_url.as_deref())
        .unwrap_or(&entry.base_url);
    let base = validate_http_base(raw_base)?;

    let client = Client::builder()
        .timeout(VERIFY_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|err| AuthError::InvalidUrl(err.to_string()))?;

    let request = match entry.probe {
        ProbeKind::OpenaiModels | ProbeKind::GatewayModels => {
            client.get(format!("{base}/models")).bearer_auth(secret)
        }
        ProbeKind::OpenrouterKey => client.get(format!("{base}/auth/key")).bearer_auth(secret),
        ProbeKind::AnthropicModels => client
            .get(format!("{base}/models"))
            .header("x-api-key", secret)
            .header("anthropic-version", ANTHROPIC_VERSION),
        ProbeKind::GeminiModels => client
            .get(format!("{base}/models"))
            .header("x-goog-api-key", secret)
            .query(&[("pageSize", "1")]),
        ProbeKind::BraveSearch => client
            .get(format!("{base}/web/search"))
            .header("x-subscription-token", secret)
            .query(&[("q", "runvil"), ("count", "1")]),
    };

    let response = match request.send().await {
        Ok(resp) => resp,
        Err(err) => {
            let scrubbed = scrub_secret(&err.to_string(), secret);
            return Ok(VerifyOutcome::Unreachable {
                message: format!("could not reach {}: {scrubbed}", entry.display_name),
            });
        }
    };

    let code = response.status().as_u16();
    match code {
        200..=299 => Ok(VerifyOutcome::Valid {
            message: format!("{} accepted the API key (HTTP {code})", entry.display_name),
        }),
        429 => Ok(VerifyOutcome::ValidRateLimited {
            message: format!(
                "{} accepted the API key (HTTP 429 rate-limited)",
                entry.display_name
            ),
        }),
        401 | 403 => Ok(VerifyOutcome::InvalidCredentials {
            http_status: code,
            message: format!("{} rejected the API key (HTTP {code})", entry.display_name),
        }),
        other => Ok(VerifyOutcome::Unreachable {
            message: format!(
                "{} returned unexpected HTTP {other} during verification",
                entry.display_name
            ),
        }),
    }
}

pub(crate) fn validate_http_base(raw: &str) -> Result<String, AuthError> {
    let parsed = Url::parse(raw.trim()).map_err(|err| AuthError::InvalidUrl(err.to_string()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(AuthError::InvalidUrl(format!(
            "unsupported URL scheme `{}` (expected http or https)",
            parsed.scheme()
        )));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(AuthError::InvalidUrl(String::from(
            "endpoint URL must not contain embedded user credentials",
        )));
    }
    Ok(parsed.as_str().trim_end_matches('/').to_owned())
}

fn scrub_secret(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        return text.to_owned();
    }
    text.replace(secret, "[REDACTED]")
}
