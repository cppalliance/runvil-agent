use std::path::PathBuf;

pub const USAGE: &str = "\
usage:
  runvil-agent [run] <PROMPT_FILE> [OPTIONS]
  runvil-agent replay <RUN_ID> [PROMPT_FILE] [--until-before <SEC> | --until-after <SEC> | --until-record <SEQ>] [OPTIONS]
  runvil-agent step <RUN_ID> [PROMPT_FILE] [--effect] [OPTIONS]
  runvil-agent continue <RUN_ID> [PROMPT_FILE] [OPTIONS]
  runvil-agent runs [--journal <PATH>] [--json]
  runvil-agent inspect <RUN_ID> [--journal <PATH>] [--events] [--effects] [--store] [--vfs] [--dump-store <DIR>] [--at <SEQ>] [--task <ID>] [--json]

run / replay options:
  --prompt <PATH>          Entry Runvil .md prompt file (alias for <PROMPT_FILE>)
  --input <TEXT>           Short inline text or JSON object input (conflicts with --input-file)
  --input-file <PATH>      UTF-8 JSON input file, or - to read JSON from stdin
  -o, --output <PATH>      Write final markdown output atomically to PATH (default: stdout)
  --include-dir <DIR>      Add prompt search directory for prompts: includes (repeatable; alias: --prompts-dir)
  --prompts-dir <DIR>      Alias for --include-dir
  --plugins-dir <DIR>      Search DIR for C-ABI library plugins after prompt dir (repeatable)
  --plugin <PATH>          Explicit C-ABI library plugin allowlist file (repeatable)
  --no-user-plugins        Disable plugin discovery in ~/.runvil/plugins
  --no-system-plugins      Disable plugin discovery in the system Runvil plugins directory
  --no-default-plugins     Disable ~/.runvil/plugins, system plugins dir, and built-in plugins
  --check                  Validate prompt, includes, plugins, and input offline, then exit
  --offline                Run prompt with OfflineBroker (zero LLM calls)
  --trace [PATH]           Stream redacted JSONL trace to PATH, or stderr if omitted or -
  --workdir <DIR>          Expose DIR as the run filesystem root (default: memory VFS)
  --gateway-url <URL>      Runvil Gateway base URL (overrides RUNVIL_GATEWAY_URL)
  --gateway-key <KEY>      Gateway bearer key (overrides RUNVIL_GATEWAY_API_KEY)
  --brave-key <KEY>        Brave Search API key for direct web/search (overrides BRAVE_API_KEY)
  --search-rps <RPS>       Positive finite web/search requests-per-second limit (overrides RUNVIL_SEARCH_RPS)
  --model <NAME>           Model binding (overrides RUNVIL_MODEL); `<provider>/<model>` (for example `anthropic/claude-sonnet-4-5`, `openai/gpt-4o`, `gemini/gemini-2.5-pro`) routes directly with the provider's API key env var unless `--gateway-url` is set
  --timeout <SECONDS>      Hard wall-clock timeout in seconds
  --journal <PATH>         Record or read SQLite journal at PATH (overrides RUNVIL_JOURNAL; default `.runvil/journal.db`)
  --stop-before <SECTION>  Pause before entering SECTION (zero effects in SECTION execute)
  --stop-after <SECTION>   Pause right after SECTION finishes
  --step-section           Pause after the first live section finishes
  --step-effect            Pause after the first live effect answer completes
  --task <TASK_ID>         Restrict breakpoint, step, or inspect filter to one task/fanout arm (for example `0.1`)
  --dump-store <DIR>       Materialize prompt stores and tool VFS files into DIR after the run
  --error-format <FMT>     Diagnostic format on stderr: text (default) or json
  -h, --help               Show this help

replay cutoff options:
  --until-before <SECTION> Replay up to right before SECTION starts, then run live
  --until-after <SECTION>  Replay through SECTION finishing, then run live
  --until-record <SEQ>     Replay the first SEQ records (0..SEQ), then run live
  --until-task <TASK_ID>   Restrict --until-before / --until-after to one task id
  --occurrence <N>         1-based occurrence index for --until-before / --until-after (default: 1)";

