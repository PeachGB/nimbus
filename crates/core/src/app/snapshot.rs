//! The source snapshot shared by copies and moves.
//!
//! [`Snapshot`] lists a source subtree before a copy begins, so the copy never walks into its
//! own result (for example an upload from a folder into a vault rooted around it). Each child
//! leaf is refreshed with a fresh `get` immediately before it is placed, and that refreshed
//! object is stored back in the snapshot, so an edit after the listing is copied with its own
//! bytes and metadata. A move reuses that snapshot to remove only what it copied: deleting the
//! whole source recursively after the copy would lose a file added or edited in the source
//! while the copy was running. [`remove_copied`] walks the snapshot bottom-up instead, removes
//! unchanged leaves and empty branches, and reports anything that appeared or changed as
//! [`Leftovers`].

use anyhow::{Result, anyhow};
use nimbus_vault::{
    error::VaultError,
    object::{META_SYMLINK, Object, ObjectId},
    vault::Vault,
};
use std::{
    fmt,
    path::{Path, PathBuf},
};

use crate::progress::{Progress, cancelled_or};

/// How many kept source items an error message names before summarizing the rest. Capping keeps
/// the message readable when a whole folder was being written to during the move.
const MAX_LISTED_LEFTOVERS: usize = 10;

/// A source subtree as listed before a copy began: what [`crate::app::App`] copies, so the
/// copy's own writes never show up as more source to copy, and what a move uses to decide which
/// source files it copied and may remove. Each child leaf is refreshed with `get` and combined
/// with the listing ([`nimbus_vault::object::Object::refreshed`]) immediately before it is
/// placed, and the refreshed object replaces the listed one here so [`remove_copied`] compares
/// against the metadata that was actually copied.
#[derive(Debug)]
pub(super) struct Snapshot {
    pub(super) object: Object,
    /// Empty for anything but a directory (`Branch`/`Root`).
    pub(super) children: Vec<Snapshot>,
}

impl Snapshot {
    /// Lists `object` and everything below it in `source`, one `list` per directory. A queued
    /// transfer can be cancelled while a large tree is being listed, before anything is written.
    pub(super) async fn take(
        source: &Vault,
        object: Object,
        progress: Option<&Progress>,
    ) -> Result<Snapshot> {
        if let Some(progress) = progress {
            progress.check_cancelled()?;
        }
        let mut children = Vec::new();
        if let Object::Branch { .. } = object {
            for child in source.list(object.get_id()).await? {
                children.push(Box::pin(Snapshot::take(source, child, progress)).await?);
            }
        }
        Ok(Snapshot { object, children })
    }

    /// Re-reads a listed child leaf from `source` immediately before it is placed, storing the
    /// result back in the snapshot so [`remove_copied`] later compares the source against the
    /// metadata that was actually copied. An edit made after the source was listed but before
    /// this file's turn is therefore copied with its fresh bytes and metadata, and a move
    /// removes the source because it still matches. The top-level object is already read fresh
    /// by [`crate::app::App::copy_or_clean_up`], so it does not go through this. Branches are
    /// not refreshed.
    ///
    /// A listed file that is now a directory fails the copy with an error naming `path` before
    /// anything is placed for it: writing an empty branch would silently lose the directory's
    /// contents, and the caller's cleanup removes the partial destination. A vanished file
    /// fails through `get_fresh` just as its later `fetch` would, and an error after a cancel
    /// request is reported as the cancel, like the copy's other steps.
    pub(super) async fn refresh_leaf(
        &mut self,
        source: &Vault,
        path: &Path,
        progress: Option<&Progress>,
    ) -> Result<()> {
        let Object::Leaf { .. } = self.object else {
            return Ok(());
        };
        let fresh = source
            .get_fresh(self.object.get_id())
            .await
            .map_err(|e| cancelled_or(progress, e))?;
        let refreshed = self.object.clone().refreshed(fresh);
        if !matches!(refreshed, Object::Leaf { .. }) {
            return Err(anyhow!(
                "'{}' was a file when the copy listed it but is now a directory, so it can't be \
                 copied as a file",
                path.display()
            ));
        }
        self.object = refreshed;
        Ok(())
    }

