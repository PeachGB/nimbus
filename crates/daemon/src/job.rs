//! Job state, last-run reports, and the shared board served by `GET /jobs`.
//!
//! The scheduler writes status updates into a [`JobBoard`]; the HTTP handler reads a snapshot
//! of it. Everything here is in-memory: a restart forgets last runs and errors, while the
//! last `SyncReport` is kept per job so an operator can see what the last run copied,
//! skipped as unchanged, or left as conflicts without digging through logs.
//!
//! # JSON shape
//!
//! `GET /jobs` returns a JSON array of [`JobStatus`], in the order the jobs appear in
//! `daemon_config.toml`, omitting jobs whose vault the caller's identity isn't granted when
//! `[access]` is configured (the scheduler itself still runs every configured job):
//!
//! ```json
//! [
//!   {
//!     "name": "nightly-photos",
//!     "vault": "photos",
//!     "direction": "push",
//!     "schedule": "0 3 * * *",
//!     "force": false,
//!     "state": "scheduled",
//!     "running": false,
//!     "skipped_runs": 0,
//!     "next_run": "2026-12-16T03:00:00+01:00",
//!     "last_started": "2026-12-15T03:00:00+01:00",
//!     "last_finished": "2026-12-15T03:00:01+01:00",
//!     "duration_ms": 1042,
//!     "error": null,
//!     "report": {
//!       "copied": 2,
//!       "unchanged": 17,
//!       "conflicts": [
//!         { "id": "notes.txt", "reason": "newer at the destination", "can_force": true }
//!       ]
//!     }
//!   }
//! ]
//! ```
//!
//! Times are RFC 3339 in the host's local time, the same timezone schedules are evaluated in.
//! `copied` is a **count** rather than the list of ids, so a large nightly backup does not
//! turn `GET /jobs` into a multi-megabyte response; conflicts keep their id and reason because
//! they are the actionable part and are never resolved automatically. `last_started`,
//! `last_finished`, `duration_ms`, `error` and `report` describe the current or last run: they
//! are reset when a new run starts, `report` is `null` when that run failed, and `error` is
//! set only when it failed.

use chrono::{DateTime, Local};
use nimbus_vault::vault::{SyncConflict, SyncReport};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};

use crate::config::Direction;

/// Where a job is in its lifecycle.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    /// Waiting for its next scheduled firing; this includes after a successful run (or a
    /// run that finished with conflicts).
    Scheduled,
    /// A run (or its retry backoff) is in progress.
    Running,
    /// The last run failed after all attempts; it stays failed until its next scheduled run.
    Failed,
}

/// One conflict from the last run, as served by `GET /jobs`. Mirrors
/// [`nimbus_vault::vault::SyncConflict`] in JSON-friendly form.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct JobConflict {
    pub id: String,
    pub reason: String,
    /// Whether `force = true` would overwrite it; a file/directory mismatch or a link that
    /// leaves the vault can never be forced.
    pub can_force: bool,
}

/// A [`SyncReport`] reduced to what `GET /jobs` shows.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct JobReport {
    /// Number of objects copied (files written and directories created).
    pub copied: usize,
    /// Number of objects already identical, so nothing was transferred.
    pub unchanged: usize,
    /// Objects left alone rather than risk losing newer data at the destination.
    pub conflicts: Vec<JobConflict>,
}

impl From<SyncConflict> for JobConflict {
    fn from(conflict: SyncConflict) -> Self {
        JobConflict {
            id: conflict.id.to_string(),
            reason: conflict.reason,
            can_force: conflict.can_force,
        }
    }
}

impl From<SyncReport> for JobReport {
    fn from(report: SyncReport) -> Self {
        JobReport {
            copied: report.copied.len(),
            unchanged: report.unchanged,
            conflicts: report
                .conflicts
                .into_iter()
                .map(JobConflict::from)
                .collect(),
        }
    }
}

/// The status of one configured job, as served by `GET /jobs`.
///
/// The metadata fields (`name`, `vault`, `direction`, `schedule`, `force`) come from the
/// config and never change after startup; the rest is updated by the scheduler task.
#[derive(Serialize, Debug, Clone)]
pub struct JobStatus {
    pub name: String,
    pub vault: String,
    pub direction: Direction,
    pub schedule: String,
    pub force: bool,
    /// Lifecycle state: `scheduled`, `running` or `failed`.
    pub state: JobState,
    /// Convenience form of `state == "running"`, matching the shape the gaps design asked
    /// for; the two are always written together.
    pub running: bool,
    /// Scheduled firings skipped because the previous run was still in progress.
    pub skipped_runs: u64,
    /// Next scheduled firing, or `None` while a broken schedule has no future match.
    pub next_run: Option<DateTime<Local>>,
    /// When the last run (its first attempt) started.
    pub last_started: Option<DateTime<Local>>,
    /// When the last run finished, successfully or after its final failed attempt.
    pub last_finished: Option<DateTime<Local>>,
    /// Wall-clock duration of the last completed run in milliseconds, including retries and
    /// backoff between attempts.
    pub duration_ms: Option<u64>,
    /// Error from the last run, if it failed; cleared when a new run starts.
    pub error: Option<String>,
    /// Report from the last completed run, if it succeeded.
    pub report: Option<JobReport>,
}

