//! The supporting panels read the shared model. Vault clicks go through the workspace so they
//! can reopen a closed browser, while Details always reads the selection of the last focused tab.
use super::browser_tab::commands::folder_drop_target;
use super::{Kind, Model, OpenLocation, SyncAction, VaultAction};
use crate::browser::{EntryKind, HOME_LABEL, Location};
use crate::format::{modified_label_now, size_label};
use crate::icons::Icon;
use gpui::{prelude::*, *};
use gpui_base::dock::PanelEvent;
use gpui_component::{
    ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    dock::{BasePanel, Panel},
    menu::{ContextMenuExt as _, PopupMenuItem},
};

pub(super) struct SidePanel {
    kind: Kind,
    model: Entity<Model>,
    focus: FocusHandle,
    pub(super) preview: super::preview::PreviewState,
}

impl SidePanel {
    pub(super) fn new(
        kind: Kind,
        model: Entity<Model>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        cx.observe(&model, |panel, model, cx| {
            if panel.kind == Kind::Details {
                panel.update_preview(&model, cx);
            }
            cx.notify();
        })
        .detach();
        if kind == Kind::Transfers {
            cx.on_focus_in(&focus, window, |this: &mut Self, _, cx| {
                this.model.update(cx, |model, cx| {
                    model.activity.mark_seen();
                    cx.notify();
                });
            })
            .detach();
        }
        let mut panel = Self {
            kind,
            model,
            focus,
            preview: Default::default(),
        };
        // A reopened Details panel may already have a selected file and receive no further
        // model notification before its first frame, so start the preview here.
        if kind == Kind::Details {
            let model = panel.model.clone();
            panel.update_preview(&model, cx);
        }
        panel
    }

