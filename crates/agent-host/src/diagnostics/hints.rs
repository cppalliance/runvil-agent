//! Fix-hint and diagnostic code classification for CLI, MCP, and Runvil errors.

use runvil::{Error, ErrorCode, ErrorFact};
use serde_json::Value;

use crate::diagnostics::ExitKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Stage {
    Parse,
    Plugin,
    Runtime,
}

pub(super) fn classify_runvil(
    error: &Error,
    stage: Stage,
    offline: bool,
    prompt_display: &str,
) -> (ExitKind, String, String) {
    let reason = error.facts.get(&ErrorFact::Reason).and_then(Value::as_str);
    if let Some(reason_tag) = reason
        && let Some(special) = classify_special_reason(error, reason_tag, stage)
    {
        return special;
    }

    let missing_include = is_missing_include(error, stage);
    let exit = base_exit_kind(error, stage, offline);
    let code = base_code(error, stage, offline, missing_include);
    let fix = build_fix_hint(error, offline, prompt_display, missing_include);
    (exit, code, fix)
}

pub(super) fn is_missing_include(error: &Error, stage: Stage) -> bool {
    stage == Stage::Parse
        && error.code == ErrorCode::NotFound
        && error.at.is_some()
        && error.facts.contains_key(&ErrorFact::Name)
        && !error.facts.contains_key(&ErrorFact::Reason)
}

fn classify_special_reason(
    error: &Error,
    reason: &str,
    stage: Stage,
) -> Option<(ExitKind, String, String)> {
    let path = error
        .facts
        .get(&ErrorFact::Path)
        .and_then(Value::as_str)
        .unwrap_or("<path>");
    let name = error
        .facts
        .get(&ErrorFact::Name)
        .and_then(Value::as_str)
        .unwrap_or("");

    match reason {
        "prompt_file" => Some(classify_file_io(error.code, path, true)),
        "prompt_path" => Some((
            ExitKind::UsageOrCheck,
            String::from("cli.invalid_path"),
            String::from("Pass a local UTF-8 `.md` file path as `<PROMPT_FILE>`."),
        )),
        "help_scope" => Some((
            ExitKind::UsageOrCheck,
            String::from("cli.unknown_help_scope"),
            String::from("Run `runvil doc` to list valid help scopes."),
        )),
        "include_dir" => Some((
            ExitKind::UsageOrCheck,
            String::from("cli.include_dir_invalid"),
            format!("Verify the directory {path} exists and is readable, or update `{name}`."),
        )),
        "input_file" => Some(classify_file_io(error.code, path, false)),
        "stdin" => Some(classify_stdin_io(error.code)),
        "invalid_json" => Some(classify_invalid_json(error, path)),
        "not_an_object" => Some((
            ExitKind::UsageOrCheck,
            String::from("cli.invalid_args"),
            String::from(
                "Wrap the input in a JSON object matching the prompt's `args:` schema, such as `{\"text\": \"...\"}`.",
            ),
        )),
        "workdir_invalid" => Some((
            ExitKind::UsageOrCheck,
            String::from("cli.workdir_invalid"),
            String::from(
                "Pass an existing directory path to `--workdir` or omit `--workdir` to use the isolated memory filesystem.",
            ),
        )),
        "cli_search_rps" => Some((
            ExitKind::UsageOrCheck,
            String::from("cli.usage"),
            String::from(
                "Pass a positive finite number of requests per second via `--search-rps` or `RUNVIL_SEARCH_RPS`.",
            ),
        )),
        "env_search_rps" => Some((
            ExitKind::UsageOrCheck,
            String::from("cli.invalid_env"),
            String::from(
                "Set `RUNVIL_SEARCH_RPS` to a positive finite number such as `1` or `0.5`, pass `--search-rps <RPS>` to override it, or unset `RUNVIL_SEARCH_RPS`.",
            ),
        )),
        _ => classify_host_or_provider_reason(error, reason, path, name, stage),
    }
}

