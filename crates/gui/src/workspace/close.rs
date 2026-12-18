//! Closing shares one deadline between the queue wait, edit checks and the core session save.
//! The window stays interactive while they run, so a second close can always leave with the
//! copies intact.

use super::*;
use crate::closing::Close;
use crate::editing::{Check, OpenedFile};
use crate::notice::Failure;
use crate::session::{Closed, FINAL_SAVE_WAIT, SAVE_WAIT};
use futures::{channel::oneshot, future};
use gpui_component::WindowExt;
use gpui_component::button::{Button, ButtonVariants};
use std::time::{Duration, Instant};

impl Workspace {
    /// The platform may close immediately only on the fast exit path. Otherwise the async
    /// completion removes the window after the result is available.
    pub(super) fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let (next, action) = self.closing.close();
        self.closing = next;
        if action == Close::Exit {
            self.release_copies(cx);
            return true;
        }
        let wait = if action == Close::FinalSave {
            FINAL_SAVE_WAIT
        } else {
            SAVE_WAIT
        };
        if self.editing.checks_in_flight() {
            self.wait_for_edit_checks(wait, window, cx);
        } else {
            self.save_before_close(wait, window, cx);
        }
        false
    }

    /// Finish consuming the current checks first so a file the watcher was handling also gets
    /// a final check on close. Waiting only takes time from this request's original deadline.
    fn wait_for_edit_checks(
        &mut self,
        wait: Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let deadline = Instant::now() + wait;
        let (signal, completed) = oneshot::channel();
        self.close_waiter = Some(signal);
        let timer = cx.background_executor().timer(wait);
        cx.spawn_in(window, async move |this, cx| {
            future::select(completed, timer).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.close_waiter = None;
                this.save_before_close(
                    deadline.saturating_duration_since(Instant::now()),
                    window,
                    cx,
                );
            });
        })
        .detach();
    }

    pub(super) fn save_before_close(
        &mut self,
        wait: Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let layout = self.path.clone().map(|path| (path, self.layout_file(cx)));
        let model = self.model.read(cx);
        let session = model.session.clone();
        let focus = model.focused_location(cx);
        let files = self.editing.start_checks();
        let first_started = files.clone();
        let pending = self.has_pending_work(cx);
        let (sender, settled) = oneshot::channel();
        if pending {
            self.queue_waiter = Some(sender);
        } else {
            self.queue_waiter = None;
            let _ = sender.send(());
        }
        let deadline = Instant::now() + wait;
        let first_focus = focus.clone();
        let saving = crate::runtime::spawn(cx, async move {
            let deadline = tokio::time::Instant::from_std(deadline);
            let write_layout = tokio::task::spawn_blocking(move || {
                layout
                    .map(|(path, file)| layout::write(&path, &file))
                    .transpose()
            });
            let closed = session
                .close_out(files, first_focus, wait, async move {
                    let _ = settled.await;
                })
                .await;
            let result = match tokio::time::timeout_at(deadline, write_layout).await {
                Ok(result) => result
                    .map_err(anyhow::Error::from)
                    .and_then(|r| r.map_err(Into::into)),
                Err(error) => Err(error.into()),
            };
            (closed, result)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = saving.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let closed = match result {
                    Ok((mut closed, layout)) => {
                        if let Err(error) = layout {
                            closed.saved =
                                Err(Failure::new("Couldn't save your window layout.", &error));
                        }
                        closed
                    }
                    Err(error) => interrupted_close(error, &first_started),
                };
                this.finish_close(closed, deadline, focus, true, window, cx);
            });
        })
        .detach();
    }

    /// Runs one more edit-check pass for files edited while the save was delayed, whether by
    /// the queue wait, a sync or an overwrite. The first pass checked before that delay, and
    /// Keep Both files were paused until their upload finished, so edits made meanwhile would
    /// otherwise be missed before removing the window. Returns whether it started that pass.
    fn recheck_edits(
        &mut self,
        deadline: Instant,
        focus: Option<Location>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let files = self.editing.start_checks();
        if files.is_empty() {
            return false;
        }
        let started = files.clone();
        let session = self.model.read(cx).session.clone();
        let wait = deadline.saturating_duration_since(Instant::now());
        let saving = crate::runtime::spawn(cx, async move {
            session
                .close_out(files, focus, wait, future::ready(()))
                .await
        });
        cx.spawn_in(window, async move |this, cx| {
            let closed = saving
                .await
                .unwrap_or_else(|error| interrupted_close(error, &started));
            let _ = this.update_in(cx, |this, window, cx| {
                this.finish_close(closed, deadline, None, false, window, cx);
            });
        })
        .detach();
        true
    }

    fn finish_close(
        &mut self,
        closed: Closed,
        deadline: Instant,
        focus: Option<Location>,
        recheck: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (id, check) in closed.checks {
            self.apply_edit_check(id, check, cx);
        }
        if self.closing == Closing::Saving && self.has_pending_work(cx) {
            self.record(
                Level::Warning,
                "Some file actions haven't finished. Let them finish before closing; closing \
                 again stops them."
                    .into(),
                None,
                cx,
            );
            self.closing = Closing::SaveFailed;
            return;
        }
        let saved_ok = closed.saved.is_ok();
        if let Err(failure) = closed.saved {
            self.record(Level::Error, failure.summary, failure.detail, cx);
            if self.closing == Closing::Saving {
                self.closing = Closing::SaveFailed;
                return;
            }
        }
        // A failed save or pending work is handled above or by the next close; with no time
        // left a zero-wait pass would mark unchanged files as unsaved failures, so their
        // copies are kept instead.
        if recheck
            && saved_ok
            && !self.has_pending_work(cx)
            && deadline > Instant::now()
            && self.recheck_edits(deadline, focus, window, cx)
        {
            return;
        }
        let copies = self.editing.left_behind();
        if copies.is_empty() {
            self.release_copies(cx);
            window.remove_window();
            return;
        }
        self.closing = Closing::Leaving;
        let paths = copies
            .iter()
            .map(|file| format!("{} — {}", file.name, file.path.display()))
            .collect::<Vec<_>>()
            .join("\n");
        let detail = format!(
            "These edits are still on your computer. Their copies are kept here:\n\n{paths}"
        );
        let screen = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let stay = screen.clone();
            let cancel = stay.clone();
            let quit = screen.clone();
            dialog
                .title("Before you go")
                .child(detail.clone())
                .close_button(false)
                .overlay_closable(false)
                .on_ok(|_, _, _| false)
                .on_cancel(move |_, _, cx| {
                    let _ = cancel.update(cx, |this, _| this.closing = Closing::No);
                    true
                })
                .footer(
                    div()
                        .flex()
                        .gap_2()
                        .justify_end()
                        .child(
                            Button::new("stay")
                                .label("Stay")
                                .on_click(move |_, window, cx| {
                                    let _ = stay.update(cx, |this, _| this.closing = Closing::No);
                                    window.close_dialog(cx);
                                }),
                        )
                        .child(Button::new("quit").danger().label("Quit").on_click(
                            move |_, window, cx| {
                                let _ = quit.update(cx, |this, cx| this.release_copies(cx));
                                window.remove_window();
                            },
                        )),
                )
        });
    }

    fn release_copies(&self, cx: &App) {
        self.model.read(cx).session.release_scratch(
            self.opening_files != 0
                || !self.editing.is_empty()
                || !self.editing.left_behind().is_empty(),
        );
    }
}

/// The close report when the task saving the session didn't finish. Every check it had
/// started is failed so its file doesn't stay marked in flight forever.
fn interrupted_close(error: tokio::task::JoinError, started: &[OpenedFile]) -> Closed {
    let error: anyhow::Error = error.into();
    let detail = format!("{error:#}");
    Closed {
        checks: started
            .iter()
            .map(|file| {
                (
                    file.id,
                    Check::Failed {
                        failure: Failure::plain(format!(
                            "Couldn't save your changes to “{}” back to the vault: closing was \
                             interrupted.",
                            file.item.name
                        ))
                        .with_detail(detail.clone()),
                        seen: file.seen,
                    },
                )
            })
            .collect(),
        saved: Err(Failure::new(
            "Couldn't finish saving before closing.",
            &error,
        )),
    }
}
