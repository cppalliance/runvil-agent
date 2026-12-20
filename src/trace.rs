use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use harness_client::TokioTimer;
use runvil::event::Event;
use runvil::harness::{
    PluginSource, Record, RecordKind, RunId, RunMeta, RunRecorder, StopAt, Timer,
    make_recorder_error,
};
use runvil::{BoxFuture, Error, Timestamp};
use runvil_journal::RecordObserver;
use serde_json::{Map, Value, json};

use crate::cli::TraceTarget;
use crate::diagnostics::{Diagnostic, EXIT_RUNTIME};
use crate::redact::Redactor;

pub struct TraceRunHeader {
    pub prompt: String,
    pub gateway_url: Option<String>,
    pub offline: bool,
    pub plugins: Vec<String>,
}

pub struct TraceRecorder {
    redactor: Redactor,
    header: TraceRunHeader,
    state: Mutex<TraceState>,
}

#[derive(Default)]
pub struct NoopRecorder {
    next_id: AtomicI64,
}

enum TraceSink {
    Stderr,
    File(File),
}

struct TraceState {
    sink: TraceSink,
    seq: u64,
    next_run_id: i64,
    active_run_id: Option<RunId>,
    ended: bool,
}

impl TraceRecorder {
    pub fn open(
        target: &TraceTarget,
        redactor: Redactor,
        header: TraceRunHeader,
    ) -> Result<Self, Diagnostic> {
        let sink = match target {
            TraceTarget::Stderr => TraceSink::Stderr,
            TraceTarget::File(path) => {
                if let Some(parent) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
                    fs::create_dir_all(parent).map_err(|error| {
                        Diagnostic::new(
                            EXIT_RUNTIME,
                            "trace.io_error",
                            format!("cannot create trace directory {parent:?}: {error}"),
                            format!(
                                "Verify write permissions for trace directory {parent:?} or pass `--trace -` to stream to stderr."
                            ),
                        )
                    })?;
                }
                let file = OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .open(path)
                    .map_err(|error| {
                        Diagnostic::new(
                            EXIT_RUNTIME,
                            "trace.io_error",
                            format!("cannot open trace file {path:?}: {error}"),
                            format!(
                                "Verify the `--trace` path {path:?} is writable or pass `--trace -` to stream to stderr."
                            ),
                        )
                    })?;
                TraceSink::File(file)
            }
        };

