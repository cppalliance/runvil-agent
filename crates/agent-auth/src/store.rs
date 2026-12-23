//! Cross-platform credential store layering environment variables, native OS
//! keyrings (Windows Credential Manager, macOS Keychain, Linux Secret Service),
//! an encrypted local fallback vault, and a `[major, minor]` preset-dictionary
//! raw-DEFLATE binary config entry (`runvil:config`) storing role bindings,
//! custom endpoints, and Base URL overrides with zero files in `$HOME`.

use std::collections::BTreeMap;
use std::env;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use keyring_core::{Entry, Error as KeyringError};
use serde::Serialize;

use crate::catalog::{ProviderCategory, ProviderEntry, ProviderKind, catalog, find_provider};
use crate::codec::{WINCRED_BLOB_CAP, decode_config, encode_config};
use crate::endpoints::{CustomDialect, StoredConfig, build_custom_endpoint, validate_role_name};
use crate::error::AuthError;
use crate::vault::Vault;
use crate::verify::validate_http_base;

const KEYRING_SERVICE: &str = "runvil";
const CONFIG_ACCOUNT: &str = "config";
const MAX_SECRET_CHARS: usize = 2048;

/// Environment variable overriding the default credential vault directory and
/// isolating test runs from the host OS keyring.
pub const CREDENTIALS_DIR_ENV: &str = "RUNVIL_CREDENTIALS_DIR";

/// Active persistent storage backend backing [`CredentialStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageKind {
    /// Windows Credential Manager (`CredWriteW` / `CredReadW`).
    WindowsCredentialManager,
    /// macOS login Keychain (`SecItem*`).
    MacosKeychain,
    /// Linux D-Bus Secret Service (GNOME Keyring / KDE KWallet).
    LinuxSecretService,
    /// Owner-only AES-256-GCM local vault (`credentials.vault.toml`).
    EncryptedVault,
    /// Ephemeral in-memory map (unit tests).
    Memory,
}

impl StorageKind {
    /// Human-readable label shown in `runvil auth status` and the browser UI.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::WindowsCredentialManager => "Windows Credential Manager",
            Self::MacosKeychain => "macOS Keychain",
            Self::LinuxSecretService => "Linux Secret Service",
            Self::EncryptedVault => "Encrypted Vault (~/.runvil)",
            Self::Memory => "In-Memory Store",
        }
    }
}

/// Origin of an active credential value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialSource {
    /// Set in the current process environment (`key_env`).
    Env,
    /// Stored in the native OS keyring.
    Keyring,
    /// Stored in the AES-256-GCM local vault.
    Vault,
    /// Stored in an ephemeral test map.
    Memory,
    /// Not configured anywhere.
    Unset,
}

/// Write-only status snapshot for one built-in or custom provider (`<= 12` fields).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CredentialStatus {
    /// Canonical provider id (`"gemini"`, `"unsloth"`, `"my-runpod-1"`).
    pub id: String,
    /// Human-readable provider title.
    pub display_name: String,
    /// Environment variable name (`"GEMINI_API_KEY"`).
    pub key_env: String,
    /// Base URL override environment variable (`"GEMINI_BASE_URL"`).
    pub url_env: String,
    /// Effective base URL (`url_env` -> saved custom URL -> default `base_url`).
    pub effective_base_url: String,
    /// Provider API-key console URL.
    pub console_url: String,
    /// Key prefix hint (`"AIza"`, `"sk-unsloth-"`).
    pub key_prefix: String,
    /// UI category slug (`"frontier"`, `"fast"`, `"local"`, `"tools"`).
    pub category: String,
    /// Active credential source (`env`, `keyring`, `vault`, `unset`).
    pub source: CredentialSource,
    /// Masked secret preview (`Some("AIz…9f3Q")`) when configured, else `None`.
    pub hint: Option<String>,
    /// Whether 1-click browser OAuth PKCE minting is available.
    pub supports_oauth: bool,
    /// True when this entry is a user-added custom endpoint.
    pub is_custom: bool,
}

/// Descriptor for one custom or extra direct-model provider (`unsloth`,
/// `runpod`, or user-added custom endpoints) passed into `agent-host`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtraDirectEndpoint {
    /// Provider prefix in `--model <id>/<model>`.
    pub id: String,
    /// Wire dialect (`"openai"`, `"anthropic"`, `"gemini"`).
    pub dialect: &'static str,
    /// Effective base URL.
    pub base_url: String,
    /// Associated API key environment / keyring identifier.
    pub key_env: String,
}

