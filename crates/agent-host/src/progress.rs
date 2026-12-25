//! External run cancellation (`RunCancel`) and live progress telemetry
//! (`RunProgress`, `ProgressSnapshot`) shared by CLI and daemon hosts.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use runvil::event::Event;
use runvil::harness::{Record, RecordKind, RunId, RunMeta, RunRecorder, StopAt};
use runvil::{BoxFuture, Error};
use runvil_journal::RecordObserver;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::{Notify, watch};

use crate::redact::Redactor;

const MAX_RECENT_LOGS: usize = 10;
const MAX_LOG_CHARS: usize = 240;
const MAX_INFERENCE_FAILURES: usize = 16;

/// Cloneable external cancellation handle passed to [`crate::execute_shared`].
#[derive(Clone)]
pub struct RunCancel {
    tx: Arc<watch::Sender<bool>>,
    rx: watch::Receiver<bool>,
}

impl fmt::Debug for RunCancel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunCancel")
            .field("canceled", &self.is_canceled())
            .finish()
    }
}

impl Default for RunCancel {
    fn default() -> Self {
        Self::new()
    }
}

impl RunCancel {
    /// Creates an uncanceled [`RunCancel`] token.
    #[must_use]
    pub fn new() -> Self {
        let (tx, rx) = watch::channel(false);
        Self {
            tx: Arc::new(tx),
            rx,
        }
    }

    /// Triggers cancellation for every clone sharing this handle.
    pub fn cancel(&self) {
        let _ = self.tx.send(true);
    }

    /// Returns `true` if [`Self::cancel`] has been called.
    #[must_use]
    pub fn is_canceled(&self) -> bool {
        *self.rx.borrow()
    }

    /// Order a short, synchronous swap against `cancel`. The read lock
    /// keeps cancellation from completing between the check and the swap.
    /// The closure must not block or call back into this token.
    pub(crate) fn while_active<T>(&self, swap: impl FnOnce() -> T) -> Result<T, Error> {
        let canceled = self.rx.borrow();
        if *canceled {
            return Err(Error::canceled());
        }
        Ok(swap())
    }

    /// Resolves once [`Self::cancel`] has been triggered.
    pub async fn canceled(&self) {
        let mut rx = self.rx.clone();
        if *rx.borrow_and_update() {
            return;
        }
        while rx.changed().await.is_ok() {
            if *rx.borrow() {
                return;
            }
        }
        std::future::pending::<()>().await;
    }
}

/// Point-in-time live telemetry for a running or completed prompt job.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ProgressSnapshot {
    /// Name of the currently executing prompt section, if known.
    pub current_section: Option<String>,
    /// Number of sections finished so far.
    pub completed_sections: u64,
    /// Number of completed model inference rounds.
    pub rounds: u64,
    /// Number of tool calls issued so far.
    pub tool_calls: u64,
    /// Cumulative prompt tokens reported by model completions.
    pub prompt_tokens: u64,
    /// Cumulative completion tokens reported by model completions.
    pub completion_tokens: u64,
    /// Cumulative cached prompt tokens reported by model completions.
    pub cached_tokens: u64,
    /// Most recent redacted log/milestone lines (capped at 10).
    pub recent_logs: Vec<String>,
    /// Strictly increasing update counter (suitable for MCP progress tokens).
    pub sequence: u64,
    /// Concise human-readable status line.
    pub last_message: String,
}

/// Sanitized summary of a route or model inference failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InferenceFailure {
    /// Execution stage (`"setup"`, `"catalog"`, or `"infer"`).
    pub op: String,
    /// Sanitized endpoint identifier when known (for example `openai-responses`).
    pub endpoint: Option<String>,
    /// Sanitized provider name when known.
    pub provider: Option<String>,
    /// Sanitized model identifier when safe to expose.
    pub model: Option<String>,
    /// Sanitized HTTP origin when safe to expose.
    pub origin: Option<String>,
    /// Machine-readable Runvil error code tag.
    pub code: String,
    /// Machine-readable failure reason fact when present.
    pub reason: Option<String>,
    /// Validated credential environment variable name for auth failures.
    pub credential_env: Option<String>,
}

struct ProgressState {
    snapshot: ProgressSnapshot,
    inference_failures: VecDeque<InferenceFailure>,
    inference_failures_truncated: bool,
    private_paths: Vec<String>,
}

