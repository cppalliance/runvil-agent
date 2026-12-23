//! End-to-end prompt verification, recording, replay, and execution driver.

mod broker;
mod journal;
mod output;

use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use harness_client::{TokioTimer, WebSearchResource};
use runvil::harness::{HostResources, Plugin, PromptSet, RunId, RunRecorder};
use runvil::plugin::{Pack, PackInfo, ToolContext};
use runvil::vfs::{RealBackend, VfsRef};
use runvil::{
    BoxFuture, Error, ErrorCode, ErrorFact, Harness, HelpScope, Host, Prompt, PromptFinder,
    RunControl, RunReport, RunSetup, ToolInfo, ToolOutput, make_tool_error,
};
use runvil_client::{make_failure_error, with_fact};
use runvil_journal::{
    BreakpointHit, Journal, JournalError, Launch, RecordObserver, Session, TokenTotals,
};
use serde_json::Value;

use crate::args::{self, InputSource, OmittedArgsPolicy};
use crate::plugins::{
    DiscoveredPlugins, PluginOptions, PluginSearchConfig, PluginTier, default_user_plugin_dir,
    discover_plugins,
};
use crate::progress::{ProgressObserver, ProgressRecorder, RunCancel, RunProgress};
use crate::prompts::{AgentPromptFinder, PromptDiscovery};
use crate::redact::Redactor;
use crate::sys;
use crate::trace::{NoopRecorder, TraceRecorder, TraceRunHeader, TraceTarget};

pub use self::broker::{CustomProviderSpec, ModelOptions, SharedRuntime};
pub use self::journal::{JournalOptions, ReplaySpec, resolve_journal_path};

const CANCEL_GRACE_WINDOW: Duration = Duration::from_secs(2);
const DROP_GRACE_WINDOW: Duration = Duration::from_millis(250);

/// Request parameters for executing, checking, or replaying a Runvil prompt.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunRequest {
    /// Entry `.md` prompt path (`Some` on `run`; optional override on `replay`).
    pub prompt: Option<PathBuf>,
    /// Validate prompt, includes, plugins, and input offline without running.
    pub check: bool,
    /// Prompt `args:` input source.
    pub input: Option<InputSource>,
    /// Optional destination path for atomic markdown output writing.
    pub output: Option<PathBuf>,
    /// Extra directories searched for `prompts:` includes.
    pub include_dirs: Vec<PathBuf>,
    /// Real filesystem directory mounted as `/` for tool VFS operations.
    pub workdir: Option<PathBuf>,
    /// Hard wall-clock timeout in seconds.
    pub timeout: Option<NonZeroU64>,
    /// Optional JSONL trace destination.
    pub trace: Option<TraceTarget>,
    /// Plugin search and allowlist options.
    pub plugins: PluginOptions,
    /// Model, Gateway, provider, and web-search options.
    pub model: ModelOptions,
    /// SQLite journal, breakpoint, store-dump, and replay options.
    pub journal: JournalOptions,
}

/// Successful completion state of [`execute`].
#[derive(Debug, PartialEq)]
pub enum RunOutcome {
    /// `--check` validation succeeded without executing model or tool calls.
    CheckPassed {
        /// Entry prompt filename.
        prompt_name: String,
        /// Number of transitive `prompts:` includes parsed.
        included_prompts: usize,
        /// Number of active plugins loaded into the Host.
        plugins_loaded: usize,
        /// Non-fatal duplicate prompt or plugin warnings.
        warnings: Vec<String>,
    },
    /// Prompt executed to completion.
    Completed {
        /// Final output text when not written directly to `request.output`.
        output: Option<String>,
        /// Recorded SQLite run id when journaling was active.
        run_id: Option<RunId>,
        /// Aggregated model token and timing totals when journaling was active.
        usage: Option<TokenTotals>,
        /// Materialized store/VFS export directory if `--dump-store` ran.
        dumped_dir: Option<PathBuf>,
        /// Count of exported files under `dumped_dir`.
        dumped_files: usize,
        /// Non-fatal warnings emitted during discovery or journal startup.
        warnings: Vec<String>,
    },
    /// Execution paused cleanly at a configured section or effect breakpoint.
    Paused {
        /// Recorded SQLite run id of the paused run.
        run_id: RunId,
        /// Parent run id when forked via `replay`, `step`, or `continue`.
        parent_run_id: Option<RunId>,
        /// Number of prefix records replayed from `parent_run_id`.
        replayed_records: u64,
        /// Breakpoint hit metadata.
        hit: BreakpointHit,
        /// Materialized store/VFS export directory if `--dump-store` ran.
        dumped_dir: Option<PathBuf>,
        /// Count of exported files under `dumped_dir`.
        dumped_files: usize,
        /// Non-fatal warnings emitted during discovery or journal startup.
        warnings: Vec<String>,
    },
}