fn classify_host_or_provider_reason(
    error: &Error,
    reason: &str,
    path: &str,
    name: &str,
    stage: Stage,
) -> Option<(ExitKind, String, String)> {
    match reason {
        "provider_auth" => Some((
            ExitKind::Gateway,
            String::from("provider.auth_failed"),
            format!(
                "Run `runvil auth` (or `runvil auth set {name}`) to store a key in your OS keyring, set `{name}` in the environment to call `{path}` directly, or pass `--gateway-url` / `RUNVIL_GATEWAY_URL` to route through a Runvil Gateway."
            ),
        )),
        "provider_rejected_key" => Some((
            ExitKind::Gateway,
            String::from("provider.auth_failed"),
            format!(
                "The upstream provider for `{path}` rejected `{name}` (HTTP 401/403). Run `runvil auth` (or `runvil auth set {name} --verify`) to replace the expired or invalid key."
            ),
        )),
        "provider_empty_key" => Some((
            ExitKind::Gateway,
            String::from("provider.auth_failed"),
            format!("Set `{name}` to a non-empty API key or run `runvil auth set {name}`."),
        )),
        "provider_config" => Some((
            ExitKind::Gateway,
            String::from("provider.config"),
            String::from(
                "Pass a valid `<provider>/<model>` slug such as `anthropic/claude-sonnet-4-5`, or pass `--gateway-url` to route through a Runvil Gateway.",
            ),
        )),
        "brave_auth" => Some((
            ExitKind::Gateway,
            String::from("provider.auth_failed"),
            String::from(
                "Pass a non-empty Brave Search API key after `--brave-key`, set `BRAVE_API_KEY`, or run `runvil auth set brave`.",
            ),
        )),
        "brave_base_url" => Some((
            ExitKind::Gateway,
            String::from("provider.config"),
            format!(
                "Set `BRAVE_SEARCH_BASE_URL` to a valid http(s) URL such as `{name}`, or unset `BRAVE_SEARCH_BASE_URL`."
            ),
        )),
        "gateway_url" => Some((
            ExitKind::Gateway,
            String::from("gateway.config"),
            String::from(
                "Set `--gateway-url` or `RUNVIL_GATEWAY_URL` to a valid http(s) Gateway API root URL such as `http://127.0.0.1:8189/v1`.",
            ),
        )),
        "gateway_empty_key" => Some((
            ExitKind::Gateway,
            String::from("gateway.auth_failed"),
            String::from(
                "Set `RUNVIL_GATEWAY_API_KEY` or `--gateway-key` to a non-empty bearer token.",
            ),
        )),
        "gateway_missing_key" => Some((
            ExitKind::Gateway,
            String::from("gateway.auth_failed"),
            String::from(
                "Set `RUNVIL_GATEWAY_API_KEY` in the environment (preferred) or pass `--gateway-key <KEY>`.",
            ),
        )),
        "gateway_key_without_url" => Some((
            ExitKind::Gateway,
            String::from("gateway.config"),
            String::from(
                "Pass `--gateway-url <URL>` or set `RUNVIL_GATEWAY_URL`, or omit `--gateway-key` to use local `gateway.json` discovery.",
            ),
        )),
        "gateway_discovery_file" | "gateway_discovery_task" => Some((
            ExitKind::Gateway,
            String::from("gateway.discovery_failed"),
            String::from(
                "Pass `--model <provider>/<model>` with its API key env var, start Runvil Gateway so `<home>/.runvil/run/gateway.json` is live, set `RUNVIL_GATEWAY_URL` / `--gateway-url`, or pass `--offline` for model-free prompts.",
            ),
        )),
        _ => classify_io_or_stage_reason(error, reason, path, name, stage),
    }
}

