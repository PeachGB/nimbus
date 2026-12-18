//! The window layout file: where every panel is, how big the docks are, where each browser tab
//! was, and the theme, kept between runs in `gui-layout.json` next to nimbus-core's session
//! file.
//!
//! The dock itself is gpui-component's (`DockArea::dump`/`load`); this module only owns the
//! file around it: reading it without ever failing the app (a file that's corrupt, from another
//! version or unreadable falls back to the default layout, with a reason in plain words), and
//! writing it so a crash mid-write can't leave half a file. Each browser tab's own state rides
//! inside the dock's dump as its panel info ([`TabState`]).

use std::io;
use std::path::{Path, PathBuf};

use gpui::Pixels;
use gpui_component::dock::{DockAreaState, DockPlacement, PanelInfo, PanelState};

use serde::{Deserialize, Serialize};

use crate::browser::{Location, ViewMode};
use crate::panels::Kind;

/// The file's format version, also stamped on the dock (`DockArea::new`'s version). Bump it
/// when a layout written by this build would be wrong if read by the next; an older file is then
/// set aside for the default layout instead of being half-understood.
pub const VERSION: usize = 1;

/// The file's name, in the directory nimbus-core keeps its session file in.
pub const FILE_NAME: &str = "gui-layout.json";

/// What's in the file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayoutFile {
    pub version: usize,
    #[serde(default)]
    pub theme: ThemeChoice,
    pub dock: DockAreaState,
    /// The focused browser in dock traversal order. Entity ids only last until the next load.
    #[serde(default)]
    pub focused_browser: Option<usize>,
}

/// The active palette. Keep the scalar forms of the original three choices so older layout
/// files keep the appearance their owner chose.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
    Nord,
    #[serde(rename = "tokyo-night")]
    TokyoNight,
    Custom(String),
}

/// What reading the file found.
#[derive(Debug)]
pub enum Loaded {
    /// No file yet: the first run, or after a reset. The default layout, without a word.
    Missing,
    Layout(Box<LayoutFile>),
    /// There is a file, but it can't be used. The default layout, with this said to the user.
    Unusable(String),
}

/// Where the layout file lives: beside nimbus-core's session file, so it follows the same
/// `$XDG_STATE_HOME` and platform rules. `None` on a system with no state or data directory,
/// where nothing is kept between runs.
pub fn path() -> Option<PathBuf> {
    nimbus_core::app::App::session_file()
        .ok()
        .map(|session| session.with_file_name(FILE_NAME))
}

/// Reads the layout at `path`. Never fails: anything wrong with the file becomes
/// [`Loaded::Unusable`] with a reason the user can read, and the file is left where it is (the
/// next save replaces it).
pub fn read(path: &Path) -> Loaded {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Loaded::Missing,
        Err(e) => {
            return Loaded::Unusable(format!(
                "The saved window layout couldn't be read ({e}), so the default layout is back."
            ));
        }
    };
    parse(&text)
}

/// [`read`]'s check of the file's contents.
pub fn parse(text: &str) -> Loaded {
    // The version first, so a file from another version is reported as that rather than as
    // damaged, even when its dock part has a different shape.
    #[derive(Deserialize)]
    struct Versioned {
        version: Option<usize>,
    }
    match serde_json::from_str::<Versioned>(text) {
        Ok(Versioned {
            version: Some(VERSION),
        }) => {}
        Ok(_) => {
            return Loaded::Unusable(String::from(
                "The saved window layout is from a different version of nimbus, so the default \
                 layout is back.",
            ));
        }
        Err(_) => return damaged(),
    }
    match serde_json::from_str::<LayoutFile>(text) {
        Ok(file) if valid_dock(&file.dock) => Loaded::Layout(Box::new(file)),
        _ => damaged(),
    }
}

