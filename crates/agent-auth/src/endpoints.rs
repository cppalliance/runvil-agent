//! Persistent non-secret endpoint configuration (`endpoints.toml`): per-provider
//! custom base URLs (for RunPod, Unsloth ports, regional mirrors) and multiple
//! user-defined custom endpoints (`--model <custom_id>/<model>`).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::catalog::{ProbeKind, ProviderCategory, ProviderEntry, ProviderKind, catalog};
use crate::error::AuthError;
use crate::vault::{fill_random, hex_encode};
use crate::verify::validate_http_base;

const ENDPOINTS_FILE_NAME: &str = "endpoints.toml";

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

/// One user-defined custom inference endpoint stored in `endpoints.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomEndpoint {
    /// Lowercase slug used in `--model <id>/<model>` (for example `"runpod-qwen"`).
    pub id: String,
    /// Human-readable label shown in the console.
    pub display_name: String,
    /// Validated HTTP(S) API root URL.
    pub base_url: String,
    /// Wire dialect (`openai`, `anthropic`, or `gemini`).
    #[serde(default)]
    pub dialect: CustomDialect,
}

impl CustomEndpoint {
    /// Keyring account / synthesized env var identifier for this custom endpoint.
    #[must_use]
    pub fn key_env(&self) -> String {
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

    /// Base URL override env var identifier for this custom endpoint.
    #[must_use]
    pub fn url_env(&self) -> String {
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

    /// Converts this custom endpoint into a [`ProviderEntry`] so status,
    /// keyring storage, and live HTTP verification treat it uniformly.
    #[must_use]
    pub fn to_provider_entry(&self) -> ProviderEntry {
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct EndpointsDocument {
    #[serde(default)]
    pub(crate) urls: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) custom: Vec<CustomEndpoint>,
}

impl EndpointsDocument {
    pub(crate) fn load(dir: &Path) -> Result<Self, AuthError> {
        let path = dir.join(ENDPOINTS_FILE_NAME);
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(&path)?;
        toml::from_str::<Self>(&raw)
            .map_err(|err| AuthError::InvalidUrl(format!("{}: {err}", path.display())))
    }

    pub(crate) fn save(&self, dir: &Path) -> Result<(), AuthError> {
        fs::create_dir_all(dir)?;
        let path = dir.join(ENDPOINTS_FILE_NAME);
        let mut out = String::from(
            "# Runvil custom endpoints and saved Base URL overrides.\n# Managed by `runvil login` / `runvil auth`.\n",
        );
        if !self.urls.is_empty() {
            let _ = writeln!(out, "\n[urls]");
            for (k, v) in &self.urls {
                let _ = writeln!(out, "{k:?} = {v:?}");
            }
        }
        for item in &self.custom {
            let _ = writeln!(out, "\n[[custom]]");
            let _ = writeln!(out, "id = {:?}", item.id);
            let _ = writeln!(out, "display_name = {:?}", item.display_name);
            let _ = writeln!(out, "base_url = {:?}", item.base_url);
            let _ = writeln!(out, "dialect = {:?}", item.dialect.as_str());
        }

        let mut suffix = [0_u8; 8];
        fill_random(&mut suffix)?;
        let tmp: PathBuf = dir.join(format!(
            "{ENDPOINTS_FILE_NAME}.{}.rv-tmp",
            hex_encode(&suffix)
        ));
        let mut file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        file.write_all(out.as_bytes())?;
        file.sync_all()?;
        drop(file);
        if let Err(err) = fs::rename(&tmp, &path) {
            let _ = fs::remove_file(&tmp);
            return Err(AuthError::Io(err));
        }
        Ok(())
    }
}

/// Validates a custom endpoint slug (`a-z`, `0-9`, `-`, `_`, non-colliding with
/// built-in providers or reserved subcommands).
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
