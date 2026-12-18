//! Browser actions converge here. The planner may wait on a collision answer before a batch
//! enters the queue. Only one step runs at once, and feedback comes back on the UI executor.

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;

use std::collections::hash_map::Entry;

use futures::{StreamExt, channel::mpsc};
use gpui_component::WindowExt;
use gpui_component::button::Button;
use gpui_component::checkbox::Checkbox;
use nimbus_core::progress::TransferEvent;

use super::*;
use crate::browser::Location;
use crate::jobs::{Finished, Job};
use crate::notice::Failure;
use crate::session::{ProgressBatch, StepOutput};
use crate::transfer::{Conflict, Next, Operation, Plan, Resolution, Step};

impl Workspace {
    pub(super) fn operate(
        &mut self,
        operation: Operation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.forgetting_vault {
            self.record(
                Level::Warning,
                "Wait for Nimbus to finish forgetting the vault, then retry the file action."
                    .into(),
                None,
                cx,
            );
            return;
        }
        match operation {
            Operation::Enqueue { title, steps } => {
                self.enqueue(title, steps, None, window, cx);
            }
            Operation::Open(item, app) => self.open_file(item, app, window, cx),
            Operation::Plan {
                kind,
                sources,
                dest,
                cut,
            } => {
                if let Some(version) = cut {
                    match self.cuts.entry(version) {
                        Entry::Vacant(entry) => {
                            entry.insert(None);
                        }
                        Entry::Occupied(_) => {
                            self.record(
                                Level::Info,
                                "A paste is already moving those items.".into(),
                                None,
                                cx,
                            );
                            return;
                        }
                    }
                }
                let session = self.model.read(cx).session.clone();
                self.prepare(session.plan(kind, sources, dest), cut, window, cx);
            }
            Operation::Upload { paths, dest } => {
                let session = self.model.read(cx).session.clone();
                self.prepare(session.plan_upload(paths, dest), None, window, cx);
            }
        }
    }

    fn prepare(
        &mut self,
        planning: impl Future<Output = Result<Plan, Failure>> + Send + 'static,
        cut: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.begin_plan(cx);
        let task = crate::runtime::spawn(cx, planning);
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await.unwrap_or_else(|error| {
                Err(Failure::new(
                    "Couldn't prepare the transfer.",
                    &error.into(),
                ))
            });
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(mut plan) => {
                    for failure in std::mem::take(&mut plan.preparation_failures) {
                        this.record_failure(failure, cx);
                    }
                    this.advance(plan, cut, window, cx);
                }
                Err(failure) => {
                    this.cancel_cut(cut);
                    this.record_failure(failure, cx);
                    this.finish_plan(cx);
                }
            });
        })
        .detach();
    }

    fn advance(
        &mut self,
        mut plan: Plan,
        cut: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match plan.advance() {
            Next::Ask(conflict) => ask_collision(plan, conflict, cut, window, cx),
            Next::Done(steps) => {
                let title = plan.title(steps.len());
                for refusal in plan.refused {
                    self.record(Level::Warning, refusal, None, cx);
                }
                if steps.is_empty() {
                    self.cancel_cut(cut);
                    self.record(Level::Info, "No items were transferred.".into(), None, cx);
                    self.finish_plan(cx);
                    return;
                }
                self.enqueue(title, steps, cut, window, cx);
                self.finish_plan(cx);
            }
        }
    }

    pub(super) fn enqueue(
        &mut self,
        title: String,
        steps: Vec<Step>,
        cut: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        if !steps.is_empty() {
            self.begin_work(cx);
        }
        let (id, idle) = self.model.update(cx, |model, cx| {
            let idle = model.jobs.is_idle();
            let id = model.jobs.push(title, steps);
            cx.notify();
            (id, idle)
        });
        let id = id?;
        if let Some(version) = cut {
            self.cuts.insert(version, Some(id));
        }
        if idle {
            self.run_next_step(window, cx);
        }
        Some(id)
    }

    fn run_next_step(&self, window: &mut Window, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        let Some(job) = model.jobs.running() else {
            return;
        };
        let Some(step) = job.current().cloned() else {
            return;
        };
        let id = job.id;
        let session = model.session.clone();

        let (sender, mut receiver) = mpsc::unbounded();
        let batch = ProgressBatch::new(sender);
        let running = step.clone();
        let task = crate::runtime::spawn(cx, session.run(running, batch));
        cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = receiver.next().await {
                if this
                    .update_in(cx, |this, _, cx| {
                        this.report_progress(id, event, cx);
                    })
                    .is_err()
                {
                    return;
                }
            }
            let result = task.await.unwrap_or_else(|error| {
                Err(Failure::new(
                    "The transfer stopped unexpectedly.",
                    &error.into(),
                ))
            });
            let _ = this.update_in(cx, |this, window, cx| {
                this.step_finished(id, step, result, window, cx);
            });
        })
        .detach();
    }

    fn report_progress(&self, id: u64, event: TransferEvent, cx: &mut App) {
        self.model.update(cx, |model, cx| {
            model.jobs.progress(id, event);
            cx.notify();
        });
    }

    fn step_finished(
        &mut self,
        id: u64,
        step: Step,
        result: Result<StepOutput, Failure>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let finished = self.model.update(cx, |model, cx| {
            let finished = model
                .jobs
                .finish_step(id, result.as_ref().map(|_| ()).map_err(Clone::clone));
            cx.notify();
            finished
        });
        if finished == Finished::Stale {
            return;
        }
        if let Err(failure) = &result {
            self.record_failure(failure.clone(), cx);
        }
        self.finish_edit_copy(id, result, cx);
        for location in step.affected() {
            self.refresh_location(&location, cx);
        }
        if let Finished::Job(job) = finished {
            self.finish_job(job, cx);
        }
        self.run_next_step(window, cx);
        self.signal_queue_settled(cx);
    }

    fn finish_job(&mut self, job: Job, cx: &mut App) {
        let cut = self
            .cuts
            .iter()
            .find_map(|(version, id)| (*id == Some(job.id)).then_some(*version));
        if let Some(version) = cut {
            self.cancel_cut(cut);
            self.model.update(cx, |model, cx| {
                model.finish_cut(version, &job.moved);
                cx.notify();
            });
        }
        let failed = job.failures.len();
        let total = job.steps.len();
        let (level, result) = if failed == 0 {
            (Level::Info, format!("{} finished.", job.title))
        } else {
            (
                Level::Warning,
                format!(
                    "{} finished with errors. {} of {total} items completed.",
                    job.title,
                    total - failed
                ),
            )
        };
        self.record(level, result, None, cx);
    }

    fn cancel_cut(&mut self, cut: Option<u64>) {
        if let Some(version) = cut {
            self.cuts.remove(&version);
        }
    }

    /// Cancels a collision question's pending plan. Taking the plan first keeps Cancel and
    /// dialog dismissal from ending the same plan twice.
    fn cancel_collision(
        &mut self,
        pending: &Rc<RefCell<Option<Plan>>>,
        cut: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        if pending.borrow_mut().take().is_some() {
            self.cancel_cut(cut);
            self.finish_plan(cx);
        }
    }

    /// New work clears a sticky failed close so the next close starts a full save instead of
    /// the brief final retry. Settling the queue alone does not clear it.
    fn begin_work(&mut self, cx: &mut Context<Self>) {
        if self.closing == Closing::SaveFailed && !self.has_pending_work(cx) {
            self.closing = Closing::No;
        }
    }

    /// Starts planning a transfer, counting it as pending until [`Self::finish_plan`].
    pub(super) fn begin_plan(&mut self, cx: &mut Context<Self>) {
        self.begin_work(cx);
        self.preparing_transfers += 1;
    }

    /// Ends the plan being prepared or waiting on a collision question. Exactly one of the
    /// enqueue, empty, failure and cancel paths calls this for each plan, so the pending count
    /// stays accurate for closing and forgetting a vault.
    pub(super) fn finish_plan(&mut self, cx: &mut Context<Self>) {
        self.preparing_transfers -= 1;
        self.signal_queue_settled(cx);
    }

    /// Wakes a save waiting during close once neither queued jobs nor a plan being prepared
    /// are left to finish.
    fn signal_queue_settled(&mut self, cx: &App) {
        if !self.has_pending_work(cx)
            && let Some(waiter) = self.queue_waiter.take()
        {
            let _ = waiter.send(());
        }
    }

    pub(super) fn refresh_location(&self, location: &Location, cx: &mut App) {
        for panel in self.browsers(cx) {
            panels::refresh_at(panel.as_ref(), location, cx);
        }
    }

    pub(super) fn record_failure(&self, failure: Failure, cx: &mut App) {
        self.record(Level::Error, failure.summary, failure.detail, cx);
    }
}

