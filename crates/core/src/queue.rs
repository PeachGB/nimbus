//! A bounded background job queue shared by nimbus frontends.
//!
//! Long operations ([`JobOperation`]s) are resolved against the session by [`crate::app::App::plan_put`]
//! and its siblings, then submitted here. The queue runs one job at a time, oldest first, as
//! `tokio` tasks on an [`AppHandle`] — never holding the session's lock — and reports progress
//! and completion over a bounded channel. A frontend redraws while a job runs and can cancel it
//! with a [`CancelToken`] checked cooperatively by the transfer loops.
//!
//! Limits are public constants: at most [`MAX_QUEUED_JOBS`] jobs may wait behind the running
//! one (a new submission is refused with a plain error once the waiting queue is full), and
//! only the most recent [`MAX_FINISHED_JOBS`] finished jobs are kept in the history.

use std::{
    collections::VecDeque,
    fmt,
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow};
use nimbus_vault::{object::Object, vault::SyncReport};
use tokio::sync::mpsc;

use crate::{
    app::{AppHandle, VaultRef},
    progress::{CancelToken, Cancelled, Progress, TransferEvent},
};

/// How many jobs may wait behind the one that is running. Submitting another is refused with
/// an error and leaves the caller's state untouched.
pub const MAX_QUEUED_JOBS: usize = 16;

/// How many finished jobs (succeeded, failed or cancelled) the queue keeps for status/history.
/// Older entries are dropped first.
pub const MAX_FINISHED_JOBS: usize = 20;

/// Capacity of the progress/lifecycle channel. Progress updates that don't fit are dropped
/// (the next one carries the complete snapshot); finished-job events are awaited so a
/// completion, cancellation or error is never lost.
pub const EVENT_CHANNEL_CAPACITY: usize = 64;

/// Shortest gap between byte-count progress messages; files and totals are sent immediately.
const PROGRESS_EVERY: Duration = Duration::from_millis(100);

/// A queue job's identifier, unique for the lifetime of its [`JobQueue`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct JobId(u64);

impl JobId {
    /// The underlying sequence number, starting at 1.
    pub fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{}", self.0)
    }
}

/// The kind the user saw when confirming a delete; execution refuses if the object's kind
/// changed before the job ran, so a confirmation for a file can never delete a folder that
/// replaced it (or the other way around).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmedKind {
    /// The target was a file when the user confirmed deleting it.
    File,
    /// The target was a folder when the user confirmed deleting it.
    Folder,
}

impl ConfirmedKind {
    /// The kind a delete confirmation shows for `object`: leaves are files, and branches (and
    /// the root, though it can't be deleted) are folders. Core's execution-time check and the
    /// frontends that build confirmations share this one mapping, so they can't disagree about
    /// what "the same kind" means.
    pub fn of(object: &Object) -> Self {
        match object {
            Object::Leaf { .. } => ConfirmedKind::File,
            Object::Branch { .. } | Object::Root { .. } => ConfirmedKind::Folder,
        }
    }
}

