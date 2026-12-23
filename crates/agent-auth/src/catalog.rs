//! Declarative provider and credential catalog parsed from `providers.toml`.

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::error::AuthError;

const RAW_PROVIDERS_TOML: &str = include_str!("../../../providers.toml");

static CATALOG: OnceLock<Vec<ProviderEntry>> = OnceLock::new();

/// Functional role of a credential entry in `providers.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// Direct cloud LLM provider (`anthropic`, `gemini`, `openai`, etc.).
    Model,
    /// Direct web-search provider (`brave`).
    Search,
    /// Runvil Gateway bearer credential (`gateway`).
    Gateway,
}

/// Visual grouping category in the browser auth console.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderCategory {
    /// Frontier model providers and aggregators.
    Frontier,
    /// High-throughput and regional OpenAI-compatible providers.
    Fast,
    /// Local / self-hosted / dedicated GPU endpoints (Unsloth, RunPod, Custom).
    Local,
    /// Web search and Gateway infrastructure credentials.
    Tools,
}

/// Wire protocol used by [`crate::verify_credential`] to probe a key live.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeKind {
    /// `GET {base_url}/models` with `Authorization: Bearer <key>`.
    OpenaiModels,
    /// `GET {base_url}/models` with `x-api-key` and `anthropic-version`.
    AnthropicModels,
    /// `GET {base_url}/models` with `x-goog-api-key`.
    GeminiModels,
    /// `GET {base_url}/auth/key` with `Authorization: Bearer <key>`.
    OpenrouterKey,
    /// `GET {base_url}/web/search?q=runvil&count=1` with `x-subscription-token`.
    BraveSearch,
    /// `GET {base_url}/models` against a Runvil Gateway endpoint.
    GatewayModels,
}

/// OAuth 2.0 PKCE endpoints for 1-click browser API key minting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthPkceSpec {
    /// Browser authorization endpoint accepting `callback_url` and `code_challenge`.
    pub authorize_url: String,
    /// Token/key exchange `POST` endpoint accepting `{code, code_verifier, code_challenge_method}`.
    pub token_url: String,
}

/// Declarative metadata for one supported Runvil credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderEntry {
    /// Canonical lowercase provider identifier (`"gemini"`, `"brave"`, etc.).
    pub id: String,
    /// Alternate accepted CLI/lookup names (such as `["google"]` for `"gemini"`).
    #[serde(default)]
    pub aliases: Vec<String>,
    /// Human-readable display title.
    pub display_name: String,
    /// Functional role (`Model`, `Search`, or `Gateway`).
    pub kind: ProviderKind,
    /// UI category grouping (`Frontier`, `Fast`, or `Tools`).
    pub category: ProviderCategory,
    /// Environment variable holding the secret API key (`"GEMINI_API_KEY"`).
    pub key_env: String,
    /// Environment variable overriding `base_url` (`"GEMINI_BASE_URL"`).
    pub url_env: String,
    /// Default API root URL.
    pub base_url: String,
    /// Direct link to the provider's API-key management page.
    pub console_url: String,
    /// Expected key prefix hint shown in UI placeholders (`"AIza"`, `"sk-ant-"`).
    #[serde(default)]
    pub key_prefix: String,
    /// Live HTTP validation strategy.
    pub probe: ProbeKind,
    /// Optional OAuth PKCE browser minting configuration.
    pub oauth: Option<OAuthPkceSpec>,
}

#[derive(Debug, Deserialize)]
struct RawCatalogFile {
    provider: Vec<ProviderEntry>,
}

fn parse_embedded_catalog() -> Vec<ProviderEntry> {
    let Ok(parsed) = toml::from_str::<RawCatalogFile>(RAW_PROVIDERS_TOML) else {
        return Vec::new();
    };
    parsed.provider
}

/// Returns the complete ordered provider catalog parsed from `providers.toml`.
#[must_use]
pub fn catalog() -> &'static [ProviderEntry] {
    CATALOG.get_or_init(parse_embedded_catalog)
}

/// Resolves a provider by canonical `id`, `aliases`, or `key_env`
/// (case-insensitive).
///
/// # Errors
/// Returns [`AuthError::UnknownProvider`] when `query` matches zero entries.
pub fn find_provider(query: &str) -> Result<&'static ProviderEntry, AuthError> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err(AuthError::UnknownProvider(String::new()));
    }
    catalog()
        .iter()
        .find(|entry| {
            entry.id.eq_ignore_ascii_case(trimmed)
                || entry.key_env.eq_ignore_ascii_case(trimmed)
                || entry
                    .aliases
                    .iter()
                    .any(|alias| alias.eq_ignore_ascii_case(trimmed))
        })
        .ok_or_else(|| AuthError::UnknownProvider(trimmed.to_owned()))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use harness_client::ALL_PROVIDERS;
    use url::Url;

    use super::{ProviderKind, catalog, find_provider};

    #[test]
    fn embedded_providers_toml_matches_all_providers_and_has_unique_keys() {
        let entries = catalog();
        assert_eq!(
            entries.len(),
            18,
            "expected 16 model providers (14 cloud + unsloth + runpod) + brave + gateway"
        );

        let mut ids = BTreeSet::new();
        let mut key_envs = BTreeSet::new();
        let mut url_envs = BTreeSet::new();
        for entry in entries {
            assert!(ids.insert(entry.id.as_str()), "duplicate id {}", entry.id);
            assert!(
                key_envs.insert(entry.key_env.as_str()),
                "duplicate key_env {}",
                entry.key_env
            );
            assert!(
                url_envs.insert(entry.url_env.as_str()),
                "duplicate url_env {}",
                entry.url_env
            );
            let parsed_base = Url::parse(&entry.base_url).expect("valid base_url");
            assert!(matches!(parsed_base.scheme(), "http" | "https"));
            let parsed_console = Url::parse(&entry.console_url).expect("valid console_url");
            assert!(matches!(parsed_console.scheme(), "http" | "https"));
        }

        let model_entries: Vec<_> = entries
            .iter()
            .filter(|e| e.kind == ProviderKind::Model)
            .collect();
        assert_eq!(model_entries.len(), ALL_PROVIDERS.len() + 2);

        for spec in ALL_PROVIDERS {
            let entry = find_provider(spec.name).expect("provider present in providers.toml");
            assert_eq!(entry.id, spec.name);
            assert_eq!(entry.key_env, spec.key_env);
            assert_eq!(entry.base_url, spec.base_url);
        }

        let unsloth = find_provider("unsloth-desktop").expect("unsloth alias resolves");
        assert_eq!(unsloth.id, "unsloth");
        let runpod = find_provider("runpod").expect("runpod resolves");
        assert_eq!(runpod.key_env, "RUNPOD_API_KEY");

        let google = find_provider("google").expect("google alias resolves");
        assert_eq!(google.id, "gemini");
        let by_env = find_provider("gemini_api_key").expect("env lookup resolves");
        assert_eq!(by_env.id, "gemini");
        let openrouter = find_provider("openrouter").expect("openrouter resolves");
        assert!(openrouter.oauth.is_some());
    }
}
