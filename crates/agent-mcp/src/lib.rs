//! Streamable HTTP MCP daemon, multi-hour background job registry, shared
//! loopback Brave Search multiplexer, and `stdio` MCP bridge for Runvil.
//!
//! ## Invariants
//!
//! - Binds strictly to loopback (`127.0.0.1`), validates loopback `Host` and
//!   `Origin` headers against DNS rebinding, and never imports `clap` or
//!   plugin binaries directly.
//! - Prompt execution runs inside detached daemon jobs (`JobRegistry`) sharing
//!   one [`agent_host::SharedRuntime`] pacer pool and one Brave Search queue
//!   across concurrent runs; HTTP disconnects never cancel running jobs.
//! - All outputs, live progress logs, and diagnostics pass through
//!   [`agent_host::Redactor`] before leaving the server; credentials are
//!   strictly read-only over MCP.

mod bridge;
mod error;
mod jobs;
mod protocol;
mod resources;
mod search_proxy;
mod server;
mod tools;

pub use crate::bridge::BridgeOptions;
pub use crate::bridge::run_stdio_bridge;
pub use crate::error::McpError;
pub use crate::server::ServeOptions;
pub use crate::server::ServerHandle;
pub use crate::server::serve;
pub use crate::server::start_server;
