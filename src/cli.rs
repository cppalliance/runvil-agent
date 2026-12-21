use std::path::PathBuf;

use clap::error::ErrorKind;
use clap::{Args, Command, CommandFactory, Parser, Subcommand, ValueEnum};

#[derive(Debug, PartialEq)]
pub enum ParseOutcome {
    Help(String),
    Run(Box<CliArgs>),
    Replay(Box<ReplayArgs>),
    Runs(RunsArgs),
    Inspect(InspectArgs),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForkCutoff {
    PauseOrEnd,
    Record(usize),
    BeforeSection {
        section: String,
        task_id: Option<String>,
        occurrence: usize,
    },
    AfterSection {
        section: String,
        task_id: Option<String>,
        occurrence: usize,
    },
}

#[derive(Debug, Default, PartialEq)]
pub struct CommonRunArgs {
    pub input: Option<InputArg>,
    pub output: Option<PathBuf>,
    pub include_dirs: Vec<PathBuf>,
    pub plugin_dirs: Vec<PathBuf>,
    pub plugin_files: Vec<PathBuf>,
    pub no_user_plugins: bool,
    pub no_system_plugins: bool,
    pub no_default_plugins: bool,
    pub offline: bool,
    pub trace: Option<TraceTarget>,
    pub workdir: Option<PathBuf>,
    pub gateway_url: Option<String>,
    pub gateway_key: Option<String>,
    pub brave_key: Option<String>,
    pub search_rps: Option<f64>,
    pub model: Option<String>,
    pub timeout_secs: Option<u64>,
    pub journal: Option<PathBuf>,
    pub stop: Option<StopArg>,
    pub task_id: Option<String>,
    pub dump_store: Option<PathBuf>,
    pub error_format: ErrorFormat,
}

#[derive(Debug, PartialEq)]
pub struct CliArgs {
    pub prompt: PathBuf,
    pub check: bool,
    pub common: CommonRunArgs,
}

#[derive(Debug, PartialEq)]
pub struct ReplayArgs {
    pub parent_run_id: i64,
    pub prompt_override: Option<PathBuf>,
    pub cutoff: ForkCutoff,
    pub common: CommonRunArgs,
}

#[derive(Debug, PartialEq, Eq)]
pub struct RunsArgs {
    pub journal: Option<PathBuf>,
    pub json: bool,
    pub error_format: ErrorFormat,
}

#[derive(Debug, PartialEq, Eq)]
pub struct InspectArgs {
    pub run_id: i64,
    pub journal: Option<PathBuf>,
    pub usage: bool,
    pub top: Option<usize>,
    pub diff: Option<i64>,
    pub events: bool,
    pub effects: bool,
    pub store: bool,
    pub vfs: bool,
    pub dump_store: Option<PathBuf>,
    pub at: Option<usize>,
    pub task_id: Option<String>,
    pub json: bool,
    pub error_format: ErrorFormat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum ErrorFormat {
    #[default]
    Text,
    Json,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputArg {
    Inline(String),
    File(PathBuf),
    Stdin,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TraceTarget {
    Stderr,
    File(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopArg {
    BeforeSection(String),
    AfterSection(String),
    NextSection,
    NextEffect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchRpsError {
    Invalid,
    NonPositive,
    OutOfRange,
}

#[derive(Debug, PartialEq, Eq)]
pub struct CliError {
    pub message: String,
    pub fix: String,
    pub error_format: ErrorFormat,
}

pub fn validate_search_rps(raw: &str) -> Result<f64, SearchRpsError> {
    let parsed = raw.parse::<f64>().ok().filter(|rps| rps.is_finite());
    let Some(rps) = parsed else {
        return Err(SearchRpsError::Invalid);
    };
    if rps <= 0.0 {
        return Err(SearchRpsError::NonPositive);
    }
    harness_client::RateLimit::per_second(rps).map_err(|_| SearchRpsError::OutOfRange)?;
    Ok(rps)
}

pub fn usage() -> String {
    RawCli::command().render_help().to_string()
}

pub fn parse<I, S>(arguments: I) -> Result<ParseOutcome, CliError>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let raw_args = arguments.into_iter().map(Into::into).collect::<Vec<_>>();
    let (sub_name, sub_slice) = match raw_args.first().map(String::as_str) {
        Some("-h" | "--help" | "help") => (None, raw_args.as_slice()),
        Some(sub @ ("run" | "replay" | "step" | "continue" | "runs" | "inspect")) => {
            (Some(sub), &raw_args[1..])
        }
        _ => (Some("run"), raw_args.as_slice()),
    };

    let cmd = RawCli::command();
    let sub_cmd = sub_name.and_then(|name| cmd.find_subcommand(name));
    let hint_format = sub_cmd
        .map(|sub| detect_error_format(sub, sub_slice))
        .unwrap_or(ErrorFormat::Text);

    let mut argv = Vec::with_capacity(raw_args.len() + 2);
    argv.push(String::from("runvil-agent"));
    match (sub_name, sub_cmd) {
        (Some(name), Some(sub)) => {
            argv.push(String::from(name));
            if matches!(name, "run" | "replay" | "step" | "continue") {
                argv.extend(normalize_trace_args(sub, sub_slice));
            } else {
                argv.extend(sub_slice.iter().cloned());
            }
        }
        _ => argv.extend(raw_args),
    }

    let parsed = match RawCli::try_parse_from(argv) {
        Ok(cli) => cli,
        Err(error) => {
            if error.kind() == ErrorKind::DisplayHelp {
                return Ok(ParseOutcome::Help(error.render().to_string()));
            }
            return Err(map_clap_error(error, hint_format));
        }
    };

    match parsed.command {
        RawCommand::Run(args) => {
            let common = args.common.into_common();
            let Some(prompt) = args.prompt_pos.or(args.prompt_flag) else {
                return Err(CliError {
                    message: String::from("missing required prompt file"),
                    fix: String::from(
                        "Pass a Runvil prompt path: `runvil-agent <PROMPT_FILE> [OPTIONS]`.",
                    ),
                    error_format: common.error_format,
                });
            };
            Ok(ParseOutcome::Run(Box::new(CliArgs {
                prompt,
                check: args.check,
                common,
            })))
        }
        RawCommand::Replay(args) => Ok(ParseOutcome::Replay(Box::new(ReplayArgs {
            parent_run_id: args.run_id,
            prompt_override: args.prompt_pos.or(args.prompt_flag),
            cutoff: args.cutoff.into_cutoff(),
            common: args.common.into_common(),
        }))),
        RawCommand::Step(args) => {
            let mut common = args.common.into_common();
            if args.effect {
                common.stop = Some(StopArg::NextEffect);
            } else if common.stop.is_none() {
                common.stop = Some(StopArg::NextSection);
            }
            Ok(ParseOutcome::Replay(Box::new(ReplayArgs {
                parent_run_id: args.run_id,
                prompt_override: args.prompt_pos.or(args.prompt_flag),
                cutoff: args.cutoff.into_cutoff(),
                common,
            })))
        }
        RawCommand::Continue(args) => Ok(ParseOutcome::Replay(Box::new(ReplayArgs {
            parent_run_id: args.run_id,
            prompt_override: args.prompt_pos.or(args.prompt_flag),
            cutoff: args.cutoff.into_cutoff(),
            common: args.common.into_common(),
        }))),
        RawCommand::Runs(args) => Ok(ParseOutcome::Runs(RunsArgs {
            journal: args.journal,
            json: args.json,
            error_format: args.error_format,
        })),
        RawCommand::Inspect(args) => Ok(ParseOutcome::Inspect(InspectArgs {
            run_id: args.run_id,
            journal: args.journal,
            usage: args.usage,
            top: args.top,
            diff: args.diff,
            events: args.events,
            effects: args.effects,
            store: args.store,
            vfs: args.vfs,
            dump_store: args.dump_store,
            at: args.at,
            task_id: args.task_id,
            json: args.json,
            error_format: args.error_format,
        })),
    }
}

#[derive(Parser)]
#[command(
    name = "runvil-agent",
    about = "Standalone CLI Host for running, checking, recording, replaying, and debugging Runvil .md prompts",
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
    Runs(RawRunsArgs),
    #[command(
        about = "Inspect metadata, timeline, usage, events, effects, and stores of a recorded run"
    )]
    Inspect(RawInspectArgs),
}

#[derive(Args)]
struct RawRunArgs {
    #[arg(
        value_name = "PROMPT_FILE",
        conflicts_with = "prompt_flag",
        value_parser = parse_non_empty_path,
        help = "Entry Runvil .md prompt file"
    )]
    prompt_pos: Option<PathBuf>,
    #[arg(
        long = "prompt",
        value_name = "PATH",
        value_parser = parse_non_empty_path,
        help = "Entry Runvil .md prompt file (alias for <PROMPT_FILE>)"
    )]
    prompt_flag: Option<PathBuf>,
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
        help = "Recorded parent run id from `runvil-agent runs`"
    )]
    run_id: i64,
    #[arg(
        value_name = "PROMPT_FILE",
        conflicts_with = "prompt_flag",
        value_parser = parse_non_empty_path,
        help = "Optional prompt file override (defaults to parent run's prompt)"
    )]
    prompt_pos: Option<PathBuf>,
    #[arg(
        long = "prompt",
        value_name = "PATH",
        value_parser = parse_non_empty_path,
        help = "Optional prompt file override (alias for <PROMPT_FILE>)"
    )]
    prompt_flag: Option<PathBuf>,
    #[command(flatten)]
    cutoff: RawReplayCutoffArgs,
    #[command(flatten)]
    common: RawCommonRunArgs,
}

