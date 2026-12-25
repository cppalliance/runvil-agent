//! Detached multi-hour job registry backing `runvil_run`, `runvil_replay`,
//! `runvil_step`, `runvil_continue`, `runvil_inspect`, `runvil_cancel`, and
//! MCP `tasks/*`.

use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use agent_host::{
    Diagnostic, ExitKind, HostFailure, InferenceFailure, ProgressSnapshot, RunCancel, RunOutcome,
    RunProgress, RunRequest, SharedRuntime, execute_shared, redact_error_secrets,
    sanitize_selector,
};
use runvil::{Error, ErrorCode, ErrorFact};
use runvil_journal::ForkPoint;
use serde_json::{Map, Value, json};
use tokio::sync::{Notify, Semaphore, mpsc};

use crate::protocol::MAX_ERROR_TEXT_CHARS;

const MAX_RETAINED_COMPLETED: usize = 256;
const COMPLETED_RETENTION: Duration = Duration::from_hours(24);
const DEFAULT_WORKER_CONCURRENCY: usize = 16;
const PROGRESS_EMIT_MIN_GAP: Duration = Duration::from_secs(2);

/// Progress notification pushed onto an active SSE response stream when the
/// client supplied `_meta.progressToken`.
#[derive(Debug, Clone)]
pub(crate) struct ProgressFrame {
    pub(crate) progress: u64,
    pub(crate) message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JobState {
    Running,
    Completed,
    Paused,
    Failed,
    Canceled,
}

impl JobState {
    #[must_use]
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Paused => "paused",
            Self::Failed => "failed",
            Self::Canceled => "canceled",
        }
    }

    #[must_use]
    pub(crate) const fn mcp_task_status(self) -> &'static str {
        match self {
            Self::Running => "working",
            Self::Completed | Self::Paused => "completed",
            Self::Failed => "failed",
            Self::Canceled => "cancelled",
        }
    }

    #[must_use]
    pub(crate) const fn is_terminal(self) -> bool {
        !matches!(self, Self::Running)
    }
}

pub(crate) struct JobSpec {
    pub(crate) label: String,
    pub(crate) journal_path: Option<String>,
    pub(crate) no_journal_note: Option<String>,
    pub(crate) no_keyring: bool,
}

struct JobRecord {
    id: String,
    label: String,
    journal_path: Option<String>,
    no_journal_note: Option<String>,
    state: JobState,
    started_at: Instant,
    finished_at: Option<Instant>,
    cancel: RunCancel,
    progress: RunProgress,
    done_notify: Arc<Notify>,
    payload: Option<Value>,
    is_error: bool,
}

impl JobRecord {
    fn journal_label(&self) -> Option<String> {
        self.journal_path
            .as_deref()
            .map(|path| self.progress.redact_label(path))
    }

    fn finish_progress(&mut self, telemetry: RunProgress) {
        self.label = self.progress.redact_label(&self.label);
        self.journal_path = self.journal_label();
        self.progress = telemetry;
    }

    fn snapshot_json(&self) -> Value {
        let elapsed_secs = self
            .finished_at
            .unwrap_or_else(Instant::now)
            .saturating_duration_since(self.started_at)
            .as_secs();
        let snap: ProgressSnapshot = self.progress.snapshot();
        let mut obj = Map::new();
        obj.insert(String::from("job_id"), Value::String(self.id.clone()));
        obj.insert(
            String::from("status"),
            Value::String(String::from(self.state.as_str())),
        );
        obj.insert(
            String::from("prompt"),
            Value::String(self.progress.redact_label(&self.label)),
        );
        obj.insert(String::from("elapsed_secs"), Value::from(elapsed_secs));
        if let Some(jp) = self.journal_label() {
            obj.insert(String::from("journal"), Value::String(jp));
        }
        obj.insert(
            String::from("progress"),
            serde_json::to_value(&snap).unwrap_or(Value::Null),
        );
        if let Some(ref note) = self.no_journal_note {
            obj.insert(String::from("note"), Value::String(note.clone()));
        }
        if let Some(ref payload) = self.payload {
            if let Some(map) = payload.as_object() {
                for (k, v) in map {
                    obj.entry(k.clone()).or_insert_with(|| v.clone());
                }
            } else {
                obj.insert(String::from("result"), payload.clone());
            }
        } else if self.state == JobState::Running {
            obj.insert(
                String::from("next_step"),
                Value::String(format!(
                    "Job is still running in the background. Poll with `runvil_inspect` (job_id=\"{}\", wait_seconds=25) or stop it with `runvil_cancel` (job_id=\"{}\").",
                    self.id, self.id
                )),
            );
        }
        Value::Object(obj)
    }