struct ProgressInner {
    state: Mutex<ProgressState>,
    notify: Notify,
}

/// Thread-safe live progress tracker updated during [`crate::execute_shared`].
#[derive(Clone)]
pub struct RunProgress {
    inner: Arc<ProgressInner>,
    pub(crate) redactor: Option<Redactor>,
}

impl fmt::Debug for RunProgress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunProgress")
            .field("snapshot", &self.snapshot())
            .finish()
    }
}

impl Default for RunProgress {
    fn default() -> Self {
        Self::new()
    }
}

impl RunProgress {
    /// Creates an empty [`RunProgress`] tracker.
    #[must_use]
    pub fn new() -> Self {
        Self {
            redactor: None,
            inner: Arc::new(ProgressInner {
                state: Mutex::new(ProgressState {
                    snapshot: ProgressSnapshot::default(),
                    inference_failures: VecDeque::new(),
                    inference_failures_truncated: false,
                    private_paths: Vec::new(),
                }),
                notify: Notify::new(),
            }),
        }
    }

    /// Share the job's redaction rules while execution is active. Keep the
    /// original tracker for the completed job so it retains only telemetry.
    #[must_use]
    pub fn for_request(&self, request: &crate::RunRequest) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            redactor: Some(request.redactor()),
        }
    }

    /// Scrub job metadata again after lazy service activation.
    #[must_use]
    pub fn redact_label(&self, label: &str) -> String {
        self.redactor.as_ref().map_or_else(
            || label.to_owned(),
            |redactor| redactor.redact_str(label).into_owned(),
        )
    }

    /// Returns a cloned snapshot of the current telemetry state.
    #[must_use]
    pub fn snapshot(&self) -> ProgressSnapshot {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .snapshot
            .clone()
    }

    /// Returns bounded recent sanitized inference and route failures in order.
    #[must_use]
    pub fn inference_failures(&self) -> Vec<InferenceFailure> {
        let guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match &self.redactor {
            Some(redactor) => guard
                .inference_failures
                .iter()
                .map(|f| redact_inference_failure(f.clone(), redactor))
                .collect(),
            None => guard.inference_failures.iter().cloned().collect(),
        }
    }

    /// Returns `true` if older inference failure observations were evicted.
    #[must_use]
    pub fn inference_failures_truncated(&self) -> bool {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .inference_failures_truncated
    }

    /// Drains any recorded private endpoint base paths for ephemeral diagnostic redaction.
    #[must_use]
    pub fn take_private_paths(&self) -> Vec<String> {
        let mut guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut guard.private_paths)
    }

    pub(crate) fn record_private_path(&self, path: String) {
        let mut guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !guard.private_paths.contains(&path) {
            guard.private_paths.push(path);
        }
    }

    pub(crate) fn mark_inference_history_incomplete(&self) {
        let mut guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.inference_failures_truncated = true;
    }

    pub(crate) fn record_inference_failure(&self, failure: InferenceFailure) {
        let redactor = self.redactor.clone().unwrap_or_default();
        let failure = redact_inference_failure(failure, &redactor);
        let mut line = format!("inference_error[{}]: code={}", failure.op, failure.code);
        if let Some(provider) = &failure.provider {
            line.push_str(" provider=");
            line.push_str(provider);
        }
        if let Some(model) = &failure.model {
            line.push_str(" model=");
            line.push_str(model);
        }
        if let Some(origin) = &failure.origin {
            line.push_str(" origin=");
            line.push_str(origin);
        }
        let mut guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if guard.inference_failures.len() >= MAX_INFERENCE_FAILURES {
            guard.inference_failures.pop_front();
            guard.inference_failures_truncated = true;
        }
        guard.inference_failures.push_back(failure);
        push_log(&mut guard.snapshot, &line, &redactor);
        guard.snapshot.sequence = guard.snapshot.sequence.saturating_add(1);
        guard.snapshot.last_message = format_summary_line(&guard.snapshot);
        drop(guard);
        self.inner.notify.notify_waiters();
    }

    /// Waits until [`ProgressSnapshot::sequence`] advances past `after_seq`.
    pub async fn wait_after(&self, after_seq: u64) -> ProgressSnapshot {
        loop {
            let notified = self.inner.notify.notified();
            let snap = self.snapshot();
            if snap.sequence > after_seq {
                return snap;
            }
            notified.await;
        }
    }

    /// Records a custom milestone message (such as `"starting"` or `"done"`).
    pub fn note(&self, message: impl Into<String>) {
        let mut guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.snapshot.sequence = guard.snapshot.sequence.saturating_add(1);
        guard.snapshot.last_message = message.into();
        drop(guard);
        self.inner.notify.notify_waiters();
    }

    pub(crate) fn observe_record(
        &self,
        record: &Record,
        event: Option<&Event>,
        redactor: &Redactor,
    ) {
        let mut guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut changed = false;

        match record.kind {
            RecordKind::Event => {
                if let Some(ev) = event {
                    changed |= apply_typed_event(&mut guard.snapshot, ev, redactor);
                } else {
                    changed |= apply_payload_event(&mut guard.snapshot, &record.payload, redactor);
                }
            }
            RecordKind::Effect => {
                if record.payload.get("ToolCall").is_some() {
                    guard.snapshot.tool_calls = guard.snapshot.tool_calls.saturating_add(1);
                    changed = true;
                }
            }
            RecordKind::Answer => {
                if let Some(chat) = record.payload.get("Chat") {
                    guard.snapshot.rounds = guard.snapshot.rounds.saturating_add(1);
                    accumulate_chat_tokens(&mut guard.snapshot, chat);
                    changed = true;
                }
            }
        }

        if changed {
            guard.snapshot.sequence = guard.snapshot.sequence.saturating_add(1);
            guard.snapshot.last_message = format_summary_line(&guard.snapshot);
            drop(guard);
            self.inner.notify.notify_waiters();
        }
    }
}

