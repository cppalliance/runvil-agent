//! Windowed, secret-redacted SQLite journal inspection with automatic
//! failure forensics for MCP and programmatic callers.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use runvil::Timestamp;
use runvil::harness::{Record, RecordKind, RunId};
use runvil_journal::{
    Journal, MaterializedFiles, RunInfo, RunStatus, RunUsageReport, SectionSpan, StoredRecord,
    TokenTotals,
};
use serde_json::{Map, Value, json};

use crate::diagnostics::{Diagnostic, ExitKind};
use crate::redact::Redactor;
use crate::runner::resolve_journal_path;

const DEFAULT_WINDOW_LIMIT: usize = 50;
const MAX_WINDOW_LIMIT: usize = 200;
const DEFAULT_MAX_FILE_BYTES: usize = 32 * 1024;
const MAX_FAILURE_ANOMALIES: usize = 6;

/// View selector for [`inspect_run_json`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum InspectKind {
    /// Run metadata, timeline, usage summary, store/vfs index, and failure digest.
    #[default]
    Summary,
    /// Full per-call usage table (plus optional top-N calls).
    Usage,
    /// Windowed event records (`from_seq`, `limit`, or `tail`).
    Events,
    /// Windowed effect and answer records (`from_seq`, `limit`, or `tail`).
    Effects,
}

/// Parameters for [`inspect_run_json`] (kept <= 12 fields for `build-checks`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectQuery {
    /// Recorded run identifier to inspect.
    pub run_id: RunId,
    /// Optional explicit SQLite journal file path.
    pub journal: Option<PathBuf>,
    /// Selected view (`Summary`, `Usage`, `Events`, `Effects`).
    pub kind: InspectKind,
    /// Optional exclusive record cutoff for time-travel inspection.
    pub at: Option<usize>,
    /// Optional task filter (`"0"`, `"0.1"`).
    pub task: Option<String>,
    /// Optional inclusive start sequence for windowed `Events`/`Effects`.
    pub from_seq: Option<usize>,
    /// Maximum records returned in windowed views (default 50, capped at 200).
    pub limit: Option<usize>,
    /// Return the final `N` matching records instead of starting at `from_seq`.
    pub tail: Option<usize>,
    /// Optional baseline run id to diff token usage against.
    pub diff: Option<RunId>,
    /// Optional single `store` file path (`"draft.md"` or `"chain:draft.md"`) to read.
    pub read_store: Option<String>,
    /// Optional single `vfs` file path to read.
    pub read_vfs: Option<String>,
    /// Maximum UTF-8 bytes returned for `read_store` / `read_vfs` (default 32 KiB).
    pub max_bytes: Option<usize>,
}

impl InspectQuery {
    /// Creates a default summary [`InspectQuery`] for `run_id`.
    #[must_use]
    pub fn summary(run_id: RunId, journal: Option<PathBuf>) -> Self {
        Self {
            run_id,
            journal,
            kind: InspectKind::Summary,
            at: None,
            task: None,
            from_seq: None,
            limit: None,
            tail: None,
            diff: None,
            read_store: None,
            read_vfs: None,
            max_bytes: None,
        }
    }
}

/// Lists all runs recorded in `journal_path` (or default `.runvil/journal.db`)
/// as a secret-redacted JSON array.
///
/// # Errors
/// Returns [`Diagnostic`] if opening or reading the SQLite journal fails.
pub async fn list_runs_json(
    journal_path: Option<&Path>,
    redactor: &Redactor,
) -> Result<Value, Diagnostic> {
    let path = resolve_journal_path(journal_path);
    let Some(journal) = Journal::open_existing(&path)
        .await
        .map_err(|err| Diagnostic::from_journal_error("journal.open_failed", &err))?
    else {
        return Ok(Value::Array(Vec::new()));
    };
    let runs = journal
        .runs()
        .await
        .map_err(|err| Diagnostic::from_journal_error("journal.read_failed", &err))?;
    let items: Vec<Value> = runs.iter().map(run_info_json).collect();
    Ok(redactor.redact_json(&Value::Array(items)))
}

