//! Standalone CLI entry point for `runvil`.
//!
//! ## Invariants
//!
//! - Binary-only leaf crate with zero `src/lib.rs` surface; execution logic
//!   lives in `agent-host`, credentials in `agent-auth`, daemon lifecycle in
//!   `agent-service`, and MCP transport/protocol in `agent-mcp`.
//! - Final prompt text or JSON-RPC frames go to `stdout`; diagnostics,
//!   warnings, and run summaries go to `stderr` after secret redaction.

mod auth_cmd;
mod cli;
mod diagnostics;
mod inspect;
mod mcp_cmd;

use std::env;
use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;

use agent_host::{HostFailure, PluginOptions, Redactor, RunOutcome, RunRequest};
use runvil::ErrorCode;

use crate::cli::ParseOutcome;
use crate::diagnostics::{Diagnostic, ErrorFormat, ExitKind};

const MODEL_WORKFLOW_CARD: &str = include_str!("../../../docs/model-card.md");

fn main() -> ExitCode {
    let outcome = match cli::parse(env::args().skip(1)) {
        Ok(outcome) => outcome,
        Err(error) => {
            let error_format = error.error_format;
            let redactor = Redactor::from_env(None, None);
            let diag = diagnostics::from_cli_error(error);
            eprintln!("{}", diagnostics::render(&diag, error_format, &redactor));
            if error_format == ErrorFormat::Text {
                eprintln!("\n{}", cli::usage());
            }
            return diagnostics::exit_code(ExitKind::UsageOrCheck);
        }
    };

    if let ParseOutcome::Help(text) = outcome {
        print!("{text}");
        return ExitCode::SUCCESS;
    }

    // `runvil serve` uses a multi-thread Tokio runtime so concurrent multi-hour
    // prompt jobs never block control-plane HTTP RPCs; `runvil mcp` and CLI
    // commands stay lean on a single-thread runtime.
    let runtime = if matches!(outcome, ParseOutcome::Serve(_)) {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
    } else {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
    };

    let Ok(rt) = runtime else {
        eprintln!("error[runtime.init]: failed to initialize Tokio runtime");
        return diagnostics::exit_code(ExitKind::Runtime);
    };
    rt.block_on(dispatch(outcome))
}

async fn dispatch(outcome: ParseOutcome) -> ExitCode {
    match outcome {
        ParseOutcome::Help(_) => ExitCode::SUCCESS,
        ParseOutcome::Mcp(args) => {
            let redactor = Redactor::from_env(None, None);
            match mcp_cmd::execute_mcp(*args).await {
                Ok(Some(text)) => emit_stdout(&text, ErrorFormat::Text),
                Ok(None) => ExitCode::SUCCESS,
                Err((diag, fmt)) => render_error(&diag, fmt, &redactor),
            }
        }
        ParseOutcome::Serve(args) => {
            let redactor = Redactor::from_env(None, None);
            match mcp_cmd::execute_serve(*args).await {
                Ok(Some(text)) => emit_stdout(&text, ErrorFormat::Text),
                Ok(None) => ExitCode::SUCCESS,
                Err((diag, fmt)) => render_error(&diag, fmt, &redactor),
            }
        }
        ParseOutcome::Service(args) => {
            let redactor = Redactor::from_env(None, None);
            match mcp_cmd::execute_service(*args).await {
                Ok(Some(text)) => emit_stdout(&text, ErrorFormat::Text),
                Ok(None) => ExitCode::SUCCESS,
                Err((diag, fmt)) => render_error(&diag, fmt, &redactor),
            }
        }
        ParseOutcome::HelpModel => {
            let Ok(res) = tokio::task::spawn_blocking(|| {
                agent_host::render_help(&PluginOptions::default(), &[])
            })
            .await
            else {
                return diagnostics::exit_code(ExitKind::Runtime);
            };
            match res {
                Ok(index) => {
                    emit_stdout(&format!("{MODEL_WORKFLOW_CARD}{index}"), ErrorFormat::Text)
                }
                Err(failure) => finish_run(Err(failure), ErrorFormat::Text),
            }
        }
        ParseOutcome::Doc(args) => {
            let plugins = args.plugin_options();
            let topics = args.topics;
            let error_format = args.error_format;
            let Ok(res) =
                tokio::task::spawn_blocking(move || agent_host::render_help(&plugins, &topics))
                    .await
            else {
                return diagnostics::exit_code(ExitKind::Runtime);
            };
            match res {
                Ok(markdown) => emit_stdout(&markdown, error_format),
                Err(failure) => finish_run(Err(failure), error_format),
            }
        }
        ParseOutcome::Auth(args) => {
            let redactor = Redactor::from_env(None, None);
            match auth_cmd::execute_auth(*args).await {
                Ok(Some(text)) => emit_stdout(&text, ErrorFormat::Text),
                Ok(None) => ExitCode::SUCCESS,
                Err((diag, fmt)) => auth_cmd::render_auth_failure(&diag, fmt, &redactor),
            }
        }
        ParseOutcome::Models(args) => {
            let redactor = Redactor::from_env(None, None);
            match auth_cmd::execute_models(*args).await {
                Ok(Some(text)) => emit_stdout(&text, ErrorFormat::Text),
                Ok(None) => ExitCode::SUCCESS,
                Err((diag, fmt)) => auth_cmd::render_auth_failure(&diag, fmt, &redactor),
            }
        }
        ParseOutcome::Runs(args) => {
            let redactor = Redactor::from_env(None, None);
            match inspect::run_list(&args, &redactor).await {
                Ok(text) => emit_stdout(&text, args.error_format),
                Err(diag) => render_error(&diag, args.error_format, &redactor),
            }
        }
        ParseOutcome::Inspect(args) => {
            let redactor = Redactor::from_env(None, None);
            match inspect::run_inspect(&args, &redactor).await {
                Ok(text) => emit_stdout(&text, args.error_format),
                Err(diag) => render_error(&diag, args.error_format, &redactor),
            }
        }
        ParseOutcome::Run {
            request,
            no_keyring,
            error_format,
        } => run_with_credentials(*request, no_keyring, error_format).await,
    }
}

