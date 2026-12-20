use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use runvil::{Error, ErrorCode, ErrorFact, SourceLoc};
use serde_json::{Map, Value, json};

use crate::cli::{CliError, ErrorFormat};
use crate::redact::Redactor;

pub const EXIT_RUNTIME: u8 = 1;
pub const EXIT_USAGE_OR_CHECK: u8 = 2;
pub const EXIT_GATEWAY: u8 = 3;
pub const EXIT_CANCELED: u8 = 4;
pub const EXIT_PLUGIN: u8 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorStage {
    Parse,
    Plugin,
    Runtime,
}

pub struct ErrorContext<'a> {
    pub prompt_display: String,
    pub prompt_paths: &'a BTreeMap<String, PathBuf>,
    pub searched_dirs: &'a [PathBuf],
    pub searched_plugin_dirs: &'a [PathBuf],
    pub installed_packs: &'a [String],
    pub offline: bool,
    pub stage: ErrorStage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceSpan {
    pub file: String,
    pub line: u32,
    pub column: u32,
    pub end_line: Option<u32>,
    pub end_column: Option<u32>,
    pub source_line: Option<String>,
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    inner: Box<DiagnosticInner>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DiagnosticInner {
    exit_code: u8,
    code: String,
    message: String,
    span: Option<SourceSpan>,
    notes: Vec<(String, String)>,
    facts: BTreeMap<String, Value>,
    fix: String,
}

impl Diagnostic {
    pub fn new(
        exit_code: u8,
        code: impl Into<String>,
        message: impl Into<String>,
        fix: impl Into<String>,
    ) -> Self {
        Self {
            inner: Box::new(DiagnosticInner {
                exit_code,
                code: code.into(),
                message: message.into(),
                span: None,
                notes: Vec::new(),
                facts: BTreeMap::new(),
                fix: fix.into(),
            }),
        }
    }

    pub fn exit_code(&self) -> u8 {
        self.inner.exit_code
    }

    #[cfg(test)]
    pub fn code(&self) -> &str {
        &self.inner.code
    }

    pub fn message(&self) -> &str {
        &self.inner.message
    }

    #[cfg(test)]
    pub fn span(&self) -> Option<&SourceSpan> {
        self.inner.span.as_ref()
    }

    #[cfg(test)]
    pub fn notes(&self) -> &[(String, String)] {
        &self.inner.notes
    }

    pub fn with_span(mut self, span: SourceSpan) -> Self {
        self.inner.span = Some(span);
        self
    }

    pub fn with_note(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.inner.notes.push((key.into(), value.into()));
        self
    }

    pub fn with_fact(mut self, key: impl Into<String>, value: Value) -> Self {
        self.inner.facts.insert(key.into(), value);
        self
    }

    pub fn from_cli_error(error: &CliError) -> Self {
        Self::new(
            EXIT_USAGE_OR_CHECK,
            "cli.usage",
            error.message.clone(),
            error.fix.clone(),
        )
    }

    pub fn from_runvil_error(error: &Error, context: &ErrorContext<'_>) -> Self {
        let is_missing_include = context.stage == ErrorStage::Parse
            && error.code == ErrorCode::NotFound
            && error.at.is_some()
            && error.facts.contains_key(&ErrorFact::Name);

        let exit_code = classify_exit_code(error, context);
        let code = map_error_code(error, context, is_missing_include);
        let message = if is_missing_include {
            let missing = error
                .facts
                .get(&ErrorFact::Name)
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            format!("included prompt {missing:?} not found")
        } else {
            error.message.clone()
        };

        let mut facts = BTreeMap::new();
        for (key, value) in &error.facts {
            facts.insert(String::from(fact_name(*key)), value.clone());
        }

        let mut notes = Vec::new();
        if is_missing_include && !context.searched_dirs.is_empty() {
            let searched = context
                .searched_dirs
                .iter()
                .map(|dir| dir.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(", ");
            notes.push((String::from("searched"), searched));
        }

        let show_installed_packs = !context.installed_packs.is_empty()
            && ((error.code == ErrorCode::RequirementsUnmet
                && error.facts.get(&ErrorFact::Reason).and_then(Value::as_str)
                    != Some("model_absent"))
                || error.code == ErrorCode::UnboundTool);
        if show_installed_packs {
            facts.insert(
                String::from("installed_packs"),
                Value::Array(
                    context
                        .installed_packs
                        .iter()
                        .cloned()
                        .map(Value::String)
                        .collect::<Vec<_>>(),
                ),
            );
            notes.push((
                String::from("installed_packs"),
                context.installed_packs.join(", "),
            ));
            if !context.searched_plugin_dirs.is_empty() {
                let dirs = context
                    .searched_plugin_dirs
                    .iter()
                    .map(|dir| dir.to_string_lossy().into_owned())
                    .collect::<Vec<_>>();
                facts.insert(
                    String::from("searched_plugin_dirs"),
                    Value::Array(dirs.iter().cloned().map(Value::String).collect::<Vec<_>>()),
                );
                notes.push((String::from("searched_plugin_dirs"), dirs.join(", ")));
            }
        }

        let label = span_label(error, is_missing_include);
        let span = error
            .at
            .as_ref()
            .map(|at| build_source_span(at, context.prompt_paths, label));

        let fix = build_fix_hint(error, context, is_missing_include);

        Self {
            inner: Box::new(DiagnosticInner {
                exit_code,
                code,
                message,
                span,
                notes,
                facts,
                fix,
            }),
        }
    }

    pub fn render(&self, format: ErrorFormat, redactor: &Redactor) -> String {
        match format {
            ErrorFormat::Text => self.render_text(redactor),
            ErrorFormat::Json => self.render_json(redactor),
        }
    }

    fn render_text(&self, redactor: &Redactor) -> String {
        let code = redactor.redact_str(&self.inner.code);
        let message = redactor.redact_str(&self.inner.message);
        let fix = redactor.redact_str(&self.inner.fix);

        let mut out = format!("error[{code}]: {message}");

        if let Some(span) = &self.inner.span {
            let file = redactor.redact_str(&span.file);
            let line_num = span.line;
            let col_num = span.column.max(1);
            out.push_str(&format!("\n  --> {file}:{line_num}:{col_num}"));

            if let Some(raw_line) = &span.source_line {
                let source_line = redactor.redact_str(raw_line);
                let line_label = line_num.to_string();
                let gutter = " ".repeat(line_label.len());
                let (caret_offset, caret_len) = caret_range(&source_line, span);
                let padding = " ".repeat(caret_offset);
                let carets = "^".repeat(caret_len.max(1));

                out.push_str(&format!("\n{gutter} |"));
                out.push_str(&format!("\n{line_label} | {source_line}"));
                out.push_str(&format!("\n{gutter} | {padding}{carets}"));
                if let Some(label) = &span.label {
                    let clean_label = redactor.redact_str(label);
                    out.push(' ');
                    out.push_str(&clean_label);
                }
                out.push_str(&format!("\n{gutter} |"));
            }
        }

        for (key, value) in &self.inner.notes {
            let clean_value = redactor.redact_str(value);
            out.push_str(&format!("\n   = {key}: {clean_value}"));
        }

        if !fix.is_empty() {
            out.push_str(&format!("\n   = fix: {fix}"));
        }

        out
    }

    fn render_json(&self, redactor: &Redactor) -> String {
        let mut facts_map = Map::new();
        for (key, value) in &self.inner.facts {
            facts_map.insert(key.clone(), value.clone());
        }
        for (key, value) in &self.inner.notes {
            facts_map
                .entry(key.clone())
                .or_insert_with(|| Value::String(value.clone()));
        }

        let (file, line, column) = match &self.inner.span {
            Some(span) => (
                Value::String(span.file.clone()),
                Value::from(span.line),
                Value::from(span.column),
            ),
            None => (Value::Null, Value::Null, Value::Null),
        };

        let payload = json!({
            "code": self.inner.code,
            "file": file,
            "line": line,
            "column": column,
            "message": self.inner.message,
            "facts": Value::Object(facts_map),
            "fix": self.inner.fix,
        });

        let redacted = redactor.redact_json(&payload);
        serde_json::to_string(&redacted).unwrap_or_else(|_| String::from("{}"))
    }
}

pub fn read_line_from_str(text: &str, line_number: u32) -> Option<String> {
    let index = usize::try_from(line_number.checked_sub(1)?).ok()?;
    text.lines()
        .nth(index)
        .map(|line| line.trim_end_matches('\r').to_owned())
}

pub fn read_line_from_file(path: &Path, line_number: u32) -> Option<String> {
    let contents = fs::read_to_string(path).ok()?;
    read_line_from_str(&contents, line_number)
}

fn classify_exit_code(error: &Error, context: &ErrorContext<'_>) -> u8 {
    match error.code {
        ErrorCode::PluginLoadFailed => EXIT_PLUGIN,
        ErrorCode::Canceled => EXIT_CANCELED,
        ErrorCode::FrontmatterInvalid
        | ErrorCode::StructureInvalid
        | ErrorCode::FenceInvalid
        | ErrorCode::UnsupportedVersion
        | ErrorCode::LuaCompile
        | ErrorCode::ArgsInvalid => EXIT_USAGE_OR_CHECK,
        ErrorCode::RequirementsUnmet if context.stage == ErrorStage::Parse => EXIT_USAGE_OR_CHECK,
        ErrorCode::NotFound | ErrorCode::NotUtf8 | ErrorCode::Io
            if context.stage == ErrorStage::Parse =>
        {
            EXIT_USAGE_OR_CHECK
        }
        ErrorCode::Unavailable | ErrorCode::Transport if !context.offline => EXIT_GATEWAY,
        _ if context.stage == ErrorStage::Plugin => EXIT_PLUGIN,
        _ => EXIT_RUNTIME,
    }
}

fn map_error_code(error: &Error, context: &ErrorContext<'_>, is_missing_include: bool) -> String {
    if is_missing_include {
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
        ErrorCode::RequirementsUnmet if context.stage == ErrorStage::Parse => {
            String::from("prompt.requirements_unmet")
        }
        ErrorCode::Unavailable if !context.offline => String::from("gateway.unavailable"),
        ErrorCode::Transport if !context.offline => String::from("gateway.transport"),
        other => String::from(other.tag()),
    }
}

fn fact_name(fact: ErrorFact) -> &'static str {
    match fact {
        ErrorFact::Path => "path",
        ErrorFact::Name => "name",
        ErrorFact::Task => "task",
        ErrorFact::Tasks => "tasks",
        ErrorFact::Anchor => "anchor",
        ErrorFact::Count => "count",
        ErrorFact::Limit => "limit",
        ErrorFact::Rule => "rule",
        ErrorFact::ValidUpTo => "valid_up_to",
        ErrorFact::Reason => "reason",
        ErrorFact::FinishReason => "finish_reason",
        ErrorFact::Section => "section",
        ErrorFact::Chain => "chain",
        ErrorFact::Run => "run",
    }
}

fn span_label(error: &Error, is_missing_include: bool) -> Option<String> {
    if is_missing_include {
        return Some(String::from("referenced in front-matter `prompts:` list"));
    }
    if error.code == ErrorCode::LuaCompile {
        let section = error.facts.get(&ErrorFact::Section).and_then(Value::as_str);
        return Some(match section {
            Some(name) if !name.is_empty() => format!("Lua parse error in section {name:?}"),
            _ => String::from("Lua parse error"),
        });
    }
    None
}

fn build_source_span(
    at: &SourceLoc,
    prompt_paths: &BTreeMap<String, PathBuf>,
    label: Option<String>,
) -> SourceSpan {
    let resolved_path = prompt_paths
        .get(&at.file)
        .cloned()
        .unwrap_or_else(|| PathBuf::from(&at.file));
    let display_file = resolved_path.to_string_lossy().into_owned();
    let source_line = read_line_from_file(&resolved_path, at.start_line.get());
    SourceSpan {
        file: display_file,
        line: at.start_line.get(),
        column: at.start_column.get(),
        end_line: Some(at.end_line.get()),
        end_column: Some(at.end_column.get()),
        source_line,
        label,
    }
}

fn caret_range(source_line: &str, span: &SourceSpan) -> (usize, usize) {
    let char_count = source_line.chars().count();
    let col_idx = usize::try_from(span.column.saturating_sub(1)).unwrap_or(0);

    if span.end_line == Some(span.line)
        && let Some(end_col) = span.end_column
        && end_col > span.column
    {
        let len = usize::try_from(end_col - span.column).unwrap_or(1);
        return (col_idx.min(char_count), len);
    }

    if span.column <= 1 {
        let leading = source_line
            .chars()
            .take_while(|ch| ch.is_whitespace())
            .count();
        let trimmed_len = source_line.trim().chars().count();
        if trimmed_len > 0 {
            return (leading, trimmed_len);
        }
    }

    let offset = col_idx.min(char_count);
    let tail = source_line.chars().skip(offset).collect::<String>();
    let token_len = tail
        .chars()
        .take_while(|ch| !ch.is_whitespace())
        .count()
        .max(1);
    (offset, token_len)
}

fn build_fix_hint(error: &Error, context: &ErrorContext<'_>, is_missing_include: bool) -> String {
    let prompt_cmd = &context.prompt_display;
    if is_missing_include {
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
            "Ensure the file starts and ends its YAML front matter with `---`, declares required `name` and `description` keys, and uses only supported front-matter keys (`name`, `title`, `description`, `runvil`, `max_tool_iterations`, `uses`, `args`, `models`, `prompts`, `annotations`), then re-run `runvil-agent {prompt_cmd} --check`."
        ),
        ErrorCode::StructureInvalid => format!(
            "Fix the markdown heading hierarchy so every section has a non-empty name unique among its siblings, no heading is shallower than the first heading, and child headings step down by one level at a time, then re-run `runvil-agent {prompt_cmd} --check`."
        ),
        ErrorCode::FenceInvalid => format!(
            "Open every Lua code block with an exact ```` ```lua ```` fence and close it with an exact ```` ``` ```` fence, then re-run `runvil-agent {prompt_cmd} --check`."
        ),
        ErrorCode::UnsupportedVersion => {
            String::from("Set `runvil: 0` in the prompt front matter to match this Engine build.")
        }
        ErrorCode::LuaCompile => {
            let line_hint = error
                .at
                .as_ref()
                .map(|at| format!(" around line {}", at.start_line))
                .unwrap_or_default();
            format!(
                "Check the Lua code{line_hint} for an unclosed string, missing `end`, or invalid syntax, then re-run `runvil-agent {prompt_cmd} --check`."
            )
        }
        ErrorCode::LuaRuntime => String::from(
            "Inspect the Lua code at the reported location and re-run with `--trace` to view the preceding Engine steps.",
        ),
        ErrorCode::Substitution => String::from(
            "Fix the `{{ ... }}` placeholder syntax in the section prose or initialize the variable it reads before the prose block runs.",
        ),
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
        ErrorCode::PluginLoadFailed => {
            let reason = error.facts.get(&ErrorFact::Reason).and_then(Value::as_str);
            match reason {
                Some("directory") => String::from(
                    "Verify the plugin directory exists and is readable, or disable optional directories with `--no-user-plugins` / `--no-system-plugins`.",
                ),
                Some("open") => String::from(
                    "Verify the plugin file exists, is a valid shared library for this platform, and its dynamic dependencies are available (or disable user/system scanning with `--no-user-plugins` / `--no-system-plugins`).",
                ),
                Some("missing_entry") => String::from(
                    "Ensure every shared library in the searched plugin directories (or `--plugin <PATH>`) exports `runvil_plugin`, and remove unrelated shared libraries from those directories.",
                ),
                Some("duplicate") | Some("pack") => String::from(
                    "Remove duplicate plugins or conflicting Pack providers across the searched plugin directories or `--plugin` arguments.",
                ),
                _ => String::from(
                    "Verify the plugin path and confirm the plugin was built against the matching `runvil-plugin-api` ABI commit.",
                ),
            }
        }
        ErrorCode::ModelRequired => {
            if context.offline {
                String::from(
                    "This prompt invokes a model; remove `--offline` and configure a Gateway via `--gateway-url`, `RUNVIL_GATEWAY_URL`, or local `gateway.json`.",
                )
            } else {
                String::from(
                    "Configure at least one model in Runvil Gateway or select one explicitly with `--model <NAME>`.",
                )
            }
        }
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

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use super::*;

    #[test]
    fn renders_text_diagnostic_with_source_snippet_and_redaction() {
        let diag = Diagnostic::new(
            EXIT_USAGE_OR_CHECK,
            "lua.compile",
            "unexpected symbol near 'then' with secret-token-123",
            "Check line 42 and re-run `runvil-agent prompts/diligence.md --check`.",
        )
        .with_span(SourceSpan {
            file: String::from("prompts/diligence.md"),
            line: 42,
            column: 18,
            end_line: Some(42),
            end_column: Some(22),
            source_line: Some(String::from("if company == \"\" then return end")),
            label: Some(String::from(
                "Lua parse error in section \"Validate Input\"",
            )),
        });

        let redactor = Redactor::new([String::from("secret-token-123")]);
        let rendered = diag.render(ErrorFormat::Text, &redactor);
        assert_eq!(
            rendered,
            concat!(
                "error[lua.compile]: unexpected symbol near 'then' with [REDACTED]\n",
                "  --> prompts/diligence.md:42:18\n",
                "   |\n",
                "42 | if company == \"\" then return end\n",
                "   |                  ^^^^ Lua parse error in section \"Validate Input\"\n",
                "   |\n",
                "   = fix: Check line 42 and re-run `runvil-agent prompts/diligence.md --check`.",
            )
        );
    }

    #[test]
    fn renders_json_diagnostic_with_required_fields() {
        let diag = Diagnostic::new(
            EXIT_USAGE_OR_CHECK,
            "cli.invalid_json",
            "invalid JSON input",
            "Fix the JSON syntax.",
        )
        .with_span(SourceSpan {
            file: String::from("input.json"),
            line: 2,
            column: 5,
            end_line: None,
            end_column: None,
            source_line: None,
            label: None,
        })
        .with_fact("reason", Value::from("parse_error"));

        let redactor = Redactor::default();
        let parsed = serde_json::from_str::<Value>(&diag.render(ErrorFormat::Json, &redactor))
            .expect("valid json");
        assert_eq!(
            parsed,
            json!({
                "code": "cli.invalid_json",
                "file": "input.json",
                "line": 2,
                "column": 5,
                "message": "invalid JSON input",
                "facts": { "reason": "parse_error" },
                "fix": "Fix the JSON syntax.",
            })
        );
    }

    #[test]
    fn classifies_missing_include_from_runvil_error() {
        let mut error = Error::new(
            ErrorCode::NotFound,
            "no prompt named worker.md",
            "No prompt.",
        );
        error
            .facts
            .insert(ErrorFact::Name, Value::from("worker.md"));
        error.at = Some(SourceLoc::line("main.md", NonZeroU32::new(7).unwrap()));

        let prompt_paths = BTreeMap::new();
        let searched = vec![PathBuf::from("prompts"), PathBuf::from("./shared")];
        let ctx = ErrorContext {
            prompt_display: String::from("prompts/main.md"),
            prompt_paths: &prompt_paths,
            searched_dirs: &searched,
            searched_plugin_dirs: &[],
            installed_packs: &[],
            offline: true,
            stage: ErrorStage::Parse,
        };

        let diag = Diagnostic::from_runvil_error(&error, &ctx);
        assert_eq!(diag.exit_code(), EXIT_USAGE_OR_CHECK);
        assert_eq!(diag.code(), "prompt.missing_include");
        assert_eq!(diag.message(), "included prompt \"worker.md\" not found");
        assert_eq!(
            diag.notes(),
            &[(String::from("searched"), String::from("prompts, ./shared"))]
        );
    }

    #[test]
    fn requirements_unmet_lists_installed_packs_in_text_and_json() {
        let error = Error::new(
            ErrorCode::RequirementsUnmet,
            "the environment cannot satisfy this prompt:\n- nash is unavailable: kirill/nash is not installed",
            "Missing pack.",
        );
        let prompt_paths = BTreeMap::new();
        let installed = vec![String::from("runvil/bash"), String::from("runvil/std")];
        let plugin_dirs = vec![
            PathBuf::from("prompts"),
            PathBuf::from("/home/u/.runvil/plugins"),
        ];
        let ctx = ErrorContext {
            prompt_display: String::from("nash.md"),
            prompt_paths: &prompt_paths,
            searched_dirs: &[],
            searched_plugin_dirs: &plugin_dirs,
            installed_packs: &installed,
            offline: false,
            stage: ErrorStage::Parse,
        };

        let diag = Diagnostic::from_runvil_error(&error, &ctx);
        let redactor = Redactor::default();
        assert_eq!(
            diag.notes(),
            &[
                (
                    String::from("installed_packs"),
                    String::from("runvil/bash, runvil/std"),
                ),
                (
                    String::from("searched_plugin_dirs"),
                    String::from("prompts, /home/u/.runvil/plugins"),
                ),
            ]
        );
        let parsed = serde_json::from_str::<Value>(&diag.render(ErrorFormat::Json, &redactor))
            .expect("valid json");
        assert_eq!(
            parsed["facts"]["installed_packs"],
            json!(["runvil/bash", "runvil/std"])
        );
        assert_eq!(
            parsed["facts"]["searched_plugin_dirs"],
            json!(["prompts", "/home/u/.runvil/plugins"])
        );
    }
}