    /// How many files the subtree holds, and their combined size: `None` when any file's size
    /// is unknown, since a total missing some files would only mislead a progress bar.
    pub(super) fn totals(&self) -> (u64, Option<u64>) {
        match self.object {
            Object::Leaf { .. } => (1, self.object.get_meta().and_then(|m| m.size)),
            _ => self.children.iter().map(Snapshot::totals).fold(
                (0, Some(0)),
                |(files, bytes), (more_files, more_bytes)| {
                    (
                        files + more_files,
                        bytes.zip(more_bytes).map(|(a, b)| a + b),
                    )
                },
            ),
        }
    }
}

/// Why an item was kept in the source after a move copied it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum LeftoverReason {
    /// The item wasn't in the snapshot and appeared while the move ran.
    Added,
    /// The item was in the snapshot, but its fresh metadata or kind no longer matches it.
    Changed,
    /// A copied folder is gone, but something else is still there under its name: the other side
    /// of an ambiguous S3 name (see [`branch_gone_after_children`]). Kept apart from `Changed`
    /// so nobody deletes it believing the copy already holds it.
    NotCopied,
}

impl fmt::Display for LeftoverReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LeftoverReason::Added => f.write_str("added"),
            LeftoverReason::Changed => f.write_str("changed"),
            LeftoverReason::NotCopied => f.write_str("not copied"),
        }
    }
}

/// One source item a move kept instead of deleting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Leftover {
    pub(super) path: PathBuf,
    pub(super) reason: LeftoverReason,
}

/// The source items a move kept because they changed after its snapshot was taken or were never
/// copied. Paths start at the moved object's own name (for example `docs/new.txt`), matching the
/// paths reported by [`crate::progress::TransferEvent::File`], so a message names them the way the
/// user knows them.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Leftovers {
    pub(super) items: Vec<Leftover>,
}

impl Leftovers {
    pub(super) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    fn push(&mut self, path: PathBuf, reason: LeftoverReason) {
        self.items.push(Leftover { path, reason });
    }

    /// Orders items by path so error messages and tests are deterministic regardless of the
    /// order the origin happened to list directory entries in.
    fn sort(&mut self) {
        self.items
            .sort_by(|a, b| a.path.cmp(&b.path).then(a.reason.cmp(&b.reason)));
    }

    /// Names the kept items for a plain-language error, listing at most
    /// [`MAX_LISTED_LEFTOVERS`] and summarizing the rest.
    fn listed(&self) -> String {
        let mut listed = self
            .items
            .iter()
            .take(MAX_LISTED_LEFTOVERS)
            .map(|item| format!("'{}' ({})", item.path.display(), item.reason))
            .collect::<Vec<_>>()
            .join(", ");
        let more = self.items.len().saturating_sub(MAX_LISTED_LEFTOVERS);
        if more > 0 {
            listed.push_str(&format!(", and {more} more"));
        }
        listed
    }

    /// The error a move returns when the copy finished but part of the source was kept because
    /// it changed after the snapshot or was never copied. Both copies exist, so the message says
    /// so rather than sounding like data was lost.
    pub(super) fn into_move_error(self) -> anyhow::Error {
        anyhow!(
            "The copy succeeded, but the original was only partly removed because items changed \
             in the source after the move started or were never copied: {}. Both copies now exist; \
             the listed source items were left in place.",
            self.listed()
        )
    }

    /// The same report for a rename whose copy-and-delete fallback created the new name but
    /// kept part of the old one.
    pub(super) fn into_rename_error(self) -> anyhow::Error {
        anyhow!(
            "The renamed copy was created, but part of the original was kept under the old name \
             because items changed in the source after the rename started or were never copied: \
             {}. Both names now exist; the listed source items were left in place.",
            self.listed()
        )
    }
}

