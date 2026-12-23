//! Custom endpoint types and serializable [`StoredConfig`] packed into the OS
//! keyring via [`crate::codec`].

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::catalog::{ProbeKind, ProviderCategory, ProviderEntry, ProviderKind, catalog};
use crate::error::AuthError;
use crate::verify::validate_http_base;

/// Fixed Runvil role names configurable in `StoredConfig.roles`.
pub const VALID_ROLES: [&str; 5] = ["default", "strong", "small", "fast", "creative"];

/// Wire dialect spoken by a user-defined custom endpoint.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CustomDialect {
    /// OpenAI-compatible `POST {base_url}/chat/completions`.
    #[default]
    Openai,
    /// Anthropic Messages `POST {base_url}/messages`.
    Anthropic,
    /// Google Gemini `generateContent` / `streamGenerateContent`.
    Gemini,
}

impl CustomDialect {
    /// Lowercase dialect name (`"openai"`, `"anthropic"`, `"gemini"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Openai => "openai",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
        }
    }

    pub(crate) const fn probe_kind(self) -> ProbeKind {
        match self {
            Self::Openai => ProbeKind::OpenaiModels,
            Self::Anthropic => ProbeKind::AnthropicModels,
            Self::Gemini => ProbeKind::GeminiModels,
        }
    }
}

/// One user-defined custom inference endpoint stored inside [`StoredConfig`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CustomEndpoint {
    pub(crate) id: String,
    pub(crate) display_name: String,
    pub(crate) base_url: String,
    #[serde(default)]
    pub(crate) dialect: CustomDialect,
}

impl CustomEndpoint {
    pub(crate) fn key_env(&self) -> String {
        let upper: String = self
            .id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_uppercase()
                } else {
                    '_'
                }
            })
            .collect();
        format!("RUNVIL_CUSTOM_{upper}_API_KEY")
    }

    pub(crate) fn url_env(&self) -> String {
        let upper: String = self
            .id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_uppercase()
                } else {
                    '_'
                }
            })
            .collect();
        format!("RUNVIL_CUSTOM_{upper}_BASE_URL")
    }

    pub(crate) fn to_provider_entry(&self) -> ProviderEntry {
        ProviderEntry {
            id: self.id.clone(),
            aliases: Vec::new(),
            display_name: self.display_name.clone(),
            kind: ProviderKind::Model,
            category: ProviderCategory::Local,
            key_env: self.key_env(),
            url_env: self.url_env(),
            base_url: self.base_url.clone(),
            console_url: self.base_url.clone(),
            key_prefix: String::new(),
            probe: self.dialect.probe_kind(),
            oauth: None,
        }
    }
}

/// Complete non-key configuration serialized to JSON, compressed with
/// [`crate::codec`]'s preset dictionary, and stored under `runvil:config` in
/// the OS keyring (zero dotfiles in `$HOME`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StoredConfig {
    #[serde(default)]
    pub(crate) urls: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) custom: Vec<CustomEndpoint>,
    #[serde(default)]
    pub(crate) roles: BTreeMap<String, String>,
}

impl StoredConfig {
    pub(crate) fn is_empty(&self) -> bool {
        self.urls.is_empty() && self.custom.is_empty() && self.roles.is_empty()
    }
}

/// Validates a role name (`default`, `strong`, `small`, `fast`, `creative`).
pub(crate) fn validate_role_name(raw: &str) -> Result<&'static str, AuthError> {
    let trimmed = raw.trim();
    VALID_ROLES
        .into_iter()
        .find(|role| role.eq_ignore_ascii_case(trimmed))
        .ok_or_else(|| {
            AuthError::InvalidUrl(format!(
                "unknown model role `{trimmed}` (expected default, strong, small, fast, or creative)"
            ))
        })
}

/// Validates a custom endpoint slug (`a-z`, `0-9`, `-`, `_`).
pub(crate) fn validate_custom_id(raw: &str) -> Result<String, AuthError> {
    let id = raw.trim().to_ascii_lowercase();
    if id.is_empty() || id.len() > 48 {
        return Err(AuthError::InvalidUrl(String::from(
            "custom endpoint id must be 1..=48 characters (`a-z`, `0-9`, `-`, `_`)",
        )));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        || !id.as_bytes()[0].is_ascii_alphanumeric()
    {
        return Err(AuthError::InvalidUrl(String::from(
            "custom endpoint id must start with a letter/digit and contain only `a-z`, `0-9`, `-`, `_`",
        )));
    }
    if catalog().iter().any(|entry| {
        entry.id == id
            || entry
                .aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(&id))
    }) {
        return Err(AuthError::InvalidUrl(format!(
            "`{id}` collides with a built-in provider name; pick a distinct id such as `{id}-2`"
        )));
    }
    Ok(id)
}

/// Validates and constructs a [`CustomEndpoint`].
pub(crate) fn build_custom_endpoint(
    raw_id: &str,
    raw_display_name: &str,
    raw_base_url: &str,
    dialect: CustomDialect,
) -> Result<CustomEndpoint, AuthError> {
    let id = validate_custom_id(raw_id)?;
    let base_url = validate_http_base(raw_base_url)?;
    let trimmed_title = raw_display_name.trim();
    let display_name = if trimmed_title.is_empty() {
        id.clone()
    } else {
        trimmed_title.to_owned()
    };
    Ok(CustomEndpoint {
        id,
        display_name,
        base_url,
        dialect,
    })
}