/// Resolved secret strings, URL overrides, custom endpoints, and role bindings
/// ready for `agent-host`.
#[derive(Clone, Default)]
pub struct ResolvedSecrets {
    /// Resolved direct-provider keys keyed by `key_env` (`"GEMINI_API_KEY"`).
    pub provider_keys: BTreeMap<String, String>,
    /// Resolved direct-provider base URL overrides keyed by canonical provider `id`.
    pub provider_urls: BTreeMap<String, String>,
    /// Extra direct endpoints (`unsloth`, `runpod`, and user-added custom endpoints).
    pub extra_endpoints: Vec<ExtraDirectEndpoint>,
    /// Stored role bindings (`role_name -> <provider>/<model>`).
    pub role_models: BTreeMap<String, String>,
    /// Stored `BRAVE_API_KEY` when absent from CLI/env.
    pub brave_key: Option<String>,
    /// Stored custom `RUNVIL_GATEWAY_URL` override when configured in the store.
    pub gateway_url: Option<String>,
    /// Stored `RUNVIL_GATEWAY_API_KEY` when absent from CLI/env.
    pub gateway_key: Option<String>,
}

impl fmt::Debug for ResolvedSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedSecrets")
            .field("provider_keys_count", &self.provider_keys.len())
            .field("provider_urls", &self.provider_urls)
            .field("extra_endpoints_count", &self.extra_endpoints.len())
            .field("role_models", &self.role_models)
            .field("has_brave_key", &self.brave_key.is_some())
            .field("gateway_url", &self.gateway_url)
            .field("has_gateway_key", &self.gateway_key.is_some())
            .finish()
    }
}

#[derive(Default)]
struct MemoryState {
    secrets: BTreeMap<String, String>,
    config_blob: Option<Vec<u8>>,
}

#[derive(Clone)]
enum Backend {
    Native {
        kind: StorageKind,
        store: Arc<keyring_core::CredentialStore>,
        vault: Vault,
    },
    VaultOnly(Vault),
    Memory(Arc<RwLock<MemoryState>>),
}

/// Cross-platform credential manager resolving env vars, OS keyring entries,
/// encrypted vault fallbacks, and dictionary-compressed `runvil:config` blobs.
#[derive(Clone)]
pub struct CredentialStore {
    backend: Backend,
}

impl fmt::Debug for CredentialStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialStore")
            .field("storage_kind", &self.storage_kind())
            .finish()
    }
}

impl CredentialStore {
    /// Opens the platform credential store, using `RUNVIL_CREDENTIALS_DIR`
    /// (vault-only mode) when set, or native OS keyring with `<home>/.runvil`
    /// encrypted vault fallback otherwise.
    #[must_use]
    pub fn open_default() -> Self {
        if let Some(override_dir) = non_empty_env(CREDENTIALS_DIR_ENV) {
            return Self::open_vault_only(PathBuf::from(override_dir));
        }
        let vault = Vault::new(default_runvil_dir());
        if let Some((kind, store)) = init_platform_keyring() {
            Self {
                backend: Backend::Native { kind, store, vault },
            }
        } else {
            Self {
                backend: Backend::VaultOnly(vault),
            }
        }
    }

    /// Opens a vault-only store rooted at `dir` without touching the OS keyring.
    #[must_use]
    pub fn open_vault_only(dir: PathBuf) -> Self {
        Self {
            backend: Backend::VaultOnly(Vault::new(dir)),
        }
    }

    /// Creates an isolated in-memory credential store for unit tests.
    #[must_use]
    pub fn in_memory() -> Self {
        Self {
            backend: Backend::Memory(Arc::new(RwLock::new(MemoryState::default()))),
        }
    }

    /// Primary persistent storage backend currently active.
    #[must_use]
    pub fn storage_kind(&self) -> StorageKind {
        match &self.backend {
            Backend::Native { kind, .. } => *kind,
            Backend::VaultOnly(_) => StorageKind::EncryptedVault,
            Backend::Memory(_) => StorageKind::Memory,
        }
    }

    /// Resolves a built-in or user-defined custom [`ProviderEntry`] by `id`,
    /// alias, or `key_env`.
    ///
    /// # Errors
    /// Returns [`AuthError::UnknownProvider`] when `query` matches nothing.
    pub fn lookup_provider(&self, query: &str) -> Result<(ProviderEntry, bool), AuthError> {
        if let Ok(entry) = find_provider(query) {
            return Ok((entry.clone(), false));
        }
        let trimmed = query.trim();
        let cfg = self.load_config()?;
        for custom in &cfg.custom {
            let entry = custom.to_provider_entry();
            if entry.id.eq_ignore_ascii_case(trimmed) || entry.key_env.eq_ignore_ascii_case(trimmed)
            {
                return Ok((entry, true));
            }
        }
        Err(AuthError::UnknownProvider(trimmed.to_owned()))
    }

