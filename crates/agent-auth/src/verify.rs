//! Live HTTP credential verification and parallel `/models` discovery built
//! on [`runvil_client::DirectClient::fetch_models`] and
//! [`runvil_client::GatewayClient::fetch_models`].

use std::num::NonZeroU64;
use std::time::Duration;

use reqwest::Client;
use runvil_client::{
    Dialect, DirectClient, ErrorCode, GatewayClient, GatewayEndpoint, ModelInfo, SecretString,
};
use runvil_keys::{ProbeKind, ProviderEntry, ProviderKind, validate_http_base, validate_secret};
use serde::Serialize;

use crate::{CredentialStore, Error};

const VERIFY_TIMEOUT: Duration = Duration::from_secs(12);
const MAX_MODELS_BYTES: NonZeroU64 = {
    let Some(v) = NonZeroU64::new(8 * 1024 * 1024) else {
        panic!("8 MiB cap is non-zero");
    };
    v
};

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

/// Summary of one discovered upstream model returned by [`discover_models`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiscoveredModel {
    /// Full `<provider>/<model_id>` slug usable in `--model` or `--role`.
    pub slug: String,
    /// Upstream model identifier (`"claude-sonnet-4-6"`).
    pub model_id: String,
    /// Human-readable model title/description.
    pub description: String,
    /// Workload kind (`"chat"`, `"embedding"`, `"speech"`, etc.).
    pub kind: String,
    /// Context window in tokens when reported.
    pub context: Option<u32>,
    /// Maximum output tokens when reported.
    pub max_output: Option<u32>,
}

/// Result of enumerating `/models` for one configured provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProviderModels {
    /// Canonical provider id (`"anthropic"`, `"unsloth"`, `"gateway"`).
    pub provider_id: String,
    /// Human-readable provider display name.
    pub display_name: String,
    /// Discovered models sorted by `slug`.
    pub models: Vec<DiscoveredModel>,
    /// Sanitized error from preparing or querying this provider.
    pub error: Option<String>,
}

impl ProviderModels {
    fn failed(entry: ProviderEntry, message: String) -> Self {
        Self {
            provider_id: entry.id,
            display_name: entry.display_name,
            models: Vec::new(),
            error: Some(message),
        }
    }
}

/// Probes `entry` at the caller's resolved URL using [`DirectClient::fetch_models`],
/// [`GatewayClient::fetch_models`], OpenRouter `/auth/key`, or Brave Search.
///
/// # Errors
/// Returns an error for an invalid key, URL or client configuration.
pub async fn verify_credential(
    entry: &ProviderEntry,
    raw_secret: &str,
    base_url: &str,
) -> Result<VerifyOutcome, Error> {
    let secret = validate_secret(raw_secret)?;
    let base = validate_http_base(base_url)?;

    match entry.probe {
        ProbeKind::OpenrouterKey | ProbeKind::BraveSearch => {
            probe_special_http(entry, &base, secret).await
        }
        ProbeKind::GatewayModels => {
            let client =
                GatewayClient::new(GatewayEndpoint::new(&base)?, SecretString::new(secret)?)
                    .with_request_limits(VERIFY_TIMEOUT, MAX_MODELS_BYTES);
            Ok(outcome_from_models_result(
                &entry.display_name,
                client.fetch_models().await,
            ))
        }
        ProbeKind::OpenaiModels | ProbeKind::AnthropicModels | ProbeKind::GeminiModels => {
            let dialect = probe_dialect(entry.probe);
            let client = DirectClient::with_endpoint(
                &entry.id,
                dialect,
                &base,
                "probe",
                SecretString::new(secret)?,
            )?
            .with_request_limits(VERIFY_TIMEOUT, MAX_MODELS_BYTES);
            Ok(outcome_from_models_result(
                &entry.display_name,
                client.fetch_models().await,
            ))
        }
    }
}

/// Queries `/models` in parallel across configured model/gateway providers
/// (filtered optionally to `provider_filter`).
///
/// # Errors
/// Returns an error for an unknown explicit filter, a failed status listing
/// or a failed discovery task. Individual provider errors stay in the results.
pub async fn discover_models(
    store: &CredentialStore,
    provider_filter: Option<&str>,
) -> Result<Vec<ProviderModels>, Error> {
    let targets: Vec<ProviderEntry> = if let Some(filter) = provider_filter {
        let (entry, _) = store.lookup_provider(filter)?;
        vec![entry]
    } else {
        let statuses = store.list_status()?;
        let mut list = Vec::new();
        for status in statuses {
            // Custom endpoints can disappear between listing and lookup.
            let Ok((entry, _)) = store.lookup_provider(&status.id) else {
                continue;
            };
            if matches!(entry.kind, ProviderKind::Model | ProviderKind::Gateway) {
                list.push(entry);
            }
        }
        list
    };

    let mut out = Vec::new();
    let mut tasks = tokio::task::JoinSet::new();
    for entry in targets {
        let (base_url, resolved_secret) = match discovery_inputs(store, &entry) {
            Ok(inputs) => inputs,
            Err(err) => {
                out.push(ProviderModels::failed(entry, err.prose));
                continue;
            }
        };
        let allow_keyless_gw = entry.kind == ProviderKind::Gateway
            && resolved_secret.is_none()
            && GatewayEndpoint::new(&base_url).is_ok_and(|ep| ep.is_loopback());
        if resolved_secret.is_none() && !allow_keyless_gw {
            if provider_filter.is_some() {
                let message = format!("`{}` is not configured yet", entry.key_env);
                out.push(ProviderModels::failed(entry, message));
            }
            continue;
        }
        tasks.spawn(fetch_provider_models(entry, base_url, resolved_secret));
    }

    while let Some(joined) = tasks.join_next().await {
        out.push(
            joined.map_err(|_| {
                Error::from_text(ErrorCode::Internal, "model discovery task failed")
            })?,
        );
    }
    out.sort_by(|a, b| a.provider_id.cmp(&b.provider_id));
    Ok(out)
}

