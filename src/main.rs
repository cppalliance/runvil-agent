mod args;
mod cli;
mod diagnostics;
mod inspect;
mod plugins;
mod prompts;
mod redact;
mod runner;
mod trace;

use std::env;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use runvil::harness::RunId;
use runvil_journal::ForkPoint;

use crate::cli::{ErrorFormat, ForkCutoff, ParseOutcome, ReplayArgs, USAGE};
use crate::diagnostics::{Diagnostic, EXIT_RUNTIME, EXIT_USAGE_OR_CHECK};
use crate::redact::Redactor;
use crate::runner::{ReplaySource, RunConfig, RunOutcome};

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let outcome = match cli::parse(env::args().skip(1)) {
        Ok(outcome) => outcome,
        Err(error) => {
            let redactor = runner::env_redactor(None, None);
            let diag = Diagnostic::from_cli_error(&error);
            eprintln!("{}", diag.render(error.error_format, &redactor));
            if error.error_format == ErrorFormat::Text {
                eprintln!("\n{USAGE}");
            }
            return ExitCode::from(EXIT_USAGE_OR_CHECK);
        }
    };

    match outcome {
        ParseOutcome::Help => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        ParseOutcome::Runs(args) => {
            let error_format = args.error_format;
            let redactor = runner::env_redactor(None, None);
            match inspect::run_list(args, &redactor).await {
                Ok(text) => emit_stdout(&text, error_format),
                Err(diag) => {
                    eprintln!("{}", diag.render(error_format, &redactor));
                    ExitCode::from(diag.exit_code())
                }
            }
        }
        ParseOutcome::Inspect(args) => {
            let error_format = args.error_format;
            let redactor = runner::env_redactor(None, None);
            match inspect::run_inspect(args, &redactor).await {
                Ok(text) => emit_stdout(&text, error_format),
                Err(diag) => {
                    eprintln!("{}", diag.render(error_format, &redactor));
                    ExitCode::from(diag.exit_code())
                }
            }
        }
        ParseOutcome::Replay(args) => run_replay(*args).await,
        ParseOutcome::Run(cli_args) => {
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
                brave_key: cli_args.brave_key,
                search_rps: cli_args.search_rps,
                model: cli_args.model,
                timeout_secs: cli_args.timeout_secs,
                journal: cli_args.journal,
                stop: cli_args.stop,
                task_id: cli_args.task_id,
                dump_store: cli_args.dump_store,
                replay: None,
            };
            finish_run(runner::execute(config).await, error_format)
        }
    }
}

async fn run_replay(args: ReplayArgs) -> ExitCode {
    let error_format = args.error_format;
    let redactor = runner::env_redactor(args.gateway_key.as_deref(), args.brave_key.as_deref());
    let journal_path = inspect::resolve_journal_path(args.journal.as_ref());

    let journal = match runvil_journal::Journal::open_existing(&journal_path).await {
        Ok(Some(journal)) => journal,
        Ok(None) => {
            let diag = Diagnostic::new(
                EXIT_USAGE_OR_CHECK,
                "journal.not_found",
                format!("journal file does not exist: {}", journal_path.display()),
                "Run a prompt with `--journal <PATH>` first, or pass `--journal <PATH>` pointing to an existing journal.",
            );
            eprintln!("{}", diag.render(error_format, &redactor));
            return ExitCode::from(diag.exit_code());
        }
        Err(error) => {
            let diag = runner::journal_diagnostic("journal.open_failed", &error);
            eprintln!("{}", diag.render(error_format, &redactor));
            return ExitCode::from(diag.exit_code());
        }
    };

    let parent_id = RunId::from_raw(args.parent_run_id);
    let parent_info = match journal.run_info(parent_id).await {
        Ok(info) => info,
        Err(error) => {
            let diag = runner::journal_diagnostic("journal.read_failed", &error);
            eprintln!("{}", diag.render(error_format, &redactor));
            return ExitCode::from(diag.exit_code());
        }
    };
    drop(journal);

    let prompt = args
        .prompt_override
        .unwrap_or_else(|| PathBuf::from(&parent_info.launch.prompt));
    let model = args.model.or(parent_info.launch.model);
    let fallback_args = args.input.is_none().then_some(parent_info.launch.args);

    let fork_point = match args.cutoff {
        ForkCutoff::PauseOrEnd => ForkPoint::PauseOrEnd,
        ForkCutoff::Record(seq) => ForkPoint::Record(seq),
        ForkCutoff::BeforeSection {
            section,
            task_id,
            occurrence,
        } => ForkPoint::BeforeSection {
            section,
            task_id,
            occurrence,
        },
        ForkCutoff::AfterSection {
            section,
            task_id,
            occurrence,
        } => ForkPoint::AfterSection {
            section,
            task_id,
            occurrence,
        },
    };

    let config = RunConfig {
        prompt,
        input: args.input,
        output: args.output,
        include_dirs: args.include_dirs,
        plugins: args.plugins,
        no_user_plugins: args.no_user_plugins,
        no_system_plugins: args.no_system_plugins,
        no_default_plugins: args.no_default_plugins,
        check: false,
        offline: args.offline,
        trace: args.trace,
        workdir: args.workdir,
        gateway_url: args.gateway_url,
        gateway_key: args.gateway_key,
        brave_key: args.brave_key,
        search_rps: args.search_rps,
        model,
        timeout_secs: args.timeout_secs,
        journal: Some(journal_path),
        stop: args.stop,
        task_id: args.task_id,
        dump_store: args.dump_store,
        replay: Some(ReplaySource {
            parent_run_id: parent_id,
            fork_point,
            fallback_args,
        }),
    };

    finish_run(runner::execute(config).await, error_format)
}

fn finish_run(
    result: Result<RunOutcome, runner::RunFailure>,
    error_format: ErrorFormat,
) -> ExitCode {
    match result {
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
            if let Some(text) = output {
                let code = emit_stdout(&text, error_format);
                if code != ExitCode::SUCCESS {
                    return code;
                }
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

fn emit_stdout(text: &str, error_format: ErrorFormat) -> ExitCode {
    if let Err(error) = write_stdout(text) {
        let diag = Diagnostic::new(
            EXIT_RUNTIME,
            "output.stdout_error",
            format!("failed to write stdout: {error}"),
            "Check that the downstream consumer of stdout is still open.",
        );
        eprintln!("{}", diag.render(error_format, &Redactor::default()));
        return ExitCode::from(EXIT_RUNTIME);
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