#[derive(Args)]
struct RawStepArgs {
    #[arg(
        value_name = "RUN_ID",
        allow_negative_numbers = true,
        value_parser = parse_run_id,
        help = "Recorded parent run id from `runvil-agent runs`"
    )]
    run_id: i64,
    #[arg(
        value_name = "PROMPT_FILE",
        conflicts_with = "prompt_flag",
        value_parser = parse_non_empty_path,
        help = "Optional prompt file override (defaults to parent run's prompt)"
    )]
    prompt_pos: Option<PathBuf>,
    #[arg(
        long = "prompt",
        value_name = "PATH",
        value_parser = parse_non_empty_path,
        help = "Optional prompt file override (alias for <PROMPT_FILE>)"
    )]
    prompt_flag: Option<PathBuf>,
    #[arg(
        long,
        conflicts_with = "breakpoint",
        help = "Step one live effect answer instead of one section"
    )]
    effect: bool,
    #[command(flatten)]
    cutoff: RawReplayCutoffArgs,
    #[command(flatten)]
    common: RawCommonRunArgs,
}

#[derive(Args)]
struct RawRunsArgs {
    #[arg(
        long,
        value_name = "PATH",
        value_parser = parse_non_empty_path,
        help = "SQLite journal path (overrides RUNVIL_JOURNAL; default `.runvil/journal.db`)"
    )]
    journal: Option<PathBuf>,
    #[arg(long, help = "Emit redacted JSON output")]
    json: bool,
    #[arg(
        long = "error-format",
        value_enum,
        default_value_t = ErrorFormat::Text,
        value_name = "FMT",
        help = "Diagnostic format on stderr: text (default) or json"
    )]
    error_format: ErrorFormat,
}