    fn summary_row(&self) -> Value {
        let elapsed_secs = self
            .finished_at
            .unwrap_or_else(Instant::now)
            .saturating_duration_since(self.started_at)
            .as_secs();
        let snap = self.progress.snapshot();
        json!({
            "job_id": self.id,
            "status": self.state.as_str(),
            "prompt": self.progress.redact_label(&self.label),
            "elapsed_secs": elapsed_secs,
            "current_section": snap.current_section,
            "rounds": snap.rounds,
            "tool_calls": snap.tool_calls,
            "journal": self.journal_label(),
        })
    }

    fn mcp_task_json(&self) -> Value {
        let snap = self.progress.snapshot();
        json!({
            "taskId": self.id,
            "status": self.state.mcp_task_status(),
            "statusMessage": if snap.last_message.is_empty() {
                String::from(self.state.as_str())
            } else {
                snap.last_message
            },
            "pollInterval": 5000,
        })
    }
}

/// Process-wide detached job manager owned by the MCP daemon.
pub(crate) struct JobRegistry {
    next_seq: AtomicU64,
    jobs: Mutex<BTreeMap<String, Arc<Mutex<JobRecord>>>>,
    completed_order: Mutex<VecDeque<String>>,
    workers: Arc<Semaphore>,
}

impl std::fmt::Debug for JobRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobRegistry")
            .field("active_jobs", &self.active_count())
            .field("completed_jobs", &self.completed_count())
            .finish()
    }
}

