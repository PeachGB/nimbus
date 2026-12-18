//! The window joins the dock, the single core session, and application-wide commands. Panels
//! communicate through the shared model so a tab recreated by layout restore works like a
//! freshly opened one.

mod close;
mod decrypt;
mod dock;
mod edits;
mod keygen;
mod menu;
mod operations;
mod palette;
mod sync;
mod themes;
mod vault_form;
mod vaults;

use self::dock::Handle;
use crate::browser::Location;
use crate::closing::Closing;
use crate::editing::Editing;
use crate::layout::{self, LayoutFile, Loaded, ThemeChoice};
use crate::notice::Level;
use crate::panels::{self, Kind, Model, OpenLocation};
use crate::session::{Report, Session};
use crate::transfer::Operation;
use gpui::{App, Context, Entity, FocusHandle, Window, div, prelude::*};
use gpui_component::dock::{DockArea, DockPlacement, DockSkin};
use std::collections::HashMap;
use std::path::PathBuf;

/// What restoring the window produced: whether a saved layout was loaded, and the browser
/// panel that layout focused (when it has one). Startup navigation uses this handle directly
/// because dock focus events have not reached `Model::displayed` yet, so `focused_id()` would
/// still point at the first browser in dock order rather than the saved focused tab.
struct Restored {
    layout: bool,
    focused_browser: Option<Handle>,
}

pub struct Workspace {
    dock: Entity<DockArea>,
    model: Entity<Model>,
    path: Option<PathBuf>,
    theme: ThemeChoice,
    palettes: palette::Catalog,
    themes_dir: PathBuf,
    importing_theme: bool,
    focus: FocusHandle,
    editing: Editing,
    edit_prompt: Option<u64>,
    cuts: HashMap<u64, Option<u64>>,
    opening_files: usize,
    preparing_transfers: usize,
    forgetting_vault: bool,
    adding_vault: bool,
    close_waiter: Option<futures::channel::oneshot::Sender<()>>,
    /// Wakes the save waiting during close once the transfer queue and any plans being
    /// prepared have no work left. Between two steps of a multi-step job the write gate is
    /// free, so the save alone cannot tell whether more steps are coming.
    queue_waiter: Option<futures::channel::oneshot::Sender<()>>,
    closing: Closing,
}

impl Workspace {
    /// `path` may be absent on a desktop without a state directory. Keeping it explicit
    /// also lets a test restore a real file without touching the owner's layout or session.
    pub fn new(
        session: Session,
        report: Report,
        path: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_themes(
            session,
            report,
            None,
            path,
            palette::default_dir(),
            window,
            cx,
        )
    }

    /// Like [`Self::new`], but `startup` is a folder named on the command line that should
    /// replace the folder saved for the focused browser in a restored layout. The session has
    /// already moved there, so the tab only has to follow.
    pub fn new_with_startup(
        session: Session,
        report: Report,
        startup: Option<Location>,
        path: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_themes(
            session,
            report,
            startup,
            path,
            palette::default_dir(),
            window,
            cx,
        )
    }