#[derive(Args)]
struct RawInspectArgs {
    #[arg(
        value_name = "RUN_ID",
        allow_negative_numbers = true,
        value_parser = parse_run_id,
        help = "Recorded run id from `runvil-agent runs`"
    )]
    run_id: i64,
    #[arg(
        long,
        value_name = "PATH",
        value_parser = parse_non_empty_path,
        help = "SQLite journal path (overrides RUNVIL_JOURNAL; default `.runvil/journal.db`)"
    )]
    journal: Option<PathBuf>,
    #[arg(
        long,
        help = "Show per-section token, cache hit, reasoning, tool, and latency table"
    )]
    usage: bool,
    #[arg(
        long,
        value_name = "N",
        value_parser = parse_positive_usize,
        help = "Rank top N individual model calls by uncached input + output tokens"
    )]
    top: Option<usize>,
    #[arg(
        long,
        value_name = "BASE_RUN_ID",
        allow_negative_numbers = true,
        value_parser = parse_run_id,
        help = "Compare token and latency deltas against BASE_RUN_ID in the same journal"
    )]
    diff: Option<i64>,
    #[arg(long, help = "Include all recorded Event entries")]
    events: bool,
    #[arg(long, help = "Include all recorded Effect and Answer entries")]
    effects: bool,
    #[arg(long, help = "Include full UTF-8 contents of prompt store files")]
    store: bool,
    #[arg(long, help = "Include full UTF-8 contents of tool VFS files")]
    vfs: bool,
    #[arg(
        long = "dump-store",
        value_name = "DIR",
        value_parser = parse_non_empty_path,
        help = "Materialize prompt stores and tool VFS files into DIR"
    )]
    dump_store: Option<PathBuf>,
    #[arg(
        long,
        value_name = "SEQ",
        help = "Truncate inspection and store/VFS materialization to records 0..SEQ"
    )]
    at: Option<usize>,
    #[arg(
        long = "task",
        value_name = "TASK_ID",
        value_parser = parse_non_empty_string,
        help = "Filter timeline, events, and effects to one task id (for example `0.1`)"
    )]
    task_id: Option<String>,
    #[arg(long, help = "Emit redacted JSON output")]
    json: bool,
    #[arg(
        long = "error-format",
        value_enum,
        default_value_t = ErrorFormat::Text,
        value_name = "FMT",
        help = "Diagnostic format on stderr: text (default) or json"
    )]
    error_format: ErrorFormat,
}