    /// Validates and stores a secret for a built-in or custom provider.
    ///
    /// # Errors
    /// Returns [`AuthError`] on invalid provider, secret, or storage failure.
    pub fn set(&self, provider_or_env: &str, raw_secret: &str) -> Result<StorageKind, AuthError> {
        let (entry, _) = self.lookup_provider(provider_or_env)?;
        let cleaned = validate_secret(raw_secret)?;
        self.write_stored(&entry.key_env, cleaned)
    }

    /// Saves or clears (`None` / `""`) a persistent custom `base_url` override.
    ///
    /// # Errors
    /// Returns [`AuthError`] if `provider_or_env` is unknown or `raw_url` is invalid.
    pub fn set_base_url(
        &self,
        provider_or_env: &str,
        raw_url: Option<&str>,
    ) -> Result<(), AuthError> {
        let (entry, is_custom) = self.lookup_provider(provider_or_env)?;
        let mut cfg = self.load_config()?;
        match raw_url.map(str::trim).filter(|u| !u.is_empty()) {
            Some(url) => {
                let valid = validate_http_base(url)?;
                if is_custom {
                    if let Some(c) = cfg.custom.iter_mut().find(|c| c.id == entry.id) {
                        c.base_url = valid;
                    }
                } else if valid == entry.base_url {
                    cfg.urls.remove(&entry.id);
                } else {
                    cfg.urls.insert(entry.id, valid);
                }
            }
            None => {
                if !is_custom {
                    cfg.urls.remove(&entry.id);
                }
            }
        }
        self.save_config(&cfg)
    }

    /// Registers or updates a user-defined custom endpoint in the compressed
    /// keyring config and optionally stores its API key.
    ///
    /// # Errors
    /// Returns [`AuthError`] if `id` or `base_url` is invalid or storage fails.
    pub fn upsert_custom_endpoint(
        &self,
        id: &str,
        display_name: &str,
        base_url: &str,
        dialect: CustomDialect,
        api_key: Option<&str>,
    ) -> Result<ProviderEntry, AuthError> {
        let endpoint = build_custom_endpoint(id, display_name, base_url, dialect)?;
        let entry = endpoint.to_provider_entry();
        let mut cfg = self.load_config()?;
        if let Some(existing) = cfg.custom.iter_mut().find(|c| c.id == endpoint.id) {
            *existing = endpoint;
        } else {
            cfg.custom.push(endpoint);
        }
        self.save_config(&cfg)?;
        if let Some(raw_key) = api_key.map(str::trim).filter(|k| !k.is_empty()) {
            let cleaned = validate_secret(raw_key)?;
            self.write_stored(&entry.key_env, cleaned)?;
        }
        Ok(entry)
    }

    /// Returns the stored role-to-model assignments (`default`, `strong`,
    /// `small`, `fast`, `creative`).
    ///
    /// # Errors
    /// Returns [`AuthError`] if the compressed keyring config is damaged.
    pub fn roles(&self) -> Result<BTreeMap<String, String>, AuthError> {
        Ok(self.load_config()?.roles)
    }

    /// Sets or clears (`None` / `""`) a single role binding in the compressed
    /// keyring config.
    ///
    /// # Errors
    /// Returns [`AuthError`] if `role` is unknown or `model_slug` is invalid.
    pub fn set_role(&self, role: &str, model_slug: Option<&str>) -> Result<(), AuthError> {
        let canonical_role = validate_role_name(role)?;
        let mut cfg = self.load_config()?;
        match model_slug.map(str::trim).filter(|m| !m.is_empty()) {
            Some(slug) => {
                if slug.chars().any(char::is_control) {
                    return Err(AuthError::InvalidUrl(String::from(
                        "model slug must not contain control characters",
                    )));
                }
                cfg.roles
                    .insert(String::from(canonical_role), slug.to_owned());
            }
            None => {
                cfg.roles.remove(canonical_role);
            }
        }
        self.save_config(&cfg)
    }

