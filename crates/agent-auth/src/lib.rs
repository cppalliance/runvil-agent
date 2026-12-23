//! Cross-platform credential storage, `[major, minor]` preset-dictionary
//! keyring config (`runvil:config`), declarative `providers.toml` catalog,
//! live model discovery, OpenRouter OAuth PKCE minting, and the local
//! `127.0.0.1` Runvil Credentials & Roles Console.
//!
//! ## Invariants
//!
//! - Secrets and role/endpoint settings are never written as plaintext files in
//!   `$HOME`; persistent storage uses the OS native keyring (`CredWriteW`,
//!   macOS Keychain, or Linux Secret Service) or an owner-only `AES-256-GCM`
//!   fallback vault (`credentials.vault.toml` + `credentials.key`).
//! - Status and loopback HTTP responses are strictly write-only for secrets:
//!   callers receive masked hints (`secret_hint`) and source metadata, never
//!   raw credential strings.

mod browser;
mod catalog;
mod codec;
mod endpoints;
mod error;
mod pkce;
mod server;
mod store;
mod vault;
mod verify;

pub use crate::browser::read_secret_line;
pub use crate::catalog::ProviderEntry;
pub use crate::catalog::ProviderKind;
pub use crate::catalog::catalog;
pub use crate::catalog::find_provider;
pub use crate::endpoints::CustomDialect;
pub use crate::endpoints::VALID_ROLES;
pub use crate::error::AuthError;
pub use crate::server::ConsoleOptions;
pub use crate::server::login_openrouter_pkce;
pub use crate::server::run_console;
pub use crate::store::CREDENTIALS_DIR_ENV;
pub use crate::store::CredentialSource;
pub use crate::store::CredentialStatus;
pub use crate::store::CredentialStore;
pub use crate::store::ExtraDirectEndpoint;
pub use crate::store::ResolvedSecrets;
pub use crate::store::StorageKind;
pub use crate::store::secret_hint;
pub use crate::verify::DiscoveredModel;
pub use crate::verify::ProviderModels;
pub use crate::verify::VerifyOutcome;
pub use crate::verify::discover_models;
pub use crate::verify::verify_credential;
