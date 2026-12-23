//! Command-line flag parsing and boundary conversion into `agent-host` and
//! `inspect` requests.

use std::fmt;
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::PathBuf;

use agent_host::{
    InputSource, JournalOptions, ModelOptions, PluginOptions, ReplaySpec, RunRequest, TraceTarget,
};
use clap::error::ErrorKind;
use clap::{Args, Command, CommandFactory, Parser, Subcommand};
use runvil::harness::RunId;
use runvil_client::RateLimit;
use runvil_journal::{ForkPoint, StopCondition};

use crate::diagnostics::ErrorFormat;

#[derive(Debug, PartialEq)]
pub(crate) enum ParseOutcome {
    Help(String),
    HelpModel,
    Doc(Box<DocArgs>),
    Auth(Box<AuthArgs>),
    Models(Box<ModelsArgs>),
    Serve(Box<ServeArgs>),
    Mcp(Box<McpArgs>),
    Service(Box<ServiceArgs>),
    Run {
        request: Box<RunRequest>,
        no_keyring: bool,
        error_format: ErrorFormat,
    },
    Runs(RunsArgs),
    Inspect(Box<InspectArgs>),
}

#[derive(Debug, PartialEq, Args)]
pub(crate) struct ServeArgs {
    #[arg(
        long,
        value_name = "PORT",
        help = "Loopback TCP port on 127.0.0.1 (overrides RUNVIL_SERVE_PORT; default 8190; 0 for ephemeral)"
    )]
    pub(crate) port: Option<u16>,
    #[arg(
        long = "idle-timeout",
        value_name = "SECONDS",
        value_parser = parse_positive_u64,
        help = "Exit automatically after SECONDS with zero active jobs (omit to stay running)"
    )]
    pub(crate) idle_timeout: Option<NonZeroU64>,
    #[arg(
        long = "search-rps",
        value_name = "RPS",
        value_parser = parse_search_rps,
        help = "Global Brave web_search requests-per-second cap shared across all concurrent runs"
    )]
    pub(crate) search_rps: Option<f64>,
    #[arg(
        long = "no-keyring",
        help = "Skip OS keyring and encrypted vault credential lookups"
    )]
    pub(crate) no_keyring: bool,
    #[arg(
        long = "error-format",
        value_enum,
        default_value_t = ErrorFormat::Text,
        value_name = "FMT",
        help = "Diagnostic format on stderr: text (default) or json"
    )]
    pub(crate) error_format: ErrorFormat,
}

#[derive(Debug, PartialEq, Args)]
pub(crate) struct McpArgs {
    #[arg(
        long,
        value_name = "URL",
        value_parser = parse_non_empty_string,
        help = "Connect directly to an existing MCP HTTP endpoint instead of daemon discovery"
    )]
    pub(crate) url: Option<String>,
    #[arg(
        long,
        value_name = "PORT",
        help = "Preferred daemon port if auto-starting `runvil serve` (default 8190)"
    )]
    pub(crate) port: Option<u16>,
    #[arg(
        long = "no-autostart",
        help = "Fail instead of auto-starting a detached `runvil serve` daemon"
    )]
    pub(crate) no_autostart: bool,
    #[arg(
        long = "idle-timeout",
        value_name = "SECONDS",
        value_parser = parse_positive_u64,
        help = "Idle shutdown seconds passed when auto-starting `runvil serve` (default 1800)"
    )]
    pub(crate) idle_timeout: Option<NonZeroU64>,
    #[arg(
        long = "search-rps",
        value_name = "RPS",
        value_parser = parse_search_rps,
        help = "Global Brave web_search RPS cap passed when auto-starting `runvil serve`"
    )]
    pub(crate) search_rps: Option<f64>,
    #[arg(
        long = "no-keyring",
        help = "Skip OS keyring lookups when auto-starting `runvil serve`"
    )]
    pub(crate) no_keyring: bool,
    #[arg(
        long = "error-format",
        value_enum,
        default_value_t = ErrorFormat::Text,
        value_name = "FMT",
        help = "Diagnostic format on stderr: text (default) or json"
    )]
    pub(crate) error_format: ErrorFormat,
}

#[derive(Debug, PartialEq, Args)]
pub(crate) struct ServiceArgs {
    #[command(subcommand)]
    pub(crate) action: ServiceAction,
    #[arg(
        long,
        global = true,
        value_name = "PORT",
        help = "Loopback TCP port for `runvil serve` (default 8190)"
    )]
    pub(crate) port: Option<u16>,
    #[arg(
        long = "search-rps",
        global = true,
        value_name = "RPS",
        value_parser = parse_search_rps,
        help = "Global Brave web_search RPS cap for the installed background service"
    )]
    pub(crate) search_rps: Option<f64>,
    #[arg(
        long = "no-keyring",
        global = true,
        help = "Configure the service with `--no-keyring`"
    )]
    pub(crate) no_keyring: bool,
    #[arg(long, global = true, help = "Emit JSON status output")]
    pub(crate) json: bool,
    #[arg(
        long = "error-format",
        global = true,
        value_enum,
        default_value_t = ErrorFormat::Text,
        value_name = "FMT",
        help = "Diagnostic format on stderr: text (default) or json"
    )]
    pub(crate) error_format: ErrorFormat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Subcommand)]
pub(crate) enum ServiceAction {
    #[command(about = "Register and start `runvil serve` as an OS user logon service")]
    Install,
    #[command(about = "Stop the running daemon and remove the OS user logon service")]
    Uninstall,
    #[command(about = "Show OS service registration and live daemon health")]
    Status,
    #[command(about = "Start `runvil serve` in the background if not already running")]
    Start,
    #[command(about = "Gracefully stop the running `runvil serve` daemon")]
    Stop,
}

#[derive(Debug, PartialEq, Eq, Args)]
pub(crate) struct ModelsArgs {
    #[command(subcommand)]
    pub(crate) action: Option<ModelsSubcommand>,
    #[arg(
        long,
        value_name = "ID",
        value_parser = parse_non_empty_string,
        help = "Filter model discovery to a single configured provider (`anthropic`, `unsloth`, etc.)"
    )]
    pub(crate) provider: Option<String>,
    #[arg(long, help = "Emit JSON output")]
    pub(crate) json: bool,
    #[arg(
        long = "error-format",
        value_enum,
        default_value_t = ErrorFormat::Text,
        value_name = "FMT",
        help = "Diagnostic format on stderr: text (default) or json"
    )]
    pub(crate) error_format: ErrorFormat,
}

#[derive(Debug, PartialEq, Eq, Subcommand)]
pub(crate) enum ModelsSubcommand {
    #[command(
        about = "Inspect, set, or clear persistent model role bindings (`default`, `strong`, `small`, `fast`, `creative`)"
    )]
    Role(ModelsRoleArgs),
}

#[derive(Debug, PartialEq, Eq, Args)]
pub(crate) struct ModelsRoleArgs {
    #[arg(
        value_name = "ROLE",
        value_parser = parse_non_empty_string,
        help = "Role name (`default`, `strong`, `small`, `fast`, or `creative`); omit to list all roles"
    )]
    pub(crate) role: Option<String>,
    #[arg(
        value_name = "MODEL",
        conflicts_with = "clear",
        value_parser = parse_non_empty_string,
        help = "Model slug (`<provider>/<model>`) to bind to ROLE"
    )]
    pub(crate) model: Option<String>,
    #[arg(long, help = "Clear ROLE so it inherits `default`")]
    pub(crate) clear: bool,
    #[arg(long, help = "Emit JSON role map")]
    pub(crate) json: bool,
    #[arg(
        long = "error-format",
        value_enum,
        default_value_t = ErrorFormat::Text,
        value_name = "FMT",
        help = "Diagnostic format on stderr: text (default) or json"
    )]
    pub(crate) error_format: ErrorFormat,
}

