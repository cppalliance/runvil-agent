//! Human-readable text formatters for run listings, inspection views, and run footers.

use std::fmt::Write as _;

use agent_host::Redactor;
use runvil::harness::RecordKind;
use runvil_journal::{
    MaterializedFiles, RunInfo, RunUsageReport, SectionSpan, StoredRecord, TokenTotals,
};
use serde_json::Value;

use super::{InspectView, table};
use crate::cli::InspectArgs;

pub(super) fn format_recorded_run_line(run_id: i64, usage: Option<&TokenTotals>) -> String {
    let Some(totals) = usage.filter(|u| u.calls > 0) else {
        return format!("recorded: run {run_id}");
    };
    let calls_part = format_call_count(totals.calls);
    let (in_part, out_part) = format_token_io(totals);
    let time_part = format!("{:.1}s", totals.model_ms / 1000.0);
    format!("recorded: run {run_id} ({calls_part}, {in_part}, {out_part}, {time_part})")
}

pub(super) fn render_runs_text(runs: &[RunInfo], redactor: &Redactor) -> String {
    let mut out = String::new();
    for (idx, run) in runs.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let _ = write!(
            out,
            "run {}  {:<9}  records={}",
            run.id.get(),
            run.status.as_str(),
            run.record_count
        );
        if let Some(parent) = run.parent_run_id {
            let _ = write!(
                out,
                "  parent={}  replayed={}",
                parent.get(),
                run.replayed_records
            );
        }
        if let Some(paused) = run.paused_at_seq {
            let _ = write!(out, "  paused_at={paused}");
        }
        let _ = write!(out, "  prompt={}", run.launch.prompt);
        if let Some(model) = &run.launch.model {
            let _ = write!(out, "  model={model}");
        }
    }
    redactor.redact_str(&out).into_owned()
}

pub(super) fn render_inspect_text(
    args: &InspectArgs,
    view: &InspectView<'_>,
    redactor: &Redactor,
) -> String {
    let mut out = String::new();
    write_header(&mut out, args, view);

    let summary_only = !args.usage
        && args.top.is_none()
        && args.diff.is_none()
        && !args.events
        && !args.effects
        && !args.store
        && !args.vfs;

    write_usage_sections(&mut out, args, view, summary_only);

    if summary_only {
        write_summary_blocks(&mut out, view.timeline, view.files, args.task_id.as_deref());
    }
    if args.events {
        write_events(&mut out, view.stored_records, args.task_id.as_deref());
    }
    if args.effects {
        write_effects(&mut out, view.stored_records, args.task_id.as_deref());
    }
    write_stores_and_vfs(&mut out, args, view.files);

    if let Some((dir, exported)) = view.dumped {
        let _ = write!(
            out,
            "\n\ndumped: {} files to {}",
            exported.len(),
            dir.display()
        );
    }

    redactor.redact_str(&out).into_owned()
}

fn write_header(out: &mut String, args: &InspectArgs, view: &InspectView<'_>) {
    let info = view.info;
    let usage = view.usage;
    let _ = write!(
        out,
        "run {} [{}]\n  prompt: {}\n  records: {}",
        info.id.get(),
        info.status.as_str(),
        info.launch.prompt,
        info.record_count
    );
    if args.at.is_some() {
        let _ = write!(out, "\n  at: record {}", view.stored_records.len());
    }
    if let Some(ref task) = args.task_id {
        let _ = write!(out, "\n  task: {task}");
    }
    if let Some(model) = &info.launch.model {
        let _ = write!(out, "\n  model: {model}");
    }
    if let Some(parent) = info.parent_run_id {
        let _ = write!(
            out,
            "\n  parent: run {} (replayed {} records)",
            parent.get(),
            info.replayed_records
        );
    }
    if let Some(paused) = info.paused_at_seq {
        let _ = write!(out, "\n  paused_at: record {paused}");
    }
    if usage.totals.calls > 0 || usage.totals.failed_calls > 0 || usage.tool_calls > 0 {
        let _ = write!(out, "\n  usage: {}", format_header_usage(usage));
    }
    if let Some(result) = &info.result {
        let preview = format_preview(result, 240);
        let _ = write!(out, "\n  result: {preview}");
    }
}

