//! Structured CLI diagnostic formatting (text and JSON) with `Error::prose`
//! preservation and POSIX exit-code mapping.

mod hints;

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::fs;
use std::path::Path;
use std::process::ExitCode;

use agent_host::{HostError, HostFailure, Redactor};
use clap::ValueEnum;
use runvil::{Error, ErrorCode, ErrorFact, SourceLoc};
use runvil_journal::JournalError;
use serde_json::{Map, Value, json};

use self::hints::Stage;
use crate::cli::CliError;

/// Diagnostic serialization format on `stderr`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub(crate) enum ErrorFormat {
    /// Human-readable rustc-style diagnostic text.
    #[default]
    Text,
    /// Single-line redacted JSON object.
    Json,
}

/// Closed set of process exit codes documented in `docs/cli.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum ExitKind {
    /// Runtime, Lua, tool, unmet runtime requirement, or journal I/O error (`1`).
    Runtime = 1,
    /// Usage, parse, schema, or `--check` failure (`2`).
    UsageOrCheck = 2,
    /// Gateway or direct-provider configuration, auth, or transport failure (`3`).
    Gateway = 3,
    /// Canceled by `--timeout`, `SIGINT`, or `SIGTERM` (`4`).
    Canceled = 4,
    /// Plugin discovery or C-ABI load failure (`5`).
    Plugin = 5,
}

impl ExitKind {
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn code(self) -> u8 {
        self as u8
    }
}