#[derive(Debug, PartialEq, Eq, Args)]
pub(crate) struct AuthArgs {
    #[command(subcommand)]
    pub(crate) action: Option<AuthSubcommand>,
    #[arg(
        long,
        value_name = "PROVIDER",
        value_parser = parse_non_empty_string,
        help = "Scroll and focus a specific provider card when opening the console"
    )]
    pub(crate) focus: Option<String>,
    #[arg(
        long = "no-open",
        help = "Start the console without launching a browser window"
    )]
    pub(crate) no_open: bool,
    #[arg(
        long = "error-format",
        value_enum,
        default_value_t = ErrorFormat::Text,
        value_name = "FMT",
        help = "Diagnostic format on stderr: text (default) or json"
    )]
    pub(crate) error_format: ErrorFormat,
}

#[derive(Debug, PartialEq, Eq, Subcommand)]
pub(crate) enum AuthSubcommand {
    #[command(about = "Launch the local Runvil Credentials browser console (default)")]
    Ui(AuthUiArgs),
    #[command(about = "List configured status and masked hints for all providers")]
    Status(AuthStatusArgs),
    #[command(about = "Store or replace an API key in the OS keyring / encrypted vault")]
    Set(AuthSetArgs),
    #[command(about = "Delete a stored API key from the OS keyring / encrypted vault")]
    Remove(AuthRemoveArgs),
    #[command(about = "Run a live HTTP verification probe for one or all configured keys")]
    Test(AuthTestArgs),
    #[command(about = "Mint and store an API key via 1-click browser OAuth PKCE (`openrouter`)")]
    Login(AuthLoginArgs),
    #[command(
        about = "Register or update a custom inference endpoint (RunPod, Unsloth, vLLM, etc.)"
    )]
    AddEndpoint(AuthAddEndpointArgs),
}

#[derive(Debug, PartialEq, Eq, Args)]
pub(crate) struct TopLoginArgs {
    #[arg(
        value_name = "PROVIDER",
        value_parser = parse_non_empty_string,
        help = "Optional provider to focus (`gemini`, `unsloth`, `runpod`) or mint via PKCE (`openrouter`)"
    )]
    pub(crate) provider: Option<String>,
    #[arg(
        long = "no-open",
        help = "Start console or PKCE flow without launching a browser window"
    )]
    pub(crate) no_open: bool,
    #[arg(
        long = "error-format",
        value_enum,
        default_value_t = ErrorFormat::Text,
        value_name = "FMT",
        help = "Diagnostic format on stderr: text (default) or json"
    )]
    pub(crate) error_format: ErrorFormat,
}

#[derive(Debug, PartialEq, Eq, Args)]
pub(crate) struct AuthAddEndpointArgs {
    #[arg(
        value_name = "ID",
        value_parser = parse_non_empty_string,
        help = "Endpoint prefix used in `--model <ID>/<MODEL>` (for example `runpod-qwen`)"
    )]
    pub(crate) id: String,
    #[arg(
        long = "url",
        value_name = "URL",
        value_parser = parse_non_empty_string,
        help = "HTTP(S) API root URL (for example `https://api.runpod.ai/v2/abc123/openai/v1`)"
    )]
    pub(crate) url: String,
    #[arg(
        long = "name",
        value_name = "TITLE",
        value_parser = parse_non_empty_string,
        help = "Optional display title in `runvil login` / `runvil auth status`"
    )]
    pub(crate) name: Option<String>,
    #[arg(
        long,
        default_value = "openai",
        value_parser = parse_non_empty_string,
        help = "Wire dialect: `openai` (default), `anthropic`, or `gemini`"
    )]
    pub(crate) dialect: String,
    #[arg(long, help = "Read optional API key from stdin and store in keyring")]
    pub(crate) stdin: bool,
    #[arg(
        long = "error-format",
        value_enum,
        default_value_t = ErrorFormat::Text,
        value_name = "FMT",
        help = "Diagnostic format on stderr: text (default) or json"
    )]
    pub(crate) error_format: ErrorFormat,
}

#[derive(Debug, PartialEq, Eq, Args)]
pub(crate) struct AuthUiArgs {
    #[arg(
        long,
        value_name = "PROVIDER",
        value_parser = parse_non_empty_string,
        help = "Scroll and focus a specific provider card when opening the console"
    )]
    pub(crate) focus: Option<String>,
    #[arg(
        long = "no-open",
        help = "Start the console without launching a browser window"
    )]
    pub(crate) no_open: bool,
    #[arg(
        long = "error-format",
        value_enum,
        default_value_t = ErrorFormat::Text,
        value_name = "FMT",
        help = "Diagnostic format on stderr: text (default) or json"
    )]
    pub(crate) error_format: ErrorFormat,
}

#[derive(Debug, PartialEq, Eq, Args)]
pub(crate) struct AuthStatusArgs {
    #[arg(long, help = "Emit JSON status array")]
    pub(crate) json: bool,
    #[arg(
        long = "error-format",
        value_enum,
        default_value_t = ErrorFormat::Text,
        value_name = "FMT",
        help = "Diagnostic format on stderr: text (default) or json"
    )]
    pub(crate) error_format: ErrorFormat,
}

#[derive(Debug, PartialEq, Eq, Args)]
pub(crate) struct AuthSetArgs {
    #[arg(
        value_name = "PROVIDER",
        value_parser = parse_non_empty_string,
        help = "Provider id or env var name (for example `gemini`, `openrouter`, `brave`, or `GEMINI_API_KEY`)"
    )]
    pub(crate) provider: String,
    #[arg(
        long = "url",
        value_name = "URL",
        value_parser = parse_non_empty_string,
        help = "Optional custom Base URL to save alongside the key"
    )]
    pub(crate) url: Option<String>,
    #[arg(long, help = "Read the API key from stdin instead of masked TTY input")]
    pub(crate) stdin: bool,
    #[arg(
        long,
        help = "Probe the upstream API endpoint to verify the key before saving"
    )]
    pub(crate) verify: bool,
    #[arg(
        long = "error-format",
        value_enum,
        default_value_t = ErrorFormat::Text,
        value_name = "FMT",
        help = "Diagnostic format on stderr: text (default) or json"
    )]
    pub(crate) error_format: ErrorFormat,
}

#[derive(Debug, PartialEq, Eq, Args)]
pub(crate) struct AuthRemoveArgs {
    #[arg(
        value_name = "PROVIDER",
        value_parser = parse_non_empty_string,
        help = "Provider id or env var name to delete from stored credentials"
    )]
    pub(crate) provider: String,
    #[arg(
        long = "error-format",
        value_enum,
        default_value_t = ErrorFormat::Text,
        value_name = "FMT",
        help = "Diagnostic format on stderr: text (default) or json"
    )]
    pub(crate) error_format: ErrorFormat,
}

#[derive(Debug, PartialEq, Eq, Args)]
pub(crate) struct AuthTestArgs {
    #[arg(
        value_name = "PROVIDER",
        value_parser = parse_non_empty_string,
        help = "Optional provider id to verify; omit to verify all configured credentials"
    )]
    pub(crate) provider: Option<String>,
    #[arg(long, help = "Emit JSON verification report")]
    pub(crate) json: bool,
    #[arg(
        long = "error-format",
        value_enum,
        default_value_t = ErrorFormat::Text,
        value_name = "FMT",
        help = "Diagnostic format on stderr: text (default) or json"
    )]
    pub(crate) error_format: ErrorFormat,
}

#[derive(Debug, PartialEq, Eq, Args)]
pub(crate) struct AuthLoginArgs {
    #[arg(
        value_name = "PROVIDER",
        default_value = "openrouter",
        value_parser = parse_non_empty_string,
        help = "OAuth PKCE provider (`openrouter`)"
    )]
    pub(crate) provider: String,
    #[arg(
        long = "no-open",
        help = "Print the authorization URL without opening a browser"
    )]
    pub(crate) no_open: bool,
    #[arg(
        long = "error-format",
        value_enum,
        default_value_t = ErrorFormat::Text,
        value_name = "FMT",
        help = "Diagnostic format on stderr: text (default) or json"
    )]
    pub(crate) error_format: ErrorFormat,
}