fn write_usage_sections(
    out: &mut String,
    args: &InspectArgs,
    view: &InspectView<'_>,
    summary_only: bool,
) {
    let usage = view.usage;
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
            out.push_str(&table::render_usage_table(usage));
        }
    }

    if let Some(top_n) = args.top {
        let ranked = super::rank_top_calls(&usage.calls, top_n.get());
        if ranked.is_empty() {
            out.push_str("\n\ntop calls:\n  (no model calls)");
        } else {
            let _ = write!(
                out,
                "\n\ntop calls (top {} of {} by uncached_in + out):\n",
                ranked.len(),
                usage.calls.len()
            );
            out.push_str(&table::render_top_calls_table(&ranked));
        }
    }

    if let Some((base_id, base_usage)) = view.diff_base {
        let _ = write!(out, "\n\ndiff vs run {}:\n", base_id.get());
        out.push_str(&table::render_usage_diff_text(usage, base_usage));
    }
}

fn write_summary_blocks(
    out: &mut String,
    timeline: &[SectionSpan],
    files: &MaterializedFiles,
    task_filter: Option<&str>,
) {
    out.push_str("\n\nsections:");
    let mut any_span = false;
    for span in timeline {
        if !super::task_matches(task_filter, &span.task_id) {
            continue;
        }
        any_span = true;
        let name = super::section_display_name(&span.section);
        let _ = write!(out, "\n  [{}..", span.start_seq);
        if let Some(end_seq) = span.end_seq {
            let _ = write!(out, "{end_seq}");
        } else {
            out.push_str("...");
        }
        let _ = write!(
            out,
            "] task={} section={name:?} rounds={} tools={} store_writes={}",
            span.task_id, span.model_rounds, span.tool_calls, span.store_writes
        );
    }
    if !any_span {
        out.push_str("\n  (none)");
    }

    out.push_str("\n\nfiles:");
    let mut any_file = false;
    for (chain, entries) in &files.stores {
        for (path, bytes) in entries {
            any_file = true;
            let _ = write!(out, "\n  store/{chain}/{path} ({} bytes)", bytes.len());
        }
    }
    for (path, bytes) in &files.vfs {
        any_file = true;
        let _ = write!(out, "\n  vfs/{path} ({} bytes)", bytes.len());
    }
    if !any_file {
        out.push_str("\n  (none)");
    }
}

