//! One independently navigable tab. A listing request carries a generation so that a late
//! answer cannot replace a newer folder. Failures leave this tab at its own last location,
//! even when another tab was the last one to use the shared core session.

use gpui::{prelude::*, *};
use gpui_base::dock::{PanelEvent, PanelInfo, PanelState};
use gpui_component::dock::{BasePanel, Panel};
use gpui_component::{
    ActiveTheme as _, Selectable as _, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
};

use super::{Kind, Model};
use gpui_component::menu::ContextMenuExt as _;

pub(super) mod commands;
use crate::browser::{Browser, Click, Entry, EntryKind, Location, ViewMode};
use crate::format::{modified_label_now, size_label};
use crate::icons::Icon;
use crate::layout::TabState;
use crate::notice::Failure;
use commands::{ClearSelection, folder_drop_target};

actions!(nimbus_browser, [Refresh, ToggleHidden, ToggleList]);

pub(super) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        crate::action::bind_shortcut("secondary-r", Refresh, "NimbusBrowser", cx),
        crate::action::bind_shortcut("secondary-h", ToggleHidden, "NimbusBrowser", cx),
        crate::action::bind_shortcut("secondary-shift-l", ToggleList, "NimbusBrowser", cx),
    ]);
    commands::bind(cx);
}

pub(super) struct BrowserTab {
    pub(super) browser: Browser,
    model: Entity<Model>,
    focus: FocusHandle,
    pub(super) generation: u64,
    pub(super) pending: Option<Location>,
    /// The shown folder changed while another folder was opening, so it must be relisted if
    /// that navigation fails, without superseding it. Cleared when a listing replaces what is
    /// shown.
    shown_stale: bool,
}

impl BrowserTab {
    pub(super) fn new(
        model: Entity<Model>,
        saved: Option<TabState>,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        let (target, listing) = model.update(cx, |model, _| {
            let mut target = saved
                .as_ref()
                .map(TabState::location)
                .unwrap_or_else(|| model.startup_location.clone());
            // The startup snapshot belongs to the first browser only. A new split or a
            // reopened tab must list its destination again, even at that original location.
            let reuse_startup = target.same_place(&model.startup_location);
            let listing = model.startup_listing.take().filter(|_| reuse_startup);
            // Reusing the startup listing must also reuse its registration binding. A saved
            // layout names the vault only, so leaving the target unbound would make items from
            // this listing look as though they were listed by name against whatever vault
            // later owns that name.
            if reuse_startup && listing.is_some() && target.binding.is_none() {
                target.binding = model.startup_location.binding.clone();
            }
            (target, listing)
        });
        let mut browser = Browser::default();
        let restore = listing.is_none();
        browser.show(target.clone(), listing.unwrap_or_else(|| Ok(Vec::new())));
        if let Some(saved) = saved {
            browser.view_mode = saved.view_mode();
            browser.show_hidden = saved.show_hidden;
        }
        let tab = cx.new(|cx| {
            let focus = cx.focus_handle();
            cx.on_focus_in(&focus, window, |this: &mut Self, _, cx| {
                this.remember_focus(cx)
            })
            .detach();
            Self {
                browser,
                model,
                focus,
                generation: 0,
                pending: None,
                shown_stale: false,
            }
        });
        if restore {
            tab.update(cx, |tab, cx| tab.load(target, true, cx));
        }
        tab
    }

    fn remember_focus(&self, cx: &mut Context<Self>) {
        let focused = cx.weak_entity();
        self.model.update(cx, |model, cx| {
            model.remove_tab(focused.entity_id());
            model.displayed.push(focused);
            cx.notify();
        });
    }

    fn forget(&self, cx: &mut Context<Self>) {
        let id = cx.entity_id();
        self.model.update(cx, |model, cx| {
            model.remove_tab(id);
            cx.notify();
        });
    }

    pub(super) fn open(&mut self, target: Location, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        self.remember_focus(cx);
        self.load(target, false, cx);
    }

