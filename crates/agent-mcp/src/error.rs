//! Error types for the MCP HTTP daemon and `stdio` bridge.

use agent_service::ServiceError;
use thiserror::Error;

/// Failure returned by [`crate::serve`], [`crate::start_server`], or
/// [`crate::run_stdio_bridge`].
#[derive(Debug, Error)]
pub enum McpError {
    /// Local filesystem or socket I/O error.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// Daemon discovery, auto-start, or service lifecycle error.
    #[error("service error: {0}")]
    Service(#[from] ServiceError),
    /// HTTP client transport error in the `stdio` bridge.
    #[error("HTTP bridge error: {0}")]
    Http(#[from] reqwest::Error),
    /// Invalid configuration parameter (`--port`, `--search-rps`, `--url`).
    #[error("invalid configuration: {0}")]
    Config(String),
}
