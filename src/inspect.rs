use std::env;
use std::path::PathBuf;

use runvil::harness::{Record, RecordKind, RunId};
use runvil_journal::{
    Journal, MaterializedFiles, RunInfo, SectionSpan, materialize_records, section_timeline,
};
use serde_json::{Map, Value, json};

use crate::cli::{InspectArgs, RunsArgs};
use crate::diagnostics::{Diagnostic, EXIT_RUNTIME, EXIT_USAGE_OR_CHECK};
use crate::redact::Redactor;
use crate::runner::{DEFAULT_JOURNAL_PATH, journal_diagnostic};

pub fn resolve_journal_path(explicit: Option<&PathBuf>) -> PathBuf {
    explicit
        .cloned()
        .or_else(|| {
            env::var("RUNVIL_JOURNAL")
                .ok()
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| PathBuf::from(DEFAULT_JOURNAL_PATH))
}

pub async fn run_list(args: RunsArgs, redactor: &Redactor) -> Result<String, Diagnostic> {
    let path = resolve_journal_path(args.journal.as_ref());
    let Some(journal) = Journal::open_existing(&path)
        .await
        .map_err(|error| journal_diagnostic("journal.open_failed", &error))?
    else {
        if args.json {
            return Ok(String::from("[]"));
        }
        return Ok(format!("no runs recorded in {}", path.display()));
    };

    let runs = journal
        .runs()
        .await
        .map_err(|error| journal_diagnostic("journal.read_failed", &error))?;

    if args.json {
        let items = runs.iter().map(run_info_json).collect::<Vec<_>>();
        let payload = redactor.redact_json(&Value::Array(items));
        return Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| String::from("[]")));
    }

    if runs.is_empty() {
        return Ok(format!("no runs recorded in {}", path.display()));
    }

    let mut lines = Vec::with_capacity(runs.len());
    for run in &runs {
        let mut parts = vec![
            format!("run {}", run.id.get()),
            format!("{:<9}", run.status.as_str()),
            format!("records={}", run.record_count),
        ];
        if let Some(parent) = run.parent_run_id {
            parts.push(format!("parent={}", parent.get()));
            parts.push(format!("replayed={}", run.replayed_records));
        }
        if let Some(paused) = run.paused_at_seq {
            parts.push(format!("paused_at={paused}"));
        }
        parts.push(format!("prompt={}", run.launch.prompt));
        if let Some(model) = &run.launch.model {
            parts.push(format!("model={model}"));
        }
        lines.push(redactor.redact_str(&parts.join("  ")));
    }
    Ok(lines.join("\n"))
}

pub async fn run_inspect(args: InspectArgs, redactor: &Redactor) -> Result<String, Diagnostic> {
    let path = resolve_journal_path(args.journal.as_ref());
    let Some(journal) = Journal::open_existing(&path)
        .await
        .map_err(|error| journal_diagnostic("journal.open_failed", &error))?
    else {
        return Err(Diagnostic::new(
            EXIT_USAGE_OR_CHECK,
            "journal.not_found",
            format!("journal file does not exist: {}", path.display()),
            "Run a prompt with `--journal <PATH>` first, or pass `--journal <PATH>` pointing to an existing journal.",
        ));
    };

    let run_id = RunId::from_raw(args.run_id);
    let info = journal
        .run_info(run_id)
        .await
        .map_err(|error| journal_diagnostic("journal.read_failed", &error))?;
    let all_records = journal
        .records(run_id)
        .await
        .map_err(|error| journal_diagnostic("journal.read_failed", &error))?;

    let limit = args
        .at
        .map_or(all_records.len(), |seq| seq.min(all_records.len()));
    let slice = &all_records[..limit];
    let timeline = section_timeline(slice);
    let files = materialize_records(slice, None);

    let dumped = if let Some(ref dump_dir) = args.dump_store {
        let exported = files
            .export(dump_dir)
            .map_err(|error| journal_diagnostic("journal.export_failed", &error))?;
        Some((dump_dir.clone(), exported))
    } else {
        None
    };

    if args.json {
        return render_inspect_json(
            &args,
            &info,
            slice,
            &timeline,
            &files,
            dumped.as_ref(),
            redactor,
        );
    }

    render_inspect_text(
        &args,
        &info,
        slice,
        &timeline,
        &files,
        dumped.as_ref(),
        redactor,
    )
}

fn run_info_json(info: &RunInfo) -> Value {
    json!({
        "run_id": info.id.get(),
        "status": info.status.as_str(),
        "prompt": info.launch.prompt,
        "args": info.launch.args,
        "model": info.launch.model,
        "started_at_ms": info.started_at.unix_millis(),
        "ended_at_ms": info.ended_at.map(|ts| ts.unix_millis()),
        "parent_run_id": info.parent_run_id.map(RunId::get),
        "replayed_records": info.replayed_records,
        "paused_at_seq": info.paused_at_seq,
        "record_count": info.record_count,
        "result": info.result,
    })
}