    fn vaults(&self, cx: &mut Context<Self>) -> Div {
        let model = self.model.read(cx);
        let mut vaults = model.vaults.clone();
        vaults.extend(model.registered_vaults.iter().cloned());
        vaults.sort();
        vaults.dedup();
        let destinations = std::iter::once((HOME_LABEL.to_owned(), Location::home(), true, false))
            .chain(vaults.into_iter().map(|name| {
                let location = Location::vault_root(&name);
                let available = model.vaults.contains(&name);
                let registered = model.registered_vaults.contains(&name);
                (name, location, available, registered)
            }));
        let focused = model.focused_location(cx);
        let theme = cx.theme();
        let (hover, active, active_text, ring) = (
            theme.list_hover,
            theme.sidebar_accent,
            theme.sidebar_accent_foreground,
            theme.ring,
        );
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                Button::new("new-vault")
                    .primary()
                    .small()
                    .label("New Vault")
                    .on_click(cx.listener(|panel, _, _, cx| {
                        panel.model.update(cx, |_, cx| cx.emit(VaultAction::New));
                    })),
            )
            .child(
                Button::new("add-existing-vault")
                    .small()
                    .label("Add Existing…")
                    .on_click(cx.listener(|panel, _, _, cx| {
                        panel
                            .model
                            .update(cx, |_, cx| cx.emit(VaultAction::AddExisting));
                    })),
            )
            .children(destinations.enumerate().map(
                |(i, (name, location, available, registered))| {
                    let selected = focused
                        .as_ref()
                        .is_some_and(|at| at.vault == location.vault);
                    let hover = if selected { active } else { hover };
                    let row = div()
                        .id(("vault", i))
                        .focusable()
                        .tab_index(0)
                        .role(Role::Button)
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(transparent_black())
                        .focus_visible(move |style| style.border_color(ring))
                        .when(selected, |row| {
                            row.bg(active).text_color(active_text).font_semibold()
                        })
                        .when(available, |row| row.cursor_pointer())
                        .hover(move |d| d.bg(hover))
                        .child(img(Icon::Vault.path()).size(px(18.)).flex_shrink_0())
                        .child(div().min_w_0().truncate().child(name.clone()))
                        .when(!available, |row| {
                            row.child(div().text_xs().child("Unavailable"))
                        })
                        .when(available, |row| {
                            folder_drop_target(row, location.clone(), &self.model, cx)
                        })
                        .on_click(cx.listener(move |panel, _, _, cx| {
                            if available {
                                panel
                                    .model
                                    .update(cx, |_, cx| cx.emit(OpenLocation(location.clone())));
                            }
                        }));
                    if registered {
                        let model = self.model.clone();
                        row.context_menu(move |menu, _, _| {
                            let model = model.clone();
                            let name = name.clone();
                            menu.item(PopupMenuItem::new("Forget Vault").on_click(
                                move |_, _, cx| {
                                    model.update(cx, |_, cx| {
                                        cx.emit(VaultAction::Forget(name.clone()))
                                    });
                                },
                            ))
                        })
                        .into_any_element()
                    } else {
                        row.into_any_element()
                    }
                },
            ))
    }

    fn details(&self, cx: &App) -> Div {
        let browser = self.model.read(cx).focused();
        let Some(tab) = browser.as_ref().map(|tab| &tab.read(cx).browser) else {
            return div().child("Select a file or folder to see its details.");
        };
        if tab.selection.len() > 1 {
            return div().child(format!("{} items selected", tab.selection.len()));
        }
        let Some(entry) = tab.selection.first().and_then(|name| tab.entry(name)) else {
            return div().child("Select a file or folder to see its details.");
        };
        let kind = match entry.kind {
            EntryKind::File => "File",
            EntryKind::Folder => "Folder",
            EntryKind::Vault => "Vault",
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(entry.name.clone())
            .child(kind)
            .child(tab.location.title())
            .when_some(entry.size, |d, bytes| d.child(size_label(bytes)))
            .when_some(entry.modified, |d, time| {
                d.child(format!("Modified {}", modified_label_now(time)))
            })
            .child(self.preview.render(cx))
    }

    fn activity(&self, cx: &App) -> Div {
        let model = self.model.read(cx);
        let activity = &model.activity;
        div()
            .flex()
            .flex_col()
            .gap_2()
            .when_some(model.jobs.running(), |d, job| {
                d.child(self.transfer_progress(job, model.jobs.waiting(), cx))
            })
            .when(activity.is_empty() && model.jobs.is_idle(), |d| {
                d.child("No activity yet.")
            })
            .children(activity.newest_first().map(|entry| {
                let mut summary = entry.summary.clone();
                if entry.count > 1 {
                    summary.push_str(&format!(" (×{})", entry.count));
                }
                div()
                    .flex()
                    .flex_col()
                    .child(format!(
                        "{} · {:?} · {}",
                        entry.at.format("%H:%M"),
                        entry.level,
                        summary
                    ))
                    .when_some(entry.detail.clone(), |d, detail| {
                        d.child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(detail),
                        )
                    })
            }))
    }

    fn transfer_progress(&self, job: &crate::jobs::Job, waiting: usize, cx: &App) -> Div {
        use gpui_component::progress::Progress;

        let current = job.current().map(|step| step.describe());
        let muted = cx.theme().muted_foreground;
        div()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .rounded_md()
            .bg(cx.theme().background)
            .child(div().font_semibold().child(job.title.clone()))
            .child(
                Progress::new("transfer-progress")
                    .w_full()
                    .accessibility_label(job.title.clone())
                    .value(job.fraction() * 100.0),
            )
            .child(div().text_sm().text_color(muted).child(format!(
                "{} of {} items complete",
                job.done,
                job.steps.len()
            )))
            .when_some(current, |panel, current| {
                panel.child(div().text_sm().child(current))
            })
            .when_some(job.file.as_ref(), |panel, file| {
                let count = match file.size {
                    Some(total) => format!("{} / {}", size_label(file.sent), size_label(total)),
                    None => size_label(file.sent),
                };
                panel.child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child(format!("{} · {count}", file.name)),
                )
            })
            .when(waiting > 0, |panel| {
                panel.child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child(format!("{waiting} queued")),
                )
            })
    }

    fn sync(&self, cx: &App) -> Div {
        let model = self.model.read(cx);
        let peers = crate::sync::peer_vaults(&model.vaults);
        let sync = &model.sync;
        let background = cx.theme().background;
        let muted = cx.theme().muted_foreground;
        // Each row's buttons need their own element id: gpui shares pending mouse-down state
        // between elements with the same id, so one row would swallow another row's click.
        let rows = peers.iter().enumerate().map(|(i, name)| {
            let busy = sync.is_busy(name);
            let outcome = sync.outcome(name);
            let push = self.model.clone();
            let pull = self.model.clone();
            let push_name = name.clone();
            let pull_name = name.clone();
            let name = name.clone();
            div()
                .flex()
                .flex_col()
                .gap_1()
                .p_2()
                .rounded_md()
                .bg(background)
                .child(div().font_semibold().child(name.clone()))
                .child(
                    div()
                        .flex()
                        .gap_1()
                        .child(
                            Button::new(("sync-push", i))
                                .debug_selector(|| format!("nimbus-sync-push-{name}"))
                                .small()
                                .label("Push")
                                .disabled(busy)
                                .on_click(move |_, _, cx| {
                                    push.update(cx, |_, cx| {
                                        cx.emit(SyncAction::Push(push_name.clone()))
                                    });
                                }),
                        )
                        .child(
                            Button::new(("sync-pull", i))
                                .debug_selector(|| format!("nimbus-sync-pull-{name}"))
                                .small()
                                .label("Pull")
                                .disabled(busy)
                                .on_click(move |_, _, cx| {
                                    pull.update(cx, |_, cx| {
                                        cx.emit(SyncAction::Pull(pull_name.clone()))
                                    });
                                }),
                        ),
                )
                .when(busy, |row| row.child(div().text_sm().child("Syncing…")))
                .when_some(outcome, |row, outcome| {
                    row.child(sync_summary(&name, outcome, muted))
                })
        });
        div()
            .flex()
            .flex_col()
            .gap_2()
            .when(peers.is_empty(), |d| {
                d.child(
                    "No vaults to sync with. Add a vault to push your files to it or pull from it.",
                )
            })
            .children(rows)
    }
}