        Ok(Self {
            redactor,
            header,
            state: Mutex::new(TraceState {
                sink,
                seq: 0,
                next_run_id: 1,
                active_run_id: None,
                ended: false,
            }),
        })
    }

    pub fn emit_plugin_loaded(
        &self,
        name: &str,
        version: &str,
        source: &PluginSource,
    ) -> Result<(), Diagnostic> {
        let source_value = match source {
            PluginSource::Library(path) => Value::String(path.to_string_lossy().into_owned()),
            PluginSource::Linked => Value::String(String::from("linked")),
            _ => Value::String(String::from("unknown")),
        };
        let payload = json!({
            "name": name,
            "version": version,
            "source": source_value,
        });
        self.write_host_event("plugin_loaded", payload)
            .map_err(|error| {
                Diagnostic::new(
                    EXIT_RUNTIME,
                    "trace.io_error",
                    format!("failed to write trace record: {error}"),
                    "Verify available disk space and permissions for the `--trace` destination.",
                )
            })
    }

    pub fn emit_prompt_parsed(
        &self,
        file: &str,
        name: &str,
        included_count: usize,
    ) -> Result<(), Diagnostic> {
        let payload = json!({
            "file": file,
            "name": name,
            "included_prompts": included_count,
        });
        self.write_host_event("prompt_parsed", payload)
            .map_err(|error| {
                Diagnostic::new(
                    EXIT_RUNTIME,
                    "trace.io_error",
                    format!("failed to write trace record: {error}"),
                    "Verify available disk space and permissions for the `--trace` destination.",
                )
            })
    }

    pub fn emit_forced_cancel(&self, reason: &str) {
        let mut state = self.lock();
        if state.ended {
            return;
        }
        state.ended = true;
        let run_id = state.active_run_id.map(RunId::get);
        let payload = json!({
            "status": "canceled",
            "reason": reason,
        });
        let _ = write_entry(
            &mut state,
            &self.redactor,
            TokioTimer.now(),
            run_id,
            "run_end",
            None,
            None,
            None,
            payload,
        );
    }

    fn write_host_event(&self, kind: &str, payload: Value) -> io::Result<()> {
        let mut state = self.lock();
        let run_id = state.active_run_id.map(RunId::get);
        write_entry(
            &mut state,
            &self.redactor,
            TokioTimer.now(),
            run_id,
            kind,
            None,
            None,
            None,
            payload,
        )
    }

    fn lock(&self) -> MutexGuard<'_, TraceState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl RunRecorder for TraceRecorder {
    fn begin_run(&self, meta: RunMeta) -> BoxFuture<'_, Result<RunId, Error>> {
        Box::pin(async move {
            let mut state = self.lock();
            let id = RunId::from_raw(state.next_run_id);
            state.next_run_id += 1;
            state.active_run_id = Some(id);
            state.ended = false;

            let payload = json!({
                "prompt": self.header.prompt,
                "gateway_url": self.header.gateway_url,
                "offline": self.header.offline,
                "plugins": self.header.plugins,
            });
            write_entry(
                &mut state,
                &self.redactor,
                meta.started_at,
                Some(id.get()),
                "run_start",
                None,
                None,
                None,
                payload,
            )
            .map_err(make_recorder_error)?;
            Ok(id)
        })
    }

    fn append(&self, run: RunId, record: Record) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            let kind = classify_record_kind(&record);
            let mut state = self.lock();
            write_entry(
                &mut state,
                &self.redactor,
                TokioTimer.now(),
                Some(run.get()),
                kind,
                Some(&record.task_id),
                Some(record.task_seq),
                record.effect_id,
                record.payload,
            )
            .map_err(make_recorder_error)
        })
    }

    fn append_event<'a>(
        &'a self,
        run: RunId,
        record: Record,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async move {
            let kind = classify_event_kind(event);
            let mut state = self.lock();
            write_entry(
                &mut state,
                &self.redactor,
                TokioTimer.now(),
                Some(run.get()),
                kind,
                Some(&record.task_id),
                Some(record.task_seq),
                record.effect_id,
                record.payload,
            )
            .map_err(make_recorder_error)
        })
    }

    fn record_stop(&self, run: RunId, stop: StopAt) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            let mut state = self.lock();
            let payload = json!({
                "after": stop.after,
                "check": stop.check,
                "at": stop.at.as_str(),
                "reached": stop.reached,
            });
            write_entry(
                &mut state,
                &self.redactor,
                TokioTimer.now(),
                Some(run.get()),
                "stop_note",
                None,
                None,
                None,
                payload,
            )
            .map_err(make_recorder_error)
        })
    }

    fn end_run(
        &self,
        run: RunId,
        result: Result<String, Error>,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            let mut state = self.lock();
            state.ended = true;
            let payload = match result {
                Ok(output) => json!({
                    "status": "succeeded",
                    "output_bytes": output.len(),
                }),
                Err(error) if error.is_canceled() => json!({
                    "status": "canceled",
                    "code": error.code.tag(),
                    "message": error.message,
                }),
                Err(error) => json!({
                    "status": "failed",
                    "code": error.code.tag(),
                    "message": error.message,
                }),
            };
            write_entry(
                &mut state,
                &self.redactor,
                TokioTimer.now(),
                Some(run.get()),
                "run_end",
                None,
                None,
                None,
                payload,
            )
            .map_err(make_recorder_error)
        })
    }
}

impl RecordObserver for TraceRecorder {
    fn on_run_start(&self, run: RunId, meta: &RunMeta) {
        let mut state = self.lock();
        state.active_run_id = Some(run);
        state.ended = false;
        let payload = json!({
            "prompt": self.header.prompt,
            "gateway_url": self.header.gateway_url,
            "offline": self.header.offline,
            "plugins": self.header.plugins,
        });
        let _ = write_entry(
            &mut state,
            &self.redactor,
            meta.started_at,
            Some(run.get()),
            "run_start",
            None,
            None,
            None,
            payload,
        );
    }

    fn on_record(
        &self,
        run: RunId,
        _seq: u64,
        record: &Record,
        event: Option<&Event>,
        replayed: bool,
    ) {
        let kind = match event {
            Some(ev) => classify_event_kind(ev),
            None => classify_record_kind(record),
        };
        let payload = if replayed {
            json!({
                "replayed": true,
                "record": record.payload,
            })
        } else {
            record.payload.clone()
        };
        let mut state = self.lock();
        let _ = write_entry(
            &mut state,
            &self.redactor,
            TokioTimer.now(),
            Some(run.get()),
            kind,
            Some(&record.task_id),
            Some(record.task_seq),
            record.effect_id,
            payload,
        );
    }

