//! Files opened in another app: the temp copy each one was written to, and what's known about
//! it, so edits saved there are written back to the vault. Pure state; the checks themselves
//! run through [`crate::session::Session::check_edit`].

use nimbus_vault::object::Object;
use std::path::PathBuf;
use std::time::SystemTime;

use crate::browser::Item;

/// A vault file open in another app.
#[derive(Debug, Clone)]
pub struct OpenedFile {
    /// Identifies it among the open files; unique within a run.
    pub id: u64,
    pub item: Item,
    /// The object as it was when the copy was made, or last written back: what nimbus-core's
    /// `save_edit` compares against to tell whether someone else changed it meanwhile.
    pub baseline: Object,
    /// The temp copy the other app has open.
    pub path: PathBuf,
    /// The copy's state as last handled, so an unchanged copy costs one metadata read.
    pub seen: Seen,
}

/// What a copy on disk looked like when it was last looked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seen {
    pub modified: Option<SystemTime>,
    pub len: u64,
    /// A hash of the content, so a save that wrote the same bytes isn't sent back.
    pub hash: u64,
}

/// What checking a copy found.
#[derive(Debug, Clone)]
pub enum Check {
    /// Nothing new.
    Unchanged,
    /// Saved, but with the same content: only `seen` moves on.
    Touched { seen: Seen },
    /// The edit was written back; `baseline` is the object now, `seen` the copy.
    Saved { baseline: Object, seen: Seen },
    /// The vault's object changed while the user was editing, so the edit was not written.
    ChangedMeanwhile { seen: Seen },
    /// The copy couldn't be read or the vault couldn't be written; it's tried again on the next
    /// change.
    Failed {
        failure: crate::notice::Failure,
        seen: Seen,
    },
}

/// An edited copy that isn't in the vault, kept on disk past the app's exit, with the user told
/// where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    pub name: String,
    pub path: PathBuf,
}

/// The files open in other apps.
#[derive(Debug, Default)]
pub struct Editing {
    files: Vec<OpenedFile>,
    next_id: u64,
    /// Files whose edit clashed and wait on the user: not checked until they answer.
    paused: Vec<u64>,
    /// Files with an edit that isn't in the vault: the last write failed, or clashed.
    unsaved: Vec<u64>,
    /// Files being uploaded beside the vault's version ("Keep both"), with the job doing it.
    /// They stay here, paused, until that job succeeds, so their copy outlives a failure or
    /// the app closing first.
    copying: Vec<(u64, u64)>,
    /// Copies no longer watched whose edit isn't in the vault (see [`Self::keep`]).
    kept: Vec<Kept>,
    /// Files being checked right now. A file isn't checked again until its check is back:
    /// two checks of the same save would both write it, and the second would then find its own
    /// write and call it a clash.
    in_flight: Vec<u64>,
}

impl Editing {
    /// The id the next opened file gets.
    pub fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    pub fn add(&mut self, file: OpenedFile) {
        self.files.retain(|f| f.path != file.path);
        self.files.push(file);
    }

    /// The files to check now (every open file not paused or already being checked), marked
    /// as being checked.
    pub fn start_checks(&mut self) -> Vec<OpenedFile> {
        let due: Vec<OpenedFile> = self
            .files
            .iter()
            .filter(|f| !self.paused.contains(&f.id) && !self.in_flight.contains(&f.id))
            .cloned()
            .collect();
        self.in_flight.extend(due.iter().map(|f| f.id));
        due
    }

    pub fn files_in(&self, vault: &str) -> Vec<u64> {
        self.files
            .iter()
            .filter(|file| file.item.vault == vault)
            .map(|file| file.id)
            .collect()
    }

    pub fn checks_in_flight(&self) -> bool {
        !self.in_flight.is_empty()
    }