/// Inspects a single recorded run according to `query`, returning a compact,
/// secret-redacted JSON object suitable for MCP tools and automation.
///
/// # Errors
/// Returns [`Diagnostic`] if the journal or run id does not exist or cannot be read.
pub async fn inspect_run_json(
    query: &InspectQuery,
    redactor: &Redactor,
) -> Result<Value, Diagnostic> {
    let path = resolve_journal_path(query.journal.as_deref());
    let Some(journal) = Journal::open_existing(&path)
        .await
        .map_err(|err| Diagnostic::from_journal_error("journal.open_failed", &err))?
    else {
        return Err(Diagnostic::journal_not_found(&path));
    };

    let (info, all_stored) = tokio::try_join!(
        journal.run_info(query.run_id),
        journal.stored_records(query.run_id),
    )
    .map_err(|err| Diagnostic::from_journal_error("journal.read_failed", &err))?;

    let cutoff = query
        .at
        .map_or(all_stored.len(), |seq| seq.min(all_stored.len()));
    let stored_slice = &all_stored[..cutoff];
    let plain_slice: Vec<Record> = stored_slice.iter().map(|s| s.record.clone()).collect();
    let timeline = runvil_journal::section_timeline(&plain_slice);
    let files = runvil_journal::materialize_records(&plain_slice, None);
    let usage = runvil_journal::summarize_usage(&all_stored, Some(cutoff), query.task.as_deref())
        .with_replayed_records(info.replayed_records);

    let mut root = Map::new();
    root.insert(String::from("run"), run_info_json(&info));
    root.insert(
        String::from("journal"),
        Value::String(path.to_string_lossy().into_owned()),
    );
    root.insert(
        String::from("usage"),
        usage_json(&usage, query.kind == InspectKind::Usage),
    );
    root.insert(
        String::from("timeline"),
        timeline_json(&timeline, query.task.as_deref()),
    );

    if let Some(base_id) = query.diff {
        let base = journal
            .usage_report(base_id, None, query.task.as_deref())
            .await
            .map_err(|err| Diagnostic::from_journal_error("journal.read_failed", &err))?;
        root.insert(
            String::from("diff"),
            usage_diff_json(base_id.get(), &usage.totals, &base.totals),
        );
    }

    if matches!(info.status, RunStatus::Failed | RunStatus::Canceled) {
        root.insert(
            String::from("failure"),
            build_failure_digest(&info, stored_slice, &timeline, &path),
        );
    }

    if query.kind == InspectKind::Events {
        root.insert(
            String::from("events"),
            windowed_records(stored_slice, query, |k| k == RecordKind::Event),
        );
    } else if query.kind == InspectKind::Effects {
        root.insert(
            String::from("effects"),
            windowed_records(stored_slice, query, |k| {
                matches!(k, RecordKind::Effect | RecordKind::Answer)
            }),
        );
    }

    insert_file_indices_and_reads(&mut root, &files, query)?;
    Ok(redactor.redact_json(&Value::Object(root)))
}

fn windowed_records(
    stored: &[StoredRecord],
    query: &InspectQuery,
    kind_matches: impl Fn(RecordKind) -> bool,
) -> Value {
    let matching: Vec<(usize, &StoredRecord)> = stored
        .iter()
        .enumerate()
        .filter(|(_, sr)| {
            kind_matches(sr.record.kind) && task_matches(query.task.as_deref(), &sr.record.task_id)
        })
        .collect();
    let total = matching.len();
    let limit = query
        .limit
        .unwrap_or(DEFAULT_WINDOW_LIMIT)
        .clamp(1, MAX_WINDOW_LIMIT);

    let slice: Vec<(usize, &StoredRecord)> = if let Some(tail_n) = query.tail {
        let take = tail_n.clamp(1, MAX_WINDOW_LIMIT);
        let start = total.saturating_sub(take);
        matching[start..].to_vec()
    } else {
        let from = query.from_seq.unwrap_or(0);
        matching
            .into_iter()
            .filter(|(seq, _)| *seq >= from)
            .take(limit)
            .collect()
    };

    let last_seq = slice.last().map(|(seq, _)| *seq);
    let has_more = last_seq.is_some_and(|ls| {
        stored
            .iter()
            .enumerate()
            .skip(ls.saturating_add(1))
            .any(|(_, sr)| {
                kind_matches(sr.record.kind)
                    && task_matches(query.task.as_deref(), &sr.record.task_id)
            })
    });
    let records: Vec<Value> = slice
        .iter()
        .map(|(seq, sr)| record_json(*seq, &sr.record, sr.metrics_json()))
        .collect();

    json!({
        "total_records": total,
        "returned": records.len(),
        "has_more": has_more,
        "next_from_seq": if has_more { last_seq.map(|s| s.saturating_add(1)) } else { None },
        "records": records,
    })
}