impl From<ExitKind> for ExitCode {
    fn from(kind: ExitKind) -> Self {
        ExitCode::from(kind as u8)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourceSpan {
    pub(crate) file: String,
    pub(crate) line: u32,
    pub(crate) column: u32,
    pub(crate) end_line: Option<u32>,
    pub(crate) end_column: Option<u32>,
    pub(crate) source_line: Option<String>,
    pub(crate) label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Diagnostic {
    inner: Box<DiagnosticInner>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DiagnosticInner {
    exit: ExitKind,
    code: String,
    message: String,
    prose: String,
    span: Option<SourceSpan>,
    notes: Vec<(String, String)>,
    facts: BTreeMap<String, Value>,
    fix: String,
}

impl Diagnostic {
    #[must_use]
    pub(crate) fn new(
        exit: ExitKind,
        code: impl Into<String>,
        message: impl Into<String>,
        prose: impl Into<String>,
        fix: impl Into<String>,
    ) -> Self {
        Self {
            inner: Box::new(DiagnosticInner {
                exit,
                code: code.into(),
                message: message.into(),
                prose: prose.into(),
                span: None,
                notes: Vec::new(),
                facts: BTreeMap::new(),
                fix: fix.into(),
            }),
        }
    }

    #[must_use]
    pub(crate) fn exit_kind(&self) -> ExitKind {
        self.inner.exit
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn code(&self) -> &str {
        &self.inner.code
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn message(&self) -> &str {
        &self.inner.message
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn prose(&self) -> &str {
        &self.inner.prose
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn notes(&self) -> &[(String, String)] {
        &self.inner.notes
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn with_span(mut self, span: SourceSpan) -> Self {
        self.inner.span = Some(span);
        self
    }

    #[must_use]
    pub(crate) fn with_fact(mut self, key: impl Into<String>, value: Value) -> Self {
        self.inner.facts.insert(key.into(), value);
        self
    }

    #[must_use]
    pub(crate) fn journal_not_found(path: &Path) -> Self {
        Self::new(
            ExitKind::UsageOrCheck,
            "journal.not_found",
            format!("journal file does not exist: {}", path.display()),
            "The requested run journal file does not exist.",
            "Run a prompt with `--journal <PATH>` first, or pass `--journal <PATH>` pointing to an existing journal.",
        )
    }

    #[must_use]
    pub(crate) fn from_journal_error(code: &'static str, error: &JournalError) -> Self {
        if matches!(error, JournalError::InUse) {
            return Self::new(
                ExitKind::Runtime,
                "journal.in_use",
                error.to_string(),
                "Another session is currently writing to this run journal.",
                "Wait for the active `runvil` session using this journal to finish, or pass a separate `--journal <PATH>`.",
            );
        }
        Self::new(
            ExitKind::Runtime,
            code,
            error.to_string(),
            "The run journal operation failed.",
            "Verify the `--journal` file path, run id, and cutoff point (`runvil runs` lists available runs).",
        )
    }

    #[must_use]
    pub(crate) fn from_host_failure(failure: &HostFailure) -> Self {
        let offline = failure.offline();
        let prompt_display = failure.prompt_display();
        match failure.kind() {
            HostError::Parse {
                error,
                notes,
                extra_facts,
            } => from_runvil_error(
                error,
                Stage::Parse,
                offline,
                prompt_display,
                notes,
                extra_facts,
            ),
            HostError::Plugin {
                error,
                notes,
                extra_facts,
            } => from_runvil_error(
                error,
                Stage::Plugin,
                offline,
                prompt_display,
                notes,
                extra_facts,
            ),
            HostError::Runtime { error, notes } => {
                from_runvil_error(error, Stage::Runtime, offline, prompt_display, notes, &[])
            }
            HostError::Journal { code, source } => Self::from_journal_error(code, source),
            HostError::JournalNotFound(path) => Self::journal_not_found(path),
            HostError::TimedOut { seconds } => Self::new(
                ExitKind::Canceled,
                "run.timeout",
                format!("run exceeded wall-clock timeout of {seconds}s and was canceled"),
                ErrorCode::Canceled.prose(),
                "Increase `--timeout <SECONDS>`, simplify the prompt workflow, or inspect `--trace` to find the slow step.",
            )
            .with_fact("timeout_seconds", Value::from(*seconds)),
            HostError::Interrupted { signal } => Self::new(
                ExitKind::Canceled,
                "run.canceled",
                format!("run canceled by {signal}"),
                ErrorCode::Canceled.prose(),
                "Inspect `--trace` for partial progress up to cancellation.",
            )
            .with_fact("signal", Value::from(*signal)),
        }
    }

    #[must_use]
    pub(crate) fn render(&self, format: ErrorFormat, redactor: &Redactor) -> String {
        match format {
            ErrorFormat::Text => self.render_text(redactor),
            ErrorFormat::Json => self.render_json(redactor),
        }
    }

    fn render_text(&self, redactor: &Redactor) -> String {
        let code = redactor.redact_str(&self.inner.code);
        let message = redactor.redact_str(&self.inner.message);
        let prose = redactor.redact_str(&self.inner.prose);
        let fix = redactor.redact_str(&self.inner.fix);

        let mut out = format!("error[{code}]: {message}");
        if let Some(span) = &self.inner.span {
            render_span(&mut out, span, redactor);
        }
        for (key, value) in &self.inner.notes {
            let clean_value = redactor.redact_str(value);
            let _ = write!(out, "\n   = {key}: {clean_value}");
        }
        if !prose.is_empty() {
            let _ = write!(out, "\n   = prose: {prose}");
        }
        if !fix.is_empty() {
            let _ = write!(out, "\n   = fix: {fix}");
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
            "prose": self.inner.prose,
            "facts": Value::Object(facts_map),
            "fix": self.inner.fix,
        });

        let redacted = redactor.redact_json(&payload);
        serde_json::to_string(&redacted).unwrap_or_else(|_| String::from("{}"))
    }
}

impl From<CliError> for Diagnostic {
    fn from(error: CliError) -> Self {
        Self::new(
            ExitKind::UsageOrCheck,
            "cli.usage",
            error.message,
            ErrorCode::InvalidValue.prose(),
            error.fix,
        )
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.inner.message)
    }
}

impl std::error::Error for Diagnostic {}

fn from_runvil_error(
    error: &Error,
    stage: Stage,
    offline: bool,
    prompt_display: &str,
    extra_notes: &[(&'static str, String)],
    extra_facts: &[(&'static str, Value)],
) -> Diagnostic {
    let missing_include = hints::is_missing_include(error, stage);
    let (exit, code, fix) = hints::classify_runvil(error, stage, offline, prompt_display);
    let message = if missing_include {
        let missing = error
            .facts
            .get(&ErrorFact::Name)
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        format!("included prompt {missing:?} not found")
    } else {
        error.message.clone()
    };

    let reason = error.facts.get(&ErrorFact::Reason).and_then(Value::as_str);
    let is_json_syntax = reason == Some("invalid_json");

    let mut facts = BTreeMap::new();
    for (key, value) in &error.facts {
        if is_json_syntax && *key == ErrorFact::Anchor {
            continue;
        }
        facts.insert(String::from(fact_name(*key)), value.clone());
    }
    for (key, value) in extra_facts {
        facts.insert((*key).to_owned(), value.clone());
    }

    let notes = extra_notes
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect();
    let inline_snippet = is_json_syntax
        .then(|| error.facts.get(&ErrorFact::Anchor).and_then(Value::as_str))
        .flatten()
        .map(str::to_owned);
    let label = span_label(error, missing_include, is_json_syntax);
    let span = error
        .at
        .as_ref()
        .map(|at| build_source_span(at, inline_snippet, label));

    Diagnostic {
        inner: Box::new(DiagnosticInner {
            exit,
            code,
            message,
            prose: error.prose.clone(),
            span,
            notes,
            facts,
            fix,
        }),
    }
}

fn render_span(out: &mut String, span: &SourceSpan, redactor: &Redactor) {
    let file = redactor.redact_str(&span.file);
    let line_num = span.line;
    let col_num = span.column.max(1);
    let _ = write!(out, "\n  --> {file}:{line_num}:{col_num}");

    if let Some(raw_line) = &span.source_line {
        let source_line = redactor.redact_str(raw_line);
        let line_label = line_num.to_string();
        let gutter = " ".repeat(line_label.len());
        let (caret_offset, caret_len) = caret_range(&source_line, span);
        let padding = " ".repeat(caret_offset);
        let carets = "^".repeat(caret_len.max(1));

        let _ = write!(out, "\n{gutter} |");
        let _ = write!(out, "\n{line_label} | {source_line}");
        let _ = write!(out, "\n{gutter} | {padding}{carets}");
        if let Some(label) = &span.label {
            let clean_label = redactor.redact_str(label);
            let _ = write!(out, " {clean_label}");
        }
        let _ = write!(out, "\n{gutter} |");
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

fn span_label(error: &Error, missing_include: bool, is_json_syntax: bool) -> Option<String> {
    if is_json_syntax {
        return Some(String::from("JSON syntax error"));
    }
    if missing_include {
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
    inline_snippet: Option<String>,
    label: Option<String>,
) -> SourceSpan {
    let source_line =
        inline_snippet.or_else(|| read_line_from_file(Path::new(&at.file), at.start_line.get()));
    SourceSpan {
        file: at.file.clone(),
        line: at.start_line.get(),
        column: at.start_column.get(),
        end_line: Some(at.end_line.get()),
        end_column: Some(at.end_column.get()),
        source_line,
        label,
    }
}

fn read_line_from_file(path: &Path, line_number: u32) -> Option<String> {
    let contents = fs::read_to_string(path).ok()?;
    let index = usize::try_from(line_number.checked_sub(1)?).ok()?;
    contents
        .lines()
        .nth(index)
        .map(|line| line.trim_end_matches('\r').to_owned())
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
    let token_len = source_line
        .chars()
        .skip(offset)
        .take_while(|ch| !ch.is_whitespace())
        .count()
        .max(1);
    (offset, token_len)
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use super::*;

    #[test]
    fn renders_text_diagnostic_with_source_snippet_prose_and_redaction() {
        let diag = Diagnostic::new(
            ExitKind::UsageOrCheck,
            "lua.compile",
            "unexpected symbol near 'then' with secret-token-123",
            "The Lua code does not compile. Fix the syntax at this location.",
            "Check line 42 and re-run `runvil prompts/diligence.md --check`.",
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
                "   = prose: The Lua code does not compile. Fix the syntax at this location.\n",
                "   = fix: Check line 42 and re-run `runvil prompts/diligence.md --check`.",
            )
        );
    }

    #[test]
    fn renders_json_diagnostic_with_prose_and_required_fields() {
        let diag = Diagnostic::new(
            ExitKind::UsageOrCheck,
            "cli.invalid_json",
            "invalid JSON input",
            "A value was missing or not valid.",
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
                "prose": "A value was missing or not valid.",
                "facts": { "reason": "parse_error" },
                "fix": "Fix the JSON syntax.",
            })
        );
    }

    #[test]
    fn classifies_missing_include_and_preserves_model_prose() {
        let mut error = Error::new(
            ErrorCode::NotFound,
            "no prompt named worker.md",
            "No prompt has that name.",
        );
        error
            .facts
            .insert(ErrorFact::Name, Value::from("worker.md"));
        error.at = Some(SourceLoc::line("main.md", NonZeroU32::new(7).unwrap()));

        let failure = HostFailure::new(
            HostError::Parse {
                error: Box::new(error),
                notes: vec![("searched", String::from("prompts, ./shared"))],
                extra_facts: Vec::new(),
            },
            Redactor::default(),
            String::from("prompts/main.md"),
            true,
        );

        let diag = Diagnostic::from_host_failure(&failure);
        assert_eq!(diag.exit_kind().code(), 2);
        assert_eq!(diag.code(), "prompt.missing_include");
        assert_eq!(diag.message(), "included prompt \"worker.md\" not found");
        assert_eq!(diag.prose(), "No prompt has that name.");
        assert_eq!(
            diag.notes(),
            &[(String::from("searched"), String::from("prompts, ./shared"))]
        );
    }

    #[test]
    fn requirements_unmet_lists_installed_packs_in_text_and_json() {
        let error = Error::new(
            ErrorCode::RequirementsUnmet,
            "the environment cannot satisfy this prompt",
            ErrorCode::RequirementsUnmet.prose(),
        );
        let failure = HostFailure::new(
            HostError::Parse {
                error: Box::new(error),
                notes: vec![
                    ("installed_packs", String::from("runvil/bash, runvil/std")),
                    (
                        "searched_plugin_dirs",
                        String::from("prompts, /home/u/.runvil/plugins"),
                    ),
                ],
                extra_facts: vec![
                    ("installed_packs", json!(["runvil/bash", "runvil/std"])),
                    (
                        "searched_plugin_dirs",
                        json!(["prompts", "/home/u/.runvil/plugins"]),
                    ),
                ],
            },
            Redactor::default(),
            String::from("nash.md"),
            false,
        );

        let diag = Diagnostic::from_host_failure(&failure);
        let parsed =
            serde_json::from_str::<Value>(&diag.render(ErrorFormat::Json, &Redactor::default()))
                .expect("valid json");
        assert_eq!(diag.prose(), ErrorCode::RequirementsUnmet.prose());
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