fn redact_inference_failure(
    mut failure: InferenceFailure,
    redactor: &Redactor,
) -> InferenceFailure {
    failure.endpoint = failure
        .endpoint
        .map(|s| redactor.redact_str(&s).into_owned());
    failure.provider = failure
        .provider
        .map(|s| redactor.redact_str(&s).into_owned());
    failure.model = failure.model.map(|s| redactor.redact_str(&s).into_owned());
    failure.origin = failure.origin.map(|s| redactor.redact_str(&s).into_owned());
    failure.credential_env = failure
        .credential_env
        .map(|s| redactor.redact_str(&s).into_owned());
    failure
}

fn apply_typed_event(snap: &mut ProgressSnapshot, event: &Event, redactor: &Redactor) -> bool {
    let serialized = serde_json::to_value(event).unwrap_or(Value::Null);
    apply_payload_event(snap, &serialized, redactor)
}

fn apply_payload_event(snap: &mut ProgressSnapshot, payload: &Value, redactor: &Redactor) -> bool {
    let Some(kind) = payload.get("kind").and_then(Value::as_str) else {
        return false;
    };
    match kind {
        "section_started" => {
            if let Some(name) = payload.get("section").and_then(Value::as_str) {
                snap.current_section = Some(redactor.redact_str(name).into_owned());
                push_log(snap, &format!("section started: {name}"), redactor);
                return true;
            }
            false
        }
        "section_succeeded" | "section_ended" => {
            snap.completed_sections = snap.completed_sections.saturating_add(1);
            true
        }
        "lua" | "log" => {
            if let Some(msg) = payload
                .get("message")
                .or_else(|| payload.get("text"))
                .and_then(Value::as_str)
            {
                push_log(snap, msg, redactor);
                return true;
            }
            false
        }
        "tool_call_failed" | "model_turn_failed" | "run_failed" => {
            let msg = payload
                .get("message")
                .or_else(|| payload.get("error").and_then(|e| e.get("message")))
                .and_then(Value::as_str)
                .unwrap_or(kind);
            push_log(snap, &format!("{kind}: {msg}"), redactor);
            true
        }
        _ => false,
    }
}

fn accumulate_chat_tokens(snap: &mut ProgressSnapshot, chat: &Value) {
    let usage = chat
        .get("Ok")
        .and_then(|ok| ok.get("metrics"))
        .and_then(|m| m.get("usage"))
        .or_else(|| chat.get("usage"));
    let Some(usage) = usage else {
        return;
    };
    if let Some(pt) = usage.get("prompt_tokens").and_then(Value::as_u64) {
        snap.prompt_tokens = snap.prompt_tokens.saturating_add(pt);
    }
    if let Some(ct) = usage.get("completion_tokens").and_then(Value::as_u64) {
        snap.completion_tokens = snap.completion_tokens.saturating_add(ct);
    }
    if let Some(cached) = usage.get("cached_tokens").and_then(Value::as_u64) {
        snap.cached_tokens = snap.cached_tokens.saturating_add(cached);
    }
}

