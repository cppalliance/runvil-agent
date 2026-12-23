//! Headless Runvil execution host for running, checking, recording, and
//! replaying prompts.
//!
//! ## Invariants
//!
//! - Depends on zero workspace crates and never imports `clap` or CLI output
//!   presentation modules.
//! - Every engine, prompt, plugin, argument, trace, and client failure retains
//!   its [`runvil::Error`] and model-facing `Error::prose` text.

mod args;
mod discovery;
mod plugins;
mod prompts;
mod redact;
mod runner;
mod sys;
mod trace;

pub use crate::args::InputSource;
pub use crate::plugins::PluginOptions;
pub use crate::redact::Redactor;
pub use crate::runner::CustomProviderSpec;
pub use crate::runner::HostError;
pub use crate::runner::HostFailure;
pub use crate::runner::JournalOptions;
pub use crate::runner::ModelOptions;
pub use crate::runner::ReplaySpec;
pub use crate::runner::RunOutcome;
pub use crate::runner::RunRequest;
pub use crate::runner::execute;
pub use crate::runner::render_help;
pub use crate::runner::resolve_journal_path;
pub use crate::trace::TraceTarget;
