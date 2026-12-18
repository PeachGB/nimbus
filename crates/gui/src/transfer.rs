//! Planning a change to the vaults: which nimbus-core call each item becomes, and what happens
//! when an item's name is already taken where it's going. Pure, so the collision rules are
//! tested without a vault; [`crate::jobs`] runs the steps a plan produces.
//!
//! The rule for a name that's taken is that nimbus never overwrites anything on its own:
//!
//! - **Copying into the folder the item is already in** makes a copy beside it, named like
//!   `notes (2).txt`, without asking. That's the only thing a copy there can mean.
//! - **Moving into the folder the item is already in** does nothing.
//! - Anything else asks: **Keep both** (the new one gets the next free `name (n)`), **Skip**,
//!   or, only when a file would replace a file that was already there, **Replace**. A folder is
//!   never replaced or merged: that can't be undone if it goes wrong half-way. Nor is an item
//!   this same batch put there (two `notes.txt` from different folders): one would just
//!   overwrite the other.
//! - The user can apply their answer to every remaining clash of the same plan.
//! - On macOS and Windows, names that differ only in case (`notes.txt`, `Notes.txt`) clash:
//!   those systems' own disks treat them as one file, so writing one would replace the other.
//!   On macOS the comparison also recognizes canonically equivalent Unicode spellings.
//!   The rule is applied there whatever the destination vault is, since telling which vaults
//!   fold case isn't possible from here; on other systems case tells names apart.

use std::path::PathBuf;

use crate::browser::{Item, Location};
use crate::notice::Failure;
use crate::opener::OpenIn;

/// Whether names that differ only in case are treated as the same name (see the module docs).
pub const FOLD_CASE: bool = cfg!(any(target_os = "macos", target_os = "windows"));

/// Whether `a` and `b` name the same item in one folder, folding case if `fold_case`.
pub fn same_name(a: &str, b: &str, fold_case: bool) -> bool {
    use nimbus_core::app::destination_name_key;

    a == b || (fold_case && destination_name_key(a) == destination_name_key(b))
}

/// What Cut or Copy picked up, to be moved or copied on the next Paste. Items are addressed by
/// vault and path, so a paste reaches them from anywhere, another vault included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clipboard {
    pub items: Vec<Item>,
    /// Move (cut) rather than copy on paste.
    pub cut: bool,
}

/// A file action issued by a browser tab. Targets and sources are captured at the point of the
/// gesture so a picker, menu or collision question can outlive the active tab's location.
#[derive(Debug, Clone)]
pub enum Operation {
    Enqueue {
        title: String,
        steps: Vec<Step>,
    },
    Plan {
        kind: Kind,
        sources: Vec<Source>,
        dest: Dest,
        cut: Option<u64>,
    },
    Upload {
        paths: Vec<PathBuf>,
        dest: Location,
    },
    Open(Item, OpenIn),
}

impl Clipboard {
    /// A cut can survive a partial batch. Remove only items whose moves finished, keeping their
    /// relative order together with items the user skipped in the collision dialog.
    pub fn finish_moves(&mut self, moved: &[Item]) {
        if self.cut {
            self.items.retain(|item| !moved.contains(item));
        }
    }
}

/// One nimbus-core call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub op: Op,
    /// The name the result gets: the destination name for a transfer, the new name for a
    /// rename, the folder's name for a new folder, the item's own name for a delete.
    pub name: String,
    /// Whether it may replace an existing file of the same name.
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// A file or folder from this computer into a vault folder.
    Upload {
        local: PathBuf,
        dest: Location,
    },
    /// A vault item into a folder on this computer.
    Download {
        item: Item,
        dest: PathBuf,
    },
    Copy {
        item: Item,
        dest: Location,
    },
    Move {
        item: Item,
        dest: Location,
    },
    /// Deletes the item, with everything inside it for a folder: only ever planned after the
    /// user confirmed it by name.
    Delete {
        item: Item,
    },
    Rename {
        item: Item,
    },
    NewFolder {
        dest: Location,
    },
    NewFile {
        dest: Location,
    },
    /// An edited local copy being saved beside the version it clashed with.
    KeepEdit {
        local: PathBuf,
        dest: Location,
    },
}

impl Step {
    /// What the step is doing, for the progress panel and for failure messages.
    pub fn describe(&self) -> String {
        match &self.op {
            Op::Upload { .. } => format!("Uploading “{}”", self.name),
            Op::Download { .. } => format!("Downloading “{}”", self.name),
            Op::Copy { item, .. } => format!("Copying “{}”", item.name),
            Op::Move { item, .. } => format!("Moving “{}”", item.name),
            Op::Delete { item } => format!("Deleting “{}”", item.name),
            Op::Rename { item } => format!("Renaming “{}” to “{}”", item.name, self.name),
            Op::NewFolder { .. } => format!("Creating the folder “{}”", self.name),
            Op::NewFile { .. } => format!("Creating the file “{}”", self.name),
            Op::KeepEdit { .. } => format!("Saving your edit as “{}”", self.name),
        }
    }

