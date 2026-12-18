//! Dock panel factories and window-wide data. The dock owns each browser entity. Keeping a
//! weak reference to the last focused browser lets the sidebar and details follow it without
//! holding an old tab alive after a layout is loaded.

use std::sync::Arc;

use chrono::Local;
use gpui::{App, AppContext as _, Context, Entity, EventEmitter, WeakEntity, Window};
use gpui_base::dock::{DockArea, PanelId, PanelInfo, PanelView};
use gpui_component::dock::{panel_handle, register_panel};

use crate::activity::Activity;
use crate::browser::Location;
use crate::jobs::Jobs;
use crate::layout::TabState;
use crate::session::{Report, Session, VaultChange};
use crate::transfer::{Clipboard, Operation};

mod browser_tab;
mod preview;
mod sidebar;
use browser_tab::BrowserTab;
use sidebar::SidePanel;

/// Persisted panel names are part of the layout file format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Vaults,
    Browser,
    Details,
    Transfers,
    Sync,
}

impl Kind {
    pub const ALL: [Self; 5] = [
        Self::Vaults,
        Self::Browser,
        Self::Details,
        Self::Transfers,
        Self::Sync,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Self::Vaults => "VaultsPanel",
            Self::Browser => "BrowserTab",
            Self::Details => "DetailsPanel",
            Self::Transfers => "TransfersPanel",
            Self::Sync => "SyncPanel",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Vaults => "Vaults",
            Self::Browser => "File browser",
            Self::Details => "Details",
            Self::Transfers => "Transfers & activity",
            Self::Sync => "Sync",
        }
    }
}

/// A sidebar click asks the workspace to bring a browser forward, creating one if necessary.
pub struct OpenLocation(pub Location);

/// Registry controls can open a modal regardless of which dock hosts the Vaults panel.
pub enum VaultAction {
    New,
    AddExisting,
    Forget(String),
    Created(String),
}

/// A Sync panel button: push or pull the named peer vault against the local vault.
pub enum SyncAction {
    Push(String),
    Pull(String),
}

pub struct Model {
    pub session: Session,
    pub activity: Activity,
    pub jobs: Jobs,
    clipboard: Option<Clipboard>,
    clipboard_version: u64,
    forgotten_versions: std::collections::HashMap<String, u64>,
    startup_location: Location,
    startup_listing: Option<Result<Vec<crate::browser::Entry>, crate::notice::Failure>>,
    vaults: Vec<String>,
    registered_vaults: Vec<String>,
    /// The Sync panel's state: busy counts and the last outcome each.
    pub sync: crate::sync::SyncState,
    // Most recently focused last. Splits can leave more than one tab displayed.
    displayed: Vec<WeakEntity<BrowserTab>>,
}

impl EventEmitter<OpenLocation> for Model {}
impl EventEmitter<VaultAction> for Model {}
impl EventEmitter<SyncAction> for Model {}
impl EventEmitter<Operation> for Model {}

impl Model {
    pub fn new(session: Session, report: Report) -> Self {
        let mut activity = Activity::default();
        record(&report, &mut activity);
        Self {
            session,
            activity,
            jobs: Jobs::default(),
            clipboard: None,
            clipboard_version: 0,
            forgotten_versions: Default::default(),
            vaults: report.snapshot.vaults.clone(),
            registered_vaults: report.snapshot.registered_vaults,
            sync: Default::default(),
            startup_location: report.snapshot.location,
            startup_listing: Some(report.snapshot.listing),
            displayed: Vec::new(),
        }
    }

    pub fn set_clipboard(&mut self, contents: Clipboard) {
        self.clipboard_version += 1;
        self.clipboard = Some(contents);
    }

    pub fn clipboard(&self) -> Option<(u64, &Clipboard)> {
        Some((self.clipboard_version, self.clipboard.as_ref()?))
    }

    /// An earlier cut may finish after another Cut or Copy. Its result can only change the
    /// clipboard captured when that paste began.
    pub fn finish_cut(&mut self, version: u64, moved: &[crate::browser::Item]) {
        if self.clipboard_version == version
            && let Some(clipboard) = &mut self.clipboard
        {
            clipboard.finish_moves(moved);
            if clipboard.items.is_empty() {
                self.clipboard = None;
            }
        }
    }

    /// Whether `vault` is one of the currently available vaults. A forgotten vault leaves this
    /// list before any in-flight sync for it finishes, so its completion must not record stale
    /// results.
    pub fn has_vault(&self, vault: &str) -> bool {
        self.vaults.iter().any(|name| name == vault)
    }