#[derive(Debug, PartialEq, Eq, Args)]
pub(crate) struct DocArgs {
    #[arg(
        value_name = "TOPIC",
        help = "Help scopes (`index`, `all`, `cli`, `engine`, `<pack>`, `<vendor>/<pack>`, or `<pack>/<tool>`); omit for index"
    )]
    pub(crate) topics: Vec<String>,
    #[arg(
        long = "plugins-dir",
        value_name = "DIR",
        value_parser = parse_non_empty_path,
        help = "Additional directory to search for shared-library plugins"
    )]
    pub(crate) plugin_dirs: Vec<PathBuf>,
    #[arg(
        long = "plugin",
        value_name = "PATH",
        value_parser = parse_non_empty_path,
        help = "Explicit plugin library path (disables implicit discovery)"
    )]
    pub(crate) plugin_files: Vec<PathBuf>,
    #[arg(long = "no-user-plugins", help = "Skip ~/.runvil/plugins")]
    pub(crate) no_user_plugins: bool,
    #[arg(
        long = "no-system-plugins",
        help = "Skip the platform system plugins directory"
    )]
    pub(crate) no_system_plugins: bool,
    #[arg(
        long = "no-default-plugins",
        help = "Skip user, system, and built-in linked plugins"
    )]
    pub(crate) no_default_plugins: bool,
    #[arg(
        long = "error-format",
        value_enum,
        default_value_t = ErrorFormat::Text,
        value_name = "FMT",
        help = "Diagnostic format on stderr: text (default) or json"
    )]
    pub(crate) error_format: ErrorFormat,
}

impl DocArgs {
    pub(crate) fn plugin_options(&self) -> PluginOptions {
        PluginOptions {
            dirs: self.plugin_dirs.clone(),
            files: self.plugin_files.clone(),
            no_user: self.no_user_plugins,
            no_system: self.no_system_plugins,
            no_default: self.no_default_plugins,
        }
    }
}

#[derive(Debug, Default, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "CLI flag table mirrors documented boolean switches"
)]
pub(crate) struct CommonRunArgs {
    pub(crate) input: Option<InputSource>,
    pub(crate) output: Option<PathBuf>,
    pub(crate) include_dirs: Vec<PathBuf>,
    pub(crate) plugin_dirs: Vec<PathBuf>,
    pub(crate) plugin_files: Vec<PathBuf>,
    pub(crate) no_user_plugins: bool,
    pub(crate) no_system_plugins: bool,
    pub(crate) no_default_plugins: bool,
    pub(crate) offline: bool,
    pub(crate) no_keyring: bool,
    pub(crate) trace: Option<TraceTarget>,
    pub(crate) workdir: Option<PathBuf>,
    pub(crate) gateway_url: Option<String>,
    pub(crate) gateway_key: Option<String>,
    pub(crate) brave_key: Option<String>,
    pub(crate) search_rps: Option<f64>,
    pub(crate) model: Option<String>,
    pub(crate) roles: Vec<(String, String)>,
    pub(crate) timeout: Option<NonZeroU64>,
    pub(crate) journal: Option<PathBuf>,
    pub(crate) stop: Option<StopCondition>,
    pub(crate) dump_store: Option<PathBuf>,
    pub(crate) error_format: ErrorFormat,
}

impl CommonRunArgs {
    fn into_request(
        self,
        prompt: Option<PathBuf>,
        check: bool,
        replay: Option<ReplaySpec>,
    ) -> (RunRequest, bool, ErrorFormat) {
        let error_format = self.error_format;
        let no_keyring = self.no_keyring;
        let mut role_models = std::collections::BTreeMap::new();
        for (role, target) in self.roles {
            role_models.insert(role, target);
        }
        let req = RunRequest {
            prompt,
            check,
            input: self.input,
            output: self.output,
            include_dirs: self.include_dirs,
            workdir: self.workdir,
            timeout: self.timeout,
            trace: self.trace,
            plugins: PluginOptions {
                dirs: self.plugin_dirs,
                files: self.plugin_files,
                no_user: self.no_user_plugins,
                no_system: self.no_system_plugins,
                no_default: self.no_default_plugins,
            },
            model: ModelOptions {
                offline: self.offline,
                model: self.model,
                role_models,
                stored_role_models: std::collections::BTreeMap::new(),
                gateway_url: self.gateway_url,
                stored_gateway_url: None,
                gateway_key: self.gateway_key,
                brave_key: self.brave_key,
                search_rps: self.search_rps,
                provider_keys: std::collections::BTreeMap::new(),
                provider_urls: std::collections::BTreeMap::new(),
                extra_providers: Vec::new(),
            },
            journal: JournalOptions {
                journal: self.journal,
                stop: self.stop,
                dump_store: self.dump_store,
                replay,
            },
        };
        (req, no_keyring, error_format)
    }
}

#[derive(Debug, PartialEq, Eq, Args)]
pub(crate) struct RunsArgs {
    #[arg(
        long,
        value_name = "PATH",
        value_parser = parse_non_empty_path,
        help = "SQLite journal path (overrides RUNVIL_JOURNAL; default `.runvil/journal.db`)"
    )]
    pub(crate) journal: Option<PathBuf>,
    #[arg(long, help = "Emit redacted JSON output")]
    pub(crate) json: bool,
    #[arg(
        long = "error-format",
        value_enum,
        default_value_t = ErrorFormat::Text,
        value_name = "FMT",
        help = "Diagnostic format on stderr: text (default) or json"
    )]
    pub(crate) error_format: ErrorFormat,
}

#[derive(Debug, PartialEq, Eq, Args)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "CLI flag table mirrors documented inspect switches"
)]
pub(crate) struct InspectArgs {
    #[arg(
        value_name = "RUN_ID",
        allow_negative_numbers = true,
        value_parser = parse_run_id,
        help = "Recorded run id from `runvil runs`"
    )]
    pub(crate) run_id: RunId,
    #[arg(
        long,
        value_name = "PATH",
        value_parser = parse_non_empty_path,
        help = "SQLite journal path (overrides RUNVIL_JOURNAL; default `.runvil/journal.db`)"
    )]
    pub(crate) journal: Option<PathBuf>,
    #[arg(
        long,
        help = "Show per-section token, cache hit, reasoning, tool, and latency table"
    )]
    pub(crate) usage: bool,
    #[arg(
        long,
        value_name = "N",
        value_parser = parse_positive_usize,
        help = "Rank top N individual model calls by uncached input + output tokens"
    )]
    pub(crate) top: Option<NonZeroUsize>,
    #[arg(
        long,
        value_name = "BASE_RUN_ID",
        allow_negative_numbers = true,
        value_parser = parse_run_id,
        help = "Compare token and latency deltas against BASE_RUN_ID in the same journal"
    )]
    pub(crate) diff: Option<RunId>,
    #[arg(long, help = "Include all recorded Event entries")]
    pub(crate) events: bool,
    #[arg(long, help = "Include all recorded Effect and Answer entries")]
    pub(crate) effects: bool,
    #[arg(long, help = "Include full UTF-8 contents of prompt store files")]
    pub(crate) store: bool,
    #[arg(long, help = "Include full UTF-8 contents of tool VFS files")]
    pub(crate) vfs: bool,
    #[arg(
        long = "dump-store",
        value_name = "DIR",
        value_parser = parse_non_empty_path,
        help = "Materialize prompt stores and tool VFS files into DIR"
    )]
    pub(crate) dump_store: Option<PathBuf>,
    #[arg(
        long,
        value_name = "SEQ",
        help = "Truncate inspection and store/VFS materialization to records 0..SEQ"
    )]
    pub(crate) at: Option<usize>,
    #[arg(
        long = "task",
        value_name = "TASK_ID",
        value_parser = parse_non_empty_string,
        help = "Filter timeline, events, and effects to one task id (for example `0.1`)"
    )]
    pub(crate) task_id: Option<String>,
    #[arg(long, help = "Emit redacted JSON output")]
    pub(crate) json: bool,
    #[arg(
        long = "error-format",
        value_enum,
        default_value_t = ErrorFormat::Text,
        value_name = "FMT",
        help = "Diagnostic format on stderr: text (default) or json"
    )]
    pub(crate) error_format: ErrorFormat,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CliError {
    pub(crate) message: String,
    pub(crate) fix: String,
    pub(crate) error_format: ErrorFormat,
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CliError {}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
enum CliValueError {
    #[error("value must not be empty")]
    EmptyValue,
    #[error("path must not be empty")]
    EmptyPath,
    #[error("--trace= value must not be empty")]
    EmptyTrace,
    #[error("invalid --search-rps value: {0:?}")]
    InvalidSearchRps(String),
    #[error("--search-rps must be greater than 0, got {0:?}")]
    NonPositiveSearchRps(String),
    #[error("--search-rps value out of range: {0:?}")]
    OutOfRangeSearchRps(String),
    #[error("must be a positive integer, got {0:?}")]
    InvalidPositiveInt(String),
    #[error("must be at least 1")]
    ZeroInt,
    #[error("invalid run id: {0:?}")]
    InvalidRunId(String),
    #[error("run id must be a positive integer, got {0}")]
    NonPositiveRunId(i64),
    #[error("expected `ROLE=MODEL` (for example `strong=anthropic/claude-opus-4-6`), got {0:?}")]
    InvalidRoleSpec(String),
}

#[must_use]
pub(crate) fn usage() -> String {
    RawCli::command().render_help().to_string()
}

pub(crate) fn parse<I, S>(arguments: I) -> Result<ParseOutcome, CliError>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let raw_args: Vec<String> = arguments.into_iter().map(Into::into).collect();
    if raw_args.len() == 1 && raw_args[0] == "--help-model" {
        return Ok(ParseOutcome::HelpModel);
    }
    let (argv, hint_format) = prepare_argv(raw_args);

    let parsed = match RawCli::try_parse_from(argv) {
        Ok(cli) => cli,
        Err(error) if error.kind() == ErrorKind::DisplayHelp => {
            return Ok(ParseOutcome::Help(error.render().to_string()));
        }
        Err(error) => return Err(map_clap_error(&error, hint_format)),
    };

    finish_parse(parsed.command)
}

