//! The View menu works even when the last browser or side panel has been closed. Its move
//! command addresses the chosen panel by id so two browser tabs can be rearranged separately.

use super::dock::REGIONS;
use super::*;
use super::{decrypt, keygen};
use gpui::{KeyBinding, actions};
use gpui_component::{
    ActiveTheme, Sizable as _,
    button::{Button, ButtonVariants as _},
    menu::{DropdownMenu, PopupMenu, PopupMenuItem},
};

actions!(
    nimbus,
    [
        NewBrowser,
        SplitBrowser,
        ShowVaults,
        ShowBrowser,
        ShowDetails,
        ShowTransfers,
        ShowSync,
        ResetLayout
    ]
);

pub(crate) fn bind(cx: &mut App) {
    cx.bind_keys([
        crate::action::bind_shortcut("secondary-t", NewBrowser, "Workspace", cx),
        crate::action::bind_shortcut("secondary-\\", SplitBrowser, "Workspace", cx),
        KeyBinding::new("alt-1", ShowVaults, Some("Workspace")),
        KeyBinding::new("alt-2", ShowBrowser, Some("Workspace")),
        KeyBinding::new("alt-3", ShowDetails, Some("Workspace")),
        KeyBinding::new("alt-4", ShowTransfers, Some("Workspace")),
        KeyBinding::new("alt-5", ShowSync, Some("Workspace")),
    ]);
}

impl Workspace {
    /// The Tools menu: standalone crypt tools that need no vault, reachable even when no
    /// browser is open.
    fn tools_menu(&self, cx: &Context<Self>) -> impl IntoElement {
        let weak = cx.weak_entity();
        Button::new("tools-menu")
            .ghost()
            .small()
            .label("Tools")
            .dropdown_menu(move |menu, _, _| {
                let new_key = weak.clone();
                let decrypt_file = weak.clone();
                menu.item(
                    PopupMenuItem::new("New Key…").on_click(move |_, window, cx| {
                        let _ = new_key.update(cx, |workspace, cx| {
                            let model = workspace.model.clone();
                            keygen::open(model, window, cx);
                        });
                    }),
                )
                .item(
                    PopupMenuItem::new("Decrypt File…").on_click(move |_, window, cx| {
                        let _ = decrypt_file.update(cx, |workspace, cx| {
                            let model = workspace.model.clone();
                            decrypt::open(model, window, cx);
                        });
                    }),
                )
            })
    }

    fn view_menu(&self, cx: &Context<Self>) -> impl IntoElement {
        let weak = cx.weak_entity();
        let focus = self.focus.clone();
        Button::new("view-menu")
            .ghost()
            .small()
            .label("View")
            .dropdown_menu(move |menu, window, cx| {
                let menu = menu
                    .action_context(focus.clone())
                    .menu("New browser tab", Box::new(NewBrowser))
                    .menu("Split browser side by side", Box::new(SplitBrowser))
                    .separator()
                    .menu("Vaults", Box::new(ShowVaults))
                    .menu("Browser", Box::new(ShowBrowser))
                    .menu("Details", Box::new(ShowDetails))
                    .menu("Transfers & activity", Box::new(ShowTransfers))
                    .menu("Sync", Box::new(ShowSync))
                    .separator();
                let Some(workspace) = weak.upgrade() else {
                    return menu;
                };
                let members = workspace.read(cx).members(cx);
                let theme_workspace = weak.clone();
                let mut menu = menu
                    .submenu("Theme", window, cx, move |menu, _, cx| {
                        let Some(workspace) = theme_workspace.upgrade() else {
                            return menu;
                        };
                        workspace.read(cx).theme_menu(menu, theme_workspace.clone())
                    })
                    .separator();
                for (place, panel) in members {
                    let id = panel.panel_id(cx);
                    let name = match panel.dump(cx).info {
                        gpui_component::dock::PanelInfo::Panel(value)
                            if panel.panel_name(cx) == Kind::Browser.name() =>
                        {
                            layout::TabState::from_value(&value)
                                .map(|s| s.location().title())
                                .unwrap_or_else(|| "Browser".into())
                        }
                        _ => [Kind::Vaults, Kind::Details, Kind::Transfers, Kind::Sync]
                            .iter()
                            .find(|k| k.name() == panel.panel_name(cx))
                            .map(|k| k.label())
                            .unwrap_or("Panel")
                            .into(),
                    };
                    let region = REGIONS
                        .iter()
                        .find(|(p, _)| *p == place)
                        .map(|(_, s)| *s)
                        .unwrap_or("");
                    let weak = weak.clone();
                    menu = menu.submenu(
                        format!("{name} ({region})"),
                        window,
                        cx,
                        move |mut menu: PopupMenu, _, _| {
                            for (to, label) in REGIONS.into_iter().filter(|(to, _)| *to != place) {
                                let weak = weak.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(format!("Move to {label}")).on_click(
                                        move |_, window, cx| {
                                            let _ = weak.update(cx, |this, cx| {
                                                let panel = this.dock.read(cx).panel(id).cloned();
                                                if let Some(panel) = panel {
                                                    this.place(&panel, to, window, cx);
                                                }
                                            });
                                        },
                                    ),
                                );
                            }
                            let weak = weak.clone();
                            menu.separator()
                                .item(PopupMenuItem::new("Close panel").on_click(
                                    move |_, window, cx| {
                                        let _ = weak.update(cx, |this, cx| {
                                            this.close_panel(id, window, cx)
                                        });
                                    },
                                ))
                        },
                    );
                }
                menu.separator().menu("Reset layout", Box::new(ResetLayout))
            })
    }
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let errors = self.model.read(cx).activity.unseen_errors();
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .track_focus(&self.focus)
            .key_context("Workspace")
            .on_action(cx.listener(|this, _: &NewBrowser, w, cx| this.new_browser(false, w, cx)))
            .on_action(cx.listener(|this, _: &SplitBrowser, w, cx| this.new_browser(true, w, cx)))
            .on_action(cx.listener(|this, _: &ResetLayout, w, cx| this.reset(w, cx)))
            .on_action(cx.listener(|this, _: &ShowBrowser, w, cx| {
                this.reveal(Kind::Browser, w, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowVaults, w, cx| {
                this.reveal(Kind::Vaults, w, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowDetails, w, cx| {
                this.reveal(Kind::Details, w, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowTransfers, w, cx| {
                this.reveal(Kind::Transfers, w, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowSync, w, cx| {
                this.reveal(Kind::Sync, w, cx);
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .px_2()
                    .py_1()
                    .gap_1()
                    .bg(cx.theme().title_bar)
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(self.view_menu(cx))
                    .child(self.tools_menu(cx))
                    .child(
                        Button::new("new-tab")
                            .ghost()
                            .small()
                            .label("New tab")
                            .on_click(cx.listener(|this, _, w, cx| this.new_browser(false, w, cx))),
                    )
                    .when(errors > 0, |row| {
                        row.child(
                            Button::new("show-errors")
                                .small()
                                .label(format!("Errors ({errors})"))
                                .on_click(cx.listener(|this, _, w, cx| {
                                    this.reveal(Kind::Transfers, w, cx);
                                })),
                        )
                    }),
            )
            .child(div().flex_1().min_h_0().child(self.dock.clone()))
    }
}