impl JobRegistry {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            next_seq: AtomicU64::new(1),
            jobs: Mutex::new(BTreeMap::new()),
            completed_order: Mutex::new(VecDeque::new()),
            workers: Arc::new(Semaphore::new(DEFAULT_WORKER_CONCURRENCY)),
        })
    }

    pub(crate) fn active_count(&self) -> u64 {
        let map = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        map.values()
            .filter(|rec| {
                !rec.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .state
                    .is_terminal()
            })
            .count() as u64
    }

    pub(crate) fn completed_count(&self) -> u64 {
        let map = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        map.values()
            .filter(|rec| {
                rec.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .state
                    .is_terminal()
            })
            .count() as u64
    }

    /// Starts a detached prompt execution task inside `runvil serve` and
    /// returns its durable `job_id`.
    pub(crate) fn spawn_run(
        self: &Arc<Self>,
        request: RunRequest,
        runtime: SharedRuntime,
        spec: JobSpec,
    ) -> String {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        let nonce: u32 = rand::random();
        let job_id = format!("job-{seq}-{nonce:08x}");

        let cancel = RunCancel::new();
        let telemetry = RunProgress::new();
        let progress = telemetry.for_request(&request);
        let done_notify = Arc::new(Notify::new());
        let entry = Arc::new(Mutex::new(JobRecord {
            id: job_id.clone(),
            label: spec.label,
            journal_path: spec.journal_path,
            no_journal_note: spec.no_journal_note,
            state: JobState::Running,
            started_at: Instant::now(),
            finished_at: None,
            cancel: cancel.clone(),
            progress: progress.clone(),
            done_notify: Arc::clone(&done_notify),
            payload: None,
            is_error: false,
        }));

        {
            let mut map = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
            map.insert(job_id.clone(), Arc::clone(&entry));
        }

        let registry = Arc::clone(self);
        let id_for_task = job_id.clone();
        let workers = Arc::clone(&self.workers);
        let ctx = FailureContext {
            pinned_replay: request
                .journal
                .replay
                .as_ref()
                .is_some_and(|r| !matches!(r.fork_point, ForkPoint::Record(0))),
            offline: request.model.offline,
            no_keyring: spec.no_keyring,
        };
        tokio::spawn(async move {
            let permit = workers.acquire_owned().await.ok();
            let result = execute_shared(request, &runtime, cancel, Some(progress)).await;
            drop(permit);

            let (final_state, payload, is_error) = match result {
                Ok(outcome) => {
                    let _ = telemetry.take_private_paths();
                    outcome_to_job_payload(outcome)
                }
                Err(failure) => failure_to_job_payload(&failure, &telemetry, ctx),
            };

            {
                let mut rec = entry.lock().unwrap_or_else(PoisonError::into_inner);
                rec.finish_progress(telemetry);
                rec.state = final_state;
                rec.finished_at = Some(Instant::now());
                rec.payload = Some(payload);
                rec.is_error = is_error;
            }
            done_notify.notify_waiters();
            registry.record_completed(&id_for_task);
        });

        job_id
    }

    /// Waits up to `wait` for `job_id` to reach a terminal state while
    /// forwarding live progress updates onto `progress_tx`. Returns
    /// `(snapshot_json, is_error)` or `None` if `job_id` is unknown.
    pub(crate) async fn wait_job(
        &self,
        job_id: &str,
        wait: Duration,
        progress_tx: Option<&mpsc::Sender<ProgressFrame>>,
    ) -> Option<(Value, bool)> {
        let entry = {
            let map = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
            map.get(job_id).cloned()?
        };

        let (progress, done_notify) = {
            let rec = entry.lock().unwrap_or_else(PoisonError::into_inner);
            if rec.state.is_terminal() || wait.is_zero() {
                return Some((rec.snapshot_json(), rec.is_error));
            }
            (rec.progress.clone(), Arc::clone(&rec.done_notify))
        };

        let deadline = tokio::time::Instant::now() + wait;
        let mut last_seq = progress.snapshot().sequence;
        let mut last_emit = Instant::now()
            .checked_sub(PROGRESS_EMIT_MIN_GAP)
            .unwrap_or_else(Instant::now);

        loop {
            let done_fut = done_notify.notified();
            tokio::pin!(done_fut);
            done_fut.as_mut().enable();

            {
                let rec = entry.lock().unwrap_or_else(PoisonError::into_inner);
                if rec.state.is_terminal() {
                    return Some((rec.snapshot_json(), rec.is_error));
                }
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }

            let prog_fut = progress.wait_after(last_seq);
            tokio::select! {
                biased;
                () = done_fut => {
                    let rec = entry.lock().unwrap_or_else(PoisonError::into_inner);
                    return Some((rec.snapshot_json(), rec.is_error));
                }
                snap = prog_fut => {
                    last_seq = snap.sequence;
                    if let Some(tx) = progress_tx
                        && last_emit.elapsed() >= PROGRESS_EMIT_MIN_GAP
                    {
                        last_emit = Instant::now();
                        let _ = tx.try_send(ProgressFrame {
                            progress: snap.sequence,
                            message: snap.last_message,
                        });
                    }
                }
                () = tokio::time::sleep(remaining) => {
                    break;
                }
            }
        }

        let rec = entry.lock().unwrap_or_else(PoisonError::into_inner);
        Some((rec.snapshot_json(), rec.is_error))
    }

    /// Explicitly cancels a running job via its [`RunCancel`] token.
    pub(crate) fn cancel_job(&self, job_id: &str) -> Option<Value> {
        let entry = {
            let map = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
            map.get(job_id).cloned()?
        };
        let rec = entry.lock().unwrap_or_else(PoisonError::into_inner);
        if !rec.state.is_terminal() {
            rec.cancel.cancel();
            rec.progress.note("cancel requested");
        }
        let mut snap = rec.snapshot_json();
        if let Some(obj) = snap.as_object_mut() {
            obj.insert(String::from("cancel_requested"), Value::Bool(true));
        }
        Some(snap)
    }

    /// Lists all active and recently retained jobs.
    pub(crate) fn list_jobs(&self) -> Vec<Value> {
        let map = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        map.values()
            .map(|entry| {
                entry
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .summary_row()
            })
            .collect()
    }

    /// Returns MCP `tasks/get` view for `task_id`.
    pub(crate) fn mcp_task_get(&self, task_id: &str) -> Option<Value> {
        let map = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = map.get(task_id)?;
        Some(
            entry
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .mcp_task_json(),
        )
    }

    /// Returns MCP `tasks/list` payload.
    pub(crate) fn mcp_task_list(&self) -> Value {
        let map = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        let tasks: Vec<Value> = map
            .values()
            .map(|entry| {
                entry
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .mcp_task_json()
            })
            .collect();
        json!({ "tasks": tasks })
    }

    fn record_completed(&self, job_id: &str) {
        let mut order = self
            .completed_order
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        order.push_back(job_id.to_owned());

        let now = Instant::now();
        let mut to_evict = Vec::new();
        while order.len() > MAX_RETAINED_COMPLETED {
            if let Some(old) = order.pop_front() {
                to_evict.push(old);
            }
        }
        let mut map = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        for old in to_evict {
            map.remove(&old);
        }
        while let Some(front) = order.front() {
            let expired = map.get(front).is_some_and(|rec| {
                rec.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .finished_at
                    .is_some_and(|done| now.saturating_duration_since(done) >= COMPLETED_RETENTION)
            });
            if expired {
                if let Some(id) = order.pop_front() {
                    map.remove(&id);
                }
            } else {
                break;
            }
        }
    }
}