fn prepare_argv(raw_args: Vec<String>) -> (Vec<String>, ErrorFormat) {
    let sub_name = match raw_args.first().map(String::as_str) {
        Some("-h" | "--help" | "help") => None,
        Some(
            sub @ ("run" | "replay" | "step" | "continue" | "runs" | "inspect" | "doc" | "auth"
            | "login" | "models" | "serve" | "mcp" | "service"),
        ) => Some((sub, 1)),
        _ => Some(("run", 0)),
    };

    let cmd = RawCli::command();
    let Some((name, offset)) = sub_name else {
        let mut argv = Vec::with_capacity(raw_args.len() + 1);
        argv.push(String::from("runvil"));
        argv.extend(raw_args);
        return (argv, ErrorFormat::Text);
    };

    let sub_slice = &raw_args[offset..];
    let Some(sub_cmd) = cmd.find_subcommand(name) else {
        let mut argv = Vec::with_capacity(raw_args.len() + 1);
        argv.push(String::from("runvil"));
        argv.extend(raw_args);
        return (argv, ErrorFormat::Text);
    };

    let hint_format = detect_error_format(sub_cmd, sub_slice);
    let mut argv = Vec::with_capacity(sub_slice.len() + 2);
    argv.push(String::from("runvil"));
    argv.push(String::from(name));
    if matches!(name, "run" | "replay" | "step" | "continue") {
        argv.extend(normalize_trace_args(sub_cmd, sub_slice));
    } else {
        argv.extend(raw_args.into_iter().skip(offset));
    }
    (argv, hint_format)
}

fn finish_parse(command: RawCommand) -> Result<ParseOutcome, CliError> {
    match command {
        RawCommand::Run(raw) => {
            let common = raw.common.into_common();
            let Some(prompt) = raw.prompt.into_path() else {
                return Err(CliError {
                    message: String::from("missing required prompt file"),
                    fix: String::from(
                        "Pass a Runvil prompt path: `runvil <PROMPT_FILE> [OPTIONS]`.",
                    ),
                    error_format: common.error_format,
                });
            };
            let (req, no_keyring, error_format) =
                common.into_request(Some(prompt), raw.check, None);
            Ok(ParseOutcome::Run {
                request: Box::new(req),
                no_keyring,
                error_format,
            })
        }
        RawCommand::Replay(raw) | RawCommand::Continue(raw) => {
            let spec = ReplaySpec {
                parent_run_id: raw.run_id,
                fork_point: raw.cutoff.into_fork_point(),
            };
            let (req, no_keyring, error_format) =
                raw.common
                    .into_common()
                    .into_request(raw.prompt.into_path(), false, Some(spec));
            Ok(ParseOutcome::Run {
                request: Box::new(req),
                no_keyring,
                error_format,
            })
        }
        RawCommand::Step(raw) => {
            let task_id = raw.replay.common.task_id.clone();
            let mut common = raw.replay.common.into_common();
            if raw.effect {
                common.stop = Some(StopCondition::NextEffect { task_id });
            } else if common.stop.is_none() {
                common.stop = Some(StopCondition::NextSection { task_id });
            }
            let spec = ReplaySpec {
                parent_run_id: raw.replay.run_id,
                fork_point: raw.replay.cutoff.into_fork_point(),
            };
            let (req, no_keyring, error_format) =
                common.into_request(raw.replay.prompt.into_path(), false, Some(spec));
            Ok(ParseOutcome::Run {
                request: Box::new(req),
                no_keyring,
                error_format,
            })
        }
        RawCommand::Runs(runs) => Ok(ParseOutcome::Runs(runs)),
        RawCommand::Inspect(inspect) => Ok(ParseOutcome::Inspect(inspect)),
        RawCommand::Doc(doc) => Ok(ParseOutcome::Doc(doc)),
        RawCommand::Auth(auth) => Ok(ParseOutcome::Auth(auth)),
        RawCommand::Models(models) => Ok(ParseOutcome::Models(models)),
        RawCommand::Serve(serve) => Ok(ParseOutcome::Serve(serve)),
        RawCommand::Mcp(mcp) => Ok(ParseOutcome::Mcp(mcp)),
        RawCommand::Service(service) => Ok(ParseOutcome::Service(service)),
        RawCommand::Login(login) => {
            let action = match login.provider.as_deref() {
                Some(p) if p.eq_ignore_ascii_case("openrouter") => {
                    Some(AuthSubcommand::Login(AuthLoginArgs {
                        provider: String::from("openrouter"),
                        no_open: login.no_open,
                        error_format: login.error_format,
                    }))
                }
                _ => Some(AuthSubcommand::Ui(AuthUiArgs {
                    focus: login.provider,
                    no_open: login.no_open,
                    error_format: login.error_format,
                })),
            };
            Ok(ParseOutcome::Auth(Box::new(AuthArgs {
                action,
                focus: None,
                no_open: login.no_open,
                error_format: login.error_format,
            })))
        }
    }
}

#[derive(Parser)]
#[command(
    name = "runvil",
    about = "Standalone CLI Host and MCP daemon for running, checking, recording, replaying, and debugging Runvil .md prompts (use `--help-model` for a model entry card)",
    disable_version_flag = true
)]
struct RawCli {
    #[command(subcommand)]
    command: RawCommand,
}

