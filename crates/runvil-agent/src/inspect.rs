//! Journal run listing and single-run inspection entry points.

mod json;
mod table;
mod text;

use std::collections::HashSet;
use std::fmt::Write as _;
use std::io;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use agent_host::{InspectKind, InspectQuery, Redactor};
use runvil::harness::{RecordKind, RunId};
use runvil_journal::{
    CallUsage, Journal, JournalError, MaterializedFiles, RunInfo, RunUsageReport, SectionSpan,
    SectionUsage, StoredRecord, TokenTotals,
};
use serde_json::{Map, Value};

use crate::cli::{InspectArchiveArgs, InspectArgs, RunsArgs};
use crate::diagnostics::{Diagnostic, ExitKind};

#[derive(Debug)]
struct InspectView<'a> {
    info: &'a RunInfo,
    stored_records: &'a [StoredRecord],
    timeline: &'a [SectionSpan],
    usage: &'a RunUsageReport,
    diff_base: Option<(RunId, &'a RunUsageReport)>,
    files: &'a MaterializedFiles,
    dumped: Option<&'a (PathBuf, Vec<PathBuf>)>,
}

#[must_use]
pub(crate) fn format_recorded_run_line(run_id: i64, usage: Option<&TokenTotals>) -> String {
    text::format_recorded_run_line(run_id, usage)
}

pub(crate) async fn run_list(args: &RunsArgs, redactor: &Redactor) -> Result<String, Diagnostic> {
    let path = agent_host::resolve_journal_path(args.journal.as_deref());
    let Some(journal) = Journal::open_read_only(&path)
        .await
        .map_err(|error| Diagnostic::from_journal_error("journal.open_failed", &error))?
    else {
        if args.json {
            return Ok(String::from("[]"));
        }
        return Ok(format!("no runs recorded in {}", path.display()));
    };

    let mut runs = journal
        .runs()
        .await
        .map_err(|error| Diagnostic::from_journal_error("journal.read_failed", &error))?;

    if args.json {
        for info in &mut runs {
            redactor.redact_run_info(info);
        }
        return Ok(json::render_runs_json(&runs, redactor));
    }

    if runs.is_empty() {
        return Ok(format!("no runs recorded in {}", path.display()));
    }

    Ok(text::render_runs_text(&runs, redactor))
}

pub(crate) async fn run_inspect(
    args: &InspectArgs,
    redactor: &Redactor,
) -> Result<String, Diagnostic> {
    let path = agent_host::resolve_journal_path(args.journal.as_deref());
    let Some(journal) = Journal::open_read_only(&path)
        .await
        .map_err(|error| Diagnostic::from_journal_error("journal.open_failed", &error))?
    else {
        return Err(Diagnostic::journal_not_found(&path));
    };

    let (mut info, mut all_stored) = tokio::try_join!(
        journal.run_info(args.run_id),
        journal.stored_records(args.run_id),
    )
    .map_err(|error| Diagnostic::from_journal_error("journal.read_failed", &error))?;

    redactor.redact_run_info(&mut info);
    let limit = args
        .at
        .map_or(all_stored.len(), |seq| seq.min(all_stored.len()));
    let stored_slice = &mut all_stored[..limit];
    let plain_slice = stored_slice
        .iter()
        .map(|stored| stored.record.clone())
        .collect::<Vec<_>>();
    let timeline = runvil_journal::section_timeline(&plain_slice);
    let query = InspectQuery {
        at: args.at,
        task: args.task_id.clone(),
        from_seq: args.archive.from_seq,
        limit: args.archive.limit.map(NonZeroUsize::get),
        tail: args.archive.tail.map(NonZeroUsize::get),
        max_bytes: args.archive.max_bytes.map(NonZeroUsize::get),
        ..InspectQuery::summary(args.run_id, args.journal.clone())
    };
    let views = archive_views(&args.archive);
    let archive = query
        .archive_fields(&journal, stored_slice, &views, redactor)
        .await?;
    let files = query.files(&journal, &plain_slice).await?;
    let usage = runvil_journal::summarize_usage(stored_slice, None, args.task_id.as_deref())
        .with_replayed_records(info.replayed_records);
    prepare_compact_rows(args, stored_slice, redactor);

    let diff_base = if let Some(base_id) = args.diff {
        let base_usage = journal
            .usage_report(base_id, None, args.task_id.as_deref())
            .await
            .map_err(|error| Diagnostic::from_journal_error("journal.read_failed", &error))?;
        Some((base_id, base_usage))
    } else {
        None
    };

    let (files, dumped) = export_if_requested(files, args.archive.dump_store.as_deref()).await?;

    let view = InspectView {
        info: &info,
        stored_records: stored_slice,
        timeline: &timeline,
        usage: &usage,
        diff_base: diff_base.as_ref().map(|(id, rep)| (*id, rep)),
        files: &files,
        dumped: dumped.as_ref(),
    };

    if args.json {
        let summary = json::render_inspect_json(args, &view, redactor)?;
        if archive.is_empty() {
            return Ok(summary);
        }
        let mut root: Map<String, Value> =
            serde_json::from_str(&summary).map_err(|err| json_error(&err))?;
        drop(summary);
        root.extend(archive);
        return serde_json::to_string_pretty(&root).map_err(|err| json_error(&err));
    }

    let mut out = text::render_inspect_text(args, &view, redactor);
    for (section, value) in archive {
        let _ = write!(out, "\n\n{section}:");
        if value.is_null() {
            out.push_str(" unavailable in this journal");
        } else if section == "sources" {
            write_sources(&mut out, &value);
        } else {
            out.push('\n');
            out.push_str(&serde_json::to_string_pretty(&value).map_err(|err| json_error(&err))?);
        }
    }
    Ok(out)
}