    /// Loads `target`. `restoring` marks a load that must replace the listing with a failure
    /// even away from the shown place, such as a tab whose vault was forgotten being sent Home
    /// by `panels::registry_changed`. Else the decision is made now, when the request starts:
    /// a failure replaces the listing only if `target` is the place already shown (a refresh or
    /// reload). A failed navigation to a different folder keeps the old listing and selection
    /// for the activity report to explain, unless the shown folder was marked stale by a change
    /// while that navigation was pending: it is then relisted after the failure so its old
    /// entries cannot stay actionable. A folder that opens but can't be listed is different:
    /// the session has moved there, so the tab follows it and shows the error in place of any
    /// entries. The generation check drops this answer if a newer load starts, and only a
    /// completed load moves `browser.location`, so deciding at the start is still accurate when
    /// the answer arrives.
    pub(super) fn load(&mut self, target: Location, restoring: bool, cx: &mut Context<Self>) {
        let replace_listing = restoring || target.same_place(&self.browser.location);
        self.generation += 1;
        let generation = self.generation;
        self.pending = Some(target.clone());
        let task = crate::runtime::spawn(cx, self.model.read(cx).session.clone().goto(target));
        self.model.update(cx, |_, cx| cx.notify());
        cx.notify();
        cx.spawn(async move |tab, cx| {
            let result = task.await;
            let _ = tab.update(cx, |tab, cx| {
                match result {
                    Ok(report) => {
                        tab.model.update(cx, |model, cx| {
                            model.receive(&report);
                            cx.notify();
                        });
                        if generation != tab.generation {
                            return;
                        }
                        if let Some(failure) = report.failure {
                            if failure.stale {
                                // The session has already returned to My vaults; show its
                                // listing rather than the replacement vault's files.
                                tab.show(report.snapshot.location, report.snapshot.listing);
                            } else {
                                tab.show_listing_failure(failure, replace_listing);
                            }
                        } else {
                            tab.show(report.snapshot.location, report.snapshot.listing);
                        }
                    }
                    Err(error) => {
                        let failure = Failure::plain("This folder couldn't be loaded.")
                            .with_detail(error.to_string());
                        tab.model.update(cx, |model, cx| {
                            model
                                .activity
                                .push_failure(failure.clone(), chrono::Local::now());
                            cx.notify();
                        });
                        if generation != tab.generation {
                            return;
                        }
                        tab.show_listing_failure(failure, replace_listing);
                    }
                }
                tab.pending = None;
                tab.model.update(cx, |_, cx| cx.notify());
                cx.emit(PanelEvent::LayoutChanged);
                cx.notify();
                if tab.shown_stale {
                    // The navigation kept the changed listing on screen. Relist it now without
                    // superseding anything newer: a same-place load always ends in `show`, which
                    // clears the flag, so this cannot loop.
                    tab.load(tab.browser.location.clone(), false, cx);
                }
            });
        })
        .detach();
    }

    /// Replaces what is shown and clears [`Self::shown_stale`]: a fresh listing no longer needs
    /// to be relisted after a navigation fails.
    fn show(&mut self, location: Location, listing: Result<Vec<Entry>, Failure>) {
        self.shown_stale = false;
        self.browser.show(location, listing);
    }