async fn run_with_credentials(
    mut request: RunRequest,
    no_keyring: bool,
    error_format: ErrorFormat,
) -> ExitCode {
    let mut redactor = Redactor::from_env(
        request.model.gateway_key.as_deref(),
        request.model.brave_key.as_deref(),
    );
    if let Err(diag) = auth_cmd::inject_stored_credentials(&mut request, no_keyring, &mut redactor)
    {
        return render_error(&diag, error_format, &redactor);
    }

    let retry_template = (!no_keyring && request.input != Some(agent_host::InputSource::Stdin))
        .then(|| request.clone());

    match agent_host::execute(request).await {
        Ok(outcome) => finish_run(Ok(outcome), error_format),
        Err(failure) => {
            if let Some(mut retry_req) = retry_template
                && auth_cmd::maybe_recover_interactively(&failure, no_keyring, error_format)
                    .await
                    .is_some()
            {
                retry_req.model.provider_keys.clear();
                let mut retry_redactor = Redactor::from_env(
                    retry_req.model.gateway_key.as_deref(),
                    retry_req.model.brave_key.as_deref(),
                );
                if let Err(diag) =
                    auth_cmd::inject_stored_credentials(&mut retry_req, false, &mut retry_redactor)
                {
                    return render_error(&diag, error_format, &retry_redactor);
                }
                return finish_run(agent_host::execute(retry_req).await, error_format);
            }
            finish_run(Err(failure), error_format)
        }
    }
}

fn finish_run(result: Result<RunOutcome, HostFailure>, error_format: ErrorFormat) -> ExitCode {
    match result {
        Ok(RunOutcome::CheckPassed {
            prompt_name,
            included_prompts,
            plugins_loaded,
            warnings,
        }) => {
            emit_warnings(&warnings);
            let prompt_word = if included_prompts == 1 {
                "included prompt"
            } else {
                "included prompts"
            };
            let plugin_word = if plugins_loaded == 1 {
                "plugin"
            } else {
                "plugins"
            };
            eprintln!(
                "ok: {prompt_name} ({included_prompts} {prompt_word}, {plugins_loaded} {plugin_word} loaded)"
            );
            ExitCode::SUCCESS
        }
        Ok(RunOutcome::Completed {
            output,
            run_id,
            usage,
            dumped_dir,
            dumped_files,
            warnings,
        }) => {
            emit_warnings(&warnings);
            if let Some(text) = output {
                let code = emit_stdout(&text, error_format);
                if code != ExitCode::SUCCESS {
                    return code;
                }
            }
            if let Some(id) = run_id {
                eprintln!(
                    "{}",
                    inspect::format_recorded_run_line(id.get(), usage.as_ref())
                );
            }
            emit_dumped(dumped_dir.as_deref(), dumped_files);
            ExitCode::SUCCESS
        }
        Ok(RunOutcome::Paused {
            run_id,
            parent_run_id,
            replayed_records,
            hit,
            dumped_dir,
            dumped_files,
            warnings,
        }) => {
            emit_warnings(&warnings);
            if let Some(parent) = parent_run_id {
                eprintln!(
                    "paused: run {} (parent {}, replayed {replayed_records} records) - {}",
                    run_id.get(),
                    parent.get(),
                    hit.reason
                );
            } else {
                eprintln!("paused: run {} - {}", run_id.get(), hit.reason);
            }
            emit_dumped(dumped_dir.as_deref(), dumped_files);
            ExitCode::SUCCESS
        }
        Err(failure) => {
            let diag = Diagnostic::from_host_failure(&failure);
            render_error(&diag, error_format, failure.redactor())
        }
    }
}

fn emit_warnings(warnings: &[String]) {
    for warning in warnings {
        eprintln!("warning: {warning}");
    }
}

fn emit_dumped(dumped_dir: Option<&Path>, dumped_files: usize) {
    if let Some(dir) = dumped_dir {
        eprintln!("dumped: {dumped_files} files to {}", dir.display());
    }
}

fn render_error(diag: &Diagnostic, error_format: ErrorFormat, redactor: &Redactor) -> ExitCode {
    eprintln!("{}", diagnostics::render(diag, error_format, redactor));
    diagnostics::exit_code(diag.exit_kind())
}

fn emit_stdout(text: &str, error_format: ErrorFormat) -> ExitCode {
    if let Err(error) = write_stdout(text) {
        let diag = Diagnostic::new(
            ExitKind::Runtime,
            "output.stdout_error",
            format!("cannot write stdout: {error}"),
            ErrorCode::Io.prose(),
            "Check that the downstream consumer of stdout is still open.",
        );
        return render_error(&diag, error_format, &Redactor::default());
    }
    ExitCode::SUCCESS
}

fn write_stdout(output: &str) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(output.as_bytes())?;
    if !output.is_empty() && !output.ends_with('\n') {
        stdout.write_all(b"\n")?;
    }
    stdout.flush()
}