/// A mutating operation whose paths have already been resolved against the session, so it can
/// run later on an [`AppHandle`] without moving if the user navigates elsewhere in the meantime.
///
/// Every vault endpoint is a [`VaultRef`], bound to the registration that was open when the
/// operation was planned. If a vault is forgotten and another one is registered under the same
/// name before the job runs, execution refuses the stale binding instead of acting on the
/// replacement. Only `LOCAL` is implicit in no operation: `put`, `get`, `push` and `pull` also
/// capture a binding for it, because it too can be forgotten and replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobOperation {
    /// `put`: a path inside the `local` vault into `vault` at `dest`.
    Put {
        local: VaultRef,
        local_path: PathBuf,
        vault: VaultRef,
        dest: PathBuf,
        force: bool,
    },
    /// `get`: object `source` in `vault` into the `local` vault at `dest`.
    Get {
        vault: VaultRef,
        source: PathBuf,
        local: VaultRef,
        dest: PathBuf,
        force: bool,
    },
    /// `mkdir` at `path` in `vault`.
    Mkdir { vault: VaultRef, path: PathBuf },
    /// `touch` at `path` in `vault`.
    Touch { vault: VaultRef, path: PathBuf },
    /// `rename` `path` in `vault` to `new_name`.
    Rename {
        vault: VaultRef,
        path: PathBuf,
        new_name: String,
    },
    /// `delete` `path` in `vault`, recursively when `force`. With `expect`, execution refuses
    /// if the object at `path` is no longer that kind, because the user confirmed deleting what
    /// they saw rather than whatever later took its place. The two are independent: `force`
    /// alone decides recursion, so `expect: Some(Folder)` without `force` still refuses a
    /// non-empty folder ([`App::plan_confirmed_delete`] sets `force` for a confirmed folder).
    ///
    /// [`App::plan_confirmed_delete`]: crate::App::plan_confirmed_delete
    Delete {
        vault: VaultRef,
        path: PathBuf,
        force: bool,
        expect: Option<ConfirmedKind>,
    },
    /// `cp` from `source` in `source_vault` to `dest` in `dest_vault` (a directory to copy
    /// into, or a new path to copy under).
    Copy {
        source_vault: VaultRef,
        source: PathBuf,
        dest_vault: VaultRef,
        dest: PathBuf,
        force: bool,
    },
    /// `mv`; same placement rules as [`Self::Copy`].
    Move {
        source_vault: VaultRef,
        source: PathBuf,
        dest_vault: VaultRef,
        dest: PathBuf,
        force: bool,
    },
    /// `push` the `local` vault into `vault`.
    Push {
        vault: VaultRef,
        local: VaultRef,
        force: bool,
    },
    /// `pull` from `vault` into the `local` vault.
    Pull {
        vault: VaultRef,
        local: VaultRef,
        force: bool,
    },
}

/// Where a job is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobState {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

/// What a finished job ended with, in plain terms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobOutcome {
    /// All operations completed. `verb` is the past-tense label a frontend puts before "ok"
    /// ("copied", "moved", "created", …), or the report for a push/pull.
    Succeeded {
        verb: String,
        sync: Option<SyncReport>,
    },
    /// The first failing operation's plain error message; later operations didn't run.
    Failed { error: String },
    /// The job was cancelled before or during work. A move whose copy was interrupted leaves
    /// its source in place.
    Cancelled,
}

/// Progress aggregated from [`TransferEvent`]s, for the operation currently running.
///
/// `total_bytes` is `None` when any file's size is unknown; [`Self::fraction`] then falls back
/// to `files_done / total_files` rather than inventing a misleading byte fraction, and returns
/// `None` before any totals are known.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct JobProgress {
    /// How many operations this job contains (one for a single action, more for a paste batch).
    pub operations_total: usize,
    /// How many of those operations have finished successfully.
    pub operations_done: usize,
    /// Files announced by the current operation's `Total`, if any.
    pub total_files: Option<u64>,
    /// Combined bytes announced by `Total`, unless some file's size is unknown.
    pub total_bytes: Option<u64>,
    /// Files of the current operation that have finished.
    pub files_done: u64,
    /// Bytes sent by the current operation so far.
    pub bytes_done: u64,
    /// The file being sent, relative to the transfer's top parent.
    pub current_file: Option<PathBuf>,
    /// Its announced size, if the source knows it.
    pub current_file_size: Option<u64>,
    /// Bytes sent for the current file so far.
    pub current_file_bytes: u64,
}

impl JobProgress {
    fn for_operations(operations: usize) -> Self {
        JobProgress {
            operations_total: operations,
            ..Self::default()
        }
    }

    /// Fraction complete in `0.0..=1.0`, or `None` when the running operation hasn't said how
    /// much there is to do (or has unknown sizes and no file count yet).
    pub fn fraction(&self) -> Option<f32> {
        if self.operations_total > 0 && self.operations_done >= self.operations_total {
            return Some(1.0);
        }
        let step = self.step_fraction();
        if self.operations_total <= 1 {
            return step;
        }
        let step = step.unwrap_or(0.0);
        Some(((self.operations_done as f32 + step) / self.operations_total as f32).clamp(0.0, 1.0))
    }

    fn step_fraction(&self) -> Option<f32> {
        if let Some(total) = self.total_bytes.filter(|total| *total > 0) {
            return Some((self.bytes_done as f32 / total as f32).clamp(0.0, 1.0));
        }
        match self.total_files {
            Some(0) => Some(1.0),
            Some(total) => Some((self.files_done as f32 / total as f32).clamp(0.0, 1.0)),
            None => None,
        }
    }