    /// Replaces the entire stored role map atomically in the compressed keyring
    /// config.
    ///
    /// # Errors
    /// Returns [`AuthError`] if any role name or model slug is invalid.
    pub fn replace_roles(&self, updates: &BTreeMap<String, String>) -> Result<(), AuthError> {
        let mut clean = BTreeMap::new();
        for (role, raw_model) in updates {
            let canonical_role = validate_role_name(role)?;
            let trimmed = raw_model.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.chars().any(char::is_control) {
                return Err(AuthError::InvalidUrl(String::from(
                    "model slug must not contain control characters",
                )));
            }
            clean.insert(String::from(canonical_role), trimmed.to_owned());
        }
        let mut cfg = self.load_config()?;
        cfg.roles = clean;
        self.save_config(&cfg)
    }

    /// Removes stored credentials (and custom endpoint definition when custom).
    ///
    /// # Errors
    /// Returns [`AuthError`] if `provider_or_env` is unknown or storage fails.
    pub fn remove(&self, provider_or_env: &str) -> Result<bool, AuthError> {
        let (entry, is_custom) = self.lookup_provider(provider_or_env)?;
        let removed_secret = self.delete_stored(&entry.key_env)?;
        let mut cfg = self.load_config()?;
        let removed_url = if is_custom {
            cfg.urls.remove(&entry.id).is_some()
        } else {
            false
        };
        let before_custom = cfg.custom.len();
        if is_custom {
            cfg.custom.retain(|c| c.id != entry.id);
        }
        let removed_custom = cfg.custom.len() != before_custom;
        if removed_url || removed_custom {
            self.save_config(&cfg)?;
        }
        Ok(removed_secret || removed_url || removed_custom)
    }

    /// Resolves the effective secret and its [`CredentialSource`] for `entry`.
    ///
    /// # Errors
    /// Returns [`AuthError`] if reading an existing encrypted vault entry fails.
    pub fn resolve_entry(
        &self,
        entry: &ProviderEntry,
    ) -> Result<Option<(String, CredentialSource)>, AuthError> {
        if let Some(env_val) = non_empty_env(&entry.key_env) {
            return Ok(Some((env_val, CredentialSource::Env)));
        }
        self.read_stored(&entry.key_env)
    }

    /// Resolves the effective Base URL for `entry` (`url_env` -> saved URL -> default).
    ///
    /// # Errors
    /// Returns [`AuthError`] if the compressed keyring config is damaged.
    pub fn effective_base_url(&self, entry: &ProviderEntry) -> Result<String, AuthError> {
        if let Some(env_url) = non_empty_env(&entry.url_env) {
            return Ok(env_url);
        }
        let cfg = self.load_config()?;
        Ok(cfg
            .urls
            .get(&entry.id)
            .cloned()
            .or_else(|| {
                cfg.custom
                    .iter()
                    .find(|c| c.id == entry.id)
                    .map(|c| c.base_url.clone())
            })
            .unwrap_or_else(|| entry.base_url.clone()))
    }

    /// Builds a write-only [`CredentialStatus`] summary for `entry`.
    ///
    /// # Errors
    /// Returns [`AuthError`] if reading the store fails.
    pub fn status_for(
        &self,
        entry: &ProviderEntry,
        is_custom: bool,
    ) -> Result<CredentialStatus, AuthError> {
        let cfg = self.load_config()?;
        self.status_with_cfg(entry, is_custom, &cfg, &non_empty_env)
    }

    fn status_with_cfg(
        &self,
        entry: &ProviderEntry,
        is_custom: bool,
        cfg: &StoredConfig,
        read_env: &impl Fn(&str) -> Option<String>,
    ) -> Result<CredentialStatus, AuthError> {
        let stored = self.read_stored(&entry.key_env)?;
        let (source, hint) = if let Some(env_val) = read_env(&entry.key_env) {
            (CredentialSource::Env, secret_hint(Some(&env_val)))
        } else if let Some((val, src)) = stored {
            (src, secret_hint(Some(&val)))
        } else {
            (CredentialSource::Unset, None)
        };
        let effective_base_url = read_env(&entry.url_env)
            .or_else(|| cfg.urls.get(&entry.id).cloned())
            .or_else(|| {
                cfg.custom
                    .iter()
                    .find(|c| c.id == entry.id)
                    .map(|c| c.base_url.clone())
            })
            .unwrap_or_else(|| entry.base_url.clone());
        let category = match entry.category {
            ProviderCategory::Frontier => "frontier",
            ProviderCategory::Fast => "fast",
            ProviderCategory::Local => "local",
            ProviderCategory::Tools => "tools",
        };
        Ok(CredentialStatus {
            id: entry.id.clone(),
            display_name: entry.display_name.clone(),
            key_env: entry.key_env.clone(),
            url_env: entry.url_env.clone(),
            effective_base_url,
            console_url: entry.console_url.clone(),
            key_prefix: entry.key_prefix.clone(),
            category: String::from(category),
            source,
            hint,
            supports_oauth: entry.oauth.is_some(),
            is_custom,
        })
    }