fn classify_io_or_stage_reason(
    error: &Error,
    reason: &str,
    path: &str,
    name: &str,
    stage: Stage,
) -> Option<(ExitKind, String, String)> {
    match reason {
        "plugin_resources" => Some((
            ExitKind::Plugin,
            String::from("plugin.resources_failed"),
            String::from("Check web search configuration and plugin resource bindings."),
        )),
        "directory" if error.code == ErrorCode::PluginLoadFailed => {
            let fix = match name {
                "cli_dir" => {
                    String::from("Verify the `--plugins-dir <DIR>` path exists and is readable.")
                }
                "user_dir" => String::from(
                    "Fix permissions on `~/.runvil/plugins` or pass `--no-user-plugins` to skip it.",
                ),
                "system_dir" => String::from(
                    "Fix permissions on the system Runvil plugins directory or pass `--no-system-plugins` to skip it.",
                ),
                _ => format!("Verify directory {path} exists and is readable."),
            };
            Some((ExitKind::Plugin, String::from("plugin.load_failed"), fix))
        }
        "host_init" => Some((
            ExitKind::Runtime,
            String::from("host.init_failed"),
            String::from(
                "Retry the command; if the failure persists, inspect the loaded plugins with `--plugins-dir` or `--plugin`.",
            ),
        )),
        "host_parse" => Some((
            ExitKind::Runtime,
            String::from("host.parse_failed"),
            String::from("Re-run with `--check` to inspect prompt parse diagnostics."),
        )),
        "journal_dir" => Some((
            ExitKind::Runtime,
            String::from("journal.io_error"),
            format!("Verify write permissions for journal directory {path}."),
        )),
        "journal_bind" => Some((
            ExitKind::Runtime,
            String::from("journal.bind_failed"),
            String::from("Retry the command with a fresh journal session."),
        )),
        "trace_dir" => Some((
            ExitKind::Runtime,
            String::from("trace.io_error"),
            format!(
                "Verify write permissions for trace directory {path} or pass `--trace -` to stream to stderr."
            ),
        )),
        "trace_open" => Some((
            ExitKind::Runtime,
            String::from("trace.io_error"),
            format!(
                "Verify the `--trace` path {path} is writable or pass `--trace -` to stream to stderr."
            ),
        )),
        "trace_write" => Some((
            ExitKind::Runtime,
            String::from("trace.io_error"),
            String::from(
                "Verify available disk space and permissions for the `--trace` destination.",
            ),
        )),
        "output_dir" | "output_temp" | "output_write" | "output_rename" => {
            let fix = match reason {
                "output_dir" => format!("Verify write permissions for output directory {path}."),
                "output_temp" => format!("Verify write permissions and free space in {path}."),
                "output_rename" => format!(
                    "Verify {path} is not a directory and its parent directory is writable."
                ),
                _ => format!("Verify disk space and write permissions for {path}."),
            };
            Some((ExitKind::Runtime, String::from("output.io_error"), fix))
        }
        _ if stage == Stage::Parse && error.code == ErrorCode::ArgsInvalid => {
            let inline =
                error.facts.get(&ErrorFact::Rule).and_then(Value::as_str) == Some("inline_text");
            let fix = if inline {
                String::from(
                    "This prompt's `args:` schema does not match a single plain string; pass a JSON object via `--input '{...}'` or `--input-file <PATH>`.",
                )
            } else {
                String::from(
                    "Update the JSON arguments to match the prompt's `args:` schema (`--input '{...}'` or `--input-file <PATH>`).",
                )
            };
            Some((
                ExitKind::UsageOrCheck,
                String::from("cli.invalid_args"),
                fix,
            ))
        }
        _ => None,
    }
}

fn classify_file_io(code: ErrorCode, path: &str, is_prompt: bool) -> (ExitKind, String, String) {
    let (diag_code, fix) = match (code, is_prompt) {
        (ErrorCode::NotFound, true) => (
            "cli.file_not_found",
            format!("Verify the prompt file path {path} exists and retry."),
        ),
        (ErrorCode::NotFound, false) => (
            "cli.file_not_found",
            format!(
                "Verify the `--input-file` path {path} exists, or pass `--input-file -` to read JSON from stdin."
            ),
        ),
        (ErrorCode::NotUtf8, true) => (
            "cli.invalid_utf8",
            format!("Save prompt file {path} as valid UTF-8 text."),
        ),
        (ErrorCode::NotUtf8, false) => (
            "cli.invalid_utf8",
            format!("Convert {path} to valid UTF-8 encoded JSON."),
        ),
        (_, true) => (
            "cli.io_error",
            format!("Verify read permissions on prompt file {path}."),
        ),
        (_, false) => (
            "cli.io_error",
            format!("Verify read permissions on input file {path}."),
        ),
    };
    (ExitKind::UsageOrCheck, String::from(diag_code), fix)
}

fn classify_stdin_io(code: ErrorCode) -> (ExitKind, String, String) {
    if code == ErrorCode::NotUtf8 {
        (
            ExitKind::UsageOrCheck,
            String::from("cli.invalid_utf8"),
            String::from("Encode the JSON piped to `--input-file -` as valid UTF-8."),
        )
    } else {
        (
            ExitKind::UsageOrCheck,
            String::from("cli.io_error"),
            String::from("Pipe UTF-8 JSON to stdin when using `--input-file -`."),
        )
    }
}

fn classify_invalid_json(error: &Error, path: &str) -> (ExitKind, String, String) {
    let (line, col) = error
        .at
        .as_ref()
        .map_or((1, 1), |loc| (loc.start_line.get(), loc.start_column.get()));
    (
        ExitKind::UsageOrCheck,
        String::from("cli.invalid_json"),
        format!("Fix the JSON syntax error in {path} at line {line}, column {col} and re-run."),
    )
}