fn build_failure_digest(
    info: &RunInfo,
    stored: &[StoredRecord],
    timeline: &[SectionSpan],
    journal_path: &Path,
) -> Value {
    let mut terminal_event: Option<Value> = None;
    let mut failing_task: Option<String> = None;
    let mut failing_seq: Option<usize> = None;
    let mut anomalies: Vec<Value> = Vec::new();

    for (seq, sr) in stored.iter().enumerate() {
        let rec = &sr.record;
        if rec.kind == RecordKind::Event {
            let kind = rec
                .payload
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("");
            if matches!(
                kind,
                "run_failed"
                    | "section_failed"
                    | "lua_chunk_failed"
                    | "model_turn_failed"
                    | "tool_call_failed"
            ) {
                failing_task = Some(rec.task_id.clone());
                failing_seq = Some(seq);
                terminal_event = Some(record_json(seq, rec, sr.metrics_json()));
                anomalies.push(record_json(seq, rec, sr.metrics_json()));
            }
        } else if rec.kind == RecordKind::Answer && is_error_answer(&rec.payload) {
            anomalies.push(record_json(seq, rec, sr.metrics_json()));
        }
    }

    if anomalies.len() > MAX_FAILURE_ANOMALIES {
        let start = anomalies.len() - MAX_FAILURE_ANOMALIES;
        anomalies.drain(..start);
    }

    let failing_section = failing_seq.and_then(|seq| {
        timeline
            .iter()
            .rev()
            .find(|span| {
                span.start_seq <= seq
                    && failing_task
                        .as_deref()
                        .is_none_or(|t| t == span.task_id.as_str())
            })
            .map(|span| span.section.clone())
    });

    let replay_hint = failing_section.as_deref().map(|section| {
        format!(
            "Edit the prompt and call `runvil_replay` with run_id={}, journal=\"{}\", until_before=\"{section}\" to skip earlier stages.",
            info.id.get(),
            journal_path.display()
        )
    });

    json!({
        "status": info.status.as_str(),
        "result": info.result,
        "failing_seq": failing_seq,
        "failing_task": failing_task,
        "failing_section": failing_section,
        "terminal_event": terminal_event,
        "recent_errors": anomalies,
        "replay_hint": replay_hint,
    })
}

fn is_error_answer(payload: &Value) -> bool {
    let Some(obj) = payload.as_object() else {
        return false;
    };
    obj.values().any(|inner| {
        inner.get("Err").is_some()
            || inner.get("Error").is_some()
            || inner.get("Dropped").is_some()
            || inner.as_str() == Some("Dropped")
    })
}

fn insert_file_indices_and_reads(
    root: &mut Map<String, Value>,
    files: &MaterializedFiles,
    query: &InspectQuery,
) -> Result<(), Diagnostic> {
    let mut stores_index = Map::new();
    for (chain, entries) in &files.stores {
        stores_index.insert(chain.clone(), index_map(entries));
    }
    root.insert(String::from("store_index"), Value::Object(stores_index));
    root.insert(String::from("vfs_index"), index_map(&files.vfs));

    let max_bytes = query.max_bytes.unwrap_or(DEFAULT_MAX_FILE_BYTES).max(1);
    if let Some(ref target) = query.read_store {
        let bytes = lookup_store_file(&files.stores, target).ok_or_else(|| {
            Diagnostic::new(
                ExitKind::UsageOrCheck,
                "inspect.file_not_found",
                format!("store file `{target}` was not found at this sequence"),
                "The requested store file does not exist at the inspected point.",
                "Inspect `store_index` in the summary output for available file paths.",
            )
        })?;
        root.insert(
            String::from("store_file"),
            render_file_slice(target, bytes, max_bytes),
        );
    }
    if let Some(ref target) = query.read_vfs {
        let normalized = target.trim_start_matches('/');
        let bytes = files
            .vfs
            .get(target)
            .or_else(|| files.vfs.get(normalized))
            .ok_or_else(|| {
                Diagnostic::new(
                    ExitKind::UsageOrCheck,
                    "inspect.file_not_found",
                    format!("vfs file `{target}` was not found at this sequence"),
                    "The requested VFS file does not exist at the inspected point.",
                    "Inspect `vfs_index` in the summary output for available file paths.",
                )
            })?;
        root.insert(
            String::from("vfs_file"),
            render_file_slice(target, bytes, max_bytes),
        );
    }
    Ok(())
}