#[derive(Args)]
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
    input_file: Option<InputArg>,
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
        long = "timeout",
        value_name = "SECONDS",
        value_parser = parse_positive_u64,
        help = "Hard wall-clock timeout in seconds"
    )]
    timeout_secs: Option<u64>,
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
        CommonRunArgs {
            input: self.input.map(InputArg::Inline).or(self.input_file),
            output: self.output,
            include_dirs: self.include_dirs,
            plugin_dirs: self.plugin_dirs,
            plugin_files: self.plugin_files,
            no_user_plugins: self.no_user_plugins,
            no_system_plugins: self.no_system_plugins,
            no_default_plugins: self.no_default_plugins,
            offline: self.offline,
            trace: self.trace,
            workdir: self.workdir,
            gateway_url: self.gateway_url,
            gateway_key: self.gateway_key,
            brave_key: self.brave_key,
            search_rps: self.search_rps,
            model: self.model,
            timeout_secs: self.timeout_secs,
            journal: self.journal,
            stop: self.stop.into_stop(),
            task_id: self.task_id,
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
    fn into_stop(self) -> Option<StopArg> {
        if let Some(section) = self.stop_before {
            Some(StopArg::BeforeSection(section))
        } else if let Some(section) = self.stop_after {
            Some(StopArg::AfterSection(section))
        } else if self.step_section {
            Some(StopArg::NextSection)
        } else if self.step_effect {
            Some(StopArg::NextEffect)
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
        default_value_t = 1,
        value_parser = parse_positive_usize,
        help = "1-based occurrence index for --until-before / --until-after (default: 1)"
    )]
    occurrence: usize,
}