#[derive(Debug, PartialEq)]
pub enum ParseOutcome {
    Help,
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

#[derive(Debug, PartialEq)]
pub struct ReplayArgs {
    pub parent_run_id: i64,
    pub prompt_override: Option<PathBuf>,
    pub cutoff: ForkCutoff,
    pub input: Option<InputArg>,
    pub output: Option<PathBuf>,
    pub include_dirs: Vec<PathBuf>,
    pub plugins: Vec<PluginArg>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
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
pub enum PluginArg {
    Dir(PathBuf),
    File(PathBuf),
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

#[derive(Debug, PartialEq)]
pub struct CliArgs {
    pub prompt: PathBuf,
    pub input: Option<InputArg>,
    pub output: Option<PathBuf>,
    pub include_dirs: Vec<PathBuf>,
    pub plugins: Vec<PluginArg>,
    pub no_user_plugins: bool,
    pub no_system_plugins: bool,
    pub no_default_plugins: bool,
    pub check: bool,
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

#[derive(Debug, PartialEq, Eq)]
pub struct CliError {
    pub message: String,
    pub fix: String,
    pub error_format: ErrorFormat,
}

pub fn parse<I, S>(arguments: I) -> Result<ParseOutcome, CliError>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let raw_args = arguments.into_iter().map(Into::into).collect::<Vec<_>>();
    match raw_args.first().map(String::as_str) {
        Some("run") => parse_run(&raw_args[1..]),
        Some("replay") => parse_replay(&raw_args[1..], ReplayMode::Replay),
        Some("step") => parse_replay(&raw_args[1..], ReplayMode::Step),
        Some("continue") => parse_replay(&raw_args[1..], ReplayMode::Continue),
        Some("runs") => parse_runs(&raw_args[1..]),
        Some("inspect") => parse_inspect(&raw_args[1..]),
        _ => parse_run(&raw_args),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReplayMode {
    Replay,
    Step,
    Continue,
}

fn parse_run(raw_args: &[String]) -> Result<ParseOutcome, CliError> {
    let hint_format = detect_error_format(raw_args);

    let mut prompt: Option<PathBuf> = None;
    let mut input_inline: Option<String> = None;
    let mut input_file: Option<InputArg> = None;
    let mut output: Option<PathBuf> = None;
    let mut include_dirs = Vec::new();
    let mut plugins = Vec::new();
    let mut no_user_plugins = false;
    let mut no_system_plugins = false;
    let mut no_default_plugins = false;
    let mut check = false;
    let mut offline = false;
    let mut trace: Option<TraceTarget> = None;
    let mut workdir: Option<PathBuf> = None;
    let mut gateway_url: Option<String> = None;
    let mut gateway_key: Option<String> = None;
    let mut brave_key: Option<String> = None;
    let mut search_rps: Option<f64> = None;
    let mut model: Option<String> = None;
    let mut timeout_secs: Option<u64> = None;
    let mut journal: Option<PathBuf> = None;
    let mut stop: Option<StopArg> = None;
    let mut task_id: Option<String> = None;
    let mut dump_store: Option<PathBuf> = None;
    let mut error_format = ErrorFormat::Text;
    let mut positional_only = false;

    let mut index = 0;
    while index < raw_args.len() {
        let arg = &raw_args[index];
        index += 1;

        if !positional_only && arg == "--" {
            positional_only = true;
            continue;
        }

        if positional_only || !arg.starts_with('-') || arg == "-" {
            assign_prompt(&mut prompt, arg, hint_format)?;
            continue;
        }

        let (flag_name, inline_value) = split_flag(arg, hint_format)?;
        match flag_name {
            "h" | "help" => {
                if inline_value.is_some() {
                    return Err(cli_error(
                        format!("flag --{flag_name} takes no value"),
                        String::from("Run `runvil-agent --help` without a value."),
                        hint_format,
                    ));
                }
                return Ok(ParseOutcome::Help);
            }
            "prompt" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                assign_prompt(&mut prompt, &value, hint_format)?;
            }
            "input" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                input_inline = Some(value);
            }
            "input-file" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--input-file must not be empty"),
                        String::from(
                            "Pass a path to a UTF-8 JSON file or `-` to read JSON from stdin.",
                        ),
                        hint_format,
                    ));
                }
                input_file = Some(if value == "-" {
                    InputArg::Stdin
                } else {
                    InputArg::File(PathBuf::from(value))
                });
            }
            "o" | "output" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--output must not be empty"),
                        String::from("Pass a target file path after `-o` / `--output`."),
                        hint_format,
                    ));
                }
                output = Some(PathBuf::from(value));
            }
            "include-dir" | "prompts-dir" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        format!("--{flag_name} must not be empty"),
                        format!("Pass a directory path after `--{flag_name}`."),
                        hint_format,
                    ));
                }
                include_dirs.push(PathBuf::from(value));
            }
            "plugins-dir" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--plugins-dir must not be empty"),
                        String::from("Pass a directory path after `--plugins-dir`."),
                        hint_format,
                    ));
                }
                plugins.push(PluginArg::Dir(PathBuf::from(value)));
            }
            "plugin" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--plugin must not be empty"),
                        String::from("Pass a plugin binary path after `--plugin`."),
                        hint_format,
                    ));
                }
                plugins.push(PluginArg::File(PathBuf::from(value)));
            }
            "no-user-plugins" => {
                reject_value(flag_name, inline_value, hint_format)?;
                no_user_plugins = true;
            }
            "no-system-plugins" => {
                reject_value(flag_name, inline_value, hint_format)?;
                no_system_plugins = true;
            }
            "no-default-plugins" => {
                reject_value(flag_name, inline_value, hint_format)?;
                no_default_plugins = true;
            }
            "check" => {
                reject_value(flag_name, inline_value, hint_format)?;
                check = true;
            }
            "offline" => {
                reject_value(flag_name, inline_value, hint_format)?;
                offline = true;
            }
            "trace" => {
                trace = Some(parse_trace_target(
                    inline_value,
                    raw_args,
                    &mut index,
                    prompt.is_some(),
                    hint_format,
                )?);
            }
            "workdir" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--workdir must not be empty"),
                        String::from("Pass a directory path after `--workdir`."),
                        hint_format,
                    ));
                }
                workdir = Some(PathBuf::from(value));
            }
            "gateway-url" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--gateway-url must not be empty"),
                        String::from(
                            "Pass a valid http(s) Gateway URL after `--gateway-url`, such as `http://127.0.0.1:8189/v1`.",
                        ),
                        hint_format,
                    ));
                }
                gateway_url = Some(value);
            }
            "gateway-key" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--gateway-key must not be empty"),
                        String::from(
                            "Pass a non-empty Gateway bearer token after `--gateway-key` or set `RUNVIL_GATEWAY_API_KEY`.",
                        ),
                        hint_format,
                    ));
                }
                gateway_key = Some(value);
            }
            "brave-key" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--brave-key must not be empty"),
                        String::from(
                            "Pass a non-empty Brave Search API key after `--brave-key` or set `BRAVE_API_KEY`.",
                        ),
                        hint_format,
                    ));
                }
                brave_key = Some(value);
            }
            "search-rps" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                search_rps = Some(parse_search_rps(&value, hint_format)?);
            }
            "model" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--model must not be empty"),
                        String::from("Pass a non-empty Gateway model identifier after `--model`."),
                        hint_format,
                    ));
                }
                model = Some(value);
            }
            "timeout" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                let seconds = value.parse::<u64>().map_err(|_| {
                    cli_error(
                        format!("invalid --timeout value: {value:?}"),
                        String::from(
                            "Pass a positive integer number of seconds, such as `--timeout 180`.",
                        ),
                        hint_format,
                    )
                })?;
                if seconds == 0 {
                    return Err(cli_error(
                        String::from("--timeout must be at least 1 second"),
                        String::from(
                            "Pass a positive integer number of seconds, such as `--timeout 180`.",
                        ),
                        hint_format,
                    ));
                }
                timeout_secs = Some(seconds);
            }
            "journal" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--journal must not be empty"),
                        String::from("Pass a SQLite journal file path after `--journal`."),
                        hint_format,
                    ));
                }
                journal = Some(PathBuf::from(value));
            }
            "stop-before" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--stop-before must not be empty"),
                        String::from("Pass a section heading name after `--stop-before`."),
                        hint_format,
                    ));
                }
                assign_stop(&mut stop, StopArg::BeforeSection(value), hint_format)?;
            }
            "stop-after" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--stop-after must not be empty"),
                        String::from("Pass a section heading name after `--stop-after`."),
                        hint_format,
                    ));
                }
                assign_stop(&mut stop, StopArg::AfterSection(value), hint_format)?;
            }
            "step-section" => {
                reject_value(flag_name, inline_value, hint_format)?;
                assign_stop(&mut stop, StopArg::NextSection, hint_format)?;
            }
            "step-effect" => {
                reject_value(flag_name, inline_value, hint_format)?;
                assign_stop(&mut stop, StopArg::NextEffect, hint_format)?;
            }
            "task" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--task must not be empty"),
                        String::from("Pass a task id such as `0` or `0.1` after `--task`."),
                        hint_format,
                    ));
                }
                task_id = Some(value);
            }
            "dump-store" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--dump-store must not be empty"),
                        String::from("Pass an output directory path after `--dump-store`."),
                        hint_format,
                    ));
                }
                dump_store = Some(PathBuf::from(value));
            }
            "error-format" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                error_format = match value.as_str() {
                    "text" => ErrorFormat::Text,
                    "json" => ErrorFormat::Json,
                    _ => {
                        return Err(cli_error(
                            format!("invalid --error-format value: {value:?}"),
                            String::from("Use `--error-format text` or `--error-format json`."),
                            hint_format,
                        ));
                    }
                };
            }
            other => {
                return Err(cli_error(
                    format!("unknown flag: {arg}"),
                    format!(
                        "Remove unknown flag `{other}` or run `runvil-agent --help` to see supported options."
                    ),
                    hint_format,
                ));
            }
        }
    }

    let input = match (input_inline, input_file) {
        (Some(_), Some(_)) => {
            return Err(cli_error(
                String::from("--input and --input-file cannot be used together"),
                String::from(
                    "Pass either `--input <TEXT>` for inline text or `--input-file <PATH>` for a JSON file or stdin (`-`).",
                ),
                error_format,
            ));
        }
        (Some(text), None) => Some(InputArg::Inline(text)),
        (None, Some(file)) => Some(file),
        (None, None) => None,
    };

    let Some(prompt) = prompt else {
        return Err(cli_error(
            String::from("missing required prompt file"),
            String::from("Pass a Runvil prompt path: `runvil-agent <PROMPT_FILE> [OPTIONS]`."),
            error_format,
        ));
    };

    Ok(ParseOutcome::Run(Box::new(CliArgs {
        prompt,
        input,
        output,
        include_dirs,
        plugins,
        no_user_plugins,
        no_system_plugins,
        no_default_plugins,
        check,
        offline,
        trace,
        workdir,
        gateway_url,
        gateway_key,
        brave_key,
        search_rps,
        model,
        timeout_secs,
        journal,
        stop,
        task_id,
        dump_store,
        error_format,
    })))
}