/// The error a move returns when removing the copied source failed (a read or delete error
/// rather than a changed item). The destination copy is complete, so this reports completion
/// instead of a bare failure that might suggest the move wrote nothing.
///
/// The copy is kept: an error such as a timeout can arrive after the origin really deleted the
/// source, so the copy may be the only one left.
pub(super) fn move_removal_failed(error: anyhow::Error) -> anyhow::Error {
    anyhow!(
        "The copy succeeded, but the original could not be fully removed: {error}. The copy at \
         the destination is complete; whatever is left of the original is still in place."
    )
}

/// [`move_removal_failed`] for the rename fallback, where the original is kept under its old
/// name.
pub(super) fn rename_removal_failed(error: anyhow::Error) -> anyhow::Error {
    anyhow!(
        "The renamed copy was created, but the original could not be fully removed: {error}. \
         The renamed copy is complete; whatever is left of the original is still in place under \
         the old name."
    )
}

/// Removes the source files a move copied, guided by the [`Snapshot`] the copy used (including
/// the refreshed leaf metadata stored as each file was copied), and returns anything in the
/// source that appeared after the listing, changed after its own refresh, or was never copied,
/// and was therefore kept.
///
/// The walk is bottom-up:
/// - A snapshot node flagged as a symbolic link (its metadata carries [`META_SYMLINK`]) is
///   removed as a single entry without recursing into its snapshot children, after a fresh
///   [`Vault::get_fresh`] confirms it is still a link. Deleting a link removes only the link,
///   never its target; walking through an in-root directory link would delete files outside the
///   moved tree that the link points at. A link replaced by a different kind is kept as changed.
/// - Any other leaf is read fresh with [`Vault::get_fresh`] and removed only if it still exists
///   and is unchanged against the snapshot's metadata (size, modification time and content
///   hash, each when both sides carry it; a renamed, kind-changed or link-replaced object counts
///   as changed). A vanished leaf (`NotFound`) was already removed by someone else and is fine.
/// - After its snapshot children are handled, a branch is read fresh and listed fresh. A branch
///   replaced by another kind (including a link) is kept as changed. Any child that isn't the
///   same snapshot child (id and name) is recorded as added and kept, and the branch itself is
///   removed only when the fresh listing is empty. A changed child keeps its branch non-empty
///   and is already recorded, so the branch stays with it. If the fresh listing of the branch is
///   `NotFound`, a fresh read confirms whether the branch is really gone or an object is left at
///   its own name; that object is kept and reported as not copied, never deleted.
/// - A plain file move is the same leaf check at the top. A vault root is never deleted; only
///   its snapshot children are handled.
///
/// If the snapshot carried no comparable metadata for a leaf at all (for example an origin
/// whose `get` returns empty metadata), the leaf is treated as unchanged: there is no evidence
/// it changed, and keeping every such file would make every move on that origin fail after
/// copying and leave the whole source tree behind. An external edit on a metadata-less origin
/// is the documented tradeoff.
///
/// There is no conditional delete in `Origin`, so an external writer acting between the fresh
/// check and the delete is not covered: a file edited or a child added in that window can still
/// be removed with the object it was checked against. Writes through nimbus's own API are
/// serialised behind the write gate and can't interleave with a move.
///
/// Cancellation is deliberately not checked inside the walk. The caller checks the token once
/// before calling this (so a cancel before removal keeps the whole source and removes a new
/// destination); checking again after some files were removed would only turn an otherwise
/// complete move into a half-removed source.
pub(super) async fn remove_copied(source: &Vault, snapshot: &Snapshot) -> Result<Leftovers> {
    let mut leftovers = Leftovers::default();
    let mut relative = PathBuf::new();
    if !matches!(snapshot.object, Object::Root { .. }) {
        relative.push(snapshot.object.get_name());
    }
    remove_node(source, snapshot, &relative, &mut leftovers).await?;
    leftovers.sort();
    Ok(leftovers)
}

