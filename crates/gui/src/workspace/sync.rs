//! Push and pull from the Sync panel. A sync runs through the session (one at a time, on the
//! tokio runtime), the outcome lands in the shared model, and a conflict that a forced rerun
//! could overwrite asks the user first — nimbus never overwrites newer files on its own.

use super::*;
use crate::notice::Failure;
use crate::panels::SyncAction;
use crate::session::{SyncBindings, SyncOutcome};
use crate::sync::Direction;
use gpui_component::WindowExt as _;
use gpui_component::button::{Button, ButtonVariants as _};
use nimbus_vault::vault::SyncReport;

/// What one sync run is answering for: the peer vault, direction, forgotten-vault generation
/// and both registrations captured when the user started it. A forced Overwrite retry reuses
/// the same run, including its bindings.
#[derive(Clone)]
pub(super) struct SyncRun {
    pub(super) vault: String,
    pub(super) direction: Direction,
    pub(super) version: u64,
    pub(super) bindings: SyncBindings,
}

impl Workspace {
    pub(super) fn sync_action(
        &mut self,
        _: &Entity<Model>,
        action: &SyncAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (vault, direction) = match action {
            SyncAction::Push(vault) => (vault.clone(), Direction::Push),
            SyncAction::Pull(vault) => (vault.clone(), Direction::Pull),
        };
        self.run_sync(vault, direction, false, window, cx);
    }

    fn run_sync(
        &mut self,
        vault: String,
        direction: Direction,
        force: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let version = self.model.read(cx).forgotten_version(&vault);
        let session = self.model.read(cx).session.clone();
        // Bind the peer and LOCAL now, when the user starts the sync; a vault forgotten or
        // replaced before the core gate opens is refused instead of syncing the replacement.
        let bindings = match session.bind_sync(&vault) {
            Ok(bindings) => bindings,
            Err(error) => {
                let failure =
                    Failure::operation(format!("Couldn't {} “{vault}”.", direction.verb()), &error);
                self.record_failure(failure, cx);
                return;
            }
        };
        let run = SyncRun {
            vault,
            direction,
            version,
            bindings,
        };
        self.start_sync(run, force, window, cx);
    }