    /// Lists write-only status rows for all built-in entries plus custom endpoints.
    ///
    /// # Errors
    /// Returns [`AuthError`] if reading the store fails.
    pub fn list_status(&self) -> Result<Vec<CredentialStatus>, AuthError> {
        let cfg = self.load_config()?;
        let mut rows = Vec::with_capacity(catalog().len() + cfg.custom.len());
        for entry in catalog() {
            rows.push(self.status_with_cfg(entry, false, &cfg, &non_empty_env)?);
        }
        for custom in &cfg.custom {
            let entry = custom.to_provider_entry();
            rows.push(self.status_with_cfg(&entry, true, &cfg, &non_empty_env)?);
        }
        Ok(rows)
    }

    /// Resolves stored credentials, URL overrides, custom endpoints, and roles
    /// for a run.
    ///
    /// # Errors
    /// Returns [`AuthError`] if reading the store fails.
    pub fn resolve_for_run(&self, include_store: bool) -> Result<ResolvedSecrets, AuthError> {
        self.resolve_for_run_with_env(include_store, non_empty_env)
    }

    /// Resolves stored credentials, URL overrides, custom endpoints, and roles
    /// using `read_env`.
    ///
    /// # Errors
    /// Returns [`AuthError`] if reading the store fails.
    pub fn resolve_for_run_with_env(
        &self,
        include_store: bool,
        read_env: impl Fn(&str) -> Option<String>,
    ) -> Result<ResolvedSecrets, AuthError> {
        let cfg = if include_store {
            self.load_config()?
        } else {
            StoredConfig::default()
        };
        let mut out = ResolvedSecrets {
            role_models: cfg.roles,
            ..ResolvedSecrets::default()
        };

        for entry in catalog() {
            let custom_url = read_env(&entry.url_env).or_else(|| cfg.urls.get(&entry.id).cloned());
            if entry.kind == ProviderKind::Model {
                if let Some(ref url) = custom_url {
                    out.provider_urls.insert(entry.id.clone(), url.clone());
                }
                if matches!(entry.id.as_str(), "unsloth" | "runpod") {
                    out.extra_endpoints.push(ExtraDirectEndpoint {
                        id: entry.id.clone(),
                        dialect: "openai",
                        base_url: custom_url.unwrap_or_else(|| entry.base_url.clone()),
                        key_env: entry.key_env.clone(),
                    });
                }
            } else if entry.kind == ProviderKind::Gateway
                && let Some(url) = custom_url
            {
                out.gateway_url = Some(url);
            }
            if !include_store || read_env(&entry.key_env).is_some() {
                continue;
            }
            let Some((secret, _source)) = self.read_stored(&entry.key_env)? else {
                continue;
            };
            match entry.kind {
                ProviderKind::Model => {
                    out.provider_keys.insert(entry.key_env.clone(), secret);
                }
                ProviderKind::Search => {
                    out.brave_key = Some(secret);
                }
                ProviderKind::Gateway => {
                    out.gateway_key = Some(secret);
                }
            }
        }

        for custom in &cfg.custom {
            let entry = custom.to_provider_entry();
            let effective_url = read_env(&entry.url_env).unwrap_or_else(|| custom.base_url.clone());
            out.provider_urls
                .insert(custom.id.clone(), effective_url.clone());
            out.extra_endpoints.push(ExtraDirectEndpoint {
                id: custom.id.clone(),
                dialect: custom.dialect.as_str(),
                base_url: effective_url,
                key_env: entry.key_env.clone(),
            });
            if let Some(env_secret) = read_env(&entry.key_env) {
                out.provider_keys.insert(entry.key_env, env_secret);
            } else if include_store && let Some((secret, _)) = self.read_stored(&entry.key_env)? {
                out.provider_keys.insert(entry.key_env, secret);
            }
        }

        Ok(out)
    }

    fn load_config(&self) -> Result<StoredConfig, AuthError> {
        let bytes = match &self.backend {
            Backend::Native { store, vault, .. } => match keyring_get_bytes(store) {
                Ok(Some(blob)) if !blob.is_empty() => Some(blob),
                Ok(_) | Err(_) => vault.get_bytes(CONFIG_ACCOUNT)?,
            },
            Backend::VaultOnly(vault) => vault.get_bytes(CONFIG_ACCOUNT)?,
            Backend::Memory(state) => state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .config_blob
                .clone(),
        };
        match bytes {
            Some(blob) => decode_config(&blob),
            None => Ok(StoredConfig::default()),
        }
    }