impl RawReplayCutoffArgs {
    fn into_cutoff(self) -> ForkCutoff {
        if let Some(seq) = self.kind.until_record {
            ForkCutoff::Record(seq)
        } else if let Some(section) = self.kind.until_before {
            ForkCutoff::BeforeSection {
                section,
                task_id: self.until_task,
                occurrence: self.occurrence,
            }
        } else if let Some(section) = self.kind.until_after {
            ForkCutoff::AfterSection {
                section,
                task_id: self.until_task,
                occurrence: self.occurrence,
            }
        } else {
            ForkCutoff::PauseOrEnd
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
    until_before: Option<String>,
    #[arg(
        long = "until-after",
        value_name = "SECTION",
        value_parser = parse_non_empty_string,
        help = "Replay through SECTION finishing, then run live"
    )]
    until_after: Option<String>,
    #[arg(
        long = "until-record",
        value_name = "SEQ",
        help = "Replay the first SEQ records (0..SEQ), then run live"
    )]
    until_record: Option<usize>,
}

fn parse_non_empty_string(raw: &str) -> Result<String, String> {
    if raw.is_empty() {
        return Err(String::from("value must not be empty"));
    }
    Ok(raw.to_owned())
}

fn parse_non_empty_path(raw: &str) -> Result<PathBuf, String> {
    if raw.is_empty() {
        return Err(String::from("path must not be empty"));
    }
    Ok(PathBuf::from(raw))
}

fn parse_input_file(raw: &str) -> Result<InputArg, String> {
    if raw.is_empty() {
        return Err(String::from("path must not be empty"));
    }
    if raw == "-" {
        Ok(InputArg::Stdin)
    } else {
        Ok(InputArg::File(PathBuf::from(raw)))
    }
}

fn parse_trace_value(raw: &str) -> Result<TraceTarget, String> {
    if raw.is_empty() {
        return Err(String::from("--trace= value must not be empty"));
    }
    if raw == "-" {
        Ok(TraceTarget::Stderr)
    } else {
        Ok(TraceTarget::File(PathBuf::from(raw)))
    }
}

fn parse_search_rps(raw: &str) -> Result<f64, String> {
    validate_search_rps(raw).map_err(|kind| match kind {
        SearchRpsError::Invalid => format!("invalid --search-rps value: {raw:?}"),
        SearchRpsError::NonPositive => {
            format!("--search-rps must be greater than 0, got {raw:?}")
        }
        SearchRpsError::OutOfRange => format!("--search-rps value out of range: {raw:?}"),
    })
}

fn parse_positive_u64(raw: &str) -> Result<u64, String> {
    let parsed = raw
        .parse::<u64>()
        .map_err(|_| format!("must be a positive integer, got {raw:?}"))?;
    if parsed == 0 {
        return Err(String::from("must be at least 1"));
    }
    Ok(parsed)
}

fn parse_positive_usize(raw: &str) -> Result<usize, String> {
    let parsed = raw
        .parse::<usize>()
        .map_err(|_| format!("must be a positive integer, got {raw:?}"))?;
    if parsed == 0 {
        return Err(String::from("must be at least 1"));
    }
    Ok(parsed)
}

fn parse_run_id(raw: &str) -> Result<i64, String> {
    let parsed = raw
        .parse::<i64>()
        .map_err(|_| format!("invalid run id: {raw:?}"))?;
    if parsed <= 0 {
        return Err(format!("run id must be a positive integer, got {parsed}"));
    }
    Ok(parsed)
}