    fn begin_operation(&mut self) {
        self.total_files = None;
        self.total_bytes = None;
        self.files_done = 0;
        self.bytes_done = 0;
        self.current_file = None;
        self.current_file_size = None;
        self.current_file_bytes = 0;
    }

    fn apply(&mut self, event: TransferEvent) {
        match event {
            TransferEvent::Total { files, bytes } => {
                self.total_files = Some(files);
                self.total_bytes = bytes;
            }
            TransferEvent::File { path, size } => {
                if self.current_file.is_some() {
                    self.files_done = self.files_done.saturating_add(1);
                }
                self.current_file = Some(path);
                self.current_file_size = size;
                self.current_file_bytes = 0;
            }
            TransferEvent::Bytes(n) => {
                self.bytes_done = self.bytes_done.saturating_add(n);
                if self.current_file.is_some() {
                    self.current_file_bytes = self.current_file_bytes.saturating_add(n);
                }
            }
        }
    }

    fn finish_operation(&mut self) {
        if self.current_file.take().is_some() {
            self.files_done = self.files_done.saturating_add(1);
        }
        self.current_file_size = None;
        self.current_file_bytes = 0;
        self.operations_done = self.operations_done.saturating_add(1);
        // In a batch, the next operation's events replace these fields; clearing them now
        // keeps the fraction between operations at the finished count, not 1.0 of a step.
        if self.operations_done < self.operations_total {
            self.begin_operation();
        }
    }
}

/// A point-in-time view of a job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobSnapshot {
    pub id: JobId,
    pub state: JobState,
    /// Whether cancellation was asked for (the job may still be stopping its current step).
    pub cancel_requested: bool,
    pub progress: JobProgress,
    /// Set once the job has finished; `None` while queued or running.
    pub outcome: Option<JobOutcome>,
}

/// A lifecycle message sent from the queue to the frontend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobEvent {
    /// The running job's progress snapshot changed. Intermediate byte updates may be coalesced
    /// or dropped when the channel is full; the snapshot is always complete.
    Progress {
        id: JobId,
        progress: JobProgress,
        cancel_requested: bool,
    },
    /// The job finished (succeeded, failed or was cancelled). Always delivered unless the
    /// frontend dropped the receiver.
    Finished { id: JobId, snapshot: JobSnapshot },
}

/// What [`JobQueue::cancel`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelOutcome {
    /// A running job had its token cancelled; it will report `Finished` as cancelled after its
    /// current step notices and cleans up.
    Running,
    /// A queued job was removed immediately and never runs.
    Queued,
    /// No job with that id is running or waiting.
    NotActive,
}

/// The events channel handed to a frontend alongside its [`JobQueue`]. Keep draining it: job
/// completions are delivered reliably and a full channel waits rather than losing one.
pub struct JobEvents {
    receiver: mpsc::Receiver<JobEvent>,
}

impl JobEvents {
    /// Waits for the next progress or finished event. Cancel-safe for `tokio::select!`.
    pub async fn recv(&mut self) -> Option<JobEvent> {
        self.receiver.recv().await
    }

    /// Takes the next queued event without waiting; `Err(Empty)` when there is none yet.
    pub fn try_recv(&mut self) -> std::result::Result<JobEvent, mpsc::error::TryRecvError> {
        self.receiver.try_recv()
    }
}

/// A snapshot of the whole queue, for a footer or a test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueSnapshot {
    pub running: Option<JobSnapshot>,
    /// Jobs waiting behind the running one.
    pub waiting: usize,
    /// Recent finished jobs, oldest first, bounded by [`MAX_FINISHED_JOBS`].
    pub history: Vec<JobSnapshot>,
}

/// A bounded, FIFO background queue running operations one at a time on an [`AppHandle`].
///
/// Cloneable: every clone shares the same queue and event sender. Jobs run on the current
/// `tokio` runtime when submitted, so call [`Self::submit`] from within one.
#[derive(Clone)]
pub struct JobQueue {
    inner: Arc<Inner>,
}

struct Inner {
    handle: AppHandle,
    state: Mutex<State>,
    events: mpsc::Sender<JobEvent>,
}