    /// Marks the shown listing as stale when a pending navigation targets a different place, so
    /// it will remain on screen. Call this when the shown folder may have changed behind the
    /// tab while another folder is opening: if that navigation fails, [`Self::show_listing_failure`]
    /// keeps the listing and [`Self::load`]'s completion relists it.
    pub(super) fn mark_shown_stale(&mut self) {
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| !pending.same_place(&self.browser.location))
        {
            self.shown_stale = true;
        }
    }

    /// Shows a failed load in place of the listing when `replace_listing` is set, dropping
    /// stale entries and selection so commands cannot act on items that aren't visible. A
    /// failed navigation to a different folder keeps that listing (the failure is in activity)
    /// unless there is no listing at all to keep. A listing marked stale by
    /// [`Self::mark_shown_stale`] is always kept and relisted by [`Self::load`] instead of
    /// showing the failed navigation's error, even when it is empty.
    fn show_listing_failure(&mut self, failure: Failure, replace_listing: bool) {
        if replace_listing || (self.browser.entries.is_empty() && !self.shown_stale) {
            let location = self.browser.location.clone();
            self.show(location, Err(failure));
        }
    }

    /// Reloads the folder this tab is showing or still opening, keeping a pending navigation's
    /// destination so Refresh and post-sync reloads do not move the tab. A failure here follows
    /// [`Self::load`]'s same-place rule. Callers mark the shown listing stale when a post-sync
    /// change may have touched it while another folder is pending; the user's own Refresh does
    /// not, so it keeps that listing unchanged on a failure.
    pub(super) fn reload_current(&mut self, cx: &mut Context<Self>) {
        let target = self
            .pending
            .clone()
            .unwrap_or_else(|| self.browser.location.clone());
        self.load(target, false, cx);
    }

    fn refresh(&mut self, _: &Refresh, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        self.remember_focus(cx);
        self.reload_current(cx);
    }

    fn toggle_list(&mut self, _: &ToggleList, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        self.browser.view_mode = match self.browser.view_mode {
            ViewMode::List => ViewMode::Grid,
            ViewMode::Grid => ViewMode::List,
        };
        cx.emit(PanelEvent::LayoutChanged);
        cx.notify();
    }

    fn toggle_hidden(&mut self, _: &ToggleHidden, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        self.browser.set_show_hidden(!self.browser.show_hidden);
        self.remember_focus(cx);
        cx.emit(PanelEvent::LayoutChanged);
        cx.notify();
    }

    fn click_entry(
        &mut self,
        name: &str,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !event.standard_click() {
            return;
        }
        self.focus.focus(window, cx);
        let mods = event.modifiers();
        let click = if mods.shift {
            Click::Range
        } else if mods.secondary(cx) {
            Click::Toggle
        } else {
            Click::Only
        };
        self.browser.click(name.to_owned(), click);
        self.remember_focus(cx);
        if event.click_count() == 2 {
            self.open_selected(window, cx);
        }
        cx.notify();
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let list = self.browser.view_mode == ViewMode::List;
        let hidden = self.browser.show_hidden;
        let hidden_label = if hidden {
            "Hide dot files"
        } else {
            "Show dot files"
        };
        let theme = cx.theme();
        div()
            .flex()
            .flex_wrap()
            .gap_1()
            .items_center()
            .child(self.file_controls(cx))
            .min_h(px(37.))
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.group_box)
            .child(self.breadcrumbs(cx))
            .child(
                div()
                    .ml_auto()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        toolbar_button("refresh", Icon::Refresh, "Refresh")
                            .on_click(cx.listener(|tab, _, w, cx| tab.refresh(&Refresh, w, cx))),
                    )
                    .child(
                        toolbar_button("hidden", Icon::Eye, hidden_label)
                            .selected(hidden)
                            .on_click(
                                cx.listener(|tab, _, w, cx| {
                                    tab.toggle_hidden(&ToggleHidden, w, cx)
                                }),
                            ),
                    )
                    .children(
                        [
                            (false, "view-grid", Icon::Grid, "Grid view"),
                            (true, "view-list", Icon::List, "List view"),
                        ]
                        .into_iter()
                        .map(|(show_list, id, icon, label)| {
                            toolbar_button(id, icon, label)
                                .selected(list == show_list)
                                .on_click(cx.listener(move |tab, _, w, cx| {
                                    if (tab.browser.view_mode == ViewMode::List) != show_list {
                                        tab.toggle_list(&ToggleList, w, cx);
                                    }
                                }))
                        }),
                    ),
            )
    }

    fn breadcrumbs(&self, cx: &Context<Self>) -> Div {
        let crumbs = self.browser.location.crumbs();
        let last = crumbs.len() - 1;
        let muted = cx.theme().muted_foreground;
        div().flex().flex_wrap().items_center().min_w_0().children(
            crumbs
                .into_iter()
                .enumerate()
                .map(|(i, (name, destination))| {
                    let drop = destination.clone();
                    let crumb = div()
                        .id(("breadcrumb", i))
                        .flex()
                        .items_center()
                        .min_w_0()
                        .when(i > 0, |d| {
                            d.child(
                                gpui_component::Icon::default()
                                    .path(Icon::Chevron.path())
                                    .size(px(12.))
                                    .text_color(muted),
                            )
                        })
                        .when_else(
                            i == last,
                            |d| {
                                d.child(div().truncate().px_1().font_semibold().child(name.clone()))
                            },
                            |d| {
                                d.child(
                                    Button::new(("crumb", i))
                                        .ghost()
                                        .small()
                                        .label(name.clone())
                                        .on_click(cx.listener(move |tab, _, window, cx| {
                                            tab.open(destination.clone(), window, cx)
                                        })),
                                )
                            },
                        );
                    self.drop_target(crumb, drop, cx)
                }),
        )
    }

    fn tile(&self, index: usize, entry: &Entry, cx: &mut Context<Self>) -> impl IntoElement {
        let is_list = self.browser.view_mode == ViewMode::List;
        let name = entry.name.clone();
        let icon = match entry.kind {
            EntryKind::Vault => Icon::Vault,
            EntryKind::Folder => Icon::Folder,
            EntryKind::File => Icon::File,
        };
        let selected = self.browser.is_selected(&name);
        let menu_name = name.clone();
        let weak = cx.weak_entity();
        let theme = cx.theme();
        let hover = if selected {
            theme.list_active
        } else {
            theme.list_hover
        };
        let (active, selected_border, muted) = (
            theme.list_active,
            theme.list_active_border,
            theme.muted_foreground,
        );
        let tile = div()
            .id(("entry", index))
            .debug_selector(|| format!("nimbus-entry-{}", entry.name))
            .flex()
            .items_center()
            .rounded_md()
            .border_1()
            .border_color(transparent_black())
            .p_2()
            .gap_2()
            .cursor_pointer()
            .hover(move |d| d.bg(hover))
            .when(selected, |d| d.bg(active).border_color(selected_border))
            .when_else(
                is_list,
                |d| d.w_full(),
                |d| d.flex_col().w(px(108.)).min_h(px(76.)),
            )
            .child(img(icon.path()).size(if is_list { px(18.) } else { px(34.) }))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .when(is_list, |d| d.flex_1())
                    .child(name.clone()),
            )
            .when(is_list, |d| {
                d.child(
                    div()
                        .w(px(74.))
                        .text_color(muted)
                        .child(entry.size.map(size_label).unwrap_or_default()),
                )
                .child(
                    div()
                        .w(px(92.))
                        .text_color(muted)
                        .child(entry.modified.map(modified_label_now).unwrap_or_default()),
                )
            })
            .on_click(cx.listener(move |tab, event, w, cx| {
                cx.stop_propagation();
                tab.click_entry(&name, event, w, cx);
            }));
        let tile = tile.when_some(self.drag_items(&entry.name), |tile, items| {
            tile.on_drag(items, |items, _, _, cx| items.label(cx))
        });
        // Tiles occlude the listing for their context menus, so a file row must
        // explicitly accept a drop into the current folder.
        let target = if entry.is_container() {
            self.browser.location.child(&entry.name)
        } else {
            self.browser.location.clone()
        };
        self.drop_target(tile, target, cx)
            .context_menu(move |menu, window, cx| {
                Self::context_menu(&weak, Some(&menu_name), menu, window, cx)
            })
            .occlude(true)
    }
}