fn prepare_compact_rows(args: &InspectArgs, rows: &mut [StoredRecord], redactor: &Redactor) {
    if args.events {
        InspectQuery::compact_events(rows);
    }
    if args.effects {
        InspectQuery::compact_effects(rows);
    }
    // The text renderer previews only the beginning of each payload. Match
    // secrets against the whole value first, before a preview can split one.
    if !args.json && (args.events || args.effects) {
        for row in rows {
            let record = &mut row.record;
            let selected = if record.kind == RecordKind::Event {
                args.events
            } else {
                args.effects
            };
            if selected && task_matches(args.task_id.as_deref(), &record.task_id) {
                record.payload = redactor.redact_json(&record.payload);
            }
        }
    }
}

fn archive_views(args: &InspectArchiveArgs) -> Vec<InspectKind> {
    let mut views = Vec::new();
    if args.manifest {
        views.push(InspectKind::Manifest);
    }
    if args.sources {
        views.push(InspectKind::Sources);
    }
    if let Some(name) = &args.source {
        views.push(InspectKind::Source(name.clone()));
    }
    if args.rounds {
        views.push(InspectKind::Rounds);
    }
    if args.details {
        views.push(InspectKind::Details);
    }
    views
}

fn write_sources(out: &mut String, sources: &Value) {
    if let Some(entries) = sources.as_object() {
        for (name, value) in entries {
            let _ = write!(out, "\n  {name:?}");
            if let Some(text) = value.as_str() {
                for line in text.lines() {
                    out.push_str("\n    ");
                    for ch in line.chars() {
                        if ch.is_control() && ch != '\t' {
                            out.extend(ch.escape_default());
                        } else {
                            out.push(ch);
                        }
                    }
                }
            } else {
                let _ = write!(out, " {value}");
            }
        }
    }
}

fn json_error(error: &serde_json::Error) -> Diagnostic {
    Diagnostic::new(
        ExitKind::Runtime,
        "inspect.json_error",
        format!("cannot render archive: {error}"),
        "The inspection output could not be serialized as JSON.",
        "Inspect a smaller window of records.",
    )
}

async fn export_if_requested(
    files: MaterializedFiles,
    dump_dir: Option<&Path>,
) -> Result<(MaterializedFiles, Option<(PathBuf, Vec<PathBuf>)>), Diagnostic> {
    let Some(dir) = dump_dir else {
        return Ok((files, None));
    };
    let target_dir = dir.to_path_buf();
    let export_dir = target_dir.clone();
    let (files, export_res) = tokio::task::spawn_blocking(move || {
        let exported = files.export(&export_dir);
        (files, exported)
    })
    .await
    .map_err(|join_err| {
        Diagnostic::from_journal_error(
            "journal.export_failed",
            &JournalError::Io {
                context: String::from("join store export task"),
                source: io::Error::other(join_err.to_string()),
            },
        )
    })?;
    let exported = export_res
        .map_err(|error| Diagnostic::from_journal_error("journal.export_failed", &error))?;
    Ok((files, Some((target_dir, exported))))
}