fn render_inspect_json(
    args: &InspectArgs,
    info: &RunInfo,
    records: &[Record],
    timeline: &[SectionSpan],
    files: &MaterializedFiles,
    dumped: Option<&(PathBuf, Vec<PathBuf>)>,
    redactor: &Redactor,
) -> Result<String, Diagnostic> {
    let mut root = Map::new();
    root.insert(String::from("run"), run_info_json(info));
    root.insert(
        String::from("timeline"),
        Value::Array(
            timeline
                .iter()
                .filter(|span| task_matches(args.task_id.as_deref(), &span.task_id))
                .map(|span| {
                    json!({
                        "task_id": span.task_id,
                        "section": span.section,
                        "start_seq": span.start_seq,
                        "end_seq": span.end_seq,
                        "model_rounds": span.model_rounds,
                        "tool_calls": span.tool_calls,
                        "store_writes": span.store_writes,
                    })
                })
                .collect(),
        ),
    );

    if args.events {
        let events = records
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                r.kind == RecordKind::Event && task_matches(args.task_id.as_deref(), &r.task_id)
            })
            .map(|(seq, r)| record_json(seq, r))
            .collect();
        root.insert(String::from("events"), Value::Array(events));
    }

    if args.effects {
        let effects = records
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                matches!(r.kind, RecordKind::Effect | RecordKind::Answer)
                    && task_matches(args.task_id.as_deref(), &r.task_id)
            })
            .map(|(seq, r)| record_json(seq, r))
            .collect();
        root.insert(String::from("effects"), Value::Array(effects));
    }

    if args.store {
        let mut stores_map = Map::new();
        for (chain, entries) in &files.stores {
            let mut chain_map = Map::new();
            for (path, bytes) in entries {
                chain_map.insert(path.clone(), file_bytes_json(bytes));
            }
            stores_map.insert(chain.clone(), Value::Object(chain_map));
        }
        root.insert(String::from("stores"), Value::Object(stores_map));
    } else {
        let mut index = Map::new();
        for (chain, entries) in &files.stores {
            let mut chain_map = Map::new();
            for (path, bytes) in entries {
                chain_map.insert(path.clone(), Value::from(bytes.len()));
            }
            index.insert(chain.clone(), Value::Object(chain_map));
        }
        root.insert(String::from("store_index"), Value::Object(index));
    }

    if args.vfs {
        let mut vfs_map = Map::new();
        for (path, bytes) in &files.vfs {
            vfs_map.insert(path.clone(), file_bytes_json(bytes));
        }
        root.insert(String::from("vfs"), Value::Object(vfs_map));
    } else {
        let mut index = Map::new();
        for (path, bytes) in &files.vfs {
            index.insert(path.clone(), Value::from(bytes.len()));
        }
        root.insert(String::from("vfs_index"), Value::Object(index));
    }

    if let Some((dir, exported)) = dumped {
        root.insert(
            String::from("dumped"),
            json!({
                "dir": dir.to_string_lossy().into_owned(),
                "files": exported
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect::<Vec<_>>(),
            }),
        );
    }

    let redacted = redactor.redact_json(&Value::Object(root));
    serde_json::to_string_pretty(&redacted).map_err(|error| {
        Diagnostic::new(
            EXIT_RUNTIME,
            "inspect.json_error",
            format!("failed to serialize inspect output: {error}"),
            "Retry without `--json`.",
        )
    })
}