fn outcome_to_job_payload(outcome: RunOutcome) -> (JobState, Value, bool) {
    match outcome {
        RunOutcome::Completed {
            output,
            run_id,
            usage,
            dumped_dir,
            dumped_files,
            warnings,
        } => {
            let usage_val = usage.map(|u| {
                json!({
                    "calls": u.calls,
                    "prompt_tokens": u.prompt_tokens,
                    "completion_tokens": u.completion_tokens,
                    "total_tokens": u.total_tokens,
                    "cached_tokens": u.cached_tokens,
                    "model_ms": u.model_ms,
                })
            });
            let body = json!({
                "output": output,
                "run_id": run_id.map(runvil::harness::RunId::get),
                "usage": usage_val,
                "dumped_dir": dumped_dir.map(|p| p.to_string_lossy().into_owned()),
                "dumped_files": dumped_files,
                "warnings": warnings,
            });
            (JobState::Completed, body, false)
        }
        RunOutcome::Paused {
            run_id,
            parent_run_id,
            replayed_records,
            hit,
            dumped_dir,
            dumped_files,
            warnings,
        } => {
            let body = json!({
                "run_id": run_id.get(),
                "parent_run_id": parent_run_id.map(runvil::harness::RunId::get),
                "replayed_records": replayed_records,
                "pause_seq": hit.pause_seq,
                "task_id": hit.task_id,
                "section": hit.section,
                "reason": hit.reason,
                "dumped_dir": dumped_dir.map(|p| p.to_string_lossy().into_owned()),
                "dumped_files": dumped_files,
                "warnings": warnings,
            });
            (JobState::Paused, body, false)
        }
        RunOutcome::CheckPassed {
            prompt_name,
            included_prompts,
            plugins_loaded,
            warnings,
        } => {
            let body = json!({
                "ok": true,
                "prompt": prompt_name,
                "included_prompts": included_prompts,
                "plugins_loaded": plugins_loaded,
                "warnings": warnings,
            });
            (JobState::Completed, body, false)
        }
    }
}

#[derive(Clone, Copy)]
struct FailureContext {
    pinned_replay: bool,
    offline: bool,
    no_keyring: bool,
}

fn failure_to_job_payload(
    failure: &HostFailure,
    telemetry: &RunProgress,
    ctx: FailureContext,
) -> (JobState, Value, bool) {
    let diag = Diagnostic::from_host_failure(failure);
    let state = if diag.exit_kind() == ExitKind::Canceled {
        JobState::Canceled
    } else {
        JobState::Failed
    };
    let mut redactor = failure.redactor().detached();
    for path in telemetry.take_private_paths() {
        redactor.add_secret(path);
    }
    if let Some(err) = failure.error() {
        redact_error_secrets(err, &mut redactor);
    }
    let mut error_text = diag.render_text(&redactor);
    let mut body = json!({
        "diagnostic": diag.to_json_value(&redactor),
    });
    if let Some((id, _)) = failure.recording() {
        body["run_id"] = Value::from(id.get());
    }
    if diag.exit_kind() != ExitKind::Canceled
        && let Some(err) = failure.error()
        && let Some(inf) = resolve_inference_failure(
            err,
            &telemetry.inference_failures(),
            telemetry.inference_failures_truncated(),
            &redactor,
        )
    {
        let steps = troubleshooting_steps(&inf, ctx, failure.recording().is_some());
        let summary = format_inference_summary(&inf);
        let mut suffix = format!("\n   = inference: {}", redactor.redact_str(&summary));
        for step in &steps {
            let _ = write!(
                suffix,
                "\n   = troubleshooting: {}",
                redactor.redact_str(step)
            );
        }
        error_text = bound_error_text(&error_text, &suffix, MAX_ERROR_TEXT_CHARS);
        let redacted_steps = steps
            .into_iter()
            .map(|s| redactor.redact_str(&s).into_owned())
            .collect::<Vec<_>>();
        let inf_json = serde_json::to_value(&inf).unwrap_or(Value::Null);
        body["inference_error"] = redactor.redact_json(&inf_json);
        body["troubleshooting"] = Value::from(redacted_steps);
    }
    body["error_text"] = Value::String(error_text);
    (state, body, true)
}