    fn save_config(&self, cfg: &StoredConfig) -> Result<(), AuthError> {
        if cfg.is_empty() {
            match &self.backend {
                Backend::Native { store, vault, .. } => {
                    let _ = keyring_delete_config(store);
                    let _ = vault.remove(CONFIG_ACCOUNT);
                }
                Backend::VaultOnly(vault) => {
                    let _ = vault.remove(CONFIG_ACCOUNT);
                }
                Backend::Memory(state) => {
                    state
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .config_blob = None;
                }
            }
            return Ok(());
        }

        let blob = encode_config(cfg)?;
        match &self.backend {
            Backend::Native { store, vault, .. } => {
                if blob.len() <= WINCRED_BLOB_CAP && keyring_set_bytes(store, &blob).is_ok() {
                    let _ = vault.remove(CONFIG_ACCOUNT);
                } else {
                    let _ = keyring_delete_config(store);
                    vault.set_bytes(CONFIG_ACCOUNT, &blob)?;
                }
                Ok(())
            }
            Backend::VaultOnly(vault) => vault.set_bytes(CONFIG_ACCOUNT, &blob),
            Backend::Memory(state) => {
                state
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .config_blob = Some(blob);
                Ok(())
            }
        }
    }

    fn read_stored(&self, account: &str) -> Result<Option<(String, CredentialSource)>, AuthError> {
        match &self.backend {
            Backend::Native { store, vault, .. } => {
                match keyring_get(store, account) {
                    Ok(Some(val)) if !val.is_empty() => {
                        return Ok(Some((val, CredentialSource::Keyring)));
                    }
                    Ok(_) | Err(_) => {}
                }
                Ok(vault
                    .get(account)?
                    .map(|val| (val, CredentialSource::Vault)))
            }
            Backend::VaultOnly(vault) => Ok(vault
                .get(account)?
                .map(|val| (val, CredentialSource::Vault))),
            Backend::Memory(state) => {
                let guard = state
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                Ok(guard
                    .secrets
                    .get(account)
                    .cloned()
                    .map(|val| (val, CredentialSource::Memory)))
            }
        }
    }

    fn write_stored(&self, account: &str, secret: &str) -> Result<StorageKind, AuthError> {
        match &self.backend {
            Backend::Native { kind, store, vault } => {
                if keyring_set(store, account, secret).is_ok() {
                    let _ = vault.remove(account);
                    Ok(*kind)
                } else {
                    let _ = keyring_delete(store, account);
                    vault.set(account, secret)?;
                    Ok(StorageKind::EncryptedVault)
                }
            }
            Backend::VaultOnly(vault) => {
                vault.set(account, secret)?;
                Ok(StorageKind::EncryptedVault)
            }
            Backend::Memory(state) => {
                let mut guard = state
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.secrets.insert(account.to_owned(), secret.to_owned());
                Ok(StorageKind::Memory)
            }
        }
    }

    fn delete_stored(&self, account: &str) -> Result<bool, AuthError> {
        match &self.backend {
            Backend::Native { store, vault, .. } => {
                let removed_keyring = keyring_delete(store, account).unwrap_or(false);
                let removed_vault = vault.remove(account)?;
                Ok(removed_keyring || removed_vault)
            }
            Backend::VaultOnly(vault) => vault.remove(account),
            Backend::Memory(state) => {
                let mut guard = state
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                Ok(guard.secrets.remove(account).is_some())
            }
        }
    }
}

/// Formats a write-only masked preview of `value`:
/// `> 10` scalar values renders `<first 3>…<last 4>`; `1..=10` renders `"••••"`.
#[must_use]
pub fn secret_hint(value: Option<&str>) -> Option<String> {
    let text = value.filter(|s| !s.is_empty())?;
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= 10 {
        return Some(String::from("\u{2022}\u{2022}\u{2022}\u{2022}"));
    }
    let prefix: String = chars[..3].iter().collect();
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    Some(format!("{prefix}\u{2026}{suffix}"))
}