fn parse_replay(raw_args: &[String], mode: ReplayMode) -> Result<ParseOutcome, CliError> {
    let hint_format = detect_error_format(raw_args);
    let sub = match mode {
        ReplayMode::Replay => "replay",
        ReplayMode::Step => "step",
        ReplayMode::Continue => "continue",
    };

    let mut parent_run_id: Option<i64> = None;
    let mut prompt_override: Option<PathBuf> = None;
    let mut cutoff_kind: Option<RawCutoff> = None;
    let mut until_task: Option<String> = None;
    let mut occurrence: usize = 1;
    let mut input_inline: Option<String> = None;
    let mut input_file: Option<InputArg> = None;
    let mut output: Option<PathBuf> = None;
    let mut include_dirs = Vec::new();
    let mut plugins = Vec::new();
    let mut no_user_plugins = false;
    let mut no_system_plugins = false;
    let mut no_default_plugins = false;
    let mut offline = false;
    let mut trace: Option<TraceTarget> = None;
    let mut workdir: Option<PathBuf> = None;
    let mut gateway_url: Option<String> = None;
    let mut gateway_key: Option<String> = None;
    let mut brave_key: Option<String> = None;
    let mut search_rps: Option<f64> = None;
    let mut model: Option<String> = None;
    let mut timeout_secs: Option<u64> = None;
    let mut journal: Option<PathBuf> = None;
    let mut stop: Option<StopArg> = None;
    let mut task_id: Option<String> = None;
    let mut dump_store: Option<PathBuf> = None;
    let mut error_format = ErrorFormat::Text;
    let mut positional_only = false;

    let mut index = 0;
    while index < raw_args.len() {
        let arg = &raw_args[index];
        index += 1;

        if !positional_only && arg == "--" {
            positional_only = true;
            continue;
        }

        if positional_only || !arg.starts_with('-') || arg == "-" {
            if parent_run_id.is_none() {
                parent_run_id = Some(parse_run_id_arg(arg, sub, hint_format)?);
            } else {
                assign_prompt(&mut prompt_override, arg, hint_format)?;
            }
            continue;
        }

        let (flag_name, inline_value) = split_flag(arg, hint_format)?;
        match flag_name {
            "h" | "help" => {
                reject_value(flag_name, inline_value, hint_format)?;
                return Ok(ParseOutcome::Help);
            }
            "prompt" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                assign_prompt(&mut prompt_override, &value, hint_format)?;
            }
            "until-before" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--until-before must not be empty"),
                        String::from("Pass a section heading name after `--until-before`."),
                        hint_format,
                    ));
                }
                assign_cutoff(
                    &mut cutoff_kind,
                    RawCutoff::BeforeSection(value),
                    hint_format,
                )?;
            }
            "until-after" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--until-after must not be empty"),
                        String::from("Pass a section heading name after `--until-after`."),
                        hint_format,
                    ));
                }
                assign_cutoff(
                    &mut cutoff_kind,
                    RawCutoff::AfterSection(value),
                    hint_format,
                )?;
            }
            "until-record" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                let seq = value.parse::<usize>().map_err(|_| {
                    cli_error(
                        format!("invalid --until-record value: {value:?}"),
                        String::from(
                            "Pass a non-negative integer record offset after `--until-record`.",
                        ),
                        hint_format,
                    )
                })?;
                assign_cutoff(&mut cutoff_kind, RawCutoff::Record(seq), hint_format)?;
            }
            "until-task" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--until-task must not be empty"),
                        String::from("Pass a task id such as `0` or `0.1` after `--until-task`."),
                        hint_format,
                    ));
                }
                until_task = Some(value);
            }
            "occurrence" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                let parsed = value.parse::<usize>().map_err(|_| {
                    cli_error(
                        format!("invalid --occurrence value: {value:?}"),
                        String::from("Pass a positive integer occurrence after `--occurrence`."),
                        hint_format,
                    )
                })?;
                if parsed == 0 {
                    return Err(cli_error(
                        String::from("--occurrence must be at least 1"),
                        String::from("Pass a 1-based occurrence index such as `--occurrence 1`."),
                        hint_format,
                    ));
                }
                occurrence = parsed;
            }
            "effect" if mode == ReplayMode::Step => {
                reject_value(flag_name, inline_value, hint_format)?;
                assign_stop(&mut stop, StopArg::NextEffect, hint_format)?;
            }
            "input" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                input_inline = Some(value);
            }
            "input-file" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--input-file must not be empty"),
                        String::from("Pass a UTF-8 JSON file path or `-` after `--input-file`."),
                        hint_format,
                    ));
                }
                input_file = Some(if value == "-" {
                    InputArg::Stdin
                } else {
                    InputArg::File(PathBuf::from(value))
                });
            }
            "o" | "output" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--output must not be empty"),
                        String::from("Pass a target file path after `-o` / `--output`."),
                        hint_format,
                    ));
                }
                output = Some(PathBuf::from(value));
            }
            "include-dir" | "prompts-dir" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        format!("--{flag_name} must not be empty"),
                        format!("Pass a directory path after `--{flag_name}`."),
                        hint_format,
                    ));
                }
                include_dirs.push(PathBuf::from(value));
            }
            "plugins-dir" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--plugins-dir must not be empty"),
                        String::from("Pass a directory path after `--plugins-dir`."),
                        hint_format,
                    ));
                }
                plugins.push(PluginArg::Dir(PathBuf::from(value)));
            }
            "plugin" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--plugin must not be empty"),
                        String::from("Pass a plugin binary path after `--plugin`."),
                        hint_format,
                    ));
                }
                plugins.push(PluginArg::File(PathBuf::from(value)));
            }
            "no-user-plugins" => {
                reject_value(flag_name, inline_value, hint_format)?;
                no_user_plugins = true;
            }
            "no-system-plugins" => {
                reject_value(flag_name, inline_value, hint_format)?;
                no_system_plugins = true;
            }
            "no-default-plugins" => {
                reject_value(flag_name, inline_value, hint_format)?;
                no_default_plugins = true;
            }
            "offline" => {
                reject_value(flag_name, inline_value, hint_format)?;
                offline = true;
            }
            "trace" => {
                trace = Some(parse_trace_target(
                    inline_value,
                    raw_args,
                    &mut index,
                    parent_run_id.is_some(),
                    hint_format,
                )?);
            }
            "workdir" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--workdir must not be empty"),
                        String::from("Pass a directory path after `--workdir`."),
                        hint_format,
                    ));
                }
                workdir = Some(PathBuf::from(value));
            }
            "gateway-url" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--gateway-url must not be empty"),
                        String::from("Pass a valid http(s) Gateway URL after `--gateway-url`."),
                        hint_format,
                    ));
                }
                gateway_url = Some(value);
            }
            "gateway-key" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--gateway-key must not be empty"),
                        String::from(
                            "Pass a non-empty Gateway bearer token after `--gateway-key`.",
                        ),
                        hint_format,
                    ));
                }
                gateway_key = Some(value);
            }
            "brave-key" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--brave-key must not be empty"),
                        String::from(
                            "Pass a non-empty Brave Search API key after `--brave-key` or set `BRAVE_API_KEY`.",
                        ),
                        hint_format,
                    ));
                }
                brave_key = Some(value);
            }
            "search-rps" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                search_rps = Some(parse_search_rps(&value, hint_format)?);
            }
            "model" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--model must not be empty"),
                        String::from("Pass a non-empty model identifier after `--model`."),
                        hint_format,
                    ));
                }
                model = Some(value);
            }
            "timeout" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                let seconds = value.parse::<u64>().map_err(|_| {
                    cli_error(
                        format!("invalid --timeout value: {value:?}"),
                        String::from(
                            "Pass a positive integer number of seconds after `--timeout`.",
                        ),
                        hint_format,
                    )
                })?;
                if seconds == 0 {
                    return Err(cli_error(
                        String::from("--timeout must be at least 1 second"),
                        String::from(
                            "Pass a positive integer number of seconds after `--timeout`.",
                        ),
                        hint_format,
                    ));
                }
                timeout_secs = Some(seconds);
            }
            "journal" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--journal must not be empty"),
                        String::from("Pass a SQLite journal file path after `--journal`."),
                        hint_format,
                    ));
                }
                journal = Some(PathBuf::from(value));
            }
            "stop-before" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--stop-before must not be empty"),
                        String::from("Pass a section heading name after `--stop-before`."),
                        hint_format,
                    ));
                }
                assign_stop(&mut stop, StopArg::BeforeSection(value), hint_format)?;
            }
            "stop-after" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--stop-after must not be empty"),
                        String::from("Pass a section heading name after `--stop-after`."),
                        hint_format,
                    ));
                }
                assign_stop(&mut stop, StopArg::AfterSection(value), hint_format)?;
            }
            "step-section" => {
                reject_value(flag_name, inline_value, hint_format)?;
                assign_stop(&mut stop, StopArg::NextSection, hint_format)?;
            }
            "step-effect" => {
                reject_value(flag_name, inline_value, hint_format)?;
                assign_stop(&mut stop, StopArg::NextEffect, hint_format)?;
            }
            "task" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--task must not be empty"),
                        String::from("Pass a task id such as `0` or `0.1` after `--task`."),
                        hint_format,
                    ));
                }
                task_id = Some(value);
            }
            "dump-store" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--dump-store must not be empty"),
                        String::from("Pass an output directory path after `--dump-store`."),
                        hint_format,
                    ));
                }
                dump_store = Some(PathBuf::from(value));
            }
            "error-format" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                error_format = match value.as_str() {
                    "text" => ErrorFormat::Text,
                    "json" => ErrorFormat::Json,
                    _ => {
                        return Err(cli_error(
                            format!("invalid --error-format value: {value:?}"),
                            String::from("Use `--error-format text` or `--error-format json`."),
                            hint_format,
                        ));
                    }
                };
            }
            other => {
                return Err(cli_error(
                    format!("unknown flag for `{sub}`: {arg}"),
                    format!(
                        "Remove unknown flag `{other}` or run `runvil-agent --help` to see supported options."
                    ),
                    hint_format,
                ));
            }
        }
    }

    let input = match (input_inline, input_file) {
        (Some(_), Some(_)) => {
            return Err(cli_error(
                String::from("--input and --input-file cannot be used together"),
                String::from("Pass either `--input <TEXT>` or `--input-file <PATH>`."),
                error_format,
            ));
        }
        (Some(text), None) => Some(InputArg::Inline(text)),
        (None, Some(file)) => Some(file),
        (None, None) => None,
    };

    let Some(parent_run_id) = parent_run_id else {
        return Err(cli_error(
            format!("missing required run id for `{sub}`"),
            format!("Pass a recorded run id: `runvil-agent {sub} <RUN_ID> [OPTIONS]`."),
            error_format,
        ));
    };

    let cutoff = match cutoff_kind {
        None => ForkCutoff::PauseOrEnd,
        Some(RawCutoff::Record(seq)) => ForkCutoff::Record(seq),
        Some(RawCutoff::BeforeSection(section)) => ForkCutoff::BeforeSection {
            section,
            task_id: until_task,
            occurrence,
        },
        Some(RawCutoff::AfterSection(section)) => ForkCutoff::AfterSection {
            section,
            task_id: until_task,
            occurrence,
        },
    };

    if mode == ReplayMode::Step && stop.is_none() {
        stop = Some(StopArg::NextSection);
    }

    Ok(ParseOutcome::Replay(Box::new(ReplayArgs {
        parent_run_id,
        prompt_override,
        cutoff,
        input,
        output,
        include_dirs,
        plugins,
        no_user_plugins,
        no_system_plugins,
        no_default_plugins,
        offline,
        trace,
        workdir,
        gateway_url,
        gateway_key,
        brave_key,
        search_rps,
        model,
        timeout_secs,
        journal,
        stop,
        task_id,
        dump_store,
        error_format,
    })))
}