/// One step of [`remove_copied`]'s bottom-up walk. Boxing the recursive calls keeps the future
/// size bounded for deep trees.
async fn remove_node(
    source: &Vault,
    snapshot: &Snapshot,
    relative: &Path,
    leftovers: &mut Leftovers,
) -> Result<()> {
    if is_symlink(&snapshot.object) {
        return remove_link(source, snapshot, relative, leftovers).await;
    }
    match snapshot.object {
        Object::Leaf { .. } => remove_leaf(source, snapshot, relative, leftovers).await,
        Object::Branch { .. } => {
            Box::pin(remove_branch(source, snapshot, relative, leftovers, true)).await
        }
        Object::Root { .. } => {
            Box::pin(remove_branch(source, snapshot, relative, leftovers, false)).await
        }
    }
}

/// Whether an origin marked `object` as a symbolic link in its metadata. The key is only set
/// by origins that can tell links apart from their targets (see [`META_SYMLINK`]); absence means
/// "not known to be a link".
fn is_symlink(object: &Object) -> bool {
    object.get_meta().is_some_and(|meta| {
        meta.extra
            .get(META_SYMLINK)
            .is_some_and(|value| value == "true")
    })
}

/// Removes a snapshot symbolic link as a single entry. A link that `get` followed to a directory
/// has snapshot children from the copy (`Snapshot::take` copies through it), but removal must
/// never recurse: deleting the link itself leaves its target and everything in it untouched. A
/// fresh check confirms it is still a link, so a link replaced by a real file or folder during
/// the move is kept and reported as changed instead of deleting the replacement.
async fn remove_link(
    source: &Vault,
    snapshot: &Snapshot,
    relative: &Path,
    leftovers: &mut Leftovers,
) -> Result<()> {
    let id = snapshot.object.get_id();
    match source.get_fresh(id.clone()).await {
        Ok(fresh) if is_symlink(&fresh) => delete_source_object(source, &id, relative).await,
        Ok(_) => {
            leftovers.push(relative.to_path_buf(), LeftoverReason::Changed);
            Ok(())
        }
        Err(VaultError::NotFound(_)) => Ok(()),
        Err(error) => Err(removal_failed("check", relative, error)),
    }
}

/// Removes one snapshot leaf if it is still the same file. A changed or vanished leaf is left
/// alone (and `NotFound` is success, since it is already gone).
async fn remove_leaf(
    source: &Vault,
    snapshot: &Snapshot,
    relative: &Path,
    leftovers: &mut Leftovers,
) -> Result<()> {
    let id = snapshot.object.get_id();
    match source.get_fresh(id.clone()).await {
        Ok(fresh) => {
            if !leaf_unchanged(&snapshot.object, &fresh) {
                leftovers.push(relative.to_path_buf(), LeftoverReason::Changed);
                return Ok(());
            }
            delete_source_object(source, &id, relative).await
        }
        Err(VaultError::NotFound(_)) => Ok(()),
        Err(error) => Err(removal_failed("check", relative, error)),
    }
}

/// Whether a leaf still matches its snapshot: same kind, same name, and no comparable metadata
/// field (size, modified, content hash) differs ([`nimbus_vault::object::Metadata::agrees_with`]).
/// Only fields both sides have are compared, so an origin that omits one doesn't make every
/// file look changed.
fn leaf_unchanged(snapshot: &Object, fresh: &Object) -> bool {
    if !matches!(
        (snapshot, fresh),
        (Object::Leaf { .. }, Object::Leaf { .. })
    ) {
        return false;
    }
    if snapshot.get_name() != fresh.get_name() {
        return false;
    }
    // A file replaced by a symlink (or the reverse) is a different entry, even if its target
    // happens to match size and time; keeping it avoids deleting something the snapshot didn't copy.
    if is_symlink(snapshot) != is_symlink(fresh) {
        return false;
    }
    let (Some(before), Some(now)) = (snapshot.get_meta(), fresh.get_meta()) else {
        return true;
    };
    before.agrees_with(&now)
}

