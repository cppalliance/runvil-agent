use std::path::PathBuf;

pub const USAGE: &str = "\
usage: runvil-agent <PROMPT_FILE> [OPTIONS]

options:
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
  --model <NAME>           Model binding (overrides RUNVIL_MODEL); `<provider>/<model>` (for example `anthropic/claude-sonnet-4-5`, `openai/gpt-4o`, `gemini/gemini-2.5-pro`) routes directly with the provider's API key env var unless `--gateway-url` is set
  --timeout <SECONDS>      Hard wall-clock timeout in seconds
  --journal <PATH>         Record run to SQLite journal at PATH (overrides RUNVIL_JOURNAL)
  --stop-before <SECTION>  Pause before entering SECTION (zero effects in SECTION execute)
  --stop-after <SECTION>   Pause right after SECTION finishes
  --step-section           Pause after the first live section finishes
  --step-effect            Pause after the first live effect answer completes
  --task <TASK_ID>         Restrict breakpoint or step to one task/fanout arm (for example `0.1`)
  --dump-store <DIR>       Materialize prompt stores and tool VFS files into DIR after the run
  --error-format <FMT>     Diagnostic format on stderr: text (default) or json
  -h, --help               Show this help";

#[derive(Debug, PartialEq, Eq)]
pub enum ParseOutcome {
    Help,
    Run(Box<CliArgs>),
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

#[derive(Debug, PartialEq, Eq)]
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
    let hint_format = detect_error_format(&raw_args);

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
                let value =
                    take_value(flag_name, inline_value, &raw_args, &mut index, hint_format)?;
                assign_prompt(&mut prompt, &value, hint_format)?;
            }
            "input" => {
                let value =
                    take_value(flag_name, inline_value, &raw_args, &mut index, hint_format)?;
                input_inline = Some(value);
            }
            "input-file" => {
                let value =
                    take_value(flag_name, inline_value, &raw_args, &mut index, hint_format)?;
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
                let value =
                    take_value(flag_name, inline_value, &raw_args, &mut index, hint_format)?;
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
                let value =
                    take_value(flag_name, inline_value, &raw_args, &mut index, hint_format)?;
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
                let value =
                    take_value(flag_name, inline_value, &raw_args, &mut index, hint_format)?;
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
                let value =
                    take_value(flag_name, inline_value, &raw_args, &mut index, hint_format)?;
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
                    &raw_args,
                    &mut index,
                    prompt.is_some(),
                    hint_format,
                )?);
            }
            "workdir" => {
                let value =
                    take_value(flag_name, inline_value, &raw_args, &mut index, hint_format)?;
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
                let value =
                    take_value(flag_name, inline_value, &raw_args, &mut index, hint_format)?;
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
                let value =
                    take_value(flag_name, inline_value, &raw_args, &mut index, hint_format)?;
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
            "model" => {
                let value =
                    take_value(flag_name, inline_value, &raw_args, &mut index, hint_format)?;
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
                let value =
                    take_value(flag_name, inline_value, &raw_args, &mut index, hint_format)?;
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
                let value =
                    take_value(flag_name, inline_value, &raw_args, &mut index, hint_format)?;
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
                let value =
                    take_value(flag_name, inline_value, &raw_args, &mut index, hint_format)?;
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
                let value =
                    take_value(flag_name, inline_value, &raw_args, &mut index, hint_format)?;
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
                let value =
                    take_value(flag_name, inline_value, &raw_args, &mut index, hint_format)?;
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
                let value =
                    take_value(flag_name, inline_value, &raw_args, &mut index, hint_format)?;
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
                let value =
                    take_value(flag_name, inline_value, &raw_args, &mut index, hint_format)?;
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
        model,
        timeout_secs,
        journal,
        stop,
        task_id,
        dump_store,
        error_format,
    })))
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
            | "model"
            | "timeout"
            | "journal"
            | "stop-before"
            | "stop-after"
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

        let value_not_format = parse(["--input", "--error-format=json"]).unwrap_err();
        assert_eq!(value_not_format.message, "missing required prompt file");
        assert_eq!(value_not_format.error_format, ErrorFormat::Text);
    }

    #[test]
    fn parses_help_flags() {
        assert_eq!(parse(["-h"]).unwrap(), ParseOutcome::Help);
        assert_eq!(parse(["--help"]).unwrap(), ParseOutcome::Help);
    }
}