fn ask_collision(
    plan: Plan,
    conflict: Conflict,
    cut: Option<u64>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let screen = cx.weak_entity();
    let pending = Rc::new(RefCell::new(Some(plan)));
    let apply_all = Rc::new(Cell::new(false));
    window.open_dialog(cx, move |dialog, _, _| {
        let button = |label, resolution| {
            let screen = screen.clone();
            let pending = pending.clone();
            let apply_all = apply_all.clone();
            Button::new(label)
                .label(label)
                .on_click(move |_, window, cx| {
                    let Some(mut plan) = pending.borrow_mut().take() else {
                        return;
                    };
                    window.close_dialog(cx);
                    plan.resolve(resolution, apply_all.get());
                    let _ = screen.update(cx, |this, cx| this.advance(plan, cut, window, cx));
                })
        };
        let remember = apply_all.clone();
        let cancel = screen.clone();
        let cancel_pending = pending.clone();
        let choices = div()
            .flex()
            .gap_2()
            .justify_end()
            .child(Button::new("cancel-transfer").label("Cancel").on_click({
                let cancel = cancel.clone();
                let pending = pending.clone();
                move |_, window, cx| {
                    window.close_dialog(cx);
                    let _ = cancel.update(cx, |this, cx| this.cancel_collision(&pending, cut, cx));
                }
            }))
            .child(button("Skip", Resolution::Skip))
            .child(button("Keep Both", Resolution::KeepBoth))
            .when(conflict.can_replace, |row| {
                row.child(button("Replace", Resolution::Replace))
            });
        dialog
            .title("An item already exists")
            .close_button(false)
            .overlay_closable(false)
            .on_ok(|_, _, _| false)
            .on_cancel(move |_, _, cx| {
                let _ = cancel.update(cx, |this, cx| {
                    this.cancel_collision(&cancel_pending, cut, cx)
                });
                true
            })
            .child(format!(
                "The destination already contains “{}”.",
                conflict.name
            ))
            .child(
                Checkbox::new("apply-collision-to-all")
                    .label("Apply to All")
                    .checked(apply_all.get())
                    .on_change(move |checked, window, _| {
                        remember.set(*checked);
                        window.refresh();
                    }),
            )
            .footer(choices)
    });
}

#[cfg(test)]
#[path = "../tests/operations.rs"]
mod tests;