fn discovery_inputs(
    store: &CredentialStore,
    entry: &ProviderEntry,
) -> Result<(String, Option<SecretString>), Error> {
    let secret = match store.resolve_entry(entry)? {
        Some((value, _)) => Some(SecretString::new(validate_secret(&value)?)?),
        None => None,
    };
    Ok((store.effective_base_url(entry)?, secret))
}

async fn fetch_provider_models(
    entry: ProviderEntry,
    base_url: String,
    secret_opt: Option<SecretString>,
) -> ProviderModels {
    let result = match entry.kind {
        ProviderKind::Gateway => match GatewayEndpoint::new(&base_url) {
            Ok(ep) => {
                let client = match secret_opt {
                    Some(sec) => GatewayClient::new(ep, sec),
                    None => GatewayClient::keyless(ep),
                }
                .with_request_limits(VERIFY_TIMEOUT, MAX_MODELS_BYTES);
                client.fetch_models().await
            }
            Err(err) => Err(err),
        },
        ProviderKind::Model => {
            let dialect = probe_dialect(entry.probe);
            match secret_opt {
                Some(sec) => {
                    match DirectClient::with_endpoint(&entry.id, dialect, &base_url, "probe", sec) {
                        Ok(client) => {
                            client
                                .with_request_limits(VERIFY_TIMEOUT, MAX_MODELS_BYTES)
                                .fetch_models()
                                .await
                        }
                        Err(err) => Err(err),
                    }
                }
                None => return ProviderModels::failed(entry, String::from("missing API key")),
            }
        }
        ProviderKind::Search => {
            return ProviderModels {
                provider_id: entry.id,
                display_name: entry.display_name,
                models: Vec::new(),
                error: None,
            };
        }
    };

    match result {
        Ok(infos) => {
            let mut models: Vec<DiscoveredModel> = infos
                .into_iter()
                .map(|info| to_discovered(&entry.id, info))
                .collect();
            models.sort_by(|a, b| a.slug.cmp(&b.slug));
            ProviderModels {
                provider_id: entry.id,
                display_name: entry.display_name,
                models,
                error: None,
            }
        }
        Err(err) => ProviderModels::failed(entry, err.message),
    }
}

fn to_discovered(provider_id: &str, info: ModelInfo) -> DiscoveredModel {
    let model_id = info.id().name().to_owned();
    let slug = if provider_id == "gateway" {
        model_id.clone()
    } else {
        format!("{provider_id}/{model_id}")
    };
    let kind = info
        .kind
        .map_or_else(|| String::from("chat"), |k| k.as_str().to_owned());
    DiscoveredModel {
        slug,
        model_id,
        description: info.description,
        kind,
        context: info.context.map(std::num::NonZeroU32::get),
        max_output: info.max_output.map(std::num::NonZeroU32::get),
    }
}

const fn probe_dialect(probe: ProbeKind) -> Dialect {
    match probe {
        ProbeKind::AnthropicModels => Dialect::Anthropic,
        ProbeKind::GeminiModels => Dialect::Gemini,
        ProbeKind::OpenaiModels
        | ProbeKind::OpenrouterKey
        | ProbeKind::BraveSearch
        | ProbeKind::GatewayModels => Dialect::OpenAi,
    }
}

fn outcome_from_models_result(
    display_name: &str,
    res: Result<Vec<ModelInfo>, Error>,
) -> VerifyOutcome {
    match res {
        Ok(list) => VerifyOutcome::Valid {
            message: format!(
                "{display_name} accepted the API key ({} model(s) listed)",
                list.len()
            ),
        },
        Err(err)
            if err.code == ErrorCode::Unavailable
                && err.message.contains("did not accept the credentials") =>
        {
            let code = if err.message.contains("status 403") {
                403
            } else {
                401
            };
            VerifyOutcome::InvalidCredentials {
                http_status: code,
                message: format!("{display_name} rejected the API key (HTTP {code})"),
            }
        }
        Err(err) if matches!(err.code, ErrorCode::RateLimited | ErrorCode::QuotaExhausted) => {
            VerifyOutcome::ValidRateLimited {
                message: format!("{display_name} accepted the API key (HTTP 429 rate-limited)"),
            }
        }
        Err(err) => VerifyOutcome::Unreachable {
            message: format!("could not verify {display_name}: {}", err.message),
        },
    }
}

async fn probe_special_http(
    entry: &ProviderEntry,
    base: &str,
    secret: &str,
) -> Result<VerifyOutcome, Error> {
    let client = Client::builder()
        .timeout(VERIFY_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| {
            Error::from_text(
                ErrorCode::Transport,
                "could not create the credential verification client",
            )
        })?;

    let req = if entry.probe == ProbeKind::OpenrouterKey {
        client.get(format!("{base}/auth/key")).bearer_auth(secret)
    } else {
        client
            .get(format!("{base}/web/search"))
            .header("x-subscription-token", secret)
            .query(&[("q", "runvil"), ("count", "1")])
    };

    let response = match req.send().await {
        Ok(resp) => resp,
        Err(err) => {
            let scrubbed = err.without_url().to_string().replace(secret, "[REDACTED]");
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