fn map_clap_error(error: clap::Error, error_format: ErrorFormat) -> CliError {
    let rendered = error.render().to_string();
    let trimmed = rendered
        .split("\n\nUsage:")
        .next()
        .unwrap_or(&rendered)
        .split("\n\nFor more information")
        .next()
        .unwrap_or(&rendered)
        .trim();
    let message = trimmed
        .strip_prefix("error: ")
        .unwrap_or(trimmed)
        .to_owned();
    CliError {
        message,
        fix: String::from("Run `runvil-agent --help` to see valid options."),
        error_format,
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
    let mut i = 0;
    while i < raw_args.len() {
        let arg = &raw_args[i];
        if arg == "--" {
            break;
        }
        if let Some(value) = arg.strip_prefix("--error-format=") {
            if value == "json" {
                format = ErrorFormat::Json;
            } else if value == "text" {
                format = ErrorFormat::Text;
            }
            i += 1;
            continue;
        }
        if arg == "--error-format" && i + 1 < raw_args.len() {
            if raw_args[i + 1] == "json" {
                format = ErrorFormat::Json;
            } else if raw_args[i + 1] == "text" {
                format = ErrorFormat::Text;
            }
            i += 2;
            continue;
        }
        if let Some(stripped) = arg.strip_prefix("--").or_else(|| arg.strip_prefix('-'))
            && !stripped.contains('=')
            && flag_takes_required_value(cmd, stripped)
            && i + 1 < raw_args.len()
        {
            i += 2;
            continue;
        }
        i += 1;
    }
    format
}

fn normalize_trace_args(cmd: &Command, raw_args: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(raw_args.len());
    let mut seen_positional = false;
    let mut positional_only = false;
    let mut i = 0;
    while i < raw_args.len() {
        let arg = &raw_args[i];
        if positional_only {
            out.push(arg.clone());
            i += 1;
            continue;
        }
        if arg == "--" {
            positional_only = true;
            out.push(arg.clone());
            i += 1;
            continue;
        }
        if arg == "--trace" {
            match raw_args.get(i + 1) {
                Some(next) if next == "-" => {
                    out.push(String::from("--trace=-"));
                    i += 2;
                }
                Some(next)
                    if !next.starts_with('-')
                        && (seen_positional || has_positional_after(cmd, &raw_args[i + 2..])) =>
                {
                    out.push(arg.clone());
                    out.push(next.clone());
                    i += 2;
                }
                _ => {
                    out.push(String::from("--trace=-"));
                    i += 1;
                }
            }
            continue;
        }
        if !arg.starts_with('-') || arg == "-" {
            seen_positional = true;
            out.push(arg.clone());
            i += 1;
            continue;
        }
        if arg.starts_with("--prompt=") {
            seen_positional = true;
            out.push(arg.clone());
            i += 1;
            continue;
        }
        if arg == "--prompt" {
            seen_positional = true;
            out.push(arg.clone());
            if let Some(next) = raw_args.get(i + 1) {
                out.push(next.clone());
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if let Some(stripped) = arg.strip_prefix("--").or_else(|| arg.strip_prefix('-'))
            && !stripped.contains('=')
            && flag_takes_required_value(cmd, stripped)
            && i + 1 < raw_args.len()
        {
            out.push(arg.clone());
            out.push(raw_args[i + 1].clone());
            i += 2;
            continue;
        }
        out.push(arg.clone());
        i += 1;
    }
    out
}

fn has_positional_after(cmd: &Command, remaining: &[String]) -> bool {
    let mut i = 0;
    let mut positional_only = false;
    while i < remaining.len() {
        let arg = &remaining[i];
        i += 1;
        if !positional_only && arg == "--" {
            positional_only = true;
            continue;
        }
        if positional_only || !arg.starts_with('-') || arg == "-" {
            return true;
        }
        if arg == "--prompt" || arg.starts_with("--prompt=") {
            return true;
        }
        if let Some(stripped) = arg.strip_prefix("--").or_else(|| arg.strip_prefix('-'))
            && !stripped.contains('=')
            && flag_takes_required_value(cmd, stripped)
            && i < remaining.len()
        {
            i += 1;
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
            ParseOutcome::Run(Box::new(CliArgs {
                prompt: PathBuf::from("prompts/diligence.md"),
                check: true,
                common: CommonRunArgs {
                    input: Some(InputArg::Inline(String::from("Alphabet Inc."))),
                    output: Some(PathBuf::from("report.md")),
                    include_dirs: vec![PathBuf::from("./prompts"), PathBuf::from("./shared")],
                    plugin_dirs: vec![PathBuf::from("./plugins")],
                    plugin_files: vec![PathBuf::from("/srv/plugins/std.so")],
                    no_user_plugins: true,
                    no_system_plugins: true,
                    no_default_plugins: true,
                    offline: true,
                    trace: Some(TraceTarget::File(PathBuf::from("trace.jsonl"))),
                    workdir: Some(PathBuf::from("/tmp/work")),
                    gateway_url: Some(String::from("http://127.0.0.1:8189/v1")),
                    gateway_key: Some(String::from("secret")),
                    brave_key: Some(String::from("brave-secret")),
                    search_rps: Some(2.5),
                    model: Some(String::from("gpt-5")),
                    timeout_secs: Some(180),
                    journal: None,
                    stop: None,
                    task_id: None,
                    dump_store: None,
                    error_format: ErrorFormat::Json,
                },
            }))
        );
    }

    #[test]
    fn parses_trace_variants_and_stdin_input_file() {
        let stderr_bare = parse(["p.md", "--trace"]).unwrap();
        let ParseOutcome::Run(args) = stderr_bare else {
            panic!("expected Run");
        };
        assert_eq!(args.common.trace, Some(TraceTarget::Stderr));

        let stderr_dash = parse(["p.md", "--trace", "-", "--input-file", "-"]).unwrap();
        let ParseOutcome::Run(args) = stderr_dash else {
            panic!("expected Run");
        };
        assert_eq!(args.common.trace, Some(TraceTarget::Stderr));
        assert_eq!(args.common.input, Some(InputArg::Stdin));

        let trace_before_prompt = parse(["--trace", "p.md"]).unwrap();
        let ParseOutcome::Run(args) = trace_before_prompt else {
            panic!("expected Run");
        };
        assert_eq!(args.prompt, PathBuf::from("p.md"));
        assert_eq!(args.common.trace, Some(TraceTarget::Stderr));

        let trace_file_before_prompt = parse(["--trace", "out.jsonl", "p.md"]).unwrap();
        let ParseOutcome::Run(args) = trace_file_before_prompt else {
            panic!("expected Run");
        };
        assert_eq!(args.prompt, PathBuf::from("p.md"));
        assert_eq!(
            args.common.trace,
            Some(TraceTarget::File(PathBuf::from("out.jsonl")))
        );
    }

    #[test]
    fn supports_prompt_alias_and_double_dash_separator() {
        let aliased = parse(["--prompt", "a.md", "--input", "-dash-value"]).unwrap();
        let ParseOutcome::Run(args) = aliased else {
            panic!("expected Run");
        };
        assert_eq!(args.prompt, PathBuf::from("a.md"));
        assert_eq!(
            args.common.input,
            Some(InputArg::Inline(String::from("-dash-value")))
        );

        let separated = parse(["--offline", "--", "-prompt.md"]).unwrap();
        let ParseOutcome::Run(args) = separated else {
            panic!("expected Run");
        };
        assert_eq!(args.prompt, PathBuf::from("-prompt.md"));
        assert!(args.common.offline);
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

        let bad_format = parse(["a.md", "--error-format", "yaml"]).unwrap_err();
        assert_eq!(
            bad_format.message,
            "invalid value 'yaml' for '--error-format <FMT>'\n  [possible values: text, json]"
        );

        let extra_pos = parse(["a.md", "b.md"]).unwrap_err();
        assert_eq!(extra_pos.message, "unexpected argument 'b.md' found");

        let empty_key = parse(["a.md", "--gateway-key", ""]).unwrap_err();
        assert_eq!(
            empty_key.message,
            "invalid value '' for '--gateway-key <KEY>': value must not be empty"
        );

        let empty_brave = parse(["a.md", "--brave-key", ""]).unwrap_err();
        assert_eq!(
            empty_brave.message,
            "invalid value '' for '--brave-key <KEY>': value must not be empty"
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
    fn parses_help_flags() {
        let ParseOutcome::Help(short) = parse(["-h"]).unwrap() else {
            panic!("expected Help");
        };
        assert!(!short.is_empty());

        let ParseOutcome::Help(long) = parse(["--help"]).unwrap() else {
            panic!("expected Help");
        };
        assert!(!long.is_empty());
    }

    #[test]
    fn parses_replay_step_continue_runs_and_inspect_subcommands() {
        let replay = parse([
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
        .unwrap();
        let ParseOutcome::Replay(args) = replay else {
            panic!("expected Replay");
        };
        assert_eq!(args.parent_run_id, 3);
        assert_eq!(args.prompt_override, Some(PathBuf::from("pipe.md")));
        assert_eq!(
            args.cutoff,
            ForkCutoff::AfterSection {
                section: String::from("Step2"),
                task_id: Some(String::from("0")),
                occurrence: 2,
            }
        );
        assert_eq!(
            args.common.stop,
            Some(StopArg::BeforeSection(String::from("Step4")))
        );
        assert_eq!(args.common.task_id.as_deref(), Some("0.1"));
        assert_eq!(args.common.dump_store, Some(PathBuf::from("snap")));

        let step = parse([
            "step",
            "2",
            "--effect",
            "--journal",
            "j.db",
            "--brave-key=BSA-step-key",
            "--search-rps=0.5",
        ])
        .unwrap();
        let ParseOutcome::Replay(step_args) = step else {
            panic!("expected Replay for step");
        };
        assert_eq!(step_args.parent_run_id, 2);
        assert_eq!(step_args.cutoff, ForkCutoff::PauseOrEnd);
        assert_eq!(step_args.common.stop, Some(StopArg::NextEffect));
        assert_eq!(step_args.common.brave_key.as_deref(), Some("BSA-step-key"));
        assert_eq!(step_args.common.search_rps, Some(0.5));

        let cont = parse([
            "continue",
            "2",
            "--journal",
            "j.db",
            "--brave-key",
            "BSA-cont-key",
            "--search-rps",
            "4",
        ])
        .unwrap();
        let ParseOutcome::Replay(cont_args) = cont else {
            panic!("expected Replay for continue");
        };
        assert_eq!(cont_args.common.stop, None);
        assert_eq!(cont_args.cutoff, ForkCutoff::PauseOrEnd);
        assert_eq!(cont_args.common.brave_key.as_deref(), Some("BSA-cont-key"));
        assert_eq!(cont_args.common.search_rps, Some(4.0));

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
            ParseOutcome::Inspect(InspectArgs {
                run_id: 2,
                journal: Some(PathBuf::from("j.db")),
                usage: true,
                top: Some(5),
                diff: Some(1),
                events: true,
                effects: true,
                store: true,
                vfs: false,
                dump_store: None,
                at: Some(12),
                task_id: Some(String::from("0.1")),
                json: true,
                error_format: ErrorFormat::Text,
            })
        );

        let zero_top = parse(["inspect", "1", "--top", "0", "--error-format=json"]).unwrap_err();
        assert!(zero_top.message.contains("must be at least 1"));
        assert_eq!(zero_top.error_format, ErrorFormat::Json);

        let bad_top = parse(["inspect", "1", "--top", "abc"]).unwrap_err();
        assert!(bad_top.message.contains("must be a positive integer"));

        let zero_diff = parse(["inspect", "2", "--diff", "0"]).unwrap_err();
        assert!(
            zero_diff
                .message
                .contains("run id must be a positive integer, got 0")
        );

        let bad_diff = parse(["inspect", "2", "--diff", "xyz"]).unwrap_err();
        assert!(bad_diff.message.contains("invalid run id: \"xyz\""));
    }
}