fn rank_top_calls(calls: &[CallUsage], top_n: usize) -> Vec<&CallUsage> {
    let mut refs = calls.iter().collect::<Vec<_>>();
    refs.sort_unstable_by(|a, b| {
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

fn task_matches(filter: Option<&str>, actual: &str) -> bool {
    filter.is_none_or(|expected| expected == actual)
}

fn section_display_name(section: &str) -> &str {
    if section.is_empty() {
        "(preamble)"
    } else {
        section
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::num::NonZeroUsize;
    use std::path::PathBuf;

    use runvil::harness::{Record, RecordKind};
    use runvil_journal::{Launch, RunStatus};
    use runvil_types::Timestamp;
    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::*;
    use crate::diagnostics::{ErrorFormat, ExitKind};

    struct SampleFixture {
        info: RunInfo,
        records: Vec<StoredRecord>,
        timeline: Vec<SectionSpan>,
        usage: RunUsageReport,
        base_usage: RunUsageReport,
        files: MaterializedFiles,
        dumped: (PathBuf, Vec<PathBuf>),
    }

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
    fn formats_signed_deltas_and_thousands_separators() {
        assert_eq!(
            table::fmt_count_delta(230_000, 887_131),
            "-657,131 (-74.1%)"
        );
        assert_eq!(table::fmt_count_delta(784_775, 0), "+784,775");
        assert_eq!(table::fmt_count_delta(50, 50), "0");
        assert_eq!(table::fmt_ms_delta(88_700.0, 129_900.0), "-41.2s (-31.7%)");
        assert_eq!(table::fmt_ms_delta(12_000.0, 0.0), "+12.0s");
        assert_eq!(table::fmt_ms_delta(1_000.0, 1_010.0), "0.0s");

        assert_eq!(table::fmt_u128(0), "0");
        assert_eq!(table::fmt_u64(12_345_678), "12,345,678");
        assert_eq!(table::fmt_usize(1_000), "1,000");

        assert_eq!(table::signed_delta(10, 10), 0);
        assert_eq!(table::signed_delta(25, 10), 15);
        assert_eq!(table::signed_delta(10, 25), -15);
        assert_eq!(table::signed_delta(u128::MAX, 0), i64::MAX);
        assert_eq!(table::signed_delta(0, u128::MAX), i64::MIN);
        assert_eq!(table::signed_delta(0, 9_223_372_036_854_775_808), i64::MIN);
    }

    #[test]
    fn escapes_controls_and_truncates_previews() {
        assert_eq!(text::format_preview("", 240), "");
        assert_eq!(
            text::format_preview("line1\nline2\t\x1b[31mred", 240),
            "line1\\nline2\\t\\u{1b}[31mred"
        );
        assert_eq!(text::format_preview("abcdef", 6), "abcdef");
        assert_eq!(text::format_preview("abcdefg", 6), "abcdef...");
        assert_eq!(text::format_preview("привет мир", 6), "привет...");
    }

    #[test]
    fn ranks_top_calls_and_aligns_sections() {
        let calls = vec![
            sample_call(5, "", 1_000, 500, 200, Some(500.0)),
            sample_call(2, "Work", 2_000, 1_500, 200, Some(900.0)),
            sample_call(1, "Synth", 800, 0, 100, Some(100.0)),
        ];
        // seq 1 billed=900; seq 2 & 5 both billed=700, seq 2 wins on total prompt+out (2200 > 1200).
        let ranked = rank_top_calls(&calls, 2);
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].seq, 1);
        assert_eq!(ranked[1].seq, 2);

        let curr = vec![sample_section("", 1), sample_section("Step2", 2)];
        let base = vec![sample_section("Step1", 1), sample_section("Step2", 1)];
        let pairs = align_section_pairs(&curr, &base);
        let names = pairs.iter().map(|(n, _, _)| n.as_str()).collect::<Vec<_>>();
        assert_eq!(names, ["", "Step2", "Step1"]);
        assert!(pairs[0].1.is_some() && pairs[0].2.is_none());
        assert!(pairs[1].1.is_some() && pairs[1].2.is_some());
        assert!(pairs[2].1.is_none() && pairs[2].2.is_some());
    }

    #[test]
    fn renders_runs_list_in_text_and_json_with_redaction() {
        let redactor = Redactor::new([String::from("secret-tok-99")]);
        let runs = vec![
            RunInfo {
                id: RunId::from_raw(1),
                launch: Launch {
                    prompt: String::from("a.md"),
                    args: String::from("{}"),
                    model: None,
                },
                started_at: Timestamp::from_unix_millis(1_000),
                ended_at: Some(Timestamp::from_unix_millis(2_000)),
                status: RunStatus::Completed,
                result: Some(String::from("done")),
                parent_run_id: None,
                replayed_records: 0,
                paused_at_seq: None,
                record_count: 4,
            },
            RunInfo {
                id: RunId::from_raw(2),
                launch: Launch {
                    prompt: String::from("b.md"),
                    args: String::from("{\"k\":\"secret-tok-99\"}"),
                    model: Some(String::from("gpt-5")),
                },
                started_at: Timestamp::from_unix_millis(3_000),
                ended_at: None,
                status: RunStatus::Paused,
                result: None,
                parent_run_id: Some(RunId::from_raw(1)),
                replayed_records: 2,
                paused_at_seq: Some(2),
                record_count: 5,
            },
        ];

        let text_out = text::render_runs_text(&runs, &redactor);
        assert!(text_out.contains("run 1  completed  records=4  prompt=a.md"));
        assert!(
            text_out.contains(
                "run 2  paused     records=5  parent=1  replayed=2  paused_at=2  prompt=b.md  model=gpt-5"
            )
        );

        let json_out = json::render_runs_json(&runs, &redactor);
        assert!(!json_out.contains("secret-tok-99"));
        let parsed: Value = serde_json::from_str(&json_out).unwrap();
        assert_eq!(parsed[0]["ended_at_ms"], json!(2_000));
        assert_eq!(parsed[1]["parent_run_id"], json!(1));
        assert_eq!(parsed[1]["args"], json!("{\"k\":\"[REDACTED]\"}"));
    }

    #[test]
    fn renders_inspect_summary_and_detailed_views_in_text_and_json() {
        let fx = sample_fixture();
        let redactor = Redactor::new([String::from("top-secret-42")]);
        let view = InspectView {
            info: &fx.info,
            stored_records: &fx.records,
            timeline: &fx.timeline,
            usage: &fx.usage,
            diff_base: Some((RunId::from_raw(1), &fx.base_usage)),
            files: &fx.files,
            dumped: Some(&fx.dumped),
        };

        let mut summary_args = base_inspect_args();
        let summary_view = InspectView {
            diff_base: None,
            dumped: None,
            ..view
        };
        let summary_text = text::render_inspect_text(&summary_args, &summary_view, &redactor);
        assert!(!summary_text.contains("top-secret-42"), "{summary_text}");
        assert!(
            summary_text.contains("section=\"(preamble)\""),
            "{summary_text}"
        );
        assert!(
            summary_text.contains("store/0/note.md (17 bytes)"),
            "{summary_text}"
        );
        assert!(
            summary_text.contains("vfs/raw.bin (2 bytes)"),
            "{summary_text}"
        );

        summary_args.json = true;
        let idx_doc: Value = serde_json::from_str(
            &json::render_inspect_json(&summary_args, &summary_view, &redactor).unwrap(),
        )
        .unwrap();
        assert_eq!(idx_doc["store_index"]["0"]["note.md"], json!(17));
        assert_eq!(idx_doc["vfs_index"]["raw.bin"], json!(2));

        let full_args = InspectArgs {
            usage: true,
            top: NonZeroUsize::new(1),
            diff: Some(RunId::from_raw(1)),
            events: true,
            effects: true,
            store: true,
            vfs: true,
            at: Some(2),
            json: false,
            ..base_inspect_args()
        };
        let full_text = text::render_inspect_text(&full_args, &view, &redactor);
        assert!(!full_text.contains("top-secret-42"), "{full_text}");
        assert!(full_text.contains("1 replayed, 1 live"), "{full_text}");
        assert!(full_text.contains("diff vs run 1:"), "{full_text}");
        assert!(full_text.contains("<binary 2 bytes>"), "{full_text}");
        assert!(full_text.contains("uncached_in=700"), "{full_text}");
        assert!(full_text.contains("dumped: 1 files to snap"), "{full_text}");

        let json_args = InspectArgs {
            json: true,
            ..full_args
        };
        let doc: Value =
            serde_json::from_str(&json::render_inspect_json(&json_args, &view, &redactor).unwrap())
                .unwrap();
        assert_eq!(doc["usage"]["calls"].as_array().unwrap().len(), 2);
        assert_eq!(doc["usage"]["top_calls"].as_array().unwrap().len(), 1);
        assert_eq!(doc["diff"]["base_run_id"], json!(1));
        assert_eq!(doc["diff"]["totals"]["calls_delta"], json!(1));
        assert_eq!(
            doc["effects"][0]["metrics"]["usage"]["prompt_tokens"],
            json!(1_000)
        );
        assert_eq!(
            doc["stores"]["0"]["note.md"]["text"],
            json!("val=[REDACTED]")
        );
        assert_eq!(doc["vfs"]["raw.bin"]["binary"], json!(true));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn handles_missing_and_empty_journals_and_exports_files_async() {
        let temp = TempDir::new().unwrap();
        let redactor = Redactor::default();
        let missing_path = temp.path().join("missing.db");

        let runs_text = run_list(
            &RunsArgs {
                journal: Some(missing_path.clone()),
                json: false,
                error_format: ErrorFormat::Text,
            },
            &redactor,
        )
        .await
        .unwrap();
        assert!(runs_text.starts_with("no runs recorded in "));

        let runs_json = run_list(
            &RunsArgs {
                journal: Some(missing_path.clone()),
                json: true,
                error_format: ErrorFormat::Text,
            },
            &redactor,
        )
        .await
        .unwrap();
        assert_eq!(runs_json, "[]");

        let not_found = run_inspect(
            &InspectArgs {
                journal: Some(missing_path),
                ..base_inspect_args()
            },
            &redactor,
        )
        .await
        .unwrap_err();
        assert_eq!(not_found.exit_kind(), ExitKind::UsageOrCheck);
        assert_eq!(not_found.code(), "journal.not_found");

        let empty_db = temp.path().join("empty.db");
        let opened = Journal::open(&empty_db).await.unwrap();
        drop(opened);

        let unknown_err = run_inspect(
            &InspectArgs {
                journal: Some(empty_db),
                ..base_inspect_args()
            },
            &redactor,
        )
        .await
        .unwrap_err();
        assert_eq!(unknown_err.exit_kind(), ExitKind::Runtime);
        assert_eq!(unknown_err.code(), "journal.read_failed");

        let fx = sample_fixture();
        let dump_dir = temp.path().join("exported");
        let (_, dumped) = export_if_requested(fx.files, Some(&dump_dir))
            .await
            .unwrap();
        let (dir_out, rel_files) = dumped.expect("exported files");
        assert_eq!(dir_out, dump_dir);
        assert_eq!(rel_files.len(), 2);
        assert_eq!(
            fs::read_to_string(dump_dir.join("store").join("0").join("note.md")).unwrap(),
            "val=top-secret-42"
        );
    }

    fn base_inspect_args() -> InspectArgs {
        InspectArgs {
            run_id: RunId::from_raw(2),
            journal: None,
            usage: false,
            top: None,
            diff: None,
            events: false,
            effects: false,
            store: false,
            vfs: false,
            archive: InspectArchiveArgs::default(),
            at: None,
            task_id: None,
            json: false,
            error_format: ErrorFormat::Text,
        }
    }

    fn sample_call(
        seq: usize,
        section: &str,
        prompt_tokens: u32,
        cached_tokens: u32,
        completion_tokens: u32,
        e2e_ms: Option<f64>,
    ) -> CallUsage {
        CallUsage {
            seq,
            effect_id: Some(1),
            task_id: String::from("0"),
            section: String::from(section),
            model: Some(String::from("gpt-5")),
            prompt_tokens,
            cached_tokens,
            uncached_prompt_tokens: prompt_tokens.saturating_sub(cached_tokens),
            completion_tokens,
            reasoning_tokens: 0,
            total_tokens: prompt_tokens + completion_tokens,
            e2e_ms,
            ttft_ms: Some(120.0),
        }
    }

    fn sample_section(name: &str, calls: u64) -> SectionUsage {
        SectionUsage {
            section: String::from(name),
            tasks: 1,
            spans: 1,
            tool_calls: 1,
            usage: TokenTotals {
                calls,
                prompt_tokens: 1_000,
                cached_tokens: 300,
                uncached_prompt_tokens: 700,
                completion_tokens: 200,
                reasoning_tokens: 50,
                total_tokens: 1_200,
                model_ms: 1_500.0,
                max_call_ms: 1_500.0,
                ..TokenTotals::default()
            },
        }
    }

    fn sample_records() -> Vec<StoredRecord> {
        vec![
            StoredRecord {
                record: Record {
                    task_id: String::from("0"),
                    task_seq: 0,
                    kind: RecordKind::Event,
                    effect_id: None,
                    payload: json!({ "kind": "section_started", "section": "" }),
                },
                answer: None,
            },
            StoredRecord {
                record: Record {
                    task_id: String::from("0"),
                    task_seq: 1,
                    kind: RecordKind::Answer,
                    effect_id: Some(1),
                    payload: json!({ "Chat": { "Ok": { "model": "gpt-5" } } }),
                },
                answer: Some(json!({
                    "Ok": {
                        "model": "gpt-5",
                        "metrics": {
                            "usage": {
                                "prompt_tokens": 1_000,
                                "cached_tokens": 300,
                                "completion_tokens": 200,
                                "reasoning_tokens": 50,
                                "total_tokens": 1_200
                            },
                            "client": { "e2e_ms": 1_500.0 }
                        }
                    }
                })),
            },
        ]
    }

    fn sample_fixture() -> SampleFixture {
        let info = RunInfo {
            id: RunId::from_raw(2),
            launch: Launch {
                prompt: String::from("pipe.md"),
                args: String::from("{}"),
                model: Some(String::from("gpt-5")),
            },
            started_at: Timestamp::from_unix_millis(1_000),
            ended_at: Some(Timestamp::from_unix_millis(4_000)),
            status: RunStatus::Completed,
            result: Some(String::from("ok: top-secret-42\ndone")),
            parent_run_id: Some(RunId::from_raw(1)),
            replayed_records: 1,
            paused_at_seq: None,
            record_count: 2,
        };
        let timeline = vec![SectionSpan {
            task_id: String::from("0"),
            section: String::new(),
            start_seq: 0,
            end_seq: None,
            model_rounds: 1,
            tool_calls: 1,
            store_writes: 1,
        }];
        let sec = sample_section("", 2);
        let usage = RunUsageReport {
            tasks: 1,
            totals: sec.usage.clone(),
            tool_calls: 1,
            replayed_calls: 1,
            live_calls: 1,
            sections: vec![sec],
            calls: vec![
                sample_call(0, "", 500, 100, 100, Some(700.0)),
                sample_call(1, "Synth", 500, 200, 100, Some(800.0)),
            ],
        };
        let base_sec = sample_section("", 1);
        let base_usage = RunUsageReport {
            tasks: 1,
            totals: base_sec.usage.clone(),
            tool_calls: 0,
            replayed_calls: 0,
            live_calls: 1,
            sections: vec![base_sec],
            calls: Vec::new(),
        };
        let mut chain_files = BTreeMap::new();
        chain_files.insert(String::from("note.md"), b"val=top-secret-42".to_vec());
        let mut stores = BTreeMap::new();
        stores.insert(String::from("0"), chain_files);
        let mut vfs = BTreeMap::new();
        vfs.insert(String::from("raw.bin"), vec![0xff, 0x00]);
        let files = MaterializedFiles { stores, vfs };
        let dumped = (
            PathBuf::from("snap"),
            vec![PathBuf::from("store/0/note.md")],
        );

        SampleFixture {
            info,
            records: sample_records(),
            timeline,
            usage,
            base_usage,
            files,
            dumped,
        }
    }
}
