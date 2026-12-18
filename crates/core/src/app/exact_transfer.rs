//! An explicit final destination for a file-manager transfer. The command-line destination
//! syntax also accepts an existing directory, so it resolves that form before doing placement.

use super::*;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum TransferMode {
    Copy,
    Move,
}

impl App {
    /// Copies or moves the object at the absolute `source_path` into `dest_parent` as
    /// `final_name`. Both vaults are named explicitly, regardless of the session's location.
    /// Delegates to [`AppHandle::transfer_to`] so the same operation works off the session lock.
    pub async fn transfer_to(
        &self,
        (source_vault, source_path): (&str, &Path),
        (dest_vault, dest_parent, final_name): (&str, &Path, &str),
        mode: TransferMode,
        replace_file: bool,
        progress: Option<&Progress>,
    ) -> Result<()> {
        let source_vault = self.bind(source_vault)?;
        let dest_vault = self.bind(dest_vault)?;
        self.handle()
            .transfer_to(
                (&source_vault, source_path),
                (&dest_vault, dest_parent, final_name),
                mode,
                replace_file,
                progress,
            )
            .await
    }
}

impl AppHandle {
    /// Copies or moves the object at the absolute `source_path` into `dest_parent` as
    /// `final_name`. Both vaults are named explicitly, regardless of the session's location.
    ///
    /// A directory whose name was free during planning may appear before the transfer starts.
    /// Treat it as a clash at the requested name. `replace_file` allows only a file replacing
    /// a file; an operation never merges directories. On Windows and macOS, differing case
    /// counts as a clash. If replaced, the destination file retains its spelling.
    pub async fn transfer_to(
        &self,
        (source_vault, source_path): (&VaultRef, &Path),
        (dest_vault, dest_parent, final_name): (&VaultRef, &Path, &str),
        mode: TransferMode,
        replace_file: bool,
        progress: Option<&Progress>,
    ) -> Result<()> {
        nimbus_vault::object::validate_name(final_name)?;
        let (_write, [source, dest]) = self.lock_bound([source_vault, dest_vault]).await?;
        // Normalize before testing ancestry, so a caller can't skip the guard with "..".
        let parent = App::normalize(dest_parent);
        let source_path = App::normalize(source_path);
        let target = parent.join(final_name);
        let same_vault = source_vault == dest_vault;
        if same_vault && target.starts_with(&source_path) {
            return Err(anyhow!(
                "'{}' is inside '{}' — cannot copy or move an object into itself",
                target.display(),
                source_path.display()
            ));
        }

        let parent = dest.find(parent).await?;
        let source_id = source.find(source_path).await?;
        let source_object = source.get_fresh(source_id.clone()).await?;
        let (name, existed) = App::check_exact_placement(
            &dest,
            &parent,
            final_name,
            &source_object,
            replace_file,
            &target,
            None,
        )
        .await?;

        App::check_overlap(&source, &source_object, &dest, &parent, &name).await?;
        if same_vault && existed && dest.find(target.with_file_name(&name)).await? == source_id {
            return Err(anyhow!("The source and destination are the same file"));
        }

        App::transfer_placed(
            (&source, source_id),
            (&dest, &parent, &name),
            mode,
            Placement::Verify {
                replace_file: existed,
                shown: &target,
                ignore_source: false,
            },
            progress,
        )
        .await
    }
}

impl App {
    /// Two vault configs may address the same physical storage: one local filesystem tree
    /// (directly or through symlinks) or one object-store bucket with overlapping key prefixes.
    /// Copying onto that same location and then deleting the source would erase the result of a
    /// move, and copying a tree into a prefix below itself would let the delete take the copy.
    /// Rule out both before any write.
    pub(super) async fn check_overlap(
        source: &Vault,
        object: &Object,
        dest: &Vault,
        parent: &ObjectId,
        name: &str,
    ) -> Result<()> {
        Self::check_local_overlap(source, object, dest, parent, name).await?;
        Self::check_storage_overlap(source, object, dest, parent, name).await
    }

    /// Local path overlap: canonicalise the directories to rule out aliases before writing.
    async fn check_local_overlap(
        source: &Vault,
        object: &Object,
        dest: &Vault,
        parent: &ObjectId,
        name: &str,
    ) -> Result<()> {
        let Some(to_parent) = dest.get_origin().local_path(parent, true).await? else {
            return Ok(());
        };
        let follow_final = !matches!(object, Object::Leaf { .. });
        let Some(from) = source
            .get_origin()
            .local_path(&object.get_id(), follow_final)
            .await?
        else {
            return Ok(());
        };
        let to = to_parent.join(name);
        if to.starts_with(&from) || destination_aliases_source(&from, &to, &to_parent)? {
            return Err(overlap_error());
        }
        Ok(())
    }