fn parse_runs(raw_args: &[String]) -> Result<ParseOutcome, CliError> {
    let hint_format = detect_error_format(raw_args);
    let mut journal: Option<PathBuf> = None;
    let mut json = false;
    let mut error_format = ErrorFormat::Text;

    let mut index = 0;
    while index < raw_args.len() {
        let arg = &raw_args[index];
        index += 1;
        if !arg.starts_with('-') || arg == "-" {
            return Err(cli_error(
                format!("unexpected positional argument for `runs`: {arg}"),
                String::from("Run `runvil-agent runs [--journal <PATH>] [--json]`."),
                hint_format,
            ));
        }
        let (flag_name, inline_value) = split_flag(arg, hint_format)?;
        match flag_name {
            "h" | "help" => {
                reject_value(flag_name, inline_value, hint_format)?;
                return Ok(ParseOutcome::Help);
            }
            "journal" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--journal must not be empty"),
                        String::from("Pass a SQLite journal file path after `--journal`."),
                        hint_format,
                    ));
                }
                journal = Some(PathBuf::from(value));
            }
            "json" => {
                reject_value(flag_name, inline_value, hint_format)?;
                json = true;
            }
            "error-format" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                error_format = match value.as_str() {
                    "text" => ErrorFormat::Text,
                    "json" => ErrorFormat::Json,
                    _ => {
                        return Err(cli_error(
                            format!("invalid --error-format value: {value:?}"),
                            String::from("Use `--error-format text` or `--error-format json`."),
                            hint_format,
                        ));
                    }
                };
            }
            other => {
                return Err(cli_error(
                    format!("unknown flag for `runs`: {arg}"),
                    format!(
                        "Remove unknown flag `{other}` or run `runvil-agent --help` to see supported options."
                    ),
                    hint_format,
                ));
            }
        }
    }

    Ok(ParseOutcome::Runs(RunsArgs {
        journal,
        json,
        error_format,
    }))
}

