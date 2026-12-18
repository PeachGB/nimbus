//! What the main area shows: where the user is, what's there, and how it's laid out. Pure state
//! with no gpui or nimbus-core calls in it, so every transition is testable on its own; the
//! session (see [`crate::session`]) is what fills it in.

use chrono::{DateTime, Utc};
use nimbus_core::app::VaultRef;
use nimbus_vault::object::Object;
use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::path::{Component, PathBuf};

use crate::notice::Failure;

/// A place the user can be: the list of vaults (no vault), or a directory inside one.
///
/// Navigation always names its *destination* rather than a step relative to wherever the
/// session happens to be, so a request that arrives after another one (a double click on a
/// listing that was being replaced) still goes where the user pointed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    /// The vault, or `None` for the list of all vaults.
    pub vault: Option<String>,
    /// The registration of `vault` that this location was listed or navigated against. A
    /// location built only from a name (a sidebar click, a restored layout or session) leaves
    /// this empty and is bound by name when it is loaded; operations keep the captured binding
    /// instead of resolving the name again.
    pub binding: Option<VaultRef>,
    /// The directory inside `vault`, absolute (`/` is its root). Always `/` without a vault.
    pub path: PathBuf,
}

impl Default for Location {
    fn default() -> Self {
        Location::home()
    }
}

impl Location {
    /// The list of all vaults, where the app starts when there's no session to restore.
    pub fn home() -> Self {
        Location {
            vault: None,
            binding: None,
            path: PathBuf::from("/"),
        }
    }

    /// The root directory of `vault`, to be bound by name when it is loaded.
    pub fn vault_root(vault: impl Into<String>) -> Self {
        Location {
            vault: Some(vault.into()),
            binding: None,
            path: PathBuf::from("/"),
        }
    }

    /// This location with its vault bound to `binding`.
    pub fn with_binding(mut self, binding: VaultRef) -> Self {
        self.binding = Some(binding);
        self
    }

    /// Whether this is the same place as `other`: the same vault (or the vault list) and
    /// folder, regardless of which registration each was listed against. A restored tab's
    /// target is unbound while the same startup location is bound, and it is still that place.
    pub fn same_place(&self, other: &Location) -> bool {
        self.vault == other.vault && self.path == other.path
    }

    /// Whether two locations at the same place were listed against the same registration.
    /// An unbound side (a restored tab before it is bound) is compatible with any binding;
    /// two bound sides must agree, or one belongs to a vault that was replaced under the name.
    pub fn same_registration(&self, other: &Location) -> bool {
        match (&self.binding, &other.binding) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        }
    }

    /// Where opening the entry `name` from here leads: the vault of that name from the list of
    /// vaults, else the subdirectory of that name.
    pub fn child(&self, name: &str) -> Self {
        match &self.vault {
            None => Location::vault_root(name),
            Some(vault) => Location {
                vault: Some(vault.clone()),
                binding: self.binding.clone(),
                path: self.path.join(name),
            },
        }
    }

    /// The trail from the list of vaults down to here, for the breadcrumbs: each step's label and
    /// the location clicking it goes to. The first step is always the list of vaults.
    pub fn crumbs(&self) -> Vec<(String, Location)> {
        let mut crumbs = vec![(String::from(HOME_LABEL), Location::home())];
        let Some(vault) = &self.vault else {
            return crumbs;
        };
        let mut at = Location {
            vault: Some(vault.clone()),
            binding: self.binding.clone(),
            path: PathBuf::from("/"),
        };
        crumbs.push((vault.clone(), at.clone()));
        // Only the names: the root is `/` here but `\` on Windows, and neither is a step.
        for part in self.path.components() {
            let Component::Normal(part) = part else {
                continue;
            };
            let name = part.to_string_lossy().into_owned();
            at = at.child(&name);
            crumbs.push((name, at.clone()));
        }
        crumbs
    }

    /// How the location reads in the window title: `vault:/path`, or the home label.
    pub fn title(&self) -> String {
        match &self.vault {
            None => String::from(HOME_LABEL),
            Some(vault) => format!("{vault}:{}", self.path.display()),
        }
    }
}

/// What the list of vaults is called on screen, in the breadcrumbs and the sidebar.
pub const HOME_LABEL: &str = "My vaults";

/// What sort of thing an [`Entry`] is. The order is the display order: vaults, then folders,
/// then files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum EntryKind {
    /// A registered vault, listed when no vault is open.
    Vault,
    /// A directory inside a vault.
    Folder,
    /// A file inside a vault.
    File,
}