/// Categorized failure produced by [`execute`], preserving [`runvil::Error`]
/// and its model-facing `Error::prose` text.
#[derive(Debug)]
pub enum HostError {
    /// Parse, input-validation, or configuration failure before execution.
    Parse {
        /// Underlying Runvil error with `at` resolved to local prompt paths.
        error: Box<Error>,
        /// Extra diagnostic notes (`searched`, `installed_packs`, etc.).
        notes: Vec<(&'static str, String)>,
        /// Extra JSON facts (`installed_packs`, `searched_plugin_dirs`).
        extra_facts: Vec<(&'static str, Value)>,
    },
    /// Plugin discovery or C-ABI load failure.
    Plugin {
        /// Underlying plugin load error.
        error: Box<Error>,
        /// Extra diagnostic notes (`plugin`, `additional_plugin_error`).
        notes: Vec<(&'static str, String)>,
        /// Extra JSON facts.
        extra_facts: Vec<(&'static str, Value)>,
    },
    /// Live runtime, model, tool, VFS, recorder, or output failure.
    Runtime {
        /// Underlying Runvil error with `at` resolved to local prompt paths.
        error: Box<Error>,
        /// Extra diagnostic notes (`installed_packs`, `searched_plugin_dirs`).
        notes: Vec<(&'static str, String)>,
    },
    /// SQLite journal open, read, fork, or export failure.
    Journal {
        /// Stable CLI diagnostic code (`journal.open_failed`, etc.).
        code: &'static str,
        /// Underlying journal error.
        source: Box<JournalError>,
    },
    /// Expected existing SQLite journal file did not exist on `replay`.
    JournalNotFound(PathBuf),
    /// Run exceeded `--timeout` seconds and was canceled.
    TimedOut {
        /// Configured timeout in seconds.
        seconds: u64,
    },
    /// Run was interrupted by `SIGINT` or `SIGTERM`.
    Interrupted {
        /// Signal name (`"SIGINT"` or `"SIGTERM"`).
        signal: &'static str,
    },
}

/// Failure bundle returned by [`execute`], pairing [`HostError`] with the
/// active secret [`Redactor`] and display context.
#[derive(Debug)]
pub struct HostFailure(Box<HostFailureInner>);

#[derive(Debug)]
struct HostFailureInner {
    kind: HostError,
    redactor: Redactor,
    prompt_display: String,
    offline: bool,
}

impl HostFailure {
    /// Builds a [`HostFailure`] with its error kind, redactor, and prompt context.
    #[must_use]
    pub fn new(kind: HostError, redactor: Redactor, prompt_display: String, offline: bool) -> Self {
        Self(Box::new(HostFailureInner {
            kind,
            redactor,
            prompt_display,
            offline,
        }))
    }

    /// Categorized host failure.
    #[must_use]
    pub fn kind(&self) -> &HostError {
        &self.0.kind
    }

    /// Secret redactor populated with CLI, env, and discovered gateway keys.
    #[must_use]
    pub fn redactor(&self) -> &Redactor {
        &self.0.redactor
    }

    /// Entry prompt display path for fix-hint rendering.
    #[must_use]
    pub fn prompt_display(&self) -> &str {
        &self.0.prompt_display
    }

    /// Whether `--offline` was enabled on the request.
    #[must_use]
    pub fn offline(&self) -> bool {
        self.0.offline
    }

    /// Returns the underlying [`runvil::Error`] (including model-facing
    /// `error.prose`) when this failure originated from a Runvil error.
    #[must_use]
    pub fn error(&self) -> Option<&Error> {
        match &self.0.kind {
            HostError::Parse { error, .. }
            | HostError::Plugin { error, .. }
            | HostError::Runtime { error, .. } => Some(error),
            HostError::Journal { .. }
            | HostError::JournalNotFound(_)
            | HostError::TimedOut { .. }
            | HostError::Interrupted { .. } => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CancelCause {
    Timeout(u64),
    Signal(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HostDropMode {
    WaitGracefully,
    BoundedTimeout,
}

struct PreparedAssets {
    discovery: PromptDiscovery,
    step_tiers: Vec<PluginTier>,
    searched_plugin_dirs: Vec<PathBuf>,
    warnings: Vec<String>,
    raw_model: Option<String>,
    search_rps: Option<f64>,
    web_search_cell: Arc<OnceLock<WebSearchResource>>,
}

struct JournalState {
    handle: Option<Journal>,
    session: Option<Session>,
    pre_resolved_args: Option<String>,
    _path_guard: Option<broker::JournalPathGuard>,
}

#[derive(Default)]
struct SharedHooks {
    runtime: Option<SharedRuntime>,
    cancel: Option<RunCancel>,
    progress: Option<RunProgress>,
}

struct ExecEnv {
    request: RunRequest,
    assets: PreparedAssets,
    jstate: JournalState,
    redactor: Redactor,
    hooks: SharedHooks,
}

const CLI_DOC_PACK: PackInfo = PackInfo::new("runvil/cli")
    .description("Command-line flags, subcommands, roles, credentials, and debugging workflows")
    .help(include_str!("../../../docs/cli.md"));

#[derive(Debug)]
struct CliDocPack;

impl Pack for CliDocPack {
    fn tools(&self) -> Vec<ToolInfo> {
        Vec::new()
    }

    fn call<'a>(
        &'a self,
        _cx: ToolContext<'a>,
        _args: Value,
    ) -> BoxFuture<'a, Result<ToolOutput, Error>> {
        Box::pin(async {
            Err(make_tool_error(
                ErrorCode::ToolBackend,
                "runvil/cli offers no tools",
            ))
        })
    }
}

/// Renders Markdown documentation for `topics` (defaulting an empty slice to
/// [`HelpScope::Index`]) over the Plugins configured by `plugins`.
///
/// # Errors
/// Returns [`HostFailure`] if plugin discovery fails or any requested help
/// scope is unknown or unavailable.
pub fn render_help(plugins: &PluginOptions, topics: &[String]) -> Result<String, HostFailure> {
    let redactor = Redactor::from_env(None, None);
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let discovered = discover_plugins(&PluginSearchConfig {
        prompt_dir: cwd,
        cli_dirs: plugins.dirs.clone(),
        cli_files: plugins.files.clone(),
        user_dir: default_user_plugin_dir(),
        system_dir: sys::default_system_plugin_dir(),
        allow_user_dir: !plugins.no_user && !plugins.no_default,
        allow_system_dir: !plugins.no_system && !plugins.no_default,
        allow_builtins: !plugins.no_default,
    })
    .map_err(|error| {
        HostFailure::new(
            HostError::Plugin {
                error: Box::new(error),
                notes: Vec::new(),
                extra_facts: Vec::new(),
            },
            redactor.clone(),
            String::new(),
            true,
        )
    })?;
    let mut builder = Host::builder(Arc::new(PromptSet::new())).with_rust_plugin(|registry| {
        registry.insert(CLI_DOC_PACK, |_: &runvil::packs::PackId| {
            Ok(Arc::new(CliDocPack) as Arc<dyn Pack>)
        })
    });
    for file in &discovered.files {
        builder = builder.with_plugin_file(&file.path);
    }
    if discovered.load_builtins {
        builder = builder
            .with_plugin(runvil_plugin_sdk::entry::<std_plugin::Std>)
            .with_plugin(runvil_plugin_sdk::entry::<web_plugin::Web>)
            .with_plugin(runvil_plugin_sdk::entry::<urls_plugin::Urls>)
            .with_plugin(runvil_plugin_sdk::entry::<lexical_plugin::Lexical>);
    }
    let host = builder.build();
    let scopes: Vec<HelpScope<'_>> = topics.iter().map(|t| HelpScope::from(t.as_str())).collect();
    host.help(&scopes).map_err(|error| {
        let error = if error.code == ErrorCode::InvalidValue {
            with_fact(error, ErrorFact::Reason, "help_scope")
        } else {
            error
        };
        HostFailure::new(
            HostError::Parse {
                error: Box::new(error),
                notes: Vec::new(),
                extra_facts: Vec::new(),
            },
            redactor,
            String::new(),
            true,
        )
    })
}

/// Executes, checks, or replays a Runvil prompt according to `request`.
///
/// # Errors
/// Returns [`HostFailure`] if CLI/environment setup, prompt or plugin
/// discovery, journal opening/forking, prompt parsing, model/tool execution,
/// or output writing fails, or if the run is canceled by timeout or signal.
pub async fn execute(request: RunRequest) -> Result<RunOutcome, HostFailure> {
    let (host, env) = prepare_host_and_env(request, SharedHooks::default()).await?;
    let (result, drop_mode) = execute_with_host(&host, env).await;
    drop_host(host, drop_mode).await;
    result
}

/// Executes, checks, or replays a Runvil prompt using a process-wide
/// [`SharedRuntime`] (sharing rate-limit pacers, optional loopback web-search
/// proxy, and in-process journal path locking), external [`RunCancel`], and
/// optional live [`RunProgress`] observer.
///
/// Unlike [`execute`], this does not install per-run OS signal cancellation
/// listeners; callers steer cancellation explicitly via `cancel`.
///
/// # Errors
/// Returns [`HostFailure`] on setup, parse, plugin, journal, runtime, timeout,
/// or explicit cancellation failure.
pub async fn execute_shared(
    request: RunRequest,
    runtime: &SharedRuntime,
    cancel: RunCancel,
    progress: Option<RunProgress>,
) -> Result<RunOutcome, HostFailure> {
    let hooks = SharedHooks {
        runtime: Some(runtime.clone()),
        cancel: Some(cancel),
        progress,
    };
    let (host, env) = prepare_host_and_env(request, hooks).await?;
    let (result, drop_mode) = execute_with_host(&host, env).await;
    drop_host(host, drop_mode).await;
    result
}

async fn prepare_host_and_env(
    mut request: RunRequest,
    hooks: SharedHooks,
) -> Result<(Arc<Host>, ExecEnv), HostFailure> {
    let mut redactor = Redactor::from_env(
        request.model.gateway_key.as_deref(),
        request.model.brave_key.as_deref(),
    );
    for stored_key in request.model.provider_keys.values() {
        redactor.add_secret(stored_key);
    }
    let offline = request.model.offline;
    let initial_display = request
        .prompt
        .as_ref()
        .map_or_else(String::new, |p| p.to_string_lossy().into_owned());

    let search_rps = match broker::resolve_search_rps(request.model.search_rps) {
        Ok(rps) => rps,
        Err(error) => return Err(parse_failure(error, redactor, initial_display, offline)),
    };

    let (replay_preflight, replay_guard) = match request.journal.replay.take() {
        Some(spec) => {
            let jpath = journal::resolve_journal_path(request.journal.journal.as_deref());
            let guard = match hooks.runtime.as_ref() {
                Some(rt) => match rt.acquire_journal_path(&jpath) {
                    Ok(g) => Some(g),
                    Err(source) => {
                        return Err(HostFailure::new(
                            HostError::Journal {
                                code: "journal.in_use",
                                source: Box::new(source),
                            },
                            redactor,
                            initial_display,
                            offline,
                        ));
                    }
                },
                None => None,
            };
            match journal::load_replay_preflight(request.journal.journal.as_deref(), spec).await {
                Ok(pre) => (Some(pre), guard),
                Err(kind) => {
                    return Err(HostFailure::new(kind, redactor, initial_display, offline));
                }
            }
        }
        None => (None, None),
    };

    let (prompt_path, fallback_args) =
        resolve_entry_and_fallbacks(&mut request, replay_preflight.as_ref());
    let prompt_display = prompt_path.to_string_lossy().into_owned();

    let (discovery, discovered_plugins) = match discover_all(
        prompt_path,
        request.include_dirs.clone(),
        request.plugins.clone(),
    )
    .await
    {
        Ok(pair) => pair,
        Err(kind) => return Err(HostFailure::new(kind, redactor, prompt_display, offline)),
    };

    assemble_host(
        request,
        discovery,
        discovered_plugins,
        fallback_args,
        (replay_preflight, replay_guard),
        search_rps,
        redactor,
        hooks,
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal pipeline stage assembling host and execution environment"
)]
async fn assemble_host(
    mut request: RunRequest,
    discovery: PromptDiscovery,
    discovered_plugins: DiscoveredPlugins,
    fallback_args: Option<String>,
    replay: (
        Option<journal::ReplayPreflight>,
        Option<broker::JournalPathGuard>,
    ),
    search_rps: Option<f64>,
    redactor: Redactor,
    hooks: SharedHooks,
) -> Result<(Arc<Host>, ExecEnv), HostFailure> {
    let offline = request.model.offline;
    let mut warnings = discovery.warnings.clone();
    warnings.extend(discovered_plugins.warnings.clone());
    let raw_model = request
        .model
        .model
        .take()
        .or_else(|| broker::non_empty_env("RUNVIL_MODEL"));

    let jstate = match prepare_journal_state(
        &request,
        &discovery,
        raw_model.as_deref(),
        fallback_args.as_deref(),
        replay.0,
        replay.1,
        hooks.runtime.as_ref(),
    )
    .await
    {
        Ok((state, j_warns)) => {
            warnings.extend(j_warns);
            state
        }
        Err(kind) => {
            return Err(HostFailure::new(
                kind,
                redactor,
                discovery.prompt_display,
                offline,
            ));
        }
    };

    let web_search_cell = Arc::new(OnceLock::<WebSearchResource>::new());
    let resources = match build_resources(Arc::clone(&web_search_cell)) {
        Ok(res) => res,
        Err(error) => {
            return Err(HostFailure::new(
                HostError::Plugin {
                    error: Box::new(error),
                    notes: Vec::new(),
                    extra_facts: Vec::new(),
                },
                redactor,
                discovery.prompt_display,
                offline,
            ));
        }
    };

    let step_tiers: Vec<PluginTier> = discovered_plugins.files.iter().map(|f| f.tier).collect();
    let searched_plugin_dirs = discovered_plugins.searched_dirs.clone();
    let finder = Arc::clone(&discovery.finder);
    let session_for_host = jstate.session.clone();
    let host = match tokio::task::spawn_blocking(move || {
        build_host(
            finder,
            resources,
            &discovered_plugins,
            session_for_host.as_ref(),
        )
    })
    .await
    {
        Ok(host) => host,
        Err(join_err) => {
            let err = make_failure_error(
                ErrorCode::Internal,
                format!("host initialization failed: {join_err}"),
            );
            return Err(HostFailure::new(
                HostError::Runtime {
                    error: Box::new(with_fact(err, ErrorFact::Reason, "host_init")),
                    notes: Vec::new(),
                },
                redactor,
                discovery.prompt_display,
                offline,
            ));
        }
    };

    let assets = PreparedAssets {
        discovery,
        step_tiers,
        searched_plugin_dirs,
        warnings,
        raw_model,
        search_rps,
        web_search_cell,
    };
    Ok((
        host,
        ExecEnv {
            request,
            assets,
            jstate,
            redactor,
            hooks,
        },
    ))
}

async fn drop_host(host: Arc<Host>, mode: HostDropMode) {
    match mode {
        HostDropMode::WaitGracefully => {
            let _ = tokio::task::spawn_blocking(move || drop(host)).await;
        }
        HostDropMode::BoundedTimeout => {
            let _ = tokio::time::timeout(
                DROP_GRACE_WINDOW,
                tokio::task::spawn_blocking(move || drop(host)),
            )
            .await;
        }
    }
}

fn resolve_entry_and_fallbacks(
    request: &mut RunRequest,
    replay_preflight: Option<&journal::ReplayPreflight>,
) -> (PathBuf, Option<String>) {
    if let Some(pre) = replay_preflight {
        let prompt = request
            .prompt
            .take()
            .unwrap_or_else(|| pre.prompt_from_parent.clone());
        if request.model.model.is_none() {
            request.model.model.clone_from(&pre.model_from_parent);
        }
        let fallback_args = request.input.is_none().then(|| pre.fallback_args.clone());
        (prompt, fallback_args)
    } else {
        let prompt = request.prompt.take().unwrap_or_default();
        (prompt, None)
    }
}

async fn discover_all(
    prompt: PathBuf,
    include_dirs: Vec<PathBuf>,
    plugins: PluginOptions,
) -> Result<(PromptDiscovery, DiscoveredPlugins), HostError> {
    tokio::task::spawn_blocking(move || {
        let discovery = AgentPromptFinder::discover(&prompt, &include_dirs).map_err(|error| {
            HostError::Parse {
                error: Box::new(error),
                notes: Vec::new(),
                extra_facts: Vec::new(),
            }
        })?;
        let discovered = discover_plugins(&PluginSearchConfig {
            prompt_dir: discovery.prompt_dir.clone(),
            cli_dirs: plugins.dirs,
            cli_files: plugins.files,
            user_dir: default_user_plugin_dir(),
            system_dir: sys::default_system_plugin_dir(),
            allow_user_dir: !plugins.no_user && !plugins.no_default,
            allow_system_dir: !plugins.no_system && !plugins.no_default,
            allow_builtins: !plugins.no_default,
        })
        .map_err(|error| HostError::Plugin {
            error: Box::new(error),
            notes: Vec::new(),
            extra_facts: Vec::new(),
        })?;
        Ok((discovery, discovered))
    })
    .await
    .map_err(|join_err| HostError::Runtime {
        error: Box::new(with_fact(
            make_failure_error(
                ErrorCode::Internal,
                format!("discovery task failed: {join_err}"),
            ),
            ErrorFact::Reason,
            "host_init",
        )),
        notes: Vec::new(),
    })?
}

async fn prepare_journal_state(
    request: &RunRequest,
    discovery: &PromptDiscovery,
    raw_model: Option<&str>,
    fallback_args: Option<&str>,
    replay_preflight: Option<journal::ReplayPreflight>,
    replay_guard: Option<broker::JournalPathGuard>,
    runtime: Option<&SharedRuntime>,
) -> Result<(JournalState, Vec<String>), HostError> {
    let explicit_journal = journal::explicit_journal_path(request.journal.journal.as_deref());
    let needs_journal = !request.check
        && (explicit_journal.is_some()
            || request.journal.stop.is_some()
            || request.journal.dump_store.is_some()
            || replay_preflight.is_some());
    if !needs_journal {
        return Ok((
            JournalState {
                handle: None,
                session: None,
                pre_resolved_args: None,
                _path_guard: None,
            },
            Vec::new(),
        ));
    }

    let finder = Arc::clone(&discovery.finder);
    let entry_name = discovery.entry_name.clone();
    let pre_parsed = tokio::task::spawn_blocking(move || Prompt::parse(&*finder, &entry_name))
        .await
        .map_err(|join_err| HostError::Runtime {
            error: Box::new(with_fact(
                make_failure_error(
                    ErrorCode::Internal,
                    format!("prompt parse task failed: {join_err}"),
                ),
                ErrorFact::Reason,
                "host_parse",
            )),
            notes: Vec::new(),
        })?
        .map_err(|error| enrich_parse_error(error, discovery, &[], &[]))?;

    let resolved_args = resolve_run_args(
        &pre_parsed,
        request.input.as_ref(),
        fallback_args,
        OmittedArgsPolicy::Validate,
    )
    .map_err(|error| enrich_parse_error(error, discovery, &[], &[]))?;

    let jpath = explicit_journal.unwrap_or_else(journal::default_journal_path);
    let path_guard = if replay_guard.is_some() {
        replay_guard
    } else if let Some(rt) = runtime {
        Some(
            rt.acquire_journal_path(&jpath)
                .map_err(|source| HostError::Journal {
                    code: "journal.in_use",
                    source: Box::new(source),
                })?,
        )
    } else {
        None
    };

    let launch = Launch {
        prompt: discovery.prompt_display.clone(),
        args: resolved_args.clone(),
        model: raw_model.map(str::to_owned),
    };
    let Some(opened) = journal::start_or_fork_session(
        Some(jpath.as_path()),
        replay_preflight,
        launch,
        request.journal.stop.clone(),
    )
    .await?
    else {
        return Ok((
            JournalState {
                handle: None,
                session: None,
                pre_resolved_args: Some(resolved_args),
                _path_guard: path_guard,
            },
            Vec::new(),
        ));
    };

    Ok((
        JournalState {
            handle: Some(opened.journal),
            session: Some(opened.session),
            pre_resolved_args: Some(resolved_args),
            _path_guard: path_guard,
        },
        opened.warnings,
    ))
}

async fn execute_with_host(
    host: &Arc<Host>,
    mut env: ExecEnv,
) -> (Result<RunOutcome, HostFailure>, HostDropMode) {
    let prompt_display = env.assets.discovery.prompt_display.clone();
    let offline = env.request.model.offline;
    let fail = |kind: HostError, redactor: Redactor| {
        (
            Err(HostFailure::new(
                kind,
                redactor,
                prompt_display.clone(),
                offline,
            )),
            HostDropMode::WaitGracefully,
        )
    };

    let (active_plugins, shadow_warnings) =
        match inspect_plugin_reports(host, &env.assets.step_tiers, &env.assets.discovery) {
            Ok(pair) => pair,
            Err(kind) => return fail(kind, env.redactor),
        };
    env.assets.warnings.extend(shadow_warnings);

    let parsed = match parse_with_host(host, &env.assets).await {
        Ok(prompt) => prompt,
        Err(kind) => return fail(kind, env.redactor),
    };

    let included_prompts = parsed.linked().count();
    let args_json = match resolve_or_take_args(
        &env.request,
        &parsed,
        &mut env.jstate,
        &env.assets.discovery,
    ) {
        Ok(json) => json,
        Err(kind) => return fail(kind, env.redactor),
    };

    if env.request.check {
        return (
            Ok(RunOutcome::CheckPassed {
                prompt_name: env.assets.discovery.entry_name,
                included_prompts,
                plugins_loaded: active_plugins.len(),
                warnings: env.assets.warnings,
            }),
            HostDropMode::WaitGracefully,
        );
    }

    let (setup, recorder) = match build_run_setup(
        host,
        &mut env,
        &parsed,
        included_prompts,
        &active_plugins,
        args_json,
    )
    .await
    {
        Ok(pair) => pair,
        Err(kind) => return fail(kind, env.redactor),
    };

    drive_and_finalize(host, parsed, setup, recorder, env).await
}

async fn parse_with_host(
    host: &Arc<Host>,
    assets: &PreparedAssets,
) -> Result<Arc<Prompt>, HostError> {
    let parse_host = Arc::clone(host);
    let parse_name = assets.discovery.entry_name.clone();
    let parsed_result = tokio::task::spawn_blocking(move || parse_host.parse(&parse_name))
        .await
        .map_err(|join_err| HostError::Runtime {
            error: Box::new(with_fact(
                make_failure_error(
                    ErrorCode::Internal,
                    format!("prompt parse task failed: {join_err}"),
                ),
                ErrorFact::Reason,
                "host_parse",
            )),
            notes: Vec::new(),
        })?;
    parsed_result.map_err(|error| {
        let installed_packs = collect_pack_fqns(host);
        enrich_parse_error(
            error,
            &assets.discovery,
            &assets.searched_plugin_dirs,
            &installed_packs,
        )
    })
}

fn resolve_or_take_args(
    request: &RunRequest,
    parsed: &Prompt,
    jstate: &mut JournalState,
    discovery: &PromptDiscovery,
) -> Result<String, HostError> {
    if let Some(resolved) = jstate.pre_resolved_args.take() {
        return Ok(resolved);
    }
    let policy = if request.check {
        OmittedArgsPolicy::AllowEmpty
    } else {
        OmittedArgsPolicy::Validate
    };
    resolve_run_args(parsed, request.input.as_ref(), None, policy)
        .map_err(|error| enrich_parse_error(error, discovery, &[], &[]))
}

async fn build_run_setup(
    host: &Host,
    env: &mut ExecEnv,
    parsed: &Prompt,
    included_prompts: usize,
    active_plugins: &[Arc<Plugin>],
    args_json: String,
) -> Result<(RunSetup, Option<Arc<TraceRecorder>>), HostError> {
    let vfs = build_vfs(env.request.workdir.as_deref())
        .map_err(|error| enrich_parse_error(error, &env.assets.discovery, &[], &[]))?;
    let broker_res = broker::resolve_broker(
        &env.request.model,
        env.assets.raw_model.take(),
        env.assets.search_rps,
        &env.assets.web_search_cell,
        &mut env.redactor,
        env.hooks.runtime.as_ref(),
    )
    .await
    .map_err(|error| {
        let packs = collect_pack_fqns(host);
        enrich_parse_error(
            error,
            &env.assets.discovery,
            &env.assets.searched_plugin_dirs,
            &packs,
        )
    })?;

    let trace_recorder = open_trace_recorder(
        env,
        parsed.frontmatter().name(),
        included_prompts,
        broker_res.gateway_url,
        active_plugins,
    )
    .map_err(|error| HostError::Runtime {
        error: Box::new(error),
        notes: Vec::new(),
    })?;

    let setup = if let Some(ref session) = env.jstate.session {
        let trace_obs = trace_recorder
            .as_ref()
            .map(|rec| Arc::clone(rec) as Arc<dyn RecordObserver>);
        if let Some(ref prog) = env.hooks.progress {
            session.set_observer(Arc::new(ProgressObserver::new(
                trace_obs,
                prog.clone(),
                env.redactor.clone(),
            )));
        } else if let Some(obs) = trace_obs {
            session.set_observer(obs);
        }
        let mut setup = session
            .setup(broker_res.broker, Arc::new(TokioTimer))
            .map_err(|error| enrich_parse_error(error, &env.assets.discovery, &[], &[]))?
            .vfs(vfs)
            .role_models(broker_res.role_models);
        if let Some(model_id) = broker_res.selected_model {
            setup = setup.selected_model(model_id);
        }
        setup
    } else {
        let base_recorder: Arc<dyn RunRecorder> = match &trace_recorder {
            Some(recorder) => Arc::clone(recorder) as Arc<dyn RunRecorder>,
            None => Arc::new(NoopRecorder::new()),
        };
        let recorder: Arc<dyn RunRecorder> = match &env.hooks.progress {
            Some(prog) => Arc::new(ProgressRecorder::new(
                base_recorder,
                prog.clone(),
                env.redactor.clone(),
            )),
            None => base_recorder,
        };
        let mut setup = RunSetup::new(recorder, broker_res.broker, TokioTimer)
            .args(args_json)
            .vfs(vfs)
            .role_models(broker_res.role_models);
        if let Some(model_id) = broker_res.selected_model {
            setup = setup.selected_model(model_id);
        }
        setup
    };

    Ok((setup, trace_recorder))
}

async fn drive_and_finalize(
    host: &Arc<Host>,
    parsed: Arc<Prompt>,
    setup: RunSetup,
    trace_recorder: Option<Arc<TraceRecorder>>,
    env: ExecEnv,
) -> (Result<RunOutcome, HostFailure>, HostDropMode) {
    let prompt_display = env.assets.discovery.prompt_display.clone();
    let offline = env.request.model.offline;
    let harness = Harness::new(Arc::clone(host), parsed, setup);
    let control = harness.control();
    if let Some(ref session) = env.jstate.session
        && let Err(error) = session.bind_control(control.clone())
    {
        return (
            Err(HostFailure::new(
                HostError::Runtime {
                    error: Box::new(with_fact(error, ErrorFact::Reason, "journal_bind")),
                    notes: Vec::new(),
                },
                env.redactor,
                prompt_display,
                offline,
            )),
            HostDropMode::WaitGracefully,
        );
    }

    let mut run_future = Box::pin(harness.run());
    let timeout = env
        .request
        .timeout
        .map(|secs| Duration::from_secs(secs.get()));
    let external_cancel = env.hooks.cancel.clone();
    let report_result =
        match drive_with_limits(&mut run_future, &control, timeout, external_cancel.as_ref()).await
        {
            Ok(res) => res,
            Err(cause) => {
                return handle_cancel(cause, run_future, trace_recorder.as_ref(), env).await;
            }
        };
    drop(run_future);

    let report = match report_result {
        Ok(report) => report,
        Err(error) => {
            if let (Some(journal), Some(run_id)) = (
                env.jstate.handle.as_ref(),
                env.jstate.session.as_ref().and_then(Session::run_id),
            ) {
                let reason = env.redactor.redact_str(&error.message);
                let _ = journal.abandon(run_id, &reason).await;
            }
            let kind = enrich_runtime_error(error, host, &env.assets);
            return (
                Err(HostFailure::new(
                    kind,
                    env.redactor,
                    prompt_display,
                    offline,
                )),
                HostDropMode::WaitGracefully,
            );
        }
    };

    let outcome = finalize_report(report, host, &env.request, env.assets, &env.jstate).await;
    let mapped =
        outcome.map_err(|kind| HostFailure::new(kind, env.redactor, prompt_display, offline));
    (mapped, HostDropMode::WaitGracefully)
}

async fn handle_cancel<F>(
    cause: CancelCause,
    mut run_future: Pin<Box<F>>,
    trace_recorder: Option<&Arc<TraceRecorder>>,
    env: ExecEnv,
) -> (Result<RunOutcome, HostFailure>, HostDropMode)
where
    F: std::future::Future<Output = Result<RunReport, Error>>,
{
    let prompt_display = env.assets.discovery.prompt_display;
    let offline = env.request.model.offline;
    let grace = tokio::time::timeout(CANCEL_GRACE_WINDOW, &mut run_future).await;
    drop(run_future);
    if let Some(recorder) = trace_recorder {
        let reason = match cause {
            CancelCause::Timeout(_) => "timeout",
            CancelCause::Signal(name) => name,
        };
        recorder.emit_forced_cancel(reason);
    }
    let (kind, abandon_msg) = match cause {
        CancelCause::Timeout(seconds) => (
            HostError::TimedOut { seconds },
            format!("run exceeded wall-clock timeout of {seconds}s and was canceled"),
        ),
        CancelCause::Signal(signal) => (
            HostError::Interrupted { signal },
            format!("run canceled by {signal}"),
        ),
    };
    if !matches!(grace, Ok(Ok(_)))
        && let (Some(journal), Some(run_id)) = (
            env.jstate.handle.as_ref(),
            env.jstate.session.as_ref().and_then(Session::run_id),
        )
    {
        let _ = journal.abandon(run_id, &abandon_msg).await;
    }
    let drop_mode = if grace.is_ok() {
        HostDropMode::WaitGracefully
    } else {
        HostDropMode::BoundedTimeout
    };
    (
        Err(HostFailure::new(
            kind,
            env.redactor,
            prompt_display,
            offline,
        )),
        drop_mode,
    )
}

async fn finalize_report(
    report: RunReport,
    host: &Host,
    request: &RunRequest,
    assets: PreparedAssets,
    jstate: &JournalState,
) -> Result<RunOutcome, HostError> {
    if let Some(ref session) = jstate.session
        && let Some(hit) = session.breakpoint_hit()
    {
        let run_id = report.run_id;
        let pause_cutoff = usize::try_from(hit.pause_seq).ok();
        let dump_fut = journal::maybe_dump_store(
            jstate.handle.as_ref(),
            run_id,
            pause_cutoff,
            request.journal.dump_store.as_deref(),
        );
        let info_fut = async {
            match jstate.handle.as_ref() {
                Some(journal) => journal.run_info(run_id).await.map_or((None, 0), |info| {
                    (info.parent_run_id, info.replayed_records)
                }),
                None => (None, 0),
            }
        };
        let (dumped_res, (parent_run_id, replayed_records)) = tokio::join!(dump_fut, info_fut);
        let (dumped_dir, dumped_files) = dumped_res?;
        return Ok(RunOutcome::Paused {
            run_id,
            parent_run_id,
            replayed_records,
            hit,
            dumped_dir,
            dumped_files,
            warnings: assets.warnings,
        });
    }

    let recorded_run_id = jstate.session.as_ref().and_then(Session::run_id);
    let output = match report.result {
        Ok(output) => output,
        Err(error) => {
            // Documented best-effort store export on runtime failure so the primary
            // runtime error is always surfaced cleanly.
            if let Some(run_id) = recorded_run_id {
                let _ = journal::maybe_dump_store(
                    jstate.handle.as_ref(),
                    run_id,
                    None,
                    request.journal.dump_store.as_deref(),
                )
                .await;
            }
            return Err(enrich_runtime_error(error, host, &assets));
        }
    };

    let dump_fut = async {
        match recorded_run_id {
            Some(run_id) => {
                journal::maybe_dump_store(
                    jstate.handle.as_ref(),
                    run_id,
                    None,
                    request.journal.dump_store.as_deref(),
                )
                .await
            }
            None => Ok((None, 0)),
        }
    };
    let usage_fut = async {
        match (jstate.handle.as_ref(), recorded_run_id) {
            (Some(journal), Some(run_id)) => journal
                .usage_report(run_id, None, None)
                .await
                .ok()
                .map(|rep| rep.totals),
            _ => None,
        }
    };
    let (dumped_res, usage) = tokio::join!(dump_fut, usage_fut);
    let (dumped_dir, dumped_files) = dumped_res?;

    if let Some(output_path) = &request.output {
        output::write_output_atomic_async(output_path.clone(), output.clone())
            .await
            .map_err(|error| HostError::Runtime {
                error: Box::new(error),
                notes: Vec::new(),
            })?;
        return Ok(RunOutcome::Completed {
            output: None,
            run_id: recorded_run_id,
            usage,
            dumped_dir,
            dumped_files,
            warnings: assets.warnings,
        });
    }

    Ok(RunOutcome::Completed {
        output: Some(output),
        run_id: recorded_run_id,
        usage,
        dumped_dir,
        dumped_files,
        warnings: assets.warnings,
    })
}

fn open_trace_recorder(
    env: &ExecEnv,
    prompt_name: &str,
    included_prompts: usize,
    gateway_url: Option<String>,
    active_plugins: &[Arc<Plugin>],
) -> Result<Option<Arc<TraceRecorder>>, Error> {
    let Some(target) = env.request.trace.as_ref() else {
        return Ok(None);
    };
    let plugins = active_plugins
        .iter()
        .map(|plugin| format!("{}@{}", plugin.name(), plugin.version()))
        .collect::<Vec<_>>();
    let header = TraceRunHeader {
        prompt: env.assets.discovery.prompt_display.clone(),
        gateway_url,
        offline: env.request.model.offline,
        plugins,
    };
    let recorder = TraceRecorder::open(target, env.redactor.clone(), header)?;
    for plugin in active_plugins {
        recorder.emit_plugin_loaded(plugin.name(), plugin.version(), plugin.source())?;
    }
    recorder.emit_prompt_parsed(
        &env.assets.discovery.prompt_display,
        prompt_name,
        included_prompts,
    )?;
    Ok(Some(Arc::new(recorder)))
}

fn build_resources(
    web_search_cell: Arc<OnceLock<WebSearchResource>>,
) -> Result<HostResources, Error> {
    let mut resources = HostResources::new();
    harness_client::provide_web_search(&mut resources, move || web_search_cell.get().cloned())
        .map_err(|err| with_fact(err, ErrorFact::Reason, "plugin_resources"))?;
    Ok(resources)
}

fn build_host(
    prompts: Arc<AgentPromptFinder>,
    resources: HostResources,
    discovered: &DiscoveredPlugins,
    session: Option<&Session>,
) -> Arc<Host> {
    let mut builder = Host::builder(prompts as Arc<dyn PromptFinder>).with_resources(resources);
    for file in &discovered.files {
        builder = builder.with_plugin_file(&file.path);
    }
    if discovered.load_builtins {
        builder = builder
            .with_plugin(runvil_plugin_sdk::entry::<std_plugin::Std>)
            .with_plugin(runvil_plugin_sdk::entry::<web_plugin::Web>)
            .with_plugin(runvil_plugin_sdk::entry::<urls_plugin::Urls>)
            .with_plugin(runvil_plugin_sdk::entry::<lexical_plugin::Lexical>);
        // .with_plugin(runvil_plugin_sdk::entry::<bashkit_plugin::Bashkit>);
    }
    if let Some(session) = session.cloned() {
        builder = builder.with_rust_plugin(move |registry| session.wrap_packs(registry));
    }
    builder.build()
}

fn resolve_run_args(
    prompt: &Prompt,
    input: Option<&InputSource>,
    fallback_args: Option<&str>,
    policy: OmittedArgsPolicy,
) -> Result<String, Error> {
    if input.is_none()
        && let Some(raw_json) = fallback_args
    {
        return args::resolve_args(
            prompt,
            Some(&InputSource::Inline(raw_json.to_owned())),
            policy,
        );
    }
    args::resolve_args(prompt, input, policy)
}

fn inspect_plugin_reports(
    host: &Host,
    step_tiers: &[PluginTier],
    discovery: &PromptDiscovery,
) -> Result<(Vec<Arc<Plugin>>, Vec<String>), HostError> {
    let mut active_plugins = Vec::new();
    let mut fatal_failures = Vec::new();
    let mut warnings = Vec::new();
    let mut plugin_tiers = BTreeMap::<String, PluginTier>::new();

    for (index, report) in host.plugin_reports().iter().enumerate() {
        let step_tier = step_tiers.get(index).copied();
        let mut shadowed = false;

        for failure in report.failures() {
            let is_pack_conflict = failure.code == ErrorCode::PluginLoadFailed
                && failure
                    .facts
                    .get(&ErrorFact::Reason)
                    .and_then(Value::as_str)
                    == Some("pack");

            let is_builtin_shadow = step_tier.is_none() && is_pack_conflict;
            let is_lower_tier_shadow = step_tier.is_some_and(|tier| {
                is_pack_conflict
                    && report.plugins().iter().any(|plugin| {
                        plugin_tiers
                            .get(plugin.name())
                            .is_some_and(|winner_tier| *winner_tier < tier)
                    })
            });

            if is_builtin_shadow {
                shadowed = true;
            } else if is_lower_tier_shadow {
                shadowed = true;
                if let Some(plugin) = report.plugins().first() {
                    warnings.push(format!(
                        "shadowed duplicate plugin {:?} from lower-priority search tier",
                        plugin.name(),
                    ));
                }
            } else {
                fatal_failures.push(failure);
            }
        }

        if !shadowed {
            for plugin in report.plugins() {
                if let Some(tier) = step_tier {
                    plugin_tiers.entry(plugin.name().to_owned()).or_insert(tier);
                }
                active_plugins.push(Arc::clone(plugin));
            }
        }
    }

    let Some(first) = fatal_failures.first().copied() else {
        return Ok((active_plugins, warnings));
    };

    let prompt_paths = discovery.finder.to_prompt_paths();
    let mut primary = first.clone();
    resolve_error_file_in_place(&mut primary, &prompt_paths);
    let mut notes = Vec::new();
    if let Some(path) = primary.facts.get(&ErrorFact::Path).and_then(Value::as_str) {
        notes.push(("plugin", path.to_owned()));
    }
    for extra in fatal_failures.iter().skip(1) {
        notes.push(("additional_plugin_error", extra.message.clone()));
    }
    Err(HostError::Plugin {
        error: Box::new(primary),
        notes,
        extra_facts: Vec::new(),
    })
}

fn enrich_parse_error(
    mut error: Error,
    discovery: &PromptDiscovery,
    searched_plugin_dirs: &[PathBuf],
    installed_packs: &[String],
) -> HostError {
    let prompt_paths = discovery.finder.to_prompt_paths();
    resolve_error_file_in_place(&mut error, &prompt_paths);

    let is_missing_include = error.code == ErrorCode::NotFound
        && error.at.is_some()
        && error.facts.contains_key(&ErrorFact::Name);
    let mut notes = Vec::new();
    let mut extra_facts = Vec::new();

    if is_missing_include && !discovery.searched_dirs.is_empty() {
        let searched = discovery
            .searched_dirs
            .iter()
            .map(|dir| dir.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(", ");
        notes.push(("searched", searched));
    }

    append_pack_notes(
        &error,
        searched_plugin_dirs,
        installed_packs,
        &mut notes,
        &mut extra_facts,
    );

    HostError::Parse {
        error: Box::new(error),
        notes,
        extra_facts,
    }
}

fn enrich_runtime_error(error: Error, host: &Host, assets: &PreparedAssets) -> HostError {
    let mut error = error;
    let prompt_paths = assets.discovery.finder.to_prompt_paths();
    resolve_error_file_in_place(&mut error, &prompt_paths);

    let installed_packs = collect_pack_fqns(host);
    let mut notes = Vec::new();
    let mut extra_facts = Vec::new();
    append_pack_notes(
        &error,
        &assets.searched_plugin_dirs,
        &installed_packs,
        &mut notes,
        &mut extra_facts,
    );
    HostError::Runtime {
        error: Box::new(error),
        notes,
    }
}

fn append_pack_notes(
    error: &Error,
    searched_plugin_dirs: &[PathBuf],
    installed_packs: &[String],
    notes: &mut Vec<(&'static str, String)>,
    extra_facts: &mut Vec<(&'static str, Value)>,
) {
    let show = !installed_packs.is_empty()
        && ((error.code == ErrorCode::RequirementsUnmet
            && error.facts.get(&ErrorFact::Reason).and_then(Value::as_str)
                != Some("model_absent"))
            || error.code == ErrorCode::UnboundTool);
    if !show {
        return;
    }
    extra_facts.push((
        "installed_packs",
        Value::Array(installed_packs.iter().cloned().map(Value::String).collect()),
    ));
    notes.push(("installed_packs", installed_packs.join(", ")));

    if !searched_plugin_dirs.is_empty() {
        let dirs: Vec<String> = searched_plugin_dirs
            .iter()
            .map(|dir| dir.to_string_lossy().into_owned())
            .collect();
        let joined = dirs.join(", ");
        extra_facts.push((
            "searched_plugin_dirs",
            Value::Array(dirs.into_iter().map(Value::String).collect()),
        ));
        notes.push(("searched_plugin_dirs", joined));
    }
}

fn resolve_error_file_in_place(error: &mut Error, prompt_paths: &BTreeMap<String, PathBuf>) {
    if let Some(at) = &mut error.at
        && let Some(resolved) = prompt_paths.get(&at.file)
    {
        at.file = resolved.to_string_lossy().into_owned();
    }
}

fn parse_failure(
    error: Error,
    redactor: Redactor,
    prompt_display: String,
    offline: bool,
) -> HostFailure {
    HostFailure::new(
        HostError::Parse {
            error: Box::new(error),
            notes: Vec::new(),
            extra_facts: Vec::new(),
        },
        redactor,
        prompt_display,
        offline,
    )
}

fn collect_pack_fqns(host: &Host) -> Vec<String> {
    host.packs().map(|pack| pack.fqn.to_owned()).collect()
}

fn build_vfs(workdir: Option<&Path>) -> Result<VfsRef, Error> {
    let Some(workdir) = workdir else {
        return Ok(VfsRef::default());
    };
    let backend = RealBackend::rooted(workdir).map_err(|vfs_err| {
        let err = make_failure_error(
            ErrorCode::InvalidPath,
            format!("invalid --workdir {}: {vfs_err}", workdir.display()),
        );
        let err = with_fact(err, ErrorFact::Path, workdir.to_string_lossy().into_owned());
        with_fact(err, ErrorFact::Reason, "workdir_invalid")
    })?;
    Ok(VfsRef::builder().mount("/", backend).build())
}

async fn drive_with_limits<F, T>(
    run_future: &mut Pin<Box<F>>,
    control: &RunControl,
    timeout: Option<Duration>,
    external_cancel: Option<&RunCancel>,
) -> Result<T, CancelCause>
where
    F: std::future::Future<Output = T>,
{
    let timeout_secs = timeout.map_or(0, |duration| duration.as_secs());
    let sleep = async {
        match timeout {
            Some(duration) => tokio::time::sleep(duration).await,
            None => std::future::pending::<()>().await,
        }
    };

    if let Some(cancel) = external_cancel {
        tokio::select! {
            biased;
            result = &mut *run_future => Ok(result),
            () = cancel.canceled() => {
                control.cancel();
                Err(CancelCause::Signal("CANCEL"))
            }
            () = sleep => {
                control.cancel();
                Err(CancelCause::Timeout(timeout_secs))
            }
        }
    } else {
        tokio::select! {
            biased;
            result = &mut *run_future => Ok(result),
            () = sleep => {
                control.cancel();
                Err(CancelCause::Timeout(timeout_secs))
            }
            signal = sys::shutdown_signal() => {
                control.cancel();
                Err(CancelCause::Signal(signal))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::fs;

    use runvil_journal::{ForkPoint, StopCondition};
    use serde_json::json;
    use tempfile::TempDir;

    use super::*;

    #[tokio::test]
    async fn runs_model_free_prompt_with_inline_input_and_check_mode() {
        let temp = TempDir::new().unwrap();
        let prompt = temp.path().join("diligence.md");
        fs::write(
            &prompt,
            "---\nname: diligence\ndescription: Echo input\nrunvil: 0\n---\n\n## Answer\n\n```lua\nreturn 'Target: ' .. args.text\n```\n",
        )
        .unwrap();

        let mut check_req = test_request(prompt.clone());
        check_req.check = true;
        check_req.input = Some(InputSource::Inline(String::from("Alphabet Inc.")));
        let checked = execute(check_req).await.unwrap();
        assert_eq!(
            checked,
            RunOutcome::CheckPassed {
                prompt_name: String::from("diligence.md"),
                included_prompts: 0,
                plugins_loaded: 4,
                warnings: Vec::new(),
            }
        );

        let mut run_req = test_request(prompt);
        run_req.model.offline = true;
        run_req.input = Some(InputSource::Inline(String::from("Alphabet Inc.")));
        let ran = execute(run_req).await.unwrap();
        assert_eq!(
            ran,
            RunOutcome::Completed {
                output: Some(String::from("Target: Alphabet Inc.")),
                run_id: None,
                usage: None,
                dumped_dir: None,
                dumped_files: 0,
                warnings: Vec::new(),
            }
        );
    }

    #[tokio::test]
    async fn resolves_include_dirs_in_cli_priority_order_with_duplicate_warning() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path();
        let entry_dir = dir.join("entry");
        let first_inc = dir.join("inc1");
        let second_inc = dir.join("inc2");
        for sub in [&entry_dir, &first_inc, &second_inc] {
            fs::create_dir_all(sub).unwrap();
        }

        fs::write(
            first_inc.join("worker.md"),
            "---\nname: worker\ndescription: First\nrunvil: 0\n---\n\n## Run\n\n```lua\nreturn 'from-first'\n```\n",
        )
        .unwrap();
        fs::write(
            second_inc.join("worker.md"),
            "---\nname: worker\ndescription: Second\nrunvil: 0\n---\n\n## Run\n\n```lua\nreturn 'from-second'\n```\n",
        )
        .unwrap();
        let main = entry_dir.join("main.md");
        fs::write(
            &main,
            "---\nname: main\ndescription: Main\nrunvil: 0\nprompts: [worker.md]\n---\n\n## Run\n\n```lua\nreturn execute('worker.md', {})\n```\n",
        )
        .unwrap();

        let mut req = test_request(main);
        req.model.offline = true;
        req.include_dirs = vec![first_inc.clone(), second_inc.clone()];
        let RunOutcome::Completed {
            output, warnings, ..
        } = execute(req).await.unwrap()
        else {
            panic!("expected Completed");
        };
        assert_eq!(output, Some(String::from("from-first")));
        assert_eq!(
            warnings,
            vec![format!(
                "duplicate prompt \"worker.md\" found in {}; using {}",
                second_inc.to_string_lossy(),
                first_inc.to_string_lossy(),
            )]
        );
    }

    #[tokio::test]
    async fn streams_redacted_jsonl_trace_and_writes_output_atomically() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path();
        let workdir = dir.join("work");
        fs::create_dir_all(&workdir).unwrap();
        fs::write(workdir.join("note.txt"), "hello world").unwrap();

        let prompt = dir.join("main.md");
        fs::write(
            &prompt,
            "---\nname: main\ndescription: Uses plugins\nrunvil: 0\nuses: [std, urls, lexical]\n---\n\n## Run\n\n```lua\nlocal parsed = urls.parse('https://abc.xyz/investor')\nassert(lexical.normalize('  a\u{2014}b  ') == 'a - b')\nlocal text = tools.call('std/read', { path = '/note.txt' })\ntools.call('std/write', { path = '/secret.txt', contents = 'super-secret-key-xyz' })\nlocal sec = tools.call('std/read', { path = '/secret.txt' })\nreturn parsed.host .. '|' .. text .. '|' .. (sec:find('super-secret', 1, true) and 'ok' or 'no')\n```\n",
        )
        .unwrap();

        let out_path = dir.join("out/report.md");
        let trace_path = dir.join("traces/run.jsonl");

        let mut req = test_request(prompt);
        req.model.offline = true;
        req.output = Some(out_path.clone());
        req.trace = Some(TraceTarget::File(trace_path.clone()));
        req.workdir = Some(workdir);
        req.model.gateway_key = Some(String::from("super-secret-key-xyz"));
        let outcome = execute(req).await.unwrap();
        assert!(matches!(
            outcome,
            RunOutcome::Completed { output: None, .. }
        ));
        assert_eq!(
            fs::read_to_string(&out_path).unwrap(),
            "abc.xyz|hello world|ok"
        );

        let trace_text = fs::read_to_string(&trace_path).unwrap();
        assert!(!trace_text.contains("super-secret-key-xyz"), "{trace_text}");
        let records: Vec<Value> = trace_text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(records.first().unwrap()["kind"], json!("plugin_loaded"));
        assert_eq!(records.last().unwrap()["kind"], json!("run_end"));
        assert_eq!(
            records.last().unwrap()["payload"]["status"],
            json!("succeeded")
        );
    }

    #[tokio::test]
    async fn explicit_plugin_failure_surfaces_plugin_load_error_and_prose() {
        let temp = TempDir::new().unwrap();
        let prompt = temp.path().join("p.md");
        fs::write(
            &prompt,
            "---\nname: p\ndescription: P\nrunvil: 0\n---\n\n## Run\n\n```lua\nreturn 'ok'\n```\n",
        )
        .unwrap();

        let mut req = test_request(prompt);
        req.check = true;
        req.plugins.files = vec![temp.path().join("missing_plugin.dylib")];
        let failure = execute(req).await.unwrap_err();
        assert!(matches!(failure.kind(), HostError::Plugin { .. }));
        let err = failure.error().unwrap();
        assert_eq!(err.code, ErrorCode::PluginLoadFailed);
        assert!(!err.prose.is_empty());
    }

    #[test]
    fn direct_provider_slug_without_api_key_preserves_prose() {
        let (spec, upstream) =
            harness_client::resolve_model_slug("stepfun/step-2").expect("stepfun spec");
        if env::var_os(spec.key_env).is_none() {
            let empty = BTreeMap::new();
            let mut redactor = Redactor::default();
            let err = broker::resolve_direct_provider(
                spec,
                upstream,
                "stepfun/step-2",
                &empty,
                &empty,
                &mut redactor,
            )
            .expect_err("missing STEPFUN_API_KEY should return error");
            assert_eq!(err.code, ErrorCode::InvalidValue);
            assert!(err.message.contains(spec.key_env));
            assert!(!err.prose.is_empty());
        }
    }

    #[tokio::test]
    async fn records_journal_pauses_at_breakpoint_dumps_store_and_replays_single_open() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path();
        let journal_path = dir.join("runs.db");
        let dump_dir = dir.join("snap");
        let prompt = dir.join("pipe.md");
        fs::write(
            &prompt,
            "---\nname: pipe\ndescription: Pipeline\nrunvil: 0\n---\n\n\
             ## Step1\n\n```lua\nstore.write('s1.md', 'stage-1-ok')\nvar.s1 = 'stage-1-ok'\n```\n\n\
             ## Step2\n\n```lua\nstore.write('s2.md', var.s1 .. '+stage-2')\nvar.s2 = store.read('s2.md')\n```\n\n\
             ## Step3\n\n```lua\nstore.write('s3.md', 'old-step-3')\nreturn store.read('s3.md')\n```\n",
        )
        .unwrap();

        let mut pause_req = test_request(prompt.clone());
        pause_req.model.offline = true;
        pause_req.journal.journal = Some(journal_path.clone());
        pause_req.journal.stop = Some(StopCondition::AfterSection {
            section: String::from("Step2"),
            task_id: None,
        });
        pause_req.journal.dump_store = Some(dump_dir.clone());
        let RunOutcome::Paused {
            run_id,
            hit,
            dumped_files,
            ..
        } = execute(pause_req).await.unwrap()
        else {
            panic!("expected Paused");
        };
        assert_eq!(hit.section.as_deref(), Some("Step2"));
        assert_eq!(dumped_files, 2);
        assert_eq!(
            fs::read_to_string(dump_dir.join("store/0/s1.md")).unwrap(),
            "stage-1-ok"
        );
        assert!(!dump_dir.join("store/0/s3.md").exists());

        fs::write(
            &prompt,
            "---\nname: pipe\ndescription: Pipeline\nrunvil: 0\n---\n\n\
             ## Step1\n\n```lua\nstore.write('s1.md', 'stage-1-ok')\nvar.s1 = 'stage-1-ok'\n```\n\n\
             ## Step2\n\n```lua\nstore.write('s2.md', var.s1 .. '+stage-2')\nvar.s2 = store.read('s2.md')\n```\n\n\
             ## Step3\n\n```lua\nstore.write('s3.md', store.read('s2.md') .. '+EDITED-3')\nreturn store.read('s3.md')\n```\n",
        )
        .unwrap();

        // Replay with `prompt = None` reads the parent prompt path and forks on one Journal open.
        let mut replay_req = test_request(prompt);
        replay_req.prompt = None;
        replay_req.model.offline = true;
        replay_req.journal.journal = Some(journal_path);
        replay_req.journal.dump_store = Some(dump_dir.clone());
        replay_req.journal.replay = Some(ReplaySpec {
            parent_run_id: run_id,
            fork_point: ForkPoint::PauseOrEnd,
        });
        let RunOutcome::Completed {
            output,
            run_id: run2_id,
            dumped_files: files2,
            ..
        } = execute(replay_req).await.unwrap()
        else {
            panic!("expected Completed");
        };
        assert_ne!(run2_id, Some(run_id));
        assert_eq!(output.as_deref(), Some("stage-1-ok+stage-2+EDITED-3"));
        assert_eq!(files2, 3);
    }

    #[test]
    fn validates_search_rps_from_cli_and_env() {
        assert_eq!(
            broker::resolve_search_rps_with(None, |_| None).unwrap(),
            None
        );
        assert_eq!(
            broker::resolve_search_rps_with(None, |k| {
                (k == "RUNVIL_SEARCH_RPS").then(|| String::from("0.5"))
            })
            .unwrap(),
            Some(0.5)
        );
        assert_eq!(
            broker::resolve_search_rps_with(Some(2.0), |k| {
                (k == "RUNVIL_SEARCH_RPS").then(|| String::from("0"))
            })
            .unwrap(),
            Some(2.0)
        );

        for bad_cli in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let err = broker::resolve_search_rps_with(Some(bad_cli), |_| None).unwrap_err();
            assert_eq!(
                err.facts.get(&ErrorFact::Reason).and_then(Value::as_str),
                Some("cli_search_rps")
            );
        }

        for bad_env in ["0", "-1", "NaN", "inf", "abc", "1e300", "1e-300"] {
            let err = broker::resolve_search_rps_with(None, |k| {
                (k == "RUNVIL_SEARCH_RPS").then(|| String::from(bad_env))
            })
            .unwrap_err();
            assert_eq!(
                err.facts.get(&ErrorFact::Reason).and_then(Value::as_str),
                Some("env_search_rps"),
                "env={bad_env}"
            );
        }
    }

    #[test]
    fn resolves_brave_web_search_and_redacts_cli_and_env_secrets() {
        let env_red = Redactor::from_env_with(None, Some("cli-brave-tok-1"), |k| match k {
            "BRAVE_API_KEY" => Some(String::from("env-brave-tok-2")),
            _ => None,
        });
        assert_eq!(
            env_red.redact_str("cli=cli-brave-tok-1 env=env-brave-tok-2"),
            "cli=[REDACTED] env=[REDACTED]"
        );

        let mut redactor = Redactor::default();
        assert!(
            broker::resolve_brave_web_search_with(None, None, &mut redactor, |_| None)
                .unwrap()
                .is_none()
        );

        let resource = broker::resolve_brave_web_search_with(
            Some("override-brave-key-99"),
            Some(3.0),
            &mut redactor,
            |k| match k {
                "BRAVE_API_KEY" => Some(String::from("ignored-env-brave-key")),
                "BRAVE_SEARCH_BASE_URL" => Some(String::from("http://127.0.0.1:18080/res/v1/")),
                _ => None,
            },
        )
        .unwrap()
        .expect("expected brave resource");
        assert!(resource.is_brave());
        assert_eq!(
            redactor.redact_str("leaked override-brave-key-99!"),
            "leaked [REDACTED]!"
        );
        let serialized = serde_json::to_value(&resource).unwrap();
        assert_eq!(serialized["provider"], json!("brave"));
        assert_eq!(serialized["max_rps"], json!(3.0));

        let bad_base =
            broker::resolve_brave_web_search_with(Some("key"), None, &mut redactor, |k| {
                (k == "BRAVE_SEARCH_BASE_URL").then(|| String::from("ftp://bad.example.com"))
            })
            .unwrap_err();
        assert!(!bad_base.prose.is_empty());
    }

    #[tokio::test]
    async fn offline_mode_keeps_web_search_disabled_and_redacts_brave_key_in_trace() {
        let temp = TempDir::new().unwrap();
        let prompt = temp.path().join("offline_search.md");
        let trace_path = temp.path().join("trace.jsonl");
        let secret = "offline-brave-secret-token-777";
        fs::write(
            &prompt,
            format!(
                "---\nname: offline_search\ndescription: Offline search\nrunvil: 0\nuses: [web]\n---\n\n\
                 ## Run\n\n```lua\nlog('using {secret}')\nlocal ok, err = pcall(tools.call, 'web/search', {{ query = 'rust' }})\nassert(not ok)\nreturn tostring(err)\n```\n"
            ),
        )
        .unwrap();

        let mut req = test_request(prompt);
        req.model.offline = true;
        req.trace = Some(TraceTarget::File(trace_path.clone()));
        req.model.brave_key = Some(String::from(secret));
        req.model.search_rps = Some(5.0);
        let RunOutcome::Completed { output, .. } = execute(req).await.unwrap() else {
            panic!("expected Completed");
        };
        assert!(
            output
                .unwrap()
                .contains("web_search: the host offers no web search right now")
        );
        let trace_text = fs::read_to_string(&trace_path).unwrap();
        assert!(!trace_text.contains(secret), "{trace_text}");
    }

    #[tokio::test]
    async fn shared_runtime_tracks_progress_guards_journal_and_inspects_failure_digest() {
        let temp = TempDir::new().unwrap();
        let prompt = temp.path().join("fail_after_write.md");
        let journal = temp.path().join("j.db");
        fs::write(
            &prompt,
            "---\nname: fail_probe\ndescription: Fail probe\nrunvil: 0\n---\n\n\
             ## Step1\n\n```lua\nstore.write('notes.txt', 'hello from step 1')\nlog('step1 done')\n```\n\n\
             ## Step2\n\n```lua\nerror('boom in step 2')\n```\n",
        )
        .unwrap();

        let runtime = SharedRuntime::new();
        let progress = RunProgress::new();
        let mut req = test_request(prompt);
        req.model.offline = true;
        req.journal.journal = Some(journal.clone());

        // Guard rejects duplicate in-process journal writer on same path.
        let held = runtime.acquire_journal_path(&journal).expect("first lock");
        let err = execute_shared(req.clone(), &runtime, RunCancel::new(), None)
            .await
            .unwrap_err();
        let diag = crate::diagnostics::Diagnostic::from_host_failure(&err);
        assert_eq!(diag.code(), "journal.in_use");
        drop(held);

        // Now run cleanly to failure and inspect live progress + failure digest + store file.
        let err = execute_shared(req, &runtime, RunCancel::new(), Some(progress.clone()))
            .await
            .unwrap_err();
        let diag = crate::diagnostics::Diagnostic::from_host_failure(&err);
        assert_eq!(diag.code(), "lua.runtime");
        let snap = progress.snapshot();
        assert!(snap.sequence >= 2);
        assert_eq!(snap.current_section.as_deref(), Some("Step2"));

        let runs = crate::inspect::list_runs_json(Some(&journal), &Redactor::default())
            .await
            .expect("list runs");
        assert_eq!(runs.as_array().unwrap().len(), 1);
        let run_id = RunId::from_raw(runs[0]["run_id"].as_i64().unwrap());

        let mut query = crate::inspect::InspectQuery::summary(run_id, Some(journal.clone()));
        query.read_store = Some(String::from("notes.txt"));
        let summary = crate::inspect::inspect_run_json(&query, &Redactor::default())
            .await
            .expect("summary");
        assert_eq!(summary["failure"]["failing_section"], "Step2");
        assert!(
            summary["failure"]["replay_hint"]
                .as_str()
                .unwrap()
                .contains("until_before=\"Step2\"")
        );
        assert_eq!(summary["store_file"]["text"], "hello from step 1");

        let mut tail_q = crate::inspect::InspectQuery::summary(run_id, Some(journal));
        tail_q.kind = crate::inspect::InspectKind::Events;
        tail_q.tail = Some(2);
        let events = crate::inspect::inspect_run_json(&tail_q, &Redactor::default())
            .await
            .expect("events");
        assert_eq!(events["events"]["returned"], 2);
    }

    #[test]
    fn shared_runtime_bounds_pacer_leaders_at_64() {
        let runtime = SharedRuntime::new();
        for idx in 0_u8..70 {
            let client = harness_client::DirectClient::with_endpoint(
                "openai",
                harness_client::Dialect::OpenAi,
                "http://127.0.0.1:9999/v1",
                "gpt-test",
                runvil_client::SecretString::new(format!("sk-test-{idx}")).unwrap(),
            )
            .unwrap();
            let _ = runtime.attach_pacer((String::from("openai"), [idx; 32]), client);
        }
        assert_eq!(runtime.pacer_leader_count(), 64);
    }

    fn test_request(prompt: PathBuf) -> RunRequest {
        RunRequest {
            prompt: Some(prompt),
            plugins: PluginOptions {
                no_user: true,
                no_system: true,
                ..PluginOptions::default()
            },
            ..RunRequest::default()
        }
    }
}