fn parse_inspect(raw_args: &[String]) -> Result<ParseOutcome, CliError> {
    let hint_format = detect_error_format(raw_args);
    let mut run_id: Option<i64> = None;
    let mut journal: Option<PathBuf> = None;
    let mut events = false;
    let mut effects = false;
    let mut store = false;
    let mut vfs = false;
    let mut dump_store: Option<PathBuf> = None;
    let mut at: Option<usize> = None;
    let mut task_id: Option<String> = None;
    let mut json = false;
    let mut error_format = ErrorFormat::Text;

    let mut index = 0;
    while index < raw_args.len() {
        let arg = &raw_args[index];
        index += 1;
        if !arg.starts_with('-') || arg == "-" {
            if run_id.is_some() {
                return Err(cli_error(
                    format!("unexpected extra positional argument for `inspect`: {arg}"),
                    String::from("Pass only one `<RUN_ID>` to `runvil-agent inspect`."),
                    hint_format,
                ));
            }
            run_id = Some(parse_run_id_arg(arg, "inspect", hint_format)?);
            continue;
        }
        let (flag_name, inline_value) = split_flag(arg, hint_format)?;
        match flag_name {
            "h" | "help" => {
                reject_value(flag_name, inline_value, hint_format)?;
                return Ok(ParseOutcome::Help);
            }
            "journal" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--journal must not be empty"),
                        String::from("Pass a SQLite journal file path after `--journal`."),
                        hint_format,
                    ));
                }
                journal = Some(PathBuf::from(value));
            }
            "events" => {
                reject_value(flag_name, inline_value, hint_format)?;
                events = true;
            }
            "effects" => {
                reject_value(flag_name, inline_value, hint_format)?;
                effects = true;
            }
            "store" => {
                reject_value(flag_name, inline_value, hint_format)?;
                store = true;
            }
            "vfs" => {
                reject_value(flag_name, inline_value, hint_format)?;
                vfs = true;
            }
            "dump-store" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--dump-store must not be empty"),
                        String::from("Pass an output directory path after `--dump-store`."),
                        hint_format,
                    ));
                }
                dump_store = Some(PathBuf::from(value));
            }
            "at" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                let seq = value.parse::<usize>().map_err(|_| {
                    cli_error(
                        format!("invalid --at value: {value:?}"),
                        String::from("Pass a non-negative record offset after `--at`."),
                        hint_format,
                    )
                })?;
                at = Some(seq);
            }
            "task" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                if value.is_empty() {
                    return Err(cli_error(
                        String::from("--task must not be empty"),
                        String::from("Pass a task id such as `0` or `0.1` after `--task`."),
                        hint_format,
                    ));
                }
                task_id = Some(value);
            }
            "json" => {
                reject_value(flag_name, inline_value, hint_format)?;
                json = true;
            }
            "error-format" => {
                let value = take_value(flag_name, inline_value, raw_args, &mut index, hint_format)?;
                error_format = match value.as_str() {
                    "text" => ErrorFormat::Text,
                    "json" => ErrorFormat::Json,
                    _ => {
                        return Err(cli_error(
                            format!("invalid --error-format value: {value:?}"),
                            String::from("Use `--error-format text` or `--error-format json`."),
                            hint_format,
                        ));
                    }
                };
            }
            other => {
                return Err(cli_error(
                    format!("unknown flag for `inspect`: {arg}"),
                    format!(
                        "Remove unknown flag `{other}` or run `runvil-agent --help` to see supported options."
                    ),
                    hint_format,
                ));
            }
        }
    }

    let Some(run_id) = run_id else {
        return Err(cli_error(
            String::from("missing required run id for `inspect`"),
            String::from("Pass a recorded run id: `runvil-agent inspect <RUN_ID> [OPTIONS]`."),
            error_format,
        ));
    };

    Ok(ParseOutcome::Inspect(InspectArgs {
        run_id,
        journal,
        events,
        effects,
        store,
        vfs,
        dump_store,
        at,
        task_id,
        json,
        error_format,
    }))
}