    fn on_run_end(&self, run: RunId, result: &Result<String, Error>) {
        let mut state = self.lock();
        state.ended = true;
        let payload = match result {
            Ok(output) => json!({
                "status": "succeeded",
                "output_bytes": output.len(),
            }),
            Err(error) if error.is_canceled() => json!({
                "status": "canceled",
                "code": error.code.tag(),
                "message": error.message,
            }),
            Err(error) => json!({
                "status": "failed",
                "code": error.code.tag(),
                "message": error.message,
            }),
        };
        let _ = write_entry(
            &mut state,
            &self.redactor,
            TokioTimer.now(),
            Some(run.get()),
            "run_end",
            None,
            None,
            None,
            payload,
        );
    }
}

impl NoopRecorder {
    pub fn new() -> Self {
        Self {
            next_id: AtomicI64::new(1),
        }
    }
}

impl RunRecorder for NoopRecorder {
    fn begin_run(&self, _meta: RunMeta) -> BoxFuture<'_, Result<RunId, Error>> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        Box::pin(std::future::ready(Ok(RunId::from_raw(id))))
    }

    fn append(&self, _run: RunId, _record: Record) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(std::future::ready(Ok(())))
    }

    fn end_run(
        &self,
        _run: RunId,
        _result: Result<String, Error>,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(std::future::ready(Ok(())))
    }
}

fn classify_record_kind(record: &Record) -> &'static str {
    match record.kind {
        RecordKind::Effect => {
            if record.payload.get("Chat").is_some() {
                "model_request"
            } else if record.payload.get("ToolCall").is_some() {
                "tool_call"
            } else {
                "effect"
            }
        }
        RecordKind::Answer => {
            if record.payload.get("Chat").is_some() {
                "model_response"
            } else if record.payload.get("ToolCall").is_some() {
                "tool_result"
            } else {
                "answer"
            }
        }
        RecordKind::Event => "event",
    }
}

fn classify_event_kind(event: &Event) -> &'static str {
    match event {
        Event::LuaChunkStarted { .. }
        | Event::LuaChunkSucceeded { .. }
        | Event::LuaChunkFailed { .. }
        | Event::Lua { .. } => "lua_step",
        Event::RunFailed { .. }
        | Event::ModelTurnFailed { .. }
        | Event::ToolCallFailed { .. }
        | Event::LuaLibraryLoadFailed { .. } => "error",
        _ => "event",
    }
}

#[allow(clippy::too_many_arguments)]
fn write_entry(
    state: &mut TraceState,
    redactor: &Redactor,
    timestamp: Timestamp,
    run_id: Option<i64>,
    kind: &str,
    task: Option<&str>,
    task_seq: Option<u32>,
    effect: Option<u64>,
    payload: Value,
) -> io::Result<()> {
    state.seq += 1;
    let mut entry = Map::new();
    entry.insert(String::from("seq"), Value::from(state.seq));
    entry.insert(String::from("ts"), Value::String(timestamp.to_rfc3339()));
    entry.insert(
        String::from("run_id"),
        run_id.map_or(Value::Null, Value::from),
    );
    entry.insert(String::from("kind"), Value::String(String::from(kind)));
    if let Some(task) = task {
        entry.insert(String::from("task"), Value::String(task.to_owned()));
    }
    if let Some(task_seq) = task_seq {
        entry.insert(String::from("task_seq"), Value::from(task_seq));
    }
    if let Some(effect) = effect {
        entry.insert(String::from("effect"), Value::from(effect));
    }
    entry.insert(String::from("payload"), payload);

    let redacted = redactor.redact_json(&Value::Object(entry));
    let mut line = serde_json::to_string(&redacted)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    line = redactor.redact_str(&line);
    line.push('\n');

    match &mut state.sink {
        TraceSink::Stderr => {
            let mut stderr = io::stderr().lock();
            stderr.write_all(line.as_bytes())?;
            stderr.flush()
        }
        TraceSink::File(file) => {
            file.write_all(line.as_bytes())?;
            file.flush()
        }
    }
}