    pub fn get(&self, id: u64) -> Option<&OpenedFile> {
        self.files.iter().find(|f| f.id == id)
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// Applies what a check of file `id` found. A clash pauses the file until the user answers.
    pub fn apply(&mut self, id: u64, check: &Check) {
        self.in_flight.retain(|f| *f != id);
        let Some(file) = self.files.iter_mut().find(|f| f.id == id) else {
            return;
        };
        match check {
            Check::Unchanged => {}
            Check::Touched { seen } => file.seen = *seen,
            Check::Saved { baseline, seen } => {
                file.baseline = baseline.clone();
                file.seen = *seen;
                self.unsaved.retain(|u| *u != id);
            }
            Check::ChangedMeanwhile { seen } => {
                file.seen = *seen;
                Self::mark(&mut self.paused, id);
                Self::mark(&mut self.unsaved, id);
            }
            Check::Failed { seen, .. } => {
                file.seen = *seen;
                Self::mark(&mut self.unsaved, id);
            }
        }
    }

    fn mark(ids: &mut Vec<u64>, id: u64) {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }

    /// Records that `job` uploads file `id`'s copy beside the vault's version.
    pub fn copying(&mut self, id: u64, job: u64) {
        self.copying.push((id, job));
    }

    /// The file whose copy `job` uploads, if it's one.
    pub fn copied_by(&self, job: u64) -> Option<u64> {
        self.copying
            .iter()
            .find(|(_, j)| *j == job)
            .map(|(id, _)| *id)
    }

    /// Stops watching file `id` and records its copy as kept: its edit isn't in the vault, the
    /// copy stays on disk, and the user is told where.
    pub fn keep(&mut self, id: u64) -> Option<Kept> {
        let file = self.forget(id)?;
        let kept = Kept {
            name: file.item.name,
            path: file.path,
        };
        self.kept.push(kept.clone());
        Some(kept)
    }

    /// Every edit that isn't in the vault, for telling the user on the way out: the copies
    /// kept, files waiting on an answer or an upload, files whose last write failed, and files
    /// whose check never came back.
    pub fn left_behind(&self) -> Vec<Kept> {
        let open = self.files.iter().filter(|f| {
            self.paused.contains(&f.id)
                || self.unsaved.contains(&f.id)
                || self.in_flight.contains(&f.id)
        });
        self.kept
            .iter()
            .cloned()
            .chain(open.map(|f| Kept {
                name: f.item.name.clone(),
                path: f.path.clone(),
            }))
            .collect()
    }

    /// Starts watching file `id` again, after its clash was settled; `baseline` is the object
    /// as it is now.
    pub fn resume(&mut self, id: u64, baseline: Option<Object>) {
        self.paused.retain(|p| *p != id);
        if let (Some(file), Some(baseline)) = (self.files.iter_mut().find(|f| f.id == id), baseline)
        {
            file.baseline = baseline;
            self.unsaved.retain(|u| *u != id);
        }
    }

    /// Files waiting for a conflict answer, excluding recoveries their job already owns.
    pub fn conflict(&self) -> Option<&OpenedFile> {
        self.paused.iter().find_map(|id| {
            let copying = self.copying.iter().any(|(file, _)| file == id);
            (!copying).then(|| self.get(*id)).flatten()
        })
    }

    /// Records the exact bytes written by a successful conflict resolution. The local path stays
    /// the same so the document that is already open can keep being edited. Keep Both changes
    /// the watched vault object, including the item's label and path used for any later conflict.
    pub fn resume_saved(&mut self, id: u64, baseline: Object, seen: Seen) {
        let Some(file) = self.files.iter_mut().find(|file| file.id == id) else {
            return;
        };
        let name = baseline.get_name();
        file.item.path.set_file_name(&name);
        file.item.name = name;
        file.seen = seen;
        self.copying.retain(|(file, _)| *file != id);
        self.resume(id, Some(baseline));
    }

    /// Stops watching file `id`; its copy stays where it is.
    pub fn forget(&mut self, id: u64) -> Option<OpenedFile> {
        self.paused.retain(|p| *p != id);
        self.unsaved.retain(|u| *u != id);
        self.in_flight.retain(|f| *f != id);
        self.copying.retain(|(file, _)| *file != id);
        let index = self.files.iter().position(|f| f.id == id)?;
        Some(self.files.remove(index))
    }
}

#[cfg(test)]
#[path = "tests/editing.rs"]
mod tests;