#[derive(Subcommand)]
enum RawCommand {
    #[command(about = "Run or statically check a Runvil prompt (default subcommand)")]
    Run(Box<RawRunArgs>),
    #[command(about = "Replay a recorded run prefix from the journal and continue live")]
    Replay(Box<RawReplayArgs>),
    #[command(about = "Step one live section (or effect with --effect) from a recorded run")]
    Step(Box<RawStepArgs>),
    #[command(about = "Continue a paused run live to completion or the next breakpoint")]
    Continue(Box<RawReplayArgs>),
    #[command(about = "List runs recorded in the SQLite journal")]
    Runs(RunsArgs),
    #[command(
        about = "Inspect metadata, timeline, usage, events, effects, and stores of a recorded run"
    )]
    Inspect(Box<InspectArgs>),
    #[command(
        about = "Print Markdown CLI, language, Pack, and tool documentation (`index`, `all`, `cli`, `engine`, `<pack>`, `<pack>/<tool>`)"
    )]
    Doc(Box<DocArgs>),
    #[command(
        about = "Manage API keys in the OS keyring / encrypted vault or launch the local browser console"
    )]
    Auth(Box<AuthArgs>),
    #[command(
        about = "Open the Runvil Credentials browser console (or mint an OpenRouter key via PKCE)"
    )]
    Login(Box<TopLoginArgs>),
    #[command(
        about = "List available provider models or inspect/assign model roles (`default`, `strong`, `small`, `fast`, `creative`)"
    )]
    Models(Box<ModelsArgs>),
    #[command(
        about = "Run the single-process localhost Streamable HTTP MCP daemon (shared rate pacers & Brave Search queue)"
    )]
    Serve(Box<ServeArgs>),
    #[command(
        about = "Lightweight stdio MCP bridge that auto-starts and multiplexes onto `runvil serve`"
    )]
    Mcp(Box<McpArgs>),
    #[command(
        about = "Install, inspect, start, stop, or remove `runvil serve` as an OS user background service"
    )]
    Service(Box<ServiceArgs>),
}

#[derive(Args)]
struct RawPromptArg {
    #[arg(
        value_name = "PROMPT_FILE",
        conflicts_with = "prompt_flag",
        value_parser = parse_non_empty_path,
        help = "Runvil .md prompt file"
    )]
    prompt_pos: Option<PathBuf>,
    #[arg(
        long = "prompt",
        value_name = "PATH",
        value_parser = parse_non_empty_path,
        help = "Runvil .md prompt file (alias for <PROMPT_FILE>)"
    )]
    prompt_flag: Option<PathBuf>,
}

impl RawPromptArg {
    fn into_path(self) -> Option<PathBuf> {
        self.prompt_pos.or(self.prompt_flag)
    }
}

#[derive(Args)]
struct RawRunArgs {
    #[command(flatten)]
    prompt: RawPromptArg,
    #[arg(
        long,
        help = "Validate prompt, includes, plugins, and input offline, then exit"
    )]
    check: bool,
    #[command(flatten)]
    common: RawCommonRunArgs,
}

#[derive(Args)]
struct RawReplayArgs {
    #[arg(
        value_name = "RUN_ID",
        allow_negative_numbers = true,
        value_parser = parse_run_id,
        help = "Recorded parent run id from `runvil runs`"
    )]
    run_id: RunId,
    #[command(flatten)]
    prompt: RawPromptArg,
    #[command(flatten)]
    cutoff: RawReplayCutoffArgs,
    #[command(flatten)]
    common: RawCommonRunArgs,
}

#[derive(Args)]
struct RawStepArgs {
    #[command(flatten)]
    replay: RawReplayArgs,
    #[arg(
        long,
        conflicts_with = "breakpoint",
        help = "Step one live effect answer instead of one section"
    )]
    effect: bool,
}

#[derive(Args)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "CLI flag table mirrors documented boolean switches"
)]
struct RawCommonRunArgs {
    #[arg(
        long,
        value_name = "TEXT",
        conflicts_with = "input_file",
        allow_hyphen_values = true,
        help = "Short inline text or JSON object input (conflicts with --input-file)"
    )]
    input: Option<String>,
    #[arg(
        long = "input-file",
        value_name = "PATH",
        allow_hyphen_values = true,
        value_parser = parse_input_file,
        help = "UTF-8 JSON input file, or - to read JSON from stdin"
    )]
    input_file: Option<InputSource>,
    #[arg(
        short = 'o',
        long = "output",
        value_name = "PATH",
        value_parser = parse_non_empty_path,
        help = "Write final markdown output atomically to PATH (default: stdout)"
    )]
    output: Option<PathBuf>,
    #[arg(
        long = "include-dir",
        visible_alias = "prompts-dir",
        value_name = "DIR",
        value_parser = parse_non_empty_path,
        help = "Add prompt search directory for prompts: includes (repeatable)"
    )]
    include_dirs: Vec<PathBuf>,
    #[arg(
        long = "plugins-dir",
        value_name = "DIR",
        value_parser = parse_non_empty_path,
        help = "Search DIR for C-ABI library plugins after prompt dir (repeatable)"
    )]
    plugin_dirs: Vec<PathBuf>,
    #[arg(
        long = "plugin",
        value_name = "PATH",
        value_parser = parse_non_empty_path,
        help = "Explicit C-ABI library plugin allowlist file (repeatable)"
    )]
    plugin_files: Vec<PathBuf>,
    #[arg(
        long = "no-user-plugins",
        help = "Disable plugin discovery in ~/.runvil/plugins"
    )]
    no_user_plugins: bool,
    #[arg(
        long = "no-system-plugins",
        help = "Disable plugin discovery in the system Runvil plugins directory"
    )]
    no_system_plugins: bool,
    #[arg(
        long = "no-default-plugins",
        help = "Disable ~/.runvil/plugins, system plugins dir, and built-in plugins"
    )]
    no_default_plugins: bool,
    #[arg(long, help = "Run prompt with OfflineBroker (zero LLM calls)")]
    offline: bool,
    #[arg(
        long = "no-keyring",
        help = "Skip OS keyring and encrypted vault credential lookups for this run"
    )]
    no_keyring: bool,
    #[arg(
        long,
        value_name = "PATH",
        num_args = 0..=1,
        default_missing_value = "-",
        allow_hyphen_values = true,
        value_parser = parse_trace_value,
        help = "Stream redacted JSONL trace to PATH, or stderr if omitted or -"
    )]
    trace: Option<TraceTarget>,
    #[arg(
        long,
        value_name = "DIR",
        value_parser = parse_non_empty_path,
        help = "Expose DIR as the run filesystem root (default: memory VFS)"
    )]
    workdir: Option<PathBuf>,
    #[arg(
        long = "gateway-url",
        value_name = "URL",
        value_parser = parse_non_empty_string,
        help = "Runvil Gateway base URL (overrides RUNVIL_GATEWAY_URL)"
    )]
    gateway_url: Option<String>,
    #[arg(
        long = "gateway-key",
        value_name = "KEY",
        value_parser = parse_non_empty_string,
        help = "Gateway bearer key (overrides RUNVIL_GATEWAY_API_KEY)"
    )]
    gateway_key: Option<String>,
    #[arg(
        long = "brave-key",
        value_name = "KEY",
        value_parser = parse_non_empty_string,
        help = "Brave Search API key for direct web/search (overrides BRAVE_API_KEY)"
    )]
    brave_key: Option<String>,
    #[arg(
        long = "search-rps",
        value_name = "RPS",
        allow_hyphen_values = true,
        value_parser = parse_search_rps,
        help = "Positive finite web/search requests-per-second limit (overrides RUNVIL_SEARCH_RPS)"
    )]
    search_rps: Option<f64>,
    #[arg(
        long,
        value_name = "NAME",
        value_parser = parse_non_empty_string,
        help = "Model binding (overrides RUNVIL_MODEL); `<provider>/<model>` routes directly unless `--gateway-url` is set"
    )]
    model: Option<String>,
    #[arg(
        long = "role",
        value_name = "ROLE=MODEL",
        value_parser = parse_role_spec,
        help = "Bind a model role (`default`, `strong`, `small`, `fast`, `creative`) to `<provider>/<model>` (repeatable)"
    )]
    roles: Vec<(String, String)>,
    #[arg(
        long = "timeout",
        value_name = "SECONDS",
        value_parser = parse_positive_u64,
        help = "Hard wall-clock timeout in seconds"
    )]
    timeout: Option<NonZeroU64>,
    #[arg(
        long,
        value_name = "PATH",
        value_parser = parse_non_empty_path,
        help = "Record or read SQLite journal at PATH (overrides RUNVIL_JOURNAL; default `.runvil/journal.db`)"
    )]
    journal: Option<PathBuf>,
    #[command(flatten)]
    stop: RawStopArgs,
    #[arg(
        long = "task",
        value_name = "TASK_ID",
        value_parser = parse_non_empty_string,
        help = "Restrict breakpoint or step to one task/fanout arm (for example `0.1`)"
    )]
    task_id: Option<String>,
    #[arg(
        long = "dump-store",
        value_name = "DIR",
        value_parser = parse_non_empty_path,
        help = "Materialize prompt stores and tool VFS files into DIR after the run"
    )]
    dump_store: Option<PathBuf>,
    #[arg(
        long = "error-format",
        value_enum,
        default_value_t = ErrorFormat::Text,
        value_name = "FMT",
        help = "Diagnostic format on stderr: text (default) or json"
    )]
    error_format: ErrorFormat,
}

