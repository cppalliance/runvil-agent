//! Detached multi-hour job registry backing `runvil_run`, `runvil_replay`,
//! `runvil_step`, `runvil_continue`, `runvil_inspect`, `runvil_cancel`, and
//! MCP `tasks/*`.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use agent_host::{
    Diagnostic, ProgressSnapshot, RunCancel, RunOutcome, RunProgress, RunRequest, SharedRuntime,
    execute_shared,
};
use serde_json::{Map, Value, json};
use tokio::sync::{Notify, Semaphore, mpsc};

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
        obj.insert(String::from("prompt"), Value::String(self.label.clone()));
        obj.insert(String::from("elapsed_secs"), Value::from(elapsed_secs));
        if let Some(ref jp) = self.journal_path {
            obj.insert(String::from("journal"), Value::String(jp.clone()));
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
            "prompt": self.label,
            "elapsed_secs": elapsed_secs,
            "current_section": snap.current_section,
            "rounds": snap.rounds,
            "tool_calls": snap.tool_calls,
            "journal": self.journal_path,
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
        let progress = RunProgress::new();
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
        tokio::spawn(async move {
            let permit = workers.acquire_owned().await.ok();
            let result = execute_shared(request, &runtime, cancel, Some(progress)).await;
            drop(permit);

            let (final_state, payload, is_error) = match result {
                Ok(outcome) => outcome_to_job_payload(outcome),
                Err(failure) => {
                    let diag = Diagnostic::from_host_failure(&failure);
                    let state = if diag.exit_kind() == agent_host::ExitKind::Canceled {
                        JobState::Canceled
                    } else {
                        JobState::Failed
                    };
                    let body = json!({
                        "diagnostic": diag.to_json_value(failure.redactor()),
                        "error_text": diag.render_text(failure.redactor()),
                    });
                    (state, body, true)
                }
            };

            {
                let mut rec = entry.lock().unwrap_or_else(PoisonError::into_inner);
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