fn toolbar_button(id: &'static str, icon: Icon, label: &'static str) -> Button {
    Button::new(id)
        .ghost()
        .small()
        .icon(gpui_component::Icon::default().path(icon.path()))
        .accessibility_label(label)
        .tooltip(label)
}

impl BrowserTab {
    fn drop_target<E: InteractiveElement + Styled>(
        &self,
        target: E,
        location: Location,
        cx: &App,
    ) -> E {
        if self.pending.is_some() {
            target
        } else {
            folder_drop_target(target, location, &self.model, cx)
        }
    }
}

impl BasePanel for BrowserTab {
    fn panel_name(&self) -> &'static str {
        Kind::Browser.name()
    }
    fn set_active(&mut self, active: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !active {
            self.forget(cx);
        } else if self.focus.contains_focused(window, cx)
            || self.model.read(cx).focused_id(cx).is_none()
        {
            self.remember_focus(cx);
        } else {
            let tab = cx.weak_entity();
            self.model.update(cx, |model, _| {
                if !model
                    .displayed
                    .iter()
                    .any(|known| known.entity_id() == tab.entity_id())
                {
                    model.displayed.insert(0, tab);
                }
            });
        }
    }
    fn on_removed(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.forget(cx);
    }
    fn dump(&self, _: &App) -> PanelState {
        let mut state = PanelState::new(self.panel_name());
        state.info = PanelInfo::panel(
            TabState::new(
                &self.browser.location,
                self.browser.view_mode,
                self.browser.show_hidden,
            )
            .to_value(),
        );
        state
    }
}

