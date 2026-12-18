//! The queue of changes being made to the vaults, run one step at a time, and what the
//! progress panel shows about the one running. Pure state: [`crate::workspace::Workspace`] starts each step
//! as a task through [`crate::session`] and feeds the results back here.

use std::collections::VecDeque;

use nimbus_core::progress::TransferEvent;

use crate::browser::Item;
use crate::notice::Failure;
use crate::transfer::{Op, Step};

/// A batch of steps the user asked for in one go: "upload these 5 files", "delete these 3".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub id: u64,
    /// What the panel calls it, e.g. "Uploading 5 items".
    pub title: String,
    pub steps: Vec<Step>,
    /// How many steps have finished, whether they worked or not.
    pub done: usize,
    /// The steps that failed, with why.
    pub failures: Vec<Failure>,
    /// Cut items can leave the clipboard only after their entire move succeeded.
    pub moved: Vec<Item>,
    /// The file the running step is on, and how far it has got.
    pub file: Option<FileProgress>,
    /// How many files and bytes the running step moves in all, once it has said.
    pub total: Option<(u64, Option<u64>)>,
    /// How many files the running step has started, and how many bytes it has sent in all.
    pub step_files: u64,
    pub step_sent: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileProgress {
    pub name: String,
    pub size: Option<u64>,
    pub sent: u64,
}

impl Job {
    /// The step to run next, if any are left.
    pub fn current(&self) -> Option<&Step> {
        self.steps.get(self.done)
    }

    /// How far the job has got, from 0 to 1: finished steps, plus the running step's share
    /// by bytes where its total is known, else by files.
    pub fn fraction(&self) -> f32 {
        let steps = self.steps.len().max(1) as f32;
        let partial = match self.total {
            Some((_, Some(bytes))) if bytes > 0 => self.step_sent as f32 / bytes as f32,
            Some((files, _)) if files > 0 => {
                self.step_files.saturating_sub(1) as f32 / files as f32
            }
            _ => 0.0,
        };
        (self.done as f32 + partial.min(1.0)) / steps
    }
}

/// The jobs waiting and running, oldest first. Only the front one runs: they all go through
/// the one session anyway, and running them in order keeps "upload, then move it" meaning what
/// the user asked.
#[derive(Debug, Default)]
pub struct Jobs {
    queue: VecDeque<Job>,
    next_id: u64,
}

/// What finishing a step leaves to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Finished {
    /// The same job has another step: run it.
    Next,
    /// The job is done (it's been taken off the queue); another may be waiting.
    Job(Job),
    /// The result was for a job that's no longer running; ignore it.
    Stale,
}

impl Jobs {
    /// Queues `steps` as one job and returns its id, or `None` for an empty list. When nothing
    /// was running, the new job is now [`Self::running`] and its first step should start.
    pub fn push(&mut self, title: String, steps: Vec<Step>) -> Option<u64> {
        if steps.is_empty() {
            return None;
        }
        self.next_id += 1;
        self.queue.push_back(Job {
            id: self.next_id,
            title,
            steps,
            done: 0,
            failures: Vec::new(),
            moved: Vec::new(),
            file: None,
            total: None,
            step_files: 0,
            step_sent: 0,
        });
        Some(self.next_id)
    }

    /// The job whose steps are running.
    pub fn running(&self) -> Option<&Job> {
        self.queue.front()
    }

    /// How many jobs are waiting behind the running one.
    pub fn waiting(&self) -> usize {
        self.queue.len().saturating_sub(1)
    }

    pub fn is_idle(&self) -> bool {
        self.queue.is_empty()
    }

    /// Records progress reported by the running step of job `id`.
    pub fn progress(&mut self, id: u64, event: TransferEvent) {
        let Some(job) = self.queue.front_mut().filter(|job| job.id == id) else {
            return;
        };
        match event {
            TransferEvent::Total { files, bytes } => job.total = Some((files, bytes)),
            TransferEvent::File { path, size } => {
                job.step_files += 1;
                job.file = Some(FileProgress {
                    name: path.to_string_lossy().into_owned(),
                    size,
                    sent: 0,
                });
            }
            TransferEvent::Bytes(n) => {
                job.step_sent += n;
                if let Some(file) = &mut job.file {
                    file.sent += n;
                }
            }
        }
    }

    /// Records that the running step of job `id` finished with `result`.
    pub fn finish_step(&mut self, id: u64, result: Result<(), Failure>) -> Finished {
        let Some(job) = self.queue.front_mut().filter(|job| job.id == id) else {
            return Finished::Stale;
        };
        if let Err(failure) = result {
            job.failures.push(failure);
        } else if let Some(Step {
            op: Op::Move { item, .. },
            ..
        }) = job.steps.get(job.done)
        {
            job.moved.push(item.clone());
        }
        job.done += 1;
        job.file = None;
        job.total = None;
        job.step_files = 0;
        job.step_sent = 0;
        if job.current().is_some() {
            return Finished::Next;
        }
        match self.queue.pop_front() {
            Some(job) => Finished::Job(job),
            None => Finished::Stale,
        }
    }
}

#[cfg(test)]
#[path = "tests/jobs.rs"]
mod tests;