    /// Listings that might have changed. A failed move can still have written its destination,
    /// so callers refresh these after both successes and failures.
    pub fn affected(&self) -> Vec<Location> {
        match &self.op {
            Op::Upload { dest, .. }
            | Op::Copy { dest, .. }
            | Op::NewFolder { dest }
            | Op::NewFile { dest }
            | Op::KeepEdit { dest, .. } => vec![dest.clone()],
            Op::Move { item, dest } => vec![item.parent(), dest.clone()],
            Op::Delete { item } | Op::Rename { item } => vec![item.parent()],
            Op::Download { .. } => Vec::new(),
        }
    }
}

/// Which way a transfer goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Upload,
    Download,
    Copy,
    Move,
}

/// Something to transfer: a path on this computer (upload) or a vault item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Local { path: PathBuf, is_folder: bool },
    Vault(Item),
}

impl Source {
    pub fn name(&self) -> String {
        match self {
            Source::Local { path, .. } => path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            Source::Vault(item) => item.name.clone(),
        }
    }

    fn is_folder(&self) -> bool {
        match self {
            Source::Local { is_folder, .. } => *is_folder,
            Source::Vault(item) => item.is_folder(),
        }
    }
}

/// Where a transfer goes: a vault folder, or a folder on this computer for a download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dest {
    Vault(Location),
    Local(PathBuf),
}

/// A name already in the destination folder, and whether it's a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Existing {
    pub name: String,
    pub is_folder: bool,
}

/// A name taken at the destination: one that was there, or one this plan has used.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Taken {
    existing: Existing,
    /// Whether this plan placed it. Replacing that would overwrite another item of the same
    /// batch (two `notes.txt` from different folders), never what the user meant.
    by_plan: bool,
}

/// How the user answered a clash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    Replace,
    KeepBoth,
    Skip,
}

/// A clash the user has to settle before the plan can go on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub name: String,
    /// Whether Replace is on offer: only a file replacing a file.
    pub can_replace: bool,
}

/// What's left of a plan: either a question, or the finished steps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    Ask(Conflict),
    Done(Vec<Step>),
}

/// A transfer being planned: the sources not yet placed, the names taken at the destination
/// so far (including the ones this plan has used), and the steps decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub kind: Kind,
    pub dest: Dest,
    sources: Vec<Source>,
    taken: Vec<Taken>,
    steps: Vec<Step>,
    /// The answer to apply to every remaining clash, once the user ticked "do this for all".
    for_all: Option<Resolution>,
    /// Items left out for a reason the user should hear, e.g. a folder moved into itself.
    pub refused: Vec<String>,
    pub preparation_failures: Vec<Failure>,
    /// Whether names differing only in case clash: [`FOLD_CASE`], but settable so the rule
    /// is tested on every platform.
    fold_case: bool,
}

impl Plan {
    /// A plan to transfer `sources` to `dest`, where `existing` is what `dest` holds now.
    pub fn new(kind: Kind, sources: Vec<Source>, dest: Dest, existing: Vec<Existing>) -> Self {
        Plan {
            kind,
            dest,
            sources: sources.into_iter().rev().collect(),
            taken: existing
                .into_iter()
                .map(|existing| Taken {
                    existing,
                    by_plan: false,
                })
                .collect(),
            steps: Vec::new(),
            for_all: None,
            refused: Vec::new(),
            preparation_failures: Vec::new(),
            fold_case: FOLD_CASE,
        }
    }

    /// Places every source it can on its own, and stops at the first clash that needs the
    /// user, or returns the finished steps.
    pub fn advance(&mut self) -> Next {
        while let Some(source) = self.sources.last().cloned() {
            let name = source.name();
            if let Some(reason) = self.refusal(&source) {
                self.refused.push(reason);
                self.sources.pop();
                continue;
            }
            if self.is_in_place(&source) {
                match self.kind {
                    // Moving something to where it already is: nothing to do.
                    Kind::Move => {
                        self.sources.pop();
                        continue;
                    }
                    // A copy beside the original is the only thing this can mean.
                    _ => {
                        self.sources.pop();
                        self.place(source, Resolution::KeepBoth);
                        continue;
                    }
                }
            }
            let Some(taken) = self
                .taken
                .iter()
                .find(|t| same_name(&t.existing.name, &name, self.fold_case))
            else {
                self.sources.pop();
                self.place_as(source, name, false);
                continue;
            };
            let can_replace = !taken.existing.is_folder && !source.is_folder() && !taken.by_plan;
            match self.for_all {
                Some(Resolution::Replace) if !can_replace => {}
                Some(resolution) => {
                    self.sources.pop();
                    self.place(source, resolution);
                    continue;
                }
                None => {}
            }
            return Next::Ask(Conflict { name, can_replace });
        }
        Next::Done(std::mem::take(&mut self.steps))
    }

