//! Redacted JSON formatters for run listings and inspection views.

use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::path::PathBuf;

use agent_host::Redactor;
use runvil::harness::{Record, RecordKind, RunId};
use runvil_journal::{
    MaterializedFiles, RunInfo, RunUsageReport, SectionSpan, SectionUsage, TokenTotals,
};
use runvil_types::Timestamp;
use serde_json::{Map, Value, json};

use super::{InspectView, table};
use crate::cli::InspectArgs;
use crate::diagnostics::{Diagnostic, ExitKind};

pub(super) fn render_runs_json(runs: &[RunInfo], redactor: &Redactor) -> String {
    let items = runs.iter().map(run_info_json).collect::<Vec<_>>();
    let payload = redactor.redact_json(&Value::Array(items));
    serde_json::to_string_pretty(&payload).unwrap_or_else(|_| String::from("[]"))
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

pub(super) fn render_inspect_json(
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
    if let Some((base_id, base_usage)) = diff_base {
        root.insert(
            String::from("diff"),
            usage_diff_json(base_id.get(), usage, base_usage),
        );
    }
    root.insert(
        String::from("timeline"),
        timeline_json(timeline, args.task_id.as_deref()),
    );

    if args.events {
        let events = stored_records
            .iter()
            .enumerate()
            .filter(|(_, sr)| {
                sr.record.kind == RecordKind::Event
                    && super::task_matches(args.task_id.as_deref(), &sr.record.task_id)
            })
            .map(|(seq, sr)| record_json(seq, &sr.record, sr.metrics_json()))
            .collect();
        root.insert(String::from("events"), Value::Array(events));
    }

    if args.effects {
        let effects = stored_records
            .iter()
            .enumerate()
            .filter(|(_, sr)| {
                matches!(sr.record.kind, RecordKind::Effect | RecordKind::Answer)
                    && super::task_matches(args.task_id.as_deref(), &sr.record.task_id)
            })
            .map(|(seq, sr)| record_json(seq, &sr.record, sr.metrics_json()))
            .collect();
        root.insert(String::from("effects"), Value::Array(effects));
    }

    insert_files_json(&mut root, files, args.store, args.vfs, dumped);

    let redacted = redactor.redact_json(&Value::Object(root));
    serde_json::to_string_pretty(&redacted).map_err(|error| {
        Diagnostic::new(
            ExitKind::Runtime,
            "inspect.json_error",
            format!("cannot serialize inspect output: {error}"),
            "The inspection output could not be serialized as JSON.",
            "Retry without `--json`.",
        )
    })
}

fn timeline_json(timeline: &[SectionSpan], task_filter: Option<&str>) -> Value {
    Value::Array(
        timeline
            .iter()
            .filter(|span| super::task_matches(task_filter, &span.task_id))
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

fn insert_files_json(
    root: &mut Map<String, Value>,
    files: &MaterializedFiles,
    include_store: bool,
    include_vfs: bool,
    dumped: Option<&(PathBuf, Vec<PathBuf>)>,
) {
    let mut stores_map = Map::with_capacity(files.stores.len());
    for (chain, entries) in &files.stores {
        stores_map.insert(chain.clone(), files_map_json(entries, include_store));
    }
    let stores_key = if include_store {
        "stores"
    } else {
        "store_index"
    };
    root.insert(String::from(stores_key), Value::Object(stores_map));

    let vfs_key = if include_vfs { "vfs" } else { "vfs_index" };
    root.insert(
        String::from(vfs_key),
        files_map_json(&files.vfs, include_vfs),
    );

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
}

fn files_map_json(entries: &BTreeMap<String, Vec<u8>>, include_contents: bool) -> Value {
    let mut map = Map::with_capacity(entries.len());
    for (path, bytes) in entries {
        let val = if include_contents {
            file_bytes_json(bytes)
        } else {
            Value::from(bytes.len())
        };
        map.insert(path.clone(), val);
    }
    Value::Object(map)
}

fn file_bytes_json(bytes: &[u8]) -> Value {
    if let Ok(text) = std::str::from_utf8(bytes) {
        json!({ "bytes": bytes.len(), "text": text })
    } else {
        json!({ "bytes": bytes.len(), "binary": true })
    }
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

fn usage_report_json(
    usage: &RunUsageReport,
    include_all_calls: bool,
    top_n: Option<NonZeroUsize>,
) -> Value {
    let mut obj = Map::with_capacity(8);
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
            Value::Array(
                usage
                    .calls
                    .iter()
                    .map(|call| serde_json::to_value(call).unwrap_or(Value::Null))
                    .collect(),
            ),
        );
    }
    if let Some(n) = top_n {
        let ranked = super::rank_top_calls(&usage.calls, n.get());
        obj.insert(
            String::from("top_calls"),
            Value::Array(
                ranked
                    .into_iter()
                    .map(|call| serde_json::to_value(call).unwrap_or(Value::Null))
                    .collect(),
            ),
        );
    }
    Value::Object(obj)
}

fn token_totals_map(totals: &TokenTotals) -> Map<String, Value> {
    let mut map = Map::with_capacity(11);
    map.insert(String::from("calls"), Value::from(totals.calls));
    map.insert(
        String::from("failed_calls"),
        Value::from(totals.failed_calls),
    );
    map.insert(
        String::from("prompt_tokens"),
        Value::from(totals.prompt_tokens),
    );
    map.insert(
        String::from("cached_tokens"),
        Value::from(totals.cached_tokens),
    );
    map.insert(
        String::from("uncached_prompt_tokens"),
        Value::from(totals.uncached_prompt_tokens),
    );
    map.insert(
        String::from("cache_hit_pct"),
        Value::from(round_tenths(totals.cache_hit_pct())),
    );
    map.insert(
        String::from("completion_tokens"),
        Value::from(totals.completion_tokens),
    );
    map.insert(
        String::from("reasoning_tokens"),
        Value::from(totals.reasoning_tokens),
    );
    map.insert(
        String::from("total_tokens"),
        Value::from(totals.total_tokens),
    );
    map.insert(String::from("model_ms"), Value::from(totals.model_ms));
    map.insert(String::from("max_call_ms"), Value::from(totals.max_call_ms));
    map
}

fn token_totals_json(totals: &TokenTotals) -> Value {
    Value::Object(token_totals_map(totals))
}

fn section_usage_json(sec: &SectionUsage) -> Value {
    let mut map = Map::with_capacity(15);
    map.insert(String::from("section"), Value::String(sec.section.clone()));
    map.insert(String::from("tasks"), Value::from(sec.tasks));
    map.insert(String::from("spans"), Value::from(sec.spans));
    map.insert(String::from("tool_calls"), Value::from(sec.tool_calls));
    map.extend(token_totals_map(&sec.usage));
    Value::Object(map)
}

fn totals_delta_map(curr: &TokenTotals, base: &TokenTotals) -> Map<String, Value> {
    let mut map = Map::with_capacity(11);
    map.insert(
        String::from("calls_delta"),
        Value::from(table::signed_delta(
            u128::from(curr.calls),
            u128::from(base.calls),
        )),
    );
    map.insert(
        String::from("failed_calls_delta"),
        Value::from(table::signed_delta(
            u128::from(curr.failed_calls),
            u128::from(base.failed_calls),
        )),
    );
    map.insert(
        String::from("prompt_tokens_delta"),
        Value::from(table::signed_delta(
            u128::from(curr.prompt_tokens),
            u128::from(base.prompt_tokens),
        )),
    );
    map.insert(
        String::from("cached_tokens_delta"),
        Value::from(table::signed_delta(
            u128::from(curr.cached_tokens),
            u128::from(base.cached_tokens),
        )),
    );
    map.insert(
        String::from("uncached_prompt_tokens_delta"),
        Value::from(table::signed_delta(
            u128::from(curr.uncached_prompt_tokens),
            u128::from(base.uncached_prompt_tokens),
        )),
    );
    map.insert(
        String::from("cache_hit_pct_delta"),
        Value::from(round_tenths(curr.cache_hit_pct() - base.cache_hit_pct())),
    );
    map.insert(
        String::from("completion_tokens_delta"),
        Value::from(table::signed_delta(
            u128::from(curr.completion_tokens),
            u128::from(base.completion_tokens),
        )),
    );
    map.insert(
        String::from("reasoning_tokens_delta"),
        Value::from(table::signed_delta(
            u128::from(curr.reasoning_tokens),
            u128::from(base.reasoning_tokens),
        )),
    );
    map.insert(
        String::from("total_tokens_delta"),
        Value::from(table::signed_delta(
            u128::from(curr.total_tokens),
            u128::from(base.total_tokens),
        )),
    );
    map.insert(
        String::from("model_ms_delta"),
        Value::from(curr.model_ms - base.model_ms),
    );
    map.insert(
        String::from("max_call_ms_delta"),
        Value::from(curr.max_call_ms - base.max_call_ms),
    );
    map
}

fn usage_diff_json(base_run_id: i64, curr: &RunUsageReport, base: &RunUsageReport) -> Value {
    let pairs = super::align_section_pairs(&curr.sections, &base.sections);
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
            let mut sec_map = Map::with_capacity(16);
            sec_map.insert(String::from("section"), Value::String(name));
            sec_map.insert(String::from("in_current"), Value::from(curr_sec.is_some()));
            sec_map.insert(String::from("in_base"), Value::from(base_sec.is_some()));
            sec_map.insert(
                String::from("tasks_delta"),
                Value::from(table::signed_delta(
                    table::usize_to_u128(ct),
                    table::usize_to_u128(bt),
                )),
            );
            sec_map.insert(
                String::from("tool_calls_delta"),
                Value::from(table::signed_delta(
                    table::usize_to_u128(ctools),
                    table::usize_to_u128(btools),
                )),
            );
            sec_map.extend(totals_delta_map(cu, bu));
            Value::Object(sec_map)
        })
        .collect::<Vec<_>>();

    json!({
        "base_run_id": base_run_id,
        "tasks_delta": table::signed_delta(
            table::usize_to_u128(curr.tasks),
            table::usize_to_u128(base.tasks),
        ),
        "tool_calls_delta": table::signed_delta(
            table::usize_to_u128(curr.tool_calls),
            table::usize_to_u128(base.tool_calls),
        ),
        "totals": Value::Object(totals_delta_map(&curr.totals, &base.totals)),
        "sections": sections,
    })
}

fn round_tenths(val: f64) -> f64 {
    if val.is_finite() {
        (val * 10.0).round() / 10.0
    } else {
        0.0
    }
}