    pub fn forgotten_version(&self, vault: &str) -> u64 {
        self.forgotten_versions
            .get(vault)
            .copied()
            .unwrap_or_default()
    }

    pub fn forget_vault_items(&mut self, vault: &str) {
        self.sync.forget(vault);
        *self.forgotten_versions.entry(vault.to_owned()).or_default() += 1;
        if let Some(clipboard) = &mut self.clipboard {
            clipboard.items.retain(|item| item.vault != vault);
            if clipboard.items.is_empty() {
                self.clipboard = None;
            }
        }
    }

    fn focused(&self) -> Option<Entity<BrowserTab>> {
        self.displayed.iter().rev().find_map(WeakEntity::upgrade)
    }

    fn remove_tab(&mut self, id: gpui::EntityId) {
        self.displayed.retain(|tab| tab.entity_id() != id);
    }

    pub fn focused_location(&self, cx: &App) -> Option<Location> {
        Some(self.focused()?.read(cx).browser.location.clone())
    }

    pub fn focused_id(&self, _: &App) -> Option<PanelId> {
        Some(self.focused()?.entity_id().into())
    }

    pub fn registry_changed(&mut self, change: &VaultChange) {
        self.vaults.clone_from(&change.vaults);
        self.registered_vaults.clone_from(&change.registered);
        let now = Local::now();
        self.activity
            .extend_core_warnings(change.warnings.iter().cloned(), now);
        if let Err(failure) = &change.result {
            self.activity.push_failure(failure.clone(), now);
        }
    }

    pub(crate) fn receive(&mut self, report: &Report) {
        record(report, &mut self.activity);
    }
}

fn record(report: &Report, activity: &mut Activity) {
    let now = Local::now();
    activity.extend_core_warnings(report.warnings.iter().cloned(), now);
    for failure in [
        report.failure.as_ref(),
        report.snapshot.listing.as_ref().err(),
    ]
    .into_iter()
    .flatten()
    {
        activity.push_failure(failure.clone(), now);
    }
}

pub fn register(model: Entity<Model>, cx: &mut App) {
    for kind in Kind::ALL {
        let model = model.clone();
        register_panel(cx, kind.name(), move |state, window, cx| {
            let tab = match state.info() {
                PanelInfo::Panel(value) => TabState::from_value(value),
                _ => None,
            };
            create(kind, model.clone(), tab, window, cx)
        });
    }
    browser_tab::bind_keys(cx);
}

pub fn create(
    kind: Kind,
    model: Entity<Model>,
    tab: Option<TabState>,
    window: &mut Window,
    cx: &mut App,
) -> Arc<dyn PanelView> {
    match kind {
        Kind::Browser => panel_handle(BrowserTab::new(model, tab, window, cx)),
        _ => panel_handle(cx.new(|cx| SidePanel::new(kind, model, window, cx))),
    }
}

pub fn navigate(panel: &dyn PanelView, target: Location, window: &mut Window, cx: &mut App) {
    if let Ok(tab) = panel.view().downcast::<BrowserTab>() {
        tab.update(cx, |tab, cx| tab.open(target, window, cx));
    }
}

/// Update Home listings and leave a forgotten vault without bringing hidden tabs forward.
/// Home shown while a vault is being opened is not loaded again here; it is marked stale so a
/// failure of that navigation relists it.
pub fn registry_changed(panel: &dyn PanelView, forgotten: Option<&str>, cx: &mut App) {
    let Ok(tab) = panel.view().downcast::<BrowserTab>() else {
        return;
    };
    tab.update(cx, |tab, cx| {
        let current = tab.browser.location.vault.as_deref();
        let pending = tab
            .pending
            .as_ref()
            .and_then(|location| location.vault.as_deref());
        if forgotten.is_some_and(|name| current == Some(name) || pending == Some(name)) {
            tab.load(Location::home(), true, cx);
        } else if current.is_none() && pending.is_none() {
            tab.load(Location::home(), false, cx);
        } else if current.is_none() {
            // A vault is opening from Home while the registry changed. Relist Home only if
            // that navigation fails, without superseding it.
            tab.mark_shown_stale();
        }
    });
}

