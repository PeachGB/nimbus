//! File commands are dispatched through the focused browser. Menu entries and toolbar buttons
//! share the shortcut handler so a command always uses the same selection and clipboard.

use gpui::{
    App, AppContext as _, Context, Entity, ExternalPaths, InteractiveElement, KeyBinding, Styled,
    WeakEntity, Window,
};
use gpui::{div, prelude::*};
use gpui_component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    menu::{DropdownMenu, PopupMenu, PopupMenuItem},
};

use super::BrowserTab;
use crate::action::{self, Action};
use crate::browser::{EntryKind, Item, Location};
use crate::opener::OpenIn;
use crate::transfer::{Clipboard, Dest, Kind, Op, Operation, Source, Step};

mod prompts;

#[derive(gpui::Action, Clone, PartialEq)]
#[action(namespace = nimbus_browser, no_json)]
pub(super) struct Command(Action);

gpui::actions!(nimbus_browser, [ClearSelection]);

pub(super) fn bind(cx: &mut App) {
    let keys = action::SHORTCUTS.iter().map(|&(action, key)| {
        action::bind_shortcut(&key.keystroke(), Command(action), "NimbusBrowser", cx)
    });
    let keys: Vec<_> = keys.collect();
    cx.bind_keys(keys);
    cx.bind_keys([KeyBinding::new(
        "escape",
        ClearSelection,
        Some("NimbusBrowser"),
    )]);
}

impl BrowserTab {
    fn command_context(&self, cx: &App) -> action::Context {
        let selected = self.browser.selection.len();
        let kind = self
            .browser
            .selection
            .first()
            .and_then(|name| self.browser.entry(name))
            .map(|entry| entry.kind);
        action::Context {
            in_vault: self.browser.location.vault.is_some() && self.pending.is_none(),
            selected,
            can_paste: self.model.read(cx).clipboard().is_some(),
            one_folder: selected == 1 && kind == Some(EntryKind::Folder),
            one_file: selected == 1 && kind == Some(EntryKind::File),
        }
    }

    pub(super) fn clear_selection(
        &mut self,
        _: &ClearSelection,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.browser.clear_selection();
        self.remember_focus(cx);
        cx.notify();
    }

    pub(super) fn command(
        &mut self,
        command: &Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let action = command.0;
        if self.pending.is_some() {
            return;
        }
        // My vaults can open a vault with Enter, but has no file commands.
        if action == Action::Open {
            if self.browser.selection.len() == 1
                && let Some(entry) = self
                    .browser
                    .selection
                    .first()
                    .and_then(|n| self.browser.entry(n))
            {
                if entry.is_container() {
                    self.open(self.browser.location.child(&entry.name), window, cx);
                } else if let Some(item) = self.browser.item(entry) {
                    self.emit_operation(Operation::Open(item, OpenIn::DefaultApp), cx);
                }
            }
            return;
        }
        if !action.is_enabled(self.command_context(cx)) {
            return;
        }
        self.focus.focus(window, cx);
        let items = self.browser.selected_items();
        let dest = self.browser.location.clone();
        match action {
            Action::OpenWith => {
                if let [item] = items.as_slice() {
                    self.emit_operation(Operation::Open(item.clone(), OpenIn::ChooseApp), cx);
                }
            }
            Action::Cut | Action::Copy => {
                self.model.update(cx, |model, cx| {
                    model.set_clipboard(Clipboard {
                        items,
                        cut: action == Action::Cut,
                    });
                    cx.notify();
                });
            }
            Action::Paste => self.paste(dest, cx),
            Action::PasteInto => {
                if let [item] = items.as_slice() {
                    self.paste(dest.child(&item.name), cx);
                }
            }
            Action::SelectAll => {
                self.browser.select_all();
                self.remember_focus(cx);
                cx.notify();
            }
            Action::NewFolder | Action::NewFile => {
                let op = if action == Action::NewFolder {
                    Op::NewFolder { dest }
                } else {
                    Op::NewFile { dest }
                };
                self.ask_name(op, window, cx);
            }
            Action::Rename => {
                if let [item] = items.as_slice() {
                    self.ask_name(Op::Rename { item: item.clone() }, window, cx);
                }
            }
            Action::Delete => self.confirm_delete(items, window, cx),
            Action::UploadFiles | Action::UploadFolder | Action::Download => {
                self.pick_paths(action, items, dest, window, cx);
            }
            Action::Open => {}
        }
    }

