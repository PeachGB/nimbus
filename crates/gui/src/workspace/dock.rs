//! Commands over the live dock. A restore creates fresh entities, so only panel ids discovered
//! in today's tree can be used to select or move a tab.

use super::*;
use gpui_component::dock::{BasePanelView, DockLayout, InsertTarget, PanelId};
use std::sync::Arc;

pub(super) const REGIONS: [(DockPlacement, &str); 4] = [
    (DockPlacement::Center, "Centre"),
    (DockPlacement::Left, "Left"),
    (DockPlacement::Right, "Right"),
    (DockPlacement::Bottom, "Bottom"),
];

pub(super) type Handle = Arc<dyn BasePanelView>;

pub(super) fn placement(kind: Kind) -> DockPlacement {
    match kind {
        Kind::Vaults => DockPlacement::Left,
        Kind::Browser => DockPlacement::Center,
        Kind::Details => DockPlacement::Right,
        Kind::Transfers | Kind::Sync => DockPlacement::Bottom,
    }
}

impl Workspace {
    pub(super) fn members(&self, cx: &App) -> Vec<(DockPlacement, Handle)> {
        let dock = self.dock.read(cx);
        REGIONS
            .iter()
            .flat_map(|(place, _)| {
                dock.layout(*place)
                    .into_iter()
                    .flat_map(|tree| tree.panels())
                    .filter_map(|id| Some((*place, dock.panel(id)?.clone())))
            })
            .collect()
    }

    pub(super) fn browsers(&self, cx: &App) -> Vec<Handle> {
        self.members(cx)
            .into_iter()
            .map(|(_, panel)| panel)
            .filter(|panel| panel.panel_name(cx) == Kind::Browser.name())
            .collect()
    }

    pub(super) fn reset(&self, window: &mut Window, cx: &mut App) {
        let mut panel =
            |kind, cx: &mut App| panels::create(kind, self.model.clone(), None, window, cx);
        let mut regions = Vec::new();
        for (place, kinds) in [
            (DockPlacement::Center, &[Kind::Browser][..]),
            (DockPlacement::Left, &[Kind::Vaults]),
            (DockPlacement::Right, &[Kind::Details]),
            (DockPlacement::Bottom, &[Kind::Transfers, Kind::Sync]),
        ] {
            let mut tabs = DockLayout::tabs();
            for kind in kinds {
                tabs = tabs.panel_view(panel(*kind, cx), cx);
            }
            regions.push((place, tabs));
        }
        self.dock.update(cx, |dock, cx| {
            for (place, tabs) in regions {
                dock.set_dock(place, tabs, window, cx);
                if place != DockPlacement::Center {
                    if !dock.is_dock_open(place) {
                        dock.toggle_dock(place, window, cx);
                    }
                    let size = if place == DockPlacement::Bottom {
                        170.
                    } else {
                        220.
                    };
                    dock.set_dock_size(place, gpui::px(size), window, cx);
                }
            }
        });
        let _ = self.focus_browser(Some(0), window, cx);
    }

    /// Focuses the browser at `index` (or the first one), returning the panel chosen. The
    /// caller keeps the handle because focus events update `Model::displayed` only later.
    pub(super) fn focus_browser(
        &self,
        index: Option<usize>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Handle> {
        let browsers = self.browsers(cx);
        if let Some(panel) = index
            .and_then(|i| browsers.get(i))
            .or_else(|| browsers.first())
        {
            let id = panel.panel_id(cx);
            self.dock
                .update(cx, |dock, cx| dock.select_panel(id, window, cx));
            panel.focus_handle(cx).focus(window, cx);
            Some(panel.clone())
        } else {
            self.focus.focus(window, cx);
            None
        }
    }

    pub(super) fn reveal(&self, kind: Kind, window: &mut Window, cx: &mut App) -> Handle {
        let focused = self.model.read(cx).focused_id(cx);
        let members = self.members(cx);
        let mut matching = members
            .iter()
            .filter(|(_, panel)| panel.panel_name(cx) == kind.name());
        let existing = matching
            .clone()
            .find(|(_, p)| Some(p.panel_id(cx)) == focused)
            .or_else(|| matching.next());
        let (place, panel) = existing.cloned().unwrap_or_else(|| {
            (
                placement(kind),
                panels::create(kind, self.model.clone(), None, window, cx),
            )
        });
        self.place(&panel, place, window, cx);
        panel
    }

    pub(super) fn place(
        &self,
        panel: &Handle,
        place: DockPlacement,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.dock.update(cx, |dock, cx| {
            dock.add_panel_view(panel.clone(), place, None, window, cx);
            if place != DockPlacement::Center && !dock.is_dock_open(place) {
                dock.toggle_dock(place, window, cx);
            }
            dock.select_panel(panel.panel_id(cx), window, cx);
        });
        panel.focus_handle(cx).focus(window, cx);
    }

    pub(super) fn new_browser(&self, split: bool, window: &mut Window, cx: &mut App) {
        let model = self.model.read(cx);
        let old = model
            .focused_id(cx)
            .or_else(|| self.browsers(cx).first().map(|p| p.panel_id(cx)));
        let old = old.and_then(|id| {
            self.members(cx)
                .into_iter()
                .find(|(_, p)| p.panel_id(cx) == id)
        });
        let tab = old.as_ref().and_then(|(_, p)| match p.dump(cx).info {
            gpui_component::dock::PanelInfo::Panel(value) => layout::TabState::from_value(&value),
            _ => None,
        });
        let panel = panels::create(Kind::Browser, self.model.clone(), tab, window, cx);
        let place = old
            .as_ref()
            .map(|(p, _)| *p)
            .unwrap_or(DockPlacement::Center);
        self.place(&panel, place, window, cx);
        self.dock.update(cx, |dock, cx| {
            let Some((_, old)) = old else { return };
            let Some(node) = dock
                .layout(place)
                .and_then(|tree| tree.find_panel_node(old.panel_id(cx)))
            else {
                return;
            };
            let id = panel.panel_id(cx);
            if split {
                dock.split_at(node, id, gpui_base::Placement::Right, window, cx);
            } else {
                dock.move_panel(
                    id,
                    InsertTarget::Tabs {
                        node,
                        ix: None,
                        activate: true,
                    },
                    window,
                    cx,
                );
            }
        });
        panel.focus_handle(cx).focus(window, cx);
    }

    pub(super) fn close_panel(&self, id: PanelId, window: &mut Window, cx: &mut App) {
        self.dock.update(cx, |dock, cx| {
            if let Some(p) = dock.panel(id).cloned() {
                panels::remove(dock, p.as_ref(), window, cx);
            }
        });
        if window.focused(cx).is_none() {
            self.focus.focus(window, cx);
        }
    }
}