/// The panel's rendering of a finished sync: the counts, one line per conflict, and a hint that
/// newer destination files were skipped only when a rerun with force could actually overwrite
/// them. The destination is the peer vault for a push and the local working vault for a pull.
fn sync_summary(vault: &str, outcome: &crate::sync::Outcome, muted: gpui::Hsla) -> Div {
    let report = &outcome.report;
    div()
        .flex()
        .flex_col()
        .text_sm()
        .child(format!(
            "{} copied, {} unchanged",
            report.copied.len(),
            report.unchanged
        ))
        .children(report.conflicts.iter().map(|conflict| {
            div()
                .text_color(muted)
                .child(format!("{} — {}", conflict.id, conflict.reason))
        }))
        .when(report.has_forceable_conflicts(), |row| {
            row.child(div().text_color(muted).child(format!(
                "Files newer in {} were left as they are.",
                outcome.direction.destination(vault)
            )))
        })
}

impl BasePanel for SidePanel {
    fn panel_name(&self) -> &'static str {
        self.kind.name()
    }
}
impl Panel for SidePanel {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.model.read(cx).activity.unseen_errors();
        if self.kind == Kind::Transfers && count > 0 {
            format!("{} ({count})", self.kind.label())
        } else {
            self.kind.label().into()
        }
    }
}
impl EventEmitter<PanelEvent> for SidePanel {}
impl Focusable for SidePanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl Render for SidePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match self.kind {
            Kind::Vaults => self.vaults(cx),
            Kind::Details => self.details(cx),
            Kind::Transfers => self.activity(cx),
            Kind::Sync => self.sync(cx),
            Kind::Browser => unreachable!("the browser has its own panel type"),
        };
        let theme = cx.theme();
        let (background, foreground) = match self.kind {
            Kind::Vaults => (theme.sidebar, theme.sidebar_foreground),
            _ => (theme.group_box, theme.group_box_foreground),
        };
        div()
            .id(self.kind.name())
            .size_full()
            .text_sm()
            .bg(background)
            .text_color(foreground)
            .p_2()
            .overflow_y_scroll()
            .track_focus(&self.focus)
            .child(content)
    }
}