enum RawCutoff {
    BeforeSection(String),
    AfterSection(String),
    Record(usize),
}

fn assign_cutoff(
    slot: &mut Option<RawCutoff>,
    next: RawCutoff,
    error_format: ErrorFormat,
) -> Result<(), CliError> {
    if slot.is_some() {
        return Err(cli_error(
            String::from(
                "only one cutoff flag (`--until-before`, `--until-after`, `--until-record`) may be set",
            ),
            String::from("Pass at most one `--until-*` flag per replay command."),
            error_format,
        ));
    }
    *slot = Some(next);
    Ok(())
}

fn parse_run_id_arg(raw: &str, sub: &str, error_format: ErrorFormat) -> Result<i64, CliError> {
    let parsed = raw.parse::<i64>().map_err(|_| {
        cli_error(
            format!("invalid run id for `{sub}`: {raw:?}"),
            format!("Pass a positive integer run id: `runvil-agent {sub} <RUN_ID>`."),
            error_format,
        )
    })?;
    if parsed <= 0 {
        return Err(cli_error(
            format!("run id must be a positive integer, got {parsed}"),
            String::from("Pass a positive integer run id from `runvil-agent runs`."),
            error_format,
        ));
    }
    Ok(parsed)
}

fn assign_stop(
    slot: &mut Option<StopArg>,
    next: StopArg,
    error_format: ErrorFormat,
) -> Result<(), CliError> {
    if slot.is_some() {
        return Err(cli_error(
            String::from(
                "only one breakpoint flag (`--stop-before`, `--stop-after`, `--step-section`, `--step-effect`) may be set",
            ),
            String::from("Pass at most one breakpoint or step flag per invocation."),
            error_format,
        ));
    }
    *slot = Some(next);
    Ok(())
}

fn assign_prompt(
    prompt: &mut Option<PathBuf>,
    raw: &str,
    error_format: ErrorFormat,
) -> Result<(), CliError> {
    if raw.is_empty() {
        return Err(cli_error(
            String::from("prompt file path must not be empty"),
            String::from("Pass a valid path to a local Runvil `.md` prompt file."),
            error_format,
        ));
    }
    if prompt.is_some() {
        return Err(cli_error(
            format!("unexpected extra positional argument: {raw}"),
            String::from(
                "Pass only one `<PROMPT_FILE>` and use named flags (`--input`, `--input-file`, `--output`, `--trace`) for options.",
            ),
            error_format,
        ));
    }
    *prompt = Some(PathBuf::from(raw));
    Ok(())
}