/// Reloads a tab showing or loading `vault` after its registration was replaced. The selection
/// belonged to the retired registration, so it is cleared at once and the tab reloads the same
/// vault unbound (at its root) to bind the replacement. Hidden tabs stay hidden; a tab already
/// navigating elsewhere only loses its stale selection.
pub fn registration_replaced(panel: &dyn PanelView, vault: &str, cx: &mut App) {
    let Ok(tab) = panel.view().downcast::<BrowserTab>() else {
        return;
    };
    tab.update(cx, |tab, cx| {
        let showing = tab.browser.location.vault.as_deref() == Some(vault);
        let pending_vault = tab
            .pending
            .as_ref()
            .and_then(|location| location.vault.as_deref());
        if pending_vault.is_some_and(|pending| pending != vault) {
            if showing {
                tab.browser.clear_selection();
                cx.notify();
            }
            return;
        }
        if showing || pending_vault == Some(vault) {
            tab.browser.clear_selection();
            tab.load(Location::vault_root(vault), false, cx);
        }
    });
}

/// Refresh an affected tab in place. A transfer completion must never supersede navigation
/// the user has already started or focus a tab that the user has left. A location captured
/// against a replaced registration must not overwrite the tab's new registration. If the tab
/// is still opening another folder while showing `location`, mark the shown listing stale
/// instead of loading, so a failure of the pending navigation relists the affected folder.
pub fn refresh_at(panel: &dyn PanelView, location: &Location, cx: &mut App) {
    if let Ok(tab) = panel.view().downcast::<BrowserTab>() {
        tab.update(cx, |tab, cx| {
            let showing = tab.pending.as_ref().unwrap_or(&tab.browser.location);
            if showing.same_place(location) && showing.same_registration(location) {
                // Not a restoring load: if this tab is still opening `location` from a
                // different folder and that fails, the listing on screen is kept.
                tab.load(location.clone(), false, cx);
            } else if tab.pending.is_some()
                && tab.browser.location.same_place(location)
                && tab.browser.location.same_registration(location)
            {
                tab.mark_shown_stale();
            }
        });
    }
}

/// Reloads a browser tab at whatever location it is showing or still opening, for a change
/// that may have touched several places at once (a whole-vault sync). Never moves a tab the
/// user is using. The folder shown while another is pending is marked stale first, so it is
/// relisted if that navigation fails.
pub fn reload(panel: &dyn PanelView, cx: &mut App) {
    if let Ok(tab) = panel.view().downcast::<BrowserTab>() {
        tab.update(cx, |tab, cx| {
            tab.mark_shown_stale();
            tab.reload_current(cx);
        });
    }
}

/// What a browser tab shows, read-only for tests outside this module (such as the Workspace
/// sync tests) that cannot name the private tab type.
#[cfg(test)]
#[derive(Debug)]
pub(crate) struct BrowserView {
    pub(crate) location: Location,
    pub(crate) entries: Vec<String>,
    pub(crate) selection: Vec<String>,
    pub(crate) anchor: Option<String>,
    pub(crate) selected_items: usize,
    pub(crate) listing_error: Option<String>,
    pub(crate) pending: Option<Location>,
    /// Grows with every load, so a test can tell a reload from no reload at all.
    pub(crate) generation: u64,
}

#[cfg(test)]
pub(crate) fn browser_view(panel: &dyn PanelView, cx: &App) -> Option<BrowserView> {
    let tab = panel.view().downcast::<BrowserTab>().ok()?;
    let tab = tab.read(cx);
    Some(BrowserView {
        location: tab.browser.location.clone(),
        entries: tab
            .browser
            .entries
            .iter()
            .map(|entry| entry.name.clone())
            .collect(),
        selection: tab.browser.selection.iter().cloned().collect(),
        anchor: tab.browser.anchor.clone(),
        selected_items: tab.browser.selected_items().len(),
        listing_error: tab
            .browser
            .listing_error
            .as_ref()
            .map(|failure| failure.summary.clone()),
        pending: tab.pending.clone(),
        generation: tab.generation,
    })
}

/// DockArea accepts a typed entity for explicit closes, even though listing its panels
/// returns erased handles. These two concrete types cover every factory above.
pub fn remove(
    dock: &mut DockArea,
    panel: &dyn PanelView,
    window: &mut Window,
    cx: &mut Context<DockArea>,
) {
    if let Ok(tab) = panel.view().downcast::<BrowserTab>() {
        dock.remove_panel(tab, window, cx);
    } else if let Ok(side) = panel.view().downcast::<SidePanel>() {
        dock.remove_panel(side, window, cx);
    }
}

#[cfg(test)]
#[path = "../tests/panels.rs"]
mod tests;