fn lookup_store_file<'a>(
    stores: &'a BTreeMap<String, BTreeMap<String, Vec<u8>>>,
    target: &str,
) -> Option<&'a [u8]> {
    if let Some((chain, path)) = target.split_once(':')
        && let Some(entries) = stores.get(chain)
        && let Some(bytes) = entries
            .get(path)
            .or_else(|| entries.get(path.trim_start_matches('/')))
    {
        return Some(bytes.as_slice());
    }
    let normalized = target.trim_start_matches('/');
    for entries in stores.values() {
        if let Some(bytes) = entries.get(target).or_else(|| entries.get(normalized)) {
            return Some(bytes.as_slice());
        }
    }
    None
}

fn render_file_slice(path: &str, bytes: &[u8], max_bytes: usize) -> Value {
    let total_bytes = bytes.len();
    let truncated = total_bytes > max_bytes;
    let slice = &bytes[..total_bytes.min(max_bytes)];
    match std::str::from_utf8(slice) {
        Ok(text) => json!({
            "path": path,
            "total_bytes": total_bytes,
            "truncated": truncated,
            "text": text,
        }),
        Err(err) if err.valid_up_to() > 0 => {
            let prefix = std::str::from_utf8(&slice[..err.valid_up_to()]).unwrap_or("");
            json!({
                "path": path,
                "total_bytes": total_bytes,
                "truncated": true,
                "text": prefix,
            })
        }
        Err(_) => json!({
            "path": path,
            "total_bytes": total_bytes,
            "binary": true,
        }),
    }
}

fn index_map(entries: &BTreeMap<String, Vec<u8>>) -> Value {
    let mut map = Map::with_capacity(entries.len());
    for (path, bytes) in entries {
        map.insert(path.clone(), Value::from(bytes.len()));
    }
    Value::Object(map)
}

fn task_matches(filter: Option<&str>, task_id: &str) -> bool {
    filter.is_none_or(|wanted| wanted == task_id)
}

fn run_info_json(info: &RunInfo) -> Value {
    json!({
        "run_id": info.id.get(),
        "status": info.status.as_str(),
        "prompt": info.launch.prompt,
        "args": info.launch.args,
        "model": info.launch.model,
        "started_at_ms": info.started_at.unix_millis(),
        "ended_at_ms": info.ended_at.map(Timestamp::unix_millis),
        "parent_run_id": info.parent_run_id.map(RunId::get),
        "replayed_records": info.replayed_records,
        "paused_at_seq": info.paused_at_seq,
        "record_count": info.record_count,
        "result": info.result,
    })
}

fn timeline_json(timeline: &[SectionSpan], task_filter: Option<&str>) -> Value {
    Value::Array(
        timeline
            .iter()
            .filter(|span| task_matches(task_filter, &span.task_id))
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
    )
}

fn usage_json(usage: &RunUsageReport, include_calls: bool) -> Value {
    let mut obj = Map::new();
    obj.insert(String::from("tasks"), Value::from(usage.tasks));
    obj.insert(String::from("tool_calls"), Value::from(usage.tool_calls));
    obj.insert(
        String::from("replayed_calls"),
        Value::from(usage.replayed_calls),
    );
    obj.insert(String::from("live_calls"), Value::from(usage.live_calls));
    obj.insert(String::from("totals"), totals_json(&usage.totals));
    if include_calls {
        let calls: Vec<Value> = usage
            .calls
            .iter()
            .map(|c| serde_json::to_value(c).unwrap_or(Value::Null))
            .collect();
        obj.insert(String::from("calls"), Value::Array(calls));
    }
    Value::Object(obj)
}

fn totals_json(totals: &TokenTotals) -> Value {
    json!({
        "calls": totals.calls,
        "prompt_tokens": totals.prompt_tokens,
        "completion_tokens": totals.completion_tokens,
        "total_tokens": totals.total_tokens,
        "cached_tokens": totals.cached_tokens,
        "reasoning_tokens": totals.reasoning_tokens,
        "model_ms": totals.model_ms,
    })
}

fn usage_diff_json(base_id: i64, current: &TokenTotals, base: &TokenTotals) -> Value {
    let delta = |a: u64, b: u64| i128::from(a) - i128::from(b);
    json!({
        "base_run_id": base_id,
        "calls_delta": delta(current.calls, base.calls),
        "prompt_tokens_delta": delta(current.prompt_tokens, base.prompt_tokens),
        "completion_tokens_delta": delta(current.completion_tokens, base.completion_tokens),
        "total_tokens_delta": delta(current.total_tokens, base.total_tokens),
    })
}

fn record_json(seq: usize, record: &Record, metrics: Option<&Value>) -> Value {
    let mut obj = Map::with_capacity(7);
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
    if let Some(metrics) = metrics {
        obj.insert(String::from("metrics"), metrics.clone());
    }
    Value::Object(obj)
}
