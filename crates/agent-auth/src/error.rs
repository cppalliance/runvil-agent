//! Typed error hierarchy for `agent-auth`.

use std::io;

/// Failures returned by credential storage, verification, PKCE, and the local
/// auth console.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum AuthError {
    /// Unknown provider slug or alias.
    #[error("unknown credential provider `{0}`")]
    UnknownProvider(String),

    /// Credential value was empty or contained line breaks / control bytes.
    #[error("invalid credential value: {0}")]
    InvalidSecret(String),

    /// Invalid endpoint or OAuth URL configuration.
    #[error("invalid endpoint URL: {0}")]
    InvalidUrl(String),

    /// Underlying OS keyring reported an unrecoverable failure.
    #[error("keyring failure: {0}")]
    Keyring(String),

    /// Master vault key file exists on disk in a corrupt or unreadable state;
    /// kept untouched rather than overwritten.
    #[error("vault key file is damaged and kept untouched: {0}")]
    VaultKeyDamaged(String),

    /// Encrypted vault TOML file exists on disk in an unparseable state;
    /// kept untouched rather than overwritten.
    #[error("encrypted credential vault is damaged and kept untouched: {0}")]
    VaultDamaged(String),

    /// OS CSPRNG failed to supply random bytes.
    #[error("random number generator failed: {0}")]
    Random(String),

    /// AES-256-GCM sealing failed.
    #[error("failed to encrypt credential: {0}")]
    Encrypt(String),

    /// OAuth PKCE exchange failed.
    #[error("OAuth exchange failed: {0}")]
    OAuth(String),

    /// Local console or TTY I/O failure.
    #[error("{0}")]
    Io(#[from] io::Error),
}