/// Walks a snapshot branch's children and removes the branch itself only if its fresh listing
/// is empty. Unknown fresh children are recorded as added and keep the branch alive; changed or
/// renamed children were already kept by their own leaf/branch step and keep it non-empty too.
/// `delete_when_empty` is false only for a snapshot root, which is never deleted.
async fn remove_branch(
    source: &Vault,
    snapshot: &Snapshot,
    relative: &Path,
    leftovers: &mut Leftovers,
    delete_when_empty: bool,
) -> Result<()> {
    let id = snapshot.object.get_id();
    match source.get_fresh(id.clone()).await {
        Ok(fresh @ (Object::Branch { .. } | Object::Root { .. })) => {
            // The folder was replaced by a link (which `get` may follow and report as a branch):
            // keep it rather than walking through to the link's target files.
            if is_symlink(&fresh) {
                leftovers.push(relative.to_path_buf(), LeftoverReason::Changed);
                return Ok(());
            }
        }
        Ok(_) => {
            // The folder was replaced by a file (or another kind): keep it rather than deleting
            // something the snapshot didn't copy.
            leftovers.push(relative.to_path_buf(), LeftoverReason::Changed);
            return Ok(());
        }
        Err(VaultError::NotFound(_)) => return Ok(()),
        Err(error) => return Err(removal_failed("check", relative, error)),
    }
    for child in &snapshot.children {
        let child_path = relative.join(child.object.get_name());
        Box::pin(remove_node(source, child, &child_path, leftovers)).await?;
    }
    let fresh_children = match source.list(id.clone()).await {
        Ok(children) => children,
        Err(VaultError::NotFound(_)) => {
            return branch_gone_after_children(source, &id, relative, leftovers).await;
        }
        Err(error) => return Err(removal_failed("list", relative, error)),
    };
    for fresh in &fresh_children {
        // Match both id and name: a replacement with the same name but a new id is a new item,
        // and an opaque-id origin that renamed a file should not have its fresh name ignored.
        let in_snapshot = snapshot.children.iter().any(|child| {
            child.object.get_id() == fresh.get_id() && child.object.get_name() == fresh.get_name()
        });
        if !in_snapshot {
            leftovers.push(relative.join(fresh.get_name()), LeftoverReason::Added);
        }
    }
    if !delete_when_empty || !fresh_children.is_empty() {
        return Ok(());
    }
    delete_source_object(source, &id, relative).await
}

/// Decides what a branch whose fresh listing returned `NotFound` still holds after its snapshot
/// children were handled. On S3 an object at the branch's key can coexist with keys under its
/// prefix (no marker), with `get` presenting it as a branch while its children exist. Once the
/// children are gone, `list` is `NotFound` while `get_fresh` now returns that leftover file, so
/// keep it, report it as not copied and never delete it; only a `NotFound` from `get_fresh` means
/// the branch really is gone.
async fn branch_gone_after_children(
    source: &Vault,
    id: &ObjectId,
    relative: &Path,
    leftovers: &mut Leftovers,
) -> Result<()> {
    match source.get_fresh(id.clone()).await {
        Err(VaultError::NotFound(_)) => Ok(()),
        Ok(_) => {
            leftovers.push(relative.to_path_buf(), LeftoverReason::NotCopied);
            Ok(())
        }
        Err(error) => Err(removal_failed("check", relative, error)),
    }
}

/// Deletes `id` from the source while ignoring a concurrent removal (`NotFound`), wrapping any
/// other error with the path that couldn't be removed.
async fn delete_source_object(source: &Vault, id: &ObjectId, relative: &Path) -> Result<()> {
    match source.delete(id).await {
        Ok(()) => Ok(()),
        Err(VaultError::NotFound(_)) => Ok(()),
        Err(error) => Err(removal_failed("remove", relative, error)),
    }
}

/// A source-read or delete failure during removal, naming the path being handled. The caller
/// wraps this in the partial-completion message shown to the user.
fn removal_failed(step: &str, relative: &Path, error: VaultError) -> anyhow::Error {
    anyhow!(
        "couldn't {step} '{}' in the original: {error}",
        relative.display()
    )
}

#[cfg(test)]
#[path = "../tests/snapshot.rs"]
mod tests;
