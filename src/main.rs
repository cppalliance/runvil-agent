mod args;
mod cli;
mod diagnostics;
mod plugins;
mod prompts;
mod redact;
mod runner;
mod trace;

use std::env;
use std::io::{self, Write};
use std::process::ExitCode;

use crate::cli::{ErrorFormat, ParseOutcome, USAGE};
use crate::diagnostics::{Diagnostic, EXIT_RUNTIME, EXIT_USAGE_OR_CHECK};
use crate::redact::Redactor;
use crate::runner::{RunConfig, RunOutcome};

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let cli_args = match cli::parse(env::args().skip(1)) {
        Ok(ParseOutcome::Help) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Ok(ParseOutcome::Run(parsed)) => parsed,
        Err(error) => {
            let redactor = Redactor::default();
            let diag = Diagnostic::from_cli_error(&error);
            eprintln!("{}", diag.render(error.error_format, &redactor));
            if error.error_format == ErrorFormat::Text {
                eprintln!("\n{USAGE}");
            }
            return ExitCode::from(EXIT_USAGE_OR_CHECK);
        }
    };

    let error_format = cli_args.error_format;
    let config = RunConfig {
        prompt: cli_args.prompt,
        input: cli_args.input,
        output: cli_args.output,
        include_dirs: cli_args.include_dirs,
        plugins: cli_args.plugins,
        no_user_plugins: cli_args.no_user_plugins,
        no_system_plugins: cli_args.no_system_plugins,
        no_default_plugins: cli_args.no_default_plugins,
        check: cli_args.check,
        offline: cli_args.offline,
        trace: cli_args.trace,
        workdir: cli_args.workdir,
        gateway_url: cli_args.gateway_url,
        gateway_key: cli_args.gateway_key,
        model: cli_args.model,
        timeout_secs: cli_args.timeout_secs,
        journal: cli_args.journal,
        stop: cli_args.stop,
        task_id: cli_args.task_id,
        dump_store: cli_args.dump_store,
        replay: None,
    };

    match runner::execute(config).await {
        Ok(RunOutcome::CheckPassed {
            prompt_name,
            included_prompts,
            plugins_loaded,
            warnings,
        }) => {
            for warning in warnings {
                eprintln!("warning: {warning}");
            }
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
            dumped_dir,
            dumped_files,
            warnings,
        }) => {
            for warning in warnings {
                eprintln!("warning: {warning}");
            }
            if let Some(text) = output
                && let Err(error) = write_stdout(&text)
            {
                let diag = Diagnostic::new(
                    EXIT_RUNTIME,
                    "output.stdout_error",
                    format!("failed to write stdout: {error}"),
                    "Check that the downstream consumer of stdout is still open.",
                );
                eprintln!("{}", diag.render(error_format, &Redactor::default()));
                return ExitCode::from(EXIT_RUNTIME);
            }
            if let Some(id) = run_id {
                eprintln!("recorded: run {}", id.get());
            }
            if let Some(dir) = dumped_dir {
                eprintln!("dumped: {dumped_files} files to {}", dir.display());
            }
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
            for warning in warnings {
                eprintln!("warning: {warning}");
            }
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
            if let Some(dir) = dumped_dir {
                eprintln!("dumped: {dumped_files} files to {}", dir.display());
            }
            ExitCode::SUCCESS
        }
        Err(failure) => {
            eprintln!(
                "{}",
                failure.diagnostic.render(error_format, &failure.redactor)
            );
            ExitCode::from(failure.diagnostic.exit_code())
        }
    }
}

fn write_stdout(output: &str) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(output.as_bytes())?;
    if !output.is_empty() && !output.ends_with('\n') {
        stdout.write_all(b"\n")?;
    }
    stdout.flush()
}