fn push_log(snap: &mut ProgressSnapshot, raw: &str, redactor: &Redactor) {
    let clean = redactor.redact_str(raw);
    let truncated: String = clean.chars().take(MAX_LOG_CHARS).collect();
    if snap.recent_logs.len() >= MAX_RECENT_LOGS {
        snap.recent_logs.remove(0);
    }
    snap.recent_logs.push(truncated);
}

fn format_summary_line(snap: &ProgressSnapshot) -> String {
    let section = snap.current_section.as_deref().unwrap_or("running");
    format!(
        "{section} (sections={}, rounds={}, tools={}, tokens={}+{})",
        snap.completed_sections,
        snap.rounds,
        snap.tool_calls,
        snap.prompt_tokens,
        snap.completion_tokens
    )
}

/// [`RunRecorder`] decorator forwarding records to an inner recorder and
/// updating [`RunProgress`] live.
pub(crate) struct ProgressRecorder {
    inner: Arc<dyn RunRecorder>,
    progress: RunProgress,
    redactor: Redactor,
}

impl fmt::Debug for ProgressRecorder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProgressRecorder").finish_non_exhaustive()
    }
}

impl ProgressRecorder {
    pub(crate) fn new(
        inner: Arc<dyn RunRecorder>,
        progress: RunProgress,
        redactor: Redactor,
    ) -> Self {
        Self {
            inner,
            progress,
            redactor,
        }
    }
}

impl RunRecorder for ProgressRecorder {
    fn begin_run(&self, meta: RunMeta) -> BoxFuture<'_, Result<RunId, Error>> {
        self.progress.note("run started");
        self.inner.begin_run(meta)
    }

    fn append(&self, run: RunId, record: Record) -> BoxFuture<'_, Result<(), Error>> {
        self.progress.observe_record(&record, None, &self.redactor);
        self.inner.append(run, record)
    }

    fn append_event<'a>(
        &'a self,
        run: RunId,
        record: Record,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), Error>> {
        self.progress
            .observe_record(&record, Some(event), &self.redactor);
        self.inner.append_event(run, record, event)
    }

    fn record_stop(&self, run: RunId, stop: StopAt) -> BoxFuture<'_, Result<(), Error>> {
        self.inner.record_stop(run, stop)
    }

    fn end_run(
        &self,
        run: RunId,
        result: Result<String, Error>,
    ) -> BoxFuture<'_, Result<(), Error>> {
        self.inner.end_run(run, result)
    }
}

/// [`RecordObserver`] fanning out journal events to an optional secondary
/// observer (e.g. `TraceRecorder`) and a [`RunProgress`] handle.
pub(crate) struct ProgressObserver {
    secondary: Option<Arc<dyn RecordObserver>>,
    progress: RunProgress,
    redactor: Redactor,
}

impl ProgressObserver {
    pub(crate) fn new(
        secondary: Option<Arc<dyn RecordObserver>>,
        progress: RunProgress,
        redactor: Redactor,
    ) -> Self {
        Self {
            secondary,
            progress,
            redactor,
        }
    }
}

impl RecordObserver for ProgressObserver {
    fn on_run_start(&self, run: RunId, meta: &RunMeta) {
        self.progress.note("run started");
        if let Some(ref obs) = self.secondary {
            obs.on_run_start(run, meta);
        }
    }

    fn on_record(
        &self,
        run: RunId,
        seq: u64,
        record: &Record,
        event: Option<&Event>,
        replayed: bool,
    ) {
        if replayed {
            // Replayed Chat.Err answers bypass live broker hooks; mark history
            // incomplete so a rethrown replay error cannot inherit a live route.
            if record.kind == RecordKind::Answer
                && record
                    .payload
                    .get("Chat")
                    .and_then(|c| c.get("Err"))
                    .is_some()
            {
                self.progress.mark_inference_history_incomplete();
            }
        } else {
            self.progress.observe_record(record, event, &self.redactor);
        }
        if let Some(ref obs) = self.secondary {
            obs.on_record(run, seq, record, event, replayed);
        }
    }

    fn on_run_end(&self, run: RunId, result: &Result<String, Error>) {
        if let Some(ref obs) = self.secondary {
            obs.on_run_end(run, result);
        }
    }
}
