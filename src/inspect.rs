use std::collections::HashSet;
use std::path::PathBuf;

use runvil::harness::{Record, RecordKind, RunId};
use runvil_journal::{
    CallUsage, Journal, MaterializedFiles, RunInfo, RunUsageReport, SectionSpan, SectionUsage,
    StoredRecord, TokenTotals, materialize_records, section_timeline, summarize_usage,
};
use serde_json::{Map, Value, json};

use crate::cli::{InspectArgs, RunsArgs};
use crate::diagnostics::{Diagnostic, EXIT_RUNTIME, EXIT_USAGE_OR_CHECK};
use crate::redact::Redactor;
use crate::runner::{journal_diagnostic, resolve_journal_path};

pub fn format_recorded_run_line(run_id: i64, usage: Option<&TokenTotals>) -> String {
    let Some(totals) = usage.filter(|u| u.calls > 0) else {
        return format!("recorded: run {run_id}");
    };
    let call_word = if totals.calls == 1 { "call" } else { "calls" };
    let calls_part = format!("{} {call_word}", fmt_u64(totals.calls));
    let in_part = if totals.cached_tokens > 0 {
        format!(
            "{} uncached + {} cached in [{:.1}%]",
            fmt_u64(totals.uncached_prompt_tokens),
            fmt_u64(totals.cached_tokens),
            totals.cache_hit_pct()
        )
    } else {
        format!("{} uncached in", fmt_u64(totals.uncached_prompt_tokens))
    };
    let out_part = if totals.reasoning_tokens > 0 {
        format!(
            "{} out [{} reasoning]",
            fmt_u64(totals.completion_tokens),
            fmt_u64(totals.reasoning_tokens)
        )
    } else {
        format!("{} out", fmt_u64(totals.completion_tokens))
    };
    let time_part = format!("{:.1}s", totals.model_ms / 1000.0);
    format!("recorded: run {run_id} ({calls_part}, {in_part}, {out_part}, {time_part})")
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
    let all_stored = journal
        .stored_records(run_id)
        .await
        .map_err(|error| journal_diagnostic("journal.read_failed", &error))?;

    let limit = args
        .at
        .map_or(all_stored.len(), |seq| seq.min(all_stored.len()));
    let stored_slice = &all_stored[..limit];
    let plain_slice = stored_slice
        .iter()
        .map(|stored| stored.record.clone())
        .collect::<Vec<_>>();
    let timeline = section_timeline(&plain_slice);
    let files = materialize_records(&plain_slice, None);
    let usage = summarize_usage(&all_stored, Some(limit), args.task_id.as_deref())
        .with_replayed_records(info.replayed_records);

    let diff_base = if let Some(base_raw_id) = args.diff {
        let base_id = RunId::from_raw(base_raw_id);
        let base_info = journal
            .run_info(base_id)
            .await
            .map_err(|error| journal_diagnostic("journal.read_failed", &error))?;
        let base_stored = journal
            .stored_records(base_id)
            .await
            .map_err(|error| journal_diagnostic("journal.read_failed", &error))?;
        let base_usage = summarize_usage(&base_stored, None, args.task_id.as_deref())
            .with_replayed_records(base_info.replayed_records);
        Some((base_info, base_usage))
    } else {
        None
    };

    let dumped = if let Some(ref dump_dir) = args.dump_store {
        let exported = files
            .export(dump_dir)
            .map_err(|error| journal_diagnostic("journal.export_failed", &error))?;
        Some((dump_dir.clone(), exported))
    } else {
        None
    };

    let view = InspectView {
        info: &info,
        stored_records: stored_slice,
        timeline: &timeline,
        usage: &usage,
        diff_base: diff_base.as_ref(),
        files: &files,
        dumped: dumped.as_ref(),
    };

    if args.json {
        return render_inspect_json(&args, &view, redactor);
    }

    render_inspect_text(&args, &view, redactor)
}

