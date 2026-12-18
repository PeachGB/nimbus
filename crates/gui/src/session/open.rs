//! Opening a vault file in an app and writing edits saved there back to the vault.
//!
//! The file is downloaded into a private temp directory and handed to the desktop. Apps
//! can return control before they're done with a file, so there
//! is no moment the edit is "done": instead the copy is checked every few seconds
//! ([`Session::check_edit`]) and each save is written back through nimbus-core's
//! `save_edit_in`, which refuses when the vault's object changed meanwhile.

use nimbus_core::app::{SaveOutcome, VaultRef};
use nimbus_core::opener;
use nimbus_vault::object::Object;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use super::Session;
use crate::browser::Item;
use crate::editing::{Check, OpenedFile, Seen};
use crate::notice::Failure;
use crate::opener::{Launch, OpenIn};

impl Session {
    /// Copies `item` out and opens it in an app. `id` is what the open file will be known
    /// by in [`crate::editing::Editing`]. A dismissed chooser produces no file to track.
    pub async fn open(
        self,
        id: u64,
        item: Item,
        app: OpenIn,
    ) -> Result<Option<OpenedFile>, Failure> {
        self.open_with_launcher(id, item, async move |path| app.launch(path).await)
            .await
    }

    async fn open_with_launcher(
        self,
        id: u64,
        item: Item,
        launch: impl AsyncFnOnce(PathBuf) -> anyhow::Result<Launch>,
    ) -> Result<Option<OpenedFile>, Failure> {
        let app = self.app();
        // An item from a browser listing carries the registration it was listed against; keep
        // exactly that binding so edits go back to the registration it was opened from. An
        // unbound item is refused rather than bound late by name.
        let binding = super::item_binding(&item)
            .map_err(|e| Failure::plain(e.to_string()))?
            .clone();
        let could_not =
            |e: anyhow::Error| Failure::operation(format!("Couldn't open “{}”.", item.name), &e);
        // Its own subdirectory per open, so two files of the same name from different folders
        // don't overwrite each other's copies.
        let dir = self.scratch_subdir(id).map_err(|e| could_not(e.into()))?;
        // Taken before the bytes, so a change landing between the two shows up as a clash
        // at save time rather than being missed (as in the TUI).
        let parent = item.parent();
        let baseline = fresh_object_at(&app, &binding, &parent.path, &item.name)
            .await
            .map_err(&could_not)?;
        app.download(&binding, &item.path, &dir, None, true, None)
            .await
            .map_err(&could_not)?;
        let path = dir.join(&item.name);
        let (_, seen) = read_copy(&path).await.map_err(|e| could_not(e.into()))?;
        match launch(path.clone()).await {
            Ok(Launch::Opened) => {}
            Ok(Launch::Cancelled) => {
                // This directory belongs to this one request. Other editors may
                // still need their copies in the shared scratch directory.
                let _ = tokio::fs::remove_dir_all(dir).await;
                return Ok(None);
            }
            Err(error) => {
                self.release_scratch(true);
                return Err(Failure::plain(format!("Couldn't open “{}”.", item.name))
                    .with_detail(format!("{error:#} A copy was saved at {}.", path.display())));
            }
        }
        Ok(Some(OpenedFile {
            id,
            item,
            baseline,
            path,
            seen,
        }))
    }

    /// Looks at the copy of `file` and writes it back if it was saved since it was last seen.
    pub async fn check_edit(self, file: OpenedFile) -> Check {
        // Only the metadata until it moves, so watching a big file costs nothing between saves.
        let failed = |e: anyhow::Error, seen| Check::Failed {
            failure: Failure::operation(
                format!(
                    "Couldn't save your changes to “{}” back to the vault.",
                    file.item.name
                ),
                &e,
            ),
            seen,
        };
        let metadata = match tokio::fs::metadata(&file.path).await {
            Ok(metadata) => metadata,
            // The copy is gone (the user deleted it, the system cleaned temp): nothing to save.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Check::Unchanged,
            Err(e) => return failed(e.into(), file.seen),
        };
        if metadata.modified().ok() == file.seen.modified && metadata.len() == file.seen.len {
            return Check::Unchanged;
        }
        let (bytes, seen) = match read_copy(&file.path).await {
            Ok(result) => result,
            Err(e) => return failed(e.into(), file.seen),
        };
        if seen.hash == file.seen.hash {
            // Saved without changes: nothing to write back.
            return Check::Touched { seen };
        }
        let app = self.app();
        let binding = match super::item_binding(&file.item) {
            Ok(binding) => binding.clone(),
            Err(e) => return failed(e, seen),
        };
        match app.save_edit_in(&binding, &file.baseline, bytes).await {
            Ok(SaveOutcome::Saved { baseline }) => Check::Saved { baseline, seen },
            Ok(SaveOutcome::ChangedMeanwhile) => Check::ChangedMeanwhile { seen },
            Err(e) => failed(e, seen),
        }
    }

    /// Writes the copy of `file` over the vault's version, for a clash the user settled with
    /// "use mine", and returns the object as it is after.
    pub async fn overwrite(self, file: OpenedFile) -> Result<(Object, Seen), Failure> {
        let could_not = |e: anyhow::Error| {
            Failure::operation(
                format!("Couldn't save your version of “{}”.", file.item.name),
                &e,
            )
        };
        let (bytes, seen) = read_copy(&file.path)
            .await
            .map_err(|e| could_not(e.into()))?;
        let app = self.app();
        let binding = super::item_binding(&file.item).map_err(&could_not)?.clone();
        let baseline = app
            .write_object_bytes_in(&binding, file.baseline.get_id(), bytes)
            .await
            .map_err(could_not)?;
        Ok((baseline, seen))
    }

    /// `<scratch>/<id>`, creating the private scratch directory on first use.
    pub(crate) fn scratch_subdir(&self, id: u64) -> std::io::Result<PathBuf> {
        let mut scratch = self
            .scratch
            .lock()
            .map_err(|_| std::io::Error::other("the scratch directory is unavailable"))?;
        if scratch.dir.is_none() {
            scratch.dir = Some(opener::private_scratch_dir("nimbus-gui-")?);
        }
        let dir = scratch
            .dir
            .as_ref()
            .map(|d| d.path().join(id.to_string()))
            .unwrap_or_default();
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }
}

#[cfg(test)]
#[path = "../tests/open.rs"]
mod tests;

/// `item`'s object, read from its origin rather than a cache.
pub(super) async fn fresh_object_at(
    app: &nimbus_core::app::AppHandle,
    vault: &VaultRef,
    parent: &Path,
    name: &str,
) -> anyhow::Result<Object> {
    let listed = app
        .list_at(vault, parent)
        .await?
        .into_iter()
        .find(|o| o.get_name() == name)
        .ok_or_else(|| anyhow::anyhow!("“{name}” isn't there any more"))?;
    app.fresh_object_in(vault, listed.get_id()).await
}

/// Reads the copy once and fingerprints the same bytes that the caller sends. Take modification
/// time before reading so an editor that saves again during the read is detected next time.
pub(super) async fn read_copy(path: &Path) -> std::io::Result<(Vec<u8>, Seen)> {
    use tokio::io::AsyncReadExt;
    let mut file = tokio::fs::File::open(path).await?;
    let modified = file.metadata().await?.modified().ok();
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).await?;
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    let seen = Seen {
        modified,
        len: bytes.len() as u64,
        hash: hasher.finish(),
    };
    Ok((bytes, seen))
}