/// The toolkit accepts unknown panels as placeholders and silently flattens some malformed
/// trees. Both make a damaged file look like a layout the user chose. Check the shapes our
/// own writer emits before handing any of it to the dock. Empty groups are legitimate after
/// the user closes a panel, and a zero split size is the toolkit's unconstrained-size marker.
fn valid_dock(dock: &DockAreaState) -> bool {
    let sides = [
        (&dock.left_dock, DockPlacement::Left),
        (&dock.right_dock, DockPlacement::Right),
        (&dock.bottom_dock, DockPlacement::Bottom),
    ];
    dock.version == Some(VERSION)
        && valid_group(&dock.center)
        && sides.into_iter().all(|(side, placement)| {
            side.as_ref().is_none_or(|side| {
                side.placement() == placement
                    && valid_size(side.size())
                    && valid_group(side.panel())
            })
        })
}

fn valid_size(size: Pixels) -> bool {
    let size = f32::from(size);
    size.is_finite() && size >= 0.0
}

fn valid_group(group: &PanelState) -> bool {
    match &group.info {
        PanelInfo::Stack { sizes, axis } => {
            group.panel_name == "StackPanel"
                && *axis <= 1
                && sizes.len() == group.children.len()
                && sizes.iter().copied().all(valid_size)
                && group.children.iter().all(valid_group)
        }
        PanelInfo::Tabs { active_index } => {
            group.panel_name == "TabPanel"
                && *active_index < group.children.len().max(1)
                && group.children.iter().all(valid_leaf)
        }
        PanelInfo::Panel(_) => false,
    }
}

fn valid_leaf(leaf: &PanelState) -> bool {
    let PanelInfo::Panel(info) = &leaf.info else {
        return false;
    };
    leaf.children.is_empty()
        && if leaf.panel_name == Kind::Browser.name() {
            TabState::from_value(info).is_some()
        } else {
            [Kind::Vaults, Kind::Details, Kind::Transfers, Kind::Sync]
                .iter()
                .any(|kind| leaf.panel_name == kind.name())
        }
}

fn damaged() -> Loaded {
    Loaded::Unusable(String::from(
        "The saved window layout was damaged, so the default layout is back.",
    ))
}

/// Writes `file` to `path`, creating its directory. Written to a temporary file beside it and
/// renamed over the old one, so the file on disk is always either the old layout or the new.
pub fn write(path: &Path, file: &LayoutFile) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("the layout path has no directory"))?;
    std::fs::create_dir_all(dir)?;
    let json = serde_json::to_vec_pretty(file).map_err(io::Error::other)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    io::Write::write_all(&mut temp, &json)?;
    temp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

/// A browser tab's own part of the layout: where it was and how it showed things.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabState {
    /// `None` for the list of vaults.
    pub vault: Option<String>,
    pub path: String,
    #[serde(default)]
    pub list: bool,
    #[serde(default)]
    pub show_hidden: bool,
}

impl TabState {
    pub fn new(location: &Location, view_mode: ViewMode, show_hidden: bool) -> Self {
        TabState {
            vault: location.vault.clone(),
            path: location.path.to_string_lossy().into_owned(),
            list: view_mode == ViewMode::List,
            show_hidden,
        }
    }

    /// The tab's state from its saved panel info; `None` if it isn't one (a tab saved by an
    /// older build, or edited by hand), and the tab starts at the list of vaults.
    pub fn from_value(value: &serde_json::Value) -> Option<Self> {
        serde_json::from_value(value.clone()).ok()
    }

    pub fn to_value(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or_default()
    }

    /// Where the tab was. A path that isn't absolute (edited by hand) means the vault's root,
    /// and without a vault the path is always `/`.
    pub fn location(&self) -> Location {
        match &self.vault {
            None => Location::home(),
            Some(vault) => {
                let path = PathBuf::from(&self.path);
                Location {
                    vault: Some(vault.clone()),
                    binding: None,
                    path: if path.has_root() {
                        path
                    } else {
                        PathBuf::from("/")
                    },
                }
            }
        }
    }

    pub fn view_mode(&self) -> ViewMode {
        if self.list {
            ViewMode::List
        } else {
            ViewMode::Grid
        }
    }
}

#[cfg(test)]
#[path = "tests/layout.rs"]
mod tests;
