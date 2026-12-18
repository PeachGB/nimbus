//! Keep watching copies opened by other applications. A conflict pauses only its own copy,
//! and Keep Both hands recovery to the same queue as the other writes to a vault.

use std::time::Duration;

use gpui_component::WindowExt;
use gpui_component::button::Button;

use super::*;
use crate::browser::Item;
use crate::dialog::EditChoice;
use crate::editing::Check;
use crate::notice::Failure;
use crate::opener::OpenIn;
use crate::session::StepOutput;

const CHECK_EVERY: Duration = Duration::from_secs(2);

pub(super) fn watch(window: &mut Window, cx: &mut Context<Workspace>) {
    let executor = cx.background_executor().clone();
    cx.spawn_in(window, async move |this, cx| {
        loop {
            executor.timer(CHECK_EVERY).await;
            if this
                .update_in(cx, |this, window, cx| {
                    this.poll_edits(window, cx);
                })
                .is_err()
            {
                return;
            }
        }
    })
    .detach();
}

impl Workspace {
    pub(super) fn open_file(
        &mut self,
        item: Item,
        app: OpenIn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.editing.next_id();
        self.opening_files += 1;
        let session = self.model.read(cx).session.clone();
        let task = crate::runtime::spawn(cx, session.open(id, item, app));
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await.unwrap_or_else(|error| {
                Err(Failure::new("Couldn't open the file.", &error.into()))
            });
            let _ = this.update_in(cx, |this, _, cx| {
                this.opening_files -= 1;
                match result {
                    Ok(Some(file)) => this.editing.add(file),
                    Ok(None) => {}
                    Err(failure) => this.record_failure(failure, cx),
                }
            });
        })
        .detach();
    }

    fn poll_edits(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.forgetting_vault || !matches!(self.closing, Closing::No | Closing::SaveFailed) {
            return;
        }
        for file in self.editing.start_checks() {
            let id = file.id;
            let seen = file.seen;
            let session = self.model.read(cx).session.clone();
            let task = crate::runtime::spawn(cx, session.check_edit(file));
            cx.spawn_in(window, async move |this, cx| {
                let check = task.await.unwrap_or_else(|error| Check::Failed {
                    failure: Failure::new(
                        "Couldn't check the open file for changes.",
                        &error.into(),
                    ),
                    seen,
                });
                let _ = this.update_in(cx, |this, window, cx| {
                    this.apply_edit_check(id, check, cx);
                    this.show_edit_conflict(window, cx);
                });
            })
            .detach();
        }
        self.show_edit_conflict(window, cx);
    }

    pub(super) fn apply_edit_check(&mut self, id: u64, check: Check, cx: &mut App) {
        match &check {
            Check::Saved { .. } => {
                if let Some(file) = self.editing.get(id) {
                    self.record(
                        Level::Info,
                        format!("Saved changes to “{}”.", file.item.name),
                        None,
                        cx,
                    );
                    self.refresh_location(&file.item.parent(), cx);
                }
            }
            Check::Failed { failure, .. } => self.record_failure(failure.clone(), cx),
            _ => {}
        }
        self.editing.apply(id, &check);
        if !self.editing.checks_in_flight()
            && let Some(waiter) = self.close_waiter.take()
        {
            let _ = waiter.send(());
        }
    }

    fn show_edit_conflict(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.closing, Closing::No | Closing::SaveFailed)
            || self.edit_prompt.is_some()
            || window.has_active_dialog(cx)
        {
            return;
        }
        let Some(file) = self.editing.conflict() else {
            return;
        };
        let (id, name, path) = (file.id, file.item.name.clone(), file.path.clone());
        self.edit_prompt = Some(id);
        let screen = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let later = screen.clone();
            let button = |label, choice| {
                let screen = screen.clone();
                Button::new(label)
                    .label(label)
                    .on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        let _ =
                            screen.update(cx, |this, cx| this.resolve_edit(id, choice, window, cx));
                    })
            };
            dialog
                .title("The file changed in the vault")
                .child(format!(
                    "“{name}” changed while you were editing. Your version is at {}.",
                    path.display()
                ))
                .close_button(false)
                .overlay_closable(false)
                .on_ok(|_, _, _| false)
                .on_cancel(move |_, window, cx| {
                    let _ = later.update(cx, |this, cx| {
                        this.resolve_edit(id, EditChoice::Later, window, cx);
                    });
                    true
                })
                .footer(
                    div()
                        .flex()
                        .gap_2()
                        .justify_end()
                        .child(button("Decide Later", EditChoice::Later))
                        .child(button("Keep Both", EditChoice::KeepBoth))
                        .child(button("Replace Theirs With Mine", EditChoice::UseMine)),
                )
        });
    }

    pub(super) fn resolve_edit(
        &mut self,
        id: u64,
        choice: EditChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.editing.get(id).cloned() else {
            self.edit_prompt = None;
            return;
        };
        let session = self.model.read(cx).session.clone();
        match choice {
            EditChoice::Later => {
                self.edit_prompt = None;
                self.keep_copy_after(id, cx);
            }
            EditChoice::KeepBoth => {
                self.begin_plan(cx);
                let task = crate::runtime::spawn(cx, session.plan_keep_edit(file));
                cx.spawn_in(window, async move |this, cx| {
                    let result = task.await.unwrap_or_else(|error| {
                        Err(Failure::new(
                            "Couldn't find a name for your copy.",
                            &error.into(),
                        ))
                    });
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.edit_prompt = None;
                        match result {
                            Ok(step) => {
                                let title = format!("Saving your copy as “{}”", step.name);
                                if let Some(job) = this.enqueue(title, vec![step], None, window, cx)
                                {
                                    this.editing.copying(id, job);
                                }
                            }
                            Err(failure) => {
                                this.record_failure(failure, cx);
                                this.keep_copy_after(id, cx);
                            }
                        }
                        this.finish_plan(cx);
                    });
                })
                .detach();
            }
            EditChoice::UseMine => {
                let task = crate::runtime::spawn(cx, session.overwrite(file));
                cx.spawn_in(window, async move |this, cx| {
                    let result = task.await.unwrap_or_else(|error| {
                        Err(Failure::new("Couldn't save your version.", &error.into()))
                    });
                    let _ = this.update_in(cx, |this, _, cx| {
                        this.edit_prompt = None;
                        match result {
                            Ok((baseline, seen)) => {
                                this.apply_edit_check(id, Check::Saved { baseline, seen }, cx)
                            }
                            Err(failure) => {
                                this.record_failure(failure, cx);
                                this.keep_copy_after(id, cx);
                            }
                        }
                        // The overwrite settled the conflict on the original object.
                        this.editing.resume(id, None);
                    });
                })
                .detach();
            }
        }
    }

    /// The edit stays watched after the queue saves the copy. Any unsuccessful path advertises
    /// and pins the local path instead, so closing the window cannot discard the user's version.
    pub(super) fn finish_edit_copy(
        &mut self,
        job: u64,
        result: Result<StepOutput, Failure>,
        cx: &mut App,
    ) {
        let Some(id) = self.editing.copied_by(job) else {
            return;
        };
        match result {
            Ok(StepOutput::EditSaved { baseline, seen }) => {
                self.editing.resume_saved(id, *baseline, seen)
            }
            _ => self.keep_copy_after(id, cx),
        }
    }

    /// Outstanding editors still hold local copies when their registered source is removed.
    /// Preserve those copies and drop the watchers before that name can be used again.
    pub(super) fn keep_forgotten_edits(&mut self, vault: &str, cx: &mut App) {
        for id in self.editing.files_in(vault) {
            self.keep_copy_after(id, cx);
        }
    }

    fn keep_copy_after(&mut self, id: u64, cx: &mut App) {
        if let Some(kept) = self.editing.keep(id) {
            self.model.read(cx).session.release_scratch(true);
            self.record(
                Level::Warning,
                format!("Your version is kept at {}.", kept.path.display()),
                None,
                cx,
            );
        }
    }
}