struct InspectView<'a> {
    info: &'a RunInfo,
    stored_records: &'a [StoredRecord],
    timeline: &'a [SectionSpan],
    usage: &'a RunUsageReport,
    diff_base: Option<&'a (RunInfo, RunUsageReport)>,
    files: &'a MaterializedFiles,
    dumped: Option<&'a (PathBuf, Vec<PathBuf>)>,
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
    view: &InspectView<'_>,
    redactor: &Redactor,
) -> Result<String, Diagnostic> {
    let InspectView {
        info,
        stored_records,
        timeline,
        usage,
        diff_base,
        files,
        dumped,
    } = *view;
    let mut root = Map::new();
    root.insert(String::from("run"), run_info_json(info));
    root.insert(
        String::from("usage"),
        usage_report_json(usage, args.usage, args.top),
    );
    if let Some((base_info, base_usage)) = diff_base {
        root.insert(
            String::from("diff"),
            usage_diff_json(base_info.id.get(), usage, base_usage),
        );
    }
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
        let events = stored_records
            .iter()
            .enumerate()
            .filter(|(_, sr)| {
                sr.record.kind == RecordKind::Event
                    && task_matches(args.task_id.as_deref(), &sr.record.task_id)
            })
            .map(|(seq, sr)| record_json(seq, &sr.record))
            .collect();
        root.insert(String::from("events"), Value::Array(events));
    }

    if args.effects {
        let effects = stored_records
            .iter()
            .enumerate()
            .filter(|(_, sr)| {
                matches!(sr.record.kind, RecordKind::Effect | RecordKind::Answer)
                    && task_matches(args.task_id.as_deref(), &sr.record.task_id)
            })
            .map(|(seq, sr)| effect_record_json(seq, sr))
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
    view: &InspectView<'_>,
    redactor: &Redactor,
) -> Result<String, Diagnostic> {
    let InspectView {
        info,
        stored_records,
        timeline,
        usage,
        diff_base,
        files,
        dumped,
    } = *view;
    let mut out = String::new();
    out.push_str(&format!(
        "run {} [{}]\n  prompt: {}\n  records: {}",
        info.id.get(),
        info.status.as_str(),
        info.launch.prompt,
        info.record_count
    ));
    if args.at.is_some() {
        out.push_str(&format!("\n  at: record {}", stored_records.len()));
    }
    if let Some(ref task) = args.task_id {
        out.push_str(&format!("\n  task: {task}"));
    }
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
    if usage.totals.calls > 0 || usage.totals.failed_calls > 0 || usage.tool_calls > 0 {
        out.push_str(&format!("\n  usage: {}", format_header_usage(usage)));
    }
    if let Some(result) = &info.result {
        let preview = truncate_preview(result, 240);
        out.push_str(&format!("\n  result: {preview}"));
    }

    let summary_only = !args.usage
        && args.top.is_none()
        && args.diff.is_none()
        && !args.events
        && !args.effects
        && !args.store
        && !args.vfs;

    let show_usage_table = args.usage
        || args.diff.is_some()
        || (summary_only && (usage.totals.calls > 0 || usage.totals.failed_calls > 0));
    if show_usage_table {
        out.push_str("\n\nusage:");
        if usage.sections.is_empty()
            || (usage.totals.calls == 0 && usage.totals.failed_calls == 0 && usage.tool_calls == 0)
        {
            out.push_str("\n  (no model calls)");
        } else {
            out.push('\n');
            out.push_str(&render_usage_table(usage));
        }
    }

    if let Some(top_n) = args.top {
        let ranked = rank_top_calls(&usage.calls, top_n);
        if ranked.is_empty() {
            out.push_str("\n\ntop calls:\n  (no model calls)");
        } else {
            out.push_str(&format!(
                "\n\ntop calls (top {} of {} by uncached_in + out):\n",
                ranked.len(),
                usage.calls.len()
            ));
            out.push_str(&render_top_calls_table(&ranked));
        }
    }

    if let Some((base_info, base_usage)) = diff_base {
        out.push_str(&format!("\n\ndiff vs run {}:\n", base_info.id.get()));
        out.push_str(&render_usage_diff_text(usage, base_usage));
    }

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
        for (seq, sr) in stored_records.iter().enumerate() {
            let record = &sr.record;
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
        for (seq, sr) in stored_records.iter().enumerate() {
            let record = &sr.record;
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
            let metrics_tag = format_effect_metrics_tag(sr);
            out.push_str(&format!(
                "\n  #{seq:<4} task={} {label} seq={}{metrics_tag} {}",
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
                    append_file_dump(&mut out, &format!("store/{chain}"), path, bytes);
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
                append_file_dump(&mut out, "vfs", path, bytes);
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

fn effect_record_json(seq: usize, stored: &StoredRecord) -> Value {
    let record = &stored.record;
    let mut obj = Map::new();
    obj.insert(String::from("seq"), Value::from(seq));
    obj.insert(
        String::from("task_id"),
        Value::String(record.task_id.clone()),
    );
    obj.insert(String::from("task_seq"), Value::from(record.task_seq));
    obj.insert(
        String::from("kind"),
        Value::String(String::from(record.kind.as_str())),
    );
    obj.insert(
        String::from("effect_id"),
        record.effect_id.map_or(Value::Null, Value::from),
    );
    obj.insert(String::from("payload"), record.payload.clone());
    if let Some(metrics) = stored.metrics_json() {
        obj.insert(String::from("metrics"), metrics.clone());
    }
    Value::Object(obj)
}

fn usage_report_json(
    usage: &RunUsageReport,
    include_all_calls: bool,
    top_n: Option<usize>,
) -> Value {
    let mut obj = Map::new();
    obj.insert(String::from("tasks"), Value::from(usage.tasks));
    obj.insert(String::from("tool_calls"), Value::from(usage.tool_calls));
    obj.insert(
        String::from("replayed_calls"),
        Value::from(usage.replayed_calls),
    );
    obj.insert(String::from("live_calls"), Value::from(usage.live_calls));
    obj.insert(String::from("totals"), token_totals_json(&usage.totals));
    obj.insert(
        String::from("sections"),
        Value::Array(usage.sections.iter().map(section_usage_json).collect()),
    );
    if include_all_calls {
        obj.insert(
            String::from("calls"),
            Value::Array(usage.calls.iter().map(call_usage_json).collect()),
        );
    }
    if let Some(n) = top_n {
        let ranked = rank_top_calls(&usage.calls, n);
        obj.insert(
            String::from("top_calls"),
            Value::Array(ranked.into_iter().map(call_usage_json).collect()),
        );
    }
    Value::Object(obj)
}

fn token_totals_json(totals: &TokenTotals) -> Value {
    json!({
        "calls": totals.calls,
        "failed_calls": totals.failed_calls,
        "prompt_tokens": totals.prompt_tokens,
        "cached_tokens": totals.cached_tokens,
        "uncached_prompt_tokens": totals.uncached_prompt_tokens,
        "cache_hit_pct": round_tenths(totals.cache_hit_pct()),
        "completion_tokens": totals.completion_tokens,
        "reasoning_tokens": totals.reasoning_tokens,
        "total_tokens": totals.total_tokens,
        "model_ms": totals.model_ms,
        "max_call_ms": totals.max_call_ms,
    })
}

fn section_usage_json(sec: &SectionUsage) -> Value {
    json!({
        "section": sec.section,
        "tasks": sec.tasks,
        "spans": sec.spans,
        "tool_calls": sec.tool_calls,
        "calls": sec.usage.calls,
        "failed_calls": sec.usage.failed_calls,
        "prompt_tokens": sec.usage.prompt_tokens,
        "cached_tokens": sec.usage.cached_tokens,
        "uncached_prompt_tokens": sec.usage.uncached_prompt_tokens,
        "cache_hit_pct": round_tenths(sec.usage.cache_hit_pct()),
        "completion_tokens": sec.usage.completion_tokens,
        "reasoning_tokens": sec.usage.reasoning_tokens,
        "total_tokens": sec.usage.total_tokens,
        "model_ms": sec.usage.model_ms,
        "max_call_ms": sec.usage.max_call_ms,
    })
}

fn call_usage_json(call: &CallUsage) -> Value {
    json!({
        "seq": call.seq,
        "effect_id": call.effect_id,
        "task_id": call.task_id,
        "section": call.section,
        "model": call.model,
        "prompt_tokens": call.prompt_tokens,
        "cached_tokens": call.cached_tokens,
        "uncached_prompt_tokens": call.uncached_prompt_tokens,
        "completion_tokens": call.completion_tokens,
        "reasoning_tokens": call.reasoning_tokens,
        "total_tokens": call.total_tokens,
        "e2e_ms": call.e2e_ms,
        "ttft_ms": call.ttft_ms,
    })
}

fn usage_diff_json(base_run_id: i64, curr: &RunUsageReport, base: &RunUsageReport) -> Value {
    let pairs = align_section_pairs(&curr.sections, &base.sections);
    let empty = TokenTotals::default();
    let sections = pairs
        .into_iter()
        .map(|(name, curr_sec, base_sec)| {
            let cu = curr_sec.map_or(&empty, |s| &s.usage);
            let bu = base_sec.map_or(&empty, |s| &s.usage);
            let ct = curr_sec.map_or(0, |s| s.tasks);
            let bt = base_sec.map_or(0, |s| s.tasks);
            let ctools = curr_sec.map_or(0, |s| s.tool_calls);
            let btools = base_sec.map_or(0, |s| s.tool_calls);
            json!({
                "section": name,
                "in_current": curr_sec.is_some(),
                "in_base": base_sec.is_some(),
                "tasks_delta": signed_usize_delta(ct, bt),
                "tool_calls_delta": signed_usize_delta(ctools, btools),
                "calls_delta": signed_u64_delta(cu.calls, bu.calls),
                "failed_calls_delta": signed_u64_delta(cu.failed_calls, bu.failed_calls),
                "prompt_tokens_delta": signed_u64_delta(cu.prompt_tokens, bu.prompt_tokens),
                "cached_tokens_delta": signed_u64_delta(cu.cached_tokens, bu.cached_tokens),
                "uncached_prompt_tokens_delta": signed_u64_delta(
                    cu.uncached_prompt_tokens,
                    bu.uncached_prompt_tokens,
                ),
                "cache_hit_pct_delta": round_tenths(cu.cache_hit_pct() - bu.cache_hit_pct()),
                "completion_tokens_delta": signed_u64_delta(
                    cu.completion_tokens,
                    bu.completion_tokens,
                ),
                "reasoning_tokens_delta": signed_u64_delta(
                    cu.reasoning_tokens,
                    bu.reasoning_tokens,
                ),
                "total_tokens_delta": signed_u64_delta(cu.total_tokens, bu.total_tokens),
                "model_ms_delta": cu.model_ms - bu.model_ms,
                "max_call_ms_delta": cu.max_call_ms - bu.max_call_ms,
            })
        })
        .collect::<Vec<_>>();

    json!({
        "base_run_id": base_run_id,
        "tasks_delta": signed_usize_delta(curr.tasks, base.tasks),
        "tool_calls_delta": signed_usize_delta(curr.tool_calls, base.tool_calls),
        "totals": {
            "calls_delta": signed_u64_delta(curr.totals.calls, base.totals.calls),
            "failed_calls_delta": signed_u64_delta(
                curr.totals.failed_calls,
                base.totals.failed_calls,
            ),
            "prompt_tokens_delta": signed_u64_delta(
                curr.totals.prompt_tokens,
                base.totals.prompt_tokens,
            ),
            "cached_tokens_delta": signed_u64_delta(
                curr.totals.cached_tokens,
                base.totals.cached_tokens,
            ),
            "uncached_prompt_tokens_delta": signed_u64_delta(
                curr.totals.uncached_prompt_tokens,
                base.totals.uncached_prompt_tokens,
            ),
            "cache_hit_pct_delta": round_tenths(
                curr.totals.cache_hit_pct() - base.totals.cache_hit_pct(),
            ),
            "completion_tokens_delta": signed_u64_delta(
                curr.totals.completion_tokens,
                base.totals.completion_tokens,
            ),
            "reasoning_tokens_delta": signed_u64_delta(
                curr.totals.reasoning_tokens,
                base.totals.reasoning_tokens,
            ),
            "total_tokens_delta": signed_u64_delta(
                curr.totals.total_tokens,
                base.totals.total_tokens,
            ),
            "model_ms_delta": curr.totals.model_ms - base.totals.model_ms,
            "max_call_ms_delta": curr.totals.max_call_ms - base.totals.max_call_ms,
        },
        "sections": sections,
    })
}

fn format_header_usage(usage: &RunUsageReport) -> String {
    let mut parts = Vec::new();
    let call_word = if usage.totals.calls == 1 {
        "call"
    } else {
        "calls"
    };
    let mut calls_str = format!("{} {call_word}", fmt_u64(usage.totals.calls));
    if usage.replayed_calls > 0 {
        calls_str.push_str(&format!(
            " ({} replayed, {} live)",
            fmt_u64(usage.replayed_calls),
            fmt_u64(usage.live_calls)
        ));
    }
    if usage.totals.failed_calls > 0 {
        calls_str.push_str(&format!(" ({} failed)", fmt_u64(usage.totals.failed_calls)));
    }
    parts.push(calls_str);

    if usage.tool_calls > 0 {
        let tool_word = if usage.tool_calls == 1 {
            "tool"
        } else {
            "tools"
        };
        parts.push(format!("{} {tool_word}", fmt_usize(usage.tool_calls)));
    }

    if usage.totals.calls > 0 {
        let in_part = if usage.totals.cached_tokens > 0 {
            format!(
                "{} uncached + {} cached in [{:.1}%]",
                fmt_u64(usage.totals.uncached_prompt_tokens),
                fmt_u64(usage.totals.cached_tokens),
                usage.totals.cache_hit_pct()
            )
        } else {
            format!(
                "{} uncached in",
                fmt_u64(usage.totals.uncached_prompt_tokens)
            )
        };
        parts.push(in_part);

        let out_part = if usage.totals.reasoning_tokens > 0 {
            format!(
                "{} out [{} reasoning]",
                fmt_u64(usage.totals.completion_tokens),
                fmt_u64(usage.totals.reasoning_tokens)
            )
        } else {
            format!("{} out", fmt_u64(usage.totals.completion_tokens))
        };
        parts.push(out_part);

        parts.push(format!(
            "{:.1}s model (max {:.1}s)",
            usage.totals.model_ms / 1000.0,
            usage.totals.max_call_ms / 1000.0
        ));
    }

    parts.join(", ")
}

fn format_effect_metrics_tag(stored: &StoredRecord) -> String {
    let Some(metrics) = stored.metrics() else {
        return String::new();
    };
    let mut parts = Vec::new();
    if let Some(usage) = metrics.usage {
        let cached = usage.cached_tokens.unwrap_or(0);
        let uncached = usage.prompt_tokens.saturating_sub(cached);
        parts.push(format!("uncached_in={}", fmt_u64(u64::from(uncached))));
        if cached > 0 {
            parts.push(format!("cached_in={}", fmt_u64(u64::from(cached))));
        }
        parts.push(format!(
            "out={}",
            fmt_u64(u64::from(usage.completion_tokens))
        ));
        if let Some(reasoning) = usage.reasoning_tokens.filter(|&r| r > 0) {
            parts.push(format!("reasoning={}", fmt_u64(u64::from(reasoning))));
        }
    }
    if let Some(client) = metrics.client {
        parts.push(format!("e2e={:.2}s", client.e2e_ms / 1000.0));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(" [{}]", parts.join(" "))
    }
}

#[derive(Clone, Copy)]
enum Align {
    Left,
    Right,
}

fn render_usage_table(usage: &RunUsageReport) -> String {
    let show_failed = usage.totals.failed_calls > 0;
    let mut headers = vec![
        ("SECTION", Align::Left),
        ("TASKS", Align::Right),
        ("CALLS", Align::Right),
    ];
    if show_failed {
        headers.push(("FAILED", Align::Right));
    }
    headers.extend([
        ("TOOLS", Align::Right),
        ("UNCACHED_IN", Align::Right),
        ("CACHED_IN", Align::Right),
        ("CACHE%", Align::Right),
        ("OUT", Align::Right),
        ("REASONING", Align::Right),
        ("MODEL_TIME", Align::Right),
        ("MAX_CALL", Align::Right),
    ]);

    let mut rows = Vec::with_capacity(usage.sections.len() + 1);
    for sec in &usage.sections {
        rows.push(usage_row(
            sec.display_name(),
            sec.tasks,
            sec.tool_calls,
            &sec.usage,
            show_failed,
        ));
    }
    rows.push(usage_row(
        "TOTAL",
        usage.tasks,
        usage.tool_calls,
        &usage.totals,
        show_failed,
    ));
    render_table(&headers, &rows)
}

fn usage_row(
    label: &str,
    tasks: usize,
    tool_calls: usize,
    totals: &TokenTotals,
    show_failed: bool,
) -> Vec<String> {
    let cache_cell = if totals.prompt_tokens == 0 {
        String::from("-")
    } else {
        format!("{:.1}%", totals.cache_hit_pct())
    };
    let model_time_cell = if totals.calls == 0 {
        String::from("-")
    } else {
        format!("{:.1}s", totals.model_ms / 1000.0)
    };
    let max_call_cell = if totals.calls == 0 {
        String::from("-")
    } else {
        format!("{:.1}s", totals.max_call_ms / 1000.0)
    };

    let mut row = vec![String::from(label), fmt_usize(tasks), fmt_u64(totals.calls)];
    if show_failed {
        row.push(fmt_u64(totals.failed_calls));
    }
    row.extend([
        fmt_usize(tool_calls),
        fmt_u64(totals.uncached_prompt_tokens),
        fmt_u64(totals.cached_tokens),
        cache_cell,
        fmt_u64(totals.completion_tokens),
        fmt_u64(totals.reasoning_tokens),
        model_time_cell,
        max_call_cell,
    ]);
    row
}

fn rank_top_calls(calls: &[CallUsage], top_n: usize) -> Vec<&CallUsage> {
    let mut refs = calls.iter().collect::<Vec<_>>();
    refs.sort_by(|a, b| {
        let a_billed = u64::from(a.uncached_prompt_tokens) + u64::from(a.completion_tokens);
        let b_billed = u64::from(b.uncached_prompt_tokens) + u64::from(b.completion_tokens);
        b_billed
            .cmp(&a_billed)
            .then_with(|| {
                let a_tot = u64::from(a.prompt_tokens) + u64::from(a.completion_tokens);
                let b_tot = u64::from(b.prompt_tokens) + u64::from(b.completion_tokens);
                b_tot.cmp(&a_tot)
            })
            .then_with(|| b.e2e_ms.unwrap_or(0.0).total_cmp(&a.e2e_ms.unwrap_or(0.0)))
            .then_with(|| a.seq.cmp(&b.seq))
    });
    refs.truncate(top_n);
    refs
}

fn render_top_calls_table(calls: &[&CallUsage]) -> String {
    let headers = [
        ("SEQ", Align::Right),
        ("TASK", Align::Left),
        ("SECTION", Align::Left),
        ("UNCACHED_IN", Align::Right),
        ("CACHED_IN", Align::Right),
        ("OUT", Align::Right),
        ("REASONING", Align::Right),
        ("E2E", Align::Right),
        ("TTFT", Align::Right),
    ];
    let rows = calls
        .iter()
        .map(|call| {
            let sec_name = if call.section.is_empty() {
                "(preamble)"
            } else {
                call.section.as_str()
            };
            vec![
                format!("#{}", call.seq),
                call.task_id.clone(),
                String::from(sec_name),
                fmt_u64(u64::from(call.uncached_prompt_tokens)),
                fmt_u64(u64::from(call.cached_tokens)),
                fmt_u64(u64::from(call.completion_tokens)),
                fmt_u64(u64::from(call.reasoning_tokens)),
                fmt_call_ms(call.e2e_ms),
                fmt_call_ms(call.ttft_ms),
            ]
        })
        .collect::<Vec<_>>();
    render_table(&headers, &rows)
}

fn render_usage_diff_text(curr: &RunUsageReport, base: &RunUsageReport) -> String {
    let mut out = String::new();
    let cache_pp = curr.totals.cache_hit_pct() - base.totals.cache_hit_pct();
    let cache_line = if cache_pp.abs() < 0.05 {
        format!("0.0pp ({:.1}%)", curr.totals.cache_hit_pct())
    } else {
        format!(
            "{cache_pp:+.1}pp ({:.1}% -> {:.1}%)",
            base.totals.cache_hit_pct(),
            curr.totals.cache_hit_pct()
        )
    };
    out.push_str(&format!(
        "  calls:        {}\n  tools:        {}\n  uncached_in:  {}\n  cached_in:    {}\n  cache_hit:    {}\n  out:          {}\n  reasoning:    {}\n  model_time:   {}",
        fmt_count_delta(curr.totals.calls, base.totals.calls),
        fmt_count_delta(
            u64::try_from(curr.tool_calls).unwrap_or(u64::MAX),
            u64::try_from(base.tool_calls).unwrap_or(u64::MAX),
        ),
        fmt_count_delta(
            curr.totals.uncached_prompt_tokens,
            base.totals.uncached_prompt_tokens,
        ),
        fmt_count_delta(curr.totals.cached_tokens, base.totals.cached_tokens),
        cache_line,
        fmt_count_delta(curr.totals.completion_tokens, base.totals.completion_tokens),
        fmt_count_delta(curr.totals.reasoning_tokens, base.totals.reasoning_tokens),
        fmt_ms_delta(curr.totals.model_ms, base.totals.model_ms),
    ));

    let pairs = align_section_pairs(&curr.sections, &base.sections);
    if !pairs.is_empty() {
        let headers = [
            ("SECTION", Align::Left),
            ("CALLS", Align::Right),
            ("TOOLS", Align::Right),
            ("UNCACHED_IN", Align::Right),
            ("CACHED_IN", Align::Right),
            ("OUT", Align::Right),
            ("REASONING", Align::Right),
            ("MODEL_TIME", Align::Right),
        ];
        let empty = TokenTotals::default();
        let mut rows = Vec::with_capacity(pairs.len() + 1);
        for (raw_name, curr_sec, base_sec) in pairs {
            let label = if raw_name.is_empty() {
                String::from("(preamble)")
            } else {
                raw_name
            };
            let cu = curr_sec.map_or(&empty, |s| &s.usage);
            let bu = base_sec.map_or(&empty, |s| &s.usage);
            let ctools = u64::try_from(curr_sec.map_or(0, |s| s.tool_calls)).unwrap_or(u64::MAX);
            let btools = u64::try_from(base_sec.map_or(0, |s| s.tool_calls)).unwrap_or(u64::MAX);
            rows.push(vec![
                label,
                fmt_count_delta(cu.calls, bu.calls),
                fmt_count_delta(ctools, btools),
                fmt_count_delta(cu.uncached_prompt_tokens, bu.uncached_prompt_tokens),
                fmt_count_delta(cu.cached_tokens, bu.cached_tokens),
                fmt_count_delta(cu.completion_tokens, bu.completion_tokens),
                fmt_count_delta(cu.reasoning_tokens, bu.reasoning_tokens),
                fmt_ms_delta(cu.model_ms, bu.model_ms),
            ]);
        }
        rows.push(vec![
            String::from("TOTAL"),
            fmt_count_delta(curr.totals.calls, base.totals.calls),
            fmt_count_delta(
                u64::try_from(curr.tool_calls).unwrap_or(u64::MAX),
                u64::try_from(base.tool_calls).unwrap_or(u64::MAX),
            ),
            fmt_count_delta(
                curr.totals.uncached_prompt_tokens,
                base.totals.uncached_prompt_tokens,
            ),
            fmt_count_delta(curr.totals.cached_tokens, base.totals.cached_tokens),
            fmt_count_delta(curr.totals.completion_tokens, base.totals.completion_tokens),
            fmt_count_delta(curr.totals.reasoning_tokens, base.totals.reasoning_tokens),
            fmt_ms_delta(curr.totals.model_ms, base.totals.model_ms),
        ]);
        out.push_str("\n\n");
        out.push_str(&render_table(&headers, &rows));
    }

    out
}

fn align_section_pairs<'a>(
    curr: &'a [SectionUsage],
    base: &'a [SectionUsage],
) -> Vec<(String, Option<&'a SectionUsage>, Option<&'a SectionUsage>)> {
    let mut seen = HashSet::<&str>::new();
    let mut out = Vec::new();
    for csec in curr {
        seen.insert(csec.section.as_str());
        let bsec = base.iter().find(|b| b.section == csec.section);
        out.push((csec.section.clone(), Some(csec), bsec));
    }
    for bsec in base {
        if !seen.contains(bsec.section.as_str()) {
            out.push((bsec.section.clone(), None, Some(bsec)));
        }
    }
    out
}

fn render_table(headers: &[(&str, Align)], rows: &[Vec<String>]) -> String {
    let cols = headers.len();
    let mut widths = headers
        .iter()
        .map(|(h, _)| h.chars().count())
        .collect::<Vec<_>>();
    for row in rows {
        for (idx, cell) in row.iter().enumerate().take(cols) {
            let w = cell.chars().count();
            if w > widths[idx] {
                widths[idx] = w;
            }
        }
    }

    let mut lines = Vec::with_capacity(rows.len() + 1);
    lines.push(render_row(
        &headers
            .iter()
            .map(|(h, _)| String::from(*h))
            .collect::<Vec<_>>(),
        &widths,
        headers,
    ));
    for row in rows {
        lines.push(render_row(row, &widths, headers));
    }
    lines.join("\n")
}

fn render_row(cells: &[String], widths: &[usize], headers: &[(&str, Align)]) -> String {
    let mut line = String::from("  ");
    for (idx, (cell, (_, align))) in cells.iter().zip(headers.iter()).enumerate() {
        if idx > 0 {
            line.push_str("  ");
        }
        let len = cell.chars().count();
        let pad = widths[idx].saturating_sub(len);
        match align {
            Align::Left => {
                line.push_str(cell);
                if idx + 1 < headers.len() {
                    for _ in 0..pad {
                        line.push(' ');
                    }
                }
            }
            Align::Right => {
                for _ in 0..pad {
                    line.push(' ');
                }
                line.push_str(cell);
            }
        }
    }
    line
}

fn fmt_usize(n: usize) -> String {
    fmt_u128(n as u128)
}

fn fmt_u64(n: u64) -> String {
    fmt_u128(u128::from(n))
}

fn fmt_u128(n: u128) -> String {
    let digits = n.to_string();
    let len = digits.len();
    let mut out = String::with_capacity(len + len / 3);
    for (idx, ch) in digits.chars().enumerate() {
        if idx > 0 && (len - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn fmt_call_ms(ms: Option<f64>) -> String {
    match ms {
        Some(val) if val.is_finite() => format!("{:.2}s", val / 1000.0),
        _ => String::from("-"),
    }
}

fn fmt_count_delta(curr: u64, base: u64) -> String {
    let delta = i128::from(curr) - i128::from(base);
    if delta == 0 {
        return String::from("0");
    }
    let sign = if delta > 0 { "+" } else { "-" };
    let abs_str = fmt_u128(delta.unsigned_abs());
    if base > 0 {
        let pct = (delta as f64 / base as f64) * 100.0;
        format!("{sign}{abs_str} ({pct:+.1}%)")
    } else {
        format!("{sign}{abs_str}")
    }
}

fn fmt_ms_delta(curr_ms: f64, base_ms: f64) -> String {
    let diff_ms = curr_ms - base_ms;
    if diff_ms.abs() < 50.0 {
        return String::from("0.0s");
    }
    if base_ms > 0.0 {
        let pct = (diff_ms / base_ms) * 100.0;
        format!("{:+.1}s ({pct:+.1}%)", diff_ms / 1000.0)
    } else {
        format!("{:+.1}s", diff_ms / 1000.0)
    }
}

fn signed_u64_delta(curr: u64, base: u64) -> i64 {
    let delta = i128::from(curr) - i128::from(base);
    i64::try_from(delta).unwrap_or(if delta > 0 { i64::MAX } else { i64::MIN })
}

fn signed_usize_delta(curr: usize, base: usize) -> i64 {
    let delta = (curr as i128) - (base as i128);
    i64::try_from(delta).unwrap_or(if delta > 0 { i64::MAX } else { i64::MIN })
}

fn round_tenths(val: f64) -> f64 {
    if !val.is_finite() {
        return 0.0;
    }
    (val * 10.0).round() / 10.0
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

fn append_file_dump(out: &mut String, prefix: &str, path: &str, bytes: &[u8]) {
    out.push_str(&format!(
        "\n--- {prefix}/{path} ({} bytes) ---\n",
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

fn truncate_preview(text: &str, max_chars: usize) -> String {
    let single = text.replace('\n', "\\n");
    match single.char_indices().nth(max_chars) {
        Some((end, _)) => format!("{}...", &single[..end]),
        None => single,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_recorded_run_line_with_and_without_usage() {
        assert_eq!(format_recorded_run_line(1, None), "recorded: run 1");
        assert_eq!(
            format_recorded_run_line(2, Some(&TokenTotals::default())),
            "recorded: run 2"
        );

        let cached_and_reasoning = TokenTotals {
            calls: 63,
            failed_calls: 0,
            prompt_tokens: 1_085_369,
            cached_tokens: 784_775,
            uncached_prompt_tokens: 300_594,
            completion_tokens: 149_181,
            reasoning_tokens: 121_400,
            total_tokens: 1_234_550,
            model_ms: 129_900.0,
            max_call_ms: 14_200.0,
        };
        assert_eq!(
            format_recorded_run_line(4, Some(&cached_and_reasoning)),
            "recorded: run 4 (63 calls, 300,594 uncached + 784,775 cached in [72.3%], 149,181 out [121,400 reasoning], 129.9s)"
        );

        let plain = TokenTotals {
            calls: 1,
            failed_calls: 0,
            prompt_tokens: 1_250,
            cached_tokens: 0,
            uncached_prompt_tokens: 1_250,
            completion_tokens: 340,
            reasoning_tokens: 0,
            total_tokens: 1_590,
            model_ms: 1_420.0,
            max_call_ms: 1_420.0,
        };
        assert_eq!(
            format_recorded_run_line(1, Some(&plain)),
            "recorded: run 1 (1 call, 1,250 uncached in, 340 out, 1.4s)"
        );
    }

    #[test]
    fn formats_signed_deltas_cleanly() {
        assert_eq!(fmt_count_delta(230_000, 887_131), "-657,131 (-74.1%)");
        assert_eq!(fmt_count_delta(784_775, 0), "+784,775");
        assert_eq!(fmt_count_delta(50, 50), "0");
        assert_eq!(fmt_ms_delta(88_700.0, 129_900.0), "-41.2s (-31.7%)");
        assert_eq!(fmt_ms_delta(12_000.0, 0.0), "+12.0s");
        assert_eq!(fmt_ms_delta(1_000.0, 1_010.0), "0.0s");
    }
}