/// One item in the main area, reduced from a vault [`Object`] (or a vault name) to what the
/// view shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub kind: EntryKind,
    /// The payload size; only files have a meaningful one.
    pub size: Option<u64>,
    pub modified: Option<DateTime<Utc>>,
}

impl Entry {
    /// An entry for the registered vault `name`.
    pub fn vault(name: impl Into<String>) -> Self {
        Entry {
            name: name.into(),
            kind: EntryKind::Vault,
            size: None,
            modified: None,
        }
    }

    /// The entry for `object`, or `None` for a vault root, which is never listed as a child.
    pub fn from_object(object: &Object) -> Option<Self> {
        let kind = match object {
            Object::Leaf { .. } => EntryKind::File,
            Object::Branch { .. } => EntryKind::Folder,
            Object::Root { .. } => return None,
        };
        let meta = object.get_meta();
        Some(Entry {
            name: object.get_name(),
            kind,
            // A directory's size is whatever the origin made of it, rarely meaningful.
            size: match kind {
                EntryKind::File => meta.as_ref().and_then(|meta| meta.size),
                _ => None,
            },
            modified: meta.and_then(|meta| meta.modified),
        })
    }

    /// Whether opening this entry goes somewhere (a vault or folder) rather than being a file.
    pub fn is_container(&self) -> bool {
        self.kind != EntryKind::File
    }

    /// Dot-prefixed names, hidden unless the user asks for them, like the TUI does.
    pub fn is_hidden(&self) -> bool {
        self.name.starts_with('.')
    }
}

/// The order names are shown in, everywhere: ignoring case, as a file manager's users expect,
/// with the exact name as the tie-break so the order is stable.
pub fn name_order(a: &str, b: &str) -> Ordering {
    a.to_lowercase()
        .cmp(&b.to_lowercase())
        .then_with(|| a.cmp(b))
}

/// Puts `entries` in display order: by kind (folders before files), then by [`name_order`].
pub fn sort_entries(entries: &mut [Entry]) {
    entries.sort_by(|a, b| {
        a.kind
            .cmp(&b.kind)
            .then_with(|| name_order(&a.name, &b.name))
    });
}

/// How the main area lays entries out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViewMode {
    /// Large tiles, like a cloud drive's default.
    #[default]
    Grid,
    /// One row per entry with size and modified columns.
    List,
}

/// The main area's state.
#[derive(Debug, Default)]
pub struct Browser {
    /// Where the listing below was taken.
    pub location: Location,
    /// Everything at [`Self::location`], in display order; see [`Self::visible`].
    pub entries: Vec<Entry>,
    /// Why the listing couldn't be loaded, shown in place of the entries.
    pub listing_error: Option<Failure>,
    /// Selected entries, by name. Names rather than indices, so a refresh that reorders the
    /// listing keeps the same things selected.
    pub selection: BTreeSet<String>,
    pub view_mode: ViewMode,
    /// Whether dot-prefixed names are listed.
    pub show_hidden: bool,
    /// Where a Shift-click range starts: the last entry clicked without Shift.
    pub anchor: Option<String>,
}

/// What a click on an entry does to the selection, decided by the modifier keys held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Click {
    /// A plain click: this entry alone.
    Only,
    /// Ctrl-click (Cmd on macOS): adds or removes this entry.
    Toggle,
    /// Shift-click: everything from the last plain or Ctrl-clicked entry to this one.
    Range,
}

/// An object addressed by its vault and absolute path rather than by where the user is now, so
/// an action still reaches it after the user navigates elsewhere (a cut that is pasted in
/// another vault, a file being edited in another app).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub vault: String,
    /// The vault registration this item was listed against, kept for every action planned on it.
    pub binding: Option<VaultRef>,
    pub path: PathBuf,
    pub name: String,
    pub kind: EntryKind,
}

impl Item {
    /// The `vault:path` spec nimbus-core's `cp`, `mv`, `rename` and `delete` take. Always
    /// vault-qualified, so it resolves the same wherever the session is.
    pub fn spec(&self) -> String {
        spec(&self.vault, &self.path)
    }

    /// The folder the item is in, carrying the same captured vault binding.
    pub fn parent(&self) -> Location {
        Location {
            vault: Some(self.vault.clone()),
            binding: self.binding.clone(),
            path: self
                .path
                .parent()
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/")),
        }
    }

    pub fn is_folder(&self) -> bool {
        self.kind != EntryKind::File
    }
}