impl Panel for BrowserTab {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let label = div()
            .id("browser-tab-location")
            .child(self.browser.location.title());
        self.drop_target(label, self.browser.location.clone(), cx)
    }
}

impl EventEmitter<PanelEvent> for BrowserTab {}
impl Focusable for BrowserTab {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for BrowserTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let grid = self.browser.view_mode == ViewMode::Grid;
        let mut entries = div()
            .flex()
            .gap_1()
            .when_else(grid, |d| d.flex_wrap(), |d| d.flex_col());
        for (index, entry) in self.browser.visible().enumerate() {
            entries = entries.child(self.tile(index, entry, cx));
        }
        let (background, ring, muted) = (
            cx.theme().tokens.list,
            cx.theme().ring,
            cx.theme().muted_foreground,
        );
        let body = if self.pending.is_some() {
            div().text_color(muted).child("Loading…")
        } else if let Some(error) = &self.browser.listing_error {
            div().child(error.summary.clone())
        } else if self.browser.visible().next().is_none() {
            div()
                .text_color(muted)
                .child(if self.browser.location.vault.is_some() {
                    "This folder is empty."
                } else {
                    "No vaults are registered."
                })
        } else {
            entries
        };
        let weak = cx.weak_entity();
        div()
            .id("browser")
            .size_full()
            .flex()
            .flex_col()
            .text_sm()
            .bg(background)
            .border_1()
            .border_color(transparent_black())
            .focus_visible(move |style| style.border_color(ring))
            .key_context("NimbusBrowser")
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::refresh))
            .on_action(cx.listener(Self::toggle_list))
            .on_action(cx.listener(Self::toggle_hidden))
            .on_action(cx.listener(Self::command))
            .on_action(cx.listener(Self::clear_selection))
            .child(self.toolbar(cx))
            .child(
                self.drop_target(
                    div()
                        .id("listing")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .p_2()
                        .child(body)
                        .on_click(cx.listener(|tab, _, window, cx| {
                            tab.focus.focus(window, cx);
                            tab.clear_selection(&ClearSelection, window, cx);
                        })),
                    self.browser.location.clone(),
                    cx,
                )
                .context_menu(move |menu, window, cx| {
                    Self::context_menu(&weak, None, menu, window, cx)
                })
                .occlude(true),
            )
    }
}