impl JobStatus {
    /// Builds the initial status for a job about to be scheduled.
    pub fn new(
        name: String,
        vault: String,
        direction: Direction,
        schedule: String,
        force: bool,
        next_run: Option<DateTime<Local>>,
    ) -> Self {
        JobStatus {
            name,
            vault,
            direction,
            schedule,
            force,
            state: JobState::Scheduled,
            running: false,
            skipped_runs: 0,
            next_run,
            last_started: None,
            last_finished: None,
            duration_ms: None,
            error: None,
            report: None,
        }
    }
}

/// Shared, in-memory status for every job, cheap to clone between the scheduler tasks, the
/// `AppState` and the `/jobs` handler.
#[derive(Clone, Default)]
pub struct JobBoard {
    jobs: Arc<Mutex<Vec<JobStatus>>>,
}

impl JobBoard {
    /// Appends a job's initial status and returns its stable index.
    pub fn register(&self, status: JobStatus) -> usize {
        let mut jobs = self.jobs.lock().unwrap();
        jobs.push(status);
        jobs.len() - 1
    }

    /// A point-in-time copy of every job, for `GET /jobs` to filter by the caller's granted
    /// vaults.
    pub fn snapshot(&self) -> Vec<JobStatus> {
        self.jobs.lock().unwrap().clone()
    }

    /// Marks a run as started unless one is already running. Returns `false` when the job is
    /// still running, which is how the scheduler detects a firing to skip: this check and the
    /// running flag are set under the same lock, so two starts can't race.
    pub fn try_begin_run(&self, index: usize, started: DateTime<Local>) -> bool {
        let mut jobs = self.jobs.lock().unwrap();
        let Some(status) = jobs.get_mut(index) else {
            return false;
        };
        if status.running {
            return false;
        }
        status.state = JobState::Running;
        status.running = true;
        status.last_started = Some(started);
        status.last_finished = None;
        status.duration_ms = None;
        // The previous run's report and error describe an older attempt; clear them so a
        // running job doesn't show stale results as if they belonged to this run.
        status.error = None;
        status.report = None;
        true
    }

    /// Records a scheduled firing skipped because the previous run was still in progress.
    pub fn record_skip(&self, index: usize) {
        let mut jobs = self.jobs.lock().unwrap();
        if let Some(status) = jobs.get_mut(index) {
            status.skipped_runs += 1;
        }
    }

    /// Stores the next scheduled firing computed by the scheduler task.
    pub fn set_next_run(&self, index: usize, next: Option<DateTime<Local>>) {
        let mut jobs = self.jobs.lock().unwrap();
        if let Some(status) = jobs.get_mut(index) {
            status.next_run = next;
        }
    }

    /// Records a successful run: state returns to scheduled, the report is kept and any
    /// previous error is cleared.
    pub fn finish_success(
        &self,
        index: usize,
        report: JobReport,
        finished: DateTime<Local>,
        duration_ms: u64,
    ) {
        let mut jobs = self.jobs.lock().unwrap();
        if let Some(status) = jobs.get_mut(index) {
            status.state = JobState::Scheduled;
            status.running = false;
            status.last_finished = Some(finished);
            status.duration_ms = Some(duration_ms);
            status.error = None;
            status.report = Some(report);
        }
    }

    /// Cancels a run whose first attempt never started because shutdown began between the
    /// firing and the task being polled. The job returns to `scheduled` with no new error or
    /// report, as if the firing had not happened.
    pub fn cancel_run(&self, index: usize) {
        let mut jobs = self.jobs.lock().unwrap();
        if let Some(status) = jobs.get_mut(index) {
            status.state = JobState::Scheduled;
            status.running = false;
            status.last_started = None;
        }
    }

    /// Records a run that failed after its final attempt (or whose retries were cut short by
    /// shutdown): the job stays failed until its next scheduled run starts.
    pub fn finish_failure(
        &self,
        index: usize,
        error: String,
        finished: DateTime<Local>,
        duration_ms: u64,
    ) {
        let mut jobs = self.jobs.lock().unwrap();
        if let Some(status) = jobs.get_mut(index) {
            status.state = JobState::Failed;
            status.running = false;
            status.last_finished = Some(finished);
            status.duration_ms = Some(duration_ms);
            status.error = Some(error);
            status.report = None;
        }
    }
}

#[cfg(test)]
#[path = "tests/job.rs"]
mod tests;