/// The `vault:path` spec for `path` in `vault`.
pub fn spec(vault: &str, path: &std::path::Path) -> String {
    format!("{vault}:{}", path.display())
}

impl Browser {
    /// Replaces what's shown with a fresh listing of `location`. The selection survives only
    /// for entries that are still there, and only when this is the same place: selecting
    /// something and then navigating away shouldn't leave anything selected where you land.
    pub fn show(&mut self, location: Location, listing: Result<Vec<Entry>, Failure>) {
        // Selection is by entry name within a place. A restored tab refreshed after its
        // unbound location is bound is still the same place, so keeping the selection there is
        // deliberate even though the binding changed. Two bound locations for different
        // registrations are not the same listing, though: a selection by name would point at
        // files from a replacement vault.
        if !location.same_place(&self.location) || !self.location.same_registration(&location) {
            self.clear_selection();
        }
        self.location = location;
        match listing {
            Ok(mut entries) => {
                sort_entries(&mut entries);
                self.entries = entries;
                self.listing_error = None;
            }
            Err(failure) => {
                self.entries.clear();
                self.listing_error = Some(failure);
            }
        }
        let present: BTreeSet<&str> = self.entries.iter().map(|e| e.name.as_str()).collect();
        self.selection
            .retain(|name| present.contains(name.as_str()));
        if self.anchor.as_deref().is_some_and(|a| !present.contains(a)) {
            self.anchor = None;
        }
    }

    /// The entries the view draws, after the hidden-file setting.
    pub fn visible(&self) -> impl Iterator<Item = &Entry> {
        self.entries
            .iter()
            .filter(|entry| self.show_hidden || !entry.is_hidden())
    }

    /// The entry called `name` in the current listing.
    pub fn entry(&self, name: &str) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.name == name)
    }

    /// Selects `name` alone, as a single click does.
    pub fn select_only(&mut self, name: String) {
        self.selection.clear();
        self.selection.insert(name.clone());
        self.anchor = Some(name);
    }

    /// Applies a click on `name` to the selection.
    pub fn click(&mut self, name: String, click: Click) {
        match click {
            Click::Only => self.select_only(name),
            Click::Toggle => {
                if !self.selection.remove(&name) {
                    self.selection.insert(name.clone());
                }
                self.anchor = Some(name);
            }
            Click::Range => {
                let order: Vec<&str> = self.visible().map(|e| e.name.as_str()).collect();
                let anchor = self
                    .anchor
                    .as_deref()
                    .and_then(|a| order.iter().position(|n| *n == a));
                let Some(end) = order.iter().position(|n| *n == name) else {
                    return;
                };
                // Without an anchor still on screen, a Shift-click acts like a plain one.
                let start = anchor.unwrap_or(end);
                let (from, to) = (start.min(end), start.max(end));
                self.selection = order[from..=to].iter().map(|n| n.to_string()).collect();
                if anchor.is_none() {
                    self.anchor = Some(name);
                }
            }
        }
    }

    /// Selects every visible entry.
    pub fn select_all(&mut self) {
        self.selection = self.visible().map(|e| e.name.clone()).collect();
    }

    pub fn clear_selection(&mut self) {
        self.selection.clear();
        self.anchor = None;
    }

    /// The selected entries, as [`Item`]s, in display order. Empty in the list of vaults: a
    /// vault isn't an object that can be copied, renamed or deleted.
    pub fn selected_items(&self) -> Vec<Item> {
        self.visible()
            .filter(|entry| self.is_selected(&entry.name))
            .filter_map(|entry| self.item(entry))
            .collect()
    }

    /// `entry`, addressed as an [`Item`]; `None` for a vault.
    pub fn item(&self, entry: &Entry) -> Option<Item> {
        let vault = self.location.vault.clone()?;
        Some(Item {
            vault,
            binding: self.location.binding.clone(),
            path: self.location.path.join(&entry.name),
            name: entry.name.clone(),
            kind: entry.kind,
        })
    }

    pub fn is_selected(&self, name: &str) -> bool {
        self.selection.contains(name)
    }

    /// Hides or shows dot-prefixed names. Hidden entries can't stay selected: an action on the
    /// selection must never reach something the user can't see.
    pub fn set_show_hidden(&mut self, show: bool) {
        self.show_hidden = show;
        if !show {
            self.selection.retain(|name| !name.starts_with('.'));
        }
    }
}

#[cfg(test)]
#[path = "tests/browser.rs"]
mod tests;