    pub(super) fn open_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.command(&Command(Action::Open), window, cx);
    }

    fn paste(&self, destination: Location, cx: &mut App) {
        let Some((id, clipboard)) = self.model.read(cx).clipboard() else {
            return;
        };
        let operation = Operation::Plan {
            kind: if clipboard.cut {
                Kind::Move
            } else {
                Kind::Copy
            },
            sources: sources(clipboard.items.clone()),
            dest: Dest::Vault(destination),
            cut: clipboard.cut.then_some(id),
        };
        self.emit_operation(operation, cx);
    }

    pub(super) fn emit_operation(&self, operation: Operation, cx: &mut App) {
        emit(&self.model, operation, cx);
    }

    fn pick_paths(
        &self,
        action: Action,
        items: Vec<Item>,
        dest: Location,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Capture the destination now. The picker can outlive navigation or the tab itself.
        let picker = rfd::AsyncFileDialog::new()
            .set_title(action.label())
            .set_parent(window);
        let Some(vault) = dest.vault.clone() else {
            return;
        };
        let version = self.model.read(cx).forgotten_version(&vault);
        let model = self.model.downgrade();
        cx.spawn(async move |_, cx| {
            let operation = match action {
                Action::UploadFiles => picker.pick_files().await.map(|files| Operation::Upload {
                    paths: files.iter().map(|file| file.path().to_path_buf()).collect(),
                    dest,
                }),
                Action::UploadFolder => picker.pick_folder().await.map(|dir| Operation::Upload {
                    paths: vec![dir.path().to_path_buf()],
                    dest,
                }),
                Action::Download => picker.pick_folder().await.map(|dir| Operation::Plan {
                    kind: Kind::Download,
                    sources: sources(items),
                    dest: Dest::Local(dir.path().to_path_buf()),
                    cut: None,
                }),
                _ => None,
            };
            if let Some(operation) = operation {
                let _ = model.update(cx, |model, cx| {
                    if model.forgotten_version(&vault) == version {
                        cx.emit(operation);
                    } else {
                        model.activity.push(
                            crate::notice::Level::Warning,
                            format!("The vault “{vault}” was forgotten while the picker was open."),
                            None,
                            chrono::Local::now(),
                        );
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub(super) fn context_menu(
        weak: &WeakEntity<Self>,
        item: Option<&str>,
        menu: PopupMenu,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let Some(tab) = weak.upgrade() else {
            return menu;
        };
        tab.update(cx, |tab, cx| {
            if let Some(item) = item {
                if !tab.browser.is_selected(item) {
                    tab.browser.select_only(item.to_owned());
                }
            } else {
                tab.browser.clear_selection();
            }
            tab.focus.focus(window, cx);
            tab.remember_focus(cx);
            cx.notify();
            tab.build_menu(menu, action::menu(item.is_some()), cx)
        })
    }

    fn build_menu(
        &self,
        mut menu: PopupMenu,
        actions: impl IntoIterator<Item = Option<Action>>,
        cx: &App,
    ) -> PopupMenu {
        let context = self.command_context(cx);
        menu = menu.action_context(self.focus.clone());
        let mut separator = false;
        for action in actions {
            if let Some(action) = action {
                let open_vault = action == Action::Open
                    && self.browser.location.vault.is_none()
                    && self.pending.is_none()
                    && context.selected == 1;
                if !open_vault && !action.is_enabled(context) {
                    continue;
                }
                if std::mem::take(&mut separator) {
                    menu = menu.separator();
                }
                let item = PopupMenuItem::new(action.label()).action(Box::new(Command(action)));
                menu = menu.item(if action == Action::Delete {
                    item.danger()
                } else {
                    item
                });
            } else if !menu.is_empty() {
                separator = true;
            }
        }
        menu
    }

    pub(super) fn file_controls(&self, cx: &Context<Self>) -> impl IntoElement {
        let new = cx.weak_entity();
        let files = new.clone();
        let focus_new = self.focus.clone();
        let focus_files = self.focus.clone();
        div()
            .flex()
            .items_center()
            .gap_1()
            .when(self.browser.location.vault.is_some(), |row| {
                row.child(
                    Button::new("new-item")
                        .small()
                        .outline()
                        .label("New")
                        .dropdown_menu(move |menu, window, cx| {
                            focus_new.focus(window, cx);
                            let Some(tab) = new.upgrade() else {
                                return menu;
                            };
                            tab.read(cx).build_menu(
                                menu,
                                [
                                    Some(Action::NewFolder),
                                    Some(Action::NewFile),
                                    None,
                                    Some(Action::UploadFiles),
                                    Some(Action::UploadFolder),
                                ],
                                cx,
                            )
                        }),
                )
                .child(
                    Button::new("file-actions")
                        .small()
                        .ghost()
                        .label("Actions")
                        .dropdown_menu(move |menu, window, cx| {
                            focus_files.focus(window, cx);
                            let Some(tab) = files.upgrade() else {
                                return menu;
                            };
                            let mut actions = action::menu(true);
                            actions.push(Some(Action::Paste));
                            actions.push(Some(Action::SelectAll));
                            tab.read(cx).build_menu(menu, actions, cx)
                        }),
                )
            })
    }
}

/// The dragged values use absolute vault addresses, so inactive tab headers and sidebar
/// vault roots can accept them without moving or first activating the source tab.
#[derive(Clone)]
pub(in crate::panels) struct DraggedItems(Vec<Item>);

pub(super) struct DragLabel(usize);

impl Render for DragLabel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_1()
            .rounded_md()
            .bg(cx.theme().popover)
            .text_color(cx.theme().popover_foreground)
            .child(if self.0 == 1 {
                "1 item".into()
            } else {
                format!("{} items", self.0)
            })
    }
}

impl BrowserTab {
    pub(super) fn drag_items(&self, name: &str) -> Option<DraggedItems> {
        let entry = self.browser.entry(name)?;
        let items = if self.browser.is_selected(name) {
            self.browser.selected_items()
        } else {
            vec![self.browser.item(entry)?]
        };
        (!items.is_empty() && self.pending.is_none()).then_some(DraggedItems(items))
    }
}

impl DraggedItems {
    pub(super) fn label(&self, cx: &mut App) -> Entity<DragLabel> {
        cx.new(|_| DragLabel(self.0.len()))
    }

    pub(in crate::panels) fn drop_into(
        &self,
        destination: Location,
        model: &Entity<super::Model>,
        window: &Window,
        cx: &mut App,
    ) {
        let items: Vec<_> = self
            .0
            .iter()
            .filter(|item| {
                destination.vault.as_deref() != Some(&item.vault)
                    || !destination.path.starts_with(&item.path)
            })
            .cloned()
            .collect();
        if !items.is_empty() {
            let kind = if window.modifiers().secondary(cx) {
                Kind::Copy
            } else {
                Kind::Move
            };
            emit(
                model,
                Operation::Plan {
                    kind,
                    sources: sources(items),
                    dest: Dest::Vault(destination),
                    cut: None,
                },
                cx,
            );
        }
    }
}

/// Attach the same internal and system drop handlers to every navigable folder surface.
pub(in crate::panels) fn folder_drop_target<E: InteractiveElement + Styled>(
    target: E,
    mut location: Location,
    model: &Entity<super::Model>,
    cx: &App,
) -> E {
    let Some(vault) = location.vault.clone() else {
        return target;
    };
    // A drop destination built from a name alone (a vault in the sidebar or in My vaults) is
    // bound to its current registration when the target is drawn, so the drop carries that
    // binding rather than resolving the name again when the plan runs.
    if location.binding.is_none()
        && let Ok(binding) = model.read(cx).session.app().bind(&vault)
    {
        location.binding = Some(binding);
    }
    let model = model.clone();
    let upload_model = model.clone();
    let upload_location = location.clone();
    let highlight = cx.theme().drop_target;
    target
        .drag_over::<DraggedItems>(move |style, _, _, _| style.bg(highlight))
        .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(highlight))
        .on_drop(move |items: &DraggedItems, window, cx| {
            items.drop_into(location.clone(), &model, window, cx);
        })
        .on_drop(move |paths: &ExternalPaths, _, cx| {
            emit(
                &upload_model,
                Operation::Upload {
                    paths: paths.paths().to_vec(),
                    dest: upload_location.clone(),
                },
                cx,
            );
        })
}

fn sources(items: Vec<Item>) -> Vec<Source> {
    items.into_iter().map(Source::Vault).collect()
}

fn emit(model: &Entity<super::Model>, operation: Operation, cx: &mut App) {
    model.update(cx, |_, cx| cx.emit(operation));
}

fn enqueue(model: &Entity<super::Model>, title: String, steps: Vec<Step>, cx: &mut App) {
    emit(model, Operation::Enqueue { title, steps }, cx);
}