fn terminal_selector_hint(
    error: &Error,
    reason: Option<&str>,
) -> (Option<String>, Option<String>, bool) {
    let Some(raw) = error.facts.get(&ErrorFact::Path).and_then(Value::as_str) else {
        return (None, None, false);
    };
    // Stock RunPod 401 selectors carry `<deployment>/<model>`, while configured
    // RunPod base URLs suppress `obs.model`; allow None matches so both stay distinct.
    if reason == Some("provider_rejected_key")
        && let Some((provider, rest)) = raw.split_once('/')
        && provider.trim().eq_ignore_ascii_case("runpod")
        && let Some((_, model)) = rest.split_once('/')
        && let Some(safe_model) = sanitize_selector(&format!("openai/{}", model.trim()))
            .and_then(|sel| sel.split_once('/').map(|(_, m)| m.to_owned()))
    {
        return (Some(String::from("runpod")), Some(safe_model), true);
    }
    if let Some(sel) = sanitize_selector(raw) {
        return match sel.split_once('/') {
            Some((ep, m)) => (Some(ep.to_owned()), Some(m.to_owned()), false),
            None => (Some(sel), None, false),
        };
    }
    (None, None, false)
}

fn is_inference_error(code: ErrorCode, reason: Option<&str>) -> bool {
    matches!(
        reason,
        Some(
            "provider_auth"
                | "provider_rejected_key"
                | "provider_empty_key"
                | "provider_config"
                | "credential_store"
                | "model_absent"
        )
    ) || matches!(
        code,
        ErrorCode::Transport
            | ErrorCode::Unavailable
            | ErrorCode::Timeout
            | ErrorCode::RateLimited
            | ErrorCode::QuotaExhausted
            | ErrorCode::Overloaded
            | ErrorCode::ServerError
            | ErrorCode::MalformedResponse
            | ErrorCode::EmptyReply
            | ErrorCode::ContextOverflow
            | ErrorCode::ContextExhausted
            | ErrorCode::ModelRequired
            | ErrorCode::Refused
            | ErrorCode::Rejected
    )
}

fn resolve_inference_failure(
    error: &Error,
    observed: &[InferenceFailure],
    truncated: bool,
    redactor: &agent_host::Redactor,
) -> Option<InferenceFailure> {
    // Core converts deferred tool activation errors (such as Brave credential_store
    // failures during replay) to ToolOther; exclude them from inference failures.
    let reason = error.facts.get(&ErrorFact::Reason).and_then(Value::as_str);
    if error.code == ErrorCode::ToolOther || matches!(reason, Some("brave_auth" | "brave_base_url"))
    {
        return None;
    }
    let credential_env = matches!(
        reason,
        Some("provider_auth" | "provider_rejected_key" | "provider_empty_key")
    )
    .then(|| {
        error
            .facts
            .get(&ErrorFact::Name)
            .and_then(Value::as_str)
            .filter(|n| {
                !n.is_empty()
                    && n.bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            })
            .map(str::to_owned)
    })
    .flatten();
    let (raw_endpoint, raw_model, allow_none_model) = terminal_selector_hint(error, reason);
    let want_endpoint = raw_endpoint.map(|ep| redactor.redact_str(&ep).into_owned());
    let want_model = raw_model.map(|m| redactor.redact_str(&m).into_owned());
    let code_tag = error.code.tag();
    let matching = observed
        .iter()
        .filter(|obs| {
            obs.code == code_tag
                && obs.reason.as_deref() == reason
                && (credential_env.is_none() || obs.credential_env == credential_env)
                && want_endpoint.as_deref().is_none_or(|ep| {
                    obs.endpoint
                        .as_deref()
                        .is_some_and(|o| o.eq_ignore_ascii_case(ep))
                })
                && (want_model.is_none()
                    || obs.model == want_model
                    || (allow_none_model && obs.model.is_none()))
        })
        .collect::<Vec<_>>();
    if let Some(last) = matching.last().copied() {
        let incomplete_unhinted = truncated
            && want_endpoint.is_none()
            && want_model.is_none()
            && credential_env.is_none();
        let shared = |pick: fn(&InferenceFailure) -> Option<&str>| -> Option<String> {
            if incomplete_unhinted {
                return None;
            }
            let first = pick(matching[0])?;
            matching
                .iter()
                .all(|o| pick(o) == Some(first))
                .then(|| first.to_owned())
        };
        return Some(InferenceFailure {
            op: last.op.clone(),
            endpoint: shared(|o| o.endpoint.as_deref()),
            provider: shared(|o| o.provider.as_deref()),
            model: if truncated && (want_model.is_none() || allow_none_model) {
                None
            } else {
                shared(|o| o.model.as_deref())
            },
            origin: shared(|o| o.origin.as_deref()),
            code: last.code.clone(),
            reason: last.reason.clone(),
            credential_env: shared(|o| o.credential_env.as_deref()).or(credential_env),
        });
    }
    if !is_inference_error(error.code, reason) {
        return None;
    }
    let op = if matches!(reason, Some("provider_config" | "credential_store")) {
        "setup"
    } else {
        "infer"
    };
    Some(InferenceFailure {
        op: String::from(op),
        endpoint: want_endpoint.filter(|ep| !ep.contains("[REDACTED]")),
        provider: None,
        model: (!allow_none_model)
            .then_some(want_model)
            .flatten()
            .filter(|m| !m.contains("[REDACTED]")),
        origin: None,
        code: String::from(code_tag),
        reason: reason.map(str::to_owned),
        credential_env,
    })
}