struct State {
    queued: VecDeque<QueuedJob>,
    running: Option<RunningJob>,
    history: VecDeque<JobSnapshot>,
    next_id: u64,
    /// Set between a runner clearing `running` and sending `Finished`, so a concurrent submit
    /// queues behind the dispatcher instead of overtaking already-waiting jobs.
    advancing: bool,
}

struct QueuedJob {
    id: JobId,
    operations: Vec<JobOperation>,
    token: CancelToken,
}

struct RunningJob {
    id: JobId,
    token: CancelToken,
    progress: Arc<Mutex<JobProgress>>,
    cancel_requested: bool,
}

impl Inner {
    fn lock_state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn lock_progress(progress: &Mutex<JobProgress>) -> MutexGuard<'_, JobProgress> {
    progress.lock().unwrap_or_else(|e| e.into_inner())
}

fn push_history(state: &mut State, snapshot: JobSnapshot) {
    state.history.push_back(snapshot);
    while state.history.len() > MAX_FINISHED_JOBS {
        state.history.pop_front();
    }
}

impl JobQueue {
    /// Builds a queue on `handle` and the receiving end for its progress/lifecycle events.
    /// Nothing is spawned until the first job is submitted.
    pub fn new(handle: AppHandle) -> (Self, JobEvents) {
        let (events, receiver) = mpsc::channel(EVENT_CHANNEL_CAPACITY);
        let queue = JobQueue {
            inner: Arc::new(Inner {
                handle,
                state: Mutex::new(State {
                    queued: VecDeque::new(),
                    running: None,
                    history: VecDeque::new(),
                    next_id: 0,
                    advancing: false,
                }),
                events,
            }),
        };
        (queue, JobEvents { receiver })
    }

    /// Queues one resolved operation as a job.
    pub fn submit(&self, operation: JobOperation) -> Result<JobId> {
        self.submit_batch(vec![operation])
    }

    /// Queues a sequence of operations as one job. They run in order; the first failure stops
    /// the batch and later operations don't run (so a paste stops at the first bad entry).
    ///
    /// Fails immediately, without changing any queue state, when the waiting queue is full
    /// (see [`MAX_QUEUED_JOBS`]) or there is no running async runtime to spawn onto.
    pub fn submit_batch(&self, operations: Vec<JobOperation>) -> Result<JobId> {
        if operations.is_empty() {
            return Err(anyhow!("a job needs at least one operation"));
        }
        let runtime = tokio::runtime::Handle::try_current()
            .map_err(|_| anyhow!("can't queue a background job outside an async runtime"))?;
        let mut state = self.inner.lock_state();
        let idle = state.running.is_none() && !state.advancing && state.queued.is_empty();
        if !idle && state.queued.len() >= MAX_QUEUED_JOBS {
            return Err(anyhow!(
                "can't start another job: the background queue is full ({MAX_QUEUED_JOBS} \
                 waiting) — wait for one to finish and try again"
            ));
        }
        state.next_id += 1;
        let id = JobId(state.next_id);
        let token = CancelToken::new();
        if idle {
            let progress = Arc::new(Mutex::new(JobProgress::for_operations(operations.len())));
            state.running = Some(RunningJob {
                id,
                token: token.clone(),
                progress: progress.clone(),
                cancel_requested: false,
            });
            drop(state);
            runtime.spawn(run_job(self.inner.clone(), id, operations, token, progress));
        } else {
            state.queued.push_back(QueuedJob {
                id,
                operations,
                token,
            });
            drop(state);
        }
        Ok(id)
    }

    /// Snapshot of the running job, if any.
    pub fn running(&self) -> Option<JobSnapshot> {
        let state = self.inner.lock_state();
        let running = state.running.as_ref()?;
        let progress = lock_progress(&running.progress).clone();
        Some(JobSnapshot {
            id: running.id,
            state: JobState::Running,
            cancel_requested: running.cancel_requested || running.token.is_cancelled(),
            progress,
            outcome: None,
        })
    }

    /// How many jobs are waiting behind the running one.
    pub fn waiting(&self) -> usize {
        self.inner.lock_state().queued.len()
    }

    /// Finished jobs still in the bounded history, oldest first.
    pub fn history(&self) -> Vec<JobSnapshot> {
        self.inner.lock_state().history.iter().cloned().collect()
    }