fn base_exit_kind(error: &Error, stage: Stage, offline: bool) -> ExitKind {
    match error.code {
        ErrorCode::PluginLoadFailed => ExitKind::Plugin,
        ErrorCode::Canceled => ExitKind::Canceled,
        ErrorCode::FrontmatterInvalid
        | ErrorCode::StructureInvalid
        | ErrorCode::FenceInvalid
        | ErrorCode::UnsupportedVersion
        | ErrorCode::LuaCompile
        | ErrorCode::ArgsInvalid => ExitKind::UsageOrCheck,
        ErrorCode::RequirementsUnmet | ErrorCode::NotFound | ErrorCode::NotUtf8 | ErrorCode::Io
            if stage == Stage::Parse =>
        {
            ExitKind::UsageOrCheck
        }
        ErrorCode::Unavailable | ErrorCode::Transport if !offline => ExitKind::Gateway,
        _ if stage == Stage::Plugin => ExitKind::Plugin,
        _ => ExitKind::Runtime,
    }
}

fn base_code(error: &Error, stage: Stage, offline: bool, missing_include: bool) -> String {
    if missing_include {
        return String::from("prompt.missing_include");
    }
    match error.code {
        ErrorCode::FrontmatterInvalid => String::from("prompt.frontmatter_invalid"),
        ErrorCode::StructureInvalid => String::from("prompt.structure_invalid"),
        ErrorCode::FenceInvalid => String::from("prompt.fence_invalid"),
        ErrorCode::UnsupportedVersion => String::from("prompt.unsupported_version"),
        ErrorCode::LuaCompile => String::from("lua.compile"),
        ErrorCode::LuaRuntime => String::from("lua.runtime"),
        ErrorCode::ArgsInvalid => String::from("prompt.args_invalid"),
        ErrorCode::PluginLoadFailed => String::from("plugin.load_failed"),
        ErrorCode::Canceled => String::from("run.canceled"),
        ErrorCode::RequirementsUnmet if stage == Stage::Parse => {
            String::from("prompt.requirements_unmet")
        }
        ErrorCode::Unavailable if !offline => String::from("gateway.unavailable"),
        ErrorCode::Transport if !offline => String::from("gateway.transport"),
        other => String::from(other.tag()),
    }
}

fn build_fix_hint(error: &Error, offline: bool, prompt_cmd: &str, missing_include: bool) -> String {
    if missing_include {
        let missing = error
            .facts
            .get(&ErrorFact::Name)
            .and_then(Value::as_str)
            .unwrap_or("<prompt.md>");
        return format!(
            "Create {missing:?} in one of the searched directories, fix the filename in `prompts:`, or pass `--include-dir <DIR>` / `--prompts-dir <DIR>` pointing to its folder."
        );
    }

    match error.code {
        ErrorCode::FrontmatterInvalid => format!(
            "Ensure the file starts and ends its YAML front matter with `---`, declares required `name` and `description` keys, and uses only supported front-matter keys (`name`, `title`, `description`, `runvil`, `max_tool_iterations`, `uses`, `args`, `models`, `prompts`, `annotations`), then re-run `runvil {prompt_cmd} --check`."
        ),
        ErrorCode::StructureInvalid => format!(
            "Fix the markdown heading hierarchy so every section has a non-empty name unique among its siblings, no heading is shallower than the first heading, and child headings step down by one level at a time, then re-run `runvil {prompt_cmd} --check`."
        ),
        ErrorCode::FenceInvalid => format!(
            "Open every Lua code block with an exact ```` ```lua ```` fence and close it with an exact ```` ``` ```` fence, then re-run `runvil {prompt_cmd} --check`."
        ),
        ErrorCode::UnsupportedVersion => {
            String::from("Set `runvil: 0` in the prompt front matter to match this Engine build.")
        }
        ErrorCode::LuaCompile => {
            let line_hint = error
                .at
                .as_ref()
                .map_or_else(String::new, |at| format!(" around line {}", at.start_line));
            format!(
                "Check the Lua code{line_hint} for an unclosed string, missing `end`, or invalid syntax, then re-run `runvil {prompt_cmd} --check`."
            )
        }
        ErrorCode::LuaRuntime => String::from(
            "Inspect the Lua code at the reported location and re-run with `--trace` to view the preceding Engine steps.",
        ),
        ErrorCode::Substitution => String::from(
            "Fix the `{{ ... }}` placeholder syntax in the section prose or initialize the variable it reads before the prose block runs.",
        ),
        _ => build_runtime_fix_hint(error, offline),
    }
}