fn troubleshooting_steps(
    inf: &InferenceFailure,
    ctx: FailureContext,
    has_recording: bool,
) -> Vec<String> {
    let reason = inf.reason.as_deref();
    let pick_model = if ctx.no_keyring {
        "pass an explicit `<endpoint>/<model>` backed by environment API keys"
    } else {
        "call `runvil_models` to switch `model` or `roles`"
    };
    let mut steps = Vec::new();
    if matches!(
        reason,
        Some("provider_auth" | "provider_rejected_key" | "provider_empty_key")
    ) {
        if ctx.no_keyring {
            let env_hint = inf.credential_env.as_deref().map_or_else(
                || String::from("set the provider API key in the environment"),
                |env| format!("set `{env}` in the environment"),
            );
            steps.push(format!(
                "Daemon runs with `--no-keyring`. Ask the user to {env_hint} and restart the MCP daemon (or restart without `--no-keyring` after running `runvil auth`), or {pick_model}."
            ));
        } else {
            steps.push(String::from(
                "Call `runvil_models` to check configured providers, or read `runvil://models/roles` for startup role bindings.",
            ));
            let target = match (inf.provider.as_deref(), inf.credential_env.as_deref()) {
                (_, Some(env)) => {
                    format!("set `{env}` or run `runvil auth` / `runvil auth test {env}`")
                }
                (Some(p), None) => format!("run `runvil auth` or `runvil auth test {p}`"),
                (None, None) => String::from("run `runvil auth` or `runvil auth status`"),
            };
            steps.push(format!(
                "Ask the user to {target} and restart the MCP daemon to pick up credential changes, or retry with another available provider."
            ));
        }
    } else if ctx.offline && matches!(inf.code.as_str(), "model_required" | "unavailable") {
        steps.push(format!(
            "Inference is disabled while `offline: true` is set. Retry with `offline: false` and, if needed, {pick_model}."
        ));
    } else if matches!(reason, Some("provider_config" | "model_absent"))
        || inf.code == "model_required"
    {
        steps.push(format!(
            "Retry with explicit `model` or `roles`, or {pick_model}."
        ));
    } else if reason == Some("credential_store") {
        steps.push(String::from(
            "Ask the user to run `runvil auth status`, or restart the MCP daemon with `--no-keyring` if environment API keys are set.",
        ));
    } else if inf.code == "quota_exhausted" {
        steps.push(format!(
            "The provider reported exhausted quota. Ask the user to restore billing/quota for this provider, or {pick_model}."
        ));
    } else if matches!(
        inf.code.as_str(),
        "rate_limited" | "overloaded" | "server_error"
    ) {
        steps.push(format!("Retry after a brief wait, or {pick_model}."));
    } else if matches!(inf.code.as_str(), "context_overflow" | "context_exhausted") {
        steps.push(format!(
            "Reduce prompt/input size, or {pick_model} with a larger context window."
        ));
    } else if matches!(inf.code.as_str(), "refused" | "rejected" | "empty_reply") {
        steps.push(format!(
            "Revise the prompt, input, or model parameters, or {pick_model}."
        ));
    } else if ctx.no_keyring {
        steps.push(String::from(
            "Daemon runs with `--no-keyring`. Read `runvil://models/roles` for startup defaults, pass an explicit `<endpoint>/<model>` backed by environment API keys, or check network, proxy, and provider URL environment variables before restarting the MCP daemon.",
        ));
    } else {
        let check = inf.provider.as_deref().map_or_else(
            || String::from("`runvil auth status`"),
            |p| format!("`runvil auth test {p}`"),
        );
        steps.push(String::from(
            "Call `runvil_models` to probe current store reachability and list `<endpoint>/<model>` alternatives (restart the MCP daemon if a newly added or edited endpoint is needed by live runs), or read `runvil://models/roles` to inspect startup role bindings.",
        ));
        steps.push(format!(
            "If unreachable, ask the user to check network, proxy, and base URL settings with {check} and restart the MCP daemon after endpoint changes."
        ));
    }
    if ctx.pinned_replay {
        steps.push(String::from(
            "Nonempty replay prefixes keep the recorded route. Retry a recorded failure on the same route with `runvil_replay` and an earlier `until_before`/`until_seq`, or switch models with `until_seq: 0` (warning: writes after the cutoff will repeat).",
        ));
    } else if inf.op != "setup" {
        if has_recording {
            steps.push(String::from(
                "Call `runvil_inspect` with this run's `journal` and `run_id` (`view: \"events\"` or `view: \"effects\"`) to examine the failed turn.",
            ));
        } else {
            steps.push(String::from(
                "Pass `journal` on the next `runvil_run` call to record turns for `runvil_inspect`.",
            ));
        }
    }
    steps
}