    /// The same plan, answering every clash with Keep both instead of asking: for saving an
    /// edited copy beside the version it clashed with.
    pub fn keeping_both(mut self) -> Self {
        self.for_all = Some(Resolution::KeepBoth);
        self
    }

    /// What the progress panel calls the job this plan becomes, with `count` items.
    pub fn title(&self, count: usize) -> String {
        let verb = match self.kind {
            Kind::Upload => "Uploading",
            Kind::Download => "Downloading",
            Kind::Copy => "Copying",
            Kind::Move => "Moving",
        };
        match count {
            1 => format!("{verb} 1 item"),
            n => format!("{verb} {n} items"),
        }
    }

    /// Settles the clash [`Self::advance`] asked about. `for_all` applies the same answer to the
    /// clashes still to come (Replace only where it's on offer; the others still ask).
    pub fn resolve(&mut self, resolution: Resolution, for_all: bool) {
        if for_all {
            self.for_all = Some(resolution);
        }
        if let Some(source) = self.sources.pop() {
            self.place(source, resolution);
        }
    }

    fn place(&mut self, source: Source, resolution: Resolution) {
        let name = source.name();
        match resolution {
            Resolution::Skip => {}
            Resolution::Replace => self.place_as(source, name, true),
            Resolution::KeepBoth => {
                let taken: Vec<&str> = self
                    .taken
                    .iter()
                    .map(|t| t.existing.name.as_str())
                    .collect();
                let free = unique_name(&name, &taken, self.fold_case);
                self.place_as(source, free, false);
            }
        }
    }

    fn place_as(&mut self, source: Source, name: String, force: bool) {
        let is_folder = source.is_folder();
        let op = match (source, &self.dest, self.kind) {
            (Source::Local { path, .. }, Dest::Vault(dest), _) => Op::Upload {
                local: path,
                dest: dest.clone(),
            },
            (Source::Vault(item), Dest::Local(dest), _) => Op::Download {
                item,
                dest: dest.clone(),
            },
            (Source::Vault(item), Dest::Vault(dest), Kind::Move) => Op::Move {
                item,
                dest: dest.clone(),
            },
            (Source::Vault(item), Dest::Vault(dest), _) => Op::Copy {
                item,
                dest: dest.clone(),
            },
            // A local path into a local folder isn't a nimbus transfer.
            (Source::Local { .. }, Dest::Local(_), _) => return,
        };
        // A replacement also consumes the name for this batch. A second source with the same
        // name must not replace the first source's result.
        if force {
            if let Some(taken) = self
                .taken
                .iter_mut()
                .find(|taken| same_name(&taken.existing.name, &name, self.fold_case))
            {
                taken.by_plan = true;
            }
        } else {
            self.taken.push(Taken {
                existing: Existing {
                    name: name.clone(),
                    is_folder,
                },
                by_plan: true,
            });
        }
        self.steps.push(Step { op, name, force });
    }

    /// Whether `source` is already in the destination folder.
    fn is_in_place(&self, source: &Source) -> bool {
        match (source, &self.dest) {
            (Source::Vault(item), Dest::Vault(dest)) => item.parent() == *dest,
            _ => false,
        }
    }

    /// Why `source` can't go to the destination at all, in words for the user.
    fn refusal(&self, source: &Source) -> Option<String> {
        let (Source::Vault(item), Dest::Vault(dest)) = (source, &self.dest) else {
            return None;
        };
        let inside =
            dest.vault.as_deref() == Some(item.vault.as_str()) && dest.path.starts_with(&item.path);
        inside.then(|| format!("“{}” can't go inside itself.", item.name))
    }
}

/// The first of `name (2)`, `name (3)`, … not in `taken` (compared by [`same_name`]),
/// keeping the extension last (`notes (2).txt`), the way desktop file managers number copies.
pub fn unique_name(name: &str, taken: &[&str], fold_case: bool) -> String {
    let (stem, extension) = split_extension(name);
    (2..)
        .map(|n| format!("{stem} ({n}){extension}"))
        .find(|candidate| !taken.iter().any(|t| same_name(t, candidate, fold_case)))
        .unwrap_or_else(|| name.to_string())
}

/// `notes.txt` into `("notes", ".txt")`. A leading dot is part of the name, not an extension
/// (`.bashrc` stays whole), and a name without a dot has no extension.
fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    }
}

#[cfg(test)]
#[path = "tests/transfer.rs"]
mod tests;