impl RawCommonRunArgs {
    fn into_common(self) -> CommonRunArgs {
        let stop = self.stop.into_condition(self.task_id);
        CommonRunArgs {
            input: self.input.map(InputSource::Inline).or(self.input_file),
            output: self.output,
            include_dirs: self.include_dirs,
            plugin_dirs: self.plugin_dirs,
            plugin_files: self.plugin_files,
            no_user_plugins: self.no_user_plugins,
            no_system_plugins: self.no_system_plugins,
            no_default_plugins: self.no_default_plugins,
            offline: self.offline,
            no_keyring: self.no_keyring,
            trace: self.trace,
            workdir: self.workdir,
            gateway_url: self.gateway_url,
            gateway_key: self.gateway_key,
            brave_key: self.brave_key,
            search_rps: self.search_rps,
            model: self.model,
            roles: self.roles,
            timeout: self.timeout,
            journal: self.journal,
            stop,
            dump_store: self.dump_store,
            error_format: self.error_format,
        }
    }
}

#[derive(Args)]
#[group(id = "breakpoint", multiple = false)]
struct RawStopArgs {
    #[arg(
        long = "stop-before",
        value_name = "SECTION",
        value_parser = parse_non_empty_string,
        help = "Pause before entering SECTION (zero effects in SECTION execute)"
    )]
    stop_before: Option<String>,
    #[arg(
        long = "stop-after",
        value_name = "SECTION",
        value_parser = parse_non_empty_string,
        help = "Pause right after SECTION finishes"
    )]
    stop_after: Option<String>,
    #[arg(
        long = "step-section",
        help = "Pause after the first live section finishes"
    )]
    step_section: bool,
    #[arg(
        long = "step-effect",
        help = "Pause after the first live effect answer completes"
    )]
    step_effect: bool,
}

impl RawStopArgs {
    fn into_condition(self, task_id: Option<String>) -> Option<StopCondition> {
        if let Some(section) = self.stop_before {
            Some(StopCondition::BeforeSection { section, task_id })
        } else if let Some(section) = self.stop_after {
            Some(StopCondition::AfterSection { section, task_id })
        } else if self.step_section {
            Some(StopCondition::NextSection { task_id })
        } else if self.step_effect {
            Some(StopCondition::NextEffect { task_id })
        } else {
            None
        }
    }
}

#[derive(Args)]
struct RawReplayCutoffArgs {
    #[command(flatten)]
    kind: RawCutoffKindArgs,
    #[arg(
        long = "until-task",
        value_name = "TASK_ID",
        value_parser = parse_non_empty_string,
        help = "Restrict --until-before / --until-after to one task id"
    )]
    until_task: Option<String>,
    #[arg(
        long,
        value_name = "N",
        default_value_t = NonZeroUsize::MIN,
        value_parser = parse_positive_usize,
        help = "1-based occurrence index for --until-before / --until-after (default: 1)"
    )]
    occurrence: NonZeroUsize,
}

impl RawReplayCutoffArgs {
    fn into_fork_point(self) -> ForkPoint {
        let occurrence = self.occurrence.get();
        if let Some(seq) = self.kind.record {
            ForkPoint::Record(seq)
        } else if let Some(section) = self.kind.before {
            ForkPoint::BeforeSection {
                section,
                task_id: self.until_task,
                occurrence,
            }
        } else if let Some(section) = self.kind.after {
            ForkPoint::AfterSection {
                section,
                task_id: self.until_task,
                occurrence,
            }
        } else {
            ForkPoint::PauseOrEnd
        }
    }
}

#[derive(Args)]
#[group(id = "cutoff", multiple = false)]
struct RawCutoffKindArgs {
    #[arg(
        long = "until-before",
        value_name = "SECTION",
        value_parser = parse_non_empty_string,
        help = "Replay up to right before SECTION starts, then run live"
    )]
    before: Option<String>,
    #[arg(
        long = "until-after",
        value_name = "SECTION",
        value_parser = parse_non_empty_string,
        help = "Replay through SECTION finishing, then run live"
    )]
    after: Option<String>,
    #[arg(
        long = "until-record",
        value_name = "SEQ",
        help = "Replay the first SEQ records (0..SEQ), then run live"
    )]
    record: Option<usize>,
}

fn parse_non_empty_string(raw: &str) -> Result<String, CliValueError> {
    if raw.is_empty() {
        return Err(CliValueError::EmptyValue);
    }
    Ok(raw.to_owned())
}

fn parse_non_empty_path(raw: &str) -> Result<PathBuf, CliValueError> {
    if raw.is_empty() {
        return Err(CliValueError::EmptyPath);
    }
    Ok(PathBuf::from(raw))
}

fn parse_input_file(raw: &str) -> Result<InputSource, CliValueError> {
    if raw.is_empty() {
        return Err(CliValueError::EmptyPath);
    }
    if raw == "-" {
        Ok(InputSource::Stdin)
    } else {
        Ok(InputSource::File(PathBuf::from(raw)))
    }
}

fn parse_trace_value(raw: &str) -> Result<TraceTarget, CliValueError> {
    if raw.is_empty() {
        return Err(CliValueError::EmptyTrace);
    }
    if raw == "-" {
        Ok(TraceTarget::Stderr)
    } else {
        Ok(TraceTarget::File(PathBuf::from(raw)))
    }
}

fn parse_search_rps(raw: &str) -> Result<f64, CliValueError> {
    let Ok(rps) = raw.parse::<f64>() else {
        return Err(CliValueError::InvalidSearchRps(raw.to_owned()));
    };
    if !rps.is_finite() {
        return Err(CliValueError::InvalidSearchRps(raw.to_owned()));
    }
    if rps <= 0.0 {
        return Err(CliValueError::NonPositiveSearchRps(raw.to_owned()));
    }
    RateLimit::per_second(rps).map_err(|_| CliValueError::OutOfRangeSearchRps(raw.to_owned()))?;
    Ok(rps)
}

fn parse_positive_u64(raw: &str) -> Result<NonZeroU64, CliValueError> {
    let parsed = raw
        .parse::<u64>()
        .map_err(|_| CliValueError::InvalidPositiveInt(raw.to_owned()))?;
    NonZeroU64::new(parsed).ok_or(CliValueError::ZeroInt)
}

fn parse_positive_usize(raw: &str) -> Result<NonZeroUsize, CliValueError> {
    let parsed = raw
        .parse::<usize>()
        .map_err(|_| CliValueError::InvalidPositiveInt(raw.to_owned()))?;
    NonZeroUsize::new(parsed).ok_or(CliValueError::ZeroInt)
}

fn parse_run_id(raw: &str) -> Result<RunId, CliValueError> {
    let parsed = raw
        .parse::<i64>()
        .map_err(|_| CliValueError::InvalidRunId(raw.to_owned()))?;
    if parsed <= 0 {
        return Err(CliValueError::NonPositiveRunId(parsed));
    }
    Ok(RunId::from_raw(parsed))
}

fn parse_role_spec(raw: &str) -> Result<(String, String), CliValueError> {
    let Some((role, model)) = raw.split_once('=') else {
        return Err(CliValueError::InvalidRoleSpec(raw.to_owned()));
    };
    let role = role.trim().to_ascii_lowercase();
    let model = model.trim().to_owned();
    if role.is_empty() || model.is_empty() {
        return Err(CliValueError::InvalidRoleSpec(raw.to_owned()));
    }
    Ok((role, model))
}