    fn with_themes(
        session: Session,
        report: Report,
        startup: Option<Location>,
        path: Option<PathBuf>,
        themes_dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let model = cx.new(|_| Model::new(session, report));
        panels::register(model.clone(), cx);
        cx.observe(&model, |_, _, cx| cx.notify()).detach();
        cx.subscribe_in(
            &model,
            window,
            |this, _, event: &OpenLocation, window, cx| {
                let browser = this.reveal(Kind::Browser, window, cx);
                panels::navigate(browser.as_ref(), event.0.clone(), window, cx);
            },
        )
        .detach();
        cx.subscribe_in(&model, window, Self::vault_action).detach();
        cx.subscribe_in(&model, window, Self::sync_action).detach();
        cx.subscribe_in(
            &model,
            window,
            |this, _, operation: &Operation, window, cx| {
                this.operate(operation.clone(), window, cx);
            },
        )
        .detach();
        let (dock, _) = DockSkin::dock_area("nimbus", Some(layout::VERSION), window, cx);
        dock.update(cx, |dock, cx| dock.set_center_emptiable(true, window, cx));
        let mut workspace = Self {
            dock,
            model,
            path,
            theme: ThemeChoice::System,
            palettes: palette::Catalog::load(&themes_dir),
            themes_dir,
            importing_theme: false,
            focus: cx.focus_handle(),
            editing: Editing::default(),
            edit_prompt: None,
            cuts: HashMap::new(),
            opening_files: 0,
            preparing_transfers: 0,
            forgetting_vault: false,
            adding_vault: false,
            close_waiter: None,
            queue_waiter: None,
            closing: Closing::No,
        };
        menu::bind(cx);
        let restored = workspace.restore(window, cx);
        if restored.layout
            && let Some(location) = startup
        {
            // The saved layout restored tabs elsewhere; the folder named on the command line
            // wins for the saved focused browser, not whichever tab focus events have reached.
            workspace.open_startup(location, restored.focused_browser, window, cx);
        }
        edits::watch(window, cx);
        workspace.apply_theme(window, cx);
        cx.observe_window_appearance(window, |workspace, window, cx| {
            if workspace.theme == ThemeChoice::System {
                workspace.apply_theme(window, cx);
            }
        })
        .detach();
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |this, cx| this.request_close(window, cx))
                .unwrap_or(true)
        });
        workspace
    }

    /// Restores the saved layout or builds the default one. `Restored::layout` says whether
    /// a saved layout was actually loaded (as opposed to the default being built).
    fn restore(&mut self, window: &mut Window, cx: &mut App) -> Restored {
        let loaded = self
            .path
            .as_deref()
            .map(layout::read)
            .unwrap_or(Loaded::Missing);
        let reason = match loaded {
            Loaded::Layout(file) => {
                let LayoutFile {
                    dock,
                    theme,
                    focused_browser,
                    ..
                } = *file;
                if self
                    .dock
                    .update(cx, |d, cx| d.load(dock, window, cx))
                    .is_ok()
                {
                    self.theme = theme;
                    let focused_browser = self.focus_browser(focused_browser, window, cx);
                    return Restored {
                        layout: true,
                        focused_browser,
                    };
                }
                Some(
                    "The saved window layout couldn't be opened, so the default layout is back."
                        .into(),
                )
            }
            Loaded::Unusable(reason) => Some(reason),
            Loaded::Missing => None,
        };
        self.reset(window, cx);
        if let Some(reason) = reason {
            self.record(Level::Warning, reason, None, cx);
        }
        Restored {
            layout: false,
            focused_browser: None,
        }
    }

    /// Moves the saved focused browser (or a new one when the layout closed them all) to
    /// `location` after a restored layout. The tab navigates like a sidebar click, so a folder
    /// that can't be listed still leaves a plain failure in Transfers & activity.
    fn open_startup(
        &self,
        location: Location,
        focused_browser: Option<Handle>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let browser = match focused_browser {
            Some(panel) => panel,
            None => self.reveal(Kind::Browser, window, cx),
        };
        panels::navigate(browser.as_ref(), location, window, cx);
    }

    fn layout_file(&self, cx: &App) -> LayoutFile {
        let focused = self.model.read(cx).focused_id(cx);
        LayoutFile {
            version: layout::VERSION,
            theme: self.theme.clone(),
            dock: self.dock.read(cx).dump(cx),
            focused_browser: self
                .browsers(cx)
                .iter()
                .position(|p| Some(p.panel_id(cx)) == focused),
        }
    }

    fn record(&self, level: Level, summary: String, detail: Option<String>, cx: &mut App) {
        self.model.update(cx, |m, cx| {
            m.activity
                .push(level, summary, detail, chrono::Local::now());
            cx.notify();
        });
    }

    /// Whether anything queued or still being planned will write to a vault. Closing waits
    /// for this so a multi-step job between steps cannot be abandoned by removing the window.
    fn has_pending_work(&self, cx: &App) -> bool {
        !self.model.read(cx).jobs.is_idle() || self.preparing_transfers > 0
    }
}

#[cfg(test)]
#[path = "../tests/workspace.rs"]
mod tests;