fn build_runtime_fix_hint(error: &Error, offline: bool) -> String {
    match error.code {
        ErrorCode::RequirementsUnmet => {
            let reason = error.facts.get(&ErrorFact::Reason).and_then(Value::as_str);
            if reason == Some("model_absent") {
                String::from(
                    "Pass a model ID served by your Gateway via `--model <NAME>`, or omit `--model` to use the Gateway's default model.",
                )
            } else {
                String::from(
                    "Place the plugin library in the prompt directory, `~/.runvil/plugins`, or the system Runvil plugins directory, pass `--plugins-dir <DIR>` / `--plugin <PATH>`, or remove unused entries from the prompt's `uses:` list.",
                )
            }
        }
        ErrorCode::ArgsInvalid => String::from(
            "Pass a JSON object matching the prompt's `args:` schema via `--input '{...}'` or `--input-file <PATH>`.",
        ),
        ErrorCode::PluginLoadFailed => plugin_load_fix_hint(error),
        ErrorCode::ModelRequired if offline => String::from(
            "This prompt invokes a model; remove `--offline` and configure a Gateway via `--gateway-url`, `RUNVIL_GATEWAY_URL`, or local `gateway.json`.",
        ),
        ErrorCode::ModelRequired => String::from(
            "Configure at least one model in Runvil Gateway or select one explicitly with `--model <NAME>`.",
        ),
        ErrorCode::Unavailable => String::from(
            "Verify Runvil Gateway is running and credentials (`--gateway-key` / `RUNVIL_GATEWAY_API_KEY`) are valid, or pass `--offline` for model-free prompts.",
        ),
        ErrorCode::Transport => String::from(
            "Verify Runvil Gateway is reachable at `--gateway-url` / `RUNVIL_GATEWAY_URL` (or local `gateway.json`) and retry.",
        ),
        ErrorCode::RateLimited | ErrorCode::Overloaded | ErrorCode::ServerError => {
            String::from("Wait briefly and retry the run, or switch models with `--model <NAME>`.")
        }
        ErrorCode::Timeout => String::from(
            "Retry the run or increase `--timeout <SECONDS>` if the model needs more time.",
        ),
        ErrorCode::ContextOverflow | ErrorCode::ContextExhausted => String::from(
            "Reduce the prompt or input size, or select a model with a larger context window using `--model <NAME>`.",
        ),
        ErrorCode::ToolInvalidArguments => String::from(
            "Check the tool's parameter schema and fix the argument table passed to `tools.call`.",
        ),
        ErrorCode::UnboundTool => String::from(
            "Verify the tool ID (`pack/tool`) and ensure its plugin is in the prompt directory, `--plugins-dir <DIR>`, `~/.runvil/plugins`, the system Runvil plugins directory, or `--plugin <PATH>`.",
        ),
        ErrorCode::OutOfScopeTool => String::from(
            "Offer the tool in the section with `tools.offer` before the model attempts to call it.",
        ),
        ErrorCode::ModelOnlyTool => String::from(
            "Offer this tool to the model with `tools.offer` instead of calling it directly from Lua via `tools.call`.",
        ),
        ErrorCode::ToolLoopExhausted => String::from(
            "Raise `max_tool_iterations` in the prompt front matter or simplify the section's tool loop.",
        ),
        ErrorCode::Canceled => String::from(
            "Inspect the `--trace` log for partial progress, and increase `--timeout <SECONDS>` if the run timed out.",
        ),
        other => String::from(other.prose()),
    }
}

fn plugin_load_fix_hint(error: &Error) -> String {
    match error.facts.get(&ErrorFact::Reason).and_then(Value::as_str) {
        Some("directory") => String::from(
            "Verify the plugin directory exists and is readable, or disable optional directories with `--no-user-plugins` / `--no-system-plugins`.",
        ),
        Some("open") => String::from(
            "Verify the plugin file exists, is a valid shared library for this platform, and its dynamic dependencies are available (or disable user/system scanning with `--no-user-plugins` / `--no-system-plugins`).",
        ),
        Some("missing_entry") => String::from(
            "Ensure every shared library in the searched plugin directories (or `--plugin <PATH>`) exports `runvil_plugin`, and remove unrelated shared libraries from those directories.",
        ),
        Some("duplicate" | "pack") => String::from(
            "Remove duplicate plugins or conflicting Pack providers across the searched plugin directories or `--plugin` arguments.",
        ),
        _ => String::from(
            "Verify the plugin path and confirm the plugin was built against the matching `runvil-plugin-api` ABI commit.",
        ),
    }
}