fn map_clap_error(error: &clap::Error, error_format: ErrorFormat) -> CliError {
    let rendered = error.render().to_string();
    let without_usage = rendered.split("\n\nUsage:").next().unwrap_or(&rendered);
    let trimmed = without_usage
        .split("\n\nFor more information")
        .next()
        .unwrap_or(without_usage)
        .trim();
    let message = trimmed
        .strip_prefix("error: ")
        .unwrap_or(trimmed)
        .to_owned();
    CliError {
        message,
        fix: String::from("Run `runvil --help` to see valid options."),
        error_format,
    }
}

#[derive(Clone, Copy)]
enum ArgStep<'a> {
    DoubleDash,
    Positional(&'a str),
    FlagWithInline(&'a str),
    FlagWithNext(&'a str, &'a str),
    BareFlag(&'a str),
}

struct ArgCursor<'a> {
    cmd: &'a Command,
    args: &'a [String],
    idx: usize,
    positional_only: bool,
}

impl<'a> ArgCursor<'a> {
    fn new(cmd: &'a Command, args: &'a [String]) -> Self {
        Self {
            cmd,
            args,
            idx: 0,
            positional_only: false,
        }
    }

    fn peek_remaining(&self) -> &'a [String] {
        &self.args[self.idx..]
    }

    fn next_step(&mut self) -> Option<ArgStep<'a>> {
        let arg = self.args.get(self.idx)?.as_str();
        self.idx += 1;
        if self.positional_only {
            return Some(ArgStep::Positional(arg));
        }
        if arg == "--" {
            self.positional_only = true;
            return Some(ArgStep::DoubleDash);
        }
        if !arg.starts_with('-') || arg == "-" {
            return Some(ArgStep::Positional(arg));
        }
        if let Some(stripped) = arg.strip_prefix("--").or_else(|| arg.strip_prefix('-')) {
            if stripped.contains('=') {
                return Some(ArgStep::FlagWithInline(arg));
            }
            if flag_takes_required_value(self.cmd, stripped)
                && let Some(val) = self.args.get(self.idx)
            {
                self.idx += 1;
                return Some(ArgStep::FlagWithNext(arg, val.as_str()));
            }
        }
        Some(ArgStep::BareFlag(arg))
    }
}

fn flag_takes_required_value(cmd: &Command, flag_name: &str) -> bool {
    cmd.get_arguments().any(|arg| {
        let matches_name = arg.get_long() == Some(flag_name)
            || arg
                .get_all_aliases()
                .is_some_and(|aliases| aliases.contains(&flag_name))
            || (flag_name.len() == 1 && arg.get_short() == flag_name.chars().next());
        matches_name
            && arg.get_action().takes_values()
            && arg
                .get_num_args()
                .is_none_or(|range| range.min_values() > 0)
    })
}

fn detect_error_format(cmd: &Command, raw_args: &[String]) -> ErrorFormat {
    let mut format = ErrorFormat::Text;
    let mut cursor = ArgCursor::new(cmd, raw_args);
    while let Some(step) = cursor.next_step() {
        match step {
            ArgStep::DoubleDash => break,
            ArgStep::FlagWithInline(arg) => {
                if let Some(val) = arg.strip_prefix("--error-format=") {
                    apply_format_str(val, &mut format);
                }
            }
            ArgStep::FlagWithNext("--error-format", val) => apply_format_str(val, &mut format),
            _ => {}
        }
    }
    format
}

fn apply_format_str(val: &str, format: &mut ErrorFormat) {
    if val == "json" {
        *format = ErrorFormat::Json;
    } else if val == "text" {
        *format = ErrorFormat::Text;
    }
}

fn normalize_trace_args(cmd: &Command, raw_args: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(raw_args.len());
    let mut seen_positional = false;
    let mut cursor = ArgCursor::new(cmd, raw_args);

    while let Some(step) = cursor.next_step() {
        match step {
            ArgStep::DoubleDash => out.push(String::from("--")),
            ArgStep::Positional(pos) => {
                seen_positional = true;
                out.push(pos.to_owned());
            }
            ArgStep::FlagWithInline(arg) => {
                if arg.starts_with("--prompt=") {
                    seen_positional = true;
                }
                out.push(arg.to_owned());
            }
            ArgStep::FlagWithNext(flag, val) => {
                if flag == "--prompt" {
                    seen_positional = true;
                }
                out.push(flag.to_owned());
                out.push(val.to_owned());
            }
            ArgStep::BareFlag("--trace") => {
                let rem = cursor.peek_remaining();
                match rem.first().map(String::as_str) {
                    Some("-") => {
                        let _ = cursor.next_step();
                        out.push(String::from("--trace=-"));
                    }
                    Some(next)
                        if !next.starts_with('-')
                            && (seen_positional || has_positional_after(cmd, &rem[1..])) =>
                    {
                        let _ = cursor.next_step();
                        out.push(String::from("--trace"));
                        out.push(next.to_owned());
                    }
                    _ => out.push(String::from("--trace=-")),
                }
            }
            ArgStep::BareFlag(flag) => out.push(flag.to_owned()),
        }
    }
    out
}