fn format_inference_summary(inf: &InferenceFailure) -> String {
    let mut out = format!("op={} code={}", inf.op, inf.code);
    if let Some(reason) = &inf.reason {
        let _ = write!(out, " reason={reason}");
    }
    if let Some(endpoint) = &inf.endpoint
        && inf.endpoint != inf.provider
    {
        let _ = write!(out, " endpoint={endpoint}");
    }
    if let Some(provider) = &inf.provider {
        let _ = write!(out, " provider={provider}");
    }
    if let Some(model) = &inf.model {
        let _ = write!(out, " model={model}");
    }
    if let Some(origin) = &inf.origin {
        let _ = write!(out, " origin={origin}");
    }
    if let Some(env) = &inf.credential_env {
        let _ = write!(out, " credential_env={env}");
    }
    out
}

fn bound_error_text(base: &str, suffix: &str, max_chars: usize) -> String {
    if base.chars().count() + suffix.chars().count() <= max_chars {
        return format!("{base}{suffix}");
    }
    let marker = "\n... [truncated]";
    let reserved = marker.chars().count() + suffix.chars().count();
    let keep = max_chars.saturating_sub(reserved);
    let truncated: String = base.chars().take(keep).collect();
    format!("{truncated}{marker}{suffix}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_inference_failure_clears_unhinted_attribution_after_eviction() {
        let empty = agent_host::Redactor::default();
        let err = Error::new(
            ErrorCode::Transport,
            "connection dropped",
            ErrorCode::Transport.prose(),
        );
        let obs = Vec::from([sample_failure("openai-responses", "openai", "gpt-5")]);
        let resolved = resolve_inference_failure(&err, &obs, true, &empty).expect("resolved");
        assert_eq!(resolved.endpoint, None);
        assert_eq!(resolved.provider, None);
        assert_eq!(resolved.model, None);
        assert_eq!(resolved.origin, None);

        let full = resolve_inference_failure(&err, &obs, false, &empty).expect("full");
        assert_eq!(full.endpoint.as_deref(), Some("openai-responses"));
        assert_eq!(full.provider.as_deref(), Some("openai"));
        assert_eq!(
            format_inference_summary(&full),
            "op=infer code=transport endpoint=openai-responses provider=openai model=gpt-5 origin=https://api.openai.com"
        );

        let mut rethrown = Error::new(
            ErrorCode::PermissionDenied,
            "rejected key",
            ErrorCode::PermissionDenied.prose(),
        );
        rethrown
            .facts
            .insert(ErrorFact::Reason, Value::from("provider_rejected_key"));
        rethrown
            .facts
            .insert(ErrorFact::Name, Value::from("OPENAI_API_KEY"));
        rethrown
            .facts
            .insert(ErrorFact::Path, Value::from("openai-responses/gpt-5"));
        let mut chat_obs = sample_failure("openai", "openai", "gpt-5");
        chat_obs.code = String::from("permission_denied");
        chat_obs.reason = Some(String::from("provider_rejected_key"));
        chat_obs.credential_env = Some(String::from("OPENAI_API_KEY"));
        let disambiguated =
            resolve_inference_failure(&rethrown, &[chat_obs], true, &empty).expect("disambiguated");
        assert_eq!(disambiguated.endpoint.as_deref(), Some("openai-responses"));
        assert_eq!(disambiguated.model.as_deref(), Some("gpt-5"));

        let mut redactor = agent_host::Redactor::default();
        redactor.add_secret("OpaqueCustomSecretToken77");
        let mut secret_err = Error::new(
            ErrorCode::PermissionDenied,
            "rejected key",
            ErrorCode::PermissionDenied.prose(),
        );
        secret_err
            .facts
            .insert(ErrorFact::Reason, Value::from("provider_rejected_key"));
        secret_err
            .facts
            .insert(ErrorFact::Name, Value::from("OPENAI_API_KEY"));
        secret_err.facts.insert(
            ErrorFact::Path,
            Value::from("openai/OpaqueCustomSecretToken77"),
        );
        let fallback_scrubbed =
            resolve_inference_failure(&secret_err, &[], false, &redactor).expect("scrubbed");
        assert_eq!(fallback_scrubbed.endpoint.as_deref(), Some("openai"));
        assert_eq!(fallback_scrubbed.model, None);

        let mut runpod_err = Error::new(
            ErrorCode::PermissionDenied,
            "rejected key",
            ErrorCode::PermissionDenied.prose(),
        );
        runpod_err
            .facts
            .insert(ErrorFact::Reason, Value::from("provider_rejected_key"));
        runpod_err
            .facts
            .insert(ErrorFact::Name, Value::from("RUNPOD_API_KEY"));
        runpod_err
            .facts
            .insert(ErrorFact::Path, Value::from("runpod/depcanary/team/m"));
        assert_eq!(
            terminal_selector_hint(&runpod_err, Some("provider_rejected_key")),
            (
                Some(String::from("runpod")),
                Some(String::from("team/m")),
                true
            )
        );
        runpod_err.facts.insert(
            ErrorFact::Path,
            Value::from("runpod/api.example.com/PRIVATE_ROOT/v1"),
        );
        let runpod_evicted =
            resolve_inference_failure(&runpod_err, &[], true, &empty).expect("evicted");
        assert_eq!(runpod_evicted.endpoint.as_deref(), Some("runpod"));
        assert_eq!(runpod_evicted.model, None);
    }

    #[test]
    fn no_keyring_troubleshooting_never_recommends_model_discovery() {
        let mut inf = sample_failure("openai", "openai", "gpt-5");
        inf.code = String::from("permission_denied");
        inf.reason = Some(String::from("provider_rejected_key"));
        inf.credential_env = Some(String::from("OPENAI_API_KEY"));
        let steps = troubleshooting_steps(
            &inf,
            FailureContext {
                pinned_replay: false,
                offline: false,
                no_keyring: true,
            },
            false,
        );
        assert_eq!(
            steps,
            Vec::from([
                String::from(
                    "Daemon runs with `--no-keyring`. Ask the user to set `OPENAI_API_KEY` in the environment and restart the MCP daemon (or restart without `--no-keyring` after running `runvil auth`), or pass an explicit `<endpoint>/<model>` backed by environment API keys."
                ),
                String::from(
                    "Pass `journal` on the next `runvil_run` call to record turns for `runvil_inspect`."
                ),
            ])
        );
    }

    fn sample_failure(endpoint: &str, provider: &str, model: &str) -> InferenceFailure {
        InferenceFailure {
            op: String::from("infer"),
            endpoint: Some(String::from(endpoint)),
            provider: Some(String::from(provider)),
            model: Some(String::from(model)),
            origin: Some(String::from("https://api.openai.com")),
            code: String::from("transport"),
            reason: None,
            credential_env: None,
        }
    }
}