    /// Flat storage overlap: compare the backing store and full keys of the source and the
    /// destination, refusing both a destination inside the source and a destination that is an
    /// ancestor of the source.
    async fn check_storage_overlap(
        source: &Vault,
        object: &Object,
        dest: &Vault,
        parent: &ObjectId,
        name: &str,
    ) -> Result<()> {
        let Some(from) = source
            .get_origin()
            .storage_location(&object.get_id())
            .await?
        else {
            return Ok(());
        };
        let Some(to_parent) = dest.get_origin().storage_location(parent).await? else {
            return Ok(());
        };
        let to = StorageLocation {
            store: to_parent.store,
            key: join_storage_key(&to_parent.key, name),
        };
        if from.contains(&to) || to.contains(&from) {
            return Err(overlap_error());
        }
        Ok(())
    }

    /// Checks against the live destination after planning. Preserve the matching name on a
    /// case-folding platform so replacing “Notes” with “notes” addresses the same file even
    /// on an origin that treats the spellings as distinct.
    ///
    /// `ignore` leaves out one object that must not count as a clash: a rename passes its
    /// source id, so a case-only rename on macOS or Windows doesn't collide with itself, while
    /// any other object that folds to the same name is still refused.
    pub(super) async fn check_exact_placement(
        dest: &Vault,
        parent: &ObjectId,
        name: &str,
        source: &Object,
        replace_file: bool,
        target: &Path,
        ignore: Option<&ObjectId>,
    ) -> Result<(String, bool)> {
        let children = dest.list(parent).await?;
        let mut matches =
            placement_matches(&children, name, FOLD_DESTINATION_CASE, ignore).into_iter();
        let Some(existing) = matches.next() else {
            return Ok((name.to_owned(), false));
        };
        let kind = if matches!(existing, Object::Leaf { .. }) {
            "file"
        } else {
            "directory"
        };
        if !replace_file
            || !matches!(source, Object::Leaf { .. })
            || !matches!(existing, Object::Leaf { .. })
            || matches.next().is_some()
        {
            return Err(anyhow!(
                "'{}' already exists and is a {kind}",
                target.display()
            ));
        }
        Ok((existing.get_name(), true))
    }
}

/// The plain-language error shared by the local-path and storage-location overlap guards.
fn overlap_error() -> anyhow::Error {
    anyhow!("The destination is the source itself or a location inside it")
}

/// Appends one child name to a storage key, avoiding a leading `/` at an unprefixed root.
fn join_storage_key(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    }
}

/// Whether the final destination `to` already resolves to the source entry `from` on a
/// case-insensitive or normalising filesystem, even though the requested spelling differs.
/// The identity check does not follow a final symlink; two distinct entries with the same
/// inode (hard links) are not aliases, so an exact destination directory entry separates them.
pub(super) fn destination_aliases_source(from: &Path, to: &Path, to_parent: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(to) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    }
    if !nimbus_vault::fsutil::same_entry_no_follow(from, to)? {
        return Ok(false);
    }
    let same_parent = match (from.parent(), to.parent()) {
        (Some(a), Some(b)) => {
            nimbus_vault::fsutil::same_entry_no_follow(a, b)?
                || std::fs::canonicalize(a)? == std::fs::canonicalize(b)?
        }
        _ => false,
    };
    let source_name = from.file_name();
    let destination_name = to.file_name();
    if same_parent && source_name == destination_name {
        return Ok(true);
    }
    if !same_parent {
        // Same inode in different directories is a hard link, not the same entry.
        return Ok(false);
    }
    // On a case-sensitive filesystem, two exact directory entries can share an inode
    // (hard links). A case/normalisation alias instead has no separate exact destination
    // entry in its parent directory.
    if source_name != destination_name {
        let exact_destination = std::fs::read_dir(to_parent)?.any(|entry| {
            entry.is_ok_and(|entry| Some(entry.file_name().as_os_str()) == destination_name)
        });
        if exact_destination {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether destination names that differ only in case clash, as they do on macOS and Windows.
const FOLD_DESTINATION_CASE: bool = cfg!(any(target_os = "macos", target_os = "windows"));

/// A comparison key for a name at the destination. On macOS, canonically equivalent
/// spellings (like composed `é` and `e` plus a combining accent) also clash.
pub fn destination_name_key(name: &str) -> String {
    #[cfg(target_os = "macos")]
    let normalized = icu_normalizer::DecomposingNormalizerBorrowed::new_nfd().normalize(name);
    #[cfg(target_os = "macos")]
    let name = normalized.as_ref();
    name.to_lowercase()
}

/// The objects in `children` whose names clash with `name`. Matching is exact, plus folded
/// case when `fold_case` is true. `ignore` leaves out one object id, such as the source of a
/// rename, so it doesn't match itself. `fold_case` is a parameter so tests can exercise both
/// platform rules on any host.
fn placement_matches<'a>(
    children: &'a [Object],
    name: &str,
    fold_case: bool,
    ignore: Option<&ObjectId>,
) -> Vec<&'a Object> {
    let folded = fold_case.then(|| destination_name_key(name));
    children
        .iter()
        .filter(|object| ignore.is_none_or(|id| &object.get_id() != id))
        .filter(|object| {
            let existing = object.get_name();
            existing == name
                || folded
                    .as_ref()
                    .is_some_and(|key| destination_name_key(&existing) == *key)
        })
        .collect()
}

#[cfg(test)]
#[path = "../tests/exact_transfer.rs"]
mod tests;