fn has_positional_after(cmd: &Command, remaining: &[String]) -> bool {
    let mut cursor = ArgCursor::new(cmd, remaining);
    while let Some(step) = cursor.next_step() {
        match step {
            ArgStep::Positional(_)
            | ArgStep::FlagWithNext("--prompt", _)
            | ArgStep::BareFlag("--prompt") => return true,
            ArgStep::FlagWithInline(arg) if arg.starts_with("--prompt=") => return true,
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_positional_prompt_and_all_flags() {
        let outcome = parse([
            "prompts/diligence.md",
            "--input",
            "Alphabet Inc.",
            "-o",
            "report.md",
            "--include-dir",
            "./prompts",
            "--prompts-dir=./shared",
            "--plugins-dir",
            "./plugins",
            "--plugin",
            "/srv/plugins/std.so",
            "--no-user-plugins",
            "--no-system-plugins",
            "--no-default-plugins",
            "--check",
            "--offline",
            "--trace",
            "trace.jsonl",
            "--workdir",
            "/tmp/work",
            "--gateway-url=http://127.0.0.1:8189/v1",
            "--gateway-key",
            "secret",
            "--brave-key",
            "brave-secret",
            "--search-rps",
            "2.5",
            "--model",
            "gpt-5",
            "--timeout",
            "180",
            "--error-format",
            "json",
        ])
        .unwrap();

        assert_eq!(
            outcome,
            ParseOutcome::Run {
                request: Box::new(RunRequest {
                    prompt: Some(PathBuf::from("prompts/diligence.md")),
                    check: true,
                    input: Some(InputSource::Inline(String::from("Alphabet Inc."))),
                    output: Some(PathBuf::from("report.md")),
                    include_dirs: vec![PathBuf::from("./prompts"), PathBuf::from("./shared")],
                    workdir: Some(PathBuf::from("/tmp/work")),
                    timeout: NonZeroU64::new(180),
                    trace: Some(TraceTarget::File(PathBuf::from("trace.jsonl"))),
                    plugins: PluginOptions {
                        dirs: vec![PathBuf::from("./plugins")],
                        files: vec![PathBuf::from("/srv/plugins/std.so")],
                        no_user: true,
                        no_system: true,
                        no_default: true,
                    },
                    model: ModelOptions {
                        offline: true,
                        model: Some(String::from("gpt-5")),
                        role_models: std::collections::BTreeMap::new(),
                        stored_role_models: std::collections::BTreeMap::new(),
                        gateway_url: Some(String::from("http://127.0.0.1:8189/v1")),
                        stored_gateway_url: None,
                        gateway_key: Some(String::from("secret")),
                        brave_key: Some(String::from("brave-secret")),
                        search_rps: Some(2.5),
                        provider_keys: std::collections::BTreeMap::new(),
                        provider_urls: std::collections::BTreeMap::new(),
                        extra_providers: Vec::new(),
                    },
                    journal: JournalOptions::default(),
                }),
                no_keyring: false,
                error_format: ErrorFormat::Json,
            }
        );
    }

    #[test]
    fn parses_trace_variants_and_stdin_input_file() {
        let ParseOutcome::Run { request, .. } = parse(["p.md", "--trace"]).unwrap() else {
            panic!("expected Run");
        };
        assert_eq!(request.trace, Some(TraceTarget::Stderr));

        let ParseOutcome::Run { request, .. } =
            parse(["p.md", "--trace", "-", "--input-file", "-"]).unwrap()
        else {
            panic!("expected Run");
        };
        assert_eq!(request.trace, Some(TraceTarget::Stderr));
        assert_eq!(request.input, Some(InputSource::Stdin));

        let ParseOutcome::Run { request, .. } = parse(["--trace", "p.md"]).unwrap() else {
            panic!("expected Run");
        };
        assert_eq!(request.prompt, Some(PathBuf::from("p.md")));
        assert_eq!(request.trace, Some(TraceTarget::Stderr));

        let ParseOutcome::Run { request, .. } = parse(["--trace", "out.jsonl", "p.md"]).unwrap()
        else {
            panic!("expected Run");
        };
        assert_eq!(request.prompt, Some(PathBuf::from("p.md")));
        assert_eq!(
            request.trace,
            Some(TraceTarget::File(PathBuf::from("out.jsonl")))
        );
    }

    #[test]
    fn supports_prompt_alias_and_double_dash_separator() {
        let ParseOutcome::Run { request, .. } =
            parse(["--prompt", "a.md", "--input", "-dash-value"]).unwrap()
        else {
            panic!("expected Run");
        };
        assert_eq!(request.prompt, Some(PathBuf::from("a.md")));
        assert_eq!(
            request.input,
            Some(InputSource::Inline(String::from("-dash-value")))
        );

        let ParseOutcome::Run { request, .. } = parse(["--offline", "--", "-prompt.md"]).unwrap()
        else {
            panic!("expected Run");
        };
        assert_eq!(request.prompt, Some(PathBuf::from("-prompt.md")));
        assert!(request.model.offline);
    }

    #[test]
    fn rejects_invalid_flags_and_preserves_json_error_format() {
        let missing_prompt = parse(["--error-format", "json"]).unwrap_err();
        assert_eq!(missing_prompt.message, "missing required prompt file");
        assert_eq!(missing_prompt.error_format, ErrorFormat::Json);

        let conflict = parse(["a.md", "--input", "x", "--input-file", "in.json"]).unwrap_err();
        assert_eq!(
            conflict.message,
            "the argument '--input <TEXT>' cannot be used with '--input-file <PATH>'"
        );

        let zero_timeout = parse(["a.md", "--timeout", "0"]).unwrap_err();
        assert_eq!(
            zero_timeout.message,
            "invalid value '0' for '--timeout <SECONDS>': must be at least 1"
        );

        for zero_or_neg in ["0", "0.0", "-1", "-0.5"] {
            let err = parse(["a.md", "--search-rps", zero_or_neg]).unwrap_err();
            assert_eq!(
                err.message,
                format!(
                    "invalid value '{zero_or_neg}' for '--search-rps <RPS>': --search-rps must be greater than 0, got {zero_or_neg:?}"
                )
            );
        }
        for bad_rps in ["abc", "NaN", "inf", "-inf", ""] {
            let err = parse(["a.md", "--search-rps", bad_rps]).unwrap_err();
            assert_eq!(
                err.message,
                format!(
                    "invalid value '{bad_rps}' for '--search-rps <RPS>': invalid --search-rps value: {bad_rps:?}"
                )
            );
        }
        for out_of_range in ["1e300", "1e-300"] {
            let err = parse(["a.md", "--search-rps", out_of_range]).unwrap_err();
            assert_eq!(
                err.message,
                format!(
                    "invalid value '{out_of_range}' for '--search-rps <RPS>': --search-rps value out of range: {out_of_range:?}"
                )
            );
        }

        let value_not_format = parse(["--input", "--error-format=json"]).unwrap_err();
        assert_eq!(value_not_format.message, "missing required prompt file");
        assert_eq!(value_not_format.error_format, ErrorFormat::Text);
    }

    #[test]
    fn parses_replay_and_step_subcommands() {
        let ParseOutcome::Run { request, .. } = parse([
            "replay",
            "3",
            "pipe.md",
            "--journal",
            "j.db",
            "--until-after",
            "Step2",
            "--until-task",
            "0",
            "--occurrence",
            "2",
            "--stop-before",
            "Step4",
            "--task",
            "0.1",
            "--dump-store",
            "snap",
        ])
        .unwrap() else {
            panic!("expected Run");
        };
        assert_eq!(request.prompt, Some(PathBuf::from("pipe.md")));
        assert_eq!(
            request.journal.replay,
            Some(ReplaySpec {
                parent_run_id: RunId::from_raw(3),
                fork_point: ForkPoint::AfterSection {
                    section: String::from("Step2"),
                    task_id: Some(String::from("0")),
                    occurrence: 2,
                },
            })
        );
        assert_eq!(
            request.journal.stop,
            Some(StopCondition::BeforeSection {
                section: String::from("Step4"),
                task_id: Some(String::from("0.1")),
            })
        );

        let ParseOutcome::Run {
            request: step_req, ..
        } = parse([
            "step",
            "2",
            "--effect",
            "--journal",
            "j.db",
            "--brave-key=BSA-step-key",
            "--search-rps=0.5",
        ])
        .unwrap()
        else {
            panic!("expected Run for step");
        };
        assert_eq!(
            step_req.journal.stop,
            Some(StopCondition::NextEffect { task_id: None })
        );
        assert_eq!(step_req.model.brave_key.as_deref(), Some("BSA-step-key"));
        assert_eq!(step_req.model.search_rps, Some(0.5));
    }

    #[test]
    fn parses_runs_and_inspect_subcommands() {
        let runs = parse(["runs", "--journal", "j.db", "--json"]).unwrap();
        assert_eq!(
            runs,
            ParseOutcome::Runs(RunsArgs {
                journal: Some(PathBuf::from("j.db")),
                json: true,
                error_format: ErrorFormat::Text,
            })
        );

        let inspect = parse([
            "inspect",
            "2",
            "--journal",
            "j.db",
            "--usage",
            "--top",
            "5",
            "--diff=1",
            "--events",
            "--effects",
            "--store",
            "--at",
            "12",
            "--task",
            "0.1",
            "--json",
        ])
        .unwrap();
        assert_eq!(
            inspect,
            ParseOutcome::Inspect(Box::new(InspectArgs {
                run_id: RunId::from_raw(2),
                journal: Some(PathBuf::from("j.db")),
                usage: true,
                top: NonZeroUsize::new(5),
                diff: Some(RunId::from_raw(1)),
                events: true,
                effects: true,
                store: true,
                vfs: false,
                dump_store: None,
                at: Some(12),
                task_id: Some(String::from("0.1")),
                json: true,
                error_format: ErrorFormat::Text,
            }))
        );
    }

    #[test]
    fn parses_serve_mcp_and_service_subcommands() {
        let serve = parse([
            "serve",
            "--port",
            "8199",
            "--idle-timeout",
            "600",
            "--search-rps",
            "2.5",
            "--no-keyring",
        ])
        .unwrap();
        assert_eq!(
            serve,
            ParseOutcome::Serve(Box::new(ServeArgs {
                port: Some(8199),
                idle_timeout: NonZeroU64::new(600),
                search_rps: Some(2.5),
                no_keyring: true,
                error_format: ErrorFormat::Text,
            }))
        );

        let mcp = parse([
            "mcp",
            "--url",
            "http://127.0.0.1:8190/mcp",
            "--no-autostart",
        ])
        .unwrap();
        assert_eq!(
            mcp,
            ParseOutcome::Mcp(Box::new(McpArgs {
                url: Some(String::from("http://127.0.0.1:8190/mcp")),
                port: None,
                no_autostart: true,
                idle_timeout: None,
                search_rps: None,
                no_keyring: false,
                error_format: ErrorFormat::Text,
            }))
        );

        let svc = parse(["service", "status", "--port", "8195", "--json"]).unwrap();
        assert_eq!(
            svc,
            ParseOutcome::Service(Box::new(ServiceArgs {
                action: ServiceAction::Status,
                port: Some(8195),
                search_rps: None,
                no_keyring: false,
                json: true,
                error_format: ErrorFormat::Text,
            }))
        );
    }
}