fn render_inspect_text(
    args: &InspectArgs,
    info: &RunInfo,
    records: &[Record],
    timeline: &[SectionSpan],
    files: &MaterializedFiles,
    dumped: Option<&(PathBuf, Vec<PathBuf>)>,
    redactor: &Redactor,
) -> Result<String, Diagnostic> {
    let mut out = String::new();
    out.push_str(&format!(
        "run {} [{}]\n  prompt: {}\n  records: {}",
        info.id.get(),
        info.status.as_str(),
        info.launch.prompt,
        info.record_count
    ));
    if let Some(model) = &info.launch.model {
        out.push_str(&format!("\n  model: {model}"));
    }
    if let Some(parent) = info.parent_run_id {
        out.push_str(&format!(
            "\n  parent: run {} (replayed {} records)",
            parent.get(),
            info.replayed_records
        ));
    }
    if let Some(paused) = info.paused_at_seq {
        out.push_str(&format!("\n  paused_at: record {paused}"));
    }
    if let Some(result) = &info.result {
        let preview = truncate_preview(result, 240);
        out.push_str(&format!("\n  result: {preview}"));
    }

    let summary_only = !args.events && !args.effects && !args.store && !args.vfs;

    if summary_only {
        out.push_str("\n\nsections:");
        let filtered = timeline
            .iter()
            .filter(|span| task_matches(args.task_id.as_deref(), &span.task_id))
            .collect::<Vec<_>>();
        if filtered.is_empty() {
            out.push_str("\n  (none)");
        } else {
            for span in filtered {
                let end = span
                    .end_seq
                    .map_or_else(|| String::from("..."), |s| s.to_string());
                let name = if span.section.is_empty() {
                    "<preamble>"
                } else {
                    span.section.as_str()
                };
                out.push_str(&format!(
                    "\n  [{}..{}] task={} section={:?} rounds={} tools={} store_writes={}",
                    span.start_seq,
                    end,
                    span.task_id,
                    name,
                    span.model_rounds,
                    span.tool_calls,
                    span.store_writes
                ));
            }
        }

        out.push_str("\n\nfiles:");
        let mut any_file = false;
        for (chain, entries) in &files.stores {
            for (path, bytes) in entries {
                any_file = true;
                out.push_str(&format!("\n  store/{chain}/{path} ({} bytes)", bytes.len()));
            }
        }
        for (path, bytes) in &files.vfs {
            any_file = true;
            out.push_str(&format!("\n  vfs/{path} ({} bytes)", bytes.len()));
        }
        if !any_file {
            out.push_str("\n  (none)");
        }
    }

    if args.events {
        out.push_str("\n\nevents:");
        for (seq, record) in records.iter().enumerate() {
            if record.kind != RecordKind::Event
                || !task_matches(args.task_id.as_deref(), &record.task_id)
            {
                continue;
            }
            let kind = record
                .payload
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("event");
            let section = record
                .payload
                .get("section")
                .and_then(Value::as_str)
                .unwrap_or("");
            out.push_str(&format!(
                "\n  #{seq:<4} task={} {kind} section={section:?} {}",
                record.task_id,
                truncate_preview(&record.payload.to_string(), 240)
            ));
        }
    }

    if args.effects {
        out.push_str("\n\neffects:");
        for (seq, record) in records.iter().enumerate() {
            if !matches!(record.kind, RecordKind::Effect | RecordKind::Answer)
                || !task_matches(args.task_id.as_deref(), &record.task_id)
            {
                continue;
            }
            let label = if record.kind == RecordKind::Effect {
                "EFFECT"
            } else {
                "ANSWER"
            };
            out.push_str(&format!(
                "\n  #{seq:<4} task={} {label} seq={} {}",
                record.task_id,
                record.task_seq,
                truncate_preview(&record.payload.to_string(), 320)
            ));
        }
    }

    if args.store {
        out.push_str("\n\nstore:");
        if files.stores.is_empty() {
            out.push_str("\n  (empty)");
        } else {
            for (chain, entries) in &files.stores {
                for (path, bytes) in entries {
                    out.push_str(&format!(
                        "\n--- store/{chain}/{path} ({} bytes) ---\n",
                        bytes.len()
                    ));
                    match std::str::from_utf8(bytes) {
                        Ok(text) => out.push_str(text),
                        Err(_) => out.push_str(&format!("<binary {} bytes>", bytes.len())),
                    }
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                }
            }
        }
    }

    if args.vfs {
        out.push_str("\n\nvfs:");
        if files.vfs.is_empty() {
            out.push_str("\n  (empty)");
        } else {
            for (path, bytes) in &files.vfs {
                out.push_str(&format!("\n--- vfs/{path} ({} bytes) ---\n", bytes.len()));
                match std::str::from_utf8(bytes) {
                    Ok(text) => out.push_str(text),
                    Err(_) => out.push_str(&format!("<binary {} bytes>", bytes.len())),
                }
                if !out.ends_with('\n') {
                    out.push('\n');
                }
            }
        }
    }

    if let Some((dir, exported)) = dumped {
        out.push_str(&format!(
            "\n\ndumped: {} files to {}",
            exported.len(),
            dir.display()
        ));
    }

    Ok(redactor.redact_str(&out))
}

fn record_json(seq: usize, record: &Record) -> Value {
    json!({
        "seq": seq,
        "task_id": record.task_id,
        "task_seq": record.task_seq,
        "kind": record.kind.as_str(),
        "effect_id": record.effect_id,
        "payload": record.payload,
    })
}

fn file_bytes_json(bytes: &[u8]) -> Value {
    match std::str::from_utf8(bytes) {
        Ok(text) => json!({ "bytes": bytes.len(), "text": text }),
        Err(_) => json!({ "bytes": bytes.len(), "binary": true }),
    }
}

fn task_matches(filter: Option<&str>, actual: &str) -> bool {
    filter.is_none_or(|expected| expected == actual)
}

fn truncate_preview(text: &str, max_chars: usize) -> String {
    let single = text.replace('\n', "\\n");
    match single.char_indices().nth(max_chars) {
        Some((end, _)) => format!("{}...", &single[..end]),
        None => single,
    }
}