pub(crate) fn validate_secret(raw: &str) -> Result<&str, AuthError> {
    let trimmed = raw.trim_matches(['\r', '\n', ' ', '\t']);
    if trimmed.is_empty() {
        return Err(AuthError::InvalidSecret(String::from(
            "API key must not be empty",
        )));
    }
    if trimmed.chars().count() > MAX_SECRET_CHARS {
        return Err(AuthError::InvalidSecret(format!(
            "API key exceeds maximum length of {MAX_SECRET_CHARS} characters"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(AuthError::InvalidSecret(String::from(
            "API key must not contain control characters or line breaks",
        )));
    }
    Ok(trimmed)
}

pub(crate) fn non_empty_env(name: &str) -> Option<String> {
    env::var(name).ok().filter(|val| !val.is_empty())
}

fn default_runvil_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(profile) = env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
            return PathBuf::from(profile).join(".runvil");
        }
    }
    if let Some(home) = env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home).join(".runvil");
    }
    env::temp_dir().join("runvil-credentials")
}

fn keyring_entry(
    store: &Arc<keyring_core::CredentialStore>,
    account: &str,
) -> Result<Entry, AuthError> {
    #[cfg(target_os = "windows")]
    {
        let target = format!("{KEYRING_SERVICE}:{account}");
        let modifiers = std::collections::HashMap::from([("target", target.as_str())]);
        store
            .build(KEYRING_SERVICE, account, Some(&modifiers))
            .map_err(|err| AuthError::Keyring(err.to_string()))
    }
    #[cfg(not(target_os = "windows"))]
    {
        store
            .build(KEYRING_SERVICE, account, None)
            .map_err(|err| AuthError::Keyring(err.to_string()))
    }
}

fn keyring_get(
    store: &Arc<keyring_core::CredentialStore>,
    account: &str,
) -> Result<Option<String>, AuthError> {
    let entry = keyring_entry(store, account)?;
    match entry.get_password() {
        Ok(secret) => Ok(Some(secret)),
        Err(KeyringError::NoEntry) => Ok(None),
        Err(err) => Err(AuthError::Keyring(err.to_string())),
    }
}

fn keyring_set(
    store: &Arc<keyring_core::CredentialStore>,
    account: &str,
    secret: &str,
) -> Result<(), AuthError> {
    let entry = keyring_entry(store, account)?;
    entry
        .set_password(secret)
        .map_err(|err| AuthError::Keyring(err.to_string()))
}

fn keyring_get_bytes(
    store: &Arc<keyring_core::CredentialStore>,
) -> Result<Option<Vec<u8>>, AuthError> {
    let entry = keyring_entry(store, CONFIG_ACCOUNT)?;
    match entry.get_secret() {
        Ok(bytes) => Ok(Some(bytes)),
        Err(KeyringError::NoEntry) => Ok(None),
        Err(err) => Err(AuthError::Keyring(err.to_string())),
    }
}

fn keyring_set_bytes(
    store: &Arc<keyring_core::CredentialStore>,
    blob: &[u8],
) -> Result<(), AuthError> {
    let entry = keyring_entry(store, CONFIG_ACCOUNT)?;
    entry
        .set_secret(blob)
        .map_err(|err| AuthError::Keyring(err.to_string()))
}

fn keyring_delete_config(store: &Arc<keyring_core::CredentialStore>) -> Result<bool, AuthError> {
    keyring_delete(store, CONFIG_ACCOUNT)
}

fn keyring_delete(
    store: &Arc<keyring_core::CredentialStore>,
    account: &str,
) -> Result<bool, AuthError> {
    let entry = keyring_entry(store, account)?;
    match entry.delete_credential() {
        Ok(()) => Ok(true),
        Err(KeyringError::NoEntry) => Ok(false),
        Err(err) => Err(AuthError::Keyring(err.to_string())),
    }
}

#[cfg(target_os = "windows")]
fn init_platform_keyring() -> Option<(StorageKind, Arc<keyring_core::CredentialStore>)> {
    windows_native_keyring_store::Store::new()
        .ok()
        .map(|store| {
            (
                StorageKind::WindowsCredentialManager,
                store as Arc<keyring_core::CredentialStore>,
            )
        })
}

#[cfg(target_os = "macos")]
fn init_platform_keyring() -> Option<(StorageKind, Arc<keyring_core::CredentialStore>)> {
    apple_native_keyring_store::keychain::Store::new()
        .ok()
        .map(|store| {
            (
                StorageKind::MacosKeychain,
                store as Arc<keyring_core::CredentialStore>,
            )
        })
}

#[cfg(all(unix, not(target_os = "macos")))]
fn init_platform_keyring() -> Option<(StorageKind, Arc<keyring_core::CredentialStore>)> {
    if env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none_or(|val| val.is_empty()) {
        return None;
    }
    zbus_secret_service_keyring_store::Store::new()
        .ok()
        .map(|store| {
            (
                StorageKind::LinuxSecretService,
                store as Arc<keyring_core::CredentialStore>,
            )
        })
}