    /// Running job, waiting count and history together.
    pub fn snapshot(&self) -> QueueSnapshot {
        QueueSnapshot {
            running: self.running(),
            waiting: self.waiting(),
            history: self.history(),
        }
    }

    /// Requests cancellation of job `id`.
    ///
    /// A running job's token is set (it stops at its next check and reports itself cancelled
    /// after cleaning up); a queued job is removed at once and never runs. A queued cancellation
    /// sends its `Finished` event into the event channel and waits for room if the channel is
    /// full before returning, so the receiver must keep draining (or this must run in a task).
    pub async fn cancel(&self, id: JobId) -> CancelOutcome {
        let cancelled_queued = {
            let mut state = self.inner.lock_state();
            if let Some(running) = state.running.as_mut()
                && running.id == id
            {
                running.cancel_requested = true;
                running.token.cancel();
                return CancelOutcome::Running;
            }
            if let Some(index) = state.queued.iter().position(|job| job.id == id) {
                let job = state
                    .queued
                    .remove(index)
                    .expect("the position came from the same queue");
                let snapshot = cancelled_queued_snapshot(job);
                push_history(&mut state, snapshot.clone());
                Some(snapshot)
            } else {
                None
            }
        };
        match cancelled_queued {
            Some(snapshot) => {
                let id = snapshot.id;
                let _ = self
                    .inner
                    .events
                    .send(JobEvent::Finished { id, snapshot })
                    .await;
                CancelOutcome::Queued
            }
            None => CancelOutcome::NotActive,
        }
    }

    /// Cancels every waiting job immediately, returning their ids oldest first. The running job
    /// is left alone. Each cancelled job's `Finished` event is delivered in order before this
    /// returns, waiting for room if the event channel is full; a frontend shutting down should
    /// drain the channel while awaiting this. Queued work then doesn't start after the running
    /// job stops.
    pub async fn cancel_waiting(&self) -> Vec<JobId> {
        let cancelled: Vec<JobSnapshot> = {
            let mut state = self.inner.lock_state();
            let mut cancelled = Vec::new();
            while let Some(job) = state.queued.pop_front() {
                let snapshot = cancelled_queued_snapshot(job);
                push_history(&mut state, snapshot.clone());
                cancelled.push(snapshot);
            }
            cancelled
        };
        let ids: Vec<JobId> = cancelled.iter().map(|snapshot| snapshot.id).collect();
        for snapshot in cancelled {
            let id = snapshot.id;
            let _ = self
                .inner
                .events
                .send(JobEvent::Finished { id, snapshot })
                .await;
        }
        ids
    }

    /// Cancels whichever job is currently running, if any, and returns its id.
    pub async fn cancel_running(&self) -> Option<JobId> {
        let id = self.inner.lock_state().running.as_ref().map(|job| job.id)?;
        match self.cancel(id).await {
            CancelOutcome::Running => Some(id),
            _ => None,
        }
    }
}

fn cancelled_queued_snapshot(job: QueuedJob) -> JobSnapshot {
    JobSnapshot {
        id: job.id,
        state: JobState::Cancelled,
        cancel_requested: true,
        progress: JobProgress::for_operations(job.operations.len()),
        outcome: Some(JobOutcome::Cancelled),
    }
}

/// Progress callback for one running job: folds each event into the shared snapshot and sends
/// a bounded, lightly throttled progress message. The first two events of a job are sent at
/// once (its total and first file); later updates are coalesced to one per [`PROGRESS_EVERY`]
/// so a big copy can't flood the bounded event channel with per-file messages. Progress that
/// doesn't fit is dropped; the next snapshot and the final `Finished` carry the full picture.
struct ProgressBridge {
    id: JobId,
    progress: Arc<Mutex<JobProgress>>,
    events: mpsc::Sender<JobEvent>,
    token: CancelToken,
    last_sent: Mutex<Option<Instant>>,
    early_sent: AtomicUsize,
}