fn split_flag(raw: &str, error_format: ErrorFormat) -> Result<(&str, Option<&str>), CliError> {
    let stripped = if let Some(rest) = raw.strip_prefix("--") {
        rest
    } else if let Some(rest) = raw.strip_prefix('-') {
        rest
    } else {
        return Err(cli_error(
            format!("invalid flag: {raw}"),
            String::from("Run `runvil-agent --help` to see valid options."),
            error_format,
        ));
    };
    if stripped.is_empty() {
        return Err(cli_error(
            format!("invalid flag: {raw}"),
            String::from("Run `runvil-agent --help` to see valid options."),
            error_format,
        ));
    }
    Ok(match stripped.split_once('=') {
        Some((name, value)) => (name, Some(value)),
        None => (stripped, None),
    })
}

fn take_value(
    flag_name: &str,
    inline_value: Option<&str>,
    raw_args: &[String],
    index: &mut usize,
    error_format: ErrorFormat,
) -> Result<String, CliError> {
    if let Some(value) = inline_value {
        return Ok(value.to_owned());
    }
    let Some(next) = raw_args.get(*index) else {
        let display_flag = display_flag_name(flag_name);
        return Err(cli_error(
            format!("missing value for {display_flag}"),
            format!("Provide a value after `{display_flag}`."),
            error_format,
        ));
    };
    *index += 1;
    Ok(next.clone())
}

fn reject_value(
    flag_name: &str,
    inline_value: Option<&str>,
    error_format: ErrorFormat,
) -> Result<(), CliError> {
    if inline_value.is_some() {
        let display_flag = display_flag_name(flag_name);
        return Err(cli_error(
            format!("flag {display_flag} takes no value"),
            format!("Pass `{display_flag}` as a standalone boolean flag without `=...`."),
            error_format,
        ));
    }
    Ok(())
}

fn parse_trace_target(
    inline_value: Option<&str>,
    raw_args: &[String],
    index: &mut usize,
    has_prompt: bool,
    error_format: ErrorFormat,
) -> Result<TraceTarget, CliError> {
    if let Some(value) = inline_value {
        if value.is_empty() {
            return Err(cli_error(
                String::from("--trace= value must not be empty"),
                String::from(
                    "Use `--trace` or `--trace -` for stderr, or `--trace <PATH>` for a file.",
                ),
                error_format,
            ));
        }
        return Ok(if value == "-" {
            TraceTarget::Stderr
        } else {
            TraceTarget::File(PathBuf::from(value))
        });
    }

    let Some(next) = raw_args.get(*index) else {
        return Ok(TraceTarget::Stderr);
    };
    if next == "-" {
        *index += 1;
        return Ok(TraceTarget::Stderr);
    }
    if next.starts_with('-') {
        return Ok(TraceTarget::Stderr);
    }
    if has_prompt || has_prompt_after(&raw_args[*index + 1..]) {
        *index += 1;
        return Ok(TraceTarget::File(PathBuf::from(next)));
    }
    Ok(TraceTarget::Stderr)
}

fn has_prompt_after(remaining: &[String]) -> bool {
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
        let stripped = arg
            .strip_prefix("--")
            .or_else(|| arg.strip_prefix('-'))
            .unwrap_or("");
        let (name, inline) = match stripped.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (stripped, None),
        };
        if name == "prompt" {
            return true;
        }
        if inline.is_none() && flag_takes_required_value(name) && i < remaining.len() {
            i += 1;
        }
    }
    false
}

fn parse_search_rps(raw: &str, error_format: ErrorFormat) -> Result<f64, CliError> {
    let parsed = raw.parse::<f64>().ok().filter(|rps| rps.is_finite());
    let Some(rps) = parsed else {
        return Err(cli_error(
            format!("invalid --search-rps value: {raw:?}"),
            String::from(
                "Pass a positive finite number of requests per second, such as `--search-rps 1` or `--search-rps 0.5`.",
            ),
            error_format,
        ));
    };
    if rps <= 0.0 {
        return Err(cli_error(
            format!("--search-rps must be greater than 0, got {raw:?}"),
            String::from(
                "Pass a positive finite number of requests per second, such as `--search-rps 1` or `--search-rps 0.5`.",
            ),
            error_format,
        ));
    }
    harness_client::RateLimit::per_second(rps).map_err(|_| {
        cli_error(
            format!("--search-rps value out of range: {raw:?}"),
            String::from(
                "Pass a positive finite number of requests per second, such as `--search-rps 1` or `--search-rps 0.5`.",
            ),
            error_format,
        )
    })?;
    Ok(rps)
}

fn flag_takes_required_value(name: &str) -> bool {
    matches!(
        name,
        "prompt"
            | "input"
            | "input-file"
            | "o"
            | "output"
            | "include-dir"
            | "prompts-dir"
            | "plugins-dir"
            | "plugin"
            | "workdir"
            | "gateway-url"
            | "gateway-key"
            | "brave-key"
            | "search-rps"
            | "model"
            | "timeout"
            | "journal"
            | "stop-before"
            | "stop-after"
            | "until-before"
            | "until-after"
            | "until-record"
            | "until-task"
            | "occurrence"
            | "at"
            | "task"
            | "dump-store"
            | "error-format"
    )
}