    /// Starts a sync against the peer and LOCAL registrations already captured. The forced
    /// Overwrite retry reuses the original bindings, so replacing either vault after the
    /// conflict report refuses the retry instead of acting on its replacement.
    pub(super) fn start_sync(
        &mut self,
        run: SyncRun,
        force: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = self.model.read(cx).session.clone();
        self.model.update(cx, |model, cx| {
            model.sync.start(&run.vault);
            cx.notify();
        });
        let task_run = run.clone();
        let task = crate::runtime::spawn(cx, async move {
            let SyncBindings { peer, local } = task_run.bindings;
            match task_run.direction {
                Direction::Push => session.push(peer, local, force).await,
                Direction::Pull => session.pull(peer, local, force).await,
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await.unwrap_or_else(|error| {
                Err(Failure::new(
                    "The sync stopped unexpectedly.",
                    &error.into(),
                ))
            });
            let _ = this.update_in(cx, |this, window, cx| {
                this.finish_sync(run, result, window, cx);
            });
        })
        .detach();
    }

    pub(super) fn finish_sync(
        &mut self,
        run: SyncRun,
        result: Result<SyncOutcome, Failure>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (has_vault, same_generation) = {
            let model = self.model.read(cx);
            (
                model.has_vault(&run.vault),
                model.forgotten_version(&run.vault) == run.version,
            )
        };
        if !has_vault {
            self.model.update(cx, |model, cx| {
                model.sync.abandon(&run.vault);
                cx.notify();
            });
            if let Err(failure) = result
                && failure.stale
            {
                self.record_failure(failure, cx);
            }
            return;
        }
        if !same_generation {
            // The vault was forgotten and another vault got the same name while this sync
            // was running: its completion belongs to neither the old nor the new vault. A
            // stale refusal still tells the user plainly that nothing changed.
            if let Err(failure) = result
                && failure.stale
            {
                self.record_failure(failure, cx);
            }
            return;
        }
        let outcome = match result {
            Ok(outcome) => outcome,
            Err(failure) => {
                self.model.update(cx, |model, cx| {
                    model.sync.abandon(&run.vault);
                    cx.notify();
                });
                self.record_failure(failure, cx);
                self.reload_browsers(cx);
                return;
            }
        };
        self.model.update(cx, |model, cx| {
            model
                .sync
                .finish(&run.vault, run.direction, outcome.report.clone());
            model.receive(&outcome.snapshot);
            cx.notify();
        });
        self.reload_browsers(cx);
        // Record before any conflict dialog: cancelling the dialog must not hide from the
        // activity history that this sync left conflicts behind.
        self.record_sync(&run.vault, run.direction, &outcome.report, cx);
        if outcome.report.has_forceable_conflicts() {
            self.ask_sync_conflict(run, window, cx);
        }
    }

    fn reload_browsers(&self, cx: &mut Context<Self>) {
        for panel in self.browsers(cx) {
            panels::reload(panel.as_ref(), cx);
        }
    }

    fn record_sync(&self, vault: &str, direction: Direction, report: &SyncReport, cx: &mut App) {
        let verb = direction.verb();
        if report.conflicts.is_empty() {
            self.record(
                Level::Info,
                format!("{verb}ed “{vault}”: {report}"),
                None,
                cx,
            );
            return;
        }
        let conflicts = report.conflicts.len();
        let summary = format!(
            "{verb}ed “{vault}”: {} copied, {} unchanged, {conflicts} conflict{}",
            report.copied.len(),
            report.unchanged,
            if conflicts == 1 { "" } else { "s" }
        );
        let detail = report
            .conflicts
            .iter()
            .map(|conflict| format!("{}: {}", conflict.id, conflict.reason))
            .collect::<Vec<_>>()
            .join("\n");
        self.record(Level::Warning, summary, Some(detail), cx);
    }

    fn ask_sync_conflict(&mut self, run: SyncRun, window: &mut Window, cx: &mut Context<Self>) {
        let message = format!(
            "Some files couldn't be {}ed into {} because they're newer there. Overwrite them?",
            run.direction.verb(),
            run.direction.destination(&run.vault)
        );
        let screen = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let force = screen.clone();
            let overwrite = run.clone();
            dialog
                .title("Some files weren't synced")
                .child(message.clone())
                .close_button(false)
                .overlay_closable(false)
                .on_ok(|_, _, _| false)
                // Returning true asks the dialog framework to close this top dialog once;
                // closing by window in the callback as well would close a dialog underneath.
                .on_cancel(|_, _, _| true)
                .footer(
                    div()
                        .flex()
                        .gap_2()
                        .justify_end()
                        .child(Button::new("sync-cancel").label("Cancel").on_click(
                            move |_, window, cx| {
                                window.close_dialog(cx);
                            },
                        ))
                        .child(
                            Button::new("sync-force")
                                .danger()
                                .label("Overwrite")
                                .on_click({
                                    move |_, window, cx| {
                                        window.close_dialog(cx);
                                        let _ = force.update(cx, |this, cx| {
                                            this.overwrite_sync(overwrite.clone(), window, cx);
                                        });
                                    }
                                }),
                        ),
                )
        });
    }

    /// Runs the forced retry the user confirmed in the conflict dialog, but only for the
    /// vault generation and registrations the conflict report was about.
    pub(super) fn overwrite_sync(
        &mut self,
        run: SyncRun,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = {
            let model = self.model.read(cx);
            model.has_vault(&run.vault) && model.forgotten_version(&run.vault) == run.version
        };
        if current {
            self.start_sync(run, true, window, cx);
        }
    }
}