fn write_events(out: &mut String, stored_records: &[StoredRecord], task_filter: Option<&str>) {
    out.push_str("\n\nevents:");
    for (seq, sr) in stored_records.iter().enumerate() {
        let record = &sr.record;
        if record.kind != RecordKind::Event || !super::task_matches(task_filter, &record.task_id) {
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
        let preview = format_preview(&record.payload.to_string(), 240);
        let _ = write!(
            out,
            "\n  #{seq:<4} task={} {kind} section={section:?} {preview}",
            record.task_id
        );
    }
}

fn write_effects(out: &mut String, stored_records: &[StoredRecord], task_filter: Option<&str>) {
    out.push_str("\n\neffects:");
    for (seq, sr) in stored_records.iter().enumerate() {
        let record = &sr.record;
        if !matches!(record.kind, RecordKind::Effect | RecordKind::Answer)
            || !super::task_matches(task_filter, &record.task_id)
        {
            continue;
        }
        let label = if record.kind == RecordKind::Effect {
            "EFFECT"
        } else {
            "ANSWER"
        };
        let metrics_tag = format_effect_metrics_tag(sr);
        let preview = format_preview(&record.payload.to_string(), 320);
        let _ = write!(
            out,
            "\n  #{seq:<4} task={} {label} seq={}{metrics_tag} {preview}",
            record.task_id, record.task_seq
        );
    }
}

fn write_stores_and_vfs(out: &mut String, args: &InspectArgs, files: &MaterializedFiles) {
    if args.store {
        out.push_str("\n\nstore:");
        if files.stores.is_empty() {
            out.push_str("\n  (empty)");
        } else {
            for (chain, entries) in &files.stores {
                for (path, bytes) in entries {
                    append_file_dump(out, "store", Some(chain), path, bytes);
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
                append_file_dump(out, "vfs", None, path, bytes);
            }
        }
    }
}

fn format_header_usage(usage: &RunUsageReport) -> String {
    let mut parts = Vec::with_capacity(5);
    let mut calls_str = format_call_count(usage.totals.calls);
    if usage.replayed_calls > 0 {
        let _ = write!(
            calls_str,
            " ({} replayed, {} live)",
            table::fmt_u64(usage.replayed_calls),
            table::fmt_u64(usage.live_calls)
        );
    }
    if usage.totals.failed_calls > 0 {
        let _ = write!(
            calls_str,
            " ({} failed)",
            table::fmt_u64(usage.totals.failed_calls)
        );
    }
    parts.push(calls_str);

    if usage.tool_calls > 0 {
        let tool_word = if usage.tool_calls == 1 {
            "tool"
        } else {
            "tools"
        };
        parts.push(format!(
            "{} {tool_word}",
            table::fmt_usize(usage.tool_calls)
        ));
    }

    if usage.totals.calls > 0 {
        let (in_part, out_part) = format_token_io(&usage.totals);
        parts.push(in_part);
        parts.push(out_part);
        parts.push(format!(
            "{:.1}s model (max {:.1}s)",
            usage.totals.model_ms / 1000.0,
            usage.totals.max_call_ms / 1000.0
        ));
    }

    parts.join(", ")
}

fn format_call_count(calls: u64) -> String {
    let word = if calls == 1 { "call" } else { "calls" };
    format!("{} {word}", table::fmt_u64(calls))
}

fn format_token_io(totals: &TokenTotals) -> (String, String) {
    let in_part = if totals.cached_tokens > 0 {
        format!(
            "{} uncached + {} cached in [{:.1}%]",
            table::fmt_u64(totals.uncached_prompt_tokens),
            table::fmt_u64(totals.cached_tokens),
            totals.cache_hit_pct()
        )
    } else {
        format!(
            "{} uncached in",
            table::fmt_u64(totals.uncached_prompt_tokens)
        )
    };
    let out_part = if totals.reasoning_tokens > 0 {
        format!(
            "{} out [{} reasoning]",
            table::fmt_u64(totals.completion_tokens),
            table::fmt_u64(totals.reasoning_tokens)
        )
    } else {
        format!("{} out", table::fmt_u64(totals.completion_tokens))
    };
    (in_part, out_part)
}

fn format_effect_metrics_tag(stored: &StoredRecord) -> String {
    let Some(metrics) = stored.metrics() else {
        return String::new();
    };
    let mut parts = Vec::with_capacity(5);
    if let Some(usage) = metrics.usage {
        let cached = usage.cached_tokens.unwrap_or(0);
        let uncached = usage.prompt_tokens.saturating_sub(cached);
        parts.push(format!(
            "uncached_in={}",
            table::fmt_u64(u64::from(uncached))
        ));
        if cached > 0 {
            parts.push(format!("cached_in={}", table::fmt_u64(u64::from(cached))));
        }
        parts.push(format!(
            "out={}",
            table::fmt_u64(u64::from(usage.completion_tokens))
        ));
        if let Some(reasoning) = usage.reasoning_tokens.filter(|&r| r > 0) {
            parts.push(format!(
                "reasoning={}",
                table::fmt_u64(u64::from(reasoning))
            ));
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

fn append_file_dump(out: &mut String, root: &str, chain: Option<&str>, path: &str, bytes: &[u8]) {
    if let Some(chain) = chain {
        let _ = write!(
            out,
            "\n--- {root}/{chain}/{path} ({} bytes) ---\n",
            bytes.len()
        );
    } else {
        let _ = write!(out, "\n--- {root}/{path} ({} bytes) ---\n", bytes.len());
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        out.push_str(text);
    } else {
        let _ = write!(out, "<binary {} bytes>", bytes.len());
    }
    if !out.ends_with('\n') {
        out.push('\n');
    }
}

pub(super) fn format_preview(text: &str, max_chars: usize) -> String {
    if text.is_empty() {
        return String::new();
    }
    let truncated = text.chars().nth(max_chars).is_some();
    let mut out = runvil_types::escape_controls(text, max_chars);
    if truncated {
        out.push_str("...");
    }
    out
}