impl ProgressBridge {
    fn event(&self, event: TransferEvent) {
        let early = self.early_sent.fetch_add(1, Ordering::Relaxed) < 2;
        let snapshot = {
            let mut progress = lock_progress(&self.progress);
            progress.apply(event);
            let send = {
                let mut last = self.last_sent.lock().unwrap_or_else(|e| e.into_inner());
                let now = Instant::now();
                let due = early || last.is_none_or(|at| now.duration_since(at) >= PROGRESS_EVERY);
                if due {
                    *last = Some(now);
                }
                due
            };
            send.then(|| progress.clone())
        };
        if let Some(progress) = snapshot {
            let _ = self.events.try_send(JobEvent::Progress {
                id: self.id,
                progress,
                cancel_requested: self.token.is_cancelled(),
            });
        }
    }
}

async fn run_job(
    inner: Arc<Inner>,
    id: JobId,
    operations: Vec<JobOperation>,
    token: CancelToken,
    progress: Arc<Mutex<JobProgress>>,
) {
    let bridge = Arc::new(ProgressBridge {
        id,
        progress: progress.clone(),
        events: inner.events.clone(),
        token: token.clone(),
        last_sent: Mutex::new(None),
        early_sent: AtomicUsize::new(0),
    });
    let progress_value = Progress::new({
        let bridge = bridge.clone();
        move |event| bridge.event(event)
    })
    .with_cancel(token.clone());

    let mut verbs: Vec<&'static str> = Vec::new();
    let mut sync: Option<SyncReport> = None;
    let mut outcome: Option<JobOutcome> = None;

    for operation in &operations {
        if token.is_cancelled() {
            outcome = Some(JobOutcome::Cancelled);
            break;
        }
        lock_progress(&progress).begin_operation();
        match inner
            .handle
            .execute_job_operation(operation, Some(&progress_value))
            .await
        {
            Ok(done) => {
                verbs.push(done.verb);
                if done.sync.is_some() {
                    sync = done.sync;
                }
                lock_progress(&progress).finish_operation();
            }
            Err(error) => {
                outcome = Some(
                    if token.is_cancelled() || error.downcast_ref::<Cancelled>().is_some() {
                        JobOutcome::Cancelled
                    } else {
                        JobOutcome::Failed {
                            error: error.to_string(),
                        }
                    },
                );
                break;
            }
        }
    }

    let outcome = outcome.unwrap_or_else(|| JobOutcome::Succeeded {
        verb: common_verb(&verbs),
        sync,
    });
    let final_progress = lock_progress(&progress).clone();
    let state = match &outcome {
        JobOutcome::Succeeded { .. } => JobState::Succeeded,
        JobOutcome::Failed { .. } => JobState::Failed,
        JobOutcome::Cancelled => JobState::Cancelled,
    };
    let snapshot = JobSnapshot {
        id,
        state,
        cancel_requested: token.is_cancelled(),
        progress: final_progress,
        outcome: Some(outcome),
    };
    {
        let mut queue = inner.lock_state();
        if queue.running.as_ref().is_some_and(|job| job.id == id) {
            queue.running = None;
        }
        queue.advancing = true;
        push_history(&mut queue, snapshot.clone());
    }
    // Deliver the finish before any next job starts, so completions can't be overtaken.
    let _ = inner.events.send(JobEvent::Finished { id, snapshot }).await;
    start_next(&inner);
}

fn common_verb(verbs: &[&'static str]) -> String {
    match verbs {
        [only, rest @ ..] if rest.iter().all(|verb| verb == only) => (*only).to_string(),
        [] => "done".to_string(),
        _ => "done".to_string(),
    }
}

/// Starts the oldest waiting job when nothing is running, clearing the dispatcher's advancing
/// flag. Called by a runner after its `Finished` event has been sent.
fn start_next(inner: &Arc<Inner>) {
    let next = {
        let mut state = inner.lock_state();
        state.advancing = false;
        if state.running.is_some() {
            return;
        }
        let Some(job) = state.queued.pop_front() else {
            return;
        };
        let progress = Arc::new(Mutex::new(JobProgress::for_operations(
            job.operations.len(),
        )));
        state.running = Some(RunningJob {
            id: job.id,
            token: job.token.clone(),
            progress: progress.clone(),
            cancel_requested: false,
        });
        (job, progress)
    };
    let (job, progress) = next;
    let runtime = tokio::runtime::Handle::current();
    runtime.spawn(run_job(
        inner.clone(),
        job.id,
        job.operations,
        job.token,
        progress,
    ));
}

#[cfg(test)]
#[path = "tests/queue.rs"]
mod tests;