#[cfg(not(any(target_os = "windows", unix)))]
fn init_platform_keyring() -> Option<(StorageKind, Arc<keyring_core::CredentialStore>)> {
    None
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::{CredentialSource, CredentialStore, secret_hint};
    use crate::catalog::find_provider;
    use crate::endpoints::CustomDialect;

    #[test]
    fn secret_hint_masks_short_and_long_keys_without_exposing_middle() {
        assert_eq!(secret_hint(None), None);
        assert_eq!(secret_hint(Some("")), None);
        assert_eq!(secret_hint(Some("shortkey10")), Some(String::from("••••")));
        assert_eq!(
            secret_hint(Some("AIzaSyDummyKeyValue9f3Q")),
            Some(String::from("AIz…9f3Q"))
        );
    }

    #[test]
    fn store_persists_roles_custom_endpoints_and_urls_in_compressed_blob_without_endpoints_toml() {
        let dir = TempDir::new().expect("tempdir");
        let store = CredentialStore::open_vault_only(dir.path().to_path_buf());
        store
            .set("gemini", "  AIzaSyStoredVaultSecret9999\r\n")
            .expect("store gemini");
        store
            .set_base_url(
                "runpod",
                Some("https://api.runpod.ai/v2/ep_primary/openai/v1"),
            )
            .expect("set runpod url");
        store
            .upsert_custom_endpoint(
                "runpod-qwen",
                "RunPod Qwen 72B",
                "https://api.runpod.ai/v2/ep_qwen/openai/v1",
                CustomDialect::Openai,
                Some("rpa_custom_one_secret_1111"),
            )
            .expect("add custom 1");
        store
            .set_role("strong", Some("anthropic/claude-opus-4-6"))
            .expect("set strong role");
        store
            .set_role("fast", Some("gemini/gemini-2.5-flash"))
            .expect("set fast role");

        assert!(
            !dir.path().join("endpoints.toml").exists(),
            "zero plaintext endpoints.toml file should be written"
        );

        let gemini = find_provider("gemini").expect("gemini");
        let cfg = store.load_config().expect("cfg");
        let status = store
            .status_with_cfg(gemini, false, &cfg, &|k| match k {
                "GEMINI_API_KEY" => Some(String::from("AIzaSyEnvOverrideKey1111")),
                "GEMINI_BASE_URL" => Some(String::from("https://proxy.example.com/v1beta")),
                _ => None,
            })
            .expect("status");
        assert_eq!(status.source, CredentialSource::Env);
        assert_eq!(
            status.effective_base_url,
            "https://proxy.example.com/v1beta"
        );

        let resolved = store
            .resolve_for_run_with_env(true, |_| None)
            .expect("resolve");
        assert_eq!(
            resolved.role_models.get("strong").map(String::as_str),
            Some("anthropic/claude-opus-4-6")
        );
        assert_eq!(
            resolved.role_models.get("fast").map(String::as_str),
            Some("gemini/gemini-2.5-flash")
        );
        assert!(
            resolved
                .extra_endpoints
                .iter()
                .any(|e| e.id == "runpod-qwen")
        );

        // Updating a custom endpoint Base URL via set_base_url reflects in effective_base_url & status_for
        let (stale_custom_entry, _) = store.lookup_provider("runpod-qwen").expect("lookup custom");
        store
            .set_base_url(
                "runpod-qwen",
                Some("https://api.runpod.ai/v2/ep_qwen_v2/openai/v1"),
            )
            .expect("update custom url");
        assert_eq!(
            store.effective_base_url(&stale_custom_entry).expect("eff"),
            "https://api.runpod.ai/v2/ep_qwen_v2/openai/v1"
        );
        assert_eq!(
            store
                .status_for(&stale_custom_entry, true)
                .expect("status")
                .effective_base_url,
            "https://api.runpod.ai/v2/ep_qwen_v2/openai/v1"
        );

        // Removing a built-in provider's key preserves its saved Base URL override
        store
            .set("runpod", "rpa_builtin_secret_2222")
            .expect("set runpod");
        assert!(store.remove("runpod").expect("remove runpod"));
        let runpod_entry = find_provider("runpod").expect("runpod");
        assert_eq!(
            store.effective_base_url(runpod_entry).expect("runpod url"),
            "https://api.runpod.ai/v2/ep_primary/openai/v1"
        );
    }
}