fn detect_error_format(raw_args: &[String]) -> ErrorFormat {
    let mut format = ErrorFormat::Text;
    let mut i = 0;
    while i < raw_args.len() {
        let arg = &raw_args[i];
        if arg == "--" {
            break;
        }
        if let Some(value) = arg
            .strip_prefix("--error-format=")
            .or_else(|| arg.strip_prefix("-error-format="))
        {
            if value == "json" {
                format = ErrorFormat::Json;
            } else if value == "text" {
                format = ErrorFormat::Text;
            }
            i += 1;
            continue;
        }
        if (arg == "--error-format" || arg == "-error-format") && i + 1 < raw_args.len() {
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
            && flag_takes_required_value(stripped)
            && i + 1 < raw_args.len()
        {
            i += 2;
            continue;
        }
        i += 1;
    }
    format
}

fn display_flag_name(flag_name: &str) -> String {
    if flag_name.len() == 1 {
        format!("-{flag_name}")
    } else {
        format!("--{flag_name}")
    }
}

fn cli_error(message: String, fix: String, error_format: ErrorFormat) -> CliError {
    CliError {
        message,
        fix,
        error_format,
    }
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
                input: Some(InputArg::Inline(String::from("Alphabet Inc."))),
                output: Some(PathBuf::from("report.md")),
                include_dirs: vec![PathBuf::from("./prompts"), PathBuf::from("./shared")],
                plugins: vec![
                    PluginArg::Dir(PathBuf::from("./plugins")),
                    PluginArg::File(PathBuf::from("/srv/plugins/std.so")),
                ],
                no_user_plugins: true,
                no_system_plugins: true,
                no_default_plugins: true,
                check: true,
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
            }))
        );
    }

    #[test]
    fn parses_trace_variants_and_stdin_input_file() {
        let stderr_bare = parse(["p.md", "--trace"]).unwrap();
        let ParseOutcome::Run(args) = stderr_bare else {
            panic!("expected Run");
        };
        assert_eq!(args.trace, Some(TraceTarget::Stderr));

        let stderr_dash = parse(["p.md", "--trace", "-", "--input-file", "-"]).unwrap();
        let ParseOutcome::Run(args) = stderr_dash else {
            panic!("expected Run");
        };
        assert_eq!(args.trace, Some(TraceTarget::Stderr));
        assert_eq!(args.input, Some(InputArg::Stdin));

        let trace_before_prompt = parse(["--trace", "p.md"]).unwrap();
        let ParseOutcome::Run(args) = trace_before_prompt else {
            panic!("expected Run");
        };
        assert_eq!(args.prompt, PathBuf::from("p.md"));
        assert_eq!(args.trace, Some(TraceTarget::Stderr));

        let trace_file_before_prompt = parse(["--trace", "out.jsonl", "p.md"]).unwrap();
        let ParseOutcome::Run(args) = trace_file_before_prompt else {
            panic!("expected Run");
        };
        assert_eq!(args.prompt, PathBuf::from("p.md"));
        assert_eq!(
            args.trace,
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
            args.input,
            Some(InputArg::Inline(String::from("-dash-value")))
        );

        let separated = parse(["--offline", "--", "-prompt.md"]).unwrap();
        let ParseOutcome::Run(args) = separated else {
            panic!("expected Run");
        };
        assert_eq!(args.prompt, PathBuf::from("-prompt.md"));
        assert!(args.offline);
    }

    #[test]
    fn rejects_invalid_flags_and_preserves_json_error_format() {
        let missing_prompt = parse(["--error-format", "json"]).unwrap_err();
        assert_eq!(missing_prompt.message, "missing required prompt file");
        assert_eq!(missing_prompt.error_format, ErrorFormat::Json);

        let conflict = parse(["a.md", "--input", "x", "--input-file", "in.json"]).unwrap_err();
        assert_eq!(
            conflict.message,
            "--input and --input-file cannot be used together"
        );

        let zero_timeout = parse(["a.md", "--timeout", "0"]).unwrap_err();
        assert_eq!(zero_timeout.message, "--timeout must be at least 1 second");

        let bad_format = parse(["a.md", "--error-format", "yaml"]).unwrap_err();
        assert_eq!(bad_format.message, "invalid --error-format value: \"yaml\"");

        let extra_pos = parse(["a.md", "b.md"]).unwrap_err();
        assert_eq!(
            extra_pos.message,
            "unexpected extra positional argument: b.md"
        );

        let empty_key = parse(["a.md", "--gateway-key", ""]).unwrap_err();
        assert_eq!(empty_key.message, "--gateway-key must not be empty");

        let empty_brave = parse(["a.md", "--brave-key", ""]).unwrap_err();
        assert_eq!(empty_brave.message, "--brave-key must not be empty");

        for zero_or_neg in ["0", "0.0", "-1", "-0.5"] {
            let err = parse(["a.md", "--search-rps", zero_or_neg]).unwrap_err();
            assert_eq!(
                err.message,
                format!("--search-rps must be greater than 0, got {zero_or_neg:?}")
            );
        }
        for bad_rps in ["abc", "NaN", "inf", "-inf", ""] {
            let err = parse(["a.md", "--search-rps", bad_rps]).unwrap_err();
            assert_eq!(
                err.message,
                format!("invalid --search-rps value: {bad_rps:?}")
            );
        }
        for out_of_range in ["1e300", "1e-300"] {
            let err = parse(["a.md", "--search-rps", out_of_range]).unwrap_err();
            assert_eq!(
                err.message,
                format!("--search-rps value out of range: {out_of_range:?}")
            );
        }

        let value_not_format = parse(["--input", "--error-format=json"]).unwrap_err();
        assert_eq!(value_not_format.message, "missing required prompt file");
        assert_eq!(value_not_format.error_format, ErrorFormat::Text);
    }

    #[test]
    fn parses_help_flags() {
        assert_eq!(parse(["-h"]).unwrap(), ParseOutcome::Help);
        assert_eq!(parse(["--help"]).unwrap(), ParseOutcome::Help);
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
            args.stop,
            Some(StopArg::BeforeSection(String::from("Step4")))
        );
        assert_eq!(args.task_id.as_deref(), Some("0.1"));
        assert_eq!(args.dump_store, Some(PathBuf::from("snap")));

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
        assert_eq!(step_args.stop, Some(StopArg::NextEffect));
        assert_eq!(step_args.brave_key.as_deref(), Some("BSA-step-key"));
        assert_eq!(step_args.search_rps, Some(0.5));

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
        assert_eq!(cont_args.stop, None);
        assert_eq!(cont_args.cutoff, ForkCutoff::PauseOrEnd);
        assert_eq!(cont_args.brave_key.as_deref(), Some("BSA-cont-key"));
        assert_eq!(cont_args.search_rps, Some(4.0));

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
            "1",
            "--journal",
            "j.db",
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
                run_id: 1,
                journal: Some(PathBuf::from("j.db")),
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
    }
}
